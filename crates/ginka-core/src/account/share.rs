//! Logins that share their conversations (`docs/accounts.md` §4.1).
//!
//! A vendor's CLI keeps the login and the conversations in one directory, so
//! two logins in two directories cannot continue each other's threads. A
//! *shared* account keeps its own directory for what identifies the login and
//! reaches everything a conversation is made of through links into the
//! provider's default directory. The vendor then finds the same thread
//! whichever login it is started on — including a thread a person began in
//! their own terminal.
//!
//! Which entries are which is the vendor's business, so a driver describes
//! them ([`SharedState`]) and nothing here spells one of their names. Ginka
//! only ever makes links, and moves conversations it was asked to move; it
//! opens none of the files.

use super::AccountError;
use std::path::{Path, PathBuf};

/// How one provider's state directory divides between a login and the
/// conversations it holds. A driver's answer to "can two logins share these?".
#[derive(Debug, Clone, Copy)]
pub struct SharedState {
    /// The default directory's name under the user's home: `.claude`.
    pub default_dir: &'static str,
    /// The entry that says where conversations are. Two logins whose copies
    /// of it are the same directory can resume each other's threads.
    pub threads: &'static str,
    /// Directories that go with [`Self::threads`], made in the default
    /// directory when they are not there yet.
    pub companions: &'static [&'static str],
    /// Directories holding nothing but the vendor's lock files. An account's
    /// own copy is replaced unless a lock in it is still held.
    pub locks: &'static [&'static str],
    /// What else a shared account sees of the default directory.
    pub rest: SharedRest,
    /// The variable naming the directory of the vendor's databases, where it
    /// has one. Databases are never linked — a journal beside the link and a
    /// journal beside the file are two journals — so the variable is pointed
    /// at the default directory instead.
    pub database_variable: Option<&'static str>,
}

/// The part of a state directory that is neither the login nor a conversation.
#[derive(Debug, Clone, Copy)]
pub enum SharedRest {
    /// Only these entries are linked, when the default directory has them.
    Only(&'static [&'static str]),
    /// Everything is linked except what these predicates name.
    AllBut {
        /// The login itself. Never linked, and refused if it already is one.
        private: fn(&str) -> bool,
        /// Entries each account keeps its own copy of.
        local: fn(&str) -> bool,
    },
}

/// What can stop an account from sharing conversations.
#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    /// The provider has no such arrangement.
    #[error("{0} accounts cannot share conversations")]
    Unsupported(String),
    /// The account's directory is the default one.
    #[error("{0} is the provider's default directory; an account needs one of its own")]
    SameDirectory(PathBuf),
    /// The sign-in file is a link, so the account is not a login of its own.
    #[error("{0} is a link to another login; replace it with the account's own before sharing")]
    BorrowedLogin(PathBuf),
    /// A conversation directory is a link to somewhere else.
    #[error("{0} already points somewhere else; remove the link before sharing")]
    PointsElsewhere(PathBuf),
    /// The account has conversations that were never brought together.
    #[error("{0} has conversations of its own; `ginka account share` brings them together")]
    HasConversations(PathBuf),
    /// Both directories have a file of the same name with other contents.
    #[error("{0} is in both logins with different contents; nothing was moved")]
    Collision(PathBuf),
    /// Something in the account's lock directory is still held.
    #[error("the vendor's CLI still holds {0}; close it and try again")]
    Locked(PathBuf),
}

/// The canonical directory an account's conversations are in, which two
/// accounts have in common exactly when they can continue each other's
/// threads. `None` before the CLI has written any.
pub fn thread_store(shape: &SharedState, home: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(home.join(shape.threads)).ok()
}

