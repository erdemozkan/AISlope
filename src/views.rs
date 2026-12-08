//! Small custom-drawn AppKit views: a segmented bar and a sparkline.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSAttributedStringNSStringDrawing, NSBezierPath, NSColor, NSGraphicsContext, NSLineJoinStyle, NSView};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize};

fn sized_frame(w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h))
}

fn pin_size(view: &NSView, w: f64, h: f64) {
    view.widthAnchor().constraintEqualToConstant(w).setActive(true);
    view.heightAnchor().constraintEqualToConstant(h).setActive(true);
}

// ---------------------------------------------------------------- BarView

#[derive(Default)]
pub struct BarIvars {
    segments: RefCell<Vec<(f64, Retained<NSColor>)>>,
    /// A tick at this fraction of the width (where an even pace would be).
    mark: RefCell<Option<f64>>,
    /// Draws in from full and runs down to its value (what is left of a
    /// limit), instead of growing from empty.
    drain: std::cell::Cell<bool>,
    /// The segments' widths before the last change, and when it came, so a
    /// change glides instead of jumping.
    before: RefCell<Vec<f64>>,
    changed_at: std::cell::Cell<f64>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarBarView"]
    #[ivars = BarIvars]
    pub struct BarView;

    unsafe impl NSObjectProtocol for BarView {}

    impl BarView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let r = b.size.height / 2.0;
            let track = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(b, r, r);
            NSColor::quaternaryLabelColor().setFill();
            track.fill();

            NSGraphicsContext::saveGraphicsState_class();
            track.addClip();
            let segments = self.ivars().segments.borrow();
            // Drawing in: from empty (or from full, for what is left), as the page shows.
            let p = crate::anim::at(0.1, 1.2);
            let glide = crate::anim::out((crate::anim::now() - self.ivars().changed_at.get()) / 0.5);
            if p < 1.0 || glide < 1.0 {
                crate::anim::again(self);
            }
            let before = self.ivars().before.borrow();
            let fracs: Vec<f64> = segments
                .iter()
                .enumerate()
                .map(|(i, (f, _))| {
                    let f = f.clamp(0.0, 1.0);
                    if glide < 1.0 { before.get(i).copied().unwrap_or(0.0) + (f - before.get(i).copied().unwrap_or(0.0)) * glide } else { f }
                })
                .collect();
            let total: f64 = fracs.iter().sum();
            let scale = if !self.ivars().drain.get() {
                p
            } else if total > 0.001 {
                (1.0 + (total - 1.0) * p) / total
            } else {
                0.0
            };
            let mut x = b.origin.x;
            for (frac, (_, color)) in fracs.iter().zip(segments.iter()) {
                let w = b.size.width * (frac * scale).clamp(0.0, 1.0);
                color.setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(x, b.origin.y),
                    NSSize::new(w, b.size.height),
                ));
                x += w;
            }
            NSGraphicsContext::restoreGraphicsState_class();
            if let Some(m) = *self.ivars().mark.borrow() {
                let x = (b.origin.x + b.size.width * m.clamp(0.0, 1.0)).round();
                NSColor::labelColor().colorWithAlphaComponent(0.55).setFill();
                NSBezierPath::fillRect(NSRect::new(NSPoint::new(x - 1.0, b.origin.y), NSSize::new(2.0, b.size.height)));
            }
        }
    }
);

impl BarView {
    pub fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(BarIvars { changed_at: std::cell::Cell::new(-1e9), ..Default::default() });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(w, h)] };
        pin_size(&this, w, h);
        this
    }

    /// A tick at `mark` (a fraction of the width), or none.
    pub fn set_mark(&self, mark: Option<f64>) {
        *self.ivars().mark.borrow_mut() = mark;
        self.setNeedsDisplay(true);
    }

    /// Each segment is (fraction of full width, color), drawn left to right.
    /// A change of more than a sliver glides to the new widths.
    pub fn set_segments(&self, segments: Vec<(f64, Retained<NSColor>)>) {
        let old: Vec<f64> = self.ivars().segments.borrow().iter().map(|(f, _)| f.clamp(0.0, 1.0)).collect();
        let moved = !old.is_empty()
            && (old.len() != segments.len() || old.iter().zip(&segments).any(|(a, (b, _))| (a - b.clamp(0.0, 1.0)).abs() > 0.01));
        if moved && !crate::anim::still() {
            *self.ivars().before.borrow_mut() = old;
            self.ivars().changed_at.set(crate::anim::now());
        }
        *self.ivars().segments.borrow_mut() = segments;
        self.setNeedsDisplay(true);
    }

    /// Draws in from full and runs down to its value (a limit's "left").
    pub fn set_drain(&self, drain: bool) {
        self.ivars().drain.set(drain);
    }
}

