//! `/learn`: copy skills from a Git repository or a local folder into a skills folder.
//!
//! No npx, no package manager: a source is resolved, fetched with a shallow `git clone` (or read in place when it
//! is local), every folder holding a `SKILL.md` is found, and the chosen ones are copied. Nothing in a skill is
//! run. A bare `a/b` is a GitHub repository, never a local folder. Copies skip `.git`, symbolic links and anything
//! past the size bounds, and an existing skill is left alone unless `overwrite` is set.
//!
//! Errors are the text of Python's `LearnError`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{frontmatter, global_dir, load, sorted_entries};
use crate::py;

const CLONE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_FILES: usize = 2000;
const MAX_BYTES: u64 = 20 * 1024 * 1024;
const MAX_DEPTH: usize = 5;
const STAGE_SECONDS: Duration = Duration::from_secs(600);

fn skipped_dir(name: &str) -> bool {
    matches!(name, ".git" | "node_modules" | "__pycache__")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    /// A clone URL, or `None` for a local folder.
    pub url: Option<String>,
    pub path: Option<PathBuf>,
    pub git_ref: Option<String>,
    pub subpath: String,
    pub skills: Vec<String>,
    /// `global` when `-g` was given.
    pub scope: Option<String>,
    pub label: String,
}

pub fn parse(text: &str) -> Result<Source, String> {
    let mut tokens = crate::output_filter::shlex_split(text).ok_or("cannot read that: No closing quotation")?;
    let first = |t: &[String], i: usize| t.get(i).cloned().unwrap_or_default();
    if first(&tokens, 0) == "npx" && (first(&tokens, 1) == "skills" || first(&tokens, 1).starts_with("skills@")) {
        tokens.drain(..2);
    } else if first(&tokens, 0) == "skills" {
        tokens.remove(0);
    }
    if matches!(first(&tokens, 0).as_str(), "add" | "install" | "a" | "i") {
        tokens.remove(0);
    }
    let (mut names, mut scope, mut rest) = (Vec::new(), None, Vec::new());
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "--skill" | "-s" | "-a" | "--agent") {
            let keep = matches!(token, "--skill" | "-s");
            i += 1;
            while i < tokens.len() && !tokens[i].starts_with('-') {
                if keep {
                    names.push(tokens[i].clone());
                }
                i += 1;
            }
            continue;
        }
        if let Some(name) = token.strip_prefix("--skill=") {
            names.push(name.to_owned());
        } else if matches!(token, "-g" | "--global") {
            scope = Some("global".to_owned());
        } else if matches!(token, "-y" | "--yes" | "--all" | "--full-depth" | "--copy") {
        } else if token.starts_with('-') {
            return Err(format!("option {token} is not supported; use `--skill <name>` to pick one skill"));
        } else {
            rest.push(token.to_owned());
        }
        i += 1;
    }
    let [spec] = rest.as_slice() else {
        return Err("give one source: owner/repo, a GitHub URL, or a folder (./path)".into());
    };
    source(spec, names, scope)
}

/// `owner/repo[.git][/tail]`.
fn github_path(spec: &str) -> Option<(&str, &str, &str)> {
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let (owner, rest) = spec.split_once('/')?;
    let (repo, tail) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let repo = repo.strip_suffix(".git").filter(|r| !r.is_empty()).unwrap_or(repo);
    let ok = owner.starts_with(|c: char| c.is_ascii_alphanumeric())
        && owner.chars().all(name)
        && !repo.is_empty()
        && repo.chars().all(name)
        && !tail.contains('\n');
    ok.then_some((owner, repo, tail))
}

