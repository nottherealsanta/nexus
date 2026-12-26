//! Manager turn detection client for the local ONNX sidecar worker.
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
};

pub const SAMPLE_RATE: u32 = 16_000;
pub const MAX_SAMPLES: usize = 960_000;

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
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for WorkerError {}

struct Process { child: Child, input: ChildStdin, output: BufReader<ChildStdout> }
impl Process {
    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Drop for Process { fn drop(&mut self) { self.stop(); } }
struct Worker { process: Arc<Mutex<Process>> }
impl Worker {
    async fn spawn(mut command: Command) -> Result<Self, WorkerError> {
        let process = tokio::task::spawn_blocking(move || {
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            let mut child = command.spawn().map_err(|e| WorkerError(format!("cannot start voice worker: {e}")))?;
            let input = child.stdin.take().ok_or_else(|| WorkerError("voice worker stdin unavailable".into()))?;
            let output = child.stdout.take().ok_or_else(|| WorkerError("voice worker stdout unavailable".into()))?;
            let mut process = Process { child, input, output: BufReader::new(output) };
            let ready = read_json(&mut process.output)?;
            if ready.get("ready").and_then(Value::as_bool) != Some(true) {
                return Err(remote_error(&ready, "voice worker did not become ready"));
            }
            Ok(process)
        }).await.map_err(|e| WorkerError(format!("voice worker startup task failed: {e}")))??;
        Ok(Self { process: Arc::new(Mutex::new(process)) })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        match self.process.lock() { Ok(mut process) => process.stop(), Err(poisoned) => poisoned.into_inner().stop() }
    }
}
fn read_json(reader: &mut impl BufRead) -> Result<Value, WorkerError> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).map_err(|e| WorkerError(format!("voice worker read failed: {e}")))?;
    if n == 0 { return Err(WorkerError("voice worker exited before replying".into())); }
    serde_json::from_str(&line).map_err(|e| WorkerError(format!("invalid voice worker JSON: {e}")))
}
fn remote_error(value: &Value, fallback: &str) -> WorkerError {
    let code = value.get("error").and_then(Value::as_str).unwrap_or("worker_error");
    let message = value.get("message").and_then(Value::as_str).unwrap_or(fallback);
    WorkerError(format!("{code}: {message}"))
}
fn required_time(value: &Value) -> Result<f64, WorkerError> {
    value.get("t").and_then(Value::as_f64).ok_or_else(|| WorkerError("turn worker event missing numeric t".into()))
}
fn read_audio(process: &mut Process, header: &Value) -> Result<Vec<f32>, WorkerError> {
    let n = header.get("samples").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n <= MAX_SAMPLES).ok_or_else(|| WorkerError("invalid turn worker audio length".into()))?;
    let byte_len = n.checked_mul(4).ok_or_else(|| WorkerError("turn worker audio length overflow".into()))?;
    let mut bytes = vec![0; byte_len];
    process.output.read_exact(&mut bytes).map_err(|e| WorkerError(format!("turn worker audio read failed: {e}")))?;
    Ok(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
}
fn parse_event(process: &mut Process, value: &Value) -> Result<TurnEvent, WorkerError> {
    let kind = value.get("event").and_then(Value::as_str).ok_or_else(|| WorkerError("turn worker event missing event name".into()))?;
    let t = required_time(value)?;
    match kind {
        "speech_started" => Ok(TurnEvent::SpeechStarted { t }),
        "speech_progress" => Ok(TurnEvent::SpeechProgress { t, audio: read_audio(process, value)? }),
        "speech_paused" => Ok(TurnEvent::SpeechPaused { t, audio: read_audio(process, value)? }),
        "turn_ended" => {
            let p_complete = value.get("p_complete").and_then(Value::as_f64).ok_or_else(|| WorkerError("turn-ended event missing p_complete".into()))?;
            let reason = value.get("reason").and_then(Value::as_str).ok_or_else(|| WorkerError("turn-ended event missing reason".into()))?.to_owned();
            Ok(TurnEvent::TurnEnded { t, audio: read_audio(process, value)?, p_complete, reason })
        }
        _ => Err(WorkerError(format!("unknown turn worker event {kind}"))),
    }
}
fn write_request(process: &mut Process, header: Value, samples: &[f32]) -> Result<(), WorkerError> {
    let line = serde_json::to_vec(&header).map_err(|e| WorkerError(format!("cannot encode turn request: {e}")))?;
    process.input.write_all(&line).and_then(|_| process.input.write_all(b"\n"))
        .map_err(|e| WorkerError(format!("turn worker write failed: {e}")))?;
    for sample in samples { process.input.write_all(&sample.to_le_bytes()).map_err(|e| WorkerError(format!("turn worker audio write failed: {e}")))?; }
    process.input.flush().map_err(|e| WorkerError(format!("turn worker flush failed: {e}")))
}
fn exchange(process: &mut Process, header: Value, samples: &[f32])
    -> Result<(Vec<TurnEvent>, f32, bool), WorkerError> {
    write_request(process, header, samples)?;
    let mut events = Vec::new();
    loop {
        let value = read_json(&mut process.output)?;
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            let prob = value.get("speech_prob").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let in_speech = value.get("in_speech").and_then(Value::as_bool).unwrap_or(false);
            return Ok((events, prob, in_speech));
        }
        if value.get("error").is_some() { return Err(remote_error(&value, "turn worker request failed")); }
        events.push(parse_event(process, &value)?);
    }
}