// ---------------------------------------------------------------- SparkView

#[derive(Default)]
pub struct SparkIvars {
    points: RefCell<Vec<f64>>,
    color: RefCell<Option<Retained<NSColor>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarSparkView"]
    #[ivars = SparkIvars]
    pub struct SparkView;

    unsafe impl NSObjectProtocol for SparkView {}

    impl SparkView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let baseline = NSBezierPath::new();
            baseline.moveToPoint(NSPoint::new(b.origin.x, b.origin.y + 0.5));
            baseline.lineToPoint(NSPoint::new(b.origin.x + b.size.width, b.origin.y + 0.5));
            NSColor::separatorColor().setStroke();
            baseline.setLineWidth(1.0);
            baseline.stroke();

            let points = self.ivars().points.borrow();
            if points.len() < 2 {
                return;
            }
            let (mut lo, mut hi) = points
                .iter()
                .fold((f64::MAX, f64::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            // Keep tiny fluctuations from looking dramatic.
            if hi - lo < 1.0 {
                let mid = (hi + lo) / 2.0;
                lo = mid - 0.5;
                hi = mid + 0.5;
            }
            let pad = 3.0;
            let h = b.size.height - pad * 2.0;
            let step = b.size.width / (points.len() - 1) as f64;
            let path = NSBezierPath::new();
            for (i, &v) in points.iter().enumerate() {
                let p = NSPoint::new(
                    b.origin.x + i as f64 * step,
                    b.origin.y + pad + (v - lo) / (hi - lo) * h,
                );
                if i == 0 {
                    path.moveToPoint(p);
                } else {
                    path.lineToPoint(p);
                }
            }
            match &*self.ivars().color.borrow() {
                Some(c) => c.setStroke(),
                None => NSColor::controlAccentColor().setStroke(),
            }
            path.setLineWidth(1.5);
            path.setLineJoinStyle(NSLineJoinStyle::Round);
            path.stroke();
        }
    }
);

impl SparkView {
    pub fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SparkIvars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(w, h)] };
        pin_size(&this, w, h);
        this
    }

    pub fn set_points(&self, points: Vec<f64>, color: Retained<NSColor>) {
        *self.ivars().points.borrow_mut() = points;
        *self.ivars().color.borrow_mut() = Some(color);
        self.setNeedsDisplay(true);
    }
}

// ---------------------------------------------------------------- CoresView

#[derive(Default)]
pub struct CoresIvars {
    /// (usage 0–100, active?) per core.
    cores: RefCell<Vec<(f64, bool)>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarCoresView"]
    #[ivars = CoresIvars]
    pub struct CoresView;

    unsafe impl NSObjectProtocol for CoresView {}

    impl CoresView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let cores = self.ivars().cores.borrow();
            if cores.is_empty() {
                return;
            }
            let gap = 3.0;
            let n = cores.len() as f64;
            let w = ((b.size.width - gap * (n - 1.0)) / n).max(1.0);
            let active = NSColor::systemPurpleColor();
            let idle = active.colorWithAlphaComponent(0.45);
            for (i, &(usage, is_active)) in cores.iter().enumerate() {
                let x = b.origin.x + i as f64 * (w + gap);
                let track = NSRect::new(NSPoint::new(x, b.origin.y), NSSize::new(w, b.size.height));
                NSColor::quaternaryLabelColor().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(track, 2.0, 2.0).fill();
                let h = (b.size.height * usage / 100.0).clamp(0.0, b.size.height);
                if h > 0.5 {
                    let fill = NSRect::new(NSPoint::new(x, b.origin.y), NSSize::new(w, h));
                    if is_active { active.setFill() } else { idle.setFill() }
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(fill, 2.0, 2.0).fill();
                }
            }
        }
    }
);

impl CoresView {
    pub fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CoresIvars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(w, h)] };
        pin_size(&this, w, h);
        this
    }

    pub fn set_cores(&self, cores: Vec<(f64, bool)>) {
        *self.ivars().cores.borrow_mut() = cores;
        self.setNeedsDisplay(true);
    }
}

