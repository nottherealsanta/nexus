//! Where Nexus keeps machine state: `$NEXUS10_HOME` or `~/.nexus` (`paths.py`).

use std::io::Write;
use std::path::{Path, PathBuf};

pub const MARKER: &str = ".nexus10-home";

#[derive(Debug, thiserror::Error)]
pub enum HomeError {
    /// `~/.nexus` still belongs to old Nexus, or a pre-release `~/.nexus10` has not been moved in.
    #[error("{} is not set up for Nexus 0.10 ({held}); run `nexus migrate`", .path.display())]
    NotMigrated { path: PathBuf, held: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// `Path.home()`.
pub fn user_home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// `Path(text).expanduser()` for `~` and `~/…` (other users' homes are left as they are).
pub fn expand_user(text: &str) -> PathBuf {
    match text.strip_prefix('~') {
        Some("") => user_home(),
        Some(rest) if rest.starts_with('/') => user_home().join(rest.trim_start_matches('/')),
        _ => PathBuf::from(text),
    }
}

pub fn default_home() -> PathBuf {
    user_home().join(".nexus")
}

/// Where pre-release builds of 0.10 kept state.
pub fn legacy_home() -> PathBuf {
    user_home().join(".nexus10")
}

pub fn claimed(path: &Path) -> bool {
    path.join(MARKER).is_file()
}

pub fn home() -> Result<PathBuf, HomeError> {
    let path = match std::env::var("NEXUS10_HOME") {
        Ok(v) if !v.is_empty() => expand_user(&v),
        _ => default_home(),
    };
    if path.starts_with(default_home()) {
        require_claimed(&default_home(), &legacy_home())?;
    }
    Ok(path)
}

fn require_claimed(default: &Path, legacy: &Path) -> Result<(), HomeError> {
    if claimed(default) {
        return Ok(());
    }
    if !default.exists() && !legacy.exists() {
        crate::files::private_dir(default)?;
        std::fs::File::create(default.join(MARKER))?.write_all(b"{}\n")?;
        return Ok(());
    }
    let held = if default.exists() {
        "old Nexus's state".to_string()
    } else {
        format!("a pre-release 0.10 home at {}", legacy.display())
    };
    Err(HomeError::NotMigrated { path: default.to_owned(), held })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_only_a_fresh_home() {
        let dir = tempfile::tempdir().unwrap();
        let (default, legacy) = (dir.path().join(".nexus"), dir.path().join(".nexus10"));
        require_claimed(&default, &legacy).unwrap();
        assert!(claimed(&default));
        std::fs::remove_file(default.join(MARKER)).unwrap();
        assert!(require_claimed(&default, &legacy).is_err());
    }
}