/// Make `home` see the conversations of `default_home`.
///
/// Run before every process started on the account, because the vendor adds
/// entries to the default directory as it is updated. A file the account
/// already has is left alone; one that is a link into the default directory
/// and no longer leads anywhere is removed.
pub fn link(shape: &SharedState, default_home: &Path, home: &Path) -> Result<(), AccountError> {
    check(shape, default_home, home)?;
    for name in directories(shape) {
        let target = default_home.join(name);
        std::fs::create_dir_all(&target)?;
        let here = home.join(name);
        match std::fs::symlink_metadata(&here) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                symlink(&target, &here)?;
            }
            Err(error) => return Err(error.into()),
            Ok(meta) if meta.file_type().is_symlink() => {
                if !same_place(&here, &target) {
                    return Err(ShareError::PointsElsewhere(here).into());
                }
            }
            Ok(_) => {
                if shape.locks.contains(&name) {
                    if let Some(held) = held_lock(&here)? {
                        return Err(ShareError::Locked(held).into());
                    }
                    std::fs::remove_dir_all(&here)?;
                } else if std::fs::read_dir(&here)?.next().is_some() {
                    return Err(ShareError::HasConversations(here).into());
                } else {
                    std::fs::remove_dir(&here)?;
                }
                symlink(&target, &here)?;
            }
        }
    }
    link_rest(shape, default_home, home)
}

/// Move the conversations `home` already has into `default_home`, then link
/// them. Everything is checked before anything is moved.
pub fn bring_together(
    shape: &SharedState,
    default_home: &Path,
    home: &Path,
) -> Result<(), AccountError> {
    check(shape, default_home, home)?;
    let mut moves = Vec::new();
    for name in directories(shape) {
        let here = home.join(name);
        if shape.locks.contains(&name) || !is_real_dir(&here) {
            continue;
        }
        plan_moves(&here, &default_home.join(name), &mut moves)?;
    }
    for (from, to) in &moves {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::symlink_metadata(to).is_ok() {
            // The same file in both places, as `plan_moves` checked.
            std::fs::remove_file(from)?;
        } else if std::fs::rename(from, to).is_err() {
            // Another filesystem: copy first, so a failure loses nothing.
            std::fs::copy(from, to)?;
            std::fs::remove_file(from)?;
        }
    }
    for name in directories(shape) {
        let here = home.join(name);
        if !shape.locks.contains(&name) && is_real_dir(&here) {
            remove_empty(&here)?;
        }
    }
    link(shape, default_home, home)
}

/// The directories that must be one and the same for both logins.
fn directories(shape: &SharedState) -> impl Iterator<Item = &'static str> {
    std::iter::once(shape.threads)
        .chain(shape.companions.iter().copied())
        .chain(shape.locks.iter().copied())
}

/// What has to hold before anything is linked or moved.
fn check(shape: &SharedState, default_home: &Path, home: &Path) -> Result<(), AccountError> {
    std::fs::create_dir_all(default_home)?;
    if same_place(default_home, home) {
        return Err(ShareError::SameDirectory(home.to_path_buf()).into());
    }
    if let SharedRest::AllBut { private, .. } = shape.rest {
        for entry in std::fs::read_dir(home)? {
            let entry = entry?;
            if private(&entry.file_name().to_string_lossy()) && entry.file_type()?.is_symlink() {
                return Err(ShareError::BorrowedLogin(entry.path()).into());
            }
        }
    }
    Ok(())
}

fn link_rest(shape: &SharedState, default_home: &Path, home: &Path) -> Result<(), AccountError> {
    for entry in std::fs::read_dir(home)? {
        let path = entry?.path();
        let dangling = std::fs::read_link(&path)
            .is_ok_and(|target| target.parent() == Some(default_home) && !target.exists());
        if dangling {
            std::fs::remove_file(&path)?;
        }
    }
    let names: Vec<std::ffi::OsString> = match shape.rest {
        SharedRest::Only(names) => names.iter().map(Into::into).collect(),
        SharedRest::AllBut { private, local } => std::fs::read_dir(default_home)?
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| {
                let name = name.to_string_lossy();
                !private(&name) && !local(&name)
            })
            .collect(),
    };
    for name in names {
        let target = default_home.join(&name);
        let here = home.join(&name);
        if target.exists() && std::fs::symlink_metadata(&here).is_err() {
            symlink(&target, &here)?;
        }
    }
    Ok(())
}

