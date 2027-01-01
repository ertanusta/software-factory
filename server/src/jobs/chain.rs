//! User defined chain: node model, validation (including the cycle rule) and target resolution.
//! The chain lives in `PipelineSettings.chain`; while the job is in `Stage::Chain`, `Job.chain_node` is
//! the current node.

use serde::{Deserialize, Serialize};

use crate::workspace::{EFFORTS, valid_model_name};

/// Maximum number of nodes in a chain
pub const MAX_CHAIN_NODES: usize = 20;
const MAX_PROMPT_CHARS: usize = 20_000;
const MAX_COMMAND_CHARS: usize = 2000;
const MAX_ALLOWED: usize = 20;
const MAX_ALLOWED_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChainNode {
    pub id: String,
    pub name: String,
    pub kind: NodeKind,
    pub on_pass: Target,
    pub on_fail: Target,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum NodeKind {
    Prompt {
        prompt: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        allowed_commands: Vec<String>,
    },
    Script {
        command: String,
        timeout_minutes: u32,
    },
    Merge {
        #[serde(default)]
        target_branch: String,
        push: bool,
    },
    /// Open PR: the branch is pushed and a PR is opened with the repo connection's API (an existing one is
    /// used if there is one)
    #[serde(rename = "openPr")]
    OpenPr {
        #[serde(default)]
        target_branch: String,
        #[serde(default)]
        draft: bool,
    },
    /// Wait: no slot; the source is read periodically and "value → target" rules move the job on
    Wait {
        source: WaitSource,
        rules: Vec<WaitRule>,
        #[serde(default)]
        timeout_hours: Option<u32>,
    },
    /// A type this version does not know (e.g. a node from a later version): kept raw and written back
    /// unchanged, so loading does not break
    #[serde(untagged)]
    Unsupported(serde_json::Value),
}

/// Source read by a Wait node
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WaitSource {
    /// Combined state of the job's PRs
    PrState,
    /// Status name of the job's linked external record
    ExternalIssueStatus,
}

/// "value → target" rule (the value is matched case-insensitively)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaitRule {
    pub value: String,
    pub target: Target,
}

/// Values of the `PrState` source
pub const PR_STATES: [&str; 5] = ["open", "approved", "changes_requested", "merged", "closed"];
const MAX_WAIT_RULES: usize = 10;

impl NodeKind {
    /// Whether the node needs a slot while it runs (all except Wait)
    #[allow(dead_code)]
    pub fn needs_slot(&self) -> bool {
        !self.pauses()
    }

    /// Whether the node pauses to wait for an external state (Wait only)
    pub fn pauses(&self) -> bool {
        matches!(self, NodeKind::Wait { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// Next node in the list (Done if this is the last one)
    Next,
    Node { id: String },
    Development,
    Done,
    Stop,
    /// A target this version does not know: kept raw; acts like Stop at run time
    #[serde(untagged)]
    Unsupported(serde_json::Value),
}

/// Resolved target
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Node(String),
    Development,
    Done,
    Stop,
}

pub fn node<'a>(chain: &'a [ChainNode], id: &str) -> Option<&'a ChainNode> {
    chain.iter().find(|n| n.id == id)
}

/// Resolves target `t` from node `from`. A node target that is not in the chain becomes `Stop`.
pub fn resolve(chain: &[ChainNode], from: &str, t: &Target) -> Resolved {
    match t {
        Target::Next => {
            let i = chain.iter().position(|n| n.id == from);
            match i.and_then(|i| chain.get(i + 1)) {
                Some(n) => Resolved::Node(n.id.clone()),
                None => Resolved::Done,
            }
        }
        Target::Node { id } if node(chain, id).is_some() => Resolved::Node(id.clone()),
        Target::Node { .. } => Resolved::Stop,
        Target::Development => Resolved::Development,
        Target::Done => Resolved::Done,
        Target::Stop | Target::Unsupported(_) => Resolved::Stop,
    }
}

