//! `nexus voice init`: install the heavy voice runtime into the sidecar environment.
//!
//! The packages are the optional `voice` extra of `nexus-sidecar`; they are never base dependencies, so status
//! checks and installs on unsupported platforms stay light. A successful init leaves `$NEXUS10_HOME/voice.json`
//! naming that environment, which the launcher reads so a later sync never prunes the runtime.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};

use crate::{download, hf_cache, status, store::ModelStore};

pub const COMMAND: &str = "nexus voice init";

const QUERY: &str = r#"
import json, re, sys
from importlib import metadata
from pathlib import Path
extra = re.compile(r"""\s*and\s*extra\s*==\s*['"]voice['"]|extra\s*==\s*['"]voice['"]\s*and\s*|extra\s*==\s*['"]voice['"]""")
found = []
for line in metadata.requires("nexus-sidecar") or []:
    if not extra.search(line): continue
    spec, _, marker = line.partition(";")
    marker = extra.sub("", marker).strip()
    if marker.startswith("(") and marker.count("(") > marker.count(")"): marker = marker[1:]
    found.append(f"{spec.strip()}; {marker}" if marker else spec.strip())
print(json.dumps({"requirements": found, "environment": str(Path(sys.prefix).resolve())}))
"#;

/// The `voice` extra's requirements (extra marker removed, platform markers kept) and the environment's prefix.
fn query(interpreter: &Path) -> Result<(Vec<String>, String), String> {
    let out = Command::new(interpreter).args(["-c", QUERY]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let value: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let requirements = value["requirements"]
        .as_array()
        .map(|r| r.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    Ok((requirements, value["environment"].as_str().unwrap_or_default().to_owned()))
}

fn install_command(interpreter: &Path, requirements: &[String]) -> Command {
    let mut command;
    if nx_base::executables::find("uv").is_some() {
        command = Command::new("uv");
        command.args(["pip", "install", "--quiet", "--python"]).arg(interpreter);
    } else {
        command = Command::new(interpreter);
        command.args(["-m", "pip", "install", "--quiet"]);
    }
    command.args(requirements);
    command
}

/// Where an install is remembered, for the launcher to keep the extra in its syncs.
pub fn marker(home: &Path) -> PathBuf {
    home.join("voice.json")
}

pub fn initialised(home: &Path) -> bool {
    marker(home).is_file()
}

fn remember(home: &Path, environment: &str, interpreter: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let value = json!({"environment": environment, "python": interpreter.to_string_lossy()});
    let line = nx_base::json::py_dumps(&value, &nx_base::json::PyOptions::default());
    std::fs::write(marker(home), line + "\n")
}

/// Install the runtime and prepare both models, printing progress; returns the exit code.
/// Running the command is the user's consent to download.
pub async fn init(interpreter: PathBuf, home: PathBuf, stt_repo: String, tts_repo: String, endpoint: String) -> i32 {
    let task = tokio::task::spawn_blocking({
        let (interpreter, home) = (interpreter.clone(), home.clone());
        move || install_runtime(&interpreter, &home)
    });
    match task.await {
        Ok(0) => {}
        Ok(code) => return code,
        Err(error) => {
            eprintln!("Voice runtime installation failed: {error}");
            return 1;
        }
    }
    println!("\nVoice runtime installed. Preparing models:");
    let entries = {
        let (interpreter, stt, tts) = (interpreter.clone(), stt_repo.clone(), tts_repo.clone());
        tokio::task::spawn_blocking(move || status::status(&interpreter, &stt, &tts)).await.unwrap_or_default()
    };
    let mut failed = false;
    for (name, label) in [("stt", "Speech to text"), ("tts", "Text to speech")] {
        let entry = &entries[name];
        if entry["state"] == "unsupported" {
            let reason = entry["error"].as_str().unwrap_or("not supported on this platform");
            eprintln!("  {label}: unsupported — {reason}");
            failed = true;
            continue;
        }
        let repo = entry["repo"].as_str().unwrap_or_default();
        println!("› Preparing {} model ({repo})...", label.to_lowercase());
        let result = if name == "stt" {
            download::download_stt(&ModelStore::new(Some(stt_repo.clone())), Some(&stt_repo), &endpoint).await.map(drop)
        } else {
            let (repo, revision, files) = status::tts_download(&tts_repo);
            download::download_tts(&endpoint, &repo, &revision, files, &hf_cache::cache_dir()).await.map(drop)
        };
        match result {
            Ok(()) => println!("  {label}: model downloaded."),
            Err(error) => {
                eprintln!("  {label}: download failed: {error}");
                failed = true;
            }
        }
    }
    if failed {
        eprintln!("Some models could not be prepared. Run `nexus voice init` again to retry.");
    }
    println!("Restart Core to use the new runtime: `nexus daemon stop` then `nexus daemon start`.");
    i32::from(failed)
}

fn install_runtime(interpreter: &Path, home: &Path) -> i32 {
    let (requirements, environment) = match query(interpreter) {
        Ok((requirements, environment)) if !requirements.is_empty() => (requirements, environment),
        _ => {
            eprintln!("This install of Nexus lists no voice packages.");
            return 1;
        }
    };
    println!("› Installing the optional voice runtime (this may take a few minutes)...");
    let code = match install_command(interpreter, &requirements).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    };
    if code != 0 {
        eprintln!("Voice runtime installation failed (exit {code}); see the error above.");
        return code;
    }
    if let Err(error) = remember(home, &environment, interpreter) {
        eprintln!("Voice runtime installation failed: {error}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_environment() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!initialised(dir.path()));
        remember(dir.path(), "/env", Path::new("/env/bin/python")).expect("marker");
        let text = std::fs::read_to_string(marker(dir.path())).expect("marker");
        assert_eq!(text, "{\"environment\": \"/env\", \"python\": \"/env/bin/python\"}\n");
    }

    #[test]
    fn a_missing_interpreter_lists_no_packages() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(install_runtime(Path::new("/nonexistent/python"), dir.path()), 1);
        assert!(!initialised(dir.path()));
    }
}
