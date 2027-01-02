//! Notes: `docs/ui.md` §3.6.
//!
//! The reader's markdown notebook, kept by the daemon (`ginka notes` and the
//! MCP tools read the same ones). A list column beside the navigation, and the
//! note being written in the centre, with a preview a click away. Saved as it
//! is typed, after a pause: a notebook with a save button is a notebook that
//! loses the last paragraph.

use crate::daemon::DaemonLink;
use ginka_core::notes::NoteFilter;
use ginka_protocol::ProjectName;
use ginka_protocol::model::Note;
use ginka_ui::Tokens;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::text::TextView;
use gpui_component::tooltip::Tooltip;
use gpui_component::{Disableable, Icon, h_flex, v_flex};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How long typing has to pause before the note is written.
const SAVE_AFTER: Duration = Duration::from_millis(600);

pub struct NotesView {
    link: Arc<DaemonLink>,
    /// The project whose notes are listed; every note when `None`.
    project: Option<ProjectName>,
    notes: Vec<Note>,
    /// Exact tag chosen in the list; text search is applied alongside it.
    selected_tag: Option<String>,
    /// The note in the editor. `None` with the editor filled is a new note
    /// that has not been written yet.
    editing: Option<String>,
    search: Entity<InputState>,
    title: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<TextareaState>,
    /// Markdown rendered instead of the source.
    preview: bool,
    /// Bumped on every keystroke; a pending save only writes if it is still
    /// the latest, which is what makes the pause a pause.
    generation: u64,
    /// The delete button was pressed once and waits for the second press.
    removing: bool,
    /// Whether the fields are being filled by the view, not the reader, so
    /// their change events are not saves.
    loading: bool,
    /// A note to put into the fields at the next render, which is the first
    /// place with a window.
    pending: Option<(String, String, String)>,
    /// Whether the editor is open: on a note, or on a new one.
    composing: bool,
    /// Verified images are cached by daemon reference across note switches.
    images: HashMap<String, String>,
    images_loading: HashSet<String>,
    image_busy: bool,
    image_error: Option<String>,
    image_context: u64,
}

impl NotesView {
    /// Put the fields' placeholders in the language the window is now in.
    pub fn retranslate(&self, window: &mut Window, cx: &mut Context<Self>) {
        for (field, key) in [
            (&self.search, "notes.search"),
            (&self.title, "notes.title"),
            (&self.tags, "notes.tags"),
        ] {
            let text = rust_i18n::t!(key).to_string();
            field.update(cx, |field, cx| field.set_placeholder(text, window, cx));
        }
        let text = rust_i18n::t!("notes.body").to_string();
        self.body
            .update(cx, |field, cx| field.set_placeholder(text, window, cx));
    }

