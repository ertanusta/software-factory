//! Resource monitor: CPU / RAM / disk usage of the system, of Software Factory and of project
//! workspaces (main folder + slot worktrees).
//!
//! A process list is sampled in the background every `INTERVAL`. A process counts toward the workspace
//! its working directory (cwd) is under; child processes whose cwd cannot be read take their parent's
//! workspace. If Docker is used, compose containers are matched by the
//! `com.docker.compose.project.working_dir` label.
//! Folder sizes (`du`) are expensive, so they are computed lazily and cached.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sysinfo::{Disks, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tokio::process::Command;
use tokio::sync::RwLock;

use crate::model::Project;
use crate::store::Store;

const INTERVAL: Duration = Duration::from_secs(3);
const HISTORY: usize = 120;
const DOCKER_EVERY: u32 = 4;
const DU_TTL: Duration = Duration::from_secs(120);
const TOP_N: usize = 5;

#[derive(Debug, Clone)]
struct Proc {
    pid: u32,
    ppid: Option<u32>,
    name: String,
    cwd: Option<PathBuf>,
    /// Percent of a single core (like top; 400 = 4 cores full)
    cpu: f32,
    mem: u64,
}

#[derive(Debug, Clone)]
struct Container {
    name: String,
    workdir: PathBuf,
    cpu: f32,
    mem: u64,
}

#[derive(Debug, Clone, Default)]
struct Snapshot {
    at: Option<DateTime<Utc>>,
    cpu_count: usize,
    sys_cpu: f32,
    mem_used: u64,
    mem_total: u64,
    disks: Vec<(PathBuf, u64, u64)>,
    procs: Vec<Proc>,
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    pub t: i64,
    /// Percent of the machine's total
    pub cpu: f32,
    pub mem: u64,
    pub sys_cpu: f32,
    pub sys_mem: u64,
}

#[derive(Default)]
struct Inner {
    snap: Arc<Snapshot>,
    containers: Vec<Container>,
    docker: bool,
    history: HashMap<String, VecDeque<Point>>,
    du: HashMap<PathBuf, (Instant, Option<u64>)>,
    du_pending: Vec<PathBuf>,
}

#[derive(Clone)]
pub struct Monitor {
    inner: Arc<RwLock<Inner>>,
}

