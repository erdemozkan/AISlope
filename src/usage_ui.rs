//! The Usage tab: an overview with one bar per AI tool, and a detail page for
//! each, opened by clicking its row.
//!
//! What to show is worked out first as plain data (`Row`, `Item`), so it can be
//! tested and compared: the views are rebuilt only when it changes.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{
    NSButton, NSColor, NSLayoutConstraint, NSLayoutConstraintOrientation, NSScreen, NSScrollView, NSStackView,
    NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSString};

use super::{hstack, label, mono_font, set_text, spread_row, vstack, weight_medium, weight_regular, wrapping, CONTENT_W};
use crate::keys::ProviderUsage;
use crate::limits::{self, ClaudeLimits};
use crate::usage::{self, Tally, ToolUsage, UsageReport};
use crate::panel::FlippedView;
use crate::pace::{self, Win};
use crate::views::{BarView, DaysView, HeatView, StackBarsView};

/// A page of the Usage tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Claude,
    Codex,
    Antigravity,
    /// An added API key, by its place in the provider list.
    Api(usize),
    /// Usage over time, from AI Slope's own record.
    History,
}

impl Page {
    /// From `DISKBAR_USAGE_PAGE`, for snapshot runs.
    pub fn from_name(s: &str) -> Option<Page> {
        match s {
            "claude" => Some(Page::Claude),
            "codex" => Some(Page::Codex),
            "antigravity" => Some(Page::Antigravity),
            "history" => Some(Page::History),
            s => s.strip_prefix("api").and_then(|n| n.parse().ok()).map(Page::Api),
        }
    }
}

/// How a bar is colored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
    /// Neutral: a share, not a limit.
    Plain,
}

impl Tone {
    /// For `left` percent of a limit or budget left: green above half,
    /// yellow down to a quarter, red below.
    pub fn of_left(left: f64) -> Tone {
        if left > 50.0 {
            Tone::Good
        } else if left >= 25.0 {
            Tone::Warn
        } else {
            Tone::Bad
        }
    }
    fn color(self) -> Retained<NSColor> {
        match self {
            Tone::Good => NSColor::systemGreenColor(),
            Tone::Warn => NSColor::systemYellowColor(),
            Tone::Bad => NSColor::systemRedColor(),
            Tone::Plain => NSColor::controlAccentColor(),
        }
    }
}

/// One row of the overview.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub page: Page,
    pub name: String,
    /// The big figure on the right: `82%`, `$7.20 left`.
    pub figure: String,
    /// The bar's fill, if there is something to measure against.
    pub frac: Option<f64>,
    pub tone: Tone,
    pub caption: String,
    /// Where an even pace would be, as the share left.
    pub mark: Option<f64>,
    /// A warning under the caption: spent too fast, or a lowered limit.
    pub alert: Option<String>,
}

/// One line of a detail page.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Title { name: String, right: String },
    Section(String),
    /// The head of a pane that folds: everything up to the next pane (or the
    /// page's end) is its content, shown only while it is open. `summary` is
    /// the pane in one line, read without opening it.
    Pane { title: String, summary: String, open: bool },
    /// A limit: name and figure on one line, the bar below.
    Meter { name: String, value: String, frac: f64, tone: Tone, mark: Option<f64> },
    /// A warning in orange.
    Alert(String),
    /// Secondary text that wraps.
    Line(String),
    /// A name on the left, a figure on the right.
    Pair(String, String),
    /// The last days as bars: (label, height 0–1, today?).
    Days(Vec<(String, f64, bool)>),
    /// Small print.
    Note(String),
    /// A row of choices; `id` says which (`SWITCH_VIEW`, `SWITCH_RANGE`).
    Switch { id: isize, labels: Vec<String>, selected: usize },
    /// A headline figure with a line under it.
    Big(String, String),
    /// Days as stacked bars, oldest first: each tool's share of the tallest day.
    Stack(Vec<Vec<f64>>),
    /// The first and last day under a chart.
    Ends(String, String),
    /// Which color is which tool: indexes into `HISTORY_TOOLS`.
    Legend(Vec<usize>),
    /// Weeks of days as squares, Monday first: 0–1, None for days to come.
    Heat { weeks: usize, cells: Vec<Option<f64>> },
}

/// The History page's switches.
pub const SWITCH_VIEW: isize = 0;
pub const SWITCH_RANGE: isize = 1;
const HISTORY_VIEWS: [&str; 3] = ["Bars", "Calendar", "Limits"];
const HISTORY_RANGES: [(&str, usize); 4] = [("7 days", 7), ("30 days", 30), ("90 days", 90), ("All", 0)];
/// The tools in a history day's order, with their names in `tool_color`.
const HISTORY_TOOLS: [(&str, &str); 3] = [("Claude Code", "Claude"), ("Antigravity", "Antigravity"), ("ChatGPT", "ChatGPT")];
const HEAT_WEEKS: usize = 18;
const MONTH_NAMES: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

/// `8 Nov` for a `yyyymmdd` key.
fn day_label(key: u32) -> String {
    format!("{} {}", key % 100, MONTHS[((key / 100) % 100).clamp(1, 12) as usize - 1])
}

/// The History page: one of three views of the same record.
pub fn history_items(h: &crate::history::History, view: usize, range: usize, now: u64) -> Vec<Item> {
    let mut out = vec![
        Item::Title { name: "History".into(), right: String::new() },
        Item::Switch { id: SWITCH_VIEW, labels: HISTORY_VIEWS.iter().map(|s| s.to_string()).collect(), selected: view.min(2) },
    ];
    match view {
        1 => history_calendar(h, now, &mut out),
        2 => history_limits(h, &mut out),
        _ => history_bars(h, range, now, &mut out),
    }
    out
}

fn history_bars(h: &crate::history::History, range: usize, now: u64, out: &mut Vec<Item>) {
    let range = range.min(HISTORY_RANGES.len() - 1);
    out.push(Item::Switch { id: SWITCH_RANGE, labels: HISTORY_RANGES.iter().map(|r| r.0.to_string()).collect(), selected: range });
    let keys = match HISTORY_RANGES[range].1 {
        0 => h.all_days(now),
        n => crate::history::last_days(now, n),
    };
    let days = h.daily(&keys);
    let total: u64 = days.iter().map(|d| d.total()).sum();
    let cost: f64 = days.iter().map(|d| d.cost).sum();
    let n = days.len().max(1);
    out.push(Item::Big(
        usage::fmt_tokens(total),
        format!("tokens in {n} {} · {} at API prices", if n == 1 { "day" } else { "days" }, usage::fmt_usd(cost)),
    ));
    let tallest = days.iter().map(|d| d.total()).max().unwrap_or(0).max(1) as f64;
    out.push(Item::Stack(days.iter().map(|d| d.tokens.iter().map(|t| *t as f64 / tallest).collect()).collect()));
    if let (Some(a), Some(b)) = (days.first(), days.last()) {
        out.push(Item::Ends(day_label(a.key), day_label(b.key)));
    }
    // Tools with a share too small to see in the bars stay out of the legend.
    let share = |i: usize| days.iter().map(|d| d.tokens[i]).sum::<u64>() as f64 / total.max(1) as f64;
    // In the order the tools are listed everywhere else: Claude Code, Codex, Antigravity.
    let used: Vec<usize> = [0, 2, 1].into_iter().filter(|i| share(*i) >= 0.005).collect();
    if used.len() > 1 {
        out.push(Item::Legend(used));
    }
    out.push(Item::Pair(
        "Daily average".into(),
        format!("{} · {}", usage::fmt_tokens(total / n as u64), usage::fmt_usd(cost / n as f64)),
    ));
    if let Some(top) = days.iter().max_by_key(|d| d.total()).filter(|d| d.total() > 0) {
        out.push(Item::Pair("Busiest day".into(), format!("{} · {}", day_label(top.key), usage::fmt_tokens(top.total()))));
    }
    out.push(Item::Pair("Days used".into(), format!("{} of {n}", days.iter().filter(|d| d.total() > 0).count())));
}

