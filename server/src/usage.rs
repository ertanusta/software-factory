//! Claude usage limits. Claude Code reports how full the limits are while an agent runs; the last report is
//! shown in the UI and kept in `<data_dir>/usage.json`, together with the moment a full limit resets, so that
//! both survive a restart.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

/// A window whose reset time is unknown counts for this long after the report
const UNKNOWN_RESET: Duration = Duration::hours(1);
/// Longest limit is weekly; a later reset time in the file is not believed
const MAX_LIMIT: Duration = Duration::days(8);
/// The windows that hold back new jobs
const MAIN_WINDOWS: [&str; 2] = ["five_hour", "seven_day"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    /// 0–1
    pub utilization: f64,
    #[serde(default)]
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    /// Time of the last report
    pub at: Option<DateTime<Utc>>,
    /// `five_hour`, `seven_day` …
    pub windows: BTreeMap<String, Window>,
    /// A limit is full until this moment
    pub limited_until: Option<DateTime<Utc>>,
}

impl Usage {
    /// Without the windows that have reset since the report
    fn current(&self, now: DateTime<Utc>) -> Usage {
        let mut u = self.clone();
        let fallback = self.at.map(|a| a + UNKNOWN_RESET);
        u.windows.retain(|_, w| w.resets_at.or(fallback).is_some_and(|t| t > now));
        u.limited_until = u.limited_until.filter(|t| *t > now && *t < now + MAX_LIMIT);
        u
    }

    /// Latest reset among the main windows that are at least `percent` full
    fn over(&self, percent: u8, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let u = self.current(now);
        MAIN_WINDOWS
            .iter()
            .filter_map(|k| u.windows.get(*k))
            .filter(|w| (w.utilization * 100.0).round() >= percent as f64)
            .filter_map(|w| w.resets_at.or(u.at.map(|a| a + UNKNOWN_RESET)))
            .max()
    }
}

/// Windows in a `rate_limit_event`; older Claude Code versions report only the one closest to its limit
fn windows_of(ev: &Value) -> BTreeMap<String, Window> {
    let window = |v: &Value| {
        let utilization = v.get("utilization")?.as_f64().filter(|u| u.is_finite())?.clamp(0.0, 1.0);
        let resets_at = v.get("resetsAt").and_then(Value::as_i64).and_then(|t| DateTime::from_timestamp(t, 0));
        Some(Window { utilization, resets_at })
    };
    let Some(info) = ev.get("rate_limit_info") else { return BTreeMap::new() };
    if let Some(all) = info.get("unifiedWindows").and_then(Value::as_object) {
        return all.iter().filter_map(|(k, v)| Some((k.clone(), window(v)?))).collect();
    }
    let kind = info.get("rateLimitType").and_then(Value::as_str);
    kind.and_then(|k| Some((k.to_string(), window(info)?))).into_iter().collect()
}

#[derive(Clone)]
pub struct UsageStore {
    file: PathBuf,
    inner: Arc<Mutex<Usage>>,
    pub events: broadcast::Sender<Usage>,
}

impl UsageStore {
    pub fn load(data_dir: &Path) -> Self {
        let file = data_dir.join("usage.json");
        let usage = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { file, inner: Arc::new(Mutex::new(usage)), events: broadcast::channel(16).0 }
    }

    pub fn current(&self) -> Usage {
        self.inner.lock().unwrap().current(Utc::now())
    }

    /// If usage is at `percent` or more: when it goes down again. 0 never holds.
    pub fn hold_until(&self, percent: u8) -> Option<DateTime<Utc>> {
        (percent > 0).then(|| self.inner.lock().unwrap().over(percent, Utc::now())).flatten()
    }

    /// Takes the windows from a `rate_limit_event` of an agent
    pub fn record(&self, ev: &Value) {
        let new = windows_of(ev);
        if new.is_empty() {
            return;
        }
        self.change(|u| {
            u.windows.extend(new);
            u.at = Some(Utc::now());
        });
    }

    pub fn set_limit(&self, until: Option<DateTime<Utc>>) {
        self.change(|u| u.limited_until = until);
    }

    fn change(&self, f: impl FnOnce(&mut Usage)) {
        // Written under the lock: the file is small and the order of writes must hold
        let mut g = self.inner.lock().unwrap();
        f(&mut g);
        let tmp = self.file.with_extension("json.tmp");
        let res = serde_json::to_vec_pretty(&*g).map_err(std::io::Error::from).and_then(|b| std::fs::write(&tmp, b)).and_then(|()| std::fs::rename(&tmp, &self.file));
        if let Err(e) = res {
            tracing::warn!("could not save usage: {e}");
        }
        let _ = self.events.send(g.current(Utc::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(five: f64, week: f64) -> Value {
        let at = |h: i64| (Utc::now() + Duration::hours(h)).timestamp();
        json!({"type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "rateLimitType": "seven_day", "utilization": week, "resetsAt": at(48),
            "unifiedWindows": {
                "five_hour": {"utilization": five, "resetsAt": at(3), "status": "allowed"},
                "seven_day": {"utilization": week, "resetsAt": at(48), "status": "allowed_warning"},
            },
        }})
    }

    #[test]
    fn reads_all_windows_or_the_single_one() {
        let w = windows_of(&event(0.03, 0.8));
        assert_eq!(w.keys().collect::<Vec<_>>(), ["five_hour", "seven_day"]);
        assert_eq!(w["seven_day"].utilization, 0.8);
        let old = json!({"rate_limit_info": {"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.5}});
        assert_eq!(windows_of(&old)["five_hour"], Window { utilization: 0.5, resets_at: None });
        // No rate reported: nothing is known
        assert!(windows_of(&json!({"rate_limit_info": {"status": "allowed", "rateLimitType": "five_hour"}})).is_empty());
        assert!(windows_of(&json!({})).is_empty());
    }

    #[test]
    fn holds_until_the_full_window_resets() {
        let d = tempfile::tempdir().unwrap();
        let s = UsageStore::load(d.path());
        assert!(s.hold_until(80).is_none(), "nothing known");
        s.record(&event(0.9, 0.8));
        assert!(s.hold_until(0).is_none(), "off");
        assert!(s.hold_until(95).is_none());
        // Both are over 80: the later reset counts; only the 5-hour one is over 85
        assert!(s.hold_until(80).unwrap() > Utc::now() + Duration::hours(47));
        assert!(s.hold_until(85).unwrap() < Utc::now() + Duration::hours(4));
    }

    #[test]
    fn past_windows_and_limits_are_dropped_after_a_reload() {
        let d = tempfile::tempdir().unwrap();
        let s = UsageStore::load(d.path());
        s.record(&event(0.9, 0.8));
        let until = Utc::now() + Duration::hours(2);
        s.set_limit(Some(until));
        let u = UsageStore::load(d.path()).current();
        assert_eq!((u.windows.len(), u.limited_until), (2, Some(until)));

        let later = u.current(Utc::now() + Duration::hours(5));
        assert_eq!(later.windows.keys().collect::<Vec<_>>(), ["seven_day"]);
        assert!(later.limited_until.is_none());
        s.set_limit(Some(Utc::now() + Duration::days(400)));
        assert!(s.current().limited_until.is_none(), "not a real limit");
        std::fs::write(d.path().join("usage.json"), "broken").unwrap();
        assert_eq!(UsageStore::load(d.path()).current(), Usage::default());
    }
}
