//! Customized copies of built-in agents.
//!
//! Built-ins are never copied into `<home>/agents` on their own. A global file with a built-in's name
//! exists only when the user chose to customize that agent, and it then shadows the built-in. This
//! module owns that lifecycle:
//!
//! - the manifest `<home>/agents/.overrides.json` records, per customized agent, the built-in's sha256
//!   at copy time (`builtin_sha256`) and when it was copied (`at`);
//! - the one-time startup cleanup moves legacy global copies of built-ins (from before the manifest)
//!   into `<home>/backups/agents-<time>/`;
//! - customize copies a built-in into `<home>/agents` and records its hash;
//! - reset moves such a file to a backup and drops its manifest entry;
//! - catalog state (`builtin`, `customized`, `outdated`, `custom_path`) for the API.
//!
//! The manifest is a dot-file, so the agent loader's `*.md` glob ignores it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::agents::{BUILTIN_DIR, BUILTINS, markdown};
use crate::config::nexus_home;

pub const MANIFEST_NAME: &str = ".overrides.json";
pub const MANIFEST_VERSION: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum OverrideError {
    /// Python's `FileNotFoundError`.
    #[error("{0}")]
    NotFound(String),
    /// Python's `FileExistsError`.
    #[error("{0}")]
    Exists(String),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Config(#[from] crate::config::ConfigError),
}

fn agents_dir() -> Result<PathBuf, OverrideError> {
    Ok(nexus_home()?.join("agents"))
}

pub fn manifest_path() -> Result<PathBuf, OverrideError> {
    Ok(agents_dir()?.join(MANIFEST_NAME))
}

fn empty_manifest() -> Value {
    json!({"version": MANIFEST_VERSION, "customized": {}})
}

/// The manifest, or `None` when it does not exist. A malformed one reads as empty but still exists.
pub fn read_manifest() -> Result<Option<Value>, OverrideError> {
    let raw = match fs::read(manifest_path()?) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(Some(empty_manifest())),
    };
    let Ok(data) = serde_json::from_slice::<Value>(&raw) else { return Ok(Some(empty_manifest())) };
    let customized: Map<String, Value> = data["customized"]
        .as_object()
        .map(|m| m.iter().filter(|(_, v)| v.is_object()).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    Ok(Some(json!({"version": MANIFEST_VERSION, "customized": customized})))
}

fn write_manifest(data: &Value) -> Result<(), OverrideError> {
    let path = manifest_path()?;
    fs::create_dir_all(agents_dir()?)?;
    fs::write(path, py_dumps(data, &PyOptions::default().sorted().indented(2)) + "\n")?;
    Ok(())
}

fn builtin(name: &str) -> Option<&'static str> {
    BUILTINS.iter().find(|(n, _)| *n == name).map(|(_, contents)| *contents)
}

/// The built-in agent file for `name`, if there is one.
pub fn builtin_path(name: &str) -> Option<PathBuf> {
    builtin(name).map(|_| Path::new(BUILTIN_DIR).join(format!("{name}.md")))
}

/// File names (`build.md`) of the built-ins.
pub fn builtin_names() -> Vec<String> {
    BUILTINS.iter().map(|(n, _)| format!("{n}.md")).collect()
}

pub fn custom_path(name: &str) -> Result<PathBuf, OverrideError> {
    Ok(agents_dir()?.join(format!("{name}.md")))
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn backup_dir() -> Result<PathBuf, OverrideError> {
    let root = nexus_home()?.join("backups");
    let base = format!("agents-{}", nx_base::time::local_strftime("%Y%m%d-%H%M%S", nx_base::time::now()));
    let mut path = root.join(&base);
    let mut n = 1;
    while path.exists() {
        path = root.join(format!("{base}-{n}"));
        n += 1;
    }
    Ok(path)
}

/// `shutil.move` of one file.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to).or_else(|_| {
        fs::copy(from, to)?;
        fs::remove_file(from)
    })
}

/// `builtin`, `customized`, `outdated` and `custom_path` for one catalog entry.
///
/// They describe the user's global file for this name, independently of a project file that may win
/// during loading.
pub fn catalog_fields(name: &str) -> Result<Value, OverrideError> {
    let shipped = builtin(name);
    let path = custom_path(name)?;
    let customized = shipped.is_some() && path.is_file();
    let mut outdated = false;
    if let (true, Some(shipped)) = (customized, shipped) {
        let manifest = read_manifest()?.unwrap_or_else(empty_manifest);
        if let Some(recorded) = manifest["customized"][name]["builtin_sha256"].as_str()
            && !recorded.is_empty()
        {
            outdated = recorded != sha256(shipped.as_bytes());
        }
    }
    Ok(json!({"builtin": shipped.is_some(), "customized": customized, "outdated": outdated,
              "custom_path": customized.then(|| path.to_string_lossy().into_owned())}))
}

