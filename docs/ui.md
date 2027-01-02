# Ginka UI Specification

> Companion to [`roadmap.md`](roadmap.md). The roadmap says *what* we build and when; this document says *what it looks like* and *which components render it*.
> Last updated: 2027-01-01

## 1. Design direction

The reference is a three-region agent workstation on a dark, neutral glass
surface: one sidebar that holds every project and its conversations, the
conversation itself, and a right panel that is there when it is wanted.

```
┌──────────────────────────────────────────────────────────────────────────┐
│ ●●● Ginka  ‹ ›     │ GI ginka / Session title      │ Surfaces            │
├────────────────────┼───────────────────────────────┼─────────────────────┤
│ Search   ⌯ ☑ ✎     │                               │ Files · Git · ...   │
│ Agents             │ transcript                    │                     │
│ Inbox              │                               │ editor / diff       │
│ Notes              │                               │                     │
│ Projects         + │                               │                     │
│ CO comet         ⌄ │                               │                     │
│    session      4h │                               │                     │
│ ╭ GI ginka     ⌄ ╮ ├───────────────────────────────┤                     │
│ │  session    2m │ │ composer                      │                     │
│ │  session  ● …  │ │ [model][agent][usage]      (↑)│                     │
│ ╰────────────────╯ ├───────────────────────────────┤                     │
│ account  ☼ ⚙       │ terminal dock                 │                     │
└────────────────────┴───────────────────────────────┴─────────────────────┘
```

Seven properties define the look:

1. **Glass over the desktop.** The sidebar shows a blurred backdrop at low contrast. The workspace is opaque. Rounded window corners, no native title bar.
2. **Chromeless.** Borders are 6–8 % white hairlines, never solid lines. Panels are separated by tone, not by rules.
3. **Density with air.** The sidebar is dense (one line per row, two for the row you are on), the transcript is generous (22 px lines, a 720 px measure).
4. **Status is ambient.** Agent state appears as a small animated glyph and a coloured word, never as a modal or a toast.
5. **Motion is short and consistent.** ~260 ms ease-out for list reordering; 200 ms for a panel coming in (fade, and a 14 px slide from its own edge) or going (the reverse, drawn until it has gone); 140 ms for a dialog to fade in and for a menu or picker card to fade and rise into place; a right-panel tab fades in as it comes to the front; ~120 ms for hover/press. Nothing bounces (`ginka_ui::motion`).
6. **A group is a tray with a card in it.** What belongs together lies in a soft tray, and what is read or answered is a card lifted off it by a hairline and a small shadow. The heading and the foot sit in the tray's own margin. Depth says what belongs to what, so nothing needs a heavier border or a second heading.
7. **Colour is information.** Surfaces, rows and primary buttons have no hue. What is coloured is a status, a link or focus, a project's mark, or a vendor's.

## 2. Design tokens

Defined once in `assets/themes/*.json`, installed into GPUI's global context at startup, consumed by every view. No view hardcodes a colour.

### Colour — dark (default)

| Token | Value | Use |
| --- | --- | --- |
| `bg.window` | `#0B0B0D` @ 52 % + blur | window base, 64 % in light mode. On macOS the app paints 8 % dark or 61 % light over the native material |
| `bg.sidebar` | `#FFFFFF` @ 4 % | sidebar tint base |
| `bg.surface` | `#17171A` @ 69 % | cards, composer, fields |
| `bg.raised` | `#222225` @ 78 % | raised surfaces |
| `bg.terminal` | `#08080A` | terminal pane; light (`#FAFAFA`) in light mode, because the program's colours are resolved to the theme's own |
| `border.subtle` | `#FFFFFF` @ 6 % | panel separators |
| `border.strong` | `#FFFFFF` @ 12 % | focused input, selected row |
| `text.primary` | `#F2F2F4` | titles, the conversation |
| `text.secondary` | `#ABABB3` | subtitles, metadata |
| `text.muted` | `#8E8E97` | timestamps, placeholders |
| `accent` | `#8AB4FF` | links, focus, a merged pull request |
| `status.working` | `#6CB2FF` | running agent |
| `status.attention` | `#E8B737` | agent waiting on the user |
| `status.done` | `#57D184` | completed |
| `status.error` | `#ED7C7C` | failed |
| `code.bg` | `#FFFFFF` @ 8 % | inline code |

Two derived tints, computed from `text.primary` rather than stored: `row.hover`
(6 % dark, 5 % light) and `row.active` (11 % dark, 9 % light). They lift what
the glass is showing without adding a hue to it. The row you are on
keeps its own tint under the pointer. Rows are otherwise transparent — they are told apart by
the space between them, and a grey fill over a translucent window is what turns
glass into cardboard.

On macOS an active `NSVisualEffectView` blends behind the window. Light mode
uses AppKit's HUD window material to retain more background colour and darkens
labels on the rail. Dark mode uses Sidebar. The material follows
theme changes without reopening the window. The renderer
and backdrop share a layer-backed parent and resize together. In light mode, the 61 % app tint and
gradient over the measured 48 % HUD tint target about 80 % combined opacity.
AppKit controls the actual blur and material opacity. In dark mode at least
86 % of the native material shows through the app tints.
The sidebar highlight is cool in dark mode and neutral white in light mode.
If AppKit cannot install the effect, macOS falls back to an opaque window.
Other platforms request GPUI's blurred background.

**Only the sidebar exposes the desktop.** The centre column, including Settings,
and the right panel each paint a solid window colour (`Colors::reading`).
Cards and controls blend with their own panel. The sidebar retains its native
blur and tint, without an additional full-window coat.

Depth is derived too, never stored (`Colors::{tray, lifted, tile, lit, wash,
lift_shadow, float_shadow}`). A tray is a 3.5 % (dark) or 2.6 % (light) tint of
`text.primary`. Menus, pickers and dialogs are the opaque card fill. A card is `bg.raised` on the dark theme and `bg.surface` on
the light one, the lightest each has, at 94 % because its own shadow lies under
it. What holds nothing says so with
`chrome::empty`: a mark on a tile, what is missing, a line on what will show up
and, where there is one, the first step. Anything that floats, such as a menu, a picker or the palette, casts one
wide soft shadow. The pieces are in `ginka_ui::chrome`: `tray`, `tray_head`,
`card`, `empty`, `section`, `segmented`/`segment`, `switch`, `pill`, `dotted`, `count`, `key_cap`,
`icon_tile`. Use those before drawing another.

A status word is a **pill**: the word in its status colour on a wash of the
same colour. Only what waits, works or failed gets one on the home screen and
in the sidebar; finished work is plain text, since a list of green badges says
nothing. Tests hold the words to AA on their wash, on a tray and on a card.

A project's mark is its two-letter monogram in a hue derived from its name
(`Colors::project_tint`): nobody chooses it, and it is the same every launch.

Text is drawn without macOS glyph thickening unless the user set a smoothing
level for the whole system (`ginka_ui::theme::font_smoothing_override`): the
toolkit thickens strokes by colour brightness whenever the setting is absent,
which is how a Mac ships, and near-white text then reads as bold.

A light theme ships with the same token names and WCAG AA contrast pairs.
The light sidebar uses a white search field. Both themes mark the current row
with a flat neutral tint over glass (6 % light, 8 % dark). Hover uses half
that tint. On macOS the native glass and window controls
follow the selected theme. Choosing System clears the native override.
The schema, 13 px toolkit base and 12 px mono base intentionally match e1;
Kirikumo consumes the same token contract. Keeping these as serialized tokens,
instead of view constants, leaves the three applications able to share a theme
crate later without rewriting their views.

### Type

| Role | Font | Size / line-height | Weight |
| --- | --- | --- | --- |
| Toolkit base | UI sans (system / Inter) | 13 / toolkit default | 400 |
| Transcript body | UI sans, `text.primary` | 13.5 / 22 px | 400 |
| Home question | UI sans | 30 / toolkit default | 600 |
| Session title | UI sans | 13 / 1.3 | 500 |
| Metadata | UI sans | 11–12 / 1.3 | 400 |
| Code / terminal | Mono (system mono / JetBrains Mono) | 11.5–13 / 1.35–1.5 | 400 |

### Geometry

