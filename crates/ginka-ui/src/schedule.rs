//! The Scheduled place's view model (`docs/ui.md` §3.9): a job as the form
//! holds it, and the words for when it runs and how it went.

use chrono::{DateTime, Datelike as _, Local, TimeZone};
use ginka_protocol::model::{CronJob, CronJobSpec, CronRun, CronRunState, CronScope, CronVia};
use ginka_protocol::provider::AccessMode;
use ginka_protocol::{ProjectName, WorkspaceId};

/// The schedules offered as one click, each with its locale key.
pub const PRESETS: [(&str, &str); 4] = [
    ("schedule.preset.hourly", "0 * * * *"),
    ("schedule.preset.daily", "0 9 * * *"),
    ("schedule.preset.weekdays", "0 9 * * 1-5"),
    ("schedule.preset.weekly", "0 9 * * 1"),
];

/// A job being written. Everything the reader can set, saved or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    /// The job it replaces; `None` while it is a new one.
    pub id: Option<String>,
    pub name: String,
    pub schedule: String,
    pub project: Option<ProjectName>,
    /// One workspace of the project, rather than its own checkout.
    pub workspace: Option<WorkspaceId>,
    pub via: CronVia,
    pub body: String,
    pub agent: String,
    pub model: Option<String>,
    pub access_mode: AccessMode,
}

impl Form {
    /// A new job for `project`, asking `agent`.
    pub fn new(project: Option<ProjectName>, agent: String) -> Self {
        Self {
            id: None,
            name: String::new(),
            schedule: PRESETS[1].1.to_string(),
            project,
            workspace: None,
            via: CronVia::Chat,
            body: String::new(),
            agent,
            model: None,
            access_mode: AccessMode::default(),
        }
    }

    /// A saved job, to be changed.
    pub fn of(job: &CronJob) -> Self {
        let spec = job.spec.clone();
        let (project, workspace) = match spec.scope {
            CronScope::Project { project } => (Some(project), None),
            CronScope::Workspace { workspace } => {
                (workspace.parts().map(|(name, _)| name), Some(workspace))
            }
        };
        Self {
            id: Some(job.id.clone()),
            name: spec.name,
            schedule: spec.schedule,
            project,
            workspace,
            via: spec.via,
            body: spec.body,
            agent: spec.agent,
            model: spec.model,
            access_mode: spec.access_mode,
        }
    }

    /// Aim at another project, whose workspaces are not the last one's.
    pub fn aim(&mut self, project: ProjectName) {
        if self.project.as_ref() != Some(&project) {
            self.project = Some(project);
            self.workspace = None;
        }
    }

    /// Ask another agent, whose models are not the last one's.
    pub fn ask(&mut self, agent: String) {
        if self.agent != agent {
            self.agent = agent;
            self.model = None;
        }
    }

    /// What would be saved, or `None` while something is still missing.
    ///
    /// Whether it is *right* — the schedule above all — is the daemon's to
    /// say; [`next_run`] says it early, beside the field.
    pub fn spec(&self) -> Option<CronJobSpec> {
        let blank = |text: &str| text.trim().is_empty();
        if blank(&self.name) || blank(&self.schedule) || blank(&self.body) {
            return None;
        }
        let scope = match &self.workspace {
            Some(workspace) => CronScope::Workspace {
                workspace: workspace.clone(),
            },
            None => CronScope::Project {
                project: self.project.clone()?,
            },
        };
        Some(CronJobSpec {
            name: self.name.trim().to_string(),
            schedule: self.schedule.trim().to_string(),
            scope,
            via: self.via,
            body: self.body.clone(),
            agent: self.agent.clone(),
            model: self.model.clone(),
            access_mode: self.access_mode,
        })
    }
}

/// When a schedule as typed would next run, or what is wrong with it.
pub fn next_run(schedule: &str, now: i64) -> Result<i64, String> {
    ginka_core::cron::next_after(schedule, now).map_err(|error| error.to_string())
}

/// What a job's row says about where it runs: the project, or the workspace.
pub fn target(job: &CronJob) -> &str {
    match &job.spec.scope {
        CronScope::Project { project } => &project.0,
        CronScope::Workspace { workspace } => &workspace.0,
    }
}

/// A moment on the reader's clock, as short as it can be: the time alone
/// today, the day as well otherwise, the year only when it is another one.
pub fn clock(at: i64, now: i64) -> String {
    clock_in(&Local, at, now)
}

fn clock_in<Z: TimeZone>(zone: &Z, at: i64, now: i64) -> String
where
    Z::Offset: std::fmt::Display,
{
    let read = |seconds: i64| -> Option<DateTime<Z>> { zone.timestamp_opt(seconds, 0).single() };
    let (Some(at), Some(now)) = (read(at), read(now)) else {
        return String::new();
    };
    let format = if at.date_naive() == now.date_naive() {
        "%H:%M"
    } else if at.year() == now.year() {
        "%m/%d %H:%M"
    } else {
        "%Y/%m/%d %H:%M"
    };
    at.format(format).to_string()
}

/// How long a run took: `42s`, `3m`, `2h`. Nothing for one still going, or
/// one that never started.
pub fn took(run: &CronRun) -> Option<String> {
    if matches!(run.state, CronRunState::Skipped | CronRunState::Missed) {
        return None;
    }
    let seconds = (run.ended_at? - run.at).max(0);
    Some(match seconds {
        ..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3_600),
    })
}

