//! Finding a repository's pull requests by number, title, branch or author,
//! for the composer's `#`.
//!
//! Read with `gh`, which holds the login. Someone typing asks on every
//! keystroke, so the newest ones are kept for a minute and searched here; the
//! host is asked again only for what is not among them.

use crate::pr_watch::gh;
use anyhow::{Context as _, Result};
use ginka_protocol::model::{PullRequest, PullRequestEntry, PullRequestState};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a list is used, and how long a failure is before `gh` is run
/// again.
const FRESH: Duration = Duration::from_secs(60);
const FAILED: Duration = Duration::from_secs(10);
/// How many of the newest are kept.
const KEPT: &str = "100";
/// How many a search of the host brings.
const SEARCHED: &str = "20";
/// The shortest text worth a search of the host.
const SHORTEST: usize = 3;
const FIELDS: &str = "number,url,state,isDraft,title,author,headRefName,closedAt";

/// What the host is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ask {
    /// The newest, whatever their state.
    Newest,
    /// One by its number.
    Number(u32),
    /// Those the host finds by text.
    Text(String),
}

/// A repository's newest pull requests, or why they could not be read.
struct Listed {
    at: Instant,
    found: Result<Vec<PullRequestEntry>, String>,
}

/// The pull requests read lately, by checkout.
#[derive(Default)]
pub struct Lists {
    // A lock for each, so that two keystrokes wait for one `gh` and another
    // repository waits for none.
    known: Mutex<HashMap<PathBuf, Arc<Mutex<Option<Listed>>>>>,
}

impl Lists {
    /// The pull requests of the repository at `checkout` that match `query`,
    /// best first and at most `limit`. `own` is the one open from the
    /// checkout's branch, which comes first among equals.
    pub fn find(
        &self,
        checkout: &Path,
        query: &str,
        own: Option<u32>,
        limit: usize,
    ) -> Result<Vec<PullRequestEntry>> {
        self.find_with(checkout, query, own, limit, |ask| read(checkout, ask))
    }

    fn find_with(
        &self,
        checkout: &Path,
        query: &str,
        own: Option<u32>,
        limit: usize,
        read: impl Fn(&Ask) -> Result<Vec<PullRequestEntry>>,
    ) -> Result<Vec<PullRequestEntry>> {
        let query = query.trim().trim_start_matches('#');
        let newest = self.newest(checkout, &read)?;
        let found = matching(&newest, query, own, limit);
        let Some(ask) = beyond(&newest, &found, query) else {
            return Ok(found);
        };
        // What is not there, such as a number that is an issue's, is an error
        // to `gh`, and no reason to withhold what was found.
        let more = read(&ask).unwrap_or_else(|error| {
            tracing::debug!(%error, "no more pull requests");
            Vec::new()
        });
        Ok(match ask {
            // The host searched more than what is matched here, such as the
            // description, so its answer stands as it is.
            Ask::Text(_) => more.into_iter().take(limit).collect(),
            _ => more.into_iter().chain(found).take(limit).collect(),
        })
    }

    fn newest(
        &self,
        checkout: &Path,
        read: impl Fn(&Ask) -> Result<Vec<PullRequestEntry>>,
    ) -> Result<Vec<PullRequestEntry>> {
        let one = self
            .known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(checkout.to_path_buf())
            .or_default()
            .clone();
        let mut one = one.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = one.as_ref().is_some_and(|listed| {
            listed.at.elapsed() < if listed.found.is_ok() { FRESH } else { FAILED }
        });
        if !fresh {
            let found = read(&Ask::Newest).map_err(|error| format!("{error:#}"));
            *one = Some(Listed {
                at: Instant::now(),
                found,
            });
        }
        match &one.as_ref().context("just read")?.found {
            Ok(found) => Ok(found.clone()),
            Err(error) => anyhow::bail!("{error}"),
        }
    }
}

