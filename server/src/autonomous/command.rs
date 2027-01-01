//! Which shell commands autonomous mode may approve without the user.
//!
//! Only programs, subcommands and options named here pass, and everything whose text cannot be read with
//! certainty is asked. Still this is a filter, not a sandbox: the scripts, tests and build files of the project
//! run unread and can do anything the user account can, and a script that publishes something is only noticed by
//! its name. The check keeps commands that leave the slot, publish something, are hard to undo or touch
//! Software Factory in front of the user.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::permissions::{is_hidden_char, never_allowed};

/// What the check needs to know about the slot
pub struct Slot {
    /// Canonical slot folder
    pub dir: PathBuf,
    /// The job's own branch, if the agent may push it (never in a round opened by outside feedback)
    pub push_branch: Option<String>,
    /// The project's own list of allowed commands (`agentCommands`)
    pub commands: Vec<String>,
    /// The verified repos in the slot
    pub repos: Vec<Repo>,
}

/// State of a repo in the slot that decides what a `git push` does
pub struct Repo {
    /// Canonical folder
    pub dir: PathBuf,
    /// Checked out branch (`None`: detached or unreadable)
    pub branch: Option<String>,
    /// Branches that must not be pushed to: the default branch and what the project folder has checked out
    pub protected: Vec<String>,
    /// `git config --list`, keys as git prints them
    pub config: Vec<(String, String)>,
}

type Check = Result<(), &'static str>;

/// May the command run without asking the user; the reason if not (for tests and the log)
pub fn check(cmd: &str, slot: &Slot) -> Check {
    if cmd.chars().any(|c| is_hidden_char(c) && c != '\n' && c != '\t') {
        return Err("hidden characters");
    }
    Checker { slot, bases: vec![slot.dir.clone()] }.script(cmd, 0)
}

// ---------- reading the shell text ----------

#[derive(Debug, Default, Clone)]
struct Word {
    text: String,
    /// Holds a variable or a command substitution: the real value is unknown
    dynamic: bool,
    quoted: bool,
}

#[derive(Debug, Default)]
struct Simple {
    words: Vec<Word>,
    redirects: Vec<Word>,
}

#[derive(Debug, Default)]
struct Parsed {
    commands: Vec<Simple>,
}

struct Reader {
    chars: Vec<char>,
    pos: usize,
    out: Parsed,
}

const MAX_DEPTH: usize = 8;

/// Shell words that start a construct this reader does not follow
const KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "fi", "for", "foreach", "while", "until", "do", "done", "case", "esac", "select", "function", "repeat", "coproc", "end", "{", "}", "[[", "]]", "!",
];

impl Reader {
    fn read(text: &str) -> Result<Parsed, &'static str> {
        let mut r = Reader { chars: text.chars().collect(), pos: 0, out: Parsed::default() };
        r.list(None, 0)?;
        Ok(r.out)
    }

    fn peek(&self, n: usize) -> Option<char> {
        self.chars.get(self.pos + n).copied()
    }

    /// Commands up to `close` (or the end)
    fn list(&mut self, close: Option<char>, depth: usize) -> Result<(), &'static str> {
        if depth > MAX_DEPTH {
            return Err("nested too deeply");
        }
        let mut cur = Simple::default();
        loop {
            match self.peek(0) {
                None if close.is_some() => return Err("unbalanced parentheses"),
                None => break,
                Some(c) if Some(c) == close => {
                    self.pos += 1;
                    break;
                }
                Some(' ' | '\t') => self.pos += 1,
                Some('\\') if self.peek(1) == Some('\n') => self.pos += 2,
                Some('#') => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.pos += 1;
                    }
                }
                Some(c @ (';' | '\n' | '&' | '|')) => {
                    if c == '&' && self.peek(1) == Some('>') {
                        self.pos += 1;
                        self.redirect(&mut cur, depth)?;
                        continue;
                    }
                    if c == ';' && self.peek(1) == Some(';') {
                        return Err("unsupported shell syntax");
                    }
                    self.pos += if c != ';' && c != '\n' && (self.peek(1) == Some(c) || (c == '|' && self.peek(1) == Some('&'))) { 2 } else { 1 };
                    self.end(&mut cur);
                }
                Some('<' | '>') => self.redirect(&mut cur, depth)?,
                Some('(') if cur.words.is_empty() && cur.redirects.is_empty() && self.peek(1) != Some('(') => {
                    self.pos += 1;
                    self.list(Some(')'), depth + 1)?;
                    // Only a separator, a redirect or the end may follow
                    while matches!(self.peek(0), Some(' ' | '\t')) {
                        self.pos += 1;
                    }
                    if !matches!(self.peek(0), None | Some(')' | ';' | '\n' | '&' | '|' | '>' | '<' | '#')) {
                        return Err("unsupported shell syntax");
                    }
                }
                Some('(' | ')') => return Err("unsupported shell syntax"),
                Some(_) => {
                    let w = self.word(depth)?;
                    // `2>file`: the number belongs to the redirect
                    if matches!(self.peek(0), Some('<' | '>')) && !w.quoted && !w.text.is_empty() && w.text.chars().all(|c| c.is_ascii_digit()) {
                        continue;
                    }
                    cur.words.push(w);
                }
            }
        }
        self.end(&mut cur);
        Ok(())
    }

    fn end(&mut self, cur: &mut Simple) {
        let done = std::mem::take(cur);
        if !done.words.is_empty() || !done.redirects.is_empty() {
            self.out.commands.push(done);
        }
    }

    fn redirect(&mut self, cur: &mut Simple, depth: usize) -> Result<(), &'static str> {
        let op = self.peek(0);
        self.pos += 1;
        match (op, self.peek(0)) {
            // here-documents, here-strings, `<>` and process substitution
            (Some('<'), Some('<' | '>' | '(')) | (Some('>'), Some('(')) => return Err("unsupported shell syntax"),
            (Some('>'), Some('>' | '|')) => self.pos += 1,
            _ => {}
        }
        let dup = self.peek(0) == Some('&');
        if dup {
            self.pos += 1;
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.pos += 1;
        }
        let target = self.word(depth)?;
        // zsh has `>!`
        if (target.text.is_empty() && !target.dynamic) || target.text.starts_with('!') {
            return Err("unsupported shell syntax");
        }
        if !(dup && target.text.chars().all(|c| c.is_ascii_digit() || c == '-')) {
            cur.redirects.push(target);
        }
        Ok(())
    }

    fn word(&mut self, depth: usize) -> Result<Word, &'static str> {
        let mut w = Word::default();
        while let Some(c) = self.peek(0) {
            match c {
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | ')' => break,
                '(' | '`' => return Err("unsupported shell syntax"),
                '\\' => {
                    self.pos += 1;
                    match self.peek(0) {
                        None => return Err("unsupported shell syntax"),
                        Some('\n') => {}
                        Some(e) => {
                            w.text.push(e);
                            w.quoted = true;
                        }
                    }
                    self.pos += 1;
                }
                '\'' => {
                    w.quoted = true;
                    self.pos += 1;
                    loop {
                        match self.peek(0) {
                            None => return Err("unbalanced quotes"),
                            Some('\'') => break,
                            Some(e) => w.text.push(e),
                        }
                        self.pos += 1;
                    }
                    self.pos += 1;
                }
                '"' => {
                    w.quoted = true;
                    self.pos += 1;
                    loop {
                        match self.peek(0) {
                            None => return Err("unbalanced quotes"),
                            Some('"') => break,
                            Some('`') => return Err("unsupported shell syntax"),
                            Some('$') => self.dollar(&mut w, depth, true)?,
                            Some('\\') => {
                                self.pos += 1;
                                match self.peek(0) {
                                    None => return Err("unbalanced quotes"),
                                    Some('\n') => {}
                                    Some(e @ ('$' | '`' | '"' | '\\')) => w.text.push(e),
                                    Some(e) => w.text.extend(['\\', e]),
                                }
                                self.pos += 1;
                            }
                            Some(e) => {
                                w.text.push(e);
                                self.pos += 1;
                            }
                        }
                    }
                    self.pos += 1;
                }
                '$' => self.dollar(&mut w, depth, false)?,
                _ => {
                    w.text.push(c);
                    self.pos += 1;
                }
            }
        }
        Ok(w)
    }

    /// `$NAME`, `${NAME}` and `$(command)`; the command is checked like any other. Everything else that
    /// starts with `$` is refused.
    fn dollar(&mut self, w: &mut Word, depth: usize, in_quotes: bool) -> Result<(), &'static str> {
        self.pos += 1;
        match self.peek(0) {
            Some('(') if self.peek(1) != Some('(') => {
                self.pos += 1;
                self.list(Some(')'), depth + 1)?;
                w.dynamic = true;
            }
            Some('{') => {
                let name: String = self.chars[self.pos + 1..].iter().take_while(|c| **c != '}').collect();
                if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err("unsupported shell syntax");
                }
                self.pos += name.chars().count() + 2;
                if self.pos > self.chars.len() {
                    return Err("unsupported shell syntax");
                }
                w.dynamic = true;
            }
            Some(c) if c.is_ascii_alphanumeric() || "_?!#@*$-".contains(c) => {
                if c.is_ascii_alphabetic() || c == '_' {
                    while self.peek(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                        self.pos += 1;
                    }
                } else {
                    self.pos += 1;
                }
                // zsh: `$name[…]` and `$name:h`
                if !in_quotes && matches!(self.peek(0), Some('[' | ':')) {
                    return Err("unsupported shell syntax");
                }
                w.dynamic = true;
            }
            Some('\'' | '"' | '(' | '[') if !in_quotes => return Err("unsupported shell syntax"),
            Some('(' | '[') => return Err("unsupported shell syntax"),
            // A lone `$` (end of a pattern)
            _ => w.text.push('$'),
        }
        Ok(())
    }
}

// ---------- rules ----------

