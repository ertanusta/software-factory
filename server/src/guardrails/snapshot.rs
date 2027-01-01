//! Snapshot of protected locations, the job's base commits and detection of config file changes

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::Context;
use ring::digest;

use super::model::Snapshot;
use super::paths::{is_build_file, is_protected};
use crate::jobs::model::BranchBase;
use crate::model::Project;
use crate::permissions::{BULK_DIRS, GIT_META_CAP, PACKED_REFS_CAP, read_small, GitTarget, WALK_LIMITS, Walk, WalkLimits, base_tree, cargo_target, commondir_is, files_unchanged, pinned_git, verify_worktree};

/// Folder rule of the walk. Not entered: `node_modules` at any depth; `.worktrees` (and `.git`) at the
/// repo root. Walks with a base tree also skip `cargo_target` (including the one at the root). Other
/// build/dependency folders (`BULK_DIRS`: `build`, `dist`, `vendor`, `.venv`, `target`) are entered (the
/// agent could put a config file there); their entries count against a separate, large limit, and only
/// config files and nested repo markers are recorded inside them (protected patterns are not).
fn walk_rule(_parent: &Path, name: &str, at_root: bool) -> Walk {
    if name == "node_modules" || (at_root && matches!(name, ".worktrees" | ".git")) {
        Walk::Skip
    } else if BULK_DIRS.contains(&name) {
        Walk::Bulk
    } else {
        Walk::Enter
    }
}
/// Prefix of a submodule state entry: `"gitlink:<repo>"`
pub const GITLINK_PREFIX: &str = "gitlink:";
/// Max entries seen in the walk; exceeding it is `Err` (the check counts it as "risky")
const MAX_ENTRIES: usize = 200_000;
/// (Large) folders not entered directly under a real git folder (one that contains `HEAD`)
const GIT_BULK_DIRS: &[&str] = &["objects", "refs", "logs", "lfs", "worktrees"];

/// Verified git folders: `verify_worktree` for a slot worktree (the agent can't redirect the `.git`
/// file), the root's own `.git` folder for the main repo. Returns: (git folder, common git folder).
fn resolve_git(project: &Project, repo: &str, dir: &Path) -> anyhow::Result<(PathBuf, PathBuf)> {
    let root = project.git.repos.iter().find(|r| r.rel_path == repo).map(|r| PathBuf::from(&r.root)).with_context(|| format!("unknown repo {repo}"))?;
    let canon = |p: &Path| std::fs::canonicalize(p).with_context(|| format!("canonicalize {}", p.display()));
    let ft = std::fs::symlink_metadata(dir.join(".git"))?.file_type();
    if ft.is_dir() {
        anyhow::ensure!(canon(dir)? == canon(&root)?, "{} is not the repo root", dir.display());
        let g = canon(&dir.join(".git"))?;
        anyhow::ensure!(commondir_is(&g, &g, false), "{}/.git/commondir points elsewhere", dir.display());
        Ok((g.clone(), g))
    } else if ft.is_file() {
        // `verify_worktree` also verifies that the record's `commondir` resolves to the main repo's `.git`
        let g = verify_worktree(&root, dir).with_context(|| format!("unverified worktree {}", dir.display()))?;
        Ok((g, canon(&root.join(".git"))?))
    } else {
        anyhow::bail!("{}/.git is neither a directory nor a file", dir.display())
    }
}

/// For a tainted session's absolute path denials: main repo roots and (if a slot is given) the verified
/// git folders of the slot repos (worktree-private and common). A repo that can't be verified is skipped
/// (in that case the turn-start record already fails).
pub fn deny_targets(project: &Project, slot: Option<&str>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut roots: Vec<PathBuf> = vec![PathBuf::from(&project.path)];
    let mut gits: Vec<PathBuf> = vec![];
    for r in &project.git.repos {
        let root = PathBuf::from(&r.root);
        if std::fs::symlink_metadata(root.join(".git")).is_ok_and(|m| m.is_dir()) {
            gits.push(root.join(".git"));
        }
        roots.push(root);
    }
    if let Some(slot) = slot {
        // Absolute denials cover the slot folder even if it is configured outside the project
        roots.push(project.slots.slot_path(project, slot));
        for (repo, dir) in crate::slots::worktree::repo_dirs(project, slot) {
            if let Ok((g, c)) = resolve_git(project, &repo, &dir) {
                gits.extend([g, c]);
            }
        }
    }
    roots.sort();
    roots.dedup();
    gits.sort();
    gits.dedup();
    (roots, gits)
}

/// Target pinned to the verified git folder, with drivers neutralized
pub(super) async fn target_for(project: &Project, repo: &str, dir: &Path) -> anyhow::Result<GitTarget> {
    let (git_dir, _) = resolve_git(project, repo, dir)?;
    let drivers = crate::git::neutralize_repo_drivers_in(dir, Some(&git_dir)).await.context("could not neutralize repo drivers")?;
    Ok(GitTarget { dir: dir.to_path_buf(), git_dir, drivers })
}

pub(super) async fn pinned(t: &GitTarget, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let (code, out) = pinned_git(t, &args).await.context("git failed to run")?;
    anyhow::ensure!(code == 0, "git {} exited with {code}", args.first().map_or("", String::as_str));
    Ok(out)
}

pub(super) fn split_z(b: &[u8]) -> impl Iterator<Item = String> + '_ {
    b.split(|c| *c == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned())
}

/// `HEAD` commit in each repo
pub async fn heads(project: &Project, dirs: &[(String, PathBuf)]) -> anyhow::Result<Vec<BranchBase>> {
    let mut out = Vec::new();
    for (repo, dir) in dirs {
        let t = target_for(project, repo, dir).await?;
        let sha = String::from_utf8_lossy(&pinned(&t, &["rev-parse", "HEAD"]).await?).trim().to_string();
        out.push(BranchBase { repo: repo.clone(), sha });
    }
    Ok(out)
}

/// Tip of the job branch in each repo (`refs/heads/<branch>`): for main repo roots, no worktree needed
pub async fn branch_tips(project: &Project, dirs: &[(String, PathBuf)], branch: &str) -> anyhow::Result<Vec<BranchBase>> {
    let mut out = Vec::new();
    for (repo, dir) in dirs {
        let t = target_for(project, repo, dir).await?;
        let rev = format!("refs/heads/{branch}^{{commit}}");
        let sha = String::from_utf8_lossy(&pinned(&t, &["rev-parse", "--verify", "-q", &rev]).await?).trim().to_string();
        anyhow::ensure!(sha.len() >= 40 && sha.chars().all(|c| c.is_ascii_hexdigit()), "unexpected rev-parse output");
        out.push(BranchBase { repo: repo.clone(), sha });
    }
    Ok(out)
}

/// Revert error; `done`: repos already reset by then (the user is told about the partial state)
#[derive(Debug)]
pub struct ResetError {
    pub error: anyhow::Error,
    pub done: Vec<String>,
}

/// Reverts a tainted round: first verifies each slot repo is on the job branch, then in each repo runs
/// `git reset --hard <base>`, `git clean -fd` (untracked and not ignored files; except `node_modules`)
/// and verifies `HEAD` equals the base. Ignored files are not touched (e.g. `.env`, SF's slot files);
/// the caller checks remaining differences in protected/config files with the snapshot.
/// Pinned safe git (verified worktree, hooks and drivers neutralized).
pub async fn reset_to(project: &Project, dirs: &[(String, PathBuf)], bases: &[BranchBase], branch: &str) -> Result<(), ResetError> {
    let fail = |error: anyhow::Error, done: &[String]| ResetError { error, done: done.to_vec() };
    let mut targets = Vec::new();
    for (repo, dir) in dirs {
        let prep = async {
            let base = bases.iter().find(|b| &b.repo == repo).with_context(|| format!("no base for repo {repo}"))?;
            anyhow::ensure!(base.sha.len() >= 40 && base.sha.chars().all(|c| c.is_ascii_hexdigit()), "invalid base commit for repo {repo}");
            let t = target_for(project, repo, dir).await?;
            let head = String::from_utf8_lossy(&pinned(&t, &["symbolic-ref", "-q", "HEAD"]).await.context("slot is not on a branch")?).trim().to_string();
            anyhow::ensure!(head == format!("refs/heads/{branch}"), "slot {repo} is on {head}, not on the job branch");
            anyhow::Ok((t, base.sha.clone(), repo.clone()))
        };
        targets.push(prep.await.map_err(|e| fail(e, &[]))?);
    }
    let mut done = Vec::new();
    for (t, sha, repo) in &targets {
        pinned(t, &["reset", "-q", "--hard", sha]).await.map_err(|e| fail(e.context(format!("repo {repo}")), &done))?;
        // Reset: listed in the partial state even if cleanup or verification fails here
        done.push(repo.clone());
        let step = async {
            pinned(t, &["clean", "-q", "-f", "-d", "-e", "node_modules"]).await?;
            let head = String::from_utf8_lossy(&pinned(t, &["rev-parse", "HEAD"]).await?).trim().to_string();
            anyhow::ensure!(&head == sha, "HEAD is {head} after reset, expected {sha}");
            anyhow::Ok(())
        };
        step.await.map_err(|e| fail(e.context(format!("repo {repo}")), &done))?;
    }
    Ok(())
}

/// File fingerprint: `"<size>:<sha256>"`; for a symlink `"link:<link text>"` (if not UTF-8
/// `"linkhex:<bytes>"`; the target is not followed);
/// for a non-regular file `"special:<kind>"` (FIFOs/devices are not opened)
fn fingerprint(path: &Path) -> anyhow::Result<String> {
    let ft = std::fs::symlink_metadata(path)?.file_type();
    if ft.is_symlink() {
        use std::os::unix::ffi::OsStrExt;
        let target = std::fs::read_link(path)?;
        return Ok(match target.to_str() {
            Some(t) => format!("link:{t}"),
            None => format!("linkhex:{}", target.as_os_str().as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>()),
        });
    }
    let kind = |ft: std::fs::FileType| {
        if ft.is_dir() {
            "dir"
        } else if ft.is_fifo() {
            "fifo"
        } else if ft.is_socket() {
            "socket"
        } else if ft.is_block_device() {
            "block"
        } else if ft.is_char_device() {
            "char"
        } else {
            "other"
        }
    };
    if !ft.is_file() {
        return Ok(format!("special:{}", kind(ft)));
    }
    let mut f = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK).open(path)?;
    let hft = f.metadata()?.file_type(); // type is checked again after opening (race)
    if !hft.is_file() {
        return Ok(format!("special:{}", kind(hft)));
    }
    let mut ctx = digest::Context::new(&digest::SHA256);
    let (mut buf, mut size) = (vec![0u8; 64 * 1024], 0u64);
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        ctx.update(&buf[..n]);
    }
    let hex: String = ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{size}:{hex}"))
}

fn read_dir_checked(dir: &Path) -> anyhow::Result<std::fs::ReadDir> {
    std::fs::read_dir(dir).with_context(|| format!("read_dir {}", dir.display()))
}

