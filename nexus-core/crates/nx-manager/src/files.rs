//! The Manager's two user-editable files under `<home>/manager/`: `memory.md` (lasting facts about the user and
//! their world, injected into the Manager's context and voice calls) and `soul.md` (the assistant's personality,
//! injected into every voice call and into the Manager's user-side context). Everything here blocks on the file
//! system.

use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use nx_base::compat::{is_py_space, py_strip};
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn write_atomic(target: &Path, text: &str) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| io::Error::other("the file has no directory"))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("manager");
    let temporary = parent.join(format!(".{name}.{}.tmp", nx_store::new_id("tmp")));
    let written = (|| {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
        file.write_all(text.as_bytes())?;
        std::fs::rename(&temporary, target)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary); // the write already failed; that error is the one returned
    }
    written
}

/// Text cut to `limit` characters, saying so.
fn bounded(text: &str, limit: usize, what: &str) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let cut: String = text.chars().take(limit - 1).collect();
    format!("{}…\n[{what} clipped]", cut.trim_end_matches(is_py_space))
}

fn replace(path: &Path, text: &str, limit: usize, what: &str) -> Result<String, String> {
    let clean = py_strip(text);
    let count = clean.chars().count();
    if count > limit {
        return Err(format!("{what} is {count} characters; the limit is {limit}"));
    }
    let body = if clean.is_empty() { String::new() } else { format!("{clean}\n") };
    write_atomic(path, &body).map_err(|e| e.to_string())?;
    Ok(clean.to_owned())
}

pub mod memory {
    use super::*;

    pub const MAX_MEMORY_CHARS: usize = 8000;

    pub fn memory_path(home: &Path) -> PathBuf {
        memory_path_for(home, "nex")
    }

    pub fn memory_path_for(home: &Path, agent_id: &str) -> PathBuf {
        crate::general::memory_path(home, agent_id)
    }

    /// The file's text, stripped and bounded; missing or unreadable is empty.
    pub fn read_memory(path: &Path) -> String {
        read_memory_checked(path).unwrap_or_default()
    }

    /// Like `read_memory`, but a missing file is empty while an unreadable file is an error.
    pub fn read_memory_checked(path: &Path) -> io::Result<String> {
        crate::general::refuse_escaping_symlink(path).map_err(io::Error::other)?;
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(bounded(py_strip(&text), MAX_MEMORY_CHARS, "memory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error),
        }
    }

    /// sha256 hex of the file's bytes; a missing or unreadable file counts as empty.
    pub fn memory_revision(path: &Path) -> String {
        if crate::general::refuse_escaping_symlink(path).is_err() {
            return sha256_hex(&[]);
        }
        sha256_hex(&std::fs::read(path).unwrap_or_default())
    }

    /// Replace the memory file; returns the written (stripped) text.
    pub fn write_memory(text: &str, path: &Path) -> Result<String, String> {
        crate::general::refuse_escaping_symlink(path)?;
        replace(path, text, MAX_MEMORY_CHARS, "memory")
    }

    fn write_lines(path: &Path, lines: &[&str]) -> Result<(), String> {
        let joined = lines.join("\n");
        let body = joined.trim_end_matches(is_py_space);
        let body = if body.is_empty() { String::new() } else { format!("{body}\n") };
        write_atomic(path, &body).map_err(|e| e.to_string())
    }

    pub fn format_line(text: &str, episode_id: &str, now: f64) -> String {
        let joined = text.split(is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        let clean = joined.strip_prefix("- ").or_else(|| joined.strip_prefix("* ")).map_or(joined.as_str(), py_strip);
        let mut fact = clean.to_owned();
        if fact.chars().count() > 500 {
            let cut: String = fact.chars().take(499).collect();
            fact = format!("{}…", cut.trim_end_matches(is_py_space));
        }
        let day = nx_base::time::local_strftime("%Y-%m-%d", now);
        format!("- {fact} ({day}, {episode_id})")
    }

    /// Append one remembered fact; returns the line written.
    pub fn add(text: &str, episode_id: &str, now: f64, path: &Path) -> Result<String, String> {
        crate::general::refuse_escaping_symlink(path)?;
        let line = format_line(text, episode_id, now);
        // An existing file that cannot be read is not overwritten.
        let existing = match std::fs::read_to_string(path) {
            Ok(existing) => existing,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.to_string()),
        };
        let mut lines: Vec<&str> =
            if py_strip(&existing).is_empty() { Vec::new() } else { existing.trim_end_matches('\n').lines().collect() };
        lines.push(&line);
        write_lines(path, &lines)?;
        Ok(line)
    }

    /// Remove lines containing `query` (case-insensitive); returns the removed lines.
    pub fn forget(query: &str, path: &Path) -> Result<Vec<String>, String> {
        crate::general::refuse_escaping_symlink(path)?;
        let Ok(original) = std::fs::read_to_string(path) else { return Ok(Vec::new()) };
        let needle = caseless::default_case_fold_str(py_strip(query));
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let (removed, kept): (Vec<&str>, Vec<&str>) =
            original.lines().partition(|line| caseless::default_case_fold_str(line).contains(&needle));
        if !removed.is_empty() {
            write_lines(path, &kept)?;
        }
        Ok(removed.into_iter().map(str::to_owned).collect())
    }
}

pub mod soul {
    use super::*;

