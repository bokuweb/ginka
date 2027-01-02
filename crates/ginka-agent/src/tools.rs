//! What the agent can do: look around the worktree, change files in it, and
//! run commands.
//!
//! The file tools stay inside the worktree, links followed. A command runs as
//! the user and can reach whatever the user can, which is why commands are
//! asked about in every mode but `auto` and `full`.
//!
//! The tools of MCP servers are here too ([`crate::mcp`]). One that its server
//! says only reads is used freely, and any other is asked about like a
//! command: nobody here knows what it does.
//!
//! A change reads itself back before it reports success. The engine also
//! wants a read of its own after every change; [`SETTLED`] is that read, and
//! says whether anything this agent started is still going on.

use crate::images::Images;
use crate::mcp::{Servers, Tool};
use async_trait::async_trait;
use kirin_core::{
    Error, HarnessControl, Result, ToolCall, ToolFailurePresentation, ToolPolicy, ToolResult,
    ToolSpec, ToolSpecData, Toolbox, Verification, VerificationData,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Reads a file, by lines.
const READ: &str = "read_file";
/// Shows a picture.
const VIEW: &str = "view_image";
/// Lists the worktree's files.
const LIST: &str = "list_files";
/// Searches the worktree's files.
const SEARCH: &str = "search";
/// Writes a whole file.
const WRITE: &str = "write_file";
/// Replaces text in a file.
const EDIT: &str = "edit_file";
/// Runs a command.
const RUN: &str = "run_command";
/// The engine's read after a change.
const SETTLED: &str = "changes_settled";

/// The most text one tool gives the model.
const MOST_OUTPUT: usize = 48 * 1024;
/// The largest file the file tools open.
const LARGEST_FILE: u64 = 4 * 1024 * 1024;
/// How much of a line a search shows.
const LONGEST_LINE: usize = 300;
/// How long a command may take when the model does not say.
const COMMAND_SECONDS: u64 = 120;
/// How long it may say.
const MOST_COMMAND_SECONDS: u64 = 3600;

/// What is done without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Only reading.
    ReadOnly,
    /// Reading, and changing files in the worktree.
    Ask,
    /// Everything.
    Auto,
}

impl Access {
    /// Read the mode as Ginka spells it. Commands have no sandbox here, so
    /// `full` is no more than `auto`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "read-only" => Some(Self::ReadOnly),
            "ask" => Some(Self::Ask),
            "auto" | "full" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// How a call is shown: what the client is told when it starts, and again
/// when it is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// The engine's id for the call.
    pub id: String,
    /// One line saying what it does.
    pub title: String,
    /// The protocol's word for what kind of thing it is.
    pub kind: &'static str,
    /// The exact command, for one that runs.
    pub command: Option<String>,
    /// What would be changed, for one that changes a file, and what an MCP
    /// tool is called with.
    pub change: Option<String>,
    /// The server and the tool, for one of an MCP server's.
    pub tool: Option<(String, String)>,
    /// The machine one of Ginka's own tools is to run on, as the call names
    /// it; absent for this one. An approval is remembered per machine.
    pub host: Option<Value>,
}

/// The client at the other end, as the tools need it.
#[async_trait]
pub trait Client: Send + Sync {
    /// A call has started.
    fn started(&self, call: &Shown);
    /// A call is over, with what it said.
    fn finished(&self, call: &Shown, text: &str, failed: bool);
    /// Ask whether a call may go ahead. Anything but a yes is a no.
    async fn allows(&self, call: &Shown) -> bool;
}

/// What came of a call that did not fail.
struct Done {
    text: String,
    /// Shown as failed, though the model is told what it says: a command
    /// that ran and came back with an error.
    failed: bool,
}

impl From<String> for Done {
    fn from(text: String) -> Self {
        Self {
            text,
            failed: false,
        }
    }
}

/// Why a call did nothing, in words for the model.
type Refusal = String;

/// The commands that are running, by the process group each leads.
#[derive(Debug, Clone, Default)]
pub struct Running {
    processes: Arc<Mutex<Vec<u32>>>,
    /// What has to be over before this process is.
    last: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
}

impl Running {
    /// A process that leads a group of its own.
    pub(crate) fn add(&self, pid: u32) {
        self.processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
    }

    fn remove(&self, pid: u32) {
        let mut running = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        running.retain(|other| *other != pid);
    }

    /// Stop one of them, with what it started.
    pub(crate) fn stop_one(&self, pid: u32) {
        self.remove(pid);
        signal(pid, "TERM");
    }

