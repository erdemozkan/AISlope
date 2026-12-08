//! Application delegate: owns the status item, the popover and the sampling timer.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSButton, NSCellImagePosition,
    NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSFontAttributeName,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName,
    NSImage, NSImageSymbolConfiguration, NSImageView, NSLayoutAttribute, NSLayoutConstraintOrientation,
    NSPopUpButton, NSPopover, NSPopoverBehavior, NSSegmentSwitchTracking, NSSegmentedControl, NSSlider, NSStackView, NSStatusBar,
    NSStatusItem, NSTextAlignment, NSTextField, NSUserInterfaceLayoutOrientation, NSView,
    NSViewController, NSVariableStatusItemLength, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSDictionary, NSEdgeInsets,
    NSMutableAttributedString, NSNotification,
    NSObject, NSObjectProtocol, NSRect, NSRectEdge, NSRunLoop, NSRunLoopCommonModes, NSString,
    NSTimer, NSURL,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use objc2_user_notifications::{
    UNNotification, UNNotificationPresentationOptions, UNNotificationResponse, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

use crate::claude::{Report, Scanner};
use crate::notify::{self, Notices};
use crate::cpu::{CpuSampler, CpuStats, ACTIVE_THRESHOLD};
use crate::panel::{Panel, Sort, StopProc, StopRequest};
use crate::sampler::{self, fmt_gb, fmt_mem, gb, gib, Snapshot};
use crate::settings::{AlertSettings, Level, MenuBar, Settings};
use crate::keys::{self, ProviderUsage, PROVIDERS};
use crate::limits::{self, ClaudeLimits};
use crate::usage::{self, UsageReport};
use crate::views::{BarView, BoxStyle, BoxView, CoresView, SparkView};

#[path = "usage_ui.rs"]
mod usage_ui;
use usage_ui::{Page, UsageUi};

const POPOVER_W: f64 = 300.0;
const PAD: f64 = 16.0;
const CONTENT_W: f64 = POPOVER_W - PAD * 2.0;
const HISTORY: Duration = Duration::from_secs(60 * 60);
const INTERVALS: [f64; 5] = [1.0, 2.0, 5.0, 10.0, 30.0];
/// How long stopped processes get to quit before offering to force them.
const STOP_GRACE: Duration = Duration::from_secs(4);
/// Background Claude scan interval while neither the pane nor the panel is open.
const CLAUDE_IDLE_SCAN: Duration = Duration::from_secs(30);
/// How often providers are asked about API spend and credit.
const API_FETCH: Duration = Duration::from_secs(15 * 60);
/// How often the usage logs are read again.
const USAGE_SCAN: Duration = Duration::from_secs(60);
/// The popover's tabs.
/// How long an alert stays away after its X is clicked.
const CLOSE_ALERT_SECS: u64 = 12 * 3600;
const TABS: [&str; 3] = ["Tokenomics", "Sessions", "System"];
const TAB_USAGE: usize = 0;
const TAB_SESSIONS: usize = 1;
const TAB_SYSTEM: usize = 2;
/// The AI tools on the Sessions tab, in order.
const TOOLS: [&str; 4] = ["Claude", "ChatGPT", "Antigravity", "Gemini CLI"];
const STORAGE_URL: &str = "x-apple.systempreferences:com.apple.settings.Storage";
/// The app's web page, shown in About; empty hides the link.
const APP_URL: &str = crate::share::SITE;

/// The Sessions tab's row for one AI tool: its icon, name and use.
struct ToolRow {
    view: Retained<BoxView>,
    value: Retained<NSTextField>,
}

/// A System tab line: a colored dot, a name and a plain-words state.
struct StatusRow {
    tile: Retained<BoxView>,
    icon: Retained<NSImageView>,
    symbol: &'static str,
    value: Retained<NSTextField>,
}

struct Ui {
    item: Retained<NSStatusItem>,
    popover: Retained<NSPopover>,
    root: Retained<NSStackView>,
    settings_box: Retained<NSStackView>,
    about_box: Retained<NSStackView>,
    /// The Settings panes, in `PANES` order, and the buttons that open them.
    panes: Vec<Retained<NSStackView>>,
    pane_heads: Vec<Retained<NSButton>>,
    settings_btn: Retained<NSButton>,
    about_btn: Retained<NSButton>,
    tabs: Retained<NSSegmentedControl>,
    /// One per tab, in `TABS` order.
    tab_boxes: Vec<Retained<NSStackView>>,
    usage: UsageUi,

    badge: Retained<NSTextField>,
    big: Retained<NSTextField>,
    big_sub: Retained<NSTextField>,
    disk_bar: Retained<BarView>,
    used: Retained<NSTextField>,
    free: Retained<NSTextField>,
    purgeable: Retained<NSTextField>,
    swap_used: Retained<NSTextField>,
    swap_bar: Retained<BarView>,
    swap_files: Retained<NSTextField>,
    pressure: Retained<NSTextField>,
    history_range: Retained<NSTextField>,
    spark: Retained<SparkView>,

    mem_used: Retained<NSTextField>,
    mem_bar: Retained<BarView>,
    mem_free: Retained<NSTextField>,
    mem_avail: Retained<NSTextField>,
    mem_breakdown: Retained<NSTextField>,

    cpu_total: Retained<NSTextField>,
    cpu_bar: Retained<BarView>,
    cpu_active: Retained<NSTextField>,
    cores: Retained<CoresView>,

    disk_line: Retained<NSTextField>,
    mem_status: StatusRow,
    cpu_status: StatusRow,
    swap_status: StatusRow,
    details_box: Retained<NSStackView>,
    details_btn: Retained<NSButton>,

    ai_big: Retained<NSTextField>,
    ai_sub: Retained<NSTextField>,
    ai_bar: Retained<BarView>,
    /// One per tool, in `TOOLS` order.
    tool_rows: Vec<ToolRow>,
    /// The System tab's Memory, Processor and Swap rows.
    mac_rows: Vec<Retained<BoxView>>,
    ai_alert: Retained<NSTextField>,
    ai_alert_row: Retained<BoxView>,

    /// The card at the top of the popover: the most urgent alert.
    alert_card: Retained<BoxView>,
    alert_icon: Retained<NSImageView>,
    alert_title: Retained<NSTextField>,
    alert_body: Retained<NSTextField>,
    alert_actions: Retained<NSStackView>,
    /// Tokenomics: free resets you have, and ones noticed lately.
    resets_text: Retained<NSTextField>,

    warn_slider: Retained<NSSlider>,
    warn_value: Retained<NSTextField>,
    crit_slider: Retained<NSSlider>,
    crit_value: Retained<NSTextField>,
    login_check: Retained<NSButton>,
    share_check: Retained<NSButton>,
    mod_status: Retained<NSTextField>,
    mod_button: Retained<NSButton>,
    login_note: Retained<NSTextField>,
    menu_bar_popup: Retained<NSPopUpButton>,
    /// Alerts: disk, memory, plan left, session; in that order.
    alert_popups: Vec<Retained<NSPopUpButton>>,
    /// Alerts: notifications, runs out early, quiet hours; in that order.
    alert_checks: Vec<Retained<NSButton>>,
}


#[derive(Default)]
struct State {
    settings: Settings,
    last: Option<Snapshot>,
    history: VecDeque<(Instant, f64)>,
    cpu_sampler: Option<CpuSampler>,
    cpu: Option<CpuStats>,
    scanner: Option<Scanner>,
    claude: Option<Report>,
    claude_at: Option<Instant>,
    sort: Sort,
    /// The sessions window's filter: an index into `panel::FILTERS`.
    session_filter: usize,
    expanded: HashSet<String>,
    /// Session id per disclosure-button tag in the panel.
    row_ids: Vec<String>,
    /// What each Stop button in the panel would stop, by tag.
    stop_requests: Vec<StopRequest>,
    /// Processes asked to quit, with when; checked for survivors after STOP_GRACE.
    pending_stops: Vec<(StopProc, Instant)>,
    /// Notices to sessions, as of the last scan.
    notices: Notices,
    /// The session (CLI id) each Notify button in the panel is for, by tag.
    notify_ids: Vec<String>,
    /// The popover tab shown, an index into `TABS`.
    tab: usize,
    /// Token use from the Claude Code and Codex logs, as of the last read.
    usage: Option<UsageReport>,
    /// Claude's plan limits, as the mod last passed them on.
    claude_limits: ClaudeLimits,
    /// What the sessions window last drew, as a hash of its inputs.
    panel_sig: Option<u64>,
    /// A "Delete what I shared" request in flight: its button and the answer to come.
    forgetting: Option<(Retained<NSButton>, std::sync::mpsc::Receiver<bool>)>,
    /// A Claude Code mod set-up in flight, and what it said when it failed.
    mod_setup: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    mod_error: Option<String>,
    /// What each provider with an added key said last.
    api: Vec<ProviderUsage>,
    /// When limit alerts were last checked.
    alerts_at: Option<Instant>,
    /// Alerts true now and not snoozed: the menu bar dot and the popover card.
    alerts: Vec<crate::alerts::Alert>,
    /// Free resets noticed, newest first (read when the alerts are checked).
    gifts: Vec<crate::alerts::Gift>,
    /// The Usage tab's open detail page; None for the overview.
    usage_page: Option<Page>,
    /// The open pane of the detail page, by its title.
    detail_pane: Option<String>,
    /// AI Slope's usage record, read from its file while the History page is open.
    ledger: crate::history::History,
    ledger_at: Option<Instant>,
}

#[derive(Default)]
pub struct Ivars {
    ui: OnceCell<Ui>,
    panel: OnceCell<Panel>,
    state: RefCell<State>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    /// Written by the usage thread, read on refresh.
    usage_shared: Arc<Mutex<Option<UsageReport>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarAppDelegate"]
    #[ivars = Ivars]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            {
                let mut st = self.ivars().state.borrow_mut();
                st.settings = Settings::load();
                st.cpu_sampler = Some(CpuSampler::new());
                st.scanner = Some(Scanner::new());
                st.tab = match std::env::var("DISKBAR_TAB").as_deref() {
                    Ok("sessions") => TAB_SESSIONS,
                    Ok("system" | "mac") => TAB_SYSTEM,
                    _ => TAB_USAGE,
                };
                st.usage_page = std::env::var("DISKBAR_USAGE_PAGE").ok().and_then(|p| Page::from_name(&p));
            }
            // Reading weeks of logs takes a few seconds: off the main thread.
            let shared = self.ivars().usage_shared.clone();
            std::thread::spawn(move || {
                let mut collector = usage::Collector::new();
                let mut watch = crate::quotawatch::load();
                // The usage history: older logs are read in once, on a thread of
                // their own (gigabytes), and land here when done.
                let mut history = crate::history::load();
                let (old_tx, old_rx) = std::sync::mpsc::channel::<usage::Rows>();
                if !history.backfilled {
                    std::thread::spawn(move || {
                        let rows = std::panic::catch_unwind(usage::Collector::read_everything);
                        if let Ok(rows) = rows {
                            let _ = old_tx.send(rows);
                        }
                    });
                }
                loop {
                    // One bad reading must not end usage updates for good.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut report = collector.scan(SystemTime::now());
                    // Watch for lowered limits: compare what 1% of each costs over time.
                    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let wins = crate::pace::windows(Some(&report), &limits::load(), now);
                    let cost = |w: &crate::pace::Win, t0: u64, t1: u64| {
                        let tool = match w.who {
                            "Claude" => usage::Tool::Claude,
                            "ChatGPT" => usage::Tool::Codex,
                            _ => usage::Tool::Antigravity,
                        };
                        collector.cost_between(tool, t0, t1, &|m| crate::quotawatch::counts_toward(w, m))
                    };
                    // Sessions spending a Claude limit fast: their last hour as a
                    // share of the window, at what 1% of it has cost so far.
                    let mut drains = Vec::new();
                    for w in wins.iter().filter(|w| w.who == "Claude" && w.used >= 2.0 && w.period > 0 && w.resets_at > now) {
                        let spent = cost(w, w.resets_at - w.period, now);
                        if spent <= 0.0 {
                            continue;
                        }
                        let per_pct = spent / w.used;
                        let keep = |m: &str| crate::quotawatch::counts_toward(w, m);
                        for (cli_id, project, c) in collector.session_costs(now.saturating_sub(3600), now, &keep) {
                            let pct = c / per_pct;
                            if pct >= 1.0 {
                                drains.push(usage::Drain {
                                    cli_id,
                                    project,
                                    window: w.id.clone(),
                                    label: w.label.to_lowercase(),
                                    pct_last_hour: pct,
                                    cost_last_hour: c,
                                });
                            }
                        }
                    }
                    drains.sort_by(|a, b| b.pct_last_hour.total_cmp(&a.pct_last_hour));
                    report.drains = drains;
                    watch.observe(&wins, &cost, &crate::quotawatch::shapes(&report), now);
                    crate::quotawatch::save(&watch);
                    let mut grew = history.merge(&collector.rows());
                    let mut landed = history.observe(&wins, now);
                    if let Ok(old) = old_rx.try_recv() {
                        grew |= history.merge(&old);
                        history.backfilled = true;
                        landed = true;
                    }
                    history.save_if_due(grew, landed, now);
                    // Only when the person turned sharing on, and at most once an hour.
                    crate::share::run(&history, Settings::load().share_usage, now);
                    report.findings = watch.recent();
                    usage::save_cached(&report);
                    if let Ok(mut slot) = shared.lock() {
                        *slot = Some(report);
                    }
                    }));
                    std::thread::sleep(USAGE_SCAN);
                }
            });
            // Providers with keys: asked every 15 minutes, also off the main thread.
            std::thread::spawn(|| loop {
                // A snapshot run reads no keys: each one would raise a Keychain prompt.
                if std::env::var_os("DISKBAR_SNAPSHOT_DIR").is_some() {
                    return;
                }
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                keys::fetch_all(now);
                std::thread::sleep(API_FETCH);
            });
            let ui = self.build_ui(self.mtm());
            let _ = self.ivars().ui.set(ui);
            self.sync_settings_controls();
            crate::alerts::request_permission();
            if crate::alerts::bundled() {
                UNUserNotificationCenter::currentNotificationCenter().setDelegate(Some(ProtocolObject::from_ref(self)));
            }
            self.show_tab();
            self.refresh();
            self.schedule_timer();
            // Debug aid, with DISKBAR_SNAPSHOT_DIR: open the popover at launch.
            // Debug aid: quit on its own after this many seconds (for snapshot runs).
            if let Some(secs) = std::env::var("DISKBAR_QUIT_AFTER").ok().and_then(|v| v.parse::<u64>().ok()) {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(secs));
                    std::process::exit(0);
                });
            }
            // Debug aid: snapshot runs can force dark mode.
            if std::env::var_os("DISKBAR_DARK").is_some() {
                let dark = objc2_app_kit::NSAppearance::appearanceNamed(unsafe { objc2_app_kit::NSAppearanceNameDarkAqua });
                NSApplication::sharedApplication(self.mtm()).setAppearance(dark.as_deref());
                if let Some(v) = unsafe { self.ui().root.superview() } {
                    objc2_app_kit::NSAppearanceCustomization::setAppearance(&*v, dark.as_deref());
                }
            }
            // Debug aid: snapshot runs can show Settings and About opened.
            if std::env::var_os("DISKBAR_SHOW_SETTINGS").is_some() {
                self.show_page(Some(Extra::Settings));
                if let Some(i) = std::env::var("DISKBAR_PANE").ok().and_then(|v| v.parse::<usize>().ok()) {
                    if let (Some(p), Some(h)) = (self.ui().panes.get(i), self.ui().pane_heads.get(i)) {
                        p.setHidden(false);
                        set_chevron(h, true);
                    }
                }
            }
            if std::env::var_os("DISKBAR_SHOW_DETAILS").is_some() {
                self.ui().details_box.setHidden(false);
            }
            if std::env::var_os("DISKBAR_SHOW_ABOUT").is_some() {
                self.show_page(Some(Extra::About));
            }
            // Debug aid: open the sessions window at launch, with these rows open.
            if std::env::var_os("DISKBAR_SHOW_SESSIONS").is_some() {
                if let Some(f) = std::env::var("DISKBAR_FILTER").ok().and_then(|f| crate::panel::FILTERS.iter().position(|x| x.0.eq_ignore_ascii_case(&f))) {
                    self.ivars().state.borrow_mut().session_filter = f;
                }
                if let Ok(ids) = std::env::var("DISKBAR_EXPAND") {
                    self.ivars().state.borrow_mut().expanded.extend(ids.split(',').map(str::to_string));
                }
                self.show_sessions_panel();
            }
            if std::env::var_os("DISKBAR_SHOW_POPOVER").is_some() {
                let none: Option<&AnyObject> = None;
                let _: () = unsafe { msg_send![self, togglePopover: none] };
            }
        }

        /// Opening DiskBar.app again (Finder, Spotlight, Launchpad) while it runs
        /// opens the sessions panel, in case the menu bar icon is hidden by the notch.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.show_sessions_panel();
            false
        }
    }

    unsafe impl UNUserNotificationCenterDelegate for AppDelegate {
        /// A notification or one of its buttons was clicked.
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn notification_clicked(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            // The state belongs to the main thread; anywhere else, do nothing.
            if MainThreadMarker::new().is_none() {
                done.call(());
                return;
            }
            let id = response.notification().request().identifier().to_string();
            let act = response.actionIdentifier().to_string();
            let (_, snooze, cli) = crate::alerts::Alert::parse_request_id(&id);
            match crate::alerts::Action::from_id(&act) {
                Some(a) => self.perform_alert(a, &snooze, cli.as_deref()),
                None if act == "com.apple.UNNotificationDefaultActionIdentifier" => self.open_popover(None),
                None => {}
            }
            done.call(());
        }

        /// Shows banners even while the popover is open.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn notification_arrives(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            done: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
        }
    }

    impl AppDelegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            // A menu bar app gets few events: drain what each tick allocates.
            objc2::rc::autoreleasepool(|_| self.refresh());
        }

        #[unsafe(method(tabChanged:))]
        fn tab_changed(&self, sender: &NSSegmentedControl) {
            self.ivars().state.borrow_mut().tab = sender.selectedSegment().clamp(0, TABS.len() as isize - 1) as usize;
            // Picking a tab leaves Settings or About.
            self.ui().settings_box.setHidden(true);
            self.ui().about_box.setHidden(true);
            crate::anim::replay();
            self.show_tab();
            self.update_popover();
            self.fit_popover();
            self.fade_rows();
        }

        #[unsafe(method(toggleDetails:))]
        fn toggle_details(&self, _sender: Option<&AnyObject>) {
            let ui = self.ui();
            let show = ui.details_box.isHidden();
            ui.details_box.setHidden(!show);
            ui.details_btn.setTitle(&NSString::from_str(if show { "Hide details" } else { "Show details" }));
            self.fit_popover();
        }

        #[unsafe(method(openUsagePage:))]
        fn open_usage_page(&self, sender: &NSButton) {
            let page = usage_ui::page_of_row(&self.ui().usage, sender.tag());
            {
                let mut st = self.ivars().state.borrow_mut();
                st.usage_page = page;
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                st.detail_pane = page.and_then(|p| {
                    let items = usage_ui::detail(p, st.usage.as_ref(), &st.claude_limits, &st.api, now)?;
                    usage_ui::first_pane(p, &items)
                });
            }
            crate::anim::replay();
            self.update_popover();
        }

        #[unsafe(method(toggleDetailPane:))]
        fn toggle_detail_pane(&self, sender: &NSButton) {
            let Some(title) = usage_ui::pane_of_tag(&self.ui().usage, sender.tag()) else { return };
            {
                let mut st = self.ivars().state.borrow_mut();
                // Opening one closes the other; clicking the open one closes it.
                st.detail_pane = if st.detail_pane.as_deref() == Some(title.as_str()) { None } else { Some(title) };
            }
            self.update_popover();
        }

        #[unsafe(method(shareChanged:))]
        fn share_changed(&self, sender: &NSButton) {
            self.ivars().state.borrow_mut().settings.share_usage = sender.state() == NSControlStateValueOn;
            self.settings_changed();
        }

        #[unsafe(method(shareInfo:))]
        fn share_info(&self, _sender: Option<&AnyObject>) {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(&format!("{}/#privacy", crate::share::SITE))) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(modSetUp:))]
        fn mod_set_up(&self, _sender: &NSButton) {
            if self.ivars().state.borrow().mod_setup.is_some() {
                return;
            }
            let info = format!(
                "AI Slope copies its Claude Code mod into its own data folder and registers it with Claude Code by running:\n\n{}\n\nThe mod passes Claude’s 5-hour and weekly limits to AI Slope, delivers its notices to Claude sessions, and adds an “AI sessions” pane you open with /session-resources. New Claude Code sessions load it; you can remove it with “claude plugin uninstall session-resources@aislope”.",
                crate::claudemod::command_shown()
            );
            if !ask(self.mtm(), "Set up the Claude Code mod?", &info, "Set up", "Cancel") {
                return;
            }
            // Starting `claude` takes seconds: off the main thread, and `refresh` picks up the answer.
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(crate::claudemod::set_up());
            });
            let mut st = self.ivars().state.borrow_mut();
            st.mod_setup = Some(rx);
            st.mod_error = None;
            drop(st);
            self.show_mod_status();
        }

        #[unsafe(method(shareForget:))]
        fn share_forget(&self, sender: &NSButton) {
            if self.ivars().state.borrow().forgetting.is_some() {
                return;
            }
            // The request can take seconds: it runs off the main thread and
            // `refresh` picks up the answer.
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(crate::share::forget());
            });
            sender.setTitle(&NSString::from_str("Deleting…"));
            self.ivars().state.borrow_mut().forgetting = Some((objc2::Message::retain(sender), rx));
        }

        #[unsafe(method(openHistory:))]
        fn open_history(&self, _sender: Option<&AnyObject>) {
            {
                let mut st = self.ivars().state.borrow_mut();
                st.ledger = crate::history::load();
                st.ledger_at = Some(Instant::now());
                st.usage_page = Some(Page::History);
            }
            crate::anim::replay();
            self.update_popover();
        }

        #[unsafe(method(historySwitch:))]
        fn history_switch(&self, sender: &NSSegmentedControl) {
            {
                let s = &mut self.ivars().state.borrow_mut().settings;
                let i = sender.selectedSegment().max(0) as usize;
                if sender.tag() == usage_ui::SWITCH_VIEW {
                    s.history_view = i;
                } else {
                    s.history_range = i;
                }
                s.save();
            }
            crate::anim::replay();
            self.update_popover();
        }

        #[unsafe(method(usageBack:))]
        fn usage_back(&self, _sender: Option<&AnyObject>) {
            self.ivars().state.borrow_mut().usage_page = None;
            crate::anim::replay();
            self.update_popover();
        }

        #[unsafe(method(addApiKey:))]
        fn add_api_key(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            if let Some(ui) = self.ivars().ui.get() {
                unsafe { ui.popover.performClose(None) };
            }
            let Some((provider, key, limit)) = ask_api_key(mtm) else { return };
            match keys::add(provider, &key, limit) {
                Ok(()) => {
                    // Ask the provider now rather than in 15 minutes.
                    std::thread::spawn(|| {
                        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                        keys::fetch_all(now);
                    });
                }
                Err(e) => {
                    run_alert(mtm, "Couldn’t add the key", &e, "OK", "Cancel");
                }
            }
        }

        #[unsafe(method(removeApiKey:))]
        fn remove_api_key(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            if let Some(ui) = self.ivars().ui.get() {
                unsafe { ui.popover.performClose(None) };
            }
            let added: Vec<keys::Provider> = keys::load_config().keys.iter().map(|k| k.provider).collect();
            if let Some(p) = ask_remove_key(mtm, &added) {
                keys::remove(p);
                self.ivars().state.borrow_mut().api = keys::load_usage();
            }
        }

        #[unsafe(method(togglePopover:))]
        fn toggle_popover(&self, _sender: Option<&AnyObject>) {
            let ui = self.ui();
            if ui.popover.isShown() {
                unsafe { ui.popover.performClose(None); }
                return;
            }
            self.open_popover(None);
        }

        #[unsafe(method(toggleAbout:))]
        fn toggle_about(&self, _sender: Option<&AnyObject>) {
            let open = self.ui().about_box.isHidden();
            self.show_page(if open { Some(Extra::About) } else { None });
        }

        #[unsafe(method(togglePane:))]
        fn toggle_pane(&self, sender: &NSButton) {
            let ui = self.ui();
            let which = sender.tag() as usize;
            for (i, (pane, head)) in ui.panes.iter().zip(&ui.pane_heads).enumerate() {
                let open = i == which && pane.isHidden();
                pane.setHidden(!open);
                set_chevron(head, open);
            }
            self.fit_popover();
        }

        #[unsafe(method(openAppUrl:))]
        fn open_app_url(&self, _sender: Option<&AnyObject>) {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(APP_URL)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(toggleSettings:))]
        fn toggle_settings(&self, _sender: Option<&AnyObject>) {
            let open = self.ui().settings_box.isHidden();
            self.show_page(if open { Some(Extra::Settings) } else { None });
        }

        #[unsafe(method(warnChanged:))]
        fn warn_changed(&self, sender: &NSSlider) {
            {
                let s = &mut self.ivars().state.borrow_mut().settings;
                s.warn_gb = sender.doubleValue().round();
                s.crit_gb = s.crit_gb.min(s.warn_gb);
            }
            self.settings_changed();
        }

        #[unsafe(method(critChanged:))]
        fn crit_changed(&self, sender: &NSSlider) {
            {
                let s = &mut self.ivars().state.borrow_mut().settings;
                s.crit_gb = sender.doubleValue().round();
                s.warn_gb = s.warn_gb.max(s.crit_gb);
            }
            self.settings_changed();
        }

        #[unsafe(method(alertPopupChanged:))]
        fn alert_popup_changed(&self, sender: &NSPopUpButton) {
            let i = sender.indexOfSelectedItem().max(0) as usize;
            {
                let a = &mut self.ivars().state.borrow_mut().settings.alerts;
                let pick = |list: &[f64]| list[i.min(list.len() - 1)];
                match sender.tag() {
                    0 => a.disk_gb = pick(&AlertSettings::DISK_GB),
                    1 => a.memory_gb = pick(&AlertSettings::MEMORY_GB),
                    2 => a.plan_left_pct = pick(&AlertSettings::PLAN_LEFT),
                    3 => a.session_pct_per_hour = pick(&AlertSettings::SESSION_PCT),
                    4 => a.unused_last_pct = pick(&AlertSettings::UNUSED_LAST),
                    5 => a.unused_min_pct = pick(&AlertSettings::UNUSED_MIN),
                    _ => a.unused_used_pct = pick(&AlertSettings::UNUSED_USED),
                }
            }
            self.alerts_changed();
        }

        #[unsafe(method(alertCheckChanged:))]
        fn alert_check_changed(&self, sender: &NSButton) {
            let on = sender.state() == NSControlStateValueOn;
            {
                let a = &mut self.ivars().state.borrow_mut().settings.alerts;
                match sender.tag() {
                    0 => a.notifications = on,
                    1 => a.runs_out = on,
                    3 => a.unused = on,
                    _ => a.quiet_hours = on,
                }
            }
            self.alerts_changed();
        }

        #[unsafe(method(menuBarChanged:))]
        fn menu_bar_changed(&self, sender: &NSPopUpButton) {
            let i = sender.indexOfSelectedItem().clamp(0, MenuBar::ALL.len() as isize - 1) as usize;
            self.ivars().state.borrow_mut().settings.menu_bar = MenuBar::ALL[i];
            self.settings_changed();
        }

        #[unsafe(method(intervalChanged:))]
        fn interval_changed(&self, sender: &NSPopUpButton) {
            let i = sender.indexOfSelectedItem().clamp(0, INTERVALS.len() as isize - 1) as usize;
            self.ivars().state.borrow_mut().settings.interval_secs = INTERVALS[i];
            self.settings_changed();
            self.schedule_timer();
        }

        #[unsafe(method(purgeableChanged:))]
        fn purgeable_changed(&self, sender: &NSButton) {
            self.ivars().state.borrow_mut().settings.count_purgeable =
                sender.state() == NSControlStateValueOn;
            // History is in the other unit now; start fresh.
            self.ivars().state.borrow_mut().history.clear();
            self.settings_changed();
        }

        #[unsafe(method(showSwapChanged:))]
        fn show_swap_changed(&self, sender: &NSButton) {
            self.ivars().state.borrow_mut().settings.show_swap =
                sender.state() == NSControlStateValueOn;
            self.settings_changed();
        }

        #[unsafe(method(showCpuChanged:))]
        fn show_cpu_changed(&self, sender: &NSButton) {
            self.ivars().state.borrow_mut().settings.show_cpu =
                sender.state() == NSControlStateValueOn;
            self.settings_changed();
        }

        #[unsafe(method(showRamChanged:))]
        fn show_ram_changed(&self, sender: &NSButton) {
            self.ivars().state.borrow_mut().settings.show_ram =
                sender.state() == NSControlStateValueOn;
            self.settings_changed();
        }

        #[unsafe(method(loginChanged:))]
        fn login_changed(&self, sender: &NSButton) {
            let want = sender.state() == NSControlStateValueOn;
            let service = unsafe { SMAppService::mainAppService() };
            let result = unsafe {
                if want {
                    service.registerAndReturnError()
                } else {
                    service.unregisterAndReturnError()
                }
            };
            let ui = self.ui();
            match result {
                Ok(()) => ui.login_note.setHidden(true),
                Err(err) => {
                    ui.login_note.setStringValue(&NSString::from_str(&format!(
                        "Couldn’t change it: {}. Run AI Slope from its .app bundle.",
                        err.localizedDescription()
                    )));
                    ui.login_note.setHidden(false);
                }
            }
            self.sync_settings_controls();
            self.fit_popover();
        }

        #[unsafe(method(openSessions:))]
        fn open_sessions(&self, _sender: Option<&AnyObject>) {
            self.show_sessions_panel();
        }

        #[unsafe(method(toggleSession:))]
        fn toggle_session(&self, sender: &NSButton) {
            {
                let mut st = self.ivars().state.borrow_mut();
                let Some(id) = st.row_ids.get(sender.tag() as usize).cloned() else { return };
                if !st.expanded.remove(&id) {
                    st.expanded.insert(id);
                }
            }
            self.render_panel();
        }

        #[unsafe(method(sortSessions:))]
        fn sort_sessions(&self, sender: &NSButton) {
            let sort = Sort::from_tag(sender.tag());
            self.ivars().state.borrow_mut().sort = sort;
            self.render_panel();
        }

        #[unsafe(method(filterSessions:))]
        fn filter_sessions(&self, sender: &NSButton) {
            self.ivars().state.borrow_mut().session_filter = sender.tag().max(0) as usize;
            self.render_panel();
        }

        #[unsafe(method(stopProcesses:))]
        fn stop_processes(&self, sender: &NSButton) {
            let Some(req) = self
                .ivars()
                .state
                .borrow()
                .stop_requests
                .get(sender.tag() as usize)
                .cloned()
            else {
                return;
            };
            if !confirm_stop(self.mtm(), &req) {
                return;
            }
            let now = Instant::now();
            let mut sent = Vec::new();
            for p in &req.procs {
                if crate::claude::signal_process(p.pid, p.start_secs, libc::SIGTERM) {
                    sent.push((p.clone(), now));
                }
            }
            self.ivars().state.borrow_mut().pending_stops.extend(sent);
            self.scan_claude();
            self.render_panel();
        }

        #[unsafe(method(alertClose:))]
        fn alert_close(&self, _sender: Option<&AnyObject>) {
            let Some(snooze) = self.ivars().state.borrow().alerts.first().map(|a| a.snooze_key.clone()) else { return };
            self.perform_alert(crate::alerts::Action::Snooze(CLOSE_ALERT_SECS), &snooze, None);
        }

        #[unsafe(method(alertAction:))]
        fn alert_action(&self, sender: &NSButton) {
            let Some((act, snooze, cli)) = self.ivars().state.borrow().alerts.first().and_then(|a| {
                a.actions.get(sender.tag() as usize).map(|act| (act.clone(), a.snooze_key.clone(), a.cli_id.clone()))
            }) else {
                return;
            };
            self.perform_alert(act, &snooze, cli.as_deref());
        }

        #[unsafe(method(notifySession:))]
        fn notify_session(&self, sender: &NSButton) {
            {
                let mut st = self.ivars().state.borrow_mut();
                let Some(cli) = st.notify_ids.get(sender.tag() as usize).cloned() else { return };
                let Some(s) = st
                    .claude
                    .as_ref()
                    .and_then(|r| r.running.iter().find(|s| s.cli_id.as_deref() == Some(cli.as_str())))
                    .cloned()
                else {
                    return;
                };
                st.notices = notify::change(|n| n.notify_now(&s, notify::now_ms())).0;
            }
            self.render_panel();
        }

        #[unsafe(method(notifyAutoChanged:))]
        fn notify_auto_changed(&self, sender: &NSButton) {
            let on = sender.state() == NSControlStateValueOn;
            self.ivars().state.borrow_mut().notices = notify::change(|n| n.auto = on).0;
            self.render_panel();
        }

        #[unsafe(method(openStorage:))]
        fn open_storage(&self, _sender: Option<&AnyObject>) {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(STORAGE_URL)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
            unsafe { self.ui().popover.performClose(None); }
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl AppDelegate {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn ui(&self) -> &Ui {
        self.ivars().ui.get().expect("UI is built at launch")
    }

    fn target(&self) -> &AnyObject {
        self
    }

    // ------------------------------------------------------------ sampling

    fn schedule_timer(&self) {
        if let Some(old) = self.ivars().timer.borrow_mut().take() {
            old.invalidate();
        }
        let interval = self.ivars().state.borrow().settings.interval_secs;
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                interval,
                self.target(),
                sel!(tick:),
                None,
                true,
            )
        };
        timer.setTolerance(interval * 0.1);
        // Common modes keep the timer firing while the popover or a slider is being used.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        *self.ivars().timer.borrow_mut() = Some(timer);
    }

    /// Picks up the answer of a Claude Code mod set-up.
    fn finish_mod_setup(&self) {
        {
            let mut st = self.ivars().state.borrow_mut();
            let Some(rx) = st.mod_setup.as_ref() else { return };
            let answer = match rx.try_recv() {
                Ok(a) => a,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => Err("Set-up stopped unexpectedly.".into()),
            };
            st.mod_setup = None;
            st.mod_error = answer.err();
        }
        self.show_mod_status();
    }

    /// The Claude Code line in Settings: set up or not, and the button for it.
    fn show_mod_status(&self) {
        let ui = self.ui();
        let st = self.ivars().state.borrow();
        let busy = st.mod_setup.is_some();
        let installed = crate::claudemod::installed();
        let text = if busy {
            "Claude Code mod: setting up…".to_string()
        } else if let Some(e) = &st.mod_error {
            format!("Claude Code mod: not set up. {e}")
        } else if installed {
            "Claude Code mod: set up. New Claude sessions load it.".to_string()
        } else if crate::claudemod::claude_bin().is_none() {
            "Claude Code mod: Claude Code’s command line tool was not found.".to_string()
        } else {
            "Claude Code mod: not set up. Claude’s limit bars and notices need it.".to_string()
        };
        set_text(&ui.mod_status, &text);
        let can = !busy && crate::claudemod::bundled().is_some() && crate::claudemod::claude_bin().is_some();
        ui.mod_button.setHidden(!can);
        ui.mod_button.setTitle(&NSString::from_str(if installed { "Set up again" } else { "Set up…" }));
    }

    /// Finishes a "Delete what I shared" request once its answer is in.
    fn finish_forget(&self) {
        let answer = {
            let mut st = self.ivars().state.borrow_mut();
            let Some((_, rx)) = st.forgetting.as_ref() else { return };
            match rx.try_recv() {
                Ok(done) => st.forgetting.take().map(|(b, _)| (b, done)),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(_) => st.forgetting.take().map(|(b, _)| (b, false)),
            }
        };
        let Some((button, done)) = answer else { return };
        if done {
            // Deleting also stops sharing: a new id would be made on the next send otherwise.
            self.ivars().state.borrow_mut().settings.share_usage = false;
            self.settings_changed();
        }
        button.setTitle(&NSString::from_str(if done { "Deleted, and sharing is off" } else { "Couldn’t reach the site. Try again." }));
    }

    /// Debug aid: `DISKBAR_CLICK="x,y;x,y"` sends real mouse clicks to the
    /// popover, one per refresh, at points measured from its top-left corner.
    /// They go through the window's own hit-testing, as a person's would.
    /// Debug aid: with DISKBAR_ANIM_FRAMES="15,2.6" and DISKBAR_SNAPSHOT_DIR,
    /// once the page has settled, saves the popover as it draws in (frame-000.png
    /// on, 15 a second for 2.6 seconds), then quits.
    fn debug_frames(&self) {
        thread_local! {
            static TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        let Ok(spec) = std::env::var("DISKBAR_ANIM_FRAMES") else { return };
        if TICKS.with(|t| { t.set(t.get() + 1); t.get() }) < 3 {
            return;
        }
        let (fps, secs) = spec.split_once(',').and_then(|(a, b)| Some((a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?))).unwrap_or((15.0, 2.6));
        let ui = self.ui();
        for k in 0..=(fps * secs).round() as usize {
            crate::anim::hold(k as f64 / fps);
            crate::views::debug_snapshot(&ui.root, &format!("frame-{k:03}"));
        }
        std::process::exit(0);
    }

    fn debug_click(&self) {
        thread_local! {
            static LEFT: RefCell<Option<Vec<(f64, f64)>>> = const { RefCell::new(None) };
            static TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        let Ok(spec) = std::env::var("DISKBAR_CLICK") else { return };
        // The first refreshes pass while the popover opens and lays out.
        if TICKS.with(|t| { t.set(t.get() + 1); t.get() }) < 3 {
            return;
        }
        let next = LEFT.with(|l| {
            let mut l = l.borrow_mut();
            let list = l.get_or_insert_with(|| {
                spec.split(';')
                    .filter_map(|p| p.split_once(','))
                    .filter_map(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)))
                    .collect()
            });
            (!list.is_empty()).then(|| list.remove(0))
        });
        let Some((x, y)) = next else { return };
        // With DISKBAR_CLICK_WINDOW the points are in the sessions window instead.
        let panel_view = std::env::var_os("DISKBAR_CLICK_WINDOW")
            .and_then(|_| self.ivars().panel.get())
            .and_then(|p| p.window.contentView());
        let root: &NSView = match panel_view.as_deref() {
            Some(v) => v,
            None => &self.ui().root,
        };
        let Some(window) = root.window() else { return };
        let b = root.bounds();
        let in_root = objc2_foundation::NSPoint::new(x, if root.isFlipped() { y } else { b.size.height - y });
        let at = root.convertPoint_toView(in_root, None);
        let app = NSApplication::sharedApplication(self.mtm());
        for kind in [objc2_app_kit::NSEventType::LeftMouseDown, objc2_app_kit::NSEventType::LeftMouseUp] {
            let ev = objc2_app_kit::NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind,
                at,
                objc2_app_kit::NSEventModifierFlags::empty(),
                0.0,
                window.windowNumber(),
                None,
                0,
                1,
                1.0,
            );
            if let Some(ev) = ev {
                app.postEvent_atStart(&ev, false);
            }
        }
    }

    fn refresh(&self) {
        self.finish_forget();
        self.finish_mod_setup();
        self.debug_click();
        let snap = sampler::sample();
        {
            let mut st = self.ivars().state.borrow_mut();
            let shown = gb(shown_free(&snap, &st.settings));
            let now = Instant::now();
            st.history.push_back((now, shown));
            while st
                .history
                .front()
                .is_some_and(|(t, _)| now.duration_since(*t) > HISTORY)
            {
                st.history.pop_front();
            }
            st.last = Some(snap);
            st.cpu = st.cpu_sampler.as_mut().and_then(|c| c.sample());
            if let Some(r) = self.ivars().usage_shared.try_lock().ok().and_then(|mut s| s.take()) {
                st.usage = Some(r);
                st.alerts_at = None; // New readings: look at the alerts again now.
            }
            // These files are read when someone is looking or the alerts are
            // due, not on every tick.
            let alerts_due = st.alerts_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
            // The usage thread writes the record; re-read it now and then while it's shown.
            if st.usage_page == Some(Page::History) && st.ledger_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(120)) {
                st.ledger = crate::history::load();
                st.ledger_at = Some(Instant::now());
                // Debug aid: snapshot runs can show the Limits view with sample weeks.
                if std::env::var_os("DISKBAR_HISTORY_DEMO").is_some() {
                    st.ledger.limits = crate::history::demo_limits(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
                }
            }
            if alerts_due || self.watching() {
                st.claude_limits = limits::load();
                st.api = keys::load_usage();
            }
            if alerts_due {
                st.alerts_at = Some(Instant::now());
                let shown = check_alerts(&st);
                st.alerts = shown;
                st.gifts = crate::alerts::recent_gifts();
            }
        }
        self.update_status_item();
        self.check_pending_stops();
        // With DISKBAR_SHOW_POPOVER (a snapshot run) the pane counts as open even if
        // the menu bar icon is hidden and the popover couldn't appear.
        let pane_open = self.ui().popover.isShown() || std::env::var_os("DISKBAR_SHOW_POPOVER").is_some();
        // With DISKBAR_SHOW_SESSIONS (a snapshot run) the window counts as open even when covered.
        let panel_open = self.ivars().panel.get().is_some_and(|p| p.is_visible() || std::env::var_os("DISKBAR_SHOW_SESSIONS").is_some());
        let due = self
            .ivars()
            .state
            .borrow()
            .claude_at
            .is_none_or(|t| t.elapsed() >= CLAUDE_IDLE_SCAN);
        if pane_open || panel_open || due {
            self.scan_claude();
        }
        if pane_open {
            self.update_popover();
        }
        if panel_open {
            self.render_panel();
        }
    }

    /// After the grace period, offers to force-stop processes that ignored the quit request.
    fn check_pending_stops(&self) {
        let due: Vec<StopProc> = {
            let mut st = self.ivars().state.borrow_mut();
            let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut st.pending_stops)
                .into_iter()
                .partition(|(_, at)| at.elapsed() >= STOP_GRACE);
            st.pending_stops = waiting;
            due.into_iter().map(|(p, _)| p).collect()
        };
        let survivors: Vec<StopProc> = due
            .into_iter()
            .filter(|p| crate::claude::is_same_process(p.pid, p.start_secs))
            .collect();
        if survivors.is_empty() {
            return;
        }
        if confirm_force(self.mtm(), &survivors) {
            for p in &survivors {
                crate::claude::signal_process(p.pid, p.start_secs, libc::SIGKILL);
            }
        }
        self.scan_claude();
        self.render_panel();
    }

    /// Opens the popover, on `tab` if given.
    fn open_popover(&self, tab: Option<usize>) {
        let ui = self.ui();
        if let Some(t) = tab {
            {
                let mut st = self.ivars().state.borrow_mut();
                st.tab = t;
                st.usage_page = None;
            }
            self.show_tab();
        }
        if ui.popover.isShown() {
            if tab.is_some() {
                crate::anim::replay();
            }
            self.update_popover();
            if tab.is_some() {
                self.fade_rows();
            }
            return;
        }
        let Some(button) = ui.item.button(self.mtm()) else { return };
        crate::anim::replay();
        self.refresh();
        // Fill the pane before it appears (refresh only updates it while shown),
        // unless refresh just scanned: two scans milliseconds apart would
        // measure CPU over almost no time.
        let just_scanned = self.ivars().state.borrow().claude_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        if !just_scanned {
            self.scan_claude();
        }
        self.update_popover();
        self.fit_popover();
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        ui.popover.showRelativeToRect_ofView_preferredEdge(button.bounds(), &button, NSRectEdge::MinY);
        // Once on screen the layout is final: size it again.
        self.fit_popover();
        self.fade_rows();
        if !ui.alert_card.isHidden() {
            crate::anim::fade_in(&ui.alert_card, 0.05);
        }
    }

    /// The rows of the tab in view fade in one after another.
    fn fade_rows(&self) {
        let ui = self.ui();
        let tab = self.ivars().state.borrow().tab;
        if !ui.settings_box.isHidden() || !ui.about_box.isHidden() {
            return;
        }
        let rows: Vec<&NSView> = match tab {
            1 => ui.tool_rows.iter().map(|r| &**r.view).chain([&**ui.ai_alert_row]).collect(),
            2 => ui.mac_rows.iter().map(|r| &***r).collect(),
            _ => Vec::new(),
        };
        for (i, row) in rows.into_iter().filter(|r| !r.isHidden()).enumerate() {
            crate::anim::fade_in(row, 0.2 + i as f64 * 0.08);
        }
    }

    /// Does what an alert's button asks.
    fn perform_alert(&self, act: crate::alerts::Action, snooze_key: &str, cli: Option<&str>) {
        use crate::alerts::Action;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let session = |st: &State| {
            cli.and_then(|c| st.claude.as_ref()?.running.iter().find(|s| s.cli_id.as_deref() == Some(c)).cloned())
        };
        match act {
            Action::Snooze(secs) => {
                crate::alerts::snooze(snooze_key, secs, now);
                self.ivars().state.borrow_mut().alerts.retain(|a| a.snooze_key != snooze_key);
                self.update_status_item();
                self.update_popover();
            }
            Action::ShowSession => {
                {
                    let mut st = self.ivars().state.borrow_mut();
                    if let Some(s) = session(&st) {
                        st.expanded.insert(s.id.clone());
                    }
                }
                self.show_sessions_panel();
            }
            Action::TellSession => {
                let mut st = self.ivars().state.borrow_mut();
                if let Some(s) = session(&st) {
                    st.notices = notify::change(|n| n.notify_now(&s, notify::now_ms())).0;
                }
            }
            Action::SeeUsage => self.open_popover(Some(TAB_USAGE)),
            Action::FreeUpSpace => {
                if let Some(url) = NSURL::URLWithString(&NSString::from_str(STORAGE_URL)) {
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
            }
            Action::ShowSessions => self.show_sessions_panel(),
        }
    }

    fn show_sessions_panel(&self) {
        let mtm = self.mtm();
        if let Some(ui) = self.ivars().ui.get() {
            unsafe { ui.popover.performClose(None) };
        }
        let panel = self.ivars().panel.get_or_init(|| Panel::build(mtm, self.target()));
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        panel.window.makeKeyAndOrderFront(None);
        self.scan_claude();
        self.render_panel();
    }

    /// The popover or the sessions window is open.
    fn watching(&self) -> bool {
        self.ivars().ui.get().is_some_and(|ui| ui.popover.isShown())
            || std::env::var_os("DISKBAR_SHOW_POPOVER").is_some()
            || self.ivars().panel.get().is_some_and(|p| p.is_visible())
    }

    fn scan_claude(&self) {
        let watching = self.watching();
        let mut st = self.ivars().state.borrow_mut();
        if let Some(s) = st.scanner.as_mut() {
            s.watched = watching;
        }
        if let Some(report) = st.scanner.as_mut().map(|s| s.scan()) {
            // Decide who should be told what; the mod and the tools' hooks deliver the queue.
            st.notices = notify::change(|n| n.plan(&report, notify::now_ms())).0;
            st.claude = Some(report);
            st.claude_at = Some(Instant::now());
        }
    }

    fn render_panel(&self) {
        let Some(panel) = self.ivars().panel.get() else { return };
        // Rebuilding the rows under a pressed mouse button would lose the click.
        if objc2_app_kit::NSEvent::pressedMouseButtons() != 0 {
            return;
        }
        let rendered = {
            let mut st = self.ivars().state.borrow_mut();
            let Some(report) = st.claude.as_ref() else { return };
            // The same figures as last time draw the same rows: skip the rebuild.
            let sig = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                format!("{report:?}").hash(&mut h);
                serde_json::to_vec(&st.notices).unwrap_or_default().hash(&mut h);
                let mut open: Vec<&String> = st.expanded.iter().collect();
                open.sort();
                (open, st.sort as usize, st.session_filter, notify::now_ms() / 60_000).hash(&mut h);
                h.finish()
            };
            if st.panel_sig == Some(sig) {
                return;
            }
            st.panel_sig = Some(sig);
            let st = &*st;
            let Some(report) = st.claude.as_ref() else { return };
            panel.render(report, &st.notices, st.sort, st.session_filter, &st.expanded, self.target())
        };
        let mut st = self.ivars().state.borrow_mut();
        st.row_ids = rendered.ids;
        st.stop_requests = rendered.stops;
        st.notify_ids = rendered.notifies;
        drop(st);
        if let Some(view) = panel.window.contentView() {
            crate::views::debug_snapshot(&view, "panel");
        }
        // The whole list, scrolled-off rows included.
        crate::views::debug_snapshot(&panel.rows, "panel-rows");
    }

    /// A changed alert setting: saved, and the alerts looked at again now.
    fn alerts_changed(&self) {
        {
            let mut st = self.ivars().state.borrow_mut();
            let shown = check_alerts(&st);
            st.alerts = shown;
        }
        self.settings_changed();
    }

    fn settings_changed(&self) {
        self.ivars().state.borrow().settings.save();
        self.sync_settings_controls();
        self.update_status_item();
        self.update_popover();
    }

    // ------------------------------------------------------------ status item

    fn update_status_item(&self) {
        let st = self.ivars().state.borrow();
        let Some(snap) = st.last else { return };
        let Some(button) = self.ui().item.button(self.mtm()) else { return };

        let free = gb(shown_free(&snap, &st.settings));
        let level = st.settings.level(free);
        let color = level_color(level);

        // Disk part in the status color; extras in the normal menu bar text color.
        let mut disk = format!(" {}", short_gb(free));
        if level == Level::Critical {
            disk.push_str(" !");
        }
        let mut extra = String::new();
        if st.settings.show_swap {
            extra.push_str(&format!("  ·  {:.1}G swap", gib(snap.swap_used)));
        }
        if st.settings.show_cpu {
            if let Some(cpu) = &st.cpu {
                extra.push_str(&format!(
                    "  ·  CPU {:.0}% ({}/{})",
                    cpu.total,
                    cpu.active,
                    cpu.per_core.len()
                ));
            }
        }
        if st.settings.show_ram {
            extra.push_str(&format!(
                "  ·  RAM {:.0}/{:.0}G",
                gib(snap.mem.used()),
                gib(snap.mem.total)
            ));
        }

        let font = NSFont::monospacedDigitSystemFontOfSize_weight(13.0, weight_medium());
        let title = NSMutableAttributedString::new();
        title.appendAttributedString(&attributed(&disk, &color, &font));
        if !extra.is_empty() {
            title.appendAttributedString(&attributed(&extra, &NSColor::labelColor(), &font));
        }
        // The tightest plan limit, once it passes 70%.
        let (limit_text, limit_tip) = tightest_limit(&st);
        if let Some((text, pct)) = limit_text {
            title.appendAttributedString(&attributed(&text, &limit_color(pct), &font));
        }
        // The menu bar is redrawn only when what it shows changed.
        let dot = !st.alerts.is_empty();
        let shown_text = if st.settings.menu_bar == MenuBar::Icon { String::new() } else { title.string().to_string() };
        let key = format!("{:?}|{shown_text}|{dot}|{level:?}", st.settings.menu_bar);
        let changed = STATUS_KEY.with(|k| {
            let mut k = k.borrow_mut();
            let c = *k != key;
            *k = key;
            c
        });
        if changed {
        match st.settings.menu_bar {
            MenuBar::Icon => {
                // The icon alone, always: the figures are in the menu.
                button.setAttributedTitle(&NSMutableAttributedString::new());
                button.setImage(Some(&crate::icons::menu_bar_symbol(!st.alerts.is_empty())));
                button.setImagePosition(NSCellImagePosition::ImageOnly);
            }
            MenuBar::IconAndNumbers => {
                button.setAttributedTitle(&title);
                button.setImage(Some(&crate::icons::menu_bar_symbol(!st.alerts.is_empty())));
                button.setImagePosition(NSCellImagePosition::ImageLeft);
            }
            MenuBar::Numbers => {
                button.setAttributedTitle(&title);
                button.setImage(None);
                button.setImagePosition(NSCellImagePosition::NoImage);
            }
        }
        }
        let mut tip = format!(
            "Disk: {} free\nRAM: {} used of {}, {} free\nSwap: {} used",
            fmt_gb(shown_free(&snap, &st.settings)),
            fmt_mem(snap.mem.used()),
            fmt_mem(snap.mem.total),
            fmt_mem(snap.mem.free),
            fmt_mem(snap.swap_used)
        );
        if let Some(cpu) = &st.cpu {
            tip.push_str(&format!(
                "\nCPU: {:.0}%, {} of {} cores active",
                cpu.total,
                cpu.active,
                cpu.per_core.len()
            ));
        }
        tip.push_str(&limit_tip);
        let tip_changed = STATUS_TIP.with(|k| {
            let mut k = k.borrow_mut();
            let c = *k != tip;
            if c {
                *k = tip.clone();
            }
            c
        });
        if tip_changed {
            button.setToolTip(Some(&NSString::from_str(&tip)));
        }
    }

    // ------------------------------------------------------------ popover

    fn update_popover(&self) {
        let st = self.ivars().state.borrow();
        let Some(snap) = st.last else { return };
        let ui = self.ui();
        let s = &st.settings;
        let mut needs_fit = false;

        let free_bytes = shown_free(&snap, s);
        let level = s.level(gb(free_bytes));
        let color = level_color(level);

        let (badge, badge_color) = match level {
            Level::Ok => ("Healthy", NSColor::systemGreenColor()),
            Level::Warning => ("Low space", NSColor::systemBlueColor()),
            Level::Critical => ("Critically low", NSColor::systemRedColor()),
        };
        set_text(&ui.badge, badge);
        ui.badge.setTextColor(Some(&badge_color));

        crate::anim::count(&ui.big, &fmt_gb(free_bytes), 0.0, 1.0, crate::anim::Curve::Out);
        let (sub, sub_color) = match level {
            Level::Ok => ("free on your disk".to_string(), NSColor::secondaryLabelColor()),
            Level::Warning => ("free on your disk · running low".to_string(), NSColor::systemOrangeColor()),
            Level::Critical => ("free on your disk · critically low".to_string(), NSColor::systemRedColor()),
        };
        set_text(&ui.big_sub, &sub);
        ui.big_sub.setTextColor(Some(&sub_color));
        // A calm gray bar while there's room; the warning colors once there isn't.
        let color = if level == Level::Ok { NSColor::secondaryLabelColor() } else { color };

        let total = snap.total.max(1) as f64;
        let (purge_frac, used_frac) = (snap.purgeable() as f64 / total, snap.used() as f64 / total);
        ui.disk_bar.set_segments(vec![
            (used_frac - purge_frac.min(used_frac), color.clone()),
            (purge_frac.min(used_frac), color.colorWithAlphaComponent(0.4)),
        ]);
        set_text(&ui.used, &fmt_gb(snap.used()));
        set_text(&ui.free, &fmt_gb(snap.free));
        set_text(&ui.purgeable, &fmt_gb(snap.purgeable()));

        set_text(
            &ui.swap_used,
            &format!("{} of {}", fmt_mem(snap.swap_used), fmt_mem(snap.swap_total)),
        );
        let swap_frac = if snap.swap_total == 0 {
            0.0
        } else {
            snap.swap_used as f64 / snap.swap_total as f64
        };
        ui.swap_bar
            .set_segments(vec![(swap_frac, NSColor::systemOrangeColor())]);
        set_text(
            &ui.swap_files,
            &format!(
                "{} {} · {}",
                snap.swap_files,
                if snap.swap_files == 1 { "file" } else { "files" },
                fmt_mem(snap.swap_files_bytes)
            ),
        );
        set_text(&ui.pressure, snap.pressure.label());
        let pressure_color = match snap.pressure {
            sampler::Pressure::Warning => NSColor::systemOrangeColor(),
            sampler::Pressure::Critical => NSColor::systemRedColor(),
            _ => NSColor::labelColor(),
        };
        ui.pressure.setTextColor(Some(&pressure_color));

        // Memory.
        let m = snap.mem;
        set_text(
            &ui.mem_used,
            &format!("{} of {} used", fmt_mem(m.used()), fmt_mem(m.total)),
        );
        let mt = m.total.max(1) as f64;
        let teal = NSColor::systemTealColor();
        ui.mem_bar.set_segments(vec![
            (m.app as f64 / mt, teal.clone()),
            (m.wired as f64 / mt, NSColor::systemIndigoColor()),
            (m.compressed as f64 / mt, NSColor::systemPinkColor()),
            (m.cached as f64 / mt, teal.colorWithAlphaComponent(0.35)),
        ]);
        set_text(&ui.mem_free, &fmt_mem(m.free));
        set_text(&ui.mem_avail, &fmt_mem(m.available()));
        set_text(
            &ui.mem_breakdown,
            &format!(
                "App {}  ·  Wired {}  ·  Compressed {}  ·  Cache {} GB",
                short1(m.app).trim_end_matches('G'),
                short1(m.wired).trim_end_matches('G'),
                short1(m.compressed).trim_end_matches('G'),
                short1(m.cached).trim_end_matches('G')
            ),
        );

        // System tab: three plain-words lines.
        set_text(&ui.disk_line, &format!("{} of {} used", fmt_gb(snap.used()), fmt_gb(snap.total)));
        let avail = m.available() as f64 / mt;
        let (word, tone) = match snap.pressure {
            sampler::Pressure::Critical => ("Very full", Mood::Bad),
            sampler::Pressure::Warning => ("Tight", Mood::Warn),
            _ if avail > 0.25 => ("Plenty free", Mood::Good),
            _ => ("Fine", Mood::Good),
        };
        set_status(&ui.mem_status, &format!("{word} · {} available", fmt_mem(m.available())), tone);
        if let Some(cpu) = &st.cpu {
            let per_core = cpu.total / cpu.per_core.len().max(1) as f64;
            let (word, tone) = match per_core {
                p if p < 15.0 => ("Mostly idle", Mood::Good),
                p if p < 50.0 => ("Busy", Mood::Good),
                p if p < 85.0 => ("Very busy", Mood::Warn),
                _ => ("Maxed out", Mood::Bad),
            };
            set_status(&ui.cpu_status, word, tone);
        }
        let (swap_text, tone) = match snap.swap_used {
            0 => ("Not used".to_string(), Mood::Good),
            b if b > 4 << 30 => (format!("{} on disk", fmt_mem(b)), Mood::Warn),
            b => (format!("{} on disk", fmt_mem(b)), Mood::Good),
        };
        set_status(&ui.swap_status, &swap_text, tone);

        // Sessions tab: memory per AI tool.
        if let Some(r) = &st.claude {
            let families = r.families();
            let claude_mem = r.total_footprint();
            let mut uses: Vec<(&str, u64, String)> = vec![(
                "Claude",
                claude_mem,
                format!("{} open · {}", r.running.iter().filter(|s| s.root_pid.is_some()).count(), fmt_mem(claude_mem)),
            )];
            for f in &families {
                let what = if f.chats.is_empty() {
                    format!("{} open", f.sessions.len())
                } else {
                    format!("{} chats", f.chats.len())
                };
                uses.push((f.name, f.footprint(), format!("{what} · {}", fmt_mem(f.footprint()))));
            }
            let total: u64 = uses.iter().map(|u| u.1).sum();
            crate::anim::count(&ui.ai_big, &fmt_mem(total), 0.0, 1.0, crate::anim::Curve::Out);
            set_text(
                &ui.ai_sub,
                &format!("memory used by AI tools · {:.0}% of your RAM", total as f64 / mt * 100.0),
            );
            ui.ai_bar.set_segments(
                uses.iter()
                    .map(|(name, bytes, _)| (*bytes as f64 / mt, tool_color(name)))
                    .collect(),
            );
            for (name, row) in TOOLS.iter().zip(&ui.tool_rows) {
                let u = uses.iter().find(|u| u.0 == *name);
                if row.view.isHidden() != u.is_none() {
                    row.view.setHidden(u.is_none());
                    needs_fit = true;
                }
                if let Some(u) = u {
                    set_text(&row.value, &u.2);
                }
            }

            let detached: Vec<_> = r
                .running
                .iter()
                .flat_map(|s| s.procs.iter())
                .filter(|p| p.detached)
                .collect();
            let det_mem: u64 = detached.iter().map(|p| p.footprint).sum();
            let det_cpu: f64 = detached.iter().map(|p| p.cpu).sum();
            let left: usize = r.running.iter().filter(|s| s.ended_with_leftovers()).map(|s| s.procs.len()).sum();
            let alert = if left > 0 {
                format!("{left} left by ended sessions")
            } else if det_mem > 500 << 20 || det_cpu > 50.0 {
                format!("{} left running · {}", detached.len(), fmt_mem(det_mem))
            } else {
                String::new()
            };
            set_text(&ui.ai_alert, &alert);
            if ui.ai_alert_row.isHidden() != alert.is_empty() {
                ui.ai_alert_row.setHidden(alert.is_empty());
                needs_fit = true;
            }
        }

        // CPU.
        if let Some(cpu) = &st.cpu {
            set_text(&ui.cpu_total, &format!("{:.0}%", cpu.total));
            ui.cpu_bar
                .set_segments(vec![(cpu.total / 100.0, NSColor::systemPurpleColor())]);
            let mut active = format!(
                "{} of {} cores active (above {:.0}%)",
                cpu.active,
                cpu.per_core.len(),
                ACTIVE_THRESHOLD
            );
            if cpu.p_cores + cpu.e_cores == cpu.per_core.len() && cpu.e_cores > 0 {
                active.push_str(&format!("  ·  {}P + {}E", cpu.p_cores, cpu.e_cores));
            }
            set_text(&ui.cpu_active, &active);
            ui.cores.set_cores(
                cpu.per_core
                    .iter()
                    .map(|&u| (u, u > ACTIVE_THRESHOLD))
                    .collect(),
            );
        }

        let points: Vec<f64> = st.history.iter().map(|(_, v)| *v).collect();
        if let (Some(lo), Some(hi)) = (
            points.iter().copied().reduce(f64::min),
            points.iter().copied().reduce(f64::max),
        ) {
            set_text(&ui.history_range, &format!("{lo:.1}–{hi:.1} GB"));
        }
        ui.spark.set_points(points, color);
        if st.tab == TAB_USAGE {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            // Debug aid: snapshot runs can pick the History view and range.
            let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<usize>().ok());
            let view = env("DISKBAR_HISTORY_VIEW").unwrap_or(st.settings.history_view);
            let range = env("DISKBAR_HISTORY_RANGE").unwrap_or(st.settings.history_range);
            let history = Some((&st.ledger, view, range));
            // Debug aid: snapshot runs can open a detail pane by its title.
            let env_pane = std::env::var("DISKBAR_DETAIL_PANE").ok();
            let open_pane = env_pane.as_deref().or(st.detail_pane.as_deref());
            usage_ui::render(&ui.usage, st.usage_page, st.usage.as_ref(), &st.claude_limits, &st.api, history, open_pane, now, self.target());
            needs_fit = true;
        }
        // Free resets: what Antigravity banked for you, and resets noticed lately.
        if st.tab == TAB_USAGE {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let mut lines = Vec::new();
            let banked = st.usage.as_ref().and_then(|u| u.antigravity_quota.as_ref()).map(|q| q.banked.clone()).unwrap_or_default();
            for b in &banked {
                let mut l = format!("Antigravity: {}", b.label);
                if b.remaining > 1 {
                    l.push_str(&format!(" × {}", b.remaining));
                }
                l.push_str(if b.claimable { " · ready to use in Antigravity" } else { "" });
                if let Some(w) = &b.why_not {
                    l.push_str(&format!(" · {w}"));
                }
                if b.expires_at > now {
                    l.push_str(&format!(" · expires {}", crate::alerts::day(now, b.expires_at)));
                }
                lines.push(l);
            }
            for g in st.gifts.iter().filter(|g| now.saturating_sub(g.at) <= 7 * 86_400 && g.key.starts_with("early:")) {
                lines.push(format!("{} · {}", g.title.trim_start_matches("Your "), crate::alerts::day(now, g.at)));
            }
            if lines.is_empty() {
                lines.push("None right now. AI Slope tells you when you get one.".into());
            }
            set_text(&ui.resets_text, &lines.join("\n"));
        }

        // The alert card: the most urgent alert and what can be done about it.
        let first = st.alerts.first();
        let no_card = first.is_none() || !ui.settings_box.isHidden() || !ui.about_box.isHidden();
        if ui.alert_card.isHidden() != no_card {
            ui.alert_card.setHidden(no_card);
            needs_fit = true;
        }
        let card_key = first.map(|a| format!("{}|{}|{}", a.key, a.title, a.body)).unwrap_or_default();
        let card_changed = CARD_KEY.with(|k| {
            let mut k = k.borrow_mut();
            let c = *k != card_key;
            *k = card_key;
            c
        });
        // Rebuilt only when the alert changed: a button replaced mid-click
        // would lose the click.
        if let Some(a) = first.filter(|_| card_changed) {
            if ui.popover.isShown() {
                crate::anim::fade_in(&ui.alert_card, 0.0);
            }
            let (symbol, tint) = alert_mark(a.kind);
            ui.alert_icon.setImage(mark_image(symbol, &tint).as_deref());
            set_text(&ui.alert_title, &a.title);
            set_text(&ui.alert_body, &a.body);
            for v in ui.alert_actions.arrangedSubviews().iter() {
                v.removeFromSuperview();
            }
            for (i, act) in a.actions.iter().enumerate() {
                let title = match act {
                    crate::alerts::Action::Snooze(s) if *s >= 86_400 => "Tomorrow",
                    crate::alerts::Action::Snooze(_) => "Snooze 1 hour",
                    crate::alerts::Action::TellSession => "Tell session",
                    other => other.title(),
                };
                let b = link_button(self.mtm(), title, self.target(), sel!(alertAction:));
                b.setTag(i as isize);
                if i == 0 {
                    b.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, weight_semibold())));
                }
                ui.alert_actions.addArrangedSubview(&b);
            }
            needs_fit = true;
        }
        if needs_fit {
            self.fit_popover();
        }
        let shot = ["pane-usage", "pane-sessions", "pane"][st.tab.min(2)];
        crate::views::debug_snapshot(&ui.root, shot);
        self.debug_frames();
    }

    /// Shows the current tab's box and hides the others.
    fn show_tab(&self) {
        let tab = self.ivars().state.borrow().tab;
        let ui = self.ui();
        // Settings and About are pages of their own: they take the tab's place.
        let settings = !ui.settings_box.isHidden();
        let about = !ui.about_box.isHidden();
        let page = settings || about;
        ui.tabs.setSelectedSegment(if page { -1 } else { tab as isize });
        for (i, b) in ui.tab_boxes.iter().enumerate() {
            b.setHidden(page || i != tab);
        }
        let tint = |on: bool| if on { NSColor::controlAccentColor() } else { NSColor::secondaryLabelColor() };
        ui.settings_btn.setContentTintColor(Some(&tint(settings)));
        ui.about_btn.setContentTintColor(Some(&tint(about)));
    }

    /// Opens Settings or About in place of the current tab, or goes back to it.
    fn show_page(&self, page: Option<Extra>) {
        let ui = self.ui();
        ui.settings_box.setHidden(page != Some(Extra::Settings));
        ui.about_box.setHidden(page != Some(Extra::About));
        self.show_tab();
        self.update_popover();
        self.fit_popover();
    }

    /// Sizes the popover to its content: always the full width (content plus
    /// its side margins), and as tall as the current tab needs.
    fn fit_popover(&self) {
        let ui = self.ui();
        ui.root.layoutSubtreeIfNeeded();
        let h = ui.root.fittingSize().height;
        ui.popover.setContentSize(objc2_foundation::NSSize::new(POPOVER_W, h));
    }

    fn sync_settings_controls(&self) {
        let st = self.ivars().state.borrow();
        let s = &st.settings;
        let ui = self.ui();
        ui.warn_slider.setDoubleValue(s.warn_gb);
        set_text(&ui.warn_value, &format!("{:.0} GB", s.warn_gb));
        ui.crit_slider.setDoubleValue(s.crit_gb);
        let mb = MenuBar::ALL.iter().position(|m| *m == s.menu_bar).unwrap_or(0);
        ui.menu_bar_popup.selectItemAtIndex(mb as isize);
        let a = &s.alerts;
        let pick = |list: &[f64], v: f64| list.iter().position(|x| (*x - v).abs() < 1e-6).unwrap_or(1) as isize;
        let values = [
            pick(&AlertSettings::DISK_GB, a.disk_gb),
            pick(&AlertSettings::MEMORY_GB, a.memory_gb),
            pick(&AlertSettings::PLAN_LEFT, a.plan_left_pct),
            pick(&AlertSettings::SESSION_PCT, a.session_pct_per_hour),
            pick(&AlertSettings::UNUSED_LAST, a.unused_last_pct),
            pick(&AlertSettings::UNUSED_MIN, a.unused_min_pct),
            pick(&AlertSettings::UNUSED_USED, a.unused_used_pct),
        ];
        // The unused-quota choices only matter while its reminder is on.
        for p in ui.alert_popups.iter().skip(4) {
            p.setEnabled(a.unused);
        }
        for (p, v) in ui.alert_popups.iter().zip(values) {
            p.selectItemAtIndex(v);
        }
        for (c, on) in ui.alert_checks.iter().zip([a.notifications, a.runs_out, a.quiet_hours, a.unused]) {
            c.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        }
        set_text(&ui.crit_value, &format!("{:.0} GB", s.crit_gb));
        let enabled = unsafe { SMAppService::mainAppService().status() } == SMAppServiceStatus::Enabled;
        ui.share_check.setState(if s.share_usage { NSControlStateValueOn } else { NSControlStateValueOff });
        ui.login_check.setState(if enabled {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.show_mod_status();
    }

    // ------------------------------------------------------------ building

    fn build_ui(&self, mtm: MainThreadMarker) -> Ui {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        // Keeps the position the user ⌘-drags the item to across launches.
        item.setAutosaveName(Some(&NSString::from_str("DiskBarStatusItem")));
        if let Some(button) = item.button(mtm) {
            unsafe {
                button.setTarget(Some(self.target()));
                button.setAction(Some(sel!(togglePopover:)));
            }
            button.setTitle(&NSString::from_str(" …"));
        }

        let primary = NSColor::labelColor();
        let secondary = NSColor::secondaryLabelColor();

        // Header: volume name + status badge.
        let name = label(mtm, &sampler::volume_name(), 14.0, &primary, weight_semibold());
        let badge = label(mtm, "", 12.0, &secondary, weight_medium());
        let header = spread_row(mtm, &name, &badge);

        // Big free-space number.
        let big = label(mtm, "–", 30.0, &primary, weight_semibold());
        let big_sub = label(mtm, "", 12.0, &secondary, weight_regular());
        let big_row = vstack(mtm, &[&big, &big_sub], 0.0);

        let disk_bar = BarView::new(mtm, CONTENT_W, 6.0);
        let (used_row, used) = value_row(mtm, "Used");
        let (free_row, free) = value_row(mtm, "Free right now");
        let (purge_row, purgeable) = value_row(mtm, "Purgeable");

        let mem_title = section_title(mtm, "Memory");
        let mem_used = label(mtm, "", 12.0, &primary, weight_medium());
        mem_used.setFont(Some(&mono_font(12.0)));
        let mem_header = spread_row(mtm, &mem_title, &mem_used);
        let mem_bar = BarView::new(mtm, CONTENT_W, 8.0);
        let mem_breakdown = label(mtm, "", 11.0, &secondary, weight_regular());
        let (mem_free_row, mem_free) = value_row(mtm, "Free right now");
        let (mem_avail_row, mem_avail) = value_row(mtm, "Available (incl. cache)");
        let (pressure_row, pressure) = value_row(mtm, "Memory pressure");

        let swap_title = section_title(mtm, "Swap");
        let (swap_row, swap_used) = value_row(mtm, "Swap used");
        let swap_bar = BarView::new(mtm, CONTENT_W, 8.0);
        let (files_row, swap_files) = value_row(mtm, "Swap files on disk");

        let cpu_title = section_title(mtm, "CPU");
        let cpu_total = label(mtm, "–", 12.0, &primary, weight_medium());
        cpu_total.setFont(Some(&mono_font(12.0)));
        let cpu_header = spread_row(mtm, &cpu_title, &cpu_total);
        let cpu_bar = BarView::new(mtm, CONTENT_W, 8.0);
        let cores = CoresView::new(mtm, CONTENT_W, 26.0);
        let cpu_active = label(mtm, "", 11.0, &secondary, weight_regular());

        // Sessions tab: memory per AI tool, each with its own app icon.
        let ai_big = label(mtm, "…", 30.0, &primary, weight_semibold());
        let ai_sub = label(mtm, "", 12.0, &secondary, weight_regular());
        let ai_bar = BarView::new(mtm, CONTENT_W, 6.0);
        let tool_rows: Vec<ToolRow> = TOOLS
            .iter()
            .map(|name| {
                let icon = crate::icons::view(mtm, name, 22.0);
                let title = label(mtm, name, 13.0, &primary, weight_regular());
                let left = hstack(mtm, &[&*icon as &NSView, &title], 9.0);
                left.setAlignment(NSLayoutAttribute::CenterY);
                left.setHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
                let value = label(mtm, "", 12.0, &secondary, weight_regular());
                let line = spread_row(mtm, &left, &value);
                line.setAlignment(NSLayoutAttribute::CenterY);
                let view = BoxView::wrap(mtm, &line, BoxStyle::Line, (9.0, 0.0, 9.0, 0.0));
                view.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
                view.setHidden(*name != "Claude");
                ToolRow { view, value }
            })
            .collect();
        let ai_alert = label(mtm, "", 12.0, &NSColor::labelColor(), weight_regular());
        ai_alert.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
        let review_btn = link_button(mtm, "Review", self.target(), sel!(openSessions:));
        review_btn.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, weight_semibold())));
        let ai_alert_icon = NSImageView::new(mtm);
        ai_alert_icon.setImage(mark_image("exclamationmark.triangle.fill", &NSColor::systemOrangeColor()).as_deref());
        let ai_alert_left = hstack(mtm, &[&*ai_alert_icon as &NSView, &ai_alert], 7.0);
        ai_alert_left.setAlignment(NSLayoutAttribute::CenterY);
        let alert_line = spread_row(mtm, &ai_alert_left, &review_btn);
        let ai_alert_row = BoxView::wrap(mtm, &alert_line, BoxStyle::Notice, (8.0, 10.0, 8.0, 10.0));
        ai_alert_row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        ai_alert_row.setHidden(true);
        let sessions_btn = self.button(mtm, "Open sessions", "list.bullet.rectangle", sel!(openSessions:));
        sessions_btn.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        sessions_btn.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);

        // System tab: plain-words lines; the figures sit under Details.
        let disk_line = label(mtm, "", 12.0, &secondary, weight_regular());
        let (mem_status_row, mem_status) = status_row(mtm, "Memory", "memorychip");
        let (cpu_status_row, cpu_status) = status_row(mtm, "Processor", "waveform.path.ecg");
        let (swap_status_row, swap_status) = status_row(mtm, "Swap", "arrow.left.arrow.right");
        let free_up_btn = self.button(mtm, "Free up space", "externaldrive", sel!(openStorage:));
        free_up_btn.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        let details_btn = link_button(mtm, "Show details", self.target(), sel!(toggleDetails:));
        let sys_actions = hstack(mtm, &[&free_up_btn, &details_btn], 10.0);
        sys_actions.setAlignment(NSLayoutAttribute::CenterY);
        sys_actions.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);

        let hist_title = section_title(mtm, "Free disk, last 60 minutes");
        let history_range = label(mtm, "", 12.0, &secondary, weight_regular());
        let hist_header = spread_row(mtm, &hist_title, &history_range);
        let spark = SparkView::new(mtm, CONTENT_W, 40.0);

        // Settings (hidden until the gear is clicked).
        let (warn_row, warn_slider, warn_value) =
            self.slider_row(mtm, "Blue below", 5.0, 300.0, sel!(warnChanged:));
        let (crit_row, crit_slider, crit_value) =
            self.slider_row(mtm, "Red below", 1.0, 150.0, sel!(critChanged:));

        let interval = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::ZERO,
            false,
        );
        for secs in INTERVALS {
            let title = if secs == 1.0 {
                "Every second".to_string()
            } else {
                format!("Every {secs:.0} seconds")
            };
            interval.addItemWithTitle(&NSString::from_str(&title));
        }
        let current = self.ivars().state.borrow().settings.interval_secs;
        let idx = INTERVALS.iter().position(|&s| s == current).unwrap_or(1);
        interval.selectItemAtIndex(idx as isize);
        unsafe {
            interval.setTarget(Some(self.target()));
            interval.setAction(Some(sel!(intervalChanged:)));
        }
        let interval_label = label(mtm, "Refresh", 13.0, &secondary, weight_regular());
        let interval_row = spread_row(mtm, &interval_label, &interval);

        // What the menu bar shows: the app icon unless chosen otherwise.
        let menu_bar_popup = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
        for m in MenuBar::ALL {
            menu_bar_popup.addItemWithTitle(&NSString::from_str(m.title()));
        }
        unsafe {
            menu_bar_popup.setTarget(Some(self.target()));
            menu_bar_popup.setAction(Some(sel!(menuBarChanged:)));
        }
        let menu_bar_label = label(mtm, "Menu bar shows", 13.0, &secondary, weight_regular());
        let menu_bar_row = spread_row(mtm, &menu_bar_label, &menu_bar_popup);
        menu_bar_row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);

        let settings = self.ivars().state.borrow().settings.clone();
        let purge_check = self.checkbox(
            mtm,
            "Count purgeable space as free",
            settings.count_purgeable,
            sel!(purgeableChanged:),
        );
        let swap_check =
            self.checkbox(mtm, "Show swap in menu bar", settings.show_swap, sel!(showSwapChanged:));
        let cpu_check =
            self.checkbox(mtm, "Show CPU in menu bar", settings.show_cpu, sel!(showCpuChanged:));
        let ram_check =
            self.checkbox(mtm, "Show RAM in menu bar", settings.show_ram, sel!(showRamChanged:));
        let login_check = self.checkbox(mtm, "Launch at login", false, sel!(loginChanged:));
        let login_note = label(mtm, "", 11.0, &NSColor::systemRedColor(), weight_regular());
        login_note.setPreferredMaxLayoutWidth(CONTENT_W);
        login_note.setHidden(true);

        // Alerts: when to be told, and how.
        let alerts_title = section_title(mtm, "Alerts");
        let alerts_note = wrapping(mtm, 11.0, &secondary);
        alerts_note.setPreferredMaxLayoutWidth(CONTENT_W);
        set_text(&alerts_note, "AI Slope tells you once, then waits until things change.");
        let choices: [(&str, Vec<String>); 7] = [
            ("Disk space below", AlertSettings::DISK_GB.iter().map(|v| format!("{v:.0} GB")).collect()),
            ("Available memory below", AlertSettings::MEMORY_GB.iter().map(|v| format!("{v:.0} GB")).collect()),
            ("Plan left below", AlertSettings::PLAN_LEFT.iter().map(|v| format!("{v:.0}%")).collect()),
            ("One session uses over", AlertSettings::SESSION_PCT.iter().map(|v| format!("{v:.0}%/hour")).collect()),
            ("In a limit’s last", AlertSettings::UNUSED_LAST.iter().map(|v| format!("{v:.0}% of its time")).collect()),
            ("If I’d leave over", AlertSettings::UNUSED_MIN.iter().map(|v| format!("{v:.0}% unused")).collect()),
            ("If I’ve used over", AlertSettings::UNUSED_USED.iter().map(|v| if *v == 0.0 { "Anything".to_string() } else { format!("{v:.0}% so far") }).collect()),
        ];
        let mut alert_popups = Vec::new();
        let mut alert_rows: Vec<Retained<NSStackView>> = Vec::new();
        for (i, (title, items)) in choices.iter().enumerate() {
            let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
            for it in items {
                p.addItemWithTitle(&NSString::from_str(it));
            }
            p.setTag(i as isize);
            unsafe {
                p.setTarget(Some(self.target()));
                p.setAction(Some(sel!(alertPopupChanged:)));
            }
            let l = label(mtm, title, 13.0, &secondary, weight_regular());
            let row = spread_row(mtm, &l, &p);
            row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            alert_rows.push(row);
            alert_popups.push(p);
        }
        let alert_checks: Vec<Retained<NSButton>> = [
            "Send notifications",
            "Warn if a limit runs out early",
            "Quiet hours (22:00 to 08:00)",
            "Remind me of a limit I won’t use up",
        ]
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let b = self.checkbox(mtm, t, false, sel!(alertCheckChanged:));
            b.setTag(i as isize);
            b
        })
        .collect();

        // Settings: the everyday ones shown directly, the rest in panes that
        // open one at a time.
        let settings_title = section_title(mtm, "Settings");
        // alert_rows: disk, memory, plan, session. alert_checks: notifications, runs out early, quiet hours.
        let ai_when = label(mtm, "Alert me when", 11.0, &secondary, weight_regular());
        let sys_when = label(mtm, "Alert me when", 11.0, &secondary, weight_regular());
        let share_check = self.checkbox(mtm, "Share my daily totals anonymously", false, sel!(shareChanged:));
        let share_note = wrapping(mtm, 11.0, &secondary);
        share_note.setPreferredMaxLayoutWidth(CONTENT_W);
        set_text(&share_note, "Tokens per day and model, for the public averages. No project names, prompts, costs or account details.");
        let share_info = link_button(mtm, "What is sent", self.target(), sel!(shareInfo:));
        let share_forget = link_button(mtm, "Delete what I shared", self.target(), sel!(shareForget:));
        let share_links = hstack(mtm, &[&share_info, &share_forget], 14.0);
        let mod_status = wrapping(mtm, 11.0, &secondary);
        mod_status.setPreferredMaxLayoutWidth(CONTENT_W);
        let mod_button = link_button(mtm, "Set up…", self.target(), sel!(modSetUp:));
        let ai_pane = vstack(mtm, &[&ai_when, &alert_rows[2], &alert_rows[3], &alert_checks[1], &alert_checks[3], &alert_rows[4], &alert_rows[5], &alert_rows[6], &share_check, &share_note, &share_links, &mod_status, &mod_button], 8.0);
        ai_pane.setCustomSpacing_afterView(16.0, &share_links);
        ai_pane.setCustomSpacing_afterView(4.0, &mod_status);
        ai_pane.setCustomSpacing_afterView(16.0, &alert_rows[6]);
        ai_pane.setCustomSpacing_afterView(4.0, &share_check);
        ai_pane.setCustomSpacing_afterView(4.0, &share_note);
        let system_pane = vstack(mtm, &[&sys_when, &alert_rows[0], &alert_rows[1]], 8.0);
        let menu_pane = vstack(
            mtm,
            &[&menu_bar_row, &swap_check, &cpu_check, &ram_check, &warn_row, &crit_row, &purge_check],
            8.0,
        );
        menu_pane.setCustomSpacing_afterView(12.0, &ram_check);
        alert_checks[0].setToolTip(Some(&alerts_note.stringValue()));
        let _ = &alerts_title;
        let settings_box = vstack(
            mtm,
            &[&settings_title, &login_check, &login_note, &alert_checks[0], &alert_checks[2], &interval_row],
            8.0,
        );
        settings_box.setCustomSpacing_afterView(14.0, &interval_row);
        let panes: Vec<Retained<NSStackView>> = vec![ai_pane, system_pane, menu_pane];
        let mut pane_heads: Vec<Retained<NSButton>> = Vec::new();
        for (i, (pane, title)) in panes.iter().zip(PANES).enumerate() {
            let head = unsafe {
                NSButton::buttonWithTitle_target_action(&NSString::from_str(&format!("  {title}")), Some(self.target()), Some(sel!(togglePane:)), mtm)
            };
            head.setBordered(false);
            head.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, weight_medium())));
            head.setAlignment(NSTextAlignment::Left);
            head.setImagePosition(NSCellImagePosition::ImageLeading);
            head.setContentTintColor(Some(&secondary));
            head.setTag(i as isize);
            set_chevron(&head, false);
            let head_line = BoxView::wrap(mtm, &head, BoxStyle::Line, (8.0, 0.0, 0.0, 0.0));
            head_line.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            pane.setEdgeInsets(NSEdgeInsets { top: 2.0, left: 0.0, bottom: 6.0, right: 0.0 });
            pane.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
            pane.setHidden(true);
            settings_box.addArrangedSubview(&head_line);
            settings_box.addArrangedSubview(pane);
            pane_heads.push(head);
        }
        settings_box.setHidden(true);

        // The alert card, above every tab.
        let alert_title = wrapping(mtm, 13.0, &NSColor::labelColor());
        alert_title.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, weight_semibold())));
        alert_title.setPreferredMaxLayoutWidth(CONTENT_W - 24.0 - 24.0 - 23.0);
        alert_title.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        // An X in the card's corner closes the alert shown; the next one, if any, takes its place.
        let alert_close = icon_button(mtm, "xmark", "Close this alert for 12 hours", self.target(), sel!(alertClose:));
        alert_close.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str("xmark"), Some(&NSString::from_str("Close"))) {
            let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(10.0, weight_semibold());
            alert_close.setImage(Some(&img.imageWithSymbolConfiguration(&cfg).unwrap_or(img)));
        }
        alert_close.widthAnchor().constraintEqualToConstant(16.0).setActive(true);
        alert_close.heightAnchor().constraintEqualToConstant(16.0).setActive(true);
        // A symbol whose colour says how urgent the alert is; the card itself stays quiet.
        let alert_icon = NSImageView::new(mtm);
        alert_icon.widthAnchor().constraintEqualToConstant(16.0).setActive(true);
        alert_icon.heightAnchor().constraintEqualToConstant(16.0).setActive(true);
        let alert_head = hstack(mtm, &[&*alert_icon as &NSView, &alert_title, &alert_close], 7.0);
        alert_head.setAlignment(NSLayoutAttribute::Top);
        alert_head.widthAnchor().constraintEqualToConstant(CONTENT_W - 24.0).setActive(true);
        let alert_body = wrapping(mtm, 12.0, &NSColor::secondaryLabelColor());
        alert_body.setPreferredMaxLayoutWidth(CONTENT_W - 24.0);
        let alert_actions = hstack(mtm, &[], 14.0);
        let alert_inner = vstack(mtm, &[&alert_head, &alert_body, &alert_actions], 3.0);
        alert_inner.setCustomSpacing_afterView(6.0, &alert_body);
        let alert_card = BoxView::wrap(mtm, &alert_inner, BoxStyle::Notice, (10.0, 12.0, 10.0, 12.0));
        alert_card.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        alert_card.setHidden(true);

        // Tabs.
        let labels: Vec<Retained<NSString>> = TABS.iter().map(|t| NSString::from_str(t)).collect();
        let tabs = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &NSArray::from_retained_slice(&labels),
                NSSegmentSwitchTracking::SelectOne,
                Some(self.target()),
                Some(sel!(tabChanged:)),
                mtm,
            )
        };
        tabs.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        for i in 0..TABS.len() {
            tabs.setWidth_forSegment(0.0, i as isize);
        }

        // Usage tab: an overview of rows, and a detail page per row.
        let u_big = label(mtm, "…", 30.0, &primary, weight_semibold());
        let u_sub = label(mtm, "", 12.0, &secondary, weight_regular());
        let history_btn = link_button(mtm, "History", self.target(), sel!(openHistory:));
        let u_big_line = spread_row(mtm, &u_big, &history_btn);
        u_big_line.setAlignment(NSLayoutAttribute::FirstBaseline);
        u_big_line.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        let u_big_row = vstack(mtm, &[&u_big_line, &u_sub], 0.0);
        let u_updated = label(mtm, "", 11.0, &NSColor::tertiaryLabelColor(), weight_regular());
        let u_rows = vstack(mtm, &[], 0.0);
        let u_api_empty = wrapping(mtm, 11.0, &NSColor::tertiaryLabelColor());
        set_text(
            &u_api_empty,
            "Add an OpenRouter key for credit left, or an Anthropic or OpenAI admin key for this month’s spend. Keys stay in your Keychain.",
        );
        let u_api_add = self.button(mtm, "Add API key…", "key", sel!(addApiKey:));
        let u_api_remove = self.button(mtm, "Remove…", "minus.circle", sel!(removeApiKey:));
        let u_api_buttons = hstack(mtm, &[&u_api_add, &u_api_remove], 8.0);
        let resets_title = label(mtm, "Free resets", 11.0, &NSColor::tertiaryLabelColor(), weight_regular());
        let resets_text = wrapping(mtm, 12.0, &secondary);
        resets_text.setPreferredMaxLayoutWidth(CONTENT_W);
        let resets_box = vstack(mtm, &[&resets_title, &resets_text], 4.0);
        let u_overview = vstack(mtm, &[&u_big_row, &u_updated, &u_rows, &resets_box, &u_api_empty, &u_api_buttons], 6.0);
        u_overview.setCustomSpacing_afterView(18.0, &resets_box);
        u_overview.setCustomSpacing_afterView(14.0, &u_big_row);
        u_overview.setCustomSpacing_afterView(2.0, &u_updated);
        u_overview.setCustomSpacing_afterView(20.0, &u_rows);
        let u_back = usage_ui::back_button(mtm, self.target());
        let (u_scroll, u_scroll_h, u_items) = usage_ui::detail_scroller(mtm);
        let u_detail = vstack(mtm, &[&u_back, &u_scroll], 8.0);
        u_detail.setHidden(true);
        let usage_box = vstack(mtm, &[&u_overview, &u_detail], 0.0);

        // About: what the app is, its version and its web page.
        let about_icon = NSImageView::new(mtm);
        if let Some(img) = NSImage::imageNamed(&NSString::from_str("AppIcon")) {
            about_icon.setImage(Some(&img));
        }
        about_icon.widthAnchor().constraintEqualToConstant(56.0).setActive(true);
        about_icon.heightAnchor().constraintEqualToConstant(56.0).setActive(true);
        let about_name = label(mtm, "AI Slope", 17.0, &primary, weight_semibold());
        let about_version = label(mtm, &format!("Version {}", env!("CARGO_PKG_VERSION")), 12.0, &secondary, weight_regular());
        let about_head_text = vstack(mtm, &[&about_name, &about_version], 1.0);
        let about_head = hstack(mtm, &[&*about_icon as &NSView, &about_head_text], 12.0);
        about_head.setAlignment(NSLayoutAttribute::CenterY);
        let about_text = wrapping(mtm, 12.0, &secondary);
        about_text.setPreferredMaxLayoutWidth(CONTENT_W);
        set_text(
            &about_text,
            "Your disk, memory, AI sessions and token use at a glance, with a kind word before anything runs out. \
             Everything it reads stays on this Mac; API keys stay in your Keychain.",
        );
        let about_link = link_button(mtm, APP_URL.trim_start_matches("https://"), self.target(), sel!(openAppUrl:));
        about_link.setHidden(APP_URL.is_empty());
        let about_box = vstack(mtm, &[&about_head, &about_text, &about_link], 8.0);
        about_box.setHidden(true);

        // Footer: the app's icon and name on the left, icon buttons on the right.
        let footer_icon = NSImageView::new(mtm);
        if let Some(img) = NSImage::imageNamed(&NSString::from_str("AppIcon")) {
            footer_icon.setImage(Some(&img));
        }
        footer_icon.widthAnchor().constraintEqualToConstant(20.0).setActive(true);
        footer_icon.heightAnchor().constraintEqualToConstant(20.0).setActive(true);
        let footer_name = label(mtm, "AI Slope", 13.0, &primary, weight_semibold());
        let footer_left = hstack(mtm, &[&*footer_icon as &NSView, &footer_name], 7.0);
        footer_left.setAlignment(NSLayoutAttribute::CenterY);
        let about_btn = icon_button(mtm, "info.circle", "About", self.target(), sel!(toggleAbout:));
        let settings_btn = icon_button(mtm, "gearshape.fill", "Settings", self.target(), sel!(toggleSettings:));
        let quit_btn = icon_button(mtm, "power", "Quit AI Slope", self.target(), sel!(quit:));
        let footer_right = hstack(mtm, &[&about_btn, &settings_btn, &quit_btn], 14.0);
        footer_right.setAlignment(NSLayoutAttribute::CenterY);
        let footer_line = spread_row(mtm, &footer_left, &footer_right);
        footer_line.setAlignment(NSLayoutAttribute::CenterY);
        let footer = BoxView::wrap(mtm, &footer_line, BoxStyle::Line, (10.0, 0.0, 0.0, 0.0));
        footer.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);

        let details_box = vstack(
            mtm,
            &[
                &used_row,
                &free_row,
                &purge_row,
                &hist_header,
                &spark,
                &mem_header,
                &mem_bar,
                &mem_breakdown,
                &mem_free_row,
                &mem_avail_row,
                &pressure_row,
                &swap_title,
                &swap_row,
                &swap_bar,
                &files_row,
                &cpu_header,
                &cpu_bar,
                &cores,
                &cpu_active,
            ],
            6.0,
        );
        details_box.setCustomSpacing_afterView(12.0, &purge_row);
        for view in [&*spark as &NSView, &pressure_row, &files_row] {
            details_box.setCustomSpacing_afterView(18.0, view);
        }
        details_box.setCustomSpacing_afterView(4.0, &mem_bar);
        details_box.setCustomSpacing_afterView(8.0, &cores);
        details_box.setHidden(true);
        let mac_box = vstack(
            mtm,
            &[
                &big_row,
                &disk_bar,
                &disk_line,
                &mem_status_row,
                &cpu_status_row,
                &swap_status_row,
                &sys_actions,
                &details_box,
            ],
            0.0,
        );
        let _ = &header;
        mac_box.setCustomSpacing_afterView(8.0, &big_row);
        mac_box.setCustomSpacing_afterView(4.0, &disk_bar);
        mac_box.setCustomSpacing_afterView(12.0, &disk_line);
        mac_box.setCustomSpacing_afterView(12.0, &swap_status_row);
        mac_box.setCustomSpacing_afterView(14.0, &sys_actions);

        let ai_big_row = hstack(mtm, &[&ai_big], 0.0);
        let sessions_box = vstack(mtm, &[&ai_big_row, &ai_sub, &ai_bar], 0.0);
        sessions_box.setCustomSpacing_afterView(8.0, &ai_sub);
        sessions_box.setCustomSpacing_afterView(10.0, &ai_bar);
        for r in &tool_rows {
            sessions_box.addArrangedSubview(&r.view);
        }
        sessions_box.addArrangedSubview(&ai_alert_row);
        sessions_box.addArrangedSubview(&sessions_btn);
        if let Some(last) = tool_rows.last() {
            sessions_box.setCustomSpacing_afterView(10.0, &last.view);
        }
        sessions_box.setCustomSpacing_afterView(10.0, &ai_alert_row);

        let root = vstack(
            mtm,
            &[&tabs, &alert_card, &usage_box, &sessions_box, &mac_box, &settings_box, &about_box, &footer],
            6.0,
        );
        root.setEdgeInsets(NSEdgeInsets { top: 12.0, left: PAD, bottom: 14.0, right: PAD });
        // The full width, margins included, from the first time it opens.
        root.widthAnchor().constraintEqualToConstant(POPOVER_W).setActive(true);
        root.setCustomSpacing_afterView(14.0, &tabs);
        root.setCustomSpacing_afterView(14.0, &alert_card);
        // Every box is exactly the content width: a long line inside one can't
        // stretch it past the popover's side margins.
        for b in [&mac_box, &sessions_box, &usage_box, &settings_box, &about_box, &details_box] {
            b.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        }
        for l in [&mem_breakdown, &cpu_active, &disk_line] {
            l.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            l.setContentCompressionResistancePriority_forOrientation(250.0, NSLayoutConstraintOrientation::Horizontal);
            l.widthAnchor().constraintLessThanOrEqualToConstant(CONTENT_W).setActive(true);
        }
        for b in [&mac_box, &sessions_box, &usage_box, &settings_box, &about_box] {
            root.setCustomSpacing_afterView(18.0, b);
        }
        for row in [&header, &used_row, &free_row, &purge_row, &swap_row, &files_row, &pressure_row, &hist_header, &interval_row, &mem_header, &mem_free_row, &mem_avail_row, &cpu_header] {
            row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        }
        for row in [&warn_row, &crit_row] {
            row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
        }

        // A solid white (dark gray in dark mode) background instead of the
        // popover's frosted glass.
        let backdrop = BoxView::wrap(mtm, &root, BoxStyle::Fill, (0.0, 0.0, 0.0, 0.0));
        let vc = NSViewController::new(mtm);
        vc.setView(&backdrop);
        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setAnimates(true);
        popover.setContentViewController(Some(&vc));

        Ui {
            item,
            popover,
            root,
            settings_box,
            about_box,
            panes,
            pane_heads,
            settings_btn,
            about_btn,
            tabs,
            tab_boxes: vec![usage_box, sessions_box, mac_box],
            usage: UsageUi::new(u_big, u_sub, u_updated, u_overview, u_rows, u_detail, u_items, u_scroll, u_scroll_h, u_api_empty, u_api_remove),
            badge,
            big,
            big_sub,
            disk_bar,
            used,
            free,
            purgeable,
            swap_used,
            swap_bar,
            swap_files,
            pressure,
            history_range,
            spark,
            mem_used,
            mem_bar,
            mem_free,
            mem_avail,
            mem_breakdown,
            cpu_total,
            cpu_bar,
            cpu_active,
            cores,
            disk_line,
            mem_status,
            cpu_status,
            swap_status,
            details_box,
            details_btn,
            ai_big,
            ai_sub,
            ai_bar,
            tool_rows,
            mac_rows: vec![mem_status_row.clone(), cpu_status_row.clone(), swap_status_row.clone()],
            ai_alert,
            ai_alert_row,
            alert_card,
            alert_icon,
            alert_title,
            alert_body,
            alert_actions,
            resets_text,
            warn_slider,
            warn_value,
            crit_slider,
            crit_value,
            login_check,
            share_check,
            mod_status,
            mod_button,
            login_note,
            menu_bar_popup,
            alert_popups,
            alert_checks,
        }
    }

    fn slider_row(
        &self,
        mtm: MainThreadMarker,
        title: &str,
        min: f64,
        max: f64,
        action: objc2::runtime::Sel,
    ) -> (Retained<NSStackView>, Retained<NSSlider>, Retained<NSTextField>) {
        let t = label(mtm, title, 13.0, &NSColor::secondaryLabelColor(), weight_regular());
        t.widthAnchor().constraintEqualToConstant(72.0).setActive(true);
        let slider = unsafe {
            NSSlider::sliderWithValue_minValue_maxValue_target_action(
                min,
                min,
                max,
                Some(self.target()),
                Some(action),
                mtm,
            )
        };
        slider.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        let v = label(mtm, "", 13.0, &NSColor::labelColor(), weight_regular());
        v.setFont(Some(&mono_font(13.0)));
        v.setAlignment(NSTextAlignment::Right);
        v.widthAnchor().constraintEqualToConstant(56.0).setActive(true);
        let row = hstack(mtm, &[&t, &slider, &v], 8.0);
        row.setAlignment(NSLayoutAttribute::CenterY);
        (row, slider, v)
    }

    fn checkbox(
        &self,
        mtm: MainThreadMarker,
        title: &str,
        on: bool,
        action: objc2::runtime::Sel,
    ) -> Retained<NSButton> {
        let b = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str(title),
                Some(self.target()),
                Some(action),
                mtm,
            )
        };
        b.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        b
    }

    fn button(
        &self,
        mtm: MainThreadMarker,
        title: &str,
        symbol: &str,
        action: objc2::runtime::Sel,
    ) -> Retained<NSButton> {
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self.target()),
                Some(action),
                mtm,
            )
        };
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            None,
        ) {
            b.setImage(Some(&img));
            b.setImagePosition(NSCellImagePosition::ImageLeading);
        }
        b
    }
}

