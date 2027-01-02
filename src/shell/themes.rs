//! Choosing, importing and following the reader's themes (`ginka_ui::themes`).

use super::*;
use ginka_ui::theme::{Theme, ThemeAppearance};
use ginka_ui::themes::{self, Listed};

/// How often the theme on screen is looked at for an edit.
const LOOK: Duration = Duration::from_secs(2);

/// What the shell knows of the reader's themes.
#[derive(Default)]
pub(super) struct Themes {
    pub(super) listed: Vec<Listed>,
    /// The one whose removal waits for a second press.
    removing: Option<String>,
    /// The file on screen and what it was when it was last read.
    seen: Option<Seen>,
}

/// A theme file, and when it was written and how long it is, if it is there.
type Seen = (std::path::PathBuf, Option<(std::time::SystemTime, u64)>);

/// Paint with the theme chosen for what the window looks like. Answers with why
/// it could not be used, if it could not.
pub(super) fn paint(
    paths: &Paths,
    settings: &AppSettings,
    system: gpui::WindowAppearance,
    cx: &mut App,
) -> Option<String> {
    let mode = ginka_ui::Mode::resolve(settings.appearance, system);
    let (theme, problem) = themes::resolve(&paths.themes(), chosen(settings, mode.into()), mode);
    if let Some(problem) = &problem {
        tracing::warn!(%problem, "the chosen theme was not used");
    }
    ginka_ui::theme::apply_theme(theme, cx);
    #[cfg(feature = "github")]
    e1_ui::Tokens::install(
        match mode {
            ginka_ui::Mode::Dark => e1_ui::Mode::Dark,
            ginka_ui::Mode::Light => e1_ui::Mode::Light,
        },
        cx,
    );
    // Every window shows the same theme.
    cx.refresh_windows();
    problem
}

fn chosen(settings: &AppSettings, appearance: ThemeAppearance) -> Option<&str> {
    match appearance {
        ThemeAppearance::Light => settings.light_theme.as_deref(),
        ThemeAppearance::Dark => settings.dark_theme.as_deref(),
    }
}

impl Shell {
    /// Paint again, and say so if the chosen theme cannot be used.
    pub(super) fn repaint(&mut self, window: &Window, cx: &mut Context<Self>) {
        let paths = &self.places.home;
        if let Some(problem) = paint(paths, &self.settings, window.appearance(), cx) {
            self.show_notice(problem, cx);
        }
    }

    /// Use theme `id`, or the one that comes with Ginka, where the window is
    /// `appearance`, and turn to it. Where the system decides which that is, a
    /// theme for the other one waits for it, and the reader is told.
    pub(super) fn choose_theme(
        &mut self,
        id: Option<String>,
        appearance: ThemeAppearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_settings(
            move |settings| {
                let (slot, explicit) = match appearance {
                    ThemeAppearance::Light => {
                        (&mut settings.light_theme, settings::Appearance::Light)
                    }
                    ThemeAppearance::Dark => (&mut settings.dark_theme, settings::Appearance::Dark),
                };
                slot.clone_from(&id);
                if settings.appearance != settings::Appearance::System {
                    settings.appearance = explicit;
                }
            },
            cx,
        );
        sync_native_appearance(self.settings.appearance, cx);
        self.repaint(window, cx);
        if Tokens::global(cx).appearance != appearance {
            let when = match appearance {
                ThemeAppearance::Dark => "settings.themes.when_dark",
                ThemeAppearance::Light => "settings.themes.when_light",
            };
            self.show_notice(rust_i18n::t!(when).to_string(), cx);
        }
    }