/// What to ask the host for when `found` is all the `newest` have for
/// `query`.
fn beyond(newest: &[PullRequestEntry], found: &[PullRequestEntry], query: &str) -> Option<Ask> {
    if let Ok(number) = query.parse::<u32>() {
        let there = newest
            .iter()
            .any(|entry| entry.pull_request.number == number);
        // One above the newest is not there either.
        let last = newest
            .iter()
            .map(|entry| entry.pull_request.number)
            .max()
            .unwrap_or_default();
        return (!there && (1..last).contains(&number)).then_some(Ask::Number(number));
    }
    (found.is_empty() && query.chars().count() >= SHORTEST && !newest.is_empty())
        .then(|| Ask::Text(query.to_string()))
}

/// Those of `entries`, newest first, that match `query`.
fn matching(
    entries: &[PullRequestEntry],
    query: &str,
    own: Option<u32>,
    limit: usize,
) -> Vec<PullRequestEntry> {
    let wanted = query.to_lowercase();
    let is_number = !query.is_empty() && query.chars().all(|c| c.is_ascii_digit());
    let mut found: Vec<&PullRequestEntry> = entries
        .iter()
        .filter(|entry| {
            let number = entry.pull_request.number.to_string();
            number.starts_with(&wanted)
                || (!is_number
                    && [&entry.title, &entry.branch, &entry.author]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&wanted)))
        })
        .collect();
    // Stable, so that the newest stay first among equals.
    found.sort_by_key(|entry| {
        let pull_request = &entry.pull_request;
        (
            pull_request.number.to_string() != wanted,
            Some(pull_request.number) != own,
            !matches!(
                pull_request.state,
                PullRequestState::Open | PullRequestState::Draft
            ),
        )
    });
    found.into_iter().take(limit).cloned().collect()
}

fn read(checkout: &Path, ask: &Ask) -> Result<Vec<PullRequestEntry>> {
    let number;
    let search;
    let args: &[&str] = match ask {
        Ask::Newest => &[
            "pr", "list", "--state", "all", "--limit", KEPT, "--json", FIELDS,
        ],
        Ask::Number(wanted) => {
            number = wanted.to_string();
            &["pr", "view", &number, "--json", FIELDS]
        }
        Ask::Text(text) => {
            // Words alone: `is:` and the like are the host's own syntax.
            let words: String = text
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { ' ' })
                .collect();
            search = format!("--search={}", words.trim());
            &[
                "pr", "list", "--state", "all", "--limit", SEARCHED, &search, "--json", FIELDS,
            ]
        }
    };
    parse(&gh(checkout, args)?)
}

