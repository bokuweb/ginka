//! JSON settings files: the app's `~/.ginka/app.json` and the daemon's
//! `~/.ginka/settings.json`, loaded leniently and saved atomically.

use anyhow::{Context, Result};
use ginka_protocol::provider::{AccessMode, ProviderKind, ProviderModel};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Settings the UI owns: `~/.ginka/app.json`.
///
/// Split from the daemon's settings deliberately — the daemon runs headless in
/// CI and on machines with no display, and must not carry window geometry or a
/// theme choice around with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppSettings {
    /// Light, dark, or following the system.
    pub appearance: Appearance,
    /// The reader's theme for a light window, by its file's name in `themes/`;
    /// `None` is the one that comes with Ginka.
    pub light_theme: Option<String>,
    /// The same for a dark window.
    pub dark_theme: Option<String>,
    /// Whether the session sidebar is shown; global across workspaces.
    pub sidebar_open: bool,
    /// Sidebar width in logical pixels; widths of 420 and more were saved for
    /// the two-column navigator and are replaced by the default on restore.
    pub sidebar_width: f32,
    /// Surface-panel visibility for a workspace with no saved layout of its own.
    pub right_panel_open: bool,
    /// Surface-panel width in logical pixels, for a workspace with no saved layout.
    pub right_panel_width: f32,
    /// Terminal-dock visibility for a workspace with no saved layout of its own.
    pub terminal_dock_open: bool,
    /// Terminal-dock height in logical pixels, for a workspace with no saved layout.
    pub terminal_dock_height: f32,
    /// Right-panel and terminal arrangement keyed by immutable workspace id.
    pub workspace_layouts: BTreeMap<String, WorkspaceLayoutSettings>,
    /// Sidebar folder visibility, scoped by immutable project name and exact label.
    pub collapsed_workspace_folders: CollapsedWorkspaceFolders,
    /// Projects closed to their heading in the sidebar, by immutable name.
    pub collapsed_projects: BTreeSet<String>,
    /// Restored on launch when the workspace still exists.
    pub last_workspace: Option<String>,
    /// BCP-47 tag; `None` follows the system locale.
    pub locale: Option<String>,
    /// Last explicitly selected model per provider, restored by the composer.
    pub recent_models: BTreeMap<String, String>,
    /// The agent the last conversation was started with, which the next one
    /// starts with too.
    pub recent_agent: Option<String>,
    /// Last non-default effort and tier per provider/model pair.
    pub recent_model_options: BTreeMap<String, RecentModelOptions>,
    /// Last access mode picked, for the next conversation. Its word rather
    /// than the mode, so that one this build does not know costs the choice
    /// and not the whole file.
    pub recent_access: Option<String>,
    /// Tell the desktop when an agent finishes, fails or needs the reader
    /// while the window is not the one in front.
    pub notifications: bool,
    /// Play a sound with each notification — a different one for done,
    /// asked and failed.
    pub notification_sounds: bool,
    /// The conversations open as tabs across the centre column, by
    /// workspace id, left to right. Restored where the workspace still exists.
    pub open_tabs: Vec<String>,
    /// Projects whose desktop notifications are muted, by name, with the
    /// Unix second the mute ends — `i64::MAX` until it is lifted. A mute
    /// that has run out is simply ignored.
    pub muted_projects: BTreeMap<String, i64>,
    /// How much of what an agent does is shown beside what it says.
    pub steps: Steps,
    /// Draw the formulas of an answer rather than show their TeX.
    pub math: bool,
}

