use super::*;

/// A slot with the files of several kinds of projects, a nested git folder and links that lead out
fn slot(dir: &Path) -> Slot {
    let dir = std::fs::canonicalize(dir).unwrap();
    for d in ["web/src", "web/out", "server/src", "scripts", "cmd/deploy", "cmd/app", "vendor/bin", "vendor/lib/.git", "old/a/b/.git", "links", "node_modules/.bin", "node_modules/typescript/bin", ".venv/bin", "tests"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    for f in [
        ".git", "package.json", "Cargo.toml", "go.mod", "pyproject.toml", "compose.yml", "web/package.json", "web/a.ts", "web/src/a.ts", "a.ts", "src.txt", "scripts/check.mjs", "scripts/check.sh", "scripts/gen.py", "scripts/deploy.sh", "manage.py", "artisan", "gradlew", "vendor/bin/phpunit",
        "tests/test_release.py", ".venv/bin/pytest", ".venv/bin/pip", "node_modules/typescript/bin/tsc",
    ] {
        std::fs::write(dir.join(f), "").unwrap();
    }
    std::fs::write(dir.join("package.json"), r#"{"scripts":{"build":"x","lint":"x","test":"x"}}"#).unwrap();
    std::fs::write(dir.join("web/package.json"), r#"{"scripts":{"test":"x","test:unit":"x"}}"#).unwrap();
    std::fs::write(dir.join(".venv/pyvenv.cfg"), "").unwrap();
    for tool in ["vitest", "vite", "rollup", "eslint"] {
        std::fs::write(dir.join("node_modules/.bin").join(tool), "").unwrap();
    }
    for (to, link) in [("../typescript/bin/tsc", "node_modules/.bin/tsc"), ("/etc", "out"), ("/etc", "links/out"), ("/etc", "web/link"), ("manage.py", "tool.py"), ("/usr/bin/true", "scripts/helper.sh")] {
        std::os::unix::fs::symlink(to, dir.join(link)).unwrap();
    }
    let repo = Repo { dir: dir.clone(), branch: Some("sf/sf-1".into()), protected: vec!["main".into()], config: vec![("remote.origin.url".into(), "git@example.com:a/b.git".into())], committed: PROJECT_FILES.iter().map(|f| dir.join(f)).collect() };
    Slot { dir, push_branch: Some("sf/sf-1".into()), repos: vec![repo], active_env: false }
}

fn all(s: &Slot, allowed: bool, cmds: &[&str]) {
    let wrong: Vec<String> = cmds.iter().map(|c| (c, check(c, s))).filter(|(_, r)| r.is_ok() != allowed).map(|(c, r)| format!("{c:?}: {r:?}")).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Every kind and option in the table is one the code knows
#[test]
fn the_table_is_well_formed() {
    const KINDS: &[&str] = &[
        "text", "num", "name", "list", "task", "gradle", "goal", "ws", "pkg", "crate", "pypi", "vendor", "lines", "remote", "dir", "file", "test", "arg", "gorun", "read", "path", "git", "rev", "out", "gitout", "named", "mode",
    ];
    let mut keys = vec![];
    for (key, columns) in rows() {
        assert!(matches!(columns.len(), 1 | 2 | 4), "{key}: {columns:?}");
        assert!(!keys.contains(&key), "{key} twice");
        keys.push(key);
        for (i, column) in columns.iter().enumerate() {
            if i % 2 == 1 {
                let kinds: Vec<&str> = column.split(' ').filter(|k| !k.is_empty()).collect();
                assert!(kinds.iter().all(|k| KINDS.contains(&k.trim_end_matches(['?', '*', '+']))), "{key}: {column}");
                assert!(kinds.iter().filter(|k| k.ends_with(['?', '*', '+'])).count() <= 1, "{key}: {column}");
                continue;
            }
            for o in options(column).split_whitespace() {
                let value = o.find(['=', '~', '?']).map(|at| &o[at + 1..]);
                assert!(o.starts_with('-') && (o.starts_with("-[") == o.ends_with(']')) && value.is_none_or(|k| KINDS.contains(&k)), "{key}: {o}");
            }
        }
    }
}

const PASS: &[&str] = &[
    "npm test", "cd web && npm test", "npm run build 2>&1 | tail -20", "npm ci", "npx vitest run src/a.test.ts", "npx tsc --noEmit", "cargo test -p x some_test -- --nocapture", "cargo clippy --all-targets", "go test ./...", "python -m pytest -q tests/test_a.py",
    "composer install", "php artisan test", "make test", "node scripts/check.mjs", "git add -A && git commit -m \"fix: x\"", "git commit -m\"x\"", "git push", "git push -u origin sf/sf-1", "mkdir -p src/x && touch src/x/a.ts", "rm -rf dist", "cp a.ts b.ts",
    "grep -rn \"sf\" server | head -5", "ls -la && cat package.json", "jq . < package.json", "docker compose up -d",
];

#[test]
fn everyday_commands_pass() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, true, PASS);
    all(&s, true, &[
        "npm --prefix web run test:unit -- --run src/a.test.ts", "npm install lodash", "npm i -D vitest@2.1.0 @types/node", "npm install \"zod@^3.1\"", "npm -w web test", "pnpm -C web add zod", "pnpm --filter web test", "pnpm exec vitest run", "pnpm vitest run", "yarn", "yarn build", "bun run build",
        "npm test -- --testNamePattern=\"adds a user\"", "./node_modules/.bin/vitest run", "node --test", "node --check scripts/check.mjs", "npm test > out.txt 2>&1", "npm test >/dev/null 2>&1 || true", "npm test | tee out.txt", "npm --version",
        "cargo build --release", "cd server && cargo fmt --all --check", "cargo run --bin app -- input.txt", "cargo add serde --features derive", "go run ./cmd/app", "go test -run TestA -count=1 ./cmd/...", "go mod tidy", "gofmt -l server",
        "pytest -q tests/test_release.py", "pytest \"tests/test_a.py::test_x[1-2]\" -k \"a and b\"", ".venv/bin/pytest -x", ".venv/bin/pip install \"requests==2.1\"", "python3 scripts/gen.py web/a.ts", "uv run pytest -q", "uv add httpx", "poetry run ruff check --fix", "python manage.py test", "./manage.py check",
        "vendor/bin/phpunit --filter Login", "php vendor/bin/phpunit", "php -l web/a.ts", "composer require monolog/monolog", "./gradlew clean build", "./gradlew :app:test --info", "mvn -q verify -DskipTests", "make -C server -j4 build", "sh scripts/check.sh --fix", "./scripts/check.sh", "timeout 60 npm test",
        "docker compose exec -T app npm test", "docker compose -f compose.yml logs --tail=50 app", "docker-compose ps", "sed -n 10,40p web/a.ts", "find web -name \"*.ts\" -not -path \"*/dist/*\" | wc -l", "cat web/*.ts", "rg -n \"a|b\" web", "diff a.ts web/a.ts", "echo '---'; echo \"it's done\"",
        "git status --short", "git log --oneline -5", "git diff \"HEAD~1\" -- web/src", "git show HEAD:web/a.ts", "git stash && npm test && git stash pop", "git fetch origin", "git checkout -- web/a.ts", "git restore web/a.ts", "git -C web log -3", "git mv a.ts b.ts && git commit -m \"Türkçe\"",
        "git branch --show-current", "npm test && git push\n\ngit status", "rm -rf web/out node_modules", "mv a.ts b.ts && npm test", "cp -R web/src web/src2", "npm test &&\nnpm run lint",
    ]);
}

/// The bypasses an independent review found in the version before this one
const BYPASSES: &[&str] = &[
    "bash +e -c 'sudo ls'", "timeout 60 bash +e -c 'rm -rf /x'", "echo $\\\n(sudo ls)", "rm -rf \"\"{.,x}./other", "npm --prefix={x,.}./other ci", "mkdir -p {.,x}./other", "rm =node", "echo x > =node", "sed -i 1p 'w /tmp/x' web/a.ts", "ctest --build-and-test . b --test-command sudo ls",
    "pylint --init-hook='import os' web", "pylint --init-hook='…' web", "npx rollup -p '{…}'", "node --test --test-reporter='data:text/javascript,x'", "docker compose -f - up", "docker compose -f https://x/y.git up -d", "npm run -w web deploy", "npm run --loglevel silent deploy", "npm run -- deploy",
    "pnpm run --filter web deploy", "pnpm run --script-shell=sudo build", "./gradlew clean build test publish", "./gradlew appengineDeploy", "npm run firebaseDeploy", "cargo run --bin deploy", "go run ./cmd/deploy", "docker compose build --push=true", "cd vendor/lib", "cd vendor/lib && git push",
    "npm install user/repo", "npm install -- https://e.example/x.tgz", "go run example.com/x@latest", "cargo add --git https://x foo", "cargo add foo --registry evil", "uv add https://x/y.tar.gz", "poetry add https://x/y.whl", "git fetch -- origin +a:main", "git branch -- x", "git rm -rf ':(top)'",
    "python -m venv --clear .", "cargo clean --target-dir .", "npx vite build --outDir . --emptyOutDir", "go clean -modcache", "git checkout -- .", "git restore .", "mv links l2 && rm -rf l2/out/x", "rm -rf web/**/out/x", "echo x > pac\u{212A}age.json", "echo x > 'pac\u{212A}age.json'",
    "rm '.hu\u{17F}ky/pre-push'", "./manage.py flush", "uv run ./manage.py flush", "cat x | sudo tee y",
];

#[test]
fn known_bypasses_are_asked() {
    let d = tempfile::tempdir().unwrap();
    all(&slot(d.path()), false, BYPASSES);
}

/// Every bypass in other surroundings: quoted, and next to commands that pass on their own
#[test]
fn bypasses_stay_closed_in_combination() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    let operator = |w: &str| matches!(w, "&&" | "|" | ">");
    let mut pieces: Vec<String> = BYPASSES.iter().map(|b| b.to_string()).collect();
    for b in BYPASSES {
        for q in ['"', '\''] {
            // the whole command as the text of a shell, and every argument in quotes of its own
            pieces.extend(["bash -c ", "sh -ec ", "zsh +x -c ", "eval ", "env "].iter().map(|sh| format!("{sh}{q}{b}{q}")));
            if !b.contains(['"', '\'', '\\']) {
                let quoted = b.split(' ').enumerate().map(|(i, w)| if i == 0 || operator(w) || b.split(' ').nth(i - 1).is_some_and(|p| matches!(p, "&&" | "|")) { w.to_string() } else { format!("{q}{w}{q}") });
                pieces.push(quoted.collect::<Vec<_>>().join(" "));
            }
        }
    }
    let around = [("", ""), ("npm test && ", ""), ("npm test; ", " || true"), ("cat a.ts | ", ""), ("timeout 5 ", ""), ("cd web && ", ""), ("cd web && npm test && ", " 2>&1 | tail -5"), ("echo x\n", "\nls"), ("git stash && ", ""), ("docker compose exec app ", ""), ("uv run ", "")];
    let mut n = 0;
    for p in &pieces {
        // Two layers of surroundings, except for the many texts of a shell
        let outer = if p.contains("sh ") || p.starts_with("e") { &around[..1] } else { &around[..6] };
        for (before, after) in around {
            for (first, last) in outer {
                let c = format!("{first}{before}{p}{after}{last}");
                assert!(check(&c, &s).is_err(), "{c:?}");
                n += 1;
            }
        }
    }
    assert!(n > 10_000, "{n}");
}

#[test]
fn text_the_shells_may_read_differently_is_asked() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, false, &[
        "", "echo $HOME", "echo \"$HOME\"", "echo `ls`", "echo \"`ls`\"", "echo a\\ b", "echo \"a\\b\"", "echo \"a!b\"", "echo {a,b}", "echo ~", "echo =ls", "echo --x==ls", "echo a:=ls", "echo *", "ls ?", "ls [ab]", "(ls)", "{ ls; }", "ls &", "ls & ls", "ls |& cat", "ls && ", "&& ls", "ls ;; ls", "ls | | cat",
        "cat <<EOF\nx\nEOF", "cat <<< x", "cat <(ls)", "ls # x", "if true; then ls; fi", "for f in a; do ls; done", "! ls", "time ls", "f() { ls; }", "A=1", "export CI=1", "echo \"a", "echo \"a\"b", "echo a\"b\"", "echo \"a\"\"b\"", "echo 'a''b'", "echo x>a.txt", "echo x >| a.txt", "echo x >! a.txt", "echo x 3> a.txt", "echo x >& a.txt", "echo 1>&2",
        "echo ç", "echo a\u{a0}b", "echo \"a\u{202e}b\"", "ls\r web", "\"ls\"", "l\"s\"", "npm test \\\n --x", "git commit -m \"a\nb\"", "> a.txt",
    ]);
}

