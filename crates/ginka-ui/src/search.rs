//! View-state decisions for searching: the open conversation, and
//! everything at once.

use ginka_protocol::model::{
    SessionMatch, SimilarPhase, SimilarState, WorkspaceContentMatch, WorkspaceFileMatch,
};
use ginka_protocol::{SessionId, WorkspaceId};

/// Which way the result cursor moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Towards later transcript positions.
    Next,
    /// Towards earlier transcript positions.
    Previous,
}

/// Keep only one open conversation's matches and order them as it is read.
pub fn matches_for_session(matches: Vec<SessionMatch>, session: &SessionId) -> Vec<SessionMatch> {
    let mut matches: Vec<_> = matches
        .into_iter()
        .filter(|found| &found.session == session)
        .collect();
    matches.sort_by_key(|found| found.seq);
    matches
}

/// Move a search cursor, wrapping at either edge.
pub fn step(count: usize, current: Option<usize>, direction: Direction) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (current, direction) {
        (Some(index), Direction::Next) => (index + 1) % count,
        (Some(0), Direction::Previous) | (None, Direction::Previous) => count - 1,
        (Some(index), Direction::Previous) => index.saturating_sub(1),
        (None, Direction::Next) => 0,
    })
}

/// One result of searching everywhere.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// A conversation line the query appears in.
    Conversation(SessionMatch),
    /// A file whose path matches.
    File(WorkspaceFileMatch),
    /// A line of a file the query appears in.
    Line(WorkspaceContentMatch),
    /// A conversation that says something like the query.
    SimilarConversation(SessionMatch),
    /// A file with lines that mean something like it.
    SimilarFile(WorkspaceContentMatch),
}

/// How many results of each kind searching everywhere shows.
pub const PER_GROUP: usize = 8;

/// Search results as one list to move through: conversations first — the
/// most recent, and at most two lines of any one conversation — then file
/// paths, then file lines, each kind capped at `per_group`.
pub fn everywhere(
    conversations: Vec<SessionMatch>,
    files: Vec<WorkspaceFileMatch>,
    lines: Vec<WorkspaceContentMatch>,
    per_group: usize,
) -> Vec<Found> {
    let mut conversations = conversations;
    conversations.sort_by_key(|found| std::cmp::Reverse(found.at));
    let mut per_session: std::collections::HashMap<SessionId, usize> = Default::default();
    let conversations = conversations
        .into_iter()
        .filter(|found| {
            let seen = per_session.entry(found.session.clone()).or_default();
            *seen += 1;
            *seen <= 2
        })
        .take(per_group)
        .map(Found::Conversation);
    conversations
        .chain(files.into_iter().take(per_group).map(Found::File))
        .chain(lines.into_iter().take(per_group).map(Found::Line))
        .collect()
}

/// Put what means something like the query after what holds its words, without
/// showing a conversation or a file that is there already.
pub fn with_similar(
    mut found: Vec<Found>,
    conversations: Vec<SessionMatch>,
    files: Vec<WorkspaceContentMatch>,
) -> Vec<Found> {
    let conversations = conversations
        .into_iter()
        .filter(|hit| {
            !found.iter().any(
                |found| matches!(found, Found::Conversation(known) if known.session == hit.session),
            )
        })
        .map(Found::SimilarConversation)
        .collect::<Vec<_>>();
    // The words may have been found in another worktree of the same project.
    let project = |workspace: &WorkspaceId| workspace.parts().map(|(project, _)| project);
    let files = files
        .into_iter()
        .filter(|hit| {
            !found.iter().any(|found| {
                let (workspace, path) = match found {
                    Found::File(known) => (&known.workspace, &known.path),
                    Found::Line(known) => (&known.workspace, &known.path),
                    _ => return false,
                };
                *path == hit.path && project(workspace) == project(&hit.workspace)
            })
        })
        .map(Found::SimilarFile)
        .collect::<Vec<_>>();
    found.extend(conversations);
    found.extend(files);
    found
}