// ---------------------------------------------------------------- stop dialogs

fn describe(procs: &[StopProc]) -> String {
    let mut lines: Vec<String> = procs
        .iter()
        .take(8)
        .map(|p| {
            let label: String = p.label.chars().take(60).collect();
            format!("{}  ·  {} old  ·  {}  ·  {}", p.pid, fmt_age(p.age_secs), fmt_mem(p.footprint), label)
        })
        .collect();
    if procs.len() > 8 {
        lines.push(format!("+ {} more", procs.len() - 8));
    }
    lines.join("\n")
}

fn fmt_age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=172_799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// A plain yes-or-no question (nothing is destroyed by the yes).
fn ask(mtm: MainThreadMarker, title: &str, info: &str, ok: &str, cancel: &str) -> bool {
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(info));
    alert.addButtonWithTitle(&NSString::from_str(ok));
    alert.addButtonWithTitle(&NSString::from_str(cancel));
    alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
}

fn run_alert(mtm: MainThreadMarker, title: &str, info: &str, ok: &str, cancel: &str) -> bool {
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setAlertStyle(objc2_app_kit::NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(info));
    let ok_btn = alert.addButtonWithTitle(&NSString::from_str(ok));
    ok_btn.setHasDestructiveAction(true);
    alert.addButtonWithTitle(&NSString::from_str(cancel));
    alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
}

