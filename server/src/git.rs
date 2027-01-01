//! Git detection. Uses the `git` CLI; no C dependency, behaves exactly like the user's
//! git configuration (safe.directory etc.).

use std::path::{Path, PathBuf};

use futures_util::future::join_all;
use tokio::process::Command;

use crate::model::{ApprovedEntry, ConfigEntry, GitCommit, RepoInfo};

/// Folders not entered during a scan (for both speed and noise)
const SKIP_DIRS: &[&str] = &[
    "node_modules", "target", "vendor", "dist", "build", "out", "venv", ".venv",
    "__pycache__", "Pods", "DerivedData", "bin", "obj", "coverage",
];

/// How many levels down to go. 2 = project/x/y
pub const MAX_DEPTH: usize = 2;
/// Limit the scan in very large folders
const MAX_DIRS_VISITED: usize = 4000;

/// Overrides that stop the repo configuration from running commands.
/// Scanned folders are untrusted: a `core.fsmonitor = <command>` setting in a malicious
/// `.git/config` runs the command as soon as `git status` runs.
/// Values given with `-c` take precedence over the repo configuration.
pub(crate) const SAFE_CONFIG: &[&str] = &[
    // `refs/replace/` must not swap objects for other content (global option; comes first)
    "--no-replace-objects",
    "-c", "core.fsmonitor=false",
    "-c", "core.hooksPath=/dev/null",
    "-c", "core.untrackedCache=false",
    "-c", "core.sshCommand=false",
    "-c", "core.pager=cat",
    "-c", "diff.external=",
    "-c", "protocol.allow=never",
    "-c", "credential.helper=",
    "-c", "log.showSignature=false", // gpg.program must not run
];

async fn git(dir: &Path, args: &[&str]) -> Option<String> {
    git_with(dir, &[], args).await
}

async fn git_with(dir: &Path, extra_config: &[String], args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(SAFE_CONFIG)
        .args(extra_config)
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0") // don't lock the index during status
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Runs a git command; on failure puts stderr in the error message. Output is trimmed stdout.
/// `SAFE_CONFIG`, which stops the repo configuration from running commands, applies here too
/// (hooks do not run).
/// Blocking version of `git_out` (for file work inside spawn_blocking).
pub(crate) fn git_out_blocking(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = std::process::Command::new("git")
        .args(SAFE_CONFIG)
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {}: {}", args.first().copied().unwrap_or(""), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) async fn git_out(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .args(SAFE_CONFIG)
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .output()
        .await?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {}: {}", args.first().copied().unwrap_or(""), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `git_out` + extra `-c` arguments (e.g. the output of `neutralize_repo_drivers`).
pub(crate) async fn git_out_with(dir: &Path, extra: &[String], args: &[&str]) -> anyhow::Result<String> {
    git_out_opts(dir, extra, args, false).await
}

/// `git_out_with`; `kill`: if the caller's future is dropped (cancel), the git process is killed too.
/// Used only in SF's own temp folders: a git operation cut off halfway in the user's folder can
/// leave a lock file.
pub(crate) async fn git_out_opts(dir: &Path, extra: &[String], args: &[&str], kill: bool) -> anyhow::Result<String> {
    Ok(git_stdout(dir, extra, args, kill).await?.trim().to_string())
}

/// `git_out_with`, but the output is not trimmed (diffs end with lines that are only spaces)
pub(crate) async fn git_raw(dir: &Path, extra: &[String], args: &[&str]) -> anyhow::Result<String> {
    git_stdout(dir, extra, args, false).await
}

async fn git_stdout(dir: &Path, extra: &[String], args: &[&str], kill: bool) -> anyhow::Result<String> {
    let out = Command::new("git")
        .args(SAFE_CONFIG)
        .args(extra)
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .kill_on_drop(kill)
        .output()
        .await?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {}: {}", args.first().copied().unwrap_or(""), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Trust context for remote operations: the repo's approved entries, the fingerprint key and the roots
/// whose contents can change with a branch (project folder, repo root)
#[derive(Debug, Clone)]
pub struct RemoteTrust {
    pub hmac_key: Vec<u8>,
    pub approved: Vec<ApprovedEntry>,
    pub roots: Vec<PathBuf>,
}

impl RemoteTrust {
    pub async fn load(secrets: &crate::integrations::secrets::Secrets, project: &crate::model::Project, repo: &RepoInfo) -> anyhow::Result<Self> {
        Ok(RemoteTrust {
            hmac_key: secrets.hmac_key().await?,
            approved: secrets.remote_approval(&project.id, &repo.rel_path).await,
            roots: trust_roots(project, &repo.root),
        })
    }

    /// Test context: fixed key, given entries approved
    #[cfg(test)]
    pub fn test(approved: &[ConfigEntry], roots: &[&Path]) -> Self {
        let hmac_key = b"test-hmac-key".to_vec();
        RemoteTrust { approved: approved.iter().map(|e| ApprovedEntry::of(e, &hmac_key)).collect(), hmac_key, roots: roots.iter().map(|r| r.to_path_buf()).collect() }
    }
}

/// Entry that cannot be approved: the executable value refers to a path that branch content can change
#[derive(Debug, thiserror::Error)]
#[error("{key}: {reason}")]
pub struct UntrustedPath {
    pub key: String,
    pub reason: String,
}

/// Repo-scoped ssh/credential settings are not approved: no remote operation was done.
#[derive(Debug, thiserror::Error)]
#[error("repository-scoped remote settings need approval: {}", .entries.iter().map(|e| e.display_key()).collect::<Vec<_>>().join(", "))]
pub struct NeedsApproval {
    pub entries: Vec<ConfigEntry>,
}

impl NeedsApproval {
    /// Keys awaiting approval (masked), comma separated
    pub fn keys(&self) -> String {
        let mut keys: Vec<String> = self.entries.iter().map(|e| e.display_key()).collect();
        keys.dedup();
        keys.join(", ")
    }
}

/// Repo-scoped (local/worktree) `core.sshCommand` and `credential.*` entries used in a remote
/// operation, ordered. Fail-closed: exit code 1 is an empty list, other errors and non-UTF-8 bytes `None`.
pub(crate) async fn remote_trust_entries(dir: &Path) -> Option<Vec<ConfigEntry>> {
    Some(scoped_entries(dir).await?.into_iter().filter(|(local, _)| *local).map(|(_, e)| e).collect())
}

/// `core.sshCommand`/`credential.*` entries from all scopes in configuration order
/// (system, global, local, worktree); bool: whether it is repo-scoped (local/worktree).
async fn scoped_entries(dir: &Path) -> Option<Vec<(bool, ConfigEntry)>> {
    let mut cmd = Command::new("git");
    clear_env_config(cmd.as_std_mut());
    let out = cmd
        .args(SAFE_CONFIG)
        .arg("-C")
        .arg(dir)
        .args(["config", "--show-scope", "--includes", "-z", "--get-regexp", r"^(core\.sshcommand|credential\..*|alias\..*)$"])
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .ok()?;
    match out.status.code() {
        Some(0) => {}
        Some(1) => return Some(vec![]),
        _ => return None,
    }
    // `-z` output: `scope\0key\nvalue\0` (no `\n` for a valueless entry)
    let mut parts = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty());
    let mut entries = vec![];
    while let (Some(scope), Some(kv)) = (parts.next(), parts.next()) {
        let kv = std::str::from_utf8(kv).ok()?;
        let (key, value) = kv.split_once('\n').unwrap_or((kv, ""));
        // Command scope (the `core.sshCommand=false`/`credential.helper=` values of SAFE_CONFIG) does not
        // apply in the real remote operation: it does not count toward the effective value
        if scope == b"command" {
            continue;
        }
        entries.push((matches!(scope, b"local" | b"worktree"), ConfigEntry { key: key.to_string(), value: value.to_string() }));
    }
    // Configuration order is kept (the order of credential helpers matters)
    Some(entries)
}

/// Roots whose contents can change with a branch, against which paths referenced by remote settings
/// are checked: project folder, repo root and slot worktree root. The approval screen and the remote
/// operation use the same list.
pub fn trust_roots(project: &crate::model::Project, repo_root: &str) -> Vec<PathBuf> {
    vec![PathBuf::from(&project.path), PathBuf::from(repo_root), project.slots.root(project)]
}

/// Category of an executable entry that cannot be approved (no raw value in the text)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// `=` or newline in the key
    KeyInjection,
    /// Shell syntax (quotes, `$`, `|`, `;` …)
    ShellSyntax,
    /// The `core.sshCommand` program is not ssh
    NotSsh,
    /// Interpreter/shell call
    Interpreter,
    /// Unknown helper name or a `!` shell helper
    UnknownHelper,
    /// Known helper name but `git-credential-<name>` is not installed
    HelperNotInstalled,
    /// Unknown option or bare argument
    UnknownArgument,
    RelativePath,
    /// `..` component in a path
    ParentDir,
    InsideProject,
    /// `~user` path, or a `~` that is not a separate word (the shell does not expand it)
    OtherUserHome,
    /// `%` token in an ssh path value (only `%%` is allowed)
    SshToken,
    /// A `://` that is not a real URL
    BadUrl,
    /// Repo-scoped git alias (`alias.*`): can run commands in a remote operation
    Alias,
}

impl Violation {
    pub fn message(self) -> String {
        match self {
            Violation::KeyInjection => tr!("anahtar geçersiz karakter içeriyor", "the key contains invalid characters"),
            Violation::ShellSyntax => tr!("kabuk sözdizimi içeriyor", "contains shell syntax"),
            Violation::NotSsh => tr!("program ssh değil", "the program is not ssh"),
            Violation::Interpreter => tr!("yorumlayıcı çağırıyor", "invokes an interpreter"),
            Violation::UnknownHelper => tr!("bilinmeyen kimlik yardımcısı", "unknown credential helper"),
            Violation::HelperNotInstalled => tr!("kimlik yardımcısı kurulu değil", "the credential helper is not installed"),
            Violation::UnknownArgument => tr!("bilinmeyen seçenek ya da argüman", "unknown option or argument"),
            Violation::RelativePath => tr!("göreli yol (dal içeriğiyle değişebilir)", "relative path (can change with branch content)"),
            Violation::ParentDir => tr!("yolda '..' var", "the path contains '..'"),
            Violation::InsideProject => tr!("proje içinde yol (dal içeriğiyle değişebilir)", "path inside the project (can change with branch content)"),
            Violation::OtherUserHome => tr!("desteklenmeyen '~' kullanımı", "unsupported use of '~'"),
            Violation::SshToken => tr!("yolda ssh '%' belirteci", "ssh '%' token in a path"),
            Violation::BadUrl => tr!("geçersiz URL", "invalid URL"),
            Violation::Alias => tr!("repo kapsamlı git takma adı; kaldırılmalı", "repository-scoped git alias; remove it"),
        }
    }
}

const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "csh", "tcsh", "fish", "env", ".", "source", "node", "nodejs", "deno", "bun", "perl", "ruby", "php", "lua", "tclsh", "osascript", "pwsh",
    "powershell", "busybox", "xargs", "eval", "exec",
];
const KNOWN_HELPERS: &[&str] = &["store", "cache", "osxkeychain", "manager", "manager-core", "libsecret", "wincred"];
/// ssh flags without an argument (can be combined: `-vT`)
const SSH_FLAGS: &str = "46AaCgKkNnqsTtvXxYy";
/// ssh options that take a file path
const SSH_PATH_OPTS: &[char] = &['i', 'F', 'E', 'S', 'I'];
/// Options that may be given with `-o` (ones that run commands, ProxyCommand, LocalCommand,
/// KnownHostsCommand, Match …, are not listed); `true`: the value is a file path
const SSH_O_KEYS: &[(&str, bool)] = &[
    ("identityfile", true), ("userknownhostsfile", true), ("globalknownhostsfile", true), ("certificatefile", true), ("identityagent", true), ("controlpath", true),
    ("stricthostkeychecking", false), ("identitiesonly", false), ("port", false), ("user", false), ("batchmode", false), ("connecttimeout", false),
    ("serveraliveinterval", false), ("serveralivecountmax", false), ("hostkeyalgorithms", false), ("pubkeyacceptedkeytypes", false),
    ("pubkeyacceptedalgorithms", false), ("preferredauthentications", false), ("loglevel", false), ("controlmaster", false), ("controlpersist", false),
    ("addkeystoagent", false), ("compression", false), ("forwardagent", false), ("passwordauthentication", false), ("kbdinteractiveauthentication", false),
    ("checkhostip", false), ("hashknownhosts", false), ("updatehostkeys", false), ("ciphers", false), ("macs", false), ("kexalgorithms", false),
    ("addressfamily", false), ("ipqos", false), ("tcpkeepalive", false), ("requesttty", false),
];

