//! Conversations an agent's own CLI keeps, and bringing one into Ginka.
//!
//! Someone who ran `claude` or `codex` in a terminal before opening Ginka has
//! a conversation Ginka never saw. The vendor keeps it on disk — Claude Code
//! under `~/.claude/projects/<escaped cwd>/<id>.jsonl`, Codex under
//! `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`, compressed once it has
//! been left alone for a while — and either CLI resumes it by id. So a
//! workspace can list the ones started in it or in a directory below, and
//! adopting one makes a Ginka session that holds the vendor's id: its next
//! turn continues that same thread, with the context the agent already has.
//! Every login's store is looked in, each once: logins that share their
//! conversations (`crate::account::share`) have one between them.
//!
//! It goes the other way too. A session Ginka holds can be carried on in the
//! vendor's own CLI, and what was said there is read back by [`since`], so
//! neither side is left with half a conversation.
//!
//! What is read is only what a transcript shows: the user's prompts and the
//! agent's replies. Tool traffic, reasoning and the vendor's bookkeeping stay
//! where they are, and the import is bounded, because the vendor's thread —
//! not this copy — is what the agent works from. Both formats are the
//! vendors' own and undocumented; anything unrecognised is skipped rather
//! than failing the list, and a file whose recorded directory is not the
//! workspace's is never offered.

use chrono::DateTime;
use ginka_protocol::AccountId;
use ginka_protocol::event::AgentEvent;
use ginka_protocol::model::{CliDirectory, CliSession, TranscriptPayload};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

/// How many conversations a list offers, newest first.
pub const LIST_LIMIT: usize = 50;

/// How many Codex rollouts are opened to find a directory's. Codex keeps
/// every directory's sessions together, by date, so the newest are read
/// first and the rest are not looked at.
const CODEX_SCAN_LIMIT: usize = 600;

/// How many files of each store are opened to find the directories the CLIs
/// have been run in, newest first.
const DIRECTORY_SCAN_LIMIT: usize = 4000;

/// How far into a file the first prompt is looked for. Everything a CLI puts
/// before it — instructions, tool definitions — fits well inside.
const PEEK_LINES: usize = 200;

/// How much of the end of a file is read to find what was added to it. The
/// whole of a thread can be hundreds of megabytes, and this runs before a
/// message is sent.
const TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// The most conversations one import brings in.
pub const IMPORT_LIMIT: usize = 100;

/// How many turns an adopted conversation brings into the transcript.
pub const IMPORT_TURNS: usize = 40;

/// What one imported message is cut to, in characters.
const MESSAGE_CHARS: usize = 20_000;

/// What a title is cut to, in characters.
const TITLE_CHARS: usize = 80;

/// Where the vendors keep their conversations on this host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roots {
    /// Claude Code's configuration directory (`~/.claude`).
    pub claude: Option<PathBuf>,
    /// Codex's home (`~/.codex`).
    pub codex: Option<PathBuf>,
}

impl Roots {
    /// The directories the agents use on the system login, as the daemon
    /// starts them: `CLAUDE_CONFIG_DIR` when set, else the defaults under the
    /// home directory. `CODEX_HOME` is not read, because it is not passed on
    /// to an agent either (`crate::agent`): a thread found through it could
    /// not be resumed. `agents.codex.env` or an account with that home says
    /// so deliberately.
    pub fn from_env() -> Self {
        let home = dirs::home_dir();
        Self {
            claude: std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(".claude"))),
            codex: home.map(|home| home.join(".codex")),
        }
    }

    /// The directory of one agent, by driver id.
    pub fn of(&self, agent: &str) -> Option<&PathBuf> {
        match agent {
            "claude" => self.claude.as_ref(),
            "codex" => self.codex.as_ref(),
            _ => None,
        }
    }
}

/// One place conversations are kept, and the login that continues them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    /// The driver whose CLI writes there.
    pub agent: String,
    /// The login a conversation found there is resumed on.
    pub account: AccountId,
    /// The CLI's state directory.
    pub home: PathBuf,
}

/// A conversation found on disk, with the file it lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// What a client is shown.
    pub session: CliSession,
    /// The vendor's file. Never leaves the daemon.
    pub path: PathBuf,
    /// The directory it was started in: the one asked about, or one below it.
    pub cwd: PathBuf,
}

/// What was read from each file, kept while the file is unchanged.
///
/// A project's Claude store runs to hundreds of megabytes; reading it every
/// time the dialog opens would hold the daemon up for each open. A file the
/// CLI is still writing changes size, and is read again.
#[derive(Debug, Default)]
pub struct Index {
    seen: HashMap<(PathBuf, PathBuf), (Stamp, Option<Found>)>,
    /// Whose conversation a file is, and where it was started. Neither
    /// changes once written, however long the file grows.
    origins: HashMap<PathBuf, Origin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    id: String,
    cwd: PathBuf,
}

/// A file's modification time and length: what says it changed.
type Stamp = (Option<std::time::SystemTime>, u64);

impl Index {
    /// The conversation in `path`, if it was started in `cwd`, from the last
    /// read when the file has not changed since.
    fn read(
        &mut self,
        path: &Path,
        cwd: &Path,
        read: impl FnOnce() -> Option<Found>,
    ) -> Option<Found> {
        let meta = std::fs::metadata(path).ok()?;
        let stamp = (meta.modified().ok(), meta.len());
        let key = (path.to_path_buf(), cwd.to_path_buf());
        if let Some((seen, found)) = self.seen.get(&key)
            && *seen == stamp
        {
            return found.clone();
        }
        let found = read();
        self.seen.insert(key, (stamp, found.clone()));
        found
    }
}