fn history_calendar(h: &crate::history::History, now: u64, out: &mut Vec<Item>) {
    // Whole weeks, Monday first, ending with this one.
    let today = crate::history::day_noon(usage::day_key(now));
    let weekday = (local(today).tm_wday as u64 + 6) % 7;
    let count = HEAT_WEEKS * 7;
    let first = today - ((HEAT_WEEKS as u64 - 1) * 7 + weekday) * 86_400;
    let keys: Vec<u32> = (0..count as u64).map(|i| usage::day_key(first + i * 86_400)).collect();
    let days = h.daily(&keys);
    let tallest = days.iter().map(|d| d.total()).max().unwrap_or(0).max(1) as f64;
    let cells = days
        .iter()
        .enumerate()
        .map(|(i, d)| {
            if first + i as u64 * 86_400 > today {
                return None;
            }
            // Four steps, so neighbors are easy to tell apart.
            Some(match d.total() as f64 / tallest {
                x if x <= 0.0 => 0.0,
                x if x < 0.25 => 0.25,
                x if x < 0.5 => 0.5,
                x if x < 0.75 => 0.75,
                _ => 1.0,
            })
        })
        .collect();
    out.push(Item::Section(format!("Last {HEAT_WEEKS} weeks")));
    out.push(Item::Heat { weeks: HEAT_WEEKS, cells });
    out.push(Item::Ends(day_label(keys[0]), "today".into()));
    out.push(Item::Note("Each square is a day, Monday at the top. Darker means more tokens.".into()));
    let months = h.months();
    if !months.is_empty() {
        out.push(Item::Section("By month".into()));
    }
    let this_month = usage::day_key(now) / 100;
    for (m, tokens, cost) in months.iter().take(8) {
        let mut name = MONTH_NAMES[(m % 100).clamp(1, 12) as usize - 1].to_string();
        if *m == this_month {
            name.push_str(" so far");
        }
        out.push(Item::Pair(name, format!("{} · {}", usage::fmt_tokens(*tokens), usage::fmt_usd(*cost))));
    }
}

fn history_limits(h: &crate::history::History, out: &mut Vec<Item>) {
    if h.limits.is_empty() {
        out.push(Item::Line(
            "Nothing yet. From now on AI Slope writes down how full each plan limit was when it reset, so you can see what ran out and what went unused.".into(),
        ));
        return;
    }
    out.push(Item::Line("Each row is one period of a plan limit that has ended, and how much of it you had used by then.".into()));
    // One group per limit, long windows (weekly, monthly) first.
    let mut ids: Vec<&str> = Vec::new();
    for l in &h.limits {
        if !ids.contains(&l.id.as_str()) {
            ids.push(&l.id);
        }
    }
    let period = |id: &str| h.limits.iter().find(|l| l.id == id).map_or(0, |l| l.period);
    ids.sort_by_key(|id| std::cmp::Reverse(period(id)));
    for id in ids {
        let ends: Vec<&crate::history::LimitEnd> = h.limits.iter().rev().filter(|l| l.id == id).collect();
        let Some(newest) = ends.first() else { continue };
        out.push(Item::Section(format!("{} {}", newest.who, newest.label.to_lowercase())));
        for l in ends.iter().take(8) {
            let full = l.used >= 99.5;
            out.push(Item::Meter {
                name: {
                    let at = if l.early { l.seen_at } else { l.resets_at };
                    let day = day_label(usage::day_key(at));
                    // A limit shorter than a day ends several times a day: say when.
                    if l.period < 86_400 { format!("Ended {day}, {}", clock(at)) } else { format!("Ended {day}") }
                },
                value: if full { "Used up".to_string() } else { format!("{:.0}% used{}", l.used, if l.early { " · reset early" } else { "" }) },
                frac: (l.used / 100.0).clamp(0.0, 1.0),
                tone: if full { Tone::Bad } else { Tone::Plain },
                mark: None,
            });
        }
        let n = ends.len() as f64;
        let unused = ends.iter().map(|l| (100.0 - l.used).max(0.0)).sum::<f64>() / n;
        let times = |n: usize| if n == 1 { "1 period".to_string() } else { format!("{n} periods") };
        out.push(Item::Pair("Went unused, on average".into(), format!("{unused:.0}%")));
        out.push(Item::Pair("Used up fully".into(), format!("{} of {}", ends.iter().filter(|l| l.used >= 99.5).count(), times(ends.len()))));
    }
}

// ------------------------------------------------------------------ time

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn local(at: u64) -> libc::tm {
    let t = at as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm
}

/// `14:30`, local time.
fn clock(at: u64) -> String {
    let tm = local(at);
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// `2h 10m`, `3d 22h`, `5m`.
pub fn fmt_span(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d {}h", secs / 86_400, secs / 3600 % 24)
    } else if secs >= 3600 {
        format!("{}h {}m", secs / 3600, secs / 60 % 60)
    } else {
        format!("{}m", (secs / 60).max(1))
    }
}

/// `today 14:30`, `tomorrow 09:00`, `Thu 10 Dec 09:00`.
pub fn fmt_when(at: u64, now: u64) -> String {
    let (t, n) = (local(at), local(now));
    let hm = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    let same_day = |a: &libc::tm, b: &libc::tm| a.tm_year == b.tm_year && a.tm_yday == b.tm_yday;
    if same_day(&t, &n) {
        return format!("today {hm}");
    }
    if same_day(&t, &local(now + 86_400)) {
        return format!("tomorrow {hm}");
    }
    format!(
        "{} {} {} {hm}",
        WEEKDAYS[t.tm_wday.clamp(0, 6) as usize],
        t.tm_mday,
        MONTHS[t.tm_mon.clamp(0, 11) as usize]
    )
}

/// `Resets today 14:30 · in 2h 10m`.
fn resets_line(at: u64, now: u64) -> String {
    if at == 0 {
        return "Reset time unknown".into();
    }
    if at <= now {
        return "Has reset since this reading".into();
    }
    format!("Resets {} · in {}", fmt_when(at, now), fmt_span(at - now))
}

/// A short reset for a row's caption: `resets in 2h 10m`, `resets Thu 10 Dec`.
fn resets_short(at: u64, now: u64) -> String {
    if at == 0 {
        return String::new();
    }
    if at <= now {
        return "reset since".into();
    }
    if at - now < 86_400 {
        format!("resets in {}", fmt_span(at - now))
    } else {
        let t = local(at);
        format!("resets {} {} {}", WEEKDAYS[t.tm_wday.clamp(0, 6) as usize], t.tm_mday, MONTHS[t.tm_mon.clamp(0, 11) as usize])
    }
}

/// The share left of a limit `used` percent used.
fn left_of(used: f64) -> f64 {
    (100.0 - used).clamp(0.0, 100.0)
}

/// The share used now: a window whose reset has passed counts as empty.
fn used_now(pct: f64, resets_at: u64, now: u64) -> f64 {
    if resets_at > 0 && resets_at <= now { 0.0 } else { pct }
}

// ------------------------------------------------------------------ overview

fn claude_windows(cl: &ClaudeLimits) -> Vec<&limits::Window> {
    let mut ws: Vec<&limits::Window> = cl.windows.iter().collect();
    let rank = |k: &str| match k {
        "five_hour" => 0,
        "seven_day" => 1,
        _ => 2,
    };
    ws.sort_by_key(|w| rank(&w.kind));
    ws
}

fn week(u: &ToolUsage) -> Tally {
    u.days.iter().fold(Tally::default(), |mut a, (_, t)| {
        a.input += t.input;
        a.output += t.output;
        a.cache_write += t.cache_write;
        a.cache_read += t.cache_read;
        a.requests += t.requests;
        a.cost += t.cost;
        a.unpriced += t.unpriced;
        a
    })
}

fn plan_name(p: &str) -> String {
    let mut s = p.to_string();
    if let Some(c) = s.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    format!("{s} plan")
}

