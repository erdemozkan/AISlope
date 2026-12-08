//! Token use and what it would cost, from the logs Claude Code and Codex keep
//! on this Mac, plus the Codex plan limit its logs record.
//!
//! - Claude Code: `~/.claude/projects/**/*.jsonl`, one line per reply part; a
//!   reply's `message.usage` repeats on each part, so replies are counted once
//!   by message id and request id (resumed and forked sessions copy old replies
//!   into new files too).
//! - Codex: `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`; `token_count`
//!   events carry the running total per session and the plan's rate limits.
//!
//! Files are read from where the last read stopped, so a scan after the first
//! reads only what was added. Only files changed in the last `DAYS` days count.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Days shown, today included.
pub const DAYS: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
}

/// Tokens of one kind of work, and what they'd cost at API prices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tally {
    /// Input not read from the cache.
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub requests: u64,
    /// US dollars at API prices, for the tokens of priced models.
    pub cost: f64,
    /// Tokens of models with no known price (not in `cost`).
    pub unpriced: u64,
}

impl Tally {
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_write + self.cache_read
    }
    /// Share of input read from the cache, 0–1.
    pub fn cache_share(&self) -> f64 {
        let all = self.input + self.cache_write + self.cache_read;
        if all == 0 { 0.0 } else { self.cache_read as f64 / all as f64 }
    }
    fn add(&mut self, o: &Tally) {
        self.input += o.input;
        self.output += o.output;
        self.cache_write += o.cache_write;
        self.cache_read += o.cache_read;
        self.requests += o.requests;
        self.cost += o.cost;
        self.unpriced += o.unpriced;
    }
}

/// US dollars per million tokens.
#[derive(Clone, Copy, Debug)]
struct Price {
    input: f64,
    output: f64,
    write_5m: f64,
    write_1h: f64,
    read: f64,
}

/// Anthropic's list prices (first-party API), as of 2026-11.
fn claude_price(model: &str) -> Option<Price> {
    let p = |input, output, write_5m, write_1h, read| Price { input, output, write_5m, write_1h, read };
    // Longest ids first, so `claude-opus-5-5` isn't read as `claude-opus-5`.
    let table: &[(&str, Price)] = &[
        ("claude-fable-5-2", p(8.0, 40.0, 10.0, 16.0, 0.20)),
        ("claude-mythos-5-2", p(8.0, 40.0, 10.0, 16.0, 0.20)),
        ("claude-fable-5-1", p(10.0, 50.0, 12.5, 20.0, 0.25)),
        ("claude-mythos-5-1", p(10.0, 50.0, 12.5, 20.0, 0.25)),
        ("claude-fable-5", p(10.0, 50.0, 12.5, 20.0, 1.00)),
        ("claude-mythos-5", p(10.0, 50.0, 12.5, 20.0, 1.00)),
        ("claude-opus-5-5", p(4.0, 20.0, 5.0, 8.0, 0.20)),
        ("claude-opus-5", p(5.0, 25.0, 6.25, 10.0, 0.50)),
        ("claude-opus-4-8", p(5.0, 25.0, 6.25, 10.0, 0.50)),
        ("claude-opus-4-7", p(5.0, 25.0, 6.25, 10.0, 0.50)),
        ("claude-opus-4-6", p(5.0, 25.0, 6.25, 10.0, 0.50)),
        ("claude-sonnet-5-5", p(2.0, 10.0, 2.5, 4.0, 0.10)),
        ("claude-sonnet-5", p(2.0, 10.0, 2.5, 4.0, 0.20)),
        ("claude-sonnet-4-6", p(3.0, 15.0, 3.75, 6.0, 0.30)),
        ("claude-haiku-5-5", p(0.10, 0.50, 0.125, 0.20, 0.01)),
        ("claude-haiku-4-5", p(1.0, 5.0, 1.25, 2.0, 0.10)),
    ];
    let m = model.strip_prefix("anthropic.").unwrap_or(model);
    table
        .iter()
        .find(|(id, _)| m == *id || m.starts_with(&format!("{id}-")) || m.starts_with(&format!("{id}[")))
        .map(|(_, p)| *p)
}

/// OpenAI's list prices (standard tier, prompts up to 272K tokens), from
/// developers.openai.com/api/docs/pricing as of 2026-12. Cache writes, where
/// Codex reports them, are priced as input: the page lists no write price.
fn openai_price(model: &str) -> Option<Price> {
    let p = |input, output, read| Price { input, output, write_5m: input, write_1h: input, read };
    let table: &[(&str, Price)] = &[
        ("gpt-6.2-astra", p(8.0, 40.0, 0.40)),
        ("gpt-6.2-sol", p(2.0, 10.0, 0.10)),
        ("gpt-6.1-terra", p(1.0, 5.0, 0.05)),
        ("gpt-6.1-sol", p(2.0, 10.0, 0.10)),
        ("gpt-6-astra", p(10.0, 50.0, 1.00)),
        ("gpt-6-sol", p(2.0, 10.0, 0.20)),
        ("gpt-6-luna", p(0.10, 0.50, 0.01)),
        ("gpt-5.3-codex", p(1.75, 14.0, 0.175)),
    ];
    table.iter().find(|(id, _)| model == *id || model.starts_with(&format!("{id}-"))).map(|(_, p)| *p)
}

