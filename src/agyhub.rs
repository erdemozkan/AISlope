//! Antigravity's plan and model quotas, from its local hub (`agy --hub`).
//!
//! The hub writes `~/.gemini/antigravity/daemon/hub_<port>.json` with its pid,
//! port and a CSRF token, readable only by you. Its `GetUserStatus` call answers
//! with the plan and credits; `RetrieveUserQuotaSummary` with each model group's
//! 5-hour and weekly limits (older hubs: per-model quota from the status).
//! The token is sent only to the hub, on 127.0.0.1, and never stored or shown.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

const SERVICE: &str = "/exa.language_server_pb.LanguageServerService/";
const TIMEOUT: Duration = Duration::from_secs(5);

/// One limit shared by a group of models (`Gemini` over 5 hours).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    /// `Gemini`, `Claude and GPT`; per-model fallback: `Gemini 4 Neon`.
    pub family: String,
    /// `5h`, `weekly`; empty when the hub doesn't say.
    #[serde(default)]
    pub window: String,
    /// 0–100, the least left among the family's models.
    pub left_percent: f64,
    /// Unix seconds; 0 when unknown.
    pub resets_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgyStatus {
    /// `Google AI Pro`.
    pub plan: Option<String>,
    /// Least left first.
    pub quotas: Vec<Quota>,
    pub credits: Credits,
    /// Free resets Antigravity has given and not yet used (never claimed here).
    #[serde(default)]
    pub banked: Vec<BankedReset>,
    /// Unix seconds.
    pub as_of: u64,
}

/// A free reset Antigravity banked for you: claim it in Antigravity to refill
/// a limit early. AI Slope only reads these; it never claims one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BankedReset {
    pub id: String,
    /// What Antigravity calls it, or the model group it's for.
    pub label: String,
    /// How many of these are left.
    pub remaining: u32,
    /// Whether it can be claimed now; if not, why (in words).
    pub claimable: bool,
    pub why_not: Option<String>,
    /// Unix seconds; 0 when it doesn't expire.
    pub expires_at: u64,
}

/// Credits as the hub reports them. Zero values are left out of its answers,
/// so a field the plan has but the answer lacks is 0.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Credits {
    /// Google AI credits (Google One), used once the free limits run out.
    pub ai: Option<u64>,
    /// The fewest AI credits a request can start with.
    pub ai_minimum: u64,
    /// Plan credits: available and the monthly allowance, in the hub's units.
    pub prompt: Option<u64>,
    pub prompt_monthly: u64,
    pub flow: Option<u64>,
    pub flow_monthly: u64,
}

impl Quota {
    /// The window's length in seconds, when known.
    pub fn period(&self) -> u64 {
        match self.window.as_str() {
            "5h" => 5 * 3600,
            "weekly" => 7 * 86_400,
            _ => 0,
        }
    }

    /// Whether the window has started. A window opens with its first request:
    /// until then the hub gives no reset time, or "now plus the window" (which
    /// moves with every reading), and nothing is used.
    pub fn started(&self, as_of: u64) -> bool {
        if self.left_percent < 100.0 {
            return true;
        }
        self.resets_at != 0 && (self.period() == 0 || self.resets_at.abs_diff(as_of + self.period()) > 10 * 60)
    }

    /// `Gemini 5-hour`.
    pub fn label(&self) -> String {
        match self.window.as_str() {
            "" => self.family.clone(),
            "5h" => format!("{} 5-hour", self.family),
            w => format!("{} {w}", self.family),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubFile {
    pid: i32,
    http_port: u16,
    csrf_token: String,
}

/// The hub that's running, if any.
fn hub() -> Option<HubFile> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join(".gemini/antigravity/daemon");
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let name = e.file_name().to_string_lossy().to_string();
        if !(name.starts_with("hub_") && name.ends_with(".json")) {
            return None;
        }
        let h: HubFile = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
        // Old files stay behind after a hub exits: only a live pid counts, and
        // only if it's still Antigravity's (a recycled pid must not get the token).
        (h.pid > 0 && unsafe { libc::kill(h.pid, 0) } == 0 && is_hub(h.pid)).then_some(h)
    })
}

/// Whether `pid` runs Antigravity's hub (`agy`) or its language server.
fn is_hub(pid: i32) -> bool {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
    if n <= 0 {
        return false;
    }
    let path = String::from_utf8_lossy(&buf[..n as usize]).into_owned();
    let name = path.rsplit('/').next().unwrap_or("");
    // An updater renames the running binary: `agy.1796564727307857000.old`.
    let name = name.split('.').next().unwrap_or(name);
    name == "agy" || name == "language_server"
}

