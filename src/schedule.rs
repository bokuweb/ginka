//! Scheduled jobs: `docs/ui.md` §3.9.
//!
//! The jobs the daemon runs by the clock (`docs/cron.md`), in a list column,
//! and the one being written in the centre with its history under it. Saved
//! by a button rather than as it is typed, unlike a note: a half-typed
//! schedule or prompt must not be what runs at nine.

use crate::daemon::{DaemonLink, now};
use ginka_protocol::model::{AgentStatus, CronJob, CronRun, CronRunState, CronVia};
use ginka_protocol::provider::AccessMode;
use ginka_protocol::{ProjectName, WorkspaceId};
use ginka_ui::Tokens;
use ginka_ui::schedule::{self, Form, Trace};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use std::collections::HashMap;
use std::sync::Arc;

/// What the page asks the shell for.
pub enum ScheduleEvent {
    /// Show what a run left: its conversation, or its terminal.
    OpenRun {
        trace: Trace,
        /// Where the job runs, when it can be told from here.
        workspace: Option<WorkspaceId>,
    },
}

impl EventEmitter<ScheduleEvent> for ScheduleView {}

/// A place a job can run: a workspace, and whether it is the project's own
/// checkout.
#[derive(Clone)]
struct Target {
    workspace: WorkspaceId,
    branch: SharedString,
    checkout: bool,
}

pub struct ScheduleView {
    link: Arc<DaemonLink>,
    jobs: Vec<CronJob>,
    /// Whether the daemon has answered yet: an empty list before that is not
    /// "no jobs".
    loaded: bool,
    projects: Vec<ProjectName>,
    targets: Vec<Target>,
    agents: Vec<AgentStatus>,
    /// The job in the centre, as the fields have it. `None` is no job.
    form: Option<Form>,
    /// Changes not saved, kept while the reader looks at another job.
    drafts: HashMap<Option<String>, Form>,
    /// The runs of the job in the centre, newest first.
    runs: Vec<CronRun>,
    name: Entity<InputState>,
    schedule: Entity<InputState>,
    body: Entity<TextareaState>,
    /// The form to put into the fields at the next render, which is the
    /// first place with a window.
    filling: bool,
    /// Whether the delete button waits for its second press.
    removing: bool,
    /// A request is on its way; the buttons wait for it.
    busy: bool,
    /// What the daemon last refused, in its own words.
    error: Option<String>,
}