/// Print or compute text only: their arguments are not paths and may hold variables
const TEXT: &[&str] = &["echo", "printf", "true", "false", ":", "test", "[", "sleep", "date", "seq", "tr", "basename", "dirname", "exit", "return", "pwd", "whoami", "id", "uname"];
/// First argument is a pattern or program text, not a path
const PATTERN_FIRST: &[&str] = &["grep", "egrep", "fgrep", "rg", "jq", "sed", "awk", "cut"];
/// File tools; every path they are given is checked
const FILE_TOOLS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "cp", "mv", "rm", "rmdir", "unlink", "touch", "ln", "tee", "truncate", "chmod", "mkdir", "diff", "cmp", "comm", "sort", "uniq", "stat", "file", "du", "tree", "which", "type", "realpath", "readlink",
    "md5", "md5sum", "shasum", "sha256sum", "cksum", "od", "hexdump", "nl", "paste", "join", "fold", "column", "tac", "rev", "strings",
];
/// Change or remove the files they are given
const WRITERS: &[&str] = &["cp", "mv", "rm", "rmdir", "unlink", "touch", "ln", "tee", "truncate", "chmod"];
/// What `xargs` and `find -exec` may start: they get files, and with `xargs` options, this check does not see
const XARGS_OK: &[&str] = &["echo", "ls", "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "stat", "file", "basename", "dirname", "jq"];
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];
const INTERPRETERS: &[&str] = &["python", "node", "nodejs", "tsx", "ts-node", "ruby", "perl", "php"];
const PACKAGE_TOOLS: &[&str] = &["npm", "pnpm", "yarn", "bun"];
const PACKAGE_RUNNERS: &[&str] = &["npx", "pnpx", "bunx"];
/// Build and test tools that come as npm packages. Without the ones that start another program they are given
/// (`c8`, `nyc`, `concurrently`, `nx exec`) or that change a database (`prisma`).
const NODE_TOOLS: &[&str] = &[
    "vitest", "jest", "mocha", "ava", "tsc", "vue-tsc", "svelte-check", "eslint", "prettier", "biome", "oxlint", "stylelint", "vite", "rollup", "webpack", "esbuild", "tsup", "next", "nuxt", "astro", "playwright", "cypress", "turbo", "tailwindcss", "knip",
];
const PYTHON_TOOLS: &[&str] = &["pytest", "unittest", "ruff", "black", "mypy", "isort", "flake8", "pylint", "pyright", "coverage", "compileall", "venv", "pip"];
/// Other build and test tools, run with any options; their paths are checked
const BUILD_TOOLS: &[&str] = &["rustfmt", "gofmt", "rspec", "rubocop", "phpunit", "pest", "phpstan", "pint", "php-cs-fixer", "psalm", "gradle", "gradlew", "ctest", "ninja", "shellcheck", "shfmt"];
/// Run named targets of the project
const TASK_RUNNERS: &[&str] = &["make", "gmake", "just", "task", "rake"];

/// Tools of which only these subcommands are known
const SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("cargo", &["build", "b", "check", "c", "test", "t", "run", "r", "bench", "clippy", "fmt", "doc", "d", "tree", "metadata", "update", "add", "remove", "rm", "clean", "fix", "fetch", "nextest", "generate-lockfile", "locate-project", "pkgid", "version", "help", "audit", "deny", "machete"]),
    ("go", &["build", "test", "vet", "fmt", "run", "mod", "list", "doc", "version", "generate", "get", "clean", "work"]),
    ("golangci-lint", &["run", "linters", "version"]),
    ("pip", &["list", "show", "freeze", "check"]),
    ("uv", &["run", "sync", "lock", "add", "remove", "venv", "tree", "version"]),
    ("poetry", &["run", "install", "add", "remove", "update", "lock", "show", "check", "build", "version"]),
    ("pipenv", &["run", "install", "sync", "graph", "lock"]),
    ("bundle", &["exec", "install", "check", "show", "list", "info", "update"]),
    ("gem", &["list", "which"]),
    ("composer", &["install", "update", "require", "remove", "run", "run-script", "test", "lint", "check", "dump-autoload", "dumpautoload", "validate", "show", "outdated"]),
    ("dotnet", &["build", "test", "restore", "format", "clean", "list", "add", "remove", "sln", "run"]),
    ("mvn", &["clean", "validate", "compile", "test", "test-compile", "package", "verify"]),
    ("mvnw", &["clean", "validate", "compile", "test", "test-compile", "package", "verify"]),
    ("swift", &["build", "test"]),
    ("dart", &["test", "analyze", "format", "pub"]),
    ("flutter", &["test", "analyze", "pub", "build"]),
    ("mix", &["test", "compile", "format", "deps.get"]),
    ("playwright", &["test", "install", "show-report"]),
    ("cypress", &["run", "verify"]),
    ("turbo", &["run"]),
    ("next", &["build", "dev", "start", "lint", "info"]),
    ("nuxt", &["build", "dev", "prepare", "typecheck", "generate"]),
    ("coverage", &["run", "report", "html", "xml", "json", "combine", "erase"]),
];
/// Framework consoles kept in the project: their other commands run code from the command line or drop data
const CONSOLES: &[(&str, &[&str])] = &[
    ("artisan", &["test", "list", "about", "migrate", "route:list", "config:clear", "cache:clear", "route:clear", "view:clear", "optimize:clear"]),
    ("manage.py", &["test", "check", "makemigrations", "migrate", "showmigrations"]),
    ("rails", &["test", "routes", "zeitwerk:check", "db:migrate"]),
];
/// Options by which a known tool starts another program, writes a file or changes the user's installation
const TOOL_OPTIONS: &[(&str, &[&str])] = &[
    ("cargo", &["config", "Z"]),
    ("go", &["exec", "toolexec", "vettool", "overlay"]),
    ("uv", &["system", "break-system-packages"]),
    ("playwright", &["with-deps"]),
    ("sort", &["o", "output", "compress-program"]),
    ("tree", &["o", "R"]),
    ("bundle", &["system", "global"]),
];

const PACKAGE_COMMANDS: &[&str] = &[
    "test", "t", "tst", "start", "stop", "restart", "ci", "install", "i", "in", "add", "remove", "rm", "uninstall", "un", "update", "up", "upgrade", "ls", "list", "ll", "outdated", "audit", "view", "info", "explain", "why", "pack", "prune", "dedupe", "rebuild", "root", "prefix", "bin", "help", "fund",
];
const PACKAGE_ADD: &[&str] = &["install", "i", "in", "add", "update", "up", "upgrade"];
const PACKAGE_RUN: &[&str] = &["run", "run-script", "rum", "urn"];
/// Scripts that `yarn`, `pnpm` and `bun` also run without `run`; any other word could be a program
const SCRIPT_NAMES: &[&str] = &["build", "dev", "lint", "format", "typecheck", "type-check", "check", "coverage", "e2e", "unit", "preview"];
/// Options of the package managers themselves (without the value part)
const PACKAGE_OPTIONS: &[&str] = &[
    "-d", "-D", "-E", "-O", "-P", "-w", "-s", "-r", "-y", "-C", "-F", "--prefix", "--cwd", "--dir", "--workspace", "--workspaces", "--filter", "--if-present", "--silent", "--save", "--save-dev", "--save-exact", "--save-optional", "--save-peer", "--dev", "--exact", "--frozen-lockfile", "--immutable", "--no-audit", "--no-fund",
    "--no-save", "--legacy-peer-deps", "--force", "--ignore-scripts", "--omit", "--include", "--production", "--prefer-offline", "--offline", "--recursive", "--parallel", "--json", "--depth", "--version", "-v", "--help", "--quiet", "--verbose", "--loglevel", "--package-lock-only", "--dry-run", "--all", "--long",
];

/// Variables that may be set for a command. Many others make a program load or run something.
const VARIABLES: &[&str] = &["CI", "NODE_ENV", "DEBUG", "FORCE_COLOR", "NO_COLOR", "RUST_BACKTRACE", "RUST_LOG", "TZ", "LANG", "LC_ALL", "PORT"];

/// Words of a script or task name that stand for publishing (`npm run deploy:prod`, `make release`). Names are
/// free text, so this cannot be an allow list: a script that publishes under another name is not noticed.
const DEPLOY_WORDS: &[&str] = &["release", "push", "upload", "provision", "promote", "rollout"];
const DEPLOY_PREFIXES: &[&str] = &["deploy", "publish"];

/// Extensions of files that `find -delete` may remove by pattern
const LEFTOVERS: &[&str] = &["snap", "log", "tmp", "bak", "orig", "pyc", "map"];
const SCRIPT_ENDINGS: &[&str] = &[".sh", ".bash", ".py", ".js", ".mjs", ".cjs", ".ts", ".rb", ".pl", ".php"];
const SYSTEM_DIRS: &[&str] = &["/bin/", "/usr/bin/", "/usr/local/bin/", "/opt/homebrew/bin/"];

/// Long options of the reading git commands (exact names, without the value)
const GIT_READ_OPTIONS: &[&str] = &[
    "stat", "name-only", "name-status", "numstat", "shortstat", "summary", "cached", "staged", "oneline", "short", "long", "porcelain", "branch", "graph", "all", "word-diff", "color", "no-color", "decorate", "no-decorate", "format", "pretty", "abbrev", "abbrev-commit", "author", "since", "until", "after", "before", "date",
    "grep", "max-count", "skip", "patch", "no-patch", "follow", "first-parent", "merges", "no-merges", "no-walk", "reverse", "diff-filter", "ignore-all-space", "ignore-space-change", "ignore-blank-lines", "ignore-case", "minimal", "unified", "function-context", "exit-code", "quiet", "check", "find-renames", "no-renames",
    "merge-base", "merged", "no-merged", "contains", "ignored", "untracked-files", "abbrev-ref", "verify", "show-toplevel", "show-prefix", "show-current", "git-dir", "git-common-dir", "is-inside-work-tree", "symbolic-full-name", "count", "left-right", "tags", "heads", "always", "dirty", "exclude-standard", "others", "modified",
    "deleted", "error-unmatch", "stage", "full-name", "full-index", "line-number", "files-with-matches", "files-without-match", "word-regexp", "fixed-strings", "extended-regexp", "untracked", "no-index", "raw", "root", "no-commit-id", "is-ancestor", "no-ext-diff", "no-textconv", "sort", "verbose", "non-matching", "numbered", "email",
];

struct Checker<'a> {
    slot: &'a Slot,
    /// Folders the command may be running in: the slot root and every `cd` target. A `cd` may fail, so a path
    /// has to be fine from all of them. The folder an earlier call of the session went to is not known here.
    bases: Vec<PathBuf>,
}