/// What the search dialog says about similarity search, where there is
/// something to say: that it is off, still reading, or failed.
pub fn similar_notice(state: &SimilarState) -> Option<String> {
    let part = (state.done * 100).checked_div(state.total).unwrap_or(0);
    match state.phase {
        SimilarPhase::Ready => None,
        SimilarPhase::Off => Some(rust_i18n::t!("everywhere.similar.off").to_string()),
        SimilarPhase::Starting => Some(rust_i18n::t!("everywhere.similar.starting").to_string()),
        SimilarPhase::Downloading => {
            Some(rust_i18n::t!("everywhere.similar.downloading", part = part).to_string())
        }
        SimilarPhase::Indexing => {
            Some(rust_i18n::t!("everywhere.similar.indexing", part = part).to_string())
        }
        SimilarPhase::Failed => Some(
            rust_i18n::t!(
                "everywhere.similar.failed",
                error = state.error.as_deref().unwrap_or_default()
            )
            .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::model::SessionMatch;
    use ginka_protocol::{SessionId, WorkspaceId};

    fn found(session: &str, seq: u64) -> SessionMatch {
        SessionMatch {
            session: SessionId(session.into()),
            workspace: WorkspaceId("app/main".into()),
            title: None,
            seq,
            at: seq as i64,
            excerpt: format!("match {seq}"),
        }
    }

    #[test]
    fn an_open_conversation_keeps_only_its_matches_in_document_order() {
        let matches = matches_for_session(
            vec![found("other", 2), found("open", 9), found("open", 3)],
            &SessionId("open".into()),
        );
        assert_eq!(
            matches.iter().map(|found| found.seq).collect::<Vec<_>>(),
            vec![3, 9]
        );
    }

    #[test]
    fn next_and_previous_wrap_around_the_result_set() {
        assert_eq!(step(3, Some(2), Direction::Next), Some(0));
        assert_eq!(step(3, Some(0), Direction::Previous), Some(2));
        assert_eq!(step(0, None, Direction::Next), None);
    }

    fn hit(session: &str, seq: u64, at: i64) -> SessionMatch {
        SessionMatch {
            session: SessionId(session.into()),
            workspace: ginka_protocol::WorkspaceId(format!("comet/{session}")),
            title: None,
            seq,
            at,
            excerpt: format!("{session} {seq}"),
        }
    }

    #[test]
    fn everything_found_is_one_list_newest_conversation_first() {
        let file = |path: &str| WorkspaceFileMatch {
            workspace: ginka_protocol::WorkspaceId("comet/main".into()),
            path: path.into(),
        };
        let line = |line: u32| WorkspaceContentMatch {
            workspace: ginka_protocol::WorkspaceId("comet/main".into()),
            path: "src/lib.rs".into(),
            line,
            text: "cache".into(),
        };
        let found = everywhere(
            vec![
                hit("a", 1, 10),
                hit("b", 5, 30),
                hit("a", 2, 20),
                hit("a", 3, 40),
            ],
            vec![file("src/cache.rs"), file("src/lib.rs")],
            vec![line(3), line(9), line(12)],
            2,
        );
        assert_eq!(
            found,
            vec![
                // Newest first, and no more than two of conversation a.
                Found::Conversation(hit("a", 3, 40)),
                Found::Conversation(hit("b", 5, 30)),
                Found::File(file("src/cache.rs")),
                Found::File(file("src/lib.rs")),
                Found::Line(line(3)),
                Found::Line(line(9)),
            ]
        );
    }

    #[test]
    fn what_is_similar_comes_last_and_only_when_it_is_not_there_already() {
        let line = |workspace: &str, path: &str| WorkspaceContentMatch {
            workspace: WorkspaceId(workspace.into()),
            path: path.into(),
            line: 1,
            text: "cache".into(),
        };
        let found = everywhere(
            vec![hit("a", 1, 10)],
            Vec::new(),
            vec![line("comet/second", "src/lib.rs")],
            PER_GROUP,
        );
        let found = with_similar(
            found,
            vec![hit("a", 7, 10), hit("b", 2, 5)],
            vec![
                line("comet/main", "src/lib.rs"),
                line("atlas/main", "src/lib.rs"),
            ],
        );
        assert_eq!(
            found,
            vec![
                Found::Conversation(hit("a", 1, 10)),
                Found::Line(line("comet/second", "src/lib.rs")),
                Found::SimilarConversation(hit("b", 2, 5)),
                Found::SimilarFile(line("atlas/main", "src/lib.rs")),
            ]
        );
    }

    #[test]
    fn the_dialog_says_how_far_similarity_search_is_until_it_is_ready() {
        let state = |phase| SimilarState {
            phase,
            done: 50,
            total: 200,
            ..Default::default()
        };
        assert_eq!(similar_notice(&state(SimilarPhase::Ready)), None);
        let said = similar_notice(&state(SimilarPhase::Downloading)).unwrap();
        assert!(said.contains("25"), "{said}");
        // Nothing to divide by yet.
        assert!(similar_notice(&SimilarState::default()).is_some());
    }

    #[test]
    fn a_conversation_gives_at_most_two_lines() {
        let found = everywhere(
            vec![hit("a", 1, 1), hit("a", 2, 2), hit("a", 3, 3)],
            Vec::new(),
            Vec::new(),
            PER_GROUP,
        );
        assert_eq!(
            found,
            vec![
                Found::Conversation(hit("a", 3, 3)),
                Found::Conversation(hit("a", 2, 2)),
            ]
        );
    }
}
