//! Locates or builds `libghostty-vt` for `nexus-vt` (plans/66 step 1).
//!
//! Lookup order:
//! 1. `GHOSTTY_VT_LIB=/path/to/libghostty-vt.a`: offline override.
//! 2. The Nexus cache: `~/.cache/nexus/ghostty-vt/<key>/libghostty-vt.a`
//!    (`$GHOSTTY_VT_CACHE_DIR` overrides the root).
//! 3. macOS/iOS: the pinned official `ghostty-vt-1.0.2.xcframework.zip`,
//!    verified against the SHA-256 below and cached. No Zig.
//! 4. wasm32/Linux: a Nexus-built prebuilt, when one is pinned below. The
//!    first prebuilt release does not exist yet, so this step is skipped.
//! 5. Fallback: build the pinned source tarball with Zig 0.17 (downloaded and
//!    SHA-256 verified into the cache, never installed globally).
//!
//! Adapted from opencode-rune's `crates/terminal/build.rs` and
//! `build_support.rs` (MIT).

include!("build_support.rs");

const VT_VERSION: &str = "1.0.2";
const CACHE_KEY: &str = "vt-1.0.2";

const XCFRAMEWORK_SHA256: &str = "15477209ce86ad1c944f217e925c84acf796ecc51aba7a935aaa1a7769890bd6";
const XCFRAMEWORK_URL: &str =
    "https://release.files.ghostty.org/libghostty-vt/1.0.2/ghostty-vt-1.0.2.xcframework.zip";
const XCFRAMEWORK_MAX_BYTES: u64 = 64 << 20;

const SOURCE_MAX_BYTES: u64 = GHOSTTY_TARBALL_MAX_BYTES;
const DEPS_MAX_BYTES: u64 = 64 << 20;

/// The Nexus prebuilt release. Empty SHA-256 means "not published yet": step
/// 4 is skipped and the Zig fallback runs.
const NEXUS_PREBUILT_BASE: &str =
    "https://github.com/nottherealsanta/nexus/releases/download/nexus-vt-prebuilt-1.0.2";
const NEXUS_PREBUILT_WASM32_UNKNOWN_UNKNOWN_SHA256: &str =
    "6b89dd297974437c3ea76376018f2a044575dfc9f9c57ced7be7224fd35438d3";
const NEXUS_PREBUILT_X86_64_UNKNOWN_LINUX_GNU_SHA256: &str =
    "02572a9720b10cafa5971028549985542aa9d1967f9ef5bf1b34b013f08246ed";
const NEXUS_PREBUILT_AARCH64_UNKNOWN_LINUX_GNU_SHA256: &str =
    "484a2ff9267f0bad4c8fa2eb20b5edadd06291c150b459e3a25a0b555436ffed";

const TAR_EXTRACT_TIMEOUT: Duration = Duration::from_secs(180);
const ZIG_BUILD_TIMEOUT: Duration = Duration::from_secs(900);

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

fn cargo_env(name: &str) -> String {
    std::env::var_os(name)
        .and_then(|v| v.into_string().ok())
        .unwrap_or_else(|| {
            fail(&format!(
                "nexus-vt build: {name} is not set or not valid UTF-8"
            ))
        })
}

fn cargo_out_dir() -> PathBuf {
    std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| fail("nexus-vt build: OUT_DIR is not set"))
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_support.rs");
    for var in [
        "GHOSTTY_VT_LIB",
        "GHOSTTY_VT_CACHE_DIR",
        "GHOSTTY_ZIG_SYSTEM_DIR",
        "ZIG",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let target = cargo_env("TARGET");
    let host = cargo_env("HOST");

    if let Some(raw) = std::env::var_os("GHOSTTY_VT_LIB").filter(|s| !s.is_empty()) {
        let lib = resolve_lib_override(Path::new(&raw)).unwrap_or_else(|e| fail(&e));
        println!(
            "cargo:warning=nexus-vt: using GHOSTTY_VT_LIB={}",
            lib.display()
        );
        emit_link(&lib, &target);
        return;
    }

    let cache_root = default_cache_root();
    let archive_name = static_lib_filename(&target);
    let cached = cache_root
        .join(format!("{CACHE_KEY}-{target}"))
        .join(archive_name);

    let archive = ensure_cached_archive(&cache_root, &cached, |dest| {
        produce_archive(&cache_root, &host, &target, dest)
    })
    .unwrap_or_else(|e| fail(&e));

    emit_link(&archive, &target);
}

