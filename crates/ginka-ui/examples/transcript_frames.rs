//! Time the work the transcript does on every drawn frame, without a window.
//!
//! ```bash
//! cargo run --release -p ginka-ui --example transcript_frames
//! ```
//!
//! Frame time is redraw rate × visible elements (`docs/performance.md`); this
//! is the part of one frame that is ours rather than the toolkit's.

use ginka_protocol::AgentEvent;
use ginka_protocol::ProjectName;
use ginka_protocol::model::{TranscriptEntry, TranscriptPayload, WorkspaceSummary, Worktree};
use ginka_ui::transcript::{
    LinkedAnswers, Transcript, link_file_locations, prompt_outline_label, settled,
};
use ginka_ui::workspace::SessionRow;
use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

fn frames(what: &str, count: u32, mut frame: impl FnMut()) {
    let started = Instant::now();
    for _ in 0..count {
        frame();
    }
    println!(
        "{what:<44} {:>10.1} us a frame",
        started.elapsed().as_secs_f64() * 1e6 / f64::from(count)
    );
}

fn main() {
    // A long conversation: 300 turns, each streamed in a hundred pieces.
    let mut entries = Vec::new();
    let mut push = |payload| {
        entries.push(TranscriptEntry {
            seq: entries.len() as u64 + 1,
            at: 0,
            payload,
        });
    };
    for turn in 1..=300u32 {
        push(TranscriptPayload::User {
            text: format!("Prompt {turn}: look at src/main.rs:12 and explain it. ").repeat(20),
        });
        for piece in 0..100 {
            push(TranscriptPayload::Agent {
                event: AgentEvent::TextDelta {
                    text: format!(
                        "Sentence {piece} about `crates/ginka-ui/src/lib.rs:8` and its callers.{}",
                        if piece % 5 == 4 { "\n\n" } else { " " }
                    ),
                },
            });
        }
        push(TranscriptPayload::Agent {
            event: AgentEvent::TurnEnd { turn },
        });
    }

    let started = Instant::now();
    let mut transcript = Transcript::new();
    transcript.extend(&entries);
    println!(
        "{:<44} {:>10.1} ms",
        format!("fold {} entries", entries.len()),
        started.elapsed().as_secs_f64() * 1e3
    );

    let blocks = transcript.blocks().len();
    let answer = transcript
        .blocks()
        .iter()
        .rev()
        .find_map(|block| match block {
            ginka_ui::transcript::Block::Assistant { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    println!("one answer is {} KB", answer.len() / 1024);
    let worktree = Path::new("/work/ginka");
    frames("split an answer at its settled end", 2_000, || {
        black_box(settled(&answer));
    });
    frames("link one answer's file locations", 2_000, || {
        black_box(link_file_locations(&answer, worktree, &[]));
    });
    let mut kept = LinkedAnswers::default();
    frames("the same, kept between frames", 2_000, || {
        black_box(kept.linked(0, &answer, worktree, &[], None));
    });
    frames("name the last prompt's position", 2_000, || {
        black_box(transcript.seq_for_block(blocks - 3));
    });
    frames("look for an open question", 2_000, || {
        black_box(transcript.open_questions());
    });
    frames("label the prompt outline", 500, || {
        black_box(
            transcript
                .prompt_outline()
                .map(|(index, prompt)| (index, prompt_outline_label(prompt, 72)))
                .collect::<Vec<_>>(),
        );
    });
    // What a frame pays for copying what it only reads.
    let printed = "a line a tool printed, of the usual length\n".repeat(5_000);
    frames("copy a tool's 200 KB output", 500, || {
        black_box(printed.clone());
    });
    let rows: Vec<SessionRow> = (0..100)
        .map(|index| SessionRow::from_summary(&workspace(index), 0))
        .collect();
    frames("copy the sidebar's 100 rows", 500, || {
        black_box(rows.clone());
    });
}

fn workspace(index: usize) -> WorkspaceSummary {
    WorkspaceSummary {
        worktree: Worktree {
            project: ProjectName("comet".into()),
            name: format!("topic-{index}"),
            branch: format!("topic/{index}"),
            path: format!("/work/comet-{index}").into(),
            head: None,
            pinned: false,
            archived: false,
            folder: None,
            snoozed_until: None,
            cleaned_at: None,
        },
        status: Default::default(),
        session: None,
        last_commit_at: None,
        indexed: false,
        queued: 0,
        pull_request: None,
        pull_request_watch: None,
        stacked_on: None,
        repositories: Vec::new(),
        status_note: None,
    }
}
