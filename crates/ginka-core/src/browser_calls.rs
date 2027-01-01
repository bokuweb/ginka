//! What agents ask of a workspace's browser, on its way to the window that
//! has it and back.
//!
//! The browser is a window's own: its engine, its tabs and the user's
//! sign-ins live there, not in the daemon. So the daemon announces the ask,
//! one window takes it, and whoever asked waits here for the answer.
//! Taking comes first because several windows may be listening, and because a
//! window that reconnects is told again of what it missed: an ask is carried
//! out once, and never after the asker has gone.

use ginka_protocol::model::BrowserPage;
use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// How long a window has to say it will do it. There is no user in this part.
pub const TAKE_WITHIN: Duration = Duration::from_secs(5);
/// How long the window that took it has to answer, a user who is asked to
/// allow it and a slow page included.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(120);

enum News {
    Taken,
    Answered(Result<BrowserPage, String>),
}

struct Waiting {
    asker: mpsc::Sender<News>,
    taken: bool,
}

/// The asks not answered yet.
#[derive(Clone, Default)]
pub struct BrowserCalls(Arc<Mutex<HashMap<String, Waiting>>>);

impl BrowserCalls {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Waiting>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Start one: the id to announce it under, and what to wait on.
    pub fn open(&self) -> BrowserCall {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (asker, news) = mpsc::channel();
        self.lock().insert(
            id.clone(),
            Waiting {
                asker,
                taken: false,
            },
        );
        BrowserCall {
            id,
            news,
            calls: self.clone(),
        }
    }

    /// A window will carry `id` out. False when another has it, or nobody
    /// waits for it any more: then it must not be done.
    pub fn take(&self, id: &str) -> bool {
        match self.lock().get_mut(id) {
            Some(waiting) if !waiting.taken => {
                waiting.taken = true;
                waiting.asker.send(News::Taken).is_ok()
            }
            _ => false,
        }
    }

    /// What came of `id`. False when nobody waits for it any more.
    pub fn answer(&self, id: &str, outcome: Result<BrowserPage, String>) -> bool {
        self.lock()
            .remove(id)
            .is_some_and(|waiting| waiting.asker.send(News::Answered(outcome)).is_ok())
    }
}

/// One ask, for as long as somebody waits for it.
pub struct BrowserCall {
    /// What it is announced, taken and answered under.
    pub id: String,
    news: mpsc::Receiver<News>,
    calls: BrowserCalls,
}

impl BrowserCall {
    /// Wait for the page, or for why there is none.
    pub fn wait(
        self,
        take_within: Duration,
        answer_within: Duration,
    ) -> Result<BrowserPage, String> {
        let mut taken = false;
        loop {
            let within = if taken { answer_within } else { take_within };
            match self.news.recv_timeout(within) {
                Ok(News::Taken) => taken = true,
                Ok(News::Answered(outcome)) => return outcome,
                Err(RecvTimeoutError::Timeout) if !taken => {
                    return Err(
                        "no Ginka window with a browser is open; the browser is part of the app on macOS and Windows"
                            .into(),
                    );
                }
                Err(_) => return Err("the browser did not answer in time".into()),
            }
        }
    }
}

impl Drop for BrowserCall {
    fn drop(&mut self) {
        self.calls.lock().remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(20);
    const LATER: Duration = Duration::from_secs(10);

    fn page() -> BrowserPage {
        BrowserPage {
            url: "http://localhost:3000/".into(),
            ..BrowserPage::default()
        }
    }

    #[test]
    fn an_ask_is_taken_once_and_answered_to_whoever_waits() {
        let calls = BrowserCalls::default();
        let call = calls.open();
        let id = call.id.clone();
        assert!(calls.take(&id));
        assert!(!calls.take(&id), "a second window leaves it alone");
        assert!(calls.answer(&id, Ok(page())));
        assert_eq!(call.wait(LATER, LATER), Ok(page()));
        assert!(!calls.answer(&id, Ok(page())), "nobody waits now");
    }

    #[test]
    fn without_a_window_the_asker_is_told_and_nothing_is_done_later() {
        let calls = BrowserCalls::default();
        let call = calls.open();
        let id = call.id.clone();
        let refused = call.wait(SOON, LATER).unwrap_err();
        assert!(refused.contains("no Ginka window"), "{refused}");
        assert!(!calls.take(&id), "an ask given up on is not carried out");
    }

    #[test]
    fn a_window_that_goes_quiet_does_not_hold_the_asker() {
        let calls = BrowserCalls::default();
        let call = calls.open();
        calls.take(&call.id);
        assert!(call.wait(LATER, SOON).unwrap_err().contains("in time"));
        assert!(calls.lock().is_empty());
    }
}
