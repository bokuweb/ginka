//! Composer action decisions that stay independent of GPUI rendering.

use ginka_protocol::model::SessionState;

/// The one primary action shown at the trailing edge of the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryAction {
    /// Submit the draft, including while another turn is running.
    Send,
    /// Stop the running turn when there is no draft to submit.
    Stop,
}

/// Choose the primary action from turn state and pending message contents.
pub fn primary_action(working: bool, draft: &str, has_attachments: bool) -> PrimaryAction {
    if working && draft.trim().is_empty() && !has_attachments {
        PrimaryAction::Stop
    } else {
        PrimaryAction::Send
    }
}

/// Whether pressing Send would send anything.
///
/// The button is drawn filled only when it would: an accent that is always lit
/// says nothing about whether there is a message to send.
pub fn ready_to_send(draft: &str, has_attachments: bool) -> bool {
    !draft.trim().is_empty() || has_attachments
}

/// Whether the composer can accept another attachment intake request.
///
/// Uploads are serialized so an older completion cannot overwrite a newer
/// draft, and an ask-user response intentionally remains text-only.
pub fn can_accept_attachments(uploading: bool, awaiting_input: bool) -> bool {
    !uploading && !awaiting_input
}

/// Build the stable display name used for an image pasted from the clipboard.
pub fn pasted_image_name(ordinal: usize, extension: &str) -> String {
    format!("pasted-image-{}.{}", ordinal.max(1), extension)
}

