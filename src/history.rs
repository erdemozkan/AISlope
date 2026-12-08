//! The usage history AI Slope keeps for itself: one total per day, tool,
//! project and model, and how full each plan limit was when it reset.
//!
//! The tools' own logs don't last (Claude Code deletes old transcripts), so
//! what they say is copied here as it's read, and never shrinks: a day's
//! figure is only replaced by a larger one.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::pace::Win;
use crate::usage::{Rows, Tally, Tool};

/// The file is rewritten at most this often for usage alone (today's figures
/// change all day, and can be read again from the logs after a crash).
const SAVE_EVERY_SECS: u64 = 10 * 60;
/// Reset times this close are the same window (readings wobble by a few seconds).
const SAME_RESET_SECS: u64 = 600;
/// Windows at least this long are recorded even when nothing was used.
const LONG_WINDOW_SECS: u64 = 86_400;

/// One day's use of one model in one project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// `yyyymmdd`, local time.
    pub day: u32,
    pub tool: Tool,
    pub project: String,
    pub model: String,
    #[serde(flatten)]
    pub tally: Tally,
}

/// A plan limit's window that has ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitEnd {
    /// `claude:seven_day`, `codex:0`…
    pub id: String,
    pub who: String,
    pub label: String,
    /// The window's length in seconds; 0 when unknown.
    pub period: u64,
    /// When it was due to reset (Unix seconds).
    pub resets_at: u64,
    /// Percent used at the last reading before it ended.
    pub used: f64,
    /// When that reading was taken: long before the reset, and the figure may be low.
    pub seen_at: u64,
    /// It was reset before its time (a free reset).
    #[serde(default)]
    pub early: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct History {
    /// Sorted by day, tool, project, model.
    pub rows: Vec<Row>,
    /// Oldest first.
    pub limits: Vec<LimitEnd>,
    /// Each limit's window in progress, as last read.
    pub open: HashMap<String, LimitEnd>,
    /// The tools' older logs have been read in once.
    pub backfilled: bool,
    /// When the file was last written (Unix seconds).
    #[serde(skip)]
    saved_at: u64,
}

impl History {
    /// Takes in `rows` (from the logs): new days are added, and a known day's
    /// figure is replaced only by a larger one. True when anything changed.
    pub fn merge(&mut self, rows: &Rows) -> bool {
        let mut at: HashMap<(Tool, u32, &str, &str), usize> = HashMap::new();
        for (i, r) in self.rows.iter().enumerate() {
            at.insert((r.tool, r.day, r.project.as_str(), r.model.as_str()), i);
        }
        let mut replace = Vec::new();
        let mut add = Vec::new();
        for ((tool, day, project, model), tally) in rows {
            if tally.tokens() == 0 && tally.requests == 0 {
                continue;
            }
            match at.get(&(*tool, *day, project.as_str(), model.as_str())) {
                Some(&i) => {
                    let old = &self.rows[i].tally;
                    if tally.tokens() >= old.tokens() && tally != old {
                        replace.push((i, *tally));
                    }
                }
                None => add.push(Row { day: *day, tool: *tool, project: project.clone(), model: model.clone(), tally: *tally }),
            }
        }
        let changed = !replace.is_empty() || !add.is_empty();
        for (i, t) in replace {
            self.rows[i].tally = t;
        }
        if !add.is_empty() {
            self.rows.extend(add);
            self.rows.sort_by(|a, b| (a.day, a.tool, &a.project, &a.model).cmp(&(b.day, b.tool, &b.project, &b.model)));
        }
        changed
    }

