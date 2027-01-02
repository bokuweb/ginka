//! Finding what means the same as a question, rather than what holds its
//! words: in every conversation, and in the files of every project.
//!
//! A model of [`ginka_embed`] turns each passage into a vector, on this
//! machine and with nothing sent anywhere; a question is answered with the
//! passages whose vectors lie closest to its own. What is kept is derived and
//! lives in a directory of its own ([`crate::paths::Paths::similar`]): deleting
//! it costs the time to make it again and nothing else.
//!
//! Off until it is asked for, because the model is a download of some 150 MB
//! and reading everything for the first time keeps a few cores busy for
//! minutes. From then on the daemon calls [`Similar::tend`] on its own beat,
//! which reads only what has changed.

mod index;
mod model;

pub use index::Root;

use anyhow::{Context as _, Result};
use ginka_embed::{Embedder, Role};
use ginka_protocol::ProjectName;
use ginka_protocol::model::{SessionMatch, SimilarPhase, SimilarState, WorkspaceContentMatch};
use index::Index;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How much of a passage the model reads, in tokens.
const PASSAGE_TOKENS: usize = 320;

/// How much of a question it reads.
const QUERY_TOKENS: usize = 128;

/// How often what was said since is read.
const TEND_EVERY: Duration = Duration::from_secs(60);

/// How often the projects' files are listed.
const LIST_FILES_EVERY: Duration = Duration::from_secs(300);

/// How long to wait after something failed, such as the download.
const RETRY_AFTER: Duration = Duration::from_secs(600);

/// How long the model stays in memory with nothing to do.
const KEEP_MODEL: Duration = Duration::from_secs(300);

/// Turns texts into vectors. A test brings its own.
type Embed<'a> = &'a (dyn Fn(Role, &str) -> Result<Vec<f32>> + Sync);

/// What was found, nearest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    /// Where conversations say something like it.
    pub conversations: Vec<SessionMatch>,
    /// Where files do.
    pub files: Vec<WorkspaceContentMatch>,
}

/// The model in memory, and when it was last used.
type Loaded = Option<(Instant, Arc<Embedder>)>;

/// The index, its model, and how far both have come.
pub struct Similar {
    directory: PathBuf,
    /// The daemon's database, read through a connection of its own.
    database: PathBuf,
    on: AtomicBool,
    busy: AtomicBool,
    next: Mutex<Option<Instant>>,
    next_files: Mutex<Option<Instant>>,
    state: Mutex<SimilarState>,
    loaded: Mutex<Loaded>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Similar {
    /// An index kept in `directory`, over the conversations in `database`.
    /// Nothing is read or made until it is turned on and tended.
    pub fn new(directory: PathBuf, database: PathBuf) -> Self {
        Self {
            directory,
            database,
            on: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            next: Mutex::new(None),
            next_files: Mutex::new(None),
            state: Mutex::new(SimilarState::default()),
            loaded: Mutex::new(None),
        }
    }

    /// Turn it on or off. Off stops what is being read within a moment, and
    /// keeps what has been.
    pub fn set(&self, on: bool) {
        if self.on.swap(on, Ordering::SeqCst) != on {
            *lock(&self.next) = None;
            *lock(&self.next_files) = None;
            *lock(&self.state) = SimilarState {
                phase: if on {
                    SimilarPhase::Starting
                } else {
                    SimilarPhase::Off
                },
                ..SimilarState::default()
            };
            if !on {
                *lock(&self.loaded) = None;
            }
        }
    }

    /// How far it has come.
    pub fn state(&self) -> SimilarState {
        lock(&self.state).clone()
    }

    /// Whether [`Similar::tend`] has something to do now.
    pub fn due(&self) -> bool {
        let now = Instant::now();
        let mut loaded = lock(&self.loaded);
        if loaded
            .as_ref()
            .is_some_and(|(used, _)| now.duration_since(*used) > KEEP_MODEL)
        {
            *loaded = None;
        }
        self.on.load(Ordering::SeqCst)
            && !self.busy.load(Ordering::SeqCst)
            && lock(&self.next).is_none_or(|next| now >= next)
    }

    /// Fetch the model if it is not here, and read what has changed since the
    /// last time. Blocks for as long as that takes. `roots` names where each
    /// project's files are, and is asked only when they are to be read.
    pub fn tend(&self, roots: impl FnOnce() -> Vec<Root>) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let _done = Done(&self.busy);
        let done = self.tend_now(roots);
        let on = self.on.load(Ordering::SeqCst);
        let wait = match &done {
            Ok(()) => TEND_EVERY,
            Err(_) => RETRY_AFTER,
        };
        *lock(&self.next) = Some(Instant::now() + wait);
        if let Err(error) = done
            && on
        {
            tracing::warn!(error = %format!("{error:#}"), "similarity search could not be brought up to date");
            self.note(|state| {
                state.phase = SimilarPhase::Failed;
                state.error = Some(format!("{error:#}"));
            });
        }
    }