// ---------- response ----------

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub cpu: f32,
    pub mem: u64,
    pub processes: usize,
    pub containers: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopProc {
    pub pid: Option<u32>,
    pub name: String,
    pub cpu: f32,
    pub mem: u64,
    pub container: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceUsage {
    /// "main" or the slot id
    pub id: String,
    pub name: String,
    pub slot: bool,
    pub path: String,
    pub exists: bool,
    pub port: Option<u32>,
    pub usage: Usage,
    /// Bytes; null while being computed
    pub disk: Option<u64>,
    pub top: Vec<TopProc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemUsage {
    pub cpu: f32,
    pub cpu_count: usize,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disk_mount: Option<String>,
    pub disk_used: Option<u64>,
    pub disk_total: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceReport {
    pub sampled_at: Option<DateTime<Utc>>,
    pub interval_ms: u64,
    pub system: SystemUsage,
    /// The Software Factory server and the agents it started
    pub factory: Usage,
    pub project: Usage,
    pub project_disk: Option<u64>,
    pub workspaces: Vec<WorkspaceUsage>,
    pub history: Vec<Point>,
    pub docker: bool,
    /// Root folder of slot worktrees (default if the setting is empty)
    pub worktree_root: String,
}

// ---------- matching ----------

struct Ws {
    id: String,
    name: String,
    slot: bool,
    path: PathBuf,
    port: Option<u32>,
}

fn workspaces(p: &Project) -> Vec<Ws> {
    let mut out = vec![Ws { id: "main".into(), name: p.name.clone(), slot: false, path: PathBuf::from(&p.path), port: None }];
    for (i, s) in p.slots.slots.iter().enumerate() {
        out.push(Ws {
            id: s.id.clone(),
            name: s.name.clone(),
            slot: true,
            path: p.slots.slot_path(p, &s.id),
            port: Some(p.slots.port(i)),
        });
    }
    out
}

/// Workspace with the longest matching prefix (if the worktree root is inside the project, the slot wins)
fn match_ws(ws: &[Ws], path: &Path) -> Option<usize> {
    ws.iter()
        .enumerate()
        .filter(|(_, w)| path.starts_with(&w.path))
        .max_by_key(|(_, w)| w.path.as_os_str().len())
        .map(|(i, _)| i)
}

/// Workspace index for each process; a process whose cwd does not match inherits from its parent
fn assign(procs: &[Proc], ws: &[Ws]) -> HashMap<u32, usize> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let direct: HashMap<u32, usize> =
        procs.iter().filter_map(|p| p.cwd.as_deref().and_then(|c| match_ws(ws, c)).map(|i| (p.pid, i))).collect();
    let mut out = HashMap::new();
    for p in procs {
        // Not counted if its own cwd is known and belongs to no workspace
        if p.cwd.is_some() && !direct.contains_key(&p.pid) {
            continue;
        }
        let mut cur = Some(p.pid);
        for _ in 0..12 {
            let Some(pid) = cur else { break };
            if let Some(i) = direct.get(&pid) {
                out.insert(p.pid, *i);
                break;
            }
            // The chain is cut at a process whose cwd is known but belongs to no workspace
            let Some(node) = by_pid.get(&pid) else { break };
            if pid != p.pid && node.cwd.is_some() {
                break;
            }
            cur = node.ppid;
        }
    }
    out
}

fn descendants_of(procs: &[Proc], root: u32) -> Vec<&Proc> {
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in procs {
        if let Some(pp) = p.ppid {
            children.entry(pp).or_default().push(p);
        }
    }
    let mut out: Vec<&Proc> = procs.iter().filter(|p| p.pid == root).collect();
    let mut i = 0;
    while i < out.len() && out.len() < 5000 {
        if let Some(c) = children.get(&out[i].pid) {
            out.extend(c.iter().copied());
        }
        i += 1;
    }
    out
}

struct Computed {
    per_ws: Vec<(Usage, Vec<TopProc>)>,
    total: Usage,
}

fn compute(snap: &Snapshot, containers: &[Container], ws: &[Ws]) -> Computed {
    let cores = snap.cpu_count.max(1) as f32;
    let mut per_ws: Vec<(Usage, Vec<TopProc>)> = ws.iter().map(|_| (Usage::default(), vec![])).collect();
    let own = std::process::id();
    for (pid, i) in assign(&snap.procs, ws) {
        // The server itself does not count toward project resources (when the SF project manages itself)
        if pid == own {
            continue;
        }
        let Some(p) = snap.procs.iter().find(|p| p.pid == pid) else { continue };
        let (u, top) = &mut per_ws[i];
        u.cpu += p.cpu / cores;
        u.mem += p.mem;
        u.processes += 1;
        top.push(TopProc { pid: Some(p.pid), name: p.name.clone(), cpu: p.cpu / cores, mem: p.mem, container: false });
    }
    for c in containers {
        let Some(i) = match_ws(ws, &c.workdir) else { continue };
        let (u, top) = &mut per_ws[i];
        u.cpu += c.cpu / cores;
        u.mem += c.mem;
        u.containers += 1;
        top.push(TopProc { pid: None, name: c.name.clone(), cpu: c.cpu / cores, mem: c.mem, container: true });
    }
    let mut total = Usage::default();
    for (u, top) in &mut per_ws {
        top.sort_by(|a, b| (b.cpu * 1e9 + b.mem as f32).partial_cmp(&(a.cpu * 1e9 + a.mem as f32)).unwrap_or(std::cmp::Ordering::Equal));
        top.truncate(TOP_N);
        total.cpu += u.cpu;
        total.mem += u.mem;
        total.processes += u.processes;
        total.containers += u.containers;
    }
    Computed { per_ws, total }
}

// ---------- sampling ----------

fn sample(sys: &mut System, disks: &mut Option<(Instant, Disks)>) -> Snapshot {
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory().with_cwd(UpdateKind::Always),
    );
    let procs = sys
        .processes()
        .values()
        .map(|p| Proc {
            pid: p.pid().as_u32(),
            ppid: p.parent().map(|x| x.as_u32()),
            name: p.name().to_string_lossy().into_owned(),
            cwd: p.cwd().map(Path::to_path_buf).filter(|c| c.as_os_str().len() > 1),
            cpu: p.cpu_usage(),
            mem: p.memory(),
        })
        .collect();
    let stale = disks.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(30));
    if stale
        && let Ok(d) = Disks::new_with_refreshed_list() {
            *disks = Some((Instant::now(), d));
        }
    let disk_list = disks
        .as_ref()
        .map(|(_, d)| d.iter().map(|d| (d.mount_point().to_path_buf(), d.total_space(), d.available_space())).collect())
        .unwrap_or_default();
    Snapshot {
        at: Some(Utc::now()),
        cpu_count: sys.cpus().len(),
        sys_cpu: sys.global_cpu_usage(),
        mem_used: sys.used_memory(),
        mem_total: sys.total_memory(),
        disks: disk_list,
        procs,
    }
}

