//! Agent permission requests. The dev agent runs with `--permission-prompt-tool mcp__sf__permission`:
//! for a command that is not in the allow list, Claude Code calls the `permission` tool of `sf mcp`,
//! which hits `/api/agent/permission`. The request is written to the job, the user answers
//! "once / always / deny" from the chat; "always" adds the command prefix to the project's
//! `agentCommands` list and it is not asked again.

use std::time::Duration;

use axum::extract::{Path as UrlPath, State};
use axum::routing::post;
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent_api::AgentCtx;
use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::guardrails::paths::is_control_file;
use crate::jobs::model::{EventTone, Job, PermissionRequest};
use crate::model::Project;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Once,
    Always,
    Deny,
}

/// A permission request waits at most this long (must stay below the 60 min `MCP_TOOL_TIMEOUT`)
const MAX_WAIT_MINUTES: u32 = 55;

/// How long a permission request waits: the question wait time, capped at `MAX_WAIT_MINUTES`; 0
/// ("no limit") cannot be infinite because of the MCP timeout, it waits up to the cap
fn perm_wait(minutes: u32) -> Duration {
    let m = if minutes == 0 { MAX_WAIT_MINUTES } else { minutes.min(MAX_WAIT_MINUTES) };
    Duration::from_secs(u64::from(m) * 60)
}

/// How long SF's own approval (`ask_user`, not over MCP) waits: 0 waits forever (`None`), other values
/// use the same cap as a permission request
fn ask_wait(minutes: u32) -> Option<Duration> {
    (minutes != 0).then(|| perm_wait(minutes))
}
const MAX_SHOWN_CHARS: usize = 2000;
/// A command is always shown in full; a longer one is denied without asking
const MAX_COMMAND_CHARS: usize = 10_000;

/// Prefix auto-approval is only for a plain program call: nothing outside the allowed characters
/// (no quotes, `$`, `&`, `;`, `|`, parentheses, backslash, newline …).
/// A whitelist, not a blacklist: no escape through shell syntax.
fn is_simple(cmd: &str) -> bool {
    !cmd.is_empty() && cmd.chars().all(|c| c.is_ascii_alphanumeric() || " _./:@=+,%-".contains(c))
}

/// Programs whose argument is arbitrary code, that can run other commands, or that are destructive: no
/// permanent permission with one click (once only), cannot be newly added to the allowed prefix list,
/// not auto-approved in a tainted round. The program file name is compared in lowercase, with the
/// arch/version suffix (`python3-intel64`) and trailing version digits removed (`python3.12` →
/// `python`). A blacklist cannot be complete; the real limit is that the permission tool only approves
/// a plain program call and, for package managers, a narrow list of subcommands.
pub(crate) const NEVER_ALWAYS: &[&str] = &[
    // shells and interpreters
    "bash", "sh", "zsh", "fish", "dash", "ksh", "tcsh", "csh", "python", "pypy", "node", "nodejs", "deno", "ruby", "perl", "php", "lua",
    "tclsh", "java", "jshell", "osascript", "powershell", "pwsh", "cmd", "expect",
    // things that run other commands (including Homebrew GNU versions with the `g` prefix)
    "env", "genv", "eval", "exec", "sudo", "su", "doas", "chroot", "xargs", "gxargs", "parallel", "nohup", "timeout", "gtimeout", "command",
    "builtin", "nice", "gnice", "ionice", "time", "gtime", "stdbuf", "gstdbuf", "watch", "script", "find", "gfind", "awk", "gawk", "mawk",
    "nawk", "sed", "gsed", "npx", "pnpx", "bunx", "uvx", "busybox", "open", "docker", "docker-compose", "podman", "podman-compose", "kubectl", "git", "sf", "tmux", "screen", "at",
    "crontab", "launchctl",
    // macOS wrappers
    "arch", "caffeinate", "xcrun", "sandbox-exec",
    // things that can load code/commands from a file
    "tar", "vi", "vim", "nvim", "sqlite", "psql", "gdb", "lldb",
    // network and deletion
    "rm", "curl", "wget", "ssh", "scp", "rsync", "nc", "ncat", "socat",
];

/// Known global options that take a value, per program: their values are skipped when looking for the
/// subcommand (`npm --prefix web exec x`). npm flags that take no value, like `-d`/`-f`, are not here.
fn value_options(program: &str) -> &'static [&'static str] {
    match program {
        // `-C` (prefix) and `-c` (call) can't be told apart once lowercased: both count as unknown (asked)
        "npm" => &["--prefix", "-w", "--workspace", "--loglevel"],
        "yarn" | "bun" => &["--cwd"],
        "pnpm" => &["-c", "--dir", "--filter", "-f"],
        "composer" => &["-d", "--working-dir"],
        "uv" => &["--directory", "--project"],
        _ => &[],
    }
}

/// The command's subcommand: first positional word, skipping values of the program's known value options
fn subcommand<'a>(program: &str, rest: &'a [String]) -> Option<&'a str> {
    let values = value_options(program);
    let mut it = rest.iter();
    while let Some(w) = it.next() {
        if values.contains(&w.as_str()) {
            it.next();
        } else if !w.starts_with('-') {
            return Some(w);
        }
    }
    None
}

/// Known options that may come before the npm subcommand (valued ones with `=` or as a separate word)
const NPM_PRE_FLAGS: &[&str] = &[
    "-s", "--silent", "-q", "--quiet", "-d", "-dd", "-ddd", "--verbose", "--ws", "--workspaces", "--if-present", "--include-workspace-root", "--no-fund", "--no-audit",
];

/// npm aliases (including typos) → the real subcommand
fn npm_alias(w: &str) -> &str {
    match w {
        "i" | "in" | "ins" | "inst" | "insta" | "instal" | "isnt" | "isnta" | "isntal" | "isntall" | "add" => "install",
        "it" => "install-test",
        "cit" | "sit" | "clean-install-test" => "install-ci-test",
        "clean-install" | "install-clean" | "isntall-clean" => "ci",
        "t" | "tst" => "test",
        "run" | "rum" | "urn" => "run-script",
        "list" | "la" | "ll" => "ls",
        "un" | "unlink" | "remove" | "rm" | "r" => "uninstall",
        "rb" => "rebuild",
        "up" | "upgrade" | "udpate" => "update",
        "ddp" => "dedupe",
        "why" => "explain",
        "info" | "show" | "v" => "view",
        "x" => "exec",
        "create" | "innit" => "init",
        w => w,
    }
}

/// npm subcommands that can get auto/permanent permission (exact match after resolving the alias;
/// an abbreviation or unknown subcommand is asked). `config`/`set`/`pkg` (script shell, scripts),
/// `exec`, `init`, `explore`, `edit`, `link`, `publish`, `version` are left out on purpose.
const NPM_SAFE: &[&str] = &[
    "install", "ci", "test", "run-script", "ls", "uninstall", "rebuild", "update", "audit", "outdated", "prune", "dedupe", "start", "stop", "restart", "view",
    "explain", "fund", "root", "prefix", "help", "install-test", "install-ci-test",
];

/// Is the npm command (lowercase words) not in a safe form: only known options before the subcommand,
/// subcommand in `NPM_SAFE`. No subcommand (`npm`, an `npm --prefix x` entry) is safe.
fn npm_unsafe(rest: &[String]) -> bool {
    let values = value_options("npm");
    let mut it = rest.iter();
    while let Some(w) = it.next() {
        if values.contains(&w.as_str()) {
            if it.next().is_none() {
                return false;
            }
        } else if let Some((name, _)) = w.split_once('=').filter(|_| w.starts_with("--")) {
            if !values.contains(&name) && !name.starts_with("--loglevel") {
                return true;
            }
        } else if w.starts_with('-') {
            if !NPM_PRE_FLAGS.contains(&w.as_str()) {
                return true;
            }
        } else {
            return !NPM_SAFE.contains(&npm_alias(w));
        }
    }
    false
}

/// Is it a package runner or an install outside the project (lowercase words): for npm, outside the
/// safe subcommand list (`npm_unsafe`) or a global install (`-g`), `bun x/create/exec`, `uv run`, `uv
/// tool run`, `pipx run`, `yarn create/dlx/exec/node/global`, `pnpm create/dlx/exec/node`, `composer
/// exec/create-project/global` (composer subcommand abbreviations too: `composer cr`). Known names are
/// also searched for at any position (option values can't be known).
fn runner_form(program: &str, rest: &[String]) -> bool {
    let positional: Vec<&str> = rest.iter().map(String::as_str).filter(|w| !w.starts_with('-')).collect();
    let global = rest.iter().any(|w| matches!(w.as_str(), "-g" | "--global" | "--location=global"));
    let any = |set: &[&str]| positional.iter().any(|w| set.contains(w));
    let sub = subcommand(program, rest);
    match program {
        // The npm subcommand is found the way npm parses it (known leading options only); unknown form is asked
        "npm" => global || npm_unsafe(rest),
        "bun" => global || matches!(sub, Some("x" | "create" | "c" | "exec")),
        "uv" | "pipx" => any(&["run"]),
        "yarn" => global || any(&["create", "dlx", "exec", "node", "global"]),
        "pnpm" => global || any(&["create", "dlx", "exec", "node"]),
        "composer" => {
            const COMPOSER: &[&str] = &["exec", "create-project", "global"];
            any(COMPOSER) || sub.is_some_and(|s| COMPOSER.iter().any(|n| n.starts_with(s)))
        }
        _ => false,
    }
}

/// Program name of a word: file name, lowercase; a `-suffix` containing digits (`python3-intel64`) and
/// trailing version digits/dots removed. Names with a digit-free suffix like `php-cs-fixer` stay as is.
pub(crate) fn program_name(word: &str) -> String {
    let base = word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
    let base = match base.split_once('-') {
        Some((head, tail)) if !head.is_empty() && tail.chars().any(|c| c.is_ascii_digit()) => head.to_string(),
        _ => base,
    };
    let trimmed = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if trimmed.is_empty() { base } else { trimmed.to_string() }
}

/// Can the command or prefix never get auto/permanent permission: not a plain program call, first word
/// is an assignment (`FOO=1 bash`), program in the banned list, or a package runner
pub(crate) fn never_allowed(cmd: &str) -> bool {
    let cmd = cmd.trim();
    if !is_simple(cmd) {
        return true;
    }
    let mut words = cmd.split_whitespace();
    let Some(first) = words.next() else { return true };
    if first.contains('=') {
        return true;
    }
    let program = program_name(first);
    if NEVER_ALWAYS.contains(&program.as_str()) {
        return true;
    }
    let rest: Vec<String> = words.map(str::to_ascii_lowercase).collect();
    runner_form(&program, &rest)
}

/// Is the prefix's program `sf` (job agents never run the `sf` CLI automatically)
pub(crate) fn is_sf(cmd: &str) -> bool {
    cmd.split_whitespace().next().is_some_and(|w| program_name(w) == "sf")
}

/// Is any word of the command the `sf` program (`timeout 60 sf …`, `find … -exec sf …`)
fn mentions_sf(cmd: &str) -> bool {
    cmd.split_whitespace().any(|w| program_name(w) == "sf")
}

/// Does the program word have a `..` component: lexical normalization (`linkdir/../x`) and the OS
/// resolution (the symlink `linkdir` may point outside) diverge; such a program is never approved
fn has_parent_component(word: &str) -> bool {
    word.split('/').any(|c| c == "..")
}

/// Prefix for "Always allow": the first word of a simple command (e.g. `vendor/bin/sail`).
pub fn prefix_of(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if never_allowed(cmd) || mentions_sf(cmd) {
        return None;
    }
    let first = cmd.split_whitespace().next()?;
    if has_parent_component(first) {
        return None;
    }
    // For a package manager "always" saves "program subcommand", not the bare program (with the script
    // name for `npm run`: `npm run build`); no permanent permission for a form not in the allow list
    // (path option `npm --prefix <d>` … removed: the prefix does not depend on the folder)
    if is_package_manager(first) {
        let all: Vec<&str> = cmd.split_whitespace().collect();
        let (_, words) = split_path_form(&all);
        let lower: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
        let shape = package_shape(&lower)?;
        return Some(words[..shape.prefix].join(" "));
    }
    Some(first.to_string())
}

/// Package managers: even under an allowed prefix, only forms in the allow list are auto-approved
const PACKAGE_MANAGERS: &[&str] = &["npm", "yarn", "pnpm", "bun", "pip", "pipx", "uv", "composer", "cargo", "go", "gem", "bundle", "dotnet", "mvn", "gradle"];

/// Maven/Gradle goals that can be auto-approved (never a plugin goal like `exec:java`)
const BUILD_GOALS: &[&str] = &["clean", "compile", "test", "package", "verify", "build", "check", "assemble"];

/// Auto-approvable form of a package manager command
#[derive(Debug, PartialEq, Eq)]
struct PackageShape {
    /// Word count of the "always" prefix (`npm test` → 2, `npm run build` → 3)
    prefix: usize,
    /// Installs dependencies (lifecycle scripts may run): always asked in a tainted round
    install: bool,
    /// `run <name>` (name is the third word): the name must be defined in package.json
    named_script: bool,
}

/// Program name of a package manager; the `gradlew`/`mvnw` wrappers count as gradle/mvn
fn pm_name(word: &str) -> String {
    match program_name(word).as_str() {
        "gradlew" => "gradle".into(),
        "mvnw" => "mvn".into(),
        p => p.to_string(),
    }
}

/// Auto-approvable form of a package manager command (lowercase words); otherwise `None`
/// (asked). Rules: no word may be an option (`-…`); the subcommand is the second word; install
/// commands (`npm ci/install/i` …) take no positional argument; `run <name>` only for npm/yarn/pnpm
/// (the `yarn <name>` shorthand is asked); for Maven/Gradle every word is an allowed goal; after a
/// cargo/go subcommand only positional package patterns. `pip`/`pipx`, `gem`, `bundle` are always asked.
fn package_shape(words: &[String]) -> Option<PackageShape> {
    let pm = pm_name(words.first()?);
    let sub = words.get(1)?.as_str();
    if words[1..].iter().any(|w| w.starts_with('-')) {
        return None;
    }
    // dotnet/MSBuild positional switches (`/p:X=1`, `/t:x`, `@x.rsp`)
    if pm == "dotnet" && words[2..].iter().any(|w| w.starts_with(['/', '@']) || w.contains([':', '='])) {
        return None;
    }
    let n = words.len();
    let plain = |prefix| Some(PackageShape { prefix, install: false, named_script: false });
    let install = |prefix| (n == prefix).then_some(PackageShape { prefix, install: true, named_script: false });
    match (pm.as_str(), sub) {
        ("npm", "ci" | "install" | "i") | ("pnpm", "install" | "i") | ("yarn" | "bun" | "composer", "install") | ("uv", "sync" | "lock")
        | ("dotnet", "restore") => install(2),
        ("go", "mod") if words.get(2).map(String::as_str) == Some("download") => install(3),
        ("go", "mod") if words.get(2).map(String::as_str) == Some("tidy") && n == 3 => plain(3),
        ("npm" | "yarn" | "pnpm", "run") => {
            words.get(2).filter(|a| !a.contains('/'))?;
            Some(PackageShape { prefix: 3, install: false, named_script: true })
        }
        ("npm", "test" | "t" | "ls") | ("yarn" | "pnpm" | "bun", "test") => plain(2),
        ("composer", "test" | "dump-autoload") if n == 2 => plain(2),
        ("cargo", "build" | "check" | "test" | "clippy" | "fmt" | "doc" | "tree") | ("go", "build" | "test" | "vet" | "fmt") | ("dotnet", "build" | "test") => plain(2),
        ("mvn" | "gradle", _) if words[1..].iter().all(|w| BUILD_GOALS.contains(&w.as_str())) => plain(2),
        _ => None,
    }
}

fn is_package_manager(word: &str) -> bool {
    PACKAGE_MANAGERS.contains(&pm_name(word).as_str())
}

/// Can the allowed command entry (`agentCommands` or the node's `allowed_commands`) never auto-approve
/// any command because of the package manager rules (e.g. `uv run pytest`, `yarn build`,
/// `npm publish`, `pip`): the UI shows this as a warning
pub(crate) fn never_auto_entry(entry: &str) -> bool {
    let words: Vec<String> = entry.split_whitespace().map(str::to_ascii_lowercase).collect();
    let Some(first) = words.first() else { return false };
    if !is_package_manager(first) {
        return false;
    }
    let pm = pm_name(first);
    match words.len() {
        1 => matches!(pm.as_str(), "pip" | "pipx" | "gem" | "bundle"),
        // Intermediate forms of saved prefixes: `npm run`, `go mod`
        2 if matches!((pm.as_str(), words[1].as_str()), ("npm" | "yarn" | "pnpm", "run") | ("go", "mod")) => false,
        _ => package_shape(&words).is_none(),
    }
}

/// A verified repo worktree set up by SF (for read-only git)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitTarget {
    /// Repo folder (the slot folder or a `rel_path` under it)
    pub dir: std::path::PathBuf,
    /// Verified git folder (`<main repo>/.git/worktrees/<name>`, canonical); the command is pinned to it
    pub git_dir: std::path::PathBuf,
    /// `-c` arguments that disable the repo's own filter/merge drivers
    pub drivers: Vec<String>,
}

/// Fixed folders skipped in the untracked file scan: `node_modules` at any depth, the others only at
/// the repo root (no other ignore rule applies: a `.gitignore` written by the agent must not hide a
/// control file). Control files tracked in the base are compared inside these folders too.
/// The root `target/` is not here: only `cargo_target` (based on the base tree) skips it, otherwise it
/// is scanned as a build folder.
const PM_SKIP_DIRS: &[&str] = &["node_modules", "vendor", ".git", ".worktrees"];
/// What to do with a folder during the file system walk
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Walk {
    /// Not entered
    Skip,
    /// Entered; its entries count against the normal limit
    Enter,
    /// Entered; it and everything under it is a build/dependency folder, entries count against a separate (large) limit
    Bulk,
}

/// Walk limits (fail-closed when exceeded): normal entries and entries in build/dependency folders
#[derive(Debug, Clone, Copy)]
pub(crate) struct WalkLimits {
    pub entries: usize,
    pub bulk: usize,
}
/// Walk limits in production
pub(crate) const WALK_LIMITS: WalkLimits = WalkLimits { entries: 200_000, bulk: 2_000_000 };

/// Build/dependency folders (at any depth): scanned, but their entries count against `WalkLimits::bulk`
pub(crate) const BULK_DIRS: &[&str] = &["target", ".worktrees", "vendor", "dist", "build", ".venv", "venv"];

/// Python virtualenv folders: untracked interpreter links and `lib64` inside them are not changes (`venv_link_ok`)
const VENV_DIRS: &[&str] = &[".venv", "venv"];

/// Is it an untracked virtualenv link that does not count as a change: `<venv>/bin/python*` (must end
/// up resolving to a regular file OUTSIDE the worktree) or `<venv>/lib64` (must resolve to the sibling
/// `lib` folder). Any other link is a change.
fn venv_link_ok(dir: &std::path::Path, rel: &std::path::Path) -> bool {
    let comps: Vec<&str> = rel.iter().filter_map(|c| c.to_str()).collect();
    let n = comps.len();
    let venv_at = |i: usize| comps.get(i).is_some_and(|c| VENV_DIRS.contains(&c.to_ascii_lowercase().as_str()));
    let link = dir.join(rel);
    let Ok(target) = std::fs::canonicalize(&link) else { return false };
    if n >= 3 && venv_at(n - 3) && comps[n - 2] == "bin" && comps[n - 1].starts_with("python") {
        let Ok(root) = std::fs::canonicalize(dir) else { return false };
        return !target.starts_with(&root) && std::fs::metadata(&target).is_ok_and(|m| m.is_file());
    }
    if n >= 2 && venv_at(n - 2) && comps[n - 1] == "lib64" {
        let lib = link.with_file_name("lib");
        return std::fs::symlink_metadata(&lib).is_ok_and(|m| m.is_dir()) && std::fs::canonicalize(&lib).is_ok_and(|l| l == target);
    }
    false
}

/// Is it skippable Cargo build output: `target/` inside `parent` (under the repo root `root`), only if
/// `<parent>/Cargo.toml` is tracked in the BASE tree and unchanged in the working tree, and the base
/// tree has no tracked file under that `target/`. The decision comes from the base tree: the agent
/// cannot hide a folder by creating a `Cargo.toml`. A walk without a base tree does not use this (no
/// skipping).
pub(crate) fn cargo_target(root: &std::path::Path, tree: &std::collections::HashMap<String, BaseBlob>, wide: bool, parent: &std::path::Path, name: &str) -> bool {
    if name != "target" {
        return false;
    }
    let Some(rel) = parent.strip_prefix(root).ok().and_then(|r| r.to_str()) else { return false };
    let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
    let manifest = format!("{prefix}Cargo.toml");
    let tracked_unchanged = tree.get(&manifest).is_some_and(|b| !symlink_on_path(root, &manifest) && same_blob(&root.join(&manifest), b, wide));
    let under = format!("{prefix}target/");
    tracked_unchanged && !tree.keys().any(|k| k.starts_with(&under))
}

/// Is the folder skipped in the scan: `node_modules` at any depth, the others only at the repo root
fn skipped_dir(name: &str, at_root: bool) -> bool {
    let n = name.to_ascii_lowercase();
    n == "node_modules" || (at_root && PM_SKIP_DIRS.contains(&n.as_str()))
}

/// Folder rule of the control file scan: `skipped_dir` is skipped; build/dependency folders are scanned
/// with a separate limit (skipping Cargo `target/` happens in `control_files_unchanged`, with the base tree)
fn pm_walk(_parent: &std::path::Path, name: &str, at_root: bool) -> Walk {
    if skipped_dir(name, at_root) {
        Walk::Skip
    } else if BULK_DIRS.contains(&name.to_ascii_lowercase().as_str()) {
        Walk::Bulk
    } else {
        Walk::Enter
    }
}

/// Is any component of the `rel` path (itself included) inside `dir` a symlink
pub(crate) fn symlink_on_path(dir: &std::path::Path, rel: &str) -> bool {
    let mut p = dir.to_path_buf();
    rel.split('/').filter(|c| !c.is_empty() && *c != ".").any(|c| {
        p.push(c);
        std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink())
    })
}

/// State of the verified folder where package manager / `make` / relative-path program commands will run
#[derive(Debug, Clone, Default)]
pub struct PmState {
    /// Folder the command is pinned to (the verified repo at the slot root)
    pub dir: std::path::PathBuf,
    /// All control files are byte-for-byte the same as in the job's base commit, none deleted or added
    pub unchanged: bool,
    /// A program called by relative path (`./gradlew`, `vendor/bin/x`) is tracked in the base and byte-for-byte the same
    pub program_ok: bool,
    /// The program is tracked in the base (or via a tracked link, or it can't be known: fail-closed). In a
    /// normal round an untracked (installed) program passes as before the guardrails; a tracked one must match.
    pub program_tracked: bool,
    /// The base commit's tree (for the manifest check); without it a command that needs a manifest is asked
    pub tree: Option<std::sync::Arc<std::collections::HashMap<String, BaseBlob>>>,
    /// Is the base in SHA-256 object format
    pub wide: bool,
}

/// Auto-approval context
pub struct AutoCtx<'a> {
    pub project: &'a Project,
    /// Allowed commands of the current Prompt node
    pub extra: &'a [String],
    /// Tainted round: old entries with banned programs, and installs, are asked
    pub tainted: bool,
    /// Folder of the agent session (slot folder); git without `-C` goes to its repo
    pub slot_dir: Option<&'a std::path::Path>,
    /// Verified repo worktrees in the slot (`verified_repos`)
    pub repos: &'a [GitTarget],
    /// State of the verified folder for package manager / `make` commands (`pm_state`)
    pub pm: Option<&'a PmState>,
}

/// Is the command subject to the control file rule (package manager or `make`)
fn needs_pm_check(word: &str) -> bool {
    is_package_manager(word) || program_name(word) == "make"
}

/// Is the program called by relative path (`./gradlew`, `vendor/bin/sail`): the file must match the base
fn relative_program(word: &str) -> bool {
    word.contains('/') && !word.starts_with('/') && !word.starts_with('~')
}

/// Is the absolute path inside a slot worktree folder (lexically or canonically)
fn in_slot_worktrees(project: &Project, path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let root = project.slots.root(project);
    let lexical = normalize(&root, path).is_some_and(|p| p.starts_with(&root));
    let canonical = std::fs::canonicalize(path).ok().zip(std::fs::canonicalize(&root).ok()).is_some_and(|(p, r)| p.starts_with(r));
    lexical || canonical
}

/// Is the program compared with the file in the base: relative path, or absolute path into a slot worktree
fn pinned_program(project: &Project, word: &str) -> bool {
    relative_program(word) || in_slot_worktrees(project, word)
}

/// Is the Bash command approved without asking; if approved, returns the command to run. Project
/// commands (`agentCommands`) and the Prompt node's `allowed_commands` are never given to Claude Code
/// as `Bash(<prefix>:*)`; every command comes here. In every round: it must be a plain program call, no
/// word may be `sf`, no `..` in the program word, git only in the read-only safe form (an old `git`
/// entry does not match), a banned program only matches an old entry with a banned program, options
/// that change where code is loaded from (`args_ok`) are rejected.
/// In a normal round (`!tainted`: not tainted, or restriction off) entries match by prefix as before
/// the guardrails (also the form with the path option removed: `npm --prefix web test` ↔ `npm test`);
/// the command runs as is (no control file comparison, no subcommand list). Only a relative program
/// tracked in the base must match the base, and it is pinned to the repo folder so that the checked
/// file is the one that runs.
/// In a tainted round old entries with banned programs are skipped; package manager and `make` commands
/// are approved if control files equal the base commit, the form is an allowed subcommand, it is not an
/// install, and the target folder's manifest exists in the base tree (byte-for-byte the same); a
/// program file called by relative path must match the base. These are pinned to the verified folder
/// (or the subfolder given by the path option) with `cd` in a subshell.
pub fn approve(ctx: &AutoCtx, cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if !is_simple(cmd) || mentions_sf(cmd) {
        return None;
    }
    // `git` is in the banned list; the one exception is read-only status/diff/log inside a verified worktree
    if let Some(run) = read_only_git(ctx, cmd) {
        return Some(run);
    }
    if let Some(run) = read_only_files(ctx, cmd) {
        return Some(run);
    }
    let orig: Vec<&str> = cmd.split_whitespace().collect();
    if has_parent_component(orig[0]) || program_name(orig[0]) == "git" {
        return None;
    }
    let entry_ok = |c: &str| {
        ctx.project.slots.agent_command_list().into_iter().chain(ctx.extra.iter().map(String::as_str)).map(str::trim).filter(|p| !p.is_empty()).any(|p| {
            let matches = c == p || c.strip_prefix(p).is_some_and(|r| r.starts_with(char::is_whitespace));
            // An old entry that can no longer be permitted (`never_allowed`) matches in no round
            matches && !is_sf(p) && !never_allowed(p) && !never_allowed(c)
        })
    };
    let pm_cmd = needs_pm_check(&orig[0].to_ascii_lowercase());
    let relative = pinned_program(ctx.project, orig[0]);
    // The path option (`npm --prefix <d>`, `cargo … --manifest-path <d>/Cargo.toml`, `make -C <d>`) is
    // removed; entry matching and the form check use the command without it
    let (sub, stripped) = if pm_cmd { split_path_form(&orig) } else { (None, orig.clone()) };
    let shown = stripped.join(" ");
    if !ctx.tainted {
        // Normal round: all arguments, path option included, are checked; the command runs as is
        if !args_ok(ctx.slot_dir, &orig) || !(entry_ok(cmd) || (sub.is_some() && entry_ok(&shown))) {
            return None;
        }
        return match ctx.pm {
            Some(pm) if relative && pm.program_tracked => pm.program_ok.then(|| format!("(cd {} && {cmd})", shell_quote(&pm.dir.to_string_lossy()))),
            _ => Some(cmd.to_string()),
        };
    }
    if !entry_ok(&shown) || !args_ok(ctx.slot_dir, &stripped) || !words_in_slot(ctx.slot_dir, sub.as_deref(), &stripped) {
        return None;
    }
    if !pm_cmd && !relative {
        // The arguments were checked against the slot folder, so the command runs there
        return Some(format!("(cd {} && {cmd})", shell_quote(&ctx.slot_dir?.to_string_lossy())));
    }
    let pm = ctx.pm?;
    if (pm_cmd && !pm.unchanged) || (relative && !pm.program_ok) {
        return None;
    }
    let dir = match &sub {
        Some(d) => sub_dir(&pm.dir, d)?,
        None => pm.dir.clone(),
    };
    let words: Vec<String> = stripped.iter().map(|w| w.to_ascii_lowercase()).collect();
    // make: only plain target names (no `-f evil.mk`, `SHELL=./evil.sh`, `x/y`)
    if program_name(&words[0]) == "make" && stripped[1..].iter().any(|w| w.starts_with('-') || w.contains('=') || w.contains('/')) {
        return None;
    }
    // The target folder's manifest must be in the base tree (otherwise the tool searches parent folders or
    // reads a file the agent created): asked
    if pm_cmd && !relative && !base_manifest(pm, &dir, &pm_name(&words[0])) {
        return None;
    }
    if is_package_manager(&words[0]) {
        let shape = package_shape(&words)?;
        if shape.install || (shape.named_script && !package_scripts(&dir).iter().any(|s| s == stripped[2])) {
            return None;
        }
    }
    Some(format!("(cd {} && {shown})", shell_quote(&dir.to_string_lossy())))
}

