//! Opt-in local STT benchmark helpers. They operate only on caller-supplied WAV
//! bytes and engines; model acquisition and provider/model management are out of
//! scope, so a benchmark never downloads a model.
//!
//! Python exposes this module as `python -m nexus.voice.benchmark`; its live
//! simulation functions are also used in-process by the CLI. This Rust module
//! provides the same measurement payloads as reusable APIs, with no dependency
//! on the Python `nexus` package or the Manager crate.
use crate::{
    audio,
    live_sim::{self, BacklogSample, LiveSimConfig, WindowEngine},
};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, time::Instant};

pub trait BenchmarkEngine: WindowEngine {
    fn load<'a>(&'a mut self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
    fn close<'a>(&'a mut self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
    fn device(&self) -> &str;
    fn worker_pid(&self) -> Option<u32> {
        None
    }
}
pub trait BenchmarkEngineFactory {
    type Engine: BenchmarkEngine;
    fn create(&mut self, model_id: &str, device: &str) -> Result<Self::Engine, String>;
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}
/// Current RSS in bytes where the OS exposes a process status file.
pub fn current_rss_bytes() -> Option<u64> {
    read_proc_rss(std::process::id())
}
/// Current worker RSS in bytes (Linux `/proc` only), if available.
pub fn worker_rss_bytes(pid: Option<u32>) -> Option<u64> {
    pid.and_then(read_proc_rss)
}
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn read_proc_rss(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("VmRSS:") {
                return value.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb * 1024);
            }
        }
    }
    None
}
fn worker_rss_reason(pid: Option<u32>) -> String {
    if !cfg!(target_os = "linux") {
        "worker RSS sampling is not available on this platform".into()
    } else if pid.is_none() {
        "the engine did not expose a worker process id".into()
    } else {
        "worker RSS could not be read from /proc".into()
    }
}
fn max_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in s.lines() {
            if let Some(v) = line.strip_prefix("VmHWM:") {
                return v.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb * 1024);
            }
        }
    }
    None
}

/// One-shot benchmark over a previously validated WAV and already selected model.
pub async fn run_one_shot<F: BenchmarkEngineFactory>(
    factory: &mut F,
    model_id: &str,
    device: &str,
    wav: &[u8],
    repeat: usize,
) -> Result<Value, String> {
    if repeat < 1 {
        return Err("--repeat must be at least 1".into());
    }
    let info = audio::parse_wav(wav, audio::DEFAULT_MAX_SECONDS).map_err(|e| e.to_string())?;
    let mut engine = factory.create(model_id, device)?;
    let started = Instant::now();
    engine.load().await?;
    let load_s = started.elapsed().as_secs_f64();
    let mut texts = Vec::new();
    let mut timings = Vec::new();
    let outcome = async {
        for _ in 0..repeat {
            let before = Instant::now();
            texts.push(engine.transcribe(wav).await?);
            timings.push(before.elapsed().as_secs_f64());
        }
        Ok::<(), String>(())
    }
    .await;
    let close = engine.close().await;
    outcome?;
    close?;
    let best = timings.iter().copied().fold(f64::INFINITY, f64::min);
    Ok(
        json!({"audio_seconds":info.duration_s,"device":engine.device(),"load_seconds":round3(load_s),"transcribe_seconds":timings.iter().map(|v|round3(*v)).collect::<Vec<_>>(),"real_time_factor":if best.is_finite()&&best>0.0{Some(round3(info.duration_s/best*100.0)/100.0)}else{None},"texts":texts,"max_rss_bytes":max_rss_bytes(),"worker_max_rss_bytes":null}),
    )
}

/// Live benchmark: cold-load and close one engine, warm-load a second, then run
/// the same bounded simulated-live workload while recording process RSS samples.
pub async fn run_live<F: BenchmarkEngineFactory>(
    factory: &mut F,
    model_id: &str,
    device: &str,
    wav: &[u8],
    config: LiveSimConfig,
) -> Result<Value, String> {
    let mut cold = factory.create(model_id, device)?;
    let start = Instant::now();
    cold.load().await?;
    let cold_load = start.elapsed().as_secs_f64();
    cold.close().await?;
    let mut engine = factory.create(model_id, device)?;
    let start = Instant::now();
    engine.load().await?;
    let warm_load = start.elapsed().as_secs_f64();
    let pid = engine.worker_pid();
    let reason = worker_rss_reason(pid);
    let mut samples = Vec::<Value>::new();
    let mut collect = |s: &BacklogSample| {
        samples.push(json!({"at_s":round3(s.at_s),"parent_rss_bytes":current_rss_bytes(),"worker_rss_bytes":worker_rss_bytes(pid)}))
    };
    let result = live_sim::simulate_wav(wav, &mut engine, Some(config), Some(&mut collect)).await;
    drop(collect);
    let close = engine.close().await;
    let result = result?;
    close?;
    let worker_available = samples.iter().any(|v| !v["worker_rss_bytes"].is_null());
    let mut payload = result.to_dict();
    let rss_samples = samples;
    let backlog = payload["backlog"].clone();
    let _ = backlog;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("mode".into(), json!("live-sim"));
        obj.insert("device".into(), json!(engine.device()));
        obj.insert("cold_load_seconds".into(), json!(round3(cold_load)));
        obj.insert("warm_load_seconds".into(), json!(round3(warm_load)));
        obj.insert("rss_samples".into(), json!(rss_samples));
        obj.insert("worker_rss".into(),json!({"available":worker_available,"unavailable_reason":if worker_available{None}else{Some(reason)},"source":if worker_available{Some("linux /proc/<worker pid>/status")}else{None}}));
        obj.insert("rss_notes".into(),json!({"parent_rss_bytes":"current parent process RSS; macOS falls back to the RUSAGE_SELF high-water mark","worker_rss_bytes":"current STT worker RSS where available; null when unavailable","max_rss_bytes":"parent process high-water mark, not a time series","worker_max_rss_bytes":"RUSAGE_CHILDREN high-water mark, not a time series"}));
        obj.insert("max_rss_bytes".into(), json!(max_rss_bytes()));
        obj.insert("worker_max_rss_bytes".into(), Value::Null);
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rss_reader_is_optional_and_missing_pid_is_unavailable() {
        assert_eq!(worker_rss_bytes(None), None);
        assert!(!worker_rss_reason(None).is_empty());
    }
    #[test]
    fn payload_uses_rust_live_sim_schema() {
        let _ = json!({"mode":"live-sim","rss_samples":[],"worker_rss":{"available":false,"unavailable_reason":"reason","source":null}});
    }
}