#[test]
fn what_is_not_in_the_table_is_asked() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, false, &[
        // programs, wrappers, inline code
        "sudo ls", "/usr/bin/sudo ls", "frobnicate", "./frobnicate", "curl http://localhost", "ssh h ls", "kill 1", "sf jobs", "xargs rm", "awk 1 a.ts", "env ls", "nohup ls", "command ls", "eval ls", "exec ls", "source a.sh", "sh", "echo x | sh", "sh -x scripts/check.sh", "sh scripts/gone.sh", "sh scripts/helper.sh", "script", "venv x", "vitest run", "artisan test",
        "node -e x", "node -p x", "node", "node --import data:x a.js", "node scripts/check", "python -c x", "python", "python -m http.server", "python -m pip install requests", "pip install requests", "php -r x", "ruby -e x", "perl -e x", "deno run a.ts", "uv run frobnicate", "uv run -- ls", "poetry run sh -c x", "timeout -s 9 5 ls", "timeout ls",
        // options, also shortened or with a value
        "ls --hyperlink", "sort -o a b", "sort --output=a b", "uniq a b", "tail -f a.ts", "rg --pre ls x", "rg -z x", "grep -f /etc/passwd x", "find . -delete", "find . -exec ls", "find . -fprint x", "tree -o x", "sed -i 1p a.ts", "sed -n '1w x' a.ts", "sed s/a/b/w a.ts", "cargo test --config a", "cargo --config a test", "go test -exec ls ./...", "go build -toolexec ls", "npx eslint -c x.js", "npx vitest run --config x",
        "pytest -p x", "pytest --basetemp=web", "make -f x", "make --eval=x", "make SHELL=x", "make ../x", "mvn exec:java", "mvn deploy", "./gradlew -I x test", "./gradlew run", "composer --repository=x install", "npm config set a b", "npm exec ls", "npm publish", "npm --global install x", "npm install -g x", "npm install --registry=x y", "npm test --script-shell=x",
        // packages that are not plain names, and tools that are not installed
        "npm install ./web", "npm install x.tgz", "npm install a@npm:b", "npm install a@file.tgz", "npm install @a/b/c", "npm install git+ssh://h/x", "npm install a#b", "uv add a@https://x", "cargo add a/b", "composer require a", "go get example.com/x", "npx jest", "npx vitest@2 run", "npx @a/vitest", "npx -p x vitest", "npx frobnicate",
        // consoles and names
        "php artisan tinker", "php artisan migrate:fresh", "php artisan db:wipe", "php -d x artisan test", "python manage.py flush", "python tool.py flush", "python tool.py check", "python manage.py shell", "python scripts/gen.py flush", "sh scripts/deploy.sh", "./scripts/deploy.sh", "npm run prod", "npm run db:reset", "npm run dropDb", "npm run gitPush", "npm run DBDrop", "make release", "yarn deploy", "pnpm deploy",
        "npx turbo run deploy", "composer run deploy", "npm run build deploy", "npm run", "bun run frobnicate", "bun run ls",
        // containers
        "docker run -v /:/h x", "docker push x", "docker compose down -v", "docker compose run app ls", "docker compose -f out/x up", "docker compose -f gone.yml up", "docker compose exec app sudo ls", "docker compose exec db rm -rf data", "docker compose exec app git push", "docker compose exec app ./scripts/check.sh", "docker compose exec app sh -c x", "docker compose -p x up", "docker compose up -v /:/x",
    ]);
    all(&s, true, &["npm run product", "npm run preset", "npm run dropdown"]);
}

