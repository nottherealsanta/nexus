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
        if let Some(path) = path
            && let Some(pid) = running(path) {
                return Err(Error::expected(format!(
                    "a daemon (pid {pid}) is running from {}; stop it first",
                    path.display()
                )));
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
        if let (Some(aside), Some(aside_to)) = (&p.aside, &p.aside_to)
            && !aside.exists() {
                let _ = std::fs::rename(aside_to, aside);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{lock, Scratch};
    use std::os::unix::fs::PermissionsExt;

    fn old_nexus(user: &Path) -> PathBuf {
        let path = user.join(".nexus");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("nexus.db"), "old nexus database").unwrap();
        path
    }

    fn prerelease(user: &Path) -> PathBuf {
        let path = user.join(".nexus10");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(path.join("auth.json"), "{\"codex\": {}}").unwrap();
        std::fs::write(path.join("nexus.db"), "0.10 database").unwrap();
        path
    }

    #[test]
    fn a_fresh_machine_gets_a_marked_private_home() {
        let _guard = lock();
        let mut scratch = Scratch::new(&[]);
        scratch.unset("NEXUS10_HOME");
        let home = nx_base::paths::home().unwrap();
        assert_eq!(home, scratch.user_home().join(".nexus"));
        assert!(home.join(nx_base::paths::MARKER).is_file());
        let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert_eq!(nx_base::paths::home().unwrap(), home);
    }

    #[test]
    fn old_nexus_is_never_used_before_migrating() {
        let _guard = lock();
        let mut scratch = Scratch::new(&[]);
        scratch.unset("NEXUS10_HOME");
        old_nexus(&scratch.user_home());
        let error = nx_base::paths::home().unwrap_err().to_string();
        assert!(error.contains("nexus migrate"), "{error}");
        assert!(!scratch.user_home().join(".nexus").join(nx_base::paths::MARKER).exists());
    }

    #[test]
    fn a_prerelease_home_is_not_silently_abandoned() {
        let _guard = lock();
        let mut scratch = Scratch::new(&[]);
        scratch.unset("NEXUS10_HOME");
        prerelease(&scratch.user_home());
        let error = nx_base::paths::home().unwrap_err().to_string();
        assert!(error.contains("pre-release"), "{error}");
        assert!(!scratch.user_home().join(".nexus").exists());
    }

    #[test]
    fn migrating_moves_old_nexus_aside_and_the_prerelease_home_in() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        let old = old_nexus(&scratch.user_home());
        let pre = prerelease(&scratch.user_home());
        let mut asked = Vec::new();
        let plan = migrate(|p| {
            asked.push(p.clone());
            Ok(true)
        })
        .unwrap();
        assert_eq!(asked, vec![plan.clone()]);
        assert!(plan.needed());
        let aside_to = plan.aside_to.clone().unwrap();
        assert!(aside_to.file_name().unwrap().to_string_lossy().starts_with(".nexus.old-"));
        assert_eq!(std::fs::read_to_string(aside_to.join("nexus.db")).unwrap(), "old nexus database");
        assert_eq!(std::fs::read_to_string(old.join("nexus.db")).unwrap(), "0.10 database");
        assert!(old.join("auth.json").exists());
        assert!(!pre.exists());
        let record: Value = nx_base::json::loads(&std::fs::read_to_string(old.join(nx_base::paths::MARKER)).unwrap()).unwrap();
        assert_eq!(record["from"].as_str().unwrap(), pre.display().to_string());
        assert_eq!(record["old_nexus"].as_str().unwrap(), aside_to.display().to_string());
        assert!(!aside_to.join(nx_base::paths::MARKER).exists());
    }

    #[test]
    fn migrating_with_only_old_nexus_leaves_a_fresh_home() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        old_nexus(&scratch.user_home());
        let plan = migrate(|_| Ok(true)).unwrap();
        let aside_to = plan.aside_to.unwrap();
        assert!(aside_to.join("nexus.db").exists());
        let target = scratch.user_home().join(".nexus");
        let names: Vec<String> = std::fs::read_dir(&target)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![nx_base::paths::MARKER.to_string()]);
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn migrating_with_only_a_prerelease_home_moves_it_in() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        prerelease(&scratch.user_home());
        let plan = migrate(|_| Ok(true)).unwrap();
        assert!(plan.aside_to.is_none());
        assert_eq!(
            std::fs::read_to_string(scratch.user_home().join(".nexus/nexus.db")).unwrap(),
            "0.10 database"
        );
    }

    #[test]
    fn declining_changes_nothing() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        let old = old_nexus(&scratch.user_home());
        let pre = prerelease(&scratch.user_home());
        let error = migrate(|_| Ok(false)).unwrap_err().to_string();
        assert!(error.contains("nothing was changed"), "{error}");
        assert!(old.join("nexus.db").exists() && pre.join("nexus.db").exists());
        assert!(!old.join(nx_base::paths::MARKER).exists() && !pre.join(nx_base::paths::MARKER).exists());
    }

    #[test]
    fn a_migrated_home_needs_nothing_and_never_asks() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        prerelease(&scratch.user_home());
        migrate(|_| Ok(true)).unwrap();
        let plan = migrate(|_| panic!("asked twice")).unwrap();
        assert!(!plan.needed());
    }

    #[test]
    fn the_aside_name_never_overwrites_an_earlier_one() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        old_nexus(&scratch.user_home());
        let first = plan(Some(1_000_000.0));
        std::fs::create_dir_all(first.aside_to.as_ref().unwrap()).unwrap();
        let second = plan(Some(1_000_000.0));
        assert_ne!(second.aside_to, first.aside_to);
        assert!(second.aside_to.unwrap().to_string_lossy().ends_with("-2"));
    }

    #[test]
    fn a_running_daemon_blocks_migration() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        old_nexus(&scratch.user_home());
        prerelease(&scratch.user_home());
        std::fs::write(
            scratch.user_home().join(".nexus10/daemon.json"),
            format!("{{\"pid\": {}}}", std::process::id()),
        )
        .unwrap();
        let error = migrate(|_| panic!("asked while a daemon runs")).unwrap_err().to_string();
        assert!(error.contains("daemon"), "{error}");
        assert!(scratch.user_home().join(".nexus10/nexus.db").exists());
    }

    #[test]
    fn a_stale_daemon_file_does_not_block() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        prerelease(&scratch.user_home());
        let mut stale = std::process::Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        stale.wait().unwrap();
        std::fs::write(
            scratch.user_home().join(".nexus10/daemon.json"),
            format!("{{\"pid\": {}}}", stale.id()),
        )
        .unwrap();
        migrate(|_| Ok(true)).unwrap();
        assert!(scratch.user_home().join(".nexus").join(nx_base::paths::MARKER).exists());
    }

    #[test]
    fn a_symlinked_prerelease_home_is_refused() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        let target = scratch.user_home().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, scratch.user_home().join(".nexus10")).unwrap();
        let error = migrate(|_| Ok(true)).unwrap_err().to_string();
        assert!(error.contains("symlink"), "{error}");
        assert!(!scratch.user_home().join(".nexus").exists());
    }

    #[test]
    fn a_failed_move_puts_old_nexus_back() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        let old = old_nexus(&scratch.user_home());
        let pre = prerelease(&scratch.user_home());
        // The marker cannot be written into a read-only pre-release home, so the move fails after `aside`.
        std::fs::set_permissions(&pre, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = migrate(|_| Ok(true));
        std::fs::set_permissions(&pre, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err().to_string();
        assert!(error.contains("could not move"), "{error}");
        assert!(old.join("nexus.db").exists());
        assert!(pre.join("nexus.db").exists());
    }
}