/// Stateful turn detector. Supply the executable and arguments for the local sidecar;
/// startup waits for its model-loaded ready handshake. A failed worker can be explicitly restarted.
pub struct TurnDetector { worker: Worker, in_speech: bool, speech_prob: f32 }
impl TurnDetector {
    pub async fn spawn(command: Command) -> Result<Self, WorkerError> {
        Ok(Self { worker: Worker::spawn(command).await?, in_speech: false, speech_prob: 0.0 })
    }
    pub async fn restart(&mut self, command: Command) -> Result<(), WorkerError> {
        self.worker = Worker::spawn(command).await?;
        self.in_speech = false;
        self.speech_prob = 0.0;
        Ok(())
    }
    pub fn in_speech(&self) -> bool { self.in_speech }
    pub fn speech_prob(&self) -> f32 { self.speech_prob }
    pub async fn feed(&mut self, samples: &[f32]) -> Result<Vec<TurnEvent>, WorkerError> {
        if samples.is_empty() { return Ok(Vec::new()); }
        if samples.len() > MAX_SAMPLES { return Err(WorkerError("invalid sample count".into())); }
        let process = Arc::clone(&self.worker.process);
        let samples = samples.to_vec();
        let (events, prob, in_speech) = tokio::task::spawn_blocking(move || {
            let mut process = process.lock().map_err(|_| WorkerError("voice worker lock poisoned".into()))?;
            exchange(&mut process, json!({"samples": samples.len()}), &samples)
        }).await.map_err(|e| WorkerError(format!("turn worker request task failed: {e}")))??;
        self.speech_prob = prob;
        self.in_speech = in_speech;
        Ok(events)
    }
    pub async fn reset(&mut self) -> Result<(), WorkerError> {
        let process = Arc::clone(&self.worker.process);
        let (reset, prob, in_speech) = tokio::task::spawn_blocking(move || {
            let mut process = process.lock().map_err(|_| WorkerError("voice worker lock poisoned".into()))?;
            write_request(&mut process, json!({"reset": true}), &[])?;
            let mut reset = false;
            let mut prob = 0.0;
            let mut in_speech = false;
            loop {
                let value = read_json(&mut process.output)?;
                if value.get("done").and_then(Value::as_bool) == Some(true) {
                    prob = value.get("speech_prob").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                    in_speech = value.get("in_speech").and_then(Value::as_bool).unwrap_or(false);
                    break;
                }
                if value.get("error").is_some() { return Err(remote_error(&value, "turn worker reset failed")); }
                reset |= value.get("reset").and_then(Value::as_bool) == Some(true);
            }
            if reset { Ok((true, prob, in_speech)) }
            else { Err(WorkerError("turn worker did not acknowledge reset".into())) }
        }).await.map_err(|e| WorkerError(format!("turn worker reset task failed: {e}")))??;
        let _ = reset;
        self.speech_prob = prob;
        self.in_speech = in_speech;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake() -> Command {
        let mut command = Command::new("python3");
        command.args(["-u", "-c", "import sys,json,struct; print('{\"ready\":true}',flush=True); f=sys.stdin.buffer; o=sys.stdout.buffer\nwhile True:\n l=f.readline()\n if not l: break\n r=json.loads(l)\n if r.get('reset'): o.write(b'{\"reset\":true}\\n{\"done\":true}\\n'); o.flush(); continue\n f.read(r['samples']*4); o.write(b'{\"event\":\"speech_started\",\"t\":0.32}\\n{\"done\":true}\\n'); o.flush()"]);
        command
    }
    #[tokio::test]
    async fn fake_worker_ready_feed_and_reset() {
        let mut detector = TurnDetector::spawn(fake()).await.unwrap();
        assert_eq!(detector.feed(&[0.0, 0.1]).await.unwrap(), vec![TurnEvent::SpeechStarted { t: 0.32 }]);
        detector.reset().await.unwrap();
    }
}