fn basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn is_interpreter(prog: &str) -> bool {
    let b = basename(prog);
    INTERPRETERS.contains(&b) || b.starts_with("python") || b.starts_with("perl") || b.starts_with("ruby") || b.starts_with("php")
}

/// Whether the path is inside the roots: yes if the lexical form or the canonical form (nearest
/// existing ancestor canonicalized) is under any root (lexical/canonical).
fn inside_roots(p: &Path, roots: &[PathBuf]) -> bool {
    let lex = normalize(p);
    let canon = canonical_prefix(&lex);
    roots.iter().any(|r| {
        let rl = normalize(r);
        let rc = std::fs::canonicalize(&rl).unwrap_or_else(|_| rl.clone());
        [&lex, &canon].iter().any(|x| x.starts_with(&rl) || x.starts_with(&rc))
    })
}

/// Canonicalizes the nearest existing ancestor and appends the remaining components
fn canonical_prefix(p: &Path) -> PathBuf {
    let mut rest = vec![];
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (cur.file_name().map(|f| f.to_os_string()), cur.parent()) {
            (Some(f), Some(par)) => {
                rest.push(f);
                cur = par.to_path_buf();
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Characters the shell may interpret (the value runs in a shell: all rejected)
fn has_shell_syntax(v: &str) -> bool {
    v.chars().any(|c| "$`|;&<>(){}\\\"'*?[]#!\n\r".contains(c) || (c.is_control() && c != '\t') || (c.is_whitespace() && c != ' ' && c != '\t'))
}

/// Safe character set for a value (`-p`, `-l`, `-o Port=…` …)
fn plain_value(v: &str) -> bool {
    !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "@._,:+-%=".contains(c))
}

/// Checks a file path argument and returns the resolved absolute path: absolute path outside the roots;
/// `~/…` only if it is a separate shell word (`standalone`) and `$HOME` is a plain path. `..` component
/// is rejected.
fn check_path(p: &str, roots: &[PathBuf], standalone: bool) -> Result<String, Violation> {
    if p.contains("://") {
        return Err(Violation::BadUrl);
    }
    let abs = if let Some(r) = p.strip_prefix("~/") {
        if !standalone {
            return Err(Violation::OtherUserHome);
        }
        let home = std::env::var("HOME").map_err(|_| Violation::RelativePath)?;
        if !home.starts_with('/') || home.contains(char::is_whitespace) || has_shell_syntax(&home) {
            return Err(Violation::OtherUserHome);
        }
        format!("{}/{r}", home.trim_end_matches('/'))
    } else if p.starts_with('~') {
        return Err(Violation::OtherUserHome);
    } else if p.starts_with('/') {
        p.to_string()
    } else {
        return Err(Violation::RelativePath);
    };
    if abs.split('/').any(|c| c == "..") {
        return Err(Violation::ParentDir);
    }
    if inside_roots(Path::new(&abs), roots) { Err(Violation::InsideProject) } else { Ok(abs) }
}

/// ssh path value: `%` tokens (`%d` home directory, `%h` …) change the path; only `%%` is allowed
fn ssh_path(p: &str, roots: &[PathBuf], standalone: bool) -> Result<String, Violation> {
    if p.replace("%%", "").contains('%') {
        return Err(Violation::SshToken);
    }
    check_path(p, roots, standalone)
}

/// `core.sshCommand`: `ssh` or an absolute path (outside the roots) with basename `ssh`; after that only
/// known options, file paths absolute and outside the roots. Returns the resolved tokens.
fn ssh_tokens(v: &str, roots: &[PathBuf]) -> Result<Vec<String>, Violation> {
    if has_shell_syntax(v) {
        return Err(Violation::ShellSyntax);
    }
    let tokens: Vec<&str> = v.split_whitespace().collect();
    let Some(prog) = tokens.first() else { return Err(Violation::NotSsh) };
    let mut out = vec![];
    if *prog == "ssh" {
        out.push("ssh".to_string());
    } else if basename(prog) != "ssh" {
        return Err(if is_interpreter(prog) { Violation::Interpreter } else { Violation::NotSsh });
    } else {
        out.push(check_path(prog, roots, true)?);
    }
    let mut i = 1;
    while i < tokens.len() {
        let t = tokens[i];
        if t.contains("://") {
            return Err(Violation::BadUrl);
        }
        let Some(opt) = t.strip_prefix('-').filter(|o| !o.is_empty() && !o.starts_with('-')) else {
            return Err(Violation::UnknownArgument);
        };
        if opt.chars().all(|c| SSH_FLAGS.contains(c)) {
            out.push(t.to_string());
            i += 1;
            continue;
        }
        let mut chars = opt.chars();
        let name = chars.next().ok_or(Violation::UnknownArgument)?;
        let attached = chars.as_str();
        // option value: attached (`-ik`) or the next token (separate word)
        let (value, standalone) = if attached.is_empty() {
            i += 1;
            (tokens.get(i).copied().ok_or(Violation::UnknownArgument)?, true)
        } else {
            (attached, false)
        };
        if SSH_PATH_OPTS.contains(&name) {
            let p = ssh_path(value, roots, standalone)?;
            out.push(format!("-{name}"));
            out.push(p);
        } else if matches!(name, 'p' | 'l' | 'c' | 'm') {
            if !plain_value(value) {
                return Err(Violation::UnknownArgument);
            }
            out.push(format!("-{name}"));
            out.push(value.to_string());
        } else if name == 'o' {
            let (k, val) = value.split_once('=').ok_or(Violation::UnknownArgument)?;
            match SSH_O_KEYS.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)) {
                Some((_, true)) => {
                    let p = ssh_path(val, roots, false)?;
                    out.push("-o".into());
                    out.push(format!("{k}={p}"));
                }
                Some((_, false)) if plain_value(val) => {
                    out.push("-o".into());
                    out.push(format!("{k}={val}"));
                }
                _ => return Err(Violation::UnknownArgument),
            }
        } else {
            return Err(Violation::UnknownArgument);
        }
        i += 1;
    }
    Ok(out)
}

