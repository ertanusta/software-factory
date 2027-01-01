//! Which shell commands autonomous mode may approve without the user.
//!
//! The text has to be so plain that bash and zsh cannot read it differently, and every program, subcommand,
//! option and argument has to be in `table.txt`. Everything else is asked. Still this protects against accidents
//! and is not a sandbox: the scripts, tests and build files of the project run unread and can do anything the user
//! account can, and a script that publishes something is only noticed by its name.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::permissions::{is_hidden_char, package_scripts, shell_quote};

/// What the check needs to know about the slot
pub struct Slot {
    /// Canonical slot folder
    pub dir: PathBuf,
    /// The job's own branch, if the agent may push it (never in a round opened by outside feedback)
    pub push_branch: Option<String>,
    /// The verified repos in the slot
    pub repos: Vec<Repo>,
    /// Software Factory was started with a Python environment activated: poetry would install into it
    pub active_env: bool,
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
    /// Project files (`PROJECT_FILES`) of the last commit, absolute: `git stash` takes only other ones away
    pub committed: Vec<PathBuf>,
}

type Check<T = ()> = Result<T, &'static str>;

/// The command to run if the user need not be asked; otherwise the reason (for tests and the log).
///
/// The shell of an agent keeps its folder between calls, and this check does not know it. So the command runs in
/// a subshell that starts in the slot folder, where its paths were judged, and leaves no other folder behind.
/// The agent is told where that differs from what it may expect.
pub fn check(cmd: &str, slot: &Slot) -> Check<String> {
    let mut checker = Checker { slot, bases: vec![slot.dir.clone()], state: State::Known, gone: vec![], stashed: false, uses_venv: false };
    let moves = checker.script(cmd)?;
    // These would make `uv pip` change another environment than the one that was looked for
    let unset = if checker.uses_venv { "unset VIRTUAL_ENV CONDA_PREFIX UV_PYTHON UV_SYSTEM_PYTHON; " } else { "" };
    let dir = shell_quote(slot.dir.to_str().ok_or("unknown folder")?);
    let cmd = cmd.trim();
    Ok(if moves {
        // `CDPATH` would send a relative `cd` elsewhere
        format!("echo 'Software Factory: the next command starts in the slot folder again.' >&2; cd {dir} && (unset CDPATH; {unset}{cmd})")
    } else {
        format!("[ . -ef {dir} ] || echo 'Software Factory: this command runs in the slot folder. Put cd <folder> && in front for another one.' >&2; cd {dir} && ({unset}{cmd})")
    })
}

// ---------- reading the shell text ----------

#[derive(Debug, Clone, Default)]
struct Word {
    text: String,
    quoted: bool,
}

impl Word {
    /// The shell may put something else in its place: file names for `*` (in zsh also for `a~b`), a number for `$?`
    fn changes(&self) -> bool {
        self.text.contains('$') || (!self.quoted && self.text.contains(['*', '~']))
    }
}

#[derive(Debug, Default)]
struct Command {
    words: Vec<Word>,
    reads: Vec<Word>,
    writes: Vec<Word>,
    /// Operator in front of the command
    before: &'static str,
}

/// Splits the text into commands. Only plain words, quoted text without special characters, `&&`, `||`, `;`, `|`,
/// newline and simple redirects are known.
fn read(text: &str) -> Check<Vec<Command>> {
    const SYNTAX: Check<Vec<Command>> = Err("unsupported shell syntax");
    let mut rest = text.trim();
    let mut out = vec![];
    let mut cur = Command::default();
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        if rest.is_empty() {
            break;
        }
        if let Some(r) = ["2>&1", "2>/dev/null", "&>/dev/null", ">/dev/null"].iter().find_map(|l| rest.strip_prefix(l)).filter(|r| ends_word(r)) {
            rest = r;
        } else if let Some((op, r)) = ["&&", "||", ";", "|", "\n"].into_iter().find_map(|op| Some((op, rest.strip_prefix(op)?))) {
            rest = r;
            if !cur.words.is_empty() {
                out.push(std::mem::replace(&mut cur, Command { before: op, ..Default::default() }));
            } else if op != "\n" || !cur.reads.is_empty() || !cur.writes.is_empty() {
                return SYNTAX;
            }
        } else if let Some(r) = rest.strip_prefix('<') {
            let (w, r) = word(r.trim_start_matches([' ', '\t']))?;
            cur.reads.push(w);
            rest = r;
        } else if let Some(r) = rest.strip_prefix(">>").or_else(|| rest.strip_prefix('>')) {
            let (w, r) = word(r.trim_start_matches([' ', '\t']))?;
            if w.text != "/dev/null" {
                cur.writes.push(w);
            }
            rest = r;
        } else {
            let (w, r) = word(rest)?;
            cur.words.push(w);
            rest = r;
        }
    }
    if !cur.words.is_empty() {
        out.push(cur);
    } else if !cur.reads.is_empty() || !cur.writes.is_empty() || !matches!(cur.before, ";" | "\n") {
        return SYNTAX;
    }
    Ok(out)
}

fn ends_word(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with([' ', '\t', '\n', ';', '|', '&'])
}