impl AppSettings {
    /// What the window of another machine starts from the first time: how the
    /// reader likes a window, and nothing about this machine's workspaces.
    pub fn for_another_machine(&self) -> Self {
        Self {
            appearance: self.appearance,
            light_theme: self.light_theme.clone(),
            dark_theme: self.dark_theme.clone(),
            locale: self.locale.clone(),
            sidebar_open: self.sidebar_open,
            sidebar_width: self.sidebar_width,
            right_panel_width: self.right_panel_width,
            terminal_dock_height: self.terminal_dock_height,
            notifications: self.notifications,
            notification_sounds: self.notification_sounds,
            steps: self.steps,
            math: self.math,
            ..Self::default()
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            appearance: Appearance::System,
            light_theme: None,
            dark_theme: None,
            // The defaults in docs/ui.md §2.
            sidebar_open: true,
            sidebar_width: 288.0,
            // Closed until they have something in them: the right panel's
            // surfaces and the terminal both land in M3, and two empty panels
            // either side of the conversation is a worse first impression than
            // a window that is only what works.
            right_panel_open: false,
            right_panel_width: 420.0,
            terminal_dock_open: false,
            terminal_dock_height: 220.0,
            workspace_layouts: BTreeMap::new(),
            collapsed_workspace_folders: CollapsedWorkspaceFolders::default(),
            collapsed_projects: BTreeSet::new(),
            last_workspace: None,
            locale: None,
            recent_models: BTreeMap::new(),
            recent_agent: None,
            recent_model_options: BTreeMap::new(),
            recent_access: None,
            notifications: true,
            notification_sounds: true,
            open_tabs: Vec::new(),
            muted_projects: BTreeMap::new(),
            steps: Steps::All,
            math: true,
        }
    }
}

/// How much of an agent's work a conversation shows while it is going on. A
/// finished turn folds to one line whatever this says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Steps {
    /// Every step as it is taken.
    #[default]
    All,
    /// The one being taken and those that failed.
    Failed,
    /// None, nor what the agent says on the way: only its answer.
    Hidden,
}

/// Collapsed sidebar folders, independent of workspace and branch metadata.
/// Labels are case-sensitive and project-local; reopening removes the saved key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CollapsedWorkspaceFolders(BTreeMap<String, BTreeSet<String>>);

impl CollapsedWorkspaceFolders {
    /// Whether the exact folder is collapsed outside an active search.
    pub fn is_collapsed(&self, project: &ginka_protocol::ProjectName, folder: &str) -> bool {
        self.0
            .get(&project.0)
            .is_some_and(|folders| folders.contains(folder))
    }

    /// Save the explicit visibility preference without changing project metadata.
    pub fn set_collapsed(
        &mut self,
        project: &ginka_protocol::ProjectName,
        folder: &str,
        collapsed: bool,
    ) {
        if collapsed {
            self.0
                .entry(project.0.clone())
                .or_default()
                .insert(folder.to_owned());
        } else if let Some(folders) = self.0.get_mut(&project.0) {
            folders.remove(folder);
            if folders.is_empty() {
                self.0.remove(&project.0);
            }
        }
    }
}

/// The parts of the window arrangement that belong to one workspace.
///
/// Sidebar state stays global because it is navigation across workspaces;
/// surfaces and terminals describe the workspace currently being inspected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceLayoutSettings {
    /// Whether the surface panel is visible.
    pub right_panel_open: bool,
    /// Remembered surface-panel width in logical pixels.
    pub right_panel_width: f32,
    /// Whether the terminal dock is visible.
    pub terminal_dock_open: bool,
    /// Remembered terminal-dock height in logical pixels.
    pub terminal_dock_height: f32,
    /// Stable lowercase name of the selected surface, if one is selected.
    pub active_surface: Option<String>,
    /// Daemon terminal ids shown in the left and right split panes.
    pub terminal_split: Option<[String; 2]>,
    /// Daemon terminal id that receives keyboard input after restoration.
    pub terminal_active: Option<String>,
    /// How the surfaces are arranged in the right panel: which are open, in
    /// which tab group, and how the groups split the panel.
    pub surface_dock: Option<SurfaceArrangement>,
}