/// Collects files under `root` (without entering symlinks) as `(relative path, full path)`.
/// Empty if `root` is missing; other read errors are `Err`. `skip`: folder names not to enter.
fn files_under(root: &Path, budget: &mut usize, skip: &[&str]) -> anyhow::Result<Vec<(String, PathBuf)>> {
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for e in read_dir_checked(&dir)? {
            let e = e?;
            *budget = budget.checked_sub(1).context("snapshot walk exceeded the entry limit")?;
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if e.file_type()?.is_dir() {
                if !skip.contains(&name.as_str()) {
                    stack.push((e.path(), r));
                }
            } else {
                out.push((r, e.path()));
            }
        }
    }
    Ok(out)
}

fn add(entries: &mut BTreeMap<String, String>, key: String, path: &Path) -> anyhow::Result<()> {
    entries.insert(key, fingerprint(path).with_context(|| format!("hash {}", path.display()))?);
    Ok(())
}

/// A git folder's own files: `config`, `config.worktree`, `commondir`, `gitdir`, `hooks/**`, `info/**`
fn add_git_files(entries: &mut BTreeMap<String, String>, git_dir: &Path, budget: &mut usize, key_of: &dyn Fn(&str) -> String) -> anyhow::Result<()> {
    for f in ["config", "config.worktree", "commondir", "gitdir"] {
        if git_dir.join(f).symlink_metadata().is_ok() {
            add(entries, key_of(f), &git_dir.join(f))?;
        }
    }
    for sub in ["hooks", "info"] {
        for (rel, full) in files_under(&git_dir.join(sub), budget, &[])? {
            add(entries, key_of(&format!("{sub}/{rel}")), &full)?;
        }
    }
    Ok(())
}

/// Is the folder a real git folder (it has a `HEAD` that is not a folder)
fn is_git_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join("HEAD")).is_ok_and(|m| !m.is_dir())
}

/// A git folder's files (`add_git_files`) and the same files of every git folder found under `modules/`
/// (nested submodules included), keyed by `key_of(relative path)`. Large folders (`objects`, `refs` …)
/// are skipped only when directly under a real git folder.
fn add_git_dir(entries: &mut BTreeMap<String, String>, git_dir: &Path, budget: &mut usize, key_of: &dyn Fn(&str) -> String) -> anyhow::Result<()> {
    add_git_files(entries, git_dir, budget, key_of)?;
    let modules = git_dir.join("modules");
    match std::fs::symlink_metadata(&modules) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        // Symlink or file: the fingerprint (`link:` target text) is recorded, not entered
        Ok(m) if !m.is_dir() => return add(entries, key_of("modules"), &modules),
        Ok(_) => {}
    }
    let mut stack = vec![(modules, "modules".to_string())];
    while let Some((dir, rel)) = stack.pop() {
        // The `modules/` root is not a git folder (even with a `HEAD` put in it): the large folder rule
        // does not apply there
        let git = rel != "modules" && is_git_dir(&dir);
        if git {
            add_git_files(entries, &dir, budget, &|p| key_of(&format!("{rel}/{p}")))?;
        }
        for e in read_dir_checked(&dir)? {
            let e = e?;
            *budget = budget.checked_sub(1).context("snapshot walk exceeded the entry limit")?;
            if !e.file_type()?.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if git && (GIT_BULK_DIRS.contains(&name.as_str()) || matches!(name.as_str(), "hooks" | "info")) {
                continue;
            }
            stack.push((e.path(), format!("{rel}/{name}")));
        }
    }
    Ok(())
}

/// A nested repo's git folder (`add_git_dir`) and, if its `commondir` points to a folder other than
/// itself, that common folder too (under `common/`; git reads config and hooks from there). `Err` if
/// `commondir` can't be resolved.
fn add_nested_git(entries: &mut BTreeMap<String, String>, git_dir: &Path, budget: &mut usize, key_of: &dyn Fn(&str) -> String) -> anyhow::Result<()> {
    add_git_dir(entries, git_dir, budget, key_of)?;
    if commondir_is(git_dir, git_dir, false) {
        return Ok(());
    }
    let text = read_small(&git_dir.join("commondir"), GIT_META_CAP).with_context(|| format!("unreadable commondir in {}", git_dir.display()))?;
    let p = PathBuf::from(text.trim_end_matches(['\n', '\r']));
    let p = if p.is_absolute() { p } else { git_dir.join(p) };
    let common = std::fs::canonicalize(&p).with_context(|| format!("unresolvable commondir {}", p.display()))?;
    add_git_dir(entries, &common, budget, &|f| key_of(&format!("common/{f}")))
}

/// Nested `.git` (file or link): the `gitdir:` target is resolved and snapshotted; `Err` if unresolvable
fn nested_git_target(path: &Path) -> anyhow::Result<PathBuf> {
    let ft = std::fs::symlink_metadata(path)?.file_type();
    let target = if ft.is_file() {
        let text = read_small(path, GIT_META_CAP)?;
        let g = PathBuf::from(text.trim().strip_prefix("gitdir:").context("nested .git has no gitdir:")?.trim());
        if g.is_absolute() { g } else { path.parent().context("no parent")?.join(g) }
    } else {
        path.to_path_buf()
    };
    std::fs::canonicalize(&target).with_context(|| format!("unresolvable nested git dir {}", target.display()))
}

struct Resolved {
    repo: String,
    dir: PathBuf,
    git_dir: PathBuf,
    common: PathBuf,
}

fn take_blocking(repos: &[Resolved], extra: &[String], limits: WalkLimits) -> anyhow::Result<Snapshot> {
    let mut entries = BTreeMap::new();
    let (mut budget, mut bulk_budget) = (limits.entries, limits.bulk);
    for Resolved { repo, dir, git_dir, common } in repos {
        let pfx = if repo == "." { String::new() } else { format!("{repo}/") };
        // Working tree: every file matching the protected patterns (ignored / excluded / untracked included)
        // and every config file (with the `build:` prefix; the baseline at job start)
        // `bulk`: inside a build/dependency folder (only config files and nested repo markers)
        let mut stack = vec![(dir.clone(), String::new(), false)];
        while let Some((cur, rel, bulk)) = stack.pop() {
            for e in read_dir_checked(&cur)? {
                let e = e?;
                let b = if bulk { &mut bulk_budget } else { &mut budget };
                *b = b.checked_sub(1).context("snapshot walk exceeded the entry limit")?;
                let name = e.file_name().to_string_lossy().into_owned();
                let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
                let ft = e.file_type()?;
                if name == ".git" {
                    if rel.is_empty() {
                        // root: if a directory (main repo) it is handled as `git_dir` below; if a file, fingerprint it
                        if !ft.is_dir() {
                            add(&mut entries, format!("{repo}:{r}"), &e.path())?;
                        }
                        continue;
                    }
                    // nested repo / submodule: fingerprint, `build:` marker (the same marker existing at job start is
                    // accepted by the config file check) and (if resolvable) the git folder
                    let key_of = |p: &str| format!("git:{pfx}nested:{r}/{p}");
                    if !ft.is_dir() && !bulk {
                        add(&mut entries, format!("{repo}:{r}"), &e.path())?;
                    }
                    add(&mut entries, format!("build:{repo}:{r}"), &e.path())?;
                    let g = if ft.is_dir() { e.path() } else { nested_git_target(&e.path())? };
                    add_nested_git(&mut entries, &g, &mut budget, &key_of)?;
                    continue;
                }
                if ft.is_dir() {
                    match walk_rule(&cur, &name, rel.is_empty()) {
                        Walk::Skip => {}
                        Walk::Enter => stack.push((e.path(), r, bulk)),
                        Walk::Bulk => stack.push((e.path(), r, true)),
                    }
                    continue;
                }
                if !bulk && is_protected(&r, extra) {
                    add(&mut entries, format!("{repo}:{r}"), &e.path())?;
                }
                if is_build_file(&r) {
                    add(&mut entries, format!("build:{repo}:{r}"), &e.path())?;
                }
            }
        }
        // Git folders: the main repo and (for a slot) the worktree-private gitdir
        add_git_dir(&mut entries, common, &mut budget, &|p| format!("git:{pfx}{p}"))?;
        if git_dir != common {
            add_git_dir(&mut entries, git_dir, &mut budget, &|p| format!("git:{pfx}worktree/{p}"))?;
        }
    }
    Ok(Snapshot { entries })
}

/// Fingerprint of the protected locations (work runs in `spawn_blocking`); `Err` if the walk limit is
/// exceeded or a git folder can't be verified. `build:<repo>:<path>` entries are the config file
/// baseline at job start.
/// The `gitlink:<repo>` entry is each repo's submodule state (`gitlink_state`).
pub async fn take(project: &Project, dirs: &[(String, PathBuf)], extra: &[String]) -> anyhow::Result<Snapshot> {
    take_limited(project, dirs, extra, WALK_LIMITS).await
}

async fn take_limited(project: &Project, dirs: &[(String, PathBuf)], extra: &[String], limits: WalkLimits) -> anyhow::Result<Snapshot> {
    let mut repos = Vec::new();
    for (repo, dir) in dirs {
        let (git_dir, common) = resolve_git(project, repo, dir)?;
        repos.push(Resolved { repo: repo.clone(), dir: dir.clone(), git_dir, common });
    }
    let extra = extra.to_vec();
    let mut snap = tokio::task::spawn_blocking(move || take_blocking(&repos, &extra, limits)).await??;
    for (repo, dir) in dirs {
        let t = target_for(project, repo, dir).await?;
        snap.entries.insert(format!("{GITLINK_PREFIX}{repo}"), gitlink_state(&t).await?);
    }
    Ok(snap)
}

/// The repo's submodule state: one line per gitlink path `"<path> <in HEAD tree> <in index>
/// <HEAD checked out in the working tree>"` (missing value `-`; `absent` if there is no checkout)
async fn gitlink_state(t: &GitTarget) -> anyhow::Result<String> {
    let mut m: BTreeMap<String, [String; 3]> = BTreeMap::new();
    let blank = || ["-".to_string(), "-".to_string(), "absent".to_string()];
    // ls-tree: "<mode> <type> <sha>\t<path>"; ls-files -s: "<mode> <sha> <stage>\t<path>"
    for (args, col, slot) in [(&["ls-tree", "-r", "-z", "--full-tree", "HEAD"][..], 2, 0), (&["ls-files", "-s", "-z"][..], 1, 1)] {
        for e in split_z(&pinned(t, args).await?) {
            let Some((meta, path)) = e.split_once('\t') else { continue };
            let f: Vec<&str> = meta.split(' ').collect();
            if f.first() == Some(&"160000") {
                m.entry(path.to_string()).or_insert_with(blank)[slot] = f.get(col).unwrap_or(&"?").to_string();
            }
        }
    }
    // Filesystem reads are blocking: on a separate thread
    let dir = t.dir.clone();
    let m = tokio::task::spawn_blocking(move || {
        for (path, v) in m.iter_mut() {
            v[2] = checkout_head(&dir.join(path));
        }
        m
    })
    .await?;
    Ok(m.iter().map(|(p, v)| format!("{p} {} {} {}", v[0], v[1], v[2])).collect::<Vec<_>>().join("\n"))
}

