//! The "AI sessions" window: every AI tool's sessions in one lean list.
//!
//! Filter buttons pick a tool; rows show a session's app icon, name, one line
//! of context and its memory. Opening a row shows the processes it started,
//! each with a Stop button. Sessions are grouped by whether they're active.

use std::collections::HashSet;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSBackingStoreType, NSBox, NSBoxType, NSButton,
    NSColor, NSFont, NSFontWeightMedium, NSFontWeightRegular, NSImage, NSImageView, NSLayoutAttribute,
    NSLayoutConstraintOrientation, NSScrollView, NSStackView, NSTextAlignment, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSEdgeInsets, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::claude::{Proc, Report, Session};
use crate::notify::{self, Kind, Notices};
use crate::sampler::{fmt_gb, fmt_mem};
use crate::views::{BarView, BoxStyle, BoxView};

const ICON_W: f64 = 28.0;
const NAME_W: f64 = 470.0;
const BAR_W: f64 = 110.0;
const MEM_W: f64 = 72.0;
const STOP_W: f64 = 110.0;
const GAP: f64 = 10.0;
const PAD: f64 = 18.0;
/// Padding inside the white card.
const INNER: f64 = 16.0;
const MAX_CHILD_ROWS: usize = 40;
/// Codex chats listed one by one; older ones are summed in one row.
const CHAT_ROWS: usize = 12;
/// Sessions not running, listed one by one.
const IDLE_ROWS: usize = 10;
/// Sessions idle longer than this while still holding resources get flagged.
const IDLE_FLAG_MS: f64 = 24.0 * 3600.0 * 1000.0;
/// Sessions with activity more recent than this count as "in use".
const ACTIVE_MS: f64 = 15.0 * 60.0 * 1000.0;

/// The filter buttons, in order: (label, tool group).
pub const FILTERS: [(&str, &str); 5] =
    [("All", ""), ("Claude", "Claude"), ("ChatGPT", "ChatGPT"), ("Antigravity", "Antigravity"), ("Gemini CLI", "Gemini CLI")];

fn table_w() -> f64 {
    ICON_W + NAME_W + BAR_W + MEM_W + STOP_W + GAP * 4.0
}

/// One process the user may stop, identified by pid *and* start time.
#[derive(Clone, Debug)]
pub struct StopProc {
    pub pid: i32,
    pub start_secs: u64,
    pub age_secs: u64,
    pub footprint: u64,
    pub label: String,
}

/// What a Stop button would stop, for the confirmation dialog.
#[derive(Clone, Debug)]
pub struct StopRequest {
    pub session_title: String,
    /// The session is running and was active recently, so it may still use these.
    pub session_in_use: bool,
    pub procs: Vec<StopProc>,
}

/// Output of a render: ids per disclosure tag and requests per Stop tag.
pub struct Rendered {
    pub ids: Vec<String>,
    pub stops: Vec<StopRequest>,
    /// The session (CLI id) per Notify button tag.
    pub notifies: Vec<String>,
}

fn stop_proc(p: &Proc) -> StopProc {
    StopProc {
        pid: p.pid,
        start_secs: p.start_secs,
        age_secs: p.age_secs,
        footprint: p.footprint,
        label: if p.command.is_empty() { p.name.clone() } else { p.command.clone() },
    }
}

fn in_use(s: &Session) -> bool {
    s.root_pid.is_some() && s.idle_ms().is_none_or(|ms| ms < ACTIVE_MS)
}

/// Registers a stop request and returns the button that triggers it.
fn stop_button(
    mtm: MainThreadMarker,
    stops: &mut Vec<StopRequest>,
    req: StopRequest,
    title: &str,
    target: &AnyObject,
) -> Retained<NSButton> {
    let b = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(sel!(stopProcesses:)),
            mtm,
        )
    };
    b.setTag(stops.len() as isize);
    let spoken = match req.procs.as_slice() {
        [one] => format!("Stop process {} ({})", one.pid, one.label),
        many => format!("Stop {} processes from {}", many.len(), req.session_title),
    };
    b.setAccessibilityLabel(Some(&NSString::from_str(&spoken)));
    b.setControlSize(objc2_app_kit::NSControlSize::Small);
    b.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    b.setContentTintColor(Some(&NSColor::systemRedColor()));
    stops.push(req);
    b
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Sort {
    Cpu,
    #[default]
    Ram,
    OutOfRam,
    Disk,
    Writes,
    Procs,
}

impl Sort {
    pub fn from_tag(tag: isize) -> Self {
        match tag {
            1 => Sort::Ram,
            2 => Sort::OutOfRam,
            3 => Sort::Disk,
            4 => Sort::Writes,
            5 => Sort::Procs,
            _ => Sort::Cpu,
        }
    }
    fn tag(self) -> isize {
        match self {
            Sort::Cpu => 0,
            Sort::Ram => 1,
            Sort::OutOfRam => 2,
            Sort::Disk => 3,
            Sort::Writes => 4,
            Sort::Procs => 5,
        }
    }
    fn key(self, s: &Session) -> f64 {
        match self {
            Sort::Cpu => s.cpu(),
            Sort::Ram => s.footprint() as f64,
            Sort::OutOfRam => s.out_of_ram() as f64,
            Sort::Disk => s.disk.map(|d| d.total()).unwrap_or(0) as f64,
            Sort::Writes => s.write_rate(),
            Sort::Procs => s.procs.len() as f64,
        }
    }
}

// ---------------------------------------------------------------- flipped document view

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarFlippedView"]
    pub struct FlippedView;

    unsafe impl NSObjectProtocol for FlippedView {}

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

// ---------------------------------------------------------------- panel

