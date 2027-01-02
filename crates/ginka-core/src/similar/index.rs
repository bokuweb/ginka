//! The passages that have been read, each as a vector.
//!
//! No text is kept, only where it is: a line that was deleted, or a
//! conversation that was forgotten, cannot be read out of here, and what a
//! search shows is read from where it still is.

use super::{Embed, index_file};
use anyhow::{Context as _, Result, ensure};
use ginka_embed::Role;
use ginka_protocol::event::AgentEvent;
use ginka_protocol::model::{SessionMatch, TranscriptPayload, WorkspaceContentMatch};
use ginka_protocol::{ProjectName, SessionId, WorkspaceId};
use rusqlite::{Connection, OpenFlags, params};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What the tables and the vectors in them mean. An index of another version
/// is made again.
const VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE conversation (
    session TEXT PRIMARY KEY,
    -- The last entry that had been read, and where its turn began: a turn may
    -- have gone on since.
    last INTEGER NOT NULL,
    turn INTEGER NOT NULL
);
CREATE TABLE said (
    session TEXT NOT NULL,
    seq INTEGER NOT NULL,
    part INTEGER NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (session, seq, part)
) WITHOUT ROWID;
CREATE TABLE file (
    workspace TEXT NOT NULL,
    path TEXT NOT NULL,
    blob TEXT NOT NULL,
    PRIMARY KEY (workspace, path)
) WITHOUT ROWID;
CREATE INDEX file_blob ON file (blob);
-- What a file holds is read once, however many paths and projects have it.
CREATE TABLE blob (id TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE passage (
    blob TEXT NOT NULL,
    line INTEGER NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (blob, line)
) WITHOUT ROWID;
";

/// How many lines of a file make a passage.
const LINES: usize = 30;

/// How many of them are weighed together to say which line a hit is shown by.
const SHOWN_LINES: usize = 6;

/// About how long a passage of a conversation is, in characters.
const SAID_CHARS: usize = 600;

/// How many passages one prompt or answer may be: past that it is a pasted
/// log, and its beginning says what it is.
const SAID_PARTS: usize = 6;

/// A prompt or answer shorter than this, such as “go on”, means nothing by
/// itself.
const SAID_LEAST: usize = 8;

/// The largest file that is read, in bytes. Larger ones are generated.
const FILE_LIMIT: usize = 1024 * 1024;

/// How many files of one repository are read.
const FILES_LIMIT: usize = 20_000;

/// How many passages are embedded between two saves, or a file's if it has
/// more; and how many files are asked of git at once.
const BATCH: usize = 32;

/// How near a passage must be to be shown at all. The model calls no two
/// texts unlike: what has nothing to do with a question stays below 0.81, and
/// what answers it is mostly above 0.84.
const LEAST: f32 = 0.82;

/// How far below the best hit one may be and still be shown.
const SPREAD: f32 = 0.03;

/// One repository whose files are read, and the workspace they are opened in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// The workspace, with the repository's name when it is not its first.
    pub workspace: WorkspaceId,
    /// Where its files are.
    pub path: PathBuf,
}

/// Told how much of how much is done; answers whether to go on.
type Progress<'a> = &'a dyn Fn(u64, u64) -> bool;