#[test]
fn yarn_and_pnpm_run_only_scripts_of_the_project() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, true, &["yarn run build", "yarn lint", "yarn test", "pnpm run lint", "pnpm test", "cd web && yarn run test:unit", "cd web/src && yarn run test"]);
    all(&s, false, &[
        "yarn run concurrently \"sudo ls\"", "pnpm run concurrently \"sudo ls\"", "yarn run vercel", "yarn run eslint", "yarn dev", "pnpm start", "cd web && yarn build", "cd web && pnpm run build", "git stash && yarn run build",
    ]);
    std::fs::write(s.dir.join("package.json"), "").unwrap();
    all(&s, false, &["yarn test", "pnpm test", "yarn build", "pnpm run build"]);
}

#[test]
fn python_packages_go_into_an_environment_of_the_slot() {
    let d = tempfile::tempdir().unwrap();
    let mut s = slot(d.path());
    all(&s, true, &["uv pip install requests", "cd web && uv pip install requests", "poetry install", "uv sync"]);
    assert!(check("uv pip install requests", &s).unwrap().contains("unset VIRTUAL_ENV "));
    assert!(!check("npm test", &s).unwrap().contains("VIRTUAL_ENV"));
    all(&s, false, &["rm -rf .venv && uv pip install requests", "git stash -u && uv pip install requests"]);
    // the environment that was active when Software Factory started
    s.active_env = true;
    all(&s, false, &["poetry install", "poetry add httpx"]);
    all(&s, true, &["uv pip install requests"]);
    // none in the slot, or one that leads out
    std::fs::rename(s.dir.join(".venv"), d.path().join("gone")).unwrap();
    all(&s, false, &["uv pip install requests", "cd web && uv pip install requests"]);
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("pyvenv.cfg"), "").unwrap();
    std::os::unix::fs::symlink(other.path(), s.dir.join(".venv")).unwrap();
    all(&s, false, &["uv pip install requests"]);
}

