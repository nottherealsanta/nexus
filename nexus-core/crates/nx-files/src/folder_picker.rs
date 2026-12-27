//! Open a native folder picker on the Core host (`folder_picker.py`).

use std::process::Stdio;

use tokio::process::Command;

/// The host cannot open a folder picker.
#[derive(Clone, Debug, PartialEq)]
pub struct PickerUnavailable(pub String);

impl std::fmt::Display for PickerUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PickerUnavailable {}

const SCRIPT: &str = "on run argv\nactivate\nif (count of argv) > 0 then\nreturn POSIX path of (choose folder with prompt \"Choose a project folder\" default location (POSIX file (item 1 of argv)))\nelse\nreturn POSIX path of (choose folder with prompt \"Choose a project folder\")\nend if\nend run";

fn command(initial: Option<&str>) -> Result<Vec<String>, PickerUnavailable> {
    let unavailable = |m: &str| PickerUnavailable(m.into());
    if cfg!(target_os = "macos") {
        let mut args = vec!["osascript".to_string(), "-e".into(), SCRIPT.into()];
        args.extend(initial.map(str::to_string));
        return Ok(args);
    }
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if !set("DISPLAY") && !set("WAYLAND_DISPLAY") {
        return Err(unavailable("No graphical display is available on the Core host"));
    }
    let which = |name: &str| {
        std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file()))
            .map(|p| p.to_string_lossy().into_owned())
    };
    if let Some(zenity) = which("zenity") {
        let mut args =
            vec![zenity, "--file-selection".into(), "--directory".into(), "--title=Choose a project folder".into()];
        args.extend(initial.map(|i| format!("--filename={}/", i.trim_end_matches('/'))));
        return Ok(args);
    }
    if let Some(kdialog) = which("kdialog") {
        return Ok(vec![kdialog, "--getexistingdirectory".into(), initial.unwrap_or("").into()]);
    }
    Err(unavailable("Neither zenity nor kdialog is installed on the Core host"))
}

/// The chosen folder, or `None` when the user cancelled. Dropping the future closes the picker.
pub async fn pick(directory: Option<&str>) -> Result<Option<String>, PickerUnavailable> {
    let initial = directory
        .filter(|d| !d.is_empty())
        .map(|d| crate::sys::realpath(nx_base::paths::expand_user(d)))
        .filter(|path| path.is_dir())
        .map(|path| path.to_string_lossy().into_owned());
    run(command(initial.as_deref())?, cfg!(target_os = "macos")).await
}

async fn run(args: Vec<String>, mac: bool) -> Result<Option<String>, PickerUnavailable> {
    let Some((program, rest)) = args.split_first() else { return Ok(None) };
    let output = Command::new(program)
        .args(rest)
        .stdin(Stdio::inherit())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| PickerUnavailable(format!("Could not launch folder picker: {e}")))?;
    let error = nx_base::compat::py_strip(&String::from_utf8_lossy(&output.stderr)).to_string();
    let code = output.status.code().unwrap_or(-1);
    if code != 0 {
        if code == 1 && (!mac || error.contains("-128") || error.to_lowercase().contains("user canceled")) {
            return Ok(None);
        }
        return Err(PickerUnavailable(if error.is_empty() {
            format!("Folder picker exited with status {code}")
        } else {
            error
        }));
    }
    let result = String::from_utf8_lossy(&output.stdout);
    let result = result.trim_end_matches('\n');
    if result.is_empty() {
        return Err(PickerUnavailable("Folder picker returned an empty path".into()));
    }
    Ok(Some(crate::sys::realpath(nx_base::paths::expand_user(result)).to_string_lossy().into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_failure_and_choice() {
        if cfg!(target_os = "macos") {
            let args = command(Some("/x y")).unwrap();
            assert_eq!(args, ["osascript", "-e", SCRIPT, "/x y"]);
        }
        let sh = |script: &str| vec!["/bin/sh".to_string(), "-c".into(), script.into()];
        assert_eq!(run(sh("exit 1"), false).await, Ok(None));
        assert_eq!(run(sh("echo 'User canceled. (-128)' >&2; exit 1"), true).await, Ok(None));
        assert_eq!(run(sh("echo boom >&2; exit 1"), true).await, Err(PickerUnavailable("boom".into())));
        assert_eq!(run(sh("exit 3"), false).await, Err(PickerUnavailable("Folder picker exited with status 3".into())));
        assert_eq!(run(sh("echo /"), false).await, Ok(Some("/".into())));
        assert!(run(sh("echo"), false).await.is_err());
    }
}