/// Asks before stopping anything. Returns true only on an explicit "Stop".
fn confirm_stop(mtm: MainThreadMarker, req: &StopRequest) -> bool {
    let n = req.procs.len();
    let total: u64 = req.procs.iter().map(|p| p.footprint).sum();
    let mut info = format!(
        "From session “{}”:\n\n{}\n\nMemory in use: {}.",
        req.session_title,
        describe(&req.procs),
        fmt_mem(total)
    );
    let (these, them, they) = if n == 1 {
        ("this process", "it", "It")
    } else {
        ("these processes", "them", "They")
    };
    if req.session_in_use {
        info.push_str(&format!(
            "\n\nThis session was active in the last 15 minutes and may still be using \
             {these}. Stopping {them} could interrupt its work."
        ));
    }
    info.push_str(&format!(
        "\n\n{they}'ll be asked to quit normally. If still running after a few \
         seconds, you'll be asked whether to force {them}."
    ));
    let title = if n == 1 {
        "Stop this process?".to_string()
    } else {
        format!("Stop {n} processes?")
    };
    let ok = if n == 1 { "Stop".to_string() } else { format!("Stop {n}") };
    run_alert(mtm, &title, &info, &ok, "Cancel")
}

fn confirm_force(mtm: MainThreadMarker, procs: &[StopProc]) -> bool {
    let n = procs.len();
    let title = if n == 1 {
        "1 process didn't quit".to_string()
    } else {
        format!("{n} processes didn't quit")
    };
    let them = if n == 1 { "it" } else { "them" };
    let info = format!(
        "{}\n\nForce stopping ends {them} immediately; any unsaved work in {them} is lost.",
        describe(procs)
    );
    run_alert(mtm, &title, &info, "Force stop", "Leave running")
}

