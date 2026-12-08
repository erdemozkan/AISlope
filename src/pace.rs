//! Every plan limit in one shape, and how fast each one is being spent.
//!
//! A limit's pace is how much of it goes per hour. Claude's comes from its
//! recent readings when there are enough; otherwise, for any limit, from the
//! share used since its window opened (the window's length is known, and its
//! reset says when it opened). At that pace, a limit that would run out before
//! it resets is "burning".
//!
//! Plain data and arithmetic only: no AppKit, so it moves to other platforms.

use crate::limits::{self, ClaudeLimits};
use crate::usage::UsageReport;

/// One plan limit, as last read.
#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    /// Stable id: `claude:five_hour`, `codex:0`, `agy:gemini:5h`.
    pub id: String,
    /// `Claude`, `Codex`, `Antigravity`.
    pub who: &'static str,
    /// `5-hour`, `Weekly`, `Gemini weekly`.
    pub label: String,
    /// Percent used now (a window past its reset counts as empty).
    pub used: f64,
    /// Unix seconds; 0 when unknown.
    pub resets_at: u64,
    /// The window's length in seconds; 0 when unknown.
    pub period: u64,
    /// Percent per hour from recent readings, when there are enough.
    pub recent_per_hour: Option<f64>,
}

/// A limit on course to run out before it resets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Burn {
    /// Seconds until it runs out at this pace.
    pub runs_out_in: u64,
    /// Seconds until it resets.
    pub resets_in: u64,
    /// Percent per hour.
    pub per_hour: f64,
}

/// Where an even pace through the window would be by now, as the share left
/// (0–1); None before the window has run a minute and 1%.
pub fn even_mark(w: &Win, now: u64) -> Option<f64> {
    let share = elapsed_share(w, now)?;
    Some(1.0 - share)
}

fn elapsed_share(w: &Win, now: u64) -> Option<f64> {
    if w.period == 0 || w.resets_at <= now {
        return None;
    }
    let opened = w.resets_at.saturating_sub(w.period);
    let elapsed = now.saturating_sub(opened);
    if elapsed < 60.max(w.period / 100) || elapsed > w.period {
        return None;
    }
    Some(elapsed as f64 / w.period as f64)
}

/// The pace in percent per hour: recent readings first, else the window's
/// average so far (once at least 5% is used, so one early call isn't a trend).
pub fn per_hour(w: &Win, now: u64) -> Option<f64> {
    if let Some(p) = w.recent_per_hour.filter(|p| *p > 0.0) {
        return Some(p);
    }
    if w.used < 5.0 {
        return None;
    }
    let share = elapsed_share(w, now)?;
    Some(w.used / (share * w.period as f64) * 3600.0)
}

/// Whether, at its pace, `w` runs out before it resets.
pub fn burn(w: &Win, now: u64) -> Option<Burn> {
    if w.resets_at <= now {
        return None;
    }
    let resets_in = w.resets_at - now;
    if w.used >= 100.0 {
        return Some(Burn { runs_out_in: 0, resets_in, per_hour: per_hour(w, now).unwrap_or(0.0) });
    }
    let p = per_hour(w, now)?;
    let runs_out_in = ((100.0 - w.used) / p * 3600.0) as u64;
    (runs_out_in < resets_in).then_some(Burn { runs_out_in, resets_in, per_hour: p })
}

/// Unused-quota notes are only for windows at least this long: a 5-hour
/// window goes partly unused all the time.
const SPARE_MIN_PERIOD: u64 = 86_400;
/// ...but not when there's too little time left to do anything with it.
const SPARE_MIN_SECS: u64 = 2 * 3600;

/// When unused quota is worth a note (the person's choices in Settings).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpareRule {
    /// Only in the last part of a window, in percent of its length (30: the last two days of a week).
    pub last_pct: f64,
    /// Only when this many points or more would go unused.
    pub min_unused: f64,
    /// Only for a plan used at least this much in this window, in percent.
    pub min_used: f64,
}

impl Default for SpareRule {
    fn default() -> Self {
        Self { last_pct: 30.0, min_unused: 20.0, min_used: 10.0 }
    }
}

/// A limit on course to reset with a good part of it unused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spare {
    /// Percent left now.
    pub left: f64,
    /// Percent that would still be left at the reset, at the window's average pace.
    pub unused: f64,
    /// Seconds until it resets.
    pub resets_in: u64,
    /// How many times the average pace would use it all by the reset.
    pub speed_up: f64,
}