    /// Takes the limits as read now; a window that has given way to a new one
    /// is written down with its last figure. True when one was.
    pub fn observe(&mut self, wins: &[Win], now: u64) -> bool {
        let mut ended = false;
        for w in wins {
            if w.resets_at == 0 || w.resets_at <= now {
                continue; // Unknown or stale: nothing to learn.
            }
            let cur = LimitEnd {
                id: w.id.clone(),
                who: w.who.to_string(),
                label: w.label.clone(),
                period: w.period,
                resets_at: w.resets_at,
                used: w.used,
                seen_at: now,
                early: false,
            };
            if let Some(mut old) = self.open.remove(&w.id) {
                if old.resets_at.abs_diff(w.resets_at) > SAME_RESET_SECS {
                    old.early = now + SAME_RESET_SECS < old.resets_at;
                    let known = self.limits.iter().any(|l| l.id == old.id && l.resets_at.abs_diff(old.resets_at) <= SAME_RESET_SECS);
                    // Unused and moved before its time: a window that has not
                    // started (Antigravity's opens with the first request), whose
                    // reset slides along with the clock. No window ended.
                    let idle = old.used == 0.0 && old.early;
                    if !known && !idle && (old.used > 0.0 || old.period >= LONG_WINDOW_SECS) {
                        self.limits.push(old);
                        ended = true;
                    }
                }
            }
            self.open.insert(w.id.clone(), cur);
        }
        ended
    }

    /// Each day's total per tool, oldest first.
    pub fn days(&self) -> Vec<(u32, Tool, Tally)> {
        let mut out: Vec<(u32, Tool, Tally)> = Vec::new();
        for r in &self.rows {
            match out.last_mut() {
                Some((d, t, tally)) if *d == r.day && *t == r.tool => add(tally, &r.tally),
                _ => out.push((r.day, r.tool, r.tally)),
            }
        }
        out
    }

    /// Writes the file when `now_matters` (a limit ended, the backfill landed)
    /// or when usage changed and the last write is old enough.
    pub fn save_if_due(&mut self, changed: bool, now_matters: bool, now: u64) {
        if now_matters || (changed && now.saturating_sub(self.saved_at) >= SAVE_EVERY_SECS) {
            self.saved_at = now;
            save(self);
        }
    }
}

/// One day across the tools, for the History page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Day {
    pub key: u32,
    /// Tokens by tool: Claude Code, Antigravity, Codex.
    pub tokens: [u64; 3],
    pub cost: f64,
}

impl Day {
    pub fn total(&self) -> u64 {
        self.tokens.iter().sum()
    }
}

fn tool_slot(t: Tool) -> usize {
    match t {
        Tool::Claude => 0,
        Tool::Antigravity => 1,
        Tool::Codex => 2,
    }
}

/// Local noon on the day `key` (`yyyymmdd`), in Unix seconds. Noon, so that
/// stepping by 24 hours never skips or repeats a day when the clocks change.
pub fn day_noon(key: u32) -> u64 {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (key / 10_000) as i32 - 1900;
    tm.tm_mon = ((key / 100) % 100) as i32 - 1;
    tm.tm_mday = (key % 100) as i32;
    tm.tm_hour = 12;
    tm.tm_isdst = -1;
    (unsafe { libc::mktime(&mut tm) }).max(0) as u64
}

/// The `n` days ending today, oldest first.
pub fn last_days(now: u64, n: usize) -> Vec<u32> {
    let noon = day_noon(crate::usage::day_key(now));
    (0..n as u64).rev().map(|i| crate::usage::day_key(noon - i * 86_400)).collect()
}

impl History {
    pub fn first_day(&self) -> Option<u32> {
        self.rows.first().map(|r| r.day)
    }

    /// Every day from the first one recorded to today, oldest first.
    pub fn all_days(&self, now: u64) -> Vec<u32> {
        let today = day_noon(crate::usage::day_key(now));
        let n = match self.first_day() {
            Some(first) => (today.saturating_sub(day_noon(first)) + 43_200) / 86_400 + 1,
            None => 1,
        };
        last_days(now, n as usize)
    }