pub struct Panel {
    pub window: Retained<NSWindow>,
    toolbar: Retained<NSStackView>,
    banner: Retained<NSStackView>,
    banner_box: Retained<BoxView>,
    pub rows: Retained<NSStackView>,
    storage: Retained<NSStackView>,
    auto_check: Retained<NSButton>,
    courier: Retained<NSTextField>,
}

/// The tool group a session belongs to (`Claude`, `ChatGPT`, ...).
fn group_of(s: &Session) -> &'static str {
    if s.tool.is_empty() {
        "Claude"
    } else {
        crate::claude::family(s.tool)
    }
}

impl Panel {
    pub fn build(mtm: MainThreadMarker, target: &AnyObject) -> Panel {
        let width = table_w() + PAD * 2.0 + INNER * 2.0;
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, 640.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("AI sessions"));
        window.setMinSize(NSSize::new(width, 320.0));
        window.center();

        let toolbar = hstack(mtm, 8.0);
        toolbar.setAlignment(NSLayoutAttribute::CenterY);
        let banner = hstack(mtm, 10.0);
        banner.setAlignment(NSLayoutAttribute::CenterY);
        let banner_box = BoxView::wrap(mtm, &banner, BoxStyle::Notice, (8.0, 12.0, 8.0, 12.0));
        banner_box.widthAnchor().constraintEqualToConstant(table_w()).setActive(true);
        banner_box.setHidden(true);

        let rows = NSStackView::new(mtm);
        rows.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        rows.setAlignment(NSLayoutAttribute::Leading);
        rows.setSpacing(0.0);
        rows.setTranslatesAutoresizingMaskIntoConstraints(false);

        let doc = FlippedView::new(mtm);
        doc.setTranslatesAutoresizingMaskIntoConstraints(false);
        doc.addSubview(&rows);
        rows.topAnchor().constraintEqualToAnchor(&doc.topAnchor()).setActive(true);
        rows.leadingAnchor().constraintEqualToAnchor(&doc.leadingAnchor()).setActive(true);
        rows.trailingAnchor().constraintEqualToAnchor(&doc.trailingAnchor()).setActive(true);
        rows.bottomAnchor().constraintEqualToAnchor(&doc.bottomAnchor()).setActive(true);

