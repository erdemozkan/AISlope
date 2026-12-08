//! Kind warnings, and good news: macOS notifications, the menu bar dot and
//! the popover's card.
//!
//! What's watched: a Claude session spending a plan limit fast, a limit that
//! at its pace runs out before it resets, a limit running low, the disk or
//! memory running low, a provider seeming to lower a limit, and an API key's
//! credit or budget. And free resets: a new one Antigravity banked for you, or
//! a limit reset early (it emptied before its scheduled reset).
//!
//! Each alert is told once, then waits until things change: plan alerts per
//! window and reset, pace alerts per reset, a session at most every six hours,
//! disk and memory again only after they recovered. The person can snooze one
//! from a notification or the card. Quiet hours hold notifications (not the dot
//! or the card) until morning. What went out and what's snoozed is kept in
//! `alerts.json`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agyhub::BankedReset;
use crate::keys::ProviderUsage;
use crate::pace::{self, Win};
use crate::quotawatch::Finding;
use crate::settings::AlertSettings;
use crate::usage::Drain;

/// Warn again when a window runs out within this long at the current pace.
const ETA_WARN_SECS: u64 = 30 * 60;
/// Pace warnings wait until this much of a window is used, so one early burst
/// isn't called a trend.
const BURN_MIN_USED: f64 = 10.0;
/// Limit changes older than this aren't sent (they were seen before).
const FINDING_FRESH_SECS: u64 = 86_400;
/// A session draining a limit is told about at most this often.
const DRAIN_EVERY_SECS: u64 = 6 * 3600;
/// The second, firmer plan alert.
const NEARLY_GONE_PCT: f64 = 5.0;
/// A limit that drops by this many points before its reset was reset early.
const EARLY_RESET_DROP: f64 = 20.0;
/// Free resets stay on the card this long, and in the history this many.
const GIFT_SHOWN_SECS: u64 = 86_400;
const GIFTS_KEPT: usize = 20;

/// What an alert is about, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Session,
    Pace,
    Plan,
    /// Good news: a free reset.
    Gift,
    /// Quota that will reset unused.
    Spare,
    Disk,
    Memory,
    Change,
    Api,
}

impl Kind {
    /// The notification category, which carries the buttons.
    fn category(self) -> &'static str {
        match self {
            Kind::Session => "session",
            Kind::Disk => "disk",
            Kind::Memory => "memory",
            Kind::Gift => "gift",
            _ => "limit",
        }
    }
}

/// Something the person can do from an alert.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    ShowSession,
    TellSession,
    /// Hide it for this many seconds.
    Snooze(u64),
    SeeUsage,
    FreeUpSpace,
    ShowSessions,
}

