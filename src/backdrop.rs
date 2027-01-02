//! AppKit backdrop behind GPUI's transparent Metal view.

use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Install once when the window opens. The content view owns the effect and
/// resizes it with the renderer. Keep GPUI above the effect so the
/// menu text and controls never enter the blur pass.
pub(super) fn install(window: &mut gpui::Window, cx: &mut gpui::App) -> Option<()> {
    let mtm = MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // Match the actual renderer, since the browser can own other windows.
    // Compare addresses without dereferencing a borrowed platform pointer.
    let parent = NSApplication::sharedApplication(mtm)
        .windows()
        .iter()
        .filter_map(|window| window.contentView())
        .find(|parent| {
            parent.subviews().iter().any(|child| {
                std::ptr::eq(std::ptr::from_ref(&*child).cast(), handle.ns_view.as_ptr())
            })
        })?;
    // Composite the backdrop and Metal view in the same layer tree.
    parent.setWantsLayer(true);
    let effect = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), parent.bounds());
    effect.setWantsLayer(true);
    set_material(&effect, cx);
    effect.setState(NSVisualEffectState::Active);
    effect.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    parent.addSubview_positioned_relativeTo(&effect, NSWindowOrderingMode::Below, None);
    // AppKit can substitute a different blending mode for some materials.
    if effect.blendingMode() != NSVisualEffectBlendingMode::BehindWindow {
        effect.removeFromSuperview();
        return None;
    }
    tracing::debug!(frame = ?effect.frame(), "installed AppKit behind-window sidebar blur");
    window
        .observe_global::<ginka_ui::Tokens>(cx, move |_, cx| {
            set_material(&effect, cx);
        })
        .detach();
    Some(())
}

// The light Sidebar material adds a dense white wash of its own. HUDWindow
// keeps AppKit's blur with less tint. Leave the dark appearance unchanged.
fn set_material(effect: &NSVisualEffectView, cx: &gpui::App) {
    let material = if ginka_ui::Tokens::global(cx).colors().light() {
        NSVisualEffectMaterial::HUDWindow
    } else {
        NSVisualEffectMaterial::Sidebar
    };
    effect.setMaterial(material);
    effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    tracing::debug!(?material, "updated native sidebar material");
}