// ---------------------------------------------------------------- helpers

fn shown_free(snap: &Snapshot, s: &Settings) -> u64 {
    if s.count_purgeable {
        snap.available
    } else {
        snap.free
    }
}

/// Compact "6.1G" for dense breakdown lines.
fn short1(bytes: u64) -> String {
    format!("{:.1}G", gib(bytes))
}

/// Menu bar text: whole GB, or one decimal under 10 GB.
fn short_gb(g: f64) -> String {
    if g < 10.0 {
        format!("{g:.1} GB")
    } else {
        format!("{g:.0} GB")
    }
}

fn level_color(level: Level) -> Retained<NSColor> {
    match level {
        Level::Ok => NSColor::systemGreenColor(),
        Level::Warning => NSColor::systemBlueColor(),
        Level::Critical => NSColor::systemRedColor(),
    }
}

fn weight_regular() -> f64 {
    unsafe { NSFontWeightRegular }
}
fn weight_medium() -> f64 {
    unsafe { NSFontWeightMedium }
}
fn weight_semibold() -> f64 {
    unsafe { NSFontWeightSemibold }
}

fn mono_font(size: f64) -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(size, weight_regular())
}

pub(crate) fn attributed(text: &str, color: &NSColor, font: &NSFont) -> Retained<NSAttributedString> {
    let keys: [&NSAttributedStringKey; 2] =
        unsafe { [NSForegroundColorAttributeName, NSFontAttributeName] };
    let values: [&AnyObject; 2] = [color, font];
    let attrs = NSDictionary::from_slices(&keys, &values);
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&attrs),
        )
    }
}