impl Action {
    /// The notification button's identifier.
    pub fn id(&self) -> &'static str {
        match self {
            Action::ShowSession => "show_session",
            Action::TellSession => "tell_session",
            Action::Snooze(s) if *s > 86_400 => "dismiss",
            Action::Snooze(s) if *s >= 86_400 => "snooze_day",
            Action::Snooze(_) => "snooze_hour",
            Action::SeeUsage => "see_usage",
            Action::FreeUpSpace => "free_space",
            Action::ShowSessions => "show_sessions",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Action::ShowSession => "Show session",
            Action::TellSession => "Tell session",
            Action::Snooze(s) if *s > 86_400 => "Got it",
            Action::Snooze(s) if *s >= 86_400 => "Remind me tomorrow",
            Action::Snooze(_) => "Snooze 1 hour",
            Action::SeeUsage => "See usage",
            Action::FreeUpSpace => "Free up space",
            Action::ShowSessions => "Show sessions",
        }
    }

    /// From a notification button's identifier.
    pub fn from_id(id: &str) -> Option<Action> {
        Some(match id {
            "show_session" => Action::ShowSession,
            "tell_session" => Action::TellSession,
            "snooze_hour" => Action::Snooze(3600),
            "snooze_day" => Action::Snooze(86_400),
            "dismiss" => Action::Snooze(30 * 86_400),
            "see_usage" => Action::SeeUsage,
            "free_space" => Action::FreeUpSpace,
            "show_sessions" => Action::ShowSessions,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub kind: Kind,
    /// Unique per occurrence: what "told once" remembers.
    pub key: String,
    /// What a snooze hides (every occurrence of this alert).
    pub snooze_key: String,
    pub title: String,
    pub body: String,
    pub actions: Vec<Action>,
    /// The Claude Code session it's about, for Show and Tell.
    pub cli_id: Option<String>,
}

impl Alert {
    /// The notification's identifier: the key, the snooze key and the session.
    pub fn request_id(&self) -> String {
        format!("{}|{}|{}", self.key, self.snooze_key, self.cli_id.as_deref().unwrap_or(""))
    }

    /// (key, snooze key, session) back from a notification's identifier.
    pub fn parse_request_id(id: &str) -> (String, String, Option<String>) {
        let mut it = id.splitn(3, '|');
        let key = it.next().unwrap_or("").to_string();
        let snooze = it.next().unwrap_or("").to_string();
        let cli = it.next().filter(|c| !c.is_empty()).map(str::to_string);
        (key, snooze, cli)
    }
}

/// Everything the alerts look at, read in one place.
pub struct Inputs<'a> {
    pub wins: &'a [Win],
    pub findings: &'a [Finding],
    pub api: &'a [ProviderUsage],
    pub drains: &'a [Drain],
    /// A Claude session's title by its id, when it's open.
    pub session_title: &'a dyn Fn(&str) -> Option<String>,
    pub disk_free: u64,
    /// Old Claude session data the person could delete.
    pub reclaimable: u64,
    pub mem_available: u64,
    /// What's using the most memory, in words: `The Claude app is using 2.5 GB`.
    pub mem_note: Option<String>,
    /// Free resets Antigravity has banked for you.
    pub banked: &'a [BankedReset],
    pub settings: &'a AlertSettings,
    pub now: u64,
}

// ---------------------------------------------------------------- what's true now

/// Every alert that's true now, most urgent first (pure: no I/O).
pub fn active(i: &Inputs) -> Vec<Alert> {
    let s = i.settings;
    let now = i.now;
    let mut out = Vec::new();

    // A session draining a limit.
    let mut told: HashSet<&str> = HashSet::new();
    for d in i.drains.iter().filter(|d| d.pct_last_hour >= s.session_pct_per_hour) {
        if !told.insert(d.cli_id.as_str()) {
            continue; // One alert per session: its worst limit.
        }
        let name = (i.session_title)(&d.cli_id).unwrap_or_else(|| {
            if d.project.is_empty() { "A Claude session".into() } else { format!("A session in {}", d.project) }
        });
        let mut body = format!("“{name}” used {:.0}% of your {} limit in the last hour.", d.pct_last_hour, d.label);
        if let Some(w) = i.wins.iter().find(|w| w.id == d.window) {
            let left = (100.0 - w.used).max(0.0);
            let hours = left / d.pct_last_hour;
            let runs_out = (hours * 3600.0) as u64;
            if w.resets_at > now && runs_out < w.resets_at - now {
                body.push_str(&format!(" At this rate the limit runs out {}.", when(now, runs_out)));
            }
        }
        out.push(Alert {
            kind: Kind::Session,
            key: format!("drain:{}:{}:{}", d.cli_id, d.window, now / DRAIN_EVERY_SECS),
            snooze_key: format!("drain:{}", d.cli_id),
            title: "One session is using your Claude limit fast".into(),
            body,
            actions: vec![Action::ShowSession, Action::TellSession, Action::Snooze(3600)],
            cli_id: Some(d.cli_id.clone()),
        });
    }

    // Limits: running out before the reset, and running low.
    for w in i.wins {
        if w.resets_at != 0 && w.resets_at <= now {
            continue; // Already reset: the reading is stale.
        }
        let left = (100.0 - w.used).clamp(0.0, 100.0);
        let label = w.label.to_lowercase();
        let resets = if w.resets_at > now { format!(" It resets {}.", day(now, w.resets_at)) } else { String::new() };
        if s.runs_out {
            if let Some(b) = pace::burn(w, now).filter(|b| b.runs_out_in > 0) {
                let (key, title, body) = if b.runs_out_in <= ETA_WARN_SECS {
                    (
                        format!("{}:{}:eta", w.id, w.resets_at),
                        format!("{} {label} limit runs out in about {} minutes", w.who, (b.runs_out_in / 60).max(1)),
                        format!("{left:.0}% left.{resets}"),
                    )
                } else {
                    (
                        format!("{}:{}:burn", w.id, w.resets_at),
                        format!("{} {label} limit: running out early", w.who),
                        format!(
                            "{left:.0}% left, but at today’s pace it lasts about {}.{resets} You’d be without {} for about {}.",
                            span(b.runs_out_in),
                            w.who,
                            span(b.resets_in - b.runs_out_in)
                        ),
                    )
                };
                if b.runs_out_in <= ETA_WARN_SECS || w.used >= BURN_MIN_USED {
                    out.push(Alert {
                        kind: Kind::Pace,
                        key,
                        snooze_key: format!("pace:{}", w.id),
                        title,
                        body,
                        actions: vec![Action::SeeUsage, Action::Snooze(3600)],
                        cli_id: None,
                    });
                }
            }
        }
        // Levels keep their old keys (80 and 95 used) so nothing is sent twice.
        for (level, left_at) in [(95u8, NEARLY_GONE_PCT), (80, s.plan_left_pct)] {
            if left <= left_at {
                let title = if level == 95 {
                    format!("{}: nearly used up {}", w.who, period_words(&label))
                } else {
                    format!("{}: {left:.0}% left {}", w.who, period_words(&label))
                };
                out.push(Alert {
                    kind: Kind::Plan,
                    key: format!("{}:{}:{level}", w.id, w.resets_at),
                    snooze_key: format!("plan:{}", w.id),
                    title,
                    body: if level == 95 { format!("{left:.0}% left.{resets}") } else { resets.trim_start().to_string() },
                    actions: vec![Action::SeeUsage, Action::Snooze(86_400)],
                    cli_id: None,
                });
                break; // One level per reading: 5% covers the higher one.
            }
        }
    }

    // Quota about to reset unused: one note per tool.
    if s.unused {
        let rule = pace::SpareRule { last_pct: s.unused_last_pct, min_unused: s.unused_min_pct, min_used: s.unused_used_pct };
        let mut whos: Vec<&str> = i.wins.iter().map(|w| w.who).collect();
        whos.dedup();
        for who in whos {
            let mine = || i.wins.iter().filter(move |w| w.who == who);
            let best = mine()
                .filter_map(|w| pace::spare(w, now, &rule).map(|sp| (w, sp)))
                // A limit that resets with it and is nearly used up stands in the way.
                .filter(|(w, _)| {
                    !mine().any(|o| {
                        o.resets_at.abs_diff(w.resets_at) < 3600 && 100.0 - o.used < rule.min_unused
                    })
                })
                // Of several, the tightest one is what can really be used.
                .min_by(|a, b| a.1.unused.total_cmp(&b.1.unused));
            let Some((w, sp)) = best else { continue };
            let pace = if sp.speed_up >= 10.0 {
                "You could work far more than usual until then and still fit.".to_string()
            } else {
                format!("You could work about {:.0}× as much as usual until then and still fit.", sp.speed_up.max(2.0))
            };
            out.push(Alert {
                kind: Kind::Spare,
                key: format!("{}:{}:spare", w.id, w.resets_at),
                snooze_key: format!("spare:{}", w.id),
                title: format!("{} {}: {:.0}% still unused", w.who, w.label.to_lowercase(), sp.left),
                body: format!(
                    "It resets {}, in {}. At your usual pace about {:.0}% would go unused. {pace}",
                    day(now, w.resets_at),
                    span(sp.resets_in),
                    sp.unused
                ),
                actions: vec![Action::SeeUsage, Action::Snooze(86_400)],
                cli_id: None,
            });
        }
    }

    // The disk and memory.
    if gib(i.disk_free) < s.disk_gb {
        let mut body = format!("{} left.", gb(i.disk_free));
        if i.reclaimable >= 1 << 30 {
            body.push_str(&format!(" Old Claude sessions take {} you could free up.", gb(i.reclaimable)));
        }
        out.push(Alert {
            kind: Kind::Disk,
            key: "disk:low".into(),
            snooze_key: "disk".into(),
            title: "Your disk is almost full".into(),
            body,
            actions: vec![Action::FreeUpSpace, Action::Snooze(86_400)],
            cli_id: None,
        });
    }
    if gib(i.mem_available) < s.memory_gb {
        let mut body = format!("{} available.", gb(i.mem_available));
        if let Some(n) = &i.mem_note {
            body.push_str(&format!(" {n}."));
        }
        out.push(Alert {
            kind: Kind::Memory,
            key: "mem:low".into(),
            snooze_key: "memory".into(),
            title: "Memory is running low".into(),
            body,
            actions: vec![Action::ShowSessions, Action::Snooze(3600)],
            cli_id: None,
        });
    }

    // A provider seeming to lower a limit, and API keys.
    for f in i.findings.iter().filter(|f| now.saturating_sub(f.at) <= FINDING_FRESH_SECS) {
        out.push(Alert {
            kind: Kind::Change,
            key: f.key.clone(),
            snooze_key: f.key.clone(),
            title: f.title.clone(),
            body: f.body.clone(),
            actions: vec![Action::SeeUsage],
            cli_id: None,
        });
    }
    let today = now / 86_400;
    for a in i.api.iter().filter(|a| a.alarming()) {
        let (title, body) = if a.provider.is_credit() {
            (
                format!("{} credit is low", a.provider.name()),
                format!("{} left.", crate::usage::fmt_usd(a.left().unwrap_or(0.0))),
            )
        } else {
            (
                format!("{} spend passed the monthly budget", a.provider.name()),
                format!(
                    "{} this month, budget {}.",
                    crate::usage::fmt_usd(a.spent.unwrap_or(0.0)),
                    crate::usage::fmt_usd(a.limit.unwrap_or(0.0))
                ),
            )
        };
        out.push(Alert {
            kind: Kind::Api,
            key: format!("api:{}:{today}", a.provider.id()),
            snooze_key: format!("api:{}", a.provider.id()),
            title,
            body,
            actions: vec![Action::SeeUsage],
            cli_id: None,
        });
    }
    out.sort_by_key(|a| a.kind);
    out
}

// ---------------------------------------------------------------- telling

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Alerts already told (their keys).
    keys: HashSet<String>,
    /// Snoozed alerts: snooze key -> until (Unix seconds).
    snoozed: HashMap<String, u64>,
    /// Each limit's last reading: id -> (used %, resets at), to spot early resets.
    last: HashMap<String, (f64, u64)>,
    /// Free resets already seen (their ids), and whether the list was ever read.
    banked_seen: HashSet<String>,
    banked_read: bool,
    /// Free resets noticed, newest last.
    gifts: Vec<Gift>,
}