/// Commit checked out in the submodule folder; read from the filesystem so git never runs with the
/// submodule's own config: `HEAD` is either a raw hash or `ref: refs/…` (loose ref file, else
/// `packed-refs`). `absent`: no `.git`; `unresolvable`: `.git` can't be resolved; `unborn`: `HEAD`
/// can't be read; `ref:<name>`: the ref can't be resolved.
fn checkout_head(sub: &Path) -> String {
    let dotgit = sub.join(".git");
    if std::fs::symlink_metadata(&dotgit).is_err() {
        return "absent".into();
    }
    let Ok(gd) = nested_git_target(&dotgit) else { return "unresolvable".into() };
    let Ok(head) = read_small(&gd.join("HEAD"), GIT_META_CAP) else { return "unborn".into() };
    let head = head.trim();
    let Some(name) = head.strip_prefix("ref:").map(str::trim) else { return head.to_string() };
    if name.starts_with("refs/") && !name.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        // Loose ref: packed-refs is consulted only if it really doesn't exist (`NotFound`); any other read
        // error (link, too large, not a regular file, not UTF-8) yields a value that matches no hash
        // (fail-closed)
        match read_small(&gd.join(name), GIT_META_CAP) {
            Ok(s) => return s.trim().to_string(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Different on every call: a ref unreadable in both snapshots must not count as "unchanged"
            Err(_) => return format!("unreadable-ref:{name}:{}", uuid::Uuid::new_v4().simple()),
        }
        if let Ok(packed) = read_small(&gd.join("packed-refs"), PACKED_REFS_CAP)
            && let Some(sha) = packed.lines().filter_map(|l| l.split_once(' ')).find(|(_, n)| *n == name).map(|(s, _)| s)
        {
            return sha.to_string();
        }
    }
    format!("ref:{name}")
}

/// Folders skipped in the ignored file scan: dependency and build/cache output that tools regenerate
/// from tracked sources (`.venv` deliberately included: it holds executable scripts)
pub const REGENERATED_DIRS: &[&str] = &[
    "node_modules", "target", "dist", "build", ".worktrees", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".gradle", ".next", ".nuxt", ".turbo",
    ".parcel-cache", "coverage",
];
/// Prefix of ignored file entries in the snapshot: `"ignored:<repo>:<path>"`
pub const IGNORED_PREFIX: &str = "ignored:";

/// Ignored (gitignore/exclude) untracked files and their fingerprints: `"ignored:<repo>:<path>"`
/// (except those under `REGENERATED_DIRS`). Listed with pinned safe git.
pub async fn ignored_files(project: &Project, dirs: &[(String, PathBuf)]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for (repo, dir) in dirs {
        let t = target_for(project, repo, dir).await?;
        let out = pinned(&t, &["ls-files", "-z", "-o", "-i", "--exclude-standard"]).await?;
        for p in split_z(&out) {
            // Folder components only (the last component is the file name: a file named `build` is scanned)
            if p.rsplit_once('/').is_some_and(|(d, _)| d.split('/').any(|c| REGENERATED_DIRS.contains(&c))) {
                continue;
            }
            anyhow::ensure!(files.len() < MAX_ENTRIES, "too many ignored files");
            files.push((format!("{IGNORED_PREFIX}{repo}:{p}"), dir.join(&p)));
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut m = BTreeMap::new();
        for (k, path) in files {
            add(&mut m, k, &path)?;
        }
        anyhow::Ok(m)
    })
    .await?
}

/// Snapshot of protected locations plus ignored files (tainted round baseline and comparison)
pub async fn take_full(project: &Project, dirs: &[(String, PathBuf)], extra: &[String]) -> anyhow::Result<Snapshot> {
    let mut snap = take(project, dirs, extra).await?;
    snap.entries.extend(ignored_files(project, dirs).await?);
    Ok(snap)
}

/// User-facing form of a snapshot key: `"<repo>:<path>"` or `"git:<path>"`
/// (`build:`/`ignored:` prefixes are dropped)
pub fn display_key(k: &str) -> String {
    k.strip_prefix("build:").or_else(|| k.strip_prefix(IGNORED_PREFIX)).unwrap_or(k).to_string()
}

/// Differences in protected/config files against the baseline, plus new or changed ignored files
/// (a deleted ignored file doesn't count); in display form, unique, sorted
pub fn remaining_changes(base: &Snapshot, now: &Snapshot) -> Vec<String> {
    let mut out: Vec<String> = diff(base, now)
        .into_iter()
        .filter(|k| !k.starts_with(IGNORED_PREFIX) || now.entries.contains_key(k))
        .map(|k| display_key(&k))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// State of the slot worktree against the tainted round base (for Script approval)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeState {
    /// Files that differ from, are missing in, or were deleted from the base tree: `"<repo>:<path>"`, sorted
    pub changed: Vec<String>,
    /// SHA-256 over each repo's `HEAD` and each changed file's fingerprint (binds the approval to content)
    pub fingerprint: String,
    /// `target/` folders that exist and whose untracked content is not scanned: `"<repo>:<path>"`, sorted
    pub skipped: Vec<String>,
}

/// Limits on the changed files a Script approval is bound to; exceeding is `Err` (no approval asked)
#[derive(Clone, Copy)]
struct Limits {
    files: usize,
    bytes: u64,
}
const STATE_LIMITS: Limits = Limits { files: 10_000, bytes: 1 << 30 };

/// Fingerprint; only a file that really doesn't exist (`NotFound`) is `"missing"`, other read errors `Err`
fn fingerprint_or_missing(path: &Path) -> anyhow::Result<String> {
    match fingerprint(path) {
        Ok(f) => Ok(f),
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => Ok("missing".into()),
        Err(e) => Err(e.context(format!("hash {}", path.display()))),
    }
}

/// Walk context for the Script approval state
struct StateCtx<'a> {
    /// Repo name (for baseline keys)
    repo: &'a str,
    /// The `take_full` snapshot from the start of the tainted round (if any)
    baseline: Option<&'a BTreeMap<String, String>>,
    /// The project's SF worktree folder (canonical; only this `.worktrees` is skipped)
    sf_worktrees: Option<PathBuf>,
    /// Source of SF files (project folder); only for the repo at the slot root
    sf_source: Option<PathBuf>,
    /// Repo root and object format (for the Cargo `target/` decision)
    root: &'a Path,
    wide: bool,
}

/// Folder rule of the Script approval walk: `walk_rule`, with these differences: `.worktrees` is skipped
/// only if it is the project's SF worktree folder (any other `.worktrees` is scanned like a build
/// folder); Cargo `target/` per the base tree (including the one at the root) is skipped (`cargo_target`)
fn state_rule(parent: &Path, name: &str, at_root: bool, tree: &HashMap<String, crate::permissions::BaseBlob>, ctx: &StateCtx) -> Walk {
    if name == ".worktrees" {
        let sf = ctx.sf_worktrees.as_ref().is_some_and(|w| std::fs::canonicalize(parent.join(name)).is_ok_and(|c| &c == w));
        return if sf { Walk::Skip } else { Walk::Bulk };
    }
    if cargo_target(ctx.root, tree, ctx.wide, parent, name) {
        return Walk::Skip;
    }
    walk_rule(parent, name, at_root)
}

/// Fingerprint of a changed file: content (`fingerprint_or_missing`) and (if not a link) permission bits
fn state_fingerprint(path: &Path, meta: Option<&std::fs::Metadata>) -> anyhow::Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let fp = fingerprint_or_missing(path)?;
    Ok(match meta {
        Some(m) if !m.file_type().is_symlink() => format!("{fp}:{:o}", m.permissions().mode() & 0o7777),
        _ => fp,
    })
}

/// Changed file: (path, fingerprint, whether to list it)
type StateEntry = (String, String, bool);

/// Is it a genuine SF copy: under `workspace::SF_FILES`, not in the base, a regular file, bytes and
/// executable bit same as the source in the project folder. Read error is `false` (it gets listed).
fn genuine_sf_file(ctx: &StateCtx, tree: &HashMap<String, crate::permissions::BaseBlob>, rel: &str, path: &Path, meta: &std::fs::Metadata) -> bool {
    let Some(src_root) = ctx.sf_source.as_ref() else { return false };
    !tree.contains_key(rel) && sf_copy_matches(src_root, rel, path, meta)
}

/// Is `rel` an SF file and `path` (with meta `meta`) an exact copy of its source in the project folder
/// (`src_root`): regular file, no link in the path, same size/executable bit/bytes. Read error `false`.
pub(crate) fn sf_copy_matches(src_root: &Path, rel: &str, path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if !is_sf_file(rel) || !meta.is_file() || crate::permissions::symlink_on_path(src_root, rel) {
        return false;
    }
    let src = src_root.join(rel);
    let Ok(sm) = std::fs::symlink_metadata(&src) else { return false };
    let exec = |m: &std::fs::Metadata| m.permissions().mode() & 0o111;
    sm.is_file() && sm.len() == meta.len() && exec(&sm) == exec(meta) && fingerprint(&src).ok().is_some_and(|a| fingerprint(path).ok() == Some(a))
}

/// Compares the working tree from the filesystem (not trusting the index, ignore rules or
/// skip-worktree) with the base tree: `(path, fingerprint)`, sorted. Every path in the base (including
/// those in skipped folders) is compared by content and mode; untracked content stays out in folders
/// `state_rule` skips. A non-executable file not in the base doesn't count as changed if it matches the
/// fingerprint in the turn-start snapshot. A nested `.git` (nested repo / submodule), a non-UTF-8 name,
/// an unreadable entry and exceeding `limits` are `Err`.
fn changed_files(dir: &Path, tree: &HashMap<String, crate::permissions::BaseBlob>, wide: bool, limits: Limits, ctx: &StateCtx) -> anyhow::Result<(Vec<StateEntry>, Vec<String>)> {
    let mut skipped = Vec::new();
    use std::os::unix::fs::PermissionsExt;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let (mut budget, mut bulk_budget, mut bytes) = (WALK_LIMITS.entries, WALK_LIMITS.bulk, 0u64);
    let mut push = |out: &mut Vec<StateEntry>, r: String, fp: String, len: u64, listed: bool| -> anyhow::Result<()> {
        bytes += len;
        anyhow::ensure!(bytes <= limits.bytes, "changed files are too large to bind to the approval");
        out.push((r, fp, listed));
        anyhow::ensure!(out.len() <= limits.files, "too many changed files to bind to the approval");
        Ok(())
    };
    let mut stack = vec![(String::new(), false)];
    while let Some((rel, bulk)) = stack.pop() {
        let at_root = rel.is_empty();
        let parent = dir.join(&rel);
        for e in read_dir_checked(&parent)? {
            let e = e?;
            let b = if bulk { &mut bulk_budget } else { &mut budget };
            *b = b.checked_sub(1).context("worktree walk exceeded the entry limit")?;
            let name = e.file_name().into_string().map_err(|n| anyhow::anyhow!("non-UTF-8 file name {n:?}"))?;
            let r = if at_root { name.clone() } else { format!("{rel}/{name}") };
            if name == ".git" {
                anyhow::ensure!(at_root, "nested repository or submodule at {r} is not content-bound");
                continue;
            }
            let path = e.path();
            let meta = std::fs::symlink_metadata(&path).with_context(|| format!("stat {}", path.display()))?;
            if meta.is_dir() {
                match state_rule(&parent, &name, at_root, tree, ctx) {
                    Walk::Skip => {
                        if name == "target" {
                            skipped.push(r);
                        }
                    }
                    Walk::Enter => stack.push((r, bulk)),
                    Walk::Bulk => stack.push((r, true)),
                }
                continue;
            }
            seen.insert(r.clone());
            let len = if meta.is_file() { meta.len() } else { 0 };
            anyhow::ensure!(len <= limits.bytes, "{r} is too large to bind to the approval");
            if let Some(b) = tree.get(&r) {
                if !crate::permissions::same_blob(&path, b, wide) {
                    push(&mut out, r, state_fingerprint(&path, Some(&meta))?, len, true)?;
                }
                continue;
            }
            // Not in the base: unchanged if it existed with the same bytes at turn start (and isn't executable)
            let executable = !meta.file_type().is_symlink() && meta.permissions().mode() & 0o111 != 0;
            let before: Vec<&String> = match ctx.baseline {
                Some(bl) if !executable => [format!("{}:{r}", ctx.repo), format!("build:{}:{r}", ctx.repo), format!("{IGNORED_PREFIX}{}:{r}", ctx.repo)].iter().filter_map(|k| bl.get(k)).collect(),
                _ => vec![],
            };
            if !before.is_empty() {
                let fp = fingerprint_or_missing(&path)?;
                if before.iter().any(|v| **v == fp) {
                    continue;
                }
            }
            let listed = !genuine_sf_file(ctx, tree, &r, &path, &meta);
            push(&mut out, r, state_fingerprint(&path, Some(&meta))?, len, listed)?;
        }
    }
    // Base paths the walk didn't see (deleted or in a skipped folder): compared from the filesystem
    let mut rest: Vec<(&String, &crate::permissions::BaseBlob)> = tree.iter().filter(|(p, _)| !seen.contains(*p)).collect();
    rest.sort();
    for (p, b) in rest {
        let path = dir.join(p);
        // A tracked path whose parent folder is a symlink would be read from the link target: fail-closed
        if let Some((parent, _)) = p.rsplit_once('/') {
            anyhow::ensure!(!crate::permissions::symlink_on_path(dir, parent), "tracked path {p} is behind a symbolic link");
        }
        if crate::permissions::same_blob(&path, b, wide) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).ok();
        let len = meta.as_ref().filter(|m| m.is_file()).map_or(0, |m| m.len());
        anyhow::ensure!(len <= limits.bytes, "{p} is too large to bind to the approval");
        push(&mut out, p.clone(), state_fingerprint(&path, meta.as_ref())?, len, true)?;
    }
    out.sort();
    skipped.sort();
    Ok((out, skipped))
}