        let scroll = NSScrollView::new(mtm);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&doc));
        let clip = scroll.contentView();
        doc.leadingAnchor().constraintEqualToAnchor(&clip.leadingAnchor()).setActive(true);
        doc.trailingAnchor().constraintEqualToAnchor(&clip.trailingAnchor()).setActive(true);
        doc.topAnchor().constraintEqualToAnchor(&clip.topAnchor()).setActive(true);
        scroll.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Vertical);
        scroll.setContentCompressionResistancePriority_forOrientation(1.0, NSLayoutConstraintOrientation::Vertical);

        let storage = hstack(mtm, 10.0);
        storage.setAlignment(NSLayoutAttribute::CenterY);

        // Notices to sessions: the switch, and whether anything can deliver them.
        let auto_check = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Tell AI sessions about heavy use and processes they left running"),
                Some(target),
                Some(sel!(notifyAutoChanged:)),
                mtm,
            )
        };
        auto_check.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        let courier = wrapping(text("", 11.0, &NSColor::tertiaryLabelColor(), weight(false)));
        courier.setPreferredMaxLayoutWidth(table_w());

        // Everything but the notices sits on one white card.
        let inner = NSStackView::new(mtm);
        inner.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        inner.setAlignment(NSLayoutAttribute::Leading);
        inner.setSpacing(10.0);
        inner.setEdgeInsets(NSEdgeInsets { top: 14.0, left: INNER, bottom: 12.0, right: INNER });
        for v in [&*toolbar as &NSView, &banner_box, &scroll, &separator(mtm), &storage] {
            inner.addArrangedSubview(v);
        }
        inner.setCustomSpacing_afterView(4.0, &scroll);
        let card = BoxView::wrap(mtm, &inner, BoxStyle::Card, (0.0, 0.0, 0.0, 0.0));
        scroll.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Vertical);
        inner.setHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Vertical);

        let root = NSStackView::new(mtm);
        root.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        root.setAlignment(NSLayoutAttribute::Leading);
        root.setSpacing(10.0);
        root.setEdgeInsets(NSEdgeInsets { top: 14.0, left: PAD, bottom: 14.0, right: PAD });
        for v in [&*card as &NSView, &auto_check, &courier] {
            root.addArrangedSubview(v);
        }
        root.setCustomSpacing_afterView(12.0, &card);
        root.setCustomSpacing_afterView(4.0, &auto_check);
        scroll.widthAnchor().constraintEqualToConstant(table_w() + 4.0).setActive(true);
        toolbar.widthAnchor().constraintEqualToConstant(table_w()).setActive(true);
        window.setContentView(Some(&root));

        Panel { window, toolbar, banner, banner_box, rows, storage, auto_check, courier }
    }

    /// On screen and not fully covered: a hidden window isn't redrawn.
    pub fn is_visible(&self) -> bool {
        self.window.isVisible() && self.window.occlusionState().contains(objc2_app_kit::NSWindowOcclusionState::Visible)
    }

    /// Filter buttons with each tool's icon and count, then the sort choices.
    fn render_toolbar(&self, report: &Report, filter: usize, sort: Sort, target: &AnyObject) {
        let mtm = self.window.mtm();
        clear(&self.toolbar);
        let count = |group: &str| -> usize {
            match group {
                "" => 0,
                "Claude" => report.running.iter().filter(|s| s.root_pid.is_some()).count(),
                g => report
                    .families()
                    .into_iter()
                    .find(|f| f.name == g)
                    .map(|f| if f.chats.is_empty() { f.sessions.len() } else { f.chats.len() })
                    .unwrap_or(0),
            }
        };
        let present: Vec<&str> = report.families().iter().map(|f| f.name).collect();
        for (i, (name, group)) in FILTERS.iter().enumerate() {
            if !group.is_empty() && *group != "Claude" && !present.contains(group) {
                continue;
            }
            let title = if group.is_empty() { name.to_string() } else { format!("{name} {}", count(group)) };
            let p = pill(mtm, &title, (!group.is_empty()).then_some(*group), i == filter, i as isize, target);
            self.toolbar.addArrangedSubview(&p);
        }
        let spacer = NSView::new(mtm);
        spacer.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        self.toolbar.addArrangedSubview(&spacer);
        let sort_label = text("Sort by", 12.0, &NSColor::secondaryLabelColor(), weight(false));
        self.toolbar.addArrangedSubview(&sort_label);
        for (title, key) in [("Memory", Sort::Ram), ("CPU", Sort::Cpu), ("Disk", Sort::Disk)] {
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(sel!(sortSessions:)), mtm)
            };
            b.setBordered(false);
            b.setTag(key.tag());
            let on = key == sort;
            b.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, weight(on))));
            let tint = if on { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
            b.setContentTintColor(Some(&tint));
            self.toolbar.addArrangedSubview(&b);
        }
    }

    /// Rebuilds everything. Returns the session id per disclosure tag and
    /// the processes per Stop button.
    pub fn render(
        &self,
        report: &Report,
        notices: &Notices,
        sort: Sort,
        filter: usize,
        expanded: &HashSet<String>,
        target: &AnyObject,
    ) -> Rendered {
        let mtm = self.window.mtm();
        let mut ids = Vec::new();
        let mut stops: Vec<StopRequest> = Vec::new();
        let mut notifies: Vec<String> = Vec::new();
        let now = notify::now_ms();
        let filter = filter.min(FILTERS.len() - 1);
        let want = FILTERS[filter].1;
        let shown = |g: &str| want.is_empty() || want == g;

        self.render_toolbar(report, filter, sort, target);

        // Notices to sessions.
        self.auto_check.setState(if notices.auto { 1 } else { 0 });
        let courier = if notices.courier_alive(now) {
            "Claude sessions are told by the companion mod; ChatGPT and Antigravity by their hook, about heavy use only. Sessions are told to stop, pause or change nothing until you approve it.".to_string()
        } else {
            format!(
                "No running Claude session has the companion mod, so nothing reaches Claude sessions{}. ChatGPT and Antigravity are told by their hook, about heavy use only.",
                match notices.outbox.iter().filter(|q| !q.cli_id.contains(':')).count() {
                    0 => String::new(),
                    n => format!(" ({n} queued)"),
                }
            )
        };
        self.courier.setStringValue(&NSString::from_str(&courier));

        // Banner: processes left behind by sessions that ended.
        clear(&self.banner);
        let _ = &self.banner_box;
        let leftovers: Vec<&Proc> = report
            .running
            .iter()
            .filter(|s| s.ended_with_leftovers())
            .flat_map(|s| s.procs.iter())
            .collect();
        let detached: Vec<&Proc> = report
            .running
            .iter()
            .filter(|s| !s.ended_with_leftovers())
            .flat_map(|s| s.procs.iter())
            .filter(|p| p.detached)
            .collect();
        let det_mem: u64 = detached.iter().map(|p| p.footprint).sum();
        let mut lines = Vec::new();
        if !leftovers.is_empty() {
            lines.push(format!(
                "{} {} still running from sessions that ended, using {}",
                leftovers.len(),
                if leftovers.len() == 1 { "process is" } else { "processes are" },
                fmt_size(leftovers.iter().map(|p| p.footprint).sum())
            ));
        }
        if det_mem > 500 << 20 {
            lines.push(format!("{} processes run outside their sessions, using {}", detached.len(), fmt_size(det_mem)));
        }
        if !report.zombies.is_empty() {
            lines.push(format!("{} ended but not cleaned up", report.zombies.len()));
        }
        self.banner_box.setHidden(lines.is_empty());
        if !lines.is_empty() {
            let mark = NSImageView::new(mtm);
            if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str("exclamationmark.triangle.fill"), Some(&NSString::from_str("Warning"))) {
                mark.setImage(Some(&img));
            }
            mark.setContentTintColor(Some(&NSColor::systemOrangeColor()));
            self.banner.addArrangedSubview(&mark);
            let l = text(&lines.join("  ·  "), 12.0, &NSColor::labelColor(), weight(false));
            l.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            l.setContentCompressionResistancePriority_forOrientation(250.0, NSLayoutConstraintOrientation::Horizontal);
            self.banner.addArrangedSubview(&l);
            if !leftovers.is_empty() {
                let req = StopRequest {
                    session_title: "sessions that ended".into(),
                    session_in_use: false,
                    procs: leftovers.iter().map(|p| stop_proc(p)).collect(),
                };
                let b = stop_button(mtm, &mut stops, req, "Stop them…", target);
                self.banner.addArrangedSubview(&b);
            }
        }

        clear(&self.rows);
        let max_mem = report
            .running
            .iter()
            .chain(report.others.iter())
            .chain(report.tool_apps.iter())
            .map(|s| s.footprint())
            .chain(std::iter::once(report.app.iter().map(|p| p.footprint).sum()))
            .max()
            .unwrap_or(1)
            .max(1);

        // Who goes where.
        let mut active: Vec<&Session> = Vec::new();
        let mut idle: Vec<&Session> = Vec::new();
        for s in report.running.iter().filter(|_| shown("Claude")) {
            if in_use(s) || s.ended_with_leftovers() || s.idle_ms().is_none() {
                active.push(s);
            } else {
                idle.push(s);
            }
        }
        for s in report.others.iter().filter(|s| shown(group_of(s))) {
            active.push(s);
        }
        active.sort_by(|a, b| sort.key(b).total_cmp(&sort.key(a)));
        idle.sort_by(|a, b| sort.key(b).total_cmp(&sort.key(a)));
        let claude_app = Session {
            id: "app".into(),
            title: "Claude app".into(),
            project: "windows, renderers and helpers".into(),
            procs: report.app.clone(),
            ..Default::default()
        };
        let mut apps: Vec<&Session> = Vec::new();
        if shown("Claude") && !claude_app.procs.is_empty() {
            apps.push(&claude_app);
        }
        apps.extend(report.tool_apps.iter().filter(|s| shown(group_of(s))));
        apps.sort_by(|a, b| b.footprint().cmp(&a.footprint()));

        let add_session = |rows: &NSStackView, s: &Session, ids: &mut Vec<String>, stops: &mut Vec<StopRequest>, notifies: &mut Vec<String>| {
            let open = expanded.contains(&s.id);
            let tag = ids.len() as isize;
            ids.push(s.id.clone());
            let is_app = s.id == "app" || s.id.starts_with("app:");
            // An app's processes are never offered for stopping.
            let group_btn = if s.ended_with_leftovers() && !is_app {
                let req = StopRequest {
                    session_title: s.title.clone(),
                    session_in_use: false,
                    procs: s.procs.iter().map(stop_proc).collect(),
                };
                let title = format!("Stop all {}…", req.procs.len());
                Some(stop_button(mtm, stops, req, &title, target))
            } else {
                None
            };
            // A row and, when opened, its processes, on one soft gray block.
            let block = NSStackView::new(mtm);
            block.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
            block.setAlignment(NSLayoutAttribute::Leading);
            block.setSpacing(0.0);
            block.addArrangedSubview(&session_row(mtm, s, group_of(s), open, tag, target, max_mem, group_btn));
            if let Some(line) = notice_line(mtm, s, notices, now, notifies, target) {
                block.addArrangedSubview(&indent(mtm, &line, ICON_W + GAP));
            }
            let rows_outer = rows;
            let rows = &*block;
            if open {
                let mut facts = vec![format!("CPU {:.0}%", s.cpu())];
                facts.push(format!("{} {}", s.procs.len(), if s.procs.len() == 1 { "process" } else { "processes" }));
                if s.out_of_ram() > 64 << 20 {
                    facts.push(format!("{} of it compressed or swapped", fmt_mem(s.out_of_ram())));
                }
                if let Some(d) = s.disk.filter(|d| d.total() > 0) {
                    facts.push(format!("{} on disk", fmt_disk(d.total())));
                }
                if let Some(pid) = s.root_pid {
                    facts.push(format!("pid {pid}"));
                }
                let f = text(&facts.join("  ·  "), 11.0, &NSColor::secondaryLabelColor(), weight(false));
                rows.addArrangedSubview(&indent(mtm, &f, ICON_W + GAP));
                for p in s.procs.iter().take(MAX_CHILD_ROWS) {
                    let is_root = s.root_pid == Some(p.pid);
                    // Never offered: the session's own process and an app's.
                    let btn = (!is_root && !is_app).then(|| {
                        let req = StopRequest {
                            session_title: s.title.clone(),
                            session_in_use: in_use(s) || !s.tool.is_empty(),
                            procs: vec![stop_proc(p)],
                        };
                        let b = stop_button(mtm, stops, req, "Stop", target);
                        b.setBordered(false);
                        b.setContentTintColor(Some(&NSColor::linkColor()));
                        b
                    });
                    rows.addArrangedSubview(&proc_row(mtm, p, is_root, btn));
                }
                if s.procs.len() > MAX_CHILD_ROWS {
                    let rest = &s.procs[MAX_CHILD_ROWS..];
                    let more = text(
                        &format!("+ {} more processes ({})", rest.len(), fmt_mem(rest.iter().map(|p| p.footprint).sum())),
                        11.0,
                        &NSColor::secondaryLabelColor(),
                        weight(false),
                    );
                    rows.addArrangedSubview(&indent(mtm, &more, ICON_W + GAP * 2.0));
                }
                rows.addArrangedSubview(&spacer_v(mtm, 8.0));
            }
            let wrapped = if open {
                BoxView::wrap(mtm, &block, BoxStyle::Soft, (0.0, 6.0, 0.0, 0.0))
            } else {
                BoxView::wrap(mtm, &block, BoxStyle::Line, (0.0, 0.0, 0.0, 0.0))
            };
            wrapped.widthAnchor().constraintEqualToConstant(table_w()).setActive(true);
            rows_outer.addArrangedSubview(&wrapped);
        };

        if !active.is_empty() {
            self.rows.addArrangedSubview(&section(mtm, "Active now"));
            for s in &active {
                add_session(&self.rows, s, &mut ids, &mut stops, &mut notifies);
            }
        }
        if !idle.is_empty() {
            self.rows.addArrangedSubview(&section(mtm, &format!("Open but idle · {}", idle.len())));
            for s in &idle {
                add_session(&self.rows, s, &mut ids, &mut stops, &mut notifies);
            }
        }
        if !apps.is_empty() {
            self.rows.addArrangedSubview(&section(mtm, "Apps"));
            for s in &apps {
                add_session(&self.rows, s, &mut ids, &mut stops, &mut notifies);
            }
        }

        // Codex chats: on the ChatGPT filter, each as its own row.
        if want == "ChatGPT" && !report.codex_chats.is_empty() {
            self.rows.addArrangedSubview(&section(
                mtm,
                &format!("Chats · {} · they share the one Codex process above", report.codex_chats.len()),
            ));
            for s in report.codex_chats.iter().take(CHAT_ROWS) {
                self.rows.addArrangedSubview(&lined(mtm, &disk_row(mtm, s, "ChatGPT")));
            }
            if report.codex_chats.len() > CHAT_ROWS {
                let rest: u64 = report.codex_chats[CHAT_ROWS..].iter().filter_map(|s| s.disk).map(|d| d.total()).sum();
                let n = report.codex_chats.len() - CHAT_ROWS;
                self.rows.addArrangedSubview(&lined_summary(mtm, &format!("{n} older chats"), rest));
            }
        }

        // Claude sessions that aren't running: disk only.
        if shown("Claude") && !report.idle.is_empty() {
            let mut gone: Vec<&Session> = report.idle.iter().collect();
            gone.sort_by_key(|s| std::cmp::Reverse(s.disk.map(|d| d.total()).unwrap_or(0)));
            self.rows.addArrangedSubview(&section(mtm, &format!("Not running · {} · disk only", gone.len())));
            for s in gone.iter().take(IDLE_ROWS) {
                self.rows.addArrangedSubview(&lined(mtm, &disk_row(mtm, s, "Claude")));
            }
            if gone.len() > IDLE_ROWS {
                let rest: u64 = gone[IDLE_ROWS..].iter().filter_map(|s| s.disk).map(|d| d.total()).sum();
                self.rows.addArrangedSubview(&lined_summary(mtm, &format!("{} more sessions", gone.len() - IDLE_ROWS), rest));
            }
        }

        // Storage line.
        clear(&self.storage);
        let mut parts = Vec::new();
        if report.disk_ready {
            parts.push(format!("Claude data takes {} on disk", fmt_gb(report.data_total)));
            let old = report.other_disk() + report.archived_disk;
            if old > 0 {
                parts.push(format!("{} of it from archived or deleted sessions", fmt_disk(old)));
            }
        } else {
            parts.push("Measuring folder sizes…".into());
        }
        for (tool, bytes) in &report.tool_disk {
            parts.push(format!("{tool} {}", fmt_disk(*bytes)));
        }
        let l = text(&parts.join("  ·  "), 11.0, &NSColor::secondaryLabelColor(), weight(false));
        l.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
        l.setContentCompressionResistancePriority_forOrientation(250.0, NSLayoutConstraintOrientation::Horizontal);
        self.storage.addArrangedSubview(&l);
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(&NSString::from_str("Review storage"), Some(target), Some(sel!(openStorage:)), mtm)
        };
        b.setBordered(false);
        b.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        b.setContentTintColor(Some(&NSColor::linkColor()));
        self.storage.addArrangedSubview(&b);

        Rendered { ids, stops, notifies }
    }
}