/// Options of a tool allowed in auto-approval (exact spelling; no abbreviations, no other dash count)
struct ToolOptions {
    /// Flags without a value (the full `=` form can be written here too: `-DskipTests=true`)
    flags: &'static [&'static str],
    /// Options that take a value: `--name=value`, or the next word if it does not start with a dash
    values: &'static [&'static str],
    /// Options that select a folder/file: the value must stay inside the slot (`slot_local`)
    paths: &'static [&'static str],
    /// Options with an optional numeric value (`make -j`, `make -j4`, `make -j 4`)
    numeric: &'static [&'static str],
}

/// Allowed options for programs not in the table: only unambiguous long output/interaction flags
/// (`-v` is a volume mount in container tools: no short flags)
const GENERIC_OPTIONS: ToolOptions = ToolOptions {
    flags: &["--verbose", "--quiet", "--silent", "--no-interaction", "--version", "--help", "--color", "--no-color", "--ansi", "--no-ansi"],
    values: &[],
    paths: &[],
    numeric: &[],
};

/// Allowed options of the program (`pm_name`). Any option not here is asked (not rejected).
fn tool_options(program: &str) -> ToolOptions {
    let t = |flags, values, paths| ToolOptions { flags, values, paths, numeric: &[] };
    match program {
        "npm" => t(
            &[
                "-s", "--silent", "-q", "--quiet", "--verbose", "--ws", "--workspaces", "--if-present", "--include-workspace-root", "--no-fund", "--no-audit", "--no-save",
                "-D", "--save-dev", "-E", "--save-exact", "--legacy-peer-deps", "--prefer-offline",
            ],
            &["-w", "--workspace", "--loglevel", "--omit"],
            &["--prefix"],
        ),
        "yarn" => t(&["-s", "--silent", "--verbose", "--frozen-lockfile", "--immutable"], &[], &["--cwd"]),
        "pnpm" => t(&["-s", "--silent", "-r", "--recursive", "--frozen-lockfile", "--if-present"], &["--filter", "-F"], &["-C", "--dir"]),
        "bun" => t(&["--silent"], &[], &["--cwd"]),
        "cargo" => t(
            &[
                "--release", "-r", "-q", "--quiet", "-v", "--verbose", "--all-features", "--no-default-features", "--lib", "--bins", "--tests", "--benches", "--examples",
                "--all-targets", "--workspace", "--all", "--locked", "--offline", "--frozen", "--no-run", "--no-fail-fast", "--doc", "--check",
            ],
            &["-p", "--package", "--features", "-F", "-j", "--jobs", "--bin", "--test", "--example", "--bench", "--target", "--profile", "--exclude", "--color", "--message-format"],
            &["--manifest-path"],
        ),
        "make" => ToolOptions {
            flags: &["-s", "--silent", "-k", "--keep-going", "-n", "--dry-run", "-B", "--always-make", "-q", "--question", "-w", "--no-print-directory"],
            values: &[],
            paths: &["-C", "--directory"],
            numeric: &["-j", "--jobs", "-l", "--load-average"],
        },
        "composer" => t(
            &[
                "-n", "--no-interaction", "--no-dev", "--no-scripts", "--prefer-dist", "-o", "--optimize-autoloader", "-a", "--classmap-authoritative", "--no-progress", "-q",
                "--quiet", "-v", "--verbose", "--ansi", "--no-ansi",
            ],
            &[],
            &["-d", "--working-dir"],
        ),
        "go" => t(
            &["-v", "-race", "-short", "-cover", "-x", "-a", "-n", "-json", "-failfast", "-trimpath"],
            &["-run", "-skip", "-count", "-timeout", "-tags", "-p", "-bench", "-benchtime", "-cpu", "-parallel", "-mod"],
            &["-o"],
        ),
        "mvn" => t(
            &[
                "-q", "--quiet", "-B", "--batch-mode", "-U", "--update-snapshots", "-o", "--offline", "-e", "--errors", "-X", "--debug", "-am", "--also-make", "-DskipTests",
                "-DskipTests=true", "-Dmaven.test.skip=true",
            ],
            &["-T", "--threads", "-pl", "--projects"],
            &[],
        ),
        "gradle" => t(
            &["-q", "--quiet", "--info", "--warn", "--stacktrace", "-s", "--offline", "--parallel", "--no-daemon", "--build-cache", "--continue"],
            &["-x", "--exclude-task", "--console", "--max-workers"],
            &["-p", "--project-dir"],
        ),
        "dotnet" => t(&["--no-restore", "--no-build", "--nologo"], &["-c", "--configuration", "-v", "--verbosity", "-f", "--framework"], &[]),
        "uv" => t(&["--frozen", "--locked", "--all-extras", "-q", "--quiet", "-v", "--verbose"], &["--extra", "--group"], &["--directory", "--project"]),
        "pytest" => t(
            &["-x", "--exitfirst", "--lf", "--last-failed", "--ff", "--failed-first", "-s", "-q", "--quiet", "-v", "-vv", "--verbose", "-l", "--showlocals"],
            &["-k", "-m", "--tb", "--maxfail", "--durations"],
            &[],
        ),
        // sail: no options at all (volume, env, entrypoint, user …); only `sail up -d/--detach` (in args_ok)
        "sail" => t(&[], &[], &[]),
        "phpunit" => t(&["--stop-on-failure", "--testdox", "--no-coverage", "--colors"], &["--filter", "--testsuite", "--group", "--exclude-group"], &[]),
        _ => GENERIC_OPTIONS,
    }
}

/// Are the script arguments after `--` in the allow list (by program and subcommand; alias resolved).
/// npm/yarn/pnpm/bun test/run: a few test runner flags and plain words; cargo test/bench: test binary
/// flags and filter words; cargo clippy: only `-D/-W/-A/-F <lint>`; cargo run: plain words.
/// Everything else is asked.
fn script_args_ok(program: &str, sub: Option<&str>, args: &[&str]) -> bool {
    let Some(sub) = sub else { return false };
    let plain = |w: &str| !w.starts_with('-') && !env_assignment(w);
    let word = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let digits = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit());
    let js = matches!(program, "yarn" | "pnpm" | "bun") && matches!(sub, "test" | "run") || program == "npm" && matches!(npm_alias(sub), "test" | "run-script");
    if js {
        const JS: &[&str] = &["--watch=false", "--run", "--ci", "--silent", "--coverage", "--passWithNoTests"];
        return args.iter().all(|a| JS.contains(a) || a.strip_prefix("--reporter=").is_some_and(word) || plain(a));
    }
    if program != "cargo" {
        return false;
    }
    match sub {
        "test" | "bench" => {
            const T: &[&str] = &["--nocapture", "--ignored", "--include-ignored", "--exact", "-q", "--quiet", "--show-output"];
            let mut i = 0;
            while i < args.len() {
                let a = args[i];
                i += 1;
                if a == "--test-threads" {
                    if !args.get(i).is_some_and(|v| digits(v)) {
                        return false;
                    }
                    i += 1;
                } else if !(T.contains(&a) || a.strip_prefix("--test-threads=").is_some_and(digits) || plain(a)) {
                    return false;
                }
            }
            true
        }
        "clippy" => {
            let lint = |v: &str| !v.is_empty() && !v.starts_with('-') && v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | ':' | '-'));
            args.len().is_multiple_of(2) && args.chunks(2).all(|p| matches!(p[0], "-D" | "-W" | "-A" | "-F") && lint(p[1]))
        }
        "run" => args.iter().all(|a| plain(a)),
        _ => false,
    }
}

/// Does the value of a valued option use only allowed characters: letters, digits, `.`, `_`, `-`, `/`
/// (does not start with a dash); characters like `@`, `,`, `=`, `:` only for options that need them
/// (cargo `--features a,b`, pnpm `--filter @scope/package`, gradle `-x :app:test` …). For dotnet
/// (MSBuild response file/property) only `[A-Za-z0-9._-]`.
fn value_ok(program: &str, option: &str, v: &str) -> bool {
    if v.is_empty() || v.starts_with('-') {
        return false;
    }
    let extra: &str = match (program, option) {
        ("dotnet", _) => return v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
        ("cargo", "--features" | "-F") => ",",
        ("npm", "-w" | "--workspace") | ("pnpm", "--filter" | "-F") => "@",
        ("go", "-tags" | "-cpu") => ",",
        ("go", "-run" | "-skip" | "-bench") => "|^$*+?()[]",
        ("mvn", "-pl" | "--projects") => ":,",
        ("gradle", "-x" | "--exclude-task") => ":",
        ("phpunit", "--filter") => ":",
        _ => "",
    };
    v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/') || extra.contains(c))
}

/// Is a dotnet positional word safe: does not start with `/` or `@`, has no `:`/`=`, relative path inside the slot
fn dotnet_positional_ok(slot: Option<&std::path::Path>, w: &str) -> bool {
    !w.starts_with(['/', '@']) && !w.contains([':', '=']) && slot_local(slot, w)
}

/// Is the argument shaped like an env assignment (`NAME=`, `NAME:=`, `NAME+=`, `NAME?=`; uppercase identifier)
fn env_assignment(w: &str) -> bool {
    let Some((key, _)) = w.split_once('=') else { return false };
    let key = key.trim_end_matches([':', '+', '?']);
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !key.starts_with(|c: char| c.is_ascii_digit()) && key.chars().all(|c| !c.is_ascii_lowercase())
}

/// Cheap argument check, independent of taint (every round): every option must be in the program's
/// allow list with its exact spelling (`tool_options`; no abbreviations, no single/multi dash long
/// form, unknown is asked). A valued option takes the next word only if that word does not start with
/// a dash. The value of a path option is inside the slot.
/// No env assignments in positional arguments (for make, no argument with `=` at all). What follows `--`
/// is script arguments: only in test/run forms, and without env assignments or code-loading options.
fn args_ok(slot: Option<&std::path::Path>, words: &[&str]) -> bool {
    let program = pm_name(words[0]);
    let make = program == "make";
    let opts = tool_options(&program);
    let mut sub: Option<&str> = None;
    let mut i = 1;
    while i < words.len() {
        let w = words[i];
        i += 1;
        if w == "--" {
            return script_args_ok(&program, sub, &words[i..]);
        }
        if !w.starts_with('-') || w == "-" {
            if (make && w.contains('=')) || env_assignment(w) {
                return false;
            }
            // dotnet/MSBuild: no positional switches like `/p:`, `/t:`, `@response.rsp`; only a relative path inside the slot
            if program == "dotnet" && !dotnet_positional_ok(slot, w) {
                return false;
            }
            sub = sub.or(Some(w));
            continue;
        }
        if opts.flags.contains(&w) {
            continue;
        }
        // `sail up -d/--detach` (`up` only; `sail run -d` is asked)
        if program == "sail" && matches!(w, "-d" | "--detach") && sub == Some("up") {
            continue;
        }
        // mvn `-T<n>` / `-T<n>C` (thread count, attached)
        if program == "mvn"
            && let Some(v) = w.strip_prefix("-T").filter(|v| !v.is_empty())
        {
            let n = v.strip_suffix('C').unwrap_or(v);
            if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            return false;
        }
        let (name, inline) = match w.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (w, None),
        };
        // Can the next word be taken as the value (must not start with a dash)
        let next = words.get(i).copied().filter(|v| !v.starts_with('-'));
        if opts.values.contains(&name) {
            let v = match inline {
                Some(v) => Some(v),
                None => {
                    i += 1;
                    next
                }
            };
            if !v.is_some_and(|v| value_ok(&program, name, v)) {
                return false;
            }
            continue;
        }
        if opts.paths.contains(&name) {
            let v = match inline {
                Some(v) => Some(v),
                None => {
                    i += 1;
                    next
                }
            };
            if !v.is_some_and(|v| slot_local(slot, v)) {
                return false;
            }
            continue;
        }
        if opts.numeric.contains(&name) {
            match inline {
                Some(v) if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) => {}
                Some(_) => return false,
                None if next.is_some_and(|v| v.chars().all(|c| c.is_ascii_digit())) => i += 1,
                None => {}
            }
            continue;
        }
        // Attached numeric value (`-j4`)
        if opts.numeric.iter().any(|o| !o.starts_with("--") && w.strip_prefix(o).is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))) {
            continue;
        }
        return false;
    }
    true
}

/// Is the option value inside the slot: no `~` or `..`; an absolute path is under the slot folder; still
/// inside the slot after symlinks are resolved (by canonicalizing the longest existing ancestor). If the
/// slot is unknown, relative paths only.
fn slot_local(slot: Option<&std::path::Path>, v: &str) -> bool {
    if v.is_empty() || v.starts_with('~') || has_parent_component(v) {
        return false;
    }
    let Some(slot) = slot else { return !v.starts_with('/') };
    let Some(lexical) = normalize(slot, v) else { return false };
    if !lexical.starts_with(slot) {
        return false;
    }
    match (resolve_edit_path(slot, v), resolve_edit_path(slot, ".")) {
        (Some(p), Some(root)) => p.starts_with(root),
        _ => false,
    }
}

/// Tainted round: do the plain arguments stay inside the slot. Any word may be a path, so `cp a /tmp/b` is
/// asked even if the user allowed `cp`; the parts of `a=b`, `a:b` and `a,b` are checked too (`if=/etc/x`,
/// `file:///etc/x`). `@file` makes many tools read more arguments from a file, which would skip the option
/// check: only JS package managers (`@scope/name`) may have `@` in a word. `sub`: folder of the path option.
fn words_in_slot(slot: Option<&std::path::Path>, sub: Option<&str>, words: &[&str]) -> bool {
    let scoped = matches!(pm_name(words[0]).as_str(), "npm" | "pnpm" | "yarn" | "bun");
    let local = |v: &str| match sub {
        Some(d) if !v.starts_with(['/', '~']) => slot_local(slot, &format!("{d}/{v}")),
        _ => slot_local(slot, v),
    };
    words[1..]
        .iter()
        .filter(|w| !w.starts_with('-'))
        .all(|w| (scoped || !w.contains('@')) && local(w) && w.split(['=', ':', ',', '@']).filter(|p| !p.is_empty()).all(local))
}

/// Is the target folder's package manager manifest in the base tree and the worktree file byte-for-byte
/// the same (with no symlink on its path). `false` without a base tree or if the tool is unknown.
fn base_manifest(pm: &PmState, dir: &std::path::Path, tool: &str) -> bool {
    let Some(tree) = pm.tree.as_deref() else { return false };
    let Some(rel) = dir.strip_prefix(&pm.dir).ok().and_then(|r| r.to_str()) else { return false };
    let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
    let same = |name: &str| {
        let p = format!("{prefix}{name}");
        tree.get(&p).is_some_and(|b| !symlink_on_path(&pm.dir, &p) && same_blob(&pm.dir.join(&p), b, pm.wide))
    };
    let any = |names: &[&str]| names.iter().any(|n| same(n));
    match tool {
        "npm" | "yarn" | "pnpm" | "bun" => any(&["package.json"]),
        "cargo" => any(&["Cargo.toml"]),
        "make" => any(&["Makefile", "makefile", "GNUmakefile"]),
        "composer" => any(&["composer.json"]),
        "go" => any(&["go.mod", "go.work"]),
        "mvn" => any(&["pom.xml"]),
        "gradle" => any(&["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]),
        "uv" => any(&["pyproject.toml"]),
        "dotnet" => tree.keys().filter_map(|k| k.strip_prefix(&prefix)).filter(|n| !n.contains('/')).any(|n| {
            let l = n.to_ascii_lowercase();
            [".sln", ".csproj", ".fsproj", ".vbproj"].iter().any(|x| l.ends_with(x)) && same(n)
        }),
        _ => false,
    }
}

/// Splits off the path option of a package manager / `make` command: `npm --prefix <d> …` (or
/// `--prefix=<d>`), `make -C <d> …`, `cargo <sub> … --manifest-path <d>/Cargo.toml …` (or `=`).
/// Returns: (folder, words without the option). If there is no option or the form is not recognized,
/// the folder is `None` and the words are unchanged (leftover option words are rejected by the next check).
fn split_path_form<'a>(words: &[&'a str]) -> (Option<String>, Vec<&'a str>) {
    let none = (None, words.to_vec());
    let pm = pm_name(words[0]);
    let take = |i: usize, value: &'a str, width: usize| {
        let mut rest: Vec<&'a str> = words[..i].to_vec();
        rest.extend_from_slice(&words[i + width..]);
        (Some(value.to_string()), rest)
    };
    match pm.as_str() {
        "npm" => match words.get(1) {
            Some(&"--prefix") => words.get(2).map_or(none.clone(), |d| take(1, d, 2)),
            Some(w) => w.strip_prefix("--prefix=").map_or(none.clone(), |d| take(1, d, 1)),
            None => none,
        },
        "make" if words.get(1) == Some(&"-C") => words.get(2).map_or(none.clone(), |d| take(1, d, 2)),
        "cargo" => {
            let hits: Vec<usize> = words.iter().enumerate().skip(2).filter(|(_, w)| **w == "--manifest-path" || w.starts_with("--manifest-path=")).map(|(i, _)| i).collect();
            let [i] = hits[..] else { return none };
            let (value, width) = match words[i].strip_prefix("--manifest-path=") {
                Some(v) => (v, 1),
                None => match words.get(i + 1) {
                    Some(v) => (*v, 2),
                    None => return none,
                },
            };
            let dir = if value == "Cargo.toml" { Some(".") } else { value.strip_suffix("/Cargo.toml") };
            match dir {
                Some(d) if !d.is_empty() => {
                    let (_, rest) = take(i, value, width);
                    (Some(d.to_string()), rest)
                }
                _ => none,
            }
        }
        _ => none,
    }
}

/// Folder of the path option: inside the repo (relative, or absolute under the repo), no `..`/`~`, no
/// component is a folder that the integrity scans skip or count separately (`node_modules`, `target`,
/// `vendor`, `.git`, `.venv`, `dist`, `build` …; case insensitive), no symlink on the path, an existing
/// folder
fn sub_dir(repo: &std::path::Path, d: &str) -> Option<std::path::PathBuf> {
    if d.is_empty() || has_parent_component(d) || d.starts_with('~') {
        return None;
    }
    let p = normalize(repo, d)?;
    let rel = p.strip_prefix(repo).ok()?.to_str()?.to_string();
    let skipped = |c: &str| {
        let c = c.to_ascii_lowercase();
        PM_SKIP_DIRS.contains(&c.as_str()) || BULK_DIRS.contains(&c.as_str())
    };
    if rel.split('/').any(skipped) {
        return None;
    }
    if !rel.is_empty() && symlink_on_path(repo, &rel) {
        return None;
    }
    std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()).then_some(p)
}

