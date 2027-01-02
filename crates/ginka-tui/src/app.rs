//! The client's state: what an event does to it, and what it looks like.
//!
//! Nothing here talks to the daemon or the terminal. An event goes in, the
//! requests it calls for come out as [`Effect`]s, and [`App::frame`] says what
//! to draw — so every rule about keys and ordering is a plain unit test.

use crate::answer;
use crate::composer::Composer;
use crate::conversation::{Conversation, rule};
use crate::screen::Frame;
use crate::style::{Style, paint};
use crate::text::{cut, pad, sanitize, truncate, width};
use ginka_protocol::model::QueuedMessage;
use ginka_protocol::session::DEFAULT_TITLE;
use ginka_protocol::{DaemonEvent, Session, SessionId, SessionState, TranscriptEntry};
use ginka_view::transcript::Activity;
use matcha::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use rust_i18n::t;
use std::collections::HashMap;

/// Below this many columns the list and the conversation take turns.
const SPLIT_COLUMNS: usize = 80;
/// Columns the session list takes beside a conversation.
const LIST_COLUMNS: usize = 32;
/// Rows the draft may grow to before it scrolls.
const DRAFT_ROWS: usize = 6;
/// Waiting follow-ups shown above the draft.
const QUEUE_ROWS: usize = 2;

/// Something that happened.
#[derive(Debug)]
pub enum Event {
    /// A key was pressed.
    Key(KeyEvent),
    /// Text was pasted, as one piece.
    Paste(String),
    /// The terminal is now this many columns and rows.
    Resize(u16, u16),
    /// The daemon answered a connection: everything known has to be re-read.
    Connected,
    /// The connection dropped. `stopped` when the daemon said it was leaving.
    Disconnected {
        /// Whether the daemon announced its own shutdown.
        stopped: bool,
    },
    /// The daemon pushed these, in order.
    Daemon(Vec<DaemonEvent>),
    /// The session list was read.
    Sessions(Vec<Session>),
    /// A transcript was read from the cursor that was asked for.
    Transcript {
        /// Whose transcript it is.
        session: SessionId,
        /// What was read, or why it could not be.
        result: Result<Vec<TranscriptEntry>, String>,
    },
    /// A session's waiting follow-ups were read.
    Queue {
        /// Whose queue it is.
        session: SessionId,
        /// Waiting prompts in dispatch order.
        messages: Vec<QueuedMessage>,
    },
    /// The daemon took a message, or refused it.
    Sent {
        /// Where it was sent.
        session: SessionId,
        /// What was sent, to put back if it did not arrive.
        text: String,
        /// Why it was refused.
        error: Option<String>,
    },
    /// Some other request failed.
    Failed(String),
}

/// Something only the outside world can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Read the session list.
    LoadSessions,
    /// Read a transcript after a position.
    LoadTranscript {
        /// Whose transcript.
        session: SessionId,
        /// The last position already held.
        after: u64,
    },
    /// Read a session's waiting follow-ups.
    LoadQueue(SessionId),
    /// Send a follow-up.
    Send {
        /// Where to.
        session: SessionId,
        /// The prompt.
        text: String,
    },
    /// Answer an open question, plan or permission request.
    Respond {
        /// Whose request.
        session: SessionId,
        /// Which request.
        request_id: String,
        /// The answer.
        text: String,
    },
    /// Stop a session's agent.
    Cancel(SessionId),
    /// Leave. The daemon and its agents carry on.
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    List,
    Composer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Connection {
    Connecting,
    Up,
    Lost,
    Stopped,
}

/// Everything the client knows.
pub struct App {
    size: (usize, usize),
    focus: Focus,
    connection: Connection,
    /// `None` until the list has been read once.
    sessions: Option<Vec<Session>>,
    selected: Option<SessionId>,
    /// The session named on the command line, until it has been opened.
    wanted: Option<SessionId>,
    open: Option<Conversation>,
    /// A transcript read is on its way, so a gap is expected.
    loading: bool,
    /// Something was pushed past the cursor while loading.
    missed: bool,
    queue: Vec<QueuedMessage>,
    composer: Composer,
    /// Drafts of sessions that are not open, so switching never sends one
    /// conversation's words to another.
    drafts: HashMap<SessionId, Composer>,
    /// A message is on its way. One at a time keeps them in order.
    sending: bool,
    error: Option<String>,
    /// The machine asked, when it is not the one this runs on.
    host: Option<String>,
}

