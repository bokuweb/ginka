//! What `#` offers in the composer: the pull requests of every repository of a
//! workspace.

use ginka_protocol::model::{PullRequestEntry, PullRequestState};

/// A pull request that can be named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// What goes in the prompt: `#12`, or `owner/name#12` for one of another
    /// repository than the one the agent works in.
    pub reference: String,
    /// What the list shows.
    pub entry: PullRequestEntry,
}

impl Named {
    /// Its name in the list.
    pub fn label(&self) -> String {
        format!("{} {}", self.reference, self.entry.title)
    }

    /// Its state and branch, as a message and that message's `branch`.
    pub fn note(&self) -> (&'static str, &str) {
        let key = match self.entry.pull_request.state {
            PullRequestState::Open => "mention.pull_request.open",
            PullRequestState::Draft => "mention.pull_request.draft",
            PullRequestState::Merged => "mention.pull_request.merged",
            PullRequestState::Closed => "mention.pull_request.closed",
        };
        (key, &self.entry.branch)
    }
}

/// What each repository answered, in one list: the workspace's own first.
/// Of the others, those whose address names no repository are left out, since
/// a bare number would mean another one.
pub fn listed(own: Vec<PullRequestEntry>, others: Vec<Vec<PullRequestEntry>>) -> Vec<Named> {
    let here = own.into_iter().map(|entry| Named {
        reference: format!("#{}", entry.pull_request.number),
        entry,
    });
    let there = others.into_iter().flatten().filter_map(|entry| {
        let repository = repository(&entry.pull_request.url)?;
        Some(Named {
            reference: format!("{repository}#{}", entry.pull_request.number),
            entry,
        })
    });
    here.chain(there).collect()
}

/// What to go on showing for `query` until its answer is there, which may take
/// `gh` a second: never one that Return would take and the query does not
/// mean.
pub fn narrowed(shown: Vec<Named>, query: &str) -> Vec<Named> {
    let wanted = query.to_lowercase();
    if !wanted.is_empty() && wanted.chars().all(|c| c.is_ascii_digit()) {
        return shown
            .into_iter()
            .filter(|named| named.entry.pull_request.number.to_string() == wanted)
            .collect();
    }
    shown
        .into_iter()
        .filter(|named| {
            let entry = &named.entry;
            [&entry.title, &entry.branch, &entry.author]
                .iter()
                .any(|text| text.to_lowercase().contains(&wanted))
        })
        .collect()
}

/// `owner/name` in `https://host/owner/name/pull/12`.
fn repository(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let (_, path) = rest.split_once('/')?;
    let (repository, _) = path.split_once("/pull/")?;
    Some(repository)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::model::PullRequest;

    #[test]
    fn one_of_another_repository_is_named_with_it() {
        let entry = |url: &str| PullRequestEntry {
            pull_request: PullRequest {
                number: 12,
                url: url.into(),
                state: PullRequestState::Open,
                closed_at: None,
            },
            title: "Fix".into(),
            branch: "fix".into(),
            author: String::new(),
        };
        let found = listed(
            vec![entry("https://github.com/o/r/pull/12")],
            vec![vec![
                entry("https://github.com/o/api/pull/12"),
                entry("odd"),
            ]],
        );
        let labels: Vec<String> = found.iter().map(Named::label).collect();
        assert_eq!(labels, ["#12 Fix", "o/api#12 Fix"]);
        let left = |query| narrowed(found.clone(), query).len();
        assert_eq!((left("FI"), left("12"), left("1"), left("z")), (2, 2, 0, 0));
        assert_eq!(found[0].note(), ("mention.pull_request.open", "fix"));
    }
}