#[test]
fn nothing_is_written_after_a_program_that_may_make_links() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, false, &["python3 -m venv v && cp a.ts v/bin/python", "uv sync && echo x > .venv/bin/python", "npm ci && touch web/x", "npm test; rm -rf dist", "npm ci && npm test | tee out.txt", "git commit -m x && touch x"]);
    all(&s, true, &["npm ci && npm test", "mkdir -p x && touch x/a.ts", "git add a && git commit -m x", "npm run build && ls dist", "npm run build && cat web/a.ts | head -5", "npm test | tee out.txt", "git stash list && touch x", "git stash show && rm -rf dist"]);
}

#[test]
fn files_that_an_earlier_command_takes_away_do_not_count() {
    let d = tempfile::tempdir().unwrap();
    let mut s = slot(d.path());
    all(&s, true, &["git stash -u && npm ci", "git stash list && npm ci"]);
    s.repos[0].committed.clear();
    all(&s, false, &["git stash -u && npm ci", "git stash && cargo test", "git stash push -u && uv sync"]);
    all(&s, true, &["git stash list && npm ci"]);
}

#[test]
fn folders_with_a_repository_are_not_removed() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, false, &["rm -rf vendor/lib", "rm -rf vendor", "rm -rf old", "rm -rf dist old/a", "cd vendor && rm -rf lib", "git rm -rf vendor"]);
    all(&s, true, &["rm -rf web/out", "rm -rf node_modules dist"]);
}