/// Asks the hub; None when no hub runs or it doesn't answer as expected.
pub fn fetch(now: u64) -> Option<AgyStatus> {
    let h = hub()?;
    let mut st = parse(&call(&h, "GetUserStatus")?, now)?;
    if let Some(v) = call(&h, "RetrieveUserQuotaSummary") {
        if let Some(groups) = parse_summary(&v) {
            st.quotas = groups;
        }
        st.banked = parse_banked(&v);
    }
    Some(st)
}

/// One call to the hub (Connect's JSON over HTTP/1.1, on 127.0.0.1 only).
fn call(h: &HubFile, method: &str) -> Option<Value> {
    let addr = SocketAddr::from(([127, 0, 0, 1], h.http_port));
    let mut s = TcpStream::connect_timeout(&addr, TIMEOUT).ok()?;
    s.set_read_timeout(Some(TIMEOUT)).ok()?;
    s.set_write_timeout(Some(TIMEOUT)).ok()?;
    let req = format!(
        "POST {SERVICE}{method} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nx-codeium-csrf-token: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        h.http_port, h.csrf_token
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut raw = Vec::new();
    // A real answer is a few kilobytes: nothing is read past 4 MB.
    s.take(4 << 20).read_to_end(&mut raw).ok()?;
    serde_json::from_slice(&http_body(&raw)?).ok()
}

/// Each group's 5-hour and weekly limits, least left first.
fn parse_summary(v: &Value) -> Option<Vec<Quota>> {
    let groups = v.pointer("/response/groups")?.as_array()?;
    let mut out = Vec::new();
    for g in groups {
        let name = g.get("displayName").and_then(Value::as_str).unwrap_or("Models");
        // "Gemini Models" → "Gemini"; "Claude and GPT models" → "Claude and GPT".
        let family = name.trim_end_matches(" models").trim_end_matches(" Models").to_string();
        for b in g.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            out.push(Quota {
                family: family.clone(),
                window: b.get("window").and_then(Value::as_str).unwrap_or("").to_string(),
                left_percent: b.get("remainingFraction").and_then(Value::as_f64).unwrap_or(0.0) * 100.0,
                resets_at: b.get("resetTime").and_then(Value::as_str).and_then(crate::usage::parse_ts).unwrap_or(0),
            });
        }
    }
    if out.is_empty() {
        return None;
    }
    // Least left first; on a tie the 5-hour limit, which runs out sooner.
    out.sort_by(|a, b| a.left_percent.total_cmp(&b.left_percent).then((a.window != "5h").cmp(&(b.window != "5h"))));
    Some(out)
}

/// The free resets in a quota summary: listed for the whole summary and per
/// model group (empty lists are left out of the answer).
fn parse_banked(v: &Value) -> Vec<BankedReset> {
    let mut lists: Vec<(&Value, String)> = Vec::new();
    if let Some(top) = v.pointer("/response/bankedResets") {
        lists.push((top, String::new()));
    }
    for g in v.pointer("/response/groups").and_then(Value::as_array).into_iter().flatten() {
        let name = g.get("displayName").and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(b) = g.get("bankedResets") {
            lists.push((b, name));
        }
    }
    let mut out: Vec<BankedReset> = Vec::new();
    for (list, group) in lists {
        for r in list.as_array().into_iter().flatten() {
            let id = r.get("resetId").and_then(Value::as_str).unwrap_or("").to_string();
            if out.iter().any(|x| !id.is_empty() && x.id == id) {
                continue;
            }
            let label = r
                .get("displayLabel")
                .and_then(Value::as_str)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| if group.is_empty() { "Free reset".into() } else { format!("{group} reset") });
            let why_not = r.get("ineligibleReason").and_then(Value::as_str).and_then(|w| {
                if w.ends_with("USAGE_BELOW_THRESHOLD") {
                    Some("usable once you've used more of the limit".to_string())
                } else if w.ends_with("PLAN_MANAGER_ONLY") {
                    Some("only your plan's manager can use it".to_string())
                } else {
                    None
                }
            });
            out.push(BankedReset {
                id,
                label,
                remaining: r.get("remainingCount").and_then(Value::as_u64).unwrap_or(1) as u32,
                claimable: r.get("claimable").and_then(Value::as_bool).unwrap_or(false),
                why_not,
                expires_at: r.get("expireTime").and_then(Value::as_str).and_then(crate::usage::parse_ts).unwrap_or(0),
            });
        }
    }
    out
}