// ---------------------------------------------------------------- rows

/// A row in the fixed columns: icon, name, bar, figure, action.
fn columns(
    mtm: MainThreadMarker,
    lead: &NSView,
    name: &NSView,
    bar: Option<&NSView>,
    value: &str,
    value_color: &NSColor,
    trailing: Option<&NSView>,
) -> Retained<NSStackView> {
    let row = hstack(mtm, GAP);
    row.setAlignment(NSLayoutAttribute::CenterY);
    // The icon sits in a fixed-width slot, whatever its own size.
    let lead_slot = hstack(mtm, 0.0);
    lead_slot.setAlignment(NSLayoutAttribute::CenterY);
    lead_slot.widthAnchor().constraintEqualToConstant(ICON_W).setActive(true);
    lead_slot.addArrangedSubview(lead);
    row.addArrangedSubview(&lead_slot);
    name.widthAnchor().constraintEqualToConstant(NAME_W).setActive(true);
    row.addArrangedSubview(name);
    let bar_slot: Retained<NSView> = match bar {
        Some(b) => objc2::Message::retain(b),
        None => NSView::new(mtm),
    };
    bar_slot.widthAnchor().constraintEqualToConstant(BAR_W).setActive(true);
    row.addArrangedSubview(&bar_slot);
    let v = text(value, 13.0, value_color, weight(false));
    v.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(13.0, weight(false))));
    v.setAlignment(NSTextAlignment::Right);
    v.widthAnchor().constraintEqualToConstant(MEM_W).setActive(true);
    row.addArrangedSubview(&v);
    let slot = hstack(mtm, 0.0);
    slot.widthAnchor().constraintEqualToConstant(STOP_W).setActive(true);
    if let Some(t) = trailing {
        slot.addArrangedSubview(t);
    }
    row.addArrangedSubview(&slot);
    row.setEdgeInsets(NSEdgeInsets { top: 8.0, left: 0.0, bottom: 8.0, right: 0.0 });
    row
}

