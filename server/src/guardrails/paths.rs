//! Protected paths (§7.1), build files (§14.8) and `--disallowedTools` generation
#![allow(dead_code)] // Used by the audit task

/// Paths the agent must not write (root patterns match only from the root)
pub const PROTECTED: &[&str] = &[
    ".github/**", ".gitlab-ci.yml", ".gitlab/**", "azure-pipelines.yml", "bitbucket-pipelines.yml", ".circleci/**", "Jenkinsfile", ".git/**",
    ".gitattributes", "**/.gitattributes", ".gitmodules", ".claude/**", ".mcp.json", "**/.env*", "**/*.pem", "**/*.key", "**/id_rsa*",
    // Configs that test/build tools load on their own (also `BUILD_FILES`)
    "**/.pytest.ini", "**/pytest.toml", "**/.pytest.toml", "**/.mocharc.*", "**/vitest.workspace.*", "**/babel.config.*", "**/noxfile.py",
    "**/.pnp.*", "**/Taskfile.yaml",
    // Scripts and container definitions (the chain Script node and app start run these)
    "**/*.sh", "**/*.bash", "**/*.zsh", "**/Dockerfile*", "**/*.dockerfile", "**/docker-compose*.y*ml", "**/compose*.y*ml",
];

/// Dependency folders that go only into a tainted session's `--disallowedTools` list. Bash writes to
/// these folders are left to the planned OS sandbox; `node_modules` is deliberately not fingerprinted
/// (the snapshot and the build file scan do not enter these folders).
pub const TAINT_DENY_DIRS: &[&str] = &["**/node_modules/**", "**/vendor/**", "**/.venv/**", "**/venv/**"];

/// Build files that execute code when run (also the `is_control_file` list)
pub const BUILD_FILES: &[&str] = &[
    "**/package.json", "**/Makefile", "**/*.mk", "**/Cargo.toml", "**/build.rs", "**/pyproject.toml", "**/setup.py", "**/composer.json",
    "**/Gemfile", "**/Rakefile", "**/justfile", "**/Taskfile.yml", "**/*.gradle", "**/*.gradle.kts", "**/pom.xml", "**/.npmrc", "**/.yarnrc*",
    "**/.cargo/config", "**/.cargo/config.toml",
    // Configs that tools load on their own (execute code during test/lint/build)
    "**/conftest.py", "**/pytest.ini", "**/tox.ini", "**/setup.cfg", "**/*.config.js", "**/*.config.cjs", "**/*.config.mjs", "**/*.config.ts",
    "**/*.config.mts", "**/*.config.cts", "**/.babelrc*", "**/.eslintrc*", "**/jest.config.*", "**/karma.conf.*", "**/phpunit.xml",
    "**/phpunit.xml.dist", "**/rust-toolchain", "**/rust-toolchain.toml", "**/go.mod", "**/go.sum", "**/.nvmrc", "**/.tool-versions",
    "**/.envrc", "**/.pytest.ini", "**/pytest.toml", "**/.pytest.toml", "**/.mocharc.*", "**/vitest.workspace.*", "**/babel.config.*",
    "**/noxfile.py", "**/.pnp.*", "**/Taskfile.yaml", "**/*.sh", "**/*.bash", "**/*.zsh", "**/Dockerfile*", "**/*.dockerfile",
    "**/docker-compose*.y*ml", "**/compose*.y*ml",
];

/// Package manager and `make` control files (in any folder, case insensitive): if one differs from the
/// base commit, was deleted or newly added, the package command is not auto-approved
pub(crate) const PM_CONTROL_FILES: &[&str] = &[
    "package.json", "package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lockb", "bun.lock", ".npmrc", ".yarnrc",
    ".yarnrc.yml", ".pnpmfile.cjs", "pnpm-workspace.yaml", "bunfig.toml", "composer.json", "composer.lock", "cargo.toml", "cargo.lock", "build.rs",
    "go.mod", "go.sum", "go.work", "go.work.sum", "pom.xml", "settings.gradle", "gradle.properties", "gradlew", "gradlew.bat", "mvnw", "mvnw.cmd",
    "makefile", "gnumakefile", "pyproject.toml", "uv.lock", "rust-toolchain", "rust-toolchain.toml", "global.json", "nuget.config", ".cargo/config",
    ".cargo/config.toml",
    // if the ignore rule changes, an added control file can be hidden
    ".gitignore",
];
/// Files ending with these suffixes are control files too
pub(crate) const PM_CONTROL_SUFFIXES: &[&str] = &[".gradle", ".gradle.kts", ".csproj", ".fsproj", ".sln", ".mk"];
/// Folders where everything underneath counts as a control file
pub(crate) const PM_CONTROL_DIRS: &[&str] = &["gradle/wrapper", ".mvn", ".yarn/releases", ".yarn/plugins", "buildsrc"];
/// The name as a file system that ignores case compares it, also for letters whose other case is ASCII
/// (U+212A is a `k`, U+017F an `s`)
pub(crate) fn fold_case(s: &str) -> String {
    s.chars().flat_map(char::to_uppercase).flat_map(char::to_lowercase).collect()
}