    /// Do something short that blocks, and have the end wait for it.
    pub(crate) fn before_the_end(&self, last: impl FnOnce() + Send + 'static) {
        let mut threads = self.last.lock().unwrap_or_else(|e| e.into_inner());
        threads.retain(|thread| !thread.is_finished());
        threads.push(std::thread::spawn(last));
    }

    /// Wait for what was begun with [`Running::before_the_end`].
    pub fn finish(&self) {
        let last = std::mem::take(&mut *self.last.lock().unwrap_or_else(|e| e.into_inner()));
        for thread in last {
            let _ = thread.join();
        }
    }

    /// Stop every command, with what each started.
    pub fn stop(&self) {
        let running =
            std::mem::take(&mut *self.processes.lock().unwrap_or_else(|e| e.into_inner()));
        for pid in running {
            signal(pid, "TERM");
        }
    }
}

/// Signal a command's whole group. Through `kill`, as the rest of Ginka does:
/// this workspace has no unsafe code.
fn signal(pid: u32, name: &str) {
    let _ = std::process::Command::new("kill")
        .args([&format!("-{name}"), "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// What the conversation has beside the worktree.
pub struct Given {
    /// Files that came with a prompt, which can be read. A message into the
    /// running turn can add to them.
    pub files: Arc<Mutex<Vec<PathBuf>>>,
    /// Where its pictures are kept.
    pub images: Images,
}

/// The tools of one turn.
pub struct Tools {
    root: PathBuf,
    /// The project's other folders, as open to it as the worktree.
    folders: Vec<PathBuf>,
    access: Access,
    client: Arc<dyn Client>,
    servers: Arc<Servers>,
    given: Given,
    /// The turn's own: the engine lets a change finish whatever happens, and
    /// a command can take an hour.
    cancel: CancellationToken,
    running: Running,
    under_way: AtomicUsize,
}

/// Counts a change while it is going on.
struct UnderWay<'a>(&'a AtomicUsize);

impl<'a> UnderWay<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Tools {
    /// The tools for the worktree at `root` and the project's other `folders`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        root: &Path,
        folders: &[PathBuf],
        access: Access,
        client: Arc<dyn Client>,
        servers: Arc<Servers>,
        given: Given,
        cancel: CancellationToken,
        running: Running,
    ) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            folders: folders
                .iter()
                .filter_map(|folder| folder.canonicalize().ok())
                .collect(),
            access,
            client,
            servers,
            given,
            cancel,
            running,
            under_way: AtomicUsize::new(0),
        })
    }

    /// The worktree, or the other folder, that `real` is in.
    fn base(&self, real: &Path) -> Option<&Path> {
        std::iter::once(&self.root)
            .chain(&self.folders)
            .find(|base| real.starts_with(base))
            .map(PathBuf::as_path)
    }

    /// Where `path` really is, when that is inside the worktree or one of the
    /// project's other folders.
    fn inside(&self, path: &str) -> std::result::Result<PathBuf, Refusal> {
        let outside = || format!("{path} is outside the worktree; the file tools stay inside it");
        let mut wanted = self.root.clone();
        for component in Path::new(path).components() {
            match component {
                Component::ParentDir => {
                    wanted.pop();
                }
                Component::CurDir => {}
                // An absolute path starts over, and is checked like any other.
                other => wanted.push(other),
            }
        }
        // As much of it as exists is followed through its links; the rest
        // is yet to be made, and a link to nowhere is not that.
        let mut existing = wanted.as_path();
        let mut rest = Vec::new();
        let real = loop {
            match existing.canonicalize() {
                Ok(real) => break real,
                Err(_) if existing.symlink_metadata().is_ok() => {
                    return Err(format!("{path} is a link that leads nowhere"));
                }
                Err(_) => {
                    rest.push(existing.file_name().ok_or_else(outside)?);
                    existing = existing.parent().ok_or_else(outside)?;
                }
            }
        };
        if self.base(&real).is_none() {
            return Err(outside());
        }
        Ok(rest.iter().rev().fold(real, |path, name| path.join(name)))
    }

    /// The same for a path that is only read, which can also be one of the
    /// files that came with a prompt.
    fn readable(&self, path: &str) -> std::result::Result<PathBuf, Refusal> {
        let given = Path::new(path).canonicalize().ok().filter(|real| {
            let files = self.given.files.lock().unwrap_or_else(|e| e.into_inner());
            Path::new(path).is_absolute() && files.contains(real)
        });
        match given {
            Some(real) => Ok(real),
            None => self.inside(path),
        }
    }

    /// The same, for a path that is to be changed. Git's own files are not:
    /// a hook written there would run without anyone being asked.
    fn changeable(&self, path: &str) -> std::result::Result<PathBuf, Refusal> {
        let file = self.inside(path)?;
        let base = self.base(&file).unwrap_or(&self.root);
        let inner = file.strip_prefix(base).unwrap_or(&file);
        if inner.as_os_str().is_empty() {
            return Err("that is the folder itself".to_string());
        }
        if inner
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
        {
            return Err("git's own files cannot be edited; use git".to_string());
        }
        if file.is_dir() {
            return Err(format!("{path} is a directory"));
        }
        Ok(file)
    }

    fn contents(&self, file: &Path, path: &str) -> std::result::Result<String, Refusal> {
        let failed = |error: std::io::Error| format!("could not read {path}: {error}");
        let metadata = std::fs::metadata(file).map_err(failed)?;
        if metadata.is_dir() {
            return Err(format!("{path} is a directory; use {LIST}"));
        }
        // Anything else here could block for ever.
        if !metadata.is_file() {
            return Err(format!("{path} is not an ordinary file"));
        }
        if metadata.len() > LARGEST_FILE {
            return Err(format!(
                "{path} is {} bytes, too large to open; use {SEARCH}, or a command",
                metadata.len()
            ));
        }
        String::from_utf8(std::fs::read(file).map_err(failed)?).map_err(|_| {
            if crate::images::is_picture(file) {
                format!("{path} is a picture; use {VIEW}")
            } else {
                format!("{path} is not UTF-8 text")
            }
        })
    }

    fn read(&self, arguments: &Value) -> std::result::Result<Done, Refusal> {
        let path = text(arguments, "path");
        let contents = self.contents(&self.readable(path)?, path)?;
        let first = arguments["first_line"].as_u64().unwrap_or(1).max(1) as usize;
        let lines = arguments["lines"].as_u64().unwrap_or(2000) as usize;
        let total = contents.lines().count();
        if total == 0 {
            return Ok("(the file is empty)".to_string().into());
        }
        if first > total {
            return Err(format!("{path} has only {total} lines"));
        }
        let mut shown = String::new();
        let mut last = first - 1;
        for (index, line) in contents.lines().enumerate().skip(first - 1).take(lines) {
            let line = format!("{}\t{line}\n", index + 1);
            if shown.len() + line.len() > MOST_OUTPUT {
                if shown.is_empty() {
                    return Err(format!(
                        "line {} is too long to show; use a command",
                        index + 1
                    ));
                }
                break;
            }
            shown.push_str(&line);
            last = index + 1;
        }
        if last < total {
            shown.push_str(&format!("({last} of {total} lines shown)\n"));
        }
        Ok(shown.into())
    }

    /// Keep a picture for the model to see.
    fn view(&self, arguments: &Value) -> std::result::Result<String, Refusal> {
        let path = text(arguments, "path");
        let file = self.readable(path)?;
        let failed = |why: String| format!("{path} cannot be shown: {why}");
        let metadata = std::fs::metadata(&file).map_err(|error| failed(error.to_string()))?;
        if !metadata.is_file() || !crate::images::is_picture(&file) {
            return Err(failed("it is not a picture".to_string()));
        }
        if metadata.len() > 32 * 1024 * 1024 {
            return Err(failed(format!("it is {} bytes", metadata.len())));
        }
        let bytes = std::fs::read(&file).map_err(|error| failed(error.to_string()))?;
        self.given.images.keep(&bytes).map_err(failed)
    }

    /// Run git in `folder` and take its output as text. Exit code 1 is an
    /// empty answer.
    async fn git(&self, folder: &Path, arguments: &[&str]) -> std::result::Result<String, Refusal> {
        let output = tokio::process::Command::new("git")
            .args(arguments)
            .current_dir(folder)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|error| format!("could not run git: {error}"))?;
        match output.status.code() {
            Some(0 | 1) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
            _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        }
    }

    /// The folder `path` is in and the path as git is given it there, never
    /// an option or a pattern; and what goes before a file's name so that it
    /// can be given back to these tools.
    fn pathspec(&self, arguments: &Value) -> std::result::Result<(&Path, String, String), Refusal> {
        let path = arguments["path"].as_str().unwrap_or(".");
        let real = self.inside(path)?;
        let base = self.base(&real).unwrap_or(&self.root);
        let inner = real.strip_prefix(base).unwrap_or(&real);
        if base == self.root {
            let spec = format!(":(top,literal){}", inner.display());
            return Ok((base, spec, String::new()));
        }
        // Not from the top: such a folder can be a part of a repository.
        let spec = match inner.as_os_str().is_empty() {
            true => ".".to_string(),
            false => format!(":(literal){}", inner.display()),
        };
        Ok((base, spec, format!("{}/", base.display())))
    }

    fn matcher(arguments: &Value) -> std::result::Result<Option<globset::GlobMatcher>, Refusal> {
        let Some(pattern) = arguments["glob"].as_str() else {
            return Ok(None);
        };
        // `*.rs` means every one of them, as it does to git and ripgrep.
        let pattern = if pattern.contains('/') {
            pattern.trim_start_matches('/').to_string()
        } else {
            format!("**/{pattern}")
        };
        globset::GlobBuilder::new(&pattern)
            .literal_separator(true)
            .build()
            .map(|glob| Some(glob.compile_matcher()))
            .map_err(|error| error.to_string())
    }

    async fn list(&self, arguments: &Value) -> std::result::Result<Done, Refusal> {
        let matcher = Self::matcher(arguments)?;
        let (folder, pathspec, before) = self.pathspec(arguments)?;
        let listed = self
            .git(
                folder,
                &[
                    "ls-files",
                    "-z",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "--deduplicate",
                    "--",
                    &pathspec,
                ],
            )
            .await?;
        let files = listed
            .split('\0')
            .filter(|file| !file.is_empty())
            .filter(|file| {
                matcher
                    .as_ref()
                    .is_none_or(|matcher| matcher.is_match(file))
            })
            // One that was deleted but not yet committed is still listed.
            .filter(|file| folder.join(file).symlink_metadata().is_ok())
            .map(|file| format!("{before}{file}"));
        Ok(some_of(files, "files", "No files.").into())
    }

    async fn search(&self, arguments: &Value) -> std::result::Result<Done, Refusal> {
        let matcher = Self::matcher(arguments)?;
        let how = if arguments["literal"] == true {
            "--fixed-strings"
        } else {
            "--extended-regexp"
        };
        let mut options = vec![
            "-c",
            "core.quotePath=false",
            "grep",
            "-z",
            "--untracked",
            "--line-number",
            "--no-color",
            "-I",
            how,
        ];
        if arguments["ignore_case"] == true {
            options.push("--ignore-case");
        }
        let (folder, pathspec, before) = self.pathspec(arguments)?;
        options.extend(["-e", text(arguments, "pattern"), "--", &pathspec]);
        let found = self.git(folder, &options).await?;
        // `-z` puts a NUL after the name and after the number, so a name with
        // a colon in it is still a name.
        let lines = found.lines().filter_map(|line| {
            let mut parts = line.splitn(3, '\0');
            let (file, number, line) = (parts.next()?, parts.next()?, parts.next()?);
            matcher
                .as_ref()
                .is_none_or(|matcher| matcher.is_match(file))
                .then(|| {
                    let line: String = line.chars().take(LONGEST_LINE).collect();
                    format!("{before}{file}:{number}: {line}")
                })
        });
        Ok(some_of(lines, "matches", "No matches.").into())
    }

    /// What a write or an edit would make of the file, before anything is
    /// asked or done.
    fn plan(&self, call: &ToolCall) -> std::result::Result<Planned, Refusal> {
        let path = text(&call.arguments, "path");
        let file = self.changeable(path)?;
        if call.name == WRITE {
            let contents = text(&call.arguments, "contents").to_string();
            let before = match file.symlink_metadata() {
                Ok(_) => Some(self.contents(&file, path)?),
                Err(_) => None,
            };
            return Ok(Planned {
                change: format!(
                    "{path}: {} lines{}",
                    contents.lines().count(),
                    match &before {
                        Some(before) => format!(", in place of {}", before.lines().count()),
                        None => ", a new file".to_string(),
                    }
                ),
                file,
                before,
                contents,
            });
        }
        let before = self.contents(&file, path)?;
        let (old, new) = (text(&call.arguments, "old"), text(&call.arguments, "new"));
        if old.is_empty() {
            return Err(format!("`old` is empty; use {WRITE} for a whole file"));
        }
        if old == new {
            return Err("`old` and `new` are the same".to_string());
        }
        let every = call.arguments["every"] == true;
        match before.matches(old).count() {
            0 => {
                return Err(format!(
                    "`old` is not in {path}; it has to match exactly, indentation included"
                ));
            }
            1 => {}
            times if !every => {
                return Err(format!(
                    "`old` is in {path} {times} times; include more around it, or set `every`"
                ));
            }
            _ => {}
        }
        Ok(Planned {
            change: format!("{path}\n{}{}", prefixed("- ", old), prefixed("+ ", new)),
            contents: if every {
                before.replace(old, new)
            } else {
                before.replacen(old, new, 1)
            },
            file,
            before: Some(before),
        })
    }

    async fn run(&self, arguments: &Value) -> std::result::Result<Done, Refusal> {
        let seconds = arguments["seconds"]
            .as_u64()
            .unwrap_or(COMMAND_SECONDS)
            .clamp(1, MOST_COMMAND_SECONDS);
        // One pipe for both, so they come out in the order they were said.
        let pipe = || -> std::io::Result<_> {
            let (reader, writer) = std::io::pipe()?;
            Ok((reader, writer.try_clone()?, writer))
        };
        let (reader, out, err) = pipe().map_err(|error| error.to_string())?;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(text(arguments, "command"))
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = tokio::process::Command::from(command)
            .spawn()
            .map_err(|error| format!("could not run it: {error}"))?;
        let pid = child.id().unwrap_or_default();
        self.running.add(pid);
        let said = Arc::new(Mutex::new(Tail::default()));
        let over = gather(reader, said.clone());

        let ended = tokio::select! {
            status = child.wait() => Ended::Itself(status),
            () = tokio::time::sleep(Duration::from_secs(seconds)) => Ended::TooLong,
            () = self.cancel.cancelled() => Ended::Cancelled,
        };
        if !matches!(ended, Ended::Itself(_)) {
            signal(pid, "TERM");
            if tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .is_err()
            {
                signal(pid, "KILL");
                let _ = child.wait().await;
            }
        }
        // Something left running in the background holds the pipe open.
        let _ = tokio::time::timeout(Duration::from_millis(500), over).await;
        self.running.remove(pid);

        let output = said.lock().unwrap_or_else(|e| e.into_inner()).text();
        let (heading, failed) = match ended {
            Ended::Itself(Ok(status)) => (exit(status), !status.success()),
            Ended::Itself(Err(error)) => (format!("could not wait for it: {error}"), true),
            Ended::TooLong => (format!("stopped after {seconds} seconds"), true),
            Ended::Cancelled => ("stopped: the turn was cancelled".to_string(), true),
        };
        Ok(Done {
            text: if output.trim().is_empty() {
                format!("({heading}, no output)")
            } else {
                format!("{}\n({heading})", output.trim_end())
            },
            failed,
        })
    }

    fn shown(&self, call: &ToolCall, change: Option<String>) -> Shown {
        let path = call.arguments["path"].as_str();
        let pattern = call.arguments["pattern"].as_str().unwrap_or_default();
        let (title, kind) = match call.name.as_str() {
            READ => (format!("Read {}", path.unwrap_or_default()), "read"),
            VIEW => (format!("View {}", path.unwrap_or_default()), "read"),
            LIST => (format!("List {}", path.unwrap_or("files")), "search"),
            SEARCH => (format!("Search for {pattern}"), "search"),
            WRITE => (format!("Write {}", path.unwrap_or_default()), "edit"),
            EDIT => (format!("Edit {}", path.unwrap_or_default()), "edit"),
            _ => (text(&call.arguments, "command").to_string(), "execute"),
        };
        Shown {
            id: call.id.clone(),
            title,
            kind,
            command: (call.name == RUN).then(|| text(&call.arguments, "command").to_string()),
            change,
            tool: None,
            host: None,
        }
    }

    /// Ask when this mode asks.
    async fn allowed(&self, shown: &Shown) -> bool {
        match self.access {
            Access::Auto => true,
            Access::Ask if shown.kind != "execute" => true,
            _ => self.asked(shown).await,
        }
    }

    async fn asked(&self, shown: &Shown) -> bool {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => false,
            allowed = self.client.allows(shown) => allowed,
        }
    }

    /// A change or a command: shown, asked about, and only then done.
    async fn change(&self, call: &ToolCall) -> Result<ToolResult> {
        let planned = if call.name == RUN {
            None
        } else {
            match self.plan(call) {
                Ok(planned) => Some(planned),
                Err(reason) => {
                    let shown = self.shown(call, None);
                    self.client.started(&shown);
                    self.client.finished(&shown, &reason, true);
                    return nothing_done(&reason);
                }
            }
        };
        let shown = self.shown(call, planned.as_ref().map(|plan| plan.change.clone()));
        self.client.started(&shown);
        if !self.allowed(&shown).await {
            self.client.finished(&shown, "Not allowed.", true);
            return nothing_done(NOT_ALLOWED);
        }
        let _under_way = UnderWay::new(&self.under_way);
        let done = match planned {
            None => self.run(&call.arguments).await,
            Some(plan) => match plan.carry_out() {
                Ok(text) => Ok(text.into()),
                // The file is as it was: nothing to check afterwards.
                Err(Undone::Untouched(reason)) => {
                    self.client.finished(&shown, &reason, true);
                    return nothing_done(&reason);
                }
                Err(Undone::Unsure(reason)) => Err(reason),
            },
        };
        let (text, failed, error) = match done {
            Ok(done) => (done.text, done.failed, false),
            Err(reason) => (reason, true, true),
        };
        self.client.finished(&shown, &text, failed);
        Ok(if error {
            ToolResult::error(text)
        } else {
            ToolResult::text(text)
        })
    }
}