/// A running session: icon, title and context, its memory, and a click
/// anywhere on the name to open its processes.
#[allow(clippy::too_many_arguments)]
fn session_row(
    mtm: MainThreadMarker,
    s: &Session,
    tool: &str,
    open: bool,
    tag: isize,
    target: &AnyObject,
    max_mem: u64,
    group_stop: Option<Retained<NSButton>>,
) -> Retained<NSStackView> {
    let icon = crate::icons::view(mtm, tool, 26.0);
    let expandable = !s.procs.is_empty();
    let title = text(
        &if expandable { format!("{}  {}", s.title, if open { "⌄" } else { "›" }) } else { s.title.clone() },
        13.0,
        &NSColor::labelColor(),
        weight(true),
    );
    title.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    let mut sub = Vec::new();
    if s.tool.is_empty() && s.id != "app" {
        if let Some(idle) = s.idle_ms() {
            sub.push(fmt_idle(idle));
        }
    }
    sub.push(s.project.clone());
    if !s.model.is_empty() {
        sub.push(s.model.clone());
    }
    sub.retain(|x| !x.is_empty());
    let subtitle = text(&sub.join("  ·  "), 11.0, &NSColor::secondaryLabelColor(), weight(false));
    subtitle.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    let name = NSStackView::new(mtm);
    name.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    name.setAlignment(NSLayoutAttribute::Leading);
    name.setSpacing(2.0);
    name.addArrangedSubview(&title);
    name.addArrangedSubview(&subtitle);
    if let Some((flag, color)) = flag_for(s) {
        let f = text(&flag, 11.0, &color, weight(true));
        name.addArrangedSubview(&f);
        f.widthAnchor().constraintLessThanOrEqualToConstant(NAME_W).setActive(true);
    }
    for v in [&title, &subtitle] {
        v.widthAnchor().constraintLessThanOrEqualToConstant(NAME_W).setActive(true);
    }
    // A clear button over the name opens and closes the row.
    if expandable {
        let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(""), Some(target), Some(sel!(toggleSession:)), mtm) };
        b.setBordered(false);
        b.setTransparent(true);
        b.setTag(tag);
        b.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "{} the processes of {}",
            if open { "Hide" } else { "Show" },
            s.title
        ))));
        b.setTranslatesAutoresizingMaskIntoConstraints(false);
        name.addSubview(&b);
        b.leadingAnchor().constraintEqualToAnchor(&name.leadingAnchor()).setActive(true);
        b.trailingAnchor().constraintEqualToAnchor(&name.trailingAnchor()).setActive(true);
        b.topAnchor().constraintEqualToAnchor(&name.topAnchor()).setActive(true);
        b.bottomAnchor().constraintEqualToAnchor(&name.bottomAnchor()).setActive(true);
    }

    let mem = s.footprint();
    let (bar, value) = if s.procs.is_empty() {
        (None, "—".to_string())
    } else {
        let bar = BarView::new(mtm, BAR_W, 4.0);
        let color = mem_color(mem).unwrap_or_else(NSColor::tertiaryLabelColor);
        bar.set_segments(vec![((mem as f64 / max_mem as f64).clamp(0.02, 1.0), color)]);
        (Some(bar), fmt_size(mem))
    };
    let row = columns(
        mtm,
        &icon,
        &name,
        bar.as_deref().map(|b| b as &NSView),
        &value,
        &mem_color(mem).unwrap_or_else(NSColor::labelColor),
        group_stop.as_deref().map(|b| b as &NSView),
    );
    if let Some(d) = s.disk {
        row.setToolTip(Some(&NSString::from_str(&format!(
            "Transcript {}  ·  Temp files {}  ·  Scratch/worktree folder {}",
            fmt_disk(d.transcript),
            fmt_disk(d.temp),
            fmt_disk(d.workspace)
        ))));
    }
    row
}