/// One word: entirely plain or entirely quoted, or a quoted value attached to an option (`--name="x"`, `-m"x"`)
fn word(text: &str) -> Check<(Word, &str)> {
    const WORD: &str = "characters the shell may change";
    // The command `[` and its closing bracket
    if let Some(rest) = text.strip_prefix(['[', ']']).filter(|r| ends_word(r)) {
        return Ok((Word { text: text[..1].to_string(), quoted: false }, rest));
    }
    let mut before = ' ';
    let end = text.find(|c: char| {
        // `HEAD~1`
        let plain = c.is_ascii_alphanumeric() || "_./:@%+,-=*".contains(c) || (c == '~' && before.is_ascii_alphanumeric());
        before = c;
        !plain
    });
    let end = end.unwrap_or(text.len());
    let (head, tail) = text.split_at(end);
    // zsh expands `=name`, with some options also after another `=` or `:`
    if head.starts_with('=') || head.contains("==") || head.contains(":=") {
        return Err(WORD);
    }
    let (word, rest) = match tail.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        Some(quote) => {
            let option = head.strip_prefix('-').is_some_and(|o| {
                let name = o.strip_prefix('-').unwrap_or(o).strip_suffix('=');
                (o.len() == 1 && o.chars().all(|c| c.is_ascii_alphabetic())) || name.is_some_and(|n| n.starts_with(|c: char| c.is_ascii_alphabetic()) && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
            });
            let (body, rest) = tail[1..].split_once(quote).ok_or("unbalanced quotes")?;
            // Both shells replace `$?` in double quotes; zsh reads on behind it in `$?[1]` and `$?:h`
            let status = quote == '"' && body.split("$?").skip(1).all(|r| r.is_empty() || r.starts_with(' '));
            let text = if status { body.replace("$?", "") } else { body.to_string() };
            let special = if quote == '\'' { "$`!" } else { "$`\\!" };
            if !(head.is_empty() || option) || text.chars().any(|c| special.contains(c) || c.is_control() || is_hidden_char(c)) {
                return Err(WORD);
            }
            (Word { text: format!("{head}{body}"), quoted: true }, rest)
        }
        // `echo $?`, `echo exit=$?`
        None if tail.strip_prefix("$?").is_some_and(ends_word) => (Word { text: format!("{head}$?"), quoted: false }, &tail[2..]),
        None if head.is_empty() => return Err(WORD),
        None => (Word { text: head.to_string(), quoted: false }, tail),
    };
    if ends_word(rest) { Ok((word, rest)) } else { Err(WORD) }
}

// ---------- the table ----------

const TABLE: &str = include_str!("table.txt");

/// A line of the table, split into its columns
struct Row {
    options: String,
    args: &'static str,
    /// Options and arguments after `--`
    after: Option<(String, &'static str)>,
}

fn rows() -> impl Iterator<Item = (&'static str, Vec<&'static str>)> {
    TABLE.lines().filter(|l| !l.is_empty() && !l.starts_with(['#', '@'])).map(|l| {
        let mut columns = l.split('|').map(str::trim);
        (columns.next().unwrap_or_default(), columns.collect())
    })
}

fn options(column: &str) -> String {
    let group = |name: &str| TABLE.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(" = ")).unwrap_or_default();
    column.split(' ').map(|o| if o.starts_with('@') { group(o) } else { o }).collect::<Vec<_>>().join(" ")
}

/// The line whose program and subcommands are the longest beginning of `words`, and how many words that are
fn find_row(words: &[&str]) -> Option<(Row, usize)> {
    let matches = |key: &str| key.split(' ').count() <= words.len() && key.split(' ').zip(words).all(|(k, w)| k.split(',').any(|k| k == *w));
    let (key, columns) = rows().filter(|(key, _)| matches(key)).max_by_key(|(key, _)| key.split(' ').count())?;
    let column = |i: usize| columns.get(i).copied();
    let after = column(2).map(|o| (options(o), column(3).unwrap_or_default()));
    Some((Row { options: options(column(0).unwrap_or_default()), args: column(1).unwrap_or_default(), after }, key.split(' ').count()))
}

// ---------- rules ----------

/// Tools that run only if they are installed in the project (`npx` would load them from the network)
const NODE_TOOLS: &[&str] = &["vitest", "jest", "tsc", "vue-tsc", "eslint", "prettier", "biome", "oxlint", "stylelint", "svelte-check", "knip", "tsup", "vite", "webpack", "rollup", "next", "astro", "playwright", "cypress", "turbo"];
const PYTHON_TOOLS: &[&str] = &["pytest", "unittest", "ruff", "black", "isort", "mypy", "flake8", "pylint", "pyright", "venv", "pip"];
const PHP_TOOLS: &[&str] = &["phpunit", "pest", "phpstan", "pint", "php-cs-fixer"];
/// Programs that run no code of the project and make no links (`git` and `timeout` look at it themselves)
const QUIET: &[&str] = &[
    "echo", "test", "[", "ls", "cat", "head", "tail", "wc", "sort", "uniq", "cut", "tr", "grep", "rg", "jq", "find", "sed", "diff", "cmp", "tree", "du", "file", "realpath", "stat", "which", "pwd", "true", "false", "date", "sleep", "mkdir", "touch", "cp", "mv", "rm", "rmdir", "tee", "chmod", "git", "timeout",
];
/// Variables that may be set for a command. Values like `production` are asked: a script may choose its database by it
const VARIABLES: &[&str] = &["CI", "NODE_ENV", "RUST_BACKTRACE", "FORCE_COLOR"];
/// Files by which a tool finds its project
const COMPOSE_FILES: &[&str] = &["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];
pub const PROJECT_FILES: &[&str] = &["package.json", "Cargo.toml", "pyproject.toml", "compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];
/// Scripts that `yarn` and `pnpm` also run without `run`
const SHORT_SCRIPTS: &[&str] = &["build", "dev", "lint", "format", "typecheck", "type-check", "check", "coverage", "e2e", "unit"];
/// Framework consoles: they run only with the subcommands of the table
const CONSOLES: &[&str] = &["manage.py", "artisan", "console", "rails", "cake", "yii", "spark", "think", "ace"];
const GRADLE_TASKS: &[&str] = &[
    "test", "build", "check", "clean", "assemble", "classes", "testClasses", "jar", "bootJar", "compileJava", "compileKotlin", "compileTestJava", "compileTestKotlin", "lint", "ktlintCheck", "spotlessCheck", "spotlessApply", "integrationTest", "tasks", "dependencies",
    "assembleDebug", "testDebugUnitTest",
];
/// Programs that may be started in a container of the project
const IN_CONTAINER: &[&str] = &["npm", "pnpm", "yarn", "npx", "php", "composer", "python", "python3", "pytest", "uv", "poetry", "go", "cargo", "ruff", "mypy", "vendor/bin/phpunit", "vendor/bin/pest"];
const MAVEN_GOALS: &[&str] = &["clean", "validate", "compile", "test-compile", "test", "package", "verify"];

/// Parts of a script, task, target or program name that stand for publishing, deploying or dropping data. Names
/// are free text, so this cannot be complete: a script that publishes under another name is not noticed.
const RISKY_PARTS: &[&str] = &["deploy", "publish", "release", "upload", "production", "provision", "promote", "rollout", "flush", "wipe", "truncate", "destroy", "ship", "vercel", "netlify", "terraform", "infra", "nuke", "teardown"];
/// The same, but as a whole word (`product`, `preset` and `dropdown` are fine)
const RISKY_WORDS: &[&str] = &["push", "prod", "drop", "reset", "fresh", "rollback", "purge", "apply", "live", "down"];

fn risky(name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    let mut words = String::new();
    for (i, c) in chars.iter().enumerate() {
        // `gitPush` and `DBDrop` are two words each
        let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
        if c.is_ascii_uppercase() && i > 0 && (chars[i - 1].is_ascii_lowercase() || next_is_lower) {
            words.push(' ');
        }
        words.push(if c.is_ascii_alphabetic() { c.to_ascii_lowercase() } else { ' ' });
    }
    let whole = name.to_ascii_lowercase();
    RISKY_PARTS.iter().any(|p| whole.contains(p)) || words.split(' ').any(|w| RISKY_WORDS.contains(&w))
}

fn only(text: &str, more: &str) -> bool {
    text.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c))
}