/// The overview's rows: Claude always, the others once there is something.
pub fn overview(r: Option<&UsageReport>, cl: &ClaudeLimits, api: &[ProviderUsage], now: u64) -> Vec<Row> {
    let mut rows = Vec::new();
    let wins = pace::windows(r, cl, now);

    // Claude: its tightest window.
    let tight = claude_windows(cl)
        .into_iter()
        .map(|w| (w, used_now(w.percent, w.resets_at, now)))
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let today = r.map(|r| r.claude.today.cost).unwrap_or(0.0);
    rows.push(match tight {
        Some((w, pct)) => {
            let reset = resets_short(w.resets_at, now);
            let mut caption = format!("{}", limits::window_label(&w.kind));
            if !reset.is_empty() {
                caption.push_str(&format!(" · {reset}"));
            }
            if today >= 0.005 {
                caption.push_str(&format!(" · {} today", usage::fmt_usd(today)));
            }
            Row { page: Page::Claude, name: "Claude Code".into(), figure: format!("{:.0}%", left_of(pct)), frac: Some(left_of(pct) / 100.0), tone: Tone::of_left(left_of(pct)), caption, mark: pace_of(&wins, &format!("claude:{}", w.kind), now).0, alert: tool_alert(&wins, "Claude", r, now) }
        }
        None => Row {
            page: Page::Claude,
            name: "Claude Code".into(),
            figure: usage::fmt_usd(today),
            frac: None,
            tone: Tone::Plain,
            caption: "today at API prices · no plan limits yet".into(),    mark: None,
                alert: None,
            },
    });

    if let Some(r) = r {
        // Codex: its main limit.
        let cx_week = week(&r.codex);
        if let Some(l) = r.codex_limits.as_ref().and_then(|l| l.primary.as_ref()) {
            let pct = used_now(l.used_percent, l.resets_at, now);
            let reset = resets_short(l.resets_at, now);
            let mut caption = format!("{}", super::window_name(l.window_minutes));
            if !reset.is_empty() {
                caption.push_str(&format!(" · {reset}"));
            }
            if r.codex.today.cost >= 0.005 {
                caption.push_str(&format!(" · {} today", usage::fmt_usd(r.codex.today.cost)));
            }
            rows.push(Row { page: Page::Codex, name: "ChatGPT".into(), figure: format!("{:.0}%", left_of(pct)), frac: Some(left_of(pct) / 100.0), tone: Tone::of_left(left_of(pct)), caption, mark: pace_of(&wins, "codex:0", now).0, alert: tool_alert(&wins, "ChatGPT", Some(r), now) });
        } else if cx_week.requests > 0 {
            rows.push(Row {
                page: Page::Codex,
                name: "ChatGPT".into(),
                figure: usage::fmt_usd(cx_week.cost),
                frac: None,
                tone: Tone::Plain,
                caption: format!("7 days at API prices · {} tokens", usage::fmt_tokens(cx_week.tokens())),    mark: None,
                alert: None,
            });
        }

        // Antigravity: its tightest quota.
        let ag_week = week(&r.antigravity);
        let q = r.antigravity_quota.as_ref();
        let tight = q.and_then(|q| {
            q.quotas
                .iter()
                .map(|f| (f, used_now(100.0 - f.left_percent, f.resets_at, now)))
                .fold(None::<(&crate::agyhub::Quota, f64)>, |best, x| match best {
                    Some(b) if b.1 >= x.1 => Some(b),
                    _ => Some(x),
                })
        });
        if let Some((f, pct)) = tight {
            let mut caption = format!("{}", f.label());
            let started = q.is_some_and(|q| f.started(q.as_of));
            let reset = if started { resets_short(f.resets_at, now) } else { "not started".to_string() };
            if !reset.is_empty() {
                caption.push_str(&format!(" · {reset}"));
            }
            if r.antigravity.today.cost >= 0.005 {
                caption.push_str(&format!(" · {} today", usage::fmt_usd(r.antigravity.today.cost)));
            }
            rows.push(Row { page: Page::Antigravity, name: "Antigravity".into(), figure: format!("{:.0}%", left_of(pct)), frac: Some(left_of(pct) / 100.0), tone: Tone::of_left(left_of(pct)), caption, mark: pace_of(&wins, &agy_id(&f.family, &f.window), now).0, alert: tool_alert(&wins, "Antigravity", Some(r), now) });
        } else if ag_week.requests > 0 || q.is_some() {
            rows.push(Row {
                page: Page::Antigravity,
                name: "Antigravity".into(),
                figure: usage::fmt_usd(ag_week.cost),
                frac: None,
                tone: Tone::Plain,
                caption: format!("7 days at API prices · {} tokens", usage::fmt_tokens(ag_week.tokens())),    mark: None,
                alert: None,
            });
        }
    }

    // API keys.
    for (i, a) in api.iter().enumerate() {
        let name = a.provider.name().to_string();
        let page = Page::Api(i);
        if let Some(e) = &a.error {
            rows.push(Row { page, name, figure: "–".into(), frac: None, tone: Tone::Warn, caption: format!("couldn't read: {e}"), mark: None, alert: None });
            continue;
        }
        if a.provider.is_credit() {
            match (a.left(), a.credits) {
                (Some(left), Some(credits)) if credits > 0.0 => rows.push(Row {
                    page,
                    name,
                    figure: format!("{} left", usage::fmt_usd(left)),
                    frac: Some((left / credits).clamp(0.0, 1.0)),
                    tone: if a.alarming() { Tone::Bad } else { Tone::of_left(left / credits * 100.0) },
                    caption: format!("of {} credit", usage::fmt_usd(credits)),    mark: None,
                alert: None,
            }),
                // The key works, but the account has never bought credit.
                (Some(_), Some(_)) => rows.push(Row { page, name, figure: "$0.00 left".into(), frac: None, tone: Tone::Plain, caption: "no credit bought yet".into(), mark: None, alert: None }),
                _ => rows.push(Row { page, name, figure: "–".into(), frac: None, tone: Tone::Plain, caption: "no credit figures".into(), mark: None, alert: None }),
            }
        } else {
            let spent = a.spent.unwrap_or(0.0);
            match a.limit.filter(|l| *l > 0.0) {
                Some(l) => {
                    let left = left_of(spent / l * 100.0);
                    rows.push(Row {
                        page,
                        name,
                        figure: format!("{} left", usage::fmt_usd((l - spent).max(0.0))),
                        frac: Some(left / 100.0),
                        tone: Tone::of_left(left),
                        caption: format!("of {} budget this month · {} spent", usage::fmt_usd(l), usage::fmt_usd(spent)),    mark: None,
                alert: None,
            });
                }
                None => rows.push(Row { page, name, figure: usage::fmt_usd(spent), frac: None, tone: Tone::Plain, caption: "spent this month".into(), mark: None, alert: None }),
            }
        }
    }
    rows
}

// ------------------------------------------------------------------ pace

/// The pace mark and the warning line for the limit with `id`, if known.
fn pace_of(wins: &[Win], id: &str, now: u64) -> (Option<f64>, Option<String>) {
    let Some(w) = wins.iter().find(|w| w.id == id) else { return (None, None) };
    (pace::even_mark(w, now), pace::burn(w, now).map(|b| pace::burn_text(&b)))
}

/// A row's warning: the first of the tool's limits being spent too fast, else
/// its latest limit change.
fn tool_alert(wins: &[Win], who: &str, r: Option<&UsageReport>, now: u64) -> Option<String> {
    wins.iter()
        .filter(|w| w.who == who)
        .find_map(|w| pace::burn(w, now).filter(|b| b.runs_out_in > 0).map(|b| format!("{}: {}", w.label, pace::burn_text(&b))))
        .or_else(|| change_alert(r, who, now))
}

/// `agy:gemini:5h`, as `pace::windows` names Antigravity's limits.
fn agy_id(family: &str, window: &str) -> String {
    format!("agy:{}:{}", family.to_lowercase().replace(' ', "-"), if window.is_empty() { "quota" } else { window })
}

/// The tool's limit changes of the last week, for its row: the newest title.
fn change_alert(r: Option<&UsageReport>, who: &str, now: u64) -> Option<String> {
    r?.findings.iter().find(|f| f.who == who && now.saturating_sub(f.at) <= 7 * 86_400).map(|f| f.title.clone())
}

fn pane(title: &str, summary: String) -> Item {
    Item::Pane { title: title.into(), summary, open: false }
}

/// Marks the pane called `open` as open and drops what the closed ones hold.
pub fn fold(items: Vec<Item>, open: Option<&str>) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len());
    // Until the first pane, everything shows.
    let mut showing = true;
    for it in items {
        match it {
            Item::Pane { title, summary, .. } => {
                showing = open == Some(title.as_str());
                out.push(Item::Pane { title, summary, open: showing });
            }
            it if showing => out.push(it),
            _ => {}
        }
    }
    out
}

/// The title of the `n`th pane among `items`.
pub fn pane_title(items: &[Item], n: usize) -> Option<&str> {
    items.iter().filter_map(|it| if let Item::Pane { title, .. } = it { Some(title.as_str()) } else { None }).nth(n)
}

/// The pane a page opens with: Antigravity's first model family, as its
/// limits are all in panes; none elsewhere.
pub fn first_pane(page: Page, items: &[Item]) -> Option<String> {
    if page != Page::Antigravity {
        return None;
    }
    pane_title(items, 0).filter(|t| t.ends_with(" models")).map(str::to_string)
}