/// One process inside an opened session.
fn proc_row(mtm: MainThreadMarker, p: &Proc, is_root: bool, stop: Option<Retained<NSButton>>) -> Retained<NSStackView> {
    let what = if is_root {
        format!("{} · the session itself", p.name)
    } else if p.command.is_empty() {
        p.name.clone()
    } else {
        p.command.clone()
    };
    let what = if p.detached { format!("{what} · left running") } else { what };
    let color = if p.detached { NSColor::systemOrangeColor() } else { NSColor::secondaryLabelColor() };
    let name = text(&what, 12.0, &color, weight(false));
    name.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(11.0, weight(false))));
    name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    name.setToolTip(Some(&NSString::from_str(&format!(
        "pid {}  ·  started {} ago  ·  CPU {:.0}%\n{what}",
        p.pid,
        fmt_age(p.age_secs),
        p.cpu
    ))));
    let lead = NSView::new(mtm);
    let row = columns(mtm, &lead, &name, None, &fmt_size(p.footprint), &NSColor::secondaryLabelColor(), stop.as_deref().map(|b| b as &NSView));
    row.setEdgeInsets(NSEdgeInsets { top: 2.0, left: 0.0, bottom: 2.0, right: 0.0 });
    row
}

/// A chat or a session with nothing running: its name, context and disk use.
fn disk_row(mtm: MainThreadMarker, s: &Session, tool: &str) -> Retained<NSStackView> {
    let icon = crate::icons::view(mtm, tool, 20.0);
    let title = text(&s.title, 13.0, &NSColor::labelColor(), weight(false));
    title.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    let mut sub = Vec::new();
    if let Some(idle) = s.idle_ms() {
        sub.push(fmt_last(idle));
    }
    sub.push(s.project.clone());
    sub.push(s.model.clone());
    sub.retain(|x| !x.is_empty());
    let subtitle = text(&sub.join("  ·  "), 11.0, &NSColor::secondaryLabelColor(), weight(false));
    subtitle.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    let name = NSStackView::new(mtm);
    name.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    name.setAlignment(NSLayoutAttribute::Leading);
    name.setSpacing(2.0);
    name.addArrangedSubview(&title);
    name.addArrangedSubview(&subtitle);
    for v in [&title, &subtitle] {
        v.widthAnchor().constraintLessThanOrEqualToConstant(NAME_W).setActive(true);
    }
    let bytes = s.disk.map(|d| d.total()).unwrap_or(0);
    let row = columns(mtm, &icon, &name, None, &fmt_disk(bytes), &disk_color(bytes).unwrap_or_else(NSColor::secondaryLabelColor), None);
    row.setEdgeInsets(NSEdgeInsets { top: 5.0, left: 0.0, bottom: 5.0, right: 0.0 });
    row
}

