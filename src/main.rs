//! The Ginka desktop app.
//!
//! A viewport onto the daemon. It holds view state and nothing authoritative:
//! closing this window must never lose work, and the agents it was watching
//! keep running without it (`AGENTS.md` rule 1).

// The window's strings come from the workspace's `locales/`; `ginka-core`
// decides which language, because the CLI has to make the same choice without
// linking a UI toolkit.
rust_i18n::i18n!("locales", fallback = "en");

#[cfg(target_os = "macos")]
mod annotation;
mod assets;
#[cfg(target_os = "macos")]
mod backdrop;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod browser;
mod daemon;
mod dock;
mod hosts;
mod inbox;
mod links;
mod lsp;
mod notes;
mod registry;
mod shell;
mod sidebar;
mod surface_dock;
mod surfaces;
#[cfg(all(unix, feature = "ui-debug"))]
mod ui_debug;

// The socket accepts any input on the user's behalf, so it must not be
// possible to ship it by leaving a feature on.
#[cfg(all(feature = "ui-debug", not(debug_assertions)))]
compile_error!("the `ui-debug` feature is for development builds only");

use anyhow::Result;
use ginka_core::{Paths, settings};
use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, point, px, size,
};
use gpui_component::Root;

fn main() -> Result<()> {
    let home = Paths::from_env()?;
    home.ensure()?;
    // A window on another machine is this same app with its own view state.
    let host = ginka_ui::hosts::requested(std::env::args().skip(1))
        .map(|name| hosts::find(&home, &name))
        .transpose()?;
    let paths = match &host {
        Some(host) => hosts::view_state(&home, &host.name)?,
        None => home.clone(),
    };
    // The desktop starts the program again for a link; a window that is there
    // opens it.
    let asked = links::requested(std::env::args().skip(1));
    if !asked.is_empty() && links::deliver(paths.root(), &asked) {
        return Ok(());
    }
    let (link_sender, links) = async_channel::unbounded();
    for link in asked {
        link_sender.try_send(link).ok();
    }
    let _log_guard = ginka_core::logging::init(&paths, "app")?;
    ginka_core::crash::install(paths.logs(), "app");
    let app_settings: settings::AppSettings = settings::load(&paths.app_settings());
    let locale = ginka_core::i18n::init(app_settings.locale.as_deref());
    tracing::info!(%locale, "language");
    #[cfg(all(unix, feature = "ui-debug"))]
    let debug_paths = paths.clone();
    let places = shell::Places {
        home: home.clone(),
        view: paths.clone(),
        host,
        links,
    };

    #[cfg(target_os = "macos")]
    draw_text_unthickened();
    // The browser engine is loaded before the app starts (it re-enters this
    // process's startup for its own helpers) and brought up once the app has
    // made its NSApplication. Outside the bundled app on macOS there is no
    // Chromium to load; the browser surface says so and the rest carries on.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let browser_runtime = gpui_cef::init(gpui_cef::RuntimeOptions {
        cache_path: Some(paths.browser()),
        ..Default::default()
    })
    .map_err(browser_unavailable);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let started_runtime = browser_runtime.clone();
    let application = gpui_platform::application().with_assets(assets::Assets);

    links::listen(paths.root(), link_sender.clone());
    application.on_open_urls(move |urls| {
        for link in links::requested(urls) {
            link_sender.try_send(link).ok();
        }
    });

    application.run(move |cx: &mut App| {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let engine = started_runtime
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|runtime| runtime.start(cx).map_err(|error| error.to_string()));
            if let Err(reason) = &engine {
                tracing::warn!(%reason, "the browser engine is not available");
            }
            cx.set_global(browser::BrowserEngine {
                runtime: started_runtime
                    .as_ref()
                    .ok()
                    .filter(|_| engine.is_ok())
                    .cloned(),
                status: engine,
            });
        }
        gpui_component::init(cx);
        shell::init(cx);
        // The reader's own shortcuts, over the defaults; a file that cannot
        // be used whole is not used at all, and says why in the log.
        match std::fs::read_to_string(home.root().join("keymap.json")) {
            Ok(text) => match ginka_ui::keymap::parse(&text) {
                Ok(overrides) => shell::apply_keymap(cx, &overrides),
                Err(error) => tracing::warn!(%error, "keymap.json was not applied"),
            },
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(%error, "keymap.json could not be read")
            }
            Err(_) => {}
        }
        ginka_ui::theme::apply(ginka_ui::Mode::Dark, cx);
        #[cfg(feature = "github")]
        {
            // The GitHub client binds its own chords, in its own key context.
            e1_views::init(cx);
            // Its tokens are a second global of a different type, read from the
            // same palette, so both apps resolve a colour the same way. Only
            // Ginka's `apply` installs the toolkit's own theme.
            e1_ui::Tokens::install(e1_ui::Mode::Dark, cx);
        }

        cx.spawn(async move |cx| {
            // No title bar of any kind: the columns run to the top of the
            // window and carry their own controls (`docs/ui.md` §3.1). What is
            // left for the platform is the traffic lights, positioned to sit
            // on the same line as those controls.
            let mut options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(13.), px(15.))),
                }),
                // Our own header strips move the window with
                // `start_window_move`, so AppKit must not also treat them as a
                // system drag region: it would handle double clicks itself and
                // delay every click while it disambiguated them.
                app_owns_titlebar_drag: true,
                ..Default::default()
            };
            options.window_min_size = Some(size(ginka_ui::layout::WINDOW_MIN_WIDTH, px(560.)));
            // What a Linux desktop matches against `ginka.desktop`, and so how
            // the running window gets the installed icon.
            options.app_id = Some("ginka".into());
            // The glass surface of docs/ui.md §1: the window is translucent and
            // the desktop behind it is blurred. The theme's `bg.window` carries
            // the alpha, so painting it opaque anywhere would cancel this out.
            options.window_background = if cfg!(target_os = "macos") {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Blurred
            };
            options.window_bounds = Some(cx.update(|cx| {
                WindowBounds::Windowed(Bounds::centered(None, size(px(1440.), px(920.)), cx))
            }));

            cx.open_window(options, |window, cx| {
                #[cfg(target_os = "macos")]
                if backdrop::install(window).is_none() {
                    tracing::warn!("AppKit backdrop unavailable, using an opaque window");
                    window.set_background_appearance(WindowBackgroundAppearance::Opaque);
                }
                // The window opens with no rows and fills in as soon as the
                // daemon answers: starting one takes long enough that waiting
                // for it here would show a blank screen instead of a window.
                let shell = cx.new(|cx| shell::Shell::new(places, app_settings, window, cx));
                #[cfg(all(unix, feature = "ui-debug"))]
                ui_debug::start(&debug_paths, &shell, window, cx);
                cx.new(|cx| Root::new(shell, window, cx))
            })
            .expect("failed to open the main window");

            // Launched from a terminal rather than an app bundle, the window
            // opens behind whatever was frontmost unless we ask for focus.
            cx.update(|cx| cx.activate(true));
        })
        .detach();
    });

    // The message loop is over: the last handle going is what shuts the
    // browser engine down.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Ok(runtime) = browser_runtime {
        runtime.shutdown();
    }
    Ok(())
}

/// Turn off glyph thickening for this app unless the user chose a smoothing
/// level for the whole system (`ginka_ui::theme::font_smoothing_override`).
///
/// The toolkit reads the key once, so this runs before it starts. The app's
/// own value is cleared first so that what is found is the user's system-wide
/// choice, never what an earlier launch wrote here.
#[cfg(target_os = "macos")]
fn draw_text_unthickened() {
    use objc2_foundation::{NSString, NSUserDefaults};

    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str("AppleFontSmoothing");
    defaults.removeObjectForKey(&key);
    let current = defaults
        .objectForKey(&key)
        .map(|_| defaults.integerForKey(&key) as i64);
    if let Some(level) = ginka_ui::theme::font_smoothing_override(current) {
        defaults.setInteger_forKey(level as isize, &key);
    }
}

/// What the browser surface says when the engine did not load. On macOS a
/// missing framework means the app was not started from its bundle, which is
/// worth saying in the user's language rather than as the loader's path.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn browser_unavailable(error: gpui_cef::Error) -> String {
    match error {
        #[cfg(target_os = "macos")]
        gpui_cef::Error::LibraryLoad(_) => rust_i18n::t!("surface.browser.needs_app").to_string(),
        error => error.to_string(),
    }
}