fn default_cache_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("GHOSTTY_VT_CACHE_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("nexus").join("ghostty-vt");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home)
            .join(".cache")
            .join("nexus")
            .join("ghostty-vt");
    }
    cargo_out_dir().join("ghostty-vt-cache")
}

fn static_lib_filename(target: &str) -> &'static str {
    if target.contains("windows") {
        "ghostty-vt-static.lib"
    } else {
        "libghostty-vt.a"
    }
}

fn emit_link(archive: &Path, target: &str) {
    if target.contains("windows") {
        let dir = archive
            .parent()
            .unwrap_or_else(|| fail("nexus-vt build: archive path has no parent directory"));
        let name = archive
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_else(|| fail("nexus-vt build: invalid archive file name"));
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static:+verbatim={name}");
        return;
    }

    let name = archive.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if let Some(stem) = name.strip_prefix("lib").and_then(|s| s.strip_suffix(".a")) {
        let dir = archive
            .parent()
            .unwrap_or_else(|| fail("nexus-vt build: archive path has no parent directory"));
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static={stem}");
    } else {
        // Custom filename via GHOSTTY_VT_LIB: stage as `$OUT_DIR/libghostty-vt.a`.
        let out_dir = cargo_out_dir();
        let staged = out_dir.join("libghostty-vt.a");
        fs::copy(archive, &staged)
            .unwrap_or_else(|e| fail(&format!("nexus-vt build: copy override failed ({e})")));
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=ghostty-vt");
    }
    if target.contains("apple") {
        println!("cargo:rustc-link-lib=c++");
    }
}

fn produce_archive(cache_root: &Path, host: &str, target: &str, dest: &Path) -> Result<(), String> {
    if is_apple_target(target) {
        if let Err(e) = fetch_official_xcframework(cache_root, target, dest) {
            println!("cargo:warning=nexus-vt: official XCFramework unavailable ({e}); trying Zig");
        }
    } else if let Some((url, sha)) = nexus_prebuilt(target) {
        match fetch_prebuilt(&url, sha, dest) {
            Ok(()) => println!("cargo:warning=nexus-vt: using Nexus prebuilt {url}"),
            Err(e) => {
                let e = e.replace('\n', " | ");
                println!("cargo:warning=nexus-vt: Nexus prebuilt unavailable ({e}); trying Zig")
            }
        }
    }

    if archive_present(dest) {
        return Ok(());
    }
    build_from_source(cache_root, host, target, dest)
}

fn is_apple_target(target: &str) -> bool {
    target.contains("apple-darwin") || target.contains("apple-ios")
}

fn nexus_prebuilt(target: &str) -> Option<(String, &'static str)> {
    let (name, sha) = match target {
        "wasm32-unknown-unknown" => (
            "libghostty-vt-1.0.2-wasm32-unknown-unknown.a",
            NEXUS_PREBUILT_WASM32_UNKNOWN_UNKNOWN_SHA256,
        ),
        "x86_64-unknown-linux-gnu" => (
            "libghostty-vt-1.0.2-x86_64-unknown-linux-gnu.a",
            NEXUS_PREBUILT_X86_64_UNKNOWN_LINUX_GNU_SHA256,
        ),
        "aarch64-unknown-linux-gnu" => (
            "libghostty-vt-1.0.2-aarch64-unknown-linux-gnu.a",
            NEXUS_PREBUILT_AARCH64_UNKNOWN_LINUX_GNU_SHA256,
        ),
        _ => return None,
    };
    if sha.is_empty() {
        println!("cargo:warning=nexus-vt: no Nexus prebuilt is pinned for {target}; using Zig");
        return None;
    }
    Some((format!("{NEXUS_PREBUILT_BASE}/{name}"), sha))
}

fn fetch_prebuilt(url: &str, sha: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("nexus-vt build: create `{}` failed ({e})", parent.display()))?;
    }
    let work = dest.with_extension("part");
    let _ = fs::remove_file(&work);
    let policy = FetchPolicy::for_archive(64 << 20);
    let result =
        fetch_verified_archive("nexus-vt prebuilt", &[url.to_owned()], sha, &work, &policy);
    if result.is_ok() {
        if dest.exists() {
            fs::remove_file(dest).ok();
        }
        fs::rename(&work, dest)
            .map_err(|e| format!("nexus-vt build: move prebuilt failed ({e})"))?;
    }
    let _ = fs::remove_file(&work);
    result
}