/// A pane listing the tool's limit changes of the last 30 days.
fn changes_items(r: Option<&UsageReport>, who: &str, now: u64, out: &mut Vec<Item>) {
    let Some(r) = r else { return };
    let mine: Vec<_> = r.findings.iter().filter(|f| f.who == who).collect();
    if mine.is_empty() {
        return;
    }
    out.push(pane("Limit changes", if mine.len() == 1 { "1 lately".into() } else { format!("{} lately", mine.len()) }));
    for f in mine {
        out.push(Item::Alert(format!("{} · {}\n{}", fmt_when(f.at, now), f.title, f.body)));
    }
}

// ------------------------------------------------------------------ details

/// The days chart and its totals; `priced` shows dollars, else tokens.
fn days_items(u: &ToolUsage, priced: bool, out: &mut Vec<Item>) {
    let value = |t: &Tally| if priced { t.cost } else { t.tokens() as f64 };
    let max = u.days.iter().map(|(_, t)| value(t)).fold(0.0, f64::max);
    let last = u.days.len().saturating_sub(1);
    out.push(Item::Days(
        u.days
            .iter()
            .enumerate()
            .map(|(i, (d, t))| {
                let label = if i == last { "Today".to_string() } else { usage::weekday(*d).to_string() };
                (label, if max > 0.0 { value(t) / max } else { 0.0 }, i == last)
            })
            .collect(),
    ));
    let w = week(u);
    let figure = |t: &Tally| {
        if priced {
            format!("{} · {} tokens", usage::fmt_usd(t.cost), usage::fmt_tokens(t.tokens()))
        } else {
            format!("{} tokens", usage::fmt_tokens(t.tokens()))
        }
    };
    out.push(Item::Pair("Today".into(), format!("{} · {} calls", figure(&u.today), u.today.requests)));
    out.push(Item::Pair("7 days".into(), format!("{} · {} calls", figure(&w), w.requests)));
    if let Some((d, t)) = u.days.iter().max_by(|a, b| value(&a.1).total_cmp(&value(&b.1))).filter(|(_, t)| value(t) > 0.0) {
        let shown = if priced { usage::fmt_usd(t.cost) } else { format!("{} tokens", usage::fmt_tokens(t.tokens())) };
        let month = MONTHS[((d / 100 % 100) as usize).clamp(1, 12) - 1];
        out.push(Item::Pair("Busiest day".into(), format!("{} {} {month} · {shown}", usage::weekday(*d), d % 100)));
    }
}

fn tokens_items(u: &ToolUsage, out: &mut Vec<Item>) {
    let w = week(u);
    if w.tokens() == 0 {
        return;
    }
    out.push(pane("Token types", format!("{} tokens", usage::fmt_tokens(w.tokens()))));
    out.push(Item::Pair("Input".into(), usage::fmt_tokens(w.input)));
    out.push(Item::Pair("Output".into(), usage::fmt_tokens(w.output)));
    if w.cache_write > 0 {
        out.push(Item::Pair("Cache write".into(), usage::fmt_tokens(w.cache_write)));
    }
    out.push(Item::Pair("Cache read".into(), format!("{} · {:.0}% of input", usage::fmt_tokens(w.cache_read), w.cache_share() * 100.0)));
}

fn breakdown(title: &str, list: &[(String, Tally)], priced: bool, name: impl Fn(&str) -> String, out: &mut Vec<Item>) {
    if list.is_empty() {
        return;
    }
    // Closed, the pane names the biggest and its share of the week.
    let size = |t: &Tally| if priced && t.cost > 0.0 { t.cost } else { t.tokens() as f64 };
    let total: f64 = list.iter().map(|(_, t)| size(t)).sum();
    let summary = match list.iter().max_by(|a, b| size(&a.1).total_cmp(&size(&b.1))) {
        Some((k, t)) if total > 0.0 => format!("{} {:.0}%", name(k), size(t) / total * 100.0),
        _ => String::new(),
    };
    out.push(pane(title, summary));
    for (k, t) in list.iter().take(5) {
        let v = if priced && t.cost > 0.0 {
            format!("{} · {} tokens", usage::fmt_usd(t.cost), usage::fmt_tokens(t.tokens()))
        } else {
            format!("{} tokens", usage::fmt_tokens(t.tokens()))
        };
        out.push(Item::Pair(name(k), v));
    }
    if list.len() > 5 {
        out.push(Item::Note(format!("and {} more", list.len() - 5)));
    }
}

/// The panes every tool's page ends with: the week by day, model, project
/// and token type, then the small print in `about`.
fn week_panes(u: &ToolUsage, name: impl Fn(&str) -> String, about: Vec<String>, out: &mut Vec<Item>) {
    out.push(pane("Daily cost", format!("{} this week", usage::fmt_usd(week(u).cost))));
    days_items(u, true, out);
    breakdown("By model", &u.week_models, true, name, out);
    breakdown("By project", &u.week_projects, true, str::to_string, out);
    tokens_items(u, out);
    out.push(pane("About these figures", String::new()));
    out.push(Item::Note("Daily cost and the breakdowns cover the last 7 days.".into()));
    for a in about {
        out.push(Item::Note(a));
    }
}

fn ago(secs: u64) -> String {
    if secs < 3600 { format!("{}m", (secs / 60).max(1)) } else if secs < 172_800 { format!("{}h {}m", secs / 3600, secs / 60 % 60) } else { format!("{}d", secs / 86_400) }
}

