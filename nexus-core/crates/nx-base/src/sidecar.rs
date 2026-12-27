//! Where the Python sidecar's interpreter is (`nexus-core/sidecar/`).

use std::path::{Path, PathBuf};

pub const SIDECAR_ENV: &str = "NEXUS_SIDECAR_PYTHON";

/// `NEXUS_SIDECAR_PYTHON`, then `<prefix>/share/nexus/sidecar/.venv` beside an installed `<prefix>/bin/nexus`, then
/// `sidecar/.venv` in the checkout this binary was built from.
pub fn sidecar_python() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).ok();
    find(std::env::var_os(SIDECAR_ENV).map(PathBuf::from), exe.as_deref(), Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn find(named: Option<PathBuf>, exe: Option<&Path>, manifest: &Path) -> Result<PathBuf, String> {
    if let Some(named) = named.filter(|p| !p.as_os_str().is_empty()) {
        if named.is_file() {
            return Ok(named);
        }
        return Err(format!("{SIDECAR_ENV} is {}, which is not a file", named.display()));
    }
    // `manifest` is <checkout>/nexus-core/crates/nx-base.
    let mut folders: Vec<PathBuf> = manifest.ancestors().nth(2).map(|core| core.join("sidecar")).into_iter().collect();
    if let Some(prefix) = exe.and_then(|e| e.parent()).and_then(Path::parent) {
        folders.insert(0, prefix.join("share/nexus/sidecar"));
    }
    if let Some(found) = folders.iter().map(|f| f.join(".venv/bin/python")).find(|p| p.is_file()) {
        return Ok(found);
    }
    let folder = folders.iter().find(|f| f.join("pyproject.toml").is_file()).or_else(|| folders.last());
    let folder = folder.map(|f| f.display().to_string()).unwrap_or_else(|| "sidecar".into());
    Err(format!(
        "the Python sidecar is not installed: no interpreter at {folder}/.venv. Run `uv sync --project {folder}` \
         (needs uv and Python 3.13 or newer), or set {SIDECAR_ENV}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_error() {
        let dir = std::env::temp_dir().join(format!("nx-sidecar-{}", std::process::id()));
        let venv = dir.join("share/nexus/sidecar/.venv/bin");
        std::fs::create_dir_all(&venv).unwrap();
        std::fs::write(venv.join("python"), "").unwrap();
        let exe = dir.join("bin/nexus");
        let none = dir.join("a/b/c");
        assert_eq!(find(None, Some(&exe), &none).unwrap(), venv.join("python"));
        assert!(find(Some(dir.join("missing")), Some(&exe), &none).unwrap_err().contains(SIDECAR_ENV));
        assert!(find(None, None, &none).unwrap_err().contains("uv sync"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