impl App {
    /// A client that has not connected yet, opening `session` once it has.
    /// `host` names the machine it will talk to, when that is another one.
    pub fn new(size: (u16, u16), host: Option<String>, session: Option<SessionId>) -> Self {
        Self {
            size: (size.0.into(), size.1.into()),
            focus: if session.is_some() {
                Focus::Composer
            } else {
                Focus::List
            },
            connection: Connection::Connecting,
            sessions: None,
            selected: session.clone(),
            wanted: session,
            open: None,
            loading: false,
            missed: false,
            queue: Vec::new(),
            composer: Composer::default(),
            drafts: HashMap::new(),
            sending: false,
            error: None,
            host,
        }
    }

    /// Take one event in, and say what has to be done about it.
    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Key(_) => Vec::new(),
            Event::Paste(text) => {
                if self.focus == Focus::Composer && self.open.is_some() {
                    self.composer.insert(&text);
                }
                Vec::new()
            }
            Event::Resize(columns, rows) => {
                self.size = (columns.into(), rows.into());
                Vec::new()
            }
            Event::Connected => {
                self.connection = Connection::Up;
                self.error = None;
                let mut effects = vec![Effect::LoadSessions];
                effects.extend(self.reload());
                effects
            }
            Event::Disconnected { stopped } => {
                self.connection = if stopped {
                    Connection::Stopped
                } else {
                    Connection::Lost
                };
                Vec::new()
            }
            Event::Daemon(events) => {
                let mut effects = Vec::new();
                for event in events {
                    for effect in self.pushed(event) {
                        // A burst of changes needs one re-read, not many.
                        if !effects.contains(&effect) {
                            effects.push(effect);
                        }
                    }
                }
                effects
            }
            Event::Sessions(sessions) => self.listed(sessions),
            Event::Transcript { session, result } => self.read(&session, result),
            Event::Queue { session, messages } => {
                if self.is_open(&session) {
                    self.queue = messages;
                }
                Vec::new()
            }
            Event::Sent {
                session,
                text,
                error,
            } => {
                self.sending = false;
                if let Some(error) = error {
                    self.error = Some(error);
                    let draft = if self.is_open(&session) {
                        &mut self.composer
                    } else {
                        self.drafts.entry(session).or_default()
                    };
                    // Never over something typed in the meantime.
                    if draft.text().is_empty() {
                        draft.insert(&text);
                    }
                }
                Vec::new()
            }
            Event::Failed(error) => {
                self.error = Some(error);
                Vec::new()
            }
        }
    }

    fn is_open(&self, session: &SessionId) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.session() == session)
    }

    fn open_session(&self) -> Option<&Session> {
        let open = self.open.as_ref()?;
        self.sessions
            .as_ref()?
            .iter()
            .find(|session| session.id == *open.session())
    }

    /// Read the open session again, from wherever its transcript has got to.
    fn reload(&mut self) -> Vec<Effect> {
        let Some(open) = &self.open else {
            return Vec::new();
        };
        self.loading = true;
        self.missed = false;
        vec![
            Effect::LoadTranscript {
                session: open.session().clone(),
                after: open.transcript().cursor(),
            },
            Effect::LoadQueue(open.session().clone()),
        ]
    }

    fn show(&mut self, session: SessionId) -> Vec<Effect> {
        self.selected = Some(session.clone());
        if self.is_open(&session) {
            return Vec::new();
        }
        let draft = self.drafts.remove(&session).unwrap_or_default();
        let previous = std::mem::replace(&mut self.composer, draft);
        if let Some(open) = self.open.replace(Conversation::new(session))
            && !previous.text().is_empty()
        {
            self.drafts.insert(open.session().clone(), previous);
        }
        self.queue.clear();
        self.error = None;
        self.reload()
    }

    fn listed(&mut self, sessions: Vec<Session>) -> Vec<Effect> {
        let known = |id: &SessionId| sessions.iter().any(|session| session.id == *id);
        let newest = sessions.first().map(|session| session.id.clone());
        let mut target = None;
        let mut error = None;
        if let Some(wanted) = self.wanted.take() {
            if known(&wanted) {
                target = Some(wanted);
            } else {
                error = Some(t!("tui.no_such_session", id = wanted.0).to_string());
                self.focus = Focus::List;
            }
        }
        // A session removed by another client leaves nothing to talk to.
        if self
            .open
            .as_ref()
            .is_some_and(|open| !known(open.session()))
        {
            self.open = None;
            self.composer = Composer::default();
            self.queue.clear();
            self.focus = Focus::List;
        }
        if !self.selected.as_ref().is_some_and(known) {
            self.selected = newest.clone();
        }
        if self.open.is_none() {
            target = target.or(newest);
        }
        self.sessions = Some(sessions);
        let effects = target.map_or_else(Vec::new, |session| self.show(session));
        // After opening one, which clears what was said about the last.
        if error.is_some() {
            self.error = error;
        }
        effects
    }

    fn read(
        &mut self,
        session: &SessionId,
        result: Result<Vec<TranscriptEntry>, String>,
    ) -> Vec<Effect> {
        if !self.is_open(session) {
            return Vec::new();
        }
        self.loading = false;
        match result {
            Ok(entries) => {
                let whole = self.open.as_mut().is_none_or(|open| open.absorb(&entries));
                if whole && !self.missed {
                    return Vec::new();
                }
                self.reload()
            }
            Err(error) => {
                self.error = Some(error);
                Vec::new()
            }
        }
    }

    fn pushed(&mut self, event: DaemonEvent) -> Vec<Effect> {
        match event {
            DaemonEvent::SessionEvent { session, entry } => {
                if !self.is_open(&session) {
                    return Vec::new();
                }
                let whole = self
                    .open
                    .as_mut()
                    .is_none_or(|open| open.absorb(std::slice::from_ref(&entry)));
                if whole {
                    Vec::new()
                } else if self.loading {
                    self.missed = true;
                    Vec::new()
                } else {
                    self.reload()
                }
            }
            DaemonEvent::SessionStateChanged { session, state } => {
                match self
                    .sessions
                    .iter_mut()
                    .flatten()
                    .find(|known| known.id == session)
                {
                    Some(known) => {
                        known.state = state;
                        Vec::new()
                    }
                    None => vec![Effect::LoadSessions],
                }
            }
            DaemonEvent::SessionStarted { .. }
            | DaemonEvent::SessionOptionsChanged { .. }
            | DaemonEvent::WorkspacesChanged { .. }
            | DaemonEvent::ProjectsChanged => vec![Effect::LoadSessions],
            DaemonEvent::SessionQueueChanged { session } if self.is_open(&session) => {
                vec![Effect::LoadQueue(session)]
            }
            _ => Vec::new(),
        }
    }

    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.conversation_rows().saturating_sub(2).max(1);
        let height = self.conversation_rows();
        match key.code {
            KeyCode::Char('c') if control => return vec![Effect::Quit],
            // Not Escape: over a slow link the escape that begins an arrow
            // key can arrive alone, and would stop an agent by accident.
            KeyCode::Char('x') if control => {
                return match self.open_session() {
                    Some(session) if session.is_live() => {
                        vec![Effect::Cancel(session.id.clone())]
                    }
                    _ => Vec::new(),
                };
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::List if self.open.is_some() => Focus::Composer,
                    _ => Focus::List,
                };
                return Vec::new();
            }
            KeyCode::PageUp => {
                if let Some(open) = &mut self.open {
                    open.scroll_up(page, height);
                }
                return Vec::new();
            }
            KeyCode::PageDown => {
                if let Some(open) = &mut self.open {
                    open.scroll_down(page, height);
                }
                return Vec::new();
            }
            _ => {}
        }
        match self.focus {
            Focus::List => self.list_key(key),
            Focus::Composer => self.composer_key(key, control),
        }
    }

    fn list_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.select(-1),
            KeyCode::Down | KeyCode::Char('j') => self.select(1),
            KeyCode::Char('q') => return vec![Effect::Quit],
            KeyCode::Enter => {
                if let Some(session) = self.selected.clone() {
                    self.focus = Focus::Composer;
                    return self.show(session);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn selected_index(&self) -> usize {
        self.sessions
            .iter()
            .flatten()
            .position(|session| Some(&session.id) == self.selected.as_ref())
            .unwrap_or(0)
    }

    fn select(&mut self, by: isize) {
        let index = self.selected_index();
        if let Some(sessions) = &self.sessions
            && !sessions.is_empty()
        {
            let index = index.saturating_add_signed(by).min(sessions.len() - 1);
            self.selected = Some(sessions[index].id.clone());
        }
    }

    fn composer_key(&mut self, key: KeyEvent, control: bool) -> Vec<Effect> {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let draft = &mut self.composer;
        match key.code {
            KeyCode::Enter if alt || shift => draft.insert("\n"),
            KeyCode::Char('j') if control => draft.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('a') if control => draft.home(),
            KeyCode::Char('e') if control => draft.end(),
            KeyCode::Char('b') if control => draft.left(),
            KeyCode::Char('f') if control => draft.right(),
            KeyCode::Char('w') if control => draft.delete_word(),
            KeyCode::Char('u') if control => draft.delete_to_start(),
            KeyCode::Char('k') if control => draft.delete_to_end(),
            KeyCode::Char('h') if control => draft.backspace(),
            KeyCode::Char('d') if control => draft.delete(),
            KeyCode::Char(character) if !control && !alt => {
                draft.insert(character.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Backspace => draft.backspace(),
            KeyCode::Delete => draft.delete(),
            KeyCode::Left => draft.left(),
            KeyCode::Right => draft.right(),
            KeyCode::Up => draft.up(),
            KeyCode::Down => draft.down(),
            KeyCode::Home => draft.home(),
            KeyCode::End => draft.end(),
            _ => {}
        }
        Vec::new()
    }

    /// Send the draft: to the open question if the agent is blocked on one,
    /// otherwise as a follow-up, which the daemon queues behind a busy turn.
    fn submit(&mut self) -> Vec<Effect> {
        let waiting = self
            .open_session()
            .is_some_and(|session| session.state == SessionState::AwaitingInput);
        let Some(open) = &mut self.open else {
            return Vec::new();
        };
        if self.sending || self.composer.text().trim().is_empty() {
            return Vec::new();
        }
        if self.connection != Connection::Up {
            self.error = Some(t!("tui.not_sent").to_string());
            return Vec::new();
        }
        let session = open.session().clone();
        let typed = self.composer.text();
        let effect = match open.waiting_on() {
            Some((request_id, card)) if waiting => match answer::response(card, typed) {
                Ok(text) => Effect::Respond {
                    session,
                    request_id: request_id.to_string(),
                    text,
                },
                Err(error) => {
                    self.error = Some(error);
                    return Vec::new();
                }
            },
            _ => Effect::Send {
                session,
                text: typed.to_string(),
            },
        };
        open.follow();
        self.composer.take();
        self.sending = true;
        self.error = None;
        vec![effect]
    }

    fn is_split(&self) -> bool {
        self.size.0 >= SPLIT_COLUMNS
    }

    /// Columns the conversation is drawn in.
    fn main_columns(&self) -> usize {
        if self.is_split() {
            self.size.0 - LIST_COLUMNS - 3
        } else {
            self.size.0
        }
    }

    /// The draft as drawn: its visible rows, and the cursor among them.
    fn draft(&self) -> (Vec<String>, (usize, usize)) {
        let (rows, (column, row)) = self.composer.layout(self.main_columns().saturating_sub(2));
        let first = (row + 1).saturating_sub(DRAFT_ROWS);
        let shown = rows.into_iter().skip(first).take(DRAFT_ROWS).collect();
        (shown, (column, row - first))
    }

    /// Rows left for the transcript once everything around it is drawn.
    fn conversation_rows(&self) -> usize {
        // Header, its rule, the activity line, the draft's rule, the footer.
        let around = 5 + self.queue_rows().len() + self.draft().0.len();
        self.size.1.saturating_sub(around)
    }

    fn queue_rows(&self) -> Vec<String> {
        let limit = self.main_columns();
        let mut rows: Vec<String> = self
            .queue
            .iter()
            .take(QUEUE_ROWS)
            .map(|message| {
                let text = t!("tui.queued", text = sanitize(&message.text));
                paint(Style::Muted, &truncate(&text, limit))
            })
            .collect();
        if self.queue.len() > QUEUE_ROWS {
            let more = t!("tui.queued_more", count = self.queue.len() - QUEUE_ROWS);
            rows.push(paint(Style::Muted, &cut(&more, limit)));
        }
        rows
    }

    /// What the screen shows now.
    pub fn frame(&mut self) -> Frame {
        let (columns, height) = self.size;
        if columns < 20 || height < 8 {
            let mut rows = vec![String::new(); height];
            if let Some(row) = rows.first_mut() {
                *row = cut(&t!("tui.too_small"), columns);
            }
            return Frame { rows, cursor: None };
        }
        let body = height - 1;
        let (mut rows, mut cursor) = if self.is_split() {
            let list = self.list(LIST_COLUMNS, body);
            let (main, cursor) = self.main(self.main_columns(), body);
            let divider = paint(Style::Muted, "│");
            let rows = list
                .into_iter()
                .zip(main)
                .map(|(left, right)| format!("{left} {divider} {right}"))
                .collect();
            let offset = LIST_COLUMNS + 3;
            (rows, cursor.map(|(x, y)| (x + offset, y)))
        } else if self.focus == Focus::List {
            (self.list(columns, body), None)
        } else {
            self.main(columns, body)
        };
        rows.push(self.footer(columns));
        if self.focus != Focus::Composer {
            cursor = None;
        }
        Frame {
            rows,
            cursor: cursor.map(|(x, y)| (x as u16, y as u16)),
        }
    }

    fn list(&self, columns: usize, height: usize) -> Vec<String> {
        let heading = match &self.host {
            Some(host) => format!("{} · {}", t!("tui.sessions"), sanitize(host)),
            None => t!("tui.sessions").to_string(),
        };
        let mut rows = vec![
            paint(Style::Strong, &pad(&truncate(&heading, columns), columns)),
            rule(columns),
        ];
        let sessions = self.sessions.as_deref().unwrap_or_default();
        let visible = (height - rows.len()) / 2;
        let selected = self.selected_index();
        let first = (selected + 1).saturating_sub(visible);
        for session in sessions.iter().skip(first).take(visible) {
            let (glyph, style) = glyph(session.state);
            let title = pad(
                &truncate(&title(session), columns.saturating_sub(2)),
                columns.saturating_sub(2),
            );
            let is_selected = Some(&session.id) == self.selected.as_ref();
            rows.push(if is_selected && self.focus == Focus::List {
                paint(Style::Selected, &format!("{glyph} {title}"))
            } else {
                let weight = if self.is_open(&session.id) {
                    Style::Strong
                } else {
                    Style::Plain
                };
                format!("{} {}", paint(style, glyph), paint(weight, &title))
            });
            let detail = format!("  {} · {}", session.workspace.0, session.agent);
            rows.push(paint(
                Style::Muted,
                &pad(&cut(&sanitize(&detail), columns), columns),
            ));
        }
        rows.resize(height, " ".repeat(columns));
        rows
    }

    fn main(&mut self, columns: usize, height: usize) -> (Vec<String>, Option<(usize, usize)>) {
        let transcript_rows = self.conversation_rows();
        let queue = self.queue_rows();
        let (draft, (column, row)) = self.draft();
        let header = match self.open_session() {
            Some(session) => {
                let about = [
                    session.workspace.0.as_str(),
                    session.agent.as_str(),
                    session.model.as_deref().unwrap_or_default(),
                ]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                let about = cut(&sanitize(&about), columns / 2);
                let room = columns.saturating_sub(width(&about) + 2);
                format!(
                    "{}  {}",
                    paint(Style::Strong, &truncate(&title(session), room)),
                    paint(Style::Muted, &about)
                )
            }
            None => String::new(),
        };
        let activity = self.activity(columns);
        let empty = self.sessions.as_ref().is_some_and(Vec::is_empty);

        let mut rows = vec![header, rule(columns)];
        let body = match &mut self.open {
            Some(open) => {
                open.resize(columns);
                open.visible(transcript_rows)
            }
            None if empty => crate::text::wrap(&t!("cli.sessions.empty"), columns),
            None => Vec::new(),
        };
        rows.extend(body.into_iter().take(transcript_rows));
        rows.resize(2 + transcript_rows, String::new());
        rows.push(activity);
        rows.extend(queue);
        rows.push(rule(columns));
        let top = rows.len();
        let has_open = self.open.is_some();
        for (index, line) in draft.iter().enumerate() {
            let lead = if index == 0 { "› " } else { "  " };
            let text = if self.composer.text().is_empty() && has_open {
                paint(
                    Style::Muted,
                    &cut(&t!("tui.placeholder"), columns.saturating_sub(2)),
                )
            } else {
                line.clone()
            };
            rows.push(format!("{}{text}", paint(Style::Accent, lead)));
        }
        rows.resize(height, String::new());
        let cursor = (has_open && top + row < height).then_some((column + 2, top + row));
        (rows, cursor)
    }

    /// What the agent is doing, so silence is never mistaken for a hang.
    fn activity(&self, columns: usize) -> String {
        let Some(open) = &self.open else {
            return String::new();
        };
        if self.loading && open.transcript().is_empty() {
            return paint(Style::Muted, &cut(&t!("tui.loading"), columns));
        }
        let (text, style) = match self.open_session().map(|session| session.state) {
            Some(SessionState::AwaitingInput) => (t!("tui.awaiting").to_string(), Style::Warning),
            Some(SessionState::Starting | SessionState::Running) => {
                let text = match open.transcript().activity() {
                    Activity::Thinking => t!("transcript.thinking").to_string(),
                    Activity::Writing => t!("transcript.working").to_string(),
                    Activity::Running { tool } => {
                        t!("transcript.running", tool = sanitize(&tool)).to_string()
                    }
                };
                (text, Style::Accent)
            }
            _ => (String::new(), Style::Plain),
        };
        let text = match (open.is_following(), text.is_empty()) {
            (true, _) => text,
            (false, true) => t!("tui.scrolled").to_string(),
            (false, false) => format!("{text} · {}", t!("tui.scrolled")),
        };
        paint(style, &truncate(&text, columns))
    }

    fn footer(&self, columns: usize) -> String {
        let (text, style) = match (self.connection, &self.error) {
            (Connection::Connecting, _) => (t!("tui.connecting").to_string(), Style::Muted),
            (Connection::Lost, _) => (t!("tui.lost").to_string(), Style::Warning),
            (Connection::Stopped, _) => (t!("tui.stopped").to_string(), Style::Warning),
            (Connection::Up, Some(error)) => (format!("✗ {}", sanitize(error)), Style::Error),
            (Connection::Up, None) => {
                let help = match self.focus {
                    Focus::List => t!("tui.help.list"),
                    Focus::Composer => t!("tui.help.composer"),
                };
                (help.to_string(), Style::Muted)
            }
        };
        paint(style, &truncate(&text, columns))
    }
}

fn title(session: &Session) -> String {
    let title = session
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .or(session.summary.as_deref())
        .unwrap_or(DEFAULT_TITLE);
    sanitize(title)
}

/// A session's state as a shape first and a colour second.
fn glyph(state: SessionState) -> (&'static str, Style) {
    match state {
        SessionState::Starting | SessionState::Running => ("▸", Style::Accent),
        SessionState::AwaitingInput => ("?", Style::Warning),
        SessionState::Idle => ("·", Style::Muted),
        SessionState::Finished => ("✓", Style::Success),
        SessionState::Failed => ("✗", Style::Error),
        SessionState::Cancelled => ("■", Style::Muted),
    }
}

#[cfg(test)]
mod tests;