/// A saved arrangement of the right panel's surfaces.
///
/// Surfaces are stored by their stable key rather than as a UI type, so this
/// crate stays free of the window's vocabulary; the UI drops a key it does
/// not know when it restores the arrangement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SurfaceArrangement {
    /// Groups side by side, or one above another.
    Split {
        /// Whether the children are stacked top to bottom.
        vertical: bool,
        /// The groups or further splits, in order.
        children: Vec<SurfaceArrangement>,
        /// Each child's size in logical pixels, where one was dragged to.
        #[serde(default)]
        sizes: Vec<Option<f32>>,
    },
    /// Surfaces sharing one area as tabs.
    Tabs {
        /// The surfaces' keys, in tab order.
        surfaces: Vec<String>,
        /// The index of the tab in front.
        #[serde(default)]
        active: usize,
    },
}

impl Default for WorkspaceLayoutSettings {
    fn default() -> Self {
        Self {
            right_panel_open: false,
            right_panel_width: 420.0,
            terminal_dock_open: false,
            terminal_dock_height: 220.0,
            active_surface: None,
            terminal_split: None,
            terminal_active: None,
            surface_dock: None,
        }
    }
}

impl AppSettings {
    /// Remember what the next conversation's agent may touch.
    pub fn remember_access(&mut self, mode: AccessMode) {
        self.recent_access = Some(mode.as_str().to_string());
    }

    /// The access mode last picked, or the default.
    pub fn recent_access(&self) -> AccessMode {
        self.recent_access
            .as_deref()
            .and_then(AccessMode::parse)
            .unwrap_or_default()
    }

    /// Remember a model choice for the next conversation on `provider`.
    pub fn remember_model(&mut self, provider: impl Into<String>, model: impl Into<String>) {
        self.recent_models.insert(provider.into(), model.into());
    }

    /// Return a provider to choosing its own model.
    pub fn forget_model(&mut self, provider: &str) {
        self.recent_models.remove(provider);
    }

    /// The remembered model only while the provider still advertises it.
    ///
    /// Catalogues change independently of the app. Returning `None` for a
    /// removed id lets the provider choose its current default instead of
    /// repeatedly launching a model that no longer exists.
    pub fn recent_model<'a>(&'a self, provider: &str, models: &[ProviderModel]) -> Option<&'a str> {
        self.recent_models
            .get(provider)
            .filter(|recent| {
                models
                    .iter()
                    .any(|model| model.id.as_str() == recent.as_str())
            })
            .map(String::as_str)
    }

    /// Remember effort and tier for one provider/model pair.
    pub fn remember_model_options(
        &mut self,
        provider: &str,
        model: &str,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
    ) {
        self.recent_model_options.insert(
            model_options_key(provider, model),
            RecentModelOptions {
                reasoning_effort,
                service_tier,
            },
        );
    }

    /// Recent options filtered against what this catalogue still accepts.
    pub fn recent_model_options(
        &self,
        provider: &str,
        model: &ProviderModel,
    ) -> RecentModelOptions {
        let Some(recent) = self
            .recent_model_options
            .get(&model_options_key(provider, &model.id))
        else {
            return RecentModelOptions::default();
        };
        RecentModelOptions {
            reasoning_effort: recent
                .reasoning_effort
                .as_ref()
                .filter(|effort| model.supports_reasoning_effort(effort))
                .cloned(),
            service_tier: recent
                .service_tier
                .as_ref()
                .filter(|tier| model.supports_service_tier(tier))
                .cloned(),
        }
    }
}

/// Recent non-default choices for one provider/model pair.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecentModelOptions {
    /// Last reasoning level selected for the model.
    pub reasoning_effort: Option<String>,
    /// Last service tier selected for the model.
    pub service_tier: Option<String>,
}

fn model_options_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// Which palette the window draws; stored as `light`, `dark` or `system`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    /// Always the light palette.
    Light,
    /// Always the dark palette.
    Dark,
    /// Follow the operating system's appearance, switching when it does.
    #[default]
    System,
}