/// A detail page, or None when its data is gone (a removed key).
pub fn detail(page: Page, r: Option<&UsageReport>, cl: &ClaudeLimits, api: &[ProviderUsage], now: u64) -> Option<Vec<Item>> {
    let mut out = Vec::new();
    let wins = pace::windows(r, cl, now);
    match page {
        Page::History => return None,
        Page::Claude => {
            let today = r.map(|r| r.claude.today.cost).unwrap_or(0.0);
            out.push(Item::Title { name: "Claude Code".into(), right: format!("{} today", usage::fmt_usd(today)) });
            out.push(Item::Section("Plan limits".into()));
            let ws = claude_windows(cl);
            if ws.is_empty() {
                out.push(Item::Line("None yet. They show once the companion Claude Code mod is installed and Claude has answered once.".into()));
            }
            for w in &ws {
                let pct = used_now(w.percent, w.resets_at, now);
                let (mark, burn) = pace_of(&wins, &format!("claude:{}", w.kind), now);
                out.push(Item::Meter { name: limits::window_label(&w.kind), value: format!("{:.0}% left", left_of(pct)), frac: left_of(pct) / 100.0, tone: Tone::of_left(left_of(pct)), mark });
                out.push(Item::Line(resets_line(w.resets_at, now)));
                if let Some(b) = burn {
                    out.push(Item::Alert(b));
                }
            }
            let mut about = Vec::new();
            if !ws.is_empty() {
                about.push(format!("Limits are as of the last Claude reply, {} ago. The tick on a bar is where an even pace would be by now.", ago(now.saturating_sub(cl.as_of))));
            }
            about.push("Cost is what these tokens would cost at Anthropic's API list prices, from Claude Code's own logs. A plan is billed flat.".into());
            changes_items(r, "Claude", now, &mut out);
            match r {
                Some(r) => week_panes(&r.claude, super::model_name, about, &mut out),
                None => {
                    out.push(pane("About these figures", String::new()));
                    out.extend(about.into_iter().map(Item::Note));
                }
            }
        }
        Page::Codex => {
            let r = r?;
            let l = r.codex_limits.as_ref();
            let plan = l.and_then(|l| l.plan.as_deref()).map(plan_name).unwrap_or_default();
            let right = if plan.is_empty() { format!("{} today", usage::fmt_usd(r.codex.today.cost)) } else { format!("{plan} · {} today", usage::fmt_usd(r.codex.today.cost)) };
            out.push(Item::Title { name: "ChatGPT".into(), right });
            out.push(Item::Section("Plan limits".into()));
            let mut about = Vec::new();
            match l {
                Some(l) => {
                    for (i, lim) in [&l.primary, &l.secondary].into_iter().enumerate() {
                        let Some(lim) = lim else { continue };
                        let (mark, burn) = pace_of(&wins, &format!("codex:{i}"), now);
                        let pct = used_now(lim.used_percent, lim.resets_at, now);
                        let mut name = super::window_name(lim.window_minutes);
                        if let Some(c) = name.get_mut(0..1) {
                            c.make_ascii_uppercase();
                        }
                        out.push(Item::Meter { name, value: format!("{:.0}% left", left_of(pct)), frac: left_of(pct) / 100.0, tone: Tone::of_left(left_of(pct)), mark });
                        out.push(Item::Line(resets_line(lim.resets_at, now)));
                        if let Some(b) = burn {
                            out.push(Item::Alert(b));
                        }
                    }
                    about.push(format!("Limits are as of ChatGPT’s last Codex run, {} ago.", ago(now.saturating_sub(l.as_of))));
                }
                None => out.push(Item::Line("No limit in ChatGPT’s Codex logs yet.".into())),
            }
            about.push("Cost is what these tokens would cost at OpenAI's API list prices (prompts up to 272K tokens), from Codex's own logs. A ChatGPT plan is billed flat.".into());
            changes_items(Some(r), "ChatGPT", now, &mut out);
            week_panes(&r.codex, str::to_string, about, &mut out);
        }
        Page::Antigravity => {
            let r = r?;
            let q = r.antigravity_quota.as_ref();
            let today = usage::fmt_usd(r.antigravity.today.cost);
            let right = match q.and_then(|q| q.plan.as_deref()) {
                Some(p) => format!("{p} · {today} today"),
                None => format!("{today} today"),
            };
            out.push(Item::Title { name: "Antigravity".into(), right });
            let mut about = Vec::new();
            match q {
                Some(q) => {
                    let mut families: Vec<&str> = Vec::new();
                    for f in &q.quotas {
                        if !families.contains(&f.family.as_str()) {
                            families.push(&f.family);
                        }
                    }
                    for fam in families {
                        // The family's limits, then its pane's head: closed, it
                        // shows what is left of each, and a mark if one runs out early.
                        let mut body = Vec::new();
                        let mut lefts = Vec::new();
                        let mut early = false;
                        let mut qs: Vec<_> = q.quotas.iter().filter(|f| f.family == fam).collect();
                        // 5-hour before weekly.
                        qs.sort_by_key(|f| if f.window == "5h" { 0 } else { 1 });
                        for f in qs {
                            let pct = used_now(100.0 - f.left_percent, f.resets_at, now);
                            let name = match f.window.as_str() {
                                "5h" => "5-hour".to_string(),
                                "weekly" => "Weekly".to_string(),
                                "" => "Quota".to_string(),
                                w => w.to_string(),
                            };
                            let (mark, burn) = pace_of(&wins, &agy_id(&f.family, &f.window), now);
                            lefts.push(left_of(pct));
                            body.push(Item::Meter { name, value: format!("{:.0}% left", left_of(pct)), frac: left_of(pct) / 100.0, tone: Tone::of_left(left_of(pct)), mark });
                            if f.started(q.as_of) {
                                body.push(Item::Line(resets_line(f.resets_at, now)));
                            } else {
                                let length = match f.window.as_str() {
                                    "5h" => "5 hours",
                                    "weekly" => "7 days",
                                    _ => "its window",
                                };
                                body.push(Item::Line(format!("Not started: it opens with your first request and resets {length} later")));
                            }
                            if let Some(b) = burn {
                                early = true;
                                body.push(Item::Alert(b));
                            }
                        }
                        let least = lefts.iter().copied().fold(100.0, f64::min);
                        let summary = format!("{}{least:.0}% left", if early { "⚠︎ " } else { "" });
                        out.push(pane(&format!("{fam} models"), summary));
                        out.append(&mut body);
                    }
                    let c = &q.credits;
                    if c.ai.is_some() || c.prompt.is_some() || c.flow.is_some() {
                        let n = c.ai.or(c.prompt).or(c.flow).map(|n| n.to_string()).unwrap_or_default();
                        out.push(pane("Credits", n));
                    }
                    if let Some(ai) = c.ai {
                        let min = if c.ai_minimum > 0 { format!(" · {} needed to use", c.ai_minimum) } else { String::new() };
                        out.push(Item::Pair("Google AI credits".into(), format!("{ai}{min}")));
                    }
                    if let Some(p) = c.prompt {
                        out.push(Item::Pair("Prompt credits".into(), p.to_string()));
                    }
                    if let Some(f) = c.flow {
                        out.push(Item::Pair("Flow credits".into(), f.to_string()));
                    }
                    about.push(format!("Limits are from the Antigravity hub, {} ago.", ago(now.saturating_sub(q.as_of))));
                }
                None => out.push(Item::Line("Limits show while `agy --hub` is running.".into())),
            }
            about.push("Cost is what these tokens would cost at the Gemini API's (or the model maker's) list prices, from Antigravity's own records. A Google AI plan is billed flat.".into());
            changes_items(Some(r), "Antigravity", now, &mut out);
            week_panes(&r.antigravity, str::to_string, about, &mut out);
        }
        Page::Api(i) => {
            let a = api.get(i)?;
            out.push(Item::Title { name: a.provider.name().into(), right: "API key".into() });
            if let Some(e) = &a.error {
                out.push(Item::Line(format!("Couldn’t read: {e}")));
            } else if a.provider.is_credit() {
                if let (Some(left), Some(credits)) = (a.left(), a.credits) {
                    let frac = if credits > 0.0 { (left / credits).clamp(0.0, 1.0) } else { 0.0 };
                    out.push(Item::Meter {
                        name: "Credit left".into(),
                        value: usage::fmt_usd(left),
                        frac,
                        tone: if a.alarming() { Tone::Bad } else { Tone::of_left(frac * 100.0) },
                        mark: None,
                    });
                    out.push(Item::Pair("Bought".into(), usage::fmt_usd(credits)));
                    out.push(Item::Pair("Spent".into(), usage::fmt_usd(a.spent.unwrap_or(credits - left))));
                } else {
                    out.push(Item::Line("No credit figures in the answer.".into()));
                }
                if let Some(l) = a.limit {
                    out.push(Item::Pair("Alert below".into(), usage::fmt_usd(l)));
                }
            } else {
                let spent = a.spent.unwrap_or(0.0);
                match a.limit.filter(|l| *l > 0.0) {
                    Some(l) => {
                        let left = left_of(spent / l * 100.0);
                        out.push(Item::Meter { name: "Budget left this month".into(), value: usage::fmt_usd((l - spent).max(0.0)), frac: left / 100.0, tone: Tone::of_left(left), mark: None });
                        out.push(Item::Pair("Budget".into(), usage::fmt_usd(l)));
                        out.push(Item::Pair("Spent".into(), format!("{} · {:.0}%", usage::fmt_usd(spent), 100.0 - left)));
                    }
                    None => out.push(Item::Pair("Spent this month".into(), usage::fmt_usd(spent))),
                }
            }
            out.push(Item::Note(format!(
                "Read from {}'s API every 15 minutes, with the key kept in your Keychain.",
                a.provider.name()
            )));
        }
    }
    Some(out)
}

// ------------------------------------------------------------------ views

/// The Usage tab's views.
pub struct UsageUi {
    pub big: Retained<NSTextField>,
    pub sub: Retained<NSTextField>,
    pub updated: Retained<NSTextField>,
    pub overview: Retained<NSStackView>,
    pub rows: Retained<NSStackView>,
    pub detail: Retained<NSStackView>,
    pub items: Retained<NSStackView>,
    scroll: Retained<NSScrollView>,
    scroll_height: Retained<NSLayoutConstraint>,
    pub api_empty: Retained<NSTextField>,
    pub api_remove: Retained<NSButton>,
    shown_rows: RefCell<Vec<Row>>,
    shown_items: RefCell<Option<(Page, Vec<Item>)>>,
}

impl UsageUi {
    pub fn new(
        big: Retained<NSTextField>,
        sub: Retained<NSTextField>,
        updated: Retained<NSTextField>,
        overview: Retained<NSStackView>,
        rows: Retained<NSStackView>,
        detail: Retained<NSStackView>,
        items: Retained<NSStackView>,
        scroll: Retained<NSScrollView>,
        scroll_height: Retained<NSLayoutConstraint>,
        api_empty: Retained<NSTextField>,
        api_remove: Retained<NSButton>,
    ) -> Self {
        UsageUi {
            big, sub, updated, overview, rows, detail, items, scroll, scroll_height, api_empty, api_remove,
            shown_rows: RefCell::default(),
            shown_items: RefCell::default(),
        }
    }
}