// ---------------------------------------------------------------- DaysView

#[derive(Default)]
pub struct DaysIvars {
    /// (label under the bar, height 0–1, highlighted?) per day, oldest first.
    days: RefCell<Vec<(String, f64, bool)>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarDaysView"]
    #[ivars = DaysIvars]
    pub struct DaysView;

    unsafe impl NSObjectProtocol for DaysView {}

    impl DaysView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let days = self.ivars().days.borrow();
            if days.is_empty() {
                return;
            }
            let label_h = 14.0;
            let chart_h = b.size.height - label_h;
            let gap = 6.0;
            let n = days.len() as f64;
            let w = ((b.size.width - gap * (n - 1.0)) / n).max(1.0);
            let accent = NSColor::controlAccentColor();
            let soft = accent.colorWithAlphaComponent(0.45);
            let font = objc2_app_kit::NSFont::systemFontOfSize(9.0);
            // The days rise one after another as the page shows.
            let last = crate::anim::at(0.15 + (n - 1.0) * 0.06, 0.6);
            if last < 1.0 {
                crate::anim::again(self);
            }
            for (i, (label, frac, hot)) in days.iter().enumerate() {
                let x = b.origin.x + i as f64 * (w + gap);
                let y = b.origin.y + label_h;
                let track = NSRect::new(NSPoint::new(x, y), NSSize::new(w, chart_h));
                NSColor::quaternaryLabelColor().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(track, 2.0, 2.0).fill();
                let rise = crate::anim::at(0.15 + i as f64 * 0.06, 0.6);
                let h = (chart_h * frac * rise).clamp(0.0, chart_h);
                if h > 0.5 {
                    let fill = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h.max(2.0)));
                    if *hot { accent.setFill() } else { soft.setFill() }
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(fill, 2.0, 2.0).fill();
                }
                let color = if *hot { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
                let text = crate::app::attributed(label, &color, &font);
                let size = text.size();
                text.drawAtPoint(NSPoint::new(x + (w - size.width) / 2.0, b.origin.y));
            }
        }
    }
);

impl DaysView {
    pub fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DaysIvars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(w, h)] };
        pin_size(&this, w, h);
        this
    }

    pub fn set_days(&self, days: Vec<(String, f64, bool)>) {
        *self.ivars().days.borrow_mut() = days;
        self.setNeedsDisplay(true);
    }
}

// ---------------------------------------------------------------- StackBarsView

/// How long the history bars take to fill in; the total counts up with them.
pub const STACK_SECS: f64 = 2.0;

#[derive(Default)]
pub struct StackBarsIvars {
    /// Per day, each series' height as a share of the tallest day.
    days: RefCell<Vec<Vec<f64>>>,
    colors: RefCell<Vec<Retained<NSColor>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AISlopeStackBarsView"]
    #[ivars = StackBarsIvars]
    pub struct StackBarsView;

    unsafe impl NSObjectProtocol for StackBarsView {}

    impl StackBarsView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let days = self.ivars().days.borrow();
            let colors = self.ivars().colors.borrow();
            if days.is_empty() {
                return;
            }
            let n = days.len() as f64;
            let gap = if n <= 31.0 { 2.0 } else if n <= 92.0 { 1.0 } else { 0.0 };
            let w = ((b.size.width - gap * (n - 1.0)) / n).max(0.5);
            // A faint floor, so empty days still read as days.
            NSColor::quaternaryLabelColor().setFill();
            NSBezierPath::fillRect(NSRect::new(b.origin, NSSize::new(b.size.width, 1.0)));
            // The days fill in from the left, slowly and then faster, as the page shows.
            let reach = crate::anim::speed_up(0.1, STACK_SECS) * (n + 4.0);
            if reach < n + 4.0 {
                crate::anim::again(self);
            }
            for (i, parts) in days.iter().enumerate() {
                let x = b.origin.x + i as f64 * (w + gap);
                let mut y = b.origin.y;
                let grow = crate::anim::out((reach - i as f64) / 4.0);
                for (part, color) in parts.iter().zip(colors.iter()) {
                    let h = (b.size.height * part * grow).clamp(0.0, b.size.height);
                    if h < 0.5 {
                        continue;
                    }
                    color.setFill();
                    NSBezierPath::fillRect(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)));
                    y += h;
                }
            }
        }
    }
);