#[test]
fn more_names_that_publish_or_change_servers() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    for n in ["ship", "ship:all", "vercel", "netlify", "terraform", "infra", "nuke", "teardown", "apply", "go-live", "db:down", "stackDown"] {
        all(&s, false, &[&format!("npm run {n}"), &format!("make {n}")]);
    }
    all(&s, true, &["npm run download", "npm run delivery", "npm run countdown"]);
}

#[test]
fn everyday_syntax_passes_without_a_way_out() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, true, &[
        "git diff HEAD~1", "git diff HEAD~2..HEAD~1 -- web/src", "git show HEAD~1:web/a.ts", "grep -rn 'foo\\|bar' web", "rg '\\bfoo\\(' web", "CI=1 npm test", "NODE_ENV=test CI=true npm test", "RUST_BACKTRACE=1 cargo test", "FORCE_COLOR=0 npm run build", "cd web && CI=1 npm test",
        "npm test; echo $?", "npm test; echo exit=$?", "npm test; echo \"exit: $?\"", "npm run lint -- --max-warnings=0", "cut -d, -f.1 a.ts", "test -f a.ts && ls", "[ -d web ] && ls web", "[ -e a.ts ] || npm ci", "sed -n \"1,5p;9p\" a.ts", "chmod +x scripts/check.sh", "git stash list",
    ]);
    all(&s, false, &[
        // `~` only between letters or digits, and not for files that are written
        "ls ~", "ls ~/x", "cat ~root/x", "git diff ~1", "git diff a/~1", "echo x > a~1", "rm a~1", "cat a~1", "echo a~1", "git diff HEAD~/../../x",
        // the backslash only in single quotes and only as text
        "grep \"a\\|b\" web", "grep a\\b web", "cat 'a\\b'", "rm 'a\\b'", "echo 'a\\b'", "touch 'a\\b'", "'l\\s'",
        // other variables and values
        "PATH=x npm test", "NODE_OPTIONS=x npm test", "CI= npm test", "CI=$HOME npm test", "CI=a/b npm test", "CI=\"1\" npm test", "CI=1", "CI=1 sudo ls", "CI=1 cd web && ls", "timeout 5 CI=1 npm test", "NODE_ENV=production npm run build", "NODE_ENV=prod npm test", "env CI=1 npm test",
        // `$?` only as it is and only for echo
        "echo $?x", "echo $?[1]", "echo \"$?[1]\"", "echo \"$?:h\"", "echo $$", "echo $1", "echo ${?}", "cat $?", "touch a$?", "rm \"$?\"", "npm run $?", "grep $? a.ts", "$?",
        "test -f /etc/hosts", "test -f a.ts -o -f b", "test a = b", "test -x a.ts", "[ -f a.ts", "[ -f ../x ]", "[ -f a.ts ] ]", "[[ -f a.ts ]]",
        "sed -n \"1p;w x\" a.ts", "sed -n \"1p;1e\" a.ts", "sed -n \"1p;\" a.ts",
        "chmod 777 a.ts", "chmod -R +x web", "chmod +x web", "chmod +x package.json", "chmod +x out/x", "chmod +x .git/hooks/x", "chmod +x links/out", "chmod +s a.ts",
    ]);
}