/// Google's Gemini API list prices (paid tier), from its pricing page as of
/// 2026-12. Output includes thinking; the cached price is implicit caching.
fn gemini_price(model: &str) -> Option<Price> {
    let p = |input, output, read| Price { input, output, write_5m: input, write_1h: input, read };
    let table: &[(&str, Price)] = &[
        ("gemini-4-carbon", p(4.0, 20.0, 0.20)),
        ("gemini-4-argon", p(4.0, 20.0, 0.20)),
        ("gemini-4-neon", p(3.0, 15.0, 0.15)),
        ("gemini-4-hydrogen", p(1.50, 7.50, 0.075)),
    ];
    table.iter().find(|(id, _)| model == *id || model.starts_with(&format!("{id}-"))).map(|(_, p)| *p)
}

/// A model id or display name as an API id: `Gemini 4 Neon (High)` →
/// `gemini-4-neon`, `Claude Opus 5.5 (Thinking)` → `claude-opus-5-5`.
fn api_id(model: &str) -> String {
    let base = model.split(" (").next().unwrap_or(model).trim().to_lowercase().replace(' ', "-");
    if base.starts_with("claude-") { base.replace('.', "-") } else { base }
}

/// Prices a call of any provider's model at its API list price: sets `cost`,
/// or leaves its tokens `unpriced` when the model has no known price.
pub fn price(model: &str, t: &mut Tally) {
    let id = api_id(model);
    match claude_price(&id).or_else(|| openai_price(&id)).or_else(|| gemini_price(&id)) {
        Some(p) => {
            t.cost = (t.input as f64 * p.input
                + t.output as f64 * p.output
                + t.cache_write as f64 * p.write_5m
                + t.cache_read as f64 * p.read)
                / 1e6;
            t.unpriced = 0;
        }
        None => {
            t.cost = 0.0;
            t.unpriced = t.tokens();
        }
    }
}

/// One Claude reply's usage, priced.
fn claude_tally(model: &str, usage: &Value, fast: bool) -> Tally {
    let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    let cache_write = n("cache_creation_input_tokens");
    let (w5, w1) = match usage.get("cache_creation") {
        Some(c) => (
            c.get("ephemeral_5m_input_tokens").and_then(Value::as_u64).unwrap_or(0),
            c.get("ephemeral_1h_input_tokens").and_then(Value::as_u64).unwrap_or(0),
        ),
        None => (cache_write, 0),
    };
    let mut t = Tally {
        input: n("input_tokens"),
        output: n("output_tokens"),
        cache_write,
        cache_read: n("cache_read_input_tokens"),
        requests: 1,
        ..Default::default()
    };
    match claude_price(model) {
        Some(p) => {
            // Fast mode is twice the price on every model that has it.
            let k = if fast { 2.0 } else { 1.0 } / 1e6;
            t.cost = k
                * (t.input as f64 * p.input
                    + t.output as f64 * p.output
                    + w5 as f64 * p.write_5m
                    + w1 as f64 * p.write_1h
                    + t.cache_read as f64 * p.read);
        }
        None => t.unpriced = t.tokens(),
    }
    t
}

/// The Codex plan limit, as its latest log line says.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    pub used_percent: f64,
    pub window_minutes: u64,
    /// Unix seconds.
    pub resets_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexLimits {
    pub plan: Option<String>,
    pub primary: Option<Limit>,
    pub secondary: Option<Limit>,
    /// When the log line was written (Unix seconds).
    pub as_of: u64,
}

/// One tool's use: today, each of the last `DAYS` days, and today by project.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolUsage {
    pub today: Tally,
    /// Oldest first; the last one is today. Day keys are `yyyymmdd`, local time.
    pub days: Vec<(u32, Tally)>,
    /// Today, most expensive (then most tokens) first.
    pub projects: Vec<(String, Tally)>,
    pub models: Vec<(String, Tally)>,
    /// The same over all `DAYS` days.
    #[serde(default)]
    pub week_projects: Vec<(String, Tally)>,
    #[serde(default)]
    pub week_models: Vec<(String, Tally)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    /// The first full read has finished.
    pub ready: bool,
    pub claude: ToolUsage,
    pub codex: ToolUsage,
    /// Tokens only: these models have no prices here.
    #[serde(default)]
    pub antigravity: ToolUsage,
    /// Antigravity's plan and quotas, from its hub when it runs.
    #[serde(default)]
    pub antigravity_quota: Option<crate::agyhub::AgyStatus>,
    /// Limit changes the quota watch noticed, newest first (the menu bar app fills this).
    #[serde(default)]
    pub findings: Vec<crate::quotawatch::Finding>,
    /// Claude sessions spending a limit fast, most first (the menu bar app fills this).
    #[serde(default)]
    pub drains: Vec<Drain>,
    pub codex_limits: Option<CodexLimits>,
    /// Unix seconds.
    pub scanned_at: u64,
}