/// How many of the characters an MCP tool is called with are shown.
const MOST_SHOWN: usize = 4000;

impl Tools {
    /// A call to an MCP server's tool.
    async fn call(&self, tool: &Tool, call: &ToolCall) -> Result<ToolResult> {
        let arguments = match &call.arguments {
            Value::Object(given) if given.is_empty() => String::new(),
            given => serde_json::to_string_pretty(given).unwrap_or_default(),
        };
        let more = arguments.chars().count().saturating_sub(MOST_SHOWN);
        let mut change: String = arguments.chars().take(MOST_SHOWN).collect();
        if more > 0 {
            change.push_str(&format!("\n… and {more} characters more"));
        }
        let shown = Shown {
            id: call.id.clone(),
            title: if tool.server == crate::mcp::OWN_SERVER {
                tool.name.clone()
            } else {
                format!("{}: {}", tool.server, tool.name)
            },
            kind: if tool.reads { "read" } else { "other" },
            command: None,
            change: (!change.is_empty()).then_some(change),
            tool: Some((tool.server.clone(), tool.name.clone())),
            host: call.arguments.get("host").cloned(),
        };
        self.client.started(&shown);
        let free = match self.access {
            Access::Auto => true,
            Access::Ask => tool.reads || tool.asks_itself(),
            Access::ReadOnly => tool.reads,
        };
        if !free && !self.asked(&shown).await {
            self.client.finished(&shown, "Not allowed.", true);
            return nothing_done(NOT_ALLOWED);
        }
        let _under_way = UnderWay::new(&self.under_way);
        let answered = self.servers.call(tool, &call.arguments, &self.cancel).await;
        let (mut text, failed, pictures) = match answered {
            Ok(answered) => (answered.text, answered.failed, answered.pictures),
            Err(reason) => (reason, true, Vec::new()),
        };
        let mut names = Vec::new();
        for picture in pictures {
            match self.given.images.keep(&picture) {
                Ok(name) => names.push(name),
                Err(reason) => text.push_str(&format!("\n(a picture left out: {reason})")),
            }
        }
        self.client.finished(&shown, &text, failed);
        if failed {
            return Ok(ToolResult::error(text));
        }
        with_pictures(text, &names)
    }
}