fn fetch_official_xcframework(cache_root: &Path, target: &str, dest: &Path) -> Result<(), String> {
    let slice = match target {
        "aarch64-apple-darwin" | "x86_64-apple-darwin" => {
            "ghostty-vt.xcframework/macos-arm64_x86_64/libghostty-vt.a"
        }
        "aarch64-apple-ios" => "ghostty-vt.xcframework/ios-arm64/libghostty-vt-fat.a",
        "aarch64-apple-ios-sim" | "x86_64-apple-ios" => {
            "ghostty-vt.xcframework/ios-arm64-simulator/libghostty-vt-fat.a"
        }
        other => {
            return Err(format!(
                "nexus-vt build: no official XCFramework slice for `{other}`"
            ));
        }
    };

    let downloads = cache_root.join("downloads");
    fs::create_dir_all(&downloads).map_err(|e| {
        format!(
            "nexus-vt build: create downloads directory `{}` failed ({e})",
            downloads.display()
        )
    })?;
    let zip_path = downloads.join(format!("ghostty-vt-{VT_VERSION}.xcframework.zip"));
    if !archive_present(&zip_path) {
        let tmp = downloads.join(format!("ghostty-vt-{VT_VERSION}.xcframework.zip.part"));
        let policy = FetchPolicy::for_archive(XCFRAMEWORK_MAX_BYTES);
        fetch_verified_archive(
            "libghostty-vt XCFramework",
            &[XCFRAMEWORK_URL.to_owned()],
            XCFRAMEWORK_SHA256,
            &tmp,
            &policy,
        )?;
        if zip_path.exists() {
            fs::remove_file(&zip_path).ok();
        }
        fs::rename(&tmp, &zip_path)
            .map_err(|e| format!("nexus-vt build: move XCFramework zip failed ({e})"))?;
    }

    extract_zip_member(&zip_path, slice, dest)?;
    println!(
        "cargo:warning=nexus-vt: extracted {} from the official XCFramework",
        slice
    );
    Ok(())
}

fn extract_zip_member(zip_path: &Path, member: &str, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path)
        .map_err(|e| format!("nexus-vt build: open `{}` failed ({e})", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("nexus-vt build: read `{}` failed ({e})", zip_path.display()))?;
    let mut entry = archive.by_name(member).map_err(|e| {
        format!(
            "nexus-vt build: `{}` has no `{member}` ({e})",
            zip_path.display()
        )
    })?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("nexus-vt build: create `{}` failed ({e})", parent.display()))?;
    }
    let tmp = dest.with_extension("tmp-extract");
    let mut out = fs::File::create(&tmp)
        .map_err(|e| format!("nexus-vt build: create `{}` failed ({e})", tmp.display()))?;
    std::io::copy(&mut entry, &mut out)
        .map_err(|e| format!("nexus-vt build: extract `{member}` failed ({e})"))?;
    if dest.exists() {
        fs::remove_file(dest).ok();
    }
    fs::rename(&tmp, dest).map_err(|e| {
        format!(
            "nexus-vt build: move extracted archive to `{}` failed ({e})",
            dest.display()
        )
    })?;
    Ok(())
}