/// The detail page's items in a scroll view, so a long page fits on screen.
/// Returns the scroll view, its height constraint and the items' stack.
pub fn detail_scroller(mtm: MainThreadMarker) -> (Retained<NSScrollView>, Retained<NSLayoutConstraint>, Retained<NSStackView>) {
    let items = vstack(mtm, &[], 6.0);
    items.setTranslatesAutoresizingMaskIntoConstraints(false);
    let doc = FlippedView::new(mtm);
    doc.setTranslatesAutoresizingMaskIntoConstraints(false);
    doc.addSubview(&items);
    items.leadingAnchor().constraintEqualToAnchor(&doc.leadingAnchor()).setActive(true);
    items.topAnchor().constraintEqualToAnchor(&doc.topAnchor()).setActive(true);
    items.bottomAnchor().constraintEqualToAnchor(&doc.bottomAnchor()).setActive(true);
    items.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
    let scroll = NSScrollView::new(mtm);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    // An overlay bar lies over the page; the other kind (shown with a mouse
    // attached) takes its width from the page and pushes a long one aside.
    scroll.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
    scroll.setDrawsBackground(false);
    scroll.setDocumentView(Some(&doc));
    let clip = scroll.contentView();
    doc.leadingAnchor().constraintEqualToAnchor(&clip.leadingAnchor()).setActive(true);
    doc.topAnchor().constraintEqualToAnchor(&clip.topAnchor()).setActive(true);
    doc.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
    scroll.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
    let height = scroll.heightAnchor().constraintEqualToConstant(300.0);
    height.setActive(true);
    (scroll, height, items)
}

/// The tallest a detail page gets: what the screen leaves under the tabs.
fn max_detail_height(mtm: MainThreadMarker) -> f64 {
    let screen = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame().size.height).unwrap_or(800.0);
    (screen - 240.0).clamp(280.0, 620.0)
}

fn clear(stack: &NSStackView) {
    for v in stack.arrangedSubviews().iter() {
        stack.removeArrangedSubview(&v);
        v.removeFromSuperview();
    }
}

fn meter(mtm: MainThreadMarker, name: &str, value: &str, frac: Option<f64>, tone: Tone, mark: Option<f64>, name_size: f64) -> Retained<NSStackView> {
    // What is left of a limit or credit runs down from full as the page shows; anything else grows.
    let drain = mark.is_some() || value.contains("left") || name.contains("left");
    meter_with_icon(mtm, None, name, value, frac, tone, mark, name_size, drain)
}

/// A meter whose name has the tool's app icon in front of it.
#[allow(clippy::too_many_arguments)]
fn meter_with_icon(mtm: MainThreadMarker, icon: Option<&str>, name: &str, value: &str, frac: Option<f64>, tone: Tone, mark: Option<f64>, name_size: f64, drain: bool) -> Retained<NSStackView> {
    let n = label(mtm, name, name_size, &NSColor::labelColor(), weight_medium());
    let v = label(mtm, value, name_size, &NSColor::labelColor(), weight_medium());
    v.setFont(Some(&mono_font(name_size)));
    v.setAlignment(NSTextAlignment::Right);
    let head = spread_row(mtm, &n, &v);
    if let Some(tool) = icon {
        head.insertArrangedSubview_atIndex(&crate::icons::view(mtm, tool, 20.0), 0);
    }
    head.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
    let bar = BarView::new(mtm, CONTENT_W, 6.0);
    bar.set_segments(vec![(frac.unwrap_or(0.0).clamp(0.0, 1.0), tone.color())]);
    bar.set_mark(mark);
    bar.set_drain(drain);
    bar.setHidden(frac.is_none());
    vstack(mtm, &[&head, &bar], 5.0)
}

/// One overview row: name and figure, the bar, a caption; the whole row is a
/// button that opens the tool's page.
fn row_view(mtm: MainThreadMarker, row: &Row, tag: isize, target: &AnyObject) -> Retained<NSView> {
    let icon = match row.page {
        Page::Claude => Some("Claude"),
        Page::Codex => Some("ChatGPT"),
        Page::Antigravity => Some("Antigravity"),
        Page::Api(_) | Page::History => None,
    };
    let m = meter_with_icon(mtm, icon, &row.name, &row.figure, row.frac, row.tone, row.mark, 13.0, true);
    let caption = label(mtm, &row.caption, 12.0, &NSColor::secondaryLabelColor(), weight_regular());
    caption.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    caption.setContentCompressionResistancePriority_forOrientation(250.0, NSLayoutConstraintOrientation::Horizontal);
    m.addArrangedSubview(&caption);
    if let Some(a) = &row.alert {
        let l = wrapping(mtm, 11.0, &NSColor::systemOrangeColor());
        set_text(&l, &format!("⚠︎ {a}"));
        m.addArrangedSubview(&l);
    }
    m.setCustomSpacing_afterView(4.0, &*m.arrangedSubviews().objectAtIndex(1));
    // A clear button over the whole row takes the click.
    let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(""), Some(target), Some(sel!(openUsagePage:)), mtm) };
    b.setBordered(false);
    b.setTransparent(true);
    b.setTag(tag);
    b.setToolTip(Some(&NSString::from_str(&format!("Details for {}", row.name))));
    b.setTranslatesAutoresizingMaskIntoConstraints(false);
    m.addSubview(&b);
    for (a, c) in [(b.leadingAnchor(), m.leadingAnchor()), (b.trailingAnchor(), m.trailingAnchor())] {
        a.constraintEqualToAnchor(&c).setActive(true);
    }
    for (a, c) in [(b.topAnchor(), m.topAnchor()), (b.bottomAnchor(), m.bottomAnchor())] {
        a.constraintEqualToAnchor(&c).setActive(true);
    }
    // A hairline above each row, as in a list.
    let boxed = crate::views::BoxView::wrap(mtm, &m, crate::views::BoxStyle::Line, (10.0, 0.0, 10.0, 0.0));
    boxed.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
    Retained::into_super(boxed)
}

fn item_view(mtm: MainThreadMarker, item: &Item, target: &AnyObject) -> Retained<NSView> {
    let secondary = NSColor::secondaryLabelColor();
    match item {
        Item::Title { name, right } => {
            let n = label(mtm, name, 20.0, &NSColor::labelColor(), weight_medium());
            let r = label(mtm, right, 12.0, &secondary, weight_regular());
            let row = spread_row(mtm, &n, &r);
            row.setAlignment(objc2_app_kit::NSLayoutAttribute::FirstBaseline);
            row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            Retained::into_super(row)
        }
        Item::Section(t) => Retained::into_super(Retained::into_super(super::section_title(mtm, t))),
        // Its button is added in `render`, which knows the pane's number.
        Item::Pane { title, summary, open } => {
            let chevron = objc2_app_kit::NSImageView::new(mtm);
            let symbol = if *open { "chevron.down" } else { "chevron.right" };
            if let Some(img) = objc2_app_kit::NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(symbol), None) {
                chevron.setImage(Some(&img));
            }
            let tint = if *open { NSColor::controlAccentColor() } else { NSColor::tertiaryLabelColor() };
            chevron.setContentTintColor(Some(&tint));
            chevron.widthAnchor().constraintEqualToConstant(12.0).setActive(true);
            let t = label(mtm, title, 12.0, &NSColor::labelColor(), weight_medium());
            t.setContentHuggingPriority_forOrientation(750.0, NSLayoutConstraintOrientation::Horizontal);
            // The summary takes the rest of the row and sits at its right end.
            let s = label(mtm, summary, 11.0, &secondary, weight_regular());
            s.setAlignment(NSTextAlignment::Right);
            s.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            s.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
            s.setContentCompressionResistancePriority_forOrientation(250.0, NSLayoutConstraintOrientation::Horizontal);
            let row = hstack(mtm, &[&*chevron as &NSView, &t, &s], 6.0);
            row.setAlignment(objc2_app_kit::NSLayoutAttribute::CenterY);
            let boxed = crate::views::BoxView::wrap(mtm, &row, crate::views::BoxStyle::Line, (9.0, 0.0, 9.0, 0.0));
            boxed.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            Retained::into_super(boxed)
        }
        Item::Meter { name, value, frac, tone, mark } => Retained::into_super(meter(mtm, name, value, Some(*frac), *tone, *mark, 12.0)),
        Item::Alert(t) => {
            let l = wrapping(mtm, 11.0, &NSColor::systemOrangeColor());
            set_text(&l, &format!("⚠︎ {t}"));
            Retained::into_super(Retained::into_super(l))
        }
        Item::Line(t) => {
            let l = wrapping(mtm, 11.0, &secondary);
            set_text(&l, t);
            Retained::into_super(Retained::into_super(l))
        }
        Item::Note(t) => {
            let l = wrapping(mtm, 10.0, &NSColor::tertiaryLabelColor());
            set_text(&l, t);
            Retained::into_super(Retained::into_super(l))
        }
        Item::Pair(k, v) => {
            let k = label(mtm, k, 12.0, &secondary, weight_regular());
            k.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            let v = label(mtm, v, 12.0, &NSColor::labelColor(), weight_regular());
            v.setAlignment(NSTextAlignment::Right);
            let row = spread_row(mtm, &k, &v);
            row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            Retained::into_super(row)
        }
        Item::Days(days) => {
            let d = DaysView::new(mtm, CONTENT_W, 64.0);
            d.set_days(days.clone());
            Retained::into_super(d)
        }
        Item::Switch { id, labels, selected } => {
            let names: Vec<Retained<NSString>> = labels.iter().map(|l| NSString::from_str(l)).collect();
            let c = unsafe {
                objc2_app_kit::NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                    &objc2_foundation::NSArray::from_retained_slice(&names),
                    objc2_app_kit::NSSegmentSwitchTracking::SelectOne,
                    Some(target),
                    Some(sel!(historySwitch:)),
                    mtm,
                )
            };
            c.setTag(*id);
            c.setSegmentDistribution(objc2_app_kit::NSSegmentDistribution::FillEqually);
            c.setSelectedSegment(*selected as isize);
            c.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            for i in 0..labels.len() {
                c.setWidth_forSegment(0.0, i as isize);
            }
            Retained::into_super(Retained::into_super(c))
        }
        Item::Big(figure, sub) => {
            let f = label(mtm, "", 30.0, &NSColor::labelColor(), super::weight_semibold());
            // The headline over the history bars counts up as they fill in.
            crate::anim::count(&f, figure, 0.1, crate::views::STACK_SECS, crate::anim::Curve::SpeedUp);
            let s = label(mtm, sub, 12.0, &secondary, weight_regular());
            Retained::into_super(vstack(mtm, &[&f, &s], 0.0))
        }
        Item::Stack(days) => {
            let colors = HISTORY_TOOLS.iter().map(|t| super::tool_color(t.1)).collect();
            let v = StackBarsView::new(mtm, CONTENT_W, 90.0, colors);
            v.set_days(days.clone());
            Retained::into_super(v)
        }
        Item::Ends(a, b) => {
            let a = label(mtm, a, 10.0, &NSColor::tertiaryLabelColor(), weight_regular());
            let b = label(mtm, b, 10.0, &NSColor::tertiaryLabelColor(), weight_regular());
            let row = spread_row(mtm, &a, &b);
            row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            Retained::into_super(row)
        }
        Item::Legend(tools) => {
            let row = hstack(mtm, &[], 4.0);
            for i in tools {
                let Some((name, color)) = HISTORY_TOOLS.get(*i) else { continue };
                let dot = label(mtm, "■", 10.0, &super::tool_color(color), weight_regular());
                let text = label(mtm, name, 11.0, &secondary, weight_regular());
                row.addArrangedSubview(&dot);
                row.addArrangedSubview(&text);
                row.setCustomSpacing_afterView(12.0, &text);
            }
            Retained::into_super(row)
        }
        Item::Heat { weeks, cells } => {
            let v = HeatView::new(mtm, CONTENT_W, *weeks);
            v.set_cells(cells.clone());
            Retained::into_super(v)
        }
    }
}