/// A result with pictures after its words.
fn with_pictures(text: String, names: &[String]) -> Result<ToolResult> {
    let mut result = ToolResult::text(text).into_data();
    let pictures = names
        .iter()
        .map(|name| json!({"type": "image", "file": name}));
    result.content.extend(pictures);
    ToolResult::try_new(result)
}

/// What the model is told about a call the user refused.
const NOT_ALLOWED: &str = "The user did not allow this. Do not try to get the same thing done another way; \
     go on without it, or say what you need and why.";

enum Ended {
    Itself(std::io::Result<ExitStatus>),
    TooLong,
    Cancelled,
}

/// A change to a file, worked out and not yet made.
struct Planned {
    file: PathBuf,
    /// What the file held when it was worked out; `None` for a new one.
    before: Option<String>,
    contents: String,
    change: String,
}

enum Undone {
    /// Nothing was written.
    Untouched(String),
    /// Something may have been.
    Unsure(String),
}

impl Planned {
    fn carry_out(&self) -> std::result::Result<String, Undone> {
        // It can have waited for an answer for hours.
        let now = match std::fs::read(&self.file) {
            Ok(now) => Some(now),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(Undone::Untouched(error.to_string())),
        };
        if now.as_deref() != self.before.as_ref().map(String::as_bytes) {
            return Err(Undone::Untouched(
                "the file has changed since; read it again".to_string(),
            ));
        }
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| Undone::Untouched(error.to_string()))?;
        }
        // In place, so the file keeps its mode and what is linked to it.
        std::fs::File::create(&self.file)
            .map_err(|error| Undone::Untouched(error.to_string()))?
            .write_all(self.contents.as_bytes())
            .map_err(|error| Undone::Unsure(format!("only part of it was written: {error}")))?;
        match std::fs::read(&self.file) {
            Ok(kept) if kept == self.contents.as_bytes() => Ok("Done.".to_string()),
            _ => Err(Undone::Unsure(
                "the file does not hold what was written; read it again".to_string(),
            )),
        }
    }
}