/// `8 older chats` with their combined disk use.
fn summary_row(mtm: MainThreadMarker, title: &str, bytes: u64) -> Retained<NSStackView> {
    let lead = NSView::new(mtm);
    let t = text(title, 12.0, &NSColor::secondaryLabelColor(), weight(false));
    columns(mtm, &lead, &t, None, &fmt_disk(bytes), &NSColor::secondaryLabelColor(), None)
}

/// A row with a hairline above it.
fn lined(mtm: MainThreadMarker, row: &NSView) -> Retained<BoxView> {
    let b = BoxView::wrap(mtm, row, BoxStyle::Line, (0.0, 0.0, 0.0, 0.0));
    b.widthAnchor().constraintEqualToConstant(table_w()).setActive(true);
    b
}

fn lined_summary(mtm: MainThreadMarker, title: &str, bytes: u64) -> Retained<BoxView> {
    lined(mtm, &summary_row(mtm, title, bytes))
}

/// A filter: a rounded pill with the tool's icon, dark when it's on.
fn pill(mtm: MainThreadMarker, title: &str, tool: Option<&str>, on: bool, tag: isize, target: &AnyObject) -> Retained<BoxView> {
    let content = hstack(mtm, 6.0);
    content.setAlignment(NSLayoutAttribute::CenterY);
    if let Some(t) = tool {
        content.addArrangedSubview(&crate::icons::view(mtm, t, 16.0));
    }
    let color = if on { NSColor::windowBackgroundColor() } else { NSColor::secondaryLabelColor() };
    let l = text(title, 12.0, &color, weight(on));
    content.addArrangedSubview(&l);
    let p = BoxView::wrap(mtm, &content, if on { BoxStyle::PillOn } else { BoxStyle::Pill }, (4.0, 11.0, 4.0, 11.0));
    let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(""), Some(target), Some(sel!(filterSessions:)), mtm) };
    b.setBordered(false);
    b.setTransparent(true);
    b.setTag(tag);
    b.setAccessibilityLabel(Some(&NSString::from_str(&format!("Show {title}"))));
    b.setTranslatesAutoresizingMaskIntoConstraints(false);
    p.addSubview(&b);
    b.leadingAnchor().constraintEqualToAnchor(&p.leadingAnchor()).setActive(true);
    b.trailingAnchor().constraintEqualToAnchor(&p.trailingAnchor()).setActive(true);
    b.topAnchor().constraintEqualToAnchor(&p.topAnchor()).setActive(true);
    b.bottomAnchor().constraintEqualToAnchor(&p.bottomAnchor()).setActive(true);
    p
}

fn spacer_v(mtm: MainThreadMarker, h: f64) -> Retained<NSView> {
    let v = NSView::new(mtm);
    v.heightAnchor().constraintEqualToConstant(h).setActive(true);
    v
}

fn hstack(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let s = NSStackView::new(mtm);
    s.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    s.setSpacing(spacing);
    s
}

/// Memory: MB below 1 GB, so small processes don't read "0.0 GB".
fn fmt_size(bytes: u64) -> String {
    if bytes < 1 << 30 {
        format!("{:.0} MB", bytes as f64 / (1u64 << 20) as f64)
    } else {
        fmt_mem(bytes)
    }
}

/// `last used 3d ago`.
fn fmt_last(ms: f64) -> String {
    let mins = ms / 60_000.0;
    if mins < 60.0 {
        "used just now".into()
    } else if mins < 48.0 * 60.0 {
        format!("last used {:.0}h ago", mins / 60.0)
    } else {
        format!("last used {:.0}d ago", mins / 60.0 / 24.0)
    }
}

fn notice_line(
    mtm: MainThreadMarker,
    s: &Session,
    notices: &Notices,
    now: u64,
    notifies: &mut Vec<String>,
    target: &AnyObject,
) -> Option<Retained<NSStackView>> {
    let line = NSStackView::new(mtm);
    line.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    line.setAlignment(NSLayoutAttribute::CenterY);
    line.setSpacing(10.0);
    let mut any = false;

    let over = notify::heavy_of(s);
    let mut warn = Vec::new();
    if !over.is_empty() {
        warn.push(format!("Heavy use: {}", over.join(" · ")));
    }
    if !s.zombies.is_empty() {
        warn.push(format!("{} ended, not cleaned up", s.zombies.len()));
    }
    if !warn.is_empty() {
        line.addArrangedSubview(&text(&warn.join("  ·  "), 11.0, &NSColor::systemRedColor(), weight(true)));
        any = true;
    }

    if let Some(cli) = s.cli_id.as_deref() {
        for kind in [Kind::Leftovers, Kind::Heavy] {
            let what = if kind == Kind::Heavy { "heavy use" } else { "left running" };
            let (msg, color) = if notices.queued(cli, kind) {
                (format!("Message queued ({what})"), NSColor::secondaryLabelColor())
            } else if let Some(sent) = notices.latest(cli, kind) {
                if sent.delivered {
                    (format!("Told {} ({what})", fmt_ago(now.saturating_sub(sent.at))), NSColor::secondaryLabelColor())
                } else {
                    (
                        format!("Couldn’t tell ({what}): {}", sent.reason.as_deref().unwrap_or("unknown")),
                        NSColor::systemOrangeColor(),
                    )
                }
            } else {
                continue;
            };
            let msg = match notices.restraint(cli, kind, now) {
                Some(r) => format!("{msg} · {r}"),
                None => msg,
            };
            let t = text(&msg, 11.0, &color, weight(false));
            t.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            line.addArrangedSubview(&t);
            any = true;
        }
        let has_news = !over.is_empty() || !notify::leftovers_of(s).2.is_empty();
        if s.root_pid.is_some() && has_news {
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str("Tell session"),
                    Some(target),
                    Some(sel!(notifySession:)),
                    mtm,
                )
            };
            b.setTag(notifies.len() as isize);
            b.setControlSize(objc2_app_kit::NSControlSize::Small);
            b.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            b.setToolTip(Some(&NSString::from_str(
                "Send this session a message about its heavy use or the processes it left running. \
                 It is told to stop, pause or change nothing until you approve it.",
            )));
            b.setAccessibilityLabel(Some(&NSString::from_str(&format!("Tell {} about its resource use", s.title))));
            notifies.push(cli.to_string());
            line.addArrangedSubview(&b);
            any = true;
        }
    }
    any.then_some(line)
}

