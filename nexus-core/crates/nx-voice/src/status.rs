//! Voice model status. Never loads a model, imports a runtime or downloads.
//!
//! Python packages live in the sidecar environment, so its interpreter is asked. Without one (no voice extra) Core
//! still answers: every package is missing.

use std::{path::Path, process::Command};

use serde_json::{Value, json};

use crate::{hf_cache, store};

pub const TTS_REPO: &str = "gradium/phonon-40m-en";
pub const TTS_FILES: &[&str] = &["config.json", "model.q8.gguf", "tokenizer.json", "default-voice.safetensors"];
const STT_MODULES: &[&str] =
    &["moondream", "kestrel", "kestrel_native", "kestrel_kernels", "torch", "numpy", "huggingface_hub"];
const COHERE_MODULES: &[&str] = &["mlx_audio", "mlx", "numpy", "huggingface_hub"];
const TTS_MODULES: &[&str] = &["ptts", "numpy"];

const QUERY: &str = r#"
import importlib.util, json, platform
from importlib import metadata
mods = "moondream kestrel kestrel_native kestrel_kernels torch numpy huggingface_hub mlx_audio mlx ptts".split()
def version(name):
    try: return metadata.version(name)
    except metadata.PackageNotFoundError: return None
print(json.dumps({"modules": [m for m in mods if importlib.util.find_spec(m) is not None],
    "versions": {n: version(n) for n in ("moondream", "kestrel", "torch")}, "system": platform.system(),
    "machine": platform.machine().lower(), "libc": platform.libc_ver()[0].lower(),
    "libc_version": platform.libc_ver()[1], "mac_version": platform.mac_ver()[0]}))
"#;

fn query(interpreter: &Path) -> Value {
    let answer = Command::new(interpreter)
        .args(["-c", QUERY])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok());
    answer.unwrap_or_else(|| {
        let system = match std::env::consts::OS {
            "macos" => "Darwin",
            "linux" => "Linux",
            other => other,
        };
        let machine = match std::env::consts::ARCH {
            "aarch64" if system == "Darwin" => "arm64",
            other => other,
        };
        // Without the runtime the OS and libc versions cannot be asked; assume they are new enough.
        json!({"modules": [], "versions": {}, "system": system, "machine": machine, "libc": "glibc",
               "libc_version": "99.0", "mac_version": "99.0"})
    })
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn pair(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Whether the pinned native runtime has wheels for this platform.
fn stt_supported(system: &str, machine: &str, libc: &str, libc_version: &str, mac_version: &str) -> bool {
    if system == "Darwin" {
        let major = mac_version.split('.').next().and_then(|v| v.parse::<u32>().ok());
        return machine == "arm64" && major.is_some_and(|v| v >= 14);
    }
    if system != "Linux" || !["x86_64", "aarch64"].contains(&machine) || libc != "glibc" {
        return false;
    }
    // torch 2.15 needs glibc 2.28; Kestrel's aarch64 kernel wheel needs 2.34.
    let wanted = if machine == "aarch64" { (2, 34) } else { (2, 28) };
    pair(libc_version).is_some_and(|v| v >= wanted)
}

struct Spec {
    repo: String,
    revision: String,
    files: Vec<String>,
    modules: &'static [&'static str],
    versions: &'static [(&'static str, &'static str)],
}

fn stt_spec(chosen: &str) -> Spec {
    let pinned = store::repos();
    let known = if chosen == store::COHERE_MODEL_ID { store::COHERE_MODEL_ID } else { store::MODEL_ID };
    let cohere = known == store::COHERE_MODEL_ID;
    let found = pinned.into_iter().find(|r| r.repo == known);
    let (revision, files) = match found {
        // A custom repo has no pinned revision or file list, so any snapshot counts.
        Some(spec) if chosen == known => (spec.revision, spec.files),
        _ => ("main".into(), Vec::new()),
    };
    Spec {
        repo: chosen.into(),
        revision,
        files,
        modules: if cohere { COHERE_MODULES } else { STT_MODULES },
        versions: if cohere {
            &[]
        } else {
            &[("moondream", store::PHOTON_VERSION), ("kestrel", store::KESTREL_VERSION)]
        },
    }
}

/// The repository, revision and file list of the chosen TTS model.
pub fn tts_download(chosen: &str) -> (String, String, Vec<String>) {
    let files = if chosen == TTS_REPO { TTS_FILES.iter().map(|f| (*f).to_owned()).collect() } else { Vec::new() };
    (chosen.into(), "main".into(), files)
}