    pub const MAX_SOUL_CHARS: usize = crate::general::MAX_BODY_CHARS;

    pub fn soul_path(home: &Path) -> PathBuf {
        soul_path_for(home, "nex")
    }

    pub fn soul_path_for(home: &Path, agent_id: &str) -> PathBuf {
        crate::general::agent_path(home, agent_id)
    }

    /// Nex's built-in character body.
    pub fn default_soul() -> String {
        crate::general::builtin_nex().body
    }

    /// The built-in character body of an agent, empty for a user-only agent.
    pub fn default_soul_for(agent_id: &str) -> String {
        crate::general::builtin_agent(agent_id).map(|agent| agent.body).unwrap_or_default()
    }

    /// Nex's soul body from `agent.md`; creates a user copy when `create` and absent.
    pub fn read_soul(path: &Path, create: bool) -> String {
        read_soul_for(path, "nex", create)
    }

    /// Like `read_soul` for any agent.
    pub fn read_soul_for(path: &Path, agent_id: &str, create: bool) -> String {
        read_soul_checked_for(path, agent_id, create).unwrap_or_else(|_| default_soul_for(agent_id))
    }

    /// Like `read_soul`, but an unreadable or broken file is an error and an absent one uses the built-in.
    pub fn read_soul_checked(path: &Path, create: bool) -> io::Result<String> {
        read_soul_checked_for(path, "nex", create)
    }

    pub fn read_soul_checked_for(path: &Path, agent_id: &str, create: bool) -> io::Result<String> {
        if create && !path.exists() {
            // Best effort: an unwritable home still gets the built-in text below.
            let _ = crate::general::write_body(path, agent_id, &default_soul_for(agent_id));
        }
        crate::general::read_body(path, agent_id).map_err(io::Error::other)
    }

    /// sha256 hex of the file's bytes; absent or unreadable uses the effective text.
    pub fn soul_revision(path: &Path, text: Option<&str>) -> String {
        soul_revision_for(path, "nex", text)
    }

    pub fn soul_revision_for(path: &Path, agent_id: &str, text: Option<&str>) -> String {
        match std::fs::read(path) {
            Ok(data) => sha256_hex(&data),
            Err(_) => match text {
                Some(text) => sha256_hex(text.as_bytes()),
                None => sha256_hex(read_soul_for(path, agent_id, false).as_bytes()),
            },
        }
    }

    /// Replace Nex's body, keeping the frontmatter; creates a user copy of the built-in first if absent.
    pub fn write_soul(text: &str, path: &Path) -> Result<String, String> {
        write_soul_for(text, path, "nex")
    }

    pub fn write_soul_for(text: &str, path: &Path, agent_id: &str) -> Result<String, String> {
        crate::general::write_body(path, agent_id, text)
    }
}

#[cfg(test)]
mod tests {
    use super::{memory, soul};

    #[test]
    fn memory_keeps_hand_written_lines_and_refuses_too_much() {
        let dir = tempfile::tempdir().unwrap();
        let path = memory::memory_path(dir.path());
        memory::write_memory("by hand", &path).unwrap();
        let line = memory::add("- Prefers   metric units", "ses_1", 0.0, &path).unwrap();
        assert!(line.starts_with("- Prefers metric units (19") && line.ends_with(", ses_1)"));
        assert_eq!(memory::forget("METRIC", &path).unwrap(), [line]);
        assert_eq!(memory::read_memory(&path), "by hand");
        assert_eq!(
            memory::write_memory(&"x".repeat(8001), &path).unwrap_err(),
            "memory is 8001 characters; the limit is 8000"
        );
        let soul_file = soul::soul_path(dir.path());
        assert_eq!(soul::read_soul(&soul_file, true), soul::default_soul());
        assert!(soul_file.exists());

        // Another agent has its own memory and character files and never falls back to Nex's.
        let annie_memory = memory::memory_path_for(dir.path(), "annie");
        let annie_soul = soul::soul_path_for(dir.path(), "annie");
        assert!(annie_memory.ends_with("general/annie/memory.md"));
        assert!(annie_soul.ends_with("general/annie/agent.md"));
        assert_ne!(annie_memory, path);
        memory::write_memory("Annie's fact", &annie_memory).unwrap();
        assert_eq!(memory::read_memory(&annie_memory), "Annie's fact");
        assert_eq!(memory::read_memory(&memory::memory_path(dir.path())), "by hand");
        assert_eq!(soul::read_soul_for(&annie_soul, "annie", false), soul::default_soul_for("annie"));
        assert!(!soul::read_soul_for(&annie_soul, "annie", false).contains("calm, dry"));
    }
}
