//! Manager turn detection client for the local ONNX sidecar worker.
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
pub const MAX_SAMPLES: usize = 960_000;
pub const TURN_SPAWN_TIMEOUT: Duration = Duration::from_secs(60);
pub const TURN_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    SpeechStarted { t: f64 },
    SpeechProgress { t: f64, audio: Vec<f32> },
    SpeechPaused { t: f64, audio: Vec<f32> },
    TurnEnded { t: f64, audio: Vec<f32>, p_complete: f64, reason: String },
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
            .map_err(|_| WorkerError("turn worker did not respond in time".into()))??;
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
    let code = value.get("error").and_then(Value::as_str).unwrap_or("worker_error");
    let message = value.get("message").and_then(Value::as_str).unwrap_or(fallback);
    WorkerError(format!("{code}: {message}"))
}
fn required_time(value: &Value) -> Result<f64, WorkerError> {
    value.get("t").and_then(Value::as_f64).ok_or_else(|| WorkerError("turn worker event missing numeric t".into()))
}
async fn read_audio(worker: &mut Worker, header: &Value) -> Result<Vec<f32>, WorkerError> {
    let n = header
        .get("samples")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n <= MAX_SAMPLES)
        .ok_or_else(|| WorkerError("invalid turn worker audio length".into()))?;
    let byte_len = n.checked_mul(4).ok_or_else(|| WorkerError("turn worker audio length overflow".into()))?;
    let mut bytes = vec![0; byte_len];
    worker
        .output
        .read_exact(&mut bytes)
        .await
        .map_err(|e| WorkerError(format!("turn worker audio read failed: {e}")))?;
    Ok(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
}
async fn parse_event(worker: &mut Worker, value: &Value) -> Result<TurnEvent, WorkerError> {
    let kind = value
        .get("event")
        .and_then(Value::as_str)
        .ok_or_else(|| WorkerError("turn worker event missing event name".into()))?;
    let t = required_time(value)?;
    match kind {
        "speech_started" => Ok(TurnEvent::SpeechStarted { t }),
        "speech_progress" => Ok(TurnEvent::SpeechProgress { t, audio: read_audio(worker, value).await? }),
        "speech_paused" => Ok(TurnEvent::SpeechPaused { t, audio: read_audio(worker, value).await? }),
        "turn_ended" => {
            let p_complete = value
                .get("p_complete")
                .and_then(Value::as_f64)
                .ok_or_else(|| WorkerError("turn-ended event missing p_complete".into()))?;
            let reason = value
                .get("reason")
                .and_then(Value::as_str)
                .ok_or_else(|| WorkerError("turn-ended event missing reason".into()))?
                .to_owned();
            Ok(TurnEvent::TurnEnded { t, audio: read_audio(worker, value).await?, p_complete, reason })
        }
        _ => Err(WorkerError(format!("unknown turn worker event {kind}"))),
    }
}
async fn write_request(worker: &mut Worker, header: Value, samples: &[f32]) -> Result<(), WorkerError> {
    let mut line = serde_json::to_vec(&header).map_err(|e| WorkerError(format!("cannot encode turn request: {e}")))?;
    line.push(b'\n');
    let mut payload = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        payload.extend_from_slice(&sample.to_le_bytes());
    }
    worker.input.write_all(&line).await.map_err(|e| WorkerError(format!("turn worker write failed: {e}")))?;
    worker.input.write_all(&payload).await.map_err(|e| WorkerError(format!("turn worker audio write failed: {e}")))?;
    worker.input.flush().await.map_err(|e| WorkerError(format!("turn worker flush failed: {e}")))
}
async fn exchange(
    worker: &mut Worker,
    header: Value,
    samples: &[f32],
) -> Result<(Vec<TurnEvent>, f32, bool), WorkerError> {
    write_request(worker, header, samples).await?;
    let mut events = Vec::new();
    loop {
        let value = read_json(&mut worker.output).await?;
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            let prob = value.get("speech_prob").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let in_speech = value.get("in_speech").and_then(Value::as_bool).unwrap_or(false);
            return Ok((events, prob, in_speech));
        }
        if value.get("error").is_some() {
            return Err(remote_error(&value, "turn worker request failed"));
        }
        events.push(parse_event(worker, &value).await?);
    }
}