/// The conversations started in `cwd` or below it, newest first, at most
/// `limit`.
///
/// `known` holds the vendor ids Ginka's own sessions already hold: those are
/// Ginka's, or were adopted, and are not offered again.
pub fn list(
    index: &mut Index,
    stores: &[Store],
    cwd: &Path,
    known: &HashSet<String>,
    limit: usize,
) -> Vec<Found> {
    let mut found: Vec<Found> = stores
        .iter()
        .flat_map(|store| sessions(index, store, cwd))
        .collect();
    found.retain(|found| {
        found.session.prompts > 0 && !known.contains(&found.session.vendor_session_id)
    });
    found.sort_by_key(|found| std::cmp::Reverse(found.session.updated_at));
    // A store copied by hand holds the same conversation twice; the newer
    // file is the one that went on.
    let mut ids = HashSet::new();
    found.retain(|found| ids.insert(found.session.vendor_session_id.clone()));
    found.truncate(limit);
    found
}

/// One conversation by agent and vendor id, if it was started in `cwd` or
/// below it.
///
/// The client names a conversation by id, never by path: the file is found
/// again here, so a request cannot point the daemon at anything else.
pub fn find(
    index: &mut Index,
    stores: &[Store],
    cwd: &Path,
    agent: &str,
    vendor_id: &str,
) -> Option<Found> {
    if !is_vendor_id(vendor_id) {
        return None;
    }
    stores
        .iter()
        .filter(|store| store.agent == agent)
        .flat_map(|store| sessions(index, store, cwd))
        .filter(|found| found.session.vendor_session_id == vendor_id && found.session.prompts > 0)
        .max_by_key(|found| found.session.updated_at)
}

/// Every directory the CLIs have been run in that still exists, newest first,
/// counting the conversations not in `known`.
///
/// One inside a repository is counted with that repository, which is what an
/// import makes a project of — unless it is one of `roots`, the directories
/// Ginka already has.
pub fn directories(
    index: &mut Index,
    stores: &[Store],
    known: &HashSet<String>,
    roots: &HashSet<PathBuf>,
) -> Vec<CliDirectory> {
    let mut places: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut directories: HashMap<PathBuf, CliDirectory> = HashMap::new();
    let mut ids = HashSet::new();
    for store in stores {
        let mut files = match store.agent.as_str() {
            "claude" => claude_files(&store.home),
            _ => codex_files(&store.home, DIRECTORY_SCAN_LIMIT),
        };
        files.sort_by_key(|path| std::cmp::Reverse(modified(path)));
        files.truncate(DIRECTORY_SCAN_LIMIT);
        for path in files {
            let Some(origin) = index.origin(&store.agent, &path) else {
                continue;
            };
            if known.contains(&origin.id) || !ids.insert(origin.id.clone()) {
                continue;
            }
            let place = places.entry(origin.cwd).or_insert_with_key(|cwd| {
                let root = (!roots.contains(cwd))
                    .then(|| repository_of(cwd))
                    .flatten()
                    .unwrap_or_else(|| cwd.clone());
                cwd.is_dir().then_some(root)
            });
            let Some(place) = place.clone() else {
                continue;
            };
            let at = modified(&path);
            let entry = directories
                .entry(place.clone())
                .or_insert_with(|| CliDirectory {
                    path: place,
                    project: None,
                    agents: Vec::new(),
                    sessions: 0,
                    updated_at: at,
                });
            entry.sessions += 1;
            entry.updated_at = entry.updated_at.max(at);
            if !entry.agents.contains(&store.agent) {
                entry.agents.push(store.agent.clone());
            }
        }
    }
    let mut directories: Vec<CliDirectory> = directories.into_values().collect();
    directories.sort_by(|a, b| (b.updated_at, &a.path).cmp(&(a.updated_at, &b.path)));
    directories
}

/// The repository a directory is in, itself included.
///
/// Read from the directories alone: a list of hundreds is not worth a `git`
/// process each.
pub fn repository_of(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|up| up.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Whether a conversation started in `cwd` is one of the workspace at `root`:
/// started there, or in a directory of that same checkout. A repository or a
/// worktree nested inside has its own.
fn belongs(cwd: &Path, root: &Path) -> bool {
    cwd == root
        || (cwd.starts_with(root) && cwd.is_dir() && repository_of(cwd).as_deref() == Some(root))
}

/// The file a thread is in, found by its name: for a thread whose id is
/// known, without reading any other.
pub fn locate(agent: &str, home: &Path, vendor_id: &str) -> Option<PathBuf> {
    if !is_vendor_id(vendor_id) {
        return None;
    }
    match agent {
        "claude" => std::fs::read_dir(home.join("projects"))
            .ok()?
            .flatten()
            .map(|project| project.path().join(format!("{vendor_id}.jsonl")))
            .filter(|path| path.is_file())
            .max_by_key(|path| modified(path)),
        "codex" => {
            let suffix = format!("-{vendor_id}.jsonl");
            codex_files(home, usize::MAX)
                .into_iter()
                .filter(|path| {
                    path.file_name().is_some_and(|name| {
                        let name = name.to_string_lossy();
                        name.strip_suffix(COMPRESSED)
                            .unwrap_or(&name)
                            .ends_with(&suffix)
                    })
                })
                // The one being written to is never the compressed one.
                .min_by_key(|path| is_compressed(path))
        }
        _ => None,
    }
}

/// What was said in a thread after `after` (Unix seconds), as transcript
/// entries whose turns are numbered from `first_turn`.
///
/// It starts at a prompt: a reply on its own is the end of a turn the
/// transcript already has.
pub fn since(
    agent: &str,
    path: &Path,
    after: i64,
    first_turn: u32,
) -> std::io::Result<Vec<(i64, TranscriptPayload)>> {
    if modified(path) <= after {
        return Ok(Vec::new());
    }
    let mut messages = match agent {
        "claude" => read_claude(path, Replies::Read, Some(TAIL_BYTES))?.messages,
        _ => read_codex(path, Replies::Read, Some(TAIL_BYTES))?.messages,
    };
    messages.retain(|message| message.at > after);
    Ok(payloads(&messages, IMPORT_TURNS, first_turn))
}

fn sessions(index: &mut Index, store: &Store, cwd: &Path) -> Vec<Found> {
    let mut found = match store.agent.as_str() {
        "claude" => claude_sessions(index, &store.home, cwd),
        "codex" => codex_sessions(index, &store.home, cwd),
        _ => Vec::new(),
    };
    // Asked every time, not remembered with the file: a directory comes and
    // goes with the branch that is checked out.
    found.retain(|found| belongs(&found.cwd, cwd));
    for found in &mut found {
        found.session.account = store.account.clone();
    }
    found
}

fn modified(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0))
}