/// An SF Symbol drawn in a fixed color (not a template image).
fn symbol_image(name: &str, color: &NSColor) -> Option<Retained<NSImage>> {
    let base = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str("Disk space")),
    )?;
    let size = NSImageSymbolConfiguration::configurationWithPointSize_weight(13.0, weight_medium());
    let palette =
        NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[color]));
    let config = size.configurationByApplyingConfiguration(&palette);
    let image = base.imageWithSymbolConfiguration(&config)?;
    image.setTemplate(false);
    Some(image)
}

fn label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    color: &NSColor,
    weight: f64,
) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    l.setTextColor(Some(color));
    l
}

thread_local! {
    /// What the menu bar item last showed, and its tooltip.
    static STATUS_KEY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static STATUS_TIP: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// The alert the popover's card last drew.
    static CARD_KEY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Reads what the alerts look at, sends what's due, and returns what to show.
fn check_alerts(st: &State) -> Vec<crate::alerts::Alert> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let Some(snap) = st.last else { return Vec::new() };
    let wins = crate::pace::windows(st.usage.as_ref(), &st.claude_limits, now);
    let findings = st.usage.as_ref().map(|u| u.findings.as_slice()).unwrap_or_default();
    let drains = st.usage.as_ref().map(|u| u.drains.as_slice()).unwrap_or_default();
    let claude = st.claude.as_ref();
    let title = |id: &str| {
        claude.and_then(|r| r.running.iter().find(|s| s.cli_id.as_deref() == Some(id))).map(|s| s.title.clone())
    };
    let reclaimable = claude.filter(|r| r.disk_ready).map(|r| r.other_disk() + r.archived_disk).unwrap_or(0);
    // The biggest memory user, in words.
    let mem_note = claude.and_then(|r| {
        let app: u64 = r.app.iter().map(|p| p.footprint).sum();
        let mut users = vec![("The Claude app".to_string(), app)];
        users.extend(r.tool_apps.iter().map(|a| (format!("The {}", a.title), a.footprint())));
        users.extend(r.running.iter().map(|s| (format!("“{}”", s.title), s.footprint())));
        users.into_iter().max_by_key(|u| u.1).filter(|u| u.1 >= 1 << 30).map(|(who, b)| format!("{who} is using {}", fmt_mem(b)))
    });
    crate::alerts::check(&crate::alerts::Inputs {
        wins: &wins,
        findings,
        api: &st.api,
        drains,
        session_title: &title,
        disk_free: shown_free(&snap, &st.settings),
        reclaimable,
        mem_available: snap.mem.available(),
        mem_note,
        banked: st.usage.as_ref().and_then(|u| u.antigravity_quota.as_ref()).map(|q| q.banked.as_slice()).unwrap_or_default(),
        settings: &st.settings.alerts,
        now,
    })
}