/// A free reset AI Slope noticed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gift {
    /// Unix seconds.
    pub at: u64,
    pub key: String,
    pub title: String,
    pub body: String,
}

/// Records new free resets in `st` (pure but for `st`): a limit that emptied
/// before its reset, and resets Antigravity banked since the last look.
fn notice_gifts(st: &mut State, i: &Inputs) {
    let now = i.now;
    for w in i.wins.iter().filter(|w| w.resets_at > 0) {
        if let Some(&(was_used, was_reset)) = st.last.get(&w.id) {
            // The old window had more than 10 minutes to go, yet it's a new
            // window with much less used: someone reset it early.
            if was_reset > now + 600 && w.resets_at != was_reset && was_used - w.used >= EARLY_RESET_DROP {
                let label = w.label.to_lowercase();
                st.gifts.push(Gift {
                    at: now,
                    key: format!("early:{}:{was_reset}", w.id),
                    title: format!("Your {} {label} limit was reset early", w.who),
                    body: format!(
                        "It’s back to {:.0}% left, {} before its usual reset.",
                        (100.0 - w.used).max(0.0),
                        span(was_reset - now)
                    ),
                });
            }
        }
        st.last.insert(w.id.clone(), (w.used, w.resets_at));
    }
    for b in i.banked {
        if b.id.is_empty() || st.banked_seen.contains(&b.id) {
            continue;
        }
        st.banked_seen.insert(b.id.clone());
        if !st.banked_read {
            continue; // The first look only learns what's already there.
        }
        let expires = if b.expires_at > now { format!(" It expires {}.", day(now, b.expires_at)) } else { String::new() };
        st.gifts.push(Gift {
            at: now,
            key: format!("banked:{}", b.id),
            title: "You got a free reset in Antigravity".into(),
            body: format!("{}.{expires} Use it in Antigravity when a limit runs low.", b.label),
        });
    }
    st.banked_read = st.banked_read || !i.banked.is_empty() || i.wins.iter().any(|w| w.who == "Antigravity");
    if st.gifts.len() > GIFTS_KEPT {
        let cut = st.gifts.len() - GIFTS_KEPT;
        st.gifts.drain(..cut);
    }
}