/// The transcript an adopted conversation starts with: its last
/// [`IMPORT_TURNS`] turns, prompts and replies only, each turn closed the way
/// a live one is so the transcript folds it the same way.
pub fn transcript(found: &Found) -> std::io::Result<Vec<(i64, TranscriptPayload)>> {
    let messages = match found.session.agent.as_str() {
        "claude" => read_claude(&found.path, Replies::Read, None)?.messages,
        _ => read_codex(&found.path, Replies::Read, None)?.messages,
    };
    Ok(payloads(&messages, IMPORT_TURNS, 1))
}

/// Messages as transcript entries: the last `limit` turns, numbered from
/// `first_turn` at the first of `messages`.
fn payloads(messages: &[Message], limit: usize, first_turn: u32) -> Vec<(i64, TranscriptPayload)> {
    let mut turns: Vec<Vec<&Message>> = Vec::new();
    for message in messages {
        match message.role {
            Role::User => turns.push(vec![message]),
            // A reply before any prompt has nothing to answer; skip it.
            Role::Agent => {
                if let Some(turn) = turns.last_mut() {
                    turn.push(message);
                }
            }
        }
    }
    let skip = turns.len().saturating_sub(limit);
    let mut payloads = Vec::new();
    for (index, turn) in turns.iter().enumerate().skip(skip) {
        let mut at = 0;
        for message in turn {
            at = message.at;
            let text = cut(&message.text, MESSAGE_CHARS);
            payloads.push((
                message.at,
                match message.role {
                    Role::User => TranscriptPayload::User { text },
                    Role::Agent => TranscriptPayload::Agent {
                        event: AgentEvent::TextDelta { text },
                    },
                },
            ));
        }
        payloads.push((
            at,
            TranscriptPayload::Agent {
                event: AgentEvent::TurnEnd {
                    turn: u32::try_from(index)
                        .unwrap_or(u32::MAX)
                        .saturating_add(first_turn),
                },
            },
        ));
    }
    payloads
}

/// Claude Code names a project's directory after its path, with everything
/// that is not a letter or a digit turned into `-`.
pub fn claude_project_dir(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// A vendor id is a UUID-like token; anything else is not looked for.
fn is_vendor_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Whether a read needs the agent's replies. A list needs only the prompts,
/// and the replies are most of a file, so their lines are passed over
/// without being parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replies {
    Read,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    role: Role,
    text: String,
    at: i64,
}

/// What reading one vendor file yields.
#[derive(Debug, Default)]
struct Read {
    id: Option<String>,
    cwd: Option<String>,
    title: Option<String>,
    /// The title the agent gave it, which the user's own beats.
    agent_title: Option<String>,
    model: Option<String>,
    /// Another agent's helper, not a conversation anyone had.
    subagent: bool,
    messages: Vec<Message>,
}

impl Read {
    fn into_found(self, agent: &str, path: &Path, cwd: &Path) -> Option<Found> {
        let started = PathBuf::from(self.cwd?);
        if self.subagent || !started.starts_with(cwd) {
            return None;
        }
        let subdirectory = started
            .strip_prefix(cwd)
            .ok()
            .filter(|below| !below.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let id = self.id?;
        let prompts = self
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        let title = self
            .title
            .filter(|title| !title.trim().is_empty())
            .or(self.agent_title)
            .filter(|title| !title.trim().is_empty())
            .or_else(|| {
                self.messages
                    .iter()
                    .find(|m| m.role == Role::User)
                    .map(|m| m.text.clone())
            })
            .unwrap_or_default();
        Some(Found {
            session: CliSession {
                agent: agent.to_string(),
                vendor_session_id: id,
                title: cut(&one_line(&title), TITLE_CHARS),
                prompts: u32::try_from(prompts).unwrap_or(u32::MAX),
                updated_at: modified(path),
                // Said by the store it is found in.
                account: AccountId(agent.to_string()),
                model: self.model,
                subdirectory,
            },
            path: path.to_path_buf(),
            cwd: started,
        })
    }
}

impl Index {
    /// Whose conversation `path` is, from its first lines. `None` for a file
    /// no one has typed a prompt into.
    fn origin(&mut self, agent: &str, path: &Path) -> Option<Origin> {
        if let Some(origin) = self.origins.get(path) {
            return Some(origin.clone());
        }
        let lines = lines_of(path, None)
            .ok()?
            .take(PEEK_LINES)
            .map_while(Result::ok);
        let mut read = Read::default();
        for line in lines {
            match agent {
                "claude" => read_claude_line(&line, Replies::Skip, &mut read, &mut None),
                _ => read_codex_line(&line, Replies::Skip, &mut read),
            }
            if read.subagent || !read.messages.is_empty() {
                break;
            }
        }
        if read.subagent || read.messages.is_empty() {
            return None;
        }
        let origin = Origin {
            id: read.id?,
            cwd: PathBuf::from(read.cwd?),
        };
        self.origins.insert(path.to_path_buf(), origin.clone());
        Some(origin)
    }
}

/// Every conversation file under a Claude Code directory.
fn claude_files(root: &Path) -> Vec<PathBuf> {
    let Ok(projects) = std::fs::read_dir(root.join("projects")) else {
        return Vec::new();
    };
    projects
        .flatten()
        .flat_map(|project| jsonl_in(&project.path()))
        .collect()
}

/// The `.jsonl` files directly in `dir`. Subagents' are a level below.
fn jsonl_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect()
}

