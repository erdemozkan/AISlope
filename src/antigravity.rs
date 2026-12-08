//! Token use of Google's Antigravity agent, read from its local conversations.
//!
//! Each conversation is a SQLite file in `~/.gemini/antigravity/conversations/`.
//! Its `gen_metadata` table holds one protobuf record per model call; the format
//! isn't published, so the layout below was worked out from the files:
//!
//! - record field 1: the call
//!   - 4: usage: 2 input (not cached), 3 output, 5 read from the cache, 7 response id
//!   - 19: model id (`gemini-4-neon`), 21: its display name (`Gemini 4 Neon (Medium)`)
//!   - 20: key/value pairs (1 key, 2 value), among them `last_step_index`
//! - `steps.metadata` field 1 is a timestamp (field 1, Unix seconds)
//! - `trajectory_metadata_blob.data` field 1.1 is the workspace (`file:///…`)
//!
//! Anything that doesn't fit this layout is skipped, so a format change shows as
//! missing tokens rather than wrong ones.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::usage::Tally;

/// One model call.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// Unix seconds; 0 when the record names no step with a time.
    pub at: u64,
    pub model: String,
    pub tally: Tally,
}

/// A conversation: its workspace's folder name and its calls.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Conversation {
    pub project: String,
    pub calls: Vec<Call>,
}

enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut r = 0u64;
    for shift in (0..64).step_by(7) {
        let c = *b.get(*i)?;
        *i += 1;
        r |= ((c & 0x7f) as u64) << shift;
        if c < 0x80 {
            return Some(r);
        }
    }
    None
}

/// The fields of a protobuf message, or None if `b` isn't one.
fn fields(b: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let key = varint(b, &mut i)?;
        let (num, wire) = (key >> 3, key & 7);
        if num == 0 {
            return None;
        }
        match wire {
            0 => out.push((num, Field::Varint(varint(b, &mut i)?))),
            2 => {
                let n = varint(b, &mut i)? as usize;
                let end = i.checked_add(n).filter(|e| *e <= b.len())?;
                out.push((num, Field::Bytes(&b[i..end])));
                i = end;
            }
            1 => i += 8,
            5 => i += 4,
            _ => return None,
        }
    }
    (i == b.len()).then_some(out)
}

fn bytes<'a>(f: &[(u64, Field<'a>)], num: u64) -> Option<&'a [u8]> {
    f.iter().find_map(|(n, v)| match v {
        Field::Bytes(b) if *n == num => Some(*b),
        _ => None,
    })
}

