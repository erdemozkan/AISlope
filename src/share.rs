//! Sharing daily totals, for the public averages at bristolwrites.com/aislope.
//! Off unless the person turns it on in Settings.
//!
//! What goes out, once a day: a random id made here, and per finished day the
//! tokens and requests of each tool and model. Never project names, costs,
//! prompts or anything about the account. The id can be thrown away (with
//! everything sent under it) from Settings.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::history::History;
use crate::usage::{Tally, Tool};

pub const SITE: &str = "https://bristolwrites.com/aislope";
const ENDPOINT: &str = "https://bristolwrites.com/aislope/api/usage";
/// A send that failed is tried again after this long.
const RETRY_SECS: u64 = 3600;
/// Days sent at once at most (the first send after turning it on).
const MAX_DAYS: usize = 31;
/// Models per day at most; the server refuses more.
const MAX_ROWS: usize = 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    /// 32 hex characters, random; empty until sharing is first turned on.
    id: String,
    /// The last day sent (`yyyymmdd`).
    sent_through: u32,
    /// When a send was last tried (Unix seconds).
    tried_at: u64,
}

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar/share.json"))
}

fn load() -> State {
    path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(s: &State) {
    let Some(p) = path() else { return };
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(json) = serde_json::to_vec_pretty(s) {
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// A new random id, from the system's random source.
fn new_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").ok()?, &mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// A model's name with only the characters the server takes; never free text.
fn clean_model(m: &str) -> String {
    let s: String = m.chars().filter(|c| c.is_ascii_alphanumeric() || "._:/-".contains(*c)).take(64).collect();
    if s.is_empty() { "unknown".into() } else { s.to_lowercase() }
}

fn tool_name(t: Tool) -> &'static str {
    match t {
        Tool::Claude => "claude",
        Tool::Codex => "codex",
        Tool::Antigravity => "antigravity",
    }
}

/// What would be sent: the finished days after `sent_through` (the newest
/// `MAX_DAYS` of them), projects added together. None when there's nothing new.
/// Also returns the last day it covers.
pub fn payload(h: &History, id: &str, sent_through: u32, today: u32) -> Option<(Value, u32)> {
    let mut days: Vec<u32> = h.rows.iter().map(|r| r.day).filter(|d| *d > sent_through && *d < today).collect();
    days.dedup();
    let days: Vec<u32> = days.into_iter().rev().take(MAX_DAYS).rev().collect();
    let last = *days.last()?;
    let out: Vec<Value> = days
        .iter()
        .map(|day| {
            let mut by: HashMap<(Tool, String), Tally> = HashMap::new();
            for r in h.rows.iter().filter(|r| r.day == *day) {
                let t = by.entry((r.tool, clean_model(&r.model))).or_default();
                t.input += r.tally.input;
                t.output += r.tally.output;
                t.cache_read += r.tally.cache_read;
                t.cache_write += r.tally.cache_write;
                t.requests += r.tally.requests;
            }
            let mut rows: Vec<((Tool, String), Tally)> = by.into_iter().collect();
            rows.sort_by(|a, b| b.1.tokens().cmp(&a.1.tokens()).then_with(|| a.0.cmp(&b.0)));
            rows.truncate(MAX_ROWS);
            let rows: Vec<Value> = rows
                .into_iter()
                .map(|((tool, model), t)| {
                    json!({
                        "tool": tool_name(tool), "model": model,
                        "input": t.input, "output": t.output,
                        "cacheRead": t.cache_read, "cacheWrite": t.cache_write, "requests": t.requests,
                    })
                })
                .collect();
            json!({ "day": day, "rows": rows })
        })
        .collect();
    Some((json!({ "v": 1, "id": id, "days": out }), last))
}

/// Exactly what the next send would carry (`--share-preview`), with a
/// placeholder id if none has been made yet. Sends nothing.
pub fn preview(now: u64) -> Value {
    let s = load();
    let id = if s.id.is_empty() { "0".repeat(32) } else { s.id.clone() };
    payload(&crate::history::load(), &id, s.sent_through, crate::usage::day_key(now)).map_or(Value::Null, |p| p.0)
}

/// Sends `body` with `method`; true when the server took it. The body goes in
/// on stdin, and curl ignores ~/.curlrc and anything but HTTPS.
fn send(method: &str, body: &Value) -> bool {
    let child = Command::new("/usr/bin/curl")
        .args(["-q", "-sS", "--proto", "=https", "--max-time", "15", "-X", method])
        .args(["-H", "content-type: application/json", "--data-binary", "@-", "-o", "/dev/null", "-w", "%{http_code}", ENDPOINT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body.to_string().as_bytes());
    }
    let Ok(out) = child.wait_with_output() else { return false };
    String::from_utf8_lossy(&out.stdout).trim().starts_with('2')
}

/// Sends the finished days not sent yet, if sharing is on and it's time.
/// Called from the usage thread; quiet when there's nothing to do.
pub fn run(h: &History, on: bool, now: u64) {
    if !on {
        return;
    }
    let mut s = load();
    if now.saturating_sub(s.tried_at) < RETRY_SECS {
        return;
    }
    if s.id.is_empty() {
        let Some(id) = new_id() else { return };
        s.id = id;
    }
    let Some((body, last)) = payload(h, &s.id, s.sent_through, crate::usage::day_key(now)) else {
        return;
    };
    s.tried_at = now;
    if send("POST", &body) {
        s.sent_through = last;
    }
    save(&s);
}

/// Asks the server to forget everything sent from this Mac, then forgets the
/// id here too, so later sharing starts as someone new. True when the server
/// confirmed (or nothing was ever sent).
pub fn forget() -> bool {
    let s = load();
    if s.id.is_empty() {
        return true;
    }
    if !send("DELETE", &json!({ "id": s.id })) {
        return false;
    }
    save(&State::default());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::Rows;

    #[test]
    fn only_finished_days_and_never_a_project_name() {
        let mut h = History::default();
        let mut rows = Rows::new();
        let t = |n: u64| Tally { input: n, output: 1, requests: 2, cost: 9.5, ..Default::default() };
        rows.insert((Tool::Claude, 20261205, "secret-client".into(), "Claude Fable 5.2 (beta)".into()), t(100));
        rows.insert((Tool::Claude, 20261205, "other".into(), "Claude Fable 5.2 (beta)".into()), t(50));
        rows.insert((Tool::Codex, 20261206, "secret-client".into(), "gpt-5".into()), t(7));
        rows.insert((Tool::Claude, 20261207, "secret-client".into(), "m".into()), t(1)); // today: not finished
        h.merge(&rows);
        let id = "0123456789abcdef0123456789abcdef";
        let (body, last) = payload(&h, id, 0, 20261207).unwrap();
        assert_eq!(last, 20261206);
        let text = body.to_string();
        assert!(!text.contains("secret") && !text.contains("other") && !text.contains("cost") && !text.contains("9.5"), "{text}");
        assert_eq!(body["days"].as_array().unwrap().len(), 2);
        // The two projects are one row, and the model's name is cut down to safe characters.
        assert_eq!(body["days"][0]["rows"], json!([{ "tool": "claude", "model": "claudefable5.2beta", "input": 150, "output": 2, "cacheRead": 0, "cacheWrite": 0, "requests": 4 }]));
        // Already sent through the 5th: only the 6th goes.
        let (body, _) = payload(&h, id, 20261205, 20261207).unwrap();
        assert_eq!(body["days"].as_array().unwrap().len(), 1);
        // Nothing new: nothing is sent.
        assert!(payload(&h, id, 20261206, 20261207).is_none());
    }

    #[test]
    fn ids_are_random_and_well_formed() {
        let (a, b) = (new_id().unwrap(), new_id().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