/// Settings the daemon owns: `~/.ginka/settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonSettings {
    /// 0 asks the OS for a free port; the chosen one is published in
    /// `daemon.json` for the app and CLI to find.
    pub port: u16,
    /// How often worktrees are reconciled against git, in seconds.
    pub sync_interval_secs: u64,
    /// How often branch/CI status is polled, in seconds.
    pub status_poll_secs: u64,
    /// Days of task and usage history to keep.
    pub retention_days: u32,
    /// How many checkpoints a workspace keeps.
    ///
    /// Each one holds a commit alive, so an old workspace accumulates objects
    /// git would otherwise collect. Rewinding is a thing done to recent work:
    /// past this many turns the reader is reading history, not undoing it.
    pub checkpoint_limit: u32,
    /// Keep the machine awake while an agent is working: Orca's
    /// "caffeinate". An agent left running when the lid closes is an agent
    /// that stops halfway; one that has finished lets the machine sleep again.
    /// macOS only (`caffeinate -i -w <pid>`); ignored elsewhere.
    pub keep_awake: bool,
    /// Offer, in an empty composer, what the user might say next once a turn
    /// has ended. Off until asked for: each suggestion is a small request on
    /// the user's plan.
    pub suggest_prompts: bool,
    /// Find conversations and files by what they mean, with a model that runs
    /// on this machine ([`crate::similar`]). Off until asked for: it downloads
    /// some 150 MB and keeps a few cores busy while it reads everything once.
    pub similar_search: bool,
    /// When a turn is refused by a usage limit whose reset time is known,
    /// hold the queue — with a "continue" prompt in it if it was empty — and
    /// let it go once the window resets (MonoCode's auto-resume). The held
    /// queue shows when it will resume, and holding it by hand cancels that.
    pub resume_after_limit: bool,
    /// Archive a workspace nothing has happened in for this many days; 0
    /// leaves that to the user. A message brings it back.
    pub archive_idle_days: u32,
    /// Archive a workspace once its pull request is merged or closed and it
    /// has been quiet for an hour. A message brings it back.
    pub archive_closed_pull_requests: bool,
    /// Remove the folder of a workspace that has been archived, and quiet, for
    /// this many days; 0 keeps them all. Only one Ginka made, and only when
    /// nothing in it would be lost ([`crate::cleanup`]). Its branch and
    /// conversations stay, and restoring it makes the folder again.
    pub cleanup_archived_days: u32,
    /// Fetch the public rate table, at most daily, to price the turns a
    /// vendor does not (§3.3 N13). Off, costs are only what vendors report.
    pub fetch_rates: bool,
    /// What the user says models cost, by model id, for the turns no vendor
    /// prices. Wins over the public table.
    pub model_prices: BTreeMap<String, ginka_protocol::model::ModelPrice>,
    /// Models counted and priced as another, by model id.
    pub model_aliases: BTreeMap<String, String>,
    /// Models the user added, by driver id: ones an agent takes but does not
    /// list. Offered beside what it does.
    pub added_models: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Models the user marked, by driver id: offered before the others.
    pub favorite_models: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Read Claude Code's and Codex's own session logs for what agents run
    /// outside Ginka spent, so Reports covers the whole plan. Read only.
    pub scan_vendor_logs: bool,
    /// Providers the user has switched off. Absent means enabled, so the file
    /// stays empty until someone actually turns something off.
    pub disabled_providers: Vec<ProviderKind>,
    /// Per-agent overrides, keyed by driver id (`claude`, `codex`, …).
    ///
    /// A user whose agent CLI is version-managed, behind a wrapper script or
    /// pointed at a gateway configures it here; an id this build has no driver
    /// for is ignored rather than refused, so a settings file can outlive the
    /// build that reads it.
    pub agents: BTreeMap<String, AgentSettings>,
    /// The agents installed from the ACP registry, by their id there
    /// (`crate::acp_registry`). Written by installing one.
    pub acp_agents: BTreeMap<String, AcpAgentSettings>,
    /// Logins beyond each provider's own, keyed by account id
    /// (`docs/accounts.md` §3). A provider's default account is never here:
    /// it is the vendor's own home, configured by `agents` above.
    pub accounts: BTreeMap<String, AccountSettings>,
    /// Account selected for future sessions, keyed by provider id.
    ///
    /// Missing means the provider's system default. Existing sessions keep
    /// the account recorded on them when this changes.
    pub active_accounts: BTreeMap<String, ginka_protocol::AccountId>,
    /// Chat connectors: which platforms the daemon listens to, in which
    /// channels, and who may speak (`docs/connectors.md` §4.2). Tokens are
    /// never here.
    pub connectors: crate::connector::ConnectorsSettings,
    /// The MCP servers every agent is given when it starts
    /// (`crate::tools`): Ginka's own bridge, zvec-grep where a workspace is
    /// indexed, and the user's own.
    pub tools: crate::tools::ToolSettings,
}