fn source(spec: &str, mut skills: Vec<String>, scope: Option<String>) -> Result<Source, String> {
    if ["./", "../", "/", "~", "file://"].iter().any(|p| spec.starts_with(p)) || matches!(spec, "." | "..") {
        let path = nx_base::paths::expand_user(spec.strip_prefix("file://").unwrap_or(spec));
        let label = path.display().to_string();
        return Ok(Source { path: Some(path), skills, scope, label, ..Source::default() });
    }
    if spec.starts_with('-') {
        return Err("a source cannot start with '-'".into());
    }
    let github = spec.starts_with("https://github.com/") || spec.starts_with("https://www.github.com/");
    if ["git@", "ssh://", "git://"].iter().any(|p| spec.starts_with(p)) || (spec.starts_with("https://") && !github) {
        return Ok(Source { url: Some(spec.into()), skills, scope, label: spec.into(), ..Source::default() });
    }
    let remote = |owner: &str, repo: &str| Some(format!("https://github.com/{owner}/{repo}.git"));
    if github || spec.starts_with("http://github.com/") {
        let after = spec.split_once("github.com/").map_or("", |s| s.1);
        let after = after.split(['#', '?']).next().unwrap_or("").trim_end_matches('/');
        let (owner, repo, tail) = github_path(after).ok_or("that does not look like a GitHub repository URL")?;
        let parts: Vec<&str> = tail.split('/').filter(|p| !p.is_empty()).collect();
        let (git_ref, subpath) = match parts.as_slice() {
            ["tree" | "blob", name, sub @ ..] => (Some((*name).to_owned()), sub.join("/")),
            _ => (None, parts.join("/")),
        };
        let label = format!("{owner}/{repo}");
        return Ok(Source { url: remote(owner, repo), git_ref, subpath, skills, scope, label, ..Source::default() });
    }
    if spec.starts_with("http://") {
        return Err("use https:// for remote sources".into());
    }
    let mut spec = spec;
    if let Some((before, at)) = spec.split_once('@') {
        if at.is_empty() {
            return Err("name the skill after '@', as in owner/repo@skill".into());
        }
        skills.push(at.to_owned());
        spec = before;
    }
    let (owner, repo, tail) = github_path(spec)
        .ok_or_else(|| format!("cannot tell what {} is; use owner/repo, a URL, or ./folder", py::repr_str(spec)))?;
    Ok(Source {
        url: remote(owner, repo),
        subpath: tail.trim_matches('/').to_owned(),
        skills,
        scope,
        label: format!("{owner}/{repo}"),
        ..Source::default()
    })
}