/// Whether `w` is about to reset with quota the person won't get to.
///
/// The pace is the average over the window so far (used ÷ time elapsed): it
/// includes nights and days off, so it carries over to the days left better
/// than the last few hours do. At that pace the rest of the window uses
/// `pace × time left`; what remains after that is lost at the reset.
pub fn spare(w: &Win, now: u64, rule: &SpareRule) -> Option<Spare> {
    if w.period < SPARE_MIN_PERIOD || w.resets_at <= now {
        return None;
    }
    let resets_in = w.resets_at - now;
    if resets_in < SPARE_MIN_SECS || resets_in > w.period || resets_in as f64 > rule.last_pct / 100.0 * w.period as f64 {
        return None;
    }
    if w.used < rule.min_used || w.used >= 100.0 || w.used <= 0.0 {
        return None;
    }
    // Working fast right now: on course to run out, not to leave some over.
    if burn(w, now).is_some() {
        return None;
    }
    let elapsed = (w.period - resets_in) as f64;
    let per_sec = w.used / elapsed;
    let left = 100.0 - w.used;
    let unused = left - per_sec * resets_in as f64;
    if unused < rule.min_unused {
        return None;
    }
    Some(Spare { left, unused, resets_in, speed_up: left / resets_in as f64 / per_sec })
}

/// The share used now: a window whose reset has passed counts as empty.
fn used_now(pct: f64, resets_at: u64, now: u64) -> f64 {
    if resets_at > 0 && resets_at <= now { 0.0 } else { pct }
}

/// The length of a Claude window, from its kind.
fn claude_period(kind: &str) -> u64 {
    match kind {
        "five_hour" => 5 * 3600,
        k if k.starts_with("seven_day") => 7 * 86_400,
        _ => 0,
    }
}

/// Every known limit, Claude first.
pub fn windows(r: Option<&UsageReport>, cl: &ClaudeLimits, now: u64) -> Vec<Win> {
    let mut out = Vec::new();
    for w in &cl.windows {
        // Recent pace only while the readings are fresh.
        let recent = if now.saturating_sub(cl.as_of) < 30 * 60 { cl.pace(&w.kind) } else { None };
        out.push(Win {
            id: format!("claude:{}", w.kind),
            who: "Claude",
            label: limits::window_label(&w.kind),
            used: used_now(w.percent, w.resets_at, now),
            resets_at: w.resets_at,
            period: claude_period(&w.kind),
            recent_per_hour: recent,
        });
    }
    let Some(r) = r else { return out };
    if let Some(c) = &r.codex_limits {
        for (i, l) in [&c.primary, &c.secondary].into_iter().enumerate() {
            let Some(l) = l else { continue };
            let mut label = match l.window_minutes {
                0 => "plan".to_string(),
                m if m < 24 * 60 => format!("{}-hour", m / 60),
                10_080 => "weekly".into(),
                m => format!("{}-day", m / (24 * 60)),
            };
            if let Some(c) = label.get_mut(0..1) {
                c.make_ascii_uppercase();
            }
            out.push(Win {
                id: format!("codex:{i}"),
                who: "ChatGPT",
                label,
                used: used_now(l.used_percent, l.resets_at, now),
                resets_at: l.resets_at,
                period: l.window_minutes * 60,
                recent_per_hour: None,
            });
        }
    }
    if let Some(a) = &r.antigravity_quota {
        for q in &a.quotas {
            let period = q.period();
            // A window that hasn't started has no real reset yet.
            let resets_at = if q.started(a.as_of) { q.resets_at } else { 0 };
            out.push(Win {
                id: format!("agy:{}:{}", q.family.to_lowercase().replace(' ', "-"), if q.window.is_empty() { "quota" } else { &q.window }),
                who: "Antigravity",
                label: q.label(),
                used: used_now(100.0 - q.left_percent, resets_at, now),
                resets_at,
                period,
                recent_per_hour: None,
            });
        }
    }
    out
}

/// `2h 10m`, `3d 5h`, `5m`.
pub fn fmt_span(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d {}h", secs / 86_400, secs / 3600 % 24)
    } else if secs >= 3600 {
        format!("{}h {}m", secs / 3600, secs / 60 % 60)
    } else {
        format!("{}m", (secs / 60).max(1))
    }
}