fn entry(spec: &Spec, supported: bool, runtime: &Value) -> Value {
    let cached = hf_cache::find(&spec.repo, &spec.revision, &spec.files).is_some();
    let incomplete = hf_cache::incomplete(&spec.repo);
    let mut size = hf_cache::size(&spec.repo);
    if !cached && !incomplete {
        // Report the download size for an absent pinned model; consent needs it.
        if let Some(expected) = store::expected_sizes().get(&spec.repo).copied().filter(|n| *n > 0) {
            size = expected;
        }
    }
    let present = |module: &str| {
        runtime.get("modules").and_then(Value::as_array).is_some_and(|m| m.iter().any(|v| v == module))
    };
    let missing: Vec<&str> = spec.modules.iter().copied().filter(|m| !present(m)).collect();
    let version_error = spec.versions.iter().find_map(|(package, expected)| {
        match runtime.get("versions").and_then(|v| v.get(package)).and_then(Value::as_str) {
            None => Some(format!("missing {package}; run: nexus voice init")),
            Some(actual) if actual != *expected => Some(format!(
                "{package} {actual} is not supported (reviewed: {expected}); run: nexus voice init"
            )),
            Some(_) => None,
        }
    });
    let (state, error) = if !supported {
        ("unsupported", None)
    } else if incomplete {
        ("downloading", None)
    } else if !cached {
        ("absent", None)
    } else if !missing.is_empty() {
        ("runtime_missing", Some(format!("missing {}; run: nexus voice init", missing.join(", "))))
    } else if version_error.is_some() {
        ("runtime_missing", version_error)
    } else {
        ("ready", None)
    };
    json!({"repo": spec.repo, "revision": spec.revision, "size": size,
           "cache_path": hf_cache::repo_dir(&spec.repo).to_string_lossy(), "error": error, "state": state})
}

fn mac_torch_error(runtime: &Value) -> Option<String> {
    if text(runtime, "system") != "Darwin" || text(runtime, "machine") != "arm64" {
        return None;
    }
    let version = runtime.get("versions").and_then(|v| v.get("torch")).and_then(Value::as_str);
    let parsed = version.and_then(|v| v.split('+').next()).and_then(pair);
    match (version, parsed) {
        (Some(version), Some(found)) if found >= (2, 15) => Some(format!(
            "PyTorch {version} is incompatible with the STT Metal extension; run: nexus voice init"
        )),
        (_, Some(_)) => None,
        _ => Some("Cannot determine the PyTorch version; run: nexus voice init".into()),
    }
}

fn report(runtime: &Value, stt_repo: &str, tts_repo: &str) -> Value {
    let system = text(runtime, "system");
    let supported = stt_supported(
        system,
        text(runtime, "machine"),
        text(runtime, "libc"),
        text(runtime, "libc_version"),
        text(runtime, "mac_version"),
    );
    let mut stt = entry(&stt_spec(stt_repo), supported, runtime);
    if stt_repo == store::MODEL_ID
        && stt["state"] == "ready"
        && let Some(error) = mac_torch_error(runtime)
    {
        stt["state"] = json!("runtime_missing");
        stt["error"] = json!(error);
    }
    if let Some(reason) = store::unsupported_reason(stt_repo, Some(system), Some(text(runtime, "machine"))) {
        stt["state"] = json!("unsupported");
        stt["error"] = json!(reason);
    } else if !supported {
        stt["error"] = json!("STT needs macOS 14+ on Apple silicon or glibc Linux x86-64/aarch64");
    }
    let (repo, revision, files) = tts_download(tts_repo);
    let tts = Spec { repo, revision, files, modules: TTS_MODULES, versions: &[] };
    json!({"stt": stt, "tts": entry(&tts, matches!(system, "Darwin" | "Linux"), runtime)})
}

/// `{"stt": ..., "tts": ...}` for the configured models. Blocking: call it off the async threads.
pub fn status(interpreter: &Path, stt_repo: &str, tts_repo: &str) -> Value {
    report(&query(interpreter), stt_repo, tts_repo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_support_matrix() {
        assert!(stt_supported("Darwin", "arm64", "", "", "14.0"));
        assert!(!stt_supported("Darwin", "arm64", "", "", "13.6"));
        assert!(stt_supported("Linux", "x86_64", "glibc", "2.28", ""));
        assert!(!stt_supported("Linux", "aarch64", "glibc", "2.33", ""));
        assert!(!stt_supported("Linux", "x86_64", "musl", "1.2", ""));
    }

    #[test]
    fn status_answers_without_an_interpreter() {
        let status = status(Path::new("/nonexistent/python"), "nexus-test/absent", "nexus-test/absent-tts");
        assert_eq!(status["stt"]["state"], "unsupported");
        let keys: Vec<&String> = status["tts"].as_object().expect("entry").keys().collect();
        assert_eq!(keys, ["repo", "revision", "size", "cache_path", "error", "state"]);
    }
}