/// How a System tab line reads: fine, worth a look, or a problem.
#[derive(Clone, Copy)]
enum Mood {
    Good,
    Warn,
    Bad,
}

/// A System tab line: a symbol in a soft tile, a name, and its state in
/// plain words, with a hairline above.
fn status_row(mtm: MainThreadMarker, title: &str, symbol: &'static str) -> (Retained<BoxView>, StatusRow) {
    let icon = NSImageView::new(mtm);
    if let Some(img) = symbol_image(symbol, &NSColor::secondaryLabelColor()) {
        icon.setImage(Some(&img));
    }
    let tile = BoxView::wrap(mtm, &icon, BoxStyle::Soft, (4.0, 4.0, 4.0, 4.0));
    tile.widthAnchor().constraintEqualToConstant(24.0).setActive(true);
    tile.heightAnchor().constraintEqualToConstant(24.0).setActive(true);
    let name = label(mtm, title, 13.0, &NSColor::labelColor(), weight_regular());
    // A long state gives way, never the name.
    name.setContentCompressionResistancePriority_forOrientation(760.0, NSLayoutConstraintOrientation::Horizontal);
    let left = hstack(mtm, &[&*tile as &NSView, &name], 9.0);
    left.setAlignment(NSLayoutAttribute::CenterY);
    left.setHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    let value = label(mtm, "–", 12.0, &NSColor::secondaryLabelColor(), weight_regular());
    let line = spread_row(mtm, &left, &value);
    let row = BoxView::wrap(mtm, &line, BoxStyle::Line, (8.0, 0.0, 8.0, 0.0));
    row.widthAnchor().constraintEqualToConstant(CONTENT_W).setActive(true);
    (row, StatusRow { tile, icon, symbol, value })
}

