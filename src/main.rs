mod agyhub;
mod alerts;
mod anim;
mod antigravity;
mod app;
mod claude;
mod claudemod;
mod cpu;
mod history;
mod keys;
mod limits;
mod notify;
mod icons;
mod pace;
mod quotawatch;
mod panel;
mod sampler;
mod settings;
mod share;
mod usage;
mod views;

use sampler::{fmt_gb, fmt_mem};

fn main() {
    // `--hook codex|antigravity`: run by that tool's hook, before the agent's next step.
    let args: Vec<String> = std::env::args().collect();
    if let Some(name) = args.iter().position(|a| a == "--hook").and_then(|i| args.get(i + 1)) {
        run_hook(name);
        return;
    }
    if std::env::args().any(|a| a == "--print") {
        print_once();
        return;
    }
    if std::env::args().any(|a| a == "--sessions") {
        print_sessions();
        return;
    }
    if std::env::args().any(|a| a == "--test-notification") {
        // A sample alert, to see how notifications look (from the app bundle).
        alerts::send_test();
        std::thread::sleep(std::time::Duration::from_secs(3));
        return;
    }
    if std::env::args().any(|a| a == "--icons-json") {
        // The AI tools' app icons, for the Claude panel.
        let icons: serde_json::Map<String, serde_json::Value> = ["Claude", "ChatGPT", "Antigravity"]
            .iter()
            .filter_map(|t| icons::png_base64(t, 20.0).map(|b| (t.to_string(), serde_json::Value::String(b))))
            .collect();
        println!("{}", serde_json::Value::Object(icons));
        return;
    }
    if std::env::args().any(|a| a == "--share-preview") {
        // What sharing would send next, printed and not sent.
        println!("{}", share::preview(notify::now_ms() / 1000));
        return;
    }
    if std::env::args().any(|a| a == "--history-json") {
        print_history();
        return;
    }
    if std::env::args().any(|a| a == "--usage-json") {
        print_usage();
        return;
    }
    if std::env::args().any(|a| a == "--claude-limits") {
        // The mod's reading of Claude's plan limits.
        let ok = arg_value("--claude-limits").is_some_and(|j| limits::record_json(&j, notify::now_ms() / 1000));
        println!("{}", serde_json::json!({ "recorded": ok }));
        std::process::exit(if ok { 0 } else { 2 });
    }
    if std::env::args().any(|a| a == "--json") {
        print_json();
        return;
    }
    if std::env::args().any(|a| a == "--delivered") {
        delivered();
        return;
    }
    if std::env::args().any(|a| a == "--notify-auto") {
        let on = arg_value("--notify-auto").as_deref() != Some("off");
        let (n, _) = notify::change(|n| n.auto = on);
        println!("{}", serde_json::json!({ "auto": n.auto }));
        return;
    }
    if std::env::args().any(|a| a == "--notify") {
        notify_session();
        return;
    }
    if std::env::args().any(|a| a == "--stop") {
        stop_or_alive(false);
        return;
    }
    if std::env::args().any(|a| a == "--alive") {
        stop_or_alive(true);
        return;
    }
    if std::env::args().any(|a| a == "--set-up-claude-mod") {
        match claudemod::set_up() {
            Ok(()) => println!("The Claude Code mod is set up. New Claude Code sessions load it."),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return;
    }
    // A mistyped flag must not start a second copy of the app.
    if let Some(unknown) = std::env::args().skip(1).find(|a| a.starts_with("--")) {
        eprint!("Unknown option {unknown}\n\n{HELP}");
        std::process::exit(64);
    }
    app::run();
}

const HELP: &str = "\
AI Slope: AI plan limits, token use and session resources in the menu bar.

Run with no options to start the menu bar app. With one of these it prints and exits:

  --usage-json [--fresh]    Tokens, costs and plan limits, as JSON
  --history-json            The daily record and ended limits, as JSON
  --sessions                Running Claude sessions and their resource use, as text
  --json [--sample-ms N]    Every AI session and its processes, as JSON
  --share-preview           What sharing would send, as JSON (sends nothing)
  --print                   Disk, memory and swap figures, as text
  --test-notification       Shows a sample alert
  --set-up-claude-mod       Registers the companion mod with Claude Code (the
                            same as Set up in Settings, without the question)
  --hook codex|antigravity  For that tool's hook: prints the notices queued for
                            the session it runs in (see hooks/ in the repository)
  --help                    This text

Other options exist for the companion Claude Code mod and are not meant to be run by hand.
";

/// `--print`: sample once and print, for checking the numbers.
fn print_once() {
    objc2::rc::autoreleasepool(|_| {
        let s = sampler::sample();
        println!("Volume:            {}", sampler::volume_name());
        println!("Total:             {}", fmt_gb(s.total));
        println!("Used:              {}", fmt_gb(s.used()));
        println!("Free right now:    {}", fmt_gb(s.free));
        println!("Purgeable:         {}", fmt_gb(s.purgeable()));
        println!("Available (Finder):{}", fmt_gb(s.available));
        println!("Swap used:         {} of {}", fmt_mem(s.swap_used), fmt_mem(s.swap_total));
        println!("Swap files:        {} ({})", s.swap_files, fmt_mem(s.swap_files_bytes));
        println!("Memory pressure:   {}", s.pressure.label());
        let m = s.mem;
        println!("RAM used:          {} of {}", fmt_mem(m.used()), fmt_mem(m.total));
        println!("  app/wired/compr: {} / {} / {}", fmt_mem(m.app), fmt_mem(m.wired), fmt_mem(m.compressed));
        println!("  cached files:    {}", fmt_mem(m.cached));
        println!("RAM free now:      {}", fmt_mem(m.free));
        println!("RAM available:     {}", fmt_mem(m.available()));
    });
}

/// `--hook codex|antigravity`: prints the notices queued for the session this hook runs in, in the form
/// the tool adds to its agent's context. Quick: it reads one small file and
/// scans nothing, as the tool waits for it.
fn run_hook(name: &str) {
    use std::io::Read;
    if !notify::HOOK_TOOLS.iter().any(|(n, _)| *n == name) {
        eprintln!("--hook takes codex or antigravity");
        std::process::exit(64);
    }
    // The tool says on stdin which event this is; anything else in it is not needed.
    let mut input = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut input);
    let v: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    let event = v.get("hook_event_name").or_else(|| v.get("hookEventName")).and_then(|e| e.as_str()).unwrap_or("UserPromptSubmit");
    // The hook runs under a shell under the tool's engine: its parents say which session.
    let ancestors = claude::parents_of(std::process::id() as i32);
    let texts = notify::change(|n| n.take_for_hook(name, &ancestors, notify::now_ms())).1;
    print!("{}", notify::hook_output(name, event, &texts));
}