/// A failure the engine can be sure changed nothing, with its reason for the
/// model.
fn nothing_done(reason: &str) -> Result<ToolResult> {
    Err(Error::ToolPresented(Box::new(
        ToolFailurePresentation::try_new(
            Error::ToolCancelledBeforeDispatch,
            ToolResult::error(reason),
        )?,
    )))
}

/// A required argument; the schema has already said it is there.
fn text<'a>(arguments: &'a Value, name: &str) -> &'a str {
    arguments[name].as_str().unwrap_or_default()
}

fn prefixed(mark: &str, text: &str) -> String {
    text.lines().map(|line| format!("{mark}{line}\n")).collect()
}

/// As many lines as fit, and how many there are when not all do.
fn some_of(lines: impl Iterator<Item = String>, what: &str, none: &str) -> String {
    let mut shown = String::new();
    let (mut total, mut fitted) = (0, 0);
    for line in lines {
        total += 1;
        if fitted == total - 1 && shown.len() + line.len() < MOST_OUTPUT {
            shown.push_str(&line);
            shown.push('\n');
            fitted = total;
        }
    }
    if total == 0 {
        return none.to_string();
    }
    if fitted < total {
        shown.push_str(&format!(
            "({fitted} of {total} {what} shown; narrow it down)\n"
        ));
    }
    shown
}

