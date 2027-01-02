//! Where the API key is kept: the login keychain on macOS, a file only its
//! owner can read elsewhere.
//!
//! The key arrives on standard input and never goes on a command line, into
//! an environment variable or into a message. Being at rest in the keychain
//! does not keep it from a program running as the same user, a command this
//! agent was allowed to run among them.

use anyhow::{Context as _, Result, bail};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The keychain item's service name.
const SERVICE: &str = "Ginka Agent";

/// An OpenAI API key. It prints as nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(String);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

impl Key {
    /// A key as it was typed, without the blanks around it. Refused when it
    /// could not go into a header.
    pub fn new(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() {
            bail!("no API key was given");
        }
        if text.len() > 1024 || !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            bail!("that is not an API key");
        }
        Ok(Self(text.to_string()))
    }

    /// The key itself, for the one header it goes into.
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

/// Where one login's key is.
#[derive(Debug, Clone)]
pub enum KeyStore {
    /// An item in the macOS keychain.
    Keychain {
        /// Which login: two homes are two items.
        account: String,
        /// The keychain file; `None` for the user's default one.
        file: Option<PathBuf>,
    },
    /// A file with mode 0600.
    File(PathBuf),
}

impl KeyStore {
    /// The store for the login in `home`.
    pub fn for_home(home: &Path) -> Self {
        if cfg!(target_os = "macos") {
            Self::Keychain {
                account: home.display().to_string(),
                file: None,
            }
        } else {
            Self::File(home.join("openai-key"))
        }
    }

    /// The key, or `None` when none was given yet.
    pub fn load(&self) -> Result<Option<Key>> {
        match self {
            Self::File(path) => match std::fs::read_to_string(path) {
                Ok(text) => Key::new(&text).map(Some),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
            },
            Self::Keychain { account, file } => {
                let mut command = Command::new("/usr/bin/security");
                command
                    .args(["find-generic-password", "-w", "-s", SERVICE, "-a"])
                    .arg(account)
                    .args(file);
                let output = command
                    .stdin(Stdio::null())
                    .output()
                    .context("asking the keychain")?;
                match output.status.code() {
                    Some(0) => Key::new(&String::from_utf8_lossy(&output.stdout)).map(Some),
                    // errSecItemNotFound, as `security` reports it.
                    Some(44) => Ok(None),
                    _ => bail!(
                        "the keychain did not give the key: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ),
                }
            }
        }
    }

    /// Keep `key`, in place of any before it.
    pub fn save(&self, key: &Key) -> Result<()> {
        match self {
            Self::File(path) => save_file(path, key),
            Self::Keychain { account, file } => {
                // Written to `security`'s own prompt: an argument is visible
                // to every process on the machine.
                let hex: String = key.0.bytes().map(|byte| format!("{byte:02x}")).collect();
                let mut line = format!(
                    "add-generic-password -U -s {} -a {} -X {hex}",
                    quoted(SERVICE)?,
                    quoted(account)?
                );
                if let Some(file) = file {
                    line.push(' ');
                    line.push_str(&quoted(&file.display().to_string())?);
                }
                let mut child = Command::new("/usr/bin/security")
                    .arg("-i")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .context("starting the keychain tool")?;
                if let Some(mut stdin) = child.stdin.take() {
                    writeln!(stdin, "{line}").context("writing to the keychain tool")?;
                }
                child.wait().context("waiting for the keychain tool")?;
                // Its exit says nothing about the command it was given.
                if self.load()?.as_ref() != Some(key) {
                    bail!("the keychain did not keep the key; is it locked?");
                }
                Ok(())
            }
        }
    }

    /// Forget the key. Having none is not an error.
    pub fn clear(&self) -> Result<()> {
        match self {
            Self::File(path) => match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(error).with_context(|| format!("removing {}", path.display()))
                }
                _ => Ok(()),
            },
            Self::Keychain { account, file } => {
                let status = Command::new("/usr/bin/security")
                    .args(["delete-generic-password", "-s", SERVICE, "-a"])
                    .arg(account)
                    .args(file)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .context("asking the keychain")?;
                match status.code() {
                    Some(0 | 44) => Ok(()),
                    _ => bail!("the keychain did not remove the key"),
                }
            }
        }
    }
}

/// One word of a command typed to `security -i`.
fn quoted(text: &str) -> Result<String> {
    if text.chars().any(char::is_control) {
        bail!("the agent's directory has a name the keychain cannot take");
    }
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn save_file(path: &Path, key: &Key) -> Result<()> {
    let directory = path.parent().context("the key file has no directory")?;
    std::fs::create_dir_all(directory)?;
    // A new file moved into place: the mode is right before the key is in
    // it, and a reader never sees half of one.
    let next = directory.join(format!(".{}", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options
        .open(&next)
        .and_then(|mut file| writeln!(file, "{}", key.0))
        .and_then(|()| std::fs::rename(&next, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&next);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keeps_replaces_and_forgets(store: &KeyStore) {
        assert_eq!(store.load().unwrap(), None);
        store.clear().unwrap();
        store.save(&Key::new("sk-first").unwrap()).unwrap();
        store.save(&Key::new(" sk-second\n").unwrap()).unwrap();
        assert_eq!(store.load().unwrap().unwrap().reveal(), "sk-second");
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    fn a_file_keeps_the_key_for_its_owner_alone() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("new").join("openai-key");
        let store = KeyStore::File(path.clone());
        keeps_replaces_and_forgets(&store);
        store.save(&Key::new("sk-x").unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    /// In a keychain of its own, so the user's is never touched.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_keychain_keeps_the_key_under_an_awkward_name() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("test.keychain-db");
        let security = |args: &[&str]| {
            assert!(
                Command::new("/usr/bin/security")
                    .args(args)
                    .arg(&file)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        security(&["create-keychain", "-p", "test"]);
        security(&["unlock-keychain", "-p", "test"]);
        keeps_replaces_and_forgets(&KeyStore::Keychain {
            account: "/Users/a \"b\" \\c/.ginka/agent".to_string(),
            file: Some(file.clone()),
        });
        security(&["delete-keychain"]);
    }

    #[test]
    fn what_cannot_be_a_key_is_refused_and_a_key_is_never_printed() {
        for text in ["", "  \n", "sk a", "sk\nx", "鍵"] {
            assert!(Key::new(text).is_err(), "{text:?}");
        }
        assert_eq!(format!("{:?}", Key::new("sk-secret").unwrap()), "Key(…)");
    }

    #[test]
    fn a_name_cannot_end_the_line_it_is_typed_on() {
        assert_eq!(quoted("a \"b\" \\").unwrap(), "\"a \\\"b\\\" \\\\\"");
        assert!(quoted("a\nb").is_err());
    }
}