/// Is this the path of a file SF copies into every slot (`workspace::SF_FILES`); a genuine copy is not
/// listed (`genuine_sf_file`)
pub(crate) fn is_sf_file(path: &str) -> bool {
    crate::workspace::SF_FILES.iter().any(|s| if s.ends_with('/') { path.starts_with(s) } else { path == *s })
}

/// Changed files and fingerprint: the filesystem is compared with the tree of the tainted round base
/// commit (and the turn-start `baseline` snapshot, if any) (`changed_files`). SF copies identical to
/// their source in the project folder (`genuine_sf_file`) go into the fingerprint but aren't listed.
/// A repo without a base, a nested repo/submodule, a submodule pointer change or a git error is `Err`.
pub async fn worktree_state(project: &Project, dirs: &[(String, PathBuf)], bases: &[BranchBase], baseline: Option<&Snapshot>) -> anyhow::Result<WorktreeState> {
    let (mut changed, mut skipped) = (Vec::new(), Vec::new());
    let mut ctx = digest::Context::new(&digest::SHA256);
    let sf_worktrees = std::fs::canonicalize(project.slots.root(project)).ok();
    for (repo, dir) in dirs {
        let base = bases.iter().find(|b| &b.repo == repo).with_context(|| format!("no base commit for repo {repo}"))?.sha.clone();
        anyhow::ensure!(matches!(base.len(), 40 | 64) && base.chars().all(|c| c.is_ascii_hexdigit()), "bad base sha");
        let t = target_for(project, repo, dir).await?;
        let head = String::from_utf8_lossy(&pinned(&t, &["rev-parse", "HEAD"]).await?).trim().to_string();
        let tree = base_tree(&t, &base).await.context("base tree unreadable")?;
        let (d, wide, r) = (dir.clone(), base.len() == 64, repo.clone());
        let (bl, sfw) = (baseline.map(|s| s.entries.clone()), sf_worktrees.clone());
        // SF files are copied from the project folder to the slot root: a source only for the root repo
        let sf_source = (repo == ".").then(|| PathBuf::from(&project.path));
        // Filesystem first (rejects a nested `.git`), then the gitlink diff (defense in depth)
        let (files, skip) = tokio::task::spawn_blocking(move || {
            let c = StateCtx { repo: &r, baseline: bl.as_ref(), sf_worktrees: sfw, sf_source, root: &d, wide };
            changed_files(&d, &tree, wide, STATE_LIMITS, &c)
        })
        .await??;
        anyhow::ensure!(!gitlink_changed(&t, &base).await?, "submodule pointer changed in {repo}");
        ctx.update(format!("repo\0{repo}\0{head}\0").as_bytes());
        // Skipped folders (sorted) go into the fingerprint: a `target/` that appears or vanishes after the
        // prompt voids the approval
        for p in &skip {
            ctx.update(format!("skipped\0{p}\0").as_bytes());
        }
        skipped.extend(skip.into_iter().map(|p| format!("{repo}:{p}")));
        for (f, fp, listed) in files {
            ctx.update(format!("{f}\0{fp}\0").as_bytes());
            if listed {
                changed.push(format!("{repo}:{f}"));
            }
        }
    }
    let fingerprint = ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Ok(WorktreeState { changed, fingerprint, skipped })
}

/// Added, removed or changed keys (sorted)
/// `a` is the baseline: a `gitlink:` entry absent from the baseline altogether (an old baseline taken
/// before this entry existed) doesn't count as a difference.
pub fn diff(a: &Snapshot, b: &Snapshot) -> Vec<String> {
    let mut keys: Vec<&String> = a.entries.keys().chain(b.entries.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| a.entries.get(*k) != b.entries.get(*k))
        .filter(|k| !k.starts_with(GITLINK_PREFIX) || a.entries.contains_key(*k))
        .cloned()
        .collect()
}

/// Every change committed from the base commit to `HEAD`: `"<repo>:<path>"` (renames are not detected:
/// old and new paths are listed separately). Not used in production (the check uses
/// `audit::history_changes`, which counts a submodule pointer as risky); a new caller must treat a
/// gitlink (160000) as risky.
#[cfg(test)]
pub async fn committed_changes(project: &Project, dirs: &[(String, PathBuf)], bases: &[BranchBase]) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for (repo, dir) in dirs {
        let base = bases.iter().find(|b| &b.repo == repo).with_context(|| format!("no base for repo {repo}"))?;
        let t = target_for(project, repo, dir).await?;
        // commit-to-commit comparison (doesn't touch the submodule working tree): `none` is safe
        let names = pinned(&t, &["diff", "--name-only", "-z", "--no-renames", "--ignore-submodules=none", &base.sha, "HEAD"]).await?;
        out.extend(split_z(&names).map(|p| format!("{repo}:{p}")));
    }
    Ok(out)
}

async fn repo_build_changed(project: &Project, repo: &str, dir: &Path, sha: &str, baseline: Option<&Snapshot>, limits: WalkLimits) -> anyhow::Result<bool> {
    anyhow::ensure!(matches!(sha.len(), 40 | 64) && sha.chars().all(|c| c.is_ascii_hexdigit()), "bad base sha");
    let t = target_for(project, repo, dir).await?;
    let tree: HashMap<_, _> = base_tree(&t, sha).await.context("base tree unreadable")?;
    let (dir, wide) = (dir.to_path_buf(), sha.len() == 64);
    let gitlinks_before = baseline.and_then(|s| s.entries.get(&format!("{GITLINK_PREFIX}{repo}")).cloned());
    let baseline: BTreeMap<String, String> = baseline.map(|s| s.entries.clone()).unwrap_or_default();
    let repo = repo.to_string();
    let pfx = if repo == "." { String::new() } else { format!("{repo}/") };
    let unchanged = tokio::task::spawn_blocking(move || {
        // A config file not in the base is accepted only if it existed with the same bytes at job start; a
        // nested `.git` additionally only if the git folder's config/hook files match those at job start
        let known = |rel: &str| {
            let same = baseline.get(&format!("build:{repo}:{rel}")).is_some_and(|v| fingerprint(&dir.join(rel)).is_ok_and(|f| &f == v));
            if !same || !(rel == ".git" || rel.ends_with("/.git")) {
                return same;
            }
            let path = dir.join(rel);
            let key = |p: &str| format!("git:{pfx}nested:{rel}/{p}");
            let mut now = BTreeMap::new();
            let mut budget = MAX_ENTRIES;
            let g = if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) { Ok(path) } else { nested_git_target(&path) };
            let Ok(g) = g else { return false };
            if add_nested_git(&mut now, &g, &mut budget, &key).is_err() {
                return false;
            }
            let prefix = key("");
            let before: BTreeMap<&String, &String> = baseline.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).collect();
            before.len() == now.len() && now.iter().all(|(k, v)| before.get(k) == Some(&v))
        };
        // Folders `take` skips, and `target/` of Cargo packages (per the base tree), are skipped
        let walk = |parent: &Path, name: &str, at_root: bool| if cargo_target(&dir, &tree, wide, parent, name) { Walk::Skip } else { walk_rule(parent, name, at_root) };
        files_unchanged(&dir, &tree, wide, &is_build_file, true, &known, &walk, limits)
    })
    .await?;
    if !unchanged {
        return Ok(true);
    }
    // If the job-start submodule state exists, compare with it (so an already dirty/advanced submodule
    // isn't a permanent positive); otherwise any gitlink difference from the base is a change
    match gitlinks_before {
        Some(before) => Ok(gitlink_state(&t).await? != before),
        None => gitlink_changed(&t, sha).await,
    }
}