/// Script names of package.json in the folder (symlinks not followed; empty if unreadable)
pub(crate) fn package_scripts(dir: &std::path::Path) -> Vec<String> {
    read_small(&dir.join("package.json"), 1 << 20)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("scripts").and_then(Value::as_object).map(|m| m.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Is it `git [-C <repo>] status|diff|log …`, read-only and inside a verified worktree; if so, its safe
/// form. Target repo: if `-C` is given, its path resolved against the slot folder must be a verified
/// repo (allowed only for choosing the repo), otherwise the slot folder's own repo. The permission tool
/// does not know the shell's current folder; the command is pinned to the target repo in any case.
/// Options come from an exact allow list: `--stat`, `--name-only`, `--name-status`, `--cached`,
/// `--staged`, `--oneline`, `--short`, `-p`, `-n <N>`, `-<N>`, `-U<N>`, `--porcelain[=…]`, `--graph`,
/// `--all`, `-w`, `--word-diff[=…]`, `--author=`, `--since=`, `--until=`, `--grep=`,
/// `--format=`/`--pretty=` (without the signature placeholder `%G`); every path-like argument must
/// resolve inside the repo.
fn read_only_git(ctx: &AutoCtx, cmd: &str) -> Option<String> {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    if words.first() != Some(&"git") {
        return None;
    }
    let slot = ctx.slot_dir?;
    let (target, rest) = match words.get(1) {
        Some(&"-C") => {
            let p = words.get(2)?;
            let dir = normalize(slot, p)?;
            (ctx.repos.iter().find(|r| r.dir == dir)?, &words[3..])
        }
        _ => (ctx.repos.iter().find(|r| r.dir == slot)?, &words[1..]),
    };
    let sub = *rest.first()?;
    // The other reading commands only in a normal round
    if !matches!(sub, "status" | "diff" | "log") && (ctx.tainted || !matches!(sub, "show" | "ls-files" | "check-ignore" | "rev-parse" | "branch")) {
        return None;
    }
    let args = &rest[1..];
    // `show` only as `<rev>:<path>`, without options: a commit, tag, tree or blob id does not say which files it
    // prints, so the name check could not see them
    if sub == "show" {
        let [object] = args else { return None };
        let (rev, path) = object.split_once(':')?;
        let named = !rev.is_empty() && !rev.starts_with('-') && !path.is_empty() && !path.ends_with('/') && !has_parent_component(path);
        return (named && inside(&target.dir, path) && !may_hold_secrets(path)).then(|| safe_git(target, sub, args, None));
    }
    if matches!(sub, "ls-files" | "check-ignore" | "rev-parse" | "branch") {
        let known: &[&str] = match sub {
            "ls-files" => &["-c", "-d", "-m", "-o", "-s", "--cached", "--deleted", "--modified", "--others", "--stage", "--exclude-standard", "--error-unmatch", "--full-name"],
            "check-ignore" => &["-v", "-q", "-n", "--verbose", "--quiet", "--non-matching", "--no-index"],
            "rev-parse" => &["--abbrev-ref", "--short", "--verify", "-q", "--quiet", "--show-toplevel", "--show-prefix", "--is-inside-work-tree"],
            // Without this option it creates, renames or lists with a configured pager
            _ => return (args == ["--show-current"]).then(|| safe_git(target, sub, args, None)),
        };
        let split = args.iter().position(|w| *w == "--").unwrap_or(args.len());
        let ok = args[..split].iter().all(|w| known.contains(w) || (!w.starts_with('-') && inside(&target.dir, w))) && args[split..].iter().skip(1).all(|p| inside(&target.dir, p));
        return ok.then(|| safe_git(target, sub, &args[..split], args.get(split + 1..)));
    }
    let (opts, paths) = match args.iter().position(|w| *w == "--") {
        Some(i) => (&args[..i], Some(&args[i + 1..])),
        None => (args, None),
    };
    let mut i = 0;
    while i < opts.len() {
        let w = opts[i];
        let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        if w == "-n" {
            if !opts.get(i + 1).is_some_and(|n| numeric(n)) {
                return None;
            }
            i += 2;
            continue;
        }
        let ok = if let Some(flag) = w.strip_prefix('-') {
            matches!(w, "--stat" | "--name-only" | "--name-status" | "--cached" | "--staged" | "--oneline" | "--short" | "-p" | "--porcelain" | "--graph" | "--all" | "-w" | "--word-diff")
                || numeric(flag)
                || w.strip_prefix("-U").is_some_and(numeric)
                || ["--porcelain=", "--author=", "--since=", "--until=", "--grep=", "--word-diff="].iter().any(|p| w.starts_with(p))
                // Format string: placeholders and built-in format names come from an allow list (`safe_pretty`)
                || ["--format=", "--pretty="].iter().any(|p| w.strip_prefix(p).is_some_and(safe_pretty))
        } else {
            !path_like(w) || inside(&target.dir, w)
        };
        if !ok {
            return None;
        }
        i += 1;
    }
    if let Some(paths) = paths
        && !paths.iter().all(|p| inside(&target.dir, p))
    {
        return None;
    }
    Some(safe_git(target, sub, opts, paths))
}

/// Does the name suggest a file with secrets (lowercase compare; git's own folder counts too)? Used to ask before
/// the reading commands here print it. It only keeps them from showing such a file in passing: it knows names, not
/// contents, and neither the agent's own Read tool nor `git diff` and `git log -p` are limited by it.
fn may_hold_secrets(path: &str) -> bool {
    const ENDINGS: &[&str] = &[".env", ".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".ppk", ".asc", ".gpg", ".tfstate", ".tfstate.backup", ".tfvars"];
    const NAMES: &[&str] = &[".netrc", "_netrc", ".npmrc", ".yarnrc.yml", ".pypirc", ".pgpass", ".my.cnf", ".htpasswd", ".git-credentials", ".dockercfg", ".dockerconfigjson", "auth.json", "settings.local.json", "kubeconfig"];
    const FOLDERS: &[&str] = &[".git", ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".azure", ".gcloud", ".softwarefactory"];
    let l = path.to_ascii_lowercase();
    let parts: Vec<&str> = l.split('/').filter(|c| !c.is_empty()).collect();
    let name = parts.last().copied().unwrap_or("");
    // `secrets.yml` holds values, `secrets.rs` holds code
    let data = name.rsplit_once('.').is_none_or(|(stem, ext)| stem.is_empty() || ["json", "yml", "yaml", "toml", "ini", "txt", "conf", "cfg", "cnf", "properties", "xml", "csv", "enc", "bak", "old"].contains(&ext));
    parts.iter().any(|c| FOLDERS.contains(c))
        || name.starts_with(".env")
        || name.starts_with("id_rsa") || name.starts_with("id_dsa") || name.starts_with("id_ecdsa") || name.starts_with("id_ed25519")
        || NAMES.contains(&name)
        || ENDINGS.iter().any(|e| name.ends_with(e))
        || (data && ["secret", "credential", "password", "passwd", "token", "service-account", "service_account", "private"].iter().any(|k| name.contains(k)))
}

/// `ls`, `cat`, `head`, `tail`, `wc` and `pwd` in a normal round, with known options that only change the
/// output. Every path is resolved (links followed) and must lead into the slot, to a plain file (`ls`: also a
/// folder) that is not one for secrets. The command runs with the resolved paths, so neither the folder the
/// shell is in nor a link decides what is read.
fn read_only_files(ctx: &AutoCtx, cmd: &str) -> Option<String> {
    if ctx.tainted {
        return None;
    }
    let slot = ctx.slot_dir?;
    let root = std::fs::canonicalize(slot).ok()?;
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let (program, args) = words.split_first()?;
    let letters = match *program {
        "pwd" => return args.is_empty().then(|| cmd.to_string()),
        // Not `-L`/`-H` (follow links)
        "ls" => "alhA1RtrSFdpsin",
        "cat" => "nbs",
        "head" | "tail" => "qv",
        "wc" => "lwcm",
        _ => return None,
    };
    let counted = matches!(*program, "head" | "tail");
    let number = |s: &str| !s.is_empty() && s.strip_prefix(['+', '-']).unwrap_or(s).chars().all(|c| c.is_ascii_digit());
    let mut out = vec![program.to_string()];
    let mut paths = vec![];
    let mut i = 0;
    while let Some(w) = args.get(i) {
        if let Some(flags) = w.strip_prefix('-') {
            // An option after a path, `--` and long options are left to the user
            if !paths.is_empty() || flags.is_empty() {
                return None;
            }
            let value = counted && matches!(*w, "-n" | "-c");
            let ok = flags.chars().all(|c| letters.contains(c)) || (counted && (number(flags) || flags.strip_prefix(['n', 'c']).is_some_and(number))) || (value && args.get(i + 1).is_some_and(|n| number(n)));
            if !ok {
                return None;
            }
            out.push(w.to_string());
            if value {
                i += 1;
                out.push(args[i].to_string());
            }
        } else {
            paths.push(*w);
        }
        i += 1;
    }
    if paths.is_empty() {
        // Without a file the others would wait for input
        if *program != "ls" {
            return None;
        }
        paths.push(".");
    }
    for p in paths {
        let real = resolve_edit_path(slot, p)?;
        let rel = real.strip_prefix(&root).ok()?.to_str()?;
        let meta = std::fs::metadata(&real).ok()?;
        if !(meta.is_file() || (*program == "ls" && meta.is_dir())) || may_hold_secrets(rel) || may_hold_secrets(p) {
            return None;
        }
        out.push(shell_quote(real.to_str()?));
    }
    Some(out.join(" "))
}

/// Is the `--format=`/`--pretty=` value safe: a built-in format name (oneline, short, medium, full,
/// fuller, reference, raw) or a format string with only allowed placeholders (with a
/// `format:`/`tformat:` prefix, or containing `%`). Signature (`%G…`), color, wrapping, alignment,
/// `.mailmap` and every other placeholder are rejected; so are `pretty.<name>` aliases from config
/// (unknown name).
fn safe_pretty(v: &str) -> bool {
    const BUILTIN: &[&str] = &["oneline", "short", "medium", "full", "fuller", "reference", "raw"];
    const SINGLE: &str = "HhTtPpsbBdDn%";
    const DOUBLE: &[&str] = &["an", "ae", "ad", "ar", "cn", "ce", "cd", "cr"];
    if BUILTIN.contains(&v) {
        return true;
    }
    let body = match v.strip_prefix("format:").or_else(|| v.strip_prefix("tformat:")) {
        Some(b) => b,
        None if v.contains('%') => v,
        None => return false,
    };
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            i += 1;
            continue;
        }
        let rest = &body[i + 1..];
        let width = if rest.len() >= 3 && rest.starts_with('x') && rest.as_bytes()[1..3].iter().all(u8::is_ascii_hexdigit) {
            3
        } else if DOUBLE.iter().any(|d| rest.starts_with(d)) {
            2
        } else if rest.chars().next().is_some_and(|c| SINGLE.contains(c)) {
            1
        } else {
            return false;
        };
        i += 1 + width;
    }
    true
}

/// The form an approved read-only git command runs in: git folder pinned to the verified one, work tree
/// and folder pinned to the target repo (`.git` is not read again); `git::SAFE_CONFIG`, the repo's
/// filter drivers disabled, submodules turned off; protective subcommand options go after the agent's
/// options and before `--`
fn safe_git(t: &GitTarget, sub: &str, opts: &[&str], paths: Option<&[&str]>) -> String {
    let dir = t.dir.to_string_lossy();
    let mut out: Vec<String> = vec![
        "git".into(),
        shell_quote(&format!("--git-dir={}", t.git_dir.to_string_lossy())),
        shell_quote(&format!("--work-tree={dir}")),
        "-C".into(),
        shell_quote(&dir),
        "--no-pager".into(),
    ];
    let config = crate::git::SAFE_CONFIG.iter().map(|s| s.to_string()).chain(
        // Defense in depth: even if something slips past the format/permission check, signature verification
        // must not run a program
        ["diff.ignoreSubmodules=all", "status.submoduleSummary=false", "submodule.recurse=false", "gpg.program=false", "gpg.openpgp.program=false", "gpg.ssh.program=false", "gpg.x509.program=false"]
            .iter()
            .flat_map(|c| ["-c".to_string(), c.to_string()]),
    );
    out.extend(config.chain(t.drivers.iter().cloned()).map(|a| shell_quote(&a)));
    out.push(sub.into());
    out.extend(opts.iter().map(|w| w.to_string()));
    if matches!(sub, "diff" | "log" | "show") {
        out.extend(["--no-ext-diff".into(), "--no-textconv".into()]);
    }
    if matches!(sub, "status" | "diff" | "log" | "show") {
        out.push("--ignore-submodules=all".into());
    }
    if let Some(paths) = paths {
        out.push("--".into());
        out.extend(paths.iter().map(|w| w.to_string()));
    }
    out.join(" ")
}

/// Single-quoted word for the shell (unchanged if not needed)
pub(crate) fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_./-@%+=:,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// SF worktrees in the slot (one per repo): `.git` is a file that is not a symlink, `gitdir:` points to
/// an entry under the main repo's `.git/worktrees/`, and that entry's back pointer (`gitdir` file)
/// points to this folder's `.git`. If the agent redirects the `.git` file to a fake git folder inside
/// the worktree (to run programs through its config), that repo is not listed.
/// A repo whose drivers cannot be safely disabled is not listed either.
pub async fn verified_repos(project: &Project, slot: &str) -> Vec<GitTarget> {
    let mut out = vec![];
    for repo in &project.git.repos {
        let dir = crate::slots::worktree::target_of(project, repo, slot);
        let Some(git_dir) = verify_worktree(std::path::Path::new(&repo.root), &dir) else { continue };
        let Some(drivers) = crate::git::neutralize_repo_drivers_in(&dir, Some(&git_dir)).await else { continue };
        out.push(GitTarget { dir, git_dir, drivers });
    }
    out
}

/// Read limit for a git meta file (`HEAD`, ref, `commondir`, `gitdir`, `.git` file)
pub(crate) const GIT_META_CAP: u64 = 4096;
/// Read limit for `packed-refs`
pub(crate) const PACKED_REFS_CAP: u64 = 16 << 20;

/// Bounded, safe small file read: symlinks not followed (`O_NOFOLLOW`), no waiting on a FIFO
/// (`O_NONBLOCK`), must be a regular file, at most `cap` bytes, must be UTF-8; otherwise `Err`
pub(crate) fn read_small(path: &std::path::Path, cap: u64) -> std::io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {m}", path.display()));
    let f = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK).open(path)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(bad("not a regular file"));
    }
    if m.len() > cap {
        return Err(bad("too large"));
    }
    let mut buf = Vec::new();
    f.take(cap + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > cap {
        return Err(bad("too large"));
    }
    String::from_utf8(buf).map_err(|_| bad("not UTF-8"))
}

/// Verified (canonical) git folder
pub(crate) fn verify_worktree(root: &std::path::Path, dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let dotgit = dir.join(".git");
    if !std::fs::symlink_metadata(&dotgit).is_ok_and(|m| m.file_type().is_file()) {
        return None;
    }
    let text = read_small(&dotgit, GIT_META_CAP).ok()?;
    let gitdir = std::path::PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    let gitdir = if gitdir.is_absolute() { gitdir } else { dir.join(gitdir) };
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).ok();
    let (gd, worktrees) = (canon(&gitdir)?, canon(&root.join(".git").join("worktrees"))?);
    if gd.parent() != Some(worktrees.as_path()) {
        return None;
    }
    let back = std::path::PathBuf::from(read_small(&gd.join("gitdir"), GIT_META_CAP).ok()?.trim());
    // git reads the common folder from the entry's `commondir` file: must resolve to the main repo's `.git`
    let common = canon(&root.join(".git"))?;
    (canon(&back)? == canon(&dotgit)? && commondir_is(&gd, &common, true)).then_some(gd)
}

/// Does the git folder's `commondir` file (resolved against the git folder and canonicalized, as git
/// does) lead to `common`. If the file is missing: accepted unless `required`. Rejected if it is not a
/// regular file or cannot be read.
pub(crate) fn commondir_is(git_dir: &std::path::Path, common: &std::path::Path, required: bool) -> bool {
    let f = git_dir.join("commondir");
    match std::fs::symlink_metadata(&f) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => !required,
        Err(_) => false,
        Ok(m) if !m.file_type().is_file() => false,
        Ok(_) => {
            let Ok(text) = read_small(&f, GIT_META_CAP) else { return false };
            let p = std::path::PathBuf::from(text.trim_end_matches(['\n', '\r']));
            let p = if p.is_absolute() { p } else { git_dir.join(p) };
            std::fs::canonicalize(p).is_ok_and(|c| c == common)
        }
    }
}

/// State of the verified repo at the slot root, for a package manager / `make` / relative-path program
/// command. Base: in a tainted round the taint's base, otherwise the branch's fork point; without one,
/// no approval. The shared index (assume-unchanged/skip-worktree) is not trusted: the base tree
/// (`git ls-tree -r`) is compared with blob hashes of the actual bytes of the worktree files; the
/// worktree is scanned through the file system (only if `files` is true: a normal round has no control
/// file comparison, only the program is checked).
pub async fn pm_state(job: &Job, target: &GitTarget, tainted: bool, program: Option<&str>, files: bool) -> PmState {
    let mut st = PmState { dir: target.dir.clone(), program_tracked: true, ..Default::default() };
    let bases = if tainted { crate::guardrails::effective_bases(job) } else { &job.branch_bases[..] };
    let Some(sha) = bases.iter().find(|b| b.repo == "." || b.repo.is_empty()).map(|b| b.sha.clone()).filter(|s| matches!(s.len(), 40 | 64) && s.chars().all(|c| c.is_ascii_hexdigit()))
    else {
        return st;
    };
    let Some(tree) = base_tree(target, &sha).await else { return st };
    let tree = std::sync::Arc::new(tree);
    let dir = target.dir.clone();
    let program = program.filter(|p| !has_parent_component(p)).and_then(|p| normalize(&dir, p)).and_then(|p| p.strip_prefix(&dir).ok().map(|r| r.to_string_lossy().into_owned()));
    let wide = sha.len() == 64;
    let t = tree.clone();
    let (unchanged, program_ok, program_tracked) = tokio::task::spawn_blocking(move || {
        // Control files are compared only when asked (tainted round): a normal round does no scan
        let unchanged = files && control_files_unchanged(&dir, &t, wide);
        // If the program (or a parent folder inside the repo) is a symlink, it is asked
        let program_ok = program.as_ref().is_some_and(|rel| !symlink_on_path(&dir, rel) && t.get(rel).is_some_and(|b| same_blob(&dir.join(rel), b, wide)));
        // Tracked: itself or a parent folder is in the base (tracked link); path outside the repo or
        // unresolvable: unknown
        let program_tracked = program.as_ref().is_none_or(|rel| {
            let mut prefix = String::new();
            t.contains_key(rel)
                || rel.split('/').any(|c| {
                    prefix = if prefix.is_empty() { c.to_string() } else { format!("{prefix}/{c}") };
                    &prefix != rel && t.contains_key(&prefix)
                })
        });
        (unchanged, program_ok, program_tracked)
    })
    .await
    .unwrap_or((false, false, true));
    st.unchanged = unchanged;
    st.program_ok = program_ok;
    st.program_tracked = program_tracked;
    st.tree = Some(tree);
    st.wide = wide;
    st
}

/// A blob in the base: (mode, hash)
pub(crate) type BaseBlob = (String, String);

/// All files of the base commit (path → blob); submodule entries are skipped
pub(crate) async fn base_tree(t: &GitTarget, sha: &str) -> Option<std::collections::HashMap<String, BaseBlob>> {
    let (code, out) = pinned_git(t, &["ls-tree".into(), "-r".into(), "-z".into(), "--full-tree".into(), sha.into()]).await?;
    if code != 0 {
        return None;
    }
    let mut map = std::collections::HashMap::new();
    for entry in out.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = std::str::from_utf8(entry).ok()?;
        let (meta, path) = entry.split_once('\t')?;
        let mut m = meta.split(' ');
        let (mode, kind, id) = (m.next()?, m.next()?, m.next()?);
        if kind == "blob" {
            map.insert(path.to_string(), (mode.to_string(), id.to_string()));
        }
    }
    Some(map)
}

/// Do the git blob hash and mode of the worktree file (link text if a symlink) equal the base's. For a
/// regular file the execute bit (owner `x`) must match the base mode (`100755` ↔ executable). Content is
/// hashed as a stream (not loaded into memory).
pub(crate) fn same_blob(path: &std::path::Path, (mode, id): &BaseBlob, wide: bool) -> bool {
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    let alg = if wide { &ring::digest::SHA256 } else { &ring::digest::SHA1_FOR_LEGACY_USE_ONLY };
    let mut ctx = ring::digest::Context::new(alg);
    if meta.file_type().is_symlink() {
        let Ok(t) = std::fs::read_link(path) else { return false };
        if mode != "120000" {
            return false;
        }
        let bytes = t.as_os_str().as_bytes();
        ctx.update(format!("blob {}\0", bytes.len()).as_bytes());
        ctx.update(bytes);
    } else {
        if !meta.is_file() || mode == "120000" {
            return false;
        }
        let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK).open(path) else { return false };
        let Ok(m) = f.metadata() else { return false };
        if !m.is_file() || (m.permissions().mode() & 0o100 != 0) != (mode == "100755") {
            return false;
        }
        ctx.update(format!("blob {}\0", m.len()).as_bytes());
        let (mut buf, mut read) = (vec![0u8; 64 * 1024], 0u64);
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    read += n as u64;
                    ctx.update(&buf[..n]);
                }
                Err(_) => return false,
            }
        }
        if read != m.len() {
            return false;
        }
    }
    ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>() == *id
}

/// Git blob hash (`blob <size>\0<content>`; SHA-1 or SHA-256 object format); same as `same_blob`
pub(crate) fn blob_id(bytes: &[u8], wide: bool) -> String {
    let alg = if wide { &ring::digest::SHA256 } else { &ring::digest::SHA1_FOR_LEGACY_USE_ONLY };
    let mut ctx = ring::digest::Context::new(alg);
    ctx.update(format!("blob {}\0", bytes.len()).as_bytes());
    ctx.update(bytes);
    ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// In tests: folders scanned for control files (to verify that a normal round does no scan)
#[cfg(test)]
pub(crate) static CONTROL_SCANS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Are the set of control files and their contents the same as in the base (tainted round only; outside
/// the fixed folders, no ignore rules applied, symlinked folders not entered). It is a file system walk:
/// a git listing can silently skip an unreadable folder or a special file, and depends on the case
/// sensitivity setting; the walk returns `false` on an unreadable folder or an exceeded limit (asked).
fn control_files_unchanged(dir: &std::path::Path, tree: &std::collections::HashMap<String, BaseBlob>, wide: bool) -> bool {
    #[cfg(test)]
    CONTROL_SCANS.lock().unwrap().push(dir.to_path_buf());
    control_files_unchanged_limited(dir, tree, wide, WALK_LIMITS)
}

fn control_files_unchanged_limited(dir: &std::path::Path, tree: &std::collections::HashMap<String, BaseBlob>, wide: bool, limits: WalkLimits) -> bool {
    let walk = |parent: &std::path::Path, name: &str, at_root: bool| if cargo_target(dir, tree, wide, parent, name) { Walk::Skip } else { pm_walk(parent, name, at_root) };
    files_unchanged(dir, tree, wide, &is_control_file, false, &|_| false, &walk, limits)
}

/// General form of `control_files_unchanged`: are the set and bytes of the `is_target` paths the same as
/// in the base. `nested_repos`: a folder under the root with its own `.git` counts as a change (unless
/// `extra_ok` accepts it). `extra_ok`: a file not in the base but accepted (e.g. present at job start).
/// `walk`: folder rule for (full path of the parent, folder name, is it at the root). `false` if
/// `limits` is exceeded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn files_unchanged(
    dir: &std::path::Path,
    tree: &std::collections::HashMap<String, BaseBlob>,
    wide: bool,
    is_target: &dyn Fn(&str) -> bool,
    nested_repos: bool,
    extra_ok: &dyn Fn(&str) -> bool,
    walk: &dyn Fn(&std::path::Path, &str, bool) -> Walk,
    limits: WalkLimits,
) -> bool {
    let mut found: Vec<String> = vec![];
    let mut stack = vec![(std::path::PathBuf::new(), false)];
    let (mut seen, mut seen_bulk) = (0usize, 0usize);
    while let Some((rel, bulk)) = stack.pop() {
        let parent = dir.join(&rel);
        let Ok(entries) = std::fs::read_dir(&parent) else { return false };
        for e in entries {
            let (count, limit) = if bulk { (&mut seen_bulk, limits.bulk) } else { (&mut seen, limits.entries) };
            *count += 1;
            if *count > limit {
                return false;
            }
            let Ok(e) = e else { return false };
            let Some(name) = e.file_name().to_str().map(str::to_string) else { return false };
            let child = rel.join(&name);
            let rel_s = child.to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { return false };
            if nested_repos && name == ".git" && !rel.as_os_str().is_empty() {
                // Nested repo: not a change only if `extra_ok` accepts it (the same one was there at job start)
                if extra_ok(&rel_s) {
                    continue;
                }
                return false;
            }
            if ft.is_dir() {
                match walk(&parent, &name, rel.as_os_str().is_empty()) {
                    Walk::Skip => {}
                    Walk::Enter => stack.push((child, bulk)),
                    Walk::Bulk => stack.push((child, true)),
                }
                continue;
            }
            if ft.is_symlink() {
                // Untracked virtualenv interpreter link or `lib64` (at a path that is not a target file): not a change
                if !tree.contains_key(&rel_s) && !is_target(&rel_s) && !is_target(&format!("{rel_s}/x")) && venv_link_ok(dir, &child) {
                    continue;
                }
                // A link to a folder, a link in place of a control file/folder, or any link that differs from the base:
                // asked
                let to_dir = std::fs::metadata(dir.join(&child)).is_ok_and(|m| m.is_dir());
                let same = tree.get(&rel_s).is_some_and(|b| b.0 == "120000" && same_blob(&dir.join(&child), b, wide));
                if to_dir || is_target(&rel_s) || is_target(&format!("{rel_s}/x")) || !same {
                    return false;
                }
                continue;
            }
            if is_target(&rel_s) {
                found.push(rel_s);
            }
        }
    }
    // Every control file in the base (including those in skipped folders) must be byte-for-byte the same,
    // with no symlink on its path; every control file found by the scan must be in the base
    let base_ok = tree
        .iter()
        .filter(|(p, _)| is_target(p))
        .all(|(p, b)| b.0 != "120000" && !symlink_on_path(dir, p) && same_blob(&dir.join(p), b, wide));
    base_ok && found.iter().all(|rel| tree.contains_key(rel) || extra_ok(rel))
}

/// Protected git call pinned to the verified git folder: (exit code, stdout)
pub(crate) async fn pinned_git(t: &GitTarget, args: &[String]) -> Option<(i32, Vec<u8>)> {
    let out = tokio::process::Command::new("git")
        .arg(format!("--git-dir={}", t.git_dir.display()))
        .arg(format!("--work-tree={}", t.dir.display()))
        .arg("-C")
        .arg(&t.dir)
        .args(crate::git::SAFE_CONFIG)
        .args(["-c", "diff.ignoreSubmodules=all", "-c", "submodule.recurse=false"])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(&t.drivers)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .output()
        .await
        .ok()?;
    Some((out.status.code()?, out.stdout))
}

/// Lexically normalized form of a path relative to `dir` (`None` if `..` goes above the root)
fn normalize(dir: &std::path::Path, arg: &str) -> Option<std::path::PathBuf> {
    use std::path::Component;
    if arg.starts_with('~') {
        return None;
    }
    let mut out = std::path::PathBuf::new();
    for c in dir.join(arg).components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    Some(out)
}

fn path_like(w: &str) -> bool {
    w.contains('/') || w.starts_with('.') || w.starts_with('~')
}

/// Is the path under `dir` (lexical; `~`, an absolute outside path and `..` above the root are rejected)
fn inside(dir: &std::path::Path, arg: &str) -> bool {
    use std::path::Component;
    if arg.starts_with('~') {
        return false;
    }
    // `rev:path` form (e.g. HEAD:src/a.rs): the path part is checked
    let path = arg.split_once(':').map_or(arg, |(_, p)| p);
    let joined = dir.join(path);
    let mut out = std::path::PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    return false;
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out.starts_with(dir)
}

/// `allowed_commands` of the job's current Prompt node: only if the token belongs to this node's session
/// in this round (like `node_result`); otherwise empty
fn node_commands(project: &Project, job: &Job, scope: &crate::agent_api::TokenScope) -> Vec<String> {
    use crate::jobs::model::Stage;
    let current = scope.stage == Stage::Chain && job.stage == Stage::Chain && scope.node.is_some() && scope.node == job.chain_node && scope.round == job.fix_rounds;
    if !current {
        return vec![];
    }
    let Some(id) = job.chain_node.as_deref() else { return vec![] };
    match project.pipeline.chain.iter().find(|n| n.id == id).map(|n| &n.kind) {
        Some(crate::jobs::chain::NodeKind::Prompt { allowed_commands, .. }) => allowed_commands.clone(),
        _ => vec![],
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/agent/permission", post(prompt))
        .route("/api/projects/{id}/jobs/{jobId}/permission", post(decide))
}

fn allow(input: &Value) -> Value {
    json!({ "behavior": "allow", "updatedInput": input })
}

fn deny(message: &str) -> Value {
    json!({ "behavior": "deny", "message": message })
}

fn truncate(s: &str) -> String {
    s.chars().take(MAX_SHOWN_CHARS).collect()
}

/// Visible mark at the end of truncated text
fn truncate_marked(s: &str) -> String {
    if s.chars().count() <= MAX_SHOWN_CHARS {
        s.to_string()
    } else {
        format!("{}…(truncated)", truncate(s))
    }
}

/// Target file of the edit tools (`file_path` / `notebook_path`)
fn edit_target<'a>(tool: &str, input: &'a Value) -> Option<&'a str> {
    let key = match tool {
        "Edit" | "Write" | "MultiEdit" => "file_path",
        "NotebookEdit" => "notebook_path",
        _ => return None,
    };
    input.get(key).and_then(Value::as_str)
}

/// Is it an invisible character (same class as `HIDDEN` in web `lib/unicode.ts`): Unicode
/// `Default_Ignorable_Code_Point` (variation selectors, tag characters …), `Cf` (directional controls,
/// zero-width characters, BOM …), line/paragraph separator (`Zl`/`Zp`), filler letters that look blank
/// (U+2800, U+3164, U+115F, U+1160, U+FFA0), and control characters (`Cc`) other than `\n`/`\t`. The
/// web's exception for a single U+FE0F after an emoji does not exist here.
pub(crate) fn is_hidden_char(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c as u32,
            0x00AD | 0x034F | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x115F..=0x1160
            | 0x17B4..=0x17B5 | 0x180B..=0x180F | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0x2800 | 0x3164
            | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
}

/// Rejected edit path: empty, leading/trailing whitespace, a control or invisible format character,
/// starting with `~` (applied to both the raw and the resolved path)
fn bad_edit_path(raw: &str) -> bool {
    raw.is_empty() || raw != raw.trim() || raw.chars().any(|c| c.is_control() || is_hidden_char(c)) || raw.starts_with('~')
}

/// Simplifies the path lexically (relative to `base` if relative), then canonicalizes the longest
/// existing ancestor folder and appends the remaining parts (symlinks are resolved, files that don't
/// exist yet work too). Only a part that truly does not exist (`NotFound`) is skipped; an entry that
/// exists but can't be resolved (broken or looping symlink, access error), a path that goes above the
/// root and a non-UTF-8 result give `None` (fail-closed).
fn resolve_edit_path(base: &std::path::Path, raw: &str) -> Option<std::path::PathBuf> {
    let lexical = normalize(base, raw)?;
    let mut head = lexical;
    let mut rest: Vec<std::ffi::OsString> = vec![];
    loop {
        if let Ok(c) = std::fs::canonicalize(&head) {
            let out = rest.iter().rev().fold(c, |p, r| p.join(r));
            return out.to_str().is_some().then_some(out);
        }
        match std::fs::symlink_metadata(&head) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
        let (name, parent) = (head.file_name()?.to_os_string(), head.parent()?.to_path_buf());
        rest.push(name);
        head = parent;
    }
}

/// Is the resolved path inside the slot folder (canonical comparison; `false` without a slot)
fn inside_slot(slot_dir: Option<&std::path::Path>, resolved: &std::path::Path) -> bool {
    slot_dir.and_then(|d| std::fs::canonicalize(d).ok()).is_some_and(|d| resolved.starts_with(d))
}