/// `--sessions`: two scans 2 s apart, then a per-session table.
fn print_sessions() {
    use sampler::fmt_mem;
    let mut scanner = claude::Scanner::new();
    let _ = scanner.scan();
    std::thread::sleep(std::time::Duration::from_secs(2));
    // Give the background catalog (titles, disk sizes) time to finish.
    let mut report = scanner.scan();
    for _ in 0..60 {
        if report.disk_ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        report = scanner.scan();
    }
    println!(
        "{:<44} {:>7} {:>9} {:>9} {:>9} {:>6}",
        "SESSION", "CPU", "RAM", "OUT-RAM", "DISK", "PROCS"
    );
    for s in &report.running {
        let flag = if s.ended_with_leftovers() {
            " [ENDED, LEFT BEHIND]"
        } else if s.detached_count() > 0 {
            " [has detached]"
        } else {
            ""
        };
        let title: String = format!("{} ({})", s.title, s.project).chars().take(44).collect();
        println!(
            "{:<44} {:>6.0}% {:>9} {:>9} {:>9} {:>6}{}",
            title,
            s.cpu(),
            fmt_mem(s.footprint()),
            fmt_mem(s.out_of_ram()),
            s.disk.map(|d| fmt_gb(d.total())).unwrap_or("?".into()),
            s.procs.len(),
            flag
        );
        for p in s.procs.iter().filter(|p| p.cpu > 5.0 || p.footprint > 200 << 20 || p.detached) {
            println!(
                "    {:>6} {:<36} {:>5.0}% {:>9}{}",
                p.pid,
                p.command.chars().take(36).collect::<String>(),
                p.cpu,
                fmt_mem(p.footprint),
                if p.detached { "  detached" } else { "" }
            );
        }
    }
    let app_mem: u64 = report.app.iter().map(|p| p.footprint).sum();
    println!("Claude app itself: {} procs, {}", report.app.len(), fmt_mem(app_mem));
    println!(
        "TOTAL: {:.0}% CPU, {} RAM, {} out of RAM. Disk: listed {}, archived {} ({}), other {}, all Claude data {}",
        report.total_cpu(),
        fmt_mem(report.total_footprint()),
        fmt_mem(report.total_out_of_ram()),
        fmt_gb(report.listed_disk()), fmt_gb(report.archived_disk), report.archived_count, fmt_gb(report.other_disk()), fmt_gb(report.data_total)
    );
    println!("Zombies: {}", report.zombies.len());
    println!("Not running (top 5 by disk):");
    for s in report.idle.iter().take(5) {
        println!(
            "    {:<50} {:>9}",
            format!("{} ({})", s.title, s.project).chars().take(50).collect::<String>(),
            s.disk.map(|d| fmt_gb(d.total())).unwrap_or("?".into())
        );
    }
}