/// Every file under `from`, paired with where it goes under `to`.
fn plan_moves(
    from: &Path,
    to: &Path,
    moves: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), AccountError> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (here, there) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            if there.exists() && !there.is_dir() {
                return Err(ShareError::Collision(there).into());
            }
            plan_moves(&here, &there, moves)?;
        } else {
            if std::fs::symlink_metadata(&there).is_ok() && !same_contents(&here, &there)? {
                return Err(ShareError::Collision(there).into());
            }
            moves.push((here, there));
        }
    }
    Ok(())
}

/// Remove a tree of directories that no longer holds a file. Anything written
/// into it meanwhile makes this fail rather than go with it.
fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_empty(&entry.path())?;
        }
    }
    std::fs::remove_dir(dir)
}

/// A lock file in `dir` that some process may still hold. The vendor leaves
/// its own coordination file (a dotfile) behind; that one says nothing.
fn held_lock(dir: &Path) -> std::io::Result<Option<PathBuf>> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with('.') {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn same_place(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (a_meta, b_meta) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
    if !a_meta.is_file() || !b_meta.is_file() || a_meta.len() != b_meta.len() {
        return Ok(false);
    }
    Ok(std::fs::read(a)? == std::fs::read(b)?)
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const ALL_BUT: SharedState = SharedState {
        default_dir: ".codex",
        threads: "sessions",
        companions: &["archived_sessions"],
        locks: &["thread-writer-locks"],
        rest: SharedRest::AllBut {
            private: |name| name == "auth.json",
            local: |name| name == "log" || name.contains(".sqlite"),
        },
        database_variable: Some("CODEX_SQLITE_HOME"),
    };
    const ONLY: SharedState = SharedState {
        default_dir: ".claude",
        threads: "projects",
        companions: &[],
        locks: &[],
        rest: SharedRest::Only(&["skills"]),
        database_variable: None,
    };

    struct Homes {
        _tmp: tempfile::TempDir,
        main: PathBuf,
        work: PathBuf,
    }

    fn homes() -> Homes {
        let tmp = tempfile::tempdir().unwrap();
        let (main, work) = (tmp.path().join("main"), tmp.path().join("work"));
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        Homes {
            _tmp: tmp,
            main,
            work,
        }
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_shared_login_sees_the_conversations_and_keeps_its_own_sign_in() {
        let homes = homes();
        write(homes.main.join("auth.json"), "mine");
        write(homes.main.join("config.toml"), "model = 1");
        write(homes.main.join("state_5.sqlite"), "db");
        write(homes.main.join("log/today"), "x");
        write(homes.main.join("sessions/a.jsonl"), "thread");
        write(homes.work.join("auth.json"), "work");

        link(&ALL_BUT, &homes.main, &homes.work).unwrap();
        link(&ALL_BUT, &homes.main, &homes.work).expect("again changes nothing");

        let read = |name: &str| std::fs::read_to_string(homes.work.join(name));
        assert_eq!(read("auth.json").unwrap(), "work");
        assert_eq!(read("sessions/a.jsonl").unwrap(), "thread");
        assert_eq!(read("config.toml").unwrap(), "model = 1");
        assert!(read("state_5.sqlite").is_err(), "a database is not linked");
        assert!(!homes.work.join("log").exists());
        assert_eq!(
            thread_store(&ALL_BUT, &homes.main),
            thread_store(&ALL_BUT, &homes.work)
        );
    }

    #[test]
    fn only_the_named_entries_are_linked_when_the_rest_may_hold_a_login() {
        let homes = homes();
        write(homes.main.join("settings.json"), "{\"env\":{}}");
        write(homes.main.join("skills/a/SKILL.md"), "a");

        link(&ONLY, &homes.main, &homes.work).unwrap();

        assert!(homes.work.join("skills/a/SKILL.md").exists());
        assert!(homes.work.join("projects").is_dir());
        assert!(!homes.work.join("settings.json").exists());
    }

    #[test]
    fn a_file_the_account_already_has_wins_and_a_dead_link_goes() {
        let homes = homes();
        write(homes.main.join("config.toml"), "main");
        write(homes.main.join("old.json"), "{}");
        write(homes.work.join("config.toml"), "work");
        link(&ALL_BUT, &homes.main, &homes.work).unwrap();
        assert_eq!(
            std::fs::read_to_string(homes.work.join("config.toml")).unwrap(),
            "work"
        );

        std::fs::remove_file(homes.main.join("old.json")).unwrap();
        link(&ALL_BUT, &homes.main, &homes.work).unwrap();
        assert!(std::fs::symlink_metadata(homes.work.join("old.json")).is_err());
    }

    #[test]
    fn an_accounts_own_conversations_are_brought_over_not_hidden() {
        let homes = homes();
        write(homes.main.join("sessions/01/a.jsonl"), "a");
        write(homes.main.join("sessions/01/same.jsonl"), "same");
        write(homes.work.join("sessions/01/b.jsonl"), "b");
        write(homes.work.join("sessions/01/same.jsonl"), "same");

        assert!(matches!(
            link(&ALL_BUT, &homes.main, &homes.work),
            Err(AccountError::Share(ShareError::HasConversations(_)))
        ));
        bring_together(&ALL_BUT, &homes.main, &homes.work).unwrap();

        for (name, text) in [("a", "a"), ("b", "b"), ("same", "same")] {
            let path = homes.main.join(format!("sessions/01/{name}.jsonl"));
            assert_eq!(std::fs::read_to_string(path).unwrap(), text);
        }
        assert!(homes.work.join("sessions/01/a.jsonl").exists());
    }

    #[test]
    fn a_collision_is_found_before_anything_moves() {
        let homes = homes();
        write(homes.main.join("sessions/z.jsonl"), "one");
        write(homes.work.join("sessions/a.jsonl"), "a");
        write(homes.work.join("sessions/z.jsonl"), "two");

        assert!(matches!(
            bring_together(&ALL_BUT, &homes.main, &homes.work),
            Err(AccountError::Share(ShareError::Collision(_)))
        ));
        assert!(homes.work.join("sessions/a.jsonl").exists());
        assert!(!homes.main.join("sessions/a.jsonl").exists());
    }

    #[test]
    fn a_held_lock_a_borrowed_login_and_the_default_itself_are_refused() {
        let homes = homes();
        write(homes.work.join("thread-writer-locks/t.lock"), "");
        assert!(matches!(
            link(&ALL_BUT, &homes.main, &homes.work),
            Err(AccountError::Share(ShareError::Locked(_)))
        ));
        std::fs::remove_file(homes.work.join("thread-writer-locks/t.lock")).unwrap();
        write(
            homes.work.join("thread-writer-locks/.coordination.lock"),
            "",
        );
        link(&ALL_BUT, &homes.main, &homes.work).unwrap();

        write(homes.main.join("auth.json"), "mine");
        symlink(&homes.main.join("auth.json"), &homes.work.join("auth.json")).unwrap();
        assert!(matches!(
            link(&ALL_BUT, &homes.main, &homes.work),
            Err(AccountError::Share(ShareError::BorrowedLogin(_)))
        ));
        assert!(matches!(
            link(&ALL_BUT, &homes.main, &homes.main),
            Err(AccountError::Share(ShareError::SameDirectory(_)))
        ));
    }

    #[test]
    fn a_link_to_some_other_store_is_not_overwritten() {
        let homes = homes();
        let other = homes.main.with_file_name("other");
        std::fs::create_dir_all(&other).unwrap();
        symlink(&other, &homes.work.join("sessions")).unwrap();
        assert!(matches!(
            link(&ALL_BUT, &homes.main, &homes.work),
            Err(AccountError::Share(ShareError::PointsElsewhere(_)))
        ));
    }
}