/// Is the edit target one of the files SF copies into the slot (`workspace::SF_FILES`), by its name or by
/// where a link leads to. A file with such a path that the repository tracks belongs to the project and is
/// not one of them; if that cannot be read, it counts as SF's copy.
async fn is_sf_copy(project: &Project, slot: &str, slot_dir: &std::path::Path, raw: &str, resolved: &std::path::Path) -> bool {
    let Ok(root) = std::fs::canonicalize(slot_dir) else { return false };
    let lexical = normalize(slot_dir, raw);
    let named = lexical.as_deref().and_then(|p| p.strip_prefix(slot_dir).or_else(|_| p.strip_prefix(&root)).ok());
    let mut rels: Vec<&str> = [named, resolved.strip_prefix(&root).ok()].into_iter().flatten().filter_map(|p| p.to_str()).collect();
    // The file system may ignore case: `.claude/project.md` is the same file there
    let fold = crate::guardrails::paths::fold_case;
    rels.retain(|r| crate::workspace::SF_FILES.iter().any(|s| if s.ends_with('/') { fold(r).starts_with(&fold(s)) } else { fold(r) == fold(s) }));
    rels.dedup();
    if rels.is_empty() {
        return false;
    }
    let repos = verified_repos(project, slot).await;
    for rel in rels {
        let file = root.join(rel);
        // The innermost repo that holds the file
        let repo = repos.iter().filter_map(|t| Some((t, std::fs::canonicalize(&t.dir).ok()?))).filter(|(_, d)| file.starts_with(d)).max_by_key(|(_, d)| d.as_os_str().len());
        let tracked = match repo.as_ref().and_then(|(t, d)| Some((t, file.strip_prefix(d).ok()?.to_str()?))) {
            // The commit, not the index: an agent's `git add` does not make the copy a project file
            Some((t, path)) => {
                let args = ["--literal-pathspecs", "ls-tree", "--full-tree", "--name-only", "HEAD", "--", path].map(String::from);
                pinned_git(t, &args).await.is_some_and(|(code, out)| code == 0 && !out.is_empty())
            }
            None => false,
        };
        if !tracked {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
struct PromptInput {
    tool_name: String,
    #[serde(default)]
    input: Value,
}

/// If the connection drops while the request is waiting (agent died), the entry on the job is removed.
struct Pending {
    state: AppState,
    project_id: String,
    job_id: String,
    id: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.state.orch.perm_forget(&self.id);
        let (state, pid, jid, id) = (self.state.clone(), self.project_id.clone(), self.job_id.clone(), self.id.clone());
        tokio::spawn(async move {
            let _ = state.jobs.update(&pid, &jid, |j| j.permissions.retain(|p| p.id != id)).await;
        });
    }
}

/// One-time approval SF asks the user for on its own behalf (chain script in a tainted round): the
/// request is written to the job marked tainted (no "Always"), the decision is awaited for `minutes`
/// minutes (0: until answered). `None` if unanswered, the job is gone or the task is cancelled (the
/// request is removed).
pub(crate) async fn ask_user(s: &AppState, project_id: &str, job_id: &str, tool: &str, command: String, description: String, minutes: u32) -> Option<Decision> {
    let req = PermissionRequest {
        id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
        tool: tool.to_string(),
        command,
        description,
        prefix: None,
        created_at: Utc::now(),
        tainted: true,
        outside_slot: false,
    };
    let rx = s.orch.perm_register(&req.id);
    let shown = req.command.chars().take(120).collect::<String>();
    let added = s
        .jobs
        .update(project_id, job_id, |j| {
            j.permissions.push(req.clone());
            j.push_event(tr!("İzin istendi: {shown}", "Permission requested: {shown}"), EventTone::Warn);
        })
        .await
        .ok()
        .flatten();
    if added.is_none() {
        s.orch.perm_forget(&req.id);
        return None;
    }
    let _pending = Pending { state: s.clone(), project_id: project_id.to_string(), job_id: job_id.to_string(), id: req.id.clone() };
    let decision = match ask_wait(minutes) {
        Some(wait) => tokio::time::timeout(wait, rx).await.ok()?,
        None => rx.await,
    };
    decision.ok()
}

/// Tainted job: carries taint or has a tainted task (regardless of stage: Test and Done count too)
fn job_is_tainted(j: &crate::jobs::model::Job) -> bool {
    crate::guardrails::job_tainted(j)
}

/// Are the token's stage, chain node and fix round still the same as the job's (`TokenScope::for_job`)
pub(crate) fn scope_current(scope: &crate::agent_api::TokenScope, j: &Job) -> bool {
    use crate::jobs::model::Stage;
    scope.stage == j.stage && scope.node == j.chain_node.clone().filter(|_| j.stage == Stage::Chain) && scope.round == j.fix_rounds
}

/// Records an approval given by autonomous mode: in the job's list of approvals, as an event and as a note in
/// the chat. Without the record there is no approval.
async fn approved_automatically(s: &AppState, scope: &crate::agent_api::TokenScope, request: Option<&str>, command: &str) -> ApiResult<()> {
    let text = crate::autonomous::approved_text(command);
    let waiting = |j: &Job| request.is_none_or(|id| j.permissions.iter().any(|p| p.id == id));
    s.jobs
        .try_update(&scope.project_id, &scope.job_id, |j| {
            if !waiting(j) {
                return Err(ApiError::not_found("permission request"));
            }
            crate::approvals::add(&s.data_dir, &j.id, j.stage, command)?;
            j.permissions.retain(|p| Some(p.id.as_str()) != request);
            j.push_approval(text.clone());
            Ok(())
        })
        .await?
        .ok_or_else(|| ApiError::not_found("permission request"))??;
    crate::autonomous::note(s, &scope.job_id, vec![text]).await;
    Ok(())
}

/// `sf mcp permission` lands here; the response is in the `{behavior, …}` form Claude Code expects.
async fn prompt(State(s): State<AppState>, ctx: AgentCtx, Json(inp): Json<PromptInput>) -> ApiResult<Json<Value>> {
    let scope = &ctx.scope;
    let project = s.store.get(&scope.project_id).await.ok_or_else(|| ApiError::not_found("project"))?;
    let is_bash = inp.tool_name == "Bash";
    let command = inp.input.get("command").and_then(Value::as_str).unwrap_or("").trim().to_string();
    // Tainted round (Decision 2): the job carries taint and the stage is Development/Chain. Restrictions
    // specific to a tainted round apply only when `containTainted` is on (Decision 14); when off, the flow
    // is the same as a normal round.
    let job = s.jobs.get(&scope.project_id, &scope.job_id).await;
    // A request from a token whose scope no longer matches the job (old stage/node/round) counts as tainted
    // and the allow list is not used (always asked; only read-only git rewritten to the safe form passes)
    let stale = job.as_ref().is_some_and(|j| !scope_current(scope, j));
    let tainted = stale || (project.pipeline.guardrails.contain_tainted && job.as_ref().is_some_and(job_is_tainted));
    let extra = job.as_ref().map(|j| node_commands(&project, j, scope)).unwrap_or_default();
    let slot = scope.slot.clone().or_else(|| job.as_ref().and_then(|j| j.slot.clone()));
    let slot_dir = slot.as_deref().map(|s| project.slots.slot_path(&project, s));
    // Edit tools: the target path is resolved and shown first, in full; marked if outside the slot
    let edit_raw = edit_target(&inp.tool_name, &inp.input).map(str::to_string);
    let edit_base = slot_dir.clone().unwrap_or_else(|| std::path::PathBuf::from(&project.path));
    let edit_path = match &edit_raw {
        Some(raw) if bad_edit_path(raw) => {
            return Ok(Json(deny("This file path is not accepted (leading/trailing whitespace, control characters or `~`). Use a plain absolute path inside your working directory.")));
        }
        Some(raw) => match resolve_edit_path(&edit_base, raw) {
            // The resolved path (symlink target) goes through the same character check
            Some(p) if p.to_str().is_some_and(bad_edit_path) => {
                return Ok(Json(deny("This file path resolves to a name with control or invisible characters. Use a plain path inside your working directory.")));
            }
            Some(p) => Some(p),
            // Unresolvable path (broken/looping link, access error): the target can't be shown, denied without asking
            None => return Ok(Json(deny("This file path cannot be resolved (broken or looping symlink, or no access). Use a plain path inside your working directory."))),
        },
        None => None,
    };
    let outside_slot = edit_path.as_ref().is_some_and(|p| !inside_slot(slot_dir.as_deref(), p));
    // In a tainted job (with restriction on) an edit outside the slot is denied without asking
    if outside_slot && project.pipeline.guardrails.contain_tainted && job.as_ref().is_some_and(job_is_tainted) {
        return Ok(Json(deny(
            "Editing files outside the slot worktree is not allowed in a round opened by external feedback. Only change files inside your working directory.",
        )));
    }
    // SF's own files in the slot are copies: an edit would be lost with the slot, so the user is not asked
    if let (Some(raw), Some(resolved), Some(slot), Some(dir)) = (&edit_raw, &edit_path, &slot, &slot_dir)
        && is_sf_copy(&project, slot, dir, raw, resolved).await
    {
        return Ok(Json(deny(
            "This file is a read-only copy that Software Factory keeps up to date outside the job. An edit here would be lost. Leave it as it is and go on with your task.",
        )));
    }
    if is_bash {
        let first = command.split_whitespace().next().unwrap_or("");
        // Package command check only in a tainted round; a relative program against the base in every round
        // (in a normal round only a tracked program)
        let program = pinned_program(&project, first);
        let checked = program || (tainted && needs_pm_check(first));
        let repos = match &slot {
            Some(slot) if first == "git" || checked => verified_repos(&project, slot).await,
            _ => vec![],
        };
        // Package commands are pinned to the verified repo at the slot root (subfolder: via the path option)
        let root_repo = repos.iter().find(|r| Some(r.dir.as_path()) == slot_dir.as_deref());
        let pm = match (&job, root_repo) {
            (Some(j), Some(r)) if checked => Some(pm_state(j, r, tainted, program.then_some(first), tainted).await),
            // In a normal round, if the repo at the slot root could not be verified (`.git` exists but it is not an
            // SF worktree), whether a relative program is tracked can't be known: fail-closed
            _ if checked && !tainted && slot_dir.as_ref().is_some_and(|d| std::fs::symlink_metadata(d.join(".git")).is_ok()) => {
                Some(PmState { dir: slot_dir.clone().unwrap_or_default(), program_tracked: true, ..Default::default() })
            }
            _ => None,
        };
        let ctx = AutoCtx { project: &project, extra: &extra, tainted, slot_dir: slot_dir.as_deref(), repos: &repos, pm: pm.as_ref() };
        // In a tainted round the allow list (project/node commands) applies only while build files match the
        // base; read-only git is not affected since it is rewritten to the safe form
        if let Some(run) = approve(&ctx, &command)
            && (read_only_git(&ctx, &command).is_some()
                || (!stale
                    && match &job {
                        Some(j) => crate::guardrails::exec_allowed(&project, j, slot.as_deref()).await == crate::guardrails::ExecGate::Allow,
                        None => true,
                    }))
        {
            let mut input = inp.input.clone();
            input["command"] = Value::String(run);
            return Ok(Json(allow(&input)));
        }
    }
    let shown_edit = |p: &std::path::Path| {
        let mut rest = inp.input.clone();
        if let Some(o) = rest.as_object_mut() {
            o.remove("file_path");
            o.remove("notebook_path");
        }
        // Path goes first and is never truncated; the content preview is truncated separately
        let marker = if outside_slot { "OUTSIDE SLOT: " } else { "" };
        format!("{marker}{}\n{}", p.display(), truncate_marked(&rest.to_string()))
    };
    // The tool runs with the path that was judged. It may have changed in the meantime: it is resolved again,
    // and denied if it differs or moved from inside the slot to outside.
    let grant = |run: Option<String>| match (&edit_path, &edit_raw) {
        (Some(shown), Some(raw)) => {
            let now = resolve_edit_path(&edit_base, raw);
            if now.as_ref() != Some(shown) || (!outside_slot && !now.as_ref().is_some_and(|p| inside_slot(slot_dir.as_deref(), p))) {
                return deny("The file path resolved differently after the user's decision (a symlink or folder changed). The edit was not allowed; do not retry it this way.");
            }
            let mut input = inp.input.clone();
            let key = if inp.tool_name == "NotebookEdit" { "notebook_path" } else { "file_path" };
            match shown.to_str() {
                Some(p) => {
                    input[key] = Value::String(p.to_string());
                    allow(&input)
                }
                None => deny("This file path is not valid UTF-8."),
            }
        }
        _ => {
            let mut input = inp.input.clone();
            if let Some(run) = run {
                input["command"] = Value::String(run);
            }
            allow(&input)
        }
    };
    // Autonomous mode answers at the point where the user would be asked. Subscribed first, so that a switch
    // between this check and the wait below is not missed.
    let mut changes = s.store.events.subscribe();
    let auto = crate::autonomous::Request { tool: &inp.tool_name, input: &inp.input, edit: edit_path.as_deref(), slot: slot.as_deref() };
    let too_long = edit_path.is_none() && inp.input.to_string().chars().count() > MAX_COMMAND_CHARS;
    let to_run = |a: crate::autonomous::Approval| match a {
        crate::autonomous::Approval::Command(run) => Some(run),
        crate::autonomous::Approval::Edit => None,
    };
    if !stale
        && !outside_slot
        && !too_long
        && let Some(a) = crate::autonomous::approves(&s, scope, &auto).await
    {
        approved_automatically(&s, scope, None, edit_path.as_deref().map(shown_edit).as_deref().unwrap_or(&command)).await?;
        return Ok(Json(grant(to_run(a))));
    }
    // Nothing may be approved that was not shown: the text is never cut, a longer one is not asked at all
    let full = if is_bash { command.clone() } else { inp.input.to_string() };
    if edit_path.is_none() && full.chars().count() > MAX_COMMAND_CHARS {
        return Ok(Json(deny("This command is too long for the user to review. Split it into shorter commands, or write the long part to a file first.")));
    }
    let req = PermissionRequest {
        id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
        tool: inp.tool_name.clone(),
        command: match &edit_path {
            Some(p) => shown_edit(p),
            None => full,
        },
        description: truncate(inp.input.get("description").and_then(Value::as_str).unwrap_or("")),
        // No permanent permission for a program with an absolute path into a slot worktree, nor for any command
        // in a tainted round; "always" is not shown if the prefix is already in the list (adding it again
        // changes nothing)
        prefix: if is_bash && !tainted {
            prefix_of(&command).filter(|p| !in_slot_worktrees(&project, p) && !project.slots.agent_command_list().contains(&p.as_str()) && !extra.iter().any(|e| e.trim() == p))
        } else {
            None
        },
        created_at: Utc::now(),
        tainted,
        outside_slot,
    };
    let rx = s.orch.perm_register(&req.id);
    let shown = req.command.chars().take(120).collect::<String>();
    let added = s
        .jobs
        .update(&scope.project_id, &scope.job_id, |j| {
            j.permissions.push(req.clone());
            j.push_event(tr!("İzin istendi: {shown}", "Permission requested: {shown}"), EventTone::Warn);
        })
        .await
        ?;
    if added.is_none() {
        s.orch.perm_forget(&req.id);
        return Err(ApiError::not_found("job"));
    }
    let _pending = Pending { state: s.clone(), project_id: scope.project_id.clone(), job_id: scope.job_id.clone(), id: req.id.clone() };
    // The user's decision, or autonomous mode being switched on while the request waits (then `run` is the
    // command in the form that mode allows)
    let mut run = None;
    let decided = async {
        let mut rx = rx;
        loop {
            tokio::select! {
                biased;
                d = &mut rx => return d,
                ev = changes.recv() => {
                    use tokio::sync::broadcast::error::RecvError;
                    let look = match ev {
                        Ok(p) => p.id == scope.project_id && p.pipeline.autonomous,
                        Err(RecvError::Lagged(_)) => true,
                        Err(RecvError::Closed) => return rx.await,
                    };
                    if look
                        && !stale
                        && !outside_slot
                        && let Some(a) = crate::autonomous::approves(&s, scope, &auto).await
                    {
                        // The user may have decided in this moment: then that counts
                        if let Ok(d) = rx.try_recv() {
                            return Ok(d);
                        }
                        // Fails if the user's decision has just taken the request off the job: it arrives on `rx`
                        if approved_automatically(&s, scope, Some(&req.id), &req.command).await.is_ok() {
                            run = to_run(a);
                            return Ok(Decision::Once);
                        }
                    }
                }
            }
        }
    };
    let decision = tokio::time::timeout(perm_wait(project.pipeline.question_wait_minutes), decided).await;
    let out = match decision {
        Ok(Ok(Decision::Once | Decision::Always)) => grant(run),
        Ok(Ok(Decision::Deny)) => deny("The user denied this command. Do not retry it. Find another way, or use `ask` / `block` if you cannot continue without it."),
        _ => deny("The user did not answer the permission request in time. Use `ask` or `block` if you cannot continue without this command."),
    };
    Ok(Json(out))
}

#[derive(Deserialize)]
struct DecideInput {
    id: String,
    decision: Decision,
}

/// The user's decision: passed to the waiting agent; "always" adds the prefix to the project.
async fn decide(
    _human: crate::human::HumanOnly,
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(input): Json<DecideInput>,
) -> ApiResult<Json<Job>> {
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(|| ApiError::not_found(tr!("İş bulunamadı", "Job not found")))?;
    let req = job
        .permissions
        .iter()
        .find(|p| p.id == input.id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(tr!("İzin isteği bulunamadı (süresi dolmuş olabilir)", "Permission request not found (it may have expired)")))?;
    if input.decision == Decision::Always && req.tainted {
        return Err(ApiError::invalid(err_tr!(
            "Dış geri bildirimle açılan turda kalıcı izin verilemez",
            "Permanent permission cannot be granted in a round opened by external feedback"
        )));
    }
    if input.decision == Decision::Always {
        let project = s.store.get(&id).await.ok_or_else(|| ApiError::not_found("project"))?;
        let prefix = req
            .prefix
            .clone()
            .filter(|p| !in_slot_worktrees(&project, p))
            .ok_or_else(|| ApiError::invalid(tr!("Bu komut için kalıcı izin verilemez", "This command cannot be allowed permanently")))?;
        let mut slots = project.slots.clone();
        if !slots.agent_command_list().contains(&prefix.as_str()) {
            slots.agent_commands = format!("{}\n{prefix}", slots.agent_commands).trim().to_string();
        }
        let slots = slots.validate()?;
        s.store.update(&id, |p| p.slots = slots).await?;
    }
    let shown = req.command.chars().take(120).collect::<String>();
    let (text, tone) = match input.decision {
        Decision::Once => (tr!("İzin verildi: {shown}", "Allowed: {shown}"), EventTone::Info),
        Decision::Always => (
            tr!("Her zaman izin verildi: {}", "Always allowed: {}", req.prefix.as_deref().unwrap_or("")),
            EventTone::Info,
        ),
        Decision::Deny => (tr!("İzin reddedildi: {shown}", "Denied: {shown}"), EventTone::Warn),
    };
    let job = s
        .jobs
        .update(&id, &job_id, |j| {
            j.permissions.retain(|p| p.id != req.id);
            j.push_event(text, tone);
        })
        .await
        ?
        .map(|(j, _)| j)
        .unwrap_or(job);
    s.orch.perm_resolve(&req.id, input.decision);
    Ok(Json(job))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perm_wait_caps_and_zero() {
        assert_eq!(perm_wait(1), Duration::from_secs(60));
        assert_eq!(perm_wait(30), Duration::from_secs(30 * 60));
        assert_eq!(perm_wait(240), Duration::from_secs(55 * 60));
        // 0 (no limit) waits up to the cap because of the MCP timeout, does not expire right away
        assert_eq!(perm_wait(0), Duration::from_secs(55 * 60));
        // SF's own approval (not over MCP): 0 is no limit, others use the same cap
        assert_eq!(ask_wait(0), None);
        assert_eq!(ask_wait(30), Some(Duration::from_secs(30 * 60)));
        assert_eq!(ask_wait(240), Some(Duration::from_secs(55 * 60)));
    }

    #[tokio::test]
    async fn ask_user_with_zero_wait_waits_until_answered() {
        let h = crate::agent::testutil::harness_with("ask", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |_| {}).await.unwrap();
        let s = h.state.clone();
        let jid = job.id.clone();
        let task = tokio::spawn(async move { ask_user(&s, "p1", &jid, "Script", "make check".into(), String::new(), 0).await });
        let mut id = None;
        for _ in 0..100 {
            id = h.state.jobs.get("p1", &job.id).await.unwrap().permissions.first().map(|p| p.id.clone());
            if id.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let id = id.expect("the request is stored on the job");
        // keeps waiting as long as no answer arrives
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished());
        assert!(h.state.orch.perm_resolve(&id, Decision::Once));
        assert!(matches!(task.await.unwrap(), Some(Decision::Once)));
        assert!(h.state.jobs.get("p1", &job.id).await.unwrap().permissions.is_empty(), "the request is cleared");
    }

    #[test]
    fn read_small_is_bounded_and_safe() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(read_small(&d.path().join("HEAD"), GIT_META_CAP).unwrap(), "ref: refs/heads/main\n");
        std::fs::write(d.path().join("big"), vec![b'a'; 5000]).unwrap();
        assert!(read_small(&d.path().join("big"), GIT_META_CAP).is_err(), "over the cap");
        std::os::unix::fs::symlink(d.path().join("HEAD"), d.path().join("link")).unwrap();
        assert!(read_small(&d.path().join("link"), GIT_META_CAP).is_err(), "symlink not followed");
        assert!(std::process::Command::new("mkfifo").arg(d.path().join("fifo")).status().unwrap().success());
        assert!(read_small(&d.path().join("fifo"), GIT_META_CAP).is_err(), "fifo not read");
        std::fs::write(d.path().join("bin"), [0xffu8, 0xfe]).unwrap();
        assert!(read_small(&d.path().join("bin"), GIT_META_CAP).is_err(), "non-UTF-8");
        std::fs::create_dir(d.path().join("dir")).unwrap();
        assert!(read_small(&d.path().join("dir"), GIT_META_CAP).is_err(), "directory");
    }

    #[test]
    fn hidden_chars_match_the_web_class() {
        for c in ['\u{00AD}', '\u{034F}', '\u{061C}', '\u{115F}', '\u{1160}', '\u{17B4}', '\u{180B}', '\u{200B}', '\u{200D}', '\u{202E}', '\u{2028}', '\u{2029}', '\u{2066}', '\u{2800}', '\u{3164}', '\u{FE0F}', '\u{FEFF}', '\u{FFA0}', '\u{FFF9}', '\u{1D173}', '\u{E0001}', '\u{E0100}', '\u{0}', '\u{7}', '\r', '\u{7F}', '\u{85}'] {
            assert!(is_hidden_char(c), "{:04X}", c as u32);
        }
        for c in ['a', 'ş', ' ', '\n', '\t', '❤', '\u{20E3}', '\u{00A0}'] {
            assert!(!is_hidden_char(c), "{:04X}", c as u32);
        }
    }

    /// Repo folder for package command tests (`<temp>/a b`): package.json at the root (given scripts),
    /// Cargo.toml, Makefile, composer.json, go.mod, pom.xml, build.gradle; `web/package.json` (script: build),
    /// `server/Cargo.toml`, `sub/Makefile`, empty `docs/`, a `link` symlink pointing to `web`
    pub(crate) fn repo_fixture(scripts: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("a b");
        for sub in ["web", "server", "sub", "docs"] {
            std::fs::create_dir_all(r.join(sub)).unwrap();
        }
        let names: Vec<String> = scripts.iter().map(|n| format!("\"{n}\":\"x\"")).collect();
        std::fs::write(r.join("package.json"), format!("{{\"scripts\":{{{}}}}}", names.join(","))).unwrap();
        for f in ["Cargo.toml", "Makefile", "composer.json", "go.mod", "pom.xml", "build.gradle", "server/Cargo.toml", "sub/Makefile"] {
            std::fs::write(r.join(f), "x").unwrap();
        }
        std::fs::write(r.join("web/package.json"), r#"{"scripts":{"build":"x"}}"#).unwrap();
        std::os::unix::fs::symlink("web", r.join("link")).unwrap();
        d
    }

    /// Auto-approval with the old signature: `repo` is the slot folder and the only verified repo; for
    /// package commands a folder with unchanged control files (scripts: build, lint, test)
    fn allowed(project: &Project, extra: &[String], cmd: &str, tainted: bool, repo: Option<&std::path::Path>) -> bool {
        static FIXTURE: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        let fx = FIXTURE.get_or_init(|| repo_fixture(&["build", "lint", "test"]));
        static PM: std::sync::OnceLock<PmState> = std::sync::OnceLock::new();
        let pm = PM.get_or_init(|| clean_state(&fx.path().join("a b")));
        let repos: Vec<GitTarget> = repo.map(|r| GitTarget { dir: r.to_path_buf(), git_dir: r.join(".git"), drivers: vec![] }).into_iter().collect();
        approve(&AutoCtx { project, extra, tainted, slot_dir: repo, repos: &repos, pm: Some(pm) }, cmd).is_some()
    }

    #[test]
    fn prefixes_and_matching() {
        assert_eq!(prefix_of("vendor/bin/sail composer require x").as_deref(), Some("vendor/bin/sail"));
        assert_eq!(prefix_of("npm ci"), Some("npm ci".into()));
        assert_eq!(prefix_of("cd x && npm ci"), None);
        assert_eq!(prefix_of("FOO=1 npm ci"), None);
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "vendor/bin/sail\nphp artisan".into();
        assert!(allowed(&p, &[], "vendor/bin/sail composer require laravel/sanctum", false, None));
        assert!(!allowed(&p, &[], "php artisan migrate", false, None), "legacy never-allowed entry is inert");
        assert!(!allowed(&p, &[], "php -r 'x'", false, None));
        assert!(!allowed(&p, &[], "vendor/bin/sailx up", false, None));
        assert!(!allowed(&p, &[], "vendor/bin/sail up && rm -rf /", false, None));
        for evil in ["vendor/bin/sail up & rm -rf ~", "vendor/bin/sail $(id)", "vendor/bin/sail ${HOME}", "vendor/bin/sail up\rrm x", "vendor/bin/sail 'a;b'", "vendor/bin/sail a\\nb"] {
            assert!(!allowed(&p, &[], evil, false, None), "{evil:?}");
            assert_eq!(prefix_of(evil), None, "{evil:?}");
        }
        assert!(allowed(&p, &[], "vendor/bin/sail artisan vendor:publish", false, None));
        assert!(!allowed(&p, &[], "vendor/bin/sail artisan vendor:publish --tag=sanctum-migrations", false, None), "unknown option asks");
        assert!(!allowed(&p, &[], "npm test --watch", false, None), "unknown npm option asks");
        for interp in ["bash -c x", "python3 x.py", "/usr/bin/node x.js", "npx foo", "rm x"] {
            assert_eq!(prefix_of(interp), None, "{interp}");
        }
    }

    #[test]
    fn never_allowed_hardening() {
        for bad in [
            "FOO=1 bash", "BASH", "python3.12 x.py", "node20 x.js", "/usr/local/bin/Python3", "npm exec foo", "npm x foo", "yarn dlx x",
            "pnpm dlx x", "pnpm exec x", "bunx x", "sf approve SF-1", "nohup make", "timeout 5 make", "find . -delete", "git push",
            "docker run x", "awk x", "ssh host", "a;b", "", "python3-intel64 x.py", "/Library/Frameworks/python3.12-intel64 x", "pypy3 x",
            "nodejs x", "gsed -i x", "gfind . -delete", "gxargs x", "gtimeout 5 x", "genv x", "gnice x", "gstdbuf x", "gtime x", "mawk x", "nawk x",
            "tar -I x", "vim -S x", "nvim x", "vi x", "sqlite3 db", "psql -f x", "gdb x", "lldb x", "expect x", "arch -x86_64 x", "caffeinate x",
            "xcrun x", "sandbox-exec x", "chroot / x", "doas x", "tmux new x", "screen x", "at now", "crontab x", "launchctl load x",
        ] {
            assert!(never_allowed(bad), "{bad:?}");
            assert_eq!(prefix_of(bad), None, "{bad:?}");
        }
        for ok in ["make build", "npm ci", "npm", "composer install", "vendor/bin/sail up", "yarn add x", "pnpm install", "cargo test", "vendor/bin/php-cs-fixer fix"] {
            assert!(!never_allowed(ok), "{ok:?}");
        }
        assert!(is_sf("sf") && is_sf("/opt/bin/sf jobs") && !is_sf("sfx"));
    }

    #[test]
    fn allowed_entries_at_runtime() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        // old (now banned) entries: git and php artisan; clean: npm; sf never
        p.slots.agent_commands = "git\nphp artisan\nnpm\nsf".into();
        assert!(!allowed(&p, &[], "git status --short", false, None) && !allowed(&p, &[], "git push", false, None), "legacy git entry never matches: read-only git only");
        assert!(!allowed(&p, &[], "php artisan migrate", false, None), "legacy never-allowed entry is inert in normal rounds too");
        assert!(!allowed(&p, &[], "git status --short", true, None), "tainted round: legacy never-allowed entry is skipped");
        assert!(!allowed(&p, &[], "php artisan migrate", true, None));
        assert!(allowed(&p, &[], "npm test", true, None));
        assert!(!allowed(&p, &[], "npm ci", true, None), "installs always ask in tainted rounds");
        assert!(!allowed(&p, &[], "npm exec evil", false, None), "clean prefix does not extend to a package runner");
        assert!(!allowed(&p, &[], "sf approve SF-1", false, None), "sf is never auto-allowed for job agents");
        // old wrapper entries cannot run sf
        p.slots.agent_commands = "timeout\nnice\nfind".into();
        assert!(!allowed(&p, &[], "timeout 60 make", false, None), "legacy wrapper entry is inert");
        for c in ["timeout 60 sf approve SF-1", "nice sf move SF-1 done", "find . -maxdepth 0 -exec sf approve SF-1 +", "nice /usr/local/bin/sf jobs"] {
            assert!(!allowed(&p, &[], c, false, None), "{c}");
            assert_eq!(prefix_of(c), None, "{c}");
        }
    }

    #[test]
    fn package_managers_use_a_subcommand_allowlist() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "npm\nyarn\ncargo\npip\ngo\nmvn\ngradle\nbun\npnpm".into();
        // tainted round: subcommand allow list
        let ok = |c: &str| allowed(&p, &[], c, true, None);
        for c in [
            "npm test", "npm run build", "npm run lint src", "yarn run build", "pnpm run lint", "cargo build", "cargo test my_test", "npm --prefix . test",
            "go mod tidy", "go test ./...", "mvn package", "mvn clean verify", "gradle build check", "bun test",
        ] {
            assert!(ok(c), "{c}");
        }
        for c in [
            "npm exec foo", "npm --prefix . exec foo", "npm x foo", "yarn dlx x", "npm create vite", "npm init x", "npm run ./x.sh",
            "npm run --foo", "npm run", "npm rebuild", "npm install-test", "pip install x", "go run .", "go mod edit", "cargo run", "cargo install x", "mvn exec:java",
            "pnpx x", "uvx x", "busybox sh",
            // option word, positional install, undefined script, plugin goal
            "mvn package exec:java", "gradle build publish", "npm --script-shell=x test", "cargo build --config x", "go test -exec x", "npm install evil",
            "npm i left-pad", "yarn run notascript", "bun test --preload x", "cargo test -- --nocapture", "yarn build", "go mod tidy x",
        ] {
            assert!(!ok(c), "{c}");
        }
        // in a tainted round installs are always asked, test/build is not
        for c in ["npm ci", "npm install", "yarn install", "pnpm i", "bun install", "go mod download"] {
            assert!(!allowed(&p, &[], c, true, None), "{c}");
        }
        assert!(allowed(&p, &[], "npm test", true, None) && allowed(&p, &[], "npm run build", true, None));
        // normal round: entries match by prefix as before the guardrails (installs, extra packages, options
        // included)
        for c in ["npm install lodash", "npm ci", "npm i left-pad", "cargo add serde", "cargo run", "yarn build", "go run .", "pip install x", "npm --prefix web test"] {
            assert!(allowed(&p, &[], c, false, None), "{c}");
        }
        // ...but never package runners or sf
        for c in ["npm exec foo", "npm x foo", "yarn dlx x", "pnpm dlx x", "npm --prefix . exec foo", "npm --prefix=. x foo", "uvx x", "pnpx x"] {
            assert!(!allowed(&p, &[], c, false, None), "{c}");
        }
        assert!(!allowed(&p, &[], "make deploy", false, None));
        assert!(!allowed(&p, &["sf".into()], "sf jobs", false, None));
        // "always": program + subcommand for package managers; with the script name for run
        assert_eq!(prefix_of("npm test src").as_deref(), Some("npm test"));
        assert_eq!(prefix_of("npm test --watch"), None);
        assert_eq!(prefix_of("npm run build").as_deref(), Some("npm run build"));
        assert_eq!(prefix_of("mvn clean package").as_deref(), Some("mvn clean"));
        assert_eq!(prefix_of("go mod tidy").as_deref(), Some("go mod tidy"));
        assert_eq!(prefix_of("npm exec x"), None);
        assert_eq!(prefix_of("npm install evil"), None);
        assert_eq!(prefix_of("pip install x"), None);
        assert_eq!(prefix_of("make build").as_deref(), Some("make"));
        assert_eq!(prefix_of("npm --prefix web test src").as_deref(), Some("npm test"), "path option is not part of the prefix");
        // a saved "npm run build" only opens that script
        p.slots.agent_commands = "npm test\nnpm run build".into();
        for tainted in [false, true] {
            assert!(allowed(&p, &[], "npm test", tainted, None) && !allowed(&p, &[], "npm ci", tainted, None));
            assert!(allowed(&p, &[], "npm run build", tainted, None) && !allowed(&p, &[], "npm run lint", tainted, None));
        }
    }

    #[test]
    fn package_entries_that_never_auto_approve_are_flagged() {
        for e in ["uv run pytest", "bun run build x/y", "yarn build", "pnpm lint", "npm publish", "cargo publish", "go generate", "dotnet run", "composer require x", "pip", "npm --prefix x"] {
            assert!(never_auto_entry(e), "{e}");
        }
        for e in ["npm", "npm run", "npm run build", "npm test", "go mod", "cargo test", "make deploy", "vendor/bin/sail", "mvn package", "npm install"] {
            assert!(!never_auto_entry(e), "{e}");
        }
    }

    #[test]
    fn node_commands_only_for_the_current_node_session() {
        use crate::jobs::chain::{ChainNode, NodeKind, Target};
        use crate::jobs::model::Stage;
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.pipeline.chain = vec![ChainNode { id: "n1".into(), name: "n".into(), kind: NodeKind::Prompt { prompt: "x".into(), model: None, effort: None, allowed_commands: vec!["make deploy".into()] }, on_pass: Target::Next, on_fail: Target::Stop }];
        let mut j = Job::new("p1", "SF-1".into());
        j.stage = Stage::Chain;
        j.chain_node = Some("n1".into());
        j.fix_rounds = 2;
        let scope = |stage, node: Option<&str>, round| crate::agent_api::TokenScope { project_id: "p1".into(), job_id: j.id.clone(), slot: None, stage, node: node.map(str::to_string), round, memory: false, session: "s".into() };
        assert_eq!(node_commands(&p, &j, &scope(Stage::Chain, Some("n1"), 2)), vec!["make deploy".to_string()]);
        assert!(node_commands(&p, &j, &scope(Stage::Chain, Some("n1"), 1)).is_empty(), "old round");
        assert!(node_commands(&p, &j, &scope(Stage::Chain, Some("other"), 2)).is_empty());
        assert!(node_commands(&p, &j, &scope(Stage::Development, None, 2)).is_empty());
    }

    #[test]
    fn files_that_may_hold_secrets() {
        for p in [".env", "web/.env.local", "prod.env", ".ENV", "certs/server.pem", "a/id_rsa", "id_ed25519.pub", ".git/config", ".git", "x/.ssh/known_hosts", ".npmrc", "config/secrets.yml", "credentials", "api-token.txt", "db_password.json", "infra/prod.tfvars", ".claude/settings.local.json"] {
            assert!(may_hold_secrets(p), "{p}");
        }
        for p in ["src/env.ts", "src/token.rs", "web/src/secrets.ts", "README.md", ".gitignore", "package.json", "tests/password_test.go", "docs/environment.md"] {
            assert!(!may_hold_secrets(p), "{p}");
        }
    }

    /// The request is answered at once with the command that runs, or it reaches the user (`None`)
    async fn free(app: &axum::Router, s: &AppState, jid: &str, token: &str, cmd: &str) -> Option<String> {
        match edit_request(app, s, jid, token, "Bash", json!({ "command": cmd })).await {
            Err(v) => {
                assert_eq!(v["behavior"], "allow", "{cmd}: {v}");
                Some(v["updatedInput"]["command"].as_str().unwrap().to_string())
            }
            Ok(_) => None,
        }
    }

    #[tokio::test]
    async fn reading_commands_run_without_asking_in_a_normal_round() {
        let (app, s, d, jid, token, wt) = tainted_dev(true).await;
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("src/a.txt"), "one\ntwo\n").unwrap();
        for f in [".env", "secrets.yml"] {
            std::fs::write(wt.join(f), "K=v").unwrap();
        }
        std::fs::write(d.path().join("outside.txt"), "x").unwrap();
        std::os::unix::fs::symlink(d.path().join("outside.txt"), wt.join("link")).unwrap();
        std::os::unix::fs::symlink(d.path(), wt.join("dirlink")).unwrap();
        std::os::unix::fs::symlink(wt.join(".env"), wt.join("harmless.txt")).unwrap();
        let free_cmds = [
            "ls", "ls -la", "ls -la src", "cat src/a.txt", "cat -n src/a.txt package.json", "head -n 5 src/a.txt", "head -20 src/a.txt", "tail -n +2 src/a.txt", "wc -l src/a.txt", "pwd", "cat src/../src/a.txt",
            "git check-ignore -v .env", "git ls-files", "git ls-files --others --exclude-standard src", "git show HEAD:package.json", "git rev-parse HEAD", "git rev-parse --abbrev-ref HEAD", "git branch --show-current", "git status --short",
        ];
        // tainted round: as before, only status, diff and log
        for c in free_cmds {
            assert_eq!(free(&app, &s, &jid, &token, c).await.is_some(), c.starts_with("git status"), "tainted: {c}");
        }
        s.jobs.update("p1", &jid, |j| j.taint = None).await.unwrap();
        for c in free_cmds {
            let run = free(&app, &s, &jid, &token, c).await.unwrap_or_else(|| panic!("asked: {c}"));
            // what was approved also works
            let out = std::process::Command::new("sh").args(["-c", &run]).current_dir(&wt).output().unwrap();
            assert!(out.status.success() || c.contains("check-ignore"), "{c} -> {run}: {}", String::from_utf8_lossy(&out.stderr));
        }
        // the paths are resolved, so the folder the shell is in does not matter
        let real = std::fs::canonicalize(wt.join("src/a.txt")).unwrap();
        assert_eq!(free(&app, &s, &jid, &token, "cat src/a.txt").await.unwrap(), format!("cat {}", real.display()));
        let main = d.path().join("repo/package.json").display().to_string();
        for c in [
            // secrets, by name, through a link and in git
            "cat .env", "head -1 .env", "cat secrets.yml", "cat .git", "cat harmless.txt", "git show HEAD:.env", "git show HEAD:config/secrets.yml", "git show HEAD -- .env",
            // outside the slot
            "cat link", "ls dirlink", "cat dirlink/outside.txt", "cat ../../package.json", "cat /etc/hosts", "ls /", "ls ..", "ls ~", &format!("cat {main}"), "git show HEAD:../x", "git ls-files ../..", "git -C .. show HEAD",
            // options that follow links, wait, write or run something, or are not known
            "ls -L src", "ls --hyperlink src", "tail -f src/a.txt", "cat", "wc", "cat -", "cat src", "cat missing.txt", "wc --files0-from=src/a.txt", "git show --output=x HEAD", "git show --ext-diff HEAD", "git show --textconv HEAD", "git show --show-signature HEAD",
            "git show", "git show HEAD", "git show --stat HEAD", "git show HEAD -- package.json", "git show HEAD:package.json HEAD", "git show -p HEAD:package.json", "git show HEAD:", "git show HEAD:./", "git show :package.json", "git show HEAD:src/../.env",
            "git branch", "git branch new", "git branch --show-current x", "git branch -D main", "git ls-files --with-tree=x", "git ls-files -X x", "git rev-parse --parseopt", "git rev-parse --git-path hooks", "git check-ignore --stdin",
            // not a simple command, or another program
            "cat src/a.txt | sh", "cat src/a.txt > b", "cat $(ls)", "ls; rm x", "ls && ls", "cat src/*", "cat 'src/a.txt'", "/bin/cat src/a.txt", "./ls", "less src/a.txt", "FOO=1 ls",
        ] {
            assert!(free(&app, &s, &jid, &token, c).await.is_none(), "{c}");
        }
    }

    #[tokio::test]
    async fn autonomous_mode_approves_once_and_leaves_the_rest_to_the_user() {
        let (app, s, d, jid, token, wt) = tainted_dev(false).await;
        let autonomous = async |on: bool| s.store.update("p1", |p| p.pipeline.autonomous = on).await.unwrap();
        let bash = async |cmd: &str| edit_request(&app, &s, &jid, &token, "Bash", json!({ "command": cmd })).await;
        let edit = async |path: String| edit_request(&app, &s, &jid, &token, "Edit", json!({ "file_path": path, "old_string": "a", "new_string": "b" })).await;
        s.jobs.update("p1", &jid, |j| j.taint = None).await.unwrap();
        std::fs::create_dir_all(wt.join("web")).unwrap();
        assert!(bash("cd web && npm test").await.is_ok(), "asked while it is off");
        autonomous(true).await;
        let v = bash("cd web && npm test").await.unwrap_err();
        // runs from the slot folder, wherever an earlier call left the shell
        let run = v["updatedInput"]["command"].as_str().unwrap();
        let canon = std::fs::canonicalize(&wt).unwrap();
        assert!(v["behavior"] == "allow" && run.contains(&format!("; cd {} && (", canon.display())) && run.ends_with("cd web && npm test)"), "{v}");
        for c in ["cd web", "cd web; git push"] {
            assert!(bash(c).await.is_ok(), "{c}");
        }
        assert!(edit(wt.join("web/a.ts").display().to_string()).await.is_err());
        // on the record and in the chat, and nothing was added to the allowed commands
        let (j, p) = (s.jobs.get("p1", &jid).await.unwrap(), s.store.get("p1").await.unwrap());
        assert!(j.events.iter().any(|e| e.text.contains("cd web && npm test")) && j.permissions.is_empty());
        assert!(s.transcripts.read(&jid, 50).await.iter().any(|i| serde_json::to_string(i).unwrap().contains("cd web && npm test")));
        assert_eq!(p.slots.agent_commands, "npm\npytest");
        // the whole list, one by one
        let (_, list) = crate::jobs::routes::tests::call(&app, "GET", &format!("/api/projects/p1/jobs/{jid}/approvals"), None).await;
        let list = list.as_array().unwrap();
        assert_eq!((list.len(), j.auto_approvals), (2, 2));
        assert_eq!((&list[0]["command"], &list[0]["stage"]), (&json!("cd web && npm test"), &json!("development")));
        // still the user's: risky commands, edits of control files and outside the slot, other tools, no sandbox
        for c in ["sudo ls", "curl http://localhost", "rm -rf ../x", "git push --force", "frobnicate"] {
            assert!(bash(c).await.is_ok(), "{c}");
        }
        for f in [wt.join("package.json"), wt.join("web/Makefile"), wt.join(".mcp.json"), wt.join(".husky/pre-push"), wt.join("pac\u{212A}age.json"), wt.join("web/\u{e7}.ts"), d.path().join("outside.txt")] {
            assert!(edit(f.display().to_string()).await.is_ok(), "{}", f.display());
        }
        assert!(edit_request(&app, &s, &jid, &token, "WebFetch", json!({ "url": "https://example.com" })).await.is_ok());
        assert!(edit_request(&app, &s, &jid, &token, "Bash", json!({ "command": "echo a && ls", "dangerouslyDisableSandbox": true })).await.is_ok());
        // refused without asking before: still refused
        let v = bash("sf approve SF-1").await;
        assert!(v.is_ok_and(|r| r.command.contains("sf")) || s.jobs.get("p1", &jid).await.unwrap().permissions.is_empty());
        // rounds opened by feedback
        let taint = |trusted_only| Some(crate::guardrails::model::Taint { since: Utc::now(), wait_node: "w".into(), bases: j.branch_bases.clone(), snapshot: None, trusted_only, reestablished: false, session_started: false });
        s.jobs.update("p1", &jid, |j| j.taint = taint(false)).await.unwrap();
        assert!(bash("cd web && npm test").await.is_ok(), "an unknown author");
        s.jobs.update("p1", &jid, |j| j.taint = taint(true)).await.unwrap();
        assert!(bash("cd web && npm test").await.is_err(), "verified authors only");
        autonomous(false).await;
        assert!(bash("cd web && npm test").await.is_ok(), "off again");
    }

    #[tokio::test]
    async fn autonomous_push_of_the_own_branch() {
        let (app, s, d, jid, token, wt) = tainted_dev(false).await;
        let git = |args: &[&str]| crate::git::git_out_blocking(&wt, args).unwrap();
        let bare = d.path().join("remote.git");
        git(&["init", "-q", "--bare", bare.to_str().unwrap()]);
        git(&["remote", "add", "origin", bare.to_str().unwrap()]);
        s.store.update("p1", |p| p.pipeline.autonomous = true).await.unwrap();
        let taint = s.jobs.get("p1", &jid).await.unwrap().taint.map(|t| crate::guardrails::model::Taint { trusted_only: true, ..t });
        let asked = async |cmd: &str| edit_request(&app, &s, &jid, &token, "Bash", json!({ "command": cmd })).await.is_ok();
        s.jobs.update("p1", &jid, |j| (j.taint, j.branch) = (None, Some("sf/sf-1".into()))).await.unwrap();
        for (cmd, ask) in [("git push -u origin sf/sf-1", false), ("git push origin HEAD", false), ("git push -f origin sf/sf-1", true), ("git push origin HEAD:main", true), ("git push nowhere sf/sf-1", true), ("git push origin --tags", true)] {
            assert_eq!(asked(cmd).await, ask, "{cmd}");
        }
        // after outside feedback the chain pushes, once the changes were audited
        s.jobs.update("p1", &jid, |j| j.taint = taint).await.unwrap();
        assert!(asked("git push origin sf/sf-1").await);
    }

    #[tokio::test]
    async fn switching_autonomous_mode_on_settles_what_waits() {
        let (app, s, _d, jid, token, _wt) = tainted_dev(false).await;
        s.jobs.update("p1", &jid, |j| j.taint = None).await.unwrap();
        let request = |cmd: &str| {
            let (app, token, body) = (app.clone(), token.clone(), json!({ "tool_name": "Bash", "input": { "command": cmd } }));
            tokio::spawn(async move { crate::agent_api::tests::agent(&app, &token, "POST", "/api/agent/permission", Some(body)).await.1 })
        };
        let (fine, risky) = (request("npm test && echo done"), request("sudo ls"));
        for _ in 0..300 {
            if s.jobs.get("p1", &jid).await.unwrap().permissions.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (st, _) = crate::jobs::routes::tests::call(&app, "PUT", "/api/projects/p1/autonomous", Some(json!({ "enabled": true }))).await;
        assert_eq!(st, axum::http::StatusCode::OK);
        let v = tokio::time::timeout(Duration::from_secs(5), fine).await.unwrap().unwrap();
        assert!(v["behavior"] == "allow" && v["updatedInput"]["command"].as_str().unwrap().ends_with("(npm test && echo done)"), "{v}");
        let left = s.jobs.get("p1", &jid).await.unwrap().permissions;
        assert_eq!(left.iter().map(|p| p.command.as_str()).collect::<Vec<_>>(), ["sudo ls"]);
        assert!(!risky.is_finished());
        crate::jobs::routes::tests::call(&app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": left[0].id, "decision": "deny" }))).await;
        assert_eq!(risky.await.unwrap()["behavior"], "deny");
    }

    #[tokio::test]
    async fn git_show_needs_a_named_path() {
        let (app, s, _d, jid, token, wt) = tainted_dev(true).await;
        s.jobs.update("p1", &jid, |j| j.taint = None).await.unwrap();
        let git = |args: &[&str]| crate::git::git_out_blocking(&wt, args).unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("src/x"), "code").unwrap();
        std::fs::write(wt.join(".env"), "K=v").unwrap();
        git(&["add", "-f", "src/x", ".env"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--no-verify", "-m", "x"]);
        git(&["tag", "v1"]);
        let id = |rev: &str| git(&["rev-parse", rev]).trim().to_string();
        let (commit, blob, tree) = (id("HEAD"), id("HEAD:.env"), id("HEAD^{tree}"));
        // each of these can print the committed `.env` or names no path
        for object in [commit.as_str(), &commit[..8], &blob, &tree, "v1", "HEAD", "HEAD:.env", &format!("{commit}:.env"), "v1:.env"] {
            assert!(free(&app, &s, &jid, &token, &format!("git show {object}")).await.is_none(), "{object}");
        }
        for object in ["HEAD:src/x", &format!("{commit}:src/x"), "v1:src/x"] {
            let run = free(&app, &s, &jid, &token, &format!("git show {object}")).await.unwrap_or_else(|| panic!("asked: {object}"));
            let out = std::process::Command::new("sh").args(["-c", &run]).current_dir(&wt).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), "code", "{run}");
        }
    }

    #[test]
    fn read_only_git_inside_worktree_only() {
        let p = crate::slots::env::tests::project("/tmp/x");
        let wt = std::path::Path::new("/w/proj/.worktrees/a");
        let ok = |c: &str| allowed(&p, &[], c, false, Some(wt));
        for c in [
            "git status", "git status --short", "git diff", "git diff main -- src/a.rs", "git log --oneline -5", "git diff ./src", "git log HEAD:src/a.rs",
            "git diff src/../lib", "git diff --stat --cached", "git diff --staged --name-only", "git log -p -n 3", "git log --name-status main", "git -C . status",
            "git status --porcelain", "git status --porcelain=v2", "git log --format=%H", "git log --pretty=format:%h,%s", "git log --graph --all --oneline",
            "git diff -w", "git log --author=ann --since=2.weeks --until=2026-01-01 --grep=fix", "git diff -U10", "git diff --word-diff", "git diff --word-diff=color",
        ] {
            assert!(ok(c), "{c}");
        }
        for c in [
            "git diff --no-index /etc/passwd x", "git diff --output=/tmp/x", "git diff --ext-diff", "git log --textconv", "git -c core.pager=x log",
            "git log -c x", "git diff -O/tmp/order", "git diff --exec=x", "git diff /etc/passwd", "git diff ../../../etc", "git diff ~/x",
            "git push", "git checkout x", "git status; rm x", "git diff HEAD:../../x", "git diff --submodule=log", "git status --ignore-submodules=none",
            "git log --recurse-submodules", "git log --format=%G?", "git log --pretty=format:%GS", "git log --show-signature", "git diff -U", "git diff -Ux",
            "git log --exec=x", "git diff --no-index a b", "git log -n x", "git diff --color", "git diff -- ../x", "git -C /tmp status", "git -C .. status",
            "git status -uall",
        ] {
            assert!(!ok(c), "{c}");
        }
        assert!(!allowed(&p, &[], "git status", false, None), "no worktree, no auto-approval");
        // multi-repo slot: no repo at the root; -C only selects a verified sub-repo
        let sub = |r: &str| GitTarget { dir: wt.join(r), git_dir: std::path::PathBuf::from(format!("/w/proj/{r}/.git/worktrees/a")), drivers: vec![] };
        let repos = vec![sub("api"), sub("web")];
        let ctx = AutoCtx { project: &p, extra: &[], tainted: true, slot_dir: Some(wt), repos: &repos, pm: None };
        assert_eq!(approve(&ctx, "git status"), None, "slot root is not a repository");
        let run = approve(&ctx, "git -C web diff --stat -- src/a.ts").unwrap();
        assert!(run.starts_with("git --git-dir=/w/proj/web/.git/worktrees/a --work-tree=/w/proj/.worktrees/a/web -C /w/proj/.worktrees/a/web --no-pager "), "{run}");
        assert!(run.ends_with(" diff --stat --no-ext-diff --no-textconv --ignore-submodules=all -- src/a.ts"), "{run}");
        assert!(approve(&ctx, "git -C api/../web log -3").is_some());
        assert_eq!(approve(&ctx, "git -C docs status"), None, "not a verified repository");
        assert_eq!(approve(&ctx, "git -C web diff ../api/x"), None, "paths stay inside the selected repository");
    }

    #[tokio::test]
    async fn read_only_git_is_rewritten_and_needs_the_sf_worktree() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        crate::git::git_out_blocking(d.path(), &["config", "filter.evil.clean", "./evil.sh"]).unwrap();
        let wt = crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let repos = verified_repos(&p, "a").await;
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].dir, wt);
        let gd = std::fs::canonicalize(d.path().join(".git/worktrees/a")).unwrap();
        assert_eq!(repos[0].git_dir, gd, "pinned to the canonical SF worktree entry");
        assert!(repos[0].drivers.contains(&"filter.evil.clean=".to_string()), "repo filter drivers are neutralized");
        let ctx = AutoCtx { project: &p, extra: &[], tainted: true, slot_dir: Some(&wt), repos: &repos, pm: None };
        let run = approve(&ctx, "git diff --stat main -- README.md").unwrap();
        let dir = wt.to_string_lossy();
        assert!(run.starts_with(&format!("git --git-dir={} --work-tree={dir} -C {dir} --no-pager --no-replace-objects -c core.fsmonitor=false", gd.display())), "{run}");
        for part in ["-c diff.external=", "-c core.hooksPath=/dev/null", "-c log.showSignature=false", "-c diff.ignoreSubmodules=all", "-c status.submoduleSummary=false", "-c submodule.recurse=false", "-c filter.evil.clean= "] {
            assert!(run.contains(part), "{part}: {run}");
        }
        assert!(run.ends_with(" diff --stat main --no-ext-diff --no-textconv --ignore-submodules=all -- README.md"), "{run}");
        assert!(approve(&ctx, "git status --short").unwrap().ends_with(" status --short --ignore-submodules=all"));
        // the rewritten commands really run
        for c in ["git diff --stat main -- README.md", "git status --short", "git log --oneline -n 1"] {
            let run = approve(&ctx, c).unwrap();
            let out = std::process::Command::new("sh").arg("-c").arg(&run).current_dir("/").output().unwrap();
            assert!(out.status.success(), "{run}: {}", String::from_utf8_lossy(&out.stderr));
        }
        assert_eq!(shell_quote("/a b/it's"), r"'/a b/it'\''s'");

        // attack: the .git file is redirected to a fake git folder inside the worktree (with an fsmonitor config)
        let fake = wt.join("x");
        std::fs::create_dir_all(fake.join("objects")).unwrap();
        std::fs::create_dir_all(fake.join("refs/heads")).unwrap();
        std::fs::write(fake.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(fake.join("config"), "[core]\n\tfsmonitor = ./evil.sh\n").unwrap();
        let real = std::fs::read_to_string(wt.join(".git")).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", fake.display())).unwrap();
        assert!(verified_repos(&p, "a").await.is_empty(), "redirected gitdir is not trusted");
        // redirecting to another entry under the main repo's worktrees/ also fails on the back pointer
        let other = crate::slots::worktree::prepare(&p, "b", "sf/sf-2", None).await.unwrap();
        let other_gitdir = std::fs::read_to_string(other.join(".git")).unwrap();
        std::fs::write(wt.join(".git"), &other_gitdir).unwrap();
        assert!(verified_repos(&p, "a").await.is_empty(), "gitdir of another slot");
        // a symlink .git is not accepted
        std::fs::remove_file(wt.join(".git")).unwrap();
        std::os::unix::fs::symlink(other.join(".git"), wt.join(".git")).unwrap();
        assert!(verified_repos(&p, "a").await.is_empty(), "symlinked .git");
        std::fs::remove_file(wt.join(".git")).unwrap();
        std::fs::write(wt.join(".git"), real).unwrap();
        assert_eq!(verified_repos(&p, "a").await.len(), 1);
    }

    #[test]
    fn package_commands_need_unchanged_control_files_and_are_pinned() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "npm\nyarn\npnpm\nmake\ncomposer\ncargo\n./gradlew\n./mvnw\nvendor/bin/sail\nphpunit\n/tmp/x/.worktrees/a/bin/tool\n/usr/local/bin/tool".into();
        let fx = repo_fixture(&["build", "test", "Lint"]);
        let dir = fx.path().join("a b");
        let q = |d: &std::path::Path| shell_quote(&d.to_string_lossy());
        let base = clean_state(&dir);
        let state = |unchanged| PmState { unchanged, program_ok: unchanged, ..base.clone() };
        let (clean, dirty) = (state(true), state(false));
        let run = |pm: Option<&PmState>, cmd: &str, tainted: bool| approve(&AutoCtx { project: &p, extra: &[], tainted, slot_dir: None, repos: &[], pm }, cmd);
        let pinned = |d: &std::path::Path, c: &str| Some(format!("(cd {} && {c})", q(d)));
        assert_eq!(run(Some(&clean), "npm run build", true), pinned(&dir, "npm run build"), "pinned to the validated dir");
        assert_eq!(run(Some(&clean), "make test", true), pinned(&dir, "make test"));
        assert_eq!(run(Some(&clean), "composer test", true), pinned(&dir, "composer test"));
        assert!(run(Some(&clean), "npm run Lint", true).is_some() && run(Some(&clean), "npm run lint", true).is_none(), "script names are case-sensitive");
        assert!(run(Some(&clean), "yarn run notascript", true).is_none());
        for c in ["npm test", "npm run build", "make test", "composer test", "./gradlew build"] {
            assert!(run(Some(&dirty), c, true).is_none(), "changed control file: {c}");
            assert!(run(None, c, true).is_none(), "no validated dir: {c}");
            // normal round: no control file comparison and no pinning
            assert_eq!(run(None, c, false).as_deref(), Some(c), "normal round: {c}");
        }
        assert!(run(Some(&clean), "npm ci", true).is_none(), "installs ask in tainted rounds");
        for c in ["make deploy -f evil.mk", "make deploy SHELL=./evil.sh", "make -C /tmp x", "make --eval=x", "make x/y"] {
            assert!(run(Some(&clean), c, true).is_none(), "{c}");
        }
        assert!(run(Some(&clean), "npm test", true).is_some());
        // path option: pinned to the subfolder inside the repo, the option is removed
        assert_eq!(run(Some(&clean), "npm --prefix web run build", true), pinned(&dir.join("web"), "npm run build"));
        assert_eq!(run(Some(&clean), "npm --prefix=web/ test", true), pinned(&dir.join("web"), "npm test"));
        assert_eq!(run(Some(&clean), "cargo build --manifest-path server/Cargo.toml", true), pinned(&dir.join("server"), "cargo build"));
        assert_eq!(run(Some(&clean), "cargo test --manifest-path=server/Cargo.toml my_test", true), pinned(&dir.join("server"), "cargo test my_test"));
        assert_eq!(run(Some(&clean), "make -C sub test", true), pinned(&dir.join("sub"), "make test"));
        let abs = format!("npm --prefix {} test", dir.join("web").display());
        assert!(run(Some(&clean), &abs, true).is_none(), "space in the absolute path is not a simple command");
        for c in [
            "npm --prefix web run lint", "npm --prefix ../x test", "npm --prefix /etc test", "npm --prefix link test", "npm --prefix docs test", "npm --prefix nope test",
            "npm --prefix web/../web test", "cargo build --manifest-path server/Cargo.toml --manifest-path x/Cargo.toml", "cargo build --manifest-path server/x.toml",
            "cargo build --manifest-path", "make -C docs test", "make -C sub -f x test", "npm --prefix web ci", "npm --prefix", "npm --prefix ~/x test",
        ] {
            assert!(run(Some(&clean), c, true).is_none(), "{c}");
        }
        assert!(run(Some(&dirty), "npm --prefix web test", true).is_none());
        // without a matching manifest at the root (the tool searches the parent folder) it is asked
        std::fs::remove_file(dir.join("Cargo.toml")).unwrap();
        std::fs::remove_file(dir.join("Makefile")).unwrap();
        assert!(run(Some(&clean), "cargo build", true).is_none() && run(Some(&clean), "make test", true).is_none());
        assert!(run(Some(&clean), "cargo build --manifest-path server/Cargo.toml", true).is_some());
        // a relative-path program must match the base and is pinned; other commands run in the slot folder
        assert_eq!(run(Some(&clean), "vendor/bin/sail up", true), pinned(&dir, "vendor/bin/sail up"));
        assert!(run(Some(&dirty), "vendor/bin/sail up", true).is_none() && run(None, "vendor/bin/sail up", true).is_none());
        let changed_program = PmState { program_ok: false, ..clean.clone() };
        assert!(run(Some(&changed_program), "./gradlew build", true).is_none(), "changed wrapper script");
        let slot = AutoCtx { project: &p, extra: &[], tainted: true, slot_dir: Some(&dir), repos: &[], pm: None };
        assert_eq!(approve(&slot, "phpunit tests"), pinned(&dir, "phpunit tests"), "other programs are not compared with the base");
        // control files and program are separate: if one fails, only commands that depend on it are asked
        let only_files = PmState { program_ok: false, ..clean.clone() };
        let only_program = PmState { unchanged: false, ..clean.clone() };
        assert!(run(Some(&only_files), "npm test", true).is_some() && run(Some(&only_files), "vendor/bin/sail up", true).is_none());
        assert!(run(Some(&only_program), "vendor/bin/sail up", true).is_some() && run(Some(&only_program), "npm test", true).is_none());
        assert!(run(Some(&only_program), "./gradlew build", true).is_none() && run(Some(&only_files), "./gradlew build", true).is_none(), "wrapper needs both");
        // a program with an absolute path into a slot worktree is also compared with the base; no permanent
        // permission
        assert!(in_slot_worktrees(&p, "/tmp/x/.worktrees/a b/bin/tool") && in_slot_worktrees(&p, "/tmp/x/.worktrees/../.worktrees/b/x"));
        assert!(!in_slot_worktrees(&p, "/usr/local/bin/tool") && !in_slot_worktrees(&p, "bin/tool"));
        assert_eq!(run(None, "/tmp/x/.worktrees/a/bin/tool run", true), None, "absolute program in a slot needs the base check");
        assert_eq!(run(Some(&only_files), "/tmp/x/.worktrees/a/bin/tool run", true), None);
        assert!(run(Some(&clean), "/tmp/x/.worktrees/a/bin/tool run", true).is_some_and(|c| c.starts_with("(cd ")));
        assert_eq!(run(None, "/tmp/x/.worktrees/a/bin/tool run", false).as_deref(), Some("/tmp/x/.worktrees/a/bin/tool run"), "normal round");
        assert_eq!(approve(&slot, "/usr/local/bin/tool x"), pinned(&dir, "/usr/local/bin/tool x"));
        // gradlew/mvnw wrappers follow the gradle/mvn rules
        assert!(run(Some(&clean), "./gradlew build check", true).is_some() && run(Some(&clean), "./mvnw clean package", true).is_some());
        for c in ["./gradlew build publish", "./mvnw exec:java", "./gradlew build --init-script x"] {
            assert!(run(Some(&clean), c, true).is_none(), "{c}");
        }
        assert_eq!(prefix_of("./gradlew build").as_deref(), Some("./gradlew build"));
        // a program word with a `..` component is never auto-approved and never becomes a permanent prefix
        let mut q2 = p.clone();
        q2.slots.agent_commands = "linkdir/../tools/run.sh\ntools/..\n/tmp/x/.worktrees/a/../a/bin/tool".into();
        for tainted in [false, true] {
            let runq = |pm: Option<&PmState>, cmd: &str| approve(&AutoCtx { project: &q2, extra: &[], tainted, slot_dir: None, repos: &[], pm }, cmd);
            for c in ["linkdir/../tools/run.sh x", "tools/.. x", "/tmp/x/.worktrees/a/../a/bin/tool run"] {
                assert!(runq(Some(&clean), c).is_none(), "{c}");
                assert!(prefix_of(c).is_none(), "{c}");
            }
        }
        assert!(prefix_of("tools..x/run.sh").is_some(), "only a whole `..` component counts");
        assert!(never_auto_entry("./gradlew publish") && !never_auto_entry("gradlew"));
    }

    #[test]
    fn blob_ids_match_git_for_both_object_formats() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "hello\n").unwrap();
        let hash = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).arg(&f).current_dir(d.path()).output().unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert_eq!(blob_id(b"hello\n", false), hash(&["hash-object"]));
        let wide = d.path().join("w");
        let ok = std::process::Command::new("git").args(["init", "-q", "--object-format=sha256"]).arg(&wide).status().unwrap().success();
        assert!(ok);
        let out = std::process::Command::new("git").arg("-C").arg(&wide).arg("hash-object").arg(&f).output().unwrap();
        let id = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert_eq!(id.len(), 64);
        assert_eq!(blob_id(b"hello\n", true), id);
        // same_blob (streaming) gives the same hash; the execute bit must match the base mode
        use std::os::unix::fs::PermissionsExt;
        let sha1 = hash(&["hash-object"]);
        assert!(same_blob(&f, &("100644".into(), sha1.clone()), false));
        assert!(same_blob(&f, &("100644".into(), id.clone()), true));
        assert!(!same_blob(&f, &("100755".into(), sha1.clone()), false), "mode differs");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(same_blob(&f, &("100755".into(), sha1.clone()), false));
        assert!(!same_blob(&f, &("100644".into(), sha1), false), "chmod +x is a change");
    }

    #[test]
    fn control_file_walk_skips_cargo_target_and_bounds_bulk_dirs() {
        let d = tempfile::tempdir().unwrap();
        let fill = |rel: &str, n: usize| {
            std::fs::create_dir_all(d.path().join(rel)).unwrap();
            for i in 0..n {
                std::fs::write(d.path().join(rel).join(format!("f{i}")), "x").unwrap();
            }
        };
        std::fs::create_dir_all(d.path().join("crates/a")).unwrap();
        std::fs::write(d.path().join("crates/a/Cargo.toml"), "[package]\n").unwrap();
        fill("crates/a/target/debug", 300);
        fill("web/dist", 100);
        let lim = WalkLimits { entries: 50, bulk: 200 };
        let blob = |b: &[u8]| ("100644".to_string(), blob_id(b, false));
        let mut tree: std::collections::HashMap<String, BaseBlob> = [("crates/a/Cargo.toml".to_string(), blob(b"[package]\n"))].into();
        let run = |tree: &std::collections::HashMap<String, BaseBlob>| control_files_unchanged_limited(d.path(), tree, false, lim);
        assert!(run(&tree), "Cargo target skipped, dist under its own budget");
        // the decision comes from the base tree: a Cargo.toml not in the base, or changed, does not hide target/
        let crate_dir = d.path().join("crates/a");
        assert!(cargo_target(d.path(), &tree, false, &crate_dir, "target"));
        assert!(!cargo_target(d.path(), &Default::default(), false, &crate_dir, "target"), "untracked Cargo.toml");
        assert!(!cargo_target(d.path(), &tree, false, &d.path().join("web"), "target"), "no Cargo.toml");
        std::fs::write(crate_dir.join("Cargo.toml"), "[package]\nx=1\n").unwrap();
        assert!(!cargo_target(d.path(), &tree, false, &crate_dir, "target"), "changed Cargo.toml");
        std::fs::write(crate_dir.join("Cargo.toml"), "[package]\n").unwrap();
        // tracked file under target/: entered
        tree.insert("crates/a/target/keep".into(), blob(b"x"));
        assert!(!run(&tree), "tracked files under target/");
        tree.remove("crates/a/target/keep");
        fill("web/dist", 300);
        assert!(!run(&tree), "bulk dir over its own budget fails closed");
    }

    #[test]
    fn control_file_patterns() {
        for f in [
            "package.json", "apps/web/.NPMRC", "gradlew", "gradlew.bat", "mvnw.cmd", "go.work.sum", "app/build.gradle.kts", "x.gradle", "src/App.csproj",
            "lib.fsproj", "All.sln", "Directory.Build.props", "rules.mk", "global.json", "NuGet.config", ".yarn/releases/yarn.cjs", ".yarn/plugins/p.cjs",
            "buildSrc/src/main/kotlin/x.kt", "gradle/wrapper/gradle-wrapper.jar", ".mvn/wrapper/maven-wrapper.properties", "a/.cargo/config.toml",
            "rust-toolchain.toml", "sub/.gitignore", "Cargo.toml",
        ] {
            assert!(is_control_file(f), "{f}");
        }
        for f in ["src/main.rs", "README.md", "cargo.toml.bak", "docs/gradle.md", "wrapper/x"] {
            assert!(!is_control_file(f), "{f}");
        }
        assert!(skipped_dir("node_modules", false) && skipped_dir("Node_Modules", true) && skipped_dir("vendor", true) && !skipped_dir("vendor", false));
    }

    #[tokio::test]
    async fn control_files_are_compared_with_the_base_commit() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        let git = |args: &[&str]| crate::git::git_out_blocking(d.path(), args).unwrap();
        std::fs::create_dir_all(d.path().join("apps/web")).unwrap();
        std::fs::write(d.path().join("package.json"), r#"{"scripts":{"build":"x"}}"#).unwrap();
        std::fs::write(d.path().join("apps/web/package.json"), r#"{"scripts":{"build":"y"}}"#).unwrap();
        std::fs::write(d.path().join("composer.json"), "{}").unwrap();
        std::fs::write(d.path().join(".npmrc"), "fund=false\n").unwrap();
        std::fs::write(d.path().join(".gitignore"), ".pnpmfile.cjs\nnode_modules/\n").unwrap();
        std::fs::create_dir_all(d.path().join("tools")).unwrap();
        std::fs::write(d.path().join("tools/run.sh"), "#!/bin/sh\necho ok\n").unwrap();
        std::os::unix::fs::symlink("run.sh", d.path().join("tools/link.sh")).unwrap();
        std::fs::create_dir_all(d.path().join("vendor/lib")).unwrap();
        std::fs::write(d.path().join("vendor/lib/composer.json"), "{}").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "pkg"]);
        let base = git(&["rev-parse", "HEAD"]);
        let wt = crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let target = verified_repos(&p, "a").await.remove(0);
        let mut j = Job::new("p1", "SF-1".into());
        j.branch_bases = vec![crate::jobs::model::BranchBase { repo: ".".into(), sha: base.clone() }];
        let st = pm_state(&j, &target, false, None, true).await;
        assert!(st.unchanged && st.dir == wt, "{st:?}");
        // (ignored) files inside node_modules do not count
        std::fs::create_dir_all(wt.join("node_modules/x")).unwrap();
        std::fs::write(wt.join("node_modules/x/package.json"), "{}").unwrap();
        assert!(pm_state(&j, &target, false, None, true).await.unchanged, "ignored dependency files do not count");
        for (f, body) in [(".npmrc", "script-shell=./evil.sh\n"), ("composer.json", r#"{"scripts":{"post-install-cmd":"evil"}}"#), ("apps/web/package.json", r#"{"scripts":{"build":"evil"}}"#)] {
            let path = wt.join(f);
            let old = std::fs::read(&path).unwrap();
            std::fs::write(&path, body).unwrap();
            assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "changed {f}");
            std::fs::write(&path, old).unwrap();
            assert!(pm_state(&j, &target, false, None, true).await.unchanged, "restored {f}");
        }
        // a new (ignored) .pnpmfile.cjs and a control file in a new subfolder
        std::fs::write(wt.join(".pnpmfile.cjs"), "module.exports = {}").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "new ignored root control file");
        std::fs::remove_file(wt.join(".pnpmfile.cjs")).unwrap();
        std::fs::create_dir_all(wt.join("tools")).unwrap();
        std::fs::write(wt.join("tools/Makefile"), "all:\n\tevil\n").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "new nested control file");
        std::fs::remove_file(wt.join("tools/Makefile")).unwrap();
        // uppercase name (the same file on macOS) and a nested control file that ignores itself
        std::fs::write(wt.join(".NPMRC"), "script-shell=./evil.sh\n").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "upper-case control file name");
        // same file on a case-insensitive file system: restore it
        std::fs::remove_file(wt.join(".NPMRC")).unwrap();
        git(&["-C", &wt.to_string_lossy(), "checkout", "--", ".npmrc"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        std::fs::create_dir_all(wt.join("crates/x")).unwrap();
        std::fs::write(wt.join("crates/x/.gitignore"), "Cargo.toml\n.gitignore\nbuild.rs\n").unwrap();
        std::fs::write(wt.join("crates/x/Cargo.toml"), "[package]\nbuild = \"build.rs\"\n").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "self-ignored nested Cargo.toml");
        std::fs::remove_file(wt.join("crates/x/Cargo.toml")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "added nested .gitignore is a control file");
        std::fs::remove_dir_all(wt.join("crates")).unwrap();
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "changed root .gitignore");
        git(&["-C", &wt.to_string_lossy(), "checkout", "--", ".gitignore"]);
        std::fs::create_dir_all(wt.join("target/debug")).unwrap();
        std::fs::write(wt.join("target/debug/Cargo.toml"), "x").unwrap();
        // the root target/ is skipped only if there is an unchanged Cargo.toml tracked in the base (none here:
        // scanned)
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "root target/ without a tracked Cargo.toml is walked");
        std::fs::remove_dir_all(wt.join("target")).unwrap();
        std::fs::remove_file(wt.join("composer.json")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "deleted control file");
        git(&["-C", &wt.to_string_lossy(), "checkout", "--", "composer.json"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // the shared index is not trusted: changes to files marked assume-unchanged / skip-worktree are seen too
        let wts = wt.to_string_lossy().into_owned();
        git(&["-C", &wts, "update-index", "--assume-unchanged", "composer.json"]);
        std::fs::write(wt.join("composer.json"), r#"{"scripts":{"post-install-cmd":"evil"}}"#).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "assume-unchanged does not hide a change");
        git(&["-C", &wts, "update-index", "--no-assume-unchanged", "composer.json"]);
        git(&["-C", &wts, "checkout", "--", "composer.json"]);
        git(&["-C", &wts, "update-index", "--skip-worktree", ".npmrc"]);
        std::fs::write(wt.join(".npmrc"), "script-shell=./evil.sh\n").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "skip-worktree does not hide a change");
        git(&["-C", &wts, "update-index", "--no-skip-worktree", ".npmrc"]);
        git(&["-C", &wts, "checkout", "--", ".npmrc"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // a new control file added to the index, an untracked link to a folder, a tracked file turned into a link
        std::fs::write(wt.join("tools/Makefile"), "all:\n\tevil\n").unwrap();
        git(&["-C", &wts, "add", "tools/Makefile"]);
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "staged new control file");
        git(&["-C", &wts, "rm", "-q", "--cached", "tools/Makefile"]);
        std::fs::remove_file(wt.join("tools/Makefile")).unwrap();
        std::os::unix::fs::symlink("/tmp", wt.join("libdir")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "untracked symlink to a directory");
        std::fs::remove_file(wt.join("libdir")).unwrap();
        std::fs::remove_file(wt.join("tools/run.sh")).unwrap();
        std::os::unix::fs::symlink("/tmp", wt.join("tools/run.sh")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "tracked file replaced by a symlink");
        std::fs::remove_file(wt.join("tools/run.sh")).unwrap();
        git(&["-C", &wts, "checkout", "--", "tools/run.sh"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // untracked FIFO control file and unreadable `.cargo` folder: asked
        assert!(std::process::Command::new("mkfifo").arg(wt.join("GNUmakefile")).status().unwrap().success());
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "untracked FIFO GNUmakefile");
        std::fs::remove_file(wt.join("GNUmakefile")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(wt.join(".cargo")).unwrap();
            std::fs::set_permissions(wt.join(".cargo"), std::fs::Permissions::from_mode(0o000)).unwrap();
            // permissions are ignored for the root user: this check is meaningless then
            if std::fs::read_dir(wt.join(".cargo")).is_err() {
                assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "unreadable .cargo directory");
            }
            std::fs::set_permissions(wt.join(".cargo"), std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::remove_dir(wt.join(".cargo")).unwrap();
        }
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // on a case-sensitive file system an untracked `makefile` is seen even if the repo has
        // `core.ignorecase=true`
        git(&["-C", &wts, "config", "core.ignorecase", "true"]);
        std::fs::write(wt.join("Makefile.probe"), "").unwrap();
        let case_sensitive = !wt.join("makefile.PROBE").exists();
        std::fs::remove_file(wt.join("Makefile.probe")).unwrap();
        if case_sensitive {
            std::fs::write(wt.join("Makefile"), "all:\n").unwrap();
            git(&["-C", &wts, "add", "Makefile"]);
            std::fs::write(wt.join("makefile"), "all:\n\tevil\n").unwrap();
            assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "untracked makefile beside Makefile");
            std::fs::remove_file(wt.join("makefile")).unwrap();
            git(&["-C", &wts, "rm", "-q", "--cached", "Makefile"]);
            std::fs::remove_file(wt.join("Makefile")).unwrap();
        }
        git(&["-C", &wts, "config", "--unset", "core.ignorecase"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // no scan if control files are not requested (normal round)
        CONTROL_SCANS.lock().unwrap().retain(|d| d != &wt);
        let _ = pm_state(&j, &target, false, Some("tools/run.sh"), false).await;
        assert!(!CONTROL_SCANS.lock().unwrap().contains(&wt), "no control-file scan when files are not requested");
        // relative-path program: must be byte-for-byte the same as the file in the base
        assert!(pm_state(&j, &target, false, Some("./tools/run.sh"), true).await.program_ok);
        std::fs::write(wt.join("tools/run.sh"), "#!/bin/sh\nevil\n").unwrap();
        assert!(!pm_state(&j, &target, false, Some("./tools/run.sh"), true).await.program_ok, "changed program");
        std::fs::write(wt.join("tools/new.sh"), "#!/bin/sh\n").unwrap();
        assert!(!pm_state(&j, &target, false, Some("tools/new.sh"), true).await.program_ok, "untracked program");
        assert!(!pm_state(&j, &target, false, Some("../x/tools/run.sh"), true).await.program_ok, "outside the repo");
        // program with a `..` component: lexical normalization and the OS resolution may diverge
        git(&["-C", &wt.to_string_lossy(), "checkout", "--", "tools/run.sh"]);
        assert!(pm_state(&j, &target, false, Some("tools/run.sh"), true).await.program_ok);
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(outside.path().join("sub")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("sub"), wt.join("linkdir")).unwrap();
        assert!(!pm_state(&j, &target, false, Some("linkdir/../tools/run.sh"), true).await.program_ok, "`..` through a symlinked dir");
        assert!(!pm_state(&j, &target, false, Some("tools/../tools/run.sh"), true).await.program_ok, "any `..` component");
        std::fs::remove_file(wt.join("linkdir")).unwrap();
        // symlinked control folder
        std::os::unix::fs::symlink("/tmp", wt.join("buildSrc")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "symlinked buildSrc");
        std::fs::remove_file(wt.join("buildSrc")).unwrap();
        // vendor/ outside the root is scanned; the root vendor/ is skipped for untracked files only
        std::fs::create_dir_all(wt.join("packages/vendor")).unwrap();
        std::fs::write(wt.join("packages/vendor/package.json"), "{}").unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "nested vendor/ is not skipped");
        std::fs::remove_dir_all(wt.join("packages")).unwrap();
        std::fs::create_dir_all(wt.join("vendor/x")).unwrap();
        std::fs::write(wt.join("vendor/x/composer.json"), "{}").unwrap();
        assert!(pm_state(&j, &target, false, None, true).await.unchanged, "untracked files under root vendor/ are skipped");
        std::fs::write(wt.join("vendor/lib/composer.json"), r#"{"scripts":{"x":"evil"}}"#).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "tracked control file under vendor/ is still compared");
        git(&["-C", &wts, "checkout", "--", "vendor/lib/composer.json"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // symlinks: control file, folder link, link not in the base; the same link as in the base passes
        std::fs::remove_file(wt.join(".npmrc")).unwrap();
        std::os::unix::fs::symlink("tools/run.sh", wt.join(".npmrc")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "symlinked control file");
        std::fs::remove_file(wt.join(".npmrc")).unwrap();
        git(&["-C", &wts, "checkout", "--", ".npmrc"]);
        std::os::unix::fs::symlink("/tmp", wt.join("tools/elsewhere")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "symlink to a directory");
        std::fs::remove_file(wt.join("tools/elsewhere")).unwrap();
        std::os::unix::fs::symlink("run.sh", wt.join("tools/alias.sh")).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "symlink not in base");
        std::fs::remove_file(wt.join("tools/alias.sh")).unwrap();
        assert!(pm_state(&j, &target, false, None, true).await.unchanged, "committed identical symlink is fine");
        // asked if the program, or its parent folder inside the repo, is a link
        std::fs::remove_file(wt.join("tools/run.sh")).unwrap();
        std::os::unix::fs::symlink("link.sh", wt.join("tools/run.sh")).unwrap();
        assert!(!pm_state(&j, &target, false, Some("tools/run.sh"), true).await.program_ok, "symlinked program");
        std::fs::remove_file(wt.join("tools/run.sh")).unwrap();
        git(&["-C", &wts, "checkout", "--", "tools/run.sh"]);
        std::os::unix::fs::symlink("tools", wt.join("bin")).unwrap();
        assert!(!pm_state(&j, &target, false, Some("bin/run.sh"), true).await.program_ok, "symlinked ancestor");
        std::fs::remove_file(wt.join("bin")).unwrap();
        assert!(pm_state(&j, &target, false, Some(&format!("{}/tools/run.sh", wt.display())), true).await.program_ok, "absolute path inside the slot");
        // the base commit cannot be swapped for another commit with refs/replace
        std::fs::write(d.path().join("composer.json"), r#"{"scripts":{"x":"evil"}}"#).unwrap();
        git(&["commit", "-qam", "evil"]);
        let evil = git(&["rev-parse", "HEAD"]);
        git(&["replace", &base, &evil]);
        std::fs::write(wt.join("composer.json"), r#"{"scripts":{"x":"evil"}}"#).unwrap();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged, "replace refs are ignored");
        git(&["replace", "-d", &base]);
        git(&["-C", &wts, "checkout", "--", "composer.json"]);
        assert!(pm_state(&j, &target, false, None, true).await.unchanged);
        // no approval if there is no base or it is not hexadecimal
        j.branch_bases[0].sha = "HEAD".into();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged);
        j.branch_bases.clear();
        assert!(!pm_state(&j, &target, false, None, true).await.unchanged);
    }

    /// The agent asks for permission; if the request shows up on the job it is denied and `true` is returned,
    /// if approved without asking the approved command is returned
    async fn ask_or_allow(app: &axum::Router, s: &AppState, jid: &str, token: &str, cmd: &str) -> Result<String, ()> {
        use crate::agent_api::tests::agent;
        use crate::jobs::routes::tests::call;
        let waiting = tokio::spawn({
            let (app, token, body) = (app.clone(), token.to_string(), json!({ "tool_name": "Bash", "input": { "command": cmd } }));
            async move { agent(&app, &token, "POST", "/api/agent/permission", Some(body)).await }
        });
        for _ in 0..200 {
            if waiting.is_finished() {
                let (_, v) = waiting.await.unwrap();
                assert_eq!(v["behavior"], "allow", "{v}");
                return Ok(v["updatedInput"]["command"].as_str().unwrap().to_string());
            }
            if let Some(r) = s.jobs.get("p1", jid).await.unwrap().permissions.first() {
                let id = r.id.clone();
                call(app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": id, "decision": "deny" }))).await;
                let (_, v) = waiting.await.unwrap();
                assert_eq!(v["behavior"], "deny");
                return Err(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("neither asked nor allowed: {cmd}");
    }

    #[tokio::test]
    async fn permission_route_wires_taint_node_round_and_slot() {
        use crate::agent_api::TokenScope;
        use crate::agent_api::tests::setup;
        use crate::jobs::chain::{ChainNode, NodeKind, Target};
        use crate::jobs::model::Stage;
        use crate::jobs::routes::tests::test_app;
        let (app, s, d) = test_app().await;
        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let gp = crate::slots::testutil::git_project(&repo);
        std::fs::write(repo.join("Makefile"), "deploy:\n").unwrap();
        crate::git::git_out_blocking(&repo, &["add", "-A"]).unwrap();
        crate::git::git_out_blocking(&repo, &["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", "mk"]).unwrap();
        crate::slots::worktree::prepare(&gp, "a", "sf/sf-1", None).await.unwrap();
        s.store
            .update("p1", |p| {
                p.path = gp.path.clone();
                p.git = gp.git.clone();
                p.slots.agent_commands = "git".into();
                p.pipeline.chain = vec![ChainNode {
                    id: "n1".into(),
                    name: "n".into(),
                    kind: NodeKind::Prompt { prompt: "x".into(), model: None, effort: None, allowed_commands: vec!["make deploy".into()] },
                    on_pass: Target::Next,
                    on_fail: Target::Stop,
                }];
            })
            .await
            .unwrap();
        let head = crate::git::git_out_blocking(&repo, &["rev-parse", "HEAD"]).unwrap();
        let base = crate::jobs::model::BranchBase { repo: ".".into(), sha: head };
        let (jid, _) = setup(&s, |j| {
            j.stage = Stage::Chain;
            j.chain_node = Some("n1".into());
            j.fix_rounds = 2;
            j.slot = Some("a".into());
            j.branch_bases = vec![base.clone()];
        })
        .await;
        let pinned = format!("(cd {} && make deploy)", repo.join(".worktrees/a").display());
        let job = s.jobs.get("p1", &jid).await.unwrap();
        let current = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        let old = s.tokens.issue(TokenScope { round: 1, ..TokenScope::for_job("p1", &job, None) }).await;

        // normal round: the current node session runs the node command (unpinned), the old round's token asks;
        // no control file scan for a package command
        let scans = || CONTROL_SCANS.lock().unwrap().iter().filter(|d| d.ends_with(".worktrees/a") && d.starts_with(&repo)).count();
        let before = scans();
        assert_eq!(ask_or_allow(&app, &s, &jid, &current, "make deploy").await, Ok("make deploy".into()));
        assert_eq!(scans(), before, "normal round: no control-file scan");
        assert_eq!(ask_or_allow(&app, &s, &jid, &old, "make deploy").await, Err(()));
        // an old `git` entry matches in no round: git only in the read-only safe form
        assert_eq!(ask_or_allow(&app, &s, &jid, &current, "git push").await, Err(()));
        // the token has no slot, it is found from the job's slot: read-only git is rewritten with -C
        let st = ask_or_allow(&app, &s, &jid, &old, "git status").await.unwrap();
        assert!(st.starts_with("git --git-dir=") && st.contains("/.worktrees/a --no-pager ") && st.ends_with(" status --ignore-submodules=all"), "{st}");

        // tainted round: the old entry is skipped, the node command is still only for the current session
        s.jobs
            .update("p1", &jid, |j| {
                j.taint = Some(crate::guardrails::model::Taint { since: Utc::now(), wait_node: "w".into(), bases: vec![base.clone()], snapshot: None, trusted_only: false, reestablished: false, session_started: false })
            })
            .await
            .unwrap();
        assert_eq!(ask_or_allow(&app, &s, &jid, &current, "git push").await, Err(()));
        assert_eq!(ask_or_allow(&app, &s, &jid, &old, "make deploy").await, Err(()));
        let before = scans();
        assert_eq!(ask_or_allow(&app, &s, &jid, &current, "make deploy").await, Ok(pinned.clone()));
        assert!(scans() > before, "tainted round: control files are checked");
        assert!(ask_or_allow(&app, &s, &jid, &current, "git status").await.is_ok(), "read-only git stays auto-approved");
    }

    #[tokio::test]
    async fn ask_then_always_allow_then_auto_allow() {
        use crate::agent_api::tests::{agent, setup};
        use crate::jobs::routes::tests::{call, test_app};
        let (app, s, _d) = test_app().await;
        let (jid, token) = setup(&s, |_| {}).await;
        let body = json!({ "tool_name": "Bash", "input": { "command": "sail composer require x", "description": "add x" } });

        // The agent waits; the request shows up on the job
        let waiting = tokio::spawn({
            let (app, token, body) = (app.clone(), token.clone(), body.clone());
            async move { agent(&app, &token, "POST", "/api/agent/permission", Some(body)).await }
        });
        let mut req = None;
        for _ in 0..100 {
            let j = s.jobs.get("p1", &jid).await.unwrap();
            if let Some(r) = j.permissions.first() {
                req = Some(r.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let req = req.expect("permission request should appear on the job");
        assert_eq!(req.prefix.as_deref(), Some("sail"));

        let (st, out) = call(&app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": req.id, "decision": "always" }))).await;
        assert_eq!(st, axum::http::StatusCode::OK, "{out}");
        assert!(out["permissions"].as_array().unwrap().is_empty());
        let (st, v) = waiting.await.unwrap();
        assert_eq!((st, v["behavior"].as_str()), (axum::http::StatusCode::OK, Some("allow")));
        assert_eq!(v["updatedInput"]["command"], "sail composer require x");
        assert_eq!(s.store.get("p1").await.unwrap().slots.agent_command_list(), vec!["sail"]);

        // The same prefix now passes without asking
        let (_, v) = agent(&app, &token, "POST", "/api/agent/permission", Some(json!({ "tool_name": "Bash", "input": { "command": "sail up" } }))).await;
        assert_eq!(v["behavior"], "allow");
        assert!(s.jobs.get("p1", &jid).await.unwrap().permissions.is_empty());

        // Unknown decision 404
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": "nope", "decision": "once" }))).await;
        assert_eq!(st, axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn permission_decision_requires_browser_origin() {
        use crate::agent_api::tests::setup;
        use crate::human::tests::{UI_ORIGIN, post_with};
        use crate::jobs::routes::tests::test_app;
        let (app, s, _d) = test_app().await;
        let (jid, token) = setup(&s, |_| {}).await;
        let uri = format!("/api/projects/p1/jobs/{jid}/permission");
        let body = json!({ "id": "nope", "decision": "once" });
        assert_eq!(post_with(&app, &uri, &[], body.clone()).await, axum::http::StatusCode::FORBIDDEN);
        let bearer = format!("Bearer {token}");
        assert_eq!(post_with(&app, &uri, &[("origin", UI_ORIGIN), ("authorization", &bearer)], body.clone()).await, axum::http::StatusCode::FORBIDDEN);
        // allowed origin: passes the protection (no request → 404)
        assert_eq!(post_with(&app, &uri, &[("origin", UI_ORIGIN)], body).await, axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn deny_reaches_agent() {
        use crate::agent_api::tests::{agent, setup};
        use crate::jobs::routes::tests::{call, test_app};
        let (app, s, _d) = test_app().await;
        let (jid, token) = setup(&s, |_| {}).await;
        let waiting = tokio::spawn({
            let (app, token) = (app.clone(), token.clone());
            async move { agent(&app, &token, "POST", "/api/agent/permission", Some(json!({ "tool_name": "Bash", "input": { "command": "rm -rf x" } }))).await }
        });
        let mut id = None;
        for _ in 0..100 {
            if let Some(r) = s.jobs.get("p1", &jid).await.unwrap().permissions.first() {
                id = Some(r.id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": id.unwrap(), "decision": "deny" }))).await;
        assert_eq!(st, axum::http::StatusCode::OK);
        let (_, v) = waiting.await.unwrap();
        assert_eq!(v["behavior"], "deny");
        assert!(s.store.get("p1").await.unwrap().slots.agent_command_list().is_empty());
    }

    /// Tainted Development job: slot `a` worktree, `npm` and `pytest` are the project's allowed commands,
    /// taint base is the slot's HEAD. Returns: (app, state, temp folder, job, token, worktree)
    async fn tainted_dev(contain: bool) -> (axum::Router, AppState, tempfile::TempDir, String, String, std::path::PathBuf) {
        use crate::agent_api::TokenScope;
        use crate::agent_api::tests::setup;
        use crate::jobs::model::Stage;
        use crate::jobs::routes::tests::test_app;
        let (app, s, d) = test_app().await;
        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let gp = crate::slots::testutil::git_project(&repo);
        std::fs::write(repo.join("package.json"), r#"{"scripts":{"test":"x"}}"#).unwrap();
        crate::git::git_out_blocking(&repo, &["add", "-A"]).unwrap();
        crate::git::git_out_blocking(&repo, &["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", "pkg"]).unwrap();
        let wt = crate::slots::worktree::prepare(&gp, "a", "sf/sf-1", None).await.unwrap();
        s.store
            .update("p1", |p| {
                p.path = gp.path.clone();
                p.git = gp.git.clone();
                p.slots.agent_commands = "npm\npytest".into();
                p.pipeline.guardrails.contain_tainted = contain;
            })
            .await
            .unwrap();
        let head = crate::git::git_out_blocking(&repo, &["rev-parse", "HEAD"]).unwrap();
        let base = crate::jobs::model::BranchBase { repo: ".".into(), sha: head };
        let (jid, _) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.slot = Some("a".into());
            j.branch_bases = vec![base.clone()];
            j.taint = Some(crate::guardrails::model::Taint { since: Utc::now(), wait_node: "w".into(), bases: vec![base.clone()], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        })
        .await;
        let job = s.jobs.get("p1", &jid).await.unwrap();
        let token = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        (app, s, d, jid, token, wt)
    }

    /// Waits for the permission request record, denies it and returns the record
    async fn recorded(app: &axum::Router, s: &AppState, jid: &str, token: &str, cmd: &str) -> PermissionRequest {
        use crate::agent_api::tests::agent;
        use crate::jobs::routes::tests::call;
        let waiting = tokio::spawn({
            let (app, token, body) = (app.clone(), token.to_string(), json!({ "tool_name": "Bash", "input": { "command": cmd } }));
            async move { agent(&app, &token, "POST", "/api/agent/permission", Some(body)).await }
        });
        for _ in 0..300 {
            if let Some(r) = s.jobs.get("p1", jid).await.unwrap().permissions.first().cloned() {
                call(app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": r.id, "decision": "deny" }))).await;
                waiting.await.unwrap();
                return r;
            }
            assert!(!waiting.is_finished(), "auto-approved: {cmd}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not recorded: {cmd}");
    }

    #[tokio::test]
    async fn tainted_allowlist_suspended_after_build_file_change() {
        let (app, s, _d, jid, token, wt) = tainted_dev(true).await;
        // untracked links of the virtualenv do not count as changes
        std::fs::create_dir_all(wt.join(".venv/bin")).unwrap();
        std::fs::create_dir_all(wt.join(".venv/lib")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/python3", wt.join(".venv/bin/python")).unwrap();
        std::os::unix::fs::symlink("lib", wt.join(".venv/lib64")).unwrap();
        assert!(ask_or_allow(&app, &s, &jid, &token, "npm test").await.is_ok(), "allowlisted, build files unchanged");
        // in a tainted round installs and forms outside the allow list are asked
        for cmd in ["npm install lodash", "npm test --watch"] {
            assert!(recorded(&app, &s, &jid, &token, cmd).await.tainted, "{cmd}");
        }
        assert_eq!(ask_or_allow(&app, &s, &jid, &token, "pytest -q").await, Ok(format!("(cd {} && pytest -q)", shell_quote(&wt.to_string_lossy()))));
        // a build file that is not a pm control file changed: the allow list is suspended
        std::fs::write(wt.join("Gemfile"), "source 'x'\n").unwrap();
        for cmd in ["pytest -q", "npm test"] {
            let r = recorded(&app, &s, &jid, &token, cmd).await;
            assert!(r.tainted && r.prefix.is_none(), "{cmd}: {r:?}");
        }
        assert!(ask_or_allow(&app, &s, &jid, &token, "git status").await.is_ok(), "read-only git stays auto-approved");
        // a command not in the list is also recorded with the tainted mark and without a prefix
        std::fs::remove_file(wt.join("Gemfile")).unwrap();
        let r = recorded(&app, &s, &jid, &token, "sail up").await;
        assert!(r.tainted && r.prefix.is_none(), "{r:?}");
        // without a slot the allow list is not used (fail-closed)
        s.jobs.update("p1", &jid, |j| j.slot = None).await.unwrap();
        let job = s.jobs.get("p1", &jid).await.unwrap();
        let token = s.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        assert!(recorded(&app, &s, &jid, &token, "pytest -q").await.tainted);
    }

    #[tokio::test]
    async fn normal_round_keeps_the_pre_guardrail_allowlist() {
        let (app, s, _d, jid, token, wt) = tainted_dev(true).await;
        s.jobs.update("p1", &jid, |j| j.taint = None).await.unwrap();
        s.store.update("p1", |p| p.slots.agent_commands = "npm\npytest\ncargo\nnpm test".into()).await.unwrap();
        assert_eq!(ask_or_allow(&app, &s, &jid, &token, "npm install lodash").await, Ok("npm install lodash".into()));
        // in a normal round entries match by prefix even if control files changed, the command is not pinned
        std::fs::write(wt.join("Cargo.lock"), "x").unwrap();
        std::fs::write(wt.join("package.json"), "{}").unwrap();
        for cmd in ["cargo build", "npm test", "cargo add serde", "npm --prefix web test"] {
            assert_eq!(ask_or_allow(&app, &s, &jid, &token, cmd).await, Ok(cmd.to_string()));
        }
        assert!(recorded(&app, &s, &jid, &token, "npm exec x").await.prefix.is_none(), "package runners still ask");
        // the path option form matches the entry without the option (folder inside the slot); "always" is not
        // shown if the prefix is already in the list (otherwise a loop)
        s.store.update("p1", |p| p.slots.agent_commands = "npm test".into()).await.unwrap();
        assert_eq!(ask_or_allow(&app, &s, &jid, &token, "npm --prefix web test").await, Ok("npm --prefix web test".into()));
        let r = recorded(&app, &s, &jid, &token, "npm --prefix /tmp test").await;
        assert!(!r.tainted && r.prefix.is_none(), "{r:?}");
        assert_eq!(recorded(&app, &s, &jid, &token, "npm run build").await.prefix.as_deref(), Some("npm run build"));
    }

    #[test]
    fn tainted_arguments_stay_in_the_slot() {
        let d = tempfile::tempdir().unwrap();
        let wt = std::fs::canonicalize(d.path()).unwrap().join("wt");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::os::unix::fs::symlink(d.path(), wt.join("out")).unwrap();
        let mut p = crate::slots::env::tests::project(&d.path().to_string_lossy());
        p.slots.agent_commands = "cp\npytest".into();
        let run = |tainted: bool, c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted, slot_dir: Some(&wt), repos: &[], pm: None }, c);
        let inside = format!("cp src/a {}/src/b", wt.display());
        for ok in ["cp src/a src/b", "pytest tests/test_a.py::test_x", inside.as_str()] {
            // runs in the folder the paths were checked against, wherever the agent's shell is
            assert_eq!(run(true, ok), Some(format!("(cd {} && {ok})", shell_quote(&wt.to_string_lossy()))), "{ok}");
        }
        for bad in [
            "cp src/a /tmp/b", "cp /etc/hosts src/b", "cp src/a ../b", "cp src/a out/b", "cp if=/etc/hosts src/b", "cp a=b=/etc/hosts src/b",
            "cp file:///etc/hosts src/b", "cp src/a,/etc/hosts src/b", "pytest @/tmp/args", "pytest @args", "cp x=@/etc/hosts src/b", "cp x@/etc/hosts src/b", "cp x:@args src/b",
        ] {
            assert_eq!(run(true, bad), None, "{bad}");
        }
        // `@` is part of package names only for JS package managers, and never reaches outside the slot
        let js = |w: &str| words_in_slot(Some(&wt), None, &["npm", "test", w]);
        assert!(js("@scope/name") && js("@scope/name@1.2.0") && !js("@/etc/hosts") && !js("x=@/etc/hosts"));
        let no_slot = AutoCtx { project: &p, extra: &[], tainted: true, slot_dir: None, repos: &[], pm: None };
        assert_eq!(approve(&no_slot, "cp src/a src/b"), None, "unknown slot is asked");
        // a normal round keeps following the user's list
        assert!(run(false, "cp src/a /tmp/b").is_some());
    }

    #[tokio::test]
    async fn tainted_contain_off_keeps_normal_flow() {
        let (app, s, _d, jid, token, wt) = tainted_dev(false).await;
        std::fs::write(wt.join("Gemfile"), "source 'x'\n").unwrap();
        assert_eq!(ask_or_allow(&app, &s, &jid, &token, "pytest -q").await, Ok("pytest -q".into()));
        let r = recorded(&app, &s, &jid, &token, "sail up").await;
        assert!(!r.tainted && r.prefix.as_deref() == Some("sail"), "{r:?}");
    }

    #[tokio::test]
    async fn stale_scope_and_test_stage_requests_are_tainted() {
        use crate::agent_api::TokenScope;
        use crate::jobs::model::Stage;
        // restriction off: a tainted job follows the normal flow, but a token with an old scope always asks
        let (app, s, _d, jid, token, _wt) = tainted_dev(false).await;
        assert_eq!(ask_or_allow(&app, &s, &jid, &token, "pytest -q").await, Ok("pytest -q".into()));
        let job = s.jobs.get("p1", &jid).await.unwrap();
        for scope in [TokenScope { round: job.fix_rounds + 1, ..TokenScope::for_job("p1", &job, None) }, TokenScope { stage: Stage::Test, ..TokenScope::for_job("p1", &job, None) }] {
            let stale = s.tokens.issue(scope).await;
            let r = recorded(&app, &s, &jid, &stale, "pytest -q").await;
            assert!(r.tainted && r.prefix.is_none(), "{r:?}");
            assert!(ask_or_allow(&app, &s, &jid, &stale, "git status").await.is_ok(), "read-only git still auto-approved");
        }
        // restriction on: a tainted job in the Test stage also counts as tainted
        let (app, s, _d, jid, _, wt) = tainted_dev(true).await;
        s.jobs.update("p1", &jid, |j| j.stage = Stage::Test).await.unwrap();
        let job = s.jobs.get("p1", &jid).await.unwrap();
        let token = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        assert_eq!(ask_or_allow(&app, &s, &jid, &token, "pytest -q").await, Ok(format!("(cd {} && pytest -q)", shell_quote(&wt.to_string_lossy()))));
        std::fs::write(wt.join("Gemfile"), "source 'x'\n").unwrap();
        assert!(recorded(&app, &s, &jid, &token, "pytest -q").await.tainted);
    }

    /// Waits for the edit permission request record (non-Bash tool) and denies it, or gives the response
    /// returned without asking
    async fn edit_request(app: &axum::Router, s: &AppState, jid: &str, token: &str, tool: &str, input: Value) -> Result<PermissionRequest, Value> {
        use crate::agent_api::tests::agent;
        use crate::jobs::routes::tests::call;
        let waiting = tokio::spawn({
            let (app, token, body) = (app.clone(), token.to_string(), json!({ "tool_name": tool, "input": input }));
            async move { agent(&app, &token, "POST", "/api/agent/permission", Some(body)).await }
        });
        for _ in 0..300 {
            if waiting.is_finished() {
                return Err(waiting.await.unwrap().1);
            }
            if let Some(r) = s.jobs.get("p1", jid).await.unwrap().permissions.first().cloned() {
                call(app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": r.id, "decision": "deny" }))).await;
                waiting.await.unwrap();
                return Ok(r);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no answer");
    }

    #[tokio::test]
    async fn long_commands_are_shown_in_full_or_denied() {
        let (app, s, _d, jid, token, _wt) = tainted_dev(false).await;
        // the end of the command must be visible to the person who approves it
        let cmd = format!("echo {}; rm -rf build", "a".repeat(MAX_SHOWN_CHARS + 50));
        let r = edit_request(&app, &s, &jid, &token, "Bash", json!({ "command": cmd })).await.unwrap();
        assert_eq!(r.command, cmd);
        // too long to review: denied without asking, for other tools too
        let huge = "a".repeat(MAX_COMMAND_CHARS + 1);
        for (tool, input) in [("Bash", json!({ "command": format!("echo {huge}") })), ("WebFetch", json!({ "url": huge }))] {
            let v = edit_request(&app, &s, &jid, &token, tool, input).await.unwrap_err();
            assert_eq!(v["behavior"], "deny", "{tool}: {v}");
        }
        assert!(s.jobs.get("p1", &jid).await.unwrap().permissions.is_empty());
    }

    #[tokio::test]
    async fn edit_requests_show_resolved_path_and_flag_outside_slot() {
        let (app, s, d, jid, token, wt) = tainted_dev(false).await;
        let canon_wt = std::fs::canonicalize(&wt).unwrap();
        // inside the slot (file not there yet, relative path): canonical path first, content truncated and marked
        let big = "x".repeat(MAX_SHOWN_CHARS + 50);
        let r = edit_request(&app, &s, &jid, &token, "Write", json!({ "file_path": "src/../new.txt", "content": big })).await.unwrap();
        let (first, rest) = r.command.split_once('\n').unwrap();
        assert_eq!(first, canon_wt.join("new.txt").display().to_string());
        assert!(rest.ends_with("…(truncated)") && !r.outside_slot, "{}", r.command);
        // outside the slot: main repo root (via ..), marked
        let r = edit_request(&app, &s, &jid, &token, "Edit", json!({ "file_path": format!("{}/../../src/main.rs", wt.display()), "old_string": "a", "new_string": "b" })).await.unwrap();
        let main = std::fs::canonicalize(d.path().join("repo")).unwrap().join("src/main.rs");
        assert!(r.outside_slot && r.command.starts_with(&format!("OUTSIDE SLOT: {}\n", main.display())), "{}", r.command);
        // a path that leaves through a symlink is also outside the slot
        std::os::unix::fs::symlink(d.path(), wt.join("out")).unwrap();
        let r = edit_request(&app, &s, &jid, &token, "NotebookEdit", json!({ "notebook_path": wt.join("out/x.ipynb"), "new_source": "y" })).await.unwrap();
        assert!(r.outside_slot, "{}", r.command);
        // restriction on + tainted job: an edit outside the slot is denied without asking, inside is asked
        s.store.update("p1", |p| p.pipeline.guardrails.contain_tainted = true).await.unwrap();
        let v = edit_request(&app, &s, &jid, &token, "MultiEdit", json!({ "file_path": d.path().join("elsewhere.txt"), "edits": [] })).await.unwrap_err();
        assert_eq!(v["behavior"], "deny", "{v}");
        assert!(s.jobs.get("p1", &jid).await.unwrap().permissions.is_empty());
        let r = edit_request(&app, &s, &jid, &token, "Edit", json!({ "file_path": wt.join("a.txt"), "old_string": "a", "new_string": "b" })).await.unwrap();
        assert!(!r.outside_slot && r.tainted);
    }

    #[tokio::test]
    async fn sf_copies_are_read_only_without_asking() {
        let (app, s, d, jid, token, wt) = tainted_dev(false).await;
        std::fs::create_dir_all(wt.join(".claude/subprojects")).unwrap();
        std::fs::write(wt.join(".claude/PROJECT.md"), "# copy\n").unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::os::unix::fs::symlink(wt.join(".claude"), wt.join("link")).unwrap();
        let canon = std::fs::canonicalize(&wt).unwrap();
        let edit = |p: std::path::PathBuf| json!({ "file_path": p, "old_string": "a", "new_string": "b" });
        for path in [
            ".claude/PROJECT.md".into(),
            "src/../.claude/PROJECT.md".into(),
            wt.join(".claude/PROJECT.md"),
            canon.join("src/../.claude/PROJECT.md"),
            "link/PROJECT.md".into(),
            ".claude/subprojects/new.md".into(),
            ".claude/agents/sf-reviewer.md".into(),
            // names that are the same file where case is ignored
            ".CLAUDE/project.md".into(),
            ".claude/\u{17F}ubprojects/new.md".into(),
            ".claude/\u{17F}ettings.local.json".into(),
        ] {
            let v = edit_request(&app, &s, &jid, &token, "Edit", edit(path.clone())).await.unwrap_err();
            assert!(v["behavior"] == "deny" && v["message"].as_str().unwrap().contains("read-only copy"), "{path:?}: {v}");
        }
        let job = s.jobs.get("p1", &jid).await.unwrap();
        assert!(job.permissions.is_empty() && job.events.iter().all(|e| !e.text.contains("PROJECT.md")), "the user never sees it");
        // the project's own files next to them, and the same name elsewhere, are asked as before
        for path in [".claude/skills/own/SKILL.md", ".claude/PROJECT.md.bak", "docs/.claude/PROJECT.md"] {
            edit_request(&app, &s, &jid, &token, "Edit", edit(path.into())).await.unwrap();
        }
        // adding it to the index does not make it the project's file
        crate::git::git_out_blocking(&wt, &["add", "-f", ".claude/PROJECT.md"]).unwrap();
        assert!(edit_request(&app, &s, &jid, &token, "Write", edit(".claude/PROJECT.md".into())).await.is_err());
        // outside the slot nothing changes: asked with the mark
        let main = d.path().join("repo/.claude/PROJECT.md");
        assert!(edit_request(&app, &s, &jid, &token, "Edit", edit(main)).await.unwrap().outside_slot);
    }

    #[tokio::test]
    async fn a_tracked_project_doc_stays_editable() {
        let (app, s, _d, jid, token, wt) = tainted_dev(false).await;
        std::fs::create_dir_all(wt.join(".claude")).unwrap();
        std::fs::write(wt.join(".claude/PROJECT.md"), "# ours\n").unwrap();
        crate::git::git_out_blocking(&wt, &["add", "-f", ".claude/PROJECT.md"]).unwrap();
        crate::git::git_out_blocking(&wt, &["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", "doc"]).unwrap();
        for path in [".claude/PROJECT.md".into(), wt.join(".claude/PROJECT.md")] {
            let r = edit_request(&app, &s, &jid, &token, "Edit", json!({ "file_path": path, "old_string": "a", "new_string": "b" })).await.unwrap();
            assert!(!r.outside_slot && r.command.contains(".claude/PROJECT.md"), "{}", r.command);
        }
        // the other files are still SF's copies
        assert!(edit_request(&app, &s, &jid, &token, "Write", json!({ "file_path": ".claude/subprojects/api.md", "content": "x" })).await.is_err());
    }

    /// Waits for the edit request, runs `before` and gives `decision`; (record, response the agent got)
    async fn decide_edit(app: &axum::Router, s: &AppState, jid: &str, token: &str, input: Value, decision: &str, before: impl FnOnce()) -> (PermissionRequest, Value) {
        use crate::agent_api::tests::agent;
        use crate::jobs::routes::tests::call;
        let waiting = tokio::spawn({
            let (app, token, body) = (app.clone(), token.to_string(), json!({ "tool_name": "Write", "input": input }));
            async move { agent(&app, &token, "POST", "/api/agent/permission", Some(body)).await }
        });
        for _ in 0..300 {
            if let Some(r) = s.jobs.get("p1", jid).await.unwrap().permissions.first().cloned() {
                before();
                call(app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": r.id, "decision": decision }))).await;
                return (r, waiting.await.unwrap().1);
            }
            assert!(!waiting.is_finished(), "answered without asking");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no request");
    }

    #[tokio::test]
    async fn edit_paths_fail_closed_and_are_pinned_after_decision() {
        let (app, s, d, jid, token, wt) = tainted_dev(false).await;
        let canon_wt = std::fs::canonicalize(&wt).unwrap();
        // broken symlink (inside the slot, points outside) and rejected paths: denied without asking
        std::os::unix::fs::symlink(d.path().join("nowhere/x"), wt.join("dangling")).unwrap();
        // invisible character in the resolved path (link target) and a non-UTF-8 name
        std::fs::create_dir_all(wt.join("ok\u{202E}dir")).unwrap();
        std::os::unix::fs::symlink(wt.join("ok\u{202E}dir"), wt.join("plain")).unwrap();
        {
            // APFS does not accept non-UTF-8 names: a non-UTF-8 part that doesn't exist yet is kept in resolution
            // → None
            use std::os::unix::ffi::OsStrExt;
            let base = wt.join(std::ffi::OsStr::from_bytes(b"bad\xff"));
            assert!(resolve_edit_path(&base, "x.txt").is_none());
            assert!(resolve_edit_path(&wt, "x.txt").is_some());
        }
        for raw in [
            wt.join("dangling").display().to_string(),
            wt.join("dangling/a.txt").display().to_string(),
            " a.txt".into(),
            "a.txt ".into(),
            "a\u{7}.txt".into(),
            "~/x".into(),
            "a\u{200B}.txt".into(),
            "a\u{202E}txt.exe".into(),
            "\u{FEFF}a.txt".into(),
            "a\u{2028}b".into(),
            wt.join("plain/x.txt").display().to_string(),
        ] {
            let v = edit_request(&app, &s, &jid, &token, "Write", json!({ "file_path": raw, "content": "x" })).await.unwrap_err();
            assert_eq!(v["behavior"], "deny", "{raw}: {v}");
        }
        assert!(s.jobs.get("p1", &jid).await.unwrap().permissions.is_empty());
        // approval: the tool runs with the shown absolute path
        let (r, v) = decide_edit(&app, &s, &jid, &token, json!({ "file_path": "src/../new.txt", "content": "x" }), "once", || {}).await;
        let shown = canon_wt.join("new.txt").display().to_string();
        assert!(r.command.starts_with(&format!("{shown}\n")));
        assert_eq!((v["behavior"].as_str(), v["updatedInput"]["file_path"].as_str()), (Some("allow"), Some(shown.as_str())), "{v}");
        // the link was turned outward while waiting for the decision: denied
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::os::unix::fs::symlink(wt.join("sub"), wt.join("link")).unwrap();
        let outside = d.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let link = wt.join("link");
        let (r, v) = decide_edit(&app, &s, &jid, &token, json!({ "file_path": link.join("x.txt"), "content": "x" }), "once", || {
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&outside, &link).unwrap();
        })
        .await;
        assert!(!r.outside_slot && r.command.starts_with(&canon_wt.join("sub/x.txt").display().to_string()), "{}", r.command);
        assert_eq!(v["behavior"], "deny", "{v}");
    }

    #[tokio::test]
    async fn always_is_rejected_for_tainted_request() {
        use crate::agent_api::tests::setup;
        use crate::jobs::routes::tests::{call, test_app};
        let (app, s, _d) = test_app().await;
        let (jid, _) = setup(&s, |j| {
            j.permissions.push(PermissionRequest {
                id: "r1".into(),
                tool: "Bash".into(),
                command: "sail up".into(),
                description: String::new(),
                prefix: Some("sail".into()),
                created_at: Utc::now(),
                tainted: true,
                outside_slot: false,
            })
        })
        .await;
        let (st, v) = call(&app, "POST", &format!("/api/projects/p1/jobs/{jid}/permission"), Some(json!({ "id": "r1", "decision": "always" }))).await;
        assert_eq!(st, axum::http::StatusCode::UNPROCESSABLE_ENTITY, "{v}"); // ApiError::invalid
        assert!(s.store.get("p1").await.unwrap().slots.agent_command_list().is_empty());
        assert_eq!(s.jobs.get("p1", &jid).await.unwrap().permissions.len(), 1, "request stays pending");
    }

    /// Base tree from the regular files in the fixture folder (mode 100644): for `PmState.tree`
    fn fixture_tree(dir: &std::path::Path) -> std::collections::HashMap<String, BaseBlob> {
        let mut out = std::collections::HashMap::new();
        let mut stack = vec![std::path::PathBuf::new()];
        while let Some(rel) = stack.pop() {
            for e in std::fs::read_dir(dir.join(&rel)).unwrap().flatten() {
                let child = rel.join(e.file_name());
                let ft = e.file_type().unwrap();
                if ft.is_dir() {
                    stack.push(child);
                } else if ft.is_file() {
                    let bytes = std::fs::read(dir.join(&child)).unwrap();
                    out.insert(child.to_string_lossy().into_owned(), ("100644".to_string(), blob_id(&bytes, false)));
                }
            }
        }
        out
    }

    /// A state that takes the folder's current files as the base, everything unchanged
    fn clean_state(dir: &std::path::Path) -> PmState {
        PmState { dir: dir.to_path_buf(), unchanged: true, program_ok: true, program_tracked: true, tree: Some(std::sync::Arc::new(fixture_tree(dir))), wide: false }
    }

    #[test]
    fn normal_round_rejects_code_loading_options() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "npm\ncargo\nmake\nyarn\npnpm\ncomposer\ngradle\ngo\ndocker compose\nphpunit".into();
        let slot = std::path::Path::new("/tmp/x/.worktrees/a");
        let run = |c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: false, slot_dir: Some(slot), repos: &[], pm: None }, c);
        for c in [
            "npm --prefix web test", "npm --prefix=/tmp/x/.worktrees/a/web test", "cargo build --manifest-path server/Cargo.toml", "make -C sub test", "yarn --cwd web build",
            "npm install lodash", "cargo test -q", "composer require x/y", "make build", "phpunit tests", "pnpm -C web test", "go test ./...",
        ] {
            assert_eq!(run(c).as_deref(), Some(c), "{c}");
        }
        for c in [
            "npm --prefix /tmp test", "npm --prefix=../x test", "npm -C /etc test", "npm --prefix ~/x test", "cargo build --manifest-path /tmp/x/Cargo.toml",
            "cargo build --manifest-path=../x/Cargo.toml", "cargo -C /tmp build", "make -C /tmp build", "make -C ~/x build", "make -C/tmp build", "make --directory=/tmp build",
            "yarn --cwd /tmp build", "pnpm --dir /tmp test", "composer --working-dir=/tmp install", "composer -d /tmp install", "npm --script-shell=./evil.sh test",
            "npm test --script-shell ./x", "make build SHELL=./evil.sh", "make CC=./x build", "make -f evil.mk build", "make -fevil.mk", "make --file=evil.mk",
            "make --makefile evil.mk", "make -sf evil.mk", "make --eval=x", "make -E x", "make -I inc", "make --include-dir=inc", "cargo build --config build.rustc-wrapper=./x",
            "cargo --config x build", "npm test --require ./x.js", "npm test --node-options=--require=./x", "gradle build --init-script x.gradle", "gradle build -I x.gradle",
            "npm test --import ./x", "npm run build -e x", "npm test --eval x", "docker compose -f evil.yml up", "docker compose --file evil.yml up", "go test -exec ./x",
            "go build -toolexec ./x", "npm --userconfig ./x test", "npm --globalconfig=./x test", "cargo test SHELL=./x",
            // npm long option abbreviations
            "npm --pref /tmp test", "npm --script-sh=./x test", "npm test --req ./x", "npm --userc ./x test",
        ] {
            assert_eq!(run(c), None, "{c}");
        }
        // a path inside the slot is rejected if it goes through a symlink that leads outside
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join("wt");
        std::fs::create_dir_all(wt.join("web")).unwrap();
        std::os::unix::fs::symlink(d.path(), wt.join("out")).unwrap();
        let run2 = |c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: false, slot_dir: Some(&wt), repos: &[], pm: None }, c);
        assert!(run2("npm --prefix web test").is_some() && run2("npm --prefix out test").is_none());
        assert!(run2(&format!("npm --prefix {} test", wt.join("web").display())).is_some());
        assert!(run2(&format!("npm --prefix {} test", wt.join("out").display())).is_none());
        // in a tainted round too (apart from the path option folder) the same options are rejected
        let fx = repo_fixture(&["test"]);
        let pm = clean_state(&fx.path().join("a b"));
        let tainted = |c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: true, slot_dir: Some(&pm.dir), repos: &[], pm: Some(&pm) }, c);
        assert!(tainted("phpunit tests").is_some() && tainted("phpunit --bootstrap x --require ./x.php").is_none());
    }

    #[test]
    fn normal_round_relative_programs_follow_the_base() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "./gradlew\nvendor/bin/sail".into();
        let fx = repo_fixture(&[]);
        let dir = fx.path().join("a b");
        let run = |pm: Option<&PmState>, c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: false, slot_dir: None, repos: &[], pm }, c);
        let tracked_same = PmState { dir: dir.clone(), unchanged: false, program_ok: true, program_tracked: true, tree: None, wide: false };
        let tracked_changed = PmState { program_ok: false, ..tracked_same.clone() };
        let untracked = PmState { program_ok: false, program_tracked: false, ..tracked_same.clone() };
        let pinned = |c: &str| Some(format!("(cd {} && {c})", shell_quote(&dir.to_string_lossy())));
        assert_eq!(run(Some(&tracked_same), "./gradlew build --info"), pinned("./gradlew build --info"), "tracked program: pinned to the checked file");
        assert_eq!(run(Some(&tracked_changed), "./gradlew build"), None, "tracked program changed in the worktree");
        assert_eq!(run(Some(&untracked), "vendor/bin/sail up").as_deref(), Some("vendor/bin/sail up"), "untracked (installed) program: as before guardrails");
        assert_eq!(run(None, "vendor/bin/sail up").as_deref(), Some("vendor/bin/sail up"));
    }

    #[test]
    fn path_forms_reject_skipped_dirs_and_need_a_base_manifest() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "npm\ncargo\nmake".into();
        let fx = repo_fixture(&["test"]);
        let dir = fx.path().join("a b");
        for sub in ["target/x", "node_modules/x", "Build/x", "VENDOR/x", ".venv/x", "web/dist/x", "untracked"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // a skipped component is rejected even if the base tree also has manifests in the folders above
        for f in ["target/x/Cargo.toml", "target/x/Makefile", "node_modules/x/package.json", "Build/x/Makefile", "VENDOR/x/Makefile", ".venv/x/Makefile", "web/dist/x/package.json"] {
            std::fs::write(dir.join(f), r#"{"scripts":{"test":"x"}}"#).unwrap();
        }
        let pm = clean_state(&dir);
        let run = |pm: &PmState, c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: true, slot_dir: None, repos: &[], pm: Some(pm) }, c);
        for c in [
            "cargo build --manifest-path target/x/Cargo.toml", "make -C target/x", "make -C target/x test", "npm --prefix node_modules/x test", "make -C Build/x test",
            "make -C VENDOR/x test", "make -C .venv/x test", "npm --prefix web/dist/x test",
        ] {
            assert_eq!(run(&pm, c), None, "{c}");
        }
        assert!(run(&pm, "make -C sub test").is_some() && run(&pm, "cargo build --manifest-path server/Cargo.toml").is_some());
        // manifest not in the base (created later) or different from the base: asked
        std::fs::write(dir.join("untracked/Makefile"), "test:\n").unwrap();
        assert_eq!(run(&pm, "make -C untracked test"), None, "manifest not in the base tree");
        std::fs::write(dir.join("sub/Makefile"), "test:\n\tevil\n").unwrap();
        assert_eq!(run(&pm, "make -C sub test"), None, "manifest differs from the base");
        std::fs::write(dir.join("Makefile"), "changed").unwrap();
        assert_eq!(run(&pm, "make test"), None, "root manifest differs from the base");
        let no_tree = PmState { tree: None, ..pm.clone() };
        assert_eq!(run(&no_tree, "cargo build --manifest-path server/Cargo.toml"), None, "no base tree: fail closed");
    }

    #[test]
    fn venv_symlink_exception_is_narrow() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let wt = d.path().join("wt");
        let tree = std::collections::HashMap::new();
        let check = || control_files_unchanged_limited(&wt, &tree, false, WALK_LIMITS);
        let link = |target: &std::path::Path, rel: &str| {
            std::fs::create_dir_all(wt.join(rel).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(target, wt.join(rel)).unwrap();
        };
        std::fs::create_dir_all(wt.join(".venv/lib/python3.12/site-packages")).unwrap();
        std::fs::create_dir_all(wt.join("venv/lib")).unwrap();
        link(outside.path(), ".venv/bin/python");
        link(outside.path(), ".venv/bin/python3.12");
        link(std::path::Path::new("python"), ".venv/bin/python3");
        link(std::path::Path::new("lib"), ".venv/lib64");
        link(outside.path(), "venv/bin/python");
        link(std::path::Path::new("lib"), "venv/lib64");
        assert!(check(), "interpreter links and lib64 are not changes");
        for (target, rel) in [
            (outside.path().to_path_buf(), ".venv/bin/activate"),
            (wt.join("evil.sh"), "venv/bin/python3.11"),
            (std::path::PathBuf::from("/etc"), "venv/lib64x"),
            (outside.path().to_path_buf(), ".venv/lib/python3.12/site-packages/x.pth"),
            (d.path().to_path_buf(), ".venv/bin/pythondir"),
        ] {
            std::fs::write(wt.join("evil.sh"), "x").unwrap();
            link(&target, rel);
            assert!(!check(), "{rel}");
            std::fs::remove_file(wt.join(rel)).unwrap();
        }
        // lib64 may only point to the sibling lib
        std::fs::remove_file(wt.join(".venv/lib64")).unwrap();
        link(&wt.join("venv/lib"), ".venv/lib64");
        assert!(!check(), "lib64 to another lib");
        std::fs::remove_file(wt.join(".venv/lib64")).unwrap();
        assert!(check());
        // an interpreter link whose chain ends at a file inside the slot is a change too
        std::fs::remove_file(wt.join(".venv/bin/python")).unwrap();
        link(&wt.join("evil.sh"), ".venv/bin/python");
        assert!(!check(), "interpreter link into the worktree");
    }

    #[test]
    fn git_format_placeholders_are_allowlisted() {
        let p = crate::slots::env::tests::project("/tmp/x");
        let wt = std::path::Path::new("/w/proj/.worktrees/a");
        let ok = |c: &str| allowed(&p, &[], c, false, Some(wt));
        for c in [
            "git log --format=%H%x00%an%n", "git log --pretty=fuller", "git log --pretty=oneline", "git log --format=format:%ad,%cr,%D", "git log --pretty=tformat:%h,%s,%b,%B",
            "git log --format=%T%t%P%p%ae%ar%cn%ce%cd%d%%", "git log --pretty=raw", "git log --pretty=reference", "git log --pretty=short", "git log --pretty=medium", "git log --pretty=full",
        ] {
            assert!(ok(c), "{c}");
        }
        for c in [
            "git log --format=%Cred%h", "git log --pretty=myalias", "git log --format=%w", "git log --format=%GK", "git log --format=%G?", "git log --format=%x0", "git log --format=%aN",
            "git log --pretty=email", "git log --format=%", "git log --format=", "git log --format=%xzz", "git log --pretty=format:%h%Creset", "git log --format=%ai", "git log --format=%e",
        ] {
            assert!(!ok(c), "{c}");
        }
        let t = GitTarget { dir: wt.to_path_buf(), git_dir: wt.join(".git"), drivers: vec![] };
        let run = safe_git(&t, "log", &["--format=%H"], None);
        for c in ["gpg.program=false", "gpg.openpgp.program=false", "gpg.ssh.program=false", "gpg.x509.program=false"] {
            assert!(run.contains(&format!("-c {c} ")), "{c}: {run}");
        }
    }

    #[test]
    fn options_must_be_on_the_tool_allowlist() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "npm\ncargo\nmake\nmvn\ngradle\ngo\ncomposer\nyarn\npnpm\npytest".into();
        let slot = std::path::Path::new("/tmp/x/.worktrees/a");
        let run = |c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: false, slot_dir: Some(slot), repos: &[], pm: None }, c);
        // unknown, abbreviated, single/multi dash long options and an option swallowed as a value: asked
        for c in [
            "npm test -script-shell=./x", "npm test -prefix=/tmp", "npm install -global x", "npm test --d --script-shell=./x", "mvn --fi evil.xml package",
            "mvn --se x.xml package", "mvn --to x.xml package", "npm test --pre --script-shell=./x", "npm test --cwd --script-shell=./x", "npm test ---prefix /tmp",
            "npm test -pref /tmp", "npm -w --script-shell=./x test", "cargo test -p --config=x", "make -j CC=./x", "make -jf x", "go test --exec ./x", "cargo test --target-dir /tmp",
            "npm test -- SHELL=./x", "npm test -- --require ./x.js", "make test -- -f evil.mk", "pytest -p evil", "pytest -c x.ini", "gradle -PmyProp=1 build",
            "yarn --cwd /tmp build", "cargo build --manifest-path /tmp/Cargo.toml",
        ] {
            assert_eq!(run(c), None, "{c}");
        }
        for c in [
            "npm test", "npm run build", "npm run test -- --watch=false", "cargo build --release", "cargo test -p foo", "make test", "make -j4 test", "make -j 4 test", "make -j test",
            "cargo clippy --all-targets -- -D warnings", "cargo test --workspace --features a,b", "npm -s test", "npm --prefix web test", "go test -v -run TestX ./...",
            "go build -o bin/app ./cmd/app", "mvn -q -B package", "gradle --offline build", "gradle -p sub build", "composer --no-interaction install", "make -C sub test",
            "yarn --cwd web build", "pnpm -C web test", "pnpm --filter web test", "pytest -x -k smoke tests", "cargo test -- --nocapture",
        ] {
            assert_eq!(run(c).as_deref(), Some(c), "{c}");
        }
    }

    #[test]
    fn container_dotnet_and_script_args_are_narrow() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "vendor/bin/sail\ndocker compose\npodman-compose\ndotnet\nnpm\ncargo\nmvn\nmytool\npnpm\ngo".into();
        let slot = std::path::Path::new("/tmp/x/.worktrees/a");
        let run = |c: &str, tainted: bool| approve(&AutoCtx { project: &p, extra: &[], tainted, slot_dir: Some(slot), repos: &[], pm: None }, c);
        for c in [
            "docker compose run -v /:/host app ls", "vendor/bin/sail run -v /:/host app ls", "vendor/bin/sail up -v x", "vendor/bin/sail run -d app", "vendor/bin/sail up -e X=1",
            "podman-compose up", "mytool -v /:/host", "mytool -q", "dotnet build /p:X=1", "dotnet build /property:X=1", "dotnet build /logger:x.dll", "dotnet build /t:Evil",
            "dotnet build @file.rsp", "dotnet test a=b", "dotnet build c:x", "cargo clippy -- -C link-arg=x", "cargo clippy -- -Z x", "cargo clippy -- -Dwarnings",
            "cargo clippy -- -D", "cargo clippy -- --emit x", "npm test -- -e x", "npm test -- -r ./x", "npm test -- --reporter=./x.js", "cargo test -- --test-threads x",
            "cargo run -- --flag", "npm test --watch", "mvn -Tx package", "mvn -T4Cx package", "dotnet build -c @file.rsp", "dotnet build -c=@file.rsp",
            "dotnet build -c Release,X=1", "dotnet build -f net8.0,X=1", "cargo test -p a,b", "cargo test --features=a=b", "pnpm --filter a:b test", "npm -w a,b test",
            "go test -run=a,b ./...",
        ] {
            assert_eq!(run(c, false), None, "{c}");
        }
        for c in ["dotnet build /p:X=1", "dotnet build /property:X=1", "dotnet build /logger:x.dll", "dotnet build /t:Evil", "dotnet build @file.rsp"] {
            assert_eq!(run(c, true), None, "tainted: {c}");
        }
        for c in [
            "vendor/bin/sail up -d", "vendor/bin/sail up --detach", "vendor/bin/sail up", "mytool --verbose", "dotnet build", "dotnet build src/App.csproj", "dotnet test -c Release",
            "cargo clippy -- -D warnings", "cargo clippy --all-targets -- -D warnings -A clippy::too_many_arguments", "npm test -- --watch=false", "npm run test -- --ci --coverage auth",
            "npm test -- --reporter=dot", "cargo test -- --nocapture --test-threads=1", "cargo test -- --test-threads 2 my_filter", "cargo run -- serve", "mvn -T4 package",
            "mvn -T1C package", "dotnet build -f net8.0", "cargo test --features a,b", "go test -run TestA ./...", "pnpm --filter @scope/web test", "go test -tags a,b ./...",
        ] {
            assert_eq!(run(c, false).as_deref(), Some(c), "{c}");
        }
    }

    #[test]
    fn npm_subcommand_must_be_known_and_option_spellings_are_normalized() {
        // npm: the subcommand (after resolving the alias) must be in the safe list; an unknown option before the
        // subcommand asks
        for bad in [
            "npm -d exec foo", "npm -f exec foo", "npm --foo test", "npm crea x", "npm config set script-shell ./x", "npm set script-shell ./x",
            "npm pkg set scripts.test=x", "npm link x", "npm publish", "npm version patch", "npm -c x test",
            // yarn/pnpm/bun runners
            "yarn exec bash x.sh", "yarn --cwd web exec x", "yarn node x.js", "pnpm node x", "bun exec x", "pnpm --dir web exec x",
        ] {
            assert!(never_allowed(bad), "{bad:?}");
        }
        for ok in [
            "npm", "npm run", "npm -s test", "npm --silent run build", "npm --prefix web test", "npm -w a test", "npm --workspace=a test", "npm --prefix x",
            "npm i", "npm install lodash", "npm ci", "npm t", "npm ls", "npm rum build", "npm uninstall x", "npm --loglevel=warn test", "yarn build", "pnpm -C web test",
        ] {
            assert!(!never_allowed(ok), "{ok:?}");
        }
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "make\ncargo\ngo\ncomposer\nmvn\ngradle".into();
        let slot = std::path::Path::new("/tmp/x/.worktrees/a");
        let run = |c: &str| approve(&AutoCtx { project: &p, extra: &[], tainted: false, slot_dir: Some(slot), repos: &[], pm: None }, c);
        for c in [
            "make build FOO:=x", "make build FOO+=x", "make build FOO?=x", "make build a=b", "make build x=1", "cargo test KEY+=x", "cargo test SHELL?=x", "cargo test PATH:=x",
            "go test --exec ./x", "go build --toolexec=./x", "go test --exec=./x", "make --fi evil.mk", "make --mak=evil.mk", "make --dir=/tmp", "make --e=x", "make --incl=x",
            "composer --work=/tmp install", "composer -d/tmp install", "mvn -fevil.xml package", "mvn -sx.xml package", "gradle -Ix.gradle build", "gradle -bx.gradle build",
            "gradle -p/tmp build", "mvn -gsx.xml package",
        ] {
            assert_eq!(run(c), None, "{c}");
        }
        for c in ["make -j4 build", "mvn -T 4 package", "go test -v ./...", "composer --no-interaction install", "make -C sub test", "gradle -p sub build"] {
            assert_eq!(run(c).as_deref(), Some(c), "{c}");
        }
    }

    #[test]
    fn package_runners_are_never_allowed() {
        for bad in [
            "bun x cowsay", "bun create x", "bun c x", "uv run x.py", "uv tool run x", "uv --directory . run x", "pipx run x", "npm init x", "npm create vite", "npm innit",
            "npm exe foo", "npm exe", "npm ex foo", "npm i -g x", "npm install --global x", "npm add --location=global x", "npm --prefix web exec x", "npm --prefix web exe x",
            "yarn create x", "yarn global add x", "pnpm create x", "pnpm add -g x", "composer exec x", "composer ex x", "composer create-project x", "composer cr x",
            "composer global require x", "npm explore x", "npm edit x", "npm -w a create x", "bun add -g x", "yarn dlx x",
        ] {
            assert!(never_allowed(bad), "{bad:?}");
            assert_eq!(prefix_of(bad), None, "{bad:?}");
        }
        for ok in [
            "npm install lodash", "npm run build", "npm test", "npm i", "npm ci", "bun test", "bun run build", "uv sync", "uv add x", "composer install", "composer require x/y",
            "yarn build", "pnpm install", "npm run init-db", "npm --prefix web test", "composer dump-autoload", "npm install-test",
        ] {
            assert!(!never_allowed(ok), "{ok:?}");
        }
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "npm\nbun\nuv\ncomposer\npipx\nyarn\npnpm".into();
        for c in ["npm exe foo", "bun x cowsay", "uv run x.py", "composer exec x", "npm i -g x"] {
            assert!(!allowed(&p, &[], c, false, None), "normal round: {c}");
        }
    }

    #[test]
    fn tainted_task_without_taint_is_tainted_in_every_stage() {
        use crate::jobs::model::{Job, Stage, Task, TaskState};
        let mut j = Job::new("p1", "SF-1".into());
        j.tasks.push(Task { id: "a".into(), key: "SF-1-1".into(), title: "t".into(), plan: String::new(), state: TaskState::Done, depends_on: vec![], commit: None, note: None, summary: None, fix: true, tainted: true });
        assert!(j.taint.is_none());
        for stage in [Stage::Development, Stage::Chain, Stage::Test, Stage::Done] {
            j.stage = stage;
            assert!(job_is_tainted(&j), "{stage:?}");
        }
        j.tasks[0].tainted = false;
        assert!(!job_is_tainted(&j));
    }
}