    /// The totals for `days` (oldest first), with empty days included.
    pub fn daily(&self, days: &[u32]) -> Vec<Day> {
        let mut by: HashMap<u32, Day> = HashMap::new();
        for r in &self.rows {
            let d = by.entry(r.day).or_insert(Day { key: r.day, ..Default::default() });
            d.tokens[tool_slot(r.tool)] += r.tally.tokens();
            d.cost += r.tally.cost;
        }
        days.iter().map(|k| by.get(k).copied().unwrap_or(Day { key: *k, ..Default::default() })).collect()
    }

    /// (`yyyymm`, tokens, cost) per month, newest first.
    pub fn months(&self) -> Vec<(u32, u64, f64)> {
        let mut out: Vec<(u32, u64, f64)> = Vec::new();
        for r in self.rows.iter().rev() {
            let m = r.day / 100;
            match out.last_mut() {
                Some((k, t, c)) if *k == m => {
                    *t += r.tally.tokens();
                    *c += r.tally.cost;
                }
                _ => out.push((m, r.tally.tokens(), r.tally.cost)),
            }
        }
        out
    }
}

/// Sample weeks for a snapshot of the Limits view (never saved).
pub fn demo_limits(now: u64) -> Vec<LimitEnd> {
    let week = 7 * 86_400;
    [52.0, 71.0, 88.0, 100.0, 64.0, 100.0]
        .iter()
        .enumerate()
        .map(|(i, used)| LimitEnd {
            id: "claude:seven_day".into(),
            who: "Claude".into(),
            label: "Weekly".into(),
            period: week,
            resets_at: now - (5 - i as u64) * week,
            used: *used,
            seen_at: now - (5 - i as u64) * week - 600,
            early: i == 4,
        })
        .collect()
}

fn add(a: &mut Tally, b: &Tally) {
    a.input += b.input;
    a.output += b.output;
    a.cache_write += b.cache_write;
    a.cache_read += b.cache_read;
    a.requests += b.requests;
    a.cost += b.cost;
    a.unpriced += b.unpriced;
}

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar/history.json"))
}

pub fn load() -> History {
    let mut h: History = path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    // An earlier build wrote down unstarted windows as resets: not real ones.
    h.limits.retain(|l| !(l.used == 0.0 && l.early));
    // Limits written down when the tool was shown as Codex.
    for l in h.limits.iter_mut().filter(|l| l.who == "Codex") {
        l.who = "ChatGPT".into();
    }
    h
}