/// What `gh pr list` or `gh pr view` printed.
fn parse(json: &str) -> Result<Vec<PullRequestEntry>> {
    #[derive(serde::Deserialize, Default)]
    struct Author {
        #[serde(default)]
        login: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        number: u32,
        url: String,
        state: String,
        #[serde(default)]
        is_draft: bool,
        title: String,
        #[serde(default)]
        author: Option<Author>,
        #[serde(default)]
        head_ref_name: String,
        #[serde(default)]
        closed_at: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Printed {
        Many(Vec<Row>),
        One(Box<Row>),
    }
    let rows = match serde_json::from_str(json).context("reading gh's pull requests")? {
        Printed::Many(rows) => rows,
        Printed::One(row) => vec![*row],
    };
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(PullRequestEntry {
                pull_request: PullRequest {
                    number: row.number,
                    state: crate::git::pull_request_state(&row.state, row.is_draft)?,
                    url: row.url,
                    closed_at: crate::git::closed_at(row.closed_at.as_deref()),
                },
                title: row.title,
                branch: row.head_ref_name,
                author: row.author.unwrap_or_default().login,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn entry(number: u32, title: &str, state: PullRequestState) -> PullRequestEntry {
        PullRequestEntry {
            pull_request: PullRequest {
                number,
                url: format!("https://github.com/o/r/pull/{number}"),
                state,
                closed_at: None,
            },
            title: title.into(),
            branch: format!("topic-{number}"),
            author: "ann".into(),
        }
    }

    fn newest() -> Vec<PullRequestEntry> {
        vec![
            entry(120, "Fix the cart", PullRequestState::Merged),
            entry(119, "Draw the cart", PullRequestState::Draft),
            entry(58, "Add a till", PullRequestState::Open),
            entry(12, "カートを直す", PullRequestState::Closed),
        ]
    }

    fn numbers(found: &[PullRequestEntry]) -> Vec<u32> {
        found
            .iter()
            .map(|entry| entry.pull_request.number)
            .collect()
    }

    #[test]
    fn the_number_typed_comes_first_then_the_branchs_own_then_open_ones() {
        let all = newest();
        let found = |query, own| numbers(&matching(&all, query, own, 10));
        assert_eq!(found("", None), [119, 58, 120, 12]);
        assert_eq!(found("", Some(120)), [120, 119, 58, 12]);
        assert_eq!(found("12", Some(120)), [12, 120]);
        assert_eq!(found("CART", None), [119, 120]);
        assert_eq!(found("カート", None), [12]);
        assert_eq!(found("topic-58", None), [58]);
        assert_eq!(found("ann", None).len(), 4);
        // A number is one, not part of a branch's name.
        assert_eq!(found("58", None), [58]);
        assert_eq!(found("8", None), [0; 0]);
        assert_eq!(matching(&all, "", None, 2).len(), 2);
    }

    #[test]
    fn the_host_is_asked_once_for_the_list_and_then_only_for_what_it_lacks() {
        let lists = Lists::default();
        let asked = RefCell::new(Vec::new());
        let find = |query: &str| {
            let found = lists.find_with(Path::new("/r"), query, None, 10, |ask| {
                asked.borrow_mut().push(ask.clone());
                match ask {
                    Ask::Newest => Ok(newest()),
                    Ask::Number(11) => Ok(vec![entry(11, "Old", PullRequestState::Merged)]),
                    Ask::Number(_) => anyhow::bail!("no pull request"),
                    Ask::Text(_) => Ok(vec![entry(3, "Other", PullRequestState::Merged)]),
                }
            });
            numbers(&found.unwrap())
        };
        assert_eq!(find("cart"), [119, 120]);
        assert_eq!(find("#12"), [12, 120]);
        assert_eq!(find("zz"), [0; 0]);
        assert_eq!(find("999"), [0; 0], "newer than the newest");
        assert_eq!(*asked.borrow(), [Ask::Newest]);

        assert_eq!(find("11"), [11, 119]);
        // An issue's number, say.
        assert_eq!(find("5"), [58]);
        // What the host finds in a description matches nothing else here.
        assert_eq!(find("refund"), [3]);
        assert_eq!(
            asked.borrow()[1..],
            [Ask::Number(11), Ask::Number(5), Ask::Text("refund".into())]
        );
    }

    #[test]
    fn a_failure_is_said_and_not_tried_again_at_every_key() {
        let lists = Lists::default();
        let runs = RefCell::new(0);
        for _ in 0..3 {
            let failed = lists.find_with(Path::new("/r"), "a", None, 10, |_| {
                *runs.borrow_mut() += 1;
                anyhow::bail!("gh pr list failed: sign in")
            });
            assert!(failed.unwrap_err().to_string().contains("sign in"));
        }
        assert_eq!(*runs.borrow(), 1);
    }

    #[test]
    fn a_list_and_a_single_one_are_read_alike() {
        let one = r#"{"number":7,"url":"https://github.com/o/r/pull/7","state":"MERGED","isDraft":false,
            "title":"T","author":{"login":"ann"},"headRefName":"b","closedAt":"2026-01-02T00:00:00Z"}"#;
        let found = parse(one).unwrap();
        assert_eq!(found[0].pull_request.state, PullRequestState::Merged);
        assert!(found[0].pull_request.closed_at.is_some());
        assert_eq!((&*found[0].author, &*found[0].branch), ("ann", "b"));
        // An author whose account is gone, and a state not met yet.
        let gone = one.replace(r#"{"login":"ann"}"#, "null");
        let odd = one.replace("MERGED", "QUEUED");
        assert_eq!(parse(&format!("[{gone},{odd}]")).unwrap().len(), 1);
        assert!(parse("no json").is_err());
    }
}