fn fmt_ago(ms: u64) -> String {
    let m = ms / 60_000;
    match m {
        0 => "just now".into(),
        m if m < 60 => format!("{m}m ago"),
        m => format!("{}h ago", m / 60),
    }
}

fn flag_for(s: &Session) -> Option<(String, Retained<NSColor>)> {
    if s.id == "app" || s.id.starts_with("app:") {
        return None;
    }
    if s.ended_with_leftovers() {
        return Some((
            format!("Session ended · {} left running · {}", s.procs.len(), fmt_size(s.footprint())),
            NSColor::systemRedColor(),
        ));
    }
    let det: Vec<&Proc> = s.procs.iter().filter(|p| p.detached).collect();
    let det_mem: u64 = det.iter().map(|p| p.footprint).sum();
    if !det.is_empty() && det_mem > 200 << 20 {
        return Some((
            format!("{} left running · {}", det.len(), fmt_size(det_mem)),
            NSColor::systemOrangeColor(),
        ));
    }
    let busy = s.cpu() > 20.0 || s.footprint() > 500 << 20;
    if busy && s.idle_ms().is_some_and(|ms| ms > IDLE_FLAG_MS) {
        return Some((
            format!(
                "No activity for {}, still using resources",
                fmt_idle(s.idle_ms().unwrap_or(0.0)).trim_start_matches("idle ")
            ),
            NSColor::systemOrangeColor(),
        ));
    }
    None
}

// ---------------------------------------------------------------- small builders

fn text(s: &str, size: f64, color: &NSColor, w: f64) -> Retained<NSTextField> {
    let mtm = MainThreadMarker::new().expect("main thread");
    let t = NSTextField::labelWithString(&NSString::from_str(s), mtm);
    t.setFont(Some(&NSFont::systemFontOfSize_weight(size, w)));
    t.setTextColor(Some(color));
    t
}

/// Lets a label wrap onto several lines (labels are single-line by default).
fn wrapping(t: Retained<NSTextField>) -> Retained<NSTextField> {
    t.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByWordWrapping);
    t.setUsesSingleLineMode(false);
    if let Some(cell) = t.cell() {
        cell.setWraps(true);
    }
    t
}

fn weight(medium: bool) -> f64 {
    unsafe {
        if medium {
            NSFontWeightMedium
        } else {
            NSFontWeightRegular
        }
    }
}

fn section(mtm: MainThreadMarker, title: &str) -> Retained<NSStackView> {
    let t = text(title, 11.0, &NSColor::tertiaryLabelColor(), weight(true));
    let s = indent(mtm, &t, 0.0);
    s.setEdgeInsets(NSEdgeInsets { top: 16.0, left: 0.0, bottom: 4.0, right: 0.0 });
    s
}

fn indent(mtm: MainThreadMarker, view: &NSView, by: f64) -> Retained<NSStackView> {
    let s = NSStackView::new(mtm);
    s.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    s.setEdgeInsets(NSEdgeInsets { top: 0.0, left: by, bottom: 0.0, right: 0.0 });
    s.addArrangedSubview(view);
    s
}

fn separator(mtm: MainThreadMarker) -> Retained<NSBox> {
    let b = NSBox::new(mtm);
    b.setBoxType(NSBoxType::Separator);
    b.widthAnchor().constraintEqualToConstant(table_w()).setActive(true);
    b
}

fn clear(stack: &NSStackView) {
    for v in stack.arrangedSubviews().iter() {
        v.removeFromSuperview();
    }
}

fn mem_color(bytes: u64) -> Option<Retained<NSColor>> {
    if bytes >= 4 << 30 {
        Some(NSColor::systemRedColor())
    } else if bytes >= 1 << 30 {
        Some(NSColor::systemOrangeColor())
    } else {
        None
    }
}

fn disk_color(bytes: u64) -> Option<Retained<NSColor>> {
    if bytes >= 2_000_000_000 {
        Some(NSColor::systemOrangeColor())
    } else {
        None
    }
}

/// Disk sizes: MB below 1 GB so small sessions don't read "0.0 GB".
fn fmt_disk(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{:.0} KB", (bytes as f64 / 1e3).max(1.0))
    } else if bytes < 1_000_000_000 {
        format!("{:.0} MB", bytes as f64 / 1e6)
    } else {
        fmt_gb(bytes)
    }
}

/// Compact process age: "45s", "12m", "5h", "3d".
fn fmt_age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=172_799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn fmt_idle(ms: f64) -> String {
    let mins = ms / 60_000.0;
    if mins < 5.0 {
        "active now".into()
    } else if mins < 60.0 {
        format!("idle {mins:.0}m")
    } else if mins < 48.0 * 60.0 {
        format!("idle {:.0}h", mins / 60.0)
    } else {
        format!("idle {:.0}d", mins / 60.0 / 24.0)
    }
}
