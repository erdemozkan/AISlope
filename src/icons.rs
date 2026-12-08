//! The AI tools' own app icons, read from their installed app bundles, so
//! DiskBar shows the same icon as the Dock. A tool without an app installed
//! gets a plain system symbol instead.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSCompositingOperation, NSImage, NSImageScaling, NSImageView, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSDictionary, NSPoint, NSRect, NSSize, NSString};

/// The app bundles a tool may be installed as, first found wins.
fn bundles(tool: &str) -> &'static [&'static str] {
    match tool {
        "Claude" => &["/Applications/Claude.app"],
        "ChatGPT" => &["/Applications/ChatGPT.app", "/Applications/Codex.app"],
        "Antigravity" => &["/Applications/Antigravity.app", "/Applications/Antigravity IDE.app"],
        _ => &[],
    }
}

/// The group a tool, family or app name belongs to: `Claude`, `ChatGPT`,
/// `Antigravity`, or the name itself.
pub fn group(name: &str) -> &str {
    match name {
        "" | "Claude" | "Claude Code" | "Claude desktop app" => "Claude",
        "Codex" | "ChatGPT" | "ChatGPT app" => "ChatGPT",
        "Antigravity" | "Antigravity app" => "Antigravity",
        other => other,
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<String, Retained<NSImage>>> = RefCell::new(HashMap::new());
}

/// The icon for a tool (any name `group` knows), main thread only.
pub fn image(tool: &str) -> Retained<NSImage> {
    let key = group(tool).to_string();
    if let Some(img) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return img;
    }
    let img = bundles(&key)
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(p)))
        .or_else(|| {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("terminal"),
                Some(&NSString::from_str(&key)),
            )
        })
        .unwrap_or_else(NSImage::new);
    CACHE.with(|c| c.borrow_mut().insert(key, img.clone()));
    img
}

/// A fixed-size view showing a tool's icon.
pub fn view(mtm: MainThreadMarker, tool: &str, size: f64) -> Retained<NSImageView> {
    let v = NSImageView::imageViewWithImage(&image(tool), mtm);
    v.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    v.widthAnchor().constraintEqualToConstant(size).setActive(true);
    v.heightAnchor().constraintEqualToConstant(size).setActive(true);
    v.setContentHuggingPriority_forOrientation(1000.0, objc2_app_kit::NSLayoutConstraintOrientation::Horizontal);
    v
}

/// The menu bar symbol: design 3 (a disk platter with a token spark) drawn
/// in one color as a template image, so macOS tints it like its own icons.
/// With `dot`, an orange dot says an alert is waiting; the symbol is then
/// drawn in the menu bar's text color, since a template can't hold a color.
pub fn menu_bar_symbol(dot: bool) -> Retained<NSImage> {
    thread_local! {
        static MADE: RefCell<[Option<Retained<NSImage>>; 2]> = const { RefCell::new([None, None]) };
    }
    if let Some(img) = MADE.with(|m| m.borrow()[dot as usize].clone()) {
        return img;
    }
    let img = draw_menu_bar_symbol(dot);
    MADE.with(|m| m.borrow_mut()[dot as usize] = Some(img.clone()));
    img
}

