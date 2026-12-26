//! Real sidecar worker processes with fake model modules on PYTHONPATH: no model download or inference.
use nx_voice::audio;
use nx_voice::engine::{EngineConfig, WorkerEngine};
use nx_voice::live::backchannel::{BackchannelModel, CHUNK_SAMPLES};
use nx_voice::live::turn::{TurnDetector, TurnEvent};
use nx_voice::speech::{SpeechService, wav_header};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::time::timeout;

/// `NEXUS_TEST_PYTHON`, else a Python with numpy (all the workers need beside the fakes): the checkout's venvs, then
/// `python3`, then a venv of the tests' own that `uv` makes under `target/`.
fn python() -> String {
    static FOUND: OnceLock<String> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            if let Ok(named) = std::env::var("NEXUS_TEST_PYTHON") {
                return named;
            }
            let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let own = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sidecar-python");
            let in_venv = |venv: PathBuf| venv.join("bin/python").display().to_string();
            [in_venv(core.join(".venv")), in_venv(core.join("sidecar/.venv")), "python3".into(), in_venv(own.clone())]
                .into_iter()
                .find(|python| succeeds(python, &["-c", "import numpy"]))
                .or_else(|| {
                    let python = in_venv(own.clone());
                    let made = succeeds("uv", &["venv", "--quiet", "--clear", &own.display().to_string()])
                        && succeeds("uv", &["pip", "install", "--quiet", "--python", &python, "numpy>=1.26"]);
                    made.then_some(python)
                })
                .expect("no Python with numpy for the sidecar tests: install uv or set NEXUS_TEST_PYTHON")
        })
        .clone()
}
fn succeeds(program: &str, args: &[&str]) -> bool {
    StdCommand::new(program).args(args).stdin(Stdio::null()).status().is_ok_and(|status| status.success())
}
fn sidecar_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sidecar").canonicalize().expect("sidecar root")
}
fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("dir");
    }
    std::fs::write(path, content).expect("write fixture");
}
fn fake_dir(root: &Path) -> PathBuf {
    let fake = root.join("fake");
    std::fs::create_dir_all(&fake).expect("fake dir");
    write_file(&fake.join("mlx_audio/__init__.py"), "");
    write_file(
        &fake.join("mlx_audio/stt.py"),
        r#"
import os, socket, time
import numpy as np
PID_FILE = os.path.join(os.path.dirname(__file__), "stt_pid")
class Result:
    def __init__(self, text): self.text = text
class Model:
    def generate(self, pcm, language="en"):
        peak = float(np.max(np.abs(pcm))) if len(pcm) else 0.0
        if peak > 0.9:
            os._exit(7)
        if peak > 0.8:
            time.sleep(0.4)
        try:
            socket.create_connection(("example.com", 80), timeout=0.2)
            status = "network leaked"
        except OSError:
            status = "network blocked"
        return Result("  fake cohere transcript %s  " % status)
def load(path):
    with open(PID_FILE, "w") as f: f.write(str(os.getpid()))
    return Model()
"#,
    );
    write_file(
        &fake.join("ptts.py"),
        r#"
import os, time
import numpy as np
PID_FILE = os.path.join(os.path.dirname(__file__), "tts_pid")
class TTS:
    def __init__(self, model_dir, lang="en", quant="q8"):
        self.sample_rate = 24000
        with open(PID_FILE, "w") as f: f.write(str(os.getpid()))
    def synth(self, chunk, voice=None):
        if "crash" in chunk:
            os._exit(9)
        if "slow" in chunk:
            time.sleep(0.1)
        return np.full(240, 0.25, dtype=np.float32)
"#,
    );
    write_file(
        &fake.join("onnxruntime.py"),
        r#"
import time
import numpy as np
class ExecutionMode: ORT_SEQUENTIAL = 0
class GraphOptimizationLevel: ORT_ENABLE_ALL = 0
class SessionOptions:
    execution_mode = None
    inter_op_num_threads = 1
    graph_optimization_level = None
class _Output:
    def __init__(self, name): self.name = name
class InferenceSession:
    def __init__(self, path, sess_options=None, providers=None):
        self.backchannel = "backchannel" in str(path)
        self.names = ["intent", "vad"] if self.backchannel else ["output"]
    def get_outputs(self): return [_Output(n) for n in self.names]
    def run(self, _, inputs):
        if "input" in inputs:
            frame = inputs["input"]
            peak = float(np.max(np.abs(frame))) if frame.size else 0.0
            if peak > 1000: raise RuntimeError("fake turn model failure")
            if peak > 100: time.sleep(0.4)
            prob = 0.9 if peak > 0.01 else 0.0
            return [np.array([[[prob]]], dtype=np.float32), np.zeros((2, 1, 128), dtype=np.float32)]
        if "input_features" in inputs:
            return [np.array([[0.1]], dtype=np.float32)]
        chunk = inputs["chunk"]
        peak = float(np.max(np.abs(chunk))) if chunk.size else 0.0
        if peak > 1000: raise RuntimeError("fake backchannel model failure")
        if peak > 100: time.sleep(0.4)
        return [np.array([[[0.6, 0.1, 0.2, 0.1]]], dtype=np.float32), np.array([[0.8]], dtype=np.float32)]
"#,
    );
    fake
}
fn command(module: &str, fake: &Path) -> StdCommand {
    let mut cmd = StdCommand::new(python());
    cmd.arg("-m").arg(format!("nexus_sidecar.voice.{module}"));
    cmd.env("PYTHONPATH", format!("{}:{}", fake.display(), sidecar_root().display()));
    cmd
}
fn shell_command(module: &str, fake: &Path) -> Vec<OsString> {
    let script = format!(
        "PYTHONPATH='{}:{}' exec '{}' -m nexus_sidecar.voice.{}",
        fake.display(),
        sidecar_root().display(),
        python(),
        module
    );
    vec![OsString::from("/bin/sh"), OsString::from("-c"), OsString::from(script)]
}
fn pcm_wav(sample: i16, samples: usize) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(samples * 2);
    for _ in 0..samples {
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    audio::pcm_wav(&pcm).expect("wav")
}
fn pid(file: &Path) -> u32 {
    std::fs::read_to_string(file).expect("pid file").trim().parse().expect("pid")
}
fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
async fn until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !condition() {
        if Instant::now() > deadline {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn stt_real_worker_offline_guard_request_cancel_crash_and_unload() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fake = fake_dir(temp.path());
    let model = temp.path().join("cohere-model");
    std::fs::create_dir_all(&model).expect("model dir");
    write_file(&model.join("config.json"), "{}");
    write_file(&model.join("model.safetensors"), "x");
    let config = EngineConfig::cohere(&model).with_command(shell_command("stt", &fake));
    let engine = WorkerEngine::new(config);
    engine.load().await.expect("load");
    assert_eq!(engine.device().await, "mps");
    let normal = pcm_wav(1000, 6400);
    assert_eq!(engine.transcribe(&normal).await.expect("transcribe"), "fake cohere transcript network blocked");
    let first_pid = pid(&fake.join("mlx_audio/stt_pid"));
    assert!(alive(first_pid));

    let slow = pcm_wav(28000, 6400);
    let cancelled = timeout(Duration::from_millis(60), engine.transcribe(&slow)).await;
    assert!(cancelled.is_err(), "cancel must expire the pending call");
    until(|| !alive(first_pid), "the cancelled worker to exit").await;
    assert_eq!(engine.transcribe(&normal).await.err().unwrap().message, "voice engine is not ready");

    engine.load().await.expect("reload");
    let crashed = pcm_wav(32000, 6400);
    let error = engine.transcribe(&crashed).await.err().unwrap();
    assert!(error.message.contains("voice worker stopped"), "{}", error.message);
    assert_eq!(engine.transcribe(&normal).await.err().unwrap().message, "voice engine is not ready");

    engine.load().await.expect("reload after crash");
    let second_pid = pid(&fake.join("mlx_audio/stt_pid"));
    assert_ne!(first_pid, second_pid);
    assert_eq!(engine.transcribe(&normal).await.expect("transcribe"), "fake cohere transcript network blocked");
    engine.close().await;
    until(|| !alive(second_pid), "worker exit on close").await;
    assert_eq!(engine.transcribe(&normal).await.err().unwrap().message, "voice engine is closed");
}

#[tokio::test]
async fn tts_real_worker_streams_stop_crash_recovers_and_unloads() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fake = fake_dir(temp.path());
    let model = temp.path().join("tts-model");
    std::fs::create_dir_all(&model).expect("model dir");
    let service = SpeechService::new(shell_command("tts", &fake)).with_model_dir(&model);
    let mut frames = service.speak("Hello. Second sentence.", None, None).await.expect("speak");
    assert_eq!(frames.next().await, Some(wav_header(24_000)));
    assert_eq!(frames.next().await.expect("first payload").len(), 480);
    assert_eq!(frames.next().await.expect("second payload").len(), 480);
    assert_eq!(frames.next().await, None);
    let running_pid = pid(&fake.join("tts_pid"));
    assert!(alive(running_pid));
    service.unload();
    until(|| !alive(running_pid), "tts worker exit on unload").await;
    assert!(!service.loaded());

    let mut frames = service.speak("slow one. slow two. slow three.", None, None).await.expect("slow speak");
    assert_eq!(frames.next().await, Some(wav_header(24_000)));
    assert!(service.stop().await);
    let mut payloads = 0;
    while let Some(payload) = frames.next().await {
        payloads += 1;
        assert_eq!(payload.len(), 480);
    }
    assert!((1..3).contains(&payloads), "stop bounded streamed chunks: {payloads}");
    assert!(!service.busy());

    let mut frames = service.speak("Hello. crash.", None, None).await.expect("crash speak");
    assert_eq!(frames.next().await, Some(wav_header(24_000)));
    assert_eq!(frames.next().await.expect("payload before crash").len(), 480);
    assert_eq!(frames.next().await, None);
    let mut recovered = service.speak("Recovered.", None, None).await.expect("restart after crash");
    assert_eq!(recovered.next().await, Some(wav_header(24_000)));
    assert_eq!(recovered.next().await.expect("recovered payload").len(), 480);
    assert_eq!(recovered.next().await, None);
    let recovered_pid = pid(&fake.join("tts_pid"));
    service.unload();
    until(|| !alive(recovered_pid), "recovered worker exit on unload").await;
}

