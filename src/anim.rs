//! Short animations when a page comes into view: bars draw in, numbers count
//! up, rows fade in one after another. One clock for the whole popover: `replay` restarts it,
//! and views read where they are from it while drawing. A timer runs only
//! while something is still moving, and with Reduce Motion on nothing moves.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{define_class, msg_send, sel, AllocAnyThread};
use objc2_app_kit::{NSTextField, NSView, NSWorkspace};
use objc2_foundation::{NSObject, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer};

/// How long a row takes to fade in.
const FADE_SECS: f64 = 0.4;

/// How a count runs: slowing to a stop, or slow at first and then faster
/// (with the history bars, which fill in that way).
#[derive(Clone, Copy, PartialEq)]
pub enum Curve {
    Out,
    SpeedUp,
}

struct Count {
    label: Retained<NSTextField>,
    text: String,
    delay: f64,
    dur: f64,
    curve: Curve,
}

thread_local! {
    static START: Instant = Instant::now();
    static EPOCH: Cell<f64> = const { Cell::new(-1e9) };
    static STILL: Cell<bool> = const { Cell::new(false) };
    static MOVING: RefCell<Vec<Retained<NSView>>> = const { RefCell::new(Vec::new()) };
    static COUNTS: RefCell<Vec<Count>> = const { RefCell::new(Vec::new()) };
    static FADES: RefCell<Vec<(Retained<NSView>, f64)>> = const { RefCell::new(Vec::new()) };
    static TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
    static TICKER: RefCell<Option<Retained<Ticker>>> = const { RefCell::new(None) };
    /// Debug aid: DISKBAR_ANIM_AT=0.5 holds every animation at that many
    /// seconds after the page shows, for snapshots of it in motion;
    /// DISKBAR_ANIM_FRAMES starts it held at 0 and `hold` steps it.
    static FROZEN: Cell<Option<f64>> = Cell::new(
        std::env::var("DISKBAR_ANIM_AT").ok().and_then(|v| v.parse().ok())
            .or_else(|| std::env::var_os("DISKBAR_ANIM_FRAMES").map(|_| 0.0)),
    );
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "AISlopeAnimTicker"]
    struct Ticker;

    unsafe impl NSObjectProtocol for Ticker {}

    impl Ticker {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            frame();
        }
    }
);

/// Seconds on the animation clock.
pub fn now() -> f64 {
    START.with(|s| s.elapsed().as_secs_f64())
}

/// Seconds since the page came into view.
fn since() -> f64 {
    FROZEN.with(|f| f.get()).unwrap_or_else(|| now() - EPOCH.with(|e| e.get()))
}

/// Whether nothing should move (Reduce Motion, or a snapshot being taken).
pub fn still() -> bool {
    STILL.with(|s| s.get())
}

/// The page just came into view: everything on it draws in again.
pub fn replay() {
    // A snapshot run shows pages finished, unless DISKBAR_ANIM_AT asks for a moment in motion.
    let snapshot = std::env::var_os("DISKBAR_SNAPSHOT_DIR").is_some() && FROZEN.with(|f| f.get().is_none());
    let reduce = snapshot || NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
    STILL.with(|s| s.set(reduce));
    EPOCH.with(|e| e.set(now()));
    if !reduce {
        start();
    }
}

pub fn out(x: f64) -> f64 {
    1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(3)
}

/// How far along something is that starts `delay` seconds after the page
/// shows and takes `dur`: 0 to 1, slowing to a stop.
pub fn at(delay: f64, dur: f64) -> f64 {
    if still() {
        return 1.0;
    }
    out((since() - delay) / dur)
}

/// Slow at first, then faster: how far along, 0 to 1 (the history bars and calendar).
pub fn speed_up(delay: f64, dur: f64) -> f64 {
    if still() {
        return 1.0;
    }
    ((since() - delay) / dur).clamp(0.0, 1.0).powf(2.4)
}

/// Called from a view's drawRect while it is still moving: draws it again next frame.
pub fn again(view: &NSView) {
    if still() {
        return;
    }
    MOVING.with(|m| m.borrow_mut().push(objc2::Message::retain(view)));
    start();
}

/// Sets a label's text; while the page is drawing in, the first number in
/// it counts up to its value ("12.5M", "$11.97", "8.3 GB").
pub fn count(label: &NSTextField, text: &str, delay: f64, dur: f64, curve: Curve) {
    let moving = !still() && since() < delay + dur && split_number(text).is_some();
    COUNTS.with(|c| {
        let mut c = c.borrow_mut();
        let ptr = label as *const NSTextField;
        c.retain(|k| !std::ptr::eq(&*k.label, ptr));
        if moving {
            c.push(Count { label: objc2::Message::retain(label), text: text.to_string(), delay, dur, curve });
        }
    });
    if moving {
        label.setStringValue(&NSString::from_str(&counted(text, progress(delay, dur, curve))));
        start();
    } else {
        label.setStringValue(&NSString::from_str(text));
    }
}