/// One Claude session's share of a plan limit in the last hour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Drain {
    /// The Claude Code session id (its transcript's name).
    pub cli_id: String,
    pub project: String,
    /// The limit's window id and label: `claude:seven_day`, `weekly`.
    pub window: String,
    pub label: String,
    /// Percent of that limit used in the last hour.
    pub pct_last_hour: f64,
    /// What that hour cost at API prices.
    pub cost_last_hour: f64,
}

impl UsageReport {
    pub fn today_cost(&self) -> f64 {
        self.claude.today.cost + self.codex.today.cost + self.antigravity.today.cost
    }
}

/// The Claude Code session a transcript belongs to: its file name, or for a
/// subagent's (`<session>/subagents/agent-x.jsonl`) the folder above.
fn session_of(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    match path.parent() {
        Some(dir) if dir.file_name().is_some_and(|n| n == "subagents") => dir
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(stem),
        _ => stem,
    }
}

fn cache_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar/usage.json"))
}

/// Saves a report for `diskbar --usage-json` (the menu bar app reads every minute).
pub fn save_cached(r: &UsageReport) {
    let Some(p) = cache_path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(json) = serde_json::to_vec(r) {
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// The menu bar app's last report, if it is under 3 minutes old.
pub fn load_cached(now: SystemTime) -> Option<UsageReport> {
    let v: Value = serde_json::from_slice(&std::fs::read(cache_path()?).ok()?).ok()?;
    let at = v.get("scannedAt")?.as_u64()?;
    if unix(now).saturating_sub(at) > 180 {
        return None;
    }
    serde_json::from_value(v).ok()
}

/// Where a file's last read stopped.
#[derive(Default)]
struct FileState {
    offset: u64,
    /// Codex: the session's running total at `offset`, model and folder.
    codex_total: [u64; 4],
    model: String,
    project: String,
}

/// How often Antigravity's hub is asked. Google asks tools not to poll
/// Antigravity's usage often; its numbers move slowly anyway.
const HUB_EVERY: u64 = 15 * 60;

/// Whether the hub is due a read, last asked at `last`.
fn hub_due(last: u64, now: u64) -> bool {
    now.saturating_sub(last) >= HUB_EVERY
}

/// The last hub answer in the saved report, whatever the report's age, so a
/// relaunch or a `--usage-json` run doesn't ask the hub again too soon.
fn saved_hub_answer() -> Option<crate::agyhub::AgyStatus> {
    let v: Value = serde_json::from_slice(&std::fs::read(cache_path()?).ok()?).ok()?;
    serde_json::from_value(v.get("antigravityQuota")?.clone()).ok()
}

/// Reads the logs, remembers where it stopped, and adds up.
pub struct Collector {
    claude_root: PathBuf,
    codex_root: PathBuf,
    /// Antigravity's conversations folder.
    ag_root: PathBuf,
    /// Each conversation file, as of its last change (SQLite files change in place).
    ag_files: HashMap<PathBuf, (SystemTime, crate::antigravity::Conversation)>,
    /// Ask Antigravity's hub (off in tests); its last answer.
    ask_hub: bool,
    agy: Option<crate::agyhub::AgyStatus>,
    /// When the hub was last asked (Unix seconds), answered or not.
    hub_asked: u64,
    files: HashMap<PathBuf, FileState>,
    /// Claude replies already counted (message id + request id), with their
    /// time so old ones can be forgotten.
    seen: HashMap<String, u64>,
    /// Cost by (tool, hour since the epoch, model), for Claude and Codex.
    hourly: HashMap<(Tool, u64, String), f64>,
    /// By (tool, day, project, model).
    totals: HashMap<(Tool, u32, String, String), Tally>,
    /// Claude replies of the last two hours per session: (session id, project) -> (time, cost, model).
    recent: HashMap<(String, String), Vec<(u64, f64, String)>>,
    codex_limits: Option<CodexLimits>,
    ready: bool,
}

impl Collector {
    pub fn new() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let mut c = Self::with_roots(home.join(".claude/projects"), home.join(".codex/sessions"));
        c.ag_root = home.join(".gemini/antigravity/conversations");
        c.ask_hub = true;
        c.agy = saved_hub_answer();
        c.hub_asked = c.agy.as_ref().map_or(0, |a| a.as_of);
        c
    }

    pub fn with_roots(claude_root: PathBuf, codex_root: PathBuf) -> Self {
        Self {
            ag_root: codex_root.join("none"),
            ag_files: HashMap::new(),
            ask_hub: false,
            agy: None,
            hub_asked: 0,
            claude_root,
            codex_root,
            files: HashMap::new(),
            seen: HashMap::new(),
            hourly: HashMap::new(),
            recent: HashMap::new(),
            totals: HashMap::new(),
            codex_limits: None,
            ready: false,
        }
    }

    /// Reads what was added since the last scan and returns the totals.
    pub fn scan(&mut self, now: SystemTime) -> UsageReport {
        let cutoff = now - Duration::from_secs((DAYS as u64 + 1) * 86_400);
        let first_day = day_key(unix(now) - (DAYS as u64 - 1) * 86_400);
        let mut found = Vec::new();
        walk(&self.claude_root.clone(), cutoff, &mut found, Tool::Claude);
        walk(&self.codex_root.clone(), cutoff, &mut found, Tool::Codex);
        for (path, tool) in found {
            match tool {
                Tool::Claude => self.read_claude(&path),
                Tool::Codex => self.read_codex(&path),
                Tool::Antigravity => {}
            }
        }
        self.read_antigravity(cutoff);
        if self.ask_hub && hub_due(self.hub_asked, unix(now)) {
            self.hub_asked = unix(now);
            if let Some(s) = crate::agyhub::fetch(unix(now)) {
                self.agy = Some(s);
            }
        }
        // A hub that stopped answering: keep its last answer for an hour.
        self.agy = self.agy.take().filter(|s| unix(now).saturating_sub(s.as_of) < 3600);
        // Forget days that fell out of the window.
        self.totals.retain(|(_, day, _, _), _| *day >= first_day);
        let first_hour = unix(cutoff) / 3600;
        self.hourly.retain(|(_, h, _), _| *h >= first_hour);
        // Replies older than the days kept can't be counted twice any more.
        let oldest = unix(cutoff);
        self.seen.retain(|_, t| *t >= oldest);
        let two_hours_ago = unix(now).saturating_sub(2 * 3600);
        for v in self.recent.values_mut() {
            v.retain(|(t, _, _)| *t >= two_hours_ago);
        }
        self.recent.retain(|_, v| !v.is_empty());
        self.ready = true;
        self.report(now)
    }

    /// What `tool`'s calls to models `keep` accepts cost at API prices between
    /// `t0` and `t1` (Unix seconds), to the hour: an hour counts when its middle
    /// falls in the span. Covers the days the logs are read for.
    pub fn cost_between(&self, tool: Tool, t0: u64, t1: u64, keep: &dyn Fn(&str) -> bool) -> f64 {
        let inside = |h: u64| {
            let mid = h * 3600 + 1800;
            mid > t0 && mid <= t1
        };
        if tool == Tool::Antigravity {
            return self
                .ag_files
                .values()
                .flat_map(|(_, c)| c.calls.iter())
                .filter(|k| inside(k.at / 3600) && keep(&k.model))
                .map(|k| k.tally.cost)
                .sum();
        }
        self.hourly
            .iter()
            .filter(|((t, h, m), _)| *t == tool && inside(*h) && keep(m))
            .map(|(_, c)| *c)
            .sum()
    }

    /// Each Claude session's cost in `[t0, t1]` for models `keep` accepts:
    /// (session id, project, cost), most first. Covers the last two hours.
    pub fn session_costs(&self, t0: u64, t1: u64, keep: &dyn Fn(&str) -> bool) -> Vec<(String, String, f64)> {
        let mut out: Vec<(String, String, f64)> = self
            .recent
            .iter()
            .map(|((id, project), v)| {
                let c = v.iter().filter(|(t, _, m)| *t > t0 && *t <= t1 && keep(m)).map(|(_, c, _)| c).sum();
                (id.clone(), project.clone(), c)
            })
            .filter(|x| x.2 > 0.0)
            .collect();
        out.sort_by(|a, b| b.2.total_cmp(&a.2));
        out
    }

    fn report(&self, now: SystemTime) -> UsageReport {
        let today = day_key(unix(now));
        let day_keys: Vec<u32> =
            (0..DAYS as u64).rev().map(|i| day_key(unix(now) - i * 86_400)).collect();
        let tool_usage = |tool: Tool| {
            let mut u = ToolUsage { days: day_keys.iter().map(|d| (*d, Tally::default())).collect(), ..Default::default() };
            let mut projects: HashMap<&str, Tally> = HashMap::new();
            let mut models: HashMap<&str, Tally> = HashMap::new();
            let mut week_projects: HashMap<&str, Tally> = HashMap::new();
            let mut week_models: HashMap<&str, Tally> = HashMap::new();
            let ag: Vec<(u32, &str, &str, &Tally)> = if tool == Tool::Antigravity {
                self.ag_files
                    .values()
                    .flat_map(|(_, c)| c.calls.iter().map(move |k| (day_key(k.at), c.project.as_str(), k.model.as_str(), &k.tally)))
                    .collect()
            } else {
                self.totals
                    .iter()
                    .filter(|((t, ..), _)| *t == tool)
                    .map(|((_, d, p, m), t)| (*d, p.as_str(), m.as_str(), t))
                    .collect()
            };
            for (day, project, model, tally) in ag {
                let day = &day;
                if let Some((_, d)) = u.days.iter_mut().find(|(k, _)| k == day) {
                    d.add(tally);
                    week_projects.entry(project).or_default().add(tally);
                    week_models.entry(model).or_default().add(tally);
                }
                if *day == today {
                    u.today.add(tally);
                    projects.entry(project).or_default().add(tally);
                    models.entry(model).or_default().add(tally);
                }
            }
            let sorted = |m: HashMap<&str, Tally>| {
                let mut v: Vec<(String, Tally)> = m.into_iter().map(|(k, t)| (k.to_string(), t)).collect();
                v.sort_by(|a, b| b.1.cost.total_cmp(&a.1.cost).then(b.1.tokens().cmp(&a.1.tokens())));
                v
            };
            u.projects = sorted(projects);
            u.models = sorted(models);
            u.week_projects = sorted(week_projects);
            u.week_models = sorted(week_models);
            u
        };
        UsageReport {
            ready: self.ready,
            claude: tool_usage(Tool::Claude),
            codex: tool_usage(Tool::Codex),
            antigravity: tool_usage(Tool::Antigravity),
            antigravity_quota: self.agy.clone(),
            codex_limits: self.codex_limits.clone(),
            findings: Vec::new(),
            drains: Vec::new(),
            scanned_at: unix(now),
        }
    }

    /// Rereads each Antigravity conversation that changed since the last scan.
    fn read_antigravity(&mut self, cutoff: SystemTime) {
        let Ok(entries) = std::fs::read_dir(&self.ag_root) else { return };
        let mut live = HashSet::new();
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "db") {
                continue;
            }
            // Its write-ahead log changes first while Antigravity has it open.
            let changed = [path.clone(), path.with_extension("db-wal")]
                .iter()
                .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
                .max();
            let Some(changed) = changed.filter(|t| *t >= cutoff) else { continue };
            live.insert(path.clone());
            if self.ag_files.get(&path).is_some_and(|(t, _)| *t == changed) {
                continue;
            }
            // Unreadable right now (mid-write): keep the last read and try next time.
            if let Some(c) = crate::antigravity::read(&path) {
                self.ag_files.insert(path, (changed, c));
            }
        }
        self.ag_files.retain(|p, _| live.contains(p));
    }

    fn read_claude(&mut self, path: &Path) {
        let fallback = project_from_dir(path, &self.claude_root);
        let offset = self.files.get(path).map_or(0, |st| st.offset);
        let end = stream_new(path, offset, &mut |line| self.claude_line(path, &fallback, line));
        if let Some(end) = end {
            self.files.entry(path.to_path_buf()).or_default().offset = end;
        }
    }

    /// Counts one line of a Claude transcript, if it's a reply not counted yet.
    fn claude_line(&mut self, path: &Path, fallback: &str, line: &str) {
        {
            // Cheap filter before parsing: only replies carry usage.
            if !line.contains("\"usage\"") || !line.contains("\"assistant\"") {
                return;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else { return };
            if v.get("type").and_then(Value::as_str) != Some("assistant") {
                return;
            }
            let Some(msg) = v.get("message") else { return };
            let model = msg.get("model").and_then(Value::as_str).unwrap_or("");
            let Some(usage) = msg.get("usage") else { return };
            if model.is_empty() || model == "<synthetic>" {
                return;
            }
            let id = format!(
                "{}:{}",
                msg.get("id").and_then(Value::as_str).unwrap_or(""),
                v.get("requestId").and_then(Value::as_str).unwrap_or("")
            );
            let Some(ts) = v.get("timestamp").and_then(Value::as_str).and_then(parse_ts) else { return };
            if id != ":" && self.seen.insert(id, ts).is_some() {
                return;
            }
            let project = v
                .get("cwd")
                .and_then(Value::as_str)
                .and_then(|c| Path::new(c).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| fallback.to_string());
            let fast = usage.get("speed").and_then(Value::as_str) == Some("fast");
            let t = claude_tally(model, usage, fast);
            *self.hourly.entry((Tool::Claude, ts / 3600, model.to_string())).or_default() += t.cost;
            self.recent.entry((session_of(path), project.clone())).or_default().push((ts, t.cost, model.to_string()));
            self.totals
                .entry((Tool::Claude, day_key(ts), project, model.to_string()))
                .or_default()
                .add(&t);
        }
    }

    fn read_codex(&mut self, path: &Path) {
        let st = self.files.entry(path.to_path_buf()).or_default();
        let offset = st.offset;
        let (mut total, mut model, mut project) = (st.codex_total, st.model.clone(), st.project.clone());
        let mut adds = Vec::new();
        let mut limits = None;
        let end = stream_new(path, offset, &mut |line| {
            let is_ctx = line.contains("\"turn_context\"");
            if !is_ctx && !line.contains("\"token_count\"") {
                return;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else { return };
            let Some(p) = v.get("payload") else { return };
            let ts = v.get("timestamp").and_then(Value::as_str).and_then(parse_ts);
            if v.get("type").and_then(Value::as_str) == Some("turn_context") {
                if let Some(m) = p.get("model").and_then(Value::as_str) {
                    model = m.to_string();
                }
                if let Some(c) = p.get("cwd").and_then(Value::as_str).and_then(|c| Path::new(c).file_name()) {
                    project = c.to_string_lossy().into_owned();
                }
                return;
            }
            if p.get("type").and_then(Value::as_str) != Some("token_count") {
                return;
            }
            if let (Some(rl), Some(ts)) = (p.get("rate_limits"), ts) {
                limits = Some(codex_limits(rl, ts));
            }
            let Some(tot) = p.get("info").and_then(|i| i.get("total_token_usage")) else { return };
            let n = |k: &str| tot.get(k).and_then(Value::as_u64).unwrap_or(0);
            let input = n("input_tokens");
            let cached = n("cached_input_tokens");
            let now_total = [input.saturating_sub(cached), cached, n("cache_write_input_tokens"), n("output_tokens")];
            // The total only grows; a repeated event adds nothing. A smaller
            // total is a new count (the session restarted it): take it whole.
            if now_total.iter().zip(total.iter()).any(|(a, b)| a < b) {
                total = [0; 4];
            }
            let delta: Vec<u64> = now_total.iter().zip(total.iter()).map(|(a, b)| a - b).collect();
            total = now_total;
            if delta.iter().all(|d| *d == 0) {
                return;
            }
            let Some(ts) = ts else { return };
            adds.push((
                ts,
                Tally {
                    input: delta[0],
                    cache_read: delta[1],
                    cache_write: delta[2],
                    output: delta[3],
                    requests: 1,
                    ..Default::default()
                },
            ));
        });
        let Some(end) = end else { return };
        let st = self.files.entry(path.to_path_buf()).or_default();
        st.offset = end;
        st.codex_total = total;
        st.model = model.clone();
        st.project = project.clone();
        let project = if project.is_empty() { "Codex".to_string() } else { project };
        let model = if model.is_empty() { "codex".to_string() } else { model };
        for (ts, mut t) in adds {
            price(&model, &mut t);
            *self.hourly.entry((Tool::Codex, ts / 3600, model.clone())).or_default() += t.cost;
            let day = day_key(ts);
            self.totals.entry((Tool::Codex, day, project.clone(), model.clone())).or_default().add(&t);
        }
        if let Some(l) = limits {
            if self.codex_limits.as_ref().is_none_or(|old| old.as_of <= l.as_of) {
                self.codex_limits = Some(l);
            }
        }
    }

    /// Every (tool, day, project, model) total held now.
    pub fn rows(&self) -> Rows {
        let mut out: Rows = self.totals.clone();
        for (_, c) in self.ag_files.values() {
            for k in &c.calls {
                out.entry((Tool::Antigravity, day_key(k.at), c.project.clone(), k.model.clone())).or_default().add(&k.tally);
            }
        }
        out
    }

    /// Everything the tools' logs still hold, however old: each file read once,
    /// a line at a time. Slow (it reads gigabytes), so off the main thread.
    pub fn read_everything() -> Rows {
        let mut c = Self::new();
        c.ask_hub = false;
        let mut found = Vec::new();
        walk(&c.claude_root.clone(), SystemTime::UNIX_EPOCH, &mut found, Tool::Claude);
        walk(&c.codex_root.clone(), SystemTime::UNIX_EPOCH, &mut found, Tool::Codex);
        for (path, tool) in found {
            match tool {
                Tool::Claude => c.read_claude(&path),
                Tool::Codex => c.read_codex(&path),
                Tool::Antigravity => {}
            }
        }
        c.read_antigravity(SystemTime::UNIX_EPOCH);
        c.rows()
    }
}

/// Totals by (tool, day, project, model).
pub type Rows = HashMap<(Tool, u32, String, String), Tally>;

/// Gives `each` every complete line added to `path` after `offset`, one at a
/// time (a transcript can be gigabytes), and returns where the next read
/// starts. A half-written last line is left for next time.
fn stream_new(path: &Path, offset: u64, each: &mut dyn FnMut(&str)) -> Option<u64> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // Replaced or cut short: read it again.
    let mut offset = if len < offset { 0 } else { offset };
    if len == offset {
        return None;
    }
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut r = BufReader::with_capacity(1 << 20, f.take(len - offset));
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = r.read_until(b'\n', &mut buf).ok()?;
        if n == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        offset += n as u64;
        each(String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']));
    }
    Some(offset)
}