/// `--json [--sample-ms N]`: one report as JSON, for the Claude mod.
fn print_json() {
    use serde_json::json;
    let sample_ms: u64 = arg_value("--sample-ms").and_then(|v| v.parse().ok()).unwrap_or(1000);
    let mut scanner = claude::Scanner::new();
    scanner.load_catalog_blocking(std::time::Duration::from_secs(180));
    let _ = scanner.scan();
    std::thread::sleep(std::time::Duration::from_millis(sample_ms.clamp(200, 5000)));
    let r = scanner.scan();

    let proc_json = |p: &claude::Proc| {
        json!({
            "pid": p.pid, "start": p.start_secs, "age": p.age_secs,
            "name": p.name, "command": p.command,
            "cpu": p.cpu, "mem": p.footprint, "out": p.out_of_ram,
            "writes": p.write_rate, "detached": p.detached,
        })
    };
    let disk_json = |d: Option<claude::DiskUsage>| {
        d.map(|d| json!({
            "total": d.total(), "transcript": d.transcript, "temp": d.temp, "workspace": d.workspace,
        }))
    };
    // As the mod's courier: plan, check in, and hand over the queue.
    let now = notify::now_ms();
    let notices = match arg_value("--courier") {
        Some(id) => {
            notify::change(|n| {
                n.plan(&r, now);
                n.courier_at = now;
                n.courier_session = Some(id);
            })
            .0
        }
        None => notify::load(),
    };
    let sessions: Vec<_> = r
        .running
        .iter()
        .map(|s| {
            json!({
                "id": s.id, "title": s.title, "project": s.project, "model": s.model,
                "pid": s.root_pid, "idleMs": s.idle_ms(), "ended": s.ended_with_leftovers(),
                "cpu": s.cpu(), "mem": s.footprint(), "out": s.out_of_ram(),
                "writes": s.write_rate(), "disk": disk_json(s.disk),
                "cliId": s.cli_id,
                // How DiskBar is holding back with this session, per kind.
                "reminders": s.cli_id.as_deref().map(|c| json!({
                    "leftovers": notices.restraint(c, notify::Kind::Leftovers, now),
                    "heavy": notices.restraint(c, notify::Kind::Heavy, now),
                })),
                "zombies": s.zombies.iter().map(|(pid, ppid, name)| json!({
                    "pid": pid, "ppid": ppid, "name": name,
                    "parent": s.procs.iter().find(|p| p.pid == *ppid)
                        .map(|p| if p.command.is_empty() { p.name.clone() } else { p.command.clone() }),
                })).collect::<Vec<_>>(),
                "procs": s.procs.iter().map(proc_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    let idle: Vec<_> = r
        .idle
        .iter()
        .take(15)
        .map(|s| json!({
            "title": s.title, "project": s.project, "idleMs": s.idle_ms(), "disk": disk_json(s.disk),
        }))
        .collect();
    let app_cpu: f64 = r.app.iter().map(|p| p.cpu).sum();
    let app_mem: u64 = r.app.iter().map(|p| p.footprint).sum();
    let out = json!({
        "version": 1,
        "cpu": r.total_cpu(), "mem": r.total_footprint(), "out": r.total_out_of_ram(),
        "app": { "cpu": app_cpu, "mem": app_mem, "count": r.app.len() },
        "zombies": r.zombies.len(),
        "disk": {
            "ready": r.disk_ready, "all": r.data_total, "listed": r.listed_disk(),
            "archived": r.archived_disk, "archivedCount": r.archived_count, "other": r.other_disk(),
        },
        "sessions": sessions,
        "idle": idle,
        "otherTools": r.others.iter().chain(r.tool_apps.iter()).map(|s| json!({
            "id": s.id, "tool": s.tool, "title": s.title, "project": s.project, "pid": s.root_pid,
            "cpu": s.cpu(), "mem": s.footprint(), "out": s.out_of_ram(),
            "procs": s.procs.iter().map(proc_json).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "otherToolsDisk": r.tool_disk,
        "codexChats": r.codex_chats.iter().take(15).map(|s| json!({
            "id": s.id, "title": s.title, "project": s.project, "model": s.model,
            "idleMs": s.idle_ms(), "disk": disk_json(s.disk),
        })).collect::<Vec<_>>(),
        "notices": {
            "auto": notices.auto,
            "courierAlive": notices.courier_alive(now),
            "outbox": notices.outbox,
            "sent": notices.sent,
        },
    });
    println!("{out}");
}

/// `--stop [--force] pid:start ...` and `diskbar --alive pid:start ...`.
/// Each target is a pid *and* its start time, so a recycled pid is never hit.
fn stop_or_alive(alive_only: bool) {
    let force = std::env::args().any(|a| a == "--force");
    let targets: Vec<(i32, u64)> = std::env::args()
        .skip(1)
        .filter_map(|a| {
            let (pid, start) = a.split_once(':')?;
            Some((pid.parse().ok()?, start.parse().ok()?))
        })
        .collect();
    let results: Vec<_> = targets
        .iter()
        .map(|&(pid, start)| {
            if alive_only {
                serde_json::json!({ "pid": pid, "alive": claude::is_same_process(pid, start) })
            } else {
                let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
                serde_json::json!({ "pid": pid, "sent": claude::signal_process(pid, start, sig) })
            }
        })
        .collect();
    println!("{}", serde_json::Value::Array(results));
}

/// `--delivered <cli id> <kind> <1|0> [reason]`: the mod's report.
fn delivered() {
    let args: Vec<String> = std::env::args().collect();
    let Some(i) = args.iter().position(|a| a == "--delivered") else { return };
    let (Some(cli), Some(kind), Some(ok)) = (
        args.get(i + 1),
        args.get(i + 2).and_then(|k| notify::Kind::parse(k)),
        args.get(i + 3),
    ) else {
        eprintln!("usage: --delivered <cli id> <leftovers|heavy> <1|0> [reason]");
        std::process::exit(2);
    };
    let reason = args.get(i + 4).cloned().filter(|r| !r.is_empty());
    notify::change(|n| n.record(cli, kind, ok == "1", reason, notify::now_ms()));
    println!("{}", serde_json::json!({ "recorded": true }));
}

/// `--notify <cli id>`: queue a notice to one session now.
fn notify_session() {
    let Some(cli) = arg_value("--notify") else { return };
    let mut scanner = claude::Scanner::new();
    scanner.load_catalog_blocking(std::time::Duration::from_secs(180));
    let _ = scanner.scan();
    std::thread::sleep(std::time::Duration::from_millis(700));
    let r = scanner.scan();
    let queued = r
        .running
        .iter()
        .find(|s| s.cli_id.as_deref() == Some(cli.as_str()))
        .map(|s| notify::change(|n| n.notify_now(s, notify::now_ms())).1)
        .unwrap_or(0);
    println!("{}", serde_json::json!({ "queued": queued }));
}

/// `--history-json`: the usage history, by day and tool, and the limits that
/// ended. Reads the tools' older logs in first if that hasn't happened yet.
fn print_history() {
    let mut h = history::load();
    if !h.backfilled {
        h.merge(&usage::Collector::read_everything());
        h.backfilled = true;
        history::save(&h);
    }
    let days: Vec<serde_json::Value> = h
        .days()
        .into_iter()
        .map(|(day, tool, t)| serde_json::json!({ "day": day, "tool": tool, "tokens": t.tokens(), "tally": t }))
        .collect();
    println!("{}", serde_json::json!({ "rows": h.rows.len(), "days": days, "limits": h.limits }));
}

/// `--usage-json`: token use, costs and limits, for the mod. Uses the
/// menu bar app's latest read when it is fresh, else (or with `--fresh`) reads
/// the logs itself.
fn print_usage() {
    let now = std::time::SystemTime::now();
    let fresh = std::env::args().any(|a| a == "--fresh");
    let cached = if fresh { None } else { usage::load_cached(now) };
    let report = cached.unwrap_or_else(|| usage::Collector::new().scan(now));
    let out = serde_json::json!({
        "usage": report,
        "claudeLimits": limits::load(),
        "apiKeys": keys::load_usage(),
    });
    println!("{out}");
}

fn arg_value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}
