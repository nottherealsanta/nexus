//! `nexus migrate`: make `~/.nexus` Nexus 0.10's home (O3).
//!
//! Old Nexus's `~/.nexus` is renamed to `~/.nexus.old-<time>` and never deleted.
//! A pre-release `~/.nexus10` is renamed to `~/.nexus`. Both renames stay on one
//! filesystem, so no data is copied. The marker is written into the pre-release
//! home before the rename: a crash then leaves either the untouched pair (run
//! again) or a finished migration, never a 0.10 home that looks like old Nexus.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::{Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub target: PathBuf,
    /// old Nexus's home, moved to `aside_to`
    pub aside: Option<PathBuf>,
    pub aside_to: Option<PathBuf>,
    /// a pre-release 0.10 home, moved to `target`
    pub adopt: Option<PathBuf>,
}

impl Plan {
    pub fn needed(&self) -> bool {
        self.aside.is_some() || self.adopt.is_some()
    }
}

pub fn plan(now: Option<f64>) -> Plan {
    let target = nx_base::paths::default_home();
    let legacy = nx_base::paths::legacy_home();
    if nx_base::paths::claimed(&target) {
        return Plan { target, aside: None, aside_to: None, adopt: None };
    }
    let aside = target.exists().then(|| target.clone());
    let stamp = nx_base::time::local_strftime("%Y%m%d-%H%M%S", now.unwrap_or_else(nx_base::time::now));
    let mut aside_to = None;
    if aside.is_some() {
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut candidate = parent.join(format!("{name}.old-{stamp}"));
        let mut n = 1;
        while candidate.exists() {
            n += 1;
            candidate = parent.join(format!("{name}.old-{stamp}-{n}"));
        }
        aside_to = Some(candidate);
    }
    let adopt = legacy.exists().then_some(legacy);
    Plan { target, aside, aside_to, adopt }
}

pub fn describe(p: &Plan) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let (Some(aside), Some(aside_to)) = (&p.aside, &p.aside_to) {
        lines.push(format!(
            "Move old Nexus's {} aside to {} (nothing is deleted).",
            aside.display(),
            aside_to.display()
        ));
    }
    if let Some(adopt) = &p.adopt {
        lines.push(format!("Move {} to {}.", adopt.display(), p.target.display()));
    } else {
        lines.push(format!("Create a fresh {}.", p.target.display()));
    }
    lines.join("\n")
}

/// The pid in `path/daemon.json` if that process is alive.
fn running(path: &Path) -> Option<i64> {
    let text = std::fs::read_to_string(path.join("daemon.json")).ok()?;
    let data = nx_base::json::loads(&text).ok()?;
    let pid = data.get("pid")?.as_i64().or_else(|| data.get("pid")?.as_f64().map(|f| f as i64)).or_else(|| {
        data.get("pid")?.as_str().and_then(|s| s.trim().parse::<i64>().ok())
    })?;
    if pid <= 0 {
        return None;
    }
    let ok = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    ok.then_some(pid)
}

fn check_running(p: &Plan) -> Result<()> {
    for path in [&p.aside, &p.adopt] {
        if let Some(path) = path {
            if let Some(pid) = running(path) {
                return Err(Error::expected(format!(
                    "a daemon (pid {pid}) is running from {}; stop it first",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Apply the plan once `confirm(plan)` returns true. Returns the plan (not `needed` when already migrated).
pub fn migrate(confirm: impl FnOnce(&Plan) -> Result<bool>) -> Result<Plan> {
    let p = plan(None);
    if !p.needed() {
        return Ok(p);
    }
    let is_symlink = p
        .adopt
        .as_ref()
        .is_some_and(|a| std::fs::symlink_metadata(a).is_ok_and(|m| m.file_type().is_symlink()));
    if is_symlink {
        let adopt = p.adopt.as_ref().map(|a| a.display().to_string()).unwrap_or_default();
        return Err(Error::expected(format!("{adopt} is a symlink; move its target by hand")));
    }
    check_running(&p)?;
    if !confirm(&p)? {
        return Err(Error::expected("cancelled; nothing was changed"));
    }
    let source = p.adopt.clone().unwrap_or_else(|| p.target.clone());
    if let (Some(aside), Some(aside_to)) = (&p.aside, &p.aside_to) {
        std::fs::rename(aside, aside_to).map_err(|e| {
            Error::expected(format!("could not move {}: {e}", aside.display()))
        })?;
    }
    let applied: std::io::Result<()> = (|| {
        if let Some(adopt) = &p.adopt {
            mark(adopt, &p)?;
            std::fs::rename(adopt, &p.target)?;
        } else {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).recursive(true).create(&p.target)?;
            mark(&p.target, &p)?;
        }
        Ok(())
    })();
    if let Err(exc) = applied {
        if let (Some(aside), Some(aside_to)) = (&p.aside, &p.aside_to) {
            if !aside.exists() {
                let _ = std::fs::rename(aside_to, aside);
            }
        }
        return Err(Error::expected(format!("could not move {}: {exc}", source.display())));
    }
    Ok(p)
}

fn mark(directory: &Path, p: &Plan) -> std::io::Result<()> {
    let mut record = Map::new();
    record.insert("migrated".into(), Value::from(nx_base::time::now()));
    record.insert(
        "from".into(),
        p.adopt.as_ref().map_or(Value::Null, |a| Value::String(a.display().to_string())),
    );
    record.insert(
        "old_nexus".into(),
        p.aside_to.as_ref().map_or(Value::Null, |a| Value::String(a.display().to_string())),
    );
    let mut text = nx_base::json::dumps(&Value::Object(record));
    text.push(b'\n');
    std::fs::write(directory.join(nx_base::paths::MARKER), text)
}
