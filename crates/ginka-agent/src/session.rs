//! A conversation on disk: what it runs on, and the engine's checkpoint.
//!
//! `sessions/<id>/session.json` and `sessions/<id>/checkpoint.json`, each
//! replaced whole. Only the newest checkpoint is kept: Ginka keeps the record
//! a person reads, and nothing here ever goes back to an older one.

use crate::images::Images;
use async_trait::async_trait;
use kirin_core::{Checkpoint, CheckpointStore, Error, Result, SessionLease};
use serde::{Deserialize, Serialize};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

/// What a conversation runs on, and what it has used.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The model last chosen.
    pub model: String,
    /// The reasoning level last chosen; `None` for a model without any.
    pub effort: Option<String>,
    /// Prompt tokens sent so far.
    #[serde(default)]
    pub input_tokens: u64,
    /// Tokens generated so far.
    #[serde(default)]
    pub output_tokens: u64,
    /// Prompt tokens that came from the provider's cache.
    #[serde(default)]
    pub cached_tokens: u64,
    /// Generated tokens that were reasoning.
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// The files that came with its prompts, which can be read though they
    /// are not in the worktree.
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

/// One conversation's directory.
#[derive(Debug, Clone)]
pub struct Session {
    /// The id it is loaded by.
    pub id: String,
    directory: PathBuf,
}

impl Session {
    /// Start a conversation under `home`.
    pub fn create(home: &Path, settings: &Settings) -> std::io::Result<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let directory = home.join("sessions").join(&id);
        std::fs::create_dir_all(&directory)?;
        let session = Self { id, directory };
        session.save_settings(settings)?;
        Ok(session)
    }

    /// The conversation `id`, when it is one and is still there.
    pub fn open(home: &Path, id: &str) -> Option<Self> {
        // An id becomes a path, so it has to be one this made.
        let id = uuid::Uuid::parse_str(id).ok()?.to_string();
        let directory = home.join("sessions").join(&id);
        directory
            .join("session.json")
            .is_file()
            .then_some(Self { id, directory })
    }

    /// Its pictures.
    pub fn images(&self) -> Images {
        Images::new(self.directory.join("images"))
    }

    /// Forget the conversation.
    pub fn delete(&self) -> std::io::Result<()> {
        std::fs::remove_dir_all(&self.directory)
    }

    /// What it runs on.
    pub fn settings(&self) -> std::io::Result<Settings> {
        let text = std::fs::read(self.directory.join("session.json"))?;
        Ok(serde_json::from_slice(&text)?)
    }

    /// Keep what it runs on.
    pub fn save_settings(&self, settings: &Settings) -> std::io::Result<()> {
        self.replace("session.json", &serde_json::to_vec_pretty(settings)?)
    }

    /// The engine's last checkpoint, for showing what was said.
    pub fn checkpoint(&self) -> Result<Option<Checkpoint>> {
        match std::fs::read(self.directory.join("checkpoint.json")) {
            Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn replace(&self, name: &str, contents: &[u8]) -> std::io::Result<()> {
        let next = self.directory.join(format!("{name}.next"));
        std::fs::write(&next, contents)?;
        std::fs::rename(next, self.directory.join(name))
    }
}

struct Lease(File);
impl SessionLease for Lease {}

impl Drop for Lease {
    /// Said rather than left to the file being closed: a program that is
    /// being started has a copy of it for a moment, and the lock with it.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The engine is only ever given the one conversation it is running, so the
/// key it asks by is not looked at; the scope inside the checkpoint is
/// checked by the engine.
#[async_trait]
impl CheckpointStore for Session {
    async fn acquire(&self, _key: &str) -> Result<Box<dyn SessionLease>> {
        let file = File::create(self.directory.join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Box::new(Lease(file))),
            Err(TryLockError::WouldBlock) => Err(Error::Conflict),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    async fn load(&self, _key: &str) -> Result<Option<Checkpoint>> {
        self.checkpoint()
    }

    async fn save(&self, _key: &str, expected: u64, checkpoint: &Checkpoint) -> Result<u64> {
        // Held under the lease, so nothing else writes between the two.
        if self.checkpoint()?.map_or(0, |kept| kept.revision) != expected {
            return Err(Error::Conflict);
        }
        let mut data = checkpoint.to_data();
        data.revision = expected.checked_add(1).ok_or(Error::Integrity)?;
        let checkpoint = Checkpoint::try_new(data)?;
        self.replace("checkpoint.json", &serde_json::to_vec(&checkpoint)?)?;
        Ok(checkpoint.revision)
    }

    async fn load_revision(&self, _key: &str, revision: u64) -> Result<Checkpoint> {
        self.checkpoint()?
            .filter(|kept| kept.revision == revision)
            .ok_or(Error::Integrity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            model: "gpt-5".to_string(),
            effort: Some("medium".to_string()),
            ..Settings::default()
        }
    }

    #[test]
    fn a_conversation_is_found_again_and_then_forgotten() {
        let home = tempfile::tempdir().unwrap();
        let session = Session::create(home.path(), &settings()).unwrap();
        let found = Session::open(home.path(), &session.id).unwrap();
        assert_eq!(found.settings().unwrap(), settings());
        found.delete().unwrap();
        assert!(Session::open(home.path(), &session.id).is_none());
    }

    #[test]
    fn an_id_never_leaves_the_sessions_directory() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("session.json"), "{}").unwrap();
        std::fs::create_dir_all(home.path().join("sessions")).unwrap();
        for id in ["..", "", "../sessions", "/etc"] {
            assert!(Session::open(home.path(), id).is_none(), "{id:?}");
        }
    }

    #[tokio::test]
    async fn checkpoints_follow_one_another_and_one_turn_runs_at_a_time() {
        let home = tempfile::tempdir().unwrap();
        let session = Session::create(home.path(), &settings()).unwrap();
        let file = File::create(session.directory.join("lock")).unwrap();
        file.try_lock().unwrap();
        let _in_a_child = file.try_clone().unwrap();
        drop(Lease(file));
        let lease = session.acquire("k").await.unwrap();
        assert!(matches!(session.acquire("k").await, Err(Error::Conflict)));
        drop(lease);
        session.acquire("k").await.unwrap();

        let empty = Checkpoint::default();
        assert!(session.load("k").await.unwrap().is_none());
        assert_eq!(session.save("k", 0, &empty).await.unwrap(), 1);
        assert_eq!(session.save("k", 1, &empty).await.unwrap(), 2);
        assert!(matches!(
            session.save("k", 1, &empty).await,
            Err(Error::Conflict)
        ));
        assert_eq!(session.load("k").await.unwrap().unwrap().revision, 2);
    }
}