impl ScheduleView {
    pub fn new(link: Arc<DaemonLink>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(rust_i18n::t!("schedule.name").to_string())
        });
        let schedule = cx.new(|cx| InputState::new(window, cx).placeholder("0 9 * * 1-5"));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(rust_i18n::t!("schedule.body").to_string())
                .auto_grow(4, 16)
        });
        for field in [&name, &schedule] {
            cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.typed(cx);
                }
            })
            .detach();
        }
        cx.subscribe(&body, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.typed(cx);
            }
        })
        .detach();
        Self {
            link,
            jobs: Vec::new(),
            loaded: false,
            projects: Vec::new(),
            targets: Vec::new(),
            agents: Vec::new(),
            form: None,
            drafts: HashMap::new(),
            runs: Vec::new(),
            name,
            schedule,
            body,
            filling: false,
            removing: false,
            busy: false,
            error: None,
        }
    }

    /// Read everything the page draws again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (jobs, projects, rows, agents) = cx
                .background_spawn(async move {
                    (
                        link.cron_jobs().await,
                        link.projects().await,
                        link.workspaces(now()).await,
                        link.agents().await,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.targets = rows
                    .into_iter()
                    .filter(|row| !row.archived)
                    .map(|row| Target {
                        checkout: projects.iter().any(|project| project.path == row.path),
                        workspace: row.workspace,
                        branch: row.branch,
                    })
                    .collect();
                this.projects = projects.into_iter().map(|project| project.name).collect();
                this.agents = agents;
                // A daemon that did not answer has not said there are none.
                if let Some(jobs) = jobs {
                    this.jobs = jobs;
                    this.loaded = true;
                }
                this.leave_removed(cx);
                this.reload_runs(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A job removed by another client is not one to go on editing.
    fn leave_removed(&mut self, cx: &mut Context<Self>) {
        let known = |id: &Option<String>| {
            id.as_ref()
                .is_none_or(|id| self.jobs.iter().any(|job| &job.id == id))
        };
        if self.loaded && self.form.as_ref().is_some_and(|form| !known(&form.id)) {
            self.form = None;
            self.runs.clear();
            cx.notify();
        }
    }

    fn reload_runs(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.form.as_ref().and_then(|form| form.id.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = id.clone();
            let runs = cx
                .background_spawn(async move { link.cron_runs(asked).await })
                .await;
            this.update(cx, |this, cx| {
                let showing = this.form.as_ref().and_then(|form| form.id.as_ref());
                if showing == Some(&id) {
                    this.runs = runs;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The saved job the form is about.
    fn saved(&self) -> Option<&CronJob> {
        let id = self.form.as_ref()?.id.as_ref()?;
        self.jobs.iter().find(|job| &job.id == id)
    }

    /// Whether the form holds anything that is not saved.
    fn is_changed(&self) -> bool {
        match (&self.form, self.saved()) {
            (Some(form), Some(job)) => form != &Form::of(job),
            (Some(form), None) => !form.name.is_empty() || !form.body.is_empty(),
            (None, _) => false,
        }
    }

    /// Put a job in the centre, or a new one, keeping what was unsaved.
    fn open(&mut self, form: Form, cx: &mut Context<Self>) {
        if self.is_changed()
            && let Some(left) = self.form.take()
        {
            self.drafts.insert(left.id.clone(), left);
        }
        let form = self.drafts.remove(&form.id).unwrap_or(form);
        self.form = Some(form);
        self.runs.clear();
        self.removing = false;
        self.error = None;
        self.filling = true;
        self.reload_runs(cx);
        cx.notify();
    }

    /// Start writing a new job, aimed at the project the window was on.
    fn open_new(&mut self, cx: &mut Context<Self>) {
        let agent = self
            .agents
            .iter()
            .find(|agent| agent.is_ready())
            .map(|agent| agent.id.clone())
            .unwrap_or_else(|| "claude".to_string());
        self.open(Form::new(self.projects.first().cloned(), agent), cx);
    }

    /// Read the text fields into the form.
    fn typed(&mut self, cx: &mut Context<Self>) {
        // While they are being filled, they still hold the last job's text.
        if self.filling {
            return;
        }
        let name = self.name.read(cx).value().to_string();
        let schedule = self.schedule.read(cx).value().to_string();
        let body = self.body.read(cx).value().to_string();
        if let Some(form) = self.form.as_mut() {
            form.name = name;
            form.schedule = schedule;
            form.body = body;
            cx.notify();
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut Form), cx: &mut Context<Self>) {
        if let Some(form) = self.form.as_mut() {
            change(form);
            self.removing = false;
            cx.notify();
        }
    }

    /// Ask the daemon for something, and show its refusal if it refuses.
    fn act<T: Send + 'static>(
        &mut self,
        request: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = cx.background_spawn(request).await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match answer {
                    Ok(answer) => then(this, answer, cx),
                    Err(error) => this.error = Some(error),
                }
                this.reload(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.clone() else {
            return;
        };
        let Some(spec) = form.spec() else {
            return;
        };
        let link = self.link.clone();
        let id = form.id.clone();
        self.act(
            async move { link.save_cron_job(id, spec).await },
            move |this, job, _| {
                match this.jobs.iter_mut().find(|known| known.id == job.id) {
                    Some(known) => *known = job.clone(),
                    None => this.jobs.push(job.clone()),
                }
                // Left for another job while it was being saved.
                if this.drafts.get(&form.id) == Some(&form) {
                    this.drafts.remove(&form.id);
                }
                // Only if it is still the one on screen, and not typed in
                // since: the answer must not take back a keystroke.
                if this.form.as_ref() == Some(&form) {
                    this.form = Some(Form::of(&job));
                    this.filling = true;
                } else if let Some(now) = this.form.as_mut()
                    && now.id == form.id
                {
                    now.id = Some(job.id);
                }
            },
            cx,
        );
    }

    fn set_enabled(&mut self, id: String, enabled: bool, cx: &mut Context<Self>) {
        let link = self.link.clone();
        self.act(
            async move { link.enable_cron_job(id, enabled).await },
            |_, _, _| {},
            cx,
        );
    }

    fn run_now(&mut self, id: String, cx: &mut Context<Self>) {
        let link = self.link.clone();
        self.act(async move { link.run_cron_job(id).await }, |_, _, _| {}, cx);
    }

    /// Delete the job, on the second press. A new one is only dropped.
    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref() else {
            return;
        };
        let Some(id) = form.id.clone() else {
            self.form = None;
            cx.notify();
            return;
        };
        if !self.removing {
            self.removing = true;
            cx.notify();
            return;
        }
        self.removing = false;
        let link = self.link.clone();
        let gone = id.clone();
        self.act(
            async move { link.remove_cron_job(id).await },
            move |this, _, _| {
                this.jobs.retain(|job| job.id != gone);
                this.drafts.remove(&Some(gone.clone()));
                if this.form.as_ref().and_then(|form| form.id.as_ref()) == Some(&gone) {
                    this.form = None;
                    this.runs.clear();
                }
            },
            cx,
        );
    }

    /// Where the saved job runs, as a workspace the window can show.
    fn workspace_of_job(&self) -> Option<WorkspaceId> {
        let form = Form::of(self.saved()?);
        form.workspace.or_else(|| {
            let project = form.project?;
            self.targets
                .iter()
                .find(|target| {
                    target.checkout
                        && target
                            .workspace
                            .parts()
                            .is_some_and(|(name, _)| name == project)
                })
                .map(|target| target.workspace.clone())
        })
    }

    // -- drawing -----------------------------------------------------------

    /// The list column: a heading, the way to write a new job, the jobs.
    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let time = now();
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
                            .path(ginka_ui::assets::icon::CLOCK)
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
                            .child(rust_i18n::t!("nav.schedule").to_string()),
                    )
                    .child(
                        div()
                            .id("schedule-new")
                            .p_1()
                            .rounded(px(tokens.radius.row))
                            .cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().bg_raised))
                            .tooltip(|window, cx| {
                                Tooltip::new(rust_i18n::t!("schedule.new").to_string())
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.open_new(cx)))
                            .child(
                                Icon::new(IconName::Plus)
                                    .size_4()
                                    .text_color(tokens.colors().text_secondary),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("schedule-list")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .children(self.jobs.iter().map(|job| self.row(job, time, cx)))
                    .children((self.loaded && self.jobs.is_empty()).then(|| {
                        div()
                            .px_3()
                            .py_4()
                            .text_size(px(12.5))
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("schedule.empty").to_string())
                    })),
            )
    }

    /// One job: its name and when it next runs, then where and how it went.
    fn row(&self, job: &CronJob, time: i64, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let id = Some(job.id.clone());
        let chosen = self.form.as_ref().is_some_and(|form| form.id == id);
        let unsaved = self.drafts.contains_key(&id) || (chosen && self.is_changed());
        let picked = Form::of(job);
        let next = match job.next_run {
            Some(at) => schedule::clock(at, time),
            None => rust_i18n::t!("schedule.paused").to_string(),
        };
        v_flex()
            .id(SharedString::from(format!("job:{}", job.id)))
            .w_full()
            .px_3()
            .py_2()
            .gap_0p5()
            .rounded(px(tokens.radius.row))
            .cursor_pointer()
            .when(chosen, |this| this.bg(tokens.colors().row_active()))
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| {
                let showing = this.form.as_ref().is_some_and(|form| form.id == picked.id);
                if !showing {
                    this.open(picked.clone(), cx);
                }
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if job.enabled {
                                tokens.colors().text_primary
                            } else {
                                tokens.colors().text_muted
                            })
                            .truncate()
                            .child(job.spec.name.clone()),
                    )
                    .children(unsaved.then(|| {
                        div()
                            .text_size(px(11.5))
                            .text_color(tokens.colors().status_attention)
                            .child(rust_i18n::t!("schedule.unsaved").to_string())
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(tokens.colors().text_muted)
                            .child(next),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_size(px(11.5))
                    .text_color(tokens.colors().text_muted)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(schedule::target(job).to_string()),
                    )
                    .children(job.last_run.as_ref().map(|run| {
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(dot(run.state, &tokens))
                            .child(rust_i18n::t!(schedule::state_key(run.state)).to_string())
                    })),
            )
            .into_any_element()
    }

    /// The centre column: the job being written, and its history.
    fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.filling {
            if let Some(form) = self.form.clone() {
                self.name
                    .update(cx, |state, cx| state.set_value(form.name, window, cx));
                self.schedule
                    .update(cx, |state, cx| state.set_value(form.schedule, window, cx));
                self.body
                    .update(cx, |state, cx| state.set_value(form.body, window, cx));
            }
            self.filling = false;
        }
        let tokens = Tokens::global(cx).clone();
        let Some(form) = self.form.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(
                    div()
                        .text_size(px(15.))
                        .text_color(tokens.colors().text_secondary)
                        .child(rust_i18n::t!("schedule.pick").to_string()),
                )
                .child(
                    Button::new("schedule-new-centre")
                        .label(rust_i18n::t!("schedule.new").to_string())
                        .on_click(cx.listener(|this, _, _, cx| this.open_new(cx))),
                )
                .into_any_element();
        };
        let time = now();
        let next = schedule::next_run(&form.schedule, time);
        let header = self.editor_header(&form, next.is_ok(), cx);
        let body = self.fields(&form, next, time, cx);
        v_flex()
            .size_full()
            .child(header)
            .child(
                div()
                    .id("schedule-body")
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
                            .gap_5()
                            .children(self.error.clone().map(|error| {
                                div()
                                    .text_size(px(12.5))
                                    .text_color(tokens.colors().status_error)
                                    .child(error)
                            }))
                            .child(body)
                            .children(form.id.is_some().then(|| self.history(time, cx))),
                    ),
            )
            .into_any_element()
    }

    /// What can be done with the job, in the column's header.
    fn editor_header(
        &self,
        form: &Form,
        schedule_is_valid: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let changed = self.is_changed();
        let can_save = form.spec().is_some() && schedule_is_valid && changed && !self.busy;
        let saved = self.saved().map(|job| (job.id.clone(), job.enabled));
        h_flex()
            .h(ginka_ui::layout::HEADER_HEIGHT)
            .flex_shrink_0()
            .px_4()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(tokens.colors().border_subtle)
            .child(div().flex_1())
            .children(saved.map(|(id, enabled)| {
                let run = id.clone();
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("schedule-run")
                            .ghost()
                            .small()
                            .icon(IconName::Play)
                            .label(rust_i18n::t!("schedule.run").to_string())
                            // It is the saved job that runs, so what is on
                            // screen has to be it.
                            .disabled(self.busy || changed)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.run_now(run.clone(), cx)),
                            ),
                    )
                    .child(
                        Button::new("schedule-enable")
                            .ghost()
                            .small()
                            .label(if enabled {
                                rust_i18n::t!("schedule.pause").to_string()
                            } else {
                                rust_i18n::t!("schedule.resume").to_string()
                            })
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_enabled(id.clone(), !enabled, cx)
                            })),
                    )
            }))
            .child(
                Button::new("schedule-remove")
                    .small()
                    .map(|this| {
                        if self.removing {
                            this.danger()
                        } else {
                            this.ghost()
                        }
                    })
                    .label(if form.id.is_none() {
                        rust_i18n::t!("schedule.discard").to_string()
                    } else if self.removing {
                        rust_i18n::t!("notes.remove.confirm").to_string()
                    } else {
                        rust_i18n::t!("notes.remove").to_string()
                    })
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
            )
            .child(
                Button::new("schedule-save")
                    .primary()
                    .small()
                    .label(rust_i18n::t!("schedule.save").to_string())
                    .disabled(!can_save)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .into_any_element()
    }

    /// Everything the reader can set.
    fn fields(
        &self,
        form: &Form,
        next: Result<i64, String>,
        time: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let chat = form.via == CronVia::Chat;
        let paused = self.saved().is_some_and(|job| !job.enabled);
        let (said, wrong) = match next {
            _ if form.schedule.trim().is_empty() => (String::new(), false),
            Ok(_) if paused => (rust_i18n::t!("schedule.paused").to_string(), false),
            Ok(at) => (
                rust_i18n::t!("schedule.next", at = schedule::clock(at, time)).to_string(),
                false,
            ),
            Err(error) => (error, true),
        };
        let presets = schedule::PRESETS
            .iter()
            .map(|(key, value)| {
                let value = value.to_string();
                let picked = value.clone();
                choice(
                    format!("schedule-preset:{value}"),
                    rust_i18n::t!(*key).to_string(),
                    form.schedule.trim() == value,
                    &tokens,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let picked = picked.clone();
                    this.schedule
                        .update(cx, |state, cx| state.set_value(picked.clone(), window, cx));
                    this.change(|form| form.schedule = picked, cx);
                }))
                .into_any_element()
            })
            .collect();
        let projects = self
            .projects
            .iter()
            .map(|project| {
                let picked = project.clone();
                choice(
                    format!("schedule-project:{project}"),
                    project.0.clone(),
                    form.project.as_ref() == Some(project),
                    &tokens,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let picked = picked.clone();
                    this.change(|form| form.aim(picked), cx);
                }))
                .into_any_element()
            })
            .collect();
        let via = [CronVia::Chat, CronVia::Terminal]
            .into_iter()
            .map(|via| {
                choice(
                    format!("schedule-via:{}", via.as_str()),
                    match via {
                        CronVia::Chat => rust_i18n::t!("schedule.via.chat"),
                        CronVia::Terminal => rust_i18n::t!("schedule.via.terminal"),
                    }
                    .to_string(),
                    form.via == via,
                    &tokens,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.change(|form| form.via = via, cx)))
                .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap_4()
            .child(field(
                rust_i18n::t!("schedule.name").to_string(),
                ginka_ui::field::input(&self.name),
                &tokens,
            ))
            .child(field(
                rust_i18n::t!("schedule.when").to_string(),
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .w(px(180.))
                                    .flex_shrink_0()
                                    .child(ginka_ui::field::input(&self.schedule)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .text_color(if wrong {
                                        tokens.colors().status_error
                                    } else {
                                        tokens.colors().text_secondary
                                    })
                                    .child(said),
                            ),
                    )
                    .child(choices("schedule-presets", presets)),
                &tokens,
            ))
            .child(field(
                rust_i18n::t!("schedule.project").to_string(),
                choices("schedule-projects", projects),
                &tokens,
            ))
            .children(form.project.as_ref().map(|project| {
                field(
                    rust_i18n::t!("schedule.where").to_string(),
                    choices("schedule-targets", self.target_choices(form, project, cx)),
                    &tokens,
                )
            }))
            .child(field(
                rust_i18n::t!("schedule.what").to_string(),
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(choices("schedule-via", via))
                    .child(Textarea::new(&self.body).when(!chat, |this| {
                        this.font_family(gpui_component::Theme::global(cx).mono_font_family.clone())
                    })),
                &tokens,
            ))
            .when(chat, |this| this.children(self.agent_fields(form, cx)))
            .into_any_element()
    }

    /// The project's own checkout, then its other workspaces.
    fn target_choices(
        &self,
        form: &Form,
        project: &ProjectName,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let tokens = Tokens::global(cx).clone();
        let mut offered = vec![(None, rust_i18n::t!("schedule.checkout").to_string())];
        offered.extend(
            self.targets
                .iter()
                .filter(|target| {
                    !target.checkout
                        && target
                            .workspace
                            .parts()
                            .is_some_and(|(name, _)| &name == project)
                })
                .map(|target| (Some(target.workspace.clone()), target.branch.to_string())),
        );
        // A job can name the checkout's workspace, or one since archived:
        // what it is set to is always among the choices.
        if let Some(workspace) = &form.workspace
            && !offered
                .iter()
                .any(|(known, _)| known.as_ref() == Some(workspace))
        {
            offered.push((Some(workspace.clone()), workspace.0.clone()));
        }
        offered
            .into_iter()
            .map(|(workspace, label)| {
                let on = form.workspace == workspace;
                let key = workspace.as_ref().map_or("", |workspace| &workspace.0);
                choice(format!("schedule-target:{key}"), label, on, &tokens)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let workspace = workspace.clone();
                        this.change(|form| form.workspace = workspace, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// Who is asked, on which model, and what they may touch.
    fn agent_fields(&self, form: &Form, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = Tokens::global(cx).clone();
        let agents = self
            .agents
            .iter()
            .filter(|agent| agent.is_ready() || agent.id == form.agent)
            .map(|agent| {
                let id = agent.id.clone();
                choice(
                    format!("schedule-agent:{id}"),
                    agent.display_name.clone(),
                    form.agent == agent.id,
                    &tokens,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let id = id.clone();
                    this.change(|form| form.ask(id), cx);
                }))
                .into_any_element()
            })
            .collect();
        let mut models = vec![(None, rust_i18n::t!("schedule.model.default").to_string())];
        if let Some(agent) = self.agents.iter().find(|agent| agent.id == form.agent) {
            models.extend(
                agent
                    .models
                    .iter()
                    .map(|model| (Some(model.id.clone()), model.label.clone())),
            );
        }
        if let Some(model) = &form.model
            && !models
                .iter()
                .any(|(known, _)| known.as_ref() == Some(model))
        {
            models.push((Some(model.clone()), model.clone()));
        }
        let models = models
            .into_iter()
            .map(|(model, label)| {
                let key = model.as_deref().unwrap_or_default();
                choice(
                    format!("schedule-model:{key}"),
                    label,
                    form.model == model,
                    &tokens,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let model = model.clone();
                    this.change(|form| form.model = model, cx);
                }))
                .into_any_element()
            })
            .collect();
        let access = AccessMode::ALL
            .into_iter()
            .map(|mode| {
                choice(
                    format!("schedule-access:{}", mode.as_str()),
                    crate::shell::access_label(mode),
                    form.access_mode == mode,
                    &tokens,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change(|form| form.access_mode = mode, cx)
                }))
                .into_any_element()
            })
            .collect();
        vec![
            field(
                rust_i18n::t!("schedule.agent").to_string(),
                choices("schedule-agents", agents),
                &tokens,
            )
            .into_any_element(),
            field(
                rust_i18n::t!("schedule.model").to_string(),
                choices("schedule-models", models),
                &tokens,
            )
            .into_any_element(),
            field(
                rust_i18n::t!("schedule.access").to_string(),
                v_flex()
                    .gap_1()
                    .child(choices("schedule-access", access))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(tokens.colors().text_muted)
                            .child(crate::shell::access_note(form.access_mode)),
                    ),
                &tokens,
            )
            .into_any_element(),
        ]
    }

    /// The job's runs, newest first; one that left something opens it.
    fn history(&self, time: i64, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let workspace = self.workspace_of_job();
        let rows = self.runs.iter().enumerate().map(|(index, run)| {
            let trace = schedule::trace(&self.runs, index);
            let workspace = workspace.clone();
            h_flex()
                .id(SharedString::from(format!("run:{}", run.id)))
                .w_full()
                .px_2()
                .py_1p5()
                .gap_3()
                .items_center()
                .rounded(px(tokens.radius.row))
                .text_size(px(12.5))
                .child(
                    div()
                        .w(px(110.))
                        .flex_shrink_0()
                        .text_color(tokens.colors().text_secondary)
                        .child(schedule::clock(run.at, time)),
                )
                .child(
                    h_flex()
                        .w(px(96.))
                        .flex_shrink_0()
                        .gap_1p5()
                        .items_center()
                        .text_color(tokens.colors().text_primary)
                        .child(dot(run.state, &tokens))
                        .child(rust_i18n::t!(schedule::state_key(run.state)).to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(tokens.colors().text_muted)
                        .child(run.detail.clone().unwrap_or_default()),
                )
                .children(schedule::took(run).map(|took| {
                    div()
                        .flex_shrink_0()
                        .text_color(tokens.colors().text_muted)
                        .child(took)
                }))
                .when_some(trace, |this, trace| {
                    this.cursor_pointer()
                        .hover(|this| this.bg(tokens.colors().row_hover()))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ScheduleEvent::OpenRun {
                                trace: trace.clone(),
                                workspace: workspace.clone(),
                            })
                        }))
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .size_3p5()
                                .text_color(tokens.colors().text_muted),
                        )
                })
        });
        v_flex()
            .w_full()
            .pt_4()
            .gap_1()
            .border_t_1()
            .border_color(tokens.colors().border_subtle)
            .child(
                div()
                    .pb_1()
                    .text_size(px(11.5))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("schedule.history").to_string()),
            )
            .children(rows)
            .children(self.runs.is_empty().then(|| {
                div()
                    .text_size(px(12.5))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("schedule.never").to_string())
            }))
            .into_any_element()
    }
}

