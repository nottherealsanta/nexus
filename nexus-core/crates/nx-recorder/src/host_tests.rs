use std::sync::atomic::AtomicUsize;

use super::*;

/// A service whose jobs report what they did and can be held on a gate.
#[derive(Default)]
struct Fake {
    log: Mutex<Vec<String>>,
    startup_gate: Mutex<Option<mpsc::Receiver<()>>>,
    fail_startup: bool,
    connected: AtomicBool,
    sweeps: AtomicUsize,
}

impl Fake {
    fn push(&self, entry: impl Into<String>) {
        self.log.lock().unwrap().push(entry.into());
    }
    fn entries(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl HostService for Fake {
    fn startup(&self) -> Result<()> {
        if let Some(gate) = self.startup_gate.lock().unwrap().take() {
            let _ = gate.recv();
        }
        self.push("startup");
        if self.fail_startup {
            return Err(RecorderError::base("boom", ""));
        }
        Ok(())
    }
    fn sweep(&self) -> Result<()> {
        self.sweeps.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn on_stream_detached(&self, stream_id: &str) -> Result<()> {
        self.push(format!("detach {stream_id}"));
        Ok(())
    }
    fn has_stream(&self, _: &str) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
}

fn limits() -> HostLimits {
    HostLimits { sweep_interval: Duration::from_secs(3600), ..HostLimits::default() }
}

fn started(fake: Fake, limits: HostLimits) -> (Arc<RecorderHost>, Arc<Fake>) {
    let fake = Arc::new(fake);
    let host = RecorderHost::new(fake.clone(), None, limits).unwrap();
    host.start().unwrap();
    (host, fake)
}

/// A job that holds the worker until the returned sender is used or dropped.
fn hold(host: &Arc<RecorderHost>) -> (mpsc::Sender<()>, impl Future<Output = Result<(), RecorderUnavailable>>) {
    let (tx, rx) = mpsc::channel();
    let held = host.submit(Lane::Call, move || {
        let _ = rx.recv();
    });
    (tx, held)
}

#[tokio::test]
async fn jobs_run_in_order_on_one_worker_after_startup() {
    let (tx, rx) = mpsc::channel();
    let fake = Fake { startup_gate: Mutex::new(Some(rx)), ..Fake::default() };
    // start() does not wait for reconciliation.
    let (host, fake) = started(fake, limits());
    assert!(fake.entries().is_empty());
    let jobs: Vec<_> = (0..3)
        .map(|i| {
            let fake = fake.clone();
            host.submit(Lane::Call, move || {
                fake.push(format!("job {i}"));
                std::thread::current().name().map(str::to_owned)
            })
        })
        .collect();
    tx.send(()).unwrap();
    for job in jobs {
        assert_eq!(job.await.unwrap().as_deref(), Some("recorder"));
    }
    assert_eq!(fake.entries(), ["startup", "job 0", "job 1", "job 2"]);
    host.close().await;
}

#[tokio::test]
async fn close_drains_refuses_new_work_and_survives_a_dropped_closer() {
    let (host, fake) = started(Fake::default(), limits());
    let (gate, held) = hold(&host);
    let other = fake.clone();
    // The waiter is dropped; the queued work still runs.
    drop(host.submit(Lane::Call, move || other.push("abandoned")));
    {
        let close = host.close();
        tokio::pin!(close);
        assert!(futures::poll!(close.as_mut()).is_pending());
    }
    let refused = host.call(|| ()).await.unwrap_err();
    assert_eq!((refused.code, refused.message), ("recorder_unavailable", "the recorder host is closed"));
    assert!(!host.submit_detach("s"));
    let second = host.close();
    tokio::pin!(second);
    assert!(futures::poll!(second.as_mut()).is_pending());
    drop(gate);
    second.await;
    held.await.unwrap();
    assert_eq!(fake.entries(), ["startup", "abandoned"]);
    assert!(host.start().is_err());
}

#[tokio::test]
async fn close_before_start_is_idempotent() {
    let host = RecorderHost::new(Arc::new(Fake::default()), None, limits()).unwrap();
    assert_eq!(host.call(|| ()).await.unwrap_err().message, "the recorder host is not started");
    host.close().await;
    host.close().await;
}

#[tokio::test]
async fn lanes_have_separate_bounded_admission() {
    let small = HostLimits { max_pending_calls: 1, max_pending_background: 1, max_pending_control: 1, ..limits() };
    let (host, _) = started(Fake::default(), small);
    let (gate, held) = hold(&host);
    let full = host.call(|| ()).await.unwrap_err();
    assert_eq!((full.code, full.retry_after), ("recorder_backpressure", Some(1)));
    let background = host.submit(Lane::Background, || 7);
    assert_eq!(host.call_background(|| ()).await.unwrap_err().code, "recorder_background_full");
    assert!(host.submit_nowait(|| Ok(())));
    assert!(!host.submit_nowait(|| Ok(())));
    drop(gate);
    held.await.unwrap();
    assert_eq!(background.await.unwrap(), 7);
    host.call(|| ()).await.unwrap();
    // A panicking job releases its slot and leaves the worker alive.
    assert!(host.call(|| panic!("job")).await.is_err());
    host.call(|| ()).await.unwrap();
    host.close().await;
}

#[tokio::test]
async fn detaches_coalesce_and_the_owner_survives_a_full_reserve() {
    let small = HostLimits { max_pending_calls: 2, max_pending_detach: 1, ..limits() };
    let (host, fake) = started(Fake::default(), small);
    host.call_binding("owner".into(), || Ok::<_, ()>(())).await.unwrap().unwrap();
    // A failed bind does not replace the tracked owner.
    host.call_binding("other".into(), || Err::<(), _>(())).await.unwrap().unwrap_err();
    let (gate, held) = hold(&host);
    let filler = host.submit(Lane::Call, || ());
    assert!(host.submit_detach("noise"));
    assert!(host.submit_detach("noise"));
    assert!(host.submit_detach("owner"));
    drop(gate);
    held.await.unwrap();
    filler.await.unwrap();
    host.call(|| ()).await.unwrap();
    assert_eq!(fake.entries(), ["startup", "detach owner", "detach noise"]);
    host.close().await;
}

#[tokio::test]
async fn a_failed_startup_fails_closed() {
    let (tx, rx) = mpsc::channel();
    let fake = Fake { startup_gate: Mutex::new(Some(rx)), fail_startup: true, ..Fake::default() };
    let (host, fake) = started(fake, limits());
    let other = fake.clone();
    let queued = host.submit(Lane::Call, move || other.push("ran"));
    tx.send(()).unwrap();
    assert_eq!(queued.await.unwrap_err().code, "recorder_startup_failed");
    assert_eq!(host.call(|| ()).await.unwrap_err().code, "recorder_startup_failed");
    assert!(!host.submit_nowait(|| Ok(())));
    assert!(!host.submit_detach("s"));
    host.close().await;
    assert_eq!(fake.entries(), ["startup"]);
}

#[tokio::test(start_paused = true)]
async fn the_sweeper_runs_periodically_and_stops_with_the_host() {
    let (host, fake) = started(Fake::default(), HostLimits::default());
    while fake.sweeps.load(Ordering::SeqCst) < 3 {
        tokio::time::sleep(SWEEP_INTERVAL).await;
        host.call(|| ()).await.unwrap();
    }
    host.close().await;
}

struct Closing {
    host: Mutex<Option<Arc<RecorderHost>>>,
    gate: tokio::sync::Notify,
    results: Mutex<Vec<bool>>,
}

impl HostScheduler for Closing {
    fn attach(self: Arc<Self>, host: Arc<RecorderHost>) -> Result<()> {
        *self.host.lock().unwrap() = Some(host);
        Ok(())
    }
    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            let host = self.host.lock().unwrap().take().unwrap();
            self.gate.notified().await;
            let ok = host.call_background(|| ()).await.is_ok();
            self.results.lock().unwrap().push(ok);
        })
    }
}

#[tokio::test]
async fn only_the_scheduler_close_may_use_the_background_lane_while_closing() {
    let scheduler = Arc::new(Closing {
        host: Mutex::default(),
        gate: tokio::sync::Notify::new(),
        results: Mutex::default(),
    });
    let host = RecorderHost::new(Arc::new(Fake::default()), Some(scheduler.clone()), limits()).unwrap();
    host.start().unwrap();
    let close = host.close();
    tokio::pin!(close);
    assert!(futures::poll!(close.as_mut()).is_pending());
    tokio::task::yield_now().await;
    assert!(host.call_background(|| ()).await.is_err());
    scheduler.gate.notify_one();
    close.await;
    assert_eq!(*scheduler.results.lock().unwrap(), [true]);
}