fn set_status(r: &StatusRow, text: &str, mood: Mood) {
    set_text(&r.value, text);
    let (style, tint) = match mood {
        Mood::Good => (BoxStyle::Soft, NSColor::secondaryLabelColor()),
        Mood::Warn => (BoxStyle::Warn, NSColor::systemOrangeColor()),
        Mood::Bad => (BoxStyle::Bad, NSColor::systemRedColor()),
    };
    r.tile.set_style(style);
    if let Some(img) = symbol_image(r.symbol, &tint) {
        r.icon.setImage(Some(&img));
    }
}

/// A filled alert symbol in `color`, with the mark inside it in white.
fn mark_image(name: &str, color: &NSColor) -> Option<Retained<NSImage>> {
    let base = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), Some(&NSString::from_str("Alert")))?;
    let size = NSImageSymbolConfiguration::configurationWithPointSize_weight(13.0, weight_medium());
    let white = NSColor::whiteColor();
    let palette = NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[&*white, color]));
    let image = base.imageWithSymbolConfiguration(&size.configurationByApplyingConfiguration(&palette))?;
    image.setTemplate(false);
    Some(image)
}

/// An alert's symbol and its colour: red when it can't wait, green for good
/// news, orange for the rest.
fn alert_mark(kind: crate::alerts::Kind) -> (&'static str, Retained<NSColor>) {
    use crate::alerts::Kind;
    match kind {
        Kind::Pace | Kind::Disk | Kind::Memory => ("exclamationmark.triangle.fill", NSColor::systemRedColor()),
        Kind::Gift => ("checkmark.circle.fill", NSColor::systemGreenColor()),
        _ => ("exclamationmark.triangle.fill", NSColor::systemOrangeColor()),
    }
}