fn codex_limits(rl: &Value, ts: u64) -> CodexLimits {
    let limit = |k: &str| {
        let l = rl.get(k)?;
        Some(Limit {
            used_percent: l.get("used_percent").and_then(Value::as_f64)?,
            window_minutes: l.get("window_minutes").and_then(Value::as_u64).unwrap_or(0),
            resets_at: l.get("resets_at").and_then(Value::as_u64).unwrap_or(0),
        })
    };
    CodexLimits {
        plan: rl.get("plan_type").and_then(Value::as_str).map(String::from),
        primary: limit("primary"),
        secondary: limit("secondary"),
        as_of: ts,
    }
}

/// `.jsonl` files under `root` changed after `cutoff`.
fn walk(root: &Path, cutoff: SystemTime, out: &mut Vec<(PathBuf, Tool)>, tool: Tool) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let path = e.path();
        if ft.is_dir() {
            walk(&path, cutoff, out, tool);
        } else if ft.is_file() && path.extension().is_some_and(|x| x == "jsonl") {
            let recent = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t >= cutoff);
            if recent {
                out.push((path, tool));
            }
        }
    }
}

/// `~/.claude/projects/-Users-me-projects-Shop/x.jsonl` → `Shop`.
fn project_from_dir(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .and_then(|p| p.components().next())
        .map(|c| c.as_os_str().to_string_lossy().rsplit('-').next().unwrap_or("").to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Other".into())
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `2026-11-21T10:10:11.218Z` → Unix seconds (UTC).
pub fn parse_ts(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + se;
    (secs >= 0).then_some(secs as u64)
}

/// Unix seconds → `yyyymmdd` in local time.
pub fn day_key(secs: u64) -> u32 {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    ((tm.tm_year + 1900) * 10_000 + (tm.tm_mon + 1) * 100 + tm.tm_mday) as u32
}

/// Short weekday name for a `yyyymmdd` key.
pub fn weekday(key: u32) -> &'static str {
    let (y, m, d) = ((key / 10_000) as i64, ((key / 100) % 100) as i64, (key % 100) as i64);
    // Sakamoto's method; 0 = Sunday.
    let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let w = (y + y / 4 - y / 100 + y / 400 + t[(m - 1) as usize] + d).rem_euclid(7);
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][w as usize]
}

