//! Getting a `ginka://` link to a window.
//!
//! macOS hands links to the app that is running. Elsewhere the desktop starts
//! the program again with the link as an argument, so that one passes it to
//! the window already there, over a socket beside that window's view state,
//! and only opens a window when none answers.

use async_channel::Sender;
use std::path::Path;

/// What a window that was given links answers.
#[cfg(unix)]
const TAKEN: &[u8] = b"taken";
/// A link is far shorter (`ginka_core::links`).
#[cfg(unix)]
const LONGEST: u64 = 128 * 1024;
#[cfg(unix)]
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(3);

/// The links among the program's arguments.
pub fn requested(arguments: impl IntoIterator<Item = String>) -> Vec<String> {
    arguments
        .into_iter()
        .filter(|argument| argument.starts_with(ginka_core::links::SCHEME))
        .collect()
}

/// Give `links` to the window whose view state is in `view`. Answers whether
/// there is one and it took them.
#[cfg(unix)]
pub fn deliver(view: &Path, links: &[String]) -> bool {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;

    let deliver = || -> std::io::Result<bool> {
        let mut window = UnixStream::connect(socket(view))?;
        window.set_read_timeout(Some(PATIENCE))?;
        window.set_write_timeout(Some(PATIENCE))?;
        window.write_all(links.join("\n").as_bytes())?;
        window.shutdown(std::net::Shutdown::Write)?;
        let mut answer = Vec::new();
        window.take(16).read_to_end(&mut answer)?;
        Ok(answer == TAKEN)
    };
    deliver().unwrap_or(false)
}

/// Take links for the window whose view state is in `view`, unless another
/// one already does. Without a socket a link opens a window of its own.
#[cfg(unix)]
pub fn listen(view: &Path, links: Sender<String>) {
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::{UnixListener, UnixStream};

    let socket = socket(view);
    if UnixStream::connect(&socket).is_ok() {
        return;
    }
    // Left by a window that is gone.
    std::fs::remove_file(&socket).ok();
    let listening = UnixListener::bind(&socket).and_then(|listener| {
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    });
    let listener = match listening {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(%error, "links will open windows of their own");
            return;
        }
    };
    std::thread::spawn(move || {
        for from in listener.incoming() {
            let Ok(mut from) = from else { continue };
            from.set_read_timeout(Some(PATIENCE)).ok();
            from.set_write_timeout(Some(PATIENCE)).ok();
            let mut said = String::new();
            if (&from).take(LONGEST).read_to_string(&mut said).is_err() {
                continue;
            }
            let mut taken = false;
            for link in requested(said.lines().map(str::to_string)) {
                taken |= links.try_send(link).is_ok();
            }
            if taken {
                from.write_all(TAKEN).ok();
            }
        }
    });
}

#[cfg(unix)]
fn socket(view: &Path) -> std::path::PathBuf {
    view.join("window.sock")
}

/// No window can be told elsewhere: a link opens one of its own.
#[cfg(not(unix))]
pub fn deliver(_view: &Path, _links: &[String]) -> bool {
    false
}

/// See [`deliver`].
#[cfg(not(unix))]
pub fn listen(_view: &Path, _links: Sender<String>) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_link_goes_to_the_window_that_is_open() {
        let view = tempfile::tempdir().unwrap();
        let link = "ginka://new?prompt=a".to_string();
        assert!(!deliver(view.path(), std::slice::from_ref(&link)));

        // One left behind by a window that crashed is no window.
        drop(std::os::unix::net::UnixListener::bind(socket(view.path())).unwrap());
        assert!(!deliver(view.path(), std::slice::from_ref(&link)));

        let (links, taken) = async_channel::unbounded();
        listen(view.path(), links);
        assert!(deliver(view.path(), std::slice::from_ref(&link)));
        assert_eq!(taken.try_recv().unwrap(), link);
        assert!(!deliver(view.path(), &["https://example.com".into()]));

        // A second window leaves the first one its links.
        let (others, none) = async_channel::unbounded();
        listen(view.path(), others);
        assert!(deliver(view.path(), &[link]));
        assert!(taken.try_recv().is_ok());
        assert!(none.try_recv().is_err());
    }

    #[test]
    fn only_links_are_taken_from_the_arguments() {
        let asked = ["--host", "pc", "ginka://new?prompt=a", "-psn_0_1"];
        assert_eq!(
            requested(asked.map(String::from)),
            ["ginka://new?prompt=a".to_string()]
        );
    }
}