fn build_from_source(
    cache_root: &Path,
    host: &str,
    target: &str,
    dest: &Path,
) -> Result<(), String> {
    let stamp = unique_suffix();
    let work = cache_root.join(format!(".zig-build-{stamp}"));
    let result = (|| {
        fs::create_dir_all(&work).map_err(|e| {
            format!(
                "nexus-vt build: create scratch directory `{}` failed ({e})",
                work.display()
            )
        })?;

        let tarball = work.join("libghostty-vt-source.tar.gz");
        let policy = FetchPolicy::for_archive(SOURCE_MAX_BYTES);
        fetch_verified_archive(
            "libghostty-vt source",
            &[GHOSTTY_TARBALL_URL.to_owned()],
            GHOSTTY_TARBALL_SHA256,
            &tarball,
            &policy,
        )?;
        let src = work.join("src");
        fs::create_dir_all(&src)
            .map_err(|e| format!("nexus-vt build: mkdir source failed ({e})"))?;
        extract_tar(&tarball, &src, true)?;

        let deps_tarball = work.join("libghostty-vt-deps.tar.gz");
        let deps = work.join("deps");
        let mut have_deps = false;
        let policy = FetchPolicy::for_archive(DEPS_MAX_BYTES);
        match fetch_verified_archive(
            "libghostty-vt deps",
            &[GHOSTTY_DEPS_URL.to_owned()],
            GHOSTTY_DEPS_SHA256,
            &deps_tarball,
            &policy,
        ) {
            Ok(()) => {
                fs::create_dir_all(&deps)
                    .map_err(|e| format!("nexus-vt build: mkdir deps failed ({e})"))?;
                extract_tar(&deps_tarball, &deps, true)?;
                have_deps = true;
            }
            Err(e) => {
                println!(
                    "cargo:warning=nexus-vt: dependency tarball unavailable ({e}); letting Zig fetch packages"
                );
            }
        }

        let zig = resolve_or_bootstrap_zig(cache_root, host)?;
        let prefix = work.join("out");
        let local_cache = work.join("zig-cache");
        let global_cache = cache_root.join("zig-pkg-cache");
        fs::create_dir_all(&global_cache)
            .map_err(|e| format!("nexus-vt build: mkdir zig-pkg-cache failed ({e})"))?;
        let lib_version = fs::read_to_string(src.join("LIB_VERSION"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| VT_VERSION.to_owned());

        let mut cmd = std::process::Command::new(&zig);
        cmd.arg("build")
            .arg("-Demit-lib-vt")
            .arg("-Doptimize=ReleaseFast")
            // Ghostty's SIMD paths are C++ (highway); wasm has no runtime for them.
            .arg(format!("-Dsimd={}", !target.starts_with("wasm32")))
            .arg(format!("-Dtarget={}", zig_target(target)?))
            .arg("-Dcpu=baseline")
            .arg(format!("-Dversion-string={VT_VERSION}"))
            .arg(format!("-Dlib-version-string={lib_version}"))
            .arg("-Demit-xcframework=false")
            .arg("-Demit-themes=false")
            .arg("--prefix")
            .arg(&prefix)
            .arg("--cache-dir")
            .arg(&local_cache)
            .env("ZIG_GLOBAL_CACHE_DIR", &global_cache)
            .current_dir(&src);

        if let Some(sys_dir) = std::env::var_os("GHOSTTY_ZIG_SYSTEM_DIR").filter(|s| !s.is_empty())
        {
            cmd.arg("--system").arg(sys_dir);
        } else if have_deps {
            cmd.arg("--system").arg(&deps);
        }

        let output =
            run_command_with_timeout(&mut cmd, ZIG_BUILD_TIMEOUT, "`zig build -Demit-lib-vt`")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let lines: Vec<&str> = stderr.lines().collect();
            let tail = lines[lines.len().saturating_sub(60)..].join("\n");
            return Err(format!(
                "nexus-vt build: `zig build -Demit-lib-vt` failed ({}); zig's stderr, last {} of {} lines:\n{tail}",
                output.status,
                lines.len().min(60),
                lines.len()
            ));
        }

        let built = prefix.join("lib").join(static_lib_filename(target));
        if !archive_present(&built) {
            return Err(format!(
                "nexus-vt build: zig build succeeded without producing `{}`",
                built.display()
            ));
        }
        publish_atomic(&built, dest)
    })();
    fs::remove_dir_all(&work).ok();
    result
}

fn extract_tar(archive: &Path, dest: &Path, strip_first: bool) -> Result<(), String> {
    let mut cmd = std::process::Command::new("tar");
    cmd.arg("-xf").arg(archive).arg("-C").arg(dest);
    if strip_first {
        cmd.arg("--strip-components=1");
    }
    let label = format!("`tar` on `{}`", archive.display());
    let out = run_command_with_timeout(&mut cmd, TAR_EXTRACT_TIMEOUT, &label)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let line = stderr
            .lines()
            .next()
            .unwrap_or("tar extraction failed")
            .trim();
        return Err(format!(
            "nexus-vt build: tar extraction failed for `{}`: {line}",
            archive.display()
        ));
    }
    Ok(())
}

fn zig_target(target: &str) -> Result<&'static str, String> {
    match target {
        "aarch64-apple-darwin" => Ok("aarch64-macos"),
        "x86_64-apple-darwin" => Ok("x86_64-macos"),
        "x86_64-unknown-linux-gnu" => Ok("x86_64-linux-gnu"),
        "x86_64-unknown-linux-musl" => Ok("x86_64-linux-musl"),
        "aarch64-unknown-linux-gnu" => Ok("aarch64-linux-gnu"),
        "aarch64-unknown-linux-musl" => Ok("aarch64-linux-musl"),
        "x86_64-pc-windows-msvc" => Ok("x86_64-windows-msvc"),
        "aarch64-pc-windows-msvc" => Ok("aarch64-windows-msvc"),
        // The browser build: the engine as wasm objects, linked into the page's module.
        "wasm32-unknown-unknown" => Ok("wasm32-freestanding"),
        "aarch64-apple-ios" => Ok("aarch64-ios"),
        "aarch64-apple-ios-sim" => Ok("aarch64-ios-simulator"),
        other => Err(format!(
            "nexus-vt build: unsupported target `{other}`; set GHOSTTY_VT_LIB"
        )),
    }
}

