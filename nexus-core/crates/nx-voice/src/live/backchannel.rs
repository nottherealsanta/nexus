//! Manager backchannel detection client for the local ONNX sidecar worker.
use serde_json::{Value, json};
use std::{
    process::{Command as StdCommand, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHUNK_SAMPLES: usize = 640;
pub const BACKCHANNEL_THRESHOLD: f32 = 0.5;
pub const BACKCHANNEL_MAX_OVERLAP_S: f32 = 1.2;
pub const BACKCHANNEL_SPAWN_TIMEOUT: Duration = Duration::from_secs(60);
pub const BACKCHANNEL_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_SAMPLES: usize = 960_000;
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub struct BackchannelDecision {
    pub backchannel: Option<f32>,
    pub floor: Option<f32>,
    pub vad: Option<f32>,
}
impl BackchannelDecision {
    pub fn is_backchannel(&self) -> bool {
        self.backchannel.zip(self.floor).is_some_and(|(b, f)| b >= BACKCHANNEL_THRESHOLD && b > f)
    }
    pub fn is_floor(&self) -> bool {
        self.floor.zip(self.backchannel).is_some_and(|(f, b)| f >= BACKCHANNEL_THRESHOLD && f > b)
    }
}
#[derive(Debug)]
pub struct WorkerError(pub String);
impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for WorkerError {}

struct Worker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Worker {
    async fn spawn(mut command: StdCommand, wait: Duration) -> Result<Self, WorkerError> {
        command.env("NEXUS_SIDECAR_PARENT_PID", std::process::id().to_string());
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut command = Command::from(command);
        command.kill_on_drop(true);
        let mut child = command.spawn().map_err(|e| WorkerError(format!("cannot start voice worker: {e}")))?;
        let input = child.stdin.take().ok_or_else(|| WorkerError("voice worker stdin unavailable".into()))?;
        let output = child.stdout.take().ok_or_else(|| WorkerError("voice worker stdout unavailable".into()))?;
        let mut worker = Self { child, input, output: BufReader::new(output) };
        let ready = timeout(wait, read_json(&mut worker.output))
            .await
            .map_err(|_| WorkerError("backchannel worker did not respond in time".into()))??;
        if ready.get("ready").and_then(Value::as_bool) != Some(true) {
            return Err(remote_error(&ready, "voice worker did not become ready"));
        }
        Ok(worker)
    }
    async fn stop(&mut self) {
        let _ = self.input.shutdown().await;
        if timeout(STOP_TIMEOUT, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
    }
}
async fn read_json(reader: &mut BufReader<ChildStdout>) -> Result<Value, WorkerError> {
    let mut line = Vec::new();
    let n = (&mut *reader)
        .take(1 << 20)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| WorkerError(format!("voice worker read failed: {e}")))?;
    if n == 0 {
        return Err(WorkerError("voice worker exited before replying".into()));
    }
    serde_json::from_slice(&line).map_err(|e| WorkerError(format!("invalid voice worker JSON: {e}")))
}
fn remote_error(value: &Value, fallback: &str) -> WorkerError {
    WorkerError(format!(
        "{}: {}",
        value.get("error").and_then(Value::as_str).unwrap_or("worker_error"),
        value.get("message").and_then(Value::as_str).unwrap_or(fallback)
    ))
}
fn decode_probability(value: &Value, key: &str) -> Result<Option<f32>, WorkerError> {
    let item = value.get(key).ok_or_else(|| WorkerError(format!("backchannel reply missing {key}")))?;
    if item.is_null() {
        Ok(None)
    } else {
        item.as_f64().map(|n| Some(n as f32)).ok_or_else(|| WorkerError(format!("backchannel reply has invalid {key}")))
    }
}
async fn write_request(worker: &mut Worker, samples: &[f32], bot_state: &[f32; 8]) -> Result<(), WorkerError> {
    let head = json!({"samples": samples.len(), "bot_state": bot_state});
    let mut line =
        serde_json::to_vec(&head).map_err(|e| WorkerError(format!("cannot encode backchannel request: {e}")))?;
    line.push(b'\n');
    let mut payload = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        payload.extend_from_slice(&sample.to_le_bytes());
    }
    worker.input.write_all(&line).await.map_err(|e| WorkerError(format!("backchannel worker write failed: {e}")))?;
    worker
        .input
        .write_all(&payload)
        .await
        .map_err(|e| WorkerError(format!("backchannel worker audio write failed: {e}")))?;
    worker.input.flush().await.map_err(|e| WorkerError(format!("backchannel worker flush failed: {e}")))
}
async fn request(
    worker: &mut Worker,
    samples: &[f32],
    bot_state: &[f32; 8],
) -> Result<BackchannelDecision, WorkerError> {
    write_request(worker, samples, bot_state).await?;
    let mut result = None;
    loop {
        let value = read_json(&mut worker.output).await?;
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            break;
        }
        if value.get("error").is_some() {
            return Err(remote_error(&value, "backchannel worker request failed"));
        }
        if result.is_some() {
            return Err(WorkerError("multiple backchannel replies for one request".into()));
        }
        result = Some(BackchannelDecision {
            backchannel: decode_probability(&value, "backchannel")?,
            floor: decode_probability(&value, "floor")?,
            vad: decode_probability(&value, "vad")?,
        });
    }
    result.ok_or_else(|| WorkerError("backchannel worker omitted its decision".into()))
}
async fn reset_request(worker: &mut Worker) -> Result<(), WorkerError> {
    worker
        .input
        .write_all(b"{\"reset\":true}\n")
        .await
        .map_err(|e| WorkerError(format!("backchannel worker reset write failed: {e}")))?;
    worker.input.flush().await.map_err(|e| WorkerError(format!("backchannel worker reset flush failed: {e}")))?;
    let mut reset = false;
    loop {
        let value = read_json(&mut worker.output).await?;
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            break;
        }
        if value.get("error").is_some() {
            return Err(remote_error(&value, "backchannel worker reset failed"));
        }
        reset |= value.get("reset").and_then(Value::as_bool) == Some(true);
    }
    if reset { Ok(()) } else { Err(WorkerError("backchannel worker did not acknowledge reset".into())) }
}