fn exit(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "ended by a signal".to_string(),
    }
}

/// What a command said, without its middle when that is too much: the start
/// says what it was doing and the end how it went.
#[derive(Default)]
struct Tail {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    left_out: usize,
}

impl Tail {
    fn add(&mut self, bytes: &[u8]) {
        let room = (MOST_OUTPUT / 4).saturating_sub(self.head.len());
        let (head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(head);
        self.tail.extend(rest);
        let over = self.tail.len().saturating_sub(MOST_OUTPUT / 2);
        self.tail.drain(..over);
        self.left_out += over;
    }

    fn text(&self) -> String {
        let mut all = self.head.clone();
        if self.left_out > 0 {
            all.extend_from_slice(format!("\n… {} bytes left out …\n", self.left_out).as_bytes());
        }
        all.extend(&self.tail);
        String::from_utf8_lossy(&all).into_owned()
    }
}

/// A text without its middle when it is too much for the model.
pub(crate) fn fitted(text: &str) -> String {
    let mut kept = Tail::default();
    kept.add(text.as_bytes());
    kept.text()
}

/// Read a command's output as it comes, on a thread of its own.
fn gather(
    mut reader: std::io::PipeReader,
    said: Arc<Mutex<Tail>>,
) -> tokio::sync::oneshot::Receiver<()> {
    let (done, over) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            said.lock()
                .unwrap_or_else(|e| e.into_inner())
                .add(&buffer[..read]);
        }
        let _ = done.send(());
    });
    over
}