impl DaemonSettings {
    /// False only when the provider is in `disabled_providers`; every provider
    /// is enabled by default.
    pub fn is_enabled(&self, provider: ProviderKind) -> bool {
        !self.disabled_providers.contains(&provider)
    }

    /// Enable or disable a provider. Re-enabling removes the entry rather than
    /// leaving a tombstone, so the file only ever records real choices.
    pub fn set_enabled(&mut self, provider: ProviderKind, enabled: bool) {
        if enabled {
            self.disabled_providers.retain(|kind| *kind != provider);
        } else if !self.disabled_providers.contains(&provider) {
            self.disabled_providers.push(provider);
        }
    }

    /// Where a provider's CLI actually is, when autodetection cannot find it.
    ///
    /// Agent CLIs are installed through version managers, nix profiles and
    /// plain checkouts; without this, a failed probe is a dead end with no way
    /// out from inside the app (`docs/roadmap.md` §3.3 N14).
    pub fn binary_override(&self, provider: ProviderKind) -> Option<&Path> {
        self.agents
            .get(provider.as_str())
            .and_then(|agent| agent.program.as_deref())
            .map(Path::new)
    }

    /// `None` clears the override and returns the provider to autodetection.
    pub fn set_binary_override(&mut self, provider: ProviderKind, path: Option<PathBuf>) {
        let entry = self
            .agents
            .entry(provider.as_str().to_string())
            .or_default();
        entry.program = path.map(|path| path.to_string_lossy().into_owned());
        if entry.program.is_none() && entry.env.is_empty() && entry.transport.is_none() {
            self.agents.remove(provider.as_str());
        }
    }
}

/// How to run one agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentSettings {
    /// The binary to run instead of the driver's default.
    pub program: Option<String>,
    /// Environment for the agent's process, on top of the inherited one.
    pub env: BTreeMap<String, String>,
    /// How a turn talks to the agent, where there is a choice. Codex runs
    /// over its app server, which can ask before it acts; `"exec"` goes back
    /// to `codex exec`, which cannot, for when the server misbehaves.
    pub transport: Option<String>,
}

/// One agent installed from the ACP registry: the release, and how it is run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpAgentSettings {
    /// What it is called.
    pub name: String,
    /// The release installed.
    pub version: String,
    /// The program, by its whole path.
    pub program: String,
    /// What makes it speak ACP.
    #[serde(default)]
    pub args: Vec<String>,
    /// The environment the registry says it needs.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Whether it can pick a conversation up again. One that cannot is told
    /// what was said so far on every turn.
    #[serde(default)]
    pub remembers: bool,
}

impl AcpAgentSettings {
    /// The command that starts it.
    pub fn command(&self) -> crate::driver::CommandSpec {
        let mut command =
            crate::driver::CommandSpec::new(&self.program).args(self.args.iter().cloned());
        for (key, value) in &self.env {
            command = command.env(key, value);
        }
        command
    }
}