impl Checker<'_> {
    fn script(&mut self, text: &str, depth: usize) -> Check {
        if depth > MAX_DEPTH {
            return Err("nested too deeply");
        }
        let commands = Reader::read(text)?.commands;
        if commands.is_empty() {
            return Err("no command");
        }
        for c in commands {
            for r in &c.redirects {
                if r.dynamic {
                    return Err("unknown redirect target");
                }
                if !matches!(r.text.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr") {
                    self.written(r)?;
                }
            }
            let n = c.words.iter().position(|w| !is_assignment(&w.text)).unwrap_or(c.words.len());
            self.assignments(&c.words[..n])?;
            if n < c.words.len() {
                self.program(&c.words[n..], depth)?;
            }
        }
        Ok(())
    }

    fn assignments(&self, words: &[Word]) -> Check {
        for w in words {
            let (name, value) = w.text.split_once('=').ok_or("unknown variable")?;
            if !VARIABLES.contains(&name) {
                return Err("sets a variable that may steer other programs");
            }
            if value.contains(['$', '`']) {
                return Err("unknown value");
            }
            if !w.dynamic {
                self.path(&Word { text: value.to_string(), ..Default::default() })?;
            }
        }
        Ok(())
    }

    /// `words[0]` is the program. What is not named in the lists above is asked.
    fn program(&mut self, words: &[Word], depth: usize) -> Check {
        if depth > MAX_DEPTH {
            return Err("nested too deeply");
        }
        let Some(first) = words.first() else { return Err("no program") };
        let args = &words[1..];
        if first.dynamic || first.text.is_empty() || !first.text.chars().all(|c| c.is_ascii_alphanumeric() || "_./-+:[".contains(c)) {
            return Err("unknown program");
        }
        if !first.quoted && KEYWORDS.contains(&first.text.as_str()) {
            return Err("unsupported shell syntax");
        }
        if args.iter().any(|w| touches_sf(&w.text)) {
            return Err("touches Software Factory");
        }
        let name = self.program_known(&first.text)?;
        let name = name.as_str();
        if self.in_project_list(name, words) {
            return self.paths(args);
        }
        if name != "script" && !is_known(name) {
            return Err("program is not on the list");
        }
        if TEXT.contains(&name) {
            return text_tool(name, args);
        }
        match name {
            "cd" => return self.cd(args),
            "git" => return self.git(args),
            "set" => {
                let plain = |w: &Word| !w.dynamic && (w.text == "pipefail" || (w.text.len() > 1 && w.text.starts_with(['-', '+']) && w.text[1..].chars().all(|c| "euxo".contains(c))));
                return if !args.is_empty() && args.iter().all(plain) { Ok(()) } else { Err("shell option") };
            }
            "export" => return if args.iter().all(|w| is_assignment(&w.text)) { self.assignments(args) } else { Err("unknown export") },
            "env" | "command" | "nohup" | "time" | "timeout" | "nice" => return self.wrapper(name, args, depth),
            _ if SHELLS.contains(&name) => return self.shell(args, depth),
            _ => {}
        }
        // From here on a value that is not known cannot be judged
        if args.iter().any(|w| w.dynamic) {
            return Err("unknown argument");
        }
        if name == "script" {
            self.script_file(first)?;
            return self.script_args(args);
        }
        if matches!(name, "source" | ".") {
            return if args.len() == 1 { self.script_file(&args[0]) } else { Err("unknown script") };
        }
        if INTERPRETERS.contains(&name) {
            return self.interpreter(name, args, depth);
        }
        if name == "xargs" {
            return xargs(args).and_then(|()| self.paths(args));
        }
        if name == "find" {
            return self.find(args, depth);
        }
        if PACKAGE_RUNNERS.contains(&name) {
            return self.package_runner(args, depth);
        }
        if PACKAGE_TOOLS.contains(&name) {
            return self.package_tool(name, args, depth);
        }
        if matches!(name, "docker" | "docker-compose" | "podman" | "podman-compose") {
            return self.docker(name, args);
        }
        if TASK_RUNNERS.contains(&name) {
            return self.task_runner(name, args);
        }
        if PATTERN_FIRST.contains(&name) {
            return self.pattern_tool(name, args);
        }
        if let Some((_, banned)) = TOOL_OPTIONS.iter().find(|(n, _)| *n == name) {
            let own = args.iter().map(|w| w.text.as_str()).take_while(|w| *w != "--");
            if own.into_iter().any(|w| banned.iter().any(|o| has_option(w, o))) {
                return Err("tool option");
            }
        }
        if let Some((_, known)) = SUBCOMMANDS.iter().find(|(n, _)| *n == name) {
            return self.subcommand(name, known, args, depth);
        }
        if name == "uniq" && args.iter().filter(|w| !w.text.starts_with('-')).count() > 1 {
            return Err("writes its second file");
        }
        if !FILE_TOOLS.contains(&name) && deploy_args(args) {
            return Err("publishes or deploys");
        }
        if WRITERS.contains(&name) {
            for w in args.iter().filter(|w| !w.text.starts_with('-')) {
                self.written(w)?;
                if matches!(name, "rm" | "mv" | "chmod") && self.is_everything(&w.text) {
                    return Err("changes the whole slot");
                }
            }
        }
        self.paths(args)
    }

    /// The name under which the rules know the program: a bare name or a system path, or a file of the slot with
    /// such a name (`./gradlew`, `vendor/bin/phpunit`). `script` for another script file of the slot.
    fn program_known(&self, word: &str) -> Result<String, &'static str> {
        let base = word.rsplit('/').next().unwrap_or_default();
        if deploy_word(base) {
            return Err("publishes or deploys");
        }
        let name = name_of(base);
        let listed = self.slot.commands.iter().any(|c| c.split_whitespace().next() == Some(word));
        let system = SYSTEM_DIRS.iter().any(|d| word.strip_prefix(d) == Some(base));
        if !word.contains('/') || system {
            return if is_known(&name) || listed { Ok(name) } else { Err("program is not on the list") };
        }
        for b in &self.bases {
            if !lexical(b, word).starts_with(&self.slot.dir) {
                return Err("program outside the slot");
            }
            let real = physical(b, word).ok_or("unknown program")?;
            // A virtual environment links its `python` to the installed one; any other name behind a link is asked
            if !self.inside(&real) && name_of(&real.to_string_lossy()) != name {
                return Err("program outside the slot");
            }
        }
        if is_known(&name) || listed {
            Ok(name)
        } else if SCRIPT_ENDINGS.iter().any(|e| base.ends_with(e)) {
            Ok("script".into())
        } else {
            Err("program is not on the list")
        }
    }

    /// Does the command start with an entry of the project's command list. A bare name there does not lift the
    /// rules of a tool known here, and entries that may never run without asking do not count, as elsewhere.
    fn in_project_list(&self, name: &str, words: &[Word]) -> bool {
        if name == "git" || TASK_RUNNERS.contains(&name) || words.iter().any(|w| w.dynamic) {
            return false;
        }
        let whole = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        self.slot.commands.iter().any(|c| {
            let entry: Vec<&str> = c.split_whitespace().collect();
            (entry.len() > 1 || !is_known(name)) && entry.len() <= words.len() && entry.iter().zip(words).all(|(e, w)| *e == w.text) && !never_allowed(c) && !never_allowed(&whole)
        })
    }

    // ---------- paths ----------

    fn inside(&self, p: &Path) -> bool {
        p.starts_with(&self.slot.dir)
    }

    fn paths(&self, args: &[Word]) -> Check {
        args.iter().try_for_each(|w| self.path(w))
    }

    /// Nothing in the word may name something outside the slot or a git folder. Values of `a=b`, `a:b`,
    /// `a,b` and `{a,b}` are looked at one by one, and the word as a whole.
    fn path(&self, w: &Word) -> Check {
        if w.dynamic {
            return Err("unknown path");
        }
        for segment in w.text.split(['=', ',']) {
            if let Some(rest) = segment.strip_prefix("http://").or_else(|| segment.strip_prefix("https://")) {
                // A web address is no path, unless a program takes it for one
                if rest.contains("..") || rest.contains(['{', '\\']) {
                    return Err("path outside the slot");
                }
                continue;
            }
            // Every other scheme (`file://…`) is read as a path and leads out of the slot
            for piece in segment.split([':', '@', '{', '}']) {
                self.piece(piece)?;
                self.piece(piece.trim())?;
            }
        }
        // `-I../include`, `-rt/etc`: the value may begin after any of the letters
        if let Some(rest) = w.text.strip_prefix('-').filter(|r| !r.starts_with('-')) {
            for (i, c) in rest.char_indices() {
                self.piece(&rest[i..])?;
                if !c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
        if w.text.contains("://") { Ok(()) } else { self.piece(&w.text) }
    }

    fn piece(&self, piece: &str) -> Check {
        if piece.is_empty() || piece == "/dev/null" {
            return Ok(());
        }
        let parts: Vec<&str> = piece.split('/').collect();
        if piece.starts_with('~') || parts.iter().any(|p| p.starts_with('.') && p.contains(['*', '?', '['])) {
            return Err("path outside the slot");
        }
        if parts.iter().any(|p| p.eq_ignore_ascii_case(".git")) {
            return Err("git folder");
        }
        for b in &self.bases {
            if self.targets(b, piece)?.iter().any(|p| !self.inside(p)) {
                return Err("path outside the slot");
            }
        }
        Ok(())
    }

    /// Where the path leads; for a pattern (`*.ts`) every existing file it can stand for
    fn targets(&self, base: &Path, arg: &str) -> Result<Vec<PathBuf>, &'static str> {
        const MAX_FILES: usize = 20_000;
        let is_pattern = |p: &str| p.contains(['*', '?', '[']);
        let parts: Vec<&str> = arg.split('/').collect();
        let Some(n) = parts.iter().position(|p| is_pattern(p)) else { return Ok(vec![physical(base, arg).ok_or("unknown path")?]) };
        let head = if n == 0 { base.to_path_buf() } else { physical(base, &format!("{}/", parts[..n].join("/"))).ok_or("unknown path")? };
        if !self.inside(&head) || parts[n..].contains(&"..") {
            return Err("path outside the slot");
        }
        let mut found = vec![];
        let mut dirs = vec![head];
        for part in &parts[n..] {
            let mut next = vec![];
            for d in &dirs {
                if part.is_empty() {
                    next.push(d.clone());
                    continue;
                }
                if !is_pattern(part) {
                    next.push(physical(d, part).ok_or("unknown path")?);
                    continue;
                }
                // `**` may also stand for no folder at all
                if part.contains("**") {
                    next.push(d.clone());
                }
                let Ok(entries) = std::fs::read_dir(d) else { continue };
                // Only the fixed end of the pattern is compared, so this finds rather too much
                let end = part.rsplit(['*', '?', ']']).next().unwrap_or_default();
                for e in entries {
                    let name = e.map_err(|_| "unknown path")?.file_name();
                    let name = name.to_str().ok_or("unknown path")?;
                    if !name.starts_with('.') && name.ends_with(end) {
                        next.push(physical(d, name).ok_or("unknown path")?);
                    }
                }
                if next.len() + found.len() > MAX_FILES {
                    return Err("too many files");
                }
            }
            // A link out of the slot in the middle of the path counts too
            found.extend(next.iter().filter(|p| !self.inside(p)).cloned());
            dirs = next.into_iter().filter(|p| self.inside(p)).collect();
        }
        found.extend(dirs);
        Ok(found)
    }

    /// Target of a write: inside the slot and not a file that steers builds, hooks or agents
    fn written(&self, w: &Word) -> Check {
        self.path(w)?;
        // The shell makes several words of `{a,b}`
        if !w.quoted && w.text.contains('{') {
            return Err("unknown path");
        }
        for b in &self.bases {
            for p in self.targets(b, &w.text)? {
                let rel = p.strip_prefix(&self.slot.dir).map_err(|_| "path outside the slot")?;
                if super::is_steering_file(&rel.to_string_lossy()) {
                    return Err("control file");
                }
            }
        }
        Ok(())
    }

    /// `.`, `*` and the like at the slot root or the root of a repo
    fn is_everything(&self, arg: &str) -> bool {
        let arg = arg.strip_suffix('*').filter(|a| a.is_empty() || a.ends_with('/')).unwrap_or(arg);
        self.bases.iter().any(|b| physical(b, arg).is_none_or(|p| p == self.slot.dir || self.slot.repos.iter().any(|r| r.dir == p)))
    }

    fn cd(&mut self, args: &[Word]) -> Check {
        let [to] = args else { return Err("unknown folder") };
        if to.dynamic || to.text.starts_with('-') || to.text.is_empty() || to.text.contains(['*', '?', '[', '{']) {
            return Err("unknown folder");
        }
        self.path(to)?;
        let mut next = vec![];
        for b in &self.bases {
            let p = physical(b, &to.text).ok_or("unknown folder")?;
            if !self.inside(&p) {
                return Err("path outside the slot");
            }
            if p.is_dir() {
                next.push(p);
            }
        }
        if next.is_empty() {
            return Err("unknown folder");
        }
        next.retain(|p| !self.bases.contains(p));
        self.bases.extend(next);
        if self.bases.len() > 32 { Err("too many folders") } else { Ok(()) }
    }

    // ---------- programs that run something else ----------

    fn wrapper(&mut self, name: &str, args: &[Word], depth: usize) -> Check {
        // `command -v node` only looks the program up
        if name == "command" && args.first().is_some_and(|w| matches!(w.text.as_str(), "-v" | "-V")) {
            return Ok(());
        }
        let mut i = 0;
        while let Some(w) = args.get(i) {
            let t = w.text.as_str();
            match name {
                "env" if is_assignment(t) => self.assignments(&args[i..=i])?,
                "env" if t == "-u" && args.get(i + 1).is_some_and(|v| VARIABLES.contains(&v.text.as_str())) => i += 1,
                "time" if t == "-p" || t == "-l" => {}
                "nice" if t == "-n" => i += 1,
                "timeout" if matches!(t, "-k" | "-s") => i += 1,
                "timeout" if matches!(t, "--foreground" | "--preserve-status") => {}
                _ if t.starts_with('-') || w.dynamic => return Err("unknown wrapper option"),
                _ => break,
            }
            i += 1;
        }
        if name == "timeout" {
            // The duration
            if !args.get(i).is_some_and(|w| w.text.trim_end_matches(['s', 'm', 'h', 'd']).parse::<f64>().is_ok()) {
                return Err("unknown wrapper option");
            }
            i += 1;
        }
        if name == "env" && i >= args.len() {
            return Ok(());
        }
        self.program(&args[i.min(args.len())..], depth + 1)
    }

    fn shell(&mut self, args: &[Word], depth: usize) -> Check {
        let mut i = 0;
        let mut inline = false;
        while let Some(w) = args.get(i).filter(|w| w.text.starts_with('-') || w.dynamic) {
            if w.dynamic || w.text.len() < 2 || !w.text[1..].chars().all(|c| "euxlvco".contains(c)) {
                return Err("unknown shell option");
            }
            inline |= w.text.contains('c');
            if w.text.contains('o') {
                i += 1;
                if !args.get(i).is_some_and(|o| matches!(o.text.as_str(), "pipefail" | "errexit" | "nounset" | "xtrace")) {
                    return Err("unknown shell option");
                }
            }
            i += 1;
        }
        let Some(w) = args.get(i) else { return Err("shell reads its commands from input") };
        if w.dynamic {
            return Err("unknown script");
        }
        if inline {
            return self.script(&w.text, depth + 1);
        }
        self.script_file(w)?;
        self.script_args(&args[i + 1..])
    }

    /// A script of the project: it runs unread, like the project's own test command
    fn script_file(&self, w: &Word) -> Check {
        // `:` also keeps out `data:` and web addresses
        if w.dynamic || w.text == "-" || w.text.is_empty() || w.text.contains(':') {
            return Err("unknown script");
        }
        if deploy_word(w.text.rsplit('/').next().unwrap_or_default()) {
            return Err("publishes or deploys");
        }
        self.path(w)
    }

    fn script_args(&self, args: &[Word]) -> Check {
        if args.iter().any(|w| w.dynamic) {
            return Err("unknown argument");
        }
        if deploy_args(args) { Err("publishes or deploys") } else { self.paths(args) }
    }

    fn interpreter(&mut self, name: &str, args: &[Word], depth: usize) -> Check {
        let python = name == "python";
        let node_option = |t: &str| {
            matches!(
                t.split('=').next().unwrap_or_default(),
                "--test" | "--test-only" | "--test-name-pattern" | "--test-concurrency" | "--test-timeout" | "--test-reporter" | "--check" | "--max-old-space-size" | "--no-warnings" | "--enable-source-maps" | "--watch"
                    | "--experimental-strip-types" | "--experimental-vm-modules" | "--experimental-test-coverage"
            )
        };
        let mut i = 0;
        while let Some(w) = args.get(i).filter(|w| w.text.starts_with('-')) {
            let t = w.text.as_str();
            match name {
                _ if args.len() == 1 && (matches!(t, "--version" | "-V" | "--help") || (t == "-v" && !python)) => return Ok(()),
                "python" if t == "-m" => {
                    return if args.get(i + 1).is_some_and(|m| PYTHON_TOOLS.contains(&m.text.as_str())) { self.program(&args[i + 1..], depth + 1) } else { Err("unknown module") };
                }
                "python" if matches!(t, "-u" | "-B" | "-I" | "-s" | "-S" | "-O" | "-OO" | "-b" | "-E") => {}
                "node" | "nodejs" | "tsx" if node_option(t) => {
                    // `node --test` needs no file; options after it are still node's
                    if t == "--test" {
                        return if args[i + 1..].iter().all(|w| !w.text.starts_with('-') || node_option(&w.text)) { self.paths(args) } else { Err("code on the command line") };
                    }
                }
                "node" | "nodejs" | "tsx" | "ts-node" if matches!(t, "--import" | "--require" | "-r" | "--loader" | "--project") => {
                    i += 1;
                    args.get(i).map_or(Err("unknown script"), |w| self.script_file(w))?;
                }
                "ruby" | "perl" if t == "-w" || t == "-c" => {}
                "php" if t == "-l" => {}
                _ => return Err("code on the command line"),
            }
            i += 1;
        }
        let Some(script) = args.get(i) else { return Err("reads its code from input") };
        self.script_file(script)?;
        let args = &args[i + 1..];
        if let Some((_, known)) = CONSOLES.iter().find(|(c, _)| script.text.rsplit('/').next() == Some(*c))
            && !args.first().is_some_and(|a| known.contains(&a.text.as_str()))
        {
            return Err("console command");
        }
        self.script_args(args)
    }

    fn subcommand(&mut self, name: &str, known: &[&str], args: &[Word], depth: usize) -> Check {
        if let [only] = args
            && matches!(only.text.as_str(), "--version" | "-V" | "-v" | "--help")
        {
            return Ok(());
        }
        // `cargo +nightly`; any other option before the subcommand may take it as its value
        let at = args.iter().take_while(|w| w.text.starts_with('+') || matches!(w.text.as_str(), "-q" | "--quiet" | "-B" | "--batch-mode")).count();
        let Some(sub) = args.get(at).map(|w| w.text.as_str()).filter(|s| known.contains(s)) else { return Err("subcommand is not on the list") };
        let rest = &args[at + 1..];
        // Maven takes several goals
        if name.starts_with("mvn") && rest.iter().any(|w| !w.text.starts_with('-') && !known.contains(&w.text.as_str())) {
            return Err("subcommand is not on the list");
        }
        if matches!((name, sub), ("uv" | "poetry" | "pipenv", "run") | ("bundle", "exec")) {
            let skip = rest.iter().take_while(|w| matches!(w.text.as_str(), "--" | "--frozen" | "--locked" | "--no-sync")).count();
            return self.program(&rest[skip..], depth + 1);
        }
        if name == "coverage" && sub == "run" {
            return self.interpreter("python", rest, depth + 1);
        }
        if matches!((name, sub), ("composer", "run" | "run-script") | ("turbo", "run")) && rest.iter().any(|w| deploy_word(&w.text)) {
            return Err("publishes or deploys");
        }
        if matches!((name, sub), ("dart" | "flutter", "pub")) && !rest.first().is_some_and(|w| matches!(w.text.as_str(), "get" | "add" | "remove" | "upgrade" | "deps" | "outdated")) {
            return Err("subcommand is not on the list");
        }
        self.paths(args)
    }

    /// Plain target names, `-C <folder in the slot>` and `-j<N>`
    fn task_runner(&self, name: &str, args: &[Word]) -> Check {
        let make = matches!(name, "make" | "gmake");
        let number = |s: &str| s.chars().all(|c| c.is_ascii_digit());
        let mut i = 0;
        while let Some(w) = args.get(i) {
            let t = w.text.as_str();
            if make && t == "-C" {
                i += 1;
                let dir = args.get(i).ok_or("unknown folder")?;
                if dir.text.starts_with('-') || dir.text.contains(['=', '*', '?', '[', '{']) {
                    return Err("unknown folder");
                }
                self.path(dir)?;
            } else if make && t == "-j" {
                i += usize::from(args.get(i + 1).is_some_and(|n| !n.text.is_empty() && number(&n.text)));
            } else if !(make && t.strip_prefix("-j").is_some_and(number)) {
                if t.is_empty() || t.starts_with(['-', '.']) || !t.chars().all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c)) {
                    return Err("not a plain target");
                }
                if deploy_word(t) {
                    return Err("publishes or deploys");
                }
            }
            i += 1;
        }
        Ok(())
    }

    fn pattern_tool(&self, name: &str, args: &[Word]) -> Check {
        let has = |c: char, long: &[&str]| args.iter().any(|w| short_has(&w.text, c) || long.iter().any(|l| w.text.starts_with(l)));
        match name {
            "sed" => {
                if args.iter().any(|w| w.text.starts_with('-') && !matches!(w.text.as_str(), "-n" | "-E" | "-r" | "-i" | "-i.bak" | "-nE" | "-En")) {
                    return Err("sed option");
                }
                // macOS: `-i ''`
                let suffix = |i: usize| args[i].text.is_empty() && i > 0 && args[i - 1].text == "-i";
                let mut rest = (0..args.len()).filter(|i| !suffix(*i) && !args[*i].text.starts_with('-')).map(|i| &args[i]);
                if !rest.next().is_some_and(|w| sed_script_ok(&w.text)) {
                    return Err("sed script that may write or run something");
                }
                let writes = args.iter().any(|w| w.text.starts_with("-i"));
                return rest.try_for_each(|w| if writes { self.written(w) } else { self.path(w) });
            }
            "awk" => {
                let option = |t: &str| t.starts_with("-F") || t.starts_with("-v");
                if args.iter().any(|w| ["system", "|", ">", "getline", "@"].iter().any(|s| w.text.contains(s)) || (w.text.starts_with('-') && !option(&w.text))) {
                    return Err("awk program that may write or run something");
                }
            }
            "rg" if has('z', &["--pre", "--hostname-bin", "--search-zip"]) => return Err("runs another program"),
            _ => {}
        }
        // With the pattern in an option every other word is a file
        let grep = matches!(name, "grep" | "egrep" | "fgrep" | "rg");
        let explicit = name == "cut" || (grep && has('e', &["--regexp", "--file"])) || ((grep || name == "jq") && has('f', &["--file", "--from-file"]));
        let first = args.iter().position(|w| !w.text.starts_with('-'));
        for (i, w) in args.iter().enumerate() {
            let before = if i > 0 { args[i - 1].text.as_str() } else { "" };
            let pattern = match explicit {
                false => Some(i) == first,
                true if name == "cut" => before == "-d" || w.text.starts_with("-d"),
                true => matches!(before, "-e" | "--regexp"),
            };
            if !pattern {
                self.path(w)?;
            }
        }
        Ok(())
    }

    fn find(&mut self, args: &[Word], depth: usize) -> Check {
        let mut i = 0;
        // `-name '*.log'` as the only name test
        let mut pattern: Option<&str> = None;
        let mut mixed = false;
        while let Some(w) = args.get(i) {
            match w.text.as_str() {
                "-delete" => {
                    if mixed || !pattern.and_then(|p| p.strip_prefix("*.")).is_some_and(|e| LEFTOVERS.contains(&e)) {
                        return Err("removes files that are not named");
                    }
                }
                "-exec" | "-execdir" => {
                    let end = args[i + 1..].iter().position(|w| w.text == ";" || w.text == "+").ok_or("unknown find command")?;
                    let inner = &args[i + 1..i + 1 + end];
                    // Only programs that read: what is found may be a control file
                    if !inner.first().is_some_and(|w| XARGS_OK.contains(&w.text.as_str())) {
                        return Err("runs a program on files that are not named");
                    }
                    self.program(inner, depth + 1)?;
                    i += end + 1;
                }
                "-name" | "-iname" => {
                    mixed |= pattern.is_some();
                    i += 1;
                    pattern = args.get(i).map(|w| w.text.as_str());
                }
                "-not" | "!" | "-o" | "-or" | "(" | ")" | "," => mixed = true,
                // Patterns and values, not paths
                "-path" | "-ipath" | "-wholename" | "-regex" | "-iregex" | "-type" | "-maxdepth" | "-mindepth" | "-size" | "-mtime" | "-mmin" | "-perm" => i += 1,
                "-a" | "-and" | "-prune" | "-print" | "-print0" | "-empty" | "-ls" | "-quit" | "-depth" | "-E" | "-P" => {}
                t if t.starts_with('-') && t != "-newer" => return Err("unknown find option"),
                _ => self.path(w)?,
            }
            i += 1;
        }
        Ok(())
    }

    fn package_runner(&mut self, args: &[Word], depth: usize) -> Check {
        let skip = args.iter().take_while(|w| matches!(w.text.as_str(), "--yes" | "-y" | "--no" | "--no-install" | "--" | "--bun")).count();
        let Some(tool) = args.get(skip) else { return Err("unknown program") };
        // `vitest@2`; a name with a scope belongs to someone else, whatever its last part says
        let (bare, version) = tool.text.split_once('@').unwrap_or((&tool.text, ""));
        if !NODE_TOOLS.contains(&bare) || !version.chars().all(|c| c.is_ascii_alphanumeric() || ".-^~".contains(c)) {
            return Err("package is not on the list");
        }
        let mut words = vec![Word { text: bare.to_string(), ..Default::default() }];
        words.extend(args[skip + 1..].iter().cloned());
        self.program(&words, depth + 1)
    }

    fn package_tool(&mut self, name: &str, args: &[Word], depth: usize) -> Check {
        let mut i = 0;
        // Options before the command, with the folder or workspace they name
        while let Some(w) = args.get(i).filter(|w| w.text.starts_with('-')) {
            package_option(w)?;
            self.path(w)?;
            // `pnpm -w` is the workspace root and takes no value
            if matches!(w.text.as_str(), "-C" | "--prefix" | "--cwd" | "--dir" | "--filter" | "-F" | "--workspace") || (w.text == "-w" && name == "npm") {
                i += 1;
                self.path(args.get(i).ok_or("unknown folder")?)?;
            }
            i += 1;
        }
        let Some(cmd) = args.get(i).map(|w| w.text.as_str()) else {
            return if args.is_empty() == (name == "yarn") { Ok(()) } else { Err("package manager command") };
        };
        let rest = &args[i + 1..];
        let own = || rest.iter().take_while(|w| w.text != "--");
        if matches!(cmd, "exec" | "x" | "dlx") {
            return self.package_runner(rest, depth + 1);
        }
        let plain_script = |s: &str| s == "test" || SCRIPT_NAMES.contains(&s.split(':').next().unwrap_or_default());
        if PACKAGE_RUN.contains(&cmd) {
            // Without a name the scripts are listed
            if let Some(script) = own().find(|w| !w.text.starts_with('-')) {
                if deploy_word(&script.text) {
                    return Err("publishes or deploys");
                }
                // `bun run` also starts programs of the system
                if name == "bun" && !plain_script(&script.text) && !SCRIPT_ENDINGS.iter().any(|e| script.text.ends_with(e)) {
                    return Err("package manager command");
                }
            }
        } else if !PACKAGE_COMMANDS.contains(&cmd) {
            if name == "npm" {
                return Err("package manager command");
            }
            if NODE_TOOLS.contains(&cmd) {
                return self.program(&args[i..], depth + 1);
            }
            if !plain_script(cmd) {
                return Err("package manager command");
            }
            if deploy_word(cmd) {
                return Err("publishes or deploys");
            }
        }
        let for_script = name != "npm" && (!PACKAGE_COMMANDS.contains(&cmd) || matches!(cmd, "test" | "t"));
        for w in own() {
            // Options after a script name are for the script, except for npm
            if w.text.starts_with('-') && !for_script {
                package_option(w)?;
            }
            // Whatever it holds runs while it is installed, and no registry has seen it
            if PACKAGE_ADD.contains(&cmd) && w.text.contains([':', '#']) {
                return Err("package from an address");
            }
        }
        if name == "bun" && rest.iter().any(|w| ["-e", "-p", "-r", "--eval", "--print", "--preload", "--require", "--import"].iter().any(|o| w.text.starts_with(o))) {
            return Err("package manager option");
        }
        self.paths(args)
    }

    fn docker(&self, name: &str, args: &[Word]) -> Check {
        let mut words: Vec<&str> = args.iter().map(|w| w.text.as_str()).collect();
        let compose = name.ends_with("-compose") || words.first() == Some(&"compose");
        if words.first() == Some(&"compose") {
            words.remove(0);
        }
        // `-f file` before the compose command
        while compose && words.len() > 1 && matches!(words[0], "-f" | "--file") {
            words.drain(..2);
        }
        let ok: &[&str] = if compose { &["ps", "logs", "build", "up", "start", "restart", "stop", "images", "version"] } else { &["ps", "logs", "images", "version", "info"] };
        if !words.first().is_some_and(|w| ok.contains(w)) || words.contains(&"--push") {
            return Err("container command");
        }
        self.paths(args)
    }

    // ---------- git ----------

    fn git(&mut self, args: &[Word]) -> Check {
        if args.iter().any(|w| w.dynamic) {
            return Err("unknown argument");
        }
        let mut dirs = self.bases.clone();
        let mut i = 0;
        loop {
            match args.get(i).map(|w| w.text.as_str()) {
                Some("--no-pager") => i += 1,
                Some("-C") => {
                    let to = args.get(i + 1).ok_or("unknown folder")?;
                    self.path(to)?;
                    dirs = dirs.iter().map(|b| physical(b, &to.text).filter(|p| self.inside(p))).collect::<Option<_>>().ok_or("unknown folder")?;
                    i += 2;
                }
                // `-c`, `--git-dir`, `--exec-path`, …
                Some(o) if o.starts_with('-') && o != "--version" => return Err("git option"),
                Some(_) => break,
                None => return Ok(()),
            }
        }
        let sub = args[i].text.as_str();
        let rest = &args[i + 1..];
        let words: Vec<&str> = rest.iter().map(|w| w.text.as_str()).collect();
        let before: Vec<&str> = words.iter().copied().take_while(|w| *w != "--").collect();
        let only = |ok: &[&str]| before.iter().all(|w| !w.starts_with('-') || ok.contains(&w.split('=').next().unwrap_or_default()));
        // The short options of the reading commands only change the output, except `grep -O` (opens a pager)
        let reads = || {
            before.iter().all(|w| match w.strip_prefix("--") {
                Some(long) => GIT_READ_OPTIONS.contains(&long.split('=').next().unwrap_or_default()),
                None => !short_has(w, 'O'),
            })
        };
        let ok = match sub {
            "status" | "diff" | "log" | "show" | "blame" | "shortlog" | "describe" | "rev-parse" | "rev-list" | "ls-files" | "ls-tree" | "merge-base" | "name-rev" | "show-ref" | "for-each-ref" | "diff-tree" | "check-ignore" | "grep" => reads(),
            "cat-file" => only(&["-p", "-t", "-s", "-e"]),
            "--version" | "version" => true,
            // `-f` would add the files SF hides from the repository
            "add" => only(&["-A", "--all", "-u", "--update", "-N", "--intent-to-add", "-v", "--verbose", "-n", "--dry-run"]),
            // Without `--no-verify`: the project's hooks are its own checks
            "commit" => only(&["-m", "--message", "-a", "--all", "-am", "-q", "--quiet", "-qm", "-v", "-s", "--signoff", "-sm", "--amend", "--no-edit", "--allow-empty", "--fixup", "-F", "--file"]),
            "restore" | "mv" | "rm" => {
                for w in rest.iter().filter(|w| !w.text.starts_with('-')) {
                    self.written(w)?;
                }
                let known = match sub {
                    "restore" => only(&["--staged", "-S", "--worktree", "-W", "--source", "-s", "-q", "--quiet"]),
                    "mv" => only(&["-f", "-k", "-v", "-n"]),
                    _ => only(&["-r", "-f", "-rf", "-fr", "-q", "-n", "--cached", "--dry-run", "--force"]),
                };
                known && (sub == "restore" || !words.iter().any(|w| self.is_everything(w)))
            }
            // Only files: another branch in the slot breaks the job
            "checkout" => words.first() == Some(&"--"),
            "stash" => {
                matches!(before.first(), None | Some(&("push" | "pop" | "apply" | "list" | "show" | "save")))
                    && only(&["-m", "--message", "-u", "--include-untracked", "-q", "--quiet", "-k", "--keep-index", "--index", "--staged", "-p", "--patch", "--stat"])
            }
            "reset" => before.iter().all(|w| matches!(*w, "-q" | "--quiet" | "HEAD" | "--mixed")),
            "branch" => before.iter().all(|w| matches!(*w, "-a" | "-r" | "-v" | "-vv" | "--all" | "--remotes" | "--list" | "--show-current" | "--verbose" | "--no-color")),
            "tag" => before.is_empty() || (matches!(before[0], "-l" | "--list") && before[1..].iter().all(|w| !w.starts_with('-'))),
            "remote" => matches!(words.as_slice(), [] | ["-v"] | ["get-url", _]),
            "fetch" => {
                let names: Vec<&&str> = before.iter().filter(|w| !w.starts_with('-')).collect();
                only(&["-q", "--quiet", "-p", "--prune", "--no-tags", "-v"])
                    && !names.iter().any(|w| w.contains(':') || w.starts_with('+'))
                    && names.first().is_none_or(|r| !self.slot.repos.is_empty() && self.slot.repos.iter().all(|repo| repo.has_remote(r)))
            }
            "merge" | "cherry-pick" | "revert" => only(&["--no-edit", "--no-ff", "--ff-only", "--abort", "--continue", "-n", "--no-commit", "-x", "-q"]),
            "push" => return self.push(&words, &dirs),
            _ => false,
        };
        if !ok {
            return Err("git command");
        }
        // Values that are text, not paths
        let mut skip = false;
        for w in rest {
            let t = w.text.as_str();
            let text = std::mem::take(&mut skip) || ["--message=", "--format=", "--pretty=", "--grep=", "--author=", "--date="].iter().any(|p| t.starts_with(p));
            skip = match sub {
                "commit" => matches!(t, "--message" | "-m" | "-am" | "-qm" | "-sm"),
                "stash" => matches!(t, "-m" | "--message"),
                "grep" => t == "-e",
                "log" | "diff" | "show" => matches!(t, "--grep" | "--author" | "-S" | "-G"),
                _ => false,
            };
            if !text {
                self.path(w)?;
            }
        }
        Ok(())
    }

    /// A plain push of the job's own branch to a configured remote. What the push does also depends on the
    /// configuration; if that is not clear in every repo of the slot, the user is asked.
    fn push(&self, args: &[&str], dirs: &[PathBuf]) -> Check {
        const NOT_PLAIN: &str = "not a plain push of the job's branch";
        let branch = self.slot.push_branch.as_deref().ok_or("push in a round opened by outside feedback")?;
        if args.iter().any(|a| a.starts_with('-') && !matches!(*a, "-u" | "--set-upstream" | "-q" | "--quiet" | "-v" | "--verbose" | "--progress" | "--porcelain")) {
            return Err(NOT_PLAIN);
        }
        let names: Vec<&str> = args.iter().copied().filter(|a| !a.starts_with('-')).collect();
        if names.len() > 2 || self.slot.repos.is_empty() {
            return Err(NOT_PLAIN);
        }
        // The folder must belong to a repo whose state was read, not to one nested in it
        for d in dirs {
            let top = d.ancestors().take_while(|p| self.inside(p)).find(|p| p.join(".git").exists());
            if top.is_some_and(|t| !self.slot.repos.iter().any(|r| r.dir == t)) {
                return Err(NOT_PLAIN);
            }
        }
        let full = format!("refs/heads/{branch}");
        let is_branch = |r: &str| r == branch || r == full;
        if let Some(spec) = names.get(1) {
            let (src, dst) = spec.split_once(':').map_or((*spec, None), |(s, d)| (s, Some(d)));
            if !(src == "HEAD" || is_branch(src)) || dst.is_some_and(|d| !is_branch(d)) {
                return Err(NOT_PLAIN);
            }
        }
        for r in &self.slot.repos {
            let get = |key: &str| r.config.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str());
            let truthy = |key: &str| get(key).is_some_and(|v| !matches!(v.to_ascii_lowercase().as_str(), "false" | "no" | "off" | "0"));
            let remote = names.first().copied().or_else(|| get(&format!("branch.{branch}.pushremote"))).or_else(|| get("remote.pushdefault")).or_else(|| get(&format!("branch.{branch}.remote"))).unwrap_or("origin");
            let plain = r.branch.as_deref() == Some(branch)
                && !r.protected.iter().any(|p| p.eq_ignore_ascii_case(branch))
                && r.has_remote(remote)
                && get(&format!("remote.{remote}.push")).is_none()
                && get(&format!("remote.{remote}.receivepack")).is_none()
                && !truthy(&format!("remote.{remote}.mirror"))
                && !truthy("push.followtags")
                && matches!(get("push.recursesubmodules"), None | Some("no" | "check"))
                && match get("push.default") {
                    None | Some("simple" | "current") => true,
                    Some("upstream" | "tracking") => get(&format!("branch.{branch}.merge")) == Some(full.as_str()),
                    _ => false,
                };
            if !plain {
                return Err(NOT_PLAIN);
            }
        }
        Ok(())
    }
}