    /// Change the state, unless it was turned off meanwhile.
    fn note(&self, change: impl FnOnce(&mut SimilarState)) {
        if self.on.load(Ordering::SeqCst) {
            change(&mut lock(&self.state));
        }
    }

    fn tend_now(&self, roots: impl FnOnce() -> Vec<Root>) -> Result<()> {
        let on = || self.on.load(Ordering::SeqCst);
        model::fetch(&self.model(), |done, total| {
            self.note(|state| {
                *state = SimilarState {
                    phase: SimilarPhase::Downloading,
                    done,
                    total,
                    ..SimilarState::default()
                };
            });
            on()
        })?;
        let progress = |done: u64, total: u64| {
            self.note(|state| {
                state.phase = SimilarPhase::Indexing;
                (state.done, state.total) = (done, total);
                state.error = None;
            });
            on()
        };
        // In memory only once there is something to read.
        let embed = |role: Role, text: &str| Ok(self.embedder()?.embed(role, text, PASSAGE_TOKENS));
        let mut index = Index::open(&self.directory)?;
        let main = index::read_only(&self.database)?;
        index.read_conversations(&main, &embed, &progress)?;
        let list = lock(&self.next_files).is_none_or(|next| Instant::now() >= next);
        if list && on() {
            index.read_files(&roots(), &embed, &progress)?;
            *lock(&self.next_files) = Some(Instant::now() + LIST_FILES_EVERY);
        }
        let (conversations, files) = index.counts()?;
        self.note(|state| {
            *state = SimilarState {
                phase: SimilarPhase::Ready,
                conversations,
                files,
                ..SimilarState::default()
            };
        });
        Ok(())
    }

    fn model(&self) -> PathBuf {
        self.directory.join(model::NAME)
    }

    fn embedder(&self) -> Result<Arc<Embedder>> {
        let mut loaded = lock(&self.loaded);
        let embedder = match loaded.take() {
            Some((_, embedder)) => embedder,
            None => Arc::new(Embedder::open(&self.model())?),
        };
        *loaded = Some((Instant::now(), embedder.clone()));
        Ok(embedder)
    }

    /// What lies closest to `query`: at most `limit` conversations and as many
    /// files, of the project `within` or of all of them. What has been
    /// read so far is searched while the rest still is.
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        within: Option<&ProjectName>,
        roots: &[Root],
    ) -> Result<Found> {
        anyhow::ensure!(
            self.on.load(Ordering::SeqCst),
            "similarity search is off; `ginka settings set similar_search true` turns it on"
        );
        if !model::is_here(&self.model()) {
            let state = self.state();
            match state.error {
                Some(error) => anyhow::bail!("the model for similarity search is missing: {error}"),
                None => anyhow::bail!("the model for similarity search is still being downloaded"),
            }
        }
        if query.trim().is_empty() {
            return Ok(Found::default());
        }
        let embedder = self.embedder()?;
        let vector = embedder.embed(Role::Query, query.trim(), QUERY_TOKENS);
        let embed = |role: Role, text: &str| Ok(embedder.embed(role, text, PASSAGE_TOKENS));
        Index::open(&self.directory)
            .and_then(|index| {
                let main = index::read_only(&self.database)?;
                Ok(Found {
                    conversations: index.near_conversations(&main, &vector, limit, within)?,
                    files: index.near_files(&vector, &embed, limit, within, roots)?,
                })
            })
            .context("searching for what is similar")
    }
}

/// Says that nothing is being read any more, also when reading panicked.
struct Done<'a>(&'a AtomicBool);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Where the index keeps its database, for whoever shows or removes it.
pub(crate) fn index_file(directory: &Path) -> PathBuf {
    directory.join("index.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_does_nothing_until_it_is_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let similar = Similar::new(dir.path().join("similar"), dir.path().join("ginka.db"));
        assert!(!similar.due());
        assert_eq!(similar.state().phase, SimilarPhase::Off);
        let refused = similar.search("cats", 5, None, &[]).unwrap_err();
        assert!(refused.to_string().contains("is off"), "{refused}");

        similar.set(true);
        assert!(similar.due());
        assert_eq!(similar.state().phase, SimilarPhase::Starting);
        let refused = similar.search("cats", 5, None, &[]).unwrap_err();
        assert!(refused.to_string().contains("downloaded"), "{refused}");
        assert!(!dir.path().join("similar").exists());
    }

    #[test]
    fn a_failure_is_said_and_tried_again_later() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the directory belongs: nothing can be downloaded to it.
        let directory = dir.path().join("similar");
        std::fs::write(&directory, "").unwrap();
        let similar = Similar::new(directory, dir.path().join("ginka.db"));
        similar.set(true);
        similar.tend(Vec::new);
        let state = similar.state();
        assert_eq!(state.phase, SimilarPhase::Failed);
        assert!(state.error.is_some());
        assert!(!similar.due(), "not at once");
        // Turning it off and on again tries again now.
        similar.set(false);
        assert_eq!(similar.state().phase, SimilarPhase::Off);
        similar.set(true);
        assert!(similar.due());
    }
}