fn turn_command(fake: &Path, vad: &Path, smart: &Path) -> StdCommand {
    let mut cmd = command("turn", fake);
    cmd.env("NEXUS_TURN_VAD_MODEL", vad).env("NEXUS_TURN_SMART_MODEL", smart);
    cmd
}

#[tokio::test]
async fn turn_real_worker_streams_audio_resets_cancels_and_surfaces_crash() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fake = fake_dir(temp.path());
    let vad = temp.path().join("vad.onnx");
    let smart = temp.path().join("smart.onnx");
    write_file(&vad, "vad");
    write_file(&smart, "smart");
    let mut detector = TurnDetector::spawn(turn_command(&fake, &vad, &smart)).await.expect("spawn");
    let started = detector.feed(&vec![1.0f32; 512 * 6]).await.expect("speech start");
    assert!(started.iter().any(|event| matches!(event, TurnEvent::SpeechStarted { t } if *t > 0.0)), "{started:?}");
    let progress = detector.feed(&vec![1.0f32; 512 * 25]).await.expect("stream progress");
    assert!(
        progress.iter().any(|event| matches!(event, TurnEvent::SpeechProgress { audio, .. } if !audio.is_empty())),
        "{progress:?}"
    );
    let ended = detector.feed(&vec![0.0f32; 512 * 45]).await.expect("turn end");
    assert!(
        ended.iter().any(|event| matches!(event, TurnEvent::SpeechPaused { audio, .. } if !audio.is_empty())),
        "{ended:?}"
    );
    assert!(
        ended.iter().any(|event| matches!(event,
        TurnEvent::TurnEnded { audio, p_complete, reason, .. }
        if !audio.is_empty() && *p_complete < 0.5 && reason == "timeout")),
        "{ended:?}"
    );
    detector.reset().await.expect("reset");
    assert!(!detector.in_speech());
    assert_eq!(detector.speech_prob(), 0.0);
    detector.close().await;

    let mut cancelling = TurnDetector::spawn_with_timeouts(
        turn_command(&fake, &vad, &smart),
        Duration::from_secs(2),
        Duration::from_millis(60),
    )
    .await
    .expect("spawn cancel");
    let error = cancelling.feed(&vec![999.0f32; 512]).await.err().unwrap();
    assert!(error.0.contains("did not respond in time"), "{}", error.0);
    assert!(cancelling.feed(&vec![0.0f32; 512]).await.is_err());
    cancelling.close().await;

    let mut crashing = TurnDetector::spawn(turn_command(&fake, &vad, &smart)).await.expect("spawn crash");
    let error = crashing.feed(&vec![2000.0f32; 512]).await.err().unwrap();
    assert!(error.0.contains("model_failed"), "{}", error.0);
    assert!(crashing.feed(&vec![0.0f32; 512]).await.is_err());
    crashing.close().await;

    let missing = TurnDetector::spawn(turn_command(&fake, &temp.path().join("missing.onnx"), &smart)).await;
    assert!(missing.err().unwrap().0.contains("model_failed"));
}