/// Draws the tab: the overview, or `page` when one is open. Returns the page
/// actually shown (None if `page`'s data is gone).
pub fn render(
    u: &UsageUi,
    page: Option<Page>,
    r: Option<&UsageReport>,
    cl: &ClaudeLimits,
    api: &[ProviderUsage],
    history: Option<(&crate::history::History, usize, usize)>,
    open_pane: Option<&str>,
    now: u64,
    target: &AnyObject,
) -> Option<Page> {
    let mtm = MainThreadMarker::from(&*u.rows);
    let page = page.and_then(|p| {
        let items = match (p, history) {
            (Page::History, Some((h, view, range))) => Some(history_items(h, view, range, now)),
            (Page::History, None) => None,
            _ => detail(p, r, cl, api, now).map(|items| fold(items, open_pane)),
        };
        items.map(|items| (p, items))
    });
    u.overview.setHidden(page.is_some());
    u.detail.setHidden(page.is_none());

    if let Some((p, items)) = page {
        let mut shown = u.shown_items.borrow_mut();
        if shown.as_ref() != Some(&(p, items.clone())) {
            clear(&u.items);
            let mut prev: Option<(Retained<NSView>, &Item)> = None;
            let mut panes = 0;
            for it in &items {
                let v = item_view(mtm, it, target);
                u.items.addArrangedSubview(&v);
                if let Item::Pane { title, open, .. } = it {
                    // A clear button over the whole head opens or closes it.
                    let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(""), Some(target), Some(sel!(toggleDetailPane:)), mtm) };
                    b.setBordered(false);
                    b.setTransparent(true);
                    b.setTag(panes);
                    panes += 1;
                    b.setToolTip(Some(&NSString::from_str(&format!("{} {title}", if *open { "Close" } else { "Open" }))));
                    b.setTranslatesAutoresizingMaskIntoConstraints(false);
                    v.addSubview(&b);
                    for (a, c) in [(b.leadingAnchor(), v.leadingAnchor()), (b.trailingAnchor(), v.trailingAnchor())] {
                        a.constraintEqualToAnchor(&c).setActive(true);
                    }
                    for (a, c) in [(b.topAnchor(), v.topAnchor()), (b.bottomAnchor(), v.bottomAnchor())] {
                        a.constraintEqualToAnchor(&c).setActive(true);
                    }
                }
                // More room before a section, less under a meter.
                if let Some((pv, pit)) = &prev {
                    let gap = match (pit, it) {
                        (Item::Pane { .. }, Item::Pane { .. }) => 0.0,
                        (Item::Title { .. }, Item::Pane { .. }) => 12.0,
                        (_, Item::Pane { .. }) => 14.0,
                        (Item::Pane { .. }, _) => 0.0,
                        (_, Item::Section(_)) => 18.0,
                        (Item::Title { .. }, Item::Switch { .. }) => 10.0,
                        (Item::Title { .. }, _) => 12.0,
                        (Item::Meter { .. }, Item::Line(_) | Item::Alert(_)) => 3.0,
                        (Item::Line(_), Item::Alert(_)) => 2.0,
                        (Item::Alert(_), Item::Meter { .. }) => 12.0,
                        (Item::Line(_), Item::Meter { .. }) => 12.0,
                        (Item::Days(_), _) => 10.0,
                        (Item::Switch { .. }, _) => 12.0,
                        (Item::Big(..), _) => 12.0,
                        (Item::Stack(_) | Item::Heat { .. }, Item::Ends(..)) => 3.0,
                        (Item::Ends(..) | Item::Legend(_), _) => 10.0,
                        _ => 6.0,
                    };
                    u.items.setCustomSpacing_afterView(gap, pv);
                }
                prev = Some((v, it));
            }
            let new_page = shown.as_ref().map(|(sp, _)| *sp) != Some(p);
            *shown = Some((p, items));
            u.items.layoutSubtreeIfNeeded();
            let h = u.items.fittingSize().height;
            u.scroll_height.setConstant(h.min(max_detail_height(mtm)));
            if new_page {
                u.scroll.contentView().scrollToPoint(NSPoint::new(0.0, 0.0));
                u.scroll.reflectScrolledClipView(&u.scroll.contentView());
            }
        }
        return Some(p);
    }

    // Overview.
    *u.shown_items.borrow_mut() = None;
    match r {
        Some(r) => {
            let tools = [&r.claude, &r.codex, &r.antigravity];
            let today: u64 = tools.iter().map(|u| u.today.tokens()).sum();
            crate::anim::count(&u.big, &usage::fmt_tokens(today), 0.0, 1.0, crate::anim::Curve::Out);
            crate::anim::count(&u.sub, &format!("tokens today · {} at API prices", usage::fmt_usd(r.today_cost())), 0.0, 1.0, crate::anim::Curve::Out);
            let w: u64 = tools.iter().flat_map(|u| u.days.iter()).map(|(_, t)| t.tokens()).sum();
            let ago = now.saturating_sub(r.scanned_at) / 60;
            let ago = if ago == 0 { "updated just now".to_string() } else { format!("updated {ago}m ago") };
            set_text(&u.updated, "Left in your plans");
            u.big.setToolTip(Some(&NSString::from_str(&format!("7 days: {} tokens · {ago}", usage::fmt_tokens(w)))));
        }
        None => {
            set_text(&u.big, "…");
            set_text(&u.sub, "reading the logs");
        }
    }
    u.api_empty.setHidden(!api.is_empty());
    u.api_remove.setHidden(api.is_empty());
    let rows = overview(r, cl, api, now);
    let mut shown = u.shown_rows.borrow_mut();
    if *shown != rows {
        clear(&u.rows);
        for (i, row) in rows.iter().enumerate() {
            u.rows.addArrangedSubview(&row_view(mtm, row, i as isize, target));
        }
        *shown = rows;
    }
    None
}