#[test]
fn paths_stay_in_the_slot() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, false, &[
        "cat /etc/hosts", "cat ../x", "cat out/passwd", "cat web/link/passwd", "cat web/../../x", "ls ..", "cat < out/passwd", "cat < ../x", "cat .git/config", "cat .GIT", "cat */passwd", "cat web/l*", "cat links/*", "cat .*", "ls web/*/x", "grep -r x /etc", "grep x a.ts /etc/passwd", "git diff /etc/a", "git add ../x", "npm --prefix .. test", "npm --prefix out test",
        "npm --prefix web test link/x", "make -C .. test", "go test ../x", "go run ../x", "pytest /etc", "python ../x.py", "cp a.ts /tmp/x", "cp a.ts out/x", "mv a.ts ../x", "touch out/x", "echo x > /tmp/x", "echo x > ../x", "echo x >> out/x", "npm test | tee /tmp/x", "mkdir out/x",
        // everything at once
        "rm -rf .", "rm -rf ./", "rm -rf *", "rm -rf ./*", "rm -rf **", "rm -rf web/..", "rm -rf web/*", "rm -rf \"*\"", "cd web && rm -rf ..", "git rm -rf .", "git restore web", "git restore --staged .", "python -m venv .", "git checkout -- web",
        // files that steer builds, git and agents
        "echo x > package.json", "echo x > web/PACKAGE.json", "rm Makefile", "cp a.ts package.json", "cp web/package.json server", "mv web/package.json server/", "cp -R web/. server", "cp -R web/ server", "cp -R web/src server", "rm -rf .claude", "touch .husky/x", "mkdir .git/x", "git rm package.json", "git mv a.ts .mcp.json", "touch \"\u{e7}.txt\"", "rm .git",
        // a path judged before the folders moved
        "cp -R links l2 && cat l2/out/x", "mv web w && cd w && ls", "git stash pop && rm -rf web/out", "mv a.ts web/b.sh && sh web/b.sh",
    ]);
    all(&s, true, &["cat \"web/src/a.ts\"", "ls web/..", "cd web && cat ../a.ts", "cat \"\u{e7}.txt\"", "cd web && rm -rf out", "git restore --staged a.ts"]);
    let inside = format!("cat {}/a.ts", s.dir.display());
    all(&s, true, &[&inside]);
}

#[test]
fn tools_do_not_search_above_the_slot() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    for (f, cmd) in [("package.json", "npm install"), ("Cargo.toml", "cargo test"), ("pyproject.toml", "uv sync"), ("compose.yml", "docker compose up -d")] {
        all(&s, true, &[cmd]);
        std::fs::remove_file(s.dir.join(f)).unwrap();
        all(&s, false, &[cmd]);
    }
}