async fn clone(source: &Source, url: &str, into: &Path) -> Result<(), String> {
    let mut command = tokio::process::Command::new("git");
    command.args(["clone", "--depth", "1", "--quiet", "--no-tags"]);
    if let Some(name) = &source.git_ref {
        command.args(["--branch", name]);
    }
    command
        .arg("--")
        .arg(url)
        .arg(into)
        .env_clear()
        .envs(["PATH", "HOME", "SSH_AUTH_SOCK", "LANG", "TMPDIR"].iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh:git")
        .env("GIT_ASKPASS", "true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().map_err(|_| "git is not installed, so a remote source cannot be fetched")?;
    let output = tokio::time::timeout(CLONE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("fetching {} took longer than {} s", source.label, CLONE_TIMEOUT.as_secs()))?
        .map_err(|e| format!("could not fetch {}: {e}", source.label))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let reason = error.trim().lines().last().unwrap_or("git failed");
        return Err(format!("could not fetch {}: {}", source.label, py::head(reason, 200)));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub description: String,
    pub directory: PathBuf,
    pub warnings: Vec<String>,
}

fn walk(root: &Path, directory: &Path, depth: usize, found: &mut Vec<Found>, problems: &mut Vec<Value>) {
    let marker = directory.join("SKILL.md");
    if marker.is_file() && !marker.is_symlink() {
        match load(&marker, "global") {
            Ok((skill, _)) => found.push(Found {
                name: skill.name,
                description: skill.description,
                directory: directory.to_owned(),
                warnings: skill.warnings,
            }),
            Err(error) => {
                let path = marker.strip_prefix(root).unwrap_or(&marker).display().to_string();
                let first = py::splitlines(&error).first().copied().unwrap_or_default();
                problems.push(json!({"path": path, "error": first}));
            }
        }
        return;
    }
    if depth >= MAX_DEPTH {
        return;
    }
    for child in sorted_entries(directory) {
        let skip = child.file_name().is_some_and(|n| skipped_dir(&n.to_string_lossy()));
        if child.is_dir() && !child.is_symlink() && !skip {
            walk(root, &child, depth + 1, found, problems);
        }
    }
}

/// Every folder under `root` (itself included) that holds a `SKILL.md`, and the ones that are unusable. Blocks.
pub fn find(root: &Path) -> (Vec<Found>, Vec<Value>) {
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    walk(root, root, 0, &mut found, &mut problems);
    (found, problems)
}

/// Copy a skill folder without `.git`, links or special files; bounded in files and bytes.
fn copy(source: &Path, target: &Path) -> Result<usize, String> {
    let io = |e: std::io::Error| e.to_string();
    let (mut files, mut total) = (0, 0);
    let mut stack = vec![source.to_owned()];
    while let Some(current) = stack.pop() {
        let into = target.join(current.strip_prefix(source).map_err(|e| e.to_string())?);
        std::fs::create_dir_all(&into).map_err(io)?;
        for path in sorted_entries(&current) {
            let Ok(info) = path.symlink_metadata() else { continue };
            let Some(name) = path.file_name() else { continue };
            if info.is_dir() {
                if !skipped_dir(&name.to_string_lossy()) {
                    stack.push(path.clone());
                }
            } else if info.is_file() {
                files += 1;
                total += info.len();
                if files > MAX_FILES || total > MAX_BYTES {
                    let skill = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    return Err(format!(
                        "{skill} is larger than {MAX_FILES} files or {} MiB",
                        MAX_BYTES / 1024 / 1024
                    ));
                }
                std::fs::copy(&path, into.join(name)).map_err(io)?;
            }
        }
    }
    Ok(files)
}

pub fn destination(scope: &str, project_path: Option<&str>) -> Result<PathBuf, String> {
    match (scope, project_path.filter(|p| !p.is_empty())) {
        ("global", _) => Ok(global_dir()),
        ("project", Some(project)) => Ok(Path::new(project).join(".agents/skills")),
        _ => Err("scope must be 'project' (with a project) or 'global'".into()),
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path, prefix: &str) -> Result<Self, String> {
        let path = parent.join(format!("{prefix}{}", nx_base::ids::token_hex(6)));
        nx_base::files::private_dir(&path).map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fetched source waiting for the user to choose skills (so a preview and its install share one clone).
pub struct Staged {
    pub id: String,
    pub source: Source,
    /// Where the skills were searched.
    pub base: PathBuf,
    pub found: Vec<Found>,
    pub problems: Vec<Value>,
    expires: Instant,
    /// Holds the clone, removed when the stage is released.
    _folder: TempDir,
}

static STAGED: LazyLock<Mutex<HashMap<String, Arc<Staged>>>> = LazyLock::new(Mutex::default);

fn stages() -> std::sync::MutexGuard<'static, HashMap<String, Arc<Staged>>> {
    let mut stages = STAGED.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    stages.retain(|_, s| s.expires >= now);
    stages
}

pub fn release(stage_id: &str) {
    stages().remove(stage_id);
}

pub fn release_all() {
    stages().clear();
}

pub fn staged(stage_id: &str) -> Result<Arc<Staged>, String> {
    stages().get(stage_id).cloned().ok_or_else(|| "that fetch expired; run /learn again".into())
}

/// Fetch the source and find its skills; keep the files for ten minutes under a new id.
pub async fn stage(source: Source) -> Result<Arc<Staged>, String> {
    let folder = TempDir::new(&std::env::temp_dir(), "nexus-learn-")?;
    let root = match (&source.path, &source.url) {
        (Some(path), _) => {
            let root = nx_types::resolve_path(path);
            if !root.is_dir() {
                return Err(format!("{} is not a folder", path.display()));
            }
            root
        }
        (None, Some(url)) => {
            let root = folder.0.join("repo");
            clone(&source, url, &root).await?;
            nx_types::resolve_path(&root)
        }
        (None, None) => return Err("give one source: owner/repo, a GitHub URL, or a folder (./path)".into()),
    };
    let mut base = root.clone();
    if !source.subpath.is_empty() {
        base = nx_types::resolve_path(&root.join(&source.subpath));
        if !base.is_dir() || !base.starts_with(&root) {
            return Err(format!("{} is not a folder in {}", py::repr_str(&source.subpath), source.label));
        }
    }
    let search = base.clone();
    let (found, problems) = tokio::task::spawn_blocking(move || find(&search)).await.map_err(|e| e.to_string())?;
    if found.is_empty() {
        let why = problems.first().map(|p| format!(" ({})", p["error"].as_str().unwrap_or_default()));
        return Err(format!("no SKILL.md found in {}{}", source.label, why.unwrap_or_default()));
    }
    let id = nx_base::ids::token_hex(8);
    let staged = Arc::new(Staged {
        id: id.clone(),
        source,
        base,
        found,
        problems,
        expires: Instant::now() + STAGE_SECONDS,
        _folder: folder,
    });
    stages().insert(id, staged.clone());
    Ok(staged)
}

/// Each skill the source holds, and whether `dest` already has one of that name.
pub fn preview(stage: &Staged, dest: &Path) -> Vec<Value> {
    stage
        .found
        .iter()
        .map(|f| {
            json!({"name": f.name, "description": frontmatter::sanitize(&f.description, 300),
                   "warnings": f.warnings, "installed": dest.join(&f.name).exists()})
        })
        .collect()
}

fn install(
    stage: &Staged,
    dest: &Path,
    names: Option<&[String]>,
    overwrite: bool,
) -> Result<Value, String> {
    let source = &stage.source;
    let available: Vec<&str> = stage.found.iter().map(|f| f.name.as_str()).collect();
    let folder = |f: &Found| f.directory.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let chosen: Vec<&Found> = match names {
        None => stage.found.iter().collect(),
        Some(names) => {
            let wanted: BTreeSet<&str> = names.iter().map(String::as_str).collect();
            let chosen: Vec<&Found> = stage
                .found
                .iter()
                .filter(|f| wanted.contains(f.name.as_str()) || wanted.contains(folder(f).as_str()))
                .collect();
            let have: HashSet<String> = chosen.iter().flat_map(|f| [f.name.clone(), folder(f)]).collect();
            let missing: Vec<&str> = wanted.iter().copied().filter(|w| !have.contains(*w)).collect();
            if !missing.is_empty() || chosen.is_empty() {
                let shown = if missing.is_empty() { wanted.into_iter().collect() } else { missing };
                return Err(format!(
                    "no skill named {} in {}; it has: {}",
                    shown.join(", "),
                    source.label,
                    available.join(", ")
                ));
            }
            chosen
        }
    };
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(dest).map_err(io)?;
    let (mut installed, mut skipped) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    for item in chosen {
        let name = &item.name;
        let target = dest.join(name);
        if !seen.insert(name.clone()) {
            skipped.push(json!({"name": name, "reason": "another skill in the source has the same name"}));
            continue;
        }
        let replaced = target.exists();
        if replaced && !overwrite {
            skipped.push(json!({"name": name,
                "reason": format!("already installed at {}; run it again with overwrite", target.display())}));
            continue;
        }
        let staging = TempDir::new(dest, &format!(".{name}-"))?;
        let count = copy(&item.directory, &staging.0)?;
        if replaced {
            std::fs::remove_dir_all(&target).map_err(io)?;
        }
        std::fs::rename(&staging.0, &target).map_err(io)?;
        installed.push(json!({"name": name, "description": frontmatter::sanitize(&item.description, 200),
            "path": target.display().to_string(), "files": count, "warnings": item.warnings, "replaced": replaced}));
    }
    if installed.is_empty() {
        let reasons: Vec<String> = skipped
            .iter()
            .map(|s: &Value| {
                format!("{}: {}", s["name"].as_str().unwrap_or_default(), s["reason"].as_str().unwrap_or_default())
            })
            .collect();
        return Err(reasons.join("; "));
    }
    Ok(json!({"installed": installed, "skipped": skipped, "problems": stage.problems, "available": available,
              "source": source.label}))
}

/// Copy the chosen skills (all when `names` is `None`). `{installed, skipped, problems, available, source}`.
pub async fn install_staged(
    stage: Arc<Staged>,
    dest: PathBuf,
    names: Option<Vec<String>>,
    overwrite: bool,
) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || install(&stage, &dest, names.as_deref(), overwrite))
        .await
        .map_err(|e| e.to_string())?
}

/// Fetch, find and copy in one step: the skills named in the source (all when none are).
pub async fn learn(source: Source, dest: PathBuf, overwrite: bool) -> Result<Value, String> {
    let held = stage(source).await?;
    let id = held.id.clone();
    let names = Some(held.source.skills.clone()).filter(|s| !s.is_empty());
    let result = install_staged(held, dest, names, overwrite).await;
    release(&id);
    result
}
