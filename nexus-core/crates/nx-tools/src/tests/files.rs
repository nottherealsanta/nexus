//! `test_tools.py`, `test_search_tools.py`, `test_patch_diff.py` and the edit half of `test_edit_diff_channel.py`.

use super::*;

async fn run(name: &str, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
    let tools = crate::default_tools(Arc::new(DefaultSettings));
    tools.iter().find(|t| t.spec().name == name).unwrap().run(args, ctx.clone()).await
}

async fn out(name: &str, args: Value, ctx: &ToolContext) -> String {
    text(run(name, args, ctx).await)
}

fn put(ctx: &ToolContext, name: &str, content: &str) {
    let path = ctx.workspace.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn get(ctx: &ToolContext, name: &str) -> String {
    std::fs::read_to_string(ctx.workspace.join(name)).unwrap()
}

#[tokio::test]
async fn confinement_and_missing_path_hints() {
    // Not under TMPDIR, which writes may use as scratch.
    let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")).unwrap();
    let outer = ToolContext::new(dir.path().canonicalize().unwrap());
    let ctx = ToolContext::new(outer.workspace.join("ws"));
    // Its own repository, so the ignore rules around the build folder do not apply.
    let git = std::process::Command::new("git").args(["init", "-q"]).current_dir(&outer.workspace).status().unwrap();
    assert!(git.success());
    std::fs::create_dir_all(outer.workspace.join("neighbour")).unwrap();
    for name in ["nexus-nsh/App.tsx", "core/nexus/loop.py", "core/nexus/llmhub/types.py", ".agents/skills/x/SKILL.md"] {
        put(&ctx, name, "x\n");
    }
    for (tool, args, expected) in [
        ("read", json!({"path": "nexus-nsh/src/App.tsx"}), "did you mean nexus-nsh/App.tsx?"),
        ("read", json!({"path": "core/nexus/loop/types.py"}), "did you mean core/nexus/llmhub/types.py?"),
        (
            "read",
            json!({"path": "core/nexus/loop"}),
            "core/nexus/loop does not exist; did you mean core/nexus/loop.py?",
        ),
        ("grep", json!({"pattern": "x", "path": "core/nexus/loop/types.py"}), "core/nexus/llmhub/types.py?"),
        (
            "edit",
            json!({"path": "nexus-nsh/src/App.tsx", "old_string": "a", "new_string": "b"}),
            "did you mean nexus-nsh/App.tsx?",
        ),
        (
            "patch",
            json!({"patch": "*** Begin Patch\n*** Update File: src/App.tsx\n@@\n-a\n+b\n*** End Patch"}),
            "Update File src/App.tsx: does not exist; did you mean nexus-nsh/App.tsx?",
        ),
        ("read", json!({"path": ".agents/skills/y/SKILL.md"}), "did you mean .agents/skills/x/SKILL.md?"),
        ("read", json!({"path": "../neighbor"}), "neighbour?"),
    ] {
        let message = out(tool, args, &ctx).await;
        assert!(message.starts_with("error:") && message.ends_with(expected), "{tool}: {message}");
    }
    assert_eq!(
        out("read", json!({"path": "nothing-like-it.md"}), &ctx).await,
        "error: nothing-like-it.md does not exist"
    );
    for (tool, args) in [
        ("write", json!({"path": "../neighbour/w", "content": "x"})),
        ("edit", json!({"path": "../neighbour/w", "old_string": "a", "new_string": "b"})),
        ("patch", json!({"patch": "*** Begin Patch\n*** Add File: ../neighbour/w\n+x\n*** End Patch"})),
    ] {
        let message = out(tool, args, &ctx).await;
        assert!(message.contains("is outside the workspace"), "{tool}: {message}");
    }
    // A symlink does not carry a write outside either.
    std::os::unix::fs::symlink(outer.workspace.join("neighbour"), ctx.workspace.join("link")).unwrap();
    assert!(out("write", json!({"path": "link/w", "content": "x"}), &ctx).await.contains("outside the workspace"));
}

#[tokio::test]
async fn read_versions_defaults_and_images() {
    let (_dir, mut ctx) = temp();
    put(&ctx, "a.txt", "one\ntwo\nthree\n");
    let version = crate::read::file_version(b"one\ntwo\nthree\n");
    let full = out("read", json!({"path": "a.txt"}), &ctx).await;
    assert!(full.starts_with(&format!("[version {version}]\n     1\tone")), "{full}");
    let part = out("read", json!({"path": "a.txt", "offset": 2, "limit": 1}), &ctx).await;
    assert!(part.starts_with(&format!("[version {version}]\n     2\ttwo")));
    assert!(part.contains("[lines 2–2 of 3; continue at offset=3]"), "{part}");
    for same in [json!({"offset": 0, "limit": 0}), json!({"offset": null, "limit": null})] {
        let mut args = same;
        args["path"] = "a.txt".into();
        assert_eq!(out("read", args, &ctx).await, full);
    }
    put(&ctx, "e.txt", "");
    assert!(out("read", json!({"path": "e.txt"}), &ctx).await.starts_with("[version e3b0c4]\n"));
    std::fs::create_dir(ctx.workspace.join("empty")).unwrap();
    assert_eq!(out("read", json!({"path": "empty"}), &ctx).await, "empty is a directory (0 entries):\n");

    let png = [&b"\x89PNG\r\n\x1a\n"[..], &tiny_png()[8..]].concat();
    std::fs::write(ctx.workspace.join("shot.png"), &png).unwrap();
    assert!(out("read", json!({"path": "shot.png"}), &ctx).await.contains("image"));
    let saved = Arc::new(Mutex::new(Vec::new()));
    let seen = saved.clone();
    ctx.save_media = Some(Arc::new(move |data, mime, name| {
        seen.lock().unwrap().push((data.to_vec(), mime.to_owned(), name.to_owned()));
        Ok("art_1".into())
    }));
    let shot = run("read", json!({"path": "shot.png"}), &ctx).await.unwrap();
    assert!(shot.text.contains("art_1") && shot.media.len() == 1, "{}", shot.text);
    assert_eq!(*saved.lock().unwrap(), [(png, "image/png".to_owned(), "shot.png".to_owned())]);
    ctx.cwd_changed = true;
    let shown = out("read", json!({"path": "a.txt"}), &ctx).await;
    assert!(shown.starts_with(&format!("[version {version}]\n[path: ")), "{shown}");
}

fn tiny_png() -> Vec<u8> {
    let mut data = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(1, 1).write_to(&mut data, image::ImageFormat::Png).unwrap();
    data.into_inner()
}

#[tokio::test]
async fn edits_are_ordered_all_or_nothing_and_show_a_diff() {
    let (_dir, ctx) = temp();
    put(&ctx, "f.txt", "alpha\nbeta\ngamma\n");
    let list = |pairs: &[(&str, &str)]| {
        let edits: Vec<Value> = pairs.iter().map(|p| json!({"old_string": p.0, "new_string": p.1})).collect();
        json!({"path": "f.txt", "edits": edits})
    };
    let done = run("edit", list(&[("alpha", "ALPHA"), ("beta", "beta")]), &ctx).await.unwrap();
    assert!(
        done.text.starts_with(
            "edited f.txt (1 replacement; skipped 1 entry whose old_string and new_string are identical); version now "
        ),
        "{}",
        done.text
    );
    for (args, error) in [
        (json!({"path": "f.txt", "old_string": "beta", "new_string": "beta"}), "identical"),
        (list(&[("beta", "beta"), ("gamma", "gamma")]), "nothing would change"),
        (list(&[("ALPHA", "A"), ("delta", "delta")]), "not found"),
        (list(&[("ALPHA", "A"), ("missing", "four")]), "not found"),
        (json!({"patch": "*** Begin Patch\n*** End Patch"}), "use the `patch` tool"),
    ] {
        let message = out("edit", args, &ctx).await;
        assert!(message.starts_with("error:") && message.contains(error), "{message}");
        assert_eq!(get(&ctx, "f.txt"), "ALPHA\nbeta\ngamma\n");
    }
    assert!(!out("edit", list(&[("beta", "two"), ("two\ngamma", "done")]), &ctx).await.starts_with("error"));
    assert_eq!(get(&ctx, "f.txt"), "ALPHA\ndone\n");

    put(&ctx, "f.txt", "x = 1\nx = 1\n");
    let mut args = json!({"path": "f.txt", "old_string": "x = 1", "new_string": "x = 2"});
    assert!(out("edit", args.clone(), &ctx).await.contains("occurs 2 times"));
    args["replace_all"] = true.into();
    out("edit", args, &ctx).await;
    assert_eq!(get(&ctx, "f.txt"), "x = 2\nx = 2\n");
    for (original, old, new, expected) in [
        ("say “hello”—now\n", "say \"hello\"-now", "done", "done\n"),
        ("one  \r\ntwo\r\n", "one\ntwo", "three\nfour", "three\r\nfour\r\n"),
        ("one  \ntwo\n", "one\ntwo", "done", "done\n"),
        ("“x” and \"x\"\n", "\"x\"", "exact", "“x” and exact\n"),
        ("“x” and ”x“\n", "\"x\"", "y", "“x” and ”x“\n"),
    ] {
        put(&ctx, "f.txt", original);
        out("edit", json!({"path": "f.txt", "old_string": old, "new_string": new}), &ctx).await;
        assert_eq!(get(&ctx, "f.txt"), expected, "{original}");
    }
}

#[tokio::test]
async fn line_edits_check_the_version() {
    let (_dir, ctx) = temp();
    let lines = async |ranges: &[(i64, i64, &str)]| {
        let version = crate::read::file_version(get(&ctx, "f.txt").as_bytes());
        let ranges: Vec<Value> = ranges.iter().map(|r| json!({"start": r.0, "end": r.1, "text": r.2})).collect();
        out("edit", json!({"path": "f.txt", "version": version, "lines": ranges}), &ctx).await
    };
    put(&ctx, "f.txt", "a\nb\nc\nd\n");
    for (range, note, after) in [
        ((2, 3, "B\nC2\nC3"), "lines 2–3 → 3 lines; version now ", "a\nB\nC2\nC3\nd\n"),
        ((1, 0, "top\n"), "inserted 1 line before line 1", "top\na\nB\nC2\nC3\nd\n"),
        ((2, 3, ""), "lines 2–3 → 0 lines", "top\nC2\nC3\nd\n"),
        ((5, 4, "end"), "appended 1 line", "top\nC2\nC3\nd\nend\n"),
    ] {
        let message = lines(&[range]).await;
        assert!(message.contains(note), "{message}");
        assert_eq!(get(&ctx, "f.txt"), after);
    }
    let version = crate::read::file_version(get(&ctx, "f.txt").as_bytes());
    let args = json!({"path": "f.txt", "version": version, "lines": [{"start": 1, "end": 1, "text": "TOP"}]});
    let diff = run("edit", args, &ctx).await.unwrap().diff.unwrap();
    assert!(diff.contains("-top\n+TOP"), "{diff}");
    put(&ctx, "f.txt", "1\n2\n3\n4\n5\n");
    assert!(
        lines(&[(4, 5, "x\ny\nz\n"), (1, 1, "one"), (3, 2, "mid\n")]).await.starts_with("edited f.txt (3 ranges: ")
    );
    assert_eq!(get(&ctx, "f.txt"), "one\n2\nmid\n3\nx\ny\nz\n");
    put(&ctx, "f.txt", "1\n2\n3\n4\n");
    for bad in [
        &[(1, 2, "a"), (2, 3, "b")][..],
        &[(1, 3, "a"), (2, 1, "b")],
        &[(2, 1, "a"), (2, 1, "b")],
        &[(1, 1, "a"), (9, 9, "b")],
        &[(1, 1, "a"), (5, 4, "b"), (5, 6, "c")],
    ] {
        assert!(lines(bad).await.starts_with("error:"), "{bad:?}");
        assert_eq!(get(&ctx, "f.txt"), "1\n2\n3\n4\n");
    }
    let stale = json!({"path": "f.txt", "version": "000000", "lines": [{"start": 2, "end": 2, "text": "x"}]});
    let message = out("edit", stale, &ctx).await;
    assert!(
        message.contains(&crate::read::file_version(b"1\n2\n3\n4\n")) && message.contains("     2\t2"),
        "{message}"
    );
    put(&ctx, "f.txt", &format!("a\n{}\nc\n", "x".repeat(2001)));
    assert!(lines(&[(1, 2, "z\n")]).await.contains("longer than 2000 characters"));
}

#[tokio::test]
async fn patches_are_atomic_and_carry_numbered_diffs() {
    let (_dir, ctx) = temp();
    put(&ctx, "keep.py", "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n");
    put(&ctx, "old.txt", "a\nb\n");
    put(&ctx, "gone.txt", "x\n");
    let patch = "*** Begin Patch\n*** Add File: new.txt\n+hello\n*** Update File: keep.py\n@@ seven\n-eight\n+EIGHT\n\
                 *** Update File: old.txt\n*** Move to: moved.txt\n@@\n a\n-b\n+c\n*** Delete File: gone.txt\n\
                 *** End Patch";
    let done = run("patch", json!({"patch": patch}), &ctx).await.unwrap();
    assert_eq!(done.text.matches("version now ").count(), 3, "{}", done.text);
    assert_eq!(
        done.text.lines().take(4).collect::<Vec<_>>(),
        [
            "added new.txt (1 lines)",
            "updated keep.py (1 hunks)",
            "updated old.txt → moved.txt (1 hunks)",
            "deleted gone.txt"
        ]
    );
    assert_eq!(get(&ctx, "moved.txt"), "a\nc\n");
    assert!(!ctx.workspace.join("old.txt").exists() && !ctx.workspace.join("gone.txt").exists());
    let diff = done.diff.unwrap();
    for part in [
        "diff --git a/new.txt b/new.txt\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@",
        "diff --git a/keep.py b/keep.py",
        "@@ -5,6 +5,6 @@",
        "diff --git a/old.txt b/moved.txt",
        "diff --git a/gone.txt b/gone.txt",
        "+++ /dev/null",
    ] {
        assert!(diff.contains(part), "{part}\n{diff}");
    }
    assert!(!diff.lines().any(|l| l.starts_with("***")));

    put(&ctx, "a.py", "def a():\n    return 1\nx = 1\ndef b():\n    return 1\ny = 2\n");
    let twice = "*** Begin Patch\n*** Update File: a.py\n@@\n-    return 1\n+    return 2\n@@\n-    return 1\n\
                 +    return 3\n*** End Patch";
    let message = out("patch", json!({"patch": twice}), &ctx).await;
    assert!(message.contains("a.py: hunk 1 context also matches lines 5; applied at line 2"), "{message}");
    assert_eq!(get(&ctx, "a.py"), "def a():\n    return 2\nx = 1\ndef b():\n    return 3\ny = 2\n");
    let near = "*** Begin Patch\n*** Update File: a.py\n@@\n-    return 9\n+    return 2\n*** End Patch";
    let message = out("patch", json!({"patch": near}), &ctx).await;
    assert!(message.contains("context not found") && message.contains("     2\t    return 2"), "{message}");
    let half = "*** Begin Patch\n*** Add File: z.txt\n+x\n*** Update File: missing.txt\n@@\n-y\n+z\n*** End Patch\n";
    assert!(out("patch", json!({"patch": half}), &ctx).await.starts_with("error:"));
    assert!(!ctx.workspace.join("z.txt").exists());
}

#[tokio::test]
async fn mutations_wait_for_the_file_lock() {
    let (_dir, mut ctx) = temp();
    put(&ctx, "f.txt", "a\n");
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    ctx.file_lock = Some(lock.clone());
    for (tool, args) in [
        ("write", json!({"path": "f.txt", "content": "b\n"})),
        ("edit", json!({"path": "f.txt", "old_string": "a", "new_string": "b"})),
        ("patch", json!({"patch": "*** Begin Patch\n*** Update File: f.txt\n@@\n-a\n+b\n*** End Patch"})),
    ] {
        put(&ctx, "f.txt", "a\n");
        let held = lock.lock().await;
        let call = run(tool, args, &ctx);
        tokio::pin!(call);
        assert!(tokio::time::timeout(Duration::from_millis(30), &mut call).await.is_err(), "{tool} did not wait");
        assert_eq!(get(&ctx, "f.txt"), "a\n");
        drop(held);
        call.await.unwrap();
        assert_eq!(get(&ctx, "f.txt"), "b\n", "{tool}");
    }
}

/// Run a search on ripgrep and on the built-in scan.
async fn grep_both(args: Value, ctx: &ToolContext) -> [String; 2] {
    let rg = nx_base::executables::find("rg");
    let one = text(grep::run_with(args.clone(), ctx.clone(), rg).await);
    [one, text(grep::run_with(args, ctx.clone(), None).await)]
}

#[tokio::test]
async fn grep_results_caps_and_clipping() {
    let (_dir, ctx) = temp();
    put(&ctx, "src/a.py", "import os\nneedle = 1\n");
    put(&ctx, "src/deep/b.py", "NEEDLE = 2\n");
    put(&ctx, "notes.md", "a needle in notes\n");
    put(&ctx, ".hidden", "needle hidden\n");
    put(&ctx, "bin.dat", "needle\0\x01");
    let all = "notes.md:1:a needle in notes\nsrc/a.py:2:needle = 1\nsrc/deep/b.py:1:NEEDLE = 2";
    for (args, expected) in [
        (json!({"pattern": "needle", "case_insensitive": true}), all),
        (json!({"pattern": "needle", "path": "src", "glob": "*.py"}), "src/a.py:2:needle = 1"),
        (json!({"pattern": "a.b", "regex": false}), "no matches"),
        (json!({"pattern": "needle", "path": "src/a.py"}), "[file: src/a.py]\n2:needle = 1"),
        (json!({"pattern": ""}), "this matches every line; use `read`"),
    ] {
        for found in grep_both(args.clone(), &ctx).await {
            assert_eq!(found, expected, "{args}");
        }
    }
    for found in grep_both(json!({"pattern": "needle", "include_hidden": true}), &ctx).await {
        assert!(found.contains(".hidden:1:needle hidden"), "{found}");
    }
    for found in grep_both(json!({"pattern": "("}), &ctx).await {
        assert!(found.starts_with("error:"), "{found}");
    }
    let many: String = (1..=25).map(|i| format!("needle line {i}\n")).collect();
    put(&ctx, "many.txt", &many);
    for found in grep_both(json!({"pattern": "needle"}), &ctx).await {
        let lines: Vec<&str> = found.lines().collect();
        assert_eq!((lines[0], lines[10]), ("many.txt:1:needle line 1", "… more matches in this file"), "{found}");
    }
    for found in grep_both(json!({"pattern": "needle", "output": "files"}), &ctx).await {
        assert_eq!(found, "many.txt\nnotes.md\nsrc/a.py");
    }
    for found in grep_both(json!({"pattern": "needle", "output": "count"}), &ctx).await {
        assert_eq!(found, "27 matching lines");
    }
    for found in grep_both(json!({"pattern": "needle", "max_matches": 11}), &ctx).await {
        assert_eq!(found.matches("many.txt:").count(), 10, "{found}");
        assert!(found.contains("[showing the first 11 matches; there are more.") && !found.contains("src/a.py"));
    }
    put(&ctx, "wide.txt", &format!("w{}\n", "x".repeat(5000)));
    for found in grep_both(json!({"pattern": "^wx"}), &ctx).await {
        assert!(found.len() < 3000, "{}", found.len());
        assert!(found.contains("line clipped") || found.contains("omitted end of long line"), "{found}");
    }
}

#[tokio::test]
async fn grep_context() {
    let (_dir, ctx) = temp();
    let (_outside, other) = temp();
    put(&ctx, "a.txt", "one\ntwo\nthree\nhit 4\nfive\nsix\nseven\n");
    put(&ctx, "b.txt", "hit 1\nb2\nb3\nb4\nhit 5\n");
    put(&ctx, "c.txt", "α\r\nhit é🎉\r\nhit 3\r\nω\r\n\r\ny\r\nz\r\nhit 8");
    put(&other, "out.txt", "x\nhit\ny\n");
    let outside = format!("{}/out.txt", other.workspace.display());
    for found in grep_both(json!({"pattern": "hit", "path": "a.txt", "context": 0}), &ctx).await {
        assert_eq!(found, "[file: a.txt]\n4:hit 4");
    }
    for (args, expected) in [
        (
            json!({"pattern": "hit", "path": "a.txt", "context": 2}),
            "[file: a.txt]\n2-two\n3-three\n4:hit 4\n5-five\n6-six".to_owned(),
        ),
        (
            json!({"pattern": "hit", "path": "b.txt", "context": 1}),
            "[file: b.txt]\n1:hit 1\n2-b2\n--\n4-b4\n5:hit 5".to_owned(),
        ),
        (
            json!({"pattern": "hit", "path": "b.txt", "context": 2}),
            "[file: b.txt]\n1:hit 1\n2-b2\n3-b3\n4-b4\n5:hit 5".to_owned(),
        ),
        (
            json!({"pattern": "hit", "context": 1}),
            "a.txt-3-three\na.txt:4:hit 4\na.txt-5-five\n--\nb.txt:1:hit 1\nb.txt-2-b2\n--\nb.txt-4-b4\n\
             b.txt:5:hit 5\n--\nc.txt-1-α\nc.txt:2:hit é🎉\nc.txt:3:hit 3\nc.txt-4-ω\n--\nc.txt-7-z\nc.txt:8:hit 8"
                .to_owned(),
        ),
        (
            json!({"pattern": "hit", "context": 1, "max_matches": 2}),
            "a.txt-3-three\na.txt:4:hit 4\na.txt-5-five\n--\nb.txt:1:hit 1\nb.txt-2-b2\n[showing the first 2 matches; \
             there are more. Narrow the pattern, path or glob, or raise max_matches]"
                .to_owned(),
        ),
        (json!({"pattern": "hit", "path": outside, "context": 1}), format!("[file: {outside}]\n1-x\n2:hit\n3-y")),
        (json!({"pattern": "absent", "context": 3}), "no matches".to_owned()),
    ] {
        for found in grep_both(args.clone(), &ctx).await {
            assert_eq!(found, expected, "{args}");
        }
    }
    // Matches past the per-file cap are plain context lines; the notice follows the file's last group.
    put(&ctx, "many.txt", &(1..=12).map(|i| format!("cap {i}\n")).collect::<String>());
    put(&ctx, "more.txt", "cap\n");
    let mut expected: Vec<String> = (1..=10).map(|i| format!("many.txt:{i}:cap {i}")).collect();
    expected.extend(["many.txt-11-cap 11", "… more matches in this file", "--", "more.txt:1:cap"].map(String::from));
    for found in grep_both(json!({"pattern": "cap", "context": 1}), &ctx).await {
        assert_eq!(found, expected.join("\n"));
    }
    for value in [json!(-1), json!(21), json!(true), json!(false), json!(1.5), json!(2.0), json!("2"), json!(null)] {
        for found in grep_both(json!({"pattern": "x", "context": value}), &ctx).await {
            assert_eq!(found, "error: context must be an integer from 0 to 20", "{value}");
        }
    }
    for output in ["files", "count"] {
        for found in grep_both(json!({"pattern": "x", "context": 1, "output": output}), &ctx).await {
            assert_eq!(found, "error: context works only with output=content");
        }
    }
}

#[tokio::test]
async fn searches_leave_the_workspace_only_when_asked_and_respect_gitignore() {
    let (_dir, ctx) = temp();
    let (_outside, other) = temp();
    put(&other, "pkg/worker.py", "class Worker:\n    pass\n");
    let outside = other.workspace.display();
    for found in grep_both(json!({"pattern": "class Worker", "path": outside.to_string()}), &ctx).await {
        assert_eq!(found, format!("{outside}/pkg/worker.py:1:class Worker:"));
    }
    let found = text(glob::run(json!({"pattern": "**/*.py", "path": outside.to_string()}), ctx.clone()).await);
    assert_eq!(found, format!("{outside}/pkg/worker.py"));
    std::os::unix::fs::symlink(&other.workspace, ctx.workspace.join("link")).unwrap();
    for found in grep_both(json!({"pattern": "Worker"}), &ctx).await {
        assert_eq!(found, "no matches");
    }

    let git = std::process::Command::new("git").args(["init", "-q"]).current_dir(&ctx.workspace).status().unwrap();
    assert!(git.success());
    put(&ctx, ".gitignore", "ignored/\n");
    put(&ctx, "ignored/x.py", "needle ignored\n");
    put(&ctx, "src/a.py", "needle\n");
    for found in grep_both(json!({"pattern": "needle"}), &ctx).await {
        assert_eq!(found, "src/a.py:1:needle");
    }
    let found = text(glob::run(json!({"pattern": "**/*.py"}), ctx.clone()).await);
    assert_eq!(found, "src/a.py");
    assert_eq!(text(glob::run(json!({"pattern": "*/"}), ctx.clone()).await), "src/");
    assert_eq!(text(glob::run(json!({"pattern": "*.rs"}), ctx.clone()).await), "no matches");
}

#[tokio::test]
async fn glob_semantics_clipping_and_refusals() {
    for (path, pattern, matches) in [
        ("src/deep/b.py", "**/*.py", true),
        ("a.py", "**/*.py", true),
        ("src/a.py", "src/*.py", true),
        ("src/deep/b.py", "src/*.py", false),
        ("src/a.pyc", "**/*.py", false),
    ] {
        assert_eq!(crate::walk::glob_match(path, pattern), matches, "{path} {pattern}");
    }
    let (_dir, ctx) = temp();
    for i in 0..250 {
        put(&ctx, &format!("f{i:03}.txt"), "x");
    }
    let found = out("glob", json!({"pattern": "*.txt"}), &ctx).await;
    assert!(found.contains("showing 200 of 250 matches"), "{found}");
    assert!(out("glob", json!({"pattern": "/etc/*"}), &ctx).await.contains("relative"));
    assert!(out("glob", json!({"pattern": "**/**/**/**/**/**"}), &ctx).await.contains("too many"));
}
