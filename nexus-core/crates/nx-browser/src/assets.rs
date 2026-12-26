//! The non-Rust files the browser code ships: the extension, the theme, the in-page JavaScript and the
//! browser-use launcher. They are compiled into the binary, and the ones another process reads are written under
//! the Nexus home on use.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

macro_rules! asset {
    ($name:literal) => {
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/", $name))
    };
}
pub(crate) use asset;

macro_rules! files {
    ($($name:literal),* $(,)?) => {
        &[$(($name, asset!($name))),*]
    };
}

/// `(path under the assets folder, contents)` of every file written out.
pub const FILES: &[(&str, &str)] = files![
    "browser_launch.py",
    "browser_extension/background.js",
    "browser_extension/content.js",
    "browser_extension/manifest.json",
    "browser_extension/offscreen.html",
    "browser_extension/offscreen.js",
    "browser_theme/manifest.json",
];

/// Make `<home>/browser/assets/` hold exactly the compiled-in files and return it. Blocking.
pub fn unpack(home: &Path) -> io::Result<PathBuf> {
    let root = home.join("browser/assets");
    for (name, text) in FILES {
        let path = root.join(name);
        if fs::read(&path).is_ok_and(|found| found == text.as_bytes()) {
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        nx_base::files::write_atomic(&path, text.as_bytes(), 0o600).map_err(io::Error::other)?;
    }
    // A file an older version shipped would be loaded with the extension.
    for folder in ["browser_extension", "browser_theme"] {
        for entry in fs::read_dir(root.join(folder))? {
            let entry = entry?;
            let name = format!("{folder}/{}", entry.file_name().to_string_lossy());
            if !FILES.iter().any(|(known, _)| *known == name) && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(root)
}