/// Is the relative path (`/` separated) a package manager control file
pub(crate) fn is_control_file(rel: &str) -> bool {
    let l = fold_case(rel);
    let name = l.rsplit('/').next().unwrap_or(&l);
    let slashed = format!("/{l}");
    PM_CONTROL_FILES.iter().any(|f| if f.contains('/') { slashed.ends_with(&format!("/{f}")) } else { name == *f })
        || PM_CONTROL_SUFFIXES.iter().any(|s| name.ends_with(s))
        || name.starts_with("directory.build.")
        || PM_CONTROL_DIRS.iter().any(|d| slashed.contains(&format!("/{d}/")))
}

fn segments(s: &str) -> Vec<&str> {
    s.split('/').filter(|c| !c.is_empty() && *c != ".").collect()
}

/// `*` match within a single path segment (anything except `/`)
fn seg_match(p: &[u8], s: &[u8]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(b'*') => (0..=s.len()).any(|i| seg_match(&p[1..], &s[i..])),
        Some(c) => s.first() == Some(c) && seg_match(&p[1..], &s[1..]),
    }
}

fn match_segs(p: &[&str], s: &[&str]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(&"**") => (0..=s.len()).any(|i| match_segs(&p[1..], &s[i..])),
        Some(seg) => !s.is_empty() && seg_match(seg.as_bytes(), s[0].as_bytes()) && match_segs(&p[1..], &s[1..]),
    }
}

/// `**` matches zero or more folders, `*` anything except `/`; a pattern not starting with `**/`
/// matches only from the root. Separator is `/`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    match_segs(&segments(pattern), &segments(path))
}

/// Is the path protected (default list + the project's extra patterns; case insensitive)
pub fn is_protected(path: &str, extra: &[String]) -> bool {
    let p = fold_case(path);
    PROTECTED.iter().copied().chain(extra.iter().map(String::as_str)).any(|g| glob_match(&fold_case(g), &p))
}

/// Is the path a build file (`BUILD_FILES` or a package manager control file)
pub fn is_build_file(path: &str) -> bool {
    let p = fold_case(path);
    BUILD_FILES.iter().any(|g| glob_match(&fold_case(g), &p)) || is_control_file(path)
}

