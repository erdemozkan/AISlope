//! API keys the person adds, and what each provider says about spend or credit.
//!
//! Keys live in the macOS Keychain (service "DiskBar API key", account = the
//! provider id) and are never written anywhere else or put in a command line:
//! each request hands its header to curl on stdin. Which providers were added,
//! and the budget or alert set for each, is in `api-keys.json`; the latest
//! answers in `api-usage.json`, so `diskbar --usage-json` can show them.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const KEYCHAIN_SERVICE: &str = "AI Slope API key";
/// The name keys were saved under before the app was renamed.
const OLD_KEYCHAIN_SERVICE: &str = "DiskBar API key";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    OpenRouter,
    Anthropic,
    OpenAi,
}

pub const PROVIDERS: [Provider; 3] = [Provider::OpenRouter, Provider::Anthropic, Provider::OpenAi];

impl Provider {
    pub fn id(self) -> &'static str {
        match self {
            Provider::OpenRouter => "openrouter",
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Provider::OpenRouter => "OpenRouter",
            Provider::Anthropic => "Anthropic",
            Provider::OpenAi => "OpenAI",
        }
    }
    /// What kind of key it takes, for the Add dialog.
    pub fn key_hint(self) -> &'static str {
        match self {
            Provider::OpenRouter => "An OpenRouter API key (sk-or-…). Shows credit left.",
            Provider::Anthropic => "An Anthropic admin key (sk-ant-admin…). Shows this month’s spend.",
            Provider::OpenAi => "An OpenAI admin key (sk-admin-…). Shows this month’s spend.",
        }
    }
    /// Credit (a balance that runs down) rather than spend (a total that grows).
    pub fn is_credit(self) -> bool {
        self == Provider::OpenRouter
    }
}

/// One added provider: the budget (spend) or alert line (credit), in dollars.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyConfig {
    pub provider: Provider,
    /// Spend: the monthly budget. Credit: warn below this.
    pub limit: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysConfig {
    pub keys: Vec<KeyConfig>,
}

/// What a provider said, as of `at`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsage {
    pub provider: Provider,
    /// Spend providers: dollars spent this month. Credit: dollars used in all.
    pub spent: Option<f64>,
    /// Credit providers: dollars bought in all.
    pub credits: Option<f64>,
    pub limit: Option<f64>,
    pub error: Option<String>,
    /// Unix seconds.
    pub at: u64,
}

impl ProviderUsage {
    pub fn left(&self) -> Option<f64> {
        Some(self.credits? - self.spent?)
    }
    /// Past its budget or below its alert line.
    pub fn alarming(&self) -> bool {
        match (self.provider.is_credit(), self.limit) {
            (true, Some(l)) => self.left().is_some_and(|left| left < l),
            (false, Some(l)) => self.spent.is_some_and(|s| s >= l),
            _ => false,
        }
    }
}

fn dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/DiskBar"))
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(name: &str) -> T {
    dir()
        .and_then(|d| std::fs::read(d.join(name)).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_json<T: Serialize>(name: &str, v: &T) {
    let Some(d) = dir() else { return };
    let _ = std::fs::create_dir_all(&d);
    let p = d.join(name);
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(json) = serde_json::to_vec_pretty(v) {
        if crate::settings::write_private(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

pub fn load_config() -> KeysConfig {
    load_json("api-keys.json")
}

pub fn load_usage() -> Vec<ProviderUsage> {
    load_json("api-usage.json")
}

fn save_usage(u: &[ProviderUsage]) {
    save_json("api-usage.json", &u.to_vec());
}

/// Stores the key in the Keychain and adds the provider.
pub fn add(provider: Provider, key: &str, limit: Option<f64>) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Enter a key.".into());
    }
    // A key is one word: a space or line break in it is a paste gone wrong,
    // and a line break would add a header to the request.
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("That doesn’t look like a key: it has a space or line break in it.".into());
    }
    security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, provider.id(), key.as_bytes())
        .map_err(|e| format!("Couldn’t save it in Keychain: {e}"))?;
    let mut c = load_config();
    c.keys.retain(|k| k.provider != provider);
    c.keys.push(KeyConfig { provider, limit });
    save_json("api-keys.json", &c);
    Ok(())
}

/// Deletes the key from the Keychain and forgets the provider.
pub fn remove(provider: Provider) {
    let _ = security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, provider.id());
    let _ = security_framework::passwords::delete_generic_password(OLD_KEYCHAIN_SERVICE, provider.id());
    let mut c = load_config();
    c.keys.retain(|k| k.provider != provider);
    save_json("api-keys.json", &c);
    let mut u = load_usage();
    u.retain(|x| x.provider != provider);
    save_usage(&u);
}