fn spec(name: &str, description: &str, schema: Value, policy: ToolPolicy) -> Result<ToolSpec> {
    ToolSpec::try_new(ToolSpecData {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: schema,
        output_schema: None,
        policy,
        local: false,
    })
}

/// How the engine treats what changes something.
fn changes() -> Result<ToolPolicy> {
    Ok(ToolPolicy::Mutation {
        // Asked about here, where the client can be asked while the turn
        // goes on, rather than by ending the run.
        approval: false,
        verification: Verification::try_new(VerificationData {
            tool: SETTLED.to_string(),
            arguments: json!({}),
            expected: BTreeMap::from([("/under_way".to_string(), json!(0))]),
        })?,
    })
}

/// An MCP server's tool, as the engine takes it.
pub(crate) fn offered(tool: &Tool) -> Result<ToolSpec> {
    let policy = if tool.reads {
        ToolPolicy::ReadOnly { poll: true }
    } else {
        changes()?
    };
    spec(&tool.public, &tool.description, tool.schema.clone(), policy)
}

#[async_trait]
impl Toolbox for Tools {
    fn control_visible(&self, control: HarnessControl) -> bool {
        control == HarnessControl::UpdateTaskState
    }

    async fn catalog(&self) -> Result<Vec<ToolSpec>> {
        // Always read anew: the user and other agents edit these files too.
        let read = || ToolPolicy::ReadOnly { poll: true };
        let object = |properties: Value, required: Value| {
            json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            })
        };
        let path = json!({"type": "string", "description": "From the worktree's root, or absolute in another of the project's folders."});
        let glob = json!({"type": "string", "description": "Only files matching, such as *.rs or src/**/*.ts."});
        let mut catalog = vec![
            spec(
                READ,
                "Read a text file. Each line comes with its number and a tab, which are not part of the file.",
                object(
                    json!({
                        "path": path,
                        "first_line": {"type": "integer", "minimum": 1},
                        "lines": {"type": "integer", "minimum": 1, "maximum": 5000},
                    }),
                    json!(["path"]),
                ),
                read(),
            )?,
            spec(
                VIEW,
                "Look at a picture: a PNG, JPEG, GIF, WebP or SVG file.",
                object(json!({"path": path}), json!(["path"])),
                read(),
            )?,
            spec(
                LIST,
                "List the files of the worktree, or of a directory in it. Ignored files are left out.",
                object(json!({"path": path, "glob": glob}), json!([])),
                read(),
            )?,
            spec(
                SEARCH,
                "Search the worktree's files for a pattern, a POSIX extended regular expression. Ignored and binary files are left out.",
                object(
                    json!({
                        "pattern": {"type": "string", "minLength": 1},
                        "literal": {"type": "boolean", "description": "The pattern is plain text."},
                        "ignore_case": {"type": "boolean"},
                        "path": path,
                        "glob": glob,
                    }),
                    json!(["pattern"]),
                ),
                read(),
            )?,
            spec(
                WRITE,
                "Write a whole file, new or in place of the one there. For a change to part of a file use edit_file.",
                object(
                    json!({"path": path, "contents": {"type": "string"}}),
                    json!(["path", "contents"]),
                ),
                changes()?,
            )?,
            spec(
                EDIT,
                "Replace text in a file. `old` has to be in it exactly once, unless `every` is set.",
                object(
                    json!({
                        "path": path,
                        "old": {"type": "string"},
                        "new": {"type": "string"},
                        "every": {"type": "boolean", "description": "Replace it wherever it is."},
                    }),
                    json!(["path", "old", "new"]),
                ),
                changes()?,
            )?,
            spec(
                RUN,
                "Run a shell command in the worktree and wait for it. It has no terminal and no input.",
                object(
                    json!({
                        "command": {"type": "string", "minLength": 1},
                        "seconds": {"type": "integer", "minimum": 1, "maximum": MOST_COMMAND_SECONDS, "description": "How long it may take; 120 unless said."},
                    }),
                    json!(["command"]),
                ),
                changes()?,
            )?,
            spec(
                SETTLED,
                "Whether any change you started is still under way. This is checked for you after each one.",
                object(json!({}), json!([])),
                read(),
            )?,
        ];
        for tool in self.servers.tools() {
            catalog.push(offered(tool)?);
        }
        Ok(catalog)
    }

    async fn execute(&self, call: &ToolCall, _cancel: CancellationToken) -> Result<ToolResult> {
        match call.name.as_str() {
            SETTLED => ToolResult::try_new(kirin_core::ToolResultData {
                structured_content: Some(
                    json!({"under_way": self.under_way.load(Ordering::SeqCst)}),
                ),
                ..ToolResult::text("").into_data()
            }),
            WRITE | EDIT | RUN => self.change(call).await,
            VIEW => {
                let shown = self.shown(call, None);
                self.client.started(&shown);
                match self.view(&call.arguments) {
                    Ok(name) => {
                        self.client.finished(&shown, "Shown to the model.", false);
                        with_pictures(
                            text(&call.arguments, "path").to_string(),
                            std::slice::from_ref(&name),
                        )
                    }
                    Err(reason) => {
                        self.client.finished(&shown, &reason, true);
                        Ok(ToolResult::error(reason))
                    }
                }
            }
            name => {
                if let Some(tool) = self.servers.tool(name) {
                    return self.call(tool, call).await;
                }
                let shown = self.shown(call, None);
                self.client.started(&shown);
                let done = match name {
                    READ => self.read(&call.arguments),
                    LIST => self.list(&call.arguments).await,
                    SEARCH => self.search(&call.arguments).await,
                    _ => Err(format!("there is no tool named {name}")),
                };
                Ok(match done {
                    Ok(done) => {
                        self.client.finished(&shown, &done.text, done.failed);
                        ToolResult::text(done.text)
                    }
                    Err(reason) => {
                        self.client.finished(&shown, &reason, true);
                        ToolResult::error(reason)
                    }
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_access_mode_ginka_sends_is_known() {
        for (word, access) in [
            ("read-only", Access::ReadOnly),
            ("ask", Access::Ask),
            ("auto", Access::Auto),
            ("full", Access::Auto),
        ] {
            assert_eq!(Access::parse(word), Some(access), "{word}");
        }
        assert_eq!(Access::parse("anything"), None);
    }
}