/// One login of one provider, beyond the provider's own.
///
/// Its directory is `~/.ginka/accounts/<id>/`, derived from the id, unless the
/// user named one that already holds a login ([`Self::home`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSettings {
    /// The vendor this login belongs to.
    pub provider: ProviderKind,
    /// What the chip says.
    pub label: String,
    /// Environment for this account's processes, applied after the
    /// provider's own and before the session's. The same escape hatch as
    /// [`AgentSettings::env`], and where a key goes if the user wants one
    /// attached to one login rather than to every session of a provider.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// A directory the user already keeps this login in, instead of Ginka's
    /// own for the id. Never deleted with the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<std::path::PathBuf>,
    /// Whether the login reads and writes the provider's default
    /// conversations (`docs/accounts.md` §4.1). Absent means it does not,
    /// which is what an account made before this existed is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            port: 0,
            sync_interval_secs: 15,
            status_poll_secs: 60,
            retention_days: 30,
            checkpoint_limit: 200,
            keep_awake: true,
            suggest_prompts: false,
            similar_search: false,
            resume_after_limit: true,
            archive_idle_days: 0,
            archive_closed_pull_requests: false,
            cleanup_archived_days: 0,
            fetch_rates: true,
            model_prices: BTreeMap::new(),
            model_aliases: BTreeMap::new(),
            added_models: BTreeMap::new(),
            favorite_models: BTreeMap::new(),
            scan_vendor_logs: true,
            disabled_providers: Vec::new(),
            agents: BTreeMap::new(),
            acp_agents: BTreeMap::new(),
            accounts: BTreeMap::new(),
            active_accounts: BTreeMap::new(),
            connectors: crate::connector::ConnectorsSettings::default(),
            tools: crate::tools::ToolSettings::default(),
        }
    }
}

/// Read a settings file, falling back to defaults.
///
/// A missing file is normal (first run). A *corrupt* file is not silently
/// replaced: we log loudly and use defaults for this session, so a syntax error
/// in a hand-edited file never destroys the rest of the user's configuration.
pub fn load<T: Default + serde::de::DeserializeOwned>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(error) => {
                tracing::error!(
                    path = %path.display(),
                    %error,
                    "settings file is not valid; using defaults for this session without \
                     overwriting the file"
                );
                T::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => T::default(),
        Err(error) => {
            tracing::error!(path = %path.display(), %error, "could not read settings");
            T::default()
        }
    }
}