fn valid_id(id: &str) -> bool {
    (1..=40).contains(&id.len()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn valid_branch(b: &str) -> bool {
    b.is_empty()
        || ((1..=100).contains(&b.len())
            && b.chars().all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
            && !b.starts_with('-')
            && !b.contains(".."))
}

/// Validates and normalizes the chain (name/command trim, allowed command prefixes).
pub fn validate(chain: &mut [ChainNode]) -> Result<(), String> {
    if chain.len() > MAX_CHAIN_NODES {
        return Err(tr!("Zincirde en fazla {MAX_CHAIN_NODES} düğüm olabilir", "A chain can have at most {MAX_CHAIN_NODES} nodes"));
    }
    let ids: Vec<String> = chain.iter().map(|n| n.id.clone()).collect();
    for (i, n) in chain.iter_mut().enumerate() {
        n.name = n.name.trim().to_string();
        let name = n.name.clone();
        if !valid_id(&n.id) {
            let id = &n.id;
            return Err(tr!("Geçersiz düğüm kimliği: '{id}'", "Invalid node id: '{id}'"));
        }
        if ids[..i].contains(&n.id) {
            let id = &n.id;
            return Err(tr!("Düğüm kimliği tekrarlanıyor: '{id}'", "Duplicate node id: '{id}'"));
        }
        let err = |tr_msg: String| Err(tr!("'{name}' düğümü: {tr_msg}", "Node '{name}': {tr_msg}"));
        let self_id = n.id.clone();
        if name.is_empty() || name.chars().count() > 60 {
            return err(tr!("ad 1–60 karakter olmalı", "name must be 1–60 characters"));
        }
        match &mut n.kind {
            NodeKind::Unsupported(_) => return err(tr!("bu düğüm türü bu sürümde desteklenmiyor", "this node type is not supported in this version")),
            NodeKind::Prompt { prompt, model, effort, allowed_commands } => {
                if prompt.trim().is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
                    return err(tr!("prompt boş olamaz (en fazla 20000 karakter)", "prompt must not be empty (at most 20000 characters)"));
                }
                let cmds: Vec<String> = allowed_commands
                    .iter()
                    .map(|c| c.trim().trim_end_matches(":*").trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect();
                if cmds.len() > MAX_ALLOWED {
                    return err(tr!("en fazla 20 izinli komut", "at most 20 allowed commands"));
                }
                if let Some(bad) = cmds
                    .iter()
                    .find(|c| c.chars().count() > MAX_ALLOWED_CHARS || c.contains(['\n', '\r', '(', ')', ',', '"', '\'', '*']))
                {
                    return err(tr!("geçersiz izinli komut: {bad}", "invalid allowed command: {bad}"));
                }
                *allowed_commands = cmds;
                if let Some(m) = model {
                    *m = m.trim().to_string();
                    if m.is_empty() {
                        *model = None;
                    } else if !valid_model_name(m) {
                        return err(tr!("geçersiz model adı: {m}", "invalid model name: {m}"));
                    }
                }
                if let Some(e) = effort {
                    if e.is_empty() {
                        *effort = None;
                    } else if !EFFORTS.contains(&e.as_str()) {
                        return err(tr!("geçersiz effort: {e}", "invalid effort: {e}"));
                    }
                }
            }
            NodeKind::Script { command, timeout_minutes } => {
                *command = command.trim().to_string();
                if command.is_empty() || command.chars().count() > MAX_COMMAND_CHARS {
                    return err(tr!("komut boş olamaz (en fazla 2000 karakter)", "command must not be empty (at most 2000 characters)"));
                }
                if !(1..=120).contains(timeout_minutes) {
                    return err(tr!("zaman aşımı 1–120 dakika olmalı", "timeout must be 1–120 minutes"));
                }
            }
            NodeKind::Merge { target_branch, .. } | NodeKind::OpenPr { target_branch, .. } => {
                *target_branch = target_branch.trim().to_string();
                if !valid_branch(target_branch) {
                    return err(tr!("geçersiz hedef dal: '{target_branch}'", "invalid target branch: '{target_branch}'"));
                }
            }
            NodeKind::Wait { source, rules, timeout_hours } => {
                if rules.is_empty() || rules.len() > MAX_WAIT_RULES {
                    return err(tr!("en az bir, en fazla 10 kural", "at least one and at most 10 rules"));
                }
                let mut seen: Vec<String> = vec![];
                for r in rules.iter_mut() {
                    r.value = r.value.trim().to_string();
                    if r.value.is_empty() || r.value.chars().count() > 100 {
                        return err(tr!("kural değeri 1–100 karakter olmalı", "rule value must be 1–100 characters"));
                    }
                    if *source == WaitSource::PrState {
                        let v = r.value.to_lowercase();
                        if !PR_STATES.contains(&v.as_str()) {
                            let v = &r.value;
                            return err(tr!(
                                "geçersiz PR durumu: '{v}' (open, approved, changes_requested, merged, closed)",
                                "invalid PR state: '{v}' (open, approved, changes_requested, merged, closed)"
                            ));
                        }
                        r.value = v;
                    }
                    let low = r.value.to_lowercase();
                    if seen.contains(&low) {
                        let v = &r.value;
                        return err(tr!("'{v}' değeri iki kez yazılmış", "value '{v}' appears twice"));
                    }
                    seen.push(low);
                    match &r.target {
                        Target::Unsupported(_) => return err(tr!("bu hedef türü bu sürümde desteklenmiyor", "this target type is not supported in this version")),
                        Target::Node { id } if !ids.contains(id) => return err(tr!("hedef düğüm bulunamadı: '{id}'", "target node not found: '{id}'")),
                        // Wait needs no rule to stay on itself (an unmatched value already keeps it waiting)
                        Target::Node { id } if *id == self_id => return err(tr!("kural Bekle düğümünün kendisini hedefleyemez", "a rule cannot target its own Wait node")),
                        _ => {}
                    }
                }
                if timeout_hours.is_some_and(|h| !(1..=720).contains(&h)) {
                    return err(tr!("zaman aşımı 1–720 saat olmalı", "timeout must be 1–720 hours"));
                }
                // Wait has no "passed" exit (it has mapping rules)
                n.on_pass = Target::Next;
            }
        }
        if n.on_pass == Target::Development {
            return err(tr!("'geçti' çıkışı Geliştirme olamaz", "the pass exit cannot be Development"));
        }
        for t in [&n.on_pass, &n.on_fail] {
            if let Target::Unsupported(_) = t {
                return err(tr!("bu hedef türü bu sürümde desteklenmiyor", "this target type is not supported in this version"));
            }
            if let Target::Node { id } = t
                && !ids.contains(id)
            {
                return err(tr!("hedef düğüm bulunamadı: '{id}'", "target node not found: '{id}'"));
            }
        }
    }
    if let Some(cycle) = find_cycle(chain) {
        let path = cycle.iter().map(|i| format!("'{}'", chain[*i].name)).collect::<Vec<_>>().join(" → ");
        return Err(tr!(
            "Zincirde döngü var ({path}); döngüler yalnız bir Bekle düğümü üzerinden kurulabilir",
            "The chain has a cycle ({path}); cycles are only allowed through a Wait node"
        ));
    }
    Ok(())
}

/// Edges of node i (`Next` and `Node(id)` targets), as indices
fn edges(chain: &[ChainNode], i: usize) -> Vec<usize> {
    let n = &chain[i];
    [&n.on_pass, &n.on_fail]
        .into_iter()
        .filter_map(|t| match t {
            Target::Next => (i + 1 < chain.len()).then_some(i + 1),
            Target::Node { id } => chain.iter().position(|m| &m.id == id),
            _ => None,
        })
        .collect()
}

/// If there is a cycle made only of non-pausing nodes, returns its path (first node repeated at the end).
fn find_cycle(chain: &[ChainNode]) -> Option<Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum C {
        White,
        Gray,
        Black,
    }
    fn dfs(chain: &[ChainNode], i: usize, color: &mut [C], stack: &mut Vec<usize>) -> Option<Vec<usize>> {
        color[i] = C::Gray;
        stack.push(i);
        for j in edges(chain, i) {
            if chain[j].kind.pauses() {
                continue;
            }
            match color[j] {
                C::Gray => {
                    let start = stack.iter().position(|&k| k == j).unwrap_or(0);
                    let mut path = stack[start..].to_vec();
                    path.push(j);
                    return Some(path);
                }
                C::White => {
                    if let Some(p) = dfs(chain, j, color, stack) {
                        return Some(p);
                    }
                }
                C::Black => {}
            }
        }
        stack.pop();
        color[i] = C::Black;
        None
    }
    let mut color = vec![C::White; chain.len()];
    for i in 0..chain.len() {
        if color[i] == C::White && !chain[i].kind.pauses() {
            let mut stack = vec![];
            if let Some(p) = dfs(chain, i, &mut color, &mut stack) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn script(id: &str, cmd: &str) -> ChainNode {
        ChainNode {
            id: id.into(),
            name: format!("{id} name"),
            kind: NodeKind::Script { command: cmd.into(), timeout_minutes: 10 },
            on_pass: Target::Next,
            on_fail: Target::Development,
        }
    }

    fn prompt(id: &str) -> ChainNode {
        ChainNode {
            id: id.into(),
            name: format!("{id} name"),
            kind: NodeKind::Prompt { prompt: "Write the changelog".into(), model: None, effort: None, allowed_commands: vec![] },
            on_pass: Target::Next,
            on_fail: Target::Development,
        }
    }

    fn merge(id: &str) -> ChainNode {
        ChainNode {
            id: id.into(),
            name: format!("{id} name"),
            kind: NodeKind::Merge { target_branch: String::new(), push: true },
            on_pass: Target::Next,
            on_fail: Target::Stop,
        }
    }

    fn node_target(id: &str) -> Target {
        Target::Node { id: id.into() }
    }

    fn three() -> Vec<ChainNode> {
        vec![merge("m"), script("s", "echo hi"), prompt("p")]
    }

    #[test]
    fn serde_roundtrip_and_shape() {
        let mut c = three();
        c[1].on_fail = node_target("a");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v[1]["kind"]["type"], "script");
        assert_eq!(v[1]["kind"]["timeoutMinutes"], 10);
        assert_eq!(v[1]["onPass"], serde_json::json!({"kind": "next"}));
        assert_eq!(v[1]["onFail"], serde_json::json!({"kind": "node", "id": "a"}));
        assert_eq!(v[0]["kind"]["targetBranch"], "");
        assert_eq!(v[2]["kind"]["allowedCommands"], serde_json::json!([]));
        let back: Vec<ChainNode> = serde_json::from_value(v).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn unknown_kind_loads_as_unsupported() {
        let n: ChainNode = serde_json::from_str(
            r#"{"id":"x","name":"D","kind":{"type":"deploy","targetBranch":"main"},"onPass":{"kind":"next"},"onFail":{"kind":"stop"}}"#,
        )
        .unwrap();
        assert!(matches!(n.kind, NodeKind::Unsupported(_)));
        assert!(validate(&mut [n.clone()]).is_err());
        // written back unchanged, no fields lost
        let v = serde_json::to_value(&n).unwrap();
        assert_eq!(v["kind"], serde_json::json!({"type": "deploy", "targetBranch": "main"}));
    }

    #[test]
    fn plan1_open_pr_record_loads_as_open_pr() {
        let n: ChainNode = serde_json::from_str(
            r#"{"id":"x","name":"PR","kind":{"type":"openPr","targetBranch":"main"},"onPass":{"kind":"next"},"onFail":{"kind":"stop"}}"#,
        )
        .unwrap();
        assert_eq!(n.kind, NodeKind::OpenPr { target_branch: "main".into(), draft: false });
        assert_eq!(serde_json::to_value(&n).unwrap()["kind"]["type"], "openPr");
    }

    fn wait(id: &str, source: WaitSource, rules: &[(&str, Target)]) -> ChainNode {
        ChainNode {
            id: id.into(),
            name: format!("{id} name"),
            kind: NodeKind::Wait { source, rules: rules.iter().map(|(v, t)| WaitRule { value: v.to_string(), target: t.clone() }).collect(), timeout_hours: None },
            on_pass: Target::Next,
            on_fail: Target::Stop,
        }
    }

    #[test]
    fn wait_serde_shape() {
        let raw = serde_json::json!({"type":"wait","source":"prState","rules":[{"value":"approved","target":{"kind":"next"}}],"timeoutHours":48});
        let k: NodeKind = serde_json::from_value(raw.clone()).unwrap();
        assert!(matches!(&k, NodeKind::Wait { source: WaitSource::PrState, timeout_hours: Some(48), .. }));
        assert_eq!(serde_json::to_value(&k).unwrap(), raw);
        let k: NodeKind = serde_json::from_value(serde_json::json!({"type":"wait","source":"ciStatus","rules":[]})).unwrap();
        assert!(matches!(k, NodeKind::Unsupported(_)));
    }

    #[test]
    fn validate_wait_rules() {
        let pr = WaitSource::PrState;
        let bad: Vec<Vec<ChainNode>> = vec![
            vec![wait("w", pr, &[])],
            vec![wait("w", pr, &(0..11).map(|i| (["open", "approved", "merged", "closed", "changes_requested"][i % 5], Target::Next)).collect::<Vec<_>>())],
            vec![wait("w", pr, &[("approve", Target::Next)])],
            vec![wait("w", pr, &[("Approved", Target::Next), ("approved", Target::Done)])],
            vec![wait("w", pr, &[("approved", node_target("zzz"))])],
            vec![wait("w", pr, &[("open", node_target("w"))])],
            vec![wait("w", pr, &[("approved", Target::Unsupported(serde_json::json!({"kind": "x"})))])],
            vec![ChainNode { kind: NodeKind::OpenPr { target_branch: "a..b".into(), draft: false }, ..script("o", "x") }],
        ];
        for (i, mut c) in bad.into_iter().enumerate() {
            assert!(validate(&mut c).is_err(), "case {i}");
        }
        for h in [0, 721] {
            let mut c = vec![wait("w", pr, &[("approved", Target::Next)])];
            if let NodeKind::Wait { timeout_hours, .. } = &mut c[0].kind {
                *timeout_hours = Some(h);
            }
            assert!(validate(&mut c).is_err(), "timeout {h}");
        }
        let mut c = vec![wait("w", WaitSource::ExternalIssueStatus, &[("Test Approved", Target::Done)])];
        assert!(validate(&mut c).is_ok());
        let mut c = vec![wait("w", pr, &[("APPROVED", Target::Next)])];
        c[0].on_pass = Target::Development;
        validate(&mut c).unwrap();
        assert_eq!(c[0].on_pass, Target::Next);
        match &c[0].kind {
            NodeKind::Wait { rules, .. } => assert_eq!(rules[0].value, "approved"),
            _ => unreachable!(),
        }
    }

    #[test]
    fn cycle_through_wait_is_allowed() {
        let pr = ChainNode { kind: NodeKind::OpenPr { target_branch: String::new(), draft: false }, ..script("pr", "x") };
        let w = wait("w", WaitSource::PrState, &[("changes_requested", Target::Development), ("closed", node_target("pr"))]);
        let mut c = vec![pr, w];
        assert!(validate(&mut c).is_ok());
        let mut c = vec![script("a", "x"), script("b", "x")];
        c[0].on_pass = node_target("b");
        c[1].on_pass = node_target("a");
        assert!(validate(&mut c).is_err());
    }

    #[test]
    fn pauses_and_slots() {
        let w = wait("w", WaitSource::PrState, &[("approved", Target::Next)]).kind;
        assert!(w.pauses() && !w.needs_slot());
        assert!(NodeKind::OpenPr { target_branch: String::new(), draft: false }.needs_slot());
    }

    #[test]
    fn unknown_target_round_trips_and_stops() {
        let raw = r#"{"id":"x","name":"X","kind":{"type":"script","command":"true","timeoutMinutes":1},"onPass":{"kind":"approval","who":"me"},"onFail":{"kind":"stop"}}"#;
        let n: ChainNode = serde_json::from_str(raw).unwrap();
        assert!(matches!(n.on_pass, Target::Unsupported(_)));
        assert_eq!(serde_json::to_value(&n).unwrap()["onPass"], serde_json::json!({"kind": "approval", "who": "me"}));
        assert!(validate(&mut [n.clone()]).is_err());
        assert_eq!(resolve(std::slice::from_ref(&n), "x", &n.on_pass), Resolved::Stop);
        // all of the settings still load
        let p: crate::jobs::model::PipelineSettings = serde_json::from_str(&format!(r#"{{"chain":[{raw}]}}"#)).unwrap();
        assert_eq!(p.chain.len(), 1);
    }

    #[test]
    fn validate_rules() {
        let mut ok = three();
        assert!(validate(&mut ok).is_ok());

        let bad: Vec<fn(&mut Vec<ChainNode>)> = vec![
            |c| c[1].id = "m".into(),
            |c| c[1].id = "A b".into(),
            |c| c[1].name = "  ".into(),
            |c| c[1].name = "x".repeat(61),
            |c| {
                if let NodeKind::Prompt { prompt, .. } = &mut c[2].kind {
                    *prompt = " ".into()
                }
            },
            |c| {
                while c.len() < 21 {
                    let id = format!("n{}", c.len());
                    c.push(script(&id, "true"));
                }
            },
            |c| c[1].kind = NodeKind::Script { command: "x".into(), timeout_minutes: 0 },
            |c| c[1].kind = NodeKind::Script { command: "x".into(), timeout_minutes: 121 },
            |c| c[0].kind = NodeKind::Merge { target_branch: "-x".into(), push: true },
            |c| c[0].kind = NodeKind::Merge { target_branch: "a..b".into(), push: true },
            |c| c[0].kind = NodeKind::Merge { target_branch: "a b".into(), push: true },
            |c| c[0].on_fail = node_target("zzz"),
            |c| c[0].on_pass = Target::Development,
        ];
        for (i, f) in bad.iter().enumerate() {
            let mut c = three();
            f(&mut c);
            assert!(validate(&mut c).is_err(), "case {i}");
        }

        let mut c = three();
        c[2].kind = NodeKind::Prompt { prompt: "x".into(), model: None, effort: None, allowed_commands: vec!["  make deploy:* ".into(), "".into()] };
        validate(&mut c).unwrap();
        match &c[2].kind {
            NodeKind::Prompt { allowed_commands, .. } => assert_eq!(allowed_commands, &vec!["make deploy".to_string()]),
            _ => unreachable!(),
        }
    }

    #[test]
    fn cycles_are_rejected() {
        let mut c = vec![script("a", "x")];
        c[0].on_fail = node_target("a");
        assert!(validate(&mut c).unwrap_err().contains("a name"));

        let mut c = vec![script("a", "x"), script("b", "x")];
        c[1].on_pass = node_target("a");
        let e = validate(&mut c).unwrap_err();
        assert!(e.contains("a name") && e.contains("b name"), "{e}");

        let mut c = vec![script("a", "x"), script("b", "x"), script("c", "x")];
        c[0].on_fail = node_target("c");
        c[2].on_pass = node_target("a");
        let e = validate(&mut c).unwrap_err();
        assert!(e.contains("a name") && e.contains("c name"), "{e}");

        let mut c = vec![script("a", "x"), script("b", "x"), script("c", "x")];
        c[0].on_pass = node_target("c");
        assert!(validate(&mut c).is_ok());
        let mut c = vec![script("a", "x"), script("b", "x"), script("c", "x")];
        assert!(validate(&mut c).is_ok());
    }

    #[test]
    fn resolve_targets() {
        let c = vec![script("a", "x"), script("b", "x")];
        assert_eq!(resolve(&c, "a", &Target::Next), Resolved::Node("b".into()));
        assert_eq!(resolve(&c, "b", &Target::Next), Resolved::Done);
        assert_eq!(resolve(&c, "a", &node_target("zzz")), Resolved::Stop);
        assert_eq!(resolve(&c, "a", &node_target("b")), Resolved::Node("b".into()));
        assert_eq!(resolve(&c, "a", &Target::Development), Resolved::Development);
        assert_eq!(resolve(&c, "a", &Target::Done), Resolved::Done);
        assert_eq!(resolve(&c, "a", &Target::Stop), Resolved::Stop);
    }
}