fn claude_sessions(index: &mut Index, root: &Path, cwd: &Path) -> Vec<Found> {
    let Ok(projects) = std::fs::read_dir(root.join("projects")) else {
        return Vec::new();
    };
    let own = claude_project_dir(cwd);
    let below = format!("{own}-");
    let mut files = Vec::new();
    for project in projects.flatten() {
        let name = project.file_name().to_string_lossy().into_owned();
        if name == own {
            files.extend(jsonl_in(&project.path()));
        } else if name.starts_with(&below) {
            // `comet-two` beside `comet` is named as `comet/two` would be;
            // the first lines say which, without reading the whole file.
            files.extend(jsonl_in(&project.path()).into_iter().filter(|path| {
                index
                    .origin("claude", path)
                    .is_some_and(|origin| origin.cwd.starts_with(cwd))
            }));
        }
    }
    files
        .into_iter()
        .filter_map(|path| {
            index.read(&path, cwd, || {
                read_claude(&path, Replies::Skip, None)
                    .ok()?
                    .into_found("claude", &path, cwd)
            })
        })
        .collect()
}

/// What Codex adds to the name of a rollout it has compressed.
const COMPRESSED: &str = ".zst";

fn is_compressed(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "zst")
}

/// The lines of a file, or of its last `tail` bytes without the line that
/// was cut. A compressed file has no end to start from, and is read whole.
fn lines_of(path: &Path, tail: Option<u64>) -> std::io::Result<Lines> {
    let mut file = std::fs::File::open(path)?;
    if is_compressed(path) {
        let text = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
            .map_err(std::io::Error::other)?;
        let reader: Box<dyn BufRead> = Box::new(BufReader::new(text));
        return Ok(reader.lines());
    }
    let skip = match tail {
        Some(tail) if file.metadata()?.len() > tail => {
            file.seek(SeekFrom::End(-i64::try_from(tail).unwrap_or(i64::MAX)))?;
            true
        }
        _ => false,
    };
    let mut reader: Box<dyn BufRead> = Box::new(BufReader::new(file));
    if skip {
        // Read as bytes: the cut can fall inside a character.
        reader.read_until(b'\n', &mut Vec::new())?;
    }
    Ok(reader.lines())
}

type Lines = std::io::Lines<Box<dyn BufRead>>;

fn read_claude(path: &Path, replies: Replies, tail: Option<u64>) -> std::io::Result<Read> {
    let mut read = Read::default();
    let mut last_agent_id: Option<String> = None;
    for line in lines_of(path, tail)? {
        read_claude_line(&line?, replies, &mut read, &mut last_agent_id);
    }
    Ok(read)
}

