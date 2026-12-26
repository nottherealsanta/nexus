//! `Store`: the writer connection, its FIFO writer thread, the reader pool and the WAL checkpointer
//! (`storeio.py`).
//!
//! * [`Store::db`] locks the writer connection for a synchronous caller (re-entrant).
//! * [`Store::w`] runs a closure on the writer thread, in call order, under one lock hold.
//! * [`Store::steps`] runs on the writer thread without holding the lock across the job.
//! * [`Store::r`] runs a closure in a read-only snapshot on one of four reader threads.
//! * [`Store::peek`] reads without waiting for the writer: contended, it reads the last commit.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{ReentrantMutex, ReentrantMutexGuard};
use rusqlite::{Connection, OpenFlags};
use tokio::sync::oneshot;

use crate::db::{Db, Shared, database_lock, drain, lock, prepare_database, sibling};
use crate::error::{Error, Result};

pub const READERS: usize = 4;

type Job = Box<dyn FnOnce(&mut Option<Db>) + Send>;

pub(crate) struct Inner {
    db: ReentrantMutex<Db>,
    path: PathBuf,
    generation: String,
    shared: Arc<Shared>,
    backup: Option<PathBuf>,
    writer: Mutex<Option<Sender<Job>>>,
    readers: Mutex<Option<Sender<Job>>>,
    side: Mutex<Option<Db>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    checkpointer: Mutex<Option<Sender<()>>>,
    database_lock: Mutex<Option<File>>,
}

/// A handle to one open database; clones share it.
#[derive(Clone)]
pub struct Store(Arc<Inner>);

fn closed() -> Error {
    Error::Store("the store is closed".into())
}

fn open_reader(path: &Path, generation: &str, shared: &Arc<Shared>) -> Result<Db> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    drain(&conn, "pragma query_only = on")?;
    Ok(Db::new(conn, path.to_path_buf(), generation.to_owned(), shared.clone()))
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>> {
    Ok(std::thread::Builder::new().name(name.into()).spawn(f)?)
}

/// Run queued jobs until the queue closes. A panicking job drops its reply and the thread goes on.
fn work(queue: &Mutex<Receiver<Job>>) {
    let mut reader = None;
    loop {
        let Ok(job) = lock(queue).recv() else { return };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut reader))).is_err() {
            tracing::error!("a store job panicked");
        }
    }
}

impl Store {
    /// Open (creating or migrating) the database at `path`. Blocks: call it off the async threads.
    pub fn open(path: impl Into<PathBuf>) -> Result<Store> {
        Self::open_with(path.into(), false)
    }

    /// `<home>/nexus.db`.
    pub fn open_home() -> Result<Store> {
        let home = nx_base::paths::home().map_err(|e| Error::Store(e.to_string()))?;
        Self::open(home.join("nexus.db"))
    }

    /// `locked`: the caller already holds the database lock (offline maintenance).
    pub(crate) fn open_with(path: PathBuf, locked: bool) -> Result<Store> {
        let path = std::path::absolute(path)?;
        if let Some(parent) = path.parent() {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
        let held = if locked { None } else { Some(database_lock(&path, false)?) };
        let backup = prepare_database(&path)?;
        let shared = Arc::new(Shared::default());
        let mut db = Db::new(Connection::open(&path)?, path.clone(), String::new(), shared.clone());
        db.initialize()?;
        let generation = db.generation.clone();

        let (writer, writes) = channel::<Job>();
        let (readers, reads) = channel::<Job>();
        let writes = Mutex::new(writes);
        let reads = Arc::new(Mutex::new(reads));
        let mut threads = vec![spawn("store-writer", move || work(&writes))?];
        for i in 0..READERS {
            let reads = reads.clone();
            threads.push(spawn(&format!("store-reader-{i}"), move || work(&reads))?);
        }
        let (stop, stopped) = channel();
        let (checkpoint_path, control) = (path.clone(), shared.clone());
        threads.push(spawn("store-checkpoint", move || checkpoint(&checkpoint_path, &control, &stopped))?);

        Ok(Store(Arc::new(Inner {
            db: ReentrantMutex::new(db),
            path,
            generation,
            shared,
            backup,
            writer: Mutex::new(Some(writer)),
            readers: Mutex::new(Some(readers)),
            side: Mutex::new(None),
            threads: Mutex::new(threads),
            checkpointer: Mutex::new(Some(stop)),
            database_lock: Mutex::new(held),
        })))
    }

    /// Lock the writer connection. Do not hold the guard across an await.
    pub fn db(&self) -> ReentrantMutexGuard<'_, Db> {
        self.0.db.lock()
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Where an old database of another schema version was kept when this one was opened.
    pub fn backup(&self) -> Option<&Path> {
        self.0.backup.as_deref()
    }

    pub fn log_generation(&self) -> &str {
        &self.0.generation
    }

    /// Whether a session's events are excluded from the default stream. Never waits for the database.
    pub fn is_hidden(&self, session_id: Option<&str>) -> bool {
        session_id.is_some_and(|id| lock(&self.0.shared.hidden).contains(id))
    }

    /// Keep events `start..=end` alive for an in-flight replay or export; pins are in memory only.
    pub fn pin_events(&self, start: i64, end: i64) -> u64 {
        let mut pins = lock(&self.0.shared.pins);
        pins.next += 1;
        let token = pins.next;
        pins.ranges.insert(token, (start, end));
        token
    }

    pub fn unpin_events(&self, token: u64) {
        lock(&self.0.shared.pins).ranges.remove(&token);
    }

    pub fn pinned_count(&self) -> usize {
        lock(&self.0.shared.pins).ranges.len()
    }

    /// Maintenance is idle (threshold bytes) or busy (`None`): the checkpointer truncates a WAL above it.
    pub fn set_wal_truncate(&self, threshold: Option<u64>) {
        lock(&self.0.shared.checkpoint).truncate_above = threshold;
    }

    fn submit<T: Send + 'static>(
        queue: &Mutex<Option<Sender<Job>>>,
        job: impl FnOnce(&mut Option<Db>) -> Result<T> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        let (reply, result) = oneshot::channel();
        let job: Job = Box::new(move |reader| {
            // A caller that gave up does not drop the queued write: it has run by now.
            let _ = reply.send(job(reader));
        });
        lock(queue).as_ref().ok_or_else(closed)?.send(job).map_err(|_| closed())?;
        Ok(result)
    }