/// The body of a 200 response, chunked or not.
fn http_body(raw: &[u8]) -> Option<Vec<u8>> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?.to_ascii_lowercase();
    if !head.starts_with("http/1.1 200") && !head.starts_with("http/1.0 200") {
        return None;
    }
    let body = &raw[split + 4..];
    if !head.contains("transfer-encoding: chunked") {
        return Some(body.to_vec());
    }
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        // A body that ends right after a chunk has nothing at `i`: not a panic.
        let line_end = i + body.get(i..)?.windows(2).position(|w| w == b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&body[i..line_end]).ok()?.split(';').next()?.trim(), 16).ok()?;
        if size == 0 {
            return Some(out);
        }
        let start = line_end + 2;
        out.extend_from_slice(body.get(start..start + size)?);
        i = start + size + 2;
    }
}

/// `gemini-4-neon-high` → `gemini-4-neon`; `Gemini 4 Neon (High)` → `Gemini 4 Neon`.
fn family_label(label: &str) -> String {
    label.split(" (").next().unwrap_or(label).trim().to_string()
}

fn parse(v: &Value, now: u64) -> Option<AgyStatus> {
    let us = v.get("userStatus")?;
    let plan = us
        .pointer("/userTier/description")
        .or_else(|| us.pointer("/planStatus/planInfo/planName"))
        .and_then(Value::as_str)
        .map(String::from);
    let mut quotas: Vec<Quota> = Vec::new();
    let configs = us.pointer("/cascadeModelConfigData/clientModelConfigs").and_then(Value::as_array);
    for c in configs.into_iter().flatten() {
        let (Some(label), Some(q)) = (c.get("label").and_then(Value::as_str), c.get("quotaInfo")) else { continue };
        // A missing fraction means none left (JSON drops zero values).
        let left = q.get("remainingFraction").and_then(Value::as_f64).unwrap_or(0.0) * 100.0;
        let resets_at = q.get("resetTime").and_then(Value::as_str).and_then(crate::usage::parse_ts).unwrap_or(0);
        let family = family_label(label);
        match quotas.iter_mut().find(|x| x.family == family) {
            Some(x) => {
                if left < x.left_percent {
                    x.left_percent = left;
                    x.resets_at = resets_at;
                }
            }
            None => quotas.push(Quota { family, window: String::new(), left_percent: left, resets_at }),
        }
    }
    let num = |p: &str| us.pointer(p).and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok()));
    let ai = us.pointer("/userTier/availableCredits").and_then(Value::as_array).and_then(|a| {
        a.iter().find(|c| c.get("creditType").and_then(Value::as_str) == Some("GOOGLE_ONE_AI"))
    });
    let plan_info = us.pointer("/planStatus/planInfo").is_some();
    let credits = Credits {
        ai: ai.map(|c| c.get("creditAmount").and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok())).unwrap_or(0)),
        ai_minimum: ai
            .and_then(|c| c.get("minimumCreditAmountForUsage"))
            .and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok()))
            .unwrap_or(0),
        prompt: plan_info.then(|| num("/planStatus/availablePromptCredits").unwrap_or(0)),
        prompt_monthly: num("/planStatus/planInfo/monthlyPromptCredits").unwrap_or(0),
        flow: plan_info.then(|| num("/planStatus/availableFlowCredits").unwrap_or(0)),
        flow_monthly: num("/planStatus/planInfo/monthlyFlowCredits").unwrap_or(0),
    };
    if plan.is_none() && quotas.is_empty() {
        return None;
    }
    quotas.sort_by(|a, b| a.left_percent.total_cmp(&b.left_percent));
    Some(AgyStatus { plan, quotas, credits, banked: Vec::new(), as_of: now })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_chunked_body_is_refused_not_a_panic() {
        // Ends right after the chunk's data, with no closing line.
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}";
        assert_eq!(http_body(raw), None);
        let whole = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        assert_eq!(http_body(whole), Some(b"{}".to_vec()));
    }

    #[test]
    fn free_resets_are_read_from_the_summary() {
        let v: Value = serde_json::from_str(r#"{"response":{"groups":[{"displayName":"Gemini Models","buckets":[],
            "bankedResets":[{"resetId":"r1","claimable":true,"remainingCount":2,"expireTime":"2026-12-20T00:00:00Z"}]}],
            "bankedResets":[{"resetId":"r2","displayLabel":"Weekly reset","ineligibleReason":"QUOTA_SUMMARY_BANKED_RESET_INELIGIBLE_REASON_USAGE_BELOW_THRESHOLD"}]}}"#).unwrap();
        let b = parse_banked(&v);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].label, "Weekly reset");
        assert!(!b[0].claimable);
        assert_eq!(b[0].why_not.as_deref(), Some("usable once you've used more of the limit"));
        assert_eq!(b[1].label, "Gemini Models reset");
        assert_eq!(b[1].remaining, 2);
        assert!(b[1].claimable && b[1].expires_at > 0);
        // None given: an empty list.
        assert!(parse_banked(&serde_json::json!({"response":{"groups":[]}})).is_empty());
    }

    #[test]
    fn an_unused_window_has_not_started() {
        let q = |left: f64, resets_at: u64| Quota { family: "Gemini".into(), window: "5h".into(), left_percent: left, resets_at };
        let as_of = 1_000_000;
        assert!(!q(100.0, 0).started(as_of), "no reset time");
        assert!(!q(100.0, as_of + 5 * 3600 - 120).started(as_of), "now plus the window");
        assert!(q(100.0, as_of + 3600).started(as_of), "a fixed reset an hour away");
        assert!(q(90.0, as_of + 5 * 3600).started(as_of), "something used");
    }

    #[test]
    fn families_keep_the_least_left() {
        let v: Value = serde_json::from_str(
            r#"{"userStatus":{"userTier":{"description":"Google AI Pro"},
            "cascadeModelConfigData":{"clientModelConfigs":[
              {"label":"Gemini 4 Neon (High)","quotaInfo":{"remainingFraction":0.4,"resetTime":"2026-12-06T18:41:31Z"}},
              {"label":"Gemini 4 Neon (Low)","quotaInfo":{"remainingFraction":0.9,"resetTime":"2026-12-06T18:41:31Z"}},
              {"label":"Claude Opus 5.5 (High)","quotaInfo":{"resetTime":"2026-12-07T00:00:00Z"}},
              {"label":"No quota"}]}}}"#,
        )
        .unwrap();
        let s = parse(&v, 5).unwrap();
        assert_eq!(s.plan.as_deref(), Some("Google AI Pro"));
        assert_eq!(s.quotas.len(), 2);
        assert_eq!(s.quotas[0].family, "Claude Opus 5.5");
        assert_eq!(s.quotas[0].left_percent, 0.0, "no fraction: none left");
        assert!((s.quotas[1].left_percent - 40.0).abs() < 1e-9);
        assert_eq!(s.quotas[1].resets_at, crate::usage::parse_ts("2026-12-06T18:41:31Z").unwrap());
        assert!(parse(&serde_json::json!({"code": "unauthenticated"}), 5).is_none());
    }

    #[test]
    fn credits_and_the_quota_summary() {
        let v: Value = serde_json::from_str(
            r#"{"userStatus":{"userTier":{"description":"Google AI Pro","availableCredits":[{"creditType":"GOOGLE_ONE_AI","minimumCreditAmountForUsage":"50"}]},
            "planStatus":{"planInfo":{"monthlyPromptCredits":50000,"monthlyFlowCredits":150000},"availablePromptCredits":500}}}"#,
        )
        .unwrap();
        let c = parse(&v, 1).unwrap().credits;
        assert_eq!((c.ai, c.ai_minimum), (Some(0), 50), "no amount in the answer: 0");
        assert_eq!((c.prompt, c.prompt_monthly, c.flow, c.flow_monthly), (Some(500), 50000, Some(0), 150000));

        let s: Value = serde_json::from_str(
            r#"{"response":{"groups":[
              {"displayName":"Gemini Models","buckets":[
                {"window":"weekly","remainingFraction":0.7,"resetTime":"2026-12-13T14:40:52Z"},
                {"window":"5h","remainingFraction":0.2,"resetTime":"2026-12-06T19:40:52Z"}]},
              {"displayName":"Claude and GPT models","buckets":[{"window":"5h","remainingFraction":1}]}]}}"#,
        )
        .unwrap();
        let q = parse_summary(&s).unwrap();
        assert_eq!(q.len(), 3);
        assert_eq!(q[0].label(), "Gemini 5-hour");
        assert!((q[0].left_percent - 20.0).abs() < 1e-9);
        assert_eq!(q[2].label(), "Claude and GPT 5-hour");
        assert_eq!(q[2].resets_at, 0);
        assert!(parse_summary(&serde_json::json!({})).is_none());
    }

    #[test]
    fn chunked_and_plain_bodies() {
        assert_eq!(http_body(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap(), b"{}");
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4\r\n\":1}\r\n0\r\n\r\n";
        assert_eq!(http_body(chunked).unwrap(), b"{\"a\":1}");
        assert!(http_body(b"HTTP/1.1 401 Unauthorized\r\n\r\n{}").is_none());
    }
}
