//! What `@` offers in the composer: the files of every repository of a
//! workspace, and other conversations.

use ginka_protocol::SessionId;
use ginka_protocol::model::{FileEntry, Session};

/// Something that can be mentioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    /// A file.
    File {
        /// The repository it is in, unless that is the workspace's own.
        repository: Option<String>,
        /// The file within it.
        file: FileEntry,
    },
    /// Another conversation.
    Conversation {
        /// The conversation.
        session: SessionId,
        /// What it is called.
        title: String,
        /// The workspace it is in, as its id reads.
        workspace: String,
    },
}

/// How a conversation is cited after the `@`, or its message `seq`: the title
/// for the reader, the id for the daemon.
pub fn citation(session: &SessionId, title: &str, seq: Option<u64>) -> String {
    let title: String = title
        .chars()
        .map(|c| if c == '"' || c.is_control() { ' ' } else { c })
        .collect();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = match title.chars().count() > 40 {
        true => title.chars().take(39).chain(['…']).collect(),
        false => title,
    };
    let id: String = session.0.chars().take(8).collect();
    let message = seq.map(|seq| format!("/{seq}")).unwrap_or_default();
    let space = if short.is_empty() { "" } else { " " };
    format!("\"chat:{short}{space}#{id}{message}\"")
}

impl Mention {
    /// What goes in the prompt after the `@`. A file of another repository is
    /// `name:path`, which the daemon makes a path for the workspace the
    /// prompt is sent in.
    pub fn text(&self) -> String {
        let (repository, file) = match self {
            Self::File { repository, file } => (repository, file),
            Self::Conversation { session, title, .. } => return citation(session, title, None),
        };
        let Some(repository) = repository else {
            return file.path.clone();
        };
        let named = format!("{repository}:{}", file.path);
        match named.contains(char::is_whitespace) {
            true => format!("\"{named}\""),
            false => named,
        }
    }

    /// What it is called in the list.
    pub fn name(&self) -> String {
        match self {
            Self::File { file, .. } => file.name.clone(),
            Self::Conversation { title, .. } => title.clone(),
        }
    }

    /// Where it is, shown beside its name.
    pub fn place(&self) -> Option<String> {
        let (repository, file) = match self {
            Self::File { repository, file } => (repository, file),
            Self::Conversation { workspace, .. } => return Some(workspace.clone()),
        };
        let folder = file.path.rsplit_once('/').map(|(folder, _)| folder);
        match (repository, folder) {
            (Some(repository), Some(folder)) => Some(format!("{repository} · {folder}")),
            (Some(repository), None) => Some(repository.clone()),
            (None, folder) => folder.map(str::to_string),
        }
    }
}

/// What to look for in the repository `name` when `query` was typed, and
/// whether the query names that repository.
///
/// `api:src` looks for `src` in `api`, and `ap` offers what `api` has.
pub fn query_in<'a>(query: &'a str, name: &str) -> (&'a str, bool) {
    if let Some(rest) = query
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(':'))
    {
        return (rest, true);
    }
    match !query.is_empty() && name.starts_with(query) {
        true => ("", true),
        false => (query, false),
    }
}

/// What to look for among the conversations when `query` was typed, and
/// whether only they are wanted: `chat:cart`, or `chat` alone.
pub fn conversation_query(query: &str) -> (&str, bool) {
    match query.strip_prefix("chat:") {
        Some(rest) => (rest, true),
        None if query == "chat" => ("", true),
        None => (query, false),
    }
}

/// Put `sessions` among the `files`: after the best of them, or before all
/// when only conversations are wanted. The one on screen is left out.
pub fn with_conversations(
    mut files: Vec<Mention>,
    sessions: Vec<Session>,
    wanted: bool,
    current: Option<&SessionId>,
) -> Vec<Mention> {
    /// Few enough of each that the other is seen without scrolling.
    const FILES_FIRST: usize = 5;
    const CONVERSATIONS: usize = 4;
    let most = if wanted { usize::MAX } else { CONVERSATIONS };
    let conversations: Vec<Mention> = sessions
        .into_iter()
        .filter(|session| Some(&session.id) != current)
        .filter_map(|session| {
            let title = session.title.filter(|title| !title.trim().is_empty())?;
            Some(Mention::Conversation {
                session: session.id,
                title,
                workspace: session.workspace.0,
            })
        })
        .take(most)
        .collect();
    let at = if wanted {
        0
    } else {
        FILES_FIRST.min(files.len())
    };
    files.splice(at..at, conversations);
    files
}

