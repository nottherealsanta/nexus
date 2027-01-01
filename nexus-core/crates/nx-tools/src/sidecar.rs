//! The kernel host process: one per Core, started on first use, restarted on the next use after it dies.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use nx_types::ToolError;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub const STOPPED: &str = "the Python sidecar stopped unexpectedly; it is restarted on the next use";

type Waiting = Arc<Mutex<Option<HashMap<u64, mpsc::UnboundedSender<Value>>>>>;

struct Connection {
    input: mpsc::UnboundedSender<Value>,
    /// `None` once the process has gone.
    waiting: Waiting,
    generation: u64,
    _process: tokio::process::Child,
}

#[derive(Default)]
pub struct Host {
    /// The interpreter; `None` asks [`nx_base::sidecar::sidecar_python`].
    python: Option<PathBuf>,
    connection: Mutex<Option<Connection>>,
    ids: AtomicU64,
    generations: AtomicU64,
}

/// One request: replies and callbacks arrive on `messages`. Dropping it forgets the request.
pub struct Exchange {
    pub id: u64,
    pub input: mpsc::UnboundedSender<Value>,
    pub messages: mpsc::UnboundedReceiver<Value>,
    waiting: Waiting,
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if let Some(map) = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            map.remove(&self.id);
        }
    }
}

impl Host {
    pub fn new(python: Option<PathBuf>) -> Self {
        Self { python, ..Self::default() }
    }

    fn connect(&self) -> Result<Connection, ToolError> {
        let python = match &self.python {
            Some(python) => python.clone(),
            None => nx_base::sidecar::sidecar_python().map_err(ToolError)?,
        };
        let mut command = tokio::process::Command::new(&python);
        command
            .args(["-I", "-m", "nexus_sidecar.kernel"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        nx_base::spawn::close_inherited_descriptors(command.as_std_mut());
        let mut process = command
            .spawn()
            .map_err(|e| ToolError(format!("the Python sidecar could not start ({}): {e}", python.display())))?;
        let (Some(mut stdin), Some(stdout), Some(mut stderr)) =
            (process.stdin.take(), process.stdout.take(), process.stderr.take())
        else {
            return Err(ToolError::new("the Python sidecar could not start"));
        };
        let (input, mut lines) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(message) = lines.recv().await {
                let mut line = nx_base::json::dumps(&message);
                line.push(b'\n');
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let mut text = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut chunk).await {
                text.clear();
                text.extend_from_slice(&chunk[..n]);
                tracing::warn!("sidecar: {}", String::from_utf8_lossy(&text).trim_end());
            }
        });
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let readers = waiting.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                let Some(id) = message["id"].as_u64() else { continue };
                if let Some(map) = readers.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
                    && let Some(sender) = map.get(&id)
                {
                    let _ = sender.send(message);
                }
            }
            *readers.lock().unwrap_or_else(PoisonError::into_inner) = None;
        });
        Ok(Connection {
            input,
            waiting,
            generation: self.generations.fetch_add(1, Ordering::Relaxed) + 1,
            _process: process,
        })
    }

    /// The running process's generation, without starting one.
    pub fn running_generation(&self) -> Option<u64> {
        let guard = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        let connection = guard.as_ref()?;
        connection.waiting.lock().unwrap_or_else(PoisonError::into_inner).as_ref()?;
        Some(connection.generation)
    }

    /// The running process, starting one when needed. The generation changes on every restart.
    pub fn generation(&self) -> Result<u64, ToolError> {
        let mut guard = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        let alive = guard.as_ref().is_some_and(|c| c.waiting.lock().unwrap_or_else(PoisonError::into_inner).is_some());
        if !alive {
            *guard = None;
            *guard = Some(self.connect()?);
        }
        guard.as_ref().map(|c| c.generation).ok_or_else(|| ToolError::new(STOPPED))
    }

    /// Send `message` (an object; `id` is added) to the process of `generation`.
    pub fn send(&self, generation: u64, mut message: Value) -> Result<Exchange, ToolError> {
        let guard = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        let connection =
            guard.as_ref().filter(|c| c.generation == generation).ok_or_else(|| ToolError::new(STOPPED))?;
        let id = self.ids.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, messages) = mpsc::unbounded_channel();
        connection
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .ok_or_else(|| ToolError::new(STOPPED))?
            .insert(id, sender);
        message["id"] = id.into();
        connection.input.send(message).map_err(|_| ToolError::new(STOPPED))?;
        Ok(Exchange { id, input: connection.input.clone(), messages, waiting: connection.waiting.clone() })
    }

    /// Kill the process (shutdown).
    pub fn stop(&self) {
        *self.connection.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