/// "12.5%" → 12.5
fn parse_percent(s: &str) -> f32 {
    s.trim().trim_end_matches('%').parse().unwrap_or(0.0)
}

/// "120.5MiB / 7.6GiB" → 120.5 MiB in bytes
fn parse_mem(s: &str) -> u64 {
    let used = s.split('/').next().unwrap_or("").trim();
    let idx = used.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(used.len());
    let (num, unit) = used.split_at(idx);
    let n: f64 = num.trim().parse().unwrap_or(0.0);
    let mul = match unit.trim() {
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0_f64.powi(4),
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        _ => 1.0,
    };
    (n * mul) as u64
}

async fn run_quiet(cmd: &mut Command, timeout: Duration) -> Option<String> {
    cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// None if Docker is missing or not running
async fn docker_containers() -> Option<Vec<Container>> {
    let ps = run_quiet(
        Command::new("docker").args(["ps", "--format", "{{.ID}}\t{{.Names}}\t{{.Label \"com.docker.compose.project.working_dir\"}}"]),
        Duration::from_secs(5),
    )
    .await?;
    let rows: Vec<(String, String, PathBuf)> = ps
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let (id, name, dir) = (it.next()?, it.next()?, it.next()?);
            (!dir.is_empty()).then(|| (id.to_string(), name.to_string(), PathBuf::from(dir)))
        })
        .collect();
    if rows.is_empty() {
        return Some(vec![]);
    }
    let mut cmd = Command::new("docker");
    cmd.args(["stats", "--no-stream", "--format", "{{.ID}}\t{{.CPUPerc}}\t{{.MemUsage}}"]);
    cmd.args(rows.iter().map(|r| r.0.as_str()));
    let stats = run_quiet(&mut cmd, Duration::from_secs(10)).await.unwrap_or_default();
    let by_id: HashMap<&str, (f32, u64)> = stats
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some((it.next()?, (parse_percent(it.next()?), parse_mem(it.next()?))))
        })
        .collect();
    Some(
        rows.iter()
            .map(|(id, name, dir)| {
                let (cpu, mem) = by_id.iter().find(|(k, _)| id.starts_with(*k) || k.starts_with(id.as_str())).map(|(_, v)| *v).unwrap_or_default();
                Container { name: name.clone(), workdir: dir.clone(), cpu, mem }
            })
            .collect(),
    )
}