/// `18.4M`, `950K`, `312`.
pub fn fmt_tokens(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.0}K", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// `$41.80`, `$0.42`, `$1,204`.
pub fn fmt_usd(x: f64) -> String {
    if x >= 1000.0 {
        let whole = x.round() as u64;
        let s = whole.to_string();
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        format!("${out}")
    } else {
        format!("${x:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diskbar-usage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn reply(id: &str, ts: &str, model: &str, cwd: &str, inp: u64, out: u64, w1h: u64, read: u64) -> String {
        serde_json::json!({
            "type": "assistant", "requestId": format!("req_{id}"), "timestamp": ts, "cwd": cwd,
            "message": { "id": format!("msg_{id}"), "model": model, "usage": {
                "input_tokens": inp, "output_tokens": out,
                "cache_creation_input_tokens": w1h, "cache_read_input_tokens": read,
                "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": w1h },
            }},
        })
        .to_string()
    }

    fn iso(secs: u64) -> String {
        // Back from Unix seconds to ISO, for test lines (UTC).
        let days = (secs / 86_400) as i64;
        let rem = secs % 86_400;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", rem / 3600, rem / 60 % 60, rem % 60)
    }

    #[test]
    fn timestamps_and_days() {
        assert_eq!(parse_ts("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_ts("2026-11-21T10:10:11.218Z"), Some(1_795_255_811));
        assert_eq!(parse_ts(&iso(1_795_255_811)), Some(1_795_255_811));
        assert_eq!(weekday(20261206), "Sun");
        assert_eq!(weekday(20260101), "Thu");
        assert_eq!(fmt_usd(1204.4), "$1,204");
        assert_eq!(fmt_tokens(18_400_000), "18.4M");
    }

    #[test]
    fn prices_match_the_longest_id() {
        assert_eq!(claude_price("claude-opus-5-5").unwrap().input, 4.0);
        assert_eq!(claude_price("claude-opus-5").unwrap().input, 5.0);
        assert_eq!(claude_price("claude-fable-5").unwrap().read, 1.0);
        assert_eq!(claude_price("claude-fable-5-2").unwrap().read, 0.20);
        assert!(claude_price("gpt-5").is_none());
    }

    #[test]
    fn claude_replies_are_priced_and_counted_once() {
        let root = tmp("claude");
        let dir = root.join("-Users-me-projects-Shop");
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let ts = iso(unix(now) - 60);
        // One reply written as two parts (same ids), plus another reply.
        let a = reply("a", &ts, "claude-opus-5-5", "/Users/me/projects/Shop", 1_000_000, 100_000, 1_000_000, 10_000_000);
        let b = reply("b", &ts, "claude-sonnet-5-5", "/Users/me/projects/Atlas", 0, 1_000_000, 0, 0);
        std::fs::write(dir.join("s.jsonl"), format!("{a}\n{a}\n{b}\n")).unwrap();
        let mut c = Collector::with_roots(root.clone(), root.join("none"));
        let r = c.scan(now);
        let t = r.claude.today;
        assert_eq!(t.requests, 2);
        // Opus 5.5: 1M in $4 + 0.1M out $2 + 1M 1h writes $8 + 10M reads $2 = $16; Sonnet 5.5: 1M out $10.
        assert!((t.cost - 26.0).abs() < 1e-6, "cost {}", t.cost);
        assert_eq!(r.claude.projects[0].0, "Shop");
        assert!((t.cache_share() - 10.0 / 12.0).abs() < 1e-9);

        // A copy of reply a in a forked session isn't counted again; a new line is.
        let c2 = reply("c", &ts, "claude-haiku-5-5", "/x/Shop", 1_000_000, 0, 0, 0);
        std::fs::write(dir.join("fork.jsonl"), format!("{a}\n")).unwrap();
        let mut f = std::fs::OpenOptions::new().append(true).open(dir.join("s.jsonl")).unwrap();
        use std::io::Write;
        write!(f, "{c2}\n{{\"half").unwrap();
        let r = c.scan(now);
        assert_eq!(r.claude.today.requests, 3);
        assert!((r.claude.today.cost - 26.1).abs() < 1e-6, "cost {}", r.claude.today.cost);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_counts_growth_of_the_total_and_reads_limits() {
        let root = tmp("codex");
        let now = SystemTime::now();
        let ts = iso(unix(now) - 60);
        let ctx = serde_json::json!({"timestamp": ts, "type": "turn_context", "payload": {"model": "gpt-6-luna", "cwd": "/Users/me/wr"}});
        let tc = |inp: u64, cached: u64, out: u64, used: f64| {
            serde_json::json!({"timestamp": ts, "type": "event_msg", "payload": {"type": "token_count",
                "info": {"total_token_usage": {"input_tokens": inp, "cached_input_tokens": cached, "output_tokens": out}},
                "rate_limits": {"plan_type": "free", "primary": {"used_percent": used, "window_minutes": 43200, "resets_at": 1797916570u64}, "secondary": null}}})
            .to_string()
        };
        let lines = [ctx.to_string(), tc(1000, 400, 50, 10.0), tc(1000, 400, 50, 10.0), tc(3000, 2000, 80, 11.0)];
        std::fs::write(root.join("rollout-1.jsonl"), lines.join("\n") + "\n").unwrap();
        let mut c = Collector::with_roots(root.join("none"), root.clone());
        let r = c.scan(now);
        let t = r.codex.today;
        assert_eq!((t.input, t.cache_read, t.output), (1000, 2000, 80));
        assert_eq!(t.requests, 2, "a repeated event adds nothing");
        // gpt-6-luna: $0.10 in, $0.01 cached, $0.50 out per million.
        assert!((t.cost - (1000.0 * 0.10 + 2000.0 * 0.01 + 80.0 * 0.50) / 1e6).abs() < 1e-12);
        assert_eq!(t.unpriced, 0);
        assert_eq!(r.codex.projects[0].0, "wr");
        let l = r.codex_limits.unwrap();
        assert_eq!(l.plan.as_deref(), Some("free"));
        assert_eq!(l.primary.unwrap().used_percent, 11.0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_hub_is_asked_every_15_minutes() {
        assert!(hub_due(0, 1_000_000), "never asked: due");
        assert!(!hub_due(1_000_000, 1_000_000 + 60), "a minute later: not due");
        assert!(!hub_due(1_000_000, 1_000_000 + 899));
        assert!(hub_due(1_000_000, 1_000_000 + 900));
    }

    #[test]
    fn other_providers_models_are_priced_by_name() {
        assert_eq!(api_id("Gemini 4 Neon (High)"), "gemini-4-neon");
        assert_eq!(api_id("Claude Opus 5.5 (Thinking)"), "claude-opus-5-5");
        assert_eq!(api_id("GPT-6.1 Sol"), "gpt-6.1-sol");
        let mut t = Tally { input: 1_000_000, output: 1_000_000, cache_read: 1_000_000, ..Default::default() };
        price("Gemini 4 Carbon (Medium)", &mut t);
        assert!((t.cost - (4.0 + 20.0 + 0.20)).abs() < 1e-9);
        price("gpt-6-sol-2026-11-01", &mut t);
        assert!((t.cost - (2.0 + 10.0 + 0.20)).abs() < 1e-9);
        price("gpt-6.1-sol", &mut t);
        assert!((t.cost - (2.0 + 10.0 + 0.10)).abs() < 1e-9, "6.1 isn't read as 6");
        price("some-new-model", &mut t);
        assert_eq!((t.cost, t.unpriced), (0.0, 3_000_000));
    }

    #[test]
    fn old_days_fall_out_of_the_window() {
        let root = tmp("window");
        let dir = root.join("-p-Shop");
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let old = reply("o", &iso(unix(now) - 10 * 86_400), "claude-opus-5-5", "/p/Shop", 1, 1, 0, 0);
        let new = reply("n", &iso(unix(now) - 2 * 86_400), "claude-opus-5-5", "/p/Shop", 1_000_000, 0, 0, 0);
        std::fs::write(dir.join("s.jsonl"), format!("{old}\n{new}\n")).unwrap();
        let r = Collector::with_roots(root.clone(), root.join("none")).scan(now);
        assert_eq!(r.claude.days.len(), DAYS);
        assert_eq!(r.claude.days.iter().map(|(_, t)| t.requests).sum::<u64>(), 1);
        assert_eq!(r.claude.today.requests, 0);
        // The week's totals hold the call from two days ago, not the old one.
        assert_eq!(r.claude.week_models.len(), 1);
        assert_eq!(r.claude.week_models[0].1.requests, 1);
        assert_eq!(r.claude.week_projects[0].0, "Shop");
        assert!(r.claude.projects.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
