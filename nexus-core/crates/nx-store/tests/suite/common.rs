use std::path::PathBuf;
use std::sync::OnceLock;

/// One scratch `NEXUS10_HOME` for the whole binary: blobs must never land in the real home.
pub fn home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("nx-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        // SAFETY: set once, before any test reads the environment through `home()`.
        unsafe { std::env::set_var("NEXUS10_HOME", &path) };
        path
    })
}