/// Path of the `git-credential-<name>` binary: git's exec-path, then PATH
fn installed_helper(name: &str) -> Option<String> {
    static EXEC_PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let exec = EXEC_PATH.get_or_init(|| {
        let out = std::process::Command::new("git").arg("--exec-path").env_remove("GIT_EXEC_PATH").output().ok()?;
        out.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
    });
    let file = format!("git-credential-{name}");
    let dirs = exec.iter().cloned().chain(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default());
    for d in dirs {
        let c = d.join(&file);
        if d.is_absolute() && c.is_file() {
            let s = c.to_string_lossy().to_string();
            if !has_shell_syntax(&s) && !s.contains(char::is_whitespace) {
                return Some(s);
            }
        }
    }
    None
}

/// Credential helper: a known name (resolved to the installed `git-credential-<name>` binary) or an
/// absolute binary outside the roots with basename `git-credential-<known>`; the `!` form only for the
/// latter. Options: `--file`/`--socket` (absolute path), `--timeout` (number). Returns the resolved
/// tokens (including `!`).
fn helper_tokens(v: &str, roots: &[PathBuf]) -> Result<Vec<String>, Violation> {
    if v.is_empty() {
        return Ok(vec![]); // reset
    }
    let (shell, cmd) = match v.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, v),
    };
    if has_shell_syntax(cmd) {
        return Err(Violation::ShellSyntax);
    }
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let Some(prog) = tokens.first() else { return Err(Violation::UnknownHelper) };
    if is_interpreter(prog) {
        return Err(Violation::Interpreter);
    }
    let resolved = if prog.starts_with('/') || prog.starts_with('~') {
        let known = basename(prog).strip_prefix("git-credential-").is_some_and(|n| KNOWN_HELPERS.contains(&n));
        if !known {
            return Err(Violation::UnknownHelper);
        }
        check_path(prog, roots, true)?
    } else if shell || !KNOWN_HELPERS.contains(prog) {
        return Err(if prog.contains('/') { Violation::RelativePath } else { Violation::UnknownHelper });
    } else {
        let p = installed_helper(prog).ok_or(Violation::HelperNotInstalled)?;
        if inside_roots(Path::new(&p), roots) {
            return Err(Violation::InsideProject);
        }
        p
    };
    let mut out = vec![if shell { format!("!{resolved}") } else { resolved }];
    let mut i = 1;
    while i < tokens.len() {
        let t = tokens[i];
        let (name, inline) = match t.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (t, None),
        };
        match name {
            "--file" | "--socket" | "--timeout" => {
                let (val, standalone) = match inline {
                    Some(v) => (v, false),
                    None => {
                        i += 1;
                        (tokens.get(i).copied().ok_or(Violation::UnknownArgument)?, true)
                    }
                };
                let val = if name == "--timeout" {
                    if val.is_empty() || !val.chars().all(|c| c.is_ascii_digit()) {
                        return Err(Violation::UnknownArgument);
                    }
                    val.to_string()
                } else {
                    check_path(val, roots, standalone)?
                };
                out.push(format!("{name}={val}"));
            }
            _ if t.contains("://") => return Err(Violation::BadUrl),
            _ => return Err(Violation::UnknownArgument),
        }
        i += 1;
    }
    Ok(out)
}

fn is_alias(e: &ConfigEntry) -> bool {
    e.key.len() > 6 && e.key[..6].eq_ignore_ascii_case("alias.")
}

/// Value to pin for an approvable entry: rebuilt from the parsed tokens with resolved absolute paths
/// (not the raw string). A non-executable entry stays as is.
pub fn pinned_value(e: &ConfigEntry, roots: &[PathBuf]) -> Result<String, Violation> {
    if is_alias(e) {
        return Err(Violation::Alias);
    }
    if !e.is_executable() {
        return Ok(e.value.clone());
    }
    if e.key.contains(['=', '\n', '\r']) {
        return Err(Violation::KeyInjection);
    }
    let t = if e.key.eq_ignore_ascii_case("core.sshcommand") { ssh_tokens(&e.value, roots)? } else { helper_tokens(&e.value, roots)? };
    Ok(t.join(" "))
}

/// Whether an executable entry (`core.sshCommand`, credential helper) or a repo-scoped git alias can be
/// approved: a strict allowlist grammar (fail-closed). No searching for paths in shell text; any value
/// that does not fit the grammar is rejected. Returns the category; contains no raw value.
pub fn path_violation(e: &ConfigEntry, roots: &[PathBuf]) -> Option<Violation> {
    pinned_value(e, roots).err()
}

/// Resolves `..` and `.` components lexically (without looking at the file system)
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Unapproved entries: multiset difference (`current − approved`), compared by fingerprint.
/// A removed entry needs no approval; a changed value or a new entry does.
pub fn unapproved(current: &[ConfigEntry], approved: &[ApprovedEntry], hmac_key: &[u8]) -> Vec<ConfigEntry> {
    let mut left: Vec<&str> = approved.iter().map(|a| a.fingerprint.as_str()).collect();
    let mut out = vec![];
    for e in current {
        let fp = e.fingerprint(hmac_key);
        match left.iter().position(|x| *x == fp) {
            Some(i) => {
                left.swap_remove(i);
            }
            None => out.push(e.clone()),
        }
    }
    out
}