fn backchannel_command(fake: &Path, model: &Path) -> StdCommand {
    let mut cmd = command("backchannel", fake);
    cmd.env("NEXUS_BACKCHANNEL_MODEL", model);
    cmd
}

#[tokio::test]
async fn backchannel_real_worker_decision_reset_cancels_crashes_and_restarts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fake = fake_dir(temp.path());
    let model_path = temp.path().join("backchannel.onnx");
    write_file(&model_path, "model");
    let mut model = BackchannelModel::spawn(backchannel_command(&fake, &model_path)).await.expect("spawn");
    let decision = model.feed(&vec![1.0f32; CHUNK_SAMPLES], [0.0; 8]).await.expect("feed").expect("decision");
    assert!((decision.backchannel.unwrap() - 0.7).abs() < 1e-5);
    assert!((decision.floor.unwrap() - 0.3).abs() < 1e-5);
    assert!((decision.vad.unwrap() - 0.8).abs() < 1e-5);
    assert!(decision.is_backchannel() && !decision.is_floor());
    let latest = model.feed(&[], [0.0; 8]).await.expect("empty feed").expect("latest");
    assert_eq!(latest, decision);
    let streamed =
        model.feed(&vec![1.0f32; CHUNK_SAMPLES * 2], [0.0; 8]).await.expect("streamed feed").expect("decision");
    assert!(streamed.is_backchannel());
    model.reset().await.expect("reset");
    assert_eq!(model.feed(&[], [0.0; 8]).await.expect("empty after reset"), None);
    model.close().await;

    let mut cancelling = BackchannelModel::spawn_with_timeouts(
        backchannel_command(&fake, &model_path),
        Duration::from_secs(2),
        Duration::from_millis(60),
    )
    .await
    .expect("spawn cancel");
    let error = cancelling.feed(&vec![999.0f32; CHUNK_SAMPLES], [0.0; 8]).await.err().unwrap();
    assert!(error.0.contains("did not respond in time"), "{}", error.0);
    assert!(cancelling.feed(&vec![0.0f32; CHUNK_SAMPLES], [0.0; 8]).await.is_err());
    cancelling.close().await;

    let mut crashing = BackchannelModel::spawn(backchannel_command(&fake, &model_path)).await.expect("spawn crash");
    let error = crashing.feed(&vec![2000.0f32; CHUNK_SAMPLES], [0.0; 8]).await.err().unwrap();
    assert!(error.0.contains("model_failed"), "{}", error.0);
    assert!(crashing.feed(&vec![0.0f32; CHUNK_SAMPLES], [0.0; 8]).await.is_err());
    crashing.restart(backchannel_command(&fake, &model_path)).await.expect("restart");
    let recovered =
        crashing.feed(&vec![1.0f32; CHUNK_SAMPLES], [0.0; 8]).await.expect("after restart").expect("decision");
    assert!(recovered.is_backchannel());
    crashing.close().await;
}

#[tokio::test]
async fn sidecar_worker_exits_on_parent_watchdog_and_stdin_eof() {
    let mut watched = tokio::process::Command::new(python());
    watched
        .args(["-m", "nexus_sidecar.voice.tts"])
        .env("PYTHONPATH", sidecar_root())
        .env("NEXUS_SIDECAR_PARENT_PID", "999999")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = watched.spawn().expect("spawn watched");
    let _held_stdin = child.stdin.take().expect("stdin");
    let status = timeout(Duration::from_millis(2_500), child.wait())
        .await
        .expect("watchdog should exit a worker whose parent PID is gone")
        .expect("wait");
    assert!(status.success());
    drop(_held_stdin);

    let mut eof = tokio::process::Command::new(python());
    eof.args(["-m", "nexus_sidecar.voice.tts"])
        .env("PYTHONPATH", sidecar_root())
        .env("NEXUS_SIDECAR_PARENT_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = eof.spawn().expect("spawn eof");
    drop(child.stdin.take());
    let status = timeout(Duration::from_millis(1_500), child.wait())
        .await
        .expect("stdin EOF should exit the worker")
        .expect("wait");
    assert!(status.success());
}