4 px spacing grid. There are three corner radii inside the window's own 12 px
(the platform's), and what a thing is decides which it takes:

| Token | Size | For |
| --- | --- | --- |
| `radius.surface` | 10 | What holds other things: a dialog, a menu, the palette, the composer, a tray, a message of the reader's |
| `radius.control` | 6 | What is pressed, typed in or chosen, and what lies in a surface: a button, a field, a row, a chip, a tab, a card in a tray, a segmented track |
| `radius.mark` | 4 | What sits inside a control: a count, a key, a status word, a segment, a tab's close |

Nothing else: no arithmetic on a radius to fit one corner around another, no
number in a view. Only what is round by nature takes `rounded_full`: a dot, the
composer's Send and Stop, a progress or slider track. A test
(`no_view_makes_up_a_corner`) reads every crate's views and fails on anything
off the scale, glyphs drawn by hand (under 3 px) aside.

Chips are rows, not pills: 28 px tall, 12 px type, and no fill
until the pointer is on them or their picker is open — a row of filled chips
competes with the one action beside it. Buttons follow
the chips: toolkit buttons and fields take `radius.control`. The composer's Send/Stop is the one circle, 28 px,
because it is the one thing on the surface that starts an agent; a primary
action (Send, Commit, Approve) is `text.primary` with the opaque window
colour on it, lit slightly from above (`Colors::primary_gradient`). A choice
between a few values is a segmented control, its current value a card lifted
off the track; what is only on or off is a switch (`chrome::switch`), in ink
rather than the accent, since most are on and none asks for anything. Markdown tables are ruled, not boxed: a hairline under each row,
no outline, no column lines, no fill (`chrome::answer_style`). The sidebar is
288 px (resizable 240–400); a width saved by the earlier two-column navigator
falls back to the default. Neither side panel changes width with the window
(`Layout::side_widths`). Right panel
default 420 px (resizable 280–720, collapsible). The centre column gives way
last, down to 360 px, the right panel first and then the sidebar: with both panels at their narrowest that is exactly the
880 px minimum window, and a test in `ginka_ui::layout` holds the sum. Rows of
buttons and chips wrap at that width. Terminal dock default 30 % of the centre
column height.

**Dialogs** are put together from `ginka_ui::chrome`: `dialog_over` dims the
window, `dialog` is as light as the lightest surface, `dialog_head` has the
title and the cross, `labelled` puts a name over each thing asked, and
`dialog_foot` has the one button, which says what the title says. There is no
Cancel: the cross and Escape close it. Fields in one are outlined
(`field::input(..).in_dialog()`), because they lie on the dialog itself. The
project dialog asks for the name, then the source: an empty box with a menu of
where it comes from (folders, or a repository to clone) over an *Add* button,
which becomes the list of folders once there are any.

## 3. Regions

### 3.1 Headers — there is no title bar

The window has no bar of its own. Each column paints itself to the top of the
window and carries its own 44 px header, and the three regions sit on one line, so the
window reads as one surface rather than as a bar laid over a layout. Nothing is
left to the platform but the traffic lights, positioned (13, 15) to land on
that line.

- **Leading column** — room for the traffic lights (macOS only, and not in
  full screen, where there are none), then the
  sidebar toggle, the app's name and the back/forward history. History spans project homes and workspace
  conversations, drops its forward branch after a new visit, retains the most
  recent 100 destinations, and skips projects or active workspaces that no
  longer exist. It is the sidebar's header while there is a
  sidebar, and moves onto the centre column when the sidebar is closed, because
  the lights do not move with it.
- **Centre column** — a breadcrumb: the project's mark and name, a slash and
  the conversation's title; on the right, new chat and the toggles for the
  terminal dock and the right panel. With a second conversation open the
  breadcrumb gives way to the tab strip (§3.5 *Conversation tabs*). Nothing on the left when there is no conversation
  and no project: an empty window is not an error, and a placeholder title
  would be the only thing claiming otherwise.
- **Right panel** — the surfaces toolbar, at the same height.

The top 44 px span the entire window, including empty panes in Notes, Inbox,
Agents and the expanded right panel. A primary press that travels at least
3 px moves the window. Clicks still reach controls, double clicks follow the
system title bar setting, and active content drags keep their own gesture.

### 3.2 Sidebar

One column, the whole height of the window: every project and every
conversation in it. Where the reader is, and what else is waiting, are then
the same glance.

- **Search row** — the field, then *filter*, *select* (when a project is
  selected) and *new chat* as icons, each named by its tooltip. Clicking the
  magnifier focuses the input. Clearing the query keeps it ready for typing.
  In light mode a short divider separates the search field from the actions.
- **Places** — **Agents**, **Inbox** and **Notes**, an icon and a word each. A
  place replaces the centre column and the right panel with columns of its own
  (§3.5–3.7), and picking a project or a conversation comes back. A lit place
  outranks the selected project. The sidebar cannot be closed while a place
  other than a project is showing: there would be nothing on screen to get
  back from.
- **Row menu** — a right click anywhere on the row opens it at the pointer, as it
  does the project menu on a project's row. A `…` on each session row, drawn while the pointer is on the
  row, while it is selected or while its menu is open, opens the same actions under it:
  *Rename* (the title becomes a field; ↩ keeps it), *Status note…* (the
  note line becomes a field; ↩ writes it, an empty field clears it), *Pin* / *Unpin*
  (pinned rows lead the list and carry a star), *Archive* and *Delete
  conversation*, which asks again and forgets the transcript and its
  checkpoints, stopping a running turn first. Hairlines set apart what the row
  is called and where it is listed, where the work goes, what can be copied,
  what puts it away, and deleting, which is last and in `status.error`.
  Every row action but deleting is also in the command palette for the
  selected row (`ginka_ui::palette::row_entries`), so a keyboard reaches it. Archived rows
  offer *Restore* and *Delete*, which asks again before removing the worktree
  and is refused while it has uncommitted work. A change the daemon refuses
  says why in a notice at the foot of the window. A row with prompts waiting says how many.
- **Row mark** — each row leads with what it is: the worktree mark for a linked
  worktree, a folder for the project's own checkout or a plain folder
  (`ginka_ui::workspace::Checkout`), with the kind and path in its tooltip. A
  row with no conversation says so on a second line, because its title is only
  the worktree's name made readable and would otherwise pass for a
  conversation's.
- **Status filter** — the filter icon cycles *All*, *Working*, *Needs you* and
  *Done* across every project, and is lit while it is not *All*.
- **Conversation search** — filters as the reader types, with an explicit clear
  action; a project with nothing matching leaves the list. Matching is fuzzy
  and local over the row metadata already pushed by the daemon: title, model,
  provider, project and branch. Transcript contents remain the daemon-side N10
  search; filtering this list never starts a second content-search path in the
  view.
- **New chat** — clears the centre column for a conversation aimed at whatever
  is selected: a project, the project of the selected workspace, or nothing at
  all.
- **Section label** — `Projects`, small and muted, over the run of groups, with
  a `+` beside it that opens the add-project modal. The modal is a
  card of rows under *Folders* or *Clone*, and a row for the name, whose
  placeholder is what the project is called when none is typed. Several
  folders can be picked at once; the first is the main one, and *Make main*
  on another's row changes that. Successful registration selects the new
  project immediately. Escape and Cancel dismiss it. *Folders…* in a project's
  menu opens the same modal over that project, whose main folder is fixed. *Worktree setup…* beside it opens the setup modal: for one repository at a time, the commands to run in a new worktree and the untracked files to copy, an entry on each line, kept in its `.ginka/config.json`. Submitting allows or saves only the repository on show, then turns to the next that still asks.
  The `+` and the equivalent composer row are absent for an externally
  addressed daemon: a folder picked on the client is not a path on that
  daemon's host.
- **Project heading** — the project's mark and name, and **selectable**: a
  project is something the reader picks *before* there is a conversation, and
  picking one shows the home screen aimed at it. The selection stays on the heading until
  a conversation opens, then moves to that row. The group keeps its spacing. A chevron closes the group, and a closed group
  shows how many conversations it holds; the choice is kept in `app.json`
  (`collapsed_projects`), and a search or a filter opens it for as long as it
  lasts. Projects stay in the order the reader put them in.
- **New worktree** — a `+` on each git project's heading, always drawn, and
  *New worktree…* in its `…` menu and the palette. It opens a field under the
  heading for the branch; ↩ cuts it from the project's default branch and opens
  the new row ready for a first message, unless the reader has moved to another
  conversation meanwhile. Spaces become hyphens, leaving the field cancels, and
  a name git refuses is explained in the notice. *New chat* still never cuts a
  branch.
- **Nothing registered** — one muted line under the section label. The adjacent
  `+` remains the single visual way into project registration; the CLI remains
  available without being repeated in the empty list.
- **Workspace row** (`radius.control`, selected = `Colors::lit` with a small shadow):
  1. Session title, the pull request mark when the branch has one, a ring when
     there is uncommitted work, then how long ago the conversation moved
     (`now`, `46m`, `4h`) **or** a status (a dot or a spinner, and a word), and
     the agent's own mark at the right edge, which becomes the row menu's `…`
     under the pointer. The pull request mark is its
     state's shape and colour — open in `status.done`, draft in `text.muted`,
     merged in `accent`, closed in `status.error` — names `#12 merged` on
     hover and opens the pull request on click.
     One line, selected or not, so choosing a row never moves the ones under
     it. The glyph's tooltip has the rest: the kind of checkout, whether there
     is a conversation yet, the branch, the divergence and the path. What needs
     the reader is a dot and a word (`chrome::dotted`), not a filled pill.
- **Moving a conversation** — *Move conversation to…* in the row menu opens a searchable picker under the row: other projects first, each with *new worktree* before its workspaces. The window goes along and says where the changed files stayed. Not offered while the agent works, nor for a conversation a chat channel is talking to.
- **Snoozed rows** — *Snooze…* in the row menu turns the menu into the times to
  choose from (`ginka_ui::snooze`); each is a palette entry too. The rows leave
  the list, the board and keyboard stepping for a closed section above
  *Archived*, opened by a search that matches them. Each says when it comes
  back, and its menu offers *Wake*.
- **Workspace folders** — keyboard-focusable chevron headings inside their project. Collapsing hides unpinned active members and saves the exact project/label preference in `app.json`; pinned and archived rows remain visible in their own sections. Search temporarily opens matching folders without changing that preference; clearing search restores it. Collapse controls are disabled during search. Pinned rows lead the list, followed by ungrouped rows and folders in lexical name order. The row menu and palette offer *Move to folder…*: a searchable picker lists existing folders, including archived-only destinations, plus *Ungrouped* and *New folder…*. A new name opens a focused inline field that saves with Enter and cancels on blur or Escape. Picker actions remain distinct from real folders with the same translated label. Folder names participate in search; headings do not take a session number. Archive and restore retain the label. The header's *Select* button opens keyboard-focusable row toggles; Shift-click selects an inclusive range in displayed order. The selection count and Move to folder, Pin, Unpin, Archive and Restore buttons apply atomic metadata changes to up to 256 rows. Pin and Unpin set an explicit state for every target, including mixed selections; they preserve folder labels, archive state and git identity. Archive and Restore likewise set an explicit state without changing files, git identity, pins, folder labels or conversations. Expanded archived rows have the same keyboard selection controls and inline folder picker as active rows; collapsing the archive section drops its hidden selections. Selection is separate from the open conversation and drops hidden rows. The picker freezes its targets and cancels if any target disappears, is filtered out, or the project changes.
- **Archived section** — collapsible header, one-line rows (glyph, title, age).
  A row whose folder the cleanup rule removed says *No folder* under
  its title; restoring it makes the folder again.
  Archive is durable workspace metadata: restoring a row returns it to its
  project without recreating the worktree or conversation. `Show N more` is a
  paging affordance once the archived list exceeds the first page.
- **Archived** is closed until it is opened, in each project that has any.
- **Footer** — a labelled **Settings** row (`⌘,`) and a light/dark switch.
  The composer shows the active provider and usage alongside the prompt.
- Rows reorder within their pin/folder section on an attention sort (working → needs-attention → recent) with
  the 260 ms curve. A project does not move when its rows do: a heading that
  trades places while being aimed at is worse than one that has to be looked
  for, and the home screen already gathers what needs the reader. Reordering must
  never move the row under the cursor mid-click.

### 3.3 Centre column

- **Home screen** — what the column is before there is a conversation in it,
  which is how the window opens and where every "new chat" leaves it. In
  the order they are used, centred in the column: one question at 30 px —
  *What shall we build?*, or *What shall we build in `project`?* when one is
  chosen — with a line under it saying what will happen; the **composer**
  itself; and then what the reader most likely came for. With conversations to
  return to, that is two cards of up to four rows: **Needs you** (approvals,
  questions and failures, each row ending in the verb that deals with it —
  *Answer*, *Review*, *Open*) and **Pick up where you left off**; the columns
  are the Agents board's own (`ginka_ui::home::returning`), so the two never
  disagree. With nothing to return to, it is four quiet starter rows (explain,
  build, review, fix), two across. A conversation whose history is still being
  read is not the home screen. It scrolls when the window is short, and the composer goes to the
  foot of the column with the first prompt. A starter fills the composer
  rather than sending it: it is the first half of a sentence the reader finishes, and a
  prompt that sent itself would start an agent on a question nobody asked. The
  scrolling transcript takes over the moment a prompt is away, before the first
  word arrives, because that is where the activity line lives.
  With a workspace chosen, a quiet line under the starters offers to **resume a
  conversation started in claude or codex**: a dialog lists what the agents'
  own CLIs kept for that directory (newest first, filtered as the reader
  types, each row saying which CLI, how many prompts and how long ago), and
  choosing one makes a session that continues that same vendor thread with
  its recent turns in the transcript. The palette offers the same dialog.
  *Import all* in it brings every conversation of the project in. The
  palette's **Import conversations from the CLIs** is the same over the whole
  machine: one row per folder the CLIs have been run in (which CLIs, how many
  conversations, how recent, its project if it is one); choosing a row makes
  it a project when it is not and imports it, and the dialog stays for the
  next. With a conversation selected the palette also offers to continue it in
  the agent's own CLI, in a terminal tab, or to copy the command that does.
- **Transcript** — one centred column at the measure (720 px), with the composer
  under it at the same width: a conversation stranded against one edge of a wide
  window reads as a mistake rather than as a measure. Virtualized markdown:
  paragraphs, inline code chips, fenced code with tree-sitter highlighting,
  a work log of steps, diff sidecars, plan-approval and
  ask-user cards with inline buttons. A permission card is set at the step
  size, names files from the worktree, and leaves the transcript once given:
  the step it let run says what was done. One refused stays, with the choice
  marked. The access picker is a titled list of modes, each with what it
  allows; the chip stays while a conversation goes on and changes it from its
  next turn (a line in the picker says so while one is running), and is absent
  where a chat channel sets the mode. The choice is kept in `app.json` for the
  next conversation, and full
  access is set in `status.attention` in the list and on the chip. Structured
  questions (Claude's
  `AskUserQuestion`, Codex's `requestUserInput`) are answered in a form
  pinned above the composer, showing one question at a time: choices are
  numbered rows with descriptions, *pick any* where several are allowed,
  an *Other* field for an answer of one's own, and *Skip* / *Send*. Multiple
  questions show the current/total count and keyboard-focusable *Back* / *Next*
  buttons, disabled at the ends. Revisiting retains selected choices and the
  exact free-text buffer for every question; Send requires an answer to every
  question, including hidden ones. Picking a single choice clears both the
  stored Other answer and its input buffer. A number key picks in the
  current question, the number after the last choice moves to *Other*, ↑/↓
  change question and ⌘↩ sends. While editing Other, number and arrow keys
  belong to the input; ⌘↩ still sends a complete form. The form takes keyboard
  focus when it appears only if the composer is empty. The card left in the transcript
  keeps the questions and says where to answer, then *Answered*; it is quiet, since the form is what asks.
  A turn's heading shows a tile for each kind of step it took, overlapping,
  then how long and how many, and a *failed* pill if any did; an opened
  step shows its output in a card with a copy button. The reader's own words are a tinted
  bubble, right-aligned within the column. User messages and visible answers
  carry compact copy and quote actions. Quote prefers an exact non-blank text
  selection, falling back to the complete visible message, and normalizes it
  into a Markdown blockquote at the end of the existing draft. The command
  palette captures a selection before taking focus and offers the same action,
  so choosing it with the mouse cannot lose the range. While meaningful text
  is selected, a compact keyboard-focusable action floats at the transcript's
  top-right without moving the conversation; its mouse path retains the range
  before the toolkit clears selection on press. Every path leaves a blank line
  for the reply and returns focus to the composer. A turn that
  reports a structured todo/plan snapshot draws one shared **Tasks** card,
  regardless of provider. Later snapshots replace that turn's card in place;
  the provider's internal todo tool row stays hidden. Each visible row carries
  a status mark as well as colour, and the header counts completed actionable
  work, with a thin progress bar, while leaving cancelled rows visible but out of the denominator. A turn that
  succeeded prints no outcome of its own, because being
  answered is how a turn says it worked. A delegated agent is one
  parent card rather than a second conversation: its reasoning, messages and
  tool lifecycle sit beneath the original brief, with explicit working,
  completed and failed words and glyphs. The fold retains at most 300 steps;
  the view shows the newest 12 and states how many earlier steps are hidden.
  Each completed turn exposes a compact *Fork* action. Its first choice,
  *Fork here on <agent>*, is Claude Code's fork: the same conversation
  carried on in a new one on the same agent, the original left as it is.
  From the last turn on an agent that can branch its own thread (Claude, with
  `--fork-session`), the fork keeps the agent's memory and gets a thread of
  its own on its first turn; from an earlier turn, or on another agent, the
  fork starts a fresh thread and is handed the record up to that turn, since
  the agent's thread remembers past it. The other choices, when another
  installed, signed-in agent or model is available, continue in the same
  workspace with that one; the turn's transcript sequence, not its visual
  index, is the boundary. `/fork [message]` in the composer forks the whole
  conversation and sends the message there.
  The turn's own line retains the provider, model, reasoning effort and service
  tier captured when that process started. A provider-reported actual model
  refines a requested alias, while later option changes cannot rewrite an
  earlier turn's provenance.
  ⌘F (Ctrl+F elsewhere) opens daemon-side find-in-page above the transcript;
  Enter/Shift+Enter or its buttons move through open-session matches in reading
  order, show the current excerpt and count, and reveal the folded block that
  owns the persisted sequence. The chosen block is visibly highlighted. A
  compact *Prompts (N)* button over a conversation of two or more prompts expands into a bounded, numbered outline of
  top-level user prompts; choosing one reveals its folded block. Answers to an
  inline question or plan are not promoted into separate outline turns. The
  same toggle is available from the command palette. Workspace file locations
  in settled assistant prose, including inline-code locations, are links into
  the Files editor at the optional line and column. They use the terminal's
  worktree-bound detector; ordinary web links still open normally, and fenced
  code is not rewritten.
- **Work log** — what an agent did is drawn quieter than what it said
  (`ginka_ui::work`). A tool call or a thought is one line: an icon, a verb
  (*Ran*, *Edited*, *Searched*; *Running* while it is waited on), what it was
  done to with the worktree's prefix removed, and *failed* in words as well as
  colour. Pressing it opens the first 24 lines of its output under it. What
  the agent says between steps is dimmed and carries no actions. A run of more
  than seven steps shows its newest five under *N earlier steps*. When the
  turn ends, all of that folds to one line over the answer — *Worked for 4m
  48s · 9 steps · 1 failed* — and opens again from there, the pressed line
  staying put. Prompts, questions, plans, failures, the turn's last message and
  any message of 600 characters or more never fold. A search hit inside folded
  work opens it, and a turn that ends while the reader is up in its steps stays
  open. What was opened is forgotten with the conversation.
  Settings → General → *Steps while an agent works* says how much of a turn
  still going is shown: all, the running step and the failed ones, or the
  answer only. What is left out is one line, *So far · 4 steps · 1 failed*,
  that opens it. With the answer only, a message under 600 characters waits
  for the end of the turn, because until then nothing tells an answer from a
  remark on the way, and one shown at once would vanish with the next step.
- **Formulas** — `$$…$$`, `\[…\]` and ```` ```math ```` are typeset in the
  theme's text colour and scroll sideways when wide (`ginka_ui::math`). `$…$`
  and `\(…\)` in a sentence become the characters Unicode has for them, so
  they wrap and are selected like words; the markdown view has no place for a
  drawing on a line of text. A formula neither can show stays as its source.
  A dollar sign counts only where it hugs what is inside and nothing touches
  it outside, so prices and shell variables are left alone. The same goes for
  notes, plans and markdown previews, and a setting turns it off.
- **The conversation alone** — a palette command, and `conversation_alone` in
  the keymap, closes every panel and brings the same ones back.
- **A window of its own** — *Open in its own window* in a row's menu, *Open
  this conversation in a window of its own* in the palette, and `pop_out` in
  the keymap. The window holds one workspace: its conversations, panels and
  terminals, with no sidebar, no tabs and no way to another workspace. Its
  header has a button back to the main window where that has *New chat*. The
  main window lets go of the workspace meanwhile: its row carries an arrow,
  next and previous pass over it, and choosing it from anywhere, a `ginka://`
  link included, brings its window forward. New chat, settings and the agents
  board open in the main window. A theme, the steps shown and the last model
  chosen hold in every window. Closing the window, or archiving the workspace,
  gives it back; closing the main window closes the others.
- **End of a turn** — when its edits name files, a card counts them, lists up
  to five that open in the Files editor, and offers *Review changes*, which
  brings up the Git surface. Under it one left-aligned line holds the answer's
  copy and quote actions, *Undo*, *Restore* and *Fork*, then the agent, model
  and time it ended.
- **Activity line** — under the transcript while an agent works: a breathing
  dot, *Thinking* or *Working*, and how long the turn has been going; the step's
  own line above it says on what. Hidden while text is arriving, when the words
  are the indicator.
- **Composer** — one card: a multi-line auto-growing input with the
  placeholder *Describe a task — / for commands, @ for files*, and beneath it the attachment button on the left,
  then the combined model and effort chip, the tier control, the mode and agent chips, the
  account chip when that agent has more than one login, and a separate usage
  chip for the chosen login's tightest rate-limit window, absent until there is
  a reading, as the branch chip is without a branch. The model chip also
  prints the selected effort when that model supports it, so a collapsed
  picker still says what the next turn will run. The percentage is
  printed and *at the wall* appears as a word beside it, never as colour alone
  (`docs/accounts.md` §11). Choosing an account persists it as that provider's
  default for future chats in every client, and an idle conversation on screen
  carries on there in place, with a notice naming the login; while it is
  working the notice gives the refusal and it stays where it is. *Add a
  login…* asks for an id, a label, optionally a folder that already holds the
  login, and whether it shares conversations (on by default). Removing the active named account falls back
  to the provider's implicit default. Send takes the primary fill
  only when there is a draft or an attachment to send. While a session is working, the
  action is Stop when the draft is empty and Send as soon as a follow-up has been typed;
  that send steers or queues according to the driver's existing policy. The
  attachment button selects several files, and files dropped anywhere on the
  conversation column — transcript or composer — take the same upload path,
  with an overlay naming the drop while the drag is over it. Pasting an image while the composer has
  focus attaches the clipboard bytes without changing an ordinary text paste.
  Each route uploads into the daemon-owned store and shows removable filename
  chips without putting opaque references into the editable draft. PNG, JPEG,
  GIF and WebP bytes up
  to 4 MiB carry a local thumbnail in that chip; format detection uses the
  signature rather than the filename, and every other file remains a filename
  chip. An attachment by itself is a sendable prompt; upload errors stay beside
  the chips. `@`
  file mentions, `/` slash commands, `$` skills and `#` pull requests have an inline filtered menu,
  whose highlighted row ↑ and ↓ move and Return takes; Escape puts it away. Ginka's
  `/goal` saves an objective and keeps starting turns until the agent says it is
  met or needs the reader, at most twenty; `/goal pause`, `resume` and `done`
  act on it, and Stop pauses it too,
  `/side` opens a related conversation, and `/btw` opens a read-only aside.
  `/clear` keeps the conversation and starts the agent afresh.
  An aside is read in a card above the composer (`src/shell/side_chat.rs`), and
  the conversation it was asked from stays on screen and keeps working. The
  card holds the questions and answers, a field to go on asking, *Stop* while it
  works, *Add to chat*, which cites it in the prompt, *Open*, which goes to it
  whole, and close. *Conversations* lists asides as such and reopens the card;
  one opened whole says what it belongs to over the composer, with the way back.
  An aside can be asked while the agent works or waits for an answer, and never
  becomes what the workspace's row shows. `↩`
  sends, `⇧↩` is a newline; sending while busy enqueues when steering is not
  available. Those pending prompts appear as one compact card immediately
  above the composer, in dispatch order. Each row has a stable daemon-owned
  identity and can be edited in the composer, removed, or moved earlier and
  later without creating a transcript entry. *Send now* is enabled only when
  the current live transport accepts steering; a refusal leaves the row in
  place. With Codex and the built-in agent a message sent into the turn is a row too,
  marked *Sent*, until the model has been given it; then it joins the
  transcript at that point. It can only be interrupted for meanwhile, and a
  turn that ends first leaves it to go next. A queued prompt becomes immutable transcript history at dispatch,
  never at enqueue time. `⌘↩` while an agent works queues even where the
  turn could be steered (the Codex CLI's Tab). The card's head carries the
  count, a *Held* mark, *Hold/Resume* and *Clear*; each row also offers
  *Interrupt & send*, which stops the running turn and sends that row next
  (opencodex's Steer). A Stop or a failed turn holds the queue rather than
  emptying it, and a restarted daemon brings it back held.
  Focus is carried by the card's border at the accent's 55%, never by a hard
  ring: an outline at full strength reads as an error state.
- **Allowing for good** — a card for an exact command, or one of Ginka's own
  tools, offers *Always allow in this project* before *Deny*. An ask answered
  that way later shows as a tool row named *always allowed*, not a card.
- **A suggested prompt** — stands where the placeholder does in an empty
  composer, with the keys that take it (Tab, Right) and dismiss it (Esc). It is
  never put in the draft by itself, gives way to an open picker, an attachment
  or a prompt being edited, and is gone once the conversation moves on. One
  that could not be written is not reported.
- **Prompts put aside and recalled** — `⌘S` (`stash_prompt` in the keymap) puts
  the prompt aside, attachments named in it, and in an empty composer brings
  the last one back; a notice says which happened. ↑ and ↓ step through the
  conversation's sent prompts only from an empty composer or while an unedited
  recalled one is shown; otherwise they move the caret.
- **Tickets** — work an agent raised with `ginka_ticket_raise` for the shown
  workspace sits in one card above the queue: per ticket its title, its one-
  or two-sentence summary, a primary *Start* that runs the ticket's prompt in
  a new session (on the raising session's agent) and shows it, and a close
  button that dismisses it. The card follows `tickets_changed` pushes, so a
  ticket appears while the agent that raised it is still working, and a
  ticket started or dismissed from another window or `ginka tickets` leaves.
- **Context bar** — the foot of the composer's tray, under the card that is typed in: the project chip on
  the left, branch chip on the right. When a workspace has several conversations,
  a conversation chip opens a picker for them; the command palette has the same
  choices. The project is a chip rather than a label
  because it is a choice — it opens the same list the sidebar offers, plus
  *New project…* and *Work without a project*, so a chat can be aimed without
  going to the sidebar and a project can be registered from the middle of the
  window where the reader already is. Choosing one starts a new conversation
  rather than moving the one on screen: an answer belongs to the worktree it
  was produced in. The branch chip reads local branches through the daemon,
  fuzzily filters them, switches an available branch without changing the
  workspace id, and creates the typed branch when it does not exist. A branch
  held by another worktree stays visible with its path but cannot be selected.
  Beside it, a mark in its state's colour, in words only while it starts or after it failed, reports whether
  semantic search is ready. Activating it starts `zg index` in the workspace's
  daemon-owned terminal, opening the dock so progress and failures stay visible.
- **Terminal dock** — a horizontally scrolling tab strip over a terminal surface, followed by fixed `+`, pane, split and find controls that never scroll out with a long tab list. Opening the dock or the Terminal tab starts the first shell when the workspace has none running; restoring a window does not. The `+` remains available in an empty dock, as after its last shell was closed. Each tab title, its close action and `+` are separate keyboard-focusable buttons with action labels. The command palette exposes New Terminal only while a workspace can own it, then the terminal actions that can do something in the current state: split/single, other pane, find, previous/next tab, return to live output and two-step close; choosing one opens a hidden dock before acting. Tabs remain in daemon creation order across reattachment, independent of how their titles sort, and generated shell numbers are not reused while that daemon is alive. Collapsible; its visibility and height are remembered per workspace. The shells belong to the workspace and to the daemon, not to the window: a dock that opens adopts whatever is still running there and replays what it printed while nobody was looking. *Split* opens a second daemon-owned PTY on the right; the active pane has the active tab and focus edge, clicking either pane or activating the keyboard-focusable *Other pane* control changes the keyboard target, choosing a hidden terminal tab replaces only that focused pane, and *Single* returns to the focused pane without stopping the other shell. `⌘⇧[` / `⌘⇧]` (`Ctrl+PageUp` / `Ctrl+PageDown` elsewhere) move through terminal tabs with wrap-around and obey the same focused-pane replacement rule. Terminal input follows the emulated mode for application-cursor keys and encodes reverse Tab, Insert, F1–F12, Ctrl symbols and Alt text; Ctrl/Shift/Alt combinations on navigation and function keys use xterm modifier codes, Shift+Enter and Ctrl+Backspace retain their CLI control bytes, and window-level Cmd/Super shortcuts never leak their printable key into the PTY. `⌘V` (`Ctrl+Shift+V` elsewhere) pastes clipboard text into the active daemon terminal, leaving non-macOS `Ctrl+V` available to the shell as quoted insert; ordinary mode converts line breaks to the carriage returns a PTY expects, while negotiated bracketed-paste mode preserves the block between terminal markers and strips embedded escape bytes so pasted text cannot close that block early. The left/right pair and active pane are remembered per workspace and restored after navigation or a window restart only while the daemon still lists both PTYs. The grid is sized from the room the terminal was laid out in and the measured width of a character, so no column or row falls outside it. Both PTYs are resized to half width while split and back to full width when the split ends. What is typed and pasted reaches the daemon through one queue, in order. The wheel and `Shift+PageUp` / `Shift+PageDown` browse that bounded history without sending input to the PTY; an accessible *N lines back* control reports the offset and returns directly to live output. `⌘F` while the terminal has focus, or the find control, searches the live grid and bounded history as literal text: lowercase queries ignore ASCII case, uppercase makes the query exact, Enter / Shift+Enter wrap through the results, and the selected occurrence is highlighted and revealed. Results update as the searched PTY prints, retaining the result number being read and clamping it only when the result set shrinks. Closing is a two-step keyboard-accessible action because it stops a running daemon process: the first activation changes that tab's control to *Close?*, the second closes it, and selecting another tab cancels the pending close. Workspace-relative file locations and absolute locations beneath the daemon-host worktree are links, underlined under the pointer so that a listing is not a page of underlines; activating one opens the Files editor at its optional line and column. Links are buttons so keyboard focus and the visible focus ring work without a mouse. Parent traversal, URLs and absolute paths outside the worktree stay plain terminal text.

Dragging across the terminal grid selects exact character cells in either direction and highlights the range; copying prefers that selection, including its line breaks, then falls back to the visible viewport. A non-blank selection can also be quoted into the existing chat draft from the fixed toolbar or command palette without replacing what was already typed. The copy action is exposed whenever the active viewport contains text; `⌘C` (`Ctrl+Shift+C` elsewhere) invokes it, while non-macOS `Ctrl+C` continues to interrupt the foreground process. A click without a drag remains ordinary terminal focus, and blank terminals do not offer no-op copy or quote actions.

- **Conversation tabs** — once a second conversation is open, the column
  header becomes a strip of tabs, one per open conversation plus an unsaved
  *New chat*. `⌘T` opens a new one, `⌘W` closes the current, `⌘⇧]` / `⌘⇧[`
  and `⌃Tab` cycle; the strip is restored on the next launch. A tab whose
  workspace is archived closes itself.
- **Edit and resend** — hovering a sent prompt shows a pencil. Editing fills
  the composer under a banner that says what will happen; sending rewinds the
  worktree to before that prompt and continues in a fork on a fresh thread, so
  the original conversation and its changes are still there.
- **Turn undo** — a completed turn with supported checkpoint evidence offers a keyboard-focusable *Undo* button in its boundary row. The action resolves the checkpoint by conversation and turn, restores starting files and partial staging through the daemon, and retains a recovery checkpoint. It shows *Undoing…* while pending and the daemon's refusal beside that turn when files, staging, HEAD/branch or overlapping active agents make the operation unsafe. Unsupported and already-undone checkpoints omit the button; ordinary rewind keeps its separate confirmation. Errors wrap below the boundary controls and use the status-error token plus explanatory text.
- **Fan-out and compare** — before a conversation starts, the composer offers
  *Try several ways*: a panel above it with an agent a row and a −/+ count
  each (six attempts at most), and *Try N ways*, which starts every attempt in
  its own worktree and opens each as a tab. A conversation that belongs to a
  fan-out shows *Compare N* in the header, which replaces the column with the
  attempts side by side — agent and branch, state, `+/−` lines, the last
  answer as Markdown — each with *Open*, a two-step *Keep* that archives
  the others, and a two-step *Merge* that first merges the attempt into the
  branch the project is on. A refused merge — a conflict, or uncommitted work
  in the project's checkout — is said above the columns and nothing is
  archived.
- **Second opinion** — each completed turn's footer offers every other ready
  agent as *Second opinion: <agent>*, which forks the conversation there with
  a request to review the work and change nothing.
- **Plan and build handoff** — the same footer can fork onto another ready
  agent with *Plan with <agent>* or *Build with <agent>*. Planning asks for a
  concrete plan without editing files. Building asks the recipient to carry
  out the latest plan in the copied conversation and run relevant tests. Each
  action starts the fork's first turn and opens it as a conversation tab.
- **Split diff** — each changes section has *Unified | Split*. Split puts the
  old file on the left and the new on the right, a removed line beside the
  line that replaced it; either side is clickable for a review comment.
  A waiting comment carries an × that takes it back before the review is
  sent.
- **Project menu** — a project in the sidebar has a ⋯ that opens *Rename*
  (in place), *Move up*, *Move down*, *Mute notifications…*, which turns
  the menu into how long to mute for, and *Remove from Ginka*, which asks again and forgets the project while its folder stays on
  disk. All but removing are in the command palette for the selected project.
- **Scheduled jobs** — Settings lists the project's cron and one-time jobs:
  schedule, name, execution scope, what runs, when it next fires and how it last went, with
  *Pause*, *Edit*, *Run now*, *History* and *Remove*. *History* lists the
  job's latest 20 firings under its row — when, how it went, how long a
  finished run took and the first line of why a run failed. *Edit* fills the form below; saving
  updates the same job and keeps its run history. The form chooses the project
  checkout or an active workspace for new and existing jobs, and can
  set or clear an optional precheck command; a non-zero exit skips a scheduled
  firing. It also creates a new command or prompt job, and *Cancel* leaves edit mode.
  The schedule field accepts `@once` followed by a zoned RFC 3339 timestamp;
  a claimed one-time job shows *done* and cannot be resumed.
- **Reports** — a cost priced from the public rate table rather than by the
  vendor reads `≈$1.25`; sessions nothing could price are counted as
  `N unpriced` and left out of the total; a footnote says when the table
  was fetched. Each row of *By model* has a checkbox: ticking some counts only
  those in every other list, and a bar above the lists names them, with *All
  models* to undo it. That list itself always shows every model, and the
  rate-limit windows are not about models. The choice lasts as long as the
  window.
- **Notifications** — each kind of news has its own sound (Settings turns
  them off), and the Dock badge counts the sessions waiting on the reader.
- **Quick commands** — the terminal dock's ▶ lists saved commands for the
  project and globally; a shell command opens a terminal named after it, a
  prompt command is sent as if typed. They are managed in Settings.

> **Defaults.** The right panel and the terminal dock start closed. Their
> surfaces land in M3, and two empty panels either side of the conversation is
> a worse first impression than a window that is only what works. Their sizes
> are remembered while they are closed.

### 3.4 Right panel — "surfaces"

The panel has one strip across its top: the surfaces' tabs, the plus that opens
another right after them, and maximize and close at the trailing edge, in the
same 44 px as the other columns' headers. Filling the window, the first tab
starts clear of the traffic lights. The strip is the dock's own tab bar, which
takes those controls in while there is one group of tabs; split into several
groups, or with the chooser up, there is no single tab bar at the top, so the
controls get a strip of their own.

The browser adds one toolbar: back, forward, reload or stop, the address, the
robot while agents may act, *Inspect*, *Annotate* (macOS) and a menu with
the rest — new tab, find in page, page size, record and sign-ins from Chrome
(both macOS) and open outside. On Windows, where the page is drawn above every
menu, that button opens a row instead. The surface's tab carries the page's
title, so the pages get a strip of their own only when there are several.

The macOS browser menu offers Record. An inline row asks for consent,
shows elapsed time during capture and offers local preview, discard and
attachment after stopping. Adding the evidence leaves the draft editable.

A dock area that hosts one or more surfaces: **Terminal** (the workspace's daemon terminals, the same ones the dock shows: while this tab is on screen they are drawn here instead of in the dock, sized to the tab, and every action that would open the dock uses the tab instead), **Git** (status + diff + commit + per-file staging and review comments), **Files** (show a directory-first expandable tree while the query is empty; typing switches to fuzzy path and full-text results; scope chips search either this workspace or every active workspace in its project, and a project hit switches workspace before opening; keep several independently editable `CodeEditor` tabs, move through file visits with back/forward, toggle a live-buffer Markdown preview, find/replace, save, add a saved selection's exact line location to chat, or paste the current selection into the active terminal; stale revisions stay in their tab with the refusal shown, and dirty tabs refuse to close), **Browser** (one page per workspace — Chromium drawn as a GPUI element on macOS, a WebView2 child window on Windows — with address, back/forward/reload-or-stop, find, page size, open outside and inspect controls; a strip under the toolbar offers the sizes, another asks once whether agents may use the browser, and a robot button stays in the toolbar while they may), **Reports** (usage by day, agent and account, with each account's rate-limit windows and the age of the reading), and **Skills** (the selected project's and user's agent skills, grouped by name with every install path and one all-copies enable/disable action). Sending a selection to the terminal opens the dock and a daemon-owned shell when necessary, preserves the selected text including its own newlines, and never appends an extra Return. The tree retains at most 2,000 files, says when it was truncated, and leaves search able to reach the complete daemon catalogue. Project search is globally bounded and excludes archived worktrees. The shared Skills catalogue accepts up to 5,000 names; its partial-scan warning covers name overflow and the separate 30,000-directory budget, which can also omit copies of a grouped skill. Skills search matches names, descriptions, provider roots and daemon-host paths; scope and grouped enablement facets compose with the query, keep the catalogue's stable order, and show the visible/total count. Each path has a copy action. Installed local language servers provide hover, diagnostics and definition jumps across workspace file tabs; targets outside the canonical worktree are not opened, and missing or failed servers leave the editor in syntax-only mode. An externally addressed daemon also stays syntax-only because its daemon-host worktree path is never handed to a client-host language-server process. Browser inspect mode highlights the hovered DOM element, intercepts one click, and presents bounded selector, HTML, curated computed style, accessibility, bounds and development source context for review before appending it to the composer; page-provided content is validated again in Rust. Markdown preview renders no repository-named image or raw HTML image. PNG, JPEG, GIF and WebP files recognized from their bytes render through a separate local preview, bounded to 4 MiB before base64 wire encoding; unsupported and oversized binaries remain explanatory empty states. On macOS, **Annotate** captures the visible browser tab and opens the editor at the viewport aspect ratio. Only attaching the marked PNG stores it in the draft. Cancel leaves the draft alone. An image attachment opens a full-size annotation dialog from its thumbnail. The dialog offers pen, highlight, arrow, rectangle, ellipse and text tools plus undo and clear; attaching replaces that draft item with a self-contained SVG containing the immutable source image and marks, uploaded through the ordinary daemon attachment path. Empty state is a centred title, one line of help, and a stacked list of large surface buttons; the header's plus returns to it, while `⌘⌥←/→` cycles directly and wraps at either end. Each surface is a tab of the right panel's dock area: tabs are reordered, grouped and split by dragging, and the arrangement persists per workspace. Without a conversation that has a worktree, Files says to open one. The dock's tab bar is ours (`src/surface_dock.rs`): the same rounded tab as the conversation strip, with its close control, on a clear strip that scrolls to keep the tab in front in view, with one hairline under it — no rules between tabs or before the toolbar. The panel header's right-hand controls fill the window with the panel (hiding the rail, session list and centre until pressed again; not persisted) and close the panel, as `⌘⌥B` does. A header strip's sun or moon beside Settings, and a palette entry, switch between the dark and light themes.

The Files tree uses `uniform_list` and rows at the control corner: the selected one is filled, and outlined in the accent once the keyboard is moving it. A hairline runs under the chevron of every folder a row is in. Tab reaches the tree; Up/Down, Home/End and Page Up/Down move the selection, Right expands or enters a directory, Left collapses or selects its parent, and Enter/Space opens a pinned file tab or toggles a directory. Typing while the tree is focused selects a Unicode filename prefix; repeating a letter cycles matching names. A one-second pause starts a fresh prefix. Expansion and selection are keyed by path, with a collapsed ancestor selected when the former row becomes hidden. Typing in the finder retains path/content search.

Image file tabs use an app-owned `ImagePreview` over the existing bounded daemon payload. A toolbar provides zoom out, zoom in and fit; the percentage is relative to fit, bounded to 100–1600%. Ctrl/⌘-wheel and native pinch keep the image coordinate under the pointer; drag, ordinary wheel and arrow keys pan within the image edges. Tab reaches the viewport, +/− zoom and 0 fits; double-click also fits. The focused viewport has an accent outline, and bilingual help lists the gestures. Each tab retains its zoom and centre through resize. Header dimensions set the aspect ratio without opening a client filesystem path or allowing repository images to trigger network requests.

An open file has two rows over it: back, forward and the tree as marks beside the file tabs; then its path with the tools as marks with tooltips, and **Save** in words only while there is something to save. They offer **Open in editor** for a clean file tab when the daemon is local. It sends the current one-based cursor line to the daemon's editor launcher; a dirty buffer keeps the control disabled until saved, and a remote daemon shows no local-editor control.

The Skills surface opens on its catalogue: **New skill** beside the search opens the creation form above it, with the name focused, and the form closes once the skill is written. Scope and state are segmented controls. In the form a name, description and Markdown body create `SKILL.md` under the shared user root or the selected project's shared root through the daemon; duplicate names are refused and the catalogue refreshes after success. An existing local install directory has an Open folder control beside Copy path. For an externally addressed daemon, its paths stay copyable but the client does not try to open them on its own host; a stale local directory also has no open control.

Where a workspace has other repositories, a segmented row at the top of the Git surface names each, the project's own first, with a dot on one that has changes. Choosing one turns the whole surface to it: diff, staging, comments, commit, history, turns, pull request and checks. Watching a pull request is offered for the project's own only. One that is the folder itself rather than a worktree says so under the row.

The Files surface has the same row and shares the choice: it turns the tree and the search to that repository. Open tabs stay, since each knows its repository and is named after it (`shop-api · README.md`) unless it is the project's own, so two files of one path are two tabs. The narrower of its two search scopes is then called *This repository*, and searching every workspace covers every repository. A path in the transcript or a terminal that lies in another of the workspace's repositories opens there, and a selection from one is given to the agent with its whole path. `@` in the composer offers the files of every repository in one list, the repository beside the folder; one of another is written `@shop-api:src/lib.rs`, and typing the repository's name narrows the list to it. The transcript keeps that form, and the agent gets the path in the workspace the prompt is sent in. Other conversations follow the best five files, with their workspace beside the title, and `@chat:` lists only them; one is written `@"chat:title #3f2a1b9c"`. They are offered in a new chat too, which has no files yet. *Cite elsewhere*, beside Quote under a message, copies the same with the message's number.

The Git surface keeps its actions visible even when the worktree is clean: *Sync*, *Push* and *Create PR*, with *History* at the far end and a menu for the rest: *Pull*, *Create PR, written by the agent* and *Turns*. *Create PR* gives way to *Checks* and *Fix failing checks* once the branch has an open pull request, with *Watch PR* beside them. The number of context lines is a menu at the end of the line that sums the diff up. The commit box is drawn as a field before it is opened, and the field itself carries the focus outline. With no conversation selected the surface says to open one; it says it is reading only while something is being read. Pull is a daemon-owned fast-forward-only operation; dirty or diverged branches leave the worktree untouched and show the refusal inline without clearing a commit-message draft.

A branch in a stack has a line under those actions: what it is stacked on, or what is stacked on it, and *Restack*. The line takes the attention colour while a branch anywhere in the stack is not on its parent's latest commit, or its parent was merged. What a restack did is a notice; a refusal, or a conflict it stopped on, stays under the line. *New worktree on top…* in a row's menu asks for the branch in a field under that row.

History expands a bounded newest-first commit graph without hiding the current diff. Each row is a lane drawing — a dot per commit, a lane per line of history, curves where branches fork and merge, laid out by `ginka_ui::graph` from the parent ids alone and coloured from the status palette — then the subject, short id and relative age. A row opens a read-only view of what that commit did against its first parent, with the way back to the uncommitted diff at its head. *Turns* lists only checkpoints with a saved start and opens a read-only diff between that turn's saved start and end snapshots; initial and restore-safety snapshots stay in the rewind menu. An older checkpoint without a saved start returns an error through CLI or MCP. *Create PR* beside Push pushes the branch and opens a pull request with `gh`; the answer is a link to it, or the refusal in `gh`'s own words. While the branch has an open pull request, *Checks* lists its checks under the actions — a line summing them up ("2 failed · 1 running · 5 passed"), then failures first, each with its state in a word as well as a mark and a click through to its log when it has one — and *Fix failing checks* hands the red ones to the agent. *Watch PR* keeps doing that by itself: the workspace's conversation is sent a message when checks fail or all pass, on a review, a comment or a conflict; the button stays selected while it goes on, and a quiet line says why it ended. In a project with no `origin`, *Publish to GitHub* asks once more before it makes a private repository and pushes.

The diff list separates worktree-only changes from staged changes. The same path may appear in both when only some hunks are staged; each hunk header has an accessible Stage or Unstage action, and unstaged hunks also have a two-step Discard action. Stage, unstage and discard all regenerate the corresponding side of the diff; a stale header reports its refusal inline instead of applying to another hunk. Discard reverses only the worktree-versus-index patch, preserving already staged edits in the same file.

From eight changed files on, the Git surface has a field that filters diff rows by old or new file path as the reader types, across both index sections and the read-only commit view. Whitespace-separated terms must all match, without case sensitivity. The visible count and line totals follow the filter; staging, comments and commit selection resolve against the complete daemon-owned changes.

A changed file's line counts stand at the right edge, a side that is zero left out. *Stage* and *Undo* take their place while the pointer is on its row or its diff is open; *Staged* and an undo waiting for its second press stay in view. Each current file row has a keyboard-focusable toolkit `Checkbox` for committing its complete contents. The same path in staged and unstaged sections shares one selection. The commit box shows a distinct selected-file count, a bilingual explanation that unstaged contents are included while other staging is retained, and **Clear selection** to restore the usual staged/all scope. Filtering never drops selected files. Deselecting the last file or losing every selected change disables commit and message generation instead of widening the scope. Selection resets on workspace change and successful commit. **Write it for me** describes only selected files; selection controls are disabled while generation runs. The draft tracks its own generation request id; results from another client or a workspace left behind are ignored, and switching workspaces clears pending generation. Amend and agent-assisted commit repair are unavailable for an explicit selection. Commit, commit-and-push and commit-and-PR all send the selected paths through the ordinary daemon request.

The context control above the diff selects 3, 10 or 25 unchanged lines around edits, including saved turn and commit views. At the default three lines, hunk stage, unstage and discard controls use the canonical Git hunk header. Wider views hide those hunk controls because their headers no longer identify the canonical hunk; file controls and line comments remain available.

### 3.5 Inbox

Built with `--features github` from the local `e1-views` workspace crate:
the e1 GitHub client is mounted as pieces rather than as its window. A 360 px
list column — the place's header, the connections (GitHub, and *Add
connection*, which says GitHub is the one there is), section chips (Inbox,
My PRs, Reviews, Assigned) and e1's list — then e1's
detail in the centre and its *Ask* pane at the far right while open. e1's own
navigation, window controls and palette stay behind. The sidebar shows a dot
beside *Inbox* while anything is unread, known only once the client has been
opened. Without the feature, the list column keeps its header and the centre
names the build command.

Both apps read one palette: Ginka installs e1's tokens alongside its own on
every theme change, so a system appearance switch reaches both.

### 3.5a Agents board

A place in the sidebar above Inbox: every workspace's agent, across projects,
in four columns by what it needs from the reader — *Needs you* (a question,
a permission, a failed turn, a worktree stopped on conflicts), *Working* (a
running turn, or a queue holding work), *To review* (a finished turn that
left changes or unpushed commits) and *Idle*. Each column is a tray with its
count, and a card in it is one agent. Archived workspaces are left
out. The header's segmented control narrows it to the project on screen. A card is
the project's mark and the conversation's title, the agent's status line in
italics, and a last line with why it is there in words (*Asked you a
question*, *Run failed*), the project's name as the reader has it, its age and
the agent's logo. Only those words are coloured, as on the home screen.
A card opens its conversation. The palette's *Open the agents board* (keymap action `open_board`) brings it up without the mouse, and every workspace on it is also a palette entry. A checkout that no agent has worked in is not on the board, unless it has a conflict or a queued prompt. The grouping is `ginka_ui::board`.

### 3.6 Notes

A 360 px list of the notes — the chosen project's, or every one — most
recently touched first, with a text search across title, body and tags, a
scrollable row of exact tag filters that combines with the text search, and a
new-note action. Each list row shows its tags. The note being written in
the centre at 720 px has its title, comma-separated tags and markdown, with *Edit / Preview*
segments and a two-step delete. Typing saves after a 600 ms pause; there is no
save button. The daemon keeps them (`ginka notes`, MCP); each tag edit saves
with the note and an omitted tag list on other clients retains the existing tags.
*Insert image* chooses a local PNG, JPEG, GIF or WebP up to 4 MiB, stores it as a
daemon attachment and inserts its reference at the cursor. Preview resolves
those references through the daemon and renders only verified image bytes;
other Markdown image destinations remain inert. The image is available after
reopening the note, including from a client on another machine.

### 3.7 Settings

Appearance (System, Dark, Light) and language (System, English, 日本語), each a
segmented control, and notifications and their sounds, each a switch. They apply
at once and persist to `app.json`. Then the version with the state directory.
Fields in a card are outlined (`field::input(..).in_card()`). What acts on a
whole section, such as checking the agents for updates, is at the right of its
heading. Opened from the sidebar or `⌘,`.
An index of the sections stands beside the cards where the column has room for
both (760 px). It marks the section being read, or the one last picked until
the page is scrolled by hand, and both are drawn from one list, so a new section
is in the index too. A schedule's worktree is chosen from a menu.
The Providers section lists each shipped driver with its executable override and
a switch that takes effect at once. Edit path opens a focused executable field;
Save applies the trimmed path, Use automatic clears the override, and errors stay
beside the field. The daemon owns these settings; the window, CLI and MCP use the
same request to set or clear an executable override.
The More agents section is the ACP registry. It is read when *Browse the
registry* is pressed, not before, since that goes to the network. Each row has
the agent's name, what its maker says of it, and a line with the release, where
it comes from, the license and whether a checksum is missing; installed agents
come first. *Install* and *Update* work in the row, which says *Working…* and
then why it failed if it did; *Remove* acts on the second press; *Sign in* goes
to the workspace's terminal, which stays open on the outcome until Return. An
agent Ginka drives itself says so instead of having a button. In the model
picker's rail such an agent is its initial, and on a row the neutral mark.
The Daemon section offers the archiving rules with its switches: the idle days
as *Off*, 7, 14 and 30, plus whatever the CLI set, and the days after which an
archived workspace's folder goes, offered the same way.
The Always allowed section lists what the user allowed for good, with its
project and agent, and *Ask again* to take each back.
The Added models section lists the models the user added to an agent's own, each
with Delete; it is there only while there are some. They are added in the model
picker, whose search ends in *Add “…”* for a name the agent does not list.
The Model prices section lists what the user said models cost, each with
Delete, and takes a model with its input and output price.
The Logins section lists every Claude and Codex login, Ginka's own agent, and
OpenCode where it is installed: label and provider, who
it is with its headroom, and its directory. Each row carries only what applies
to it — Sign in, Use API key, Share conversations, Spend a reset, Remove — and the last two
change their label to a question and act on the second press. Sign in goes back
to the workspace, where the vendor's command runs in the terminal dock. Use API
key opens a dialog with one masked field; on a login that is signed in it says
that the key takes the place of the sign-in, and its button says *Replace the
sign-in*. What the CLI said when it refused stays in the dialog.
The Machines section lists the other computers with Ginka on them
([`hosts.md`](hosts.md)): name and ssh destination, whether agents may use it,
*Check*, which says on a second line what the machine has or why it did not
answer, *Open window* and *Remove*, which acts on the second press. Under it, a
name, a destination and optionally the path of `ginka` there. A window on
another machine is a window like any other, except that the sidebar begins with
the machine's name, in the window title too. When the connection is lost the
rows stay and the reason stands under the name. Adding a project there takes a
typed path, since the folder picker sees only this machine. The palette offers
*Open a window on …* for each.
The Daemon section offers the daemon's own switches — keep the Mac awake while
an agent works, resume after a usage limit resets, fetch the public rate table,
count agents run outside Ginka — each a switch with a line saying what
it does (`ginka_ui::daemon_settings`). A change goes through the same
`UpdateDaemonSettings` as `ginka settings set`; the page then reads the settings
back, so it shows what the daemon took, and a refusal shows as a notice.

### 3.8 Standalone AWS client

The `aws` binary mounts `aws-views::SqsView` with the same GPUI toolkit and
`ginka-ui` theme tokens as Ginka. It uses Ginka's transparent titlebar, blurred
window, 44 px column headers and 13 px type base. A 250 px service rail uses
the shared active-row colour, icon size and section-label treatment to keep
SQS selected. Once connected, it places the account, role, region and
change-login control in a compact footer, as the other clients do. The
flexible queue column has a 320 px minimum and refreshes and filters by name or
URL, creates a standard or FIFO queue, and can open a pasted URL without listing
queues. The queue list uses compact active and hover rows; create and direct-URL
actions sit below it in a small, labelled footer. Before queues load, the
flexible main column uses the same centred, unframed 420 px sign-in composition
as e1, with a themed icon, title, short lead and one primary browser sign-in
button. First use defaults to AWS Console browser sign-in with an SQS region
input. It requires AWS CLI 2.32 or later, uses an app-owned profile and cache,
and can be changed under connection settings. The second method is IAM Identity
Center: it asks for the organization's start URL, Identity Center region and
SQS region, then offers browser PKCE or Device Authorization (PKCE initially
selected). The chosen method and non-secret values are restored from `aws.json`
on later launches. The connection settings control reveals both methods and
their requirements without displacing the primary sign-in action. The title
and lead use e1's 20 px and 13 px sign-in hierarchy. The browser sign-in button
is the sole filled action in the centred composition; connection settings is a
quiet text button below it. Method and authorization-flow choices use compact
selected states of the shared `gpui-component::Button`, and all single-line AWS
fields use `ginka-ui::field` for the same thin focus border as Ginka. Disabled
fields keep that treatment while background work runs.
The response area shows starting
progress, a device code when needed, the authorization link, errors, and
assigned account and role choices. The authorization page opens when the
selected flow starts. A sole account or role
is selected automatically. Queue editing and the 500 px detail column appear
after credentials are obtained; direct queue URL access stays available when
listing fails. With credentials, account, role, region and a change-login action
move to the service rail. Changing the login or region clears previous queue
data. The queue list selects the detail pane.
The pane groups its overview, queue settings, message composer and received
messages with subtle borders and muted section labels. It shows the queue URL,
approximate depth counters on a theme surface, current default delay, visibility timeout, receive wait and message
retention. A configured dead-letter queue appears with its ARN and a shared
Button that opens its detail. The DLQ detail has a compact source-queue card. That card names the
redrive destination and requires a second click before starting a move task
for all available DLQ messages. A back button returns to the source queue;
the existing Receive control inspects DLQ messages without a separate flow.
The pane also includes editors for
the 0–900 second queue delay, 0–43,200 second default visibility timeout and
0–20 second default receive wait, and a 60–1,209,600 second retention editor
with a second confirmation click and expiry warning, two-step
purge and queue deletion controls, message composer and received
messages with two-step delete buttons. Received rows show available system
metadata beneath the message ID: receive count, locally formatted sent time,
and the FIFO group ID. Returned custom attributes appear under the body. The
composer accepts an optional JSON object of String attributes and clears it
after a successful send. FIFO queues expose message group and deduplication
fields; standard queues expose an optional 0–900 second send delay
field, whose empty value uses the queue default. Send, receive, delete and make available again give an
inline result; a receive hides messages under SQS visibility timeout until the
timeout expires or the user makes them available again. An optional seconds field
beside Receive overrides the queue's visibility timeout for one receive; an empty
field leaves the queue default in effect. A button beside Receive cycles through
a short poll, a 20-second wait and the queue's default wait. A count field beside
Receive selects a 1–10 message limit for that request and starts at 10. A separate
seconds field above the received rows sets the timeout on the row whose
*Apply visibility* button is pressed; zero makes that row available again.
All network work runs off the UI thread. Console mode delegates sign-in,
credential refresh and SQS operations to the AWS CLI within the app-owned
profile. Identity Center mode obtains temporary role credentials and signs
SQS requests directly without AWS CLI.

### Browser controls

With more than one page open, a strip under the address bar has a tab for each,
named by its title, with a close control on the one in front and a plus after
the last. A page that is alone is named by the surface's own tab. The approval strip names the exact origin.
Selecting the robot button returns control to the user. A brief system-color
marker identifies agent clicks and typed fields in the page.

## 4. Component mapping

| Region | Component source |
| --- | --- |
| Window shell, custom title bar | `gpui-component` `TitleBar` + `Root` |
| Sidebar container, collapse | `gpui-component` `Sidebar` (see its `examples/sidebar`) |
| Sidebar section headings | `bgpui-kit::section_label`, using Ginka's active theme tokens |
| Session list | `gpui-component` virtualized `List` with a custom row delegate |
| Right panel / terminal dock / splits | `gpui-component` **Dock** (`DockArea`, `Panel`, `TabPanel`, resizable + draggable tabs) |
| Transcript markdown | `gpui-component` `Markdown` |
| File explorer | `gpui` `uniform_list`; navigation in `ginka_ui::file_tree` |
| Image inspection | app-owned `ginka_ui::image_preview`, GPUI `img` and toolkit buttons; tested geometry in `ginka_ui::image_viewport` |
| Code blocks, editor, diff | `gpui-component` `CodeEditor` (tree-sitter + LSP) |
| Composer input | `gpui-component` `Input` (multi-line) + our own mention/slash overlay |
| Command palette, quick open | `gpui-component` `Modal` + `List`, filtered with `nucleo-matcher` |
| Model / mode pickers | `gpui-component` `Dropdown` / `Popover` |
| Buttons, chips, badges, tooltips, avatar | `gpui-component` primitives |
| Terminal grid | our `ginka-terminal` view over `alacritty_terminal` |
| Agent status glyphs | ours (see §5) |
| Charts (Reports) | `gpui-component` charts |
| Embedded browser (M5) | `gpui-cef` (Chromium off-screen on macOS, WebView2 on Windows), patched under `vendor/gpui-cef` |

Composer choices float above their triggers, outside the layout that sizes
the conversation. The project, conversation, branch, tier, agent, account and
fan-out panels share this placement. File, skill and command completions float
above the composer. Pending prompts and tickets retain their place in the column.
A short gradient lifts the upper edge of each opaque menu. The active option has
a checkmark. Outside clicks dismiss the card and Escape returns to the composer.
Interaction references are affectUI's [Popover](https://www.affectui.com/components/popover)
and [Model Picker](https://www.affectui.com/components/model-picker); its
[Context Menu](https://www.affectui.com/components/context-menu),
[Tree View](https://www.affectui.com/components/tree-view) and
[Empty State](https://www.affectui.com/components/empty-state) for the row menus,
the Files tree and `chrome::empty`. Ideas only; no code is taken.

The model picker is a searchable popover with a provider rail. The rail shows
each provider's own mark (Claude's starburst, Codex's prompt cloud, Gemini's
sparkle, OpenCode's frame; Copilot, Grok, Kimi and Qwen each have one glyph) in
its colour, and the model chip and each sidebar row carry the same mark. It
renders only installed CLI catalogues and their supported option metadata,
never a view-owned model list. A CLI that reports itself signed out stays on
the rail, dimmed, and its list opens with a note to sign in — hiding it made
the provider look absent when the fix is one login away. A live catalogue wins over the driver's static offline
fallback. (Codex answers `model/list`; Claude lists its models in
the answer to `initialize`, and each is labelled with the version its alias
stands for.) The Claude driver also offers Opus 5.6 by its explicit ID
`claude-opus-5-6` when the CLI omits it. The card hangs from the trailing end of the chip row at one fixed
size, so changing provider moves neither it nor the rail. The last
valid model chosen per provider is restored; when a
later catalogue removes that id, the chip quietly returns to provider default.
A star on each row marks a favorite. For a new conversation the rail leads
with them, every agent's in one list, which is where the picker opens once
there are any; in an agent's own list they come first. A search covers every
agent at hand, each row then naming whose it is, and choosing one chooses its
agent. ↑, ↓ and Return work from the search field.
Model rows omit the list of reasoning levels. For models with levels the
model chip includes the current level and opens a compact slider. The selected
range fades from the theme accent toward violet, with a dot at each stop. The first
stop (Auto) and the reset button restore the provider default. Subsequent
stops follow the CLI order, including Persistent when advertised. Dragging
previews the level and release commits it. Arrow keys change levels, Home
resets, End selects the last level, and clicking the model name or pressing
Return opens the catalogue. Models without levels open the catalogue directly.
The tier chip remains separate for models that advertise tiers.
On an existing conversation they update the options used by its next turn;
the daemon asks the driver whether the provider thread can absorb that change.
When it cannot, the same row adopts a replacement session whose first turn is
given a bounded digest of the conversation so far.

Usage is a separate composer chip and therefore remains visible even when a
provider has only one login. The active transcript's cumulative input plus
output tokens appear beside the tightest rate-limit window; cache and reasoning
breakdowns are not counted twice. When a provider reports both current-context
tokens and its model capacity, the same chip adds their occupancy and percentage
as a distinct reading — cumulative session totals are never divided by a model
limit, because compaction would make that percentage false. Turn events push
these readings into it immediately; clicking requests a fresh rate-limit
reading. It is never refreshed by a timer. When the same provider reading says
manual compaction is supported, an adjacent **Compact** control starts the
provider-owned operation as a separate resumed turn. The control disappears
while a turn is active; compaction never enters the ordinary steer-or-queue
path.

## 5. What we build ourselves

Four things are not in any library and are load-bearing for the product's identity:

1. **Agent status glyphs** — a small animated mark per provider that also encodes state (idle / working / attention). Bezel's orbs are worth looking at for the motion; the implementation is ours.
2. **Glass/vibrancy theme layer** — translucent window background with a platform blur behind it, written against the platform API directly.
3. **Transcript event views** — tool-call cards, reasoning blocks, plan approval, ask-user, diff sidecars. These are specific to our `AgentEvent` model.
4. **Terminal view** — `alacritty_terminal` grid rendering, selection, file-path linkification, reattach/replay.

## 6. Interaction rules

- **The palette is a list of groups until it is typed in.** *Window*, *This workspace*, *Quick commands*, *Terminal*, *This project* and *Go to* each have a heading, every row has an icon, and the row chosen with the keys scrolls into view. A query drops the headings and ranks what matches.
- **Search by meaning.** *Search everywhere* lists the literal hits first and at once; *Similar conversations* and *Similar files* follow about a quarter of a second after typing stops, without repeating a conversation or file already listed. One muted line under the results says when it is off, still reading or failed. A similar conversation opens at the message that was found, since there are no words to search it for.
- **Keyboard-first.** Every action reachable from the command palette (`⌘K`); no action mouse-only. When nothing holds the focus the shell itself does, so the shortcuts work wherever the last press was, and closing the palette hands the focus back. `⌘P` quick open, `⌘⇧F` search, `⌘1..9` switch among the first nine conversations the sidebar shows, across projects, `⌘[` / `⌘]` moves through project/session history (`Ctrl+Alt+↑/↓` elsewhere), `⌘⇧[` / `⌘⇧]` cycles terminal tabs while the terminal is focused (`Ctrl+PageUp/PageDown` elsewhere), and `⌘⌥←/→` cycles surfaces. Session numbers follow the same pinned/folder/attention stable order as the list; archived, collapsed or search-hidden rows do not take a number, and a number beyond the visible rows does nothing.
- **Panels open and close independently**, on VS Code's chords: `⌘B` sidebar, `⌘⌥B` right panel, `⌘J` terminal dock (`ctrl` elsewhere). Each also has a title-bar control, and the control's icon reports the *state* rather than the action — an open panel shows the "close" variant — so it reads without hovering. A closed panel keeps its size. Sidebar visibility and width are global navigation preferences; right-panel visibility/width, terminal visibility/height and the active surface persist by immutable workspace id in `app.json`, so switching or restarting restores what that workspace last showed. The centre column is not a panel and cannot be closed.
- **Focus is explicit.** A visible ring on the focused pane; `⌘K` never steals focus from a running terminal without returning it.
- **No blocking modals** except destructive confirmations (delete worktree, force push).
- **Never auto-scroll away from a user-scrolled transcript.** Pin-to-bottom only while already at the bottom.
- **Truncate paths from the left**, so the meaningful tail stays visible.

## 7. Accessibility

AA contrast for all token pairs in both themes, held by a test over every text, accent and status colour on the window, surface and raised fills (`ginka_ui::theme`). Full keyboard traversal. Respect the system reduce-motion setting — when set, transitions become instant and the status glyph stops animating (it still changes colour and shape). Minimum hit target 28 px.

Next and previous conversation are ⌥⌘↓ / ⌥⌘↑ (⇧⌥↓ / ⇧⌥↑ elsewhere), stepping through the session list as it is filtered and sorted, wrapping at the ends; the palette also offers *Close all tabs*.

Shortcuts can be changed in `keymap.json` in the state directory: each entry binds `keys` to one of `ginka_ui::keymap::ACTIONS` or, with `"action": null`, frees them. It is applied after the defaults; a file that binds a chord twice or names an unknown action is not applied at all, and the log says why.

## 8. The logo

The **silver flower** (銀花): six prompt chevrons (`❯`) pointing in at an open centre, 60° apart, on round caps and joins. Many agents side by side, turned to one piece of work. Sources are in `assets/brand/`:

| File | Use |
| --- | --- |
| `ginka-mark.svg` | the mark alone on the 24-grid in `currentColor`, for anything one-coloured; the window draws it at 14 px in `text.secondary` beside its name, over the sidebar |
| `ginka-icon.svg` | the app icon: an 824 px rounded tile (`#17171A`) centred on macOS's 1024 px grid, the mark at 60 % of the tile |

The mark is always one colour, all six chevrons alike: the theme's `text.primary`, `#F2F2F4` on dark and `#141416` on light. It never takes the accent, because colour here is information (§1) and a logo has none to give, and it is never rotated.

`packaging/macos/AppIcon.icns` and `packaging/linux/ginka.png` (256 px) are rendered from `ginka-icon.svg`; render both again when it changes.

## 9. Terminal client

`ginka tui` draws the sidebar's session list, one conversation and a composer in a terminal (`crates/ginka-tui`).

- **Layout.** From 80 columns the list (32 columns) sits beside the conversation; below that the two take turns, and Tab switches. Under 20×8 it only says the window is too small.
- **Colour.** The tokens in §2 do not apply: text takes a role (`style.rs`) that maps to the terminal's own sixteen colours, so the reader's theme picks the shades. Every state also has a glyph or a word, and `NO_COLOR` leaves only weight.
- **Keys.** Enter sends, Ctrl+J or Alt+Enter starts a line, Page Up/Down scrolls, Ctrl+X stops the agent, Ctrl+C leaves. Escape deliberately does nothing: over a slow link the escape that begins an arrow key can arrive alone.
- **Questions.** Choices are numbered and picked by number or name; anything else is sent as typed. A plan is approved or turned down the same way, and several questions take a line each. The option picked is ticked.
- **Another machine.** With `--host` its name stands beside the list's heading.
- **Scrolling.** The view follows new text until the reader scrolls up, and then stays where they put it. Only blocks on screen are laid out.
- **Untrusted text.** Everything from a transcript is stripped of escape sequences, control characters and bidirectional overrides before it is drawn.
- **Mouse.** Not captured, so the terminal's own text selection keeps working.