/// Free resets of the last day, as alerts for the card and a notification.
fn gift_alerts(st: &State, now: u64) -> Vec<Alert> {
    st.gifts
        .iter()
        .filter(|g| now.saturating_sub(g.at) <= GIFT_SHOWN_SECS)
        .map(|g| Alert {
            kind: Kind::Gift,
            key: g.key.clone(),
            snooze_key: g.key.clone(),
            title: g.title.clone(),
            body: g.body.clone(),
            actions: vec![Action::SeeUsage, Action::Snooze(30 * 86_400)],
            cli_id: None,
        })
        .collect()
}

/// The free resets noticed, newest first (for the Tokenomics tab).
pub fn recent_gifts() -> Vec<Gift> {
    let mut g = load().gifts;
    g.reverse();
    g
}

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar/alerts.json"))
}

fn load() -> State {
    path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(st: &State) {
    // Written beside, then renamed: a crash mid-write can't leave half a file
    // (which would read as "nothing told yet" and send every alert again).
    if let (Some(p), Ok(json)) = (path(), serde_json::to_vec(st)) {
        let tmp = p.with_extension("json.tmp");
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// What to show and what to send now, given what was told and snoozed (pure).
/// Returns (shown, to send), and updates `st`.
fn decide(all: Vec<Alert>, st: &mut State, i: &Inputs, quiet: bool) -> (Vec<Alert>, Vec<Alert>) {
    let now = i.now;
    st.snoozed.retain(|_, until| *until > now);
    // Disk and memory are told again only after they recovered.
    if gib(i.disk_free) > i.settings.disk_gb * 1.2 {
        st.keys.remove("disk:low");
    }
    if gib(i.mem_available) > i.settings.memory_gb * 1.5 {
        st.keys.remove("mem:low");
    }
    let shown: Vec<Alert> = all.into_iter().filter(|a| !st.snoozed.contains_key(&a.snooze_key)).collect();
    let mut send = Vec::new();
    for a in &shown {
        if st.keys.contains(&a.key) {
            continue;
        }
        if !i.settings.notifications {
            st.keys.insert(a.key.clone()); // Off: the card shows it; nothing piles up for later.
        } else if !quiet {
            st.keys.insert(a.key.clone());
            send.push(a.clone());
        }
        // Quiet hours: not marked, so it goes out in the morning if still true.
    }
    // Keep the file small: old reset periods and days don't come back.
    if st.keys.len() > 500 {
        let keep: HashSet<String> = shown.iter().map(|a| a.key.clone()).collect();
        st.keys.retain(|k| keep.contains(k));
    }
    (shown, send)
}

/// Checks, sends what's due, and returns what the dot and the card show.
pub fn check(i: &Inputs) -> Vec<Alert> {
    let all = active(i);
    // A snapshot run (a test build) shows alerts but never sends or records them.
    if std::env::var_os("DISKBAR_SNAPSHOT_DIR").is_some() {
        return all;
    }
    let mut st = load();
    let before = serde_json::to_vec(&st).ok();
    notice_gifts(&mut st, i);
    let mut all = all;
    all.extend(gift_alerts(&st, i.now));
    all.sort_by_key(|a| a.kind);
    let quiet = i.settings.quiet_hours && in_quiet_hours(local_hour(i.now));
    let (shown, send) = decide(all, &mut st, i, quiet);
    for a in &send {
        notify(a);
    }
    if before.is_none() || serde_json::to_vec(&st).ok() != before {
        save(&st);
    }
    shown
}

/// Hides an alert (every occurrence of it) for `secs`.
pub fn snooze(snooze_key: &str, secs: u64, now: u64) {
    let mut st = load();
    st.snoozed.insert(snooze_key.to_string(), now + secs);
    save(&st);
}

fn in_quiet_hours(hour: u32) -> bool {
    !(8..22).contains(&hour)
}

fn local_hour(now: u64) -> u32 {
    let t = now as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm.tm_hour as u32
}

// ---------------------------------------------------------------- notifications

/// Asks for permission to notify (macOS asks the person once), and registers
/// the buttons each kind of alert offers.
pub fn request_permission() {
    if !bundled() {
        return;
    }
    use objc2_foundation::{NSArray, NSSet, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
        UNNotificationCategoryOptions, UNUserNotificationCenter,
    };
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let done = block2::RcBlock::new(|_ok: objc2::runtime::Bool, _err: *mut objc2_foundation::NSError| {});
    center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &done);
    let category = |id: &str, actions: &[Action]| {
        let acts: Vec<_> = actions
            .iter()
            .map(|a| {
                let opts = match a {
                    Action::Snooze(_) | Action::TellSession => UNNotificationActionOptions::empty(),
                    _ => UNNotificationActionOptions::Foreground,
                };
                UNNotificationAction::actionWithIdentifier_title_options(&NSString::from_str(a.id()), &NSString::from_str(a.title()), opts)
            })
            .collect();
        UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
            &NSString::from_str(id),
            &NSArray::from_retained_slice(&acts),
            &NSArray::new(),
            UNNotificationCategoryOptions::empty(),
        )
    };
    let cats = [
        category("session", &[Action::ShowSession, Action::TellSession, Action::Snooze(3600)]),
        category("limit", &[Action::SeeUsage, Action::Snooze(3600)]),
        category("disk", &[Action::FreeUpSpace, Action::Snooze(86_400)]),
        category("memory", &[Action::ShowSessions, Action::Snooze(3600)]),
        category("gift", &[Action::SeeUsage, Action::Snooze(30 * 86_400)]),
    ];
    center.setNotificationCategories(&NSSet::from_retained_slice(&cats));
}

/// Sends one sample notification with its buttons (`--test-notification`),
/// so the person can see how alerts look. Nothing is recorded.
pub fn send_test() {
    request_permission();
    let a = Alert {
        kind: Kind::Session,
        key: format!("test:{}", std::process::id()),
        snooze_key: "test".into(),
        title: "This is a test from AI Slope".into(),
        body: "Alerts look like this. Hover over it and click Options to see the buttons.".into(),
        actions: vec![Action::ShowSession, Action::TellSession, Action::Snooze(3600)],
        cli_id: None,
    };
    notify(&a);
    println!("{}", permission_words());
}

/// Whether macOS lets AI Slope notify, in words (waits up to 3 seconds).
pub fn permission_words() -> String {
    if !bundled() {
        return "Not running from the app bundle, so macOS can't show notifications.".into();
    }
    use objc2_user_notifications::{UNAlertStyle, UNAuthorizationStatus, UNNotificationSettings, UNUserNotificationCenter};
    let (tx, rx) = std::sync::mpsc::channel::<(isize, isize)>();
    let done = block2::RcBlock::new(move |s: std::ptr::NonNull<UNNotificationSettings>| {
        let s = unsafe { s.as_ref() };
        let _ = tx.send((s.authorizationStatus().0, s.alertStyle().0));
    });
    UNUserNotificationCenter::currentNotificationCenter().getNotificationSettingsWithCompletionHandler(&done);
    let Ok((status, style)) = rx.recv_timeout(std::time::Duration::from_secs(3)) else {
        return "macOS didn't say whether notifications are allowed.".into();
    };
    let allowed = match UNAuthorizationStatus(status) {
        UNAuthorizationStatus::Authorized | UNAuthorizationStatus::Provisional | UNAuthorizationStatus::Ephemeral => true,
        UNAuthorizationStatus::Denied => {
            return "Notifications are turned off for AI Slope: System Settings → Notifications → AI Slope → Allow notifications.".into()
        }
        _ => return "macOS hasn't asked yet whether AI Slope may notify you.".into(),
    };
    let how = match UNAlertStyle(style) {
        UNAlertStyle::None => "but its style is None, so nothing appears: pick Banners or Alerts in System Settings → Notifications → AI Slope",
        UNAlertStyle::Alert => "as Alerts (they stay until you close them)",
        _ => "as Banners",
    };
    let _ = allowed;
    format!("Notifications are allowed {how}.")
}

/// Notification Center works only for an app bundle (not the bare binary).
pub fn bundled() -> bool {
    objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_some()
}

fn notify(a: &Alert) {
    if !bundled() {
        eprintln!("alert: {} — {}", a.title, a.body);
        return;
    }
    use objc2_foundation::NSString;
    use objc2_user_notifications::{UNMutableNotificationContent, UNNotificationRequest, UNUserNotificationCenter};
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&a.title));
    content.setBody(&NSString::from_str(&a.body));
    content.setCategoryIdentifier(&NSString::from_str(a.kind.category()));
    let req = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&a.request_id()), &content, None);
    UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&req, None);
}