impl StackBarsView {
    pub fn new(mtm: MainThreadMarker, w: f64, h: f64, colors: Vec<Retained<NSColor>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(StackBarsIvars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(w, h)] };
        pin_size(&this, w, h);
        *this.ivars().colors.borrow_mut() = colors;
        this
    }

    pub fn set_days(&self, days: Vec<Vec<f64>>) {
        *self.ivars().days.borrow_mut() = days;
        self.setNeedsDisplay(true);
    }
}

// ---------------------------------------------------------------- HeatView

/// Rows in a heat map: the days of a week.
const HEAT_ROWS: usize = 7;
const HEAT_GAP: f64 = 2.0;

#[derive(Default)]
pub struct HeatIvars {
    /// Week by week, Monday first: how heavy each day was (0–1), None for days to come.
    cells: RefCell<Vec<Option<f64>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AISlopeHeatView"]
    #[ivars = HeatIvars]
    pub struct HeatView;

    unsafe impl NSObjectProtocol for HeatView {}

    impl HeatView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let cells = self.ivars().cells.borrow();
            let cols = cells.len().div_ceil(HEAT_ROWS).max(1) as f64;
            let side = (b.size.width - HEAT_GAP * (cols - 1.0)) / cols;
            let accent = NSColor::controlAccentColor();
            // The squares fill in day by day, slowly and then faster, as the page shows.
            let n = cells.len() as f64;
            let day = crate::anim::speed_up(0.1, STACK_SECS * 0.9) * (n + 5.0);
            if day < n + 5.0 {
                crate::anim::again(self);
            }
            for (i, cell) in cells.iter().enumerate() {
                let Some(level) = cell else { continue };
                let shown = ((day - i as f64) / 5.0).clamp(0.0, 1.0);
                let (col, row) = ((i / HEAT_ROWS) as f64, (i % HEAT_ROWS) as f64);
                let x = b.origin.x + col * (side + HEAT_GAP);
                // Monday at the top.
                let y = b.origin.y + b.size.height - side - row * (side + HEAT_GAP);
                if *level <= 0.0 || shown <= 0.0 {
                    NSColor::quaternaryLabelColor().setFill();
                } else {
                    accent.colorWithAlphaComponent(level * (0.25 + 0.75 * shown)).setFill();
                }
                let r = NSRect::new(NSPoint::new(x, y), NSSize::new(side, side));
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 2.5, 2.5).fill();
            }
        }
    }
);

impl HeatView {
    /// A grid `w` wide for `weeks` weeks; its height follows from square cells.
    pub fn new(mtm: MainThreadMarker, w: f64, weeks: usize) -> Retained<Self> {
        let cols = weeks.max(1) as f64;
        let side = (w - HEAT_GAP * (cols - 1.0)) / cols;
        let h = side * HEAT_ROWS as f64 + HEAT_GAP * (HEAT_ROWS as f64 - 1.0);
        let this = Self::alloc(mtm).set_ivars(HeatIvars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(w, h)] };
        pin_size(&this, w, h);
        this
    }

    pub fn set_cells(&self, cells: Vec<Option<f64>>) {
        *self.ivars().cells.borrow_mut() = cells;
        self.setNeedsDisplay(true);
    }
}

/// Debug aid: when DISKBAR_SNAPSHOT_DIR is set, save a PNG of `view` there.
/// (Screen capture of other apps needs a permission; this renders in-process.)
pub fn debug_snapshot(view: &NSView, name: &str) {
    let Some(dir) = std::env::var_os("DISKBAR_SNAPSHOT_DIR") else { return };
    // Not on screen yet (a popover that hasn't opened): lay it out at its own size.
    if view.window().is_none() {
        view.layoutSubtreeIfNeeded();
        view.setFrameSize(view.fittingSize());
        view.layoutSubtreeIfNeeded();
    }
    let b = view.bounds();
    let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(b) else { return };
    view.cacheDisplayInRect_toBitmapImageRep(b, &rep);
    let props = objc2_foundation::NSDictionary::new();
    let data = unsafe {
        rep.representationUsingType_properties(objc2_app_kit::NSBitmapImageFileType::PNG, &props)
    };
    if let Some(data) = data {
        let path = std::path::Path::new(&dir).join(format!("{name}.png"));
        let _ = std::fs::write(path, data.to_vec());
    }
}