/// The locale key for a run's state.
pub fn state_key(state: CronRunState) -> &'static str {
    match state {
        CronRunState::Running => "schedule.state.running",
        CronRunState::Succeeded => "schedule.state.succeeded",
        CronRunState::Failed => "schedule.state.failed",
        CronRunState::Skipped => "schedule.state.skipped",
        CronRunState::Missed => "schedule.state.missed",
    }
}

/// What a run left to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trace {
    Session(ginka_protocol::SessionId),
    Terminal(ginka_protocol::TerminalId),
}

/// What opening a run shows: its conversation, or its terminal while that is
/// still there — which is until the job starts again, so only the latest
/// run that had one.
pub fn trace(runs: &[CronRun], index: usize) -> Option<Trace> {
    let run = runs.get(index)?;
    if let Some(session) = &run.session {
        return Some(Trace::Session(session.clone()));
    }
    let terminal = run.terminal.as_ref()?;
    runs[..index]
        .iter()
        .all(|later| later.terminal.is_none())
        .then(|| Trace::Terminal(terminal.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use ginka_protocol::{SessionId, TerminalId};

    fn form() -> Form {
        let mut form = Form::new(Some(ProjectName("comet".into())), "claude".into());
        form.name = " Nightly ".into();
        form.body = "check the build".into();
        form
    }

    fn run(state: CronRunState, ended_at: Option<i64>) -> CronRun {
        CronRun {
            id: "r".into(),
            job: "j".into(),
            at: 1_000,
            state,
            detail: None,
            session: None,
            terminal: None,
            ended_at,
        }
    }

    #[test]
    fn a_form_is_a_job_once_nothing_is_missing_and_reads_back_the_same() {
        assert_eq!(Form::new(None, "claude".into()).spec(), None);
        let spec = form().spec().unwrap();
        assert_eq!(spec.name, "Nightly");
        let job = CronJob {
            id: "j-1".into(),
            spec: spec.clone(),
            enabled: true,
            next_run: None,
            last_run: None,
        };
        assert_eq!(Form::of(&job).spec(), Some(spec));
        for blank in [
            |form: &mut Form| form.name = " ".into(),
            |form: &mut Form| form.body = "\n".into(),
            |form: &mut Form| form.schedule.clear(),
            |form: &mut Form| form.project = None,
        ] {
            let mut form = form();
            blank(&mut form);
            assert_eq!(form.spec(), None);
        }
    }

    #[test]
    fn a_workspace_goes_with_its_project_and_a_model_with_its_agent() {
        let mut form = form();
        form.workspace = Some(WorkspaceId("comet/harbor".into()));
        form.model = Some("opus".into());
        form.aim(ProjectName("comet".into()));
        form.ask("claude".into());
        assert!(form.workspace.is_some() && form.model.is_some());
        form.aim(ProjectName("other".into()));
        form.ask("codex".into());
        assert!(form.workspace.is_none() && form.model.is_none());
    }

    #[test]
    fn every_preset_is_a_schedule_and_a_typo_says_what_is_wrong() {
        for (key, schedule) in PRESETS {
            assert!(next_run(schedule, 1_798_848_000).is_ok(), "{key}");
        }
        assert!(next_run("61 * * * *", 0).unwrap_err().contains("minute"));
    }

    #[test]
    fn a_time_is_only_as_long_as_it_has_to_be() {
        let tokyo = FixedOffset::east_opt(9 * 3_600).unwrap();
        // 2027-01-02 09:00 in Tokyo.
        let now = 1_798_848_000;
        assert_eq!(clock_in(&tokyo, now + 3_600, now), "10:00");
        assert_eq!(clock_in(&tokyo, now + 86_400, now), "01/03 09:00");
        assert_eq!(clock_in(&tokyo, now - 3 * 86_400, now), "2026/12/30 09:00");
    }

    #[test]
    fn only_a_run_that_ran_and_ended_took_any_time() {
        assert_eq!(took(&run(CronRunState::Running, None)), None);
        assert_eq!(took(&run(CronRunState::Missed, Some(9_000))), None);
        let done =
            |seconds: i64| took(&run(CronRunState::Succeeded, Some(1_000 + seconds))).unwrap();
        assert_eq!(
            [done(42), done(200), done(7_300)],
            ["42s", "3m", "2h"].map(str::to_string)
        );
    }

    #[test]
    fn a_conversation_can_always_be_opened_and_a_terminal_until_the_next() {
        let mut runs: Vec<CronRun> = (0..4).map(|_| run(CronRunState::Failed, None)).collect();
        runs[1].terminal = Some(TerminalId("new".into()));
        runs[2].terminal = Some(TerminalId("old".into()));
        runs[3].session = Some(SessionId("s".into()));
        assert_eq!(trace(&runs, 0), None);
        assert_eq!(
            trace(&runs, 1),
            Some(Trace::Terminal(TerminalId("new".into())))
        );
        assert_eq!(trace(&runs, 2), None, "the later run closed it");
        assert_eq!(trace(&runs, 3), Some(Trace::Session(SessionId("s".into()))));
    }
}