/// Written whole to a temporary file, then moved into place.
pub fn save(h: &History) {
    let Some(p) = path() else { return };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(json) = serde_json::to_vec(h) {
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_has_not_started_is_not_a_reset() {
        let win = |used: f64, resets_at: u64| Win { id: "agy:gemini:weekly".into(), who: "Antigravity", label: "Gemini weekly".into(), used, period: 604_800, resets_at, recent_per_hour: None };
        let mut h = History::default();
        let t0 = 1_796_650_000;
        // Unused, its reset always a week from now: nothing is written down.
        for i in 0..5 {
            let now = t0 + i * 900;
            assert!(!h.observe(&[win(0.0, now + 604_800)], now));
        }
        assert!(h.limits.is_empty());
        // Started and used, then replaced by a new window after its reset: one end.
        let now = t0 + 5 * 900;
        h.observe(&[win(40.0, now + 3600)], now);
        assert!(h.observe(&[win(0.0, now + 7200 + 604_800)], now + 7200));
        assert_eq!(h.limits.len(), 1);
        assert_eq!(h.limits[0].used, 40.0);
        assert!(!h.limits[0].early);
    }

    fn tally(input: u64, cost: f64) -> Tally {
        Tally { input, requests: 1, cost, ..Default::default() }
    }

    fn key(tool: Tool, day: u32, project: &str, model: &str) -> (Tool, u32, String, String) {
        (tool, day, project.to_string(), model.to_string())
    }

    #[test]
    fn days_are_added_grow_and_never_shrink() {
        let mut h = History::default();
        let mut rows = Rows::new();
        rows.insert(key(Tool::Claude, 20261206, "Shop", "fable"), tally(100, 1.0));
        rows.insert(key(Tool::Codex, 20261206, "Shop", "gpt"), tally(50, 0.5));
        rows.insert(key(Tool::Claude, 20261205, "site", "opus"), tally(10, 0.1));
        assert!(h.merge(&rows));
        assert!(!h.merge(&rows), "the same figures change nothing");
        assert_eq!(h.rows.iter().map(|r| r.day).collect::<Vec<_>>(), [20261205, 20261206, 20261206]);
        // The day grows.
        rows.insert(key(Tool::Claude, 20261206, "Shop", "fable"), tally(300, 3.0));
        assert!(h.merge(&rows));
        // The logs lose a day and part of another: the history keeps both.
        let mut later = Rows::new();
        later.insert(key(Tool::Claude, 20261206, "Shop", "fable"), tally(20, 0.2));
        assert!(!h.merge(&later));
        let days = h.days();
        assert_eq!(days.len(), 3);
        assert_eq!(days[1], (20261206, Tool::Claude, tally(300, 3.0)));
        // It survives a round trip through the file's format.
        let back: History = serde_json::from_slice(&serde_json::to_vec(&h).unwrap()).unwrap();
        assert_eq!(back.rows, h.rows);
    }

    #[test]
    fn days_and_months_add_up_with_gaps_filled() {
        let mut h = History::default();
        let mut rows = Rows::new();
        rows.insert(key(Tool::Claude, 20261130, "a", "m"), tally(100, 1.0));
        rows.insert(key(Tool::Antigravity, 20261130, "a", "g"), tally(40, 0.0));
        rows.insert(key(Tool::Claude, 20261202, "a", "m"), tally(7, 0.5));
        h.merge(&rows);
        let now = day_noon(20261203);
        assert_eq!(last_days(now, 3), [20261201, 20261202, 20261203]);
        assert_eq!(h.all_days(now), [20261130, 20261201, 20261202, 20261203]);
        let d = h.daily(&h.all_days(now));
        assert_eq!(d[0].tokens, [100, 40, 0]);
        assert_eq!((d[1].total(), d[2].total(), d[3].total()), (0, 7, 0));
        assert_eq!(h.months(), [(202612, 7, 0.5), (202611, 140, 1.0)]);
        // Stepping by days crosses a month and a clock change without slipping.
        assert_eq!(last_days(day_noon(20260301), 2), [20260228, 20260301]);
    }

    #[test]
    fn a_limit_is_written_down_when_its_window_ends() {
        const NOW: u64 = 1_000_000;
        let week = |used: f64, resets_at: u64| Win {
            id: "claude:seven_day".into(),
            who: "Claude",
            label: "Weekly".into(),
            used,
            resets_at,
            period: 7 * 86_400,
            recent_per_hour: None,
        };
        let mut h = History::default();
        assert!(!h.observe(&[week(40.0, NOW + 3600)], NOW));
        // The same window, a few seconds off: still open.
        assert!(!h.observe(&[week(62.0, NOW + 3605)], NOW + 1800));
        assert!(h.limits.is_empty());
        // A new window: the old one ended at 62%.
        assert!(h.observe(&[week(1.0, NOW + 3600 + 7 * 86_400)], NOW + 4000));
        assert_eq!(h.limits.len(), 1);
        assert_eq!((h.limits[0].used, h.limits[0].resets_at, h.limits[0].early), (62.0, NOW + 3605, false));
        assert_eq!(h.limits[0].seen_at, NOW + 1800);
        // Reset a day before its time: marked as early.
        let next = NOW + 3600 + 7 * 86_400;
        assert!(h.observe(&[week(0.0, next + 6 * 86_400)], next - 86_400));
        assert!(h.limits[1].early);
        // A stale reading (its reset has passed) teaches nothing.
        assert!(!h.observe(&[week(90.0, NOW)], NOW + 10));
    }
}