fn key_for(provider: Provider) -> Option<String> {
    if let Ok(b) = security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, provider.id()) {
        return String::from_utf8(b).ok();
    }
    // Saved under the old name: move it, so macOS asks about "AI Slope" from now on.
    let b = security_framework::passwords::get_generic_password(OLD_KEYCHAIN_SERVICE, provider.id()).ok()?;
    if security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, provider.id(), &b).is_ok() {
        let _ = security_framework::passwords::delete_generic_password(OLD_KEYCHAIN_SERVICE, provider.id());
    }
    String::from_utf8(b).ok()
}

/// GET `url` with `headers` given to curl on stdin (keys stay out of argv).
fn get(url: &str, headers: &[String]) -> Result<Value, String> {
    let mut child = Command::new("/usr/bin/curl")
        // `-q` first: no ~/.curlrc (it could add redirects, a proxy or a trace
        // file to a request that carries the key). HTTPS only.
        .args(["-q", "-sS", "--proto", "=https", "--globoff", "--max-time", "20", "-H", "@-", "-w", "\n%{http_code}", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(headers.join("\n").as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n').unwrap_or((&text, "0"));
    let code: u16 = code.trim().parse().unwrap_or(0);
    if code == 0 {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if !(200..300).contains(&code) {
        // A fixed phrase, not the provider's own text: some echo part of the key.
        let msg = match code {
            401 | 403 => "the key was refused",
            404 => "not found for this key",
            429 => "too many requests, trying again later",
            500..=599 => "the provider had a problem",
            _ => "request refused",
        };
        return Err(format!("HTTP {code}: {msg}"));
    }
    Ok(v)
}

/// Start of this month (UTC), as Unix seconds and ISO 8601.
fn month_start(now: u64) -> (u64, String) {
    let days = (now / 86_400) as i64;
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let iso = format!("{y:04}-{m:02}-01T00:00:00Z");
    let start = now - (d as u64 - 1) * 86_400 - now % 86_400;
    (start, iso)
}

/// Sums every `amount` under `v`: OpenAI's `{value}` objects (dollars), or
/// Anthropic's decimal strings in cents (`cents` = true).
fn sum_amounts(v: &Value, cents: bool) -> f64 {
    match v {
        Value::Object(m) => m
            .iter()
            .map(|(k, x)| {
                if k == "amount" {
                    let n = x
                        .get("value")
                        .and_then(|y| y.as_f64().or_else(|| y.as_str()?.parse().ok()))
                        .or_else(|| x.as_f64())
                        .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
                        .unwrap_or(0.0);
                    if cents { n / 100.0 } else { n }
                } else {
                    sum_amounts(x, cents)
                }
            })
            .sum(),
        Value::Array(a) => a.iter().map(|x| sum_amounts(x, cents)).sum(),
        _ => 0.0,
    }
}

fn fetch_one(k: &KeyConfig, now: u64) -> ProviderUsage {
    let mut u = ProviderUsage { provider: k.provider, spent: None, credits: None, limit: k.limit, error: None, at: now };
    let Some(key) = key_for(k.provider) else {
        u.error = Some("Key not found in Keychain.".into());
        return u;
    };
    let (start, start_iso) = month_start(now);
    let result: Result<(), String> = (|| {
        match k.provider {
            Provider::OpenRouter => {
                let v = get("https://openrouter.ai/api/v1/credits", &[format!("Authorization: Bearer {key}")])?;
                u.credits = v.pointer("/data/total_credits").and_then(Value::as_f64);
                u.spent = v.pointer("/data/total_usage").and_then(Value::as_f64);
            }
            Provider::Anthropic => {
                let headers = [
                    format!("x-api-key: {key}"),
                    "anthropic-version: 2023-06-01".to_string(),
                    "anthropic-beta: analytics-usage-cost-2026-08-24".to_string(),
                ];
                let mut url = format!(
                    "https://api.anthropic.com/v1/organizations/analytics/cost?starting_at={start_iso}&bucket_width=1d"
                );
                let mut total = 0.0;
                for _ in 0..5 {
                    let v = get(&url, &headers)?;
                    total += sum_amounts(v.get("data").unwrap_or(&Value::Null), true);
                    match v.get("next_page").and_then(Value::as_str) {
                        Some(next) if v.get("has_more").and_then(Value::as_bool) == Some(true) => {
                            url = format!(
                                "https://api.anthropic.com/v1/organizations/analytics/cost?starting_at={start_iso}&bucket_width=1d&page={next}"
                            );
                        }
                        _ => break,
                    }
                }
                u.spent = Some(total);
            }
            Provider::OpenAi => {
                let headers = [format!("Authorization: Bearer {key}")];
                let mut url = format!("https://api.openai.com/v1/organization/costs?start_time={start}&bucket_width=1d&limit=31");
                let mut total = 0.0;
                for _ in 0..5 {
                    let v = get(&url, &headers)?;
                    total += sum_amounts(v.get("data").unwrap_or(&Value::Null), false);
                    match v.get("next_page").and_then(Value::as_str) {
                        Some(next) if v.get("has_more").and_then(Value::as_bool) == Some(true) => {
                            url = format!(
                                "https://api.openai.com/v1/organization/costs?start_time={start}&bucket_width=1d&limit=31&page={next}"
                            );
                        }
                        _ => break,
                    }
                }
                u.spent = Some(total);
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        u.error = Some(e);
    }
    u
}

/// Asks every added provider (a few seconds; run off the main thread) and
/// saves the answers.
pub fn fetch_all(now: u64) -> Vec<ProviderUsage> {
    let c = load_config();
    let all: Vec<ProviderUsage> = c.keys.iter().map(|k| fetch_one(k, now)).collect();
    save_usage(&all);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_start_is_the_first_at_midnight_utc() {
        // 2026-12-06T00:15:00Z
        let now = crate::usage::parse_ts("2026-12-06T00:15:00Z").unwrap();
        let (start, iso) = month_start(now);
        assert_eq!(iso, "2026-12-01T00:00:00Z");
        assert_eq!(start, crate::usage::parse_ts("2026-12-01T00:00:00Z").unwrap());
    }

    #[test]
    fn amounts_are_summed_in_dollars() {
        let openai = serde_json::json!([{"results": [{"amount": {"value": 1.5, "currency": "usd"}}, {"amount": {"value": 2.25}}]}]);
        assert!((sum_amounts(&openai, false) - 3.75).abs() < 1e-9);
        let anthropic = serde_json::json!([{"results": [{"amount": "1234.5", "list_amount": "2000"}]}, {"results": [{"amount": "100"}]}]);
        assert!((sum_amounts(&anthropic, true) - 13.345).abs() < 1e-9);
    }

    #[test]
    fn alarms() {
        let credit = ProviderUsage { provider: Provider::OpenRouter, spent: Some(16.0), credits: Some(20.0), limit: Some(5.0), error: None, at: 0 };
        assert_eq!(credit.left(), Some(4.0));
        assert!(credit.alarming());
        let spend = ProviderUsage { provider: Provider::OpenAi, spent: Some(150.0), credits: None, limit: Some(200.0), error: None, at: 0 };
        assert!(!spend.alarming());
    }
}