/// The folder an earlier call left the shell in does not matter, and none is left behind
#[test]
fn commands_run_from_the_slot_folder() {
    let d = tempfile::tempdir().unwrap();
    let s = slot(d.path());
    all(&s, false, &["cd web", "cd web; ls", "cd web || ls", "cd web | ls", "ls && cd web && ls", "cd && ls", "cd - && ls", "cd .. && ls", "cd web/.. && ls", "cd gone && ls", "cd out && ls", "cd a.ts && ls", "cd web && cd src && ls", "cd w* && ls", "cd web > a && ls", "timeout 5 cd web"]);
    let other = tempfile::tempdir().unwrap();
    for shell in ["bash", "zsh"] {
        if std::process::Command::new(shell).arg("--version").output().is_err() {
            continue;
        }
        let run = |cmd: &str| {
            let out = std::process::Command::new(shell).args(["-c", &format!("{}\ncode=$?; pwd -P; exit $code", check(cmd, &s).unwrap())]).env("CDPATH", other.path()).current_dir(other.path()).output().unwrap();
            (String::from_utf8(out.stdout).unwrap(), out.status.success(), !out.stderr.is_empty())
        };
        let slot = s.dir.display();
        assert_eq!(run("pwd"), (format!("{slot}\n{slot}\n"), true, true), "{shell}");
        std::fs::create_dir_all(other.path().join("web")).unwrap();
        assert_eq!(run("cd web && pwd"), (format!("{slot}/web\n{slot}\n"), true, true), "{shell}");
        assert_eq!(run("echo a\nfalse"), (format!("a\n{slot}\n"), false, true), "{shell}");
    }
}

#[test]
fn only_a_plain_push_of_the_own_branch_passes() {
    let d = tempfile::tempdir().unwrap();
    let mut s = slot(d.path());
    let plain = ["git push", "git push origin", "git push -u origin HEAD", "git push origin sf/sf-1", "git push -u origin sf/sf-1:sf/sf-1", "git push origin HEAD:refs/heads/sf/sf-1", "npm test && git push", "git -C web push"];
    all(&s, true, &plain);
    all(&s, false, &[
        "git push -f", "git push --force", "git push --force-with-lease", "git push --forc", "git push origin +sf/sf-1", "git push origin :sf/sf-1", "git push -d origin sf/sf-1", "git push --delete origin sf/sf-1", "git push --mirror", "git push --all", "git push --tags", "git push origin main",
        "git push origin HEAD:main", "git push origin sf/sf-1:main", "git push origin other", "git push origin sf/sf-1 v1", "git push https://example.com/x.git sf/sf-1", "git push ../other sf/sf-1", "git push upstream", "git -c push.default=matching push", "git push --receive-pack=ls origin", "git push --no-verify",
        "git push -o x", "git push origin 'refs/heads/*'", "git push -- origin main", "git -C vendor/lib push", "git -C vendor/lib status", "git push origin @",
    ]);
    // other git commands that change more than named files
    all(&s, false, &[
        "git config user.name x", "git remote add x y", "git -c alias.x=ls x", "git reset --hard", "git clean -fdx", "git checkout main", "git switch main", "git branch -D x", "git branch new", "git stash drop", "git stash clear", "git rebase main", "git pull", "git merge x", "git commit --no-verify -m x", "git commit -nm x", "git commit --amend",
        "git add -f a.ts", "git log --output=x", "git log --outp=x", "git diff --ext-diff", "git fetch --upload-pack=ls origin", "git fetch ../x", "git fetch origin a:main", "git fetch other", "git --git-dir=x status", "git tag v1", "git apply x",
    ]);
    // what the push would do is decided by the configuration
    let config = |s: &mut Slot, k: &str, v: &str| s.repos[0].config.push((k.into(), v.into()));
    for (k, v, ok) in [
        ("push.default", "simple", true), ("push.default", "current", true), ("push.default", "matching", false), ("push.default", "nothing", false), ("push.default", "upstream", false), ("remote.origin.push", "HEAD:main", false), ("remote.origin.mirror", "true", false), ("remote.origin.receivepack", "ls", false),
        ("push.followtags", "true", false), ("push.followTags", "false", true), ("push.recursesubmodules", "on-demand", false), ("remote.pushdefault", "gone", false),
    ] {
        let d = tempfile::tempdir().unwrap();
        let mut s = slot(d.path());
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