/// Build the prompt sent over the shared protocol from text and uploaded files.
///
/// References stay outside the editable draft: the daemon owns their bytes and
/// expands each URI into a host path immediately before starting the agent.
pub fn submission(draft: &str, attachment_references: &[&str]) -> Option<String> {
    let draft = draft.trim();
    let attachments = attachment_references
        .iter()
        .map(|reference| reference.trim())
        .filter(|reference| !reference.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    match (draft.is_empty(), attachments.is_empty()) {
        (true, true) => None,
        (false, true) => Some(draft.to_string()),
        (true, false) => Some(attachments),
        (false, false) => Some(format!("{draft}\n\n{attachments}")),
    }
}

/// Which sent prompt the arrow keys show next, counted back from the newest.
///
/// `at` is the one on screen, `None` for an empty box. Going back stops at
/// the oldest; coming forward past the newest empties the box again.
pub fn recall(sent: usize, at: Option<usize>, back: bool) -> Option<usize> {
    match (at, back) {
        (None, true) => (sent > 0).then_some(0),
        (None, false) => None,
        (Some(at), true) => Some((at + 1).min(sent.saturating_sub(1))),
        (Some(at), false) => at.checked_sub(1),
    }
}

/// The row an arrow key moves to in a list of `rows`, going round at the ends.
pub fn step(at: usize, rows: usize, up: bool) -> usize {
    match (rows, up) {
        (0, _) => 0,
        (_, true) => at.checked_sub(1).unwrap_or(rows - 1).min(rows - 1),
        (_, false) => (at + 1) % rows,
    }
}

/// Append one message to a draft as a Markdown blockquote.
///
/// Line endings are normalized before quoting, blank lines remain part of the
/// quote, and the trailing blank line leaves the caret ready for a reply. An
/// empty message leaves the draft unchanged.
pub fn append_quote(draft: &str, message: &str) -> String {
    let message = message.replace("\r\n", "\n").replace('\r', "\n");
    let message = message.trim();
    if message.is_empty() {
        return draft.to_string();
    }

    let quote = message
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let separator = if draft.is_empty() || draft.ends_with("\n\n") {
        ""
    } else if draft.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{draft}{separator}{quote}\n\n")
}

/// Whether a turn that left `before` for `now` ended in a way that leaves the
/// user the next word.
pub fn turn_ended(before: Option<SessionState>, now: SessionState) -> bool {
    matches!(
        before,
        Some(SessionState::Starting | SessionState::Running | SessionState::AwaitingInput)
    ) && matches!(now, SessionState::Idle | SessionState::Finished)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_keys_go_round_a_list() {
        assert_eq!([step(0, 3, false), step(2, 3, false)], [1, 0]);
        assert_eq!([step(0, 3, true), step(2, 3, true)], [2, 1]);
        // The list got shorter under the highlight.
        assert_eq!([step(9, 3, true), step(0, 0, true)], [2, 0]);
    }

    #[test]
    fn the_arrows_walk_the_sent_prompts_and_come_back_to_an_empty_box() {
        assert_eq!(recall(0, None, true), None, "nothing was sent");
        assert_eq!(recall(2, None, true), Some(0));
        assert_eq!(recall(2, Some(0), true), Some(1));
        assert_eq!(recall(2, Some(1), true), Some(1), "the oldest is the end");
        assert_eq!(recall(2, Some(1), false), Some(0));
        assert_eq!(recall(2, Some(0), false), None);
        assert_eq!(recall(2, None, false), None);
    }

    #[test]
    fn typing_during_a_turn_replaces_stop_with_send() {
        assert_eq!(primary_action(true, "", false), PrimaryAction::Stop);
        assert_eq!(primary_action(true, "  \n", false), PrimaryAction::Stop);
        assert_eq!(
            primary_action(true, "please also test it", false),
            PrimaryAction::Send
        );
        assert_eq!(primary_action(true, "", true), PrimaryAction::Send);
        assert_eq!(primary_action(false, "", false), PrimaryAction::Send);
    }

    #[test]
    fn send_lights_up_only_when_there_is_something_to_send() {
        assert!(!ready_to_send("", false));
        assert!(!ready_to_send("  \n", false));
        assert!(ready_to_send("fix the build", false));
        assert!(ready_to_send("", true));
    }

    #[test]
    fn attachments_are_only_accepted_while_the_composer_is_available() {
        assert!(can_accept_attachments(false, false));
        assert!(!can_accept_attachments(true, false));
        assert!(!can_accept_attachments(false, true));
        assert!(!can_accept_attachments(true, true));
    }

    #[test]
    fn pasted_images_get_readable_numbered_names() {
        assert_eq!(pasted_image_name(1, "png"), "pasted-image-1.png");
        assert_eq!(pasted_image_name(3, "jpg"), "pasted-image-3.jpg");
        assert_eq!(pasted_image_name(0, "webp"), "pasted-image-1.webp");
    }

    #[test]
    fn a_submission_keeps_attachment_references_outside_the_written_prompt() {
        assert_eq!(
            submission(
                "Review these",
                &["ginka-attachment:first.png", "ginka-attachment:notes.md"]
            ),
            Some("Review these\n\nginka-attachment:first.png\nginka-attachment:notes.md".into())
        );
        assert_eq!(
            submission("", &["ginka-attachment:first.png"]),
            Some("ginka-attachment:first.png".into())
        );
        assert_eq!(submission("  ", &[]), None);
    }

    #[test]
    fn quote_normalizes_multiline_text_and_leaves_room_for_a_reply() {
        assert_eq!(
            append_quote("", " first line\r\n\r\nsecond line "),
            "> first line\n>\n> second line\n\n"
        );
    }

    #[test]
    fn quote_separates_itself_from_every_existing_draft_shape() {
        for draft in ["draft", "draft\n", "draft\n\n"] {
            assert_eq!(append_quote(draft, "answer"), "draft\n\n> answer\n\n");
        }
    }

    #[test]
    fn quote_ignores_a_whitespace_only_message() {
        assert_eq!(append_quote("draft", " \r\n  "), "draft");
    }

    #[test]
    fn only_a_turn_that_ended_well_leaves_the_user_the_next_word() {
        use SessionState::*;
        assert!(turn_ended(Some(Running), Finished));
        assert!(turn_ended(Some(AwaitingInput), Idle));
        for (before, now) in [
            (Some(Running), Failed),
            (Some(Running), Cancelled),
            (Some(Running), AwaitingInput),
            (Some(Idle), Finished),
            (None, Finished),
        ] {
            assert!(!turn_ended(before, now), "{before:?} to {now:?}");
        }
    }
}