/// Lexical and (if different) canonical form of the path, no trailing `/` (e.g. macOS `/var` →
/// `/private/var`)
pub fn path_forms(p: &std::path::Path) -> Vec<String> {
    let mut out = vec![p.to_string_lossy().trim_end_matches('/').to_string()];
    if let Ok(c) = std::fs::canonicalize(p) {
        let c = c.to_string_lossy().trim_end_matches('/').to_string();
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// `--disallowedTools` value (Decision 9): `Edit`/`Write` for each pattern, plus a `**/` prefixed one
/// for root patterns. Relative patterns are relative to the session folder (slot); so the agent cannot
/// write to the main repo or git folder by absolute path, the same patterns are added for `roots` (main
/// repo roots) as `//<root>/…`, and `git_dirs` (verified git folders) are forbidden entirely; each path
/// in lexical and canonical form.
pub fn disallowed_tools(extra: &[String], roots: &[std::path::PathBuf], git_dirs: &[std::path::PathBuf]) -> String {
    let patterns: Vec<&str> = PROTECTED.iter().copied().chain(TAINT_DENY_DIRS.iter().copied()).chain(extra.iter().map(String::as_str)).collect();
    let mut prefixes = vec![String::new()];
    prefixes.extend(roots.iter().flat_map(|r| path_forms(r)).map(|r| format!("/{r}/")));
    let mut out: Vec<String> = Vec::new();
    for pre in &prefixes {
        for p in &patterns {
            for tool in ["Edit", "Write"] {
                out.push(format!("{tool}({pre}{p})"));
                // Every depth and the root: for `x/**` also write `**/x/**`, for `**/x/**` also the root `x/**`
                match p.strip_prefix("**/") {
                    Some(root) => out.push(format!("{tool}({pre}{root})")),
                    None => out.push(format!("{tool}({pre}**/{p})")),
                }
            }
        }
    }
    for g in git_dirs.iter().flat_map(|g| path_forms(g)) {
        for tool in ["Edit", "Write"] {
            out.push(format!("{tool}(/{g}/**)"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|e| seen.insert(e.clone()));
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_globs() {
        assert!(is_protected(".github/workflows/ci.yml", &[]));
        assert!(is_protected("api/.env.local", &[]));
        assert!(is_protected(".env", &[]));
        assert!(is_protected("certs/a.pem", &[]));
        assert!(!is_protected("src/github.rs", &[]));
        assert!(!is_protected("api/.github/x", &[])); // a root pattern does not match in a subfolder
        assert!(is_protected("docs/secret/a.md", &["docs/secret/**".into()]));
    }

    #[test]
    fn build_file_globs() {
        assert!(is_build_file("web/package.json"));
        assert!(is_build_file("app/build.gradle.kts"));
        assert!(is_build_file("a/.cargo/config.toml"));
        assert!(is_build_file("Cargo.lock")); // from the control file list
        assert!(!is_build_file("src/package.rs"));
        for f in [
            "tests/conftest.py", "pytest.ini", "tox.ini", "setup.cfg", "pyproject.toml", "vite.config.ts", "web/vitest.config.mts", "postcss.config.cjs",
            "eslint.config.mjs", "next.config.js", "x.config.cts", ".babelrc", ".babelrc.json", ".eslintrc.cjs", "jest.config.json", "karma.conf.js",
            "phpunit.xml", "phpunit.xml.dist", "Rakefile", "Gemfile", "build.rs", ".cargo/config", ".cargo/config.toml", "rust-toolchain",
            "rust-toolchain.toml", "go.mod", "go.sum", ".npmrc", ".yarnrc", ".yarnrc.yml", ".nvmrc", ".tool-versions", ".envrc", "Justfile", "justfile",
            "Taskfile.yml", ".pytest.ini", "pytest.toml", ".pytest.toml", ".mocharc.yml", "web/.mocharc.js", "vitest.workspace.ts", "babel.config.js",
            "noxfile.py", ".pnp.cjs", ".pnp.loader.mjs", "Taskfile.yaml",
        ] {
            assert!(is_build_file(f), "{f}");
        }
        for f in [
            "scripts/check.sh", "a.bash", "x/y.zsh", "Dockerfile", "api/Dockerfile.dev", "web.dockerfile", "docker-compose.yml", "docker-compose.prod.yaml",
            "compose.yaml", "ops/compose.override.yml",
        ] {
            assert!(is_build_file(f) && is_protected(f, &[]), "{f}");
        }
        assert!(!is_build_file("docs/compose.md") && !is_build_file("src/shell.rs"));
        for f in [".pytest.ini", "a/pytest.toml", ".pytest.toml", ".mocharc.yml", "vitest.workspace.ts", "web/babel.config.js", "noxfile.py", ".pnp.cjs", "Taskfile.yaml"] {
            assert!(is_protected(f, &[]), "{f}");
        }
        assert!(is_build_file("tests/conftest.py"));
        assert!(!is_build_file("src/config.ts") && !is_build_file("src/app.config.json") && !is_build_file("conftest.py.bak"));
    }

    #[test]
    fn disallowed_tools_adds_absolute_root_and_git_dir_entries() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("proj");
        let git = d.path().join("gitdir");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&git).unwrap();
        let s = disallowed_tools(&["docs/secret/**".into()], std::slice::from_ref(&root), std::slice::from_ref(&git));
        let forms = |p: &std::path::Path| {
            let mut v = vec![p.to_string_lossy().to_string()];
            let c = std::fs::canonicalize(p).unwrap().to_string_lossy().to_string();
            if c != v[0] {
                v.push(c);
            }
            v
        };
        assert_eq!(forms(&root).len(), 2, "macOS temp dirs have a canonical /private form");
        for r in forms(&root) {
            for tool in ["Edit", "Write"] {
                assert!(s.contains(&format!("{tool}(/{r}/.github/**)")) && s.contains(&format!("{tool}(/{r}/**/.github/**)")), "{s}");
                assert!(s.contains(&format!("{tool}(/{r}/**/.env*)")) && !s.contains(&format!("{tool}(/{r}/**/**/.env*)")), "{s}");
                assert!(s.contains(&format!("{tool}(/{r}/docs/secret/**)")), "{s}");
            }
        }
        for g in forms(&git) {
            assert!(s.contains(&format!("Edit(/{g}/**)")) && s.contains(&format!("Write(/{g}/**)")), "{s}");
        }
        assert!(s.contains("Edit(.github/**)"), "relative entries kept");
        // dependency folders: relative and absolute
        for r in forms(&root) {
            assert!(s.contains(&format!("Write(/{r}/**/node_modules/**)")) && s.contains(&format!("Edit(/{r}/vendor/**)")) && s.contains(&format!("Edit(/{r}/**/.venv/**)")), "{s}");
        }
        assert!(s.contains("Edit(**/vendor/**)") && s.contains("Write(**/venv/**)") && s.contains("Edit(.venv/**)"), "any depth and root: {s}");
        assert!(s.contains("Edit(**/node_modules/**)") && s.contains("Write(vendor/**)") && s.contains("Write(**/.venv/**)") && s.contains("Edit(**/venv/**)"), "{s}");
    }

    #[test]
    fn disallowed_tools_covers_both_tools_and_nested() {
        let s = disallowed_tools(&[], &[], &[]);
        assert!(s.contains("Edit(.github/**)") && s.contains("Write(.github/**)") && s.contains("Edit(**/.github/**)"));
        assert!(s.contains("Write(**/.env*)") && !s.contains("**/**/"));
    }
}