impl Repo {
    fn has_remote(&self, name: &str) -> bool {
        let key = format!("remote.{name}.url");
        self.config.iter().any(|(k, _)| *k == key)
    }
}

// ---------- helpers ----------

fn is_assignment(t: &str) -> bool {
    t.split_once('=').is_some_and(|(n, _)| {
        let n = n.strip_suffix('+').unwrap_or(n);
        n.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn is_known(n: &str) -> bool {
    const OTHERS: &[&str] = &["cd", "git", "set", "export", "env", "command", "nohup", "time", "timeout", "nice", "source", ".", "xargs", "find", "docker", "docker-compose", "podman", "podman-compose"];
    [OTHERS, TEXT, PATTERN_FIRST, FILE_TOOLS, SHELLS, INTERPRETERS, PACKAGE_TOOLS, PACKAGE_RUNNERS, NODE_TOOLS, PYTHON_TOOLS, BUILD_TOOLS, TASK_RUNNERS].iter().any(|l| l.contains(&n)) || SUBCOMMANDS.iter().any(|(s, _)| *s == n)
}

/// Program name without folder, the version of an interpreter (`python3.12`) and the `g` of the GNU versions
fn name_of(word: &str) -> String {
    let base = word.rsplit('/').next().unwrap_or(word);
    if is_known(base) {
        return base.to_string();
    }
    let plain = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if matches!(plain, "python" | "pip" | "node" | "ruby" | "perl" | "php") {
        return plain.to_string();
    }
    match base.strip_prefix('g') {
        Some(rest @ ("env" | "xargs" | "timeout" | "find" | "awk" | "sed" | "nice" | "time" | "cp" | "mv" | "rm" | "ls" | "cat" | "head" | "tail" | "wc" | "sort" | "grep")) => rest.to_string(),
        _ => base.to_string(),
    }
}

/// The `sf` program as an argument, or SF's own data
fn touches_sf(w: &str) -> bool {
    let l = w.to_ascii_lowercase();
    matches!(l.rsplit('/').next(), Some("sf" | "sf-server")) || l.contains("softwarefactory")
}

/// Shells compute numbers in some of these and run what is in `a[$(…)]`
fn text_tool(name: &str, args: &[Word]) -> Check {
    let fine = match name {
        "echo" | "basename" | "dirname" | "tr" | "true" | "false" | ":" => true,
        "date" => args.iter().all(|w| w.text.starts_with('+') || w.text == "-u"),
        "exit" | "return" | "sleep" => args.iter().all(|w| w.text.chars().all(|c| c.is_ascii_digit() || ".smh".contains(c))),
        "printf" => !args.first().is_some_and(|w| w.text.starts_with('-')) && !args.iter().any(|w| w.text.contains(['$', '`'])),
        _ => !args.iter().any(|w| w.text.contains(['$', '`', '['])),
    };
    if fine { Ok(()) } else { Err("unknown argument") }
}

fn package_option(w: &Word) -> Check {
    if PACKAGE_OPTIONS.contains(&w.text.split('=').next().unwrap_or_default()) { Ok(()) } else { Err("package manager option") }
}

fn deploy_word(w: &str) -> bool {
    w.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|t| DEPLOY_WORDS.contains(&t) || DEPLOY_PREFIXES.iter().any(|p| t.starts_with(p)))
}

/// Is one of the first words (task, goal, subcommand) about publishing. Paths are files, not tasks.
fn deploy_args(args: &[Word]) -> bool {
    args.iter().filter(|w| !w.text.starts_with('-') && !w.text.contains('/')).take(3).any(|w| deploy_word(&w.text))
}

fn short_has(w: &str, c: char) -> bool {
    w.starts_with('-') && !w.starts_with("--") && w[1..].contains(c)
}

/// Is the word this option: a letter also among others (`-uo`), a name with one or two dashes and shortened
fn has_option(w: &str, option: &str) -> bool {
    if option.len() == 1 {
        return short_has(w, option.chars().next().unwrap_or_default());
    }
    let name = w.trim_start_matches('-').split('=').next().unwrap_or_default();
    w.starts_with('-') && !name.is_empty() && option.starts_with(name) && (w.starts_with("--") || name.len() > 2)
}

/// Options of `xargs` that change nothing, then a program that only reads
fn xargs(args: &[Word]) -> Check {
    let mut i = 0;
    while let Some(w) = args.get(i).filter(|w| w.text.starts_with('-')) {
        match w.text.as_str() {
            "-0" | "-r" | "-t" => {}
            "-n" | "-P" | "-L" | "-I" => i += 1,
            t if ["-n", "-P", "-L"].iter().any(|o| t.strip_prefix(o).is_some_and(|v| v.chars().all(|c| c.is_ascii_digit()))) => {}
            _ => return Err("unknown xargs option"),
        }
        i += 1;
    }
    match args.get(i) {
        None => Ok(()),
        Some(w) if !w.text.contains('/') && XARGS_OK.contains(&w.text.as_str()) => Ok(()),
        _ => Err("xargs runs a program on unknown input"),
    }
}

/// Line selections (`10,20p`, `/re/d`) and one plain substitution: no `w`, `r` or `e`
fn sed_script_ok(s: &str) -> bool {
    let s = s.trim();
    if let Some(body) = s.strip_prefix('s')
        && let Some(d) = body.chars().next().filter(|c| !c.is_alphanumeric() && *c != '\\' && *c != '\n')
    {
        let mut parts = vec![String::new()];
        let mut esc = false;
        for c in body[d.len_utf8()..].chars() {
            if !esc && c == d {
                parts.push(String::new());
            } else {
                parts.last_mut().unwrap().push(c);
            }
            esc = !esc && c == '\\';
        }
        return parts.len() == 3 && !s.contains('\n') && parts[2].chars().all(|c| c.is_ascii_digit() || "gpIi".contains(c));
    }
    let address = s.trim_end_matches(['p', 'd', 'q', '=']);
    let plain = |a: &str| a.chars().all(|c| c.is_ascii_digit() || "$,+~! ".contains(c));
    let pattern = |a: &str| a.len() > 2 && a.starts_with('/') && a.ends_with('/') && !a[1..a.len() - 1].contains(['/', ';', '\n', '{']);
    s.len() == address.len() + 1 && (plain(address) || pattern(address))
}

/// Joined without looking at links
fn lexical(base: &Path, arg: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(arg).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Where the path really leads, links followed in order as the system does; parts that do not exist stay
/// as they are. `None` if a link cannot be followed or a folder cannot be read.
fn physical(base: &Path, arg: &str) -> Option<PathBuf> {
    let mut cur = if arg.starts_with('/') { PathBuf::from("/") } else { base.to_path_buf() };
    for c in Path::new(arg).components() {
        match c {
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(n) => {
                cur.push(n);
                match std::fs::symlink_metadata(&cur) {
                    Ok(m) if m.file_type().is_symlink() => cur = std::fs::canonicalize(&cur).ok()?,
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename) => {}
                    Err(_) => return None,
                }
            }
            _ => {}
        }
    }
    Some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(dir: &Path) -> Slot {
        let dir = std::fs::canonicalize(dir).unwrap();
        for d in ["web/src", "server/src", "scripts", "tools", "node_modules/.bin", "vendor/lib/.git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join(".git"), "gitdir: x").unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("out")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/sudo", dir.join("scripts/helper")).unwrap();
        let repo = Repo { dir: dir.clone(), branch: Some("sf/sf-1".into()), protected: vec!["main".into()], config: vec![("remote.origin.url".into(), "git@example.com:a/b.git".into())] };
        Slot { dir, push_branch: Some("sf/sf-1".into()), commands: vec!["npm run release-notes".into(), "tools/check-all".into(), "make".into(), "sudo".into()], repos: vec![repo] }
    }

    fn all(s: &Slot, allowed: bool, cmds: &[&str]) {
        for c in cmds {
            let r = check(c, s);
            assert_eq!(r.is_ok(), allowed, "{c:?}: {r:?}");
        }
    }

    #[test]
    fn everyday_commands_pass() {
        let d = tempfile::tempdir().unwrap();
        all(&slot(d.path()), true, &[
            "npm test", "cd web && npm test", "cd web && npm ci && npm run build", "npm --prefix web run test:unit -- --run src/a.test.ts", "npm install lodash", "npm i -D vitest", "npx vitest run", "npx tsc --noEmit -p web",
            "pnpm -C web add zod", "yarn build", "bun test", "cargo test --bin sf-app -- a::b", "cargo build --release", "cd server && cargo clippy --all-targets 2>&1 | tail -20", "go test ./...",
            "pytest -q tests/test_release.py", "python3 -m pytest -q", "python scripts/gen.py --out web/src/gen.ts", "source .venv/bin/activate && pytest", "uv run pytest -q", "node scripts/build.js", "node --test",
            "make -C server test", "./gradlew test --info", "bash scripts/check.sh", "bash -c 'cd web && npm test'", "sh -ec \"npm run lint\"", "env CI=1 npm test", "CI=1 NODE_ENV=test npm test", "timeout 60 npm test",
            "time cargo test", "(cd web && npm test)", "ls -la && cat package.json", "grep -rn '/api/users' src | head -5", "rg 'a|b' web", "find . -name '*.ts' -not -path './node_modules/*' | wc -l",
            "find web -name '*.snap' -delete", "find . -name '*.rs' -exec grep -l foo {} +", "ls web | xargs -n1 echo", "sed -n '10,40p' web/src/a.ts", "sed -i '' 's/foo/bar/g' web/src/a.ts", "awk '{print $1}' a.txt",
            "mkdir -p web/src/x && touch web/src/x/a.ts", "rm -rf web/dist node_modules", "cp web/a.ts web/b.ts", "mv web/a.ts web/src/", "echo \"exit $?\"", "echo $(git rev-parse HEAD)", "npm test > out.txt 2>&1", "npm test >/dev/null 2>&1 || true",
            "echo hi >> web/notes.txt", "git add -A && git commit -m 'Add /login: ~ and ../x'", "git commit -am \"SF-1: fix\"", "git stash && npm test && git stash pop", "git fetch origin", "git -C web log --oneline -5", "git diff HEAD~1 -- web/src",
            "git checkout -- web/src/a.ts", "git merge origin/main --no-edit", "docker compose up -d", "docker compose -f web/compose.yml logs", "set -euo pipefail; npm test", "npm test # run it", "npm test \\\n  -- --run",
            "jq '.scripts' package.json", "diff a.txt b.txt", "export CI=1 && npm test", "php -l web/a.php", "php artisan migrate", "vendor/bin/phpunit --filter Login", "composer install", "test -f a.txt && echo yes",
        ]);
    }

    #[test]
    fn risky_commands_are_asked() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        all(&s, false, &[
            // other users, also inside wrappers, quotes, substitutions and after everyday commands
            "sudo npm i", "npm test && sudo rm x", "env FOO=1 sudo ls", "bash -c 'sudo ls'", "bash -lc \"npm test; su root\"", "echo $(sudo cat x)", "echo \"$(doas ls)\"", "s\"u\"do ls", "\\sudo ls", "/usr/bin/sudo ls", "(sudo ls)",
            "npm test | sudo tee a", "timeout 5 sudo ls", "command sudo ls", "nohup sudo ls &", "npm test\nsudo ls", "find . -exec sudo ls {} \\;", "scripts/helper ls", "sh -c \"sh -c 'sudo ls'\"", "FOO=$(sudo ls) npm test", "echo a # x\nsudo ls", "A=1\nsudo ls", "A=1; sudo ls",
            // outside the slot
            "rm -rf ../other", "rm -rf /tmp/x", "rm -rf ~/x", "rm -rf \"$HOME\"", "rm -rf $DIR", "echo x > /etc/hosts", "echo x > ../a", "echo x >$F", "cd .. && ls", "cd / && ls", "cd && ls", "cd - ", "cat out/passwd", "rm out/x", "cp a ../b",
            "cp -t/tmp a", "tee /tmp/x", "ls | tee ../x", "web/../../x/run.sh", "cd web && rm -rf ../../x", "rm -rf web/../..", "rm -rf {web,/etc}/x", "rm -rf .?/x", "ln -s / x", "make -C../other test", "npm --prefix=/srv test", "touch file:///etc/x",
            // everything in the slot, and files that steer it
            "rm -rf .", "rm -rf *", "rm -rf ./*", "find . -delete", "rm .git", "echo x > .git/hooks/pre-commit", "echo x > package.json", "echo x > .claude/settings.json", "rm Cargo.lock", "sed -i s/a/b/ Makefile", "find . -name '*.json' -exec rm {} +",
            // other machines, publishing, deploying
            "curl http://localhost:7171/api/projects", "wget example.com", "ssh host ls", "scp a h:b", "rsync -a . h:", "npm publish", "npm publ", "npm --prefix web publish", "npm run deploy", "npm run deploy:prod", "npm run web-release", "npm run deployProd",
            "yarn publish", "yarn vercel", "npx vercel --prod", "npx wrangler@latest pages", "npx -y @acme/deploy-it", "npx -c 'sudo ls'", "npm exec -- vercel", "pnpm dlx netlify", "cargo publish", "cargo install x", "gh release create v1", "gh pr merge", "kubectl apply -f a",
            "terraform apply", "make release", "make deploy", "./deploy.sh", "bash scripts/deploy.sh", "mvn deploy", "./gradlew publishToMavenLocal", "twine upload dist/a", "python -m twine check a", "docker push a", "docker run -v /:/h alpine", "docker compose down -v",
            "bundle exec cap production", "dotnet nuget push a", "poetry publish", "npm install -g x", "npm config set a b", "npm login", "npm i --registry=http://x y", "pip install x",
            // the system and data
            "kill 123", "pkill node", "launchctl list", "brew install x", "crontab -l", "psql -c 'drop table a'", "sqlite3 a.db", "chown me a", "dd if=a of=b",
            // Software Factory
            "sf jobs", "npm test; sf done", "npx sf", "cat ~/.softwarefactory/cli-token", "timeout 9 sf status", "claude -p hi",
            // not readable with certainty
            "", "$CMD test", "eval \"$X\"", "`ls`", "cat <<EOF\nEOF", "bash <<< 'ls'", "diff <(ls) <(ls)", "echo a | sh", "echo a | bash -s", "bash", "python", "python -c 'x'", "python3 - ", "node -e 'x'", "node --test -e 'x'", "perl -pe 's/a/b/' x", "ruby -e x", "php -r 'x'",
            "for f in *; do rm $f; done", "if true; then ls; fi", "f() { ls; }; f", "{ ls; }", "[[ -f a ]]", "npm test && (", "echo 'a", "echo $((1+1))", "echo ${X:-$(ls)}", "ls | xargs rm", "ls | xargs -I{} sh -c '{}'", "sed 's/a/b/e' x", "sed 'w /tmp/x' a",
            "sed -e 's/a/b/' -e 'w x' a", "awk 'BEGIN{system(\"ls\")}'", "PATH=. npm test", "GIT_DIR=x git status", "export LD_PRELOAD=x", "env -S 'sudo ls'", "rg --pre ./x a", "alias ls=rm", "=sudo ls", "echo x >! /etc/a", "tar xf a.tar", "npm test \u{202e}",
            "trap 'sudo ls' EXIT", "true && npm_config_registry=http://x npm i", "find -L . -name a", "git --exec-path=. status",
        ]);
    }

    /// What is not named is asked, however harmless it looks
    #[test]
    fn unknown_programs_and_subcommands_are_asked() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        all(&s, true, &["tools/check-all --fast", "npm run release-notes -- --short", "make test", "make -j4 build test", "make -C server -j 8 unit", "./scripts/check.sh", "node scripts/check.mjs", "npx vitest@2 run", "command -v node", "pnpm vitest run", "uv run pytest", "cargo +nightly fmt"]);
        all(&s, false, &[
            "frobnicate", "./frobnicate", "scripts/frobnicate", "npm test && frobnicate", "timeout 5 frobnicate", "env frobnicate", "bash -c frobnicate", "uv run frobnicate", "bundle exec frobnicate", "pnpm frobnicate", "yarn frobnicate", "bun run frobnicate", "bun frobnicate", "npx frobnicate",
            "npx @someone/vitest", "npx vitest@npm:other", "npx rm web", "pnpm dlx create-app", "npm create x", "npm init x", "npm pkg set a=b", "npm frob", "npm install https://example.com/x.tgz", "npm i git+ssh://h/x", "cargo frob", "cargo rustc -- -C linker=x", "cargo test --config a=b", "cargo --config a=b test", "go test -exec ls ./...",
            "go test --exec=ls", "go env -w A=b", "uv tool run x", "mvn exec:exec", "gem install x", "python -m http.server", "python -m frobnicate", "php artisan tinker --execute=x", "php artisan db:wipe", "python manage.py flush", "cmake -E rm x", "deno run x.ts", "gcc -wrapper ls a.c", "nx exec ls", "git frob",
            "git log --frob", "git commit --frob", "find . -frob", "find . -fprint x", "sort --o=x a", "sort -uo x a", "uniq a b", "node --frob x.js", "node --import data:text/javascript,x a.js", "node --test --import=data:x", "sudo", "sudo ls", "npm run release", "docker compose run web npm test",
            // `make` is on the project's list, its options are not
            "make --eval=x", "make --eval x", "make -E x", "make 'a$(shell ls)'", "make 'a`ls`'", "make SHELL=./x", "make MAKEFLAGS=-n", "make CC=x", "make -f other.mk", "make -I x", "make -C .. test", "make -C /tmp test", "make -C out test", "make ../x", "gmake --eval=x", "make -e", "just --shell x", "rake -e x",
        ]);
    }

    #[test]
    fn addresses_are_paths_too() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        all(&s, true, &["npx playwright test --grep http://localhost:3000/a", "node scripts/check.mjs https://example.com/a", "grep -rn https://example.com web"]);
        all(&s, false, &[
            "cat x://../../../etc/passwd", "rm -rf x://../../..", "cat http://../../../x", "node scripts/check.mjs --opt=file:///etc/passwd", "node scripts/check.mjs --opt=FILE:///etc/passwd", "cat --a=http://x/../../../../y", "cat https:/../../x", "cp web/a http://a/,/etc/x", "node x://y.js", "cd x://..", "cd http://x",
        ]);
    }

    #[test]
    fn cd_fails_closed() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        std::os::unix::fs::symlink(s.dir.join("loop"), s.dir.join("loop")).unwrap();
        all(&s, true, &["cd web && npm test", "cd web/src && ls", "cd ./web && cd src && ls"]);
        all(&s, false, &["cd gone && ls", "cd out && ls", "cd loop && ls", "cd web && cd out", "cd web/../out && ls", "cd x://../.. && ls", "cd w* && ls", "cd package.json", "git -C out status", "git -C loop status", "cat loop/x"]);
    }

    #[test]
    fn only_harmless_variables_are_set() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        for name in VARIABLES {
            all(&s, true, &[&format!("{name}=1 npm test"), &format!("env {name}=1 npm test"), &format!("export {name}=1")]);
        }
        for name in ["NODE_OPTIONS", "RUSTC_WRAPPER", "RUSTFLAGS", "MAKEFLAGS", "PYTHONPATH", "JAVA_TOOL_OPTIONS", "BROWSER", "FOO", "path", "ci", "GIT_SSH_COMMAND", "CC"] {
            all(&s, false, &[&format!("{name}=1 npm test"), &format!("env {name}=1 npm test"), &format!("export {name}=1"), &format!("{name}=1"), &format!("env CI=1 {name}=1 npm test"), &format!("bash -c '{name}=1 npm test'")]);
        }
        all(&s, false, &["env -i npm test", "env -u PATH npm test", "export CI", "PORT='a[$(sudo ls)]' npm test", "LANG=/etc/x npm test", "CI+=1 FOO=2 npm test"]);
    }

    /// Checks that were skipped when a word could not be resolved or did not look like a path
    #[test]
    fn nothing_is_skipped() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        std::os::unix::fs::symlink("/etc", s.dir.join("with space")).unwrap();
        std::os::unix::fs::symlink("/etc", s.dir.join("server/a=b")).unwrap();
        std::fs::write(s.dir.join("web/package.json"), "{}").unwrap();
        std::fs::write(s.dir.join("web/a.ts"), "").unwrap();
        all(&s, true, &["cat web/*.ts", "rm web/*.ts", "ls web/*", "ls 'web/**/*.ts'", "grep -e a web/a.ts", "cut -d/ -f1 web/a.ts", "[ -f web/a.ts ] && echo yes"]);
        all(&s, false, &[
            // a link behind a space, an equals sign or a pattern
            "cat 'with space/passwd'", "rm 'with space/x'", "cat server/a=b/passwd", "cat */passwd", "cat o*/passwd", "rm -rf ou?/x", "cat **/passwd",
            // control files a pattern stands for
            "rm web/*.json", "rm web/*", "cp web/* server/", "mv web/* server", "touch web/*.json", "sed -i s/a/b/ web/*.json", "sed -n -i p web/package.json", "find . -name '*.json' -delete", "find . -name '*' -delete", "find . -not -name '*.log' -delete", "find . -exec rm {} +",
            // the value of a short option
            "cp -rt/tmp web/a.ts", "cp -at../x web/a.ts", "tail -n1 /etc/passwd", "sort -T/tmp a",
            // a file where the pattern was expected
            "grep -e a /etc/passwd", "grep -ea /etc/passwd", "grep --regexp=a /etc/passwd", "grep -f /etc/passwd", "rg --files /etc", "cut -f1 /etc/passwd", "sed -n p /etc/passwd", "sed '' /etc/passwd",
            // numbers that hold a command
            "test 'a[$(sudo ls)]' -eq 1", "[ 'a[`sudo`]' -eq 1 ]", "printf -v 'a[$(sudo ls)]' x", "exit 'a[$(sudo ls)]'", "echo a | xargs rg x",
        ]);
    }

    #[test]
    fn git_commands() {
        let d = tempfile::tempdir().unwrap();
        let s = slot(d.path());
        all(&s, false, &[
            "git config user.name x", "git remote add x y", "git remote set-url origin x", "git -c alias.x=!ls x", "git -c core.pager=ls log", "git reset --hard", "git reset --hard HEAD~1", "git reset HEAD~2", "git clean -fdx", "git checkout main", "git switch main",
            "git branch -D x", "git stash drop", "git rebase main", "git rebase -x ls main", "git pull", "git update-ref a b", "git submodule add x", "git worktree add ../x", "git add -f .claude/PROJECT.md", "git add -Af .", "git add --fo x", "git log --output=/tmp/x",
            "git log --outp=x", "git diff --ext", "git grep -Oless x", "git fetch --upload-pack=ls origin", "git fetch ../other", "git fetch origin a:main", "git -C .. status", "git --git-dir=../x status", "git $X", "git rm -rf .", "git rm package.json",
            "git filter-branch", "git gc --prune=now", "git tag v1", "git apply a.patch", "git commit -F /etc/passwd",
        ]);
    }

    #[test]
    fn only_a_plain_push_of_the_own_branch_passes() {
        let d = tempfile::tempdir().unwrap();
        let mut s = slot(d.path());
        let plain = ["git push", "git push origin", "git push -u origin HEAD", "git push origin sf/sf-1", "git push -u origin sf/sf-1:sf/sf-1", "git push origin HEAD:refs/heads/sf/sf-1", "npm test && git push", "git -C web push"];
        all(&s, true, &plain);
        all(&s, false, &[
            "git push -f", "git push --force", "git push --force-with-lease", "git push --forc", "git push origin +sf/sf-1", "git push origin +HEAD:sf/sf-1", "git push origin :sf/sf-1", "git push -d origin sf/sf-1", "git push --delete origin sf/sf-1", "git push --mirror",
            "git push --all", "git push --tags", "git push origin main", "git push origin HEAD:main", "git push origin sf/sf-1:main", "git push origin other", "git push origin sf/sf-1 v1", "git push https://example.com/x.git sf/sf-1", "git push git@example.com:a/b.git",
            "git push ../other sf/sf-1", "git push upstream", "git -c push.default=matching push", "git push --receive-pack=ls origin", "git push --exec=ls", "git push --no-verify", "git push -o x", "git push --prune origin", "git push origin 'refs/heads/*'", "git push origin $B",
            "cd vendor/lib && git push", "git -C vendor/lib push", "git push origin HEAD~1:sf/sf-1", "git push origin @",
        ]);
        // what the push would do is decided by the configuration
        let config = |s: &mut Slot, k: &str, v: &str| s.repos[0].config.push((k.into(), v.into()));
        for (k, v, ok) in [
            ("push.default", "simple", true), ("push.default", "current", true), ("push.default", "matching", false), ("push.default", "nothing", false), ("push.default", "upstream", false), ("remote.origin.push", "HEAD:main", false),
            ("remote.origin.mirror", "true", false), ("remote.origin.receivepack", "ls", false), ("push.followtags", "true", false), ("push.followTags", "false", true), ("push.recursesubmodules", "on-demand", false), ("remote.pushdefault", "gone", false),
        ] {
            let mut s = slot(tempfile::tempdir().unwrap().path());
            config(&mut s, k, v);
            assert_eq!(check("git push", &s).is_ok(), ok, "{k}={v}");
        }
        config(&mut s, "push.default", "upstream");
        config(&mut s, "branch.sf/sf-1.merge", "refs/heads/main");
        all(&s, false, &["git push", "git push origin sf/sf-1"]);
        config(&mut s, "branch.sf/sf-1.merge", "refs/heads/sf/sf-1");
        all(&s, true, &["git push"]);
        // another branch checked out, the job's branch is a protected one, no repo state, tainted round
        s.repos[0].branch = Some("main".into());
        all(&s, false, &plain);
        s.repos[0].branch = Some("sf/sf-1".into());
        s.repos[0].protected.push("sf/sf-1".into());
        all(&s, false, &plain);
        s.repos[0].protected.pop();
        let repos = std::mem::take(&mut s.repos);
        all(&s, false, &plain);
        s.repos = repos;
        s.push_branch = None;
        all(&s, false, &plain);
        all(&s, true, &["git status"]);
    }
}