async fn du(path: &Path) -> Option<u64> {
    let out = run_quiet(Command::new("du").arg("-sk").arg(path), Duration::from_secs(60)).await?;
    out.split_whitespace().next()?.parse::<u64>().ok().map(|k| k * 1024)
}

impl Monitor {
    pub fn new() -> Self {
        Self { inner: Arc::default() }
    }

    /// Starts the sampler; runs as long as the app is up.
    pub fn spawn(&self, store: Store) {
        let me = self.clone();
        tokio::spawn(async move {
            let sys = match System::new() {
                Ok(s) => Arc::new(Mutex::new(s)),
                Err(e) => {
                    tracing::warn!(error = %e, "could not start the resource monitor");
                    return;
                }
            };
            let disks = Arc::new(Mutex::new(None));
            let mut tick: u32 = 0;
            loop {
                let (s, d) = (sys.clone(), disks.clone());
                let snap = tokio::task::spawn_blocking(move || {
                    let mut sys = s.lock().unwrap_or_else(|e| e.into_inner());
                    let mut disks = d.lock().unwrap_or_else(|e| e.into_inner());
                    sample(&mut sys, &mut disks)
                })
                .await;
                if let Ok(snap) = snap {
                    if tick.is_multiple_of(DOCKER_EVERY) {
                        let found = docker_containers().await;
                        let mut g = me.inner.write().await;
                        g.docker = found.is_some();
                        g.containers = found.unwrap_or_default();
                    }
                    me.record(snap, &store).await;
                }
                tick = tick.wrapping_add(1);
                tokio::time::sleep(INTERVAL).await;
            }
        });
    }

    async fn record(&self, snap: Snapshot, store: &Store) {
        let projects = store.list().await;
        let mut g = self.inner.write().await;
        let t = snap.at.map(|a| a.timestamp_millis()).unwrap_or_default();
        for p in &projects {
            let ws = workspaces(p);
            let c = compute(&snap, &g.containers, &ws);
            let h = g.history.entry(p.id.clone()).or_default();
            h.push_back(Point { t, cpu: c.total.cpu, mem: c.total.mem, sys_cpu: snap.sys_cpu, sys_mem: snap.mem_used });
            while h.len() > HISTORY {
                h.pop_front();
            }
        }
        g.history.retain(|id, _| projects.iter().any(|p| &p.id == id));
        g.snap = Arc::new(snap);
    }

    /// Folder size: returned if cached; if missing or stale, computed in the background.
    async fn disk_of(&self, path: &Path) -> Option<u64> {
        let (cached, start) = {
            let g = self.inner.read().await;
            match g.du.get(path) {
                Some((at, v)) if at.elapsed() < DU_TTL => (*v, false),
                Some((_, v)) => (*v, !g.du_pending.iter().any(|x| x == path)),
                None => (None, !g.du_pending.iter().any(|x| x == path)),
            }
        };
        if start && path.is_dir() {
            self.inner.write().await.du_pending.push(path.to_path_buf());
            let me = self.clone();
            let p = path.to_path_buf();
            tokio::spawn(async move {
                let size = du(&p).await;
                let mut g = me.inner.write().await;
                g.du.insert(p.clone(), (Instant::now(), size));
                g.du_pending.retain(|x| x != &p);
            });
        }
        cached
    }

