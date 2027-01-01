//! Slot environment placeholders: `{project} {slot} {port} {port:name} {db} {path}`. In commands
//! `{path}`/`{db}` expand to environment variable references (`${SF_PATH}`/`${SF_DB}`); raw in env values.

use crate::api::slugify;
use crate::model::Project;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotEnv {
    /// Slug form of the project name
    pub project: String,
    pub slot: String,
    pub port: u32,
    pub db: String,
    pub path: String,
    /// Named services (name, absolute port); the first is always `app`
    pub services: Vec<(String, u32)>,
}

fn fill(template: &str, project: &str, slot: &str) -> String {
    template.replace("{project}", project).replace("{slot}", slot)
}

/// `None` if the slot is not in the settings.
pub fn slot_env(project: &Project, slot_id: &str) -> Option<SlotEnv> {
    let idx = project.slots.slots.iter().position(|s| s.id == slot_id)?;
    let slug = slugify(&project.name);
    let port = project.slots.port(idx);
    Some(SlotEnv {
        db: fill(&project.slots.db_name, &slug, slot_id),
        port,
        services: project.slots.services().into_iter().map(|(n, o)| (n, port + o as u32)).collect(),
        path: project.slots.slot_path(project, slot_id).to_string_lossy().into_owned(),
        project: slug,
        slot: slot_id.to_string(),
    })
}

/// The service's port; `None` is the main port (`app`), an undefined name gives `None`.
pub fn service_port(e: &SlotEnv, name: Option<&str>) -> Option<u32> {
    let name = name.unwrap_or(crate::workspace::APP_SERVICE);
    e.services.iter().find(|(n, _)| n == name).map(|(_, p)| *p)
}

/// Expands placeholders in a single pass: inserted values are not rescanned (`{port}` text inside the
/// path is not expanded). `{port:name}` is replaced only for defined services; unknown ones stay as is.
pub fn expand(template: &str, e: &SlotEnv) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let value = rest.find('}').and_then(|j| {
            let v = match &rest[1..j] {
                "project" => Some(e.project.clone()),
                "slot" => Some(e.slot.clone()),
                "port" => Some(e.port.to_string()),
                "db" => Some(e.db.clone()),
                "path" => Some(e.path.clone()),
                name => name.strip_prefix("port:").and_then(|n| service_port(e, Some(n))).map(|p| p.to_string()),
            };
            v.map(|v| (v, j))
        });
        match value {
            Some((v, j)) => {
                out.push_str(&v);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Expansion for shell commands (`setup/start/test_command`, cleanup): `{path}` → `${SF_PATH}`,
/// `{db}` → `${SF_DB}` (values are in the environment via `command_env`). The shell does not reinterpret
/// the result of a variable expansion as source: `$(…)`/`;` in the path does not run as a command, and
/// double-quoted use such as `"{path}"` works. Port, slot and project placeholders are validated values,
/// so they are expanded directly.
pub fn expand_command(template: &str, e: &SlotEnv) -> String {
    let refs = SlotEnv { path: "${SF_PATH}".into(), db: "${SF_DB}".into(), ..e.clone() };
    expand(template, &refs)
}

/// `SlotSettings.env` lines (`KEY=value`), expanded. `#` comments and blank lines are skipped.
pub fn env_vars(project: &Project, e: &SlotEnv) -> Vec<(String, String)> {
    project
        .slots
        .env
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_string(), expand(v.trim(), e)))
        })
        .collect()
}