// ---------------------------------------------------------------- words

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", gib(bytes))
}

/// `this week`, `this month`, `in this 5-hour window`.
fn period_words(label: &str) -> String {
    if label.contains("week") {
        "this week".into()
    } else if label.starts_with("30-day") || label.contains("month") {
        "this month".into()
    } else {
        format!("in this {label} window")
    }
}

/// `about 1 day`, `about 5 hours`, `about 40 minutes`.
fn span(secs: u64) -> String {
    let h = secs as f64 / 3600.0;
    if h >= 36.0 {
        let d = (h / 24.0).round() as u64;
        format!("{d} {}", if d == 1 { "day" } else { "days" })
    } else if h >= 1.5 {
        format!("{:.0} hours", h)
    } else if secs >= 3600 {
        "an hour".into()
    } else {
        format!("{} minutes", (secs / 60).max(1))
    }
}

/// When something `secs` from now happens: `in about 3 hours`, `tomorrow around 2 pm`.
fn when(now: u64, secs: u64) -> String {
    if secs < 12 * 3600 {
        return format!("in about {}", span(secs));
    }
    let at = now + secs;
    let (d0, h) = (local_day(now), local_tm(at));
    let hour = match h.tm_hour {
        0 => "12 am".to_string(),
        12 => "noon".to_string(),
        x if x < 12 => format!("{x} am"),
        x => format!("{} pm", x - 12),
    };
    let day = if local_day(at) == d0 + 1 { "tomorrow".to_string() } else { weekday(h.tm_wday).to_string() };
    format!("{day} around {hour}")
}