    pub async fn report(&self, p: &Project) -> ResourceReport {
        let (snap, containers, docker, history) = {
            let g = self.inner.read().await;
            (g.snap.clone(), g.containers.clone(), g.docker, g.history.get(&p.id).map(|h| h.iter().copied().collect()).unwrap_or_default())
        };
        let ws = workspaces(p);
        let c = compute(&snap, &containers, &ws);

        let cores = snap.cpu_count.max(1) as f32;
        let own = descendants_of(&snap.procs, std::process::id());
        let factory = Usage {
            cpu: own.iter().map(|p| p.cpu).sum::<f32>() / cores,
            mem: own.iter().map(|p| p.mem).sum(),
            processes: own.len(),
            containers: 0,
        };

        let disk = snap
            .disks
            .iter()
            .filter(|(m, _, _)| Path::new(&p.path).starts_with(m))
            .max_by_key(|(m, _, _)| m.as_os_str().len());

        let mut out = vec![];
        let mut project_disk = Some(0u64);
        for (w, (usage, top)) in ws.iter().zip(c.per_ws) {
            let exists = w.path.is_dir();
            let size = if exists { self.disk_of(&w.path).await } else { Some(0) };
            project_disk = project_disk.zip(size).map(|(a, b)| a + b);
            out.push(WorkspaceUsage {
                id: w.id.clone(),
                name: w.name.clone(),
                slot: w.slot,
                path: w.path.to_string_lossy().into_owned(),
                exists,
                port: w.port,
                usage,
                disk: size,
                top,
            });
        }

        ResourceReport {
            sampled_at: snap.at,
            interval_ms: INTERVAL.as_millis() as u64,
            system: SystemUsage {
                cpu: snap.sys_cpu,
                cpu_count: snap.cpu_count,
                mem_used: snap.mem_used,
                mem_total: snap.mem_total,
                disk_mount: disk.map(|d| d.0.to_string_lossy().into_owned()),
                disk_used: disk.map(|d| d.1.saturating_sub(d.2)),
                disk_total: disk.map(|d| d.1),
            },
            factory,
            project: c.total,
            project_disk,
            workspaces: out,
            history,
            docker,
            worktree_root: p.slots.root(p).to_string_lossy().into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, ppid: Option<u32>, cwd: Option<&str>) -> Proc {
        Proc { pid, ppid, name: format!("p{pid}"), cwd: cwd.map(PathBuf::from), cpu: 10.0, mem: 100 }
    }

    fn ws() -> Vec<Ws> {
        vec![
            Ws { id: "main".into(), name: "m".into(), slot: false, path: "/p".into(), port: None },
            Ws { id: "a".into(), name: "a".into(), slot: true, path: "/p/.wt/a".into(), port: Some(1) },
        ]
    }

    #[test]
    fn assigns_by_cwd_and_parent() {
        let procs = vec![
            proc(1, None, Some("/")),
            proc(2, Some(1), Some("/p/web")),
            proc(3, Some(2), None),               // cwd unreadable → parent (main)
            proc(4, Some(1), Some("/p/.wt/a/x")), // longest prefix: slot a
            proc(5, Some(4), Some("/tmp")),       // own cwd is outside → not counted
            proc(6, Some(1), Some("/px")),        // "/p" prefix but not the folder
        ];
        let m = assign(&procs, &ws());
        assert_eq!(m.get(&2), Some(&0));
        assert_eq!(m.get(&3), Some(&0));
        assert_eq!(m.get(&4), Some(&1));
        assert_eq!(m.get(&5), None);
        assert_eq!(m.get(&6), None);
        assert_eq!(m.get(&1), None);
    }

    #[test]
    fn compute_normalizes_cpu_and_adds_containers() {
        let snap = Snapshot { cpu_count: 4, procs: vec![proc(2, None, Some("/p"))], ..Default::default() };
        let c = compute(&snap, &[Container { name: "db".into(), workdir: "/p/.wt/a".into(), cpu: 40.0, mem: 1000 }], &ws());
        assert_eq!(c.per_ws[0].0.processes, 1);
        assert!((c.per_ws[0].0.cpu - 2.5).abs() < 1e-3);
        assert_eq!(c.per_ws[1].0.containers, 1);
        assert_eq!(c.total.mem, 1100);
    }

    #[test]
    fn docker_parsing() {
        assert_eq!(parse_percent("12.5%"), 12.5);
        assert_eq!(parse_mem("1.5GiB / 7.6GiB"), 1_610_612_736);
        assert_eq!(parse_mem("512KiB / 1GiB"), 524_288);
        assert_eq!(parse_mem("--"), 0);
    }
}
