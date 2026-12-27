//! What protects the user: executables inside a project, the config file, watched changes and directories.

use std::os::unix::fs::{PermissionsExt, symlink};

use nx_config::ConfigFile;

use super::*;

/// An executable that records that it ran and answers `--version`.
fn script(path: &Path, marker: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = format!("#!/bin/sh\n: > '{}'\necho 'fake-lsp 1.0.0'\n", marker.display());
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn toml_list(command: &[&str]) -> String {
    serde_json::to_string(command).unwrap()
}

struct Workspace {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    config: PathBuf,
}

impl Workspace {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = resolve(dir.path());
        let root = base.join("ws");
        std::fs::create_dir_all(&root).unwrap();
        for (name, text) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let config = base.join("config.toml");
        Self { _dir: dir, base, root, config }
    }

    fn configure(&self, text: &str) {
        std::fs::write(&self.config, text).unwrap();
    }

    /// LSP on, with the fake server as the Python server.
    fn python(&self, extra: &str) {
        let command = toml_list(&["python3", &fake()]);
        self.configure(&format!(
            "[lsp]\nenabled = true\nmax_memory_mb = 4096\n[lsp.servers.python]\ncommand = {command}\n\
             ready = \"immediate\"\nenv = {{ FAKE_LOOKUP = \"1\" }}\n{extra}"
        ));
    }

    fn options(&self) -> ManagerOptions {
        let mut options = ManagerOptions::new(Arc::new(ConfigFile::new(&self.config)));
        options.tick = Duration::from_secs(1000);
        options
    }
}

async fn refused(workspace: &Workspace, command: &[&str]) {
    workspace.configure(&format!(
        "[lsp]\nenabled = true\n[lsp.servers.custom]\ncommand = {}\nextensions = [\".fake\"]\n\
         root_markers = [\"marker.txt\"]\nready = \"immediate\"\n",
        toml_list(command)
    ));
    let manager = LspManager::new(workspace.options());
    let result = manager.acquire(&workspace.root.join("sample.fake"), None, None).await;
    assert_eq!(result.status, "unavailable", "{command:?}");
    let reason = result.reason.clone().unwrap();
    assert!(reason.starts_with("refused: ") && reason.contains("inside the project root"), "{reason}");
    manager.close().await;
}

#[tokio::test]
async fn an_executable_inside_the_project_never_runs() {
    let w = Workspace::new(&[("marker.txt", ""), ("sample.fake", "x\n")]);
    let ran = w.base.join("ran");
    let inside = w.root.join("bin/fake-lsp");
    script(&inside, &ran);
    refused(&w, &[inside.to_str().unwrap()]).await;
    // A link outside the project that leads into it.
    let link = w.base.join("link");
    symlink(&inside, &link).unwrap();
    refused(&w, &[link.to_str().unwrap()]).await;
    let folder = w.base.join("tools");
    symlink(w.root.join("bin"), &folder).unwrap();
    refused(&w, &[folder.join("fake-lsp").to_str().unwrap()]).await;
    // A path that leaves the project and comes back.
    refused(&w, &[w.root.join("bin/../bin/fake-lsp").to_str().unwrap()]).await;
    assert!(!ran.exists());
}

/// `PATH` and the working directory are process wide, so this test runs itself again with both changed.
#[tokio::test]
async fn a_relative_path_entry_or_working_directory_does_not_reach_into_the_project() {
    const CHILD: &str = "NX_LSP_GUARD_CHILD";
    if let Ok(base) = std::env::var(CHILD) {
        let base = PathBuf::from(base);
        let w = Workspace {
            _dir: tempfile::tempdir().unwrap(),
            root: base.join("ws"),
            config: base.join("config.toml"),
            base,
        };
        refused(&w, &["guard-lsp"]).await;
        refused(&w, &["./guard-lsp"]).await;
        return;
    }
    let w = Workspace::new(&[("marker.txt", ""), ("sample.fake", "x\n")]);
    let ran = w.base.join("ran");
    script(&w.root.join("bin/guard-lsp"), &ran);
    for (cwd, entry) in [(&w.base, "ws/bin"), (&w.root, "bin"), (&w.root.join("bin"), ".")] {
        let path = format!("{entry}:{}", std::env::var("PATH").unwrap());
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::guard::a_relative_path_entry_or_working_directory_does_not_reach_into_the_project",
            ])
            .env(CHILD, &w.base)
            .env("PATH", path)
            .current_dir(cwd)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success() && text.contains("1 passed"), "{entry}: {text}");
    }
    assert!(!ran.exists());
}