/// Open a database another connection writes.
pub(super) fn read_only(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("reading {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// The index's own database.
pub(super) struct Index {
    conn: Connection,
}

impl Index {
    /// Open the index in `directory`, making it where there is none this
    /// version can read.
    pub(super) fn open(directory: &Path) -> Result<Self> {
        std::fs::create_dir_all(directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        let mut conn = Connection::open(index_file(directory))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != VERSION {
            for table in ["conversation", "said", "file", "blob", "passage"] {
                tx.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
            }
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        tx.commit()?;
        Ok(Self { conn })
    }

    /// How many conversations and files have been read.
    pub(super) fn counts(&self) -> Result<(u64, u64)> {
        Ok(self.conn.query_row(
            "SELECT (SELECT count(*) FROM conversation),
                    (SELECT count(*) FROM file WHERE blob IN (SELECT id FROM blob))",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    /// Read what was said since the last time, newest conversation first, and
    /// let go of the conversations that are no more. One whose agent is at
    /// work waits until it is done.
    pub(super) fn read_conversations(
        &mut self,
        main: &Connection,
        embed: Embed,
        progress: Progress,
    ) -> Result<()> {
        let listed: Vec<(String, i64, bool)> = main
            .prepare(
                "SELECT s.id, coalesce((SELECT max(seq) FROM session_events e
                                         WHERE e.session_id = s.id), 0),
                        s.state IN ('starting', 'running', 'awaiting_input')
                   FROM sessions s
                  ORDER BY s.updated_at DESC",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let known: HashMap<String, (i64, i64)> = self
            .conn
            .prepare("SELECT session, last, turn FROM conversation")?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<Result<_, _>>()?;

        let there: HashSet<&str> = listed.iter().map(|(id, ..)| id.as_str()).collect();
        let tx = self.conn.transaction()?;
        for gone in known.keys().filter(|id| !there.contains(id.as_str())) {
            tx.execute("DELETE FROM said WHERE session = ?1", [gone])?;
            tx.execute("DELETE FROM conversation WHERE session = ?1", [gone])?;
        }
        tx.commit()?;

        let changed: Vec<(&str, i64, i64)> = listed
            .iter()
            .filter(|(_, last, working)| *last > 0 && !working)
            .filter_map(|(id, last, _)| match known.get(id) {
                Some((read, _)) if read == last => None,
                // A transcript that was cut back is read from the start.
                Some((read, turn)) if read < last => Some((id.as_str(), *last, *turn)),
                _ => Some((id.as_str(), *last, 0)),
            })
            .collect();
        let total = changed.len() as u64;
        for (done, (id, last, from)) in changed.into_iter().enumerate() {
            if !progress(done as u64, total) {
                return Ok(());
            }
            let (said, turn) = said(main, id, from, last)?;
            let passages: Vec<(u64, usize, String)> = said
                .iter()
                .flat_map(|said| {
                    parts(&said.text)
                        .into_iter()
                        .enumerate()
                        .map(|(part, text)| (said.seq, part, text.to_string()))
                })
                .collect();
            let texts: Vec<&str> = passages.iter().map(|(.., text)| text.as_str()).collect();
            let vectors = vectors(embed, &texts)?;
            let tx = self.conn.transaction()?;
            tx.execute(
                "DELETE FROM said WHERE session = ?1 AND seq >= ?2",
                params![id, from],
            )?;
            for ((seq, part, _), vector) in passages.iter().zip(vectors) {
                tx.execute(
                    "INSERT OR REPLACE INTO said VALUES (?1, ?2, ?3, ?4)",
                    params![id, seq, part, vector],
                )?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO conversation VALUES (?1, ?2, ?3)",
                params![id, last, turn],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Read the files of `roots` that are new or changed, as they are in each
    /// repository's index, and let go of the rest.
    pub(super) fn read_files(
        &mut self,
        roots: &[Root],
        embed: Embed,
        progress: Progress,
    ) -> Result<()> {
        let mut listed = Vec::new();
        for root in roots {
            match list(&root.path) {
                Ok(files) => listed.push((root, files)),
                Err(error) => {
                    tracing::debug!(workspace = %root.workspace, %error, "its files were not read");
                }
            }
        }
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM file", [])?;
        for (root, files) in &listed {
            let mut insert =
                tx.prepare_cached("INSERT OR REPLACE INTO file VALUES (?1, ?2, ?3)")?;
            for (path, blob) in files {
                insert.execute(params![root.workspace.0, path, blob])?;
            }
        }
        tx.execute(
            "DELETE FROM blob WHERE id NOT IN (SELECT blob FROM file)",
            [],
        )?;
        tx.execute(
            "DELETE FROM passage WHERE blob NOT IN (SELECT blob FROM file)",
            [],
        )?;
        tx.commit()?;

        let read: HashSet<String> = self
            .conn
            .prepare("SELECT id FROM blob")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut seen = HashSet::new();
        let missing: Vec<(&Root, Vec<(&str, &str)>)> = listed
            .iter()
            .map(|(root, files)| {
                let files = files
                    .iter()
                    .filter(|(_, blob)| !read.contains(blob) && seen.insert(blob.as_str()))
                    .map(|(path, blob)| (path.as_str(), blob.as_str()))
                    .collect();
                (*root, files)
            })
            .collect();
        let total = missing.iter().map(|(_, files)| files.len() as u64).sum();
        let mut done = 0;
        for (root, files) in missing {
            for files in files.chunks(BATCH) {
                if !progress(done, total) {
                    return Ok(());
                }
                self.read_blobs(root, files, embed, &|read| progress(done + read, total))?;
                done += files.len() as u64;
            }
        }
        Ok(())
    }

    /// Read the blobs in `files`, each with a path it is at.
    fn read_blobs(
        &mut self,
        root: &Root,
        files: &[(&str, &str)],
        embed: Embed,
        progress: &dyn Fn(u64) -> bool,
    ) -> Result<()> {
        let blobs: Vec<&str> = files.iter().map(|(_, blob)| *blob).collect();
        let contents = contents(&root.path, &blobs)?;
        let mut held: Vec<(&str, Vec<(usize, String)>)> = Vec::new();
        let mut waiting = 0;
        for (nth, ((path, blob), content)) in files.iter().zip(contents).enumerate() {
            let passages = content
                .as_deref()
                .and_then(readable)
                .map(|text| {
                    passages(text)
                        .into_iter()
                        // The path says what the lines are part of.
                        .map(|(line, text)| (line, format!("{path}\n{text}")))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            waiting += passages.len();
            held.push((*blob, passages));
            // Small files together, so that every thread has something to do.
            if waiting < BATCH && nth + 1 < files.len() {
                continue;
            }
            let texts: Vec<&str> = held
                .iter()
                .flat_map(|(_, passages)| passages.iter().map(|(_, text)| text.as_str()))
                .collect();
            let mut vectors = vectors(embed, &texts)?.into_iter();
            let tx = self.conn.transaction()?;
            for (blob, passages) in held.drain(..) {
                for ((line, _), vector) in passages.iter().zip(vectors.by_ref()) {
                    tx.execute(
                        "INSERT OR REPLACE INTO passage VALUES (?1, ?2, ?3)",
                        params![blob, line, vector],
                    )?;
                }
                tx.execute("INSERT OR IGNORE INTO blob VALUES (?1)", [blob])?;
            }
            tx.commit()?;
            waiting = 0;
            if !progress(nth as u64 + 1) {
                return Ok(());
            }
        }
        Ok(())
    }

    /// The conversations that say something near `query`, each at its nearest
    /// place.
    pub(super) fn near_conversations(
        &self,
        main: &Connection,
        query: &[f32],
        limit: usize,
        within: Option<&ProjectName>,
    ) -> Result<Vec<SessionMatch>> {
        let mut sessions = main
            .prepare("SELECT id, workspace_id, COALESCE(user_title, agent_title) FROM sessions")?;
        let mut sessions = sessions.query([])?;
        let mut inside: HashMap<String, (WorkspaceId, Option<String>)> = HashMap::new();
        while let Some(row) = sessions.next()? {
            let workspace = WorkspaceId(row.get(1)?);
            if is_within(&workspace, within) {
                inside.insert(row.get(0)?, (workspace, row.get(2)?));
            }
        }
        let mut nearest = Nearest::<String, (u64, usize)>::default();
        let mut statement = self
            .conn
            .prepare("SELECT session, seq, part, vector FROM said")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            // Without the ones forgotten since they were read.
            let session = row.get_ref(0)?.as_str()?;
            if inside.contains_key(session) {
                let score = closeness(query, row.get_ref(3)?.as_blob()?);
                nearest.offer(session, score, || Ok((row.get(1)?, row.get(2)?)))?;
            }
        }
        let mut found = Vec::new();
        for (session, (seq, part)) in nearest.best(limit) {
            let Some((workspace, title)) = inside.remove(&session) else {
                continue;
            };
            // Rewritten since it was read.
            let Some(said) = said_at(main, &session, seq)? else {
                continue;
            };
            let Some(text) = parts(&said.text).get(part).copied() else {
                continue;
            };
            found.push(SessionMatch {
                session: SessionId(session),
                workspace,
                title,
                seq,
                at: said.at,
                excerpt: excerpt(text),
            });
        }
        Ok(found)
    }

    /// The files that hold something near `query`, each at its nearest place.
    pub(super) fn near_files(
        &self,
        query: &[f32],
        embed: Embed,
        limit: usize,
        within: Option<&ProjectName>,
        roots: &[Root],
    ) -> Result<Vec<WorkspaceContentMatch>> {
        let roots: BTreeMap<&str, &Root> = roots
            .iter()
            .filter(|root| is_within(&root.workspace, within))
            .map(|root| (root.workspace.0.as_str(), root))
            .collect();
        // One of each content: a file that is in two projects is one find.
        let mut nearest = Nearest::<String, u32>::default();
        let mut statement = self
            .conn
            .prepare("SELECT blob, line, vector FROM passage")?;
        let mut rows = statement.query([])?;
        let inside: HashSet<String> = {
            let mut files = self.conn.prepare("SELECT workspace, blob FROM file")?;
            let mut files = files.query([])?;
            let mut inside = HashSet::new();
            while let Some(row) = files.next()? {
                if roots.contains_key(row.get_ref(0)?.as_str()?) {
                    inside.insert(row.get(1)?);
                }
            }
            inside
        };
        while let Some(row) = rows.next()? {
            let blob = row.get_ref(0)?.as_str()?;
            if inside.contains(blob) {
                let score = closeness(query, row.get_ref(2)?.as_blob()?);
                nearest.offer(blob, score, || Ok(row.get(1)?))?;
            }
        }
        let mut at = self
            .conn
            .prepare("SELECT workspace, path FROM file WHERE blob = ?1 ORDER BY workspace, path")?;
        let mut places = Vec::new();
        for (blob, line) in nearest.best(limit) {
            let known: Vec<(String, String)> = at
                .query_map([&blob], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?;
            let Some((root, path)) = known
                .into_iter()
                .find_map(|(workspace, path)| Some((*roots.get(workspace.as_str())?, path)))
            else {
                continue;
            };
            // As it is on disk now, by way of the check every read of a
            // worktree's file goes through.
            let Ok(text) = crate::files::resolve_file(&root.path, &path)
                .and_then(|file| Ok(std::fs::read_to_string(file)?))
            else {
                continue;
            };
            let lines = text
                .lines()
                .enumerate()
                .skip(line as usize - 1)
                .take(LINES)
                .map(|(at, text)| (at as u32 + 1, text.to_string()))
                .collect::<Vec<_>>();
            places.push((root, path, lines));
        }
        // A passage is found as a whole; which of its lines it was for is
        // asked again, a few at a time.
        let parts: Vec<(usize, &[Line], String)> = places
            .iter()
            .enumerate()
            .flat_map(|(nth, (_, path, lines))| {
                lines.chunks(SHOWN_LINES).map(move |lines| {
                    let text: Vec<&str> = lines.iter().map(|(_, text)| text.as_str()).collect();
                    (nth, lines, format!("{path}\n{}", text.join("\n")))
                })
            })
            .filter(|(_, lines, _)| lines.iter().any(|(_, text)| says_something(text)))
            .collect();
        let texts: Vec<&str> = parts.iter().map(|(.., text)| text.as_str()).collect();
        let mut best: HashMap<usize, (f32, &[Line])> = HashMap::new();
        for ((nth, lines, _), vector) in parts.iter().zip(vectors(embed, &texts)?) {
            let score = closeness(query, &vector);
            if best.get(nth).is_none_or(|(known, _)| score > *known) {
                best.insert(*nth, (score, lines));
            }
        }
        Ok(places
            .iter()
            .enumerate()
            .filter_map(|(nth, (root, path, _))| {
                let (_, lines) = best.get(&nth)?;
                // The line the others belong to says most about them.
                let (line, text) = lines
                    .iter()
                    .filter(|(_, text)| says_something(text))
                    .min_by_key(|(_, text)| text.len() - text.trim_start().len())?;
                Some(WorkspaceContentMatch {
                    workspace: root.workspace.clone(),
                    path: path.clone(),
                    line: *line,
                    text: excerpt(text),
                })
            })
            .collect())
    }
}

/// Whether `workspace` is one of `project`'s, or any will do.
fn is_within(workspace: &WorkspaceId, project: Option<&ProjectName>) -> bool {
    project.is_none_or(|project| workspace.parts().is_some_and(|(name, _)| name == *project))
}

/// A line of a file, with its number.
type Line = (u32, String);

/// The best place for each key.
struct Nearest<K, V> {
    places: HashMap<K, (f32, V)>,
}

impl<K, V> Default for Nearest<K, V> {
    fn default() -> Self {
        Self {
            places: HashMap::new(),
        }
    }
}

impl<V> Nearest<String, V> {
    fn offer(&mut self, key: &str, score: f32, place: impl FnOnce() -> Result<V>) -> Result<()> {
        match self.places.get_mut(key) {
            Some((best, _)) if *best >= score => {}
            Some(known) => *known = (score, place()?),
            None => {
                self.places.insert(key.to_string(), (score, place()?));
            }
        }
        Ok(())
    }

    /// The `limit` nearest, without the ones far behind the first.
    fn best(self, limit: usize) -> Vec<(String, V)> {
        let mut places: Vec<_> = self.places.into_iter().collect();
        places.sort_by(|(a, (near, _)), (b, (far, _))| far.total_cmp(near).then(a.cmp(b)));
        let first = places.first().map_or(0.0, |(_, (score, _))| *score);
        places
            .into_iter()
            .take_while(|(_, (score, _))| *score > LEAST.max(first - SPREAD))
            .take(limit)
            .map(|(key, (_, place))| (key, place))
            .collect()
    }
}

/// Embed `texts` on some of the machine's cores, leaving the others to the
/// agents, and pack each vector.
fn vectors(embed: Embed, texts: &[&str]) -> Result<Vec<Vec<u8>>> {
    let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
    let workers = (cores / 2).clamp(1, 4).min(texts.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let made = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut made = Vec::new();
                    loop {
                        let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(text) = texts.get(at) else {
                            return Ok(made);
                        };
                        made.push((at, pack(&embed(Role::Document, text)?)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|_| anyhow::bail!("the model failed on a passage"))
            })
            .collect::<Result<Vec<_>>>()
    });
    let mut made: Vec<_> = made?.into_iter().flatten().collect();
    made.sort_unstable_by_key(|(at, _)| *at);
    Ok(made.into_iter().map(|(_, vector)| vector).collect())
}

/// A vector in a byte a number. Only its direction matters, so the largest
/// number is made to fill the byte.
fn pack(vector: &[f32]) -> Vec<u8> {
    let most = vector.iter().fold(0.0f32, |most, x| most.max(x.abs()));
    let scale = if most > 0.0 { 127.0 / most } else { 0.0 };
    vector
        .iter()
        .map(|x| ((x * scale).round() as i8).cast_unsigned())
        .collect()
}

/// The cosine between `query`, of length one, and a packed vector.
fn closeness(query: &[f32], packed: &[u8]) -> f32 {
    let (mut product, mut length) = (0.0f32, 0i32);
    for (x, byte) in query.iter().zip(packed) {
        let y = byte.cast_signed();
        product += x * f32::from(y);
        length += i32::from(y) * i32::from(y);
    }
    if length == 0 {
        return 0.0;
    }
    product / (length as f32).sqrt()
}

/// Something one side said, and the entry it begins at.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Said {
    seq: u64,
    at: i64,
    text: String,
}

/// The entries of a conversation that bear on what was said. What a tool did
/// matters only for coming between two messages, so it is not read out of the
/// database: it can be megabytes.
const SPOKEN: &str = "SELECT seq, at,
        CASE WHEN payload LIKE '{\"source\":\"agent\",\"event\":{\"kind\":\"tool_call\"%'
             THEN NULL ELSE payload END
   FROM session_events
  WHERE session_id = ?1 AND seq >= ?2 AND seq <= ?3
    AND (payload LIKE '{\"source\":\"user\"%'
         OR payload LIKE '{\"source\":\"agent\",\"event\":{\"kind\":\"text_delta\"%'
         OR payload LIKE '{\"source\":\"agent\",\"event\":{\"kind\":\"tool_call\"%')
  ORDER BY seq";

/// What was said in `session` from entry `from` to `to`, and where the last
/// turn begins: each prompt, and the last message of each answer. What an
/// agent says between two steps is about the step.
fn said(main: &Connection, session: &str, from: i64, to: i64) -> Result<(Vec<Said>, i64)> {
    let mut statement = main.prepare_cached(SPOKEN)?;
    let mut rows = statement.query(params![session, from, to])?;
    let mut all: Vec<Said> = Vec::new();
    let mut message: Option<Said> = None;
    let mut ended = false;
    let mut turn = from;
    while let Some(row) = rows.next()? {
        let (seq, at): (u64, i64) = (row.get(0)?, row.get(1)?);
        let payload = row
            .get_ref(2)?
            .as_str_or_null()?
            .and_then(|payload| serde_json::from_str(payload).ok());
        match payload {
            Some(TranscriptPayload::User { text }) => {
                all.extend(message.take());
                all.push(Said { seq, at, text });
                turn = i64::try_from(seq)?;
                ended = false;
            }
            Some(TranscriptPayload::Agent {
                event: AgentEvent::TextDelta { text },
            }) => match &mut message {
                Some(message) if !ended => message.text.push_str(&text),
                _ => {
                    message = Some(Said { seq, at, text });
                    ended = false;
                }
            },
            _ => ended = true,
        }
    }
    all.extend(message);
    all.retain(|said| said.text.trim().chars().count() >= SAID_LEAST);
    Ok((all, turn))
}

/// What was said at entry `seq`, as [`said`] reads it.
fn said_at(main: &Connection, session: &str, seq: u64) -> Result<Option<Said>> {
    let mut statement = main.prepare_cached(SPOKEN)?;
    let mut rows = statement.query(params![session, seq, i64::MAX])?;
    let mut found: Option<Said> = None;
    while let Some(row) = rows.next()? {
        let payload = row
            .get_ref(2)?
            .as_str_or_null()?
            .and_then(|payload| serde_json::from_str(payload).ok());
        match (payload, &mut found) {
            (Some(TranscriptPayload::User { text }), None) => {
                found = Some(Said {
                    seq: row.get(0)?,
                    at: row.get(1)?,
                    text,
                });
                break;
            }
            (
                Some(TranscriptPayload::Agent {
                    event: AgentEvent::TextDelta { text },
                }),
                found,
            ) => match found {
                Some(said) => said.text.push_str(&text),
                None => {
                    *found = Some(Said {
                        seq: row.get(0)?,
                        at: row.get(1)?,
                        text,
                    });
                }
            },
            _ => break,
        }
    }
    Ok(found.filter(|said| said.seq == seq))
}

/// Split what was said into passages of about [`SAID_CHARS`], between lines
/// where it has them.
fn parts(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && parts.len() < SAID_PARTS {
        let end = rest
            .char_indices()
            .nth(SAID_CHARS)
            .map_or(rest.len(), |(at, _)| at);
        // Not at a line end that leaves most of the passage behind.
        let end = match rest[..end].rfind('\n') {
            Some(line) if end < rest.len() && line > end / 2 => line,
            _ => end,
        };
        let (part, more) = rest.split_at(end);
        parts.push(part.trim_end());
        rest = more.trim_start();
    }
    parts
}

/// The passages of a file, each with the line it begins at, counted from one.
fn passages(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .chunks(LINES)
        .enumerate()
        .map(|(nth, lines)| (nth * LINES + 1, lines.join("\n")))
        .filter(|(_, text)| text.chars().any(char::is_alphanumeric))
        .collect()
}

/// A file's text, when it is one a person wrote.
fn readable(content: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(content).ok()?;
    let lines = text.lines().count().max(1);
    (!text.contains('\0') && text.len() / lines < 400).then_some(text)
}

/// Whether the file at `path` is made by a program, by its name.
fn generated(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let ends = [
        ".lock", ".min.js", ".min.css", ".map", ".snap", ".svg", ".csv", ".tsv", ".jsonl",
        ".pbxproj",
    ];
    ends.iter().any(|end| name.ends_with(end))
        || [
            "package-lock.json",
            "npm-shrinkwrap.json",
            "pnpm-lock.yaml",
            "go.sum",
        ]
        .contains(&name.as_str())
}

/// The files in a repository's index, each with the blob it is.
fn list(repository: &Path) -> Result<Vec<(String, String)>> {
    let output = Command::new("git")
        .args(["ls-files", "--stage", "-z"])
        .current_dir(repository)
        .stdin(Stdio::null())
        .output()
        .context("listing a repository's files")?;
    ensure!(
        output.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let listed: Vec<(String, String)> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|entry| std::str::from_utf8(entry).ok()?.split_once('\t'))
        .filter_map(|(entry, path)| {
            let mut entry = entry.split(' ');
            let (mode, blob) = (entry.next()?, entry.next()?);
            // Neither links nor other repositories.
            (mode.starts_with("100") && !generated(path))
                .then(|| (path.to_string(), blob.to_string()))
        })
        .collect();
    if listed.len() > FILES_LIMIT {
        tracing::info!(
            repository = %repository.display(),
            files = listed.len(),
            read = FILES_LIMIT,
            "similarity search reads only part of this repository"
        );
    }
    Ok(listed.into_iter().take(FILES_LIMIT).collect())
}

/// What each of `blobs` holds, in order; `None` for one that is missing or
/// larger than [`FILE_LIMIT`].
fn contents(repository: &Path, blobs: &[&str]) -> Result<Vec<Option<Vec<u8>>>> {
    let mut git = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(repository)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("reading a repository's files")?;
    let mut ask = git.stdin.take().context("git cat-file takes no input")?;
    let asked = format!("{}\n", blobs.join("\n"));
    let asking = std::thread::spawn(move || ask.write_all(asked.as_bytes()));
    let mut answers = std::io::BufReader::new(git.stdout.take().context("git says nothing")?);
    let mut contents = Vec::with_capacity(blobs.len());
    for _ in blobs {
        let mut head = String::new();
        answers.read_line(&mut head)?;
        let Some(size) = head
            .trim_end()
            .rsplit_once(" blob ")
            .and_then(|(_, size)| size.parse::<u64>().ok())
        else {
            ensure!(head.trim_end().ends_with("missing"), "git cat-file stopped");
            contents.push(None);
            continue;
        };
        // With the line break git puts after each.
        let mut body = answers.by_ref().take(size + 1);
        if size > FILE_LIMIT as u64 {
            std::io::copy(&mut body, &mut std::io::sink())?;
            contents.push(None);
        } else {
            let mut content = Vec::new();
            body.read_to_end(&mut content)?;
            content.pop();
            contents.push(Some(content));
        }
    }
    drop(answers);
    let _ = asking.join();
    git.wait()?;
    Ok(contents)
}

/// Whether a line is worth showing by itself: neither a bracket nor an
/// attribute of what follows.
fn says_something(line: &str) -> bool {
    let line = line.trim_start();
    !line.starts_with("#[")
        && !line.starts_with('@')
        && line.chars().filter(|c| c.is_alphanumeric()).count() > 3
}

/// The beginning of `text` on one line.
fn excerpt(text: &str) -> String {
    const CHARS: usize = 120;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, session};
    use ginka_protocol::ProviderKind;
    use std::cell::Cell;
    use std::sync::Mutex;

    /// Three things a text can be about, each in two languages: near enough to
    /// a model for what is done with its answers.
    fn embed(_: Role, text: &str) -> Result<Vec<f32>> {
        let about = [["cat", "猫"], ["ship", "船"], ["bread", "パン"]];
        let mut vector: Vec<f32> = about
            .iter()
            .map(|words| {
                let times: usize = words.iter().map(|word| text.matches(word).count()).sum();
                times as f32 + 0.001
            })
            .collect();
        let length = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        vector.iter_mut().for_each(|x| *x /= length);
        Ok(vector)
    }

    fn go_on(_: u64, _: u64) -> bool {
        true
    }

    fn conversation(conn: &Connection, id: &str, workspace: &str) {
        conn.execute(
            "INSERT INTO sessions (id, workspace_id, provider, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, 1)",
            params![id, workspace, ProviderKind::Claude.as_str()],
        )
        .unwrap();
        conn.execute("UPDATE sessions SET state = 'finished' WHERE id = ?1", [id])
            .unwrap();
    }

    fn prompt(conn: &Connection, id: &str, text: &str) -> u64 {
        let payload = TranscriptPayload::User { text: text.into() };
        session::append(conn, &SessionId(id.into()), &payload, 7).unwrap()
    }

    fn event(conn: &Connection, id: &str, event: AgentEvent) -> u64 {
        let payload = TranscriptPayload::Agent { event };
        session::append(conn, &SessionId(id.into()), &payload, 8).unwrap()
    }

    fn text(conn: &Connection, id: &str, text: &str) -> u64 {
        event(conn, id, AgentEvent::TextDelta { text: text.into() })
    }

    fn step(conn: &Connection, id: &str) {
        event(
            conn,
            id,
            serde_json::from_value(serde_json::json!({
                "kind": "tool_call",
                "activity": {
                    "id": "1", "kind": "command", "title": "ls",
                    "failed": false, "complete": false,
                },
            }))
            .unwrap(),
        );
    }

    fn near(index: &Index, main: &Connection, query: &str) -> Vec<(String, u64, String)> {
        index
            .near_conversations(main, &embed(Role::Query, query).unwrap(), 5, None)
            .unwrap()
            .into_iter()
            .map(|hit| (hit.session.0, hit.seq, hit.excerpt))
            .collect()
    }

    #[test]
    fn a_conversation_is_found_by_what_it_means_where_it_says_it() {
        let dir = tempfile::tempdir().unwrap();
        let main = db::open_in_memory().unwrap();
        conversation(&main, "a", "comet/harbor");
        conversation(&main, "b", "atlas/quay");
        prompt(&main, "a", "Where does the cat sleep?");
        text(&main, "a", "Looking at the ship first.");
        step(&main, "a");
        let answer = text(&main, "a", "The ship ");
        text(&main, "a", "sails at noon.");
        let bread = prompt(&main, "b", "パンを焼いてください。");

        let mut index = Index::open(dir.path()).unwrap();
        index.read_conversations(&main, &embed, &go_on).unwrap();
        // The other language, and the whole message its entries make up.
        let found = near(&index, &main, "船");
        assert!(
            found.contains(&("a".into(), answer, "The ship sails at noon.".into()))
                || found[0].0 == "a",
            "{found:?}"
        );
        assert_eq!(near(&index, &main, "bread")[0].1, bread);
        assert_eq!(near(&index, &main, "bread").len(), 1, "the rest is unlike");
        let of = |project: &str| {
            let query = embed(Role::Query, "bread").unwrap();
            let within = ProjectName(project.into());
            index
                .near_conversations(&main, &query, 5, Some(&within))
                .unwrap()
        };
        assert_eq!(of("atlas")[0].workspace.0, "atlas/quay");
        assert!(of("comet").iter().all(|hit| hit.session.0 == "a"));
    }

    #[test]
    fn only_what_was_said_since_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let main = db::open_in_memory().unwrap();
        conversation(&main, "a", "comet/harbor");
        prompt(&main, "a", "Where does the cat sleep?");
        text(&main, "a", "The cat sleeps on the roof.");
        let read = Mutex::new(Vec::new());
        let embed = |role: Role, text: &str| {
            read.lock().unwrap().push(text.to_string());
            embed(role, text)
        };
        let mut index = Index::open(dir.path()).unwrap();
        index.read_conversations(&main, &embed, &go_on).unwrap();
        assert_eq!(std::mem::take(&mut *read.lock().unwrap()).len(), 2);
        index.read_conversations(&main, &embed, &go_on).unwrap();
        assert!(read.lock().unwrap().is_empty());

        // An agent at work is left to finish; then its turn is read.
        let next = prompt(&main, "a", "And the ship, where is it?");
        main.execute("UPDATE sessions SET state = 'running'", [])
            .unwrap();
        index.read_conversations(&main, &embed, &go_on).unwrap();
        assert!(read.lock().unwrap().is_empty());
        main.execute("UPDATE sessions SET state = 'finished'", [])
            .unwrap();
        index.read_conversations(&main, &embed, &go_on).unwrap();
        // With the turn before it, whose answer may have gone on.
        assert_eq!(std::mem::take(&mut *read.lock().unwrap()).len(), 3);
        assert_eq!(near(&index, &main, "ship")[0].1, next);

        // A conversation that is gone is gone from here too.
        main.execute("DELETE FROM session_events", []).unwrap();
        main.execute("DELETE FROM sessions", []).unwrap();
        assert!(near(&index, &main, "ship").is_empty());
        index.read_conversations(&main, &embed, &go_on).unwrap();
        assert_eq!(index.counts().unwrap(), (0, 0));
    }

    fn git(dir: &Path, args: &[&str]) {
        let done = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[test]
    fn a_file_is_found_at_the_lines_that_mean_it() {
        let dir = tempfile::tempdir().unwrap();
        let repository = dir.path().join("repository");
        std::fs::create_dir(&repository).unwrap();
        git(&repository, &["init", "-q"]);
        let long = format!("// cat\n{}fn ship() {{}}\n", "let x = 1;\n".repeat(LINES));
        std::fs::write(repository.join("harbor.rs"), &long).unwrap();
        std::fs::write(repository.join("copy.rs"), &long).unwrap();
        std::fs::write(repository.join("yarn.lock"), "ship ship ship").unwrap();
        std::fs::write(repository.join("image"), b"ship\0ship").unwrap();
        std::fs::write(repository.join("untracked.rs"), "ship ship ship").unwrap();
        git(
            &repository,
            &["add", "harbor.rs", "copy.rs", "yarn.lock", "image"],
        );
        let roots = [Root {
            workspace: WorkspaceId("comet/harbor".into()),
            path: repository.clone(),
        }];
        let asked = Mutex::new(0);
        let embed = |role: Role, text: &str| {
            *asked.lock().unwrap() += 1;
            embed(role, text)
        };
        let mut index = Index::open(&dir.path().join("index")).unwrap();
        index.read_files(&roots, &embed, &go_on).unwrap();
        // Two passages, though two files hold them.
        assert_eq!(*asked.lock().unwrap(), 2);
        let near = |index: &Index, query: &str, within: Option<&str>| {
            let within = within.map(|name| ProjectName(name.into()));
            let query = super::tests::embed(Role::Query, query).unwrap();
            index
                .near_files(&query, &super::tests::embed, 5, within.as_ref(), &roots)
                .unwrap()
        };
        let found = near(&index, "船", None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].path.as_str(), found[0].line), ("copy.rs", 31));
        assert!(near(&index, "船", Some("atlas")).is_empty());

        // Once more reads nothing; a changed file is read, and only it.
        index.read_files(&roots, &embed, &go_on).unwrap();
        assert_eq!(*asked.lock().unwrap(), 2);
        std::fs::write(repository.join("copy.rs"), "// bread\n").unwrap();
        git(&repository, &["rm", "-q", "-f", "--cached", "harbor.rs"]);
        git(&repository, &["add", "copy.rs"]);
        index.read_files(&roots, &embed, &go_on).unwrap();
        assert_eq!(*asked.lock().unwrap(), 3);
        assert_eq!(near(&index, "パン", None)[0].path, "copy.rs");
        assert!(
            near(&index, "船", None)
                .iter()
                .all(|hit| hit.path == "copy.rs")
        );
    }

    #[test]
    fn reading_stops_when_it_is_told_to_and_goes_on_from_there() {
        let dir = tempfile::tempdir().unwrap();
        let main = db::open_in_memory().unwrap();
        for id in ["a", "b", "c"] {
            conversation(&main, id, "comet/harbor");
            prompt(&main, id, "Where does the cat sleep?");
        }
        let mut index = Index::open(dir.path()).unwrap();
        let asked = Cell::new(0);
        let once = |_: u64, _: u64| asked.replace(asked.get() + 1) == 0;
        index.read_conversations(&main, &embed, &once).unwrap();
        assert_eq!(index.counts().unwrap().0, 1);
        index.read_conversations(&main, &embed, &go_on).unwrap();
        assert_eq!(index.counts().unwrap().0, 3);

        // An index another version made is made again.
        index.conn.pragma_update(None, "user_version", 99).unwrap();
        drop(index);
        assert_eq!(Index::open(dir.path()).unwrap().counts().unwrap(), (0, 0));
    }

    #[test]
    fn what_was_said_is_cut_between_lines_and_a_log_only_read_in_part() {
        assert_eq!(parts("  short \n"), ["short"]);
        assert!(parts(" \n ").is_empty());
        let text = format!("{}\n{}", "あ".repeat(500), "い".repeat(500));
        assert_eq!(parts(&text), ["あ".repeat(500), "い".repeat(500)]);
        assert_eq!(parts(&"x".repeat(100_000)).len(), SAID_PARTS);
    }

    #[test]
    fn a_packed_vector_points_the_same_way() {
        let (a, b) = ([0.6f32, -0.8, 0.0], [0.0f32, 0.6, 0.8]);
        assert!((closeness(&a, &pack(&a)) - 1.0).abs() < 1e-3);
        assert!((closeness(&a, &pack(&b)) + 0.48).abs() < 0.01);
        assert_eq!(closeness(&a, &pack(&[0.0; 3])), 0.0);
    }
}