/// Write settings atomically, so a crash mid-write cannot truncate the file,
/// and for the user alone: an agent's environment and an MCP server's headers
/// can hold keys.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(value)?;
    let temp = path.with_extension("json.tmp");
    write_private(&temp, &text).with_context(|| format!("writing {}", temp.display()))?;
    std::fs::rename(&temp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    // One left over from a crash keeps the mode it had.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_machines_window_looks_the_same_and_knows_none_of_our_workspaces() {
        let here = AppSettings {
            appearance: Appearance::Light,
            locale: Some("ja".into()),
            last_workspace: Some("comet/harbor".into()),
            open_tabs: vec!["comet/harbor".into()],
            ..Default::default()
        };
        let there = here.for_another_machine();
        assert_eq!(there.appearance, Appearance::Light);
        assert_eq!(there.locale.as_deref(), Some("ja"));
        assert_eq!(there.last_workspace, None);
        assert!(there.open_tabs.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn settings_are_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for left_over in [&path, &path.with_extension("json.tmp")] {
            std::fs::write(left_over, "{}").unwrap();
            std::fs::set_permissions(left_over, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        save(&path, &DaemonSettings::default()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_panels_that_have_nothing_in_them_start_closed() {
        let settings = AppSettings::default();
        assert!(settings.sidebar_open, "the workspace list is the way in");
        assert!(!settings.right_panel_open);
        assert!(!settings.terminal_dock_open);
        // Their sizes are remembered even while they are closed, so opening
        // one does not start from a default width.
        assert!(settings.right_panel_width > 0.);
        assert!(settings.terminal_dock_height > 0.);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let loaded: AppSettings = load(&tmp.path().join("absent.json"));
        assert_eq!(loaded, AppSettings::default());
    }

    #[test]
    fn collapsed_folders_restore_exact_project_local_labels() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        let comet = ginka_protocol::ProjectName("comet".into());
        let aurora = ginka_protocol::ProjectName("aurora".into());
        let mut settings = AppSettings::default();
        settings
            .collapsed_workspace_folders
            .set_collapsed(&comet, "Review/調査", true);
        settings
            .collapsed_workspace_folders
            .set_collapsed(&aurora, "Review", true);
        save(&path, &settings).unwrap();
        let restored: AppSettings = load(&path);
        assert_eq!(restored, settings);
        let folders = &restored.collapsed_workspace_folders;
        assert!(folders.is_collapsed(&comet, "Review/調査"));
        assert!(!folders.is_collapsed(&aurora, "Review/調査"));
        assert!(!folders.is_collapsed(&comet, "review/調査"));
        settings
            .collapsed_workspace_folders
            .set_collapsed(&comet, "Review/調査", false);
        save(&path, &settings).unwrap();
        let restored: AppSettings = load(&path);
        assert!(
            !restored
                .collapsed_workspace_folders
                .is_collapsed(&comet, "Review/調査")
        );
        assert!(
            restored
                .collapsed_workspace_folders
                .is_collapsed(&aurora, "Review")
        );
        let json = serde_json::to_value(&restored).unwrap();
        assert_eq!(
            json["collapsed_workspace_folders"],
            serde_json::json!({"aurora": ["Review"]})
        );
    }

    #[test]
    fn legacy_settings_open_all_folders_without_losing_other_preferences() {
        let restored: AppSettings =
            serde_json::from_str(r#"{"appearance":"dark","sidebar_open":false}"#).unwrap();
        assert_eq!(restored.appearance, Appearance::Dark);
        assert!(!restored.sidebar_open);
        assert_eq!(
            restored.collapsed_workspace_folders,
            CollapsedWorkspaceFolders::default()
        );
    }

    #[test]
    fn round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        let settings = AppSettings {
            appearance: Appearance::Dark,
            sidebar_width: 310.0,
            ..AppSettings::default()
        };
        save(&path, &settings).unwrap();
        assert_eq!(load::<AppSettings>(&path), settings);
    }

    #[test]
    fn workspace_layouts_round_trip_without_overwriting_each_other() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        let mut settings = AppSettings::default();
        settings.workspace_layouts.insert(
            "comet/main".into(),
            WorkspaceLayoutSettings {
                right_panel_open: true,
                right_panel_width: 560.0,
                terminal_dock_open: false,
                terminal_dock_height: 180.0,
                active_surface: Some("files".into()),
                terminal_split: None,
                terminal_active: None,
                surface_dock: Some(SurfaceArrangement::Split {
                    vertical: true,
                    children: vec![
                        SurfaceArrangement::Tabs {
                            surfaces: vec!["git".into(), "files".into()],
                            active: 1,
                        },
                        SurfaceArrangement::Tabs {
                            surfaces: vec!["browser".into()],
                            active: 0,
                        },
                    ],
                    sizes: vec![Some(320.0), None],
                }),
            },
        );
        settings.workspace_layouts.insert(
            "comet/review".into(),
            WorkspaceLayoutSettings {
                right_panel_open: false,
                right_panel_width: 360.0,
                terminal_dock_open: true,
                terminal_dock_height: 300.0,
                active_surface: Some("git".into()),
                terminal_split: None,
                terminal_active: None,
                surface_dock: None,
            },
        );

        save(&path, &settings).unwrap();
        let restored: AppSettings = load(&path);
        assert_eq!(restored, settings);
        assert_ne!(
            restored.workspace_layouts["comet/main"],
            restored.workspace_layouts["comet/review"]
        );
    }

    #[test]
    fn a_workspace_terminal_split_round_trips_as_view_state() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        let mut settings = AppSettings::default();
        settings.workspace_layouts.insert(
            "comet/main".into(),
            WorkspaceLayoutSettings {
                terminal_split: Some(["left".into(), "right".into()]),
                terminal_active: Some("right".into()),
                ..WorkspaceLayoutSettings::default()
            },
        );

        save(&path, &settings).unwrap();
        let restored: AppSettings = load(&path);
        assert_eq!(restored, settings);
    }

    #[test]
    fn the_access_mode_picked_is_kept_and_an_unknown_one_is_the_default() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        let mut settings = AppSettings::default();
        assert_eq!(settings.recent_access(), AccessMode::Ask);
        for mode in AccessMode::ALL {
            settings.remember_access(mode);
            save(&path, &settings).unwrap();
            assert_eq!(load::<AppSettings>(&path).recent_access(), mode);
        }

        std::fs::write(&path, r#"{"recent_access":"later","locale":"ja"}"#).unwrap();
        let loaded: AppSettings = load(&path);
        assert_eq!(loaded.recent_access(), AccessMode::Ask);
        assert_eq!(loaded.locale.as_deref(), Some("ja"));
    }

    #[test]
    fn the_recent_model_is_kept_per_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        let mut settings = AppSettings::default();
        settings.remember_model("codex", "gpt-next");
        settings.remember_model_options(
            "codex",
            "gpt-next",
            Some("high".into()),
            Some("priority".into()),
        );
        save(&path, &settings).unwrap();

        let loaded: AppSettings = load(&path);
        assert_eq!(loaded.recent_models.get("codex"), Some(&"gpt-next".into()));
        assert_eq!(loaded.recent_models.get("claude"), None);
        assert_eq!(
            loaded.recent_model("codex", &[ProviderModel::new("gpt-next", "Next")]),
            Some("gpt-next")
        );
        assert_eq!(
            loaded.recent_model("codex", &[ProviderModel::new("gpt-newer", "Newer")]),
            None,
            "a stale id returns to the provider default"
        );
        let model = ProviderModel::new("gpt-next", "Next").with_reasoning_efforts([
            ginka_protocol::provider::ProviderOption::new("high", "High"),
        ]);
        let options = loaded.recent_model_options("codex", &model);
        assert_eq!(options.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(options.service_tier, None, "removed options are ignored");
    }

    #[test]
    fn corrupt_file_falls_back_without_being_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(load::<AppSettings>(&path), AppSettings::default());
        // The user's file is still theirs to fix.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn an_agent_can_be_pointed_at_another_binary() {
        let settings: DaemonSettings = serde_json::from_str(
            r#"{"agents":{"claude":{"program":"/opt/homebrew/bin/claude",
                 "env":{"ANTHROPIC_BASE_URL":"http://localhost:8080"}}}}"#,
        )
        .expect("agent overrides parse");
        let claude = &settings.agents["claude"];
        assert_eq!(claude.program.as_deref(), Some("/opt/homebrew/bin/claude"));
        assert_eq!(
            claude.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("http://localhost:8080")
        );
    }

    #[test]
    fn an_account_is_a_provider_a_label_and_optionally_its_own_variables() {
        let settings: DaemonSettings = serde_json::from_str(
            r#"{"accounts":{"claude-work":{"provider":"claude","label":"Work",
                 "env":{"ANTHROPIC_BASE_URL":"https://gateway"}},
                 "codex-personal":{"provider":"codex","label":"Personal"}}}"#,
        )
        .expect("accounts parse");
        let work = &settings.accounts["claude-work"];
        assert_eq!(work.provider, ProviderKind::Claude);
        assert_eq!(work.label, "Work");
        assert_eq!(
            work.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://gateway")
        );
        assert!(settings.accounts["codex-personal"].env.is_empty());
        // Absent is how accounts were before they could share, and a file
        // that never said so is written back without saying it.
        assert!(!work.shared);
        assert_eq!(work.home, None);
        let written = serde_json::to_string(work).unwrap();
        assert!(!written.contains("shared") && !written.contains("home"));
    }

    #[test]
    fn a_settings_file_with_no_agents_still_loads() {
        let settings: DaemonSettings = serde_json::from_str("{}").unwrap();
        assert!(settings.agents.is_empty());
    }

    #[test]
    fn unknown_keys_are_rejected_rather_than_ignored() {
        // A typo in a hand-edited settings file should be visible, not silently
        // dropped -- the fallback logs and reports it.
        let parsed = serde_json::from_str::<AppSettings>(r#"{"sidebarWidth": 300}"#);
        assert!(parsed.is_err());
    }
}