/// Environment of slot commands (`setup/start/test_command`, cleanup): `env_vars` + `SF_PATH` and `SF_DB`
/// (usable in commands as `"$SF_PATH"` / `"$SF_DB"` with no escaping trouble).
pub fn command_env(project: &Project, e: &SlotEnv) -> Vec<(String, String)> {
    let mut v = env_vars(project, e);
    v.push(("SF_PATH".into(), e.path.clone()));
    v.push(("SF_DB".into(), e.db.clone()));
    v
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn project(path: &str) -> Project {
        Project {
            id: "p1".into(),
            name: "Order Service".into(),
            path: path.into(),
            created_at: chrono::Utc::now(),
            git: crate::model::ProjectGit { linked: false, source: None, repos: vec![], scanned_at: None },
            analysis: Default::default(),
            runs: vec![],
            integrations: vec![],
            slots: Default::default(),
            agents: crate::workspace::default_agents(),
            slots_customized: false,
            repo_links: vec![],
            pipeline: Default::default(),
            models_migrated: false,
        }
    }

    #[test]
    fn expand_placeholders() {
        let p = project("/tmp/x");
        let e = slot_env(&p, "b").unwrap();
        assert_eq!(expand("PORT={port} DB={db}", &e), "PORT=5110 DB=order-service_b");
        assert_eq!(e.path, "/tmp/x/.worktrees/b");
        assert!(slot_env(&p, "zz").is_none());
    }

    #[test]
    fn expand_named_ports() {
        let mut p = project("/tmp/x");
        p.slots.services = "web=1".into();
        let e = slot_env(&p, "b").unwrap();
        assert_eq!(expand("A={port} W={port:web} X={port:x}", &e), "A=5110 W=5111 X={port:x}");
        assert_eq!(expand("A={port:app}", &e), "A=5110");
        assert_eq!(service_port(&e, Some("web")), Some(5111));
        assert_eq!(service_port(&e, Some("nope")), None);
        assert_eq!(service_port(&e, None), Some(5110));
    }

    #[test]
    fn expand_is_single_pass() {
        let mut p = project("/tmp/a{port}/x{db}");
        p.slots.services = "web=1".into();
        let e = slot_env(&p, "b").unwrap();
        assert_eq!(expand("{path} {port} {port:web} {nope} {", &e), "/tmp/a{port}/x{db}/.worktrees/b 5110 5111 {nope} {");
        assert_eq!(expand("{db}{slot}{project}", &e), "order-service_bborder-service");
        // a placeholder inside an unvalidated (old) db value is not expanded either
        p.slots.db_name = "d{path}{port}".into();
        let e = slot_env(&p, "b").unwrap();
        assert_eq!(expand("{db}", &e), "d{path}{port}");
    }

    #[test]
    fn expand_command_refers_to_env() {
        let mut p = project("/tmp/x");
        p.slots.services = "web=1".into();
        let e = slot_env(&p, "b").unwrap();
        assert_eq!(
            expand_command("cd \"{path}\" && run {port} {port:web} {db} {slot} {project}", &e),
            "cd \"${SF_PATH}\" && run 5110 5111 ${SF_DB} b order-service"
        );
        // env values are expanded raw
        assert_eq!(expand("{path}", &e), "/tmp/x/.worktrees/b");
    }

    #[test]
    fn command_env_adds_path_and_db() {
        let mut p = project("/tmp/x");
        p.slots.env = "A=1".into();
        let e = slot_env(&p, "a").unwrap();
        let v = command_env(&p, &e);
        assert!(v.contains(&("A".to_string(), "1".to_string())));
        assert!(v.contains(&("SF_PATH".to_string(), "/tmp/x/.worktrees/a".to_string())));
        assert!(v.contains(&("SF_DB".to_string(), "order-service_a".to_string())));
    }

    #[test]
    fn env_lines_parsed() {
        let mut p = project("/tmp/x");
        p.slots.env = "# comment\n\nPORT={port}\nURL=postgres://h/{db}?a=b=c\n  =none\nBROKEN".into();
        let e = slot_env(&p, "a").unwrap();
        let v = env_vars(&p, &e);
        assert_eq!(
            v,
            vec![("PORT".to_string(), "5100".to_string()), ("URL".to_string(), "postgres://h/order-service_a?a=b=c".to_string())]
        );
    }
}