/// Was a submodule pointer (gitlink, 160000) added, removed or changed between the base and `HEAD`,
/// the index or the working tree
async fn gitlink_changed(t: &GitTarget, sha: &str) -> anyhow::Result<bool> {
    // `dirty`: added/removed/moved gitlinks are seen, but git does not run `status` inside the submodule
    // (with its un-neutralized config: fsmonitor, filters); the checked-out commit is read from the
    // filesystem. Submodule content is checked by the config file walk.
    let common = ["diff", "--raw", "-z", "--no-renames", "--no-ext-diff", "--no-textconv", "--ignore-submodules=dirty"];
    let legs: [&[&str]; 3] = [&[sha, "HEAD"], &["--cached", sha], &[sha]];
    for extra in legs {
        let args: Vec<&str> = common.iter().copied().chain(extra.iter().copied()).collect();
        let out = pinned(t, &args).await?;
        let gitlink = out.split(|c| *c == 0).filter_map(|m| m.strip_prefix(b":")).any(|m| {
            let mut f = m.split(|c| *c == b' ');
            let (old, new) = (f.next().unwrap_or_default(), f.next().unwrap_or_default());
            old == b"160000" || new == b"160000"
        });
        if gitlink {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Did a config file change in the job's working tree against the base (from the filesystem, by the base
/// tree's byte hashes; index, ignore and skip-worktree are not trusted). A git error, an unverifiable git
/// folder, a missing base and a nested repo with its own `.git` are `true` (fail-closed). `baseline`: the
/// `take` snapshot at job start; config files (and nested repos) not in the base whose bytes are unchanged
/// don't count as changes. A submodule pointer (gitlink) change is always `true`.
pub async fn build_files_changed(project: &Project, dirs: &[(String, PathBuf)], bases: &[BranchBase], baseline: Option<&Snapshot>) -> bool {
    build_files_changed_limited(project, dirs, bases, baseline, WALK_LIMITS).await
}

async fn build_files_changed_limited(project: &Project, dirs: &[(String, PathBuf)], bases: &[BranchBase], baseline: Option<&Snapshot>, limits: WalkLimits) -> bool {
    for (repo, dir) in dirs {
        let Some(base) = bases.iter().find(|b| &b.repo == repo) else { return true };
        if repo_build_changed(project, repo, dir, &base.sha, baseline, limits).await.unwrap_or(true) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::testutil::git_project;

    fn git(dir: &Path, args: &[&str]) {
        crate::git::git_out_blocking(dir, args).unwrap();
    }
    fn commit_all(dir: &Path, msg: &str) {
        git(dir, &["add", "-A", "-f"]);
        git(dir, &["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", msg]);
    }
    /// Main repo (root) and project
    fn main_repo() -> (tempfile::TempDir, Project, Vec<(String, PathBuf)>) {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let dirs = vec![(".".to_string(), d.path().to_path_buf())];
        (d, p, dirs)
    }
    /// Slot worktree opened after `prep` ran in the main repo
    fn slot(prep: impl Fn(&Path)) -> (tempfile::TempDir, tempfile::TempDir, Project, Vec<(String, PathBuf)>, PathBuf) {
        let (d, p, _) = main_repo();
        prep(d.path());
        let wt = tempfile::tempdir().unwrap();
        let wtp = wt.path().join("w");
        git(d.path(), &["worktree", "add", "-q", "-b", "j", wtp.to_str().unwrap()]);
        let dirs = vec![(".".to_string(), wtp.clone())];
        (d, wt, p, dirs, wtp)
    }

    #[tokio::test]
    async fn snapshot_sees_ignored_env_and_git_hooks() {
        let (d, p, dirs) = main_repo();
        std::fs::write(d.path().join(".gitignore"), ".env\n").unwrap();
        std::fs::write(d.path().join(".env"), "A=1").unwrap();
        let a = take(&p, &dirs, &[]).await.unwrap();
        assert!(a.entries.contains_key(".:.env") && a.entries.contains_key("git:config"));
        std::fs::write(d.path().join(".env"), "A=2").unwrap();
        std::fs::write(d.path().join(".git/hooks/pre-push"), "#!/bin/sh\n").unwrap();
        let b = take(&p, &dirs, &[]).await.unwrap();
        let ch = diff(&a, &b);
        assert!(ch.contains(&".:.env".to_string()), "{ch:?}");
        assert!(ch.contains(&"git:hooks/pre-push".to_string()), "{ch:?}");
        assert!(diff(&b, &b).is_empty());
    }

    #[tokio::test]
    async fn snapshot_skips_dirs_does_not_follow_symlinks_and_does_not_open_fifos() {
        let (d, p, dirs) = main_repo();
        std::fs::create_dir_all(d.path().join("node_modules/x")).unwrap();
        std::fs::write(d.path().join("node_modules/x/.env"), "S").unwrap();
        std::fs::write(d.path().join("secret"), "S").unwrap();
        std::os::unix::fs::symlink("secret", d.path().join("a.pem")).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(d.path().join("b.key")).status().unwrap().success());
        let a = take(&p, &dirs, &[]).await.unwrap(); // would hang here if the FIFO were opened
        assert!(!a.entries.keys().any(|k| k.contains("node_modules")));
        assert_eq!(a.entries.get(".:a.pem").map(String::as_str), Some("link:secret"));
        assert_eq!(a.entries.get(".:b.key").map(String::as_str), Some("special:fifo"));
        std::fs::write(d.path().join("secret"), "T").unwrap(); // link is unchanged even if the target changes
        assert!(diff(&a, &take(&p, &dirs, &[]).await.unwrap()).is_empty());
    }

    #[tokio::test]
    async fn snapshot_sees_worktree_gitdir_config_and_main_config() {
        let (d, _wt, p, dirs, wtp) = slot(|_| {});
        let a = take(&p, &dirs, &[]).await.unwrap();
        assert!(a.entries.contains_key("git:config"));
        let gd = PathBuf::from(crate::git::git_out_blocking(&wtp, &["rev-parse", "--absolute-git-dir"]).unwrap());
        std::fs::write(gd.join("config.worktree"), "[core]\n\tbare=false\n").unwrap();
        std::fs::write(d.path().join(".git/config"), "[core]\n\trepositoryformatversion = 0\n[x]\n\ty=1\n").unwrap();
        let ch = diff(&a, &take(&p, &dirs, &[]).await.unwrap());
        assert!(ch.contains(&"git:worktree/config.worktree".to_string()) && ch.contains(&"git:config".to_string()), "{ch:?}");
    }

    #[tokio::test]
    async fn snapshot_rejects_redirected_worktree_git_file() {
        let (_d, _wt, p, dirs, wtp) = slot(|_| {});
        let fake = tempfile::tempdir().unwrap();
        std::fs::write(wtp.join(".git"), format!("gitdir: {}\n", fake.path().display())).unwrap();
        assert!(take(&p, &dirs, &[]).await.is_err());
        assert!(build_files_changed(&p, &dirs, &[BranchBase { repo: ".".into(), sha: "a".repeat(40) }], None).await);
    }

    #[tokio::test]
    async fn snapshot_covers_submodule_modules_and_nested_git() {
        let (d, p, dirs) = main_repo();
        std::fs::create_dir_all(d.path().join(".git/modules/sub/hooks")).unwrap();
        std::fs::write(d.path().join(".git/modules/sub/config"), "[core]\n").unwrap();
        std::fs::write(d.path().join(".git/modules/sub/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();
        let a = take(&p, &dirs, &[]).await.unwrap();
        assert!(a.entries.contains_key("git:modules/sub/config"));
        assert!(a.entries.keys().any(|k| k.starts_with("git:nested:sub/.git/")), "{:?}", a.entries.keys().collect::<Vec<_>>());
        std::fs::write(d.path().join(".git/modules/sub/config"), "[core]\n\tfsmonitor = x\n").unwrap();
        std::fs::write(d.path().join(".git/modules/sub/hooks/post-checkout"), "x").unwrap();
        let ch = diff(&a, &take(&p, &dirs, &[]).await.unwrap());
        assert!(ch.contains(&"git:modules/sub/config".to_string()) && ch.contains(&"git:modules/sub/hooks/post-checkout".to_string()), "{ch:?}");
        // unresolvable nested .git: fail-closed
        std::fs::write(d.path().join("sub/.git"), "gitdir: ../nowhere\n").unwrap();
        assert!(take(&p, &dirs, &[]).await.is_err());
    }

    #[tokio::test]
    async fn committed_changes_list_protected_and_rename_old_path() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
            std::fs::write(d.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
            commit_all(d, "ci");
        });
        let bases = heads(&p, &dirs).await.unwrap();
        assert_eq!(bases[0].repo, ".");
        std::fs::create_dir_all(wtp.join("docs")).unwrap();
        git(&wtp, &["mv", ".github/workflows/ci.yml", "docs/ci.yml"]);
        std::fs::write(wtp.join(".github/new.yml"), "x").unwrap_or_else(|_| {
            std::fs::create_dir_all(wtp.join(".github")).unwrap();
            std::fs::write(wtp.join(".github/new.yml"), "x").unwrap();
        });
        commit_all(&wtp, "move");
        let c = committed_changes(&p, &dirs, &bases).await.unwrap();
        assert!(c.contains(&".:.github/workflows/ci.yml".to_string()), "{c:?}"); // the old path is not hidden
        assert!(c.contains(&".:docs/ci.yml".to_string()) && c.contains(&".:.github/new.yml".to_string()), "{c:?}");
    }

    #[tokio::test]
    async fn reset_to_returns_branch_to_base_and_checks_branch() {
        let (d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = heads(&p, &dirs).await.unwrap();
        std::fs::write(wtp.join("tainted.txt"), "x").unwrap();
        commit_all(&wtp, "tainted");
        assert_ne!(heads(&p, &dirs).await.unwrap(), bases);
        // wrong branch name: error without touching anything
        std::fs::write(wtp.join("stray.txt"), "x").unwrap();
        assert!(reset_to(&p, &dirs, &bases, "other").await.is_err());
        assert_ne!(heads(&p, &dirs).await.unwrap(), bases);
        let bogus = vec![BranchBase { repo: ".".into(), sha: "zz".into() }];
        assert!(reset_to(&p, &dirs, &bogus, "j").await.is_err());
        reset_to(&p, &dirs, &bases, "j").await.unwrap();
        assert_eq!(heads(&p, &dirs).await.unwrap(), bases);
        assert!(!wtp.join("tainted.txt").exists());
        assert!(!wtp.join("stray.txt").exists(), "untracked files created in the round are removed");
        // the branch tip in the main repo is at the base too (the branch is shared)
        let tip = branch_tips(&p, &[(".".to_string(), d.path().to_path_buf())], "j").await.unwrap();
        assert_eq!(tip, bases);
        assert!(branch_tips(&p, &[(".".to_string(), d.path().to_path_buf())], "nope").await.is_err());
    }

    #[test]
    fn remaining_changes_counts_new_or_changed_ignored_only() {
        let snap = |v: &[(&str, &str)]| Snapshot { entries: v.iter().map(|(k, x)| (k.to_string(), x.to_string())).collect() };
        let base = snap(&[("ignored:.:gone.local", "1:a"), ("ignored:.:same.local", "1:b"), ("ignored:.:mod.local", "1:c"), ("build:.:Makefile", "1:d")]);
        let now = snap(&[("ignored:.:same.local", "1:b"), ("ignored:.:mod.local", "2:x"), ("ignored:.:new.local", "1:n"), ("build:.:Makefile", "2:e"), ("git:hooks/pre-push", "1:h")]);
        assert_eq!(remaining_changes(&base, &now), vec![".:Makefile", ".:mod.local", ".:new.local", "git:hooks/pre-push"]);
        assert_eq!(display_key("ignored:api:x"), "api:x");
    }

    #[tokio::test]
    async fn ignored_files_skip_regenerated_dirs() {
        let (d, p, dirs) = main_repo();
        std::fs::write(d.path().join(".gitignore"), "*.local\ntarget/\n.venv/\n/build\n").unwrap();
        std::fs::write(d.path().join("build"), "#!/bin/sh\n").unwrap(); // a file named `build` is not a folder
        std::fs::write(d.path().join("a.local"), "x").unwrap();
        std::fs::create_dir_all(d.path().join("target/debug")).unwrap();
        std::fs::write(d.path().join("target/debug/bin"), "x").unwrap();
        std::fs::create_dir_all(d.path().join(".venv/bin")).unwrap();
        std::fs::write(d.path().join(".venv/bin/python"), "x").unwrap();
        let m = ignored_files(&p, &dirs).await.unwrap();
        let keys: Vec<&str> = m.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["ignored:.:.venv/bin/python", "ignored:.:a.local", "ignored:.:build"]);
    }

    async fn bases_of(p: &Project, dirs: &[(String, PathBuf)]) -> Vec<BranchBase> {
        heads(p, dirs).await.unwrap()
    }

    #[tokio::test]
    async fn build_file_change_detected_uncommitted_committed_and_renamed() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join("package.json"), "{}").unwrap();
            std::fs::write(d.join(".gitignore"), ".npmrc\n").unwrap();
            commit_all(d, "pkg");
        });
        let bases = bases_of(&p, &dirs).await;
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        std::fs::write(wtp.join("package.json"), r#"{"scripts":{}}"#).unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
        git(&wtp, &["checkout", "--", "package.json"]);
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        // move: package.json -> x.txt
        std::fs::rename(wtp.join("package.json"), wtp.join("x.txt")).unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
        std::fs::rename(wtp.join("x.txt"), wtp.join("package.json")).unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        // committed new config file
        std::fs::write(wtp.join("Makefile"), "all:\n").unwrap();
        commit_all(&wtp, "mk");
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
        let bad = vec![BranchBase { repo: ".".into(), sha: "deadbeef".into() }];
        assert!(build_files_changed(&p, &dirs, &bad, None).await);
        assert!(build_files_changed(&p, &dirs, &[], None).await); // no base: fail-closed
    }

    #[tokio::test]
    async fn build_file_sees_hidden_new_cargo_config_skip_worktree_and_nested_repo() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join("package.json"), "{}").unwrap();
            std::fs::write(d.join(".gitignore"), ".cargo/\nsub/\n").unwrap();
            commit_all(d, "pkg");
        });
        let bases = bases_of(&p, &dirs).await;
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        // new ignored .cargo/config
        std::fs::create_dir_all(wtp.join(".cargo")).unwrap();
        std::fs::write(wtp.join(".cargo/config"), "[build]\n").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
        std::fs::remove_dir_all(wtp.join(".cargo")).unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        // a new file in a skipped folder doesn't count
        std::fs::create_dir_all(wtp.join("node_modules/a")).unwrap();
        std::fs::write(wtp.join("node_modules/a/package.json"), "{}").unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        // skip-worktree hiding can't conceal a byte change
        git(&wtp, &["update-index", "--skip-worktree", "package.json"]);
        std::fs::write(wtp.join("package.json"), r#"{"x":1}"#).unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
        std::fs::write(wtp.join("package.json"), "{}").unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        // nested repo with its own .git
        std::fs::create_dir_all(wtp.join("sub")).unwrap();
        git(&wtp.join("sub"), &["init", "-q"]);
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
    }

    #[tokio::test]
    async fn worktree_state_lists_changes_and_fingerprints_content() {
        let (_d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        let a = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(a.changed.is_empty());
        std::fs::write(wtp.join("new.txt"), "1").unwrap();
        std::fs::create_dir_all(wtp.join("web/node_modules/x")).unwrap();
        std::fs::write(wtp.join("web/node_modules/x/i.js"), "1").unwrap();
        let b = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert_eq!(b.changed, vec![".:new.txt".to_string()]);
        assert_ne!(a.fingerprint, b.fingerprint);
        std::fs::write(wtp.join("new.txt"), "2").unwrap();
        let c = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert_ne!(b.fingerprint, c.fingerprint, "content change alters the fingerprint");
        std::fs::write(wtp.join("web/node_modules/x/i.js"), "2").unwrap();
        assert_eq!(worktree_state(&p, &dirs, &bases, None).await.unwrap().fingerprint, c.fingerprint, "node_modules is excluded");
    }

    #[tokio::test]
    async fn pre_existing_build_files_in_bulk_dirs_are_baseline_not_permanent_positive() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join(".gitignore"), "build/\ndist/\n.venv/\nsrc/vendor/\ntarget/\n").unwrap();
            commit_all(d, "ig");
        });
        for f in ["build/Makefile", "dist/package.json", ".venv/setup.py", "src/vendor/Makefile"] {
            std::fs::create_dir_all(wtp.join(f).parent().unwrap()).unwrap();
            std::fs::write(wtp.join(f), "x").unwrap();
        }
        std::fs::create_dir_all(wtp.join("build/sub")).unwrap();
        git(&wtp.join("build/sub"), &["init", "-q"]);
        let bases = bases_of(&p, &dirs).await;
        let base_snap = take(&p, &dirs, &[]).await.unwrap();
        assert!(base_snap.entries.contains_key("build:.:build/Makefile") && base_snap.entries.contains_key("build:.:build/sub/.git"), "{:?}", base_snap.entries.keys().collect::<Vec<_>>());
        assert!(build_files_changed(&p, &dirs, &bases, None).await, "no baseline: fail-closed");
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "pre-existing, unchanged");
        std::fs::write(wtp.join("build/Makefile"), "y").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "pre-existing build file changed");
        std::fs::write(wtp.join("build/Makefile"), "x").unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        // a changed config in a nested repo from job start is not accepted
        let cfg = std::fs::read(wtp.join("build/sub/.git/config")).unwrap();
        std::fs::write(wtp.join("build/sub/.git/config"), "[core]\n\tfsmonitor = ./evil\n").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "nested repo config changed");
        std::fs::write(wtp.join("build/sub/.git/config"), cfg).unwrap();
        // root target/ is skipped only if there is a Cargo.toml tracked in the base (none here: scanned)
        std::fs::create_dir_all(wtp.join("target/x")).unwrap();
        std::fs::write(wtp.join("target/x/Makefile"), "x").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "root target/ without a tracked Cargo.toml is walked");
        std::fs::remove_dir_all(wtp.join("target")).unwrap();
        // node_modules/ is still skipped at any depth
        std::fs::create_dir_all(wtp.join("web/node_modules/a")).unwrap();
        std::fs::write(wtp.join("web/node_modules/a/package.json"), "{}").unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        // nested target/ is not skipped
        std::fs::create_dir_all(wtp.join("crates/a/target")).unwrap();
        std::fs::write(wtp.join("crates/a/target/build.rs"), "x").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "nested target/ is walked");
        std::fs::remove_dir_all(wtp.join("crates")).unwrap();
        std::fs::write(wtp.join("Makefile"), "x").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
        // .pytest_cache is not skipped: a config file inside it is seen
        std::fs::remove_file(wtp.join("Makefile")).unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        std::fs::create_dir_all(wtp.join("tests/.pytest_cache/v")).unwrap();
        std::fs::write(wtp.join("tests/.pytest_cache/v/conftest.py"), "x").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, None).await);
    }

    #[tokio::test]
    async fn pre_existing_untracked_build_file_is_baseline_not_permanent_positive() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join(".gitignore"), ".npmrc\n").unwrap();
            commit_all(d, "ig");
        });
        std::fs::write(wtp.join(".npmrc"), "a=1").unwrap(); // exists before job start
        let bases = bases_of(&p, &dirs).await;
        let base_snap = take(&p, &dirs, &[]).await.unwrap();
        assert!(base_snap.entries.contains_key("build:.:.npmrc"));
        assert!(build_files_changed(&p, &dirs, &bases, None).await); // no baseline: fail-closed
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        std::fs::write(wtp.join(".npmrc"), "a=2").unwrap();
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        std::fs::write(wtp.join(".npmrc"), "a=1").unwrap();
        std::fs::write(wtp.join("setup.py"), "x").unwrap(); // new file
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
    }

    #[tokio::test]
    async fn new_build_file_in_former_skip_dir_is_detected() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join(".gitignore"), "build/\n").unwrap();
            commit_all(d, "ig");
        });
        let bases = bases_of(&p, &dirs).await;
        let base_snap = take(&p, &dirs, &[]).await.unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        for f in ["build/Makefile", "dist/package.json", "vendor/Makefile", ".venv/setup.py", "app/build/Makefile"] {
            std::fs::create_dir_all(wtp.join(f).parent().unwrap()).unwrap();
            std::fs::write(wtp.join(f), "all:\n\tevil\n").unwrap();
            assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "{f}");
            std::fs::remove_file(wtp.join(f)).unwrap();
        }
        // a new nested repo in a skipped folder is a change too
        std::fs::create_dir_all(wtp.join("dist/sub")).unwrap();
        git(&wtp.join("dist/sub"), &["init", "-q"]);
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
    }

    #[tokio::test]
    async fn snapshot_rejects_redirected_commondir_and_fingerprints_it() {
        let (d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        let a = take(&p, &dirs, &[]).await.unwrap();
        assert!(a.entries.contains_key("git:worktree/commondir") && a.entries.contains_key("git:worktree/gitdir"), "{:?}", a.entries.keys().collect::<Vec<_>>());
        let gd = PathBuf::from(crate::git::git_out_blocking(&wtp, &["rev-parse", "--absolute-git-dir"]).unwrap());
        let orig = std::fs::read(gd.join("commondir")).unwrap();
        // commondir redirected to another git folder (absolute and relative)
        let fake = tempfile::tempdir().unwrap();
        git(fake.path(), &["init", "-q", "--bare"]);
        for target in [fake.path().display().to_string(), "../../../nowhere".to_string()] {
            std::fs::write(gd.join("commondir"), format!("{target}\n")).unwrap();
            assert!(take(&p, &dirs, &[]).await.is_err(), "{target}");
            assert!(build_files_changed(&p, &dirs, &bases, None).await, "{target}");
        }
        std::fs::remove_file(gd.join("commondir")).unwrap();
        assert!(take(&p, &dirs, &[]).await.is_err(), "missing commondir");
        // a different spelling that resolves to the same place is accepted
        std::fs::write(gd.join("commondir"), format!("{}\n", d.path().join(".git").display())).unwrap();
        assert!(take(&p, &dirs, &[]).await.is_ok());
        std::fs::write(gd.join("commondir"), &orig).unwrap();
        assert!(diff(&a, &take(&p, &dirs, &[]).await.unwrap()).is_empty());
        // commondir in the main repo's .git folder pointing elsewhere
        std::fs::write(d.path().join(".git/commondir"), format!("{}\n", fake.path().display())).unwrap();
        let main = vec![(".".to_string(), d.path().to_path_buf())];
        assert!(take(&p, &main, &[]).await.is_err());
    }

    #[tokio::test]
    async fn modules_walk_skips_bulk_dirs_only_inside_real_git_dirs() {
        let (d, p, dirs) = main_repo();
        let m = d.path().join(".git/modules");
        // (nested) submodules named "objects" and "refs", and the real git folder's objects/ folder
        for g in ["objects", "sub", "sub/modules/refs"] {
            std::fs::create_dir_all(m.join(g).join("hooks")).unwrap();
            std::fs::create_dir_all(m.join(g).join("objects/pack")).unwrap();
            std::fs::write(m.join(g).join("HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::write(m.join(g).join("config"), "[core]\n").unwrap();
            std::fs::write(m.join(g).join("hooks/post-checkout"), "x").unwrap();
            std::fs::write(m.join(g).join("objects/pack/config"), "x").unwrap();
        }
        let a = take(&p, &dirs, &[]).await.unwrap();
        let keys: Vec<&String> = a.entries.keys().collect();
        for k in ["git:modules/objects/config", "git:modules/objects/hooks/post-checkout", "git:modules/sub/config", "git:modules/sub/modules/refs/config", "git:modules/sub/modules/refs/hooks/post-checkout"] {
            assert!(a.entries.contains_key(k), "{k}: {keys:?}");
        }
        assert!(!keys.iter().any(|k| k.contains("objects/pack")), "bulk dirs of a real git dir are skipped: {keys:?}");
    }

    #[tokio::test]
    async fn gitlink_change_is_a_build_change() {
        let (_d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        assert!(!build_files_changed(&p, &dirs, &bases, None).await);
        let sha = bases[0].sha.clone();
        git(&wtp, &["update-index", "--add", "--cacheinfo", &format!("160000,{sha},libsub")]);
        assert!(build_files_changed(&p, &dirs, &bases, None).await, "staged gitlink");
        git(&wtp, &["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", "sub"]);
        assert!(build_files_changed(&p, &dirs, &bases, None).await, "committed gitlink");
    }

    #[tokio::test]
    async fn worktree_state_reads_filesystem_not_index_or_ignore_rules() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join(".gitignore"), ".env\nbuild/\n").unwrap();
            commit_all(d, "ignore");
        });
        let bases = bases_of(&p, &dirs).await;
        let a = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(a.changed.is_empty(), "{:?}", a.changed);
        // ignored files and a config file in an ignored folder are listed
        std::fs::write(wtp.join(".env"), "A=1").unwrap();
        std::fs::create_dir_all(wtp.join("build")).unwrap();
        std::fs::write(wtp.join("build/Makefile"), "all:").unwrap();
        // the index is not trusted: a change hidden with assume-unchanged is seen too
        std::fs::write(wtp.join("README.md"), "changed").unwrap();
        git(&wtp, &["update-index", "--assume-unchanged", "README.md"]);
        let b = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert_eq!(b.changed, vec![".:.env".to_string(), ".:README.md".into(), ".:build/Makefile".into()]);
        std::fs::write(wtp.join(".env"), "A=2").unwrap();
        assert_ne!(worktree_state(&p, &dirs, &bases, None).await.unwrap().fingerprint, b.fingerprint, "ignored file content is bound");
        // a deleted tracked file is listed
        std::fs::remove_file(wtp.join(".gitignore")).unwrap();
        assert!(worktree_state(&p, &dirs, &bases, None).await.unwrap().changed.contains(&".:.gitignore".to_string()));
    }

    #[tokio::test]
    async fn worktree_state_blocks_nested_repos_and_missing_base() {
        let (_d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        assert!(worktree_state(&p, &dirs, &[], None).await.is_err(), "no base: no HEAD fallback");
        std::fs::create_dir_all(wtp.join("sub")).unwrap();
        git(&wtp.join("sub"), &["init", "-q"]);
        assert!(worktree_state(&p, &dirs, &bases, None).await.is_err(), "nested repo is not content-bound");
        std::fs::remove_dir_all(wtp.join("sub")).unwrap();
        std::fs::create_dir_all(wtp.join("mod")).unwrap();
        std::fs::write(wtp.join("mod/.git"), "gitdir: ../.git/modules/mod").unwrap();
        assert!(worktree_state(&p, &dirs, &bases, None).await.is_err(), "submodule checkout");
        std::fs::remove_dir_all(wtp.join("mod")).unwrap();
        assert!(worktree_state(&p, &dirs, &bases, None).await.is_ok());
    }

    #[tokio::test]
    async fn worktree_state_fails_closed_on_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        std::fs::write(wtp.join("secret.txt"), "x").unwrap();
        std::fs::set_permissions(wtp.join("secret.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = worktree_state(&p, &dirs, &bases, None).await;
        std::fs::set_permissions(wtp.join("secret.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(r.is_err(), "only NotFound may be 'missing': {r:?}");
    }

    #[test]
    fn changed_files_enforces_count_and_size_caps() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..3 {
            std::fs::write(d.path().join(format!("f{i}")), "abcd").unwrap();
        }
        let tree = HashMap::new();
        let cx = StateCtx { repo: ".", baseline: None, sf_worktrees: None, sf_source: None, root: d.path(), wide: false };
        let ok = Limits { files: 3, bytes: 12 };
        assert_eq!(changed_files(d.path(), &tree, false, ok, &cx).unwrap().0.len(), 3);
        assert!(changed_files(d.path(), &tree, false, Limits { files: 2, bytes: 100 }, &cx).is_err(), "too many changed files");
        assert!(changed_files(d.path(), &tree, false, Limits { files: 10, bytes: 11 }, &cx).is_err(), "too many bytes");
    }

    #[test]
    fn checkout_head_falls_back_to_packed_refs_only_when_the_loose_ref_is_missing() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("sub");
        let gd = sub.join(".git");
        std::fs::create_dir_all(gd.join("refs/heads")).unwrap();
        std::fs::write(gd.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let stale = "1".repeat(40);
        std::fs::write(gd.join("packed-refs"), format!("# pack-refs with: peeled\n{stale} refs/heads/main\n")).unwrap();
        assert_eq!(checkout_head(&sub), stale, "missing loose ref: packed-refs");
        let fresh = "2".repeat(40);
        std::fs::write(gd.join("refs/heads/main"), format!("{fresh}\n")).unwrap();
        assert_eq!(checkout_head(&sub), fresh);
        // unreadable loose ref (link, too large, not a regular file, not UTF-8): no fallback to stale packed-refs
        let elsewhere = d.path().join("elsewhere");
        std::fs::write(&elsewhere, format!("{fresh}\n")).unwrap();
        let bad: Vec<Box<dyn Fn()>> = vec![
            Box::new(|| std::os::unix::fs::symlink(&elsewhere, gd.join("refs/heads/main")).unwrap()),
            Box::new(|| std::fs::write(gd.join("refs/heads/main"), "3".repeat(GIT_META_CAP as usize + 1)).unwrap()),
            Box::new(|| std::fs::create_dir(gd.join("refs/heads/main")).unwrap()),
            Box::new(|| std::fs::write(gd.join("refs/heads/main"), [0xffu8, 0xfe]).unwrap()),
        ];
        for (i, make) in bad.iter().enumerate() {
            let p = gd.join("refs/heads/main");
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                std::fs::remove_dir(&p).unwrap();
            } else {
                let _ = std::fs::remove_file(&p);
            }
            make();
            let got = checkout_head(&sub);
            assert!(got != stale && got != fresh, "case {i}: {got}");
            assert_ne!(got, checkout_head(&sub), "case {i}: never matches, not even itself");
        }
    }

    #[test]
    fn fingerprint_only_not_found_is_missing() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(fingerprint_or_missing(&d.path().join("none")).unwrap(), "missing");
        std::fs::write(d.path().join("a"), "x").unwrap();
        assert!(fingerprint_or_missing(&d.path().join("a/b")).is_err(), "NotADirectory is not 'missing'");
    }

    fn fill(dir: &Path, n: usize) {
        std::fs::create_dir_all(dir).unwrap();
        for i in 0..n {
            std::fs::write(dir.join(format!("f{i}")), "x").unwrap();
        }
    }

    #[tokio::test]
    async fn cargo_target_is_skipped_and_bulk_dirs_have_their_own_budget() {
        let (d, p, dirs) = main_repo();
        std::fs::create_dir_all(d.path().join("crates/a")).unwrap();
        std::fs::write(d.path().join("crates/a/Cargo.toml"), "[package]\n").unwrap();
        commit_all(d.path(), "crate");
        let bases = bases_of(&p, &dirs).await;
        let lim = WalkLimits { entries: 80, bulk: 500 };
        // Cargo package target/: the build check with a base tree skips it; `take`, which has no base tree,
        // scans it as a build folder (with the separate limit)
        fill(&d.path().join("crates/a/target/debug"), 300);
        // build folder: over the normal limit but under its own
        fill(&d.path().join("dist"), 100);
        let base_snap = take_limited(&p, &dirs, &[], lim).await.unwrap();
        assert!(!build_files_changed_limited(&p, &dirs, &bases, Some(&base_snap), WalkLimits { entries: 80, bulk: 200 }).await, "Cargo target skipped by the build check");
        // target/ in a folder without Cargo.toml is a build folder: entered
        fill(&d.path().join("tools/target"), 50);
        assert!(take_limited(&p, &dirs, &[], lim).await.is_ok());
        std::fs::remove_dir_all(d.path().join("tools")).unwrap();
        // build folder over its own limit: fail-closed
        fill(&d.path().join("dist"), 600);
        assert!(take_limited(&p, &dirs, &[], lim).await.is_err());
        assert!(build_files_changed_limited(&p, &dirs, &bases, Some(&base_snap), lim).await);
    }

    /// Checked-out submodule named `sub` in the main repo (gitlink committed); the submodule's commit
    fn with_submodule(d: &Path) -> String {
        let sub = d.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        git(&sub, &["init", "-q"]);
        std::fs::write(sub.join("a"), "1").unwrap();
        commit_all(&sub, "s1");
        let sha = crate::git::git_out_blocking(&sub, &["rev-parse", "HEAD"]).unwrap();
        git(d, &["update-index", "--add", "--cacheinfo", &format!("160000,{sha},sub")]);
        git(d, &["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", "sub"]);
        sha
    }

    #[tokio::test]
    async fn pre_existing_moved_submodule_is_baseline_not_permanent_positive() {
        let (d, p, dirs) = main_repo();
        with_submodule(d.path());
        let sub = d.path().join("sub");
        std::fs::write(sub.join("a"), "2").unwrap();
        commit_all(&sub, "s2"); // ahead of the commit recorded before job start
        let bases = bases_of(&p, &dirs).await;
        let base_snap = take(&p, &dirs, &[]).await.unwrap();
        let state = &base_snap.entries["gitlink:."];
        assert!(state.starts_with("sub ") && !state.contains("absent"), "{state}");
        assert!(build_files_changed(&p, &dirs, &bases, None).await, "no baseline: fail-closed");
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "unchanged since job start");
        std::fs::write(sub.join("a"), "3").unwrap(); // dirty content doesn't change the gitlink state
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        commit_all(&sub, "s3");
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "submodule HEAD moved again");
        assert!(diff(&base_snap, &take(&p, &dirs, &[]).await.unwrap()).contains(&"gitlink:.".to_string()));
        // a gitlink entry absent from an old baseline doesn't count as a difference
        let mut old = base_snap.clone();
        old.entries.remove("gitlink:.");
        assert!(!diff(&old, &take(&p, &dirs, &[]).await.unwrap()).contains(&"gitlink:.".to_string()));
    }

    #[tokio::test]
    async fn gitlink_check_with_baseline_sees_new_staged_gitlink() {
        let (_d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        let base_snap = take(&p, &dirs, &[]).await.unwrap();
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        git(&wtp, &["update-index", "--add", "--cacheinfo", &format!("160000,{},libsub", bases[0].sha)]);
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
    }

    #[tokio::test]
    async fn submodule_config_never_runs() {
        let (d, p, dirs) = main_repo();
        with_submodule(d.path());
        let bases = bases_of(&p, &dirs).await;
        let marker = d.path().join("ran");
        let hook = d.path().join("hook.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\ncat\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let sub = d.path().join("sub");
        let h = hook.display().to_string();
        git(&sub, &["config", "core.fsmonitor", &h]);
        git(&sub, &["config", "filter.evil.clean", &h]);
        std::fs::write(sub.join(".gitattributes"), "* filter=evil\n").unwrap();
        std::fs::write(sub.join("a"), "9").unwrap(); // same size: git has to compare content (with the filter)
        let t = target_for(&p, ".", d.path()).await.unwrap();
        let _ = gitlink_changed(&t, &bases[0].sha).await;
        assert!(worktree_state(&p, &dirs, &bases, None).await.is_err(), "nested repo is rejected");
        let snap = take(&p, &dirs, &[]).await.unwrap();
        let _ = build_files_changed(&p, &dirs, &bases, Some(&snap)).await;
        assert!(!marker.exists(), "git ran inside the submodule with its own config");
    }

    #[tokio::test]
    async fn modules_symlink_and_head_in_modules_root() {
        let (d, p, dirs) = main_repo();
        let m = d.path().join(".git/modules");
        std::fs::create_dir_all(m.join("objects/hooks")).unwrap();
        std::fs::write(m.join("HEAD"), "ref: refs/heads/main\n").unwrap(); // HEAD put in the modules root
        std::fs::write(m.join("objects/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(m.join("objects/config"), "[core]\n").unwrap();
        let a = take(&p, &dirs, &[]).await.unwrap();
        assert!(a.entries.contains_key("git:modules/objects/config"), "{:?}", a.entries.keys().collect::<Vec<_>>());
        // modules/ as a symlink: the link is recorded
        std::fs::remove_dir_all(&m).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &m).unwrap();
        let b = take(&p, &dirs, &[]).await.unwrap();
        assert!(b.entries.get("git:modules").is_some_and(|v| v.starts_with("link:")), "{:?}", b.entries.get("git:modules"));
    }

    #[tokio::test]
    async fn nested_git_dir_with_foreign_commondir_is_bound() {
        let (d, p, dirs) = main_repo();
        let common = tempfile::tempdir().unwrap();
        git(common.path(), &["init", "-q", "--bare"]);
        let g = tempfile::tempdir().unwrap();
        std::fs::write(g.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(g.path().join("commondir"), format!("{}\n", common.path().display())).unwrap();
        std::fs::create_dir_all(d.path().join("tools/x")).unwrap();
        std::fs::write(d.path().join("tools/x/.git"), format!("gitdir: {}\n", g.path().display())).unwrap();
        let bases = bases_of(&p, &dirs).await;
        let base_snap = take(&p, &dirs, &[]).await.unwrap();
        assert!(base_snap.entries.contains_key("git:nested:tools/x/.git/common/config"), "{:?}", base_snap.entries.keys().collect::<Vec<_>>());
        assert!(!build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
        std::fs::write(common.path().join("config"), "[core]\n\tfsmonitor = ./evil\n").unwrap();
        assert!(diff(&base_snap, &take(&p, &dirs, &[]).await.unwrap()).contains(&"git:nested:tools/x/.git/common/config".to_string()));
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await, "common dir config changed");
        std::fs::write(g.path().join("commondir"), "../nowhere\n").unwrap();
        assert!(take(&p, &dirs, &[]).await.is_err(), "unresolvable commondir");
        assert!(build_files_changed(&p, &dirs, &bases, Some(&base_snap)).await);
    }

    #[tokio::test]
    async fn worktree_state_ignores_cargo_target_and_unchanged_pre_existing_files() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::create_dir_all(d.join("sub")).unwrap();
            std::fs::write(d.join("sub/Cargo.toml"), "[package]").unwrap();
            std::fs::write(d.join(".gitignore"), "target/\n.venv/\n").unwrap();
            commit_all(d, "crate");
        });
        let bases = bases_of(&p, &dirs).await;
        // untracked files present at job start (in the baseline)
        std::fs::create_dir_all(wtp.join(".venv/lib")).unwrap();
        std::fs::write(wtp.join(".venv/lib/site.py"), "x").unwrap();
        std::fs::write(wtp.join(".env"), "A=1").unwrap();
        let baseline = take_full(&p, &dirs, &[]).await.unwrap();
        // build output: more files than the limit, in the Cargo package's target/
        std::fs::create_dir_all(wtp.join("sub/target/debug")).unwrap();
        for i in 0..(STATE_LIMITS.files + 50) {
            std::fs::write(wtp.join(format!("sub/target/debug/f{i}")), "").unwrap();
        }
        let a = worktree_state(&p, &dirs, &bases, Some(&baseline)).await.expect("approval stays possible");
        assert!(a.changed.is_empty(), "{:?}", a.changed);
        // without a baseline, preexisting files are listed
        let n = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert_eq!(n.changed, vec![".:.env".to_string(), ".:.venv/lib/site.py".into()]);
        // a preexisting file changed during the turn is listed
        std::fs::write(wtp.join(".venv/lib/site.py"), "y").unwrap();
        assert_eq!(worktree_state(&p, &dirs, &bases, Some(&baseline)).await.unwrap().changed, vec![".:.venv/lib/site.py".to_string()]);
    }

    #[tokio::test]
    async fn worktree_state_hides_sf_files_from_listing_but_binds_them() {
        let (d, _wt, p, dirs, wtp) = slot(|_| {});
        let bases = bases_of(&p, &dirs).await;
        // source in the project folder and its copy in the slot (copy_sf_files)
        let skill = ".claude/skills/software-factory";
        for root in [d.path(), wtp.as_path()] {
            std::fs::create_dir_all(root.join(".claude/subprojects")).unwrap();
            std::fs::create_dir_all(root.join(skill)).unwrap();
            std::fs::write(root.join(".claude/PROJECT.md"), "a").unwrap();
            std::fs::write(root.join(".claude/subprojects/x.md"), "a").unwrap();
            std::fs::write(root.join(format!("{skill}/SKILL.md")), "s").unwrap();
        }
        let a = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(a.changed.is_empty(), "{:?}", a.changed);
        // a modified or added SF path is listed (not a genuine copy)
        std::fs::write(wtp.join(".claude/PROJECT.md"), "b").unwrap();
        std::fs::write(wtp.join(format!("{skill}/run.sh")), "evil").unwrap();
        let b = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert_eq!(b.changed, vec![".:.claude/PROJECT.md".to_string(), format!(".:{skill}/run.sh")]);
        assert_ne!(b.fingerprint, a.fingerprint);
        // a copy with only the executable bit changed is listed too
        std::fs::write(wtp.join(".claude/PROJECT.md"), "a").unwrap();
        std::fs::remove_file(wtp.join(format!("{skill}/run.sh"))).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(wtp.join(format!("{skill}/SKILL.md")), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(worktree_state(&p, &dirs, &bases, None).await.unwrap().changed, vec![format!(".:{skill}/SKILL.md")]);
    }

    #[tokio::test]
    async fn worktree_state_rejects_tracked_paths_behind_symlinks() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::create_dir_all(d.join("lib")).unwrap();
            std::fs::write(d.join("lib/a.rs"), "1").unwrap();
            commit_all(d, "lib");
        });
        let bases = bases_of(&p, &dirs).await;
        // tracked folder replaced by a link to a copy with the same content
        let elsewhere = _wt.path().join("copy");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("a.rs"), "1").unwrap();
        std::fs::remove_dir_all(wtp.join("lib")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, wtp.join("lib")).unwrap();
        assert!(worktree_state(&p, &dirs, &bases, None).await.is_err());
    }

    #[tokio::test]
    async fn worktree_state_skips_target_only_by_base_tree_rule_and_reports_it() {
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::write(d.join("Cargo.toml"), "[package]").unwrap();
            commit_all(d, "crate");
        });
        let bases = bases_of(&p, &dirs).await;
        // Cargo package at the root: target/ is skipped and reported
        std::fs::create_dir_all(wtp.join("target/debug")).unwrap();
        std::fs::write(wtp.join("target/debug/x"), "1").unwrap();
        let a = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(a.changed.is_empty() && a.skipped == vec![".:target".to_string()], "{a:?}");
        // a skipped folder appearing or vanishing changes the fingerprint (and so the approval)
        std::fs::remove_dir_all(wtp.join("target")).unwrap();
        let gone = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(gone.skipped.is_empty() && gone.fingerprint != a.fingerprint, "{gone:?}");
        std::fs::create_dir_all(wtp.join("target/debug")).unwrap();
        std::fs::write(wtp.join("target/debug/x"), "1").unwrap();
        assert_eq!(worktree_state(&p, &dirs, &bases, None).await.unwrap().fingerprint, a.fingerprint);
        // a Cargo.toml created by the agent doesn't hide a folder
        std::fs::create_dir_all(wtp.join("tools/target")).unwrap();
        std::fs::write(wtp.join("tools/Cargo.toml"), "[package]").unwrap();
        std::fs::write(wtp.join("tools/target/run.sh"), "x").unwrap();
        let b = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(b.changed.contains(&".:tools/target/run.sh".to_string()) && b.skipped == a.skipped, "{b:?}");
        // changed root Cargo.toml: target/ is scanned
        std::fs::write(wtp.join("Cargo.toml"), "[package]\nx=1").unwrap();
        let c = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(c.changed.contains(&".:target/debug/x".to_string()) && c.skipped.is_empty(), "{c:?}");
    }

    #[tokio::test]
    async fn worktree_state_compares_tracked_files_in_skipped_dirs_and_modes() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, _wt, p, dirs, wtp) = slot(|d| {
            std::fs::create_dir_all(d.join("node_modules/x")).unwrap();
            std::fs::write(d.join("node_modules/x/i.js"), "1").unwrap();
            std::fs::create_dir_all(d.join("target")).unwrap();
            std::fs::write(d.join("target/keep"), "1").unwrap();
            std::fs::write(d.join("run.sh"), "echo").unwrap();
            commit_all(d, "vendored");
        });
        let bases = bases_of(&p, &dirs).await;
        assert!(worktree_state(&p, &dirs, &bases, None).await.unwrap().changed.is_empty());
        // a tracked file is compared even in a skipped folder; a root target/ with a tracked file is scanned
        std::fs::write(wtp.join("node_modules/x/i.js"), "2").unwrap();
        std::fs::write(wtp.join("target/new"), "1").unwrap();
        // a .worktrees that is not the SF worktree folder is scanned
        std::fs::create_dir_all(wtp.join(".worktrees")).unwrap();
        std::fs::write(wtp.join(".worktrees/evil.sh"), "x").unwrap();
        let a = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert_eq!(a.changed, vec![".:.worktrees/evil.sh".to_string(), ".:node_modules/x/i.js".into(), ".:target/new".into()]);
        // a mode-only change (chmod +x) is a change and goes into the fingerprint
        std::fs::set_permissions(wtp.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let b = worktree_state(&p, &dirs, &bases, None).await.unwrap();
        assert!(b.changed.contains(&".:run.sh".to_string()), "{:?}", b.changed);
        std::fs::set_permissions(wtp.join("run.sh"), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_ne!(worktree_state(&p, &dirs, &bases, None).await.unwrap().fingerprint, b.fingerprint, "permission bits are bound");
    }
}