/// Streaming detector. `Command` is injected so callers can select the sidecar executable.
pub struct BackchannelModel {
    worker: Option<Worker>,
    latest: Option<BackchannelDecision>,
    spawn_timeout: Duration,
    request_timeout: Duration,
}
impl BackchannelModel {
    pub async fn spawn(command: StdCommand) -> Result<Self, WorkerError> {
        Self::spawn_with_timeouts(command, BACKCHANNEL_SPAWN_TIMEOUT, BACKCHANNEL_REQUEST_TIMEOUT).await
    }
    pub async fn spawn_with_timeouts(
        command: StdCommand,
        spawn_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, WorkerError> {
        Ok(Self {
            worker: Some(Worker::spawn(command, spawn_timeout).await?),
            latest: None,
            spawn_timeout,
            request_timeout,
        })
    }
    pub async fn restart(&mut self, command: StdCommand) -> Result<(), WorkerError> {
        self.worker = Some(Worker::spawn(command, self.spawn_timeout).await?);
        self.latest = None;
        Ok(())
    }
    pub async fn close(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.stop().await;
        }
    }
    fn take_worker(&mut self) -> Result<Worker, WorkerError> {
        let mut worker = self.worker.take().ok_or_else(|| WorkerError("backchannel worker is not running".into()))?;
        if worker.child.try_wait().map_err(|e| WorkerError(format!("voice worker status failed: {e}")))?.is_some() {
            return Err(WorkerError("backchannel worker is not running".into()));
        }
        Ok(worker)
    }
    pub async fn reset(&mut self) -> Result<(), WorkerError> {
        let mut worker = self.take_worker()?;
        let request_timeout = self.request_timeout;
        let result = timeout(request_timeout, reset_request(&mut worker)).await;
        match result {
            Err(_) => Err(WorkerError("backchannel worker did not respond in time".into())),
            Ok(Err(error)) => Err(error),
            Ok(Ok(())) => {
                self.worker = Some(worker);
                self.latest = None;
                Ok(())
            }
        }
    }
    pub async fn feed(
        &mut self,
        samples: &[f32],
        bot_state: [f32; 8],
    ) -> Result<Option<BackchannelDecision>, WorkerError> {
        if samples.is_empty() {
            return Ok(self.latest.clone());
        }
        if samples.len() > MAX_SAMPLES {
            return Err(WorkerError("invalid sample count".into()));
        }
        let mut worker = self.take_worker()?;
        let samples = samples.to_vec();
        let request_timeout = self.request_timeout;
        let result = timeout(request_timeout, request(&mut worker, &samples, &bot_state)).await;
        match result {
            Err(_) => Err(WorkerError("backchannel worker did not respond in time".into())),
            Ok(Err(error)) => Err(error),
            Ok(Ok(decision)) => {
                self.worker = Some(worker);
                if decision.backchannel.is_some() {
                    self.latest = Some(decision);
                }
                Ok(self.latest.clone())
            }
        }
    }
}

