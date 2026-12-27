//! Per-session scheduling for zero-output prompt-cache refreshes (`cache_warmer.py`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::task::JoinHandle;

/// Refreshes the cache once; false (a miss or a failure) disarms the warmer.
pub type Refresh = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type Sleep = Arc<dyn Fn(f64) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct WarmerTimes {
    pub long_delay: f64,
    pub short_delay: f64,
    pub long_ttl: f64,
    pub short_ttl: f64,
    pub max_age: f64,
}

impl Default for WarmerTimes {
    fn default() -> Self {
        Self { long_delay: 3300.0, short_delay: 270.0, long_ttl: 3600.0, short_ttl: 300.0, max_age: 86400.0 }
    }
}

#[derive(Default)]
struct State {
    refresh: Option<Refresh>,
    last_dispatch: f64,
    real_dispatch: f64,
    delay: f64,
    ttl: f64,
    waiting: bool,
    task: Option<JoinHandle<()>>,
}

/// Keep one dispatched request alive only while its session is waiting. The owner supplies an immutable
/// refresh operation and drives the waiting state. A miss or failure disarms it until the next real request.
pub struct CacheWarmer {
    state: Arc<Mutex<State>>,
    times: WarmerTimes,
    clock: Clock,
    sleep: Sleep,
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl CacheWarmer {
    pub fn new(times: WarmerTimes, clock: Clock, sleep: Sleep) -> Self {
        Self { state: Arc::default(), times, clock, sleep }
    }

    /// The scheduler's clock, so an owner can pass a dispatch time in the same time base.
    pub fn now(&self) -> f64 {
        (self.clock)()
    }

    pub async fn stop(&self) {
        lock(&self.state).refresh = None;
        self.cancel().await;
    }

    async fn cancel(&self) {
        let task = lock(&self.state).task.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await; // the abort itself
        }
    }

    pub async fn arm(&self, retention: &str, dispatched: f64, refresh: Refresh) {
        self.stop().await;
        let (delay, ttl) = match retention {
            "long" => (self.times.long_delay, self.times.long_ttl),
            "short" => (self.times.short_delay, self.times.short_ttl),
            _ => return,
        };
        let mut state = lock(&self.state);
        state.real_dispatch = dispatched;
        state.last_dispatch = dispatched;
        state.delay = delay;
        state.ttl = ttl;
        state.refresh = Some(refresh);
        self.start(&mut state);
    }

    pub async fn waiting(&self, value: bool) {
        {
            let mut state = lock(&self.state);
            state.waiting = value;
            if value {
                self.start(&mut state);
                return;
            }
        }
        self.cancel().await;
    }

    fn start(&self, state: &mut State) {
        let idle = state.task.as_ref().is_none_or(JoinHandle::is_finished);
        if state.waiting && state.refresh.is_some() && idle {
            let (shared, clock, sleep) = (self.state.clone(), self.clock.clone(), self.sleep.clone());
            state.task = Some(tokio::spawn(run(shared, clock, sleep, self.times.max_age)));
        }
    }
}

impl Drop for CacheWarmer {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.state).task.take() {
            task.abort();
        }
    }
}

async fn run(state: Arc<Mutex<State>>, clock: Clock, sleep: Sleep, max_age: f64) {
    loop {
        let wait = {
            let mut state = lock(&state);
            if !state.waiting || state.refresh.is_none() {
                return;
            }
            let now = clock();
            let deadline = state.real_dispatch + max_age;
            let next = state.last_dispatch + state.delay;
            if next >= deadline || now >= deadline || now >= state.last_dispatch + state.ttl {
                state.refresh = None;
                return;
            }
            (next - now).max(0.0)
        };
        sleep(wait).await;
        let refresh = {
            let mut state = lock(&state);
            let Some(refresh) = state.refresh.clone().filter(|_| state.waiting) else { return };
            let now = clock();
            if now >= state.real_dispatch + max_age || now >= state.last_dispatch + state.ttl {
                state.refresh = None;
                return;
            }
            state.last_dispatch = now;
            refresh
        };
        // A panicking refresh is a failure like any other: it disarms the warmer.
        let hit = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(refresh())).await.unwrap_or(false);
        if !hit {
            lock(&state).refresh = None;
            return;
        }
    }
}

/// Real time.
impl Default for CacheWarmer {
    fn default() -> Self {
        let start = std::time::Instant::now();
        Self::new(
            WarmerTimes::default(),
            Arc::new(move || start.elapsed().as_secs_f64()),
            Arc::new(|seconds| Box::pin(tokio::time::sleep(Duration::from_secs_f64(seconds)))),
        )
    }
}
