//! Prepare a local WebRTC offer without creating an unowned provider call.
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tokio::{
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};

/// The manager supplies the selected local peer implementation.
#[async_trait]
pub trait WarmPeer: Send + Sync {
    async fn offer(&self) -> Result<String, String>;
    async fn close(&self);
    /// The peer itself, for the call that takes it.
    fn into_peer(self: Arc<Self>) -> Box<dyn super::media::Peer>;
}
/// Minimal manager boundary: settings and active-call state only.
pub trait WarmHost: Send + Sync {
    fn settings(&self) -> WarmSettings;
    fn call_active(&self) -> bool;
    fn make_peer(&self) -> Result<Arc<dyn WarmPeer>, String>;
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WarmSettings {
    pub enabled: bool,
    pub live_mode: bool,
    pub live_warm: bool,
}

/// One-item prepared-peer pool; the Manager takes ownership with `take`.
pub struct WarmPeerPool {
    host: Arc<dyn WarmHost>,
    interval: std::time::Duration,
    ready: Arc<Mutex<Option<(Arc<dyn WarmPeer>, String)>>>,
    preparing: Mutex<Option<JoinHandle<()>>>,
}
impl WarmPeerPool {
    pub fn new(host: Arc<dyn WarmHost>) -> Self {
        Self::with_interval(host, std::time::Duration::from_millis(250))
    }
    pub fn with_interval(host: Arc<dyn WarmHost>, interval: std::time::Duration) -> Self {
        Self { host, interval, ready: Arc::new(Mutex::new(None)), preparing: Mutex::new(None) }
    }
    pub fn take(&self) -> Option<(Arc<dyn WarmPeer>, String)> {
        lock(&self.ready).take()
    }
    pub fn is_ready(&self) -> bool {
        lock(&self.ready).is_some()
    }
    async fn prepare(host: Arc<dyn WarmHost>, ready: Arc<Mutex<Option<(Arc<dyn WarmPeer>, String)>>>) {
        let peer = match host.make_peer() {
            Ok(p) => p,
            Err(_) => return,
        };
        match peer.offer().await {
            Ok(offer) => {
                *lock(&ready) = Some((peer, offer));
            }
            Err(_) => peer.close().await,
        }
    }
    async fn clear(&self) {
        let task = lock(&self.preparing).take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        if let Some((peer, _)) = self.take() {
            peer.close().await;
        }
    }
    /// Poll settings and call state, preparing at most one peer per idle period.
    pub async fn run(&self) {
        let mut attempted = false;
        let mut tick = interval(self.interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Python's first poll occurs immediately; interval's initial tick has that same behavior.
        loop {
            tick.tick().await;
            let settings = self.host.settings();
            let enabled = settings.enabled && settings.live_mode && settings.live_warm;
            let active = self.host.call_active();
            if !enabled {
                attempted = false;
                self.clear().await;
            } else if !active && !self.is_ready() && !attempted {
                attempted = true;
                let host = Arc::clone(&self.host);
                let ready = Arc::clone(&self.ready);
                *lock(&self.preparing) = Some(tokio::spawn(async move {
                    Self::prepare(host, ready).await;
                }));
            } else if active {
                attempted = false;
            }
        }
    }
}
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct FakePeer(Arc<AtomicUsize>);
    #[async_trait]
    impl WarmPeer for FakePeer {
        async fn offer(&self) -> Result<String, String> {
            Ok("v=0 fake offer".into())
        }
        async fn close(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn into_peer(self: Arc<Self>) -> Box<dyn super::super::media::Peer> {
            unreachable!("not taken by a call")
        }
    }
    struct FakeHost(Arc<AtomicUsize>);
    impl WarmHost for FakeHost {
        fn settings(&self) -> WarmSettings {
            WarmSettings { enabled: true, live_mode: true, live_warm: true }
        }
        fn call_active(&self) -> bool {
            false
        }
        fn make_peer(&self) -> Result<Arc<dyn WarmPeer>, String> {
            Ok(Arc::new(FakePeer(self.0.clone())))
        }
    }
    #[tokio::test]
    async fn prepared_offer_is_taken_once_and_not_closed_until_caller_closes() {
        let closed = Arc::new(AtomicUsize::new(0));
        let host = Arc::new(FakeHost(closed.clone()));
        let pool = WarmPeerPool::with_interval(host, std::time::Duration::from_millis(1));
        WarmPeerPool::prepare(Arc::new(FakeHost(closed.clone())), Arc::clone(&pool.ready)).await;
        assert!(pool.is_ready());
        let (peer, offer) = pool.take().expect("test prepared peer");
        assert_eq!(offer, "v=0 fake offer");
        assert!(pool.take().is_none());
        assert_eq!(closed.load(Ordering::SeqCst), 0);
        peer.close().await;
        assert_eq!(closed.load(Ordering::SeqCst), 1);
    }
}