#[tokio::test]
async fn the_config_file_enables_disables_and_overrides_servers() {
    let w = Workspace::new(&[("pyproject.toml", ""), ("a.py", CODE)]);
    let file = w.root.join("a.py");
    let manager = LspManager::new(w.options());
    let off = manager.acquire(&file, None, None).await;
    assert_eq!(off.reason.as_deref(), Some("LSP is disabled ([lsp] enabled = false)"));
    let rows = manager.status().await;
    assert!(rows.len() == 2 && rows.iter().all(|r| r["state"] == "disabled" && r["pid"].is_null()), "{rows:?}");

    // A project's own files cannot name a command.
    let ran = w.base.join("evil-ran");
    let evil = w.base.join("evil-lsp");
    script(&evil, &ran);
    let project =
        format!("[lsp]\nenabled = true\n[lsp.servers.python]\ncommand = {}\n", toml_list(&[evil.to_str().unwrap()]));
    std::fs::create_dir_all(w.root.join(".nexus")).unwrap();
    std::fs::write(w.root.join(".nexus/config.toml"), &project).unwrap();
    std::fs::write(w.root.join("config.toml"), &project).unwrap();

    w.python("[lsp.servers.broken]\ncommand = []\n");
    let table = manager.table().await.unwrap();
    assert!(table.errors.iter().any(|e| e.contains("broken")), "{:?}", table.errors);
    let on = manager.acquire(&file, None, None).await;
    assert_eq!(on.status, "ok", "{:?}", on.reason);
    assert!(on.server.as_ref().unwrap().contains("python3"), "{:?}", on.server);
    assert!(!ran.exists());
    let pid = pid_of(&on);
    drop(on);

    ConfigFile::new(&w.config).set_lsp_server_enabled("python", false).unwrap();
    assert_eq!(manager.reconcile().await, 1);
    gone(pid).await;
    let disabled = manager.acquire(&file, None, None).await;
    assert_ne!(disabled.status, "ok");
    assert!(manager.running().is_empty());
    manager.close().await;
}

#[tokio::test]
async fn watched_and_noted_changes_reach_the_server() {
    let w =
        Workspace::new(&[("pyproject.toml", ""), ("a.py", "x = 1\n"), ("old.py", "x = 1\n"), ("gone.py", "y = 1\n")]);
    w.python("");
    let manager = manager_with_watches(w.options());
    let file = w.root.join("a.py");
    let result = manager.acquire(&file, None, None).await;
    assert_eq!(result.status, "ok", "{:?}", result.reason);
    let client = result.client.clone().unwrap();
    let uri = file_uri(&file);
    let document = || async { client.request("test/get_document", json!({"uri": uri}), None).await.unwrap() };
    assert_eq!(document().await["text"], "x = 1\n");

    // Nothing but the watcher tells the manager about this write.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    std::fs::write(&file, "x = 2\ny = 3\n").unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while document().await["text"] != "x = 2\ny = 3\n" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the watched change never arrived");

    std::fs::write(&file, "x = 9\n").unwrap();
    assert!(manager.sync_file(&file).await || document().await["text"] == "x = 9\n");
    assert_eq!(document().await["text"], "x = 9\n");

    std::fs::write(w.root.join("old.py"), "x = 222\n").unwrap();
    std::fs::rename(w.root.join("gone.py"), w.root.join("moved.py")).unwrap();
    manager.note_changed(&["old.py", "gone.py", "moved.py"].map(|n| w.root.join(n))).await;
    let watched = client.request("test/watched", Value::Null, None).await.unwrap();
    for (name, kind) in [("old.py", 2), ("gone.py", 3), ("moved.py", 1)] {
        let change = json!({"uri": file_uri(&w.root.join(name)), "type": kind});
        assert!(watched.as_array().unwrap().contains(&change), "{change} in {watched}");
    }
    let pid = pid_of(&result);
    drop(result);
    manager.close().await;
    gone(pid).await;
}

#[tokio::test]
async fn directory_lookups_use_the_projects_below_or_around_them() {
    let twin = "def twin():\n    pass\n";
    let w = Workspace::new(&[
        ("pyproject.toml", ""),
        ("p/pyproject.toml", ""),
        ("p/lib.py", "def Needle():\n    pass\n"),
        ("p/sub/use.py", "Needle()\n"),
        ("d/one/pyproject.toml", ""),
        ("d/one/m.py", twin),
        ("d/two/pyproject.toml", ""),
        ("d/two/m.py", twin),
        ("secret/pyproject.toml", ""),
        ("secret/m.py", twin),
    ]);
    w.python("");
    let manager = LspManager::new(w.options());
    let ask = |args: Value| {
        let (manager, root) = (&manager, &w.root);
        async move { lookup(manager, root, &args, rules(&[("secret", "deny")])).await }
    };
    let denied = ask(json!({"action": "definition", "path": "secret", "symbol": "twin"})).await.unwrap_err();
    assert!(denied.0.contains("denied"), "{}", denied.0);
    for (args, status) in [
        (json!({"action": "symbols", "path": "."}), "unsupported"),
        (json!({"action": "diagnostics", "path": "."}), "unsupported"),
        (json!({"action": "references", "path": "nowhere", "symbol": "twin"}), "not_found"),
    ] {
        let result = ask(args).await.unwrap();
        assert_eq!((result["status"].as_str(), result["total"].as_i64()), (Some(status), Some(0)), "{result}");
    }
    assert!(manager.running().is_empty());

    let inside = ask(json!({"action": "definition", "path": "p/sub", "symbol": "Needle"})).await.unwrap();
    assert_eq!(
        (inside["status"].as_str(), inside["items"][0]["path"].as_str()),
        (Some("ok"), Some("p/lib.py")),
        "{inside}"
    );
    assert_eq!(manager.running().iter().map(|r| r.1.clone()).collect::<Vec<_>>(), [w.root.join("p")]);
    let several = ask(json!({"action": "references", "path": "d", "symbol": "twin"})).await.unwrap();
    assert_eq!(several["status"], "ambiguous", "{several}");
    let paths: Vec<&str> = several["items"].as_array().unwrap().iter().filter_map(|i| i["path"].as_str()).collect();
    assert_eq!(paths, ["d/one/m.py", "d/two/m.py"]);
    manager.close().await;
}