/// Put what each repository answered in one list, best first. `found` is in
/// the order of the repositories, the workspace's own first, which settles a
/// tie; what the query named the repository of comes before the rest.
pub fn ranked(found: Vec<(Option<String>, bool, Vec<FileEntry>)>) -> Vec<Mention> {
    /// A picker is walked with the arrow keys, not read through.
    const MOST: usize = 30;
    let mut offered: Vec<(bool, u32, Mention)> = found
        .into_iter()
        .flat_map(|(repository, named, files)| {
            files.into_iter().map(move |file| {
                let repository = repository.clone();
                (named, file.score, Mention::File { repository, file })
            })
        })
        .collect();
    offered.sort_by_key(|(named, score, _)| std::cmp::Reverse((*named, *score)));
    offered.truncate(MOST);
    offered.into_iter().map(|(_, _, mention)| mention).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, score: u32) -> FileEntry {
        FileEntry {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            score,
        }
    }

    #[test]
    fn a_repository_is_named_by_its_start_or_before_a_colon() {
        assert_eq!(query_in("api:src/l", "api"), ("src/l", true));
        assert_eq!(query_in("ap", "api"), ("", true));
        assert_eq!(query_in("", "api"), ("", false));
        assert_eq!(query_in("lib", "api"), ("lib", false));
        assert_eq!(query_in("apis", "api"), ("apis", false));
    }

    #[test]
    fn files_are_ranked_across_repositories_and_the_workspaces_own_wins_a_tie() {
        let api = Some("api".to_string());
        let offered = ranked(vec![
            (None, false, vec![file("README.md", 9), file("read.rs", 2)]),
            (
                api.clone(),
                false,
                vec![file("README.md", 9), file("src/r.rs", 5)],
            ),
        ]);
        let texts: Vec<String> = offered.iter().map(Mention::text).collect();
        assert_eq!(
            texts,
            ["README.md", "api:README.md", "api:src/r.rs", "read.rs"]
        );
        assert_eq!(offered[1].place().as_deref(), Some("api"));
        assert_eq!(offered[2].place().as_deref(), Some("api · src"));
        assert_eq!(offered[3].place(), None);

        let offered = ranked(vec![
            (None, false, vec![file("apiary.rs", 90)]),
            (api, true, vec![file("my notes.md", 0)]),
        ]);
        assert_eq!(offered[0].text(), "\"api:my notes.md\"");
    }

    fn conversation(id: &str, title: Option<&str>) -> Session {
        serde_json::from_value(serde_json::json!({
            "id": id, "workspace": "shop/cart", "agent": "claude", "account": "claude",
            "model": null, "state": "finished", "title": title, "summary": null,
            "vendor_session_id": null, "created_at": 0, "updated_at": 0,
        }))
        .unwrap()
    }

    #[test]
    fn conversations_come_after_the_best_files_or_alone_by_name() {
        let files = || {
            ranked(vec![(
                None,
                false,
                (0..9).map(|n| file("a.rs", n)).collect(),
            )])
        };
        let sessions = || {
            vec![
                conversation("3f2a1b9c0000", Some("Fix the \"cart\"")),
                conversation("aaaaaaaa0000", None),
                conversation("bbbbbbbb0000", Some("This one")),
            ]
        };
        let here = SessionId("bbbbbbbb0000".into());
        let offered = with_conversations(files(), sessions(), false, Some(&here));
        assert_eq!(offered.len(), 10);
        assert_eq!(offered[5].text(), "\"chat:Fix the cart #3f2a1b9c\"");
        assert_eq!(offered[5].place().as_deref(), Some("shop/cart"));

        assert_eq!(conversation_query("chat:ca"), ("ca", true));
        assert_eq!(conversation_query("cha"), ("cha", false));
        let offered = with_conversations(files(), sessions(), true, None);
        assert!(matches!(offered[1], Mention::Conversation { .. }));
    }

    #[test]
    fn a_citation_is_short_and_names_a_message_by_number() {
        let id = SessionId("3f2a1b9c0000".into());
        assert_eq!(citation(&id, " ", Some(7)), "\"chat:#3f2a1b9c/7\"");
        let long = citation(&id, &"長い".repeat(40), None);
        assert!(long.chars().count() < 60, "{long}");
        assert!(long.ends_with("… #3f2a1b9c\""), "{long}");
    }
}