/// The Settings panes that open one at a time.
const PANES: [&str; 3] = ["AI usage", "System", "Menu bar"];

/// What can take a tab's place in the popover.
#[derive(Clone, Copy, PartialEq)]
enum Extra {
    Settings,
    About,
}

/// A pane header's arrow: right when closed, down when open.
fn set_chevron(head: &NSButton, open: bool) {
    let name = if open { "chevron.down" } else { "chevron.right" };
    if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None) {
        let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(10.0, weight_semibold());
        head.setImage(Some(&img.imageWithSymbolConfiguration(&cfg).unwrap_or(img)));
    }
}

/// A borderless button that shows only a symbol; its name is the tooltip and what VoiceOver reads.
fn icon_button(mtm: MainThreadMarker, symbol: &str, name: &str, target: &AnyObject, action: objc2::runtime::Sel) -> Retained<NSButton> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(""), Some(target), Some(action), mtm) };
    b.setBordered(false);
    if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        Some(&NSString::from_str(name)),
    ) {
        let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(14.0, weight_medium());
        b.setImage(Some(&img.imageWithSymbolConfiguration(&cfg).unwrap_or(img)));
        b.setImagePosition(NSCellImagePosition::ImageOnly);
    }
    b.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    b.setToolTip(Some(&NSString::from_str(name)));
    b
}

/// A borderless button that reads like a link.
fn link_button(mtm: MainThreadMarker, title: &str, target: &AnyObject, action: objc2::runtime::Sel) -> Retained<NSButton> {
    let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(action), mtm) };
    b.setBordered(false);
    b.setFont(Some(&NSFont::systemFontOfSize(12.0)));
    b.setContentTintColor(Some(&NSColor::linkColor()));
    b
}

/// Each AI tool's color in the Sessions tab's memory bar.
fn tool_color(name: &str) -> Retained<NSColor> {
    match name {
        "Claude" => NSColor::colorWithSRGBRed_green_blue_alpha(0.85, 0.47, 0.34, 1.0),
        "ChatGPT" => NSColor::systemGrayColor(),
        "Antigravity" => NSColor::systemBlueColor(),
        _ => NSColor::systemPurpleColor(),
    }
}

fn set_text(l: &NSTextField, text: &str) {
    l.setStringValue(&NSString::from_str(text));
}

fn section_title(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    label(mtm, text, 12.0, &NSColor::secondaryLabelColor(), weight_medium())
}

fn hstack(mtm: MainThreadMarker, views: &[&NSView], spacing: f64) -> Retained<NSStackView> {
    let s = NSStackView::new(mtm);
    s.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    s.setSpacing(spacing);
    for v in views {
        s.addArrangedSubview(v);
    }
    s
}

fn vstack(mtm: MainThreadMarker, views: &[&NSView], spacing: f64) -> Retained<NSStackView> {
    let s = NSStackView::new(mtm);
    s.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    s.setAlignment(NSLayoutAttribute::Leading);
    s.setSpacing(spacing);
    for v in views {
        s.addArrangedSubview(v);
    }
    s
}

/// A row with `left` stretched and `right` pushed to the trailing edge.
fn spread_row(mtm: MainThreadMarker, left: &NSView, right: &NSView) -> Retained<NSStackView> {
    left.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    left.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    right.setContentHuggingPriority_forOrientation(750.0, NSLayoutConstraintOrientation::Horizontal);
    let row = hstack(mtm, &[left, right], 8.0);
    row.setAlignment(NSLayoutAttribute::CenterY);
    row
}

fn value_row(mtm: MainThreadMarker, title: &str) -> (Retained<NSStackView>, Retained<NSTextField>) {
    let t = label(mtm, title, 13.0, &NSColor::secondaryLabelColor(), weight_regular());
    let v = label(mtm, "–", 13.0, &NSColor::labelColor(), weight_regular());
    v.setFont(Some(&mono_font(13.0)));
    v.setAlignment(NSTextAlignment::Right);
    let row = spread_row(mtm, &t, &v);
    (row, v)
}

/// A label that wraps at the popover's width.
fn wrapping(mtm: MainThreadMarker, size: f64, color: &NSColor) -> Retained<NSTextField> {
    let l = label(mtm, "", size, color, weight_regular());
    l.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByWordWrapping);
    l.setUsesSingleLineMode(false);
    if let Some(cell) = l.cell() {
        cell.setWraps(true);
    }
    l.setPreferredMaxLayoutWidth(CONTENT_W);
    l
}

/// `claude-opus-5-5` → `Opus 5.5`; `gpt-5.5` stays.
fn model_name(id: &str) -> String {
    let Some(rest) = id.strip_prefix("claude-") else { return id.to_string() };
    let mut parts = rest.split('-');
    let family = parts.next().unwrap_or("");
    let version: Vec<&str> = parts.take_while(|p| p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit())).collect();
    let mut name = family.to_string();
    if let Some(c) = name.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    if version.is_empty() { name } else { format!("{name} {}", version.join(".")) }
}

/// A limit window in words: `5-hour`, `weekly`, `30-day`.
fn window_name(minutes: u64) -> String {
    match minutes {
        0 => "plan".into(),
        m if m < 24 * 60 => format!("{}-hour", (m as f64 / 60.0).round()),
        10_080 => "weekly".into(),
        m => format!("{}-day", m / (24 * 60)),
    }
}


fn limit_color(pct: f64) -> Retained<NSColor> {
    if pct >= 90.0 {
        NSColor::systemRedColor()
    } else if pct >= 70.0 {
        NSColor::systemOrangeColor()
    } else {
        NSColor::systemGreenColor()
    }
}


/// The menu bar's limit part ("  ·  C 82%") when a plan limit passes 70%, and
/// tooltip lines for every known limit.
fn tightest_limit(st: &State) -> (Option<(String, f64)>, String) {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let live = |resets_at: u64| resets_at == 0 || resets_at > now;
    let mut all: Vec<(&str, String, f64)> = st
        .claude_limits
        .windows
        .iter()
        .filter(|w| live(w.resets_at))
        .map(|w| ("C", limits::window_label(&w.kind), w.percent))
        .collect();
    if let Some(c) = st.usage.as_ref().and_then(|u| u.codex_limits.as_ref()) {
        for l in [&c.primary, &c.secondary].into_iter().flatten().filter(|l| live(l.resets_at)) {
            all.push(("X", format!("ChatGPT {}", window_name(l.window_minutes)), l.used_percent));
        }
    }
    if let Some(a) = st.usage.as_ref().and_then(|u| u.antigravity_quota.as_ref()) {
        for q in a.quotas.iter().filter(|q| live(q.resets_at)) {
            all.push(("A", format!("Antigravity {}", q.family), 100.0 - q.left_percent));
        }
    }
    let tip: String = all.iter().map(|(who, label, pct)| {
        let who = if *who == "C" { "Claude " } else { "" };
        format!("\n{who}{label}: {pct:.0}% used")
    }).collect();
    let top = all
        .iter()
        .max_by(|a, b| a.2.total_cmp(&b.2))
        .filter(|(_, _, pct)| *pct >= 70.0)
        .map(|(who, _, pct)| (format!("  ·  {who} {pct:.0}%"), *pct));
    (top, tip)
}


fn frame(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(objc2_foundation::NSPoint::new(x, y), objc2_foundation::NSSize::new(w, h))
}

/// The Add API key dialog: provider, key (hidden) and an optional dollar figure.
fn ask_api_key(mtm: MainThreadMarker) -> Option<(keys::Provider, String, Option<f64>)> {
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Add an API key"));
    let hints: Vec<String> = PROVIDERS.iter().map(|p| format!("{}: {}", p.name(), p.key_hint())).collect();
    alert.setInformativeText(&NSString::from_str(&format!(
        "The key is saved in your Keychain and sent only to that provider.\n\n{}",
        hints.join("\n")
    )));
    alert.addButtonWithTitle(&NSString::from_str("Add"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let w = 300.0;
    let popup = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), frame(0.0, 64.0, w, 26.0), false);
    for p in PROVIDERS {
        popup.addItemWithTitle(&NSString::from_str(p.name()));
    }
    let key = objc2_app_kit::NSSecureTextField::initWithFrame(
        objc2_app_kit::NSSecureTextField::alloc(mtm),
        frame(0.0, 32.0, w, 24.0),
    );
    key.setPlaceholderString(Some(&NSString::from_str("API key")));
    let limit = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame(0.0, 0.0, w, 24.0));
    limit.setPlaceholderString(Some(&NSString::from_str("Monthly budget, or credit alert, in $ (optional)")));
    let box_ = NSView::initWithFrame(NSView::alloc(mtm), frame(0.0, 0.0, w, 92.0));
    box_.addSubview(&popup);
    box_.addSubview(&key);
    box_.addSubview(&limit);
    alert.setAccessoryView(Some(&box_));
    alert.window().setInitialFirstResponder(Some(&key));
    if alert.runModal() != objc2_app_kit::NSAlertFirstButtonReturn {
        return None;
    }
    let provider = PROVIDERS[popup.indexOfSelectedItem().clamp(0, PROVIDERS.len() as isize - 1) as usize];
    let value = key.stringValue().to_string();
    let limit = limit.stringValue().to_string().trim().trim_start_matches('$').replace(',', "").parse::<f64>().ok();
    Some((provider, value, limit))
}

/// Asks which added key to remove; it is deleted from the Keychain.
fn ask_remove_key(mtm: MainThreadMarker, added: &[keys::Provider]) -> Option<keys::Provider> {
    if added.is_empty() {
        return None;
    }
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setAlertStyle(objc2_app_kit::NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str("Remove an API key?"));
    alert.setInformativeText(&NSString::from_str(
        "The key is deleted from your Keychain. This can't be undone; you can add it again later.",
    ));
    let remove = alert.addButtonWithTitle(&NSString::from_str("Remove"));
    remove.setHasDestructiveAction(true);
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let popup = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), frame(0.0, 0.0, 240.0, 26.0), false);
    for p in added {
        popup.addItemWithTitle(&NSString::from_str(p.name()));
    }
    alert.setAccessoryView(Some(&popup));
    if alert.runModal() != objc2_app_kit::NSAlertFirstButtonReturn {
        return None;
    }
    added.get(popup.indexOfSelectedItem().max(0) as usize).copied()
}

/// Fills the Usage tab.

pub fn run() {
    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // No Dock icon, even when not launched from the .app bundle.
    app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Accessory);
    let delegate = AppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}