fn shadowing() -> Result<Vec<PathBuf>, OverrideError> {
    let names = builtin_names();
    Ok(markdown(&agents_dir()?)
        .into_iter()
        .filter(|p| p.file_name().is_some_and(|n| names.iter().any(|b| n == b.as_str())))
        .collect())
}

fn back_up(paths: &[PathBuf]) -> Result<PathBuf, OverrideError> {
    let backup = backup_dir()?;
    fs::create_dir_all(&backup)?;
    for path in paths {
        if let Some(name) = path.file_name() {
            move_file(path, &backup.join(name))?;
        }
    }
    Ok(backup)
}

/// Remove legacy global copies of built-ins once, before the daemon serves.
///
/// If the manifest exists, the user's overrides are theirs to keep. If it does not, every
/// `<home>/agents/<builtin>.md` predates it and is moved to a backup; then an empty manifest is
/// written. Failure propagates (the caller logs it and continues); the manifest is written only after
/// all moves succeeded.
pub fn startup_cleanup() -> Result<(), OverrideError> {
    if manifest_path()?.exists() {
        return Ok(());
    }
    fs::create_dir_all(agents_dir()?)?;
    let found = shadowing()?;
    if !found.is_empty() {
        back_up(&found)?;
    }
    write_manifest(&empty_manifest())
}

/// Copy the built-in `name` into `<home>/agents` and record its hash.
pub fn customize(name: &str) -> Result<PathBuf, OverrideError> {
    let shipped = builtin(name)
        .ok_or_else(|| OverrideError::NotFound(format!("no built-in agent {}", nx_base::compat::py_repr(name))))?;
    let target = custom_path(name)?;
    if target.exists() {
        return Err(OverrideError::Exists(format!("{} already exists", target.display())));
    }
    fs::create_dir_all(agents_dir()?)?;
    fs::write(&target, shipped)?;
    let mut manifest = read_manifest()?.unwrap_or_else(empty_manifest);
    manifest["customized"][name] =
        json!({"builtin_sha256": sha256(shipped.as_bytes()), "at": nx_base::time::now() as i64});
    write_manifest(&manifest)?;
    Ok(target)
}

/// Move the customized global file `name` into a backup and forget it. Returns the moved path.
pub fn reset(name: &str) -> Result<PathBuf, OverrideError> {
    let quoted = nx_base::compat::py_repr(name);
    if builtin(name).is_none() {
        return Err(OverrideError::NotFound(format!("no built-in agent {quoted}")));
    }
    let target = custom_path(name)?;
    if !target.is_file() {
        return Err(OverrideError::NotFound(format!("no customized agent {quoted} at {}", target.display())));
    }
    let moved = back_up(std::slice::from_ref(&target))?.join(format!("{name}.md"));
    if let Some(mut manifest) = read_manifest()?
        && let Some(entries) = manifest["customized"].as_object_mut()
        && entries.shift_remove(name).is_some()
    {
        write_manifest(&manifest)?;
    }
    Ok(moved)
}

/// Move global copies of built-ins to a backup (the CLI's `nexus agents reinit`).
///
/// Returns the removed names and the backup folder (`None` when there was nothing to remove). Entries
/// for what was removed are dropped from an existing manifest.
pub fn reinit() -> Result<(Vec<String>, Option<PathBuf>), OverrideError> {
    let found = shadowing()?;
    if found.is_empty() {
        return Ok((Vec::new(), None));
    }
    let backup = back_up(&found)?;
    let names: Vec<String> =
        found.iter().filter_map(|p| Some(p.file_stem()?.to_string_lossy().into_owned())).collect();
    if let Some(mut manifest) = read_manifest()?
        && let Some(entries) = manifest["customized"].as_object_mut()
    {
        let before = entries.len();
        for name in &names {
            entries.shift_remove(name);
        }
        if entries.len() != before {
            write_manifest(&manifest)?;
        }
    }
    Ok((names, Some(backup)))
}