const WORDS: &[&str] = &[
    "mm", "mhm", "mmhm", "mmhmm", "uhhuh", "yeah", "yea", "yep", "yup", "yes", "okay", "ok", "sure", "right",
    "alright", "exactly", "gotcha", "cool", "nice", "great", "hm", "hmm", "oh",
];
const PHRASES: &[&str] =
    &["mm hm", "mm hmm", "uh huh", "got it", "i see", "sounds good", "thank you", "thanks", "all right"];
/// Short word-list fallback for STT text of an overlapping utterance.
pub fn is_backchannel_text(text: &str) -> bool {
    let cleaned: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_lowercase() || c.is_ascii_whitespace() || c == '\'' { c } else { ' ' })
        .collect();
    let normalized = cleaned.replace('\'', "");
    let words: Vec<&str> = normalized.split_whitespace().collect();
    if words.is_empty() || words.len() > 4 {
        return false;
    }
    let joined = words.join(" ");
    PHRASES.contains(&joined.as_str())
        || WORDS.contains(&joined.replace(' ', "").as_str())
        || words.iter().all(|word| WORDS.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake() -> StdCommand {
        let mut command = StdCommand::new("python3");
        command.args(["-u", "-c", "import sys,json; print('{\"ready\":true}',flush=True); f=sys.stdin.buffer; o=sys.stdout.buffer\nwhile True:\n l=f.readline()\n if not l: break\n r=json.loads(l)\n if r.get('reset'): o.write(b'{\"reset\":true}\\n{\"done\":true}\\n'); o.flush(); continue\n f.read(r['samples']*4); o.write(b'{\"backchannel\":0.8,\"floor\":0.1,\"vad\":0.9}\\n{\"done\":true}\\n'); o.flush()"]);
        command
    }
    #[tokio::test]
    async fn fake_worker_decision_and_word_fallback() {
        let mut model = BackchannelModel::spawn(fake()).await.unwrap();
        let result = model.feed(&[0.0; CHUNK_SAMPLES], [0.0; 8]).await.unwrap().unwrap();
        assert!(result.is_backchannel());
        model.reset().await.unwrap();
        assert!(is_backchannel_text("right!"));
        assert!(!is_backchannel_text("please do that now"));
        model.close().await;
    }
    #[tokio::test]
    async fn timeout_kills_the_worker_and_next_feed_is_unavailable() {
        let mut command = StdCommand::new("python3");
        command.args([
            "-u",
            "-c",
            "import sys,time; print('{\"ready\":true}',flush=True); sys.stdin.buffer.readline(); time.sleep(30)",
        ]);
        let mut model =
            BackchannelModel::spawn_with_timeouts(command, Duration::from_millis(500), Duration::from_millis(50))
                .await
                .unwrap();
        let error = model.feed(&[0.0; CHUNK_SAMPLES], [0.0; 8]).await.err().unwrap();
        assert!(error.0.contains("did not respond in time"), "{}", error.0);
        assert!(model.feed(&[0.0; CHUNK_SAMPLES], [0.0; 8]).await.is_err());
    }
    #[tokio::test]
    async fn crash_is_reported() {
        let mut command = StdCommand::new("python3");
        command.args([
            "-u",
            "-c",
            "import sys; print('{\"ready\":true}',flush=True); sys.stdin.buffer.readline(); sys.exit(1)",
        ]);
        let mut model = BackchannelModel::spawn(command).await.unwrap();
        let error = model.feed(&[0.0; CHUNK_SAMPLES], [0.0; 8]).await.err().unwrap();
        assert!(error.0.contains("exited"), "{}", error.0);
    }
}