/// A label over what it names.
fn field(label: String, control: impl IntoElement, tokens: &Tokens) -> Div {
    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(tokens.colors().text_muted)
                .child(label),
        )
        .child(control)
}

/// One of several values, lit when it is the one.
fn choice(id: String, label: String, on: bool, tokens: &Tokens) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .px_2()
        .py_0p5()
        .rounded(px(7.))
        .text_size(px(12.5))
        .cursor_pointer()
        .when(on, |this| this.bg(tokens.colors().row_active()))
        .hover(|this| this.bg(tokens.colors().row_hover()))
        .text_color(if on {
            tokens.colors().text_primary
        } else {
            tokens.colors().text_muted
        })
        .child(label)
}

/// The choices, wrapped, and scrolled past four lines: an agent may offer
/// a hundred models.
fn choices(id: &'static str, offered: Vec<AnyElement>) -> impl IntoElement {
    h_flex()
        .id(id)
        .w_full()
        .max_h(px(108.))
        .gap_1()
        .flex_wrap()
        .overflow_y_scroll()
        .children(offered)
}

fn dot(state: CronRunState, tokens: &Tokens) -> Div {
    div()
        .size(px(7.))
        .flex_shrink_0()
        .rounded_full()
        .bg(match state {
            CronRunState::Running => tokens.colors().status_working,
            CronRunState::Succeeded => tokens.colors().status_done,
            CronRunState::Failed => tokens.colors().status_error,
            CronRunState::Skipped | CronRunState::Missed => tokens.colors().text_muted,
        })
}

impl Render for ScheduleView {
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