fn uint(f: &[(u64, Field<'_>)], num: u64) -> u64 {
    f.iter()
        .find_map(|(n, v)| match v {
            Field::Varint(x) if *n == num => Some(*x),
            _ => None,
        })
        .unwrap_or(0)
}

fn text(f: &[(u64, Field<'_>)], num: u64) -> Option<String> {
    bytes(f, num).and_then(|b| std::str::from_utf8(b).ok()).filter(|s| !s.is_empty()).map(String::from)
}

/// A call record: (response id, model, step index, tally), if it has usage.
fn parse_call(record: &[u8]) -> Option<(String, String, Option<u64>, Tally)> {
    let top = fields(record)?;
    let call = fields(bytes(&top, 1)?)?;
    let usage = fields(bytes(&call, 4)?)?;
    let tally = Tally {
        input: uint(&usage, 2),
        output: uint(&usage, 3),
        cache_read: uint(&usage, 5),
        requests: 1,
        ..Default::default()
    };
    if tally.input + tally.output + tally.cache_read == 0 {
        return None;
    }
    let id = text(&usage, 7).unwrap_or_default();
    let model = text(&call, 21).or_else(|| text(&call, 19)).unwrap_or_else(|| "Antigravity".into());
    // At the model's API list price, found by its display name.
    let mut tally = tally;
    crate::usage::price(&model, &mut tally);
    let step = call.iter().find_map(|(n, v)| match v {
        Field::Bytes(b) if *n == 20 => {
            let kv = fields(b)?;
            if text(&kv, 1)? == "last_step_index" { text(&kv, 2)?.parse().ok() } else { None }
        }
        _ => None,
    });
    Some((id, model, step, tally))
}

/// The time a step started (Unix seconds).
fn step_time(metadata: &[u8]) -> Option<u64> {
    let f = fields(metadata)?;
    let ts = fields(bytes(&f, 1)?)?;
    Some(uint(&ts, 1)).filter(|t| *t > 0)
}

/// `file:///Users/me/Documents/field-notes` → `field-notes`.
fn project(blob: &[u8]) -> Option<String> {
    let f = fields(blob)?;
    let ws = fields(bytes(&f, 1)?)?;
    let uri = text(&ws, 1)?;
    uri.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).map(String::from)
}

/// Reads one conversation file. Opened read-only; while Antigravity has it open
/// (a `-wal` file beside it) through SQLite's locks, otherwise as a fixed file.
pub fn read(path: &Path) -> Option<Conversation> {
    use rusqlite::{Connection, OpenFlags};
    let wal = path.with_extension("db-wal").exists();
    let uri = format!("file:{}?{}", path.display(), if wal { "mode=ro" } else { "immutable=1" });
    let db = Connection::open_with_flags(uri, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI).ok()?;
    let project = db
        .query_row("SELECT data FROM trajectory_metadata_blob LIMIT 1", [], |r| r.get::<_, Vec<u8>>(0))
        .ok()
        .and_then(|b| project(&b))
        .unwrap_or_else(|| "Other".into());
    let mut times: HashMap<u64, u64> = HashMap::new();
    let mut step = db.prepare("SELECT metadata FROM steps WHERE idx = ?1").ok()?;
    let mut gens = db.prepare("SELECT data FROM gen_metadata ORDER BY idx").ok()?;
    let rows = gens.query_map([], |r| r.get::<_, Vec<u8>>(0)).ok()?;
    let mut seen = HashSet::new();
    let mut calls = Vec::new();
    let mut last_at = 0;
    for row in rows.flatten() {
        let Some((id, model, idx, tally)) = parse_call(&row) else { continue };
        if !id.is_empty() && !seen.insert(id) {
            continue;
        }
        let at = idx
            .and_then(|i| {
                if let Some(t) = times.get(&i) {
                    return Some(*t);
                }
                let t = step.query_row([i as i64], |r| r.get::<_, Vec<u8>>(0)).ok().and_then(|m| step_time(&m))?;
                times.insert(i, t);
                Some(t)
            })
            // A call without a time happened after the one before it.
            .unwrap_or(last_at);
        last_at = at;
        calls.push(Call { at, model, tally });
    }
    Some(Conversation { project, calls })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(num: u64, wire: u64, out: &mut Vec<u8>) {
        put_varint((num << 3) | wire, out);
    }
    fn put_varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn uint_f(num: u64, v: u64, out: &mut Vec<u8>) {
        key(num, 0, out);
        put_varint(v, out);
    }
    fn bytes_f(num: u64, b: &[u8], out: &mut Vec<u8>) {
        key(num, 2, out);
        put_varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }

    fn call(id: &str, model: &str, step: u64, inp: u64, out_t: u64, cached: u64) -> Vec<u8> {
        let mut usage = Vec::new();
        uint_f(1, 1533, &mut usage);
        uint_f(2, inp, &mut usage);
        uint_f(3, out_t, &mut usage);
        uint_f(5, cached, &mut usage);
        bytes_f(7, id.as_bytes(), &mut usage);
        let mut kv = Vec::new();
        bytes_f(1, b"last_step_index", &mut kv);
        bytes_f(2, step.to_string().as_bytes(), &mut kv);
        let mut c = Vec::new();
        uint_f(3, 1533, &mut c);
        bytes_f(4, &usage, &mut c);
        bytes_f(19, b"gemini-4-neon", &mut c);
        bytes_f(20, &kv, &mut c);
        bytes_f(21, model.as_bytes(), &mut c);
        let mut rec = Vec::new();
        bytes_f(4, b"some-trajectory", &mut rec);
        bytes_f(1, &c, &mut rec);
        rec
    }

    fn step_meta(at: u64) -> Vec<u8> {
        let mut ts = Vec::new();
        uint_f(1, at, &mut ts);
        uint_f(2, 5000, &mut ts);
        let mut m = Vec::new();
        bytes_f(1, &ts, &mut m);
        m
    }

    #[test]
    fn reads_calls_times_and_the_workspace() {
        let dir = std::env::temp_dir().join(format!("diskbar-ag-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("conv.db");
        let _ = std::fs::remove_file(&path);
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);
             CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob, size integer);
             CREATE TABLE trajectory_metadata_blob (id text PRIMARY KEY, data blob);",
        )
        .unwrap();
        let mut ws = Vec::new();
        bytes_f(1, b"file:///Users/me/Documents/field-notes", &mut ws);
        let mut blob = Vec::new();
        bytes_f(1, &ws, &mut blob);
        db.execute("INSERT INTO trajectory_metadata_blob VALUES ('main', ?1)", [&blob]).unwrap();
        db.execute("INSERT INTO steps VALUES (10, ?1)", [&step_meta(1_796_000_000)]).unwrap();
        db.execute("INSERT INTO steps VALUES (20, ?1)", [&step_meta(1_796_000_600)]).unwrap();
        let rows: Vec<Vec<u8>> = vec![
            call("a", "Gemini 4 Neon (Medium)", 10, 2598, 2477, 228_829),
            call("a", "Gemini 4 Neon (Medium)", 10, 2598, 2477, 228_829), // repeated: counted once
            call("b", "Gemini 4 Carbon", 20, 233_976, 957, 0),
            b"\x08\x01".to_vec(), // not a call
        ];
        for (i, r) in rows.iter().enumerate() {
            db.execute("INSERT INTO gen_metadata VALUES (?1, ?2, 0)", rusqlite::params![i as i64, r]).unwrap();
        }
        drop(db);

        let c = read(&path).unwrap();
        assert_eq!(c.project, "field-notes");
        assert_eq!(c.calls.len(), 2);
        assert_eq!(c.calls[0].at, 1_796_000_000);
        assert_eq!(c.calls[0].model, "Gemini 4 Neon (Medium)");
        assert_eq!((c.calls[0].tally.input, c.calls[0].tally.output, c.calls[0].tally.cache_read), (2598, 2477, 228_829));
        // gemini-4-neon: $3 in, $15 out, $0.15 cached per million.
        let cost = (2598.0 * 3.0 + 2477.0 * 15.0 + 228_829.0 * 0.15) / 1e6;
        assert!((c.calls[0].tally.cost - cost).abs() < 1e-9);
        assert_eq!(c.calls[0].tally.unpriced, 0);
        assert_eq!(c.calls[1].at, 1_796_000_600);
        assert!(c.calls[1].tally.cost > 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn junk_is_not_a_call() {
        assert!(parse_call(b"").is_none());
        assert!(parse_call(b"\xff\xff\xff").is_none());
        assert!(parse_call(&call("x", "m", 1, 0, 0, 0)).is_none(), "no tokens, no call");
    }
}