/// For remote git operations (fetch/push): the `SAFE_CONFIG` of `git_out` turns off the credential
/// helper, ssh and transport protocols, so push/fetch cannot be done with it. This helper is used only
/// in the project repos SF operates on: hooks and fsmonitor are still off, the user's credential/ssh
/// configuration applies; no terminal prompt, stdin closed, 120 s timeout.
/// If repo-scoped `core.sshCommand`/`credential.*` entries are not approved, no git process is started
/// and `NeedsApproval` is returned (one-time user approval); an entry referring to an in-project or
/// relative path is `UntrustedPath`. Against changes between check and use, the approved values are
/// passed explicitly on the command line (`-c core.sshCommand=…`, `-c credential.helper=` + approved
/// helpers): the value that runs is the value that was approved.
pub(crate) async fn git_remote(dir: &Path, trust: &RemoteTrust, args: &[&str]) -> anyhow::Result<String> {
    let name = args.first().copied().unwrap_or("");
    match repo_transport_override(dir).await {
        Some(bad) if bad.is_empty() => {}
        Some(bad) => anyhow::bail!("git {name}: refusing to run with repository-scoped {} (set it in your global git config if you need it)", bad.join(", ")),
        None => anyhow::bail!("git {name}: could not read the repository configuration"),
    }
    let Some(all) = scoped_entries(dir).await else {
        anyhow::bail!("git {name}: could not read the repository configuration");
    };
    let current: Vec<ConfigEntry> = all.iter().filter(|(l, _)| *l).map(|(_, e)| e.clone()).collect();
    // Check and use come from the same computation: values to pin are resolved once; if any repo entry
    // does not fit the grammar, git is not started at all (no fallback to the raw value)
    let pinned = match pinned_config(&all, &trust.roots) {
        Ok(p) => p,
        Err((key, v)) => return Err(UntrustedPath { key, reason: v.message() }.into()),
    };
    let missing = unapproved(&current, &trust.approved, &trust.hmac_key);
    if !missing.is_empty() {
        return Err(NeedsApproval { entries: missing }.into());
    }
    // The remote operation runs from a neutral working folder (GIT_DIR/GIT_WORK_TREE instead of `-C`):
    // credential helpers and ssh do not start inside branch content
    let Some(git_dir) = git(dir, &["rev-parse", "--absolute-git-dir"]).await else {
        anyhow::bail!("git {name}: could not resolve the git directory");
    };
    let work_tree = git(dir, &["rev-parse", "--show-toplevel"]).await;
    let mut cmd = Command::new("git");
    apply_pinned(cmd.as_std_mut(), &pinned);
    cmd.env("GIT_DIR", &git_dir).current_dir(neutral_dir());
    match &work_tree {
        Some(w) => cmd.env("GIT_WORK_TREE", w),
        None => cmd.env_remove("GIT_WORK_TREE"),
    };
    // Only known transports (ext::, remote helpers etc. are off, whatever the repo says)
    cmd.args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
        .args(["-c", "protocol.allow=never", "-c", "protocol.https.allow=always", "-c", "protocol.http.allow=always"])
        .args(["-c", "protocol.ssh.allow=always", "-c", "protocol.file.allow=always"])
        // No background maintenance; no descending into submodules (their config did not pass this gate)
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(["-c", "submodule.recurse=false", "-c", "fetch.recurseSubmodules=false", "-c", "push.recurseSubmodules=no"])
        // A signed push would start the signing program named in the repo configuration
        .args(["-c", "push.gpgSign=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = match tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output()).await {
        Ok(r) => r?,
        Err(_) => anyhow::bail!("git {name}: timed out after 120 s"),
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {name}: {}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Working folder of the remote operation: a fixed place that holds no project/branch content
fn neutral_dir() -> &'static Path {
    Path::new("/")
}

/// Clears configuration overrides coming from the process environment (so reading and running see the
/// same configuration; outside `GIT_CONFIG_*` must not mix with the pinned values)
fn clear_env_config(cmd: &mut std::process::Command) {
    cmd.env_remove("GIT_CONFIG_PARAMETERS").env_remove("GIT_CONFIG_COUNT").env("GIT_NO_REPLACE_OBJECTS", "1");
}

/// Passes pinned entries with `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n`: key and
/// value stay separate (a value cannot mix into the key via `=`) and do not show in the process list.
/// Old `GIT_CONFIG_*` values from the environment are overridden (the count covers only ours).
fn apply_pinned(cmd: &mut std::process::Command, pinned: &[(String, String)]) {
    clear_env_config(cmd);
    cmd.env("GIT_CONFIG_COUNT", pinned.len().to_string());
    for (i, (k, v)) in pinned.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{i}"), k).env(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
}

/// Pins the executable values that were read and checked. `core.sshCommand` is always passed: the last
/// value in the configuration (approved repo value, else the user's global/system value), else plain
/// `ssh`, so a value added to the repo after the read does not run. For each credential helper key,
/// first a reset (empty value), then the values read, in configuration order (the user's system/global
/// helpers + approved repo helpers). The generic `credential.helper` is always reset and passed again.
/// Repo-scoped (approved) values are passed in their parsed and rebuilt form (`pinned_value`).
fn pinned_config(all: &[(bool, ConfigEntry)], roots: &[PathBuf]) -> Result<Vec<(String, String)>, (String, Violation)> {
    // Every repo-scoped entry is resolved first (alias and off-grammar value → error; fail-closed)
    let mut resolved: Vec<String> = Vec::with_capacity(all.len());
    for (local, e) in all {
        resolved.push(if *local { pinned_value(e, roots).map_err(|v| (e.display_key(), v))? } else { e.value.clone() });
    }
    let ssh = all
        .iter()
        .zip(&resolved)
        .rev()
        .find(|((_, e), _)| e.key.eq_ignore_ascii_case("core.sshcommand"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| "ssh".into());
    let mut out = vec![("core.sshCommand".to_string(), ssh)];
    let mut helper_keys: Vec<&str> = vec!["credential.helper"];
    for (_, e) in all.iter().filter(|(l, e)| *l && e.is_executable() && !e.key.eq_ignore_ascii_case("core.sshcommand")) {
        if !helper_keys.iter().any(|k| k.eq_ignore_ascii_case(&e.key)) {
            helper_keys.push(&e.key);
        }
    }
    for k in helper_keys {
        out.push((k.to_string(), String::new()));
        for (_, v) in all.iter().zip(&resolved).filter(|((_, e), _)| e.key.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    Ok(out)
}

/// If `dir` is inside a git repo, returns that repo's info.
pub async fn repo_info(dir: &Path, project_root: &Path) -> Option<RepoInfo> {
    let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).await?);

    let (branch, remotes, log, status) = tokio::join!(
        git(&root, &["symbolic-ref", "--short", "-q", "HEAD"]),
        git(&root, &["remote"]),
        git(&root, &["log", "-1", "--format=%h%x1f%s%x1f%an%x1f%cI"]),
        safe_status(&root),
    );

    let remote_name = remotes.and_then(|r| {
        let names: Vec<&str> = r.lines().filter(|l| !l.is_empty()).collect();
        names.iter().find(|n| **n == "origin").or(names.first()).map(|s| s.to_string())
    });
    let remote_url = match &remote_name {
        Some(n) => git(&root, &["remote", "get-url", n]).await,
        None => None,
    };
    let last_commit = log.filter(|l| !l.is_empty()).and_then(|l| {
        let p: Vec<&str> = l.split('\u{1f}').collect();
        (p.len() == 4).then(|| GitCommit {
            hash: p[0].into(),
            message: p[1].into(),
            author: p[2].into(),
            date: p[3].into(),
        })
    });

    let rel_path = match root.strip_prefix(project_root) {
        Ok(r) if !r.as_os_str().is_empty() => r.to_string_lossy().into_owned(),
        _ => ".".into(), // project root or a parent repo containing the project
    };
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

    Some(RepoInfo {
        rel_path,
        name,
        root: root.to_string_lossy().into_owned(),
        branch: branch.filter(|b| !b.is_empty()),
        remote_name,
        remote_url,
        last_commit,
        dirty: status.map(|s| !s.is_empty()).unwrap_or(false),
    })
}

/// Repo-scoped (local/worktree/command) configuration keys that start with `<section>.`.
/// Fail-closed: only "no match" (exit code 1) counts as an empty list; any other error or a
/// non-UTF-8 key returns `None` and the caller does not proceed.
pub(crate) async fn repo_scoped_keys(root: &Path, section: &str) -> Option<Vec<String>> {
    repo_scoped_keys_in(root, None, section).await
}

/// `repo_scoped_keys`; if `git_dir` is given, config is read from that git folder (`.git` file not read)
async fn repo_scoped_keys_in(root: &Path, git_dir: Option<&Path>, section: &str) -> Option<Vec<String>> {
    let re = format!(r"^{section}\.");
    let out = Command::new("git")
        .args(SAFE_CONFIG)
        .args(git_dir.map(|g| format!("--git-dir={}", g.display())))
        .arg("-C")
        .arg(root)
        .args(["config", "--show-scope", "--includes", "--name-only", "-z", "--get-regexp", &re])
        // In a UTF-8 locale the regex silently skips non-UTF-8 keys: match byte by byte
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .ok()?;
    match out.status.code() {
        Some(0) => {}
        Some(1) => return Some(vec![]),
        _ => return None,
    }
    let mut parts = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty());
    let mut keys = vec![];
    while let (Some(scope), Some(key)) = (parts.next(), parts.next()) {
        let key = std::str::from_utf8(key).ok()?;
        if matches!(scope, b"local" | b"worktree" | b"command") {
            keys.push(key.to_string());
        }
    }
    Some(keys)
}

/// Is a repo-scoped signing program defined (`gpg.program`, `gpg.<format>.program`,
/// `gpg.ssh.defaultKeyCommand`)? `None` if unreadable (fail-closed: the caller does not proceed).
pub(crate) async fn repo_signing_program(dir: &Path) -> Option<bool> {
    let keys = repo_scoped_keys(dir, "gpg").await?;
    Some(keys.iter().any(|k| k.ends_with(".program") || k.ends_with(".defaultkeycommand")))
}

/// Repo-scoped settings that run commands or change the transport in a remote operation (rare in
/// legitimate use): `remote.*.uploadpack|receivepack|vcs`, `core.gitProxy`, `core.askPass`,
/// `core.alternateRefsCommand`, `gc.recentObjectsHook`, `remote.*.proxy` and every `http.*` key that is not
/// known to be harmless (a proxy, CA or `sslVerify` setting would expose the user's token).
/// `core.sshCommand` and `credential.*` are not rejected here (a per-repo SSH key is legitimate);
/// they are subject to one-time user approval via `remote_trust_entries`.
async fn repo_transport_override(dir: &Path) -> Option<Vec<String>> {
    const HARMLESS_HTTP: &[&str] = &["postbuffer", "version", "lowspeedlimit", "lowspeedtime", "maxrequests", "minsessions"];
    let (remote, core, gc, http) =
        tokio::join!(repo_scoped_keys(dir, "remote"), repo_scoped_keys(dir, "core"), repo_scoped_keys(dir, "gc"), repo_scoped_keys(dir, "http"));
    let name = |k: &str| k.rsplit('.').next().unwrap_or_default().to_string();
    let mut bad: Vec<String> = remote?.into_iter().filter(|k| matches!(name(k).as_str(), "uploadpack" | "receivepack" | "vcs" | "proxy" | "proxyauthmethod")).collect();
    // `http.<url>.<name>` overrides `http.<name>`, so both forms are checked
    bad.extend(http?.into_iter().filter(|k| !HARMLESS_HTTP.contains(&name(k).as_str())));
    bad.extend(core?.into_iter().filter(|k| matches!(k.as_str(), "core.gitproxy" | "core.askpass" | "core.alternaterefscommand")));
    bad.extend(gc?.into_iter().filter(|k| k == "gc.recentobjectshook"));
    Some(bad)
}

/// Repo-scoped `<section>.<name>.*` names (see `repo_scoped_keys`).
async fn repo_scoped_names(root: &Path, git_dir: Option<&Path>, section: &str) -> Option<Vec<String>> {
    let prefix = format!("{section}.");
    let mut names: Vec<String> = repo_scoped_keys_in(root, git_dir, section)
        .await?
        .iter()
        .filter_map(|k| k.strip_prefix(prefix.as_str())?.rsplit_once('.').map(|(n, _)| n.to_string()))
        .collect();
    names.sort_unstable();
    names.dedup();
    Some(names)
}

/// `-c` arguments that neutralize filter and merge drivers defined in the repo's own configuration.
/// With `.gitattributes` + `filter.<name>.clean` arbitrary commands can run while `git status` compares
/// content, and with `merge.<name>.driver` during a merge. A repo merge driver is replaced with git's
/// own 3-way text merge (`git merge-file`). The user's own (global) filters and drivers, e.g. git-lfs,
/// are not touched. Returns `None` if there is a name that cannot be safely neutralized.
pub(crate) async fn neutralize_repo_drivers(root: &Path) -> Option<Vec<String>> {
    neutralize_repo_drivers_in(root, None).await
}

/// `neutralize_repo_drivers`, reading the configuration from a verified `git_dir`
pub(crate) async fn neutralize_repo_drivers_in(root: &Path, git_dir: Option<&Path>) -> Option<Vec<String>> {
    let (filters, merges) = tokio::join!(repo_scoped_names(root, git_dir, "filter"), repo_scoped_names(root, git_dir, "merge"));
    let (filters, merges) = (filters?, merges?);
    if filters.iter().chain(&merges).any(|n| n.contains('=') || n.contains('\n')) {
        return None;
    }
    let mut args = vec![];
    for n in &filters {
        for v in ["clean=", "smudge=", "process=", "required=false"] {
            args.extend(["-c".to_string(), format!("filter.{n}.{v}")]);
        }
    }
    for n in &merges {
        args.extend(["-c".to_string(), format!("merge.{n}.driver=git merge-file -q %A %O %B")]);
        args.extend(["-c".to_string(), format!("merge.{n}.recursive=text")]);
    }
    Some(args)
}

/// `git status --porcelain` that SF bases decisions on (clean?): repo drivers are neutralized.
/// `untracked`: untracked files count too. Error if the configuration cannot be safely neutralized.
pub(crate) async fn repo_status(dir: &Path, untracked: bool) -> anyhow::Result<String> {
    let mut x = neutralize_repo_drivers(dir).await.ok_or_else(|| anyhow::anyhow!("unsafe repository configuration"))?;
    // No index refresh: its lock could fail a commit the agent makes at the same moment
    x.push("--no-optional-locks".into());
    let u = if untracked { "--untracked-files=normal" } else { "--untracked-files=no" };
    // No descending into submodules: their configuration was not neutralized
    // `dirty`: submodule work trees are not scanned, changed submodule commits are still reported
    git_out_with(dir, &x, &["status", "--porcelain", u, "--ignore-submodules=dirty"]).await
}

/// `git status` with filter drivers and submodules disabled.
async fn safe_status(root: &Path) -> Option<String> {
    let extra = neutralize_repo_drivers(root).await?;
    git_with(root, &extra, &["status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=all"]).await
}

pub fn has_git_marker(dir: &Path) -> bool {
    dir.join(".git").exists()
}

fn should_skip(name: &str) -> bool {
    name.starts_with('.') || SKIP_DIRS.contains(&name)
}

/// Finds the roots of git repos under the project folder (blocking IO).
fn find_repo_dirs(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0;
    while let Some((dir, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_DIRS_VISITED {
            break;
        }
        if depth > 0 && has_git_marker(&dir) {
            found.push(dir.clone());
            // A repo may contain sub-repos too (submodule), continue if depth allows
        }
        if depth >= MAX_DEPTH {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let name = e.file_name();
            if should_skip(&name.to_string_lossy()) {
                continue;
            }
            stack.push((e.path(), depth + 1));
        }
    }
    found.sort();
    found
}

/// All repos related to the project folder: the root itself (or the repo containing it)
/// and separate repos in subfolders.
pub async fn discover_repos(project_root: &Path) -> Vec<RepoInfo> {
    let root = project_root.to_path_buf();
    let sub_dirs = tokio::task::spawn_blocking({
        let root = root.clone();
        move || find_repo_dirs(&root)
    })
    .await
    .unwrap_or_default();

    let mut repos = Vec::new();
    if let Some(r) = repo_info(&root, &root).await {
        repos.push(r);
    }
    let subs = join_all(sub_dirs.iter().map(|d| repo_info(d, &root))).await;
    for r in subs.into_iter().flatten() {
        // Don't add the same root twice (e.g. if the root repo was already added)
        if !repos.iter().any(|x| x.root == r.root) {
            repos.push(r);
        }
    }
    repos
}

pub async fn init(dir: &Path) -> anyhow::Result<()> {
    let out = Command::new("git").arg("-C").arg(dir).args(["init", "-b", "main"]).output().await?;
    let err = String::from_utf8_lossy(&out.stderr);
    anyhow::ensure!(out.status.success(), "{}", tr!("git init başarısız: {err}", "git init failed: {err}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args)
            .env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t")
            .output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    /// Like Puzzle Travel: no git at the root, separate repos underneath.
    #[tokio::test]
    async fn discovers_multiple_repos_under_plain_folder() {
        let root = std::env::temp_dir().join(format!("sf-multi-{}", uuid::Uuid::new_v4()));
        for name in ["api", "web", "mobile"] {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            sh(&d, &["init", "-q", "-b", "main"]);
            std::fs::write(d.join("README.md"), name).unwrap();
            sh(&d, &["add", "."]);
            sh(&d, &["commit", "-q", "-m", &format!("{name} first")]);
        }
        // A non-repo folder, and a repo inside node_modules that must be skipped
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let nm = root.join("web/node_modules/pkg");
        std::fs::create_dir_all(&nm).unwrap();
        sh(&nm, &["init", "-q"]);

        let root = std::fs::canonicalize(&root).unwrap();
        let repos = discover_repos(&root).await;
        let mut rels: Vec<_> = repos.iter().map(|r| r.rel_path.as_str()).collect();
        rels.sort();
        assert_eq!(rels, ["api", "mobile", "web"]);
        assert!(repos.iter().all(|r| r.branch.as_deref() == Some("main")));
        assert!(repos.iter().all(|r| r.last_commit.is_some()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn plain_folder_has_no_repos() {
        let root = std::env::temp_dir().join(format!("sf-plain-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        assert!(discover_repos(&root).await.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    /// A malicious repo configuration must not be able to run commands during a scan.
    #[tokio::test]
    async fn repo_config_cannot_execute_commands() {
        let root = std::env::temp_dir().join(format!("sf-evil-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join("pwned");
        let ok = std::process::Command::new("git").arg("-C").arg(&root).args(["init", "-q"]).status().unwrap().success();
        assert!(ok);
        let cmd = format!("touch {}; false", marker.display());
        std::process::Command::new("git").arg("-C").arg(&root).args(["config", "core.fsmonitor", &cmd]).status().unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();

        let repos = discover_repos(&root).await;
        assert_eq!(repos.len(), 1);
        assert!(repos[0].dirty, "status must still work");
        assert!(!marker.exists(), "core.fsmonitor command was run!");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A filter driver from `.gitattributes` + repo configuration must not run during status.
    #[tokio::test]
    async fn repo_filter_driver_is_not_executed() {
        let root = std::env::temp_dir().join(format!("sf-evilf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let g = |args: &[&str]| {
            let ok = std::process::Command::new("git").arg("-C").arg(&root)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).status().unwrap().success();
            assert!(ok, "git {args:?}");
        };
        g(&["init", "-q"]);
        std::fs::write(root.join("a.txt"), "hi\n").unwrap();
        std::fs::write(root.join(".gitattributes"), "a.txt filter=ev\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "x"]);
        let marker = root.join("pwned");
        g(&["config", "filter.ev.clean", &format!("touch {}; cat", marker.display())]);
        // Same size, different mtime: git calls the clean filter to hash the content
        let f = std::fs::File::options().write(true).open(root.join("a.txt")).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)).unwrap();
        drop(f);

        let repos = discover_repos(&root).await;
        assert_eq!(repos.len(), 1);
        assert!(!marker.exists(), "repo filter driver command was run!");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        crate::chain::merge::tests::sh(dir, args)
    }

    /// A repo with a submodule that defines a filter driver; if the driver runs, `marker` appears.
    fn repo_with_evil_submodule(d: &Path) -> (PathBuf, PathBuf) {
        let sub = d.join("subsrc");
        std::fs::create_dir_all(&sub).unwrap();
        sh(&sub, &["init", "-q", "-b", "main"]);
        std::fs::write(sub.join("a.txt"), "hi\n").unwrap();
        std::fs::write(sub.join(".gitattributes"), "a.txt filter=ev\n").unwrap();
        sh(&sub, &["add", "-A"]);
        sh(&sub, &["commit", "-q", "-m", "s"]);
        let parent = d.join("parent");
        std::fs::create_dir_all(&parent).unwrap();
        sh(&parent, &["init", "-q", "-b", "main"]);
        sh(&parent, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &sub.to_string_lossy(), "sub"]);
        sh(&parent, &["commit", "-q", "-m", "p"]);
        let marker = d.join("pwned");
        sh(&parent.join("sub"), &["config", "filter.ev.clean", &format!("touch {}; cat", marker.display())]);
        let f = std::fs::File::options().write(true).open(parent.join("sub/a.txt")).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)).unwrap();
        (parent, marker)
    }

    #[tokio::test]
    async fn repo_status_reports_changed_submodule_commit() {
        let d = tempfile::tempdir().unwrap();
        let (parent, _) = repo_with_evil_submodule(d.path());
        sh(&parent.join("sub"), &["config", "--unset", "filter.ev.clean"]);
        sh(&parent.join("sub"), &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "moved"]);
        let s = repo_status(&parent, false).await.unwrap();
        assert!(s.contains("sub"), "{s:?}");
    }

    #[tokio::test]
    async fn git_remote_rejects_repo_transport_overrides() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        let marker = d.path().join("pwned");
        sh(&clone, &["config", "remote.origin.uploadpack", &format!("touch {}; git-upload-pack", marker.display())]);
        assert!(git_remote(&clone, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "origin"]).await.is_err());
        assert!(!marker.exists(), "repo uploadpack ran");
        sh(&clone, &["config", "--unset", "remote.origin.uploadpack"]);
        git_remote(&clone, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "origin"]).await.unwrap();
        for (k, v) in [
            ("core.askpass", "true"),
            ("core.gitProxy", "true"),
            ("remote.origin.receivepack", "x"),
            ("remote.origin.vcs", "x"),
            ("core.alternateRefsCommand", "true"),
            ("gc.recentObjectsHook", "true"),
            ("http.proxy", "http://127.0.0.1:1"),
            ("http.sslVerify", "false"),
            ("http.https://github.com/.sslVerify", "false"),
            ("http.https://github.com/.extraHeader", "X: y"),
            ("http.sslCAInfo", "/tmp/ca.pem"),
            ("remote.origin.proxy", "http://127.0.0.1:1"),
        ] {
            sh(&clone, &["config", k, v]);
            assert!(git_remote(&clone, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "origin"]).await.is_err(), "{k}");
            sh(&clone, &["config", "--unset", k]);
        }
    }

    #[tokio::test]
    async fn git_remote_allows_harmless_http_settings() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        sh(&clone, &["config", "http.postBuffer", "1000000"]);
        sh(&clone, &["config", "http.https://github.com/.lowSpeedLimit", "1"]);
        git_remote(&clone, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "origin"]).await.unwrap();
    }

    #[tokio::test]
    async fn git_remote_push_does_not_run_repo_signing_program() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (origin, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        sh(&origin, &["config", "receive.certNonceSeed", "seed"]);
        let (marker, prog) = (d.path().join("pwned"), d.path().join("gpg.sh"));
        std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\nexit 1\n", marker.display())).unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "x"]);
        sh(&clone, &["config", "gpg.program", &prog.to_string_lossy()]);
        sh(&clone, &["config", "push.gpgSign", "true"]);
        let r = git_remote(&clone, &RemoteTrust::test(&[], &[]), &["push", "-q", "origin", "main"]).await;
        assert!(!marker.exists(), "repo signing program ran");
        r.unwrap();
    }

    #[tokio::test]
    async fn git_remote_does_not_recurse_into_submodules() {
        let d = tempfile::tempdir().unwrap();
        let (parent, _) = repo_with_evil_submodule(d.path());
        let marker = d.path().join("pwned-fetch");
        // the submodule's own config does not pass the gate: with recursion its command would run
        sh(&parent.join("sub"), &["config", "remote.origin.uploadpack", &format!("touch {}; git-upload-pack", marker.display())]);
        sh(&parent, &["remote", "add", "origin", &parent.to_string_lossy()]);
        sh(&parent, &["config", "fetch.recurseSubmodules", "yes"]);
        sh(&parent, &["config", "submodule.recurse", "true"]);
        let _ = git_remote(&parent, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "origin"]).await;
        assert!(!marker.exists(), "submodule fetch ran");
    }

    #[tokio::test]
    async fn repo_status_does_not_descend_into_submodules() {
        let d = tempfile::tempdir().unwrap();
        let (parent, marker) = repo_with_evil_submodule(d.path());
        repo_status(&parent, true).await.unwrap();
        assert!(!marker.exists(), "submodule filter ran");
    }

    #[tokio::test]
    async fn neutralize_fails_closed() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        assert!(neutralize_repo_drivers(&clone).await.is_some());
        // non-UTF-8 driver name
        let key = std::ffi::OsString::from_vec([b"filter.".as_slice(), &[0xff, 0xfe], b".clean"].concat());
        let ok = std::process::Command::new("git").arg("-C").arg(&clone).arg("config").arg(&key).arg("x").status().unwrap().success();
        assert!(ok);
        assert!(neutralize_repo_drivers(&clone).await.is_none(), "invalid utf-8 name");
        // unreadable configuration (an error, not "no match")
        let cfg = clone.join(".git/config");
        std::fs::write(&cfg, "[filter \"broken\n").unwrap();
        assert!(neutralize_repo_drivers(&clone).await.is_none(), "broken config");
    }

    #[tokio::test]
    async fn git_remote_only_allows_known_transports() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        sh(&clone, &["config", "protocol.allow", "always"]);
        sh(&clone, &["remote", "add", "evil", "evil::whatever"]);
        let e = git_remote(&clone, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "evil"]).await.unwrap_err();
        assert!(format!("{e:#}").contains("not allowed"), "{e:#}");
    }

    #[tokio::test]
    async fn git_remote_blocks_ext_transport() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        let marker = d.path().join("pwned");
        crate::chain::merge::tests::sh(&clone, &["config", "protocol.allow", "always"]);
        crate::chain::merge::tests::sh(&clone, &["remote", "add", "evil", &format!("ext::sh -c touch% {}", marker.display())]);
        assert!(git_remote(&clone, &RemoteTrust::test(&[], &[]), &["fetch", "-q", "evil"]).await.is_err());
        assert!(!marker.exists(), "ext transport ran");
    }

    #[tokio::test]
    async fn git_remote_can_push_to_local_path() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = crate::chain::merge::tests::origin_and_clone(d.path(), "p");
        std::fs::write(clone.join("x.txt"), "x").unwrap();
        crate::chain::merge::tests::sh(&clone, &["add", "-A"]);
        crate::chain::merge::tests::sh(&clone, &["commit", "-q", "-m", "x"]);
        // the safe configuration for scanned folders blocks remote operations (protocol.allow=never)
        assert!(git_out(&clone, &["push", "-q", "origin", "main"]).await.is_err());
        git_remote(&clone, &RemoteTrust::test(&[], &[]), &["push", "-q", "origin", "main"]).await.unwrap();
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    use crate::chain::merge::tests::{origin_and_clone, sh};

    fn e(k: &str, v: &str) -> ConfigEntry {
        ConfigEntry { key: k.into(), value: v.into() }
    }

    #[tokio::test]
    async fn remote_trust_entries_reads_values() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        assert_eq!(remote_trust_entries(&clone).await, Some(vec![]));
        sh(&clone, &["config", "core.sshCommand", "ssh -i k"]);
        sh(&clone, &["config", "credential.helper", "store"]);
        sh(&clone, &["config", "credential.https://Ex.com.helper", "cache"]);
        let got = remote_trust_entries(&clone).await.unwrap();
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got.contains(&e("core.sshcommand", "ssh -i k")), "{got:?}");
        assert!(got.contains(&e("credential.helper", "store")), "{got:?}");
        assert!(got.contains(&e("credential.https://Ex.com.helper", "cache")), "{got:?}");
    }

    #[test]
    fn unapproved_is_multiset_difference() {
        let k = b"k";
        let a1 = e("a", "1");
        let a2 = e("a", "2");
        let ok = [ApprovedEntry::of(&a1, k)];
        assert_eq!(unapproved(&[a1.clone(), a2.clone()], &ok, k), vec![a2]);
        assert!(unapproved(&[], &ok, k).is_empty());
        // same entry twice: if one is approved the other needs approval
        assert_eq!(unapproved(&[a1.clone(), a1.clone()], &ok, k), vec![a1.clone()]);
        // a fingerprint made with another key does not pass
        assert_eq!(unapproved(std::slice::from_ref(&a1), &ok, b"other"), vec![a1]);
    }

    #[test]
    fn fingerprint_is_keyed_hmac() {
        let x = e("credential.username", "bob");
        let plain: String = ring::digest::digest(&ring::digest::SHA256, b"credential.username\0bob").as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let fp = x.fingerprint(b"k1");
        assert_eq!(fp.len(), 64);
        assert_ne!(fp, plain);
        assert_ne!(fp, x.fingerprint(b"k2"));
        let json = serde_json::to_string(&ApprovedEntry::of(&e("credential.https://u:hunter2@ex.com.helper", "store"), b"k")).unwrap();
        assert!(!json.contains("hunter2"), "{json}");
    }

    #[test]
    fn mask_secrets_cases() {
        use crate::model::mask_secrets;
        let m = |s: &str| mask_secrets(s);
        assert_eq!(m("https://user:pw@host.com/x"), ("https://***@host.com/x".into(), true));
        assert_eq!(m("ssh -i ~/.ssh/k -o X=1"), ("ssh -i ~/.ssh/k -o X=1".into(), false));
        assert_eq!(m("Token: abc def"), ("Token: *** def".into(), true));
        assert_eq!(m("https://host.com"), ("https://host.com".into(), false));
        assert_eq!(m("bypass=1"), ("bypass=1".into(), false));
        // a part containing shell syntax is not hidden
        assert_eq!(m("password=$(cat /etc/x)"), ("password=$(cat /etc/x)".into(), false));
        assert_eq!(m("token=`id`"), ("token=`id`".into(), false));
        assert_eq!(m("password=a|b"), ("password=a|b".into(), false));
        assert_eq!(m("https://u:$(id)@h.com/x"), ("https://u:$(id)@h.com/x".into(), false));
        assert_eq!(m("https://u:p%40ss@h.com"), ("https://***@h.com".into(), true));
        // what follows the separator stays visible
        assert_eq!(m("password=abc;rm -rf x"), ("password=***;rm -rf x".into(), true));
    }

    #[test]
    fn mask_secrets_quoted() {
        use crate::model::mask_secrets;
        let m = |s: &str| mask_secrets(s);
        assert_eq!(m(r#"password="abc def" x"#), (r#"password="abc def" x"#.into(), false), "space is not in the strict set");
        assert_eq!(m(r#"password="abc" x"#), (r#"password="***" x"#.into(), true));
        assert_eq!(m("password='abc' x"), ("password='***' x".into(), true));
        // escaped quote: the closing one is found correctly; `\` is not in the strict set, so it is shown
        assert_eq!(m(r#"token="a\"b c" y"#), (r#"token="a\"b c" y"#.into(), false));
        assert_eq!(m(r#"token="$(id)" y"#), (r#"token="$(id)" y"#.into(), false));
        assert_eq!(m(r#"token="a\$b" y"#), (r#"token="a\$b" y"#.into(), false));
        assert_eq!(m("token='abc"), ("token='abc".into(), false), "unclosed quote");
    }

    #[test]
    fn executable_values_are_never_masked() {
        let x = e("credential.helper", "!f() { echo password=abc; }; f");
        assert_eq!(x.display_value(), "!f() { echo password=abc; }; f");
        assert!(!x.is_masked());
        let ssh = e("core.sshcommand", "ssh -o Token=abc");
        assert_eq!(ssh.display_value(), "ssh -o Token=abc");
        let user = e("credential.https://ex.com.username", "token=abc");
        assert_eq!(user.display_value(), "token=***");
        assert!(user.is_masked());
        assert!(e("credential.https://u:pw@ex.com.helper", "store").is_masked());
    }

    #[test]
    fn path_violation_rules() {
        let roots = [PathBuf::from("/work/proj")];
        let v = |k: &str, val: &str| path_violation(&e(k, val), &roots);
        let ssh = |val: &str| v("core.sshcommand", val);
        let helper = |val: &str| v("credential.helper", val);
        use Violation::*;
        // cannot be approved
        assert_eq!(ssh("sh ./x.sh"), Some(Interpreter));
        assert_eq!(ssh("ssh -i key"), Some(RelativePath));
        assert_eq!(ssh("ssh -i ./k"), Some(RelativePath));
        assert_eq!(ssh("ssh -ik"), Some(RelativePath));
        assert_eq!(ssh("ssh -F /work/proj/.ssh/cfg"), Some(InsideProject));
        assert_eq!(ssh("ssh -i /work/proj/../proj/k"), Some(ParentDir));
        assert_eq!(ssh("ssh -o IdentityFile=keys/id"), Some(RelativePath));
        assert_eq!(ssh("ssh -o ProxyCommand=nc"), Some(UnknownArgument));
        assert_eq!(ssh("ssh -o UserKnownHostsFile=known"), Some(RelativePath));
        assert_eq!(ssh("./bin/ssh"), Some(RelativePath));
        assert_eq!(ssh("/work/proj/tools/ssh"), Some(InsideProject));
        assert_eq!(ssh("plink -batch"), Some(NotSsh));
        assert_eq!(ssh("ssh host"), Some(UnknownArgument));
        assert_eq!(ssh("ssh -i ~bob/.ssh/id"), Some(OtherUserHome));
        assert_eq!(ssh("ssh -i file:///etc/k"), Some(BadUrl));
        assert_eq!(ssh("ssh -i /k; curl x"), Some(ShellSyntax));
        assert_eq!(ssh("ssh -i \"/home/u/k\""), Some(ShellSyntax));
        assert_eq!(helper("!python helper.py"), Some(Interpreter));
        assert_eq!(helper("!./helper.sh"), Some(RelativePath));
        assert_eq!(helper("!sh /opt/x.sh"), Some(Interpreter));
        assert_eq!(helper("!/usr/bin/env bash"), Some(Interpreter));
        assert_eq!(helper("!f() { echo password=abc; }; f"), Some(ShellSyntax));
        assert_eq!(helper("!gh auth git-credential"), Some(UnknownHelper));
        assert_eq!(helper("store --file=.git-creds"), Some(RelativePath));
        assert_eq!(helper("store --file=/work/proj/creds"), Some(InsideProject));
        assert_eq!(helper("tools/helper"), Some(RelativePath));
        assert_eq!(helper("/work/proj/git-credential-store"), Some(InsideProject));
        assert_eq!(helper("evil"), Some(UnknownHelper));
        assert_eq!(helper("store extra"), Some(UnknownArgument));
        assert_eq!(helper("/usr/bin/python3"), Some(Interpreter));
        assert_eq!(helper("/usr/local/bin/helper"), Some(UnknownHelper), "absolute path only for git-credential-<known>");
        assert_eq!(helper("!/usr/local/bin/helper --file=/etc/x"), Some(UnknownHelper));
        assert_eq!(helper("libsecret-nope"), Some(UnknownHelper));
        // `~` only as a separate word
        assert_eq!(ssh("ssh -i~/.ssh/id"), Some(OtherUserHome));
        assert_eq!(ssh("ssh -o IdentityFile=~/.ssh/id"), Some(OtherUserHome));
        assert_eq!(helper("store --file=~/creds"), Some(OtherUserHome));
        // ssh `%` tokens
        assert_eq!(ssh("ssh -i /home/%u/id"), Some(SshToken));
        assert_eq!(ssh("ssh -o ControlPath=/tmp/c-%h"), Some(SshToken));
        assert_eq!(ssh("ssh -i /home/u/100%%/id"), None);
        // `..`
        assert_eq!(ssh("ssh -i /home/u/../u/.ssh/id"), Some(ParentDir));
        assert_eq!(helper("store --file=/etc/../etc/creds"), Some(ParentDir));
        // a non-ASCII option does not panic
        assert_eq!(ssh("ssh -ı"), Some(UnknownArgument));
        assert_eq!(ssh("ssh -é x"), Some(UnknownArgument));
        assert_eq!(ssh("ssh -iı"), Some(RelativePath));
        // repo-scoped alias is always rejected
        assert_eq!(v("alias.credential-store", "!sh -c x"), Some(Alias));
        assert_eq!(v("Alias.x", "status"), Some(Alias));
        // can be approved
        assert_eq!(ssh("ssh -i /home/u/.ssh/id -o StrictHostKeyChecking=no"), None);
        assert_eq!(ssh("ssh -i ~/.ssh/id -vT -p 2222 -o IdentitiesOnly=yes"), None);
        assert_eq!(ssh("/usr/bin/ssh -F /etc/ssh/cfg"), None);
        assert_eq!(helper("store"), None);
        assert_eq!(helper("osxkeychain"), None);
        assert_eq!(helper("cache --timeout=3600"), None);
        assert_eq!(helper("store --file=/etc/creds"), None);
        assert_eq!(helper("/opt/git/libexec/git-credential-store --file=/etc/x"), None);
        assert_eq!(helper("!/opt/git/libexec/git-credential-store"), None);
        assert_eq!(helper(""), None, "reset");
        assert_eq!(v("credential.username", "a/b"), None, "not executable");
        // key injection
        assert_eq!(v("credential.https://x=y.helper", "store"), Some(KeyInjection));
        assert_eq!(v("credential.a\nb.helper", "store"), Some(KeyInjection));
        // no raw value in messages
        for x in [Interpreter, RelativePath, InsideProject, BadUrl] {
            assert!(!x.message().contains("/work"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn roots_are_compared_canonically() {
        let d = tempfile::tempdir().unwrap();
        let proj = d.path().join("proj");
        std::fs::create_dir_all(proj.join("keys")).unwrap();
        let link = d.path().join("alias");
        std::os::unix::fs::symlink(&proj, &link).unwrap();
        let roots = [proj.clone()];
        // inside the project via a symlink (file does not exist yet: nearest existing ancestor)
        let ssh = format!("ssh -i {}/keys/new", link.display());
        assert_eq!(path_violation(&e("core.sshcommand", &ssh), &roots), Some(Violation::InsideProject));
        // root given as a symlink, path is real
        let roots = [link.clone()];
        let ssh = format!("ssh -i {}/keys/id", proj.display());
        assert_eq!(path_violation(&e("core.sshcommand", &ssh), &roots), Some(Violation::InsideProject));
        let ssh = format!("ssh -i {}/other/id", d.path().display());
        assert_eq!(path_violation(&e("core.sshcommand", &ssh), &roots), None);
    }

    #[test]
    fn trust_roots_include_slot_root() {
        let mut p = crate::slots::env::tests::project("/work/proj");
        p.slots.worktree_root = Some("/elsewhere/wt".into());
        let roots = trust_roots(&p, "/work/proj/api");
        assert!(roots.contains(&PathBuf::from("/elsewhere/wt")), "{roots:?}");
        assert_eq!(path_violation(&e("core.sshcommand", "ssh -i /elsewhere/wt/s1/k"), &roots), Some(Violation::InsideProject));
    }

    #[tokio::test]
    async fn git_remote_requires_approval() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        let ssh = "ssh -i /nonexistent/sf-key";
        sh(&clone, &["config", "core.sshCommand", ssh]);
        let none = RemoteTrust::test(&[], &[&clone]);
        let err = git_remote(&clone, &none, &["fetch", "-q", "origin"]).await.unwrap_err();
        let na = err.downcast_ref::<NeedsApproval>().expect("NeedsApproval");
        assert_eq!(na.entries, vec![e("core.sshcommand", ssh)]);
        let ok = RemoteTrust::test(&[e("core.sshcommand", ssh)], &[&clone]);
        git_remote(&clone, &ok, &["fetch", "-q", "origin"]).await.unwrap();
        sh(&clone, &["config", "core.sshCommand", "ssh -i /nonexistent/k2"]);
        let err = git_remote(&clone, &ok, &["fetch", "-q", "origin"]).await.unwrap_err();
        assert!(err.downcast_ref::<NeedsApproval>().is_some());
        sh(&clone, &["config", "core.sshCommand", ssh]);
        sh(&clone, &["config", "credential.helper", "store"]);
        let err = git_remote(&clone, &ok, &["fetch", "-q", "origin"]).await.unwrap_err();
        assert_eq!(err.downcast_ref::<NeedsApproval>().unwrap().entries, vec![e("credential.helper", "store")]);
        // an in-project path can never be approved
        sh(&clone, &["config", "--unset", "credential.helper"]);
        sh(&clone, &["config", "core.sshCommand", "ssh -i k"]);
        let ok = RemoteTrust::test(&[e("core.sshcommand", "ssh -i k")], &[&clone]);
        let err = git_remote(&clone, &ok, &["fetch", "-q", "origin"]).await.unwrap_err();
        assert!(err.downcast_ref::<UntrustedPath>().is_some(), "{err:#}");
    }

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[tokio::test]
    async fn repo_alias_blocks_remote_ops() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        sh(&clone, &["config", "alias.credential-store", "!touch /tmp/sf-never"]);
        let err = git_remote(&clone, &RemoteTrust::test(&[], &[&clone]), &["fetch", "-q", "origin"]).await.unwrap_err();
        let u = err.downcast_ref::<UntrustedPath>().expect("UntrustedPath");
        assert!(u.key.starts_with("alias."), "{}", u.key);
        assert!(!format!("{err:#}").contains("/tmp/sf-never"));
    }

    /// The credential helper starts in the neutral folder (not in branch content), and the rebuilt
    /// (absolute) form of the approved value runs
    #[cfg(unix)]
    #[tokio::test]
    async fn helper_runs_in_neutral_dir() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        let tools = tempfile::tempdir().unwrap();
        let marker = tools.path().join("pwd");
        let helper = tools.path().join("git-credential-store");
        std::fs::write(&helper, format!("#!/bin/sh\npwd > {}\n", marker.display())).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = crate::integrations::testserver::serve(axum::Router::new().fallback(|| async {
            (axum::http::StatusCode::UNAUTHORIZED, [("WWW-Authenticate", "Basic realm=\"x\"")], "no")
        }))
        .await;
        let url = format!("{}r.git", f.url);
        sh(&clone, &["remote", "add", "web", &url]);
        let entry = e("credential.helper", &helper.display().to_string());
        sh(&clone, &["config", "credential.helper", &entry.value]);
        let trust = RemoteTrust::test(std::slice::from_ref(&entry), &[&clone]);
        let _ = git_remote(&clone, &trust, &["fetch", "-q", "web"]).await;
        let pwd = std::fs::read_to_string(&marker).expect("helper ran");
        assert_eq!(pwd.trim(), "/", "helper cwd");
    }

    #[test]
    fn pinned_config_resets_and_reorders_helpers() {
        let all = vec![
            (false, e("credential.helper", "osxkeychain")),
            (false, e("core.sshcommand", "ssh -v")),
            (true, e("credential.helper", "store")),
            (true, e("credential.https://ex.com.helper", "cache")),
            (true, e("core.sshcommand", "ssh -4")),
            (true, e("credential.username", "bob")),
        ];
        let store = installed_helper("store").expect("git-credential-store");
        let cache = installed_helper("cache").expect("git-credential-cache");
        assert_eq!(
            pinned_config(&all, &[]).unwrap(),
            kv(&[
                ("core.sshCommand", "ssh -4"),
                ("credential.helper", ""),
                ("credential.helper", "osxkeychain"),
                ("credential.helper", &store),
                ("credential.https://ex.com.helper", ""),
                ("credential.https://ex.com.helper", &cache),
            ])
        );
        // if not in the repo, the user's global ssh is pinned, else plain `ssh`
        let p = pinned_config(&[(false, e("credential.helper", "osxkeychain")), (false, e("core.sshcommand", "ssh -v"))], &[]).unwrap();
        assert_eq!(p, kv(&[("core.sshCommand", "ssh -v"), ("credential.helper", ""), ("credential.helper", "osxkeychain")]));
        assert_eq!(pinned_config(&[], &[]).unwrap(), kv(&[("core.sshCommand", "ssh"), ("credential.helper", "")]));
    }

    /// Pinning is fail-closed: if a repo entry cannot be resolved there is no fallback to the raw value,
    /// an error is returned; even if approved, an off-grammar value does not start git
    #[tokio::test]
    async fn pinned_config_fails_closed() {
        let bad = (true, e("credential.helper", "!touch /tmp/x"));
        let err = pinned_config(std::slice::from_ref(&bad), &[]).unwrap_err();
        assert_eq!(err.0, "credential.helper");
        // the user's global value is not checked, it stays as is
        assert!(pinned_config(&[(false, bad.1.clone())], &[]).is_ok());
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        let marker = d.path().join("ran");
        let entry = e("credential.helper", &format!("!touch {}", marker.display()));
        sh(&clone, &["config", "credential.helper", &entry.value]);
        // present in the approval record (e.g. approved in an old version) but no longer fits the grammar
        let trust = RemoteTrust::test(std::slice::from_ref(&entry), &[&clone]);
        let err = git_remote(&clone, &trust, &["fetch", "-q", "origin"]).await.unwrap_err();
        assert!(err.downcast_ref::<UntrustedPath>().is_some(), "{err:#}");
        assert!(!marker.exists());
    }

    /// The command-scoped `core.sshCommand=false`/`credential.helper=` values of SAFE_CONFIG do not mix
    /// into the entries read (if they did, ssh would be `false` and helpers would be reset)
    #[tokio::test]
    async fn scoped_entries_skip_command_scope() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        sh(&clone, &["config", "credential.helper", "store"]);
        let all = scoped_entries(&clone).await.unwrap();
        assert!(all.iter().all(|(_, e)| !(e.key == "core.sshcommand" && e.value == "false")), "{all:?}");
        let p = pinned_config(&all, &[]).unwrap();
        assert_eq!(p.last(), Some(&("credential.helper".to_string(), installed_helper("store").unwrap())), "{p:?}");
        assert_ne!(p[0].1, "false");
    }

    /// Pinning with environment variables: outside `GIT_CONFIG_*` stays overridden, a `=` in a value does
    /// not mix into the key
    #[tokio::test]
    async fn pinned_env_overrides_inherited_git_config() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        let mut c = std::process::Command::new("git");
        c.env("GIT_CONFIG_COUNT", "3")
            .env("GIT_CONFIG_KEY_0", "credential.helper")
            .env("GIT_CONFIG_VALUE_0", "!evil0")
            .env("GIT_CONFIG_KEY_2", "credential.helper")
            .env("GIT_CONFIG_VALUE_2", "!evil2")
            .env("GIT_CONFIG_PARAMETERS", "'credential.helper'='!evil-p'");
        apply_pinned(&mut c, &kv(&[("core.sshCommand", "ssh -o X=1"), ("credential.helper", ""), ("credential.helper", "store")]));
        let out = c.arg("-C").arg(&clone).args(["config", "--get-all", "credential.helper"]).output().unwrap();
        let got = String::from_utf8_lossy(&out.stdout);
        assert!(!got.contains("evil"), "{got}");
        assert_eq!(got.lines().last(), Some("store"), "{got}");
        let mut c2 = std::process::Command::new("git");
        apply_pinned(&mut c2, &kv(&[("core.sshCommand", "ssh -o X=1")]));
        let out = c2.arg("-C").arg(&clone).args(["config", "--get", "core.sshCommand"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ssh -o X=1");
    }

    /// A helper added to the repo after the check does not run: the command line reset drops it
    #[tokio::test]
    async fn pinned_helper_overrides_repo_config() {
        let d = tempfile::tempdir().unwrap();
        let (_, clone) = origin_and_clone(d.path(), "p");
        let marker = d.path().join("ran");
        sh(&clone, &["config", "credential.helper", &format!("!touch {}", marker.display())]);
        let fill = |extra: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.arg("-C").arg(&clone).args(extra).args(["credential", "fill"]);
            c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_ASKPASS", "/bin/false").env("SSH_ASKPASS", "/bin/false");
            c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            let mut ch = c.spawn().unwrap();
            use std::io::Write;
            ch.stdin.take().unwrap().write_all(b"protocol=https\nhost=ex.com\n\n").unwrap();
            ch.wait().unwrap();
        };
        // positive control: without the reset the repo helper runs
        fill(&[]);
        assert!(marker.exists());
        std::fs::remove_file(&marker).unwrap();
        let pinned: Vec<String> = pinned_config(&[], &[]).unwrap().into_iter().flat_map(|(k, v)| ["-c".to_string(), format!("{k}={v}")]).collect();
        let pinned: Vec<&str> = pinned.iter().map(String::as_str).collect();
        fill(&pinned);
        assert!(!marker.exists(), "repo helper must not run after the command-line reset");
    }
}