fn read_claude_line(
    line: &str,
    replies: Replies,
    read: &mut Read,
    last_agent_id: &mut Option<String>,
) {
    // A tool's output comes back as a user line, and is often the
    // largest thing in the file; it is never a prompt.
    if replies == Replies::Skip {
        if line.contains(r#""type":"assistant""#)
            && let Some(model) = quoted_after(line, r#""model":""#)
            && model != SYNTHETIC
        {
            read.model = Some(model.to_string());
        }
        if line.contains(r#""type":"tool_result""#)
            || !(line.contains(r#""type":"user""#) || line.contains(r#"-title""#))
        {
            return;
        }
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let kind = value["type"].as_str().unwrap_or_default();
    if kind == "custom-title" {
        if let Some(title) = value["customTitle"].as_str() {
            read.title = Some(title.to_string());
        }
        return;
    }
    if kind == "ai-title" {
        if let Some(title) = value["aiTitle"].as_str() {
            read.agent_title = Some(title.to_string());
        }
        return;
    }
    if kind != "user" && kind != "assistant" {
        return;
    }
    // Subagents' own traffic and the CLI's injected context are not the
    // conversation the user had.
    if ["isSidechain", "isMeta", "isCompactSummary"]
        .iter()
        .any(|flag| value[flag].as_bool() == Some(true))
    {
        return;
    }
    if read.id.is_none() {
        read.id = value["sessionId"].as_str().map(str::to_string);
    }
    if read.cwd.is_none() {
        read.cwd = value["cwd"].as_str().map(str::to_string);
    }
    let at = timestamp(&value["timestamp"]);
    let content = &value["message"]["content"];
    if kind == "user" {
        let text = match content {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Array(blocks) => texts(blocks, "text"),
            _ => String::new(),
        };
        if is_prompt(&text) {
            read.messages.push(Message {
                role: Role::User,
                text,
                at,
            });
        }
        *last_agent_id = None;
        return;
    }
    let serde_json::Value::Array(blocks) = content else {
        return;
    };
    let text = texts(blocks, "text");
    if text.trim().is_empty() {
        return;
    }
    // One reply streams as several lines sharing a message id.
    let id = value["message"]["id"].as_str().map(str::to_string);
    match read.messages.last_mut() {
        Some(last) if last.role == Role::Agent && id.is_some() && id == *last_agent_id => {
            last.text.push_str("\n\n");
            last.text.push_str(&text);
            last.at = at;
        }
        _ => read.messages.push(Message {
            role: Role::Agent,
            text,
            at,
        }),
    }
    *last_agent_id = id;
}

/// The rollouts under a Codex home, newest first.
fn codex_files(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_rollouts(&root.join("sessions"), 0, limit, &mut files);
    // Paths sort by date, and the file name carries the time.
    files.sort_by(|a, b| b.cmp(a));
    files
}

/// What people called their threads: Codex keeps names apart from them.
fn codex_names(root: &Path) -> HashMap<String, String> {
    let Ok(lines) = lines_of(&root.join("session_index.jsonl"), Some(TAIL_BYTES)) else {
        return HashMap::new();
    };
    lines
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .filter_map(|value| {
            Some((
                value["id"].as_str()?.to_string(),
                value["thread_name"].as_str()?.to_string(),
            ))
        })
        .filter(|(_, name)| !name.trim().is_empty())
        // The last name given is the one that stands.
        .collect()
}

fn codex_sessions(index: &mut Index, root: &Path, cwd: &Path) -> Vec<Found> {
    let files = codex_files(root, CODEX_SCAN_LIMIT);
    let names = codex_names(root);
    // The first line also carries the whole system prompt; one that does
    // not mention the directory is not parsed. Without the closing quote, so
    // that a directory below it is mentioned too.
    let mut needle = serde_json::to_string(&cwd.to_string_lossy()).unwrap_or_default();
    needle.pop();
    files
        .into_iter()
        .filter_map(|path| {
            index.read(&path, cwd, || {
                if !Path::new(&codex_cwd(&path, &needle)?).starts_with(cwd) {
                    return None;
                }
                read_codex(&path, Replies::Skip, None)
                    .ok()?
                    .into_found("codex", &path, cwd)
            })
        })
        .map(|mut found| {
            // Applied after the cache: a rename does not touch the rollout.
            if let Some(name) = names.get(&found.session.vendor_session_id) {
                found.session.title = cut(&one_line(name), TITLE_CHARS);
            }
            found
        })
        .collect()
}

/// Walk `sessions/YYYY/MM/DD`, newest first, stopping once enough are found.
fn collect_rollouts(dir: &Path, depth: usize, limit: usize, files: &mut Vec<PathBuf>) {
    if files.len() >= limit {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort_by(|a, b| b.cmp(a));
    for path in entries {
        if depth < 3 && path.is_dir() {
            collect_rollouts(&path, depth + 1, limit, files);
        } else if depth == 3
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("rollout-")
                        && name
                            .strip_suffix(COMPRESSED)
                            .unwrap_or(name)
                            .ends_with(".jsonl")
                })
        {
            files.push(path);
        }
        if files.len() >= limit {
            return;
        }
    }
}

/// The directory a rollout was started in, from its first line alone, when
/// that line mentions `needle` at all.
fn codex_cwd(path: &Path, needle: &str) -> Option<String> {
    let first = lines_of(path, None).ok()?.next()?.ok()?;
    if !first.contains(needle) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&first).ok()?;
    (value["type"] == "session_meta")
        .then(|| value["payload"]["cwd"].as_str().map(str::to_string))
        .flatten()
}

fn read_codex(path: &Path, replies: Replies, tail: Option<u64>) -> std::io::Result<Read> {
    let mut read = Read::default();
    for line in lines_of(path, tail)? {
        read_codex_line(&line?, replies, &mut read);
    }
    Ok(read)
}

fn read_codex_line(line: &str, replies: Replies, read: &mut Read) {
    if replies == Replies::Skip
        && !line.contains(r#""type":"session_meta""#)
        && !line.contains(r#""type":"turn_context""#)
        && !line.contains(r#""role":"user""#)
    {
        return;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let payload = &value["payload"];
    match value["type"].as_str().unwrap_or_default() {
        "session_meta" if read.id.is_none() => {
            read.id = payload["id"].as_str().map(str::to_string);
            read.cwd = payload["cwd"].as_str().map(str::to_string);
            read.subagent = !payload["source"]["subagent"].is_null();
        }
        "turn_context" => {
            if let Some(model) = payload["model"].as_str() {
                read.model = Some(model.to_string());
            }
        }
        "response_item" if payload["type"] == "message" => {
            let serde_json::Value::Array(blocks) = &payload["content"] else {
                return;
            };
            let at = timestamp(&value["timestamp"]);
            match payload["role"].as_str() {
                Some("user") => {
                    let text = texts(blocks, "input_text");
                    if is_prompt(&text) {
                        read.messages.push(Message {
                            role: Role::User,
                            text,
                            at,
                        });
                    }
                }
                Some("assistant") => {
                    let text = texts(blocks, "output_text");
                    if !text.trim().is_empty() {
                        read.messages.push(Message {
                            role: Role::Agent,
                            text,
                            at,
                        });
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// The text of every block of `kind`, joined.
fn texts(blocks: &[serde_json::Value], kind: &str) -> String {
    blocks
        .iter()
        .filter(|block| block["type"] == kind)
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Whether a user line is something the user typed. The CLIs put their own
/// context in user messages too — `<environment_context>`, `<command-name>`,
/// the `AGENTS.md` preamble — always as a leading tag or header.
fn is_prompt(text: &str) -> bool {
    let text = text.trim_start();
    !text.is_empty() && !INJECTED.iter().any(|start| text.starts_with(start))
}

/// How the text the CLIs write in the user's name begins.
const INJECTED: [&str; 4] = [
    "<",
    "# AGENTS.md",
    "[Request interrupted by user",
    "Caveat: The messages below were generated by the user",
];

/// The model Claude Code names on a reply it wrote itself.
const SYNTHETIC: &str = "<synthetic>";

/// The string that starts right after `marker`, in a line too long to parse
/// for one field.
fn quoted_after<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let rest = &line[line.find(marker)? + marker.len()..];
    rest.split('"').next().filter(|text| !text.is_empty())
}

fn timestamp(value: &serde_json::Value) -> i64 {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map_or(0, |time| time.timestamp())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work/my.app";

    fn stores(roots: &Roots) -> Vec<Store> {
        ["claude", "codex"]
            .into_iter()
            .filter_map(|agent| {
                Some(Store {
                    agent: agent.into(),
                    account: AccountId(agent.into()),
                    home: roots.of(agent)?.clone(),
                })
            })
            .collect()
    }

    fn write(path: &Path, lines: &[serde_json::Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
        std::fs::write(path, body.join("\n") + "\n").unwrap();
    }

    fn claude_line(kind: &str, content: serde_json::Value, id: &str) -> serde_json::Value {
        serde_json::json!({
            "type": kind, "sessionId": "c-1", "cwd": CWD,
            "timestamp": "2026-09-26T01:00:00Z",
            "message": {"id": id, "role": kind, "content": content},
        })
    }

    fn claude_fixture(root: &Path) -> PathBuf {
        let path = root.join("projects/-work-my-app/c-1.jsonl");
        write(
            &path,
            &[
                claude_line(
                    "user",
                    serde_json::json!("<command-name>/clear</command-name>"),
                    "",
                ),
                claude_line("user", serde_json::json!("Fix the login bug"), ""),
                claude_line(
                    "assistant",
                    serde_json::json!([{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "Looking."}]),
                    "m1",
                ),
                claude_line(
                    "assistant",
                    serde_json::json!([{"type": "tool_use", "name": "Read"}]),
                    "m1",
                ),
                claude_line(
                    "user",
                    serde_json::json!([{"type": "tool_result", "content": "file"}]),
                    "",
                ),
                claude_line(
                    "assistant",
                    serde_json::json!([{"type": "text", "text": "Fixed it."}]),
                    "m2",
                ),
                serde_json::json!({"type": "custom-title", "customTitle": "Login bug", "sessionId": "c-1"}),
                serde_json::json!({"type": "user", "isSidechain": true, "sessionId": "c-1", "cwd": CWD,
                    "message": {"role": "user", "content": "subagent prompt"}}),
            ],
        );
        path
    }

    fn codex_fixture(root: &Path, day: &str, id: &str, cwd: &str) -> PathBuf {
        let path = root.join(format!(
            "sessions/2026/09/{day}/rollout-2026-09-{day}T10-00-00-{id}.jsonl"
        ));
        let message = |role: &str, kind: &str, text: &str| {
            serde_json::json!({"timestamp": "2026-09-26T02:00:00Z", "type": "response_item",
                "payload": {"type": "message", "role": role, "content": [{"type": kind, "text": text}]}})
        };
        write(
            &path,
            &[
                serde_json::json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}}),
                message("user", "input_text", "# AGENTS.md instructions for /work"),
                message(
                    "user",
                    "input_text",
                    "<environment_context>...</environment_context>",
                ),
                message("user", "input_text", "Add a  dark\nmode"),
                serde_json::json!({"type": "response_item", "payload": {"type": "reasoning"}}),
                message("assistant", "output_text", "Done."),
            ],
        );
        path
    }

    #[test]
    fn claude_names_a_project_directory_after_its_path() {
        assert_eq!(
            claude_project_dir(Path::new("/Volumes/a.b/c_d")),
            "-Volumes-a-b-c-d"
        );
    }

    #[test]
    fn a_claude_conversation_is_listed_with_its_title_and_prompt_count() {
        let dir = tempfile::tempdir().unwrap();
        claude_fixture(dir.path());
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: None,
        };
        let found = list(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            &HashSet::new(),
            LIST_LIMIT,
        );
        assert_eq!(found.len(), 1);
        let session = &found[0].session;
        assert_eq!(session.agent, "claude");
        assert_eq!(session.vendor_session_id, "c-1");
        assert_eq!(session.title, "Login bug");
        assert_eq!(
            session.prompts, 1,
            "tool results, commands and sidechains are not prompts"
        );
    }

    #[test]
    fn a_codex_conversation_is_found_by_the_directory_it_was_started_in() {
        let dir = tempfile::tempdir().unwrap();
        codex_fixture(dir.path(), "25", "x-1", CWD);
        codex_fixture(dir.path(), "26", "x-2", "/elsewhere");
        let roots = Roots {
            claude: None,
            codex: Some(dir.path().to_path_buf()),
        };
        let found = list(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            &HashSet::new(),
            LIST_LIMIT,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session.vendor_session_id, "x-1");
        assert_eq!(
            found[0].session.title, "Add a dark mode",
            "the opening prompt, on one line"
        );
        assert_eq!(
            found[0].session.prompts, 1,
            "the injected preamble is not a prompt"
        );
    }

    #[test]
    fn conversations_ginka_already_holds_are_not_offered() {
        let dir = tempfile::tempdir().unwrap();
        claude_fixture(dir.path());
        codex_fixture(dir.path(), "25", "x-1", CWD);
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: Some(dir.path().to_path_buf()),
        };
        let known: HashSet<String> = ["c-1".to_string()].into();
        let found = list(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            &known,
            LIST_LIMIT,
        );
        assert_eq!(
            found
                .iter()
                .map(|f| f.session.vendor_session_id.as_str())
                .collect::<Vec<_>>(),
            ["x-1"]
        );
    }

    #[test]
    fn a_file_recording_another_directory_is_never_offered() {
        let dir = tempfile::tempdir().unwrap();
        // Two paths can escape to the same directory name.
        let path = dir.path().join("projects/-work-my-app/c-9.jsonl");
        write(
            &path,
            &[
                serde_json::json!({"type": "user", "sessionId": "c-9", "cwd": "/work/my-app",
                "message": {"role": "user", "content": "hello"}}),
            ],
        );
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: None,
        };
        assert!(
            list(
                &mut Index::default(),
                &stores(&roots),
                Path::new(CWD),
                &HashSet::new(),
                LIST_LIMIT
            )
            .is_empty()
        );
        assert!(
            find(
                &mut Index::default(),
                &stores(&roots),
                Path::new(CWD),
                "claude",
                "c-9"
            )
            .is_none()
        );
    }

    #[test]
    fn an_unchanged_file_is_not_read_again_and_a_changed_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = claude_fixture(dir.path());
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: None,
        };
        let mut index = Index::default();
        let prompts = |index: &mut Index| {
            list(
                index,
                &stores(&roots),
                Path::new(CWD),
                &HashSet::new(),
                LIST_LIMIT,
            )[0]
            .session
            .prompts
        };
        assert_eq!(prompts(&mut index), 1);
        // The CLI carries on in the terminal: the file grows.
        let mut more = std::fs::read_to_string(&path).unwrap();
        more.push_str(
            &claude_line("user", serde_json::json!("And the logout one"), "").to_string(),
        );
        more.push('\n');
        std::fs::write(&path, more).unwrap();
        assert_eq!(prompts(&mut index), 2);
        assert_eq!(index.seen.len(), 1);
    }

    #[test]
    fn find_looks_only_for_well_formed_ids_of_known_agents() {
        let dir = tempfile::tempdir().unwrap();
        claude_fixture(dir.path());
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: None,
        };
        assert!(
            find(
                &mut Index::default(),
                &stores(&roots),
                Path::new(CWD),
                "claude",
                "c-1"
            )
            .is_some()
        );
        assert!(
            find(
                &mut Index::default(),
                &stores(&roots),
                Path::new(CWD),
                "claude",
                "../c-1"
            )
            .is_none()
        );
        assert!(
            find(
                &mut Index::default(),
                &stores(&roots),
                Path::new(CWD),
                "gemini",
                "c-1"
            )
            .is_none()
        );
    }

    #[test]
    fn an_adopted_claude_conversation_brings_prompts_and_replies_as_closed_turns() {
        let dir = tempfile::tempdir().unwrap();
        claude_fixture(dir.path());
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: None,
        };
        let found = find(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            "claude",
            "c-1",
        )
        .unwrap();
        let payloads: Vec<TranscriptPayload> = transcript(&found)
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        assert_eq!(
            payloads,
            [
                TranscriptPayload::User {
                    text: "Fix the login bug".into()
                },
                TranscriptPayload::Agent {
                    event: AgentEvent::TextDelta {
                        text: "Looking.".into()
                    }
                },
                TranscriptPayload::Agent {
                    event: AgentEvent::TextDelta {
                        text: "Fixed it.".into()
                    }
                },
                TranscriptPayload::Agent {
                    event: AgentEvent::TurnEnd { turn: 1 }
                },
            ]
        );
    }

    #[test]
    fn an_adopted_codex_conversation_keeps_its_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        codex_fixture(dir.path(), "25", "x-1", CWD);
        let roots = Roots {
            claude: None,
            codex: Some(dir.path().to_path_buf()),
        };
        let found = find(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            "codex",
            "x-1",
        )
        .unwrap();
        let imported = transcript(&found).unwrap();
        assert_eq!(imported.len(), 3);
        assert_eq!(imported[0].0, 1_790_388_000);
        assert_eq!(
            imported[1].1,
            TranscriptPayload::Agent {
                event: AgentEvent::TextDelta {
                    text: "Done.".into()
                }
            }
        );
    }

    #[test]
    fn only_the_last_turns_are_imported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects/-work-my-app/c-2.jsonl");
        let lines: Vec<serde_json::Value> = (0..IMPORT_TURNS + 5)
            .flat_map(|i| {
                let mut prompt = claude_line("user", serde_json::json!(format!("prompt {i}")), "");
                prompt["sessionId"] = "c-2".into();
                let mut reply = claude_line(
                    "assistant",
                    serde_json::json!([{"type": "text", "text": format!("reply {i}")}]),
                    &format!("m{i}"),
                );
                reply["sessionId"] = "c-2".into();
                [prompt, reply]
            })
            .collect();
        write(&path, &lines);
        let roots = Roots {
            claude: Some(dir.path().to_path_buf()),
            codex: None,
        };
        let found = find(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            "claude",
            "c-2",
        )
        .unwrap();
        assert_eq!(
            found.session.prompts,
            u32::try_from(IMPORT_TURNS + 5).unwrap()
        );
        let imported = transcript(&found).unwrap();
        assert_eq!(imported.len(), IMPORT_TURNS * 3);
        assert_eq!(
            imported[0].1,
            TranscriptPayload::User {
                text: "prompt 5".into()
            }
        );
        assert_eq!(
            imported.last().unwrap().1,
            TranscriptPayload::Agent {
                event: AgentEvent::TurnEnd {
                    turn: u32::try_from(IMPORT_TURNS + 5).unwrap()
                }
            }
        );
    }

    #[test]
    fn a_title_is_the_users_then_the_agents_then_the_opening_prompt() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("projects/-work-my-app/c-2.jsonl");
        let mut lines = vec![
            claude_line(
                "user",
                serde_json::json!("[Request interrupted by user]"),
                "",
            ),
            claude_line("user", serde_json::json!("Opening prompt"), ""),
            serde_json::json!({"type": "assistant", "sessionId": "c-1", "cwd": CWD,
                "message": {"id": "m", "model": "claude-x", "content": [{"type": "text", "text": "ok"}]}}),
            serde_json::json!({"type": "assistant", "sessionId": "c-1", "cwd": CWD,
                "message": {"id": "n", "model": "<synthetic>", "content": [{"type": "text", "text": "limit"}]}}),
        ];
        let title = |lines: &[serde_json::Value]| {
            write(&path, lines);
            let read = read_claude(&path, Replies::Skip, None).unwrap();
            read.into_found("claude", &path, Path::new(CWD)).unwrap()
        };
        let found = title(&lines);
        assert_eq!(found.session.title, "Opening prompt");
        assert_eq!(found.session.prompts, 1, "an interruption is not a prompt");
        assert_eq!(found.session.model.as_deref(), Some("claude-x"));
        lines.push(serde_json::json!({"type": "ai-title", "aiTitle": "From the agent"}));
        assert_eq!(title(&lines).session.title, "From the agent");
        lines.push(serde_json::json!({"type": "custom-title", "customTitle": "From the user"}));
        assert_eq!(title(&lines).session.title, "From the user");
    }

    #[test]
    fn a_codex_thread_has_the_name_it_was_last_given_and_a_subagents_is_not_listed() {
        let root = tempfile::tempdir().unwrap();
        let roots = Roots {
            claude: None,
            codex: Some(root.path().to_path_buf()),
        };
        codex_fixture(root.path(), "26", "x-1", CWD);
        let helper = codex_fixture(root.path(), "27", "x-2", CWD);
        let text = std::fs::read_to_string(&helper).unwrap();
        let (first, rest) = text.split_once('\n').unwrap();
        let mut meta: serde_json::Value = serde_json::from_str(first).unwrap();
        meta["payload"]["source"] = serde_json::json!({"subagent": {"thread_spawn": {}}});
        std::fs::write(&helper, format!("{meta}\n{rest}")).unwrap();
        std::fs::write(
            root.path().join("session_index.jsonl"),
            "{\"id\":\"x-1\",\"thread_name\":\"First\"}\n{\"id\":\"x-1\",\"thread_name\":\"Second\"}\n",
        )
        .unwrap();
        let found = list(
            &mut Index::default(),
            &stores(&roots),
            Path::new(CWD),
            &HashSet::new(),
            LIST_LIMIT,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session.title, "Second");
        assert!(locate("codex", root.path(), "x-1").is_some());
        assert!(locate("codex", root.path(), "../x-1").is_none());
    }

    #[test]
    fn the_end_of_a_file_is_read_from_the_next_whole_line() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("t.jsonl");
        std::fs::write(&path, "ああああ\nsecond\nthird\n").unwrap();
        let tail = |bytes| -> Vec<String> {
            lines_of(&path, Some(bytes))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(tail(1000).len(), 3);
        // Cut inside a character of the first line.
        assert_eq!(tail(16), vec!["second", "third"]);
    }

    #[test]
    fn what_was_added_starts_at_a_prompt_and_numbers_its_turns_on() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("c-1.jsonl");
        let at = |kind: &str, text: &str, when: &str| {
            let mut line = claude_line(
                kind,
                serde_json::json!([{"type": "text", "text": text}]),
                text,
            );
            line["timestamp"] = serde_json::json!(when);
            line
        };
        write(
            &path,
            &[
                at("user", "old", "2026-09-26T01:00:00Z"),
                at(
                    "assistant",
                    "late end of the old turn",
                    "2026-09-26T01:00:05Z",
                ),
                at("user", "new", "2026-09-26T01:00:10Z"),
                at("assistant", "answer", "2026-09-26T01:00:11Z"),
            ],
        );
        let after = timestamp(&serde_json::json!("2026-09-26T01:00:02Z"));
        let said = since("claude", &path, after, 4).unwrap();
        assert_eq!(said.len(), 3);
        assert_eq!(said[0].1, TranscriptPayload::User { text: "new".into() });
        assert_eq!(
            said[2].1,
            TranscriptPayload::Agent {
                event: AgentEvent::TurnEnd { turn: 4 }
            }
        );
    }

    /// A repository with a directory in it, and both CLIs run in that one.
    fn run_below_the_root(dir: &Path) -> (PathBuf, Vec<Store>) {
        let root = dir.join("comet");
        let below = root.join("crates/core");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&below).unwrap();
        let home = dir.join("home");
        write(
            &home.join(format!("projects/{}/c-5.jsonl", claude_project_dir(&below))),
            &[
                serde_json::json!({"type": "user", "sessionId": "c-5", "cwd": below,
                "message": {"role": "user", "content": "hello"}}),
            ],
        );
        codex_fixture(&home, "25", "x-5", &below.to_string_lossy());
        let stores = stores(&Roots {
            claude: Some(home.clone()),
            codex: Some(home),
        });
        (root, stores)
    }

    fn ids(stores: &[Store], cwd: &Path) -> Vec<String> {
        let found = list(
            &mut Index::default(),
            stores,
            cwd,
            &HashSet::new(),
            LIST_LIMIT,
        );
        let mut ids: Vec<String> = found
            .into_iter()
            .map(|found| found.session.vendor_session_id)
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_conversation_started_below_the_root_is_the_repositorys() {
        let dir = tempfile::tempdir().unwrap();
        let (root, stores) = run_below_the_root(dir.path());
        assert_eq!(ids(&stores, &root), ["c-5", "x-5"]);
        let found = find(&mut Index::default(), &stores, &root, "claude", "c-5").unwrap();
        assert_eq!(found.cwd, root.join("crates/core"));
        assert_eq!(
            found.session.subdirectory.as_deref(),
            Some(Path::new("crates/core"))
        );
        let listed = |roots: &HashSet<PathBuf>| {
            directories(&mut Index::default(), &stores, &HashSet::new(), roots)
        };
        let all = listed(&HashSet::new());
        assert_eq!(all.len(), 1);
        assert_eq!((&all[0].path, all[0].sessions), (&root, 2));
        // A project Ginka already has there keeps its own row.
        let below = root.join("crates/core");
        assert_eq!(listed(&[below.clone()].into())[0].path, below);
    }

    #[test]
    fn a_nested_checkout_and_a_directory_that_is_gone_are_not_the_repositorys() {
        let dir = tempfile::tempdir().unwrap();
        let (root, stores) = run_below_the_root(dir.path());
        // A linked worktree has a `.git` file.
        std::fs::write(root.join("crates/.git"), "gitdir: elsewhere").unwrap();
        assert!(ids(&stores, &root).is_empty());
        std::fs::remove_file(root.join("crates/.git")).unwrap();
        std::fs::remove_dir(root.join("crates/core")).unwrap();
        assert!(ids(&stores, &root).is_empty());
    }

    #[test]
    fn a_sibling_whose_name_goes_on_from_the_roots_is_another_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("comet");
        let sibling = dir.path().join("comet-two");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let home = dir.path().join("home");
        write(
            &home.join(format!(
                "projects/{}/c-6.jsonl",
                claude_project_dir(&sibling)
            )),
            &[
                serde_json::json!({"type": "user", "sessionId": "c-6", "cwd": sibling,
                "message": {"role": "user", "content": "hello"}}),
            ],
        );
        codex_fixture(&home, "25", "x-6", &sibling.to_string_lossy());
        let stores = stores(&Roots {
            claude: Some(home.clone()),
            codex: Some(home),
        });
        assert!(ids(&stores, &root).is_empty());
        assert_eq!(ids(&stores, &sibling), ["c-6", "x-6"]);
    }

    #[test]
    fn a_rollout_codex_has_compressed_is_read_like_any_other() {
        let root = tempfile::tempdir().unwrap();
        let plain = codex_fixture(root.path(), "25", "x-1", CWD);
        let packed = PathBuf::from(format!("{}{COMPRESSED}", plain.display()));
        let text = std::fs::read(&plain).unwrap();
        std::fs::write(
            &packed,
            ruzstd::encoding::compress_to_vec(
                text.as_slice(),
                ruzstd::encoding::CompressionLevel::Fastest,
            ),
        )
        .unwrap();
        // While both are there, the plain one is the one in use.
        assert_eq!(locate("codex", root.path(), "x-1"), Some(plain.clone()));
        std::fs::remove_file(&plain).unwrap();
        assert_eq!(locate("codex", root.path(), "x-1"), Some(packed.clone()));
        let stores = stores(&Roots {
            claude: None,
            codex: Some(root.path().to_path_buf()),
        });
        let found = find(
            &mut Index::default(),
            &stores,
            Path::new(CWD),
            "codex",
            "x-1",
        )
        .unwrap();
        assert_eq!(found.session.title, "Add a dark mode");
        assert_eq!(transcript(&found).unwrap().len(), 3);
        assert_eq!(since("codex", &packed, 0, 1).unwrap().len(), 3);
    }
}