/// Fades a view in, starting `delay` seconds after the page shows. (Its
/// place is set by the layout, so it fades where it stands.)
pub fn fade_in(view: &NSView, delay: f64) {
    if still() {
        return;
    }
    FADES.with(|f| {
        let mut f = f.borrow_mut();
        f.retain(|(v, _)| !std::ptr::eq(&**v, view));
        f.push((objc2::Message::retain(view), delay));
    });
    place(view, delay);
    start();
}

fn progress(delay: f64, dur: f64, curve: Curve) -> f64 {
    match curve {
        Curve::Out => at(delay, dur),
        Curve::SpeedUp => speed_up(delay, dur),
    }
}

/// Sets a fading view's opacity for now; true once it is fully in.
fn place(view: &NSView, delay: f64) -> bool {
    let p = at(delay, FADE_SECS);
    view.setAlphaValue(p);
    p >= 1.0
}

fn start() {
    if FROZEN.with(|f| f.get().is_some()) || TIMER.with(|t| t.borrow().is_some()) {
        return;
    }
    let ticker = TICKER.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| unsafe { msg_send![Ticker::alloc(), init] })
            .clone()
    });
    let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(1.0 / 60.0, &ticker, sel!(tick:), None, true) };
    // Common modes: it keeps running while the popover is being clicked.
    unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    TIMER.with(|t| *t.borrow_mut() = Some(timer));
}

/// Debug aid: holds every animation at `t` seconds after the page showed,
/// with counting numbers and fading rows put where they are at that moment.
pub fn hold(t: f64) {
    FROZEN.with(|f| f.set(Some(t)));
    frame();
}

fn frame() {
    let views: Vec<_> = MOVING.with(|m| std::mem::take(&mut *m.borrow_mut()));
    let mut seen: Vec<*const NSView> = Vec::new();
    for v in &views {
        let p = &**v as *const NSView;
        if !seen.contains(&p) {
            seen.push(p);
            v.setNeedsDisplay(true);
        }
    }
    let counting = COUNTS.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|k| {
            let p = progress(k.delay, k.dur, k.curve);
            k.label.setStringValue(&NSString::from_str(&if p >= 1.0 { k.text.clone() } else { counted(&k.text, p) }));
            p < 1.0
        });
        !c.is_empty()
    });
    let fading = FADES.with(|f| {
        let mut f = f.borrow_mut();
        f.retain(|(v, delay)| !place(v, *delay));
        !f.is_empty()
    });
    if views.is_empty() && !counting && !fading {
        if let Some(t) = TIMER.with(|t| t.borrow_mut().take()) {
            t.invalidate();
        }
    }
}

/// The text before the first number, the number, its decimals, whether it
/// has thousands commas, and the text after it.
fn split_number(text: &str) -> Option<(&str, f64, usize, bool, &str)> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let bytes = text.as_bytes();
    let mut end = start;
    while end < bytes.len() {
        let c = bytes[end];
        let next_digit = bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
        if c.is_ascii_digit() || ((c == b'.' || c == b',') && next_digit) {
            end += 1;
        } else {
            break;
        }
    }
    let num = &text[start..end];
    let commas = num.contains(',');
    let decimals = num.find('.').map_or(0, |d| num.len() - d - 1);
    let value: f64 = num.replace(',', "").parse().ok()?;
    Some((&text[..start], value, decimals, commas, &text[end..]))
}

/// `text` with its first number at `p` (0 to 1) of its value.
fn counted(text: &str, p: f64) -> String {
    let Some((before, value, decimals, commas, after)) = split_number(text) else { return text.to_string() };
    let mut n = format!("{:.*}", decimals, value * p.clamp(0.0, 1.0));
    if commas {
        let (int, frac) = n.split_at(n.find('.').unwrap_or(n.len()));
        let mut grouped = String::new();
        for (i, ch) in int.chars().enumerate() {
            if i > 0 && (int.len() - i) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(ch);
        }
        n = grouped + frac;
    }
    format!("{before}{n}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_counts_in_the_same_shape() {
        assert_eq!(counted("12.5M", 0.5), "6.2M");
        assert_eq!(counted("12.5M", 1.0), "12.5M");
        assert_eq!(counted("tokens today · $11.97 at API prices", 0.0), "tokens today · $0.00 at API prices");
        assert_eq!(counted("$1,742", 1.0), "$1,742");
        assert_eq!(counted("$1,742", 0.5), "$871");
        assert_eq!(counted("8.3 GB", 1.0), "8.3 GB");
        assert_eq!(counted("…", 0.5), "…");
        // A full stop after a number ends it.
        assert_eq!(counted("3 left.", 1.0), "3 left.");
    }
}