/// `Wednesday` within the week, else `Tue 22 Dec` (also `today`, `tomorrow`).
pub fn day(now: u64, at: u64) -> String {
    let tm = local_tm(at);
    if local_day(at) == local_day(now) {
        return "today".into();
    }
    if local_day(at) == local_day(now) + 1 {
        return "tomorrow".into();
    }
    if at.saturating_sub(now) < 6 * 86_400 {
        return weekday(tm.tm_wday).to_string();
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {} {}", &weekday(tm.tm_wday)[..3], tm.tm_mday, MONTHS[tm.tm_mon.clamp(0, 11) as usize])
}

fn weekday(d: i32) -> &'static str {
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][d.clamp(0, 6) as usize]
}

fn local_tm(at: u64) -> libc::tm {
    let t = at as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm
}

/// A count of local days, to tell today from tomorrow.
fn local_day(at: u64) -> i64 {
    let tm = local_tm(at);
    (at as i64 + tm.tm_gmtoff) / 86_400
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Provider;

    const NOW: u64 = 1_000_000;

    fn five_hour(used: f64, opened_ago: u64, now: u64) -> Win {
        Win {
            id: "claude:five_hour".into(),
            who: "Claude",
            label: "5-hour".into(),
            used,
            resets_at: now - opened_ago + 5 * 3600,
            period: 5 * 3600,
            recent_per_hour: None,
        }
    }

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

    fn inputs<'a>(wins: &'a [Win], drains: &'a [Drain], settings: &'a AlertSettings, now: u64) -> Inputs<'a> {
        Inputs {
            wins,
            findings: &[],
            api: &[],
            drains,
            session_title: &|id| (id == "abc").then(|| "Build the website".to_string()),
            disk_free: 100 << 30,
            reclaimable: 0,
            mem_available: 16 << 30,
            mem_note: None,
            banked: &[],
            settings,
            now,
        }
    }

    #[test]
    fn unused_quota_is_mentioned_once_per_tool() {
        let s = AlertSettings::default();
        let week = |id: &str, label: &str, used: f64| Win {
            id: id.into(),
            who: "Claude",
            label: label.into(),
            used,
            resets_at: NOW + 86_400 + 43_200,
            period: 7 * 86_400,
            recent_per_hour: None,
        };
        // 48% left with a day and a half to go.
        let wins = [week("claude:seven_day", "Weekly", 52.0), week("claude:seven_day_fable", "Fable weekly", 30.0)];
        let a = active(&inputs(&wins, &[], &s, NOW));
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[0].kind, Kind::Spare);
        assert_eq!(a[0].title, "Claude weekly: 48% still unused");
        assert!(a[0].body.contains("about 34% would go unused"), "{}", a[0].body);
        assert!(a[0].body.contains("about 3× as much"), "{}", a[0].body);
        // The overall limit nearly gone: the model's spare share can't be used.
        let blocked = [week("claude:seven_day", "Weekly", 90.0), week("claude:seven_day_fable", "Fable weekly", 30.0)];
        assert!(active(&inputs(&blocked, &[], &s, NOW)).iter().all(|x| x.kind != Kind::Spare));
        // Switched off.
        let off = AlertSettings { unused: false, ..s };
        assert!(active(&inputs(&wins, &[], &off, NOW)).is_empty());
    }

    #[test]
    fn plan_left_then_nearly_gone_once_each() {
        let s = AlertSettings::default();
        // Four and a half hours in: it lasts until the reset, no pace warning.
        let w = |used| [five_hour(used, 4 * 3600 + 1800, NOW)];
        assert!(active(&inputs(&w(40.0), &[], &s, NOW)).is_empty());
        let a = active(&inputs(&w(82.0), &[], &s, NOW));
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[0].kind, Kind::Plan);
        assert!(a[0].title.contains("18% left in this 5-hour window"), "{}", a[0].title);
        let b = active(&inputs(&w(96.0), &[], &s, NOW));
        assert!(b.iter().any(|x| x.title.contains("nearly used up")), "{b:?}");
        // After the reset the reading is stale: nothing.
        assert!(active(&inputs(&w(96.0), &[], &s, NOW + 1800 + 1)).is_empty());
        // A higher threshold warns sooner.
        let early = AlertSettings { plan_left_pct: 50.0, ..s };
        assert_eq!(active(&inputs(&w(55.0), &[], &early, NOW)).len(), 1);
    }

    #[test]
    fn running_out_early_and_very_soon() {
        let s = AlertSettings::default();
        // 30% in the first hour of five: gone in ~2h20m, well before the reset.
        let a = active(&inputs(&[five_hour(30.0, 3600, NOW)], &[], &s, NOW));
        assert!(a.iter().any(|x| x.kind == Kind::Pace && x.title.contains("running out early")), "{a:?}");
        // 90% in 4 hours: ~27 minutes left.
        let a = active(&inputs(&[five_hour(90.0, 4 * 3600, NOW)], &[], &s, NOW));
        assert!(a.iter().any(|x| x.key.ends_with(":eta") && x.title.contains("about 26 minutes")), "{a:?}");
        // Switched off: no pace alerts.
        let off = AlertSettings { runs_out: false, ..s };
        assert!(active(&inputs(&[five_hour(30.0, 3600, NOW)], &[], &off, NOW)).iter().all(|x| x.kind != Kind::Pace));
    }

    #[test]
    fn a_session_draining_the_week_is_named_and_comes_first() {
        let s = AlertSettings::default();
        let wins = [week(47.0, 2 * 86_400)];
        let drains = [Drain {
            cli_id: "abc".into(),
            project: "Shop".into(),
            window: "claude:seven_day".into(),
            label: "weekly".into(),
            pct_last_hour: 14.0,
            cost_last_hour: 6.0,
        }];
        let a = active(&inputs(&wins, &drains, &s, NOW));
        assert_eq!(a[0].kind, Kind::Session, "{a:?}");
        assert!(a[0].body.starts_with("“Build the website” used 14% of your weekly limit in the last hour."), "{}", a[0].body);
        assert!(a[0].body.contains("At this rate the limit runs out"), "{}", a[0].body);
        assert_eq!(a[0].cli_id.as_deref(), Some("abc"));
        assert_eq!(a[0].actions[0], Action::ShowSession);
        // Under the setting: nothing.
        let calm = [Drain { pct_last_hour: 6.0, ..drains[0].clone() }];
        assert!(active(&inputs(&wins, &calm, &s, NOW)).iter().all(|x| x.kind != Kind::Session));
    }

    #[test]
    fn disk_and_memory_are_told_again_only_after_recovering() {
        let s = AlertSettings::default();
        let mut i = inputs(&[], &[], &s, NOW);
        i.disk_free = 6 << 30;
        i.reclaimable = 6 << 30;
        i.mem_available = 1 << 30;
        i.mem_note = Some("The Claude app is using 2.5 GB".into());
        let all = active(&i);
        assert!(all.iter().any(|a| a.kind == Kind::Disk && a.body == "6.0 GB left. Old Claude sessions take 6.0 GB you could free up."));
        assert!(all.iter().any(|a| a.kind == Kind::Memory && a.body == "1.0 GB available. The Claude app is using 2.5 GB."));
        let mut st = State::default();
        let (_, send) = decide(all.clone(), &mut st, &i, false);
        assert_eq!(send.len(), 2);
        let (shown, send) = decide(all.clone(), &mut st, &i, false);
        assert!(send.is_empty(), "told once");
        assert_eq!(shown.len(), 2, "still shown on the card");
        // The disk recovers, then runs low again: told again.
        i.disk_free = 40 << 30;
        let (_, _) = decide(active(&i), &mut st, &i, false);
        i.disk_free = 6 << 30;
        let (_, send) = decide(active(&i), &mut st, &i, false);
        assert!(send.iter().any(|a| a.kind == Kind::Disk));
    }

    #[test]
    fn snooze_quiet_hours_and_notifications_off() {
        let s = AlertSettings::default();
        let mut i = inputs(&[], &[], &s, NOW);
        i.disk_free = 6 << 30;
        // Snoozed: neither shown nor sent.
        let mut st = State::default();
        st.snoozed.insert("disk".into(), NOW + 60);
        let (shown, send) = decide(active(&i), &mut st, &i, false);
        assert!(shown.is_empty() && send.is_empty());
        // Quiet hours: shown, held for the morning.
        let mut st = State::default();
        let (shown, send) = decide(active(&i), &mut st, &i, true);
        assert_eq!(shown.len(), 1);
        assert!(send.is_empty());
        let (_, send) = decide(active(&i), &mut st, &i, false);
        assert_eq!(send.len(), 1, "goes out once quiet hours end");
        // Notifications off: shown, never sent.
        let off = AlertSettings { notifications: false, ..s };
        let mut i2 = inputs(&[], &[], &off, NOW);
        i2.disk_free = 6 << 30;
        let mut st = State::default();
        let (shown, send) = decide(active(&i2), &mut st, &i2, false);
        assert_eq!(shown.len(), 1);
        assert!(send.is_empty());
        assert!(in_quiet_hours(23) && in_quiet_hours(7) && !in_quiet_hours(8) && !in_quiet_hours(21));
    }

    #[test]
    fn free_resets_early_and_banked_are_noticed_once() {
        let s = AlertSettings::default();
        let mut st = State::default();
        // A week 60% used with 3 days to go...
        let before = [Win { used: 60.0, ..week(60.0, 4 * 86_400) }];
        notice_gifts(&mut st, &inputs(&before, &[], &s, NOW));
        assert!(st.gifts.is_empty(), "the first reading only learns");
        // ...is suddenly a new week, nearly empty: reset early.
        let after = [Win { used: 2.0, resets_at: NOW + 7 * 86_400, ..week(2.0, 0) }];
        notice_gifts(&mut st, &inputs(&after, &[], &s, NOW + 60));
        assert_eq!(st.gifts.len(), 1);
        assert!(st.gifts[0].title.contains("Claude weekly limit was reset early"), "{:?}", st.gifts[0]);
        assert!(st.gifts[0].body.starts_with("It’s back to 98% left"), "{}", st.gifts[0].body);
        notice_gifts(&mut st, &inputs(&after, &[], &s, NOW + 120));
        assert_eq!(st.gifts.len(), 1, "once");
        // A usual reset (the old window had ended) is no gift.
        let mut st2 = State::default();
        let ending = [Win { used: 90.0, resets_at: NOW + 60, ..week(90.0, 7 * 86_400 - 60) }];
        notice_gifts(&mut st2, &inputs(&ending, &[], &s, NOW));
        let fresh = [Win { used: 0.0, resets_at: NOW + 7 * 86_400 + 60, ..week(0.0, 0) }];
        notice_gifts(&mut st2, &inputs(&fresh, &[], &s, NOW + 120));
        assert!(st2.gifts.is_empty());
        // Banked resets: what's there at first is known; a new one is news.
        let mut st3 = State::default();
        let one = [BankedReset { id: "a".into(), label: "Gemini reset".into(), ..Default::default() }];
        let mut i = inputs(&[], &[], &s, NOW);
        i.banked = &one;
        notice_gifts(&mut st3, &i);
        assert!(st3.gifts.is_empty());
        let two = [one[0].clone(), BankedReset { id: "b".into(), label: "Weekly reset".into(), ..Default::default() }];
        i.banked = &two;
        notice_gifts(&mut st3, &i);
        assert_eq!(st3.gifts.len(), 1);
        assert_eq!(st3.gifts[0].title, "You got a free reset in Antigravity");
        assert!(gift_alerts(&st3, NOW + 3600).iter().all(|a| a.kind == Kind::Gift));
        assert!(gift_alerts(&st3, NOW + 2 * 86_400).is_empty(), "off the card after a day");
    }

    #[test]
    fn request_ids_carry_the_session() {
        let a = Alert {
            kind: Kind::Session,
            key: "drain:abc:w:1".into(),
            snooze_key: "drain:abc".into(),
            title: String::new(),
            body: String::new(),
            actions: vec![],
            cli_id: Some("abc".into()),
        };
        assert_eq!(Alert::parse_request_id(&a.request_id()), ("drain:abc:w:1".into(), "drain:abc".into(), Some("abc".into())));
        assert_eq!(Action::from_id(Action::Snooze(86_400).id()), Some(Action::Snooze(86_400)));
    }

    #[test]
    fn limit_changes_and_api_alarms() {
        let s = AlertSettings::default();
        let now = 10 * 86_400;
        let f = Finding { key: "lowered:x:1".into(), at: now - 60, who: "Claude".into(), title: "Claude: the weekly limit seems lower".into(), body: "…".into() };
        let old = Finding { key: "lowered:x:0".into(), at: now - 3 * 86_400, ..f.clone() };
        let findings = [f, old];
        let mut i = inputs(&[], &[], &s, now);
        i.findings = &findings;
        let a = active(&i);
        assert_eq!(a.len(), 1, "only the fresh one");
        assert!(a[0].title.contains("seems lower"));

        let low = [ProviderUsage { provider: Provider::OpenRouter, spent: Some(18.0), credits: Some(20.0), limit: Some(5.0), error: None, at: 0 }];
        let mut i = inputs(&[], &[], &s, 86_400 * 3);
        i.api = &low;
        let a = active(&i);
        assert_eq!(a.len(), 1);
        assert!(a[0].title.contains("OpenRouter credit is low"));
        assert!(a[0].body.contains("$2.00 left"));
    }
}