/// `Runs out in ~2h 10m at this pace, 1h 5m before it resets`.
pub fn burn_text(b: &Burn) -> String {
    if b.runs_out_in == 0 {
        return format!("Used up; resets in {}", fmt_span(b.resets_in));
    }
    format!(
        "Runs out in ~{} at this pace, {} before it resets",
        fmt_span(b.runs_out_in),
        fmt_span(b.resets_in - b.runs_out_in)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn week(used: f64, opened_ago: u64) -> Win {
        Win {
            id: "claude:seven_day".into(),
            who: "Claude",
            label: "Weekly".into(),
            used,
            resets_at: NOW - opened_ago + 7 * 86_400,
            period: 7 * 86_400,
            recent_per_hour: None,
        }
    }

    #[test]
    fn a_week_ending_half_unused_has_spare() {
        // 48% left with a day and a half to go: 52 points in 5.5 days is 9.45 a
        // day, so 14 more by the reset and 34 lost. Using it all takes 3.4x the pace.
        let rule = SpareRule::default();
        let spare = |w: &Win, now| super::spare(w, now, &rule);
        let sp = spare(&week(52.0, 5 * 86_400 + 43_200), NOW).unwrap();
        assert_eq!(sp.resets_in, 86_400 + 43_200);
        assert!((sp.left - 48.0).abs() < 1e-9);
        assert!((sp.unused - 33.82).abs() < 0.01, "{sp:?}");
        assert!((sp.speed_up - 3.385).abs() < 0.01, "{sp:?}");
        // On course to use nearly all of it: nothing to say.
        assert!(spare(&week(70.0, 5 * 86_400 + 43_200), NOW).is_none());
        // Three days left is too early; one hour left is too late.
        assert!(spare(&week(40.0, 4 * 86_400), NOW).is_none());
        assert!(spare(&week(40.0, 7 * 86_400 - 3600), NOW).is_none());
        // A plan not used this week isn't nagged about.
        assert!(spare(&week(4.0, 6 * 86_400), NOW).is_none());
        // Working fast right now: the recent pace would finish it.
        let mut busy = week(52.0, 5 * 86_400 + 43_200);
        busy.recent_per_hour = Some(5.0);
        assert!(spare(&busy, NOW).is_none());
        // Each threshold can be moved: earlier, for less, for a barely used plan.
        let early = SpareRule { last_pct: 50.0, ..rule };
        assert!(super::spare(&week(40.0, 4 * 86_400), NOW, &early).is_some());
        let small = SpareRule { min_unused: 10.0, ..rule };
        assert!(super::spare(&week(70.0, 5 * 86_400 + 43_200), NOW, &small).is_some());
        let any = SpareRule { min_used: 0.0, ..rule };
        assert!(super::spare(&week(4.0, 6 * 86_400), NOW, &any).is_some());
        // A 5-hour window never counts.
        let short = Win { period: 5 * 3600, resets_at: NOW + 3600, ..week(50.0, 0) };
        assert!(spare(&short, NOW).is_none());
    }

    #[test]
    fn a_week_spent_too_fast_burns() {
        // Half the week used in two days: at that pace it's gone in two more.
        let b = burn(&week(50.0, 2 * 86_400), NOW).unwrap();
        assert_eq!(b.runs_out_in, 2 * 86_400);
        assert_eq!(b.resets_in, 5 * 86_400);
        assert!(burn_text(&b).starts_with("Runs out in ~2d 0h at this pace, 3d 0h before it resets"));
        // A fifth in four days: it lasts.
        assert!(burn(&week(20.0, 4 * 86_400), NOW).is_none());
        // Under 5% says nothing yet.
        assert!(burn(&week(4.0, 3600), NOW).is_none());
    }

    #[test]
    fn recent_pace_wins_and_used_up_is_zero() {
        let mut w = week(10.0, 6 * 86_400);
        w.recent_per_hour = Some(30.0); // 90 points in 3 hours.
        assert_eq!(burn(&w, NOW).unwrap().runs_out_in, 3 * 3600);
        assert_eq!(burn(&week(100.0, 86_400), NOW).unwrap().runs_out_in, 0);
    }

    #[test]
    fn the_even_pace_mark() {
        // Two days into a seven-day week: 5/7 should be left.
        let m = even_mark(&week(10.0, 2 * 86_400), NOW).unwrap();
        assert!((m - 5.0 / 7.0).abs() < 1e-9);
        let mut no_len = week(10.0, 86_400);
        no_len.period = 0;
        assert!(even_mark(&no_len, NOW).is_none());
    }
}
