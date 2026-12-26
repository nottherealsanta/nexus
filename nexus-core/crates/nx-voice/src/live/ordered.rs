//! Background work that must happen in the order it was asked for. Python starts such work as asyncio tasks, which run
//! first come, first served; tokio tasks started one after another do not.
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock, PoisonError};

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Default)]
pub struct Ordered {
    jobs: OnceLock<mpsc::UnboundedSender<Job>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Ordered {
    /// Run `job` after everything pushed before it.
    pub fn push(&self, job: impl Future<Output = ()> + Send + 'static) {
        let jobs = self.jobs.get_or_init(|| {
            let (sender, mut receiver) = mpsc::unbounded_channel::<Job>();
            let task = tokio::spawn(async move {
                while let Some(job) = receiver.recv().await {
                    job.await;
                }
            });
            *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
            sender
        });
        let _ = jobs.send(Box::pin(job));
    }

    /// Wait for what was pushed so far.
    pub async fn flush(&self) {
        if self.jobs.get().is_some() {
            let (done, waited) = oneshot::channel();
            self.push(async move {
                let _ = done.send(());
            });
            let _ = waited.await;
        }
    }

    /// Drop the running job and everything behind it.
    pub fn abort(&self) {
        if let Some(task) = self.task.lock().unwrap_or_else(PoisonError::into_inner).take() {
            task.abort();
        }
    }
}

impl Drop for Ordered {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn jobs_keep_their_order_and_flush_waits_for_them() {
        let (queue, seen) = (Ordered::default(), Arc::new(Mutex::new(Vec::new())));
        queue.flush().await;
        for n in 0..500 {
            let seen = seen.clone();
            queue.push(async move {
                tokio::task::yield_now().await;
                seen.lock().unwrap().push(n);
            });
        }
        queue.flush().await;
        assert_eq!(*seen.lock().unwrap(), (0..500).collect::<Vec<_>>());
        queue.abort();
        queue.push(async {});
        queue.flush().await; // an ended queue does not hang its caller
    }
}