// ---------------------------------------------------------------- BoxView

/// How a `BoxView` paints itself behind its content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BoxStyle {
    /// A white card with a hairline border, 12pt corners.
    #[default]
    Card,
    /// A faint gray fill, 8pt corners (an opened row, a symbol tile).
    Soft,
    /// The pale orange behind a warning symbol, 8pt corners.
    Warn,
    /// The pale red behind an urgent symbol, 8pt corners.
    Bad,
    /// A quiet gray card with a hairline border, 10pt corners (an alert).
    Notice,
    /// An outlined pill (a filter that's off).
    Pill,
    /// A filled dark pill (the filter that's on).
    PillOn,
    /// Nothing but a hairline along the top (a list row).
    Line,
    /// A solid fill edge to edge, no corners (the popover's background).
    Fill,
}

#[derive(Default)]
pub struct BoxIvars {
    style: std::cell::Cell<BoxStyle>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DiskBarBoxView"]
    #[ivars = BoxIvars]
    pub struct BoxView;

    unsafe impl NSObjectProtocol for BoxView {}

    impl BoxView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let style = self.ivars().style.get();
            if style == BoxStyle::Line {
                NSColor::separatorColor().setFill();
                let y = if self.isFlipped() { b.origin.y } else { b.origin.y + b.size.height - 0.5 };
                NSBezierPath::fillRect(NSRect::new(NSPoint::new(b.origin.x, y), NSSize::new(b.size.width, 0.5)));
                return;
            }
            if style == BoxStyle::Fill {
                NSColor::controlBackgroundColor().setFill();
                NSBezierPath::fillRect(b);
                return;
            }
            let r = match style {
                BoxStyle::Card => 12.0,
                BoxStyle::Notice => 10.0,
                BoxStyle::Pill | BoxStyle::PillOn => b.size.height / 2.0,
                _ => 8.0,
            };
            let inset = NSRect::new(
                NSPoint::new(b.origin.x + 0.25, b.origin.y + 0.25),
                NSSize::new(b.size.width - 0.5, b.size.height - 0.5),
            );
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
            let fill = match style {
                BoxStyle::Card => Some(NSColor::controlBackgroundColor()),
                BoxStyle::Soft => Some(NSColor::labelColor().colorWithAlphaComponent(0.05)),
                BoxStyle::Warn => Some(NSColor::systemOrangeColor().colorWithAlphaComponent(0.16)),
                BoxStyle::Bad => Some(NSColor::systemRedColor().colorWithAlphaComponent(0.14)),
                BoxStyle::Notice => Some(NSColor::labelColor().colorWithAlphaComponent(0.04)),
                BoxStyle::PillOn => Some(NSColor::labelColor()),
                _ => None,
            };
            if let Some(f) = fill {
                f.setFill();
                path.fill();
            }
            if matches!(style, BoxStyle::Card | BoxStyle::Pill | BoxStyle::Notice) {
                NSColor::separatorColor().setStroke();
                path.setLineWidth(0.5);
                path.stroke();
            }
        }
    }
);

impl BoxView {
    /// `content` inside a painted box, `pad` (top, left, bottom, right) in.
    pub fn wrap(mtm: MainThreadMarker, content: &NSView, style: BoxStyle, pad: (f64, f64, f64, f64)) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(BoxIvars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: sized_frame(10.0, 10.0)] };
        this.ivars().style.set(style);
        this.setTranslatesAutoresizingMaskIntoConstraints(false);
        content.setTranslatesAutoresizingMaskIntoConstraints(false);
        this.addSubview(content);
        content.topAnchor().constraintEqualToAnchor_constant(&this.topAnchor(), pad.0).setActive(true);
        content.leadingAnchor().constraintEqualToAnchor_constant(&this.leadingAnchor(), pad.1).setActive(true);
        this.bottomAnchor().constraintEqualToAnchor_constant(&content.bottomAnchor(), pad.2).setActive(true);
        this.trailingAnchor().constraintEqualToAnchor_constant(&content.trailingAnchor(), pad.3).setActive(true);
        this
    }

    pub fn set_style(&self, style: BoxStyle) {
        self.ivars().style.set(style);
        self.setNeedsDisplay(true);
    }
}
