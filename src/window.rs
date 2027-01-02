//! Opening a window: the main one, and a conversation's own.

use crate::shell::Shell;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, Pixels, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, point, px, size,
};
use gpui_component::Root;

/// Open a window at `bounds`, no narrower than `min_width`, on the shell that
/// `build` makes.
pub fn open(
    bounds: Bounds<Pixels>,
    min_width: Pixels,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<Shell>,
) -> anyhow::Result<AnyWindowHandle> {
    // No title bar of any kind: the columns run to the top of the window and
    // carry their own controls (`docs/ui.md` §3.1). What is left for the
    // platform is the traffic lights, positioned to sit on the same line as
    // those controls.
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: None,
            appears_transparent: true,
            traffic_light_position: Some(point(px(13.), px(15.))),
        }),
        // Our own header strips move the window with `start_window_move`, so
        // AppKit must not also treat them as a system drag region: it would
        // handle double clicks itself and delay every click while it
        // disambiguated them.
        app_owns_titlebar_drag: true,
        window_min_size: Some(size(min_width, px(560.))),
        // What a Linux desktop matches against `ginka.desktop`, and so how
        // the running window gets the installed icon.
        app_id: Some("ginka".into()),
        // The glass surface of docs/ui.md §1: the window is translucent and
        // the desktop behind it is blurred. The theme's `bg.window` carries
        // the alpha, so painting it opaque anywhere would cancel this out.
        window_background: if cfg!(target_os = "macos") {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Blurred
        },
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    };
    let window = cx.open_window(options, |window, cx| {
        let shell = build(window, cx);
        // After the shell, which puts the theme there that it reads.
        #[cfg(target_os = "macos")]
        if crate::backdrop::install(window, cx).is_none() {
            tracing::warn!("AppKit backdrop unavailable, using an opaque window");
            window.set_background_appearance(WindowBackgroundAppearance::Opaque);
        }
        cx.new(|cx| Root::new(shell, window, cx))
    })?;
    Ok(window.into())
}