fn draw_menu_bar_symbol(dot: bool) -> Retained<NSImage> {
    use objc2_app_kit::{NSBezierPath, NSColor, NSGraphicsContext};
    let handler = block2::RcBlock::new(move |_rect: NSRect| -> objc2::runtime::Bool {
        let ink = if dot { NSColor::labelColor() } else { NSColor::blackColor() };
        // The platter: an outer ring, a track, and the hub.
        let ring = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(NSPoint::new(1.75, 1.75), NSSize::new(12.5, 12.5)));
        ring.setLineWidth(1.5);
        ink.setStroke();
        ring.stroke();
        let track = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(NSPoint::new(4.9, 4.9), NSSize::new(6.2, 6.2)));
        track.setLineWidth(1.1);
        track.stroke();
        ink.setFill();
        NSBezierPath::bezierPathWithOvalInRect(NSRect::new(NSPoint::new(7.0, 7.0), NSSize::new(2.0, 2.0))).fill();
        // The token: a four-point spark at the top right, cut out of the ring.
        let star = |cx: f64, cy: f64, r: f64| {
            let p = NSBezierPath::new();
            let w = r * 0.32;
            p.moveToPoint(NSPoint::new(cx, cy + r));
            p.lineToPoint(NSPoint::new(cx + w, cy + w));
            p.lineToPoint(NSPoint::new(cx + r, cy));
            p.lineToPoint(NSPoint::new(cx + w, cy - w));
            p.lineToPoint(NSPoint::new(cx, cy - r));
            p.lineToPoint(NSPoint::new(cx - w, cy - w));
            p.lineToPoint(NSPoint::new(cx - r, cy));
            p.lineToPoint(NSPoint::new(cx - w, cy + w));
            p.closePath();
            p
        };
        if let Some(ctx) = NSGraphicsContext::currentContext() {
            ctx.setCompositingOperation(NSCompositingOperation::Clear);
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(NSPoint::new(10.0, 10.0), NSSize::new(8.0, 8.0))).fill();
            ctx.setCompositingOperation(NSCompositingOperation::SourceOver);
        }
        if dot {
            // The dot sits where the spark is, so the symbol keeps its shape.
            NSColor::systemOrangeColor().setFill();
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(NSPoint::new(11.0, 11.0), NSSize::new(6.5, 6.5))).fill();
        } else {
            star(14.0, 14.0, 3.9).fill();
        }
        objc2::runtime::Bool::YES
    });
    let img = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(18.0, 18.0), false, &handler);
    img.setTemplate(!dot);
    img.setAccessibilityDescription(Some(&NSString::from_str("AI Slope")));
    img
}

/// A tool's icon as a small PNG, base64, for the Claude panel (which can't
/// read app bundles itself). `px` is the drawn size in points.
pub fn png_base64(tool: &str, px: f64) -> Option<String> {
    let src = image(tool);
    let size = NSSize::new(px, px);
    let canvas = NSImage::initWithSize(NSImage::alloc(), size);
    #[allow(deprecated)]
    canvas.lockFocus();
    src.drawInRect_fromRect_operation_fraction(
        NSRect::new(NSPoint::new(0.0, 0.0), size),
        NSRect::ZERO,
        NSCompositingOperation::SourceOver,
        1.0,
    );
    #[allow(deprecated)]
    canvas.unlockFocus();
    let tiff = canvas.TIFFRepresentation()?;
    let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
    Some(base64(&png.to_vec()))
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fall_into_groups() {
        assert_eq!(group("Codex"), "ChatGPT");
        assert_eq!(group("ChatGPT app"), "ChatGPT");
        assert_eq!(group("Antigravity app"), "Antigravity");
        assert_eq!(group(""), "Claude");
        assert_eq!(group("Gemini CLI"), "Gemini CLI");
    }

    /// Writes the menu bar symbol, drawn large, to $ICON_PREVIEW (a look, not a check).
    #[test]
    #[ignore]
    fn preview_the_menu_bar_symbol() {
        let Some(out) = std::env::var_os("ICON_PREVIEW") else { return };
        let src = menu_bar_symbol(std::env::var_os("ICON_DOT").is_some());
        let size = NSSize::new(144.0, 144.0);
        let big = NSImage::initWithSize(NSImage::alloc(), size);
        #[allow(deprecated)]
        big.lockFocus();
        src.drawInRect_fromRect_operation_fraction(NSRect::new(NSPoint::new(0.0, 0.0), size), NSRect::ZERO, NSCompositingOperation::SourceOver, 1.0);
        #[allow(deprecated)]
        big.unlockFocus();
        let rep = NSBitmapImageRep::imageRepWithData(&big.TIFFRepresentation().unwrap()).unwrap();
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.unwrap();
        std::fs::write(out, png.to_vec()).unwrap();
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }
}