/// The title of the pane whose head has `tag`, on the page now shown.
pub fn pane_of_tag(u: &UsageUi, tag: isize) -> Option<String> {
    let shown = u.shown_items.borrow();
    pane_title(&shown.as_ref()?.1, usize::try_from(tag).ok()?).map(str::to_string)
}

/// The page behind the overview row with `tag`.
pub fn page_of_row(u: &UsageUi, tag: isize) -> Option<Page> {
    u.shown_rows.borrow().get(usize::try_from(tag).ok()?).map(|r| r.page)
}

pub fn back_button(mtm: MainThreadMarker, target: &AnyObject) -> Retained<NSStackView> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str("Back"), Some(target), Some(sel!(usageBack:)), mtm) };
    if let Some(img) = objc2_app_kit::NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str("chevron.left"), None) {
        b.setImage(Some(&img));
        b.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageLeading);
    }
    b.setBordered(false);
    b.setContentTintColor(Some(&NSColor::controlAccentColor()));
    hstack(mtm, &[&b], 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agyhub::{AgyStatus, Credits, Quota};
    use crate::limits::Window;
    use crate::usage::{CodexLimits, Limit};

    const NOW: u64 = 1_797_000_000;

    fn report() -> UsageReport {
        let t = |cost: f64, tokens: u64| Tally { input: tokens, cost, requests: 1, ..Default::default() };
        let mut r = UsageReport::default();
        r.claude.days = (0..7).map(|i| (20261130 + i, t(i as f64, 1000))).collect();
        r.claude.today = t(6.0, 1000);
        r.claude.week_models = vec![("claude-opus-5-5".into(), t(21.0, 7000))];
        r.codex_limits = Some(CodexLimits {
            plan: Some("free".into()),
            primary: Some(Limit { used_percent: 11.0, window_minutes: 43_200, resets_at: NOW + 3 * 86_400 }),
            secondary: None,
            as_of: NOW - 600,
        });
        r.antigravity_quota = Some(AgyStatus {
            plan: Some("Google AI Pro".into()),
            quotas: vec![
                Quota { family: "Gemini".into(), window: "weekly".into(), left_percent: 60.0, resets_at: NOW + 86_400 * 2 },
                Quota { family: "Gemini".into(), window: "5h".into(), left_percent: 100.0, resets_at: NOW + 3600 },
            ],
            credits: Credits { ai: Some(0), ai_minimum: 50, prompt: Some(500), flow: Some(100), ..Default::default() },
            banked: Vec::new(),
            as_of: NOW,
        });
        r
    }

    #[test]
    fn overview_has_a_row_per_tool_with_its_tightest_limit() {
        let mut cl = ClaudeLimits::default();
        cl.record(
            vec![
                Window { kind: "five_hour".into(), percent: 82.0, resets_at: NOW + 7800 },
                Window { kind: "seven_day".into(), percent: 38.0, resets_at: NOW + 4 * 86_400 },
            ],
            NOW,
        );
        let rows = overview(Some(&report()), &cl, &[], NOW);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Claude Code", "ChatGPT", "Antigravity"]);
        assert_eq!(rows[0].figure, "18%");
        assert_eq!(rows[0].frac, Some(0.18));
        assert_eq!(rows[0].tone, Tone::Bad);
        assert!(rows[0].caption.starts_with("5-hour · resets in 2h 10m"), "{}", rows[0].caption);
        assert_eq!(rows[1].figure, "89%");
        assert_eq!(rows[1].tone, Tone::Good);
        // Antigravity: the weekly window, 40% used, beats the unused 5-hour one.
        assert_eq!(rows[2].figure, "60%");
        assert!(rows[2].caption.starts_with("Gemini weekly"), "{}", rows[2].caption);
    }

    #[test]
    fn a_window_past_its_reset_counts_as_empty() {
        let mut cl = ClaudeLimits::default();
        cl.record(vec![Window { kind: "five_hour".into(), percent: 95.0, resets_at: NOW - 60 }], NOW - 3600);
        let rows = overview(None, &cl, &[], NOW);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].figure, "100%");
        assert_eq!(rows[0].tone, Tone::Good);
    }

    #[test]
    fn detail_pages() {
        let r = report();
        let cl = ClaudeLimits::default();
        let claude = detail(Page::Claude, Some(&r), &cl, &[], NOW).unwrap();
        assert!(claude.contains(&Item::Pair("7 days".into(), "$21.00 · 7K tokens · 7 calls".into())), "{claude:?}");
        assert!(claude.contains(&Item::Pair("Opus 5.5".into(), "$21.00 · 7K tokens".into())));
        assert!(claude.iter().any(|i| matches!(i, Item::Days(d) if d.len() == 7 && d[6].0 == "Today" && d[6].1 == 1.0)));

        let ag = detail(Page::Antigravity, Some(&r), &cl, &[], NOW).unwrap();
        let meters: Vec<&str> = ag.iter().filter_map(|i| if let Item::Meter { name, .. } = i { Some(name.as_str()) } else { None }).collect();
        assert_eq!(meters, ["5-hour", "Weekly"]);
        assert!(ag.contains(&Item::Pair("Google AI credits".into(), "0 · 50 needed to use".into())));

        let cx = detail(Page::Codex, Some(&r), &cl, &[], NOW).unwrap();
        assert!(matches!(&cx[0], Item::Title { right, .. } if right == "Free plan · $0.00 today"));
        assert!(detail(Page::Api(0), Some(&r), &cl, &[], NOW).is_none(), "a removed key has no page");
    }

    #[test]
    fn panes_fold_to_their_heads_and_one_opens_at_a_time() {
        let r = report();
        let cl = ClaudeLimits::default();
        let all = detail(Page::Claude, Some(&r), &cl, &[], NOW).unwrap();
        let titles: Vec<&str> = (0..9).filter_map(|n| pane_title(&all, n)).collect();
        assert_eq!(titles, ["Daily cost", "By model", "Token types", "About these figures"]);
        assert!(all.contains(&Item::Pane { title: "Daily cost".into(), summary: "$21.00 this week".into(), open: false }));
        assert!(all.contains(&Item::Pane { title: "By model".into(), summary: "Opus 5.5 100%".into(), open: false }));

        // Closed: the limits and the heads, none of the panes' content.
        let closed = fold(all.clone(), None);
        assert!(closed.contains(&Item::Section("Plan limits".into())));
        assert!(!closed.iter().any(|i| matches!(i, Item::Days(_) | Item::Pair(..) | Item::Note(_))), "{closed:?}");
        assert_eq!(closed.iter().filter(|i| matches!(i, Item::Pane { .. })).count(), 4);

        // One open: its rows show, the others' do not.
        let open = fold(all.clone(), Some("By model"));
        assert!(open.contains(&Item::Pane { title: "By model".into(), summary: "Opus 5.5 100%".into(), open: true }));
        assert!(open.contains(&Item::Pair("Opus 5.5".into(), "$21.00 · 7K tokens".into())));
        assert!(!open.iter().any(|i| matches!(i, Item::Days(_))));
        assert_eq!(open.iter().filter(|i| matches!(i, Item::Pane { open: true, .. })).count(), 1);

        // Antigravity's limits are panes too, and the first one starts open.
        let ag = detail(Page::Antigravity, Some(&r), &cl, &[], NOW).unwrap();
        let first = first_pane(Page::Antigravity, &ag).unwrap();
        assert!(first.ends_with(" models"), "{first}");
        assert!(fold(ag, Some(&first)).iter().any(|i| matches!(i, Item::Meter { .. })));
        assert_eq!(first_pane(Page::Claude, &all), None);
    }

    #[test]
    fn colors_by_share_left() {
        assert_eq!(Tone::of_left(51.0), Tone::Good);
        assert_eq!(Tone::of_left(50.0), Tone::Warn);
        assert_eq!(Tone::of_left(25.0), Tone::Warn);
        assert_eq!(Tone::of_left(24.9), Tone::Bad);
    }

    #[test]
    fn times_read_well() {
        assert_eq!(fmt_span(7800), "2h 10m");
        assert_eq!(fmt_span(3 * 86_400 + 5 * 3600), "3d 5h");
        assert_eq!(fmt_span(20), "1m");
        assert!(fmt_when(NOW + 60, NOW).starts_with("today") || fmt_when(NOW + 60, NOW).starts_with("tomorrow"));
        assert_eq!(resets_line(NOW - 1, NOW), "Has reset since this reading");
    }
}
