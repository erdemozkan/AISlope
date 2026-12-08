//! Claude plan limits (the 5-hour and weekly windows) and the pace toward them.
//!
//! Claude's logs don't record the limits, but a running Claude session knows
//! them from its last API response. The session-resources mod reads them
//! (`$.session.usage()`) and hands them over with `diskbar --claude-limits`;
//! they are kept in `~/Library/Application Support/DiskBar/claude-limits.json`
//! with a short history, which gives the pace.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Readings older than this are dropped from the history.
const HISTORY_SECS: u64 = 3 * 3600;
/// The pace is the rise over this long.
const PACE_SECS: u64 = 30 * 60;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    /// `five_hour`, `seven_day`, `seven_day_opus`, a gateway's `spend_limit`…
    pub kind: String,
    /// 0–100 (past 100 on an exceeded spend limit).
    pub percent: f64,
    /// Unix seconds; 0 when unknown.
    pub resets_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClaudeLimits {
    pub windows: Vec<Window>,
    /// When the last reading arrived (Unix seconds).
    pub as_of: u64,
    /// (time, kind, percent), the last few hours.
    pub history: Vec<(u64, String, f64)>,
}

/// What the mod sends: `$.session.usage().rateLimits`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reading {
    kind: String,
    percent_used: f64,
    resets_at: Option<String>,
}

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar/claude-limits.json"))
}

pub fn load() -> ClaudeLimits {
    path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(l: &ClaudeLimits) {
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(json) = serde_json::to_vec_pretty(l) {
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

impl ClaudeLimits {
    /// Takes a reading (the mod's JSON array); returns false if it can't be read.
    pub fn record_json(&mut self, json: &str, now: u64) -> bool {
        let Ok(readings) = serde_json::from_str::<Vec<Reading>>(json) else { return false };
        let windows: Vec<Window> = readings
            .into_iter()
            .map(|r| Window {
                kind: r.kind,
                percent: r.percent_used,
                resets_at: r.resets_at.as_deref().and_then(crate::usage::parse_ts).unwrap_or(0),
            })
            .collect();
        self.record(windows, now);
        true
    }

    pub fn record(&mut self, windows: Vec<Window>, now: u64) {
        if windows.is_empty() {
            return;
        }
        for w in &windows {
            self.history.push((now, w.kind.clone(), w.percent));
        }
        self.history.retain(|(t, _, _)| now.saturating_sub(*t) <= HISTORY_SECS);
        self.windows = windows;
        self.as_of = now;
    }

    /// Percent per hour over the last half hour, if it rose and readings span
    /// at least 5 minutes of this window (a reset in between starts over).
    pub fn pace(&self, kind: &str) -> Option<f64> {
        let mut pts: Vec<(u64, f64)> =
            self.history.iter().filter(|(_, k, _)| k == kind).map(|(t, _, p)| (*t, *p)).collect();
        let (last_t, last_p) = *pts.last()?;
        pts.retain(|(t, _)| last_t.saturating_sub(*t) <= PACE_SECS);
        // Only readings since the last drop (a reset).
        if let Some(i) = pts.windows(2).rposition(|w| w[1].1 < w[0].1) {
            pts.drain(..=i);
        }
        let (first_t, first_p) = *pts.first()?;
        let span = last_t.saturating_sub(first_t);
        if span < 300 || last_p <= first_p {
            return None;
        }
        Some((last_p - first_p) / span as f64 * 3600.0)
    }
}

/// Records a reading in the shared file (`diskbar --claude-limits <json>`).
pub fn record_json(json: &str, now: u64) -> bool {
    let mut l = load();
    let ok = l.record_json(json, now);
    if ok {
        save(&l);
    }
    ok
}

/// `five_hour` → `5-hour`; `seven_day_opus` → `Opus weekly`.
pub fn window_label(kind: &str) -> String {
    match kind {
        "five_hour" => "5-hour".into(),
        "seven_day" => "Weekly".into(),
        "spend_limit" => "Spend limit".into(),
        k if k.starts_with("seven_day_") => {
            let model = &k["seven_day_".len()..];
            let mut m = model.replace('_', " ");
            if let Some(c) = m.get_mut(0..1) {
                c.make_ascii_uppercase();
            }
            format!("{m} weekly")
        }
        k => k.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_parse_and_keep_a_history() {
        let mut l = ClaudeLimits::default();
        let json = r#"[{"kind":"five_hour","percentUsed":40,"resetsAt":"2026-12-06T12:00:00Z"},{"kind":"seven_day","percentUsed":20}]"#;
        assert!(l.record_json(json, 1_000));
        assert_eq!(l.windows.len(), 2);
        assert_eq!(l.windows[0].resets_at, crate::usage::parse_ts("2026-12-06T12:00:00Z").unwrap());
        assert!(!l.record_json("not json", 1_000));
        l.record(vec![], 2_000);
        assert_eq!(l.as_of, 1_000, "an empty reading changes nothing");
    }

    #[test]
    fn pace_from_readings() {
        let mut l = ClaudeLimits::default();
        let w = |p: f64| vec![Window { kind: "five_hour".into(), percent: p, resets_at: 100_000 }];
        l.record(w(50.0), 10_000);
        assert!(l.pace("five_hour").is_none(), "one reading is no pace");
        l.record(w(60.0), 10_000 + 1800);
        // 10 points in half an hour: 20 %/h, 40 points left: 2 h.
        assert!((l.pace("five_hour").unwrap() - 20.0).abs() < 1e-9);
        let now = 10_000 + 1800;
        // A reset (drop) starts the pace over.
        l.record(w(2.0), now + 600);
        assert!(l.pace("five_hour").is_none());
    }

    #[test]
    fn labels() {
        assert_eq!(window_label("five_hour"), "5-hour");
        assert_eq!(window_label("seven_day_opus"), "Opus weekly");
    }
}