/// Stateful turn detector. Supply the executable and arguments for the local sidecar;
/// startup waits for its model-loaded ready handshake. A failed worker can be restarted explicitly.
pub struct TurnDetector {
    worker: Option<Worker>,
    in_speech: bool,
    speech_prob: f32,
    spawn_timeout: Duration,
    request_timeout: Duration,
}
impl TurnDetector {
    pub async fn spawn(command: StdCommand) -> Result<Self, WorkerError> {
        Self::spawn_with_timeouts(command, TURN_SPAWN_TIMEOUT, TURN_REQUEST_TIMEOUT).await
    }
    pub async fn spawn_with_timeouts(
        command: StdCommand,
        spawn_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, WorkerError> {
        let worker = Worker::spawn(command, spawn_timeout).await?;
        Ok(Self { worker: Some(worker), in_speech: false, speech_prob: 0.0, spawn_timeout, request_timeout })
    }
    pub async fn restart(&mut self, command: StdCommand) -> Result<(), WorkerError> {
        let worker = Worker::spawn(command, self.spawn_timeout).await?;
        self.worker = Some(worker);
        self.in_speech = false;
        self.speech_prob = 0.0;
        Ok(())
    }
    pub async fn close(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.stop().await;
        }
    }
    pub fn in_speech(&self) -> bool {
        self.in_speech
    }
    pub fn speech_prob(&self) -> f32 {
        self.speech_prob
    }
    fn take_worker(&mut self) -> Result<Worker, WorkerError> {
        let mut worker = self.worker.take().ok_or_else(|| WorkerError("turn worker is not running".into()))?;
        if worker.child.try_wait().map_err(|e| WorkerError(format!("voice worker status failed: {e}")))?.is_some() {
            return Err(WorkerError("turn worker is not running".into()));
        }
        Ok(worker)
    }
    pub async fn feed(&mut self, samples: &[f32]) -> Result<Vec<TurnEvent>, WorkerError> {
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        if samples.len() > MAX_SAMPLES {
            return Err(WorkerError("invalid sample count".into()));
        }
        let mut worker = self.take_worker()?;
        let samples = samples.to_vec();
        let request_timeout = self.request_timeout;
        let result = timeout(request_timeout, exchange(&mut worker, json!({"samples": samples.len()}), &samples)).await;
        match result {
            Err(_) => Err(WorkerError("turn worker did not respond in time".into())),
            Ok(Err(error)) => Err(error),
            Ok(Ok((events, prob, in_speech))) => {
                self.worker = Some(worker);
                self.speech_prob = prob;
                self.in_speech = in_speech;
                Ok(events)
            }
        }
    }
    pub async fn reset(&mut self) -> Result<(), WorkerError> {
        let mut worker = self.take_worker()?;
        let request_timeout = self.request_timeout;
        let result = timeout(request_timeout, async {
            write_request(&mut worker, json!({"reset": true}), &[]).await?;
            let mut reset = false;
            loop {
                let value = read_json(&mut worker.output).await?;
                if value.get("done").and_then(Value::as_bool) == Some(true) {
                    let prob = value.get("speech_prob").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                    let in_speech = value.get("in_speech").and_then(Value::as_bool).unwrap_or(false);
                    if reset {
                        return Ok((prob, in_speech));
                    }
                    return Err(WorkerError("turn worker did not acknowledge reset".into()));
                }
                if value.get("error").is_some() {
                    return Err(remote_error(&value, "turn worker reset failed"));
                }
                reset |= value.get("reset").and_then(Value::as_bool) == Some(true);
            }
        })
        .await;
        match result {
            Err(_) => Err(WorkerError("turn worker did not respond in time".into())),
            Ok(Err(error)) => Err(error),
            Ok(Ok((prob, in_speech))) => {
                self.worker = Some(worker);
                self.speech_prob = prob;
                self.in_speech = in_speech;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake() -> StdCommand {
        let mut command = StdCommand::new("python3");
        command.args(["-u", "-c", "import sys,json,struct; print('{\"ready\":true}',flush=True); f=sys.stdin.buffer; o=sys.stdout.buffer\nwhile True:\n l=f.readline()\n if not l: break\n r=json.loads(l)\n if r.get('reset'): o.write(b'{\"reset\":true}\\n{\"done\":true}\\n'); o.flush(); continue\n f.read(r['samples']*4); o.write(b'{\"event\":\"speech_started\",\"t\":0.32}\\n{\"done\":true}\\n'); o.flush()"]);
        command
    }
    #[tokio::test]
    async fn fake_worker_ready_feed_and_reset() {
        let mut detector = TurnDetector::spawn(fake()).await.unwrap();
        assert_eq!(detector.feed(&[0.0, 0.1]).await.unwrap(), vec![TurnEvent::SpeechStarted { t: 0.32 }]);
        detector.reset().await.unwrap();
        detector.close().await;
    }
    #[tokio::test]
    async fn timeout_kills_the_worker_and_next_feed_is_unavailable() {
        let mut command = StdCommand::new("python3");
        command.args([
            "-u",
            "-c",
            "import sys,time; print('{\"ready\":true}',flush=True); sys.stdin.buffer.readline(); time.sleep(30)",
        ]);
        let mut detector =
            TurnDetector::spawn_with_timeouts(command, Duration::from_millis(500), Duration::from_millis(50))
                .await
                .unwrap();
        let error = detector.feed(&[0.0]).await.err().unwrap();
        assert!(error.0.contains("did not respond in time"), "{}", error.0);
        assert!(detector.feed(&[0.0]).await.is_err());
    }
    #[tokio::test]
    async fn crash_is_reported() {
        let mut command = StdCommand::new("python3");
        command.args([
            "-u",
            "-c",
            "import sys; print('{\"ready\":true}',flush=True); sys.stdin.buffer.readline(); sys.exit(1)",
        ]);
        let mut detector = TurnDetector::spawn(command).await.unwrap();
        let error = detector.feed(&[0.0]).await.err().unwrap();
        assert!(error.0.contains("exited"), "{}", error.0);
    }
}