fn publish_atomic(built: &Path, dest: &Path) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| "nexus-vt build: destination has no parent".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("nexus-vt build: create `{}` failed ({e})", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        dest.file_name().and_then(|s| s.to_str()).unwrap_or("lib"),
        unique_suffix()
    ));
    fs::copy(built, &tmp).map_err(|e| {
        format!(
            "nexus-vt build: copy archive to `{}` failed ({e})",
            tmp.display()
        )
    })?;
    if dest.exists() {
        fs::remove_file(dest).ok();
    }
    fs::rename(&tmp, dest).map_err(|e| {
        fs::remove_file(&tmp).ok();
        format!(
            "nexus-vt build: move archive into `{}` failed ({e})",
            dest.display()
        )
    })
}

fn resolve_or_bootstrap_zig(cache_root: &Path, host: &str) -> Result<PathBuf, String> {
    if let Some(raw) = std::env::var_os("ZIG").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(raw);
        let ver = zig_version_of(&path)?;
        if !ver.starts_with("0.17.") {
            return Err(format!(
                "nexus-vt build: ZIG at `{}` is version `{ver}`, expected 0.17.x",
                path.display()
            ));
        }
        return Ok(path);
    }

    let path_zig = PathBuf::from("zig");
    if let Ok(ver) = zig_version_of(&path_zig)
        && ver.starts_with("0.17.")
    {
        return Ok(path_zig);
    }

    let dist = zig_dist_for_host(host)?;
    let install_dir = cache_root.join(dist.folder);
    let zig_exe = format!("zig{}", std::env::consts::EXE_SUFFIX);
    let zig_bin = install_dir.join(&zig_exe);
    if zig_bin.is_file()
        && let Ok(ver) = zig_version_of(&zig_bin)
        && ver.starts_with("0.17.")
    {
        return Ok(zig_bin);
    }

    let stamp = unique_suffix();
    let stage = cache_root.join(format!(".zig-stage-{stamp}"));
    let res = (|| {
        fs::create_dir_all(&stage)
            .map_err(|e| format!("nexus-vt build: mkdir zig stage failed ({e})"))?;
        let archive = stage.join(dist.url.rsplit('/').next().unwrap_or("zig-archive"));
        let policy = FetchPolicy::for_zig(ZIG_ARCHIVE_MAX_BYTES);
        fetch_verified_archive(
            "zig-0.17.0",
            &zig_sources(&dist),
            dist.sha256,
            &archive,
            &policy,
        )?;
        let unpacked = stage.join("unpacked");
        fs::create_dir_all(&unpacked)
            .map_err(|e| format!("nexus-vt build: mkdir zig unpacked failed ({e})"))?;
        extract_tar(&archive, &unpacked, true)?;
        let staged_zig = unpacked.join(&zig_exe);
        let ver = zig_version_of(&staged_zig)?;
        if !ver.starts_with("0.17.") {
            return Err(format!(
                "nexus-vt build: downloaded Zig reported unexpected version `{ver}`"
            ));
        }
        if install_dir.exists() {
            fs::remove_dir_all(&install_dir).map_err(|e| {
                format!(
                    "nexus-vt build: remove old Zig in `{}` failed ({e})",
                    install_dir.display()
                )
            })?;
        }
        fs::rename(&unpacked, &install_dir).map_err(|e| {
            format!(
                "nexus-vt build: install Zig into `{}` failed ({e})",
                install_dir.display()
            )
        })
    })();
    fs::remove_dir_all(&stage).ok();
    res?;
    Ok(zig_bin)
}

fn zig_version_of(bin: &Path) -> Result<String, String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("version");
    let label = format!("`{} version`", bin.display());
    let out = run_command_with_timeout(&mut cmd, Duration::from_secs(15), &label)?;
    if !out.status.success() {
        return Err(format!(
            "nexus-vt build: `{} version` exited with {}",
            bin.display(),
            out.status
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}", std::process::id())
}