    pub fn new(link: Arc<DaemonLink>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(rust_i18n::t!("notes.search").to_string())
        });
        let title = cx.new(|cx| {
            InputState::new(window, cx).placeholder(rust_i18n::t!("notes.title").to_string())
        });
        let tags = cx.new(|cx| {
            InputState::new(window, cx).placeholder(rust_i18n::t!("notes.tags").to_string())
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(rust_i18n::t!("notes.body").to_string())
                .auto_grow(12, 400)
        });
        cx.subscribe(&title, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(cx);
            }
        })
        .detach();
        cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&tags, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(cx);
            }
        })
        .detach();
        cx.subscribe(&body, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(cx);
            }
        })
        .detach();
        Self {
            link,
            project: None,
            notes: Vec::new(),
            selected_tag: None,
            editing: None,
            search,
            title,
            tags,
            body,
            preview: false,
            generation: 0,
            removing: false,
            loading: false,
            pending: None,
            composing: false,
            images: HashMap::new(),
            images_loading: HashSet::new(),
            image_busy: false,
            image_error: None,
            image_context: 0,
        }
    }

    /// List a project's notes — or all of them — and read them again.
    pub fn show_project(&mut self, project: Option<ProjectName>, cx: &mut Context<Self>) {
        if self.project != project {
            self.selected_tag = None;
        }
        self.project = project;
        self.reload(cx);
    }

    /// Read the list again, after a note was made somewhere else.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let project = self.project.clone();
        cx.spawn(async move |this, cx| {
            let notes = cx
                .background_spawn(async move { link.notes(project).await })
                .await;
            this.update(cx, |this, cx| {
                this.notes = notes;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open(&mut self, note: Option<&Note>, cx: &mut Context<Self>) {
        self.image_context = self.image_context.wrapping_add(1);
        self.image_error = None;
        if let Some(note) = note {
            self.load_images(&note.body, cx);
        }
        self.editing = note.map(|note| note.id.clone());
        self.pending = Some(match note {
            Some(note) => (note.title.clone(), note.body.clone(), note.tags.join(", ")),
            None => (String::new(), String::new(), String::new()),
        });
        self.preview = note.is_some_and(|note| !note.body.is_empty());
        self.removing = false;
        self.composing = true;
        cx.notify();
    }

    fn load_images(&mut self, body: &str, cx: &mut Context<Self>) {
        for reference in ginka_ui::notes::image_references(body) {
            if self.images.contains_key(&reference)
                || !self.images_loading.insert(reference.clone())
            {
                continue;
            }
            let link = self.link.clone();
            cx.spawn(async move |this, cx| {
                let loaded = cx
                    .background_spawn({
                        let reference = reference.clone();
                        async move { link.attachment_image(reference).await }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.images_loading.remove(&reference);
                    if let Ok(Some(image)) = loaded {
                        this.images.insert(
                            reference,
                            format!("data:{};base64,{}", image.media_type, image.data_base64),
                        );
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn choose_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_busy {
            return;
        }
        let context = self.image_context;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(rust_i18n::t!("notes.image.choose").to_string().into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                this.update(cx, |this, cx| {
                    if this.image_context == context {
                        this.insert_image(path, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn insert_image(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.image_busy {
            return;
        }
        self.image_busy = true;
        self.image_error = None;
        let context = self.image_context;
        let link = self.link.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let uploaded = cx
                .background_spawn(async move {
                    let metadata = std::fs::metadata(&path).map_err(|error| error.to_string())?;
                    if metadata.len() > ginka_core::files::IMAGE_PREVIEW_LIMIT as u64 {
                        return Err(rust_i18n::t!("notes.image.too_large").to_string());
                    }
                    let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
                    if ginka_core::files::preview_image(&bytes).is_none() {
                        return Err(rust_i18n::t!("notes.image.unsupported").to_string());
                    }
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| "image".to_string());
                    let attachment = link.upload_attachment(name.clone(), bytes).await?;
                    Ok::<_, String>((attachment.reference, name))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.image_busy = false;
                match uploaded {
                    Ok((reference, name)) if this.image_context == context => {
                        let alt = name.replace(['[', ']', '\n', '\r'], "_");
                        this.preview = false;
                        this.body.update(cx, |body, cx| {
                            body.insert(format!("\n![{alt}]({reference})\n"), window, cx)
                        });
                        // Programmatic insertion is silent to InputEvent::Change.
                        this.edited(cx);
                    }
                    Ok(_) => {}
                    Err(error) if this.image_context == context => this.image_error = Some(error),
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The reader typed: write it once they pause.
    fn edited(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.save(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().to_string();
        let body = self.body.read(cx).value().to_string();
        let tags = self.tags.read(cx).value().to_string();
        if self.editing.is_none()
            && title.trim().is_empty()
            && body.trim().is_empty()
            && tags.trim().is_empty()
        {
            return;
        }
        let tags = tags.split(',').map(str::trim).map(str::to_string).collect();
        let link = self.link.clone();
        let id = self.editing.clone();
        let project = self.project.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    link.save_note(id, project, title, body, Some(tags)).await
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(note) = saved {
                    // A new note is this one from now on, or the next pause
                    // would write a second copy of it.
                    if this.editing.is_none() {
                        this.editing = Some(note.id.clone());
                    }
                    this.notes.retain(|known| known.id != note.id);
                    this.notes.insert(0, note);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing.clone() else {
            // A new note nobody wrote anything in: closing it is removing it.
            self.image_context = self.image_context.wrapping_add(1);
            self.image_error = None;
            self.composing = false;
            self.pending = Some((String::new(), String::new(), String::new()));
            cx.notify();
            return;
        };
        if !self.removing {
            self.removing = true;
            cx.notify();
            return;
        }
        let link = self.link.clone();
        self.notes.retain(|note| note.id != id);
        self.image_context = self.image_context.wrapping_add(1);
        self.image_error = None;
        self.editing = None;
        self.pending = Some((String::new(), String::new(), String::new()));
        self.removing = false;
        self.composing = false;
        cx.background_spawn(async move { link.remove_note(id).await })
            .detach();
        cx.notify();
    }

    /// The list column: a heading, the way to write a new one, the notes.
    pub fn list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let query = self.search.read(cx).value().to_string();
        let filter = NoteFilter::new(Some(&query), self.selected_tag.as_deref());
        let visible_notes: Vec<_> = self
            .notes
            .iter()
            .filter(|note| filter.matches(note))
            .collect();
        let available_tags = ginka_ui::notes::available_tags(&self.notes);
        let is_empty = visible_notes.is_empty();
        let heading = self
            .project
            .as_ref()
            .map(|project| project.0.clone())
            .unwrap_or_else(|| rust_i18n::t!("notes.all").to_string());
        v_flex()
            .size_full()
            .bg(tokens.colors().bg_sidebar)
            .border_r_1()
            .border_color(tokens.colors().border_subtle)
            .child(
                h_flex()
                    .h(ginka_ui::layout::HEADER_HEIGHT)
                    .flex_shrink_0()
                    .px_4()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::empty()
                            .path(ginka_ui::assets::icon::NOTEBOOK)
                            .size_4()
                            .text_color(tokens.colors().text_secondary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(rust_i18n::t!("nav.notes").to_string()),
                    )
                    .child(
                        div()
                            .id("note-new")
                            .p_1()
                            .rounded(px(tokens.radius.row))
                            .cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().bg_raised))
                            .tooltip(|window, cx| {
                                Tooltip::new(rust_i18n::t!("notes.new").to_string())
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.open(None, cx)))
                            .child(
                                Icon::empty()
                                    .path(ginka_ui::assets::icon::FILE_PLUS)
                                    .size_4()
                                    .text_color(tokens.colors().text_secondary),
                            ),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .pb_2()
                    .text_size(px(11.5))
                    .text_color(tokens.colors().text_muted)
                    .child(heading),
            )
            .child(div().px_3().pb_2().child(Input::new(&self.search)))
            .when(
                !available_tags.is_empty() || self.selected_tag.is_some(),
                |this| {
                    this.child(
                        h_flex()
                            .id("note-tag-filters")
                            .w_full()
                            .flex_shrink_0()
                            .px_3()
                            .pb_2()
                            .gap_1()
                            .overflow_x_scroll()
                            .child(
                                Button::new("note-tag-all")
                                    .ghost()
                                    .flex_shrink_0()
                                    .when(self.selected_tag.is_none(), |this| {
                                        this.bg(tokens.colors().row_active())
                                    })
                                    .child(if self.selected_tag.is_none() {
                                        format!("✓ {}", rust_i18n::t!("notes.filter.all_tags"))
                                    } else {
                                        rust_i18n::t!("notes.filter.all_tags").to_string()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.selected_tag = None;
                                        cx.notify();
                                    })),
                            )
                            .children(available_tags.into_iter().map(|tag| {
                                let selected = self.selected_tag.as_deref() == Some(tag.as_str());
                                Button::new(SharedString::from(format!("note-tag:{tag}")))
                                    .ghost()
                                    .flex_shrink_0()
                                    .when(selected, |this| {
                                        this.bg(tokens.colors().lit())
                                            .shadow(tokens.colors().lift_shadow())
                                    })
                                    .child(if selected {
                                        format!("✓ {tag}")
                                    } else {
                                        tag.clone()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected_tag = Some(tag.clone());
                                        cx.notify();
                                    }))
                            })),
                    )
                },
            )
            .child(
                v_flex()
                    .id("notes-list")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .children(visible_notes.into_iter().map(|note| {
                        let chosen = self.editing.as_deref() == Some(note.id.as_str());
                        let picked = note.clone();
                        let first_line = note
                            .body
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty() && !line.starts_with('#'))
                            .unwrap_or_default()
                            .to_string();
                        v_flex()
                            .id(SharedString::from(format!("note:{}", note.id)))
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_0p5()
                            .rounded(px(tokens.radius.row))
                            .cursor_pointer()
                            .when(chosen, |this| {
                                this.bg(tokens.colors().lit())
                                    .shadow(tokens.colors().lift_shadow())
                            })
                            .when(!chosen, |this| {
                                this.hover(|this| this.bg(tokens.colors().row_hover()))
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open(Some(&picked), cx)),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(tokens.colors().text_primary)
                                            .truncate()
                                            .child(if note.title.is_empty() {
                                                rust_i18n::t!("notes.untitled").to_string()
                                            } else {
                                                note.title.clone()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(tokens.colors().text_muted)
                                            .child(ginka_ui::workspace::relative_age(
                                                crate::daemon::now(),
                                                note.updated_at,
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(tokens.colors().text_muted)
                                    .truncate()
                                    .child(first_line),
                            )
                            .when(!note.tags.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(tokens.colors().text_secondary)
                                        .truncate()
                                        .child(note.tags.join(" · ")),
                                )
                            })
                    }))
                    .children(is_empty.then(|| {
                        div()
                            .px_3()
                            .py_4()
                            .text_size(px(12.5))
                            .text_color(tokens.colors().text_muted)
                            .child(if query.trim().is_empty() && self.selected_tag.is_none() {
                                rust_i18n::t!("notes.empty").to_string()
                            } else {
                                rust_i18n::t!("notes.no_matches").to_string()
                            })
                    })),
            )
    }

    /// The editor, in the centre column.
    pub fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some((title, body, tags)) = self.pending.take() {
            self.loading = true;
            self.title
                .update(cx, |state, cx| state.set_value(title, window, cx));
            self.body
                .update(cx, |state, cx| state.set_value(body, window, cx));
            self.tags
                .update(cx, |state, cx| state.set_value(tags, window, cx));
            self.loading = false;
        }
        let tokens = Tokens::global(cx).clone();
        if !self.composing {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(
                    div()
                        .text_size(px(15.))
                        .text_color(tokens.colors().text_secondary)
                        .child(rust_i18n::t!("notes.pick").to_string()),
                )
                .child(
                    div()
                        .id("note-new-centre")
                        .px_3()
                        .py_1p5()
                        .rounded(px(tokens.radius.control()))
                        .bg(tokens.colors().row_active())
                        .text_size(px(12.5))
                        .text_color(tokens.colors().text_primary)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.open(None, cx)))
                        .child(rust_i18n::t!("notes.new").to_string()),
                )
                .into_any_element();
        }
        let preview = self.preview;
        let body_text = self.body.read(cx).value().to_string();
        let segment = |id: &'static str, label: String, on: bool| {
            ginka_ui::chrome::segment(id, label, on, cx)
        };

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(ginka_ui::layout::HEADER_HEIGHT)
                    .flex_shrink_0()
                    .px_4()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(div().flex_1())
                    .child(
                        ginka_ui::chrome::segmented(cx)
                            .child(
                                segment(
                                    "note-edit",
                                    rust_i18n::t!("notes.edit").to_string(),
                                    !preview,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.preview = false;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                segment(
                                    "note-preview",
                                    rust_i18n::t!("notes.preview").to_string(),
                                    preview,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.preview = true;
                                        let body = this.body.read(cx).value().to_string();
                                        this.load_images(&body, cx);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(
                        Button::new("note-insert-image")
                            .ghost()
                            .disabled(self.image_busy)
                            .label(rust_i18n::t!("notes.image.insert").to_string())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_image(window, cx)),
                            ),
                    )
                    .child(
                        div()
                            .id("note-remove")
                            .px_2()
                            .py_0p5()
                            .rounded(px(tokens.radius.control()))
                            .text_size(px(11.5))
                            .cursor_pointer()
                            .when(self.removing, |this| {
                                this.bg(tokens.colors().status_error.opacity(0.22))
                            })
                            .hover(|this| this.bg(tokens.colors().row_hover()))
                            .text_color(if self.removing {
                                tokens.colors().text_primary
                            } else {
                                tokens.colors().text_muted
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.remove(cx)))
                            .child(if self.removing {
                                rust_i18n::t!("notes.remove.confirm").to_string()
                            } else {
                                rust_i18n::t!("notes.remove").to_string()
                            }),
                    ),
            )
            .child(
                v_flex()
                    .id("note-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(720.))
                            .mx_auto()
                            .px_6()
                            .py_5()
                            .gap_3()
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(Input::new(&self.title).appearance(false)),
                            )
                            .child(Input::new(&self.tags))
                            .when_some(self.image_error.clone(), |this, error| {
                                this.child(div().text_color(tokens.colors().status_error).child(
                                    format!("{}: {error}", rust_i18n::t!("notes.image.error")),
                                ))
                            })
                            .child(if preview {
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(22.4))
                                    .text_color(tokens.colors().text_primary)
                                    .child(
                                        TextView::markdown(
                                            "note-markdown",
                                            ginka_ui::notes::markdown_with_images(
                                                &body_text,
                                                &self.images,
                                            ),
                                        )
                                        .selectable(true),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .text_size(px(14.))
                                    .child(Textarea::new(&self.body).appearance(false))
                                    .into_any_element()
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for NotesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.list(cx);
        let editor = self.editor(window, cx);
        h_flex()
            .size_full()
            .child(
                div()
                    .w(ginka_ui::layout::PLACE_PANE_WIDTH)
                    .h_full()
                    .flex_shrink_0()
                    .child(list),
            )
            .child(div().flex_1().min_w_0().h_full().child(editor))
    }
}