/// Starts with a letter or digit, so it is neither an option nor a path to somewhere else
fn named(text: &str, more: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric()) && only(text, more)
}

/// `name` or `name<at>version`; a file name of an archive would be read as a local file
fn package(text: &str, at: &str) -> bool {
    let (name, version) = text.split_once(at).unwrap_or((text, "1"));
    let archive = [".tgz", ".tar", ".gz", ".zip", ".whl", ".bz2"].iter().any(|e| text.to_ascii_lowercase().contains(e));
    let tag = !version.is_empty() && version.chars().all(|c| c.is_ascii_lowercase());
    let number = version.trim_start_matches(['^', '~']).starts_with(|c: char| c.is_ascii_digit()) && version.chars().all(|c| c.is_ascii_alphanumeric() || ".-^~".contains(c));
    !archive && named(name, "_.-") && (tag || number)
}

/// What earlier commands of the same text may have changed about where paths lead
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Known,
    /// Code of the project or a package manager ran and may have made links: nothing is written any more
    Ran,
    /// Folders or links were moved: no path can be judged any more
    Moved,
}

struct Checker<'a> {
    slot: &'a Slot,
    /// Folder the command runs in, and folders its options name (`--prefix web`): paths have to be fine from all
    bases: Vec<PathBuf>,
    state: State,
    /// Removed or moved away by earlier commands
    gone: Vec<PathBuf>,
    /// `git stash` ran: files that are not committed may be gone
    stashed: bool,
    /// Installs into the `.venv` of the project (`uv pip`)
    uses_venv: bool,
}