    async fn wait<T>(result: oneshot::Receiver<Result<T>>) -> Result<T> {
        result.await.unwrap_or_else(|_| Err(Error::Store("a store job failed".into())))
    }

    /// Run `f` on the writer thread. The job is queued when this is first polled and then runs even if the
    /// caller is dropped.
    pub async fn w<T: Send + 'static>(&self, f: impl FnOnce(&Db) -> Result<T> + Send + 'static) -> Result<T> {
        let store = self.clone();
        Self::wait(Self::submit(&self.0.writer, move |_| f(&store.db()))?).await
    }

    /// Like [`Store::w`] without one lock hold, so each store call in it is its own unit and a long job
    /// (a retention pass) does not hold synchronous callers for all of it.
    pub async fn steps<T: Send + 'static>(&self, f: impl FnOnce(&Store) -> Result<T> + Send + 'static) -> Result<T> {
        let store = self.clone();
        Self::wait(Self::submit(&self.0.writer, move |_| f(&store))?).await
    }

    fn read_job<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> Result<T> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        let (path, generation, shared) = (self.0.path.clone(), self.0.generation.clone(), self.0.shared.clone());
        Self::submit(&self.0.readers, move |slot| {
            if slot.is_none() {
                *slot = Some(open_reader(&path, &generation, &shared)?);
            }
            let db = slot.as_ref().ok_or_else(closed)?;
            db.read_transaction(|| f(db)) // one snapshot for the whole call
        })
    }

    /// Run a read in a snapshot on a reader thread. A closure that writes fails.
    pub async fn r<T: Send + 'static>(&self, f: impl FnOnce(&Db) -> Result<T> + Send + 'static) -> Result<T> {
        Self::wait(self.read_job(f)?).await
    }

    /// `r` for a synchronous caller. It waits on this thread, so async code should use [`Store::r`].
    pub fn read_blocking<T: Send + 'static>(&self, f: impl FnOnce(&Db) -> Result<T> + Send + 'static) -> Result<T> {
        let (reply, result) = channel();
        // `blocking_recv` on the job's own channel would panic inside an async runtime.
        drop(self.read_job(move |db| {
            let _ = reply.send(f(db));
            Ok(())
        })?);
        result.recv().unwrap_or_else(|_| Err(Error::Store("a store job failed".into())))
    }

    /// A quick synchronous read that never waits for the writer: uncontended (or re-entered on this thread) it
    /// reads on the write connection, otherwise the last commit on a side reader.
    pub fn peek<T>(&self, f: impl Fn(&Db) -> Result<T>) -> Result<T> {
        if let Some(db) = self.0.db.try_lock() {
            return f(&db);
        }
        let mut side = lock(&self.0.side);
        if side.is_none() {
            *side = Some(open_reader(&self.0.path, &self.0.generation, &self.0.shared)?);
        }
        let db = side.as_ref().ok_or_else(closed)?;
        db.read_transaction(|| f(db))
    }

    /// Finish queued work, stop the threads and release the database lock. Later jobs are refused.
    pub fn close(&self) {
        lock(&self.0.writer).take();
        lock(&self.0.readers).take();
        lock(&self.0.checkpointer).take();
        let me = std::thread::current().id();
        for thread in lock(&self.0.threads).drain(..) {
            if thread.thread().id() != me && thread.join().is_err() {
                tracing::error!("a store thread panicked");
            }
        }
        lock(&self.0.side).take();
        lock(&self.0.database_lock).take();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Closing the queues lets the threads end; the checkpointer truncates the WAL on its way out.
        lock(&self.writer).take();
        lock(&self.readers).take();
        lock(&self.checkpointer).take();
    }
}

/// SQLite's automatic checkpoint runs inside whichever commit crosses the threshold, so this thread runs a
/// PASSIVE checkpoint every second instead: it never waits for readers or blocks the writer.
fn checkpoint(path: &Path, shared: &Shared, stop: &Receiver<()>) {
    let Ok(conn) = Connection::open(path) else { return };
    // A TRUNCATE waits at most ~50 ms, else is skipped.
    if conn.busy_timeout(Duration::from_millis(50)).is_err() {
        return;
    }
    while stop.recv_timeout(Duration::from_secs(1)) == Err(RecvTimeoutError::Timeout) {
        let (limit, quiet) = {
            let control = lock(&shared.checkpoint);
            (control.truncate_above, control.quiet_until.is_some_and(|until| Instant::now() < until))
        };
        if quiet || drain(&conn, "pragma wal_checkpoint(passive)").is_err() {
            continue;
        }
        let wal = std::fs::metadata(sibling(path, "-wal")).map(|m| m.len()).unwrap_or(0);
        if limit.is_some_and(|limit| wal > limit) {
            // Skipped when busy; the next round tries again.
            let _ = drain(&conn, "pragma wal_checkpoint(truncate)");
        }
    }
    // Clean shutdown: leave an empty WAL (skipped if a reader or writer is still busy).
    let _ = drain(&conn, "pragma wal_checkpoint(truncate)");
}
