//! Notices when a provider lowers a plan limit.
//!
//! Providers report limits as a percentage, never as an amount, so a cut
//! doesn't show directly. Two ways to catch one:
//!
//! - **What 1% costs.** For each limit, how many dollars of usage (at API
//!   prices, from the local logs) one percent of it takes, measured over spans
//!   of at least 5 points and 3 hours. If the last two days' figure falls well
//!   below the weeks before, the limit seems lower.
//! - **Plan details.** A shorter window, fewer monthly credits, a new limit, or
//!   a different plan, compared with the last reading.
//!
//! Usage on another computer (which these logs don't see) or a switch to a
//! pricier model can look like a cut, so findings say "seems".
//! Kept in `quota-watch.json`. Plain data: no AppKit.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::pace::Win;
use crate::usage::UsageReport;

/// A span counts once it holds this many points and lasts this long.
const SPAN_POINTS: f64 = 5.0;
const SPAN_SECS: u64 = 3 * 3600;
/// A span that hasn't filled in this long starts over.
const SPAN_MAX_SECS: u64 = 3 * 86_400;
/// The recent figure: spans that ended in the last two days.
const RECENT_SECS: u64 = 2 * 86_400;
/// The baseline: spans that ended in the four weeks before that.
const BASELINE_SECS: u64 = 28 * 86_400;
/// "Lower" means at most this share of the baseline.
const LOWER_SHARE: f64 = 0.65;
const MIN_BASELINE: usize = 3;
const MIN_RECENT: usize = 2;
/// Findings stay listed this long.
const FINDING_SECS: u64 = 30 * 86_400;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Point {
    t: u64,
    used: f64,
    resets_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Ratio {
    /// When the span ended.
    t: u64,
    id: String,
    /// Dollars of usage per 1% of the limit.
    per_pct: f64,
}

/// Something a provider seems to have changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Unique; also the notification id.
    pub key: String,
    /// Unix seconds.
    pub at: u64,
    /// `Claude`, `Codex`, `Antigravity`.
    pub who: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Watch {
    /// Where each limit's current span started.
    open: HashMap<String, Point>,
    ratios: Vec<Ratio>,
    /// The last value of each plan detail.
    shapes: HashMap<String, String>,
    findings: Vec<Finding>,
}

/// A plan detail that can change.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub key: String,
    pub who: &'static str,
    /// What it is, in words: `monthly prompt credits`.
    pub what: String,
    pub value: String,
    pub kind: ShapeKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeKind {
    /// A number: a drop is a finding.
    Amount,
    /// A name: any change is a finding.
    Name,
    /// A comma-separated set of limits: a new one is a finding.
    Limits,
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

fn usd(x: f64) -> String {
    if x < 1.0 { format!("${x:.2}") } else { crate::usage::fmt_usd(x) }
}

impl Watch {
    /// Takes the current readings; returns the findings that are new.
    /// `cost(w, t0, t1)` is what the usage counted against `w` cost between two times.
    pub fn observe(&mut self, wins: &[Win], cost: &dyn Fn(&Win, u64, u64) -> f64, shapes: &[Shape], now: u64) -> Vec<Finding> {
        let mut new = Vec::new();
        for w in wins {
            if w.resets_at != 0 && w.resets_at <= now {
                continue; // A stale reading.
            }
            let cur = Point { t: now, used: w.used, resets_at: w.resets_at };
            let Some(open) = self.open.get(&w.id).cloned() else {
                self.open.insert(w.id.clone(), cur);
                continue;
            };
            // A new window (another reset time, or a drop), or a span gone stale.
            let new_window = open.resets_at.abs_diff(cur.resets_at) > 600 || cur.used < open.used;
            if new_window || now.saturating_sub(open.t) > SPAN_MAX_SECS {
                self.open.insert(w.id.clone(), cur);
                continue;
            }
            let points = cur.used - open.used;
            if points < SPAN_POINTS || now.saturating_sub(open.t) < SPAN_SECS {
                continue;
            }
            let dollars = cost(w, open.t, now);
            self.open.insert(w.id.clone(), cur);
            if dollars <= 0.0 {
                continue; // Nothing seen here: used elsewhere.
            }
            self.ratios.push(Ratio { t: now, id: w.id.clone(), per_pct: dollars / points });
            if let Some(f) = self.lowered(w, now) {
                new.push(f);
            }
        }
        for s in shapes {
            let old = self.shapes.insert(s.key.clone(), s.value.clone());
            let Some(old) = old.filter(|o| *o != s.value) else { continue };
            let key = format!("shape:{}:{}", s.key, s.value);
            let change = match s.kind {
                ShapeKind::Amount => match (old.parse::<f64>(), s.value.parse::<f64>()) {
                    (Ok(a), Ok(b)) if b < a => Some((
                        format!("{}: {} went down", s.who, s.what),
                        format!("From {old} to {} ({:.0}% less).", s.value, (1.0 - b / a) * 100.0),
                    )),
                    _ => None,
                },
                ShapeKind::Name => Some((format!("{}: {} changed", s.who, s.what), format!("From {old} to {}.", s.value))),
                ShapeKind::Limits => {
                    let before: Vec<&str> = old.split(',').collect();
                    let added: Vec<&str> = s.value.split(',').filter(|l| !l.is_empty() && !before.contains(l)).collect();
                    (!added.is_empty()).then(|| {
                        (format!("{}: a new limit on {}", s.who, s.what), format!("Now limited by: {}.", added.join(", ")))
                    })
                }
            };
            if let Some((title, body)) = change {
                new.push(Finding { key, at: now, who: s.who.into(), title, body });
            }
        }
        self.ratios.retain(|r| now.saturating_sub(r.t) <= BASELINE_SECS + RECENT_SECS);
        self.findings.extend(new.iter().cloned());
        self.findings.retain(|f| now.saturating_sub(f.at) <= FINDING_SECS);
        new
    }

    /// A finding if `w`'s recent cost per 1% fell well below its baseline,
    /// at most once a week per limit.
    fn lowered(&self, w: &Win, now: u64) -> Option<Finding> {
        let of = |from: u64, to: u64| -> Vec<f64> {
            self.ratios.iter().filter(|r| r.id == w.id && r.t > from && r.t <= to).map(|r| r.per_pct).collect()
        };
        let recent = of(now.saturating_sub(RECENT_SECS), now);
        let base = of(now.saturating_sub(RECENT_SECS + BASELINE_SECS), now.saturating_sub(RECENT_SECS));
        if recent.len() < MIN_RECENT || base.len() < MIN_BASELINE {
            return None;
        }
        let (r, b) = (median(recent)?, median(base)?);
        if b <= 0.0 || r > b * LOWER_SHARE {
            return None;
        }
        let key = format!("lowered:{}:{}", w.id, now / (7 * 86_400));
        if self.findings.iter().any(|f| f.key == key) {
            return None;
        }
        Some(Finding {
            key,
            at: now,
            who: w.who.into(),
            title: format!("{}: the {} limit seems lower", w.who, w.label.to_lowercase()),
            body: format!(
                "1% of it now takes about {} of usage at API prices, down from {} ({:.0}% less). \
                 Use on another computer or a pricier model can also cause this.",
                usd(r),
                usd(b),
                (1.0 - r / b) * 100.0
            ),
        })
    }

    /// Findings of the last 30 days, newest first.
    pub fn recent(&self) -> Vec<Finding> {
        let mut f = self.findings.clone();
        f.sort_by(|a, b| b.at.cmp(&a.at));
        f
    }
}

/// The plan details in a report that can change.
pub fn shapes(r: &UsageReport) -> Vec<Shape> {
    let mut out = Vec::new();
    if let Some(c) = &r.codex_limits {
        if let Some(p) = &c.plan {
            out.push(Shape { key: "codex:plan".into(), who: "ChatGPT", what: "the plan".into(), value: p.clone(), kind: ShapeKind::Name });
        }
        for (i, l) in [&c.primary, &c.secondary].into_iter().enumerate() {
            if let Some(l) = l.as_ref().filter(|l| l.window_minutes > 0) {
                out.push(Shape {
                    key: format!("codex:{i}:minutes"),
                    who: "ChatGPT",
                    what: "the limit's window (minutes)".into(),
                    value: l.window_minutes.to_string(),
                    kind: ShapeKind::Name,
                });
            }
        }
    }
    if let Some(a) = &r.antigravity_quota {
        if let Some(p) = &a.plan {
            out.push(Shape { key: "agy:plan".into(), who: "Antigravity", what: "the plan".into(), value: p.clone(), kind: ShapeKind::Name });
        }
        for (key, what, v) in [
            ("agy:prompt-monthly", "monthly prompt credits", a.credits.prompt_monthly),
            ("agy:flow-monthly", "monthly flow credits", a.credits.flow_monthly),
        ] {
            if v > 0 {
                out.push(Shape { key: key.into(), who: "Antigravity", what: what.into(), value: v.to_string(), kind: ShapeKind::Amount });
            }
        }
        let mut families: Vec<&str> = a.quotas.iter().map(|q| q.family.as_str()).collect();
        families.dedup();
        for fam in families {
            let mut ws: Vec<&str> = a.quotas.iter().filter(|q| q.family == fam).map(|q| q.window.as_str()).collect();
            ws.sort();
            out.push(Shape {
                key: format!("agy:{}:limits", fam.to_lowercase().replace(' ', "-")),
                who: "Antigravity",
                what: format!("{fam} models"),
                value: ws.join(","),
                kind: ShapeKind::Limits,
            });
        }
    }
    out
}

/// Whether a model's calls count against `w`: a model's own weekly limit
/// counts that model; Antigravity's groups split Gemini from the rest.
pub fn counts_toward(w: &Win, model: &str) -> bool {
    let m = model.to_lowercase();
    if let Some(name) = w.id.strip_prefix("claude:seven_day_") {
        return m.contains(name);
    }
    if let Some(rest) = w.id.strip_prefix("agy:") {
        let gemini = m.starts_with("gemini");
        return if rest.starts_with("gemini:") { gemini } else { !gemini };
    }
    true
}

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar/quota-watch.json"))
}

pub fn load() -> Watch {
    let mut w: Watch = path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    // Findings written when the tool was shown as Codex.
    for f in w.findings.iter_mut().filter(|f| f.who == "Codex") {
        f.who = "ChatGPT".into();
        f.title = f.title.replacen("Codex", "ChatGPT", 1);
    }
    w
}

pub fn save(w: &Watch) {
    let Some(p) = path() else { return };
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(json) = serde_json::to_vec(w) {
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(used: f64) -> Win {
        Win {
            id: "claude:seven_day".into(),
            who: "Claude",
            label: "Weekly".into(),
            used,
            resets_at: 100 * 86_400,
            period: 7 * 86_400,
            recent_per_hour: None,
        }
    }

    /// Feeds spans of 10 points, each costing `dollars`, one per 4 hours from `start`.
    fn feed(w: &mut Watch, start: u64, spans: usize, dollars: f64, used: &mut f64) -> Vec<Finding> {
        let mut out = Vec::new();
        let cost = move |_: &Win, _: u64, _: u64| dollars;
        let mut t = start;
        for _ in 0..spans {
            t += 4 * 3600;
            *used += 10.0;
            if *used > 95.0 {
                *used = 0.0; // Keep within one window's range; a drop restarts the span.
            }
            out.extend(w.observe(&[win(*used)], &cost, &[], t));
        }
        out
    }

    #[test]
    fn a_cheaper_percent_means_a_lower_limit() {
        let mut w = Watch::default();
        let mut used = 0.0;
        // Weeks ago: 1% took $2.
        let start = 50 * 86_400;
        w.observe(&[win(0.0)], &|_, _, _| 0.0, &[], start);
        assert!(feed(&mut w, start, 6, 20.0, &mut used).is_empty());
        // Now: 1% takes $1 (half).
        let later = start + 10 * 86_400;
        w.observe(&[win(used)], &|_, _, _| 0.0, &[], later);
        let found = feed(&mut w, later, 4, 10.0, &mut used);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].title.contains("weekly limit seems lower"));
        assert!(found[0].body.contains("$1.00") && found[0].body.contains("$2.00") && found[0].body.contains("50% less"), "{}", found[0].body);
        // Once a week, not on every reading.
        assert!(feed(&mut w, later + 20 * 3600, 2, 10.0, &mut used).is_empty());
    }

    #[test]
    fn a_steady_percent_says_nothing() {
        let mut w = Watch::default();
        let mut used = 0.0;
        w.observe(&[win(0.0)], &|_, _, _| 0.0, &[], 1_000_000);
        assert!(feed(&mut w, 1_000_000, 30, 20.0, &mut used).is_empty());
    }

    #[test]
    fn plan_details_that_shrink() {
        let mut w = Watch::default();
        let credits = |v: &str| Shape { key: "agy:prompt-monthly".into(), who: "Antigravity", what: "monthly prompt credits".into(), value: v.into(), kind: ShapeKind::Amount };
        let limits = |v: &str| Shape { key: "agy:gemini:limits".into(), who: "Antigravity", what: "Gemini models".into(), value: v.into(), kind: ShapeKind::Limits };
        assert!(w.observe(&[], &|_, _, _| 0.0, &[credits("50000"), limits("5h")], 10).is_empty(), "a first reading is no change");
        assert!(w.observe(&[], &|_, _, _| 0.0, &[credits("60000"), limits("5h")], 20).is_empty(), "more credits: fine");
        let f = w.observe(&[], &|_, _, _| 0.0, &[credits("40000"), limits("5h,weekly")], 30);
        assert_eq!(f.len(), 2, "{f:?}");
        assert!(f[0].body.contains("From 60000 to 40000 (33% less)"));
        assert!(f[1].body.contains("weekly"));
        assert_eq!(w.recent().len(), 2);
    }

    #[test]
    fn which_calls_count() {
        let mut opus = win(0.0);
        opus.id = "claude:seven_day_opus".into();
        assert!(counts_toward(&opus, "claude-opus-5-5"));
        assert!(!counts_toward(&opus, "claude-sonnet-5-5"));
        let mut g = win(0.0);
        g.id = "agy:gemini:5h".into();
        assert!(counts_toward(&g, "Gemini 4 Neon (High)"));
        g.id = "agy:claude-and-gpt:5h".into();
        assert!(counts_toward(&g, "Claude Opus 5.5"));
        assert!(!counts_toward(&g, "Gemini 4 Neon"));
    }
}