impl Checker<'_> {
    /// Returns whether the command changes the folder
    fn script(&mut self, text: &str) -> Check<bool> {
        let commands = read(text)?;
        let moves = commands.first().is_some_and(|c| c.words[0].text == "cd");
        // State at the start of the pipeline
        let mut start = self.state;
        for (i, c) in commands.iter().enumerate() {
            // Only as the first command: then it cannot fail and leave the rest in another folder
            if i == 0 && moves {
                let plain = c.words.len() == 2 && c.reads.is_empty() && c.writes.is_empty() && commands.get(1).is_some_and(|n| n.before == "&&");
                if !plain || c.words[1].changes() || c.words[1].text.split('/').any(|p| p == "..") {
                    return Err("ends in another folder or in an unknown one");
                }
                self.bases = vec![self.folder(&c.words[1].text)?];
                continue;
            }
            // `CI=1 npm test`
            let set = |w: &Word| w.text.split_once('=').is_some_and(|(n, v)| VARIABLES.contains(&n) && !v.is_empty() && only(v, "") && !risky(v)) && !w.quoted;
            let words = &c.words[c.words.iter().take_while(|w| set(w)).count()..];
            if c.before != "|" {
                start = self.state;
            }
            c.reads.iter().try_for_each(|w| self.value("path", w))?;
            // `npm test | tee out.txt` opens its file while the other command starts, like `> out.txt`
            if c.before == "|" && self.state == State::Ran && words.first().is_some_and(|w| w.text == "tee") {
                self.state = start;
                self.program(words)?;
                self.state = State::Ran;
                continue;
            }
            c.writes.iter().try_for_each(|w| self.value("out", w))?;
            self.program(words)?;
        }
        if commands.is_empty() { Err("no command") } else { Ok(moves) }
    }

    /// `words[0]` is the program
    fn program(&mut self, words: &[Word]) -> Check {
        let Some((first, args)) = words.split_first() else { return Err("no program") };
        let word = first.text.as_str();
        if first.quoted || first.changes() {
            return Err("unknown program");
        }
        let name = if word.contains('/') { self.program_file(first)? } else { word };
        let python = name.strip_prefix("python").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'));
        // Names that stand for files of the project, not for programs of the system
        if !word.contains('/') && (NODE_TOOLS.contains(&name) || CONSOLES.contains(&name) || matches!(name, "script" | "venv" | "venv-pip" | "unittest")) {
            return Err("program is not on the list");
        }
        if matches!(args, [v] if v.text == "--version") && (python || matches!(name, "node" | "npm" | "pnpm" | "yarn" | "bun" | "php" | "uv" | "poetry" | "cargo" | "git")) {
            return Ok(());
        }
        match name {
            // Of what a shell may replace only `$?`
            "echo" => if args.iter().any(|w| w.text.contains('\\') || (!w.quoted && w.text.contains(['*', '~']))) { Err("pattern") } else { Ok(()) },
            "test" | "[" => match (args, name) {
                ([test, path], "test") | ([test, path, _], "[") if matches!(test.text.as_str(), "-f" | "-d" | "-e") && (name == "test" || args[2].text == "]") => self.value("path", path),
                _ => Err("test that is not on the list"),
            },
            "timeout" => {
                self.value("num", args.first().ok_or("no duration")?)?;
                self.program(&args[1..])
            }
            "script" => self.script_file(first, args),
            "sh" | "bash" | "zsh" => {
                let script = args.first().filter(|w| w.text.ends_with(".sh")).ok_or("shell without a script file")?;
                self.script_file(script, &args[1..])
            }
            _ if python => self.python(word, args),
            "node" if args.first().is_none_or(|w| w.text != "--test") => {
                let n = self.before("node", args)?;
                let script = args.get(n).filter(|w| [".js", ".mjs", ".cjs", ".ts"].iter().any(|e| w.text.ends_with(e))).ok_or("code that is not in a script file")?;
                self.script_file(script, &args[n + 1..])
            }
            "php" if args.first().is_none_or(|w| w.text != "-l") => {
                let script = args.first().filter(|w| !w.text.starts_with('-')).ok_or("code that is not in a script file")?;
                let base = script.text.rsplit('/').next().unwrap_or_default();
                if PHP_TOOLS.contains(&base) && script.text.contains('/') {
                    return self.program(args);
                }
                if base.ends_with(".php") || CONSOLES.contains(&base) { self.script_file(script, &args[1..]) } else { Err("unknown script") }
            }
            "npx" | "bunx" => self.node_tool(args),
            "npm" | "pnpm" | "yarn" | "bun" => self.package_manager(name, args),
            "git" => self.git(args),
            "docker" | "docker-compose" => self.compose(if name == "docker" { args } else { words }),
            "uv" | "poetry" if args.first().is_some_and(|w| w.text == "run") => {
                self.manifest(&["pyproject.toml"])?;
                match args.get(1) {
                    Some(w) if w.text.ends_with(".py") => self.script_file(w, &args[2..]),
                    _ => self.program(&args[1..]),
                }
            }
            "uv" if args.first().is_some_and(|w| w.text == "pip") => {
                if args.get(1).is_some_and(|w| w.text == "install") {
                    self.project_venv()?;
                    self.uses_venv = true;
                }
                self.table(&[name], args)
            }
            "poetry" if self.slot.active_env && !args.first().is_some_and(|w| matches!(w.text.as_str(), "check" | "show" | "lock")) => Err("installs into the environment Software Factory was started in"),
            "uv" | "poetry" => self.manifest(&["pyproject.toml"]).and_then(|()| self.table(&[name], args)),
            "cargo" => self.manifest(&["Cargo.toml"]).and_then(|()| self.table(&[name], args)),
            "pip" if word.contains('/') && args.first().is_some_and(|w| w.text == "install") => self.table(&["venv-pip"], args),
            "cp" | "mv" => self.copy(name, args),
            "rm" | "rmdir" => self.table(&[name], args).and_then(|()| self.removed(args)),
            _ => self.table(&[name], args),
        }?;
        if !QUIET.contains(&name) {
            self.state = self.state.max(State::Ran);
        }
        Ok(())
    }

    /// Notes what is removed. A folder with a git repository of its own is not: nothing could bring it back.
    fn removed(&mut self, args: &[Word]) -> Check {
        for w in args.iter().filter(|w| !w.text.starts_with('-')) {
            for p in self.path(&w.text)? {
                if holds_repo(&p, 4, &mut 100_000) {
                    return Err("removes a git repository");
                }
                self.gone.push(p);
            }
        }
        Ok(())
    }

    /// `uv pip` looks for a `.venv` upwards and would end at the one of the user's own project
    fn project_venv(&self) -> Check {
        let of_project = |p: &Path| physical(p, ".venv").is_some_and(|v| v.starts_with(&self.slot.dir) && v.join("pyvenv.cfg").is_file() && !self.gone.iter().any(|g| v.starts_with(g)));
        let nearest = self.bases[0].ancestors().take_while(|p| p.starts_with(&self.slot.dir)).find(|p| p.join(".venv").exists());
        if self.state < State::Moved && nearest.is_some_and(of_project) { Ok(()) } else { Err("no virtual environment in the slot") }
    }

    /// Name in the table of a program that is given by its path, or `script`
    fn program_file<'w>(&self, word: &'w Word) -> Check<&'w str> {
        const UNKNOWN: &str = "program is not on the list";
        let (folder, name) = word.text.rsplit_once('/').ok_or(UNKNOWN)?;
        if name.ends_with(".sh") || matches!(name, "manage.py" | "artisan") {
            return Ok("script");
        }
        if folder.split('/').any(|p| p == "..") {
            return Err(UNKNOWN);
        }
        let in_folder = |f: &str| folder == f || folder.ends_with(&format!("/{f}"));
        let python = in_folder(".venv/bin") || in_folder("venv/bin");
        let file = self.bases[0].join(&word.text);
        // A `.venv` may itself be a link to an environment of the user
        let outside = |p: Option<PathBuf>| !p.is_some_and(|p| p.starts_with(&self.slot.dir));
        if self.state == State::Moved || outside(Some(lexical(&self.bases[0], &word.text))) || (python && outside(physical(&self.bases[0], folder))) {
            return Err(UNKNOWN);
        }
        match name {
            "gradlew" | "mvnw" if std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) => {
                self.path(&word.text)?;
                Ok(if name == "mvnw" { "mvn" } else { "gradle" })
            }
            _ if (in_folder("node_modules/.bin") && NODE_TOOLS.contains(&name)) || (in_folder("vendor/bin") && PHP_TOOLS.contains(&name)) || (python && PYTHON_TOOLS.contains(&name)) => {
                if is_tool(&file, name) { Ok(name) } else { Err(UNKNOWN) }
            }
            _ if python && name.starts_with("python") && std::fs::canonicalize(&file).is_ok_and(|p| file_name(&p).starts_with("python")) => Ok("python"),
            _ => Err(UNKNOWN),
        }
    }

    /// A script of the project: it runs unread, like the project's own test command
    fn script_file(&mut self, script: &Word, args: &[Word]) -> Check {
        self.value("path", script)?;
        let file = physical(&self.bases[0], &script.text).filter(|p| p.is_file()).ok_or("script that does not exist yet")?;
        let real = std::fs::canonicalize(&file).map_err(|_| "unknown script")?;
        let typed = script.text.rsplit('/').next().unwrap_or_default();
        if file_name(&real) != typed {
            return Err("script behind a link with another name");
        }
        if risky(&real.strip_prefix(&self.slot.dir).map_err(|_| "path outside the slot")?.to_string_lossy()) || risky(&script.text) {
            return Err("publishes or deploys");
        }
        let console = CONSOLES.iter().find(|c| typed.eq_ignore_ascii_case(c));
        self.table(&[console.copied().unwrap_or("script")], args)
    }

    fn python(&mut self, word: &str, args: &[Word]) -> Check {
        let n = self.before("python", args)?;
        let first = args.get(n).ok_or("code that is not in a script file")?;
        if first.text != "-m" {
            return if first.text.ends_with(".py") { self.script_file(first, &args[n + 1..]) } else { Err("code that is not in a script file") };
        }
        let module = args.get(n + 1).filter(|m| PYTHON_TOOLS.contains(&m.text.as_str())).ok_or("unknown module")?;
        // Without a virtual environment it would install for the whole user account
        let installs = module.text == "pip" && word.contains('/') && args.get(n + 2).is_some_and(|w| w.text == "install");
        self.table(&[if installs { "venv-pip" } else { module.text.as_str() }], &args[n + 2..])
    }

    /// Length of the options before the subcommand
    fn before(&mut self, name: &str, args: &[Word]) -> Check<usize> {
        let words: Vec<&str> = name.split(' ').chain(["^"]).collect();
        let Some((row, _)) = find_row(&words).filter(|(_, n)| *n == words.len()) else { return Ok(0) };
        let mut i = 0;
        while args.get(i).is_some_and(|w| w.text.starts_with('-')) {
            // `python -m`
            if name == "python" && args[i].text == "-m" {
                break;
            }
            self.option(&row.options, args, &mut i)?;
        }
        Ok(i)
    }

    /// Checks options and arguments against the line of the table. `name` may be several words.
    fn table(&mut self, name: &[&str], args: &[Word]) -> Check {
        if let [only] = args
            && only.text == "--version"
            && name != ["script"]
        {
            return Ok(());
        }
        let mut words = name.to_vec();
        words.extend(args.iter().map(|w| w.text.as_str()));
        let (row, n) = find_row(&words).filter(|(_, n)| *n >= name.len()).ok_or("command is not on the list")?;
        let args = &args[n - name.len()..];
        let end = args.iter().position(|w| w.text == "--").unwrap_or(args.len());
        self.part(&row.options, row.args, &args[..end])?;
        match (args.get(end + 1..), &row.after) {
            (None, _) => Ok(()),
            (Some(rest), Some((options, kinds))) => self.part(options, kinds, rest),
            _ => Err("arguments after --"),
        }
    }

    fn part(&mut self, options: &str, kinds: &str, args: &[Word]) -> Check {
        let mut rest = vec![];
        let mut i = 0;
        while let Some(w) = args.get(i) {
            if w.text.starts_with('-') {
                self.option(options, args, &mut i)?;
            } else {
                rest.push(w);
                i += 1;
            }
        }
        // Options first: they may name the folder the arguments belong to
        let kinds: Vec<&str> = kinds.split(' ').filter(|k| !k.is_empty()).collect();
        let fixed = kinds.iter().filter(|k| !k.ends_with(['?', '*', '+'])).count();
        let open = rest.len().checked_sub(fixed).ok_or("missing argument")?;
        let mut at = 0;
        for k in kinds {
            let (kind, n) = match k.chars().last() {
                Some('?') if open <= 1 => (&k[..k.len() - 1], open),
                Some('+') if open >= 1 => (&k[..k.len() - 1], open),
                Some('*') => (&k[..k.len() - 1], open),
                Some('?' | '+') => return Err("number of arguments"),
                _ => (k, 1),
            };
            rest[at..at + n].iter().try_for_each(|w| self.value(kind, w))?;
            at += n;
        }
        if at == rest.len() { Ok(()) } else { Err("number of arguments") }
    }

    /// Checks the option at `args[*i]` and moves on behind it and its value
    fn option(&mut self, options: &str, args: &[Word], i: &mut usize) -> Check {
        const UNKNOWN: Check = Err("option is not on the list");
        let w = &args[*i];
        let t = w.text.as_str();
        *i += 1;
        for o in options.split_whitespace() {
            if let Some(letters) = o.strip_prefix("-[").and_then(|l| l.strip_suffix(']')) {
                if t.len() > 1 && t[1..].chars().all(|c| letters.contains(c)) {
                    return Ok(());
                }
            } else if o == "-#" {
                if t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_digit()) {
                    return Ok(());
                }
            } else if let Some(at) = o.find(['=', '~', '?']) {
                let (name, mode, kind) = (&o[..at], &o[at..=at], &o[at + 1..]);
                let Some(value) = t.strip_prefix(name) else { continue };
                let inline = |v: &str| Word { text: v.to_string(), quoted: w.quoted };
                if value.is_empty() {
                    if mode == "?" {
                        return Ok(());
                    }
                    let v = args.get(*i).filter(|v| !v.text.starts_with('-')).ok_or("option without a value")?;
                    *i += 1;
                    return self.value(kind, v);
                }
                if let Some(v) = value.strip_prefix('=').filter(|_| name.len() > 2) {
                    return self.value(kind, &inline(v));
                }
                if mode == "~" {
                    return self.value(kind, &inline(value));
                }
            } else if o == t {
                return Ok(());
            }
        }
        UNKNOWN
    }

    /// Is the word a proper value of this kind
    fn value(&mut self, kind: &str, w: &Word) -> Check {
        let t = w.text.as_str();
        if t.contains('\\') && kind != "text" {
            return Err("backslash");
        }
        if w.changes() {
            match kind {
                "read" if !t.contains(['~', '$']) => return self.pattern(t),
                // For zsh it may be a pattern: then it finds nothing or a file of this folder, which is only read
                "rev" if !t.contains(['*', '$']) => {}
                _ => return Err("pattern"),
            }
        }
        let fine = match kind {
            // Free text that the program takes as data
            "text" => true,
            "num" => named(t.strip_prefix('+').unwrap_or(t), ".") && t.trim_start_matches('+').trim_end_matches(['s', 'm', 'h']).chars().all(|c| c.is_ascii_digit() || c == '.'),
            "name" => named(t, "_.-"),
            "list" => named(t.strip_prefix('.').unwrap_or(t), "_.,:/-"),
            "mode" => matches!(t, "+x" | "u+x" | "a+x"),
            // Scripts, tasks, targets and programs of the project
            "task" => {
                if risky(t) {
                    return Err("publishes or deploys");
                }
                named(t, "_.:-")
            }
            "gradle" => t.split(':').next_back().is_some_and(|n| GRADLE_TASKS.contains(&n)) && only(t, ":_-"),
            "goal" => MAVEN_GOALS.contains(&t),
            "ws" => return self.path(t.strip_prefix('@').unwrap_or(t)).map(|_| ()),
            "pkg" => match t.strip_prefix('@').map(|s| s.split_once('/')) {
                Some(Some((scope, rest))) => named(scope, "_.-") && package(rest, "@"),
                Some(None) => false,
                None => package(t, "@"),
            },
            "crate" => package(t, "@"),
            "pypi" => package(t, if t.contains("==") { "==" } else { "@" }) && (t.contains("==") || !t.contains('@')),
            "vendor" => t.split_once('/').is_some_and(|(v, rest)| named(v, "_.-") && package(rest, ":")),
            "lines" => t.split(';').all(|r| r.strip_suffix('p').is_some_and(|l| named(l, ",") && l.chars().all(|c| c.is_ascii_digit() || c == ','))),
            "remote" => named(t, "_.-") && !self.slot.repos.is_empty() && self.slot.repos.iter().all(|r| r.has_remote(t)),
            "dir" => {
                let dir = self.folder(t)?;
                self.bases.push(dir);
                true
            }
            "file" => self.path(t)?.iter().all(|p| p.is_file()),
            "test" => return self.path(t.split("::").next().unwrap_or_default()).map(|_| ()),
            // An argument of a project script
            "arg" => {
                let file = self.path(t)?.iter().any(|p| p.is_file());
                file || !risky(t)
            }
            // A package path without `./` is loaded from the network
            "gorun" => {
                self.path(t)?;
                (t == "." || t.starts_with("./") || (t.ends_with(".go") && !t.contains('@'))) && !risky(t)
            }
            "read" | "path" => return self.path(t).map(|_| ()),
            // git has patterns of its own: `:(top)`, `[a]`
            "git" => !t.contains('[') && self.path(t).map(|_| true)?,
            // `HEAD:web/a.ts`
            "rev" => {
                if t.starts_with(':') || t.contains(['*', '?', '[', '=']) {
                    return Err("revision");
                }
                t.split(':').filter(|p| !p.is_empty()).try_for_each(|p| self.inside(p).map(|_| ()))?;
                true
            }
            "out" => return self.written(t),
            "gitout" => !t.contains('[') && self.written(t).map(|()| true)?,
            // A single file, not a folder
            "named" => !t.contains('[') && self.written(t).map(|()| true)? && !self.path(t)?.iter().any(|p| p.is_dir()),
            _ => false,
        };
        if fine { Ok(()) } else { Err("argument") }
    }

    // ---------- paths ----------

    /// Where a path leads, seen from every base: with links followed as the system does, and by its text alone as
    /// some programs do. All of it must be in the slot and outside git's own folders.
    fn inside(&self, t: &str) -> Check<Vec<PathBuf>> {
        if self.state == State::Moved {
            return Err("path after a command that may have moved links or folders");
        }
        if t.split('/').any(|p| p.eq_ignore_ascii_case(".git")) {
            return Err("git folder");
        }
        let mut out = vec![];
        for b in &self.bases {
            out.extend([physical(b, t).ok_or("unknown path")?, lexical(b, t)]);
        }
        if out.iter().all(|p| p.starts_with(&self.slot.dir)) { Ok(out) } else { Err("path outside the slot") }
    }

    fn path(&self, t: &str) -> Check<Vec<PathBuf>> {
        // `@file` makes some programs read arguments from it; the others separate several values in one word
        if t.is_empty() || t.starts_with(['@', '~', '-']) || t.contains([':', '=', ',', '{', '}', '*', '?', '<', '>', '|', '&', ';', '#', '^', '$', '\\']) {
            return Err("not a plain path");
        }
        self.inside(t)
    }

    fn folder(&self, t: &str) -> Check<PathBuf> {
        self.path(t)?;
        physical(&self.bases[0], t).filter(|p| p.is_dir()).ok_or("unknown folder")
    }

    /// `*` in the last part of a path that is only read: no link there may lead out of the slot
    fn pattern(&self, t: &str) -> Check {
        let (dir, last) = t.rsplit_once('/').unwrap_or((".", t));
        if dir.contains('*') || dir.is_empty() || last.starts_with('.') || last.contains("**") {
            return Err("pattern");
        }
        let dir = self.folder(dir)?;
        let (start, end) = (last.split('*').next().unwrap_or_default().to_lowercase(), last.rsplit('*').next().unwrap_or_default().to_lowercase());
        for e in std::fs::read_dir(&dir).map_err(|_| "unknown folder")? {
            let name = e.map_err(|_| "unknown path")?.file_name();
            let name = name.to_str().ok_or("unknown path")?;
            if !(name.to_lowercase().starts_with(&start) && name.to_lowercase().ends_with(&end)) {
                continue;
            }
            // `*` would make an option of a file named `-x`
            if (name.starts_with('-') && !t.contains('/')) || !physical(&dir, name).is_some_and(|p| p.starts_with(&self.slot.dir)) {
                return Err("pattern");
            }
        }
        Ok(())
    }

    /// Target of a write: not a file that steers builds, hooks or agents, and not the slot or a repo as a whole
    fn written(&self, t: &str) -> Check {
        if self.state > State::Known {
            return Err("written after a command that may have made links");
        }
        for p in self.path(t)? {
            let rel = p.strip_prefix(&self.slot.dir).map_err(|_| "path outside the slot")?;
            if self.slot.dir.starts_with(&p) || self.slot.repos.iter().any(|r| r.dir.starts_with(&p)) {
                return Err("changes the whole slot");
            }
            if super::is_steering_file(&rel.to_string_lossy()) {
                return Err("control file");
            }
        }
        Ok(())
    }

    /// Is one of these files in the folder or above it, still in the slot. Without it the tool would go on to
    /// search outside, in the folder of the user's own project.
    fn manifest(&self, names: &[&str]) -> Check {
        let stays = |f: PathBuf| f.is_file() && !self.gone.iter().any(|g| f.starts_with(g)) && (!self.stashed || self.slot.repos.iter().any(|r| r.committed.contains(&f)));
        let found = |b: &PathBuf| b.ancestors().take_while(|p| p.starts_with(&self.slot.dir)).any(|p| names.iter().any(|n| stays(p.join(n))));
        if self.bases.iter().all(found) { Ok(()) } else { Err("no project file in the slot") }
    }

    // ---------- programs with rules of their own ----------

    fn copy(&mut self, name: &str, args: &[Word]) -> Check {
        self.table(&[name], args)?;
        let recursive = args.iter().any(|w| w.text.starts_with('-') && w.text.contains(['r', 'R', 'a']));
        let paths: Vec<&str> = args.iter().map(|w| w.text.as_str()).filter(|t| !t.starts_with('-')).collect();
        if let Some((to, from)) = paths.split_last()
            && self.folder(to).is_ok()
        {
            for f in from {
                // `cp -R a/ b` and `cp -R a/. b` copy into `b` itself
                let base = f.rsplit('/').next().filter(|b| !matches!(*b, "" | "." | "..")).ok_or("copies the contents of a folder")?;
                let target = format!("{to}/{base}");
                self.written(&target)?;
                if recursive && self.path(&target)?.iter().any(|p| p.exists()) {
                    return Err("copies into an existing folder");
                }
            }
        }
        if name == "mv" {
            let moved: Vec<PathBuf> = paths[..paths.len() - 1].iter().map(|p| self.path(p)).collect::<Check<Vec<_>>>()?.concat();
            self.gone.extend(moved);
        }
        if name == "mv" || recursive {
            self.state = State::Moved;
        }
        Ok(())
    }

    /// `npx`, `pnpm exec`: only known tools that the project has installed
    fn node_tool(&mut self, args: &[Word]) -> Check {
        let skip = args.iter().take_while(|w| matches!(w.text.as_str(), "--no-install" | "--no" | "--yes" | "-y")).count();
        let tool = args.get(skip).map(|w| w.text.as_str()).filter(|t| NODE_TOOLS.contains(t)).ok_or("package is not on the list")?;
        let installed = |b: &PathBuf| b.ancestors().take_while(|p| p.starts_with(&self.slot.dir)).map(|p| p.join("node_modules/.bin").join(tool)).find(|p| p.exists()).is_some_and(|p| is_tool(&p, tool));
        if self.state == State::Moved || !self.bases.iter().all(installed) {
            return Err("package is not installed in the project");
        }
        self.table(&[tool], &args[skip + 1..])
    }

    fn package_manager(&mut self, name: &str, args: &[Word]) -> Check {
        let bases = self.bases.clone();
        let n = self.before(name, args)?;
        let args = &args[n..];
        let sub = args.first().map(|w| w.text.as_str()).unwrap_or_default();
        self.manifest(&["package.json"])?;
        // `yarn` and `pnpm` start an installed program if there is no script of that name, `bun` also one of the system
        let script = |s: &Word| name == "npm" || self.has_script(&s.text);
        let run = match sub {
            "exec" if name == "pnpm" => self.node_tool(&args[1..]),
            "x" if name == "bun" => self.node_tool(&args[1..]),
            "run" | "run-script" => {
                // The name has to follow directly: what an option in between takes as its value is unclear
                let called = args.get(1).filter(|w| !w.text.starts_with('-')).ok_or("script name does not follow run")?;
                if script(called) { self.table(&[name], args) } else { Err("not a script of the project") }
            }
            _ if matches!(name, "yarn" | "pnpm") && NODE_TOOLS.contains(&sub) => self.node_tool(args),
            _ if matches!(name, "yarn" | "pnpm") && SHORT_SCRIPTS.contains(&sub.split(':').next().unwrap_or_default()) => if script(&args[0]) { self.table(&[name, "run"], args) } else { Err("not a script of the project") },
            // `bun test` is its own
            "test" if matches!(name, "yarn" | "pnpm") && !script(&args[0]) => Err("not a script of the project"),
            _ => self.table(&[name], args),
        };
        self.bases = bases;
        run
    }

    /// Is it a script of the `package.json` the command uses
    fn has_script(&self, name: &str) -> bool {
        let nearest = self.bases.last().and_then(|b| b.ancestors().take_while(|p| p.starts_with(&self.slot.dir)).find(|p| p.join("package.json").exists()));
        !self.stashed && self.state < State::Moved && nearest.is_some_and(|p| package_scripts(p).iter().any(|s| s == name))
    }

    /// `docker compose` with the project's own files
    fn compose(&mut self, args: &[Word]) -> Check {
        const NAME: &str = "docker compose";
        if !args.first().is_some_and(|w| matches!(w.text.as_str(), "compose" | "docker-compose")) {
            return Err("container command");
        }
        let args = &args[1..];
        let n = self.before(NAME, args)?;
        if !args[..n].iter().any(|w| w.text.starts_with("-f") || w.text.starts_with("--file")) {
            self.manifest(COMPOSE_FILES)?;
        }
        let args = &args[n..];
        if args.first().is_some_and(|w| w.text == "exec") {
            let n = 1 + self.before("docker compose exec", &args[1..])?;
            self.value("name", args.get(n).ok_or("no service")?)?;
            // Paths and repos there are not the ones of the slot, so nothing that works on named files
            let inner = &args[n + 1..];
            return if inner.first().is_some_and(|w| IN_CONTAINER.contains(&w.text.as_str())) { self.program(inner) } else { Err("container command") };
        }
        self.table(&["docker", "compose"], args)
    }

    fn git(&mut self, args: &[Word]) -> Check {
        let bases = self.bases.clone();
        let mut i = 0;
        while let Some(o) = args.get(i).map(|w| w.text.as_str()).filter(|t| matches!(*t, "--no-pager" | "-C")) {
            if o == "-C" {
                i += 1;
                let to = args.get(i).filter(|w| !w.changes()).ok_or("unknown folder")?;
                self.bases = vec![self.folder(&to.text)?];
            }
            i += 1;
        }
        // The folder must belong to a repo whose state was read, not to one nested in it
        let top = self.bases[0].ancestors().take_while(|p| p.starts_with(&self.slot.dir)).find(|p| p.join(".git").exists());
        if !top.is_some_and(|t| self.slot.repos.iter().any(|r| r.dir == t)) {
            return Err("unknown git repository");
        }
        let args = &args[i..];
        let sub = args.first().map(|w| w.text.as_str()).unwrap_or_default();
        if sub == "push" {
            self.push(&args[1..].iter().map(|w| w.text.as_str()).collect::<Vec<_>>())?;
        } else {
            self.table(&["git"], args)?;
        }
        if matches!(sub, "rm" | "mv") {
            self.removed(&args[1..])?;
        }
        self.bases = bases;
        let stash = sub == "stash" && !args.get(1).is_some_and(|w| matches!(w.text.as_str(), "list" | "show"));
        self.stashed |= stash;
        if stash || matches!(sub, "mv" | "restore" | "checkout") {
            // These may put links in place of folders
            self.state = State::Moved;
        } else if sub == "commit" {
            // Runs the hooks of the project
            self.state = self.state.max(State::Ran);
        }
        Ok(())
    }

    /// A plain push of the job's own branch to a configured remote. What the push does also depends on the
    /// configuration; if that is not clear in every repo of the slot, the user is asked.
    fn push(&self, args: &[&str]) -> Check {
        const NOT_PLAIN: &str = "not a plain push of the job's branch";
        let branch = self.slot.push_branch.as_deref().ok_or("push in a round opened by outside feedback")?;
        if args.iter().any(|a| a.starts_with('-') && !matches!(*a, "-u" | "--set-upstream" | "-q" | "--quiet" | "-v" | "--verbose" | "--progress" | "--porcelain")) {
            return Err(NOT_PLAIN);
        }
        let names: Vec<&str> = args.iter().copied().filter(|a| !a.starts_with('-')).collect();
        if names.len() > 2 || self.slot.repos.is_empty() {
            return Err(NOT_PLAIN);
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

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Is the program in a `bin` folder the tool of that name, also where the entry is a link into its package
fn is_tool(file: &Path, name: &str) -> bool {
    let Ok(real) = std::fs::canonicalize(file) else { return false };
    let package = real.iter().rev().filter_map(|c| c.to_str()).take_while(|c| !matches!(*c, "node_modules" | "vendor"));
    let in_package = real.iter().any(|c| c == "node_modules" || c == "vendor") && package.into_iter().any(|c| c.trim_start_matches('@') == name);
    real.is_file() && (file_name(&real).split('.').next() == Some(name) || in_package)
}

/// Is the folder a git repository or has it one inside, `depth` levels down. Too many entries count as one.
/// Packages are not looked into: what is there can be installed again.
fn holds_repo(dir: &Path, depth: usize, left: &mut usize) -> bool {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) || dir.file_name().is_some_and(|n| n == "node_modules") {
        return false;
    }
    if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return true };
    for e in entries.flatten() {
        *left = left.saturating_sub(1);
        if *left == 0 || (depth > 0 && e.file_type().is_ok_and(|t| t.is_dir()) && holds_repo(&e.path(), depth - 1, left)) {
            return true;
        }
    }
    false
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
#[path = "command_tests.rs"]
mod tests;