    /// Read which themes there are, for the settings and the palette.
    pub(super) fn refresh_themes(&mut self, cx: &mut Context<Self>) {
        self.themes.removing = None;
        let dir = self.places.home.themes();
        cx.spawn(async move |this, cx| {
            let listed = cx.background_spawn(async move { themes::list(&dir) }).await;
            this.update(cx, |this, cx| {
                this.themes.listed = listed;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Paint again whenever the theme on screen is edited, so that an editor,
    /// or an agent, can be at work on it.
    pub(super) fn follow_theme(window: &Window, cx: &mut Context<Self>) {
        let window = window.window_handle();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK).await;
                let on_screen = this.update(cx, |this, cx| {
                    let appearance = Tokens::global(cx).appearance;
                    let id = chosen(&this.settings, appearance)?;
                    // A window of a workspace's own shares the main one's paint.
                    (!this.is_popout()).then(|| themes::path(&this.places.home.themes(), id))?
                });
                let Ok(path) = on_screen else { return };
                let Some(path) = path else { continue };
                let now: Seen = cx
                    .background_spawn(async move {
                        let file = std::fs::metadata(&path).ok();
                        let was = file.and_then(|file| Some((file.modified().ok()?, file.len())));
                        (path, was)
                    })
                    .await;
                let looked = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if this.themes.seen.as_ref() != Some(&now) {
                            this.themes.seen = Some(now);
                            this.repaint(window, cx);
                            this.refresh_themes(cx);
                        }
                    })
                });
                if !matches!(looked, Ok(Ok(()))) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Bring in a theme file the reader picks, and use it.
    fn import_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(rust_i18n::t!("settings.themes.import").to_string().into()),
        });
        let dir = self.places.home.themes();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(from) = paths.into_iter().next() else {
                return;
            };
            let imported = cx
                .background_spawn(async move { themes::import(&dir, &from) })
                .await;
            this.update_in(cx, |this, window, cx| match imported {
                Ok((id, appearance)) => {
                    this.refresh_themes(cx);
                    this.choose_theme(Some(id), appearance, window, cx);
                }
                Err(error) => {
                    let text = rust_i18n::t!("settings.themes.not_imported", error = error);
                    this.show_notice(text.to_string(), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Start a theme from the one on screen, and open its file.
    fn copy_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_screen = Tokens::global(cx).clone();
        let name = rust_i18n::t!("settings.themes.copy_of", name = on_screen.name).to_string();
        let dir = self.places.home.themes();
        match themes::copy(&dir, &on_screen, name) {
            Ok(id) => {
                self.open_theme(&id, cx);
                self.refresh_themes(cx);
                self.choose_theme(Some(id), on_screen.appearance, window, cx);
            }
            Err(error) => self.show_notice(error, cx),
        }
    }

    fn open_theme(&self, id: &str, cx: &App) {
        if let Some(path) = themes::path(&self.places.home.themes(), id) {
            cx.open_with_system(&path);
        }
    }

    /// Delete a theme's file, at the second press.
    fn remove_theme(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.themes.removing.as_deref() != Some(id) {
            self.themes.removing = Some(id.to_string());
            return cx.notify();
        }
        let Some(path) = themes::path(&self.places.home.themes(), id) else {
            return;
        };
        if let Err(error) = std::fs::remove_file(path) {
            return self.show_notice(error.to_string(), cx);
        }
        let gone = Some(id.to_string());
        self.change_settings(
            move |settings| {
                for slot in [&mut settings.light_theme, &mut settings.dark_theme] {
                    slot.take_if(|id| Some(&*id) == gone.as_ref());
                }
            },
            cx,
        );
        self.repaint(window, cx);
        self.refresh_themes(cx);
    }

    /// Settings → Themes: those that come with Ginka and the reader's own.
    pub(super) fn themes_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let button = |id: &str, label: &str| {
            Button::new(SharedString::from(id.to_string()))
                .ghost()
                .compact()
                .small()
                .label(rust_i18n::t!(label).to_string())
        };
        let built_in = [ginka_ui::Mode::Dark, ginka_ui::Mode::Light]
            .map(|mode| (None, Ok(Theme::built_in(mode).tokens)));
        let own = self
            .themes
            .listed
            .iter()
            .map(|listed| (Some(listed.id.clone()), listed.theme.clone()));
        let rows: Vec<AnyElement> = built_in
            .into_iter()
            .chain(own)
            .map(|(id, theme)| {
                let key = id.clone().unwrap_or_else(|| match &theme {
                    Ok(theme) => format!("/{}", theme.name),
                    Err(_) => String::new(),
                });
                let appearance = theme.as_ref().ok().map(|theme| theme.appearance);
                let used = appearance
                    .is_some_and(|appearance| chosen(&self.settings, appearance) == id.as_deref());
                let (name, detail) = match &theme {
                    Ok(theme) => {
                        let kind = match theme.appearance {
                            ThemeAppearance::Dark => "settings.themes.dark",
                            ThemeAppearance::Light => "settings.themes.light",
                        };
                        (theme.name.clone(), rust_i18n::t!(kind).to_string())
                    }
                    Err(error) => (key.clone(), error.clone()),
                };
                let actions =
                    id.clone().map(|id| {
                        let armed = self.themes.removing.as_ref() == Some(&id);
                        let remove = match armed {
                            true => "settings.themes.remove_confirm",
                            false => "settings.themes.remove",
                        };
                        let (opened, removed) = (id.clone(), id.clone());
                        h_flex()
                            .gap_1()
                            .child(
                                button(&format!("theme-open:{id}"), "settings.themes.open")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_theme(&opened, cx);
                                    })),
                            )
                            .child(button(&format!("theme-remove:{id}"), remove).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.remove_theme(&removed, window, cx);
                                }),
                            ))
                    });
                h_flex()
                    .id(SharedString::from(format!("theme:{key}")))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .when_some(appearance, |this, appearance| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().row_hover()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_theme(id.clone(), appearance, window, cx);
                            }))
                    })
                    .child(swatch(theme.as_ref().ok(), &tokens))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(tokens.colors().text_primary)
                                    .truncate()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(tokens.colors().text_muted)
                                    .truncate()
                                    .child(detail),
                            ),
                    )
                    .when(used, |this| {
                        this.child(
                            Icon::new(IconName::Check)
                                .size_4()
                                .text_color(tokens.colors().text_primary),
                        )
                    })
                    .children(actions)
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .py_2()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.themes.note").to_string()),
            )
            .children(rows)
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(
                        button("theme-import", "settings.themes.import").on_click(
                            cx.listener(|this, _, window, cx| this.import_theme(window, cx)),
                        ),
                    )
                    .child(
                        button("theme-copy", "settings.themes.copy").on_click(
                            cx.listener(|this, _, window, cx| this.copy_theme(window, cx)),
                        ),
                    ),
            )
            .into_any_element()
    }
}

/// A theme in small: its ground, and what is written and marked on it.
fn swatch(theme: Option<&Tokens>, tokens: &Tokens) -> gpui::Div {
    let frame = h_flex()
        .flex_shrink_0()
        .w(px(44.))
        .h(px(26.))
        .gap(px(3.))
        .justify_center()
        .rounded(px(tokens.radius.control))
        .border_1()
        .border_color(tokens.colors().border_strong);
    let Some(theme) = theme else {
        return frame.child(
            Icon::new(IconName::TriangleAlert)
                .size_3()
                .text_color(tokens.colors().status_attention),
        );
    };
    let colors = theme.colors();
    frame.bg(colors.reading()).children(
        [
            colors.text_primary,
            colors.accent,
            colors.status_done,
            colors.status_error,
        ]
        .map(|color| div().size(px(6.)).rounded_full().bg(color)),
    )
}
