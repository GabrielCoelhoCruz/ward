//! An edge display with one pixel glyph per session.
//!
//! The closed strip is a column of 5×5 pixel glyphs on a quiet dark ground. When the panel opens,
//! each glyph flies into its row's status mark beside the age (`El::matched`) and shrinks to the
//! mark's size; the row's text fades in after the glyphs land. Colours come from the OpenCode
//! theme's tokens: neutrals for the layout, one accent for what needs you.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ward_core::context::{Change, Context, DiffLine};
use ward_core::{Answer, Ask, AskKind, Base, Board, Choice, Day, Delivery, Health, Jump, Key, Millis, Outgoing, PromptTo, Reply, Session, Shape, State, Tool, WaitLog};
use rune::tok::motion::pair;
use rune::{
    Beat, Color, Curve, Cx, Easing, El, Icon, LocalTime, ScrollSpec, Sequence, Shadow, Stagger, KeyEvent, TextEdit, TextStyle, Transition, Tx, Vec2,
    col, el, icon, row, text,
};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, RollingText, Spinner, TextInput};
use rune_theme_opencode::{icons, provider_icons};

use crate::fx;
use crate::gfx::{self, shot};
use crate::settings::LayoutMode;

mod card;
use card::{Answering, CardHost, card_on_edge, card_view};
pub use card::{CARD_HEAD, Card, CardAction, CardButton, CardLink, CardPress, CardPresser};
pub mod say;

/// Inter, the OpenCode theme's sans (`rune_theme_opencode::FONTS`), for UI text, and OpenMono
/// (https://openmono.com, SIL OFL 1.1, `assets/fonts/openmono/OFL.txt`) in four weights for
/// commands, requests, counts, ages, ids and keycaps.
pub const FONTS: &[&[u8]] = &[
    rune_theme_opencode::FONTS[0],
    include_bytes!("../../../assets/fonts/openmono/OpenMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/openmono/OpenMono-Medium.ttf"),
    include_bytes!("../../../assets/fonts/openmono/OpenMono-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/openmono/OpenMono-Bold.ttf"),
];
pub const FAMILIES: (&str, &str) = (rune_theme_opencode::FAMILIES.0, "OpenMono");

/// Panel width when open, and the strip's width when closed.
pub const PANEL_W: f32 = 352.0;
pub const STRIP_W: f32 = 24.0;
/// Room beside the panel for the floating elevation's drop shadows.
const SHADOW_ROOM: f32 = 28.0;
/// Gap between the screen edge and the rail. The window sits on the screen edge, so a shadow
/// cut at this side is cut where the screen ends anyway.
const EDGE_GAP: f32 = 6.0;
/// The HUD's gap between the top of its window, which sits under the menu bar, and the panel.
const HUD_TOP: f32 = 4.0;
pub const SIZE: (f32, f32) = (PANEL_W + SHADOW_ROOM + EDGE_GAP, 680.0);
/// The closed strip shows this many glyphs; the open panel scrolls through every row.
const STRIP_MAX_ROWS: usize = 9;

/// A strip glyph is 5×5 cells at a 3 pt pitch (2 px cells with 1 px gaps at 1x) in a 20 pt slot.
const STRIP_PITCH: f32 = 3.0;
const SLOT: f32 = 20.0;
const STRIP_PAD: f32 = 6.0;
const STRIP_GAP: f32 = 2.0;
/// A row's status mark: the same glyph at a 2 pt pitch, in a lane this wide.
const MARK_PITCH: f32 = 2.0;
const MARK_W: f32 = 12.0;
/// The gap between a row's text and its status mark.
const LANE_GAP: f32 = 6.0;
/// How long the glyphs fly, and when the rows' text starts to fade in.
const FLIGHT_S: f32 = 0.26;
const TEXT_DELAY_S: f32 = 0.18;
/// How much later each row's text starts to fade in than the row above it.
const TEXT_STAGGER_S: f32 = 0.018;

pub struct Rail {
    pub board: Board,
    pub now: Millis,
    pub open: bool,
    /// The pointer is over the open panel.
    pub hovered: bool,
    /// The rail sits on the left screen edge; the panel opens to its right. Always false in the
    /// HUD, which hangs under the menu bar on the right.
    pub left: bool,
    /// Where the rail lives. [`Rail::new`] draws the edge rail, as previews and tests expect; the
    /// live app sets the saved layout. A closed HUD draws nothing.
    pub layout: LayoutMode,
    /// The home folder, for a session dir written with `~` when rows name their places.
    pub home: String,
    /// Reduce motion whatever the system says (the `reduced` preview scenes).
    pub reduce_motion: bool,
    /// Opens a session. Tests swap in a recorder.
    pub opener: fn(&Jump, &str),
    /// Sends an answer or a message off the UI thread; the result comes back through
    /// [`Rail::sent`]. Tests swap in a recorder.
    pub replier: Replier,
    /// Whether the replier can reach `tool`'s sessions (`feeds::can_send`). A row of a tool it
    /// cannot reach shows no reply buttons and no message bubble.
    pub can_send: fn(Tool) -> bool,
    /// Ring once for each ask that arrives live while the panel is closed (the tray's "Alert on
    /// new ask").
    pub alert: bool,
    /// The asks the rail has already seen, so each one alerts at most once.
    seen_asks: BTreeSet<String>,
    /// Feeds that were live once, and those of them that went down since: the asks a feed's
    /// first sync finds are old news, those its resync after a reconnect finds are not.
    feeds_seen: BTreeSet<Tool>,
    feeds_down: BTreeSet<Tool>,
    /// Shows the composer overlay over the draft's slot, or hides it. The rail itself never
    /// takes the keyboard. `None` in headless previews, where the rail draws the box inline.
    pub composer: Option<ComposerLink>,
    /// What each ask's buttons are doing, by request or form id. A new request on a row has no
    /// entry, so a confirm armed for an earlier request never sends for this one.
    pub replies: BTreeMap<String, ReplyStep>,
    /// What the one open text box answers: a message, a deny reason or a typed answer.
    pub draft: Option<DraftTarget>,
    /// Messages sent from the rail, by session id.
    pub prompts: BTreeMap<String, PromptStep>,
    /// Why a message was not sent, by session id, while its box stays open.
    notes: BTreeMap<String, &'static str>,
    /// The draft's slot under its row, `[x, y, w, h]` in window points, once layout placed it
    /// inside the list's view and the box shows there.
    pub slot: Option<[f32; 4]>,
    /// Where the list's content starts, to tell a scroll from a row moving.
    rows_y: f32,
    /// The shown slot's y from the top of the list's content.
    slot_in_list: f32,
    /// How far the list was scrolled when the slot was last shown.
    slot_scroll: f32,
    /// The list's scroll view, in window points.
    list_view: Option<[f32; 4]>,
    /// The next decision's title line is outside the list's view, so the footer names it.
    next_out: bool,
    /// Each row's top in window points, as layout last placed it, so the footer can count the
    /// rows below the list's view.
    row_tops: BTreeMap<String, f32>,
    /// The box's text when no composer is attached (headless previews).
    pub preview: TextEdit,
    /// Today's cleared asks and how long they waited, for the header's stats.
    pub waits: WaitLog,
    /// The row, glyph and ask of each answer on its way, by request or form id.
    sent: BTreeMap<String, (Key, &'static Glyph, Option<ward_core::Ask>)>,
    /// Glyphs of asks answered from the rail, dissolving into dots.
    pub dissolves: Vec<Dissolve>,
    /// Effects a click or a disarm started, each for its time (`crate::gfx`).
    pub flares: Vec<Flare>,
    /// The armed destructive asks at the last poll: request id to (session id, armed at). One
    /// that is gone from here cools.
    burning: BTreeMap<String, (String, f64)>,
    /// Requests denied while an allow was armed, with the armed answer: until the deny clears,
    /// that button keeps its armed face, dimmed, so it never flips back over the fire.
    held: BTreeMap<String, Answer>,
    /// While the pointer is in the open panel, what keeps the panel still under it.
    hold: Option<Hold>,
    /// When each ask's buttons last appeared or moved, on the Rune clock, by request id. A press
    /// in the [`SETTLE_S`] after that is ignored: it was aimed at what was there before.
    arrived: BTreeMap<String, f64>,
    /// Reads why a session asks (its last turn) off the UI thread; the result comes back through
    /// [`Rail::context_loaded`]. Tests and previews swap in their own.
    pub context_loader: ContextLoader,
    /// Each ask's context, by ask id, once asked for.
    pub contexts: BTreeMap<String, Loaded>,
    /// Asks whose context the user opened; an Allow on an ask with hidden text opens it first.
    pub unfolded: BTreeSet<String>,
    /// Why the last click on a row could not open its session, by session id, until when (Rune
    /// clock).
    jump_errors: BTreeMap<String, (String, f64)>,
    /// The answer card that is open ([`Rail::answer_oldest`]).
    answering: Option<Answering>,
    /// How much of each live ask's body has shown, by pane and request id, for the content it
    /// has now. Nothing is allowed unseen: an Allow that would arm waits until one pane has shown
    /// all of it ([`Rail::seen_whole`]).
    seen: BTreeMap<(Pane, String), Seen>,
    /// Asks whose row's Review was pressed: once all of one has shown, the list moves to its
    /// buttons.
    reviewed: BTreeSet<String>,
    /// When each row's text has faded in since its row last mounted, on the Rune clock, by
    /// session id.
    drawn: BTreeMap<String, f64>,
    /// Shows the answer card in the composer overlay, or hides it. `None` in headless previews,
    /// where the rail draws the card itself.
    pub card_link: Option<CardLink>,
    /// The card as the composer (or the preview) last got it.
    card_shown: Option<Card>,
    /// The sessions working on live feeds at the last [`Rail::take_finished`], each with when its
    /// run started.
    running: BTreeMap<Key, Millis>,
    /// What each session changed since its first checkpoint in this run, and that checkpoint. A
    /// finished or failed row with one shows the stat and offers Undo. The checkpoint's owner
    /// fills it.
    pub diff_stats: BTreeMap<Key, Changes>,
    /// Rolls a session back to its own checkpoint. The second press on Undo calls it
    /// ([`Rail::press_undo`]); tests swap in a recorder.
    pub undoer: Undoer,
    /// Rows whose Undo went out: the line and help they show in its place ([`Rail::undo_finished`]).
    undone: BTreeMap<Key, (String, String)>,
    /// Finished rows whose Undo is armed, until when (Rune clock).
    undo_armed: BTreeMap<Key, f64>,
    /// Saves a rule that allows a command in its session's repo (`.ward.toml`), with the command
    /// the row showed. Allow repo calls it, then allows the ask ([`Rail::press_allow_repo`]).
    pub repo_allower: RepoAllower,
    /// Rows whose Allow repo rule was saved or failed to save: the line they show.
    repo_rules: BTreeMap<Key, String>,
}

/// A long run that stopped ([`Rail::take_finished_runs`]).
#[derive(Clone, Debug)]
pub struct Finished {
    pub session: Session,
    /// When the run began: its Undo reaches back no further.
    pub started: Millis,
    /// The panel is closed and alerts are on, so it also rings.
    pub alert: bool,
}

/// A run at least this long alerts when it stops ([`Rail::take_finished`]).
pub const LONG_RUN_MS: Millis = 2 * 60 * 1000;
/// A wait at least this long turns the closed strip's count and age to the warning colour.
pub const LATE_MS: Millis = 5 * 60 * 1000;

/// What a click on an ask's Allow does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllowGate {
    /// The ask destroys nothing: the click sends.
    Send,
    /// A destructive command: the click arms, and a second one within [`CONFIRM_S`] sends.
    Arm,
    /// The ask has text the row does not show yet (a cut destructive command, a diff, a diff
    /// that loads): the click unfolds it and sends nothing.
    Review,
    /// A file edit the rail cannot show whole: the click opens the session instead.
    Open,
}

/// What an ask is judged to be, by [`Rail::judge`]. Judging parses the whole command and reads the
/// disk, so a view build or a card snapshot judges each ask once and hands this on. It goes with
/// that build, never into the rail: symlinks and the policy's verdict change, so a press judges anew.
struct Verdict {
    /// What makes it destructive where it runs ([`Ask::danger`]); empty when nothing does.
    danger: Vec<String>,
    gate: AllowGate,
    /// A press on its Allow counts only once every point of the ask has shown in one pane: a
    /// destructive command and a file change. A command that destroys nothing sends unwatched.
    watched: bool,
}

impl Verdict {
    /// Its Allow takes two presses, unfolds first when cut, and offers no Always and no Allow repo.
    fn dangerous(&self) -> bool {
        !self.danger.is_empty()
    }
}

/// How much of an ask's body (its request and its change) has shown in one [`Pane`]'s scroll
/// view, readable: merged spans in points from the body's top, for a body `height` points tall,
/// of the body whose content is `body` ([`Rail::body`]). A new height starts over, since the old
/// spans no longer say which lines showed; another body is another record.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    body: u64,
    height: u32,
    spans: Vec<[u32; 2]>,
    /// What the view shows now and does not count yet: a span counts once it has stayed put,
    /// drawn and uncovered, for a moment.
    showing: Option<Showing>,
}

/// A span a view shows. It counts `at` (Rune clock) and starts over when the body moves in the
/// view; `at` is `None` while the card covers the row. It never counts before `drawn`, when its
/// text has faded in.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Showing {
    span: [u32; 2],
    at: Option<f64>,
    drawn: f64,
}

/// How long a body takes to come to rest once it moved: the motion's spring
/// ([`rune::tok::motion::pair::SETTLE`]).
const SETTLE_MOTION_S: f64 = 0.3;

/// How long after it mounts row `i` of `n` has faded its text in: its [`text_entrance`] delay,
/// then the fade.
fn text_drawn_s(i: usize, n: usize) -> f64 {
    f64::from(TEXT_DELAY_S + Stagger::new(TEXT_STAGGER_S).delay(i, n.max(1))) + SETTLE_MOTION_S
}

impl Seen {
    fn new(body: u64) -> Self {
        Seen { body, height: 0, spans: Vec::new(), showing: None }
    }

    /// The content this record is for ([`Rail::body`]).
    pub fn body(&self) -> u64 {
        self.body
    }

    /// The view shows the body from `top` to `bottom` of `height` at `clock`; it counts once it
    /// has rested there for a moment, and not before `drawn`, when its text has faded in.
    fn show(&mut self, [top, bottom]: [u32; 2], height: u32, clock: f64, drawn: f64) {
        if height != self.height {
            *self = Seen { height, ..Seen::new(self.body) };
        }
        if self.covers([top, bottom], height) {
            // What showed before this, if it still waits, has left the view.
            self.showing = None;
            return;
        }
        self.showing = Some(Showing { span: [top, bottom.min(height)], at: Some((clock + SETTLE_MOTION_S).max(drawn)), drawn });
    }

    /// The card covers what the view shows: it waits until the card lifts.
    fn cover(&mut self) {
        if let Some(showing) = &mut self.showing {
            showing.at = None;
        }
    }

    /// The card lifted at `clock`: what the view shows waits again, and not less than its fade-in.
    fn uncover(&mut self, clock: f64) {
        if let Some(showing) = self.showing.as_mut().filter(|s| s.at.is_none()) {
            showing.at = Some((clock + SETTLE_MOTION_S).max(showing.drawn));
        }
    }

    /// When what the view shows counts, if it stays uncovered.
    fn counts_at(&self) -> Option<f64> {
        self.showing?.at
    }

    /// Counts what the view has shown for its wait by `clock`. True when it counted.
    fn count(&mut self, clock: f64) -> bool {
        if self.counts_at().is_none_or(|at| clock < at) {
            return false;
        }
        let Some(Showing { span: [top, bottom], .. }) = self.showing.take() else { return false };
        if bottom <= top {
            return false;
        }
        self.spans.push([top, bottom]);
        self.spans.sort_unstable();
        let mut merged: Vec<[u32; 2]> = Vec::with_capacity(self.spans.len());
        for [a, b] in self.spans.drain(..) {
            match merged.last_mut() {
                Some(last) if a <= last[1] + 1 => last[1] = last[1].max(b),
                _ => merged.push([a, b]),
            }
        }
        self.spans = merged;
        true
    }

    /// Every point of the body has shown, but for the last one's rounding.
    pub fn whole(&self) -> bool {
        self.height > 0 && self.spans.first().is_some_and(|&[a, b]| a == 0 && b + 1 >= self.height)
    }

    /// The first point of the body that has not shown.
    fn unseen_from(&self) -> u32 {
        match self.spans.first() {
            Some(&[0, b]) => b,
            _ => 0,
        }
    }

    /// Showing `top` to `bottom` of `height` adds nothing.
    fn covers(&self, [top, bottom]: [u32; 2], height: u32) -> bool {
        height == self.height && self.spans.iter().any(|&[a, b]| a <= top && bottom.min(height) <= b)
    }
}

/// Where an ask's body shows in a scroll view: its row in the panel's list, or the answer card.
/// Each lays the body out at its own height, so each keeps its own [`Seen`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pane {
    Row,
    Card,
}

/// The panel's list of rows, the scroll view a row's ask shows in.
const LIST_SCROLL: &str = "session-scroll";

/// How much of what already showed Review keeps in view above what has not, as Page Down does.
const REVIEW_OVERLAP: f32 = 38.0;

/// Reports where the scroll view keyed `view` shows `body` (from `top` to `bottom` points of its
/// `height`, inside the window) each time the body moves in it (a scroll, a new layout), even
/// over what has shown: a move back there ends the wait of what showed before it. Both rects
/// come from the same layout, which is where the body settles, not where its fade or spring
/// draws it now: the rail counts a span only once it has stayed put for its wait
/// ([`Rail::showed`]).
fn watch_seen<S: 'static>(body: El, view: &'static str, report: impl Fn(&mut S, [u32; 2], u32, f64, &mut Tx) + Clone + 'static) -> El {
    body.on_layout_tx(move |_: &mut S, [_, y, _, h]: [f32; 4], tx: &mut Tx| {
        let (report, clock) = (report.clone(), tx.clock());
        tx.read_layout(view, move |s: &mut S, rect, tx| {
            let Some([_, view_y, _, view_h]) = rect else { return };
            let (top, bottom) = (view_y.max(0.0), (view_y + view_h).min(SIZE.1));
            let shown = [(top - y).max(0.0).ceil() as u32, (bottom - y).min(h).max(0.0).floor() as u32];
            let height = h.round() as u32;
            report(s, shown, height, clock, tx);
        });
    })
}

/// The scroll view keyed `view` shows all of the element keyed `body` now, inside the window, as
/// the last layout put them. Layout settles in the frame that draws it, so an ask that fits never
/// shows Review; the rail hears that it showed from [`watch_seen`] before a press can reach it.
fn shows_now(view: &str, body: &str) -> bool {
    let Some([_, view_y, _, view_h]) = rune::memo::layout(view) else { return false };
    let (top, bottom) = (view_y.max(0.0), (view_y + view_h).min(SIZE.1));
    rune::memo::window_layout_with(body, move |[_, y, _, h]| y >= top - 0.5 && y + h <= bottom + 0.5).unwrap_or(false)
}

/// An ask's context as the rail has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loaded {
    Loading,
    Ready(Context),
    /// The tool's record had nothing, or could not be read.
    Nothing,
}

/// Reads `session`'s context for its ask `ask` and hands it back to the rail.
pub type ContextLoader = Arc<dyn Fn(&Session, &str) + Send + Sync>;

/// While the pointer is in the open panel, nothing under it moves. The panel stays where it
/// is, and once the pointer is on a row, the panel moves instead of that row when rows above it
/// come, go or change height. A row that leaves its place while held leaves a blank of its size
/// there, so the next row's buttons do not slide in under the pointer. Out of the panel, it
/// centres again.
#[derive(Clone, Debug, PartialEq)]
struct Hold {
    row: Option<HeldRow>,
}

#[derive(Clone, Debug, PartialEq)]
struct HeldRow {
    id: String,
    /// The row's top in window points, as if the list were not scrolled.
    y: f32,
    h: f32,
    section: Section,
    /// The row after it in its section, where its blank goes when it leaves.
    next: Option<String>,
}

/// How long after an ask's buttons appear or move under the pointer a press on them is ignored.
pub const SETTLE_S: f64 = 0.3;

/// A one-shot effect on a row (`crate::gfx`), from `start` on the Rune clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Flare {
    pub session: String,
    pub kind: FlareKind,
    pub start: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlareKind {
    /// A routine answer went out: an accent ripple across the row from the click, in window points.
    Discharge { at: [f32; 2] },
    /// Deny on a destructive ask: a shockwave across the panel from the click.
    Quench { at: [f32; 2] },
    /// A destructive confirm armed at `armed` ended: its fire cools out.
    Cool { armed: f64 },
}

impl FlareKind {
    fn seconds(self) -> f64 {
        match self {
            FlareKind::Discharge { .. } => crate::gfx::RIPPLE_S,
            FlareKind::Quench { .. } => crate::gfx::SHOCK_S,
            FlareKind::Cool { .. } => crate::gfx::COOL_S,
        }
    }
}

/// An answered ask's glyph turning into dots on its row, from `start` on the Rune clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Dissolve {
    /// The session id of the row.
    pub session: String,
    glyph: &'static Glyph,
    pub start: f64,
}

/// How long a dissolve runs: its last dot fades out by then.
pub const DISSOLVE_S: f64 = 0.56;

pub type Replier = Arc<dyn Fn(&Outgoing) + Send + Sync>;
/// Rolls `key`'s session back to [`Changes::checkpoint`].
pub type Undoer = Arc<dyn Fn(&Key, &Changes) + Send + Sync>;

/// What a session changed since the first checkpoint ward took for it in this run, which its
/// row's Undo restores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// `+142 -38 · 4f`.
    pub stat: String,
    /// The checkpoint's id, for `ward undo <id>`.
    pub checkpoint: String,
}
/// Allows the command (the text, as its row showed it) in `key`'s repo from now on.
pub type RepoAllower = Arc<dyn Fn(&Key, &str) + Send + Sync>;
/// `Some` shows the composer at the slot and gives it the keyboard; `None` hides it, which gives
/// the keyboard back.
pub type ComposerLink = Arc<dyn Fn(Option<Open>) + Send + Sync>;
/// What the composer hands back to the rail: what Enter built, or `None` for a close.
pub type Done = Arc<dyn Fn(&DraftTarget, Option<Outgoing>) + Send + Sync>;
/// A press on the composer's Steer now (`true`) or Queue for later, for the rail ([`Rail::choose`]).
pub type Chooser = Arc<dyn Fn(bool) + Send + Sync>;

/// One ask's answer from the rail: Allow once on a destructive command takes two clicks within
/// [`CONFIRM_S`], the rest one.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplyStep {
    /// `answer` (Allow or AllowAlways) was clicked once on the ask whose content is `body`
    /// ([`Rail::body`]). A second click on the same button before `until` (seconds on the Rune
    /// clock) sends it, while the ask still has that content.
    Confirm { until: f64, answer: Answer, body: u64 },
    /// Sent; the row clears when OpenCode reports the reply. Clicks do nothing meanwhile.
    Sending(Answer),
    /// The send failed, with the reason to show on the row. The buttons work again.
    Failed(String),
}

/// A message sent to a session from the rail.
#[derive(Clone, Debug, PartialEq)]
pub enum PromptStep {
    Sending,
    /// OpenCode took it; the row says "Sent" until `until` (Rune clock).
    Sent { until: f64 },
    Failed(String),
}

/// What a text box answers, and so what Enter sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftTarget {
    /// A message to the session, delivered as `delivery` says if it is busy.
    Prompt { to: PromptTo, delivery: Delivery },
    /// A deny reason for this permission request.
    Reason { to: Reply },
    /// A typed answer to this form.
    Text { to: Reply },
}

impl DraftTarget {
    /// A message to `to` that waits its turn: how every message box opens.
    pub fn message(to: PromptTo) -> Self {
        DraftTarget::Prompt { to, delivery: Delivery::Queue }
    }

    /// The same box: a message box stays itself when Steer now or Queue for later is picked.
    pub fn same_box(&self, other: &DraftTarget) -> bool {
        match (self, other) {
            (DraftTarget::Prompt { to: a, .. }, DraftTarget::Prompt { to: b, .. }) => a == b,
            _ => self == other,
        }
    }

    /// What Enter sends with `text`. Blank text sends nothing.
    pub fn outgoing(&self, text: &str) -> Option<Outgoing> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let text = text.to_owned();
        Some(match self {
            DraftTarget::Prompt { to, delivery } => Outgoing::Prompt { to: to.clone(), text, delivery: delivery.clone() },
            DraftTarget::Reason { to } => Outgoing::Answer { to: to.clone(), answer: Answer::Deny { reason: Some(text) } },
            DraftTarget::Text { to } => Outgoing::Answer { to: to.clone(), answer: Answer::Text(text) },
        })
    }

    /// The box's placeholder; `choice`: it offers Steer now and Queue for later.
    fn placeholder(&self, choice: bool) -> &'static str {
        match self {
            DraftTarget::Prompt { delivery: Delivery::Steer { .. }, .. } => say::PLACEHOLDER_STEER,
            DraftTarget::Prompt { .. } if choice => say::PLACEHOLDER_QUEUE,
            // T3 Code queues a message to a busy thread as its next turn.
            DraftTarget::Prompt { to: PromptTo::T3 { .. }, .. } => say::PLACEHOLDER_THREAD,
            DraftTarget::Prompt { .. } => say::PLACEHOLDER_SESSION,
            DraftTarget::Reason { .. } => "Tell it what to do instead",
            DraftTarget::Text { .. } => "Type your answer",
        }
    }
}

/// The composer's orders from the rail: the box for `target`, drawn at `slot`, with Steer now
/// and Queue for later over it when `choice`.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    pub target: DraftTarget,
    pub slot: [f32; 4],
    pub choice: bool,
}

/// How long an armed Allow waits for its second click.
pub const CONFIRM_S: f64 = 3.0;
/// How long a row says why its session did not open.
pub const JUMP_ERROR_S: f64 = 4.0;
/// How long a row says "Sent" after its message went out.
pub const SENT_S: f64 = 1.6;

impl Rail {
    pub fn new(opener: fn(&Jump, &str)) -> Self {
        Self {
            board: Board::default(),
            now: 0,
            open: false,
            hovered: false,
            left: false,
            layout: LayoutMode::EdgeRail,
            home: std::env::var("HOME").unwrap_or_default(),
            reduce_motion: false,
            opener,
            replier: Arc::new(|_| {}),
            can_send: crate::feeds::can_send,
            alert: true,
            seen_asks: BTreeSet::new(),
            composer: None,
            replies: BTreeMap::new(),
            draft: None,
            prompts: BTreeMap::new(),
            notes: BTreeMap::new(),
            slot: None,
            rows_y: 0.0,
            slot_in_list: 0.0,
            slot_scroll: 0.0,
            list_view: None,
            next_out: false,
            row_tops: BTreeMap::new(),
            preview: TextEdit::default(),
            waits: WaitLog::default(),
            sent: BTreeMap::new(),
            dissolves: Vec::new(),
            flares: Vec::new(),
            burning: BTreeMap::new(),
            held: BTreeMap::new(),
            hold: None,
            arrived: BTreeMap::new(),
            context_loader: Arc::new(|_, _| {}),
            contexts: BTreeMap::new(),
            unfolded: BTreeSet::new(),
            jump_errors: BTreeMap::new(),
            feeds_seen: BTreeSet::new(),
            feeds_down: BTreeSet::new(),
            answering: None,
            seen: BTreeMap::new(),
            reviewed: BTreeSet::new(),
            drawn: BTreeMap::new(),
            card_link: None,
            card_shown: None,
            running: BTreeMap::new(),
            diff_stats: BTreeMap::new(),
            undoer: Arc::new(|_, _| {}),
            undo_armed: BTreeMap::new(),
            undone: BTreeMap::new(),
            repo_allower: Arc::new(|_, _| {}),
            repo_rules: BTreeMap::new(),
        }
    }

    /// Puts a fresh demo ask on the rail and opens the panel on it, as a tray click does.
    pub fn show_demo(&mut self, now: Millis) {
        ward_core::demo::show(&mut self.board, now);
        self.open = true;
    }

    /// The long runs that stopped since the last call, while the panel is closed and alerts are
    /// on: each session that worked at least [`LONG_RUN_MS`] on a live feed and is now idle or
    /// done. A failed run, a removed session, and one whose feed went down meanwhile (its end
    /// came at a time the rail never saw) do not count.
    pub fn take_finished(&mut self) -> Vec<Session> {
        self.take_finished_runs().into_iter().filter(|f| f.alert).map(|f| f.session).collect()
    }

    /// The long runs that stopped since the last call, each with when it began (how far back
    /// its Undo may reach), whether or not the panel is open or alerts are on: each one's row
    /// offers Undo. `alert` says whether it also rings ([`Rail::take_finished`]).
    pub fn take_finished_runs(&mut self) -> Vec<Finished> {
        let mut finished = Vec::new();
        for (key, started) in std::mem::take(&mut self.running) {
            // What the run before offered: its Undo would take this run back too.
            self.diff_stats.remove(&key);
            self.undo_armed.remove(&key);
            self.undone.remove(&key);
            if let Some(s) = self.board.get(&key)
                && !s.stale
                && matches!(s.base, Base::Idle | Base::Done)
                && s.since.saturating_sub(started) >= LONG_RUN_MS
            {
                finished.push(Finished { session: s.clone(), started, alert: !self.open && self.alert });
            }
        }
        self.running = self.board.rows(self.now).into_iter().filter(|s| !s.stale && s.base == Base::Running && s.key.tool != Tool::Demo).map(|s| (s.key.clone(), s.since)).collect();
        finished
    }

    /// Opens `key`'s session, as a click on its row does: a click on its finished-run alert.
    pub fn open_session(&self, key: &Key) {
        if let Some(s) = self.board.get(key) {
            (self.opener)(&self.board.jump(s), &s.title);
        }
    }

    /// Where an answer to `key`'s row goes: its top ask has a reply target, the rail has a sender
    /// for its tool, and its feed is live. `None` for Rex asks, forms the rail cannot answer,
    /// tools with no sender yet, and stale rows.
    pub fn answerable(&self, key: &Key) -> Option<&Reply> {
        self.board.get(key).filter(|s| !s.stale)?.top_ask()?.reply.as_ref().filter(|r| (self.can_send)(r.route.tool()))
    }

    /// The reply target of the live ask `request`, on whichever row shows it.
    fn reply_for(&self, request: &str) -> Option<Reply> {
        let s = self.board.rows(self.now).into_iter().find(|s| s.top_ask().is_some_and(|a| a.id == request))?;
        self.answerable(&s.key).cloned()
    }

    /// Where a message typed under `s` goes: its tool takes one, the rail has a sender for it,
    /// and its feed is live.
    fn messageable<'a>(&self, s: &'a Session) -> Option<&'a PromptTo> {
        s.prompt.as_ref().filter(|p| !s.stale && (self.can_send)(p.tool()))
    }

    /// The asks to alert for, while the panel is closed and alerts are on, as `title: request`:
    /// each new one that arrived live since the last call, and each new one a feed's resync found
    /// right after a reconnect. A feed's first sync (the rail's startup) is quiet, an ask seen
    /// before a feed went down is not new after it, and one that arrived while the panel was open
    /// never alerts later.
    pub fn take_alerts(&mut self) -> Vec<String> {
        let mut back = BTreeSet::new();
        for tool in Tool::ALL {
            match self.board.health(tool) {
                ward_core::Health::Live { .. } => {
                    if self.feeds_down.remove(&tool) {
                        back.insert(tool);
                    }
                    self.feeds_seen.insert(tool);
                }
                ward_core::Health::Down { .. } if self.feeds_seen.contains(&tool) => {
                    self.feeds_down.insert(tool);
                }
                _ => {}
            }
        }
        let mut fresh = Vec::new();
        let mut now = BTreeSet::new();
        for s in self.board.rows(self.now) {
            for ask in &s.asks {
                if !s.stale && !self.seen_asks.contains(&ask.id) && (ask.live || back.contains(&s.key.tool)) {
                    fresh.push(format!("{}: {}", s.title, ask.summary));
                }
                now.insert(ask.id.clone());
            }
        }
        self.seen_asks = now;
        if self.open || !self.alert { Vec::new() } else { fresh }
    }

    fn sending(&self, reply: &Reply) -> bool {
        matches!(self.replies.get(reply.request()), Some(ReplyStep::Sending(_)))
    }

    /// A click on Allow once at `at` (window points). See [`Rail::press_confirm`].
    pub fn press_allow(&mut self, key: &Key, clock: f64, at: Option<[f32; 2]>) -> Option<f64> {
        self.press_confirm(key, Answer::Allow, clock, at)
    }

    /// A click on Always, which only a permission with patterns to save and a command that
    /// destroys nothing offers. See [`Rail::press_confirm`].
    pub fn press_always(&mut self, key: &Key, clock: f64, at: Option<[f32; 2]>) -> Option<f64> {
        let verdict = self.judge(self.board.get(key)?);
        if self.always(key, &verdict).is_empty() {
            return None;
        }
        self.press_confirm(key, Answer::AllowAlways, clock, at)
    }

    /// The patterns an Always on `key`'s row would save: none on a destructive command, so a
    /// standing rule never covers one.
    fn always(&self, key: &Key, verdict: &Verdict) -> &[String] {
        match self.answerable(key) {
            Some(Reply { shape: Shape::Permission { always }, .. }) if !verdict.dangerous() && verdict.gate != AllowGate::Open => always,
            _ => &[],
        }
    }

    /// A click on an allow button. On an ask that destroys nothing it sends `answer` at once and
    /// discharges a ripple from the click. On a destructive command the first click arms a
    /// confirm and returns its deadline, for a wake; a second one before the deadline sends.
    fn press_confirm(&mut self, key: &Key, answer: Answer, clock: f64, at: Option<[f32; 2]>) -> Option<f64> {
        let reply = self.answerable(key).filter(|r| matches!(r.shape, Shape::Permission { .. }))?.clone();
        if !self.settled(&reply, clock) {
            return None;
        }
        let s = self.board.get(key)?;
        let (body, Verdict { gate, watched, .. }) = (self.body(s)?, self.judge(s));
        // Nothing is allowed unseen: a cut destructive command or a file change opens first, a
        // file change the row cannot show whole opens the session instead, and either waits
        // until a pane has shown every point of the ask as it is now.
        match gate {
            AllowGate::Review => {
                self.unfolded.insert(reply.request().to_owned());
                return None;
            }
            AllowGate::Open => {
                (self.opener)(&self.board.jump(s), &s.title);
                return None;
            }
            _ if watched && !self.seen_whole(reply.request(), body) => return None,
            AllowGate::Send | AllowGate::Arm => {}
        }
        match (gate, self.replies.get(reply.request())) {
            (_, Some(ReplyStep::Sending(_))) => None,
            (AllowGate::Arm, Some(ReplyStep::Confirm { until, answer: armed, body: on })) if clock < *until && *armed == answer && *on == body => {
                self.answer(reply, answer);
                None
            }
            (AllowGate::Arm, _) => {
                let until = clock + CONFIRM_S;
                self.replies.insert(reply.request().to_owned(), ReplyStep::Confirm { until, answer, body });
                Some(until)
            }
            _ => {
                self.flare(key, at.map(|at| FlareKind::Discharge { at }), clock);
                self.answer(reply, answer);
                None
            }
        }
    }

    /// A press on Allow repo at `at`: where Allow would send at once, it hands the command to
    /// [`Rail::repo_allower`] and allows the ask, with a ripple. Only an ask [`Rail::repo_rule`]
    /// names a rule for offers it.
    pub fn press_allow_repo(&mut self, key: &Key, clock: f64, at: Option<[f32; 2]>) {
        let Some(s) = self.board.get(key) else { return };
        let verdict = self.judge(s);
        if self.repo_rule(s, &verdict).is_none() {
            return;
        }
        let (Some(summary), Some(body)) = (s.top_ask().map(|a| a.summary.clone()), self.body(s)) else { return };
        let Some(reply) = self.answerable(key).cloned().filter(|r| self.settled(r, clock)) else { return };
        if verdict.watched && !self.seen_whole(reply.request(), body) {
            return;
        }
        (self.repo_allower)(key, &summary);
        self.flare(key, at.map(|at| FlareKind::Discharge { at }), clock);
        self.answer(reply, Answer::Allow);
    }

    /// The rule Allow repo saves for `s`'s ask, when it offers Allow repo: a shell command a
    /// Claude Code or Codex hook holds (the asks ward's `PreToolUse` policy decides, so the
    /// rule takes effect; an `allow_commands` rule never covers a file edit), as a permission
    /// whose Allow sends at once, with no answer on its way. A destructive command arms, so it
    /// never offers one.
    fn repo_rule(&self, s: &Session, verdict: &Verdict) -> Option<String> {
        let ask = s.top_ask().filter(|a| held_by_hook(a))?;
        let command = ask.summary.strip_prefix("shell: ")?;
        let reply = self.answerable(&s.key).filter(|r| matches!(r.shape, Shape::Permission { .. }))?;
        if verdict.gate != AllowGate::Send || self.sending(reply) {
            return None;
        }
        // The verdict covers `command`; a rule that reads otherwise is judged on its own.
        ward_cli::policy_eval::repo_allow_rule_judged(command, |rule| rule != command && ward_core::risk::destructive(rule)).ok()
    }

    /// How saving `key`'s Allow repo rule went: `Ok` with the rule saved, `Err` with why not. The
    /// row says so until its next run's changes come in.
    pub fn repo_saved(&mut self, key: &Key, saved: Result<String, String>) {
        self.repo_rules.insert(key.clone(), say::repo_saved(&saved));
    }

    /// A press on a finished row's Undo. The first arms it and returns until when, for a wake;
    /// a second before then hands the row and its checkpoint to [`Rail::undoer`] and drops the
    /// stat, so the row offers no second Undo and says it is undoing.
    pub fn press_undo(&mut self, key: &Key, clock: f64) -> Option<f64> {
        let changes = self.diff_stats.get(key)?.clone();
        match self.undo_armed.remove(key) {
            Some(until) if clock < until => {
                self.diff_stats.remove(key);
                self.undone.insert(key.clone(), (say::UNDOING.to_owned(), say::undo_help(&changes.stat)));
                (self.undoer)(key, &changes);
                None
            }
            _ => {
                let until = clock + CONFIRM_S;
                self.undo_armed.insert(key.clone(), until);
                Some(until)
            }
        }
    }

    /// How `key`'s undo ended: `Ok` with the safety checkpoint it took of the state it replaced
    /// (`None` when that state was already saved), shown so `ward undo <id>` can undo the undo;
    /// `Err` with why it failed.
    pub fn undo_finished(&mut self, key: &Key, result: Result<Option<String>, String>) {
        let shown = match result {
            Ok(Some(safety)) => (say::undone(Some(&safety)), say::undone_help(Some(&safety))),
            Ok(None) => (say::undone(None), say::undone_help(None)),
            Err(why) => (say::undo_failed(&why), why),
        };
        self.undone.insert(key.clone(), shown);
    }

    /// A finished run's changes for `key`, from its checkpoint: a new run's replace what an
    /// earlier undo said.
    pub fn set_changes(&mut self, key: Key, changes: Option<Changes>) {
        self.undone.remove(&key);
        self.repo_rules.remove(&key);
        match changes {
            Some(c) => self.diff_stats.insert(key, c),
            None => self.diff_stats.remove(&key),
        };
    }

    /// Arms `answer` on `request` as a first click on a destructive command's Allow does, until
    /// `until`: a preview's armed face. An ask whose Allow sends at once never arms.
    pub fn arm(&mut self, request: &str, answer: Answer, until: f64) {
        if let Some(s) = self.asking(request).filter(|s| self.allow_gate(s) == AllowGate::Arm)
            && let Some(body) = self.body(s)
        {
            self.replies.insert(request.to_owned(), ReplyStep::Confirm { until, answer, body });
        }
    }

    /// A click on Deny at `at` rejects at once, with no reason. On a destructive command it
    /// quenches with a shockwave from the click.
    pub fn press_deny(&mut self, key: &Key, clock: f64, at: Option<[f32; 2]>) {
        if let Some(reply) = self.answerable(key).filter(|r| matches!(r.shape, Shape::Permission { .. })).cloned()
            && !self.sending(&reply)
            && self.settled(&reply, clock)
        {
            self.deny(reply, None, clock, at);
        }
    }

    /// Sends a deny with `reason`. On a destructive command it quenches with a shockwave from
    /// `at`, and an armed allow keeps its armed face until the ask clears.
    fn deny(&mut self, reply: Reply, reason: Option<String>, clock: f64, at: Option<[f32; 2]>) {
        let key = reply.route.key();
        if self.destructive(&key) {
            self.flare(&key, at.map(|at| FlareKind::Quench { at }), clock);
        }
        if let Some(ReplyStep::Confirm { answer, .. }) = self.replies.get(reply.request()) {
            self.held.insert(reply.request().to_owned(), answer.clone());
        }
        self.answer(reply, Answer::Deny { reason });
    }

    /// A click on one of a question's options at `at` sends it at once, with a ripple.
    pub fn press_choice(&mut self, key: &Key, value: &str, clock: f64, at: Option<[f32; 2]>) {
        if let Some(reply) = self.answerable(key).filter(|r| matches!(r.shape, Shape::Question { .. })).cloned()
            && !self.sending(&reply)
            && self.settled(&reply, clock)
        {
            self.flare(key, at.map(|at| FlareKind::Discharge { at }), clock);
            self.answer(reply, Answer::Choose(value.to_owned()));
        }
    }

    /// `reply`'s buttons have stayed where they are for [`SETTLE_S`].
    fn settled(&self, reply: &Reply, clock: f64) -> bool {
        self.arrived.get(reply.request()).is_none_or(|at| clock - at >= SETTLE_S)
    }

    /// The pointer came onto the open panel, or left it.
    fn hold_panel(&mut self, inside: bool) {
        if inside {
            self.hold.get_or_insert(Hold { row: None });
        } else {
            self.hold = None;
            let rows = self.board.rows(self.now);
            self.arrived.retain(|request, _| rows.iter().any(|s| s.asks.iter().any(|a| a.id == *request)));
        }
    }

    /// A press unfolded the ask under the pointer, at once ([`Tx::instant`]), so the list never
    /// sweeps it past the view on the way, and it lets go of the held row: the row grew by the
    /// user's own press, and the panel keeps on screen as it grows, so the ask's buttons stay
    /// in reach. Buttons that move wait out [`SETTLE_S`] as ever.
    fn unfolded_by_press(&mut self, reveal: String, tx: &mut Tx) {
        if let Some(hold) = &mut self.hold {
            hold.row = None;
        }
        tx.instant();
        tx.scroll_into_view(reveal);
    }

    /// The pointer moved over `key`'s row, drawn `h` tall with its top at `top` (window points).
    /// It becomes the held row; only a move of the pointer itself changes which row that is, so
    /// a row that the panel moves under a still pointer never takes over. False when nothing
    /// changed.
    fn hold_row(&mut self, key: &Key, top: f32, h: f32) -> bool {
        if self.hold.as_ref().and_then(|h| h.row.as_ref()).is_some_and(|row| row.id == key.id) {
            return false;
        }
        let rows = self.board.rows(self.now);
        let Some(section) = rows.iter().find(|s| s.key == *key).and_then(|s| Section::of(s.state())) else { return false };
        let next = rows.iter().filter(|s| Section::of(s.state()) == Some(section)).skip_while(|s| s.key != *key).nth(1).map(|s| s.key.id.clone());
        // Held where it would be with the list scrolled to its top, as layout reads give it.
        let scroll = self.list_view.map_or(0.0, |v| v[1] - self.rows_y);
        self.hold = Some(Hold { row: Some(HeldRow { id: key.id.clone(), y: top + scroll, h, section, next }) });
        true
    }

    /// `key`'s top ask is destructive ([`Rail::dangerous`]).
    fn destructive(&self, key: &Key) -> bool {
        self.board.get(key).and_then(Session::top_ask).is_some_and(|a| self.dangerous(a))
    }

    /// `ask` destroys work or the policy judged it Red Zone where it runs ([`Ask::danger`]): its
    /// Allow takes two presses, unfolds first when cut, and offers no Always and no Allow repo.
    fn dangerous(&self, ask: &Ask) -> bool {
        !ask.danger(&self.board).is_empty()
    }

    /// Starts `kind` on `key`'s row. A click with no pointer (an accessibility action) has no
    /// point to start from, so it starts nothing.
    fn flare(&mut self, key: &Key, kind: Option<FlareKind>, clock: f64) {
        if let Some(kind) = kind {
            self.flares.push(Flare { session: key.id.clone(), kind, start: clock });
        }
    }

    /// The armed destructive asks now: request id to (session id, armed at).
    fn armed_destructive(&self) -> BTreeMap<String, (String, f64)> {
        let mut out = BTreeMap::new();
        for s in self.board.rows(self.now) {
            // Every frame asks: only an armed ask is worth judging.
            if let Some(ask) = s.top_ask()
                && let Some(reply) = &ask.reply
                && let Some(ReplyStep::Confirm { until, .. }) = self.replies.get(reply.request())
                && self.dangerous(ask)
            {
                out.insert(reply.request().to_owned(), (s.key.id.clone(), until - CONFIRM_S));
            }
        }
        out
    }

    /// Sends `answer`, unless an answer to the same ask is already on its way.
    fn answer(&mut self, to: Reply, answer: Answer) {
        if self.sending(&to) {
            return;
        }
        self.replies.insert(to.request().to_owned(), ReplyStep::Sending(answer.clone()));
        let glyph = match &to.shape {
            Shape::Permission { .. } => &APPROVAL,
            Shape::Question { .. } => &QUESTION,
        };
        let key = to.route.key();
        let ask = self.board.get(&key).and_then(|s| s.asks.iter().find(|a| a.id == to.request())).cloned();
        self.sent.insert(to.request().to_owned(), (key, glyph, ask));
        // The demo's answer goes to no tool: the rail settles it on its own board.
        if let ward_core::Route::Demo { ask } = &to.route {
            ward_core::demo::answer(&mut self.board, ask, &answer, self.now);
            return;
        }
        (self.replier)(&Outgoing::Answer { to, answer });
    }

    /// A click on a button that opens a text box. A reason or typed answer to an ask waits out
    /// [`SETTLE_S`] like a direct reply: a press aimed at the ask that was there before does nothing.
    pub fn press_draft(&mut self, target: DraftTarget, clock: f64) {
        if let DraftTarget::Reason { to } | DraftTarget::Text { to } = &target
            && !self.settled(to, clock)
        {
            return;
        }
        self.open_draft(target);
    }

    /// Opens a text box for `target`. The box that is already open for it closes instead, so
    /// its button toggles. The composer shows once layout has placed the box's slot.
    pub fn open_draft(&mut self, target: DraftTarget) {
        if self.draft.as_ref().is_some_and(|d| d.same_box(&target)) {
            self.close_draft();
            return;
        }
        self.close_card();
        self.notes.clear();
        if let DraftTarget::Prompt { to, .. } = &target
            && matches!(self.prompts.get(&to.key().id), Some(PromptStep::Failed(_)))
        {
            self.prompts.remove(&to.key().id);
        }
        self.draft = Some(target);
        self.slot = None;
        self.preview = TextEdit::default();
        self.preview.focused = true;
    }

    /// Closes the text box, hides the composer (which gives the keyboard back), and closes the
    /// panel if the pointer left it.
    pub fn close_draft(&mut self) {
        if self.draft.take().is_some() {
            self.notes.clear();
            self.slot = None;
            if let Some(composer) = &self.composer {
                composer(None);
            }
            self.open = self.hovered;
        }
    }

    /// Rows on the board whose title line sits under the list's view, as layout last placed
    /// them.
    fn below_fold(&self) -> usize {
        self.board.rows(self.now).iter().filter(|s| self.row_tops.get(&s.key.id).is_some_and(|top| self.under_fold(*top))).count()
    }

    /// The title line of a row with its top at `top` sits under the list's view.
    fn under_fold(&self, top: f32) -> bool {
        self.list_view.is_some_and(|[_, view_y, _, view_h]| top + ROW_TITLE.1 > view_y + view_h)
    }

    /// The composer is done with `target`'s box at `clock`: sends what Enter built, then closes
    /// the box. A deny reason goes out as a Deny click does, shockwave included, from the box.
    /// A late word about a box that is no longer open changes nothing. A steer goes only into the
    /// run it was aimed at ([`Rail::steer_gate`]); otherwise nothing is sent, the row says why and
    /// the box stays open with its text.
    pub fn finish(&mut self, target: &DraftTarget, out: Option<Outgoing>, clock: f64) {
        if !self.draft.as_ref().is_some_and(|d| d.same_box(target)) {
            return;
        }
        match out {
            Some(Outgoing::Answer { to, answer: Answer::Deny { reason } }) => {
                let at = self.slot.map(|[x, y, w, h]| [x + w / 2.0, y + h / 2.0]);
                self.deny(to, reason, clock, at);
            }
            Some(Outgoing::Answer { to, answer }) => self.answer(to, answer),
            Some(Outgoing::Prompt { to, text, delivery }) => {
                // An Enter built before the composer heard of the user's last choice sends
                // nothing: the box stays open on the choice the rail shows.
                if !matches!(&self.draft, Some(DraftTarget::Prompt { delivery: d, .. }) if *d == delivery) {
                    return;
                }
                if let Err(note) = self.steer_gate(&to, &delivery) {
                    self.notes.insert(to.key().id, note);
                    return;
                }
                self.notes.remove(&to.key().id);
                self.prompts.insert(to.key().id, PromptStep::Sending);
                (self.replier)(&Outgoing::Prompt { to, text, delivery });
            }
            None => {}
        }
        self.close_draft();
    }

    /// A steer goes only while `to`'s session still works in the run that was active when Steer
    /// now was pressed. It never falls back to a queue: the user picks again.
    fn steer_gate(&self, to: &PromptTo, delivery: &Delivery) -> Result<(), &'static str> {
        let Delivery::Steer { run } = delivery else { return Ok(()) };
        match self.board.get(&to.key()) {
            Some(s) if s.state() == State::Running && s.run.as_deref() == Some(run.as_str()) => Ok(()),
            _ => Err(say::NOTE_STEER_STALE),
        }
    }

    /// The run a message to `to` would steer: its session works in one (a T3 Code thread).
    fn steerable(&self, to: &PromptTo) -> Option<String> {
        let s = self.board.get(&to.key()).filter(|s| s.key.tool == Tool::T3 && s.state() == State::Running)?;
        self.messageable(s)?;
        s.run.clone()
    }

    /// `target`'s box offers Steer now and Queue for later: its thread works in a run, or the user
    /// already chose to steer one (so Queue for later stays there to pick after it ends).
    fn offers_choice(&self, target: &DraftTarget) -> bool {
        match target {
            DraftTarget::Prompt { delivery: Delivery::Steer { .. }, .. } => true,
            DraftTarget::Prompt { to, .. } => self.steerable(to).is_some(),
            _ => false,
        }
    }

    /// A press on Steer now (`steer`) or Queue for later over the open message box. Steer now
    /// takes the run that works now; with none, the row says so and the box stays as it was.
    /// The text stays.
    pub fn choose(&mut self, steer: bool) {
        let Some(DraftTarget::Prompt { to, .. }) = self.draft.clone() else { return };
        let id = to.key().id;
        let delivery = if steer {
            match self.steerable(&to) {
                Some(run) => Delivery::Steer { run },
                None => {
                    self.notes.insert(id, say::NOTE_STEER_STALE);
                    return;
                }
            }
        } else {
            Delivery::Queue
        };
        self.notes.remove(&id);
        let target = DraftTarget::Prompt { to, delivery };
        self.draft = Some(target.clone());
        // The press took the caret from the box: it goes back, for typing on and Enter.
        self.preview.focused = true;
        if let (Some(composer), Some(slot)) = (&self.composer, self.slot) {
            composer(Some(Open { choice: self.offers_choice(&target), target, slot }));
        }
    }

    /// Layout placed the draft's slot at `rect`. Inside the list's view the box shows there, and
    /// follows it when a row above changes. A scroll, which moves the slot with the content
    /// around it, closes the box rather than leave it floating; so does a shown slot pushed out
    /// of the view. A new slot below the view scrolls into it first.
    fn slot_laid_out(&mut self, rect: [f32; 4], tx: &mut Tx) {
        let Some(target) = &self.draft else { return };
        if self.slot == Some(rect) {
            return;
        }
        // Rune reports the list's view and content before the slot inside them, so both are this
        // frame's. A scroll moves the content inside the view and the slot with it. The panel is
        // centered on the screen edge, so a change in its height moves the view and the content
        // together, which is no scroll.
        let in_list = rect[1] - self.rows_y;
        let scroll = self.list_view.map_or(0.0, |v| v[1]) - self.rows_y;
        let scrolled = self.slot.is_some() && (in_list - self.slot_in_list).abs() <= 0.5 && (scroll - self.slot_scroll).abs() > 0.5;
        let inside = self.list_view.is_none_or(|v| rect[1] >= v[1] - 0.5 && rect[1] + rect[3] <= v[1] + v[3] + 0.5);
        if self.slot.is_none() && !inside {
            tx.scroll_into_view("draft-slot");
            return;
        }
        if scrolled || !inside {
            self.close_draft();
            return;
        }
        self.slot = Some(rect);
        self.slot_in_list = in_list;
        self.slot_scroll = scroll;
        if let Some(composer) = &self.composer {
            composer(Some(Open { target: target.clone(), slot: rect, choice: self.offers_choice(target) }));
        }
    }

    /// Enter in the preview's inline box.
    fn submit_preview(&mut self, tx: &mut Tx) {
        if let Some(target) = self.draft.clone()
            && let Some(out) = target.outgoing(&self.preview.text)
        {
            self.finish(&target, Some(out), tx.clock());
        }
    }

    /// The result of a send. A failed answer shows its reason on the row; an answer that went
    /// through clears when OpenCode reports it. A message says "Sent" until the time returned,
    /// for a wake.
    pub fn sent(&mut self, out: &Outgoing, result: Result<(), String>, clock: f64) -> Option<f64> {
        match (out, result) {
            (Outgoing::Answer { to, .. }, Err(message)) => self.reply_failed(to.request(), message),
            (Outgoing::Answer { .. }, Ok(())) => {}
            (Outgoing::Prompt { to, .. }, result) => {
                let step = match result {
                    Ok(()) => PromptStep::Sent { until: clock + SENT_S },
                    Err(message) => PromptStep::Failed(message),
                };
                let until = match step {
                    PromptStep::Sent { until } => Some(until),
                    _ => None,
                };
                self.prompts.insert(to.key().id, step);
                return until;
            }
        }
        None
    }

    /// The pointer left `key`'s row: an armed Allow goes back to its first step, unless the
    /// ask's deny reason is open, where the pointer went to type it.
    pub fn leave_row(&mut self, key: &Key) {
        if let Some(request) = self.answerable(key).map(|r| r.request().to_owned())
            && matches!(self.replies.get(&request), Some(ReplyStep::Confirm { .. }))
            && !self.typing_reason(&request)
        {
            self.replies.remove(&request);
        }
    }

    /// The open text box is the deny reason for `request`.
    fn typing_reason(&self, request: &str) -> bool {
        matches!(&self.draft, Some(DraftTarget::Reason { to }) if to.request() == request)
    }

    /// A click on a row whose session `jump` opens failed at `clock` with `message`: each row
    /// that opens there says so until the time returned, for a wake.
    pub fn jump_failed(&mut self, jump: &Jump, message: String, clock: f64) -> f64 {
        let until = clock + JUMP_ERROR_S;
        for s in self.board.rows(self.now) {
            if self.board.jump(s) == *jump {
                self.jump_errors.insert(s.key.id.clone(), (message.clone(), until));
            }
        }
        until
    }

    /// A send for `request` failed; the row says why and its buttons work again.
    pub fn reply_failed(&mut self, request: &str, message: String) {
        if let Some(step @ ReplyStep::Sending(_)) = self.replies.get_mut(request) {
            *step = ReplyStep::Failed(message);
            self.held.remove(request);
        }
    }

    /// Ends confirms whose time ran out and "Sent" notes past their time, and forgets asks,
    /// messages and a draft whose row is gone. True when something changed.
    pub fn expire_replies(&mut self, clock: f64) -> bool {
        let (jump_errors, undos) = (self.jump_errors.len(), self.undo_armed.len());
        self.jump_errors.retain(|_, (_, until)| clock < *until);
        self.undo_armed.retain(|_, until| clock < *until);
        let notes = jump_errors != self.jump_errors.len() || undos != self.undo_armed.len();
        if self.replies.is_empty() && self.prompts.is_empty() && self.draft.is_none() {
            return notes;
        }
        let rows = self.board.rows(self.now);
        let asks: BTreeSet<String> = rows.iter().filter_map(|s| s.top_ask()).map(|a| a.id.clone()).collect();
        let live: BTreeSet<String> = rows.iter().filter(|s| self.messageable(s).is_some()).map(|s| s.key.id.clone()).collect();
        let before = (self.replies.len(), self.prompts.len());
        // An answer from the rail went through: its glyph dissolves on its row, and a deny is
        // noted there with the reason the rail sent.
        for (request, step) in &self.replies {
            if let ReplyStep::Sending(answer) = step
                && !asks.contains(request)
                && let Some((key, glyph, ask)) = self.sent.get(request)
            {
                self.dissolves.push(Dissolve { session: key.id.clone(), glyph, start: clock });
                if let (Answer::Deny { reason }, Some(ask)) = (answer, ask)
                    && let Some(s) = self.board.get_mut(key)
                {
                    s.denied = Some(ward_core::Denied { reason: reason.clone(), ..ward_core::Denied::of(ask) });
                }
            }
        }
        // A confirm waits past its time while its ask's deny reason is open: the fire keeps
        // burning while the user types why.
        let reason = match &self.draft {
            Some(DraftTarget::Reason { to }) => Some(to.request().to_owned()),
            _ => None,
        };
        self.replies.retain(|request, step| {
            asks.contains(request) && !matches!(step, ReplyStep::Confirm { until, .. } if clock >= *until && reason.as_deref() != Some(request.as_str()))
        });
        self.prompts.retain(|session, step| live.contains(session) && !matches!(step, PromptStep::Sent { until } if clock >= *until));
        let draft_gone = self.draft.as_ref().is_some_and(|d| match d {
            DraftTarget::Prompt { to, .. } => !live.contains(&to.key().id),
            DraftTarget::Reason { to } | DraftTarget::Text { to } => !asks.contains(to.request()) || self.reply_for(to.request()).is_none(),
        });
        self.sent.retain(|request, _| self.replies.contains_key(request));
        self.arrived.retain(|request, _| asks.contains(request));
        self.held.retain(|request, _| self.replies.contains_key(request));
        if draft_gone {
            self.close_draft();
        }
        draft_gone || before != (self.replies.len(), self.prompts.len()) || notes
    }

    /// The clock's once-a-second tick. The open panel redraws each second for its ages; the
    /// closed strip only when the oldest wait's age it shows changes (each second under a
    /// minute, then each minute, then each hour), so at rest it draws nothing.
    pub fn tick(&mut self, now: Millis) -> bool {
        let before = self.strip_wait();
        self.now = now;
        self.open || self.strip_wait() != before
    }

    /// When the oldest live wait started: what the closed strip ages.
    fn oldest_wait(&self) -> Option<Millis> {
        self.board.next_decision().filter(|s| !s.stale)?.waiting_since()
    }

    /// The closed strip's age of the oldest live wait, and whether it is past [`LATE_MS`].
    fn strip_wait(&self) -> Option<(String, bool)> {
        let since = self.oldest_wait()?;
        Some((age(self.now, since), self.now.saturating_sub(since) >= LATE_MS))
    }

    /// A click on the menu bar icon: opens the closed panel, closes the open one.
    pub fn toggle(&mut self) {
        if self.open {
            self.close_draft();
            self.open = false;
            self.hold = None;
        } else {
            self.open = true;
        }
    }

    /// Option-Shift-Space: in the HUD it shows or hides the panel, which has no strip to hover;
    /// on the edge it opens the next decision's session.
    pub fn space_shortcut(&mut self) {
        match self.layout {
            LayoutMode::Hud => self.toggle(),
            LayoutMode::EdgeRail => self.jump_next(),
        }
    }

    pub fn jump_next(&self) {
        if let Some(s) = self.board.next_decision() {
            (self.opener)(&self.board.jump(s), &s.title);
        }
    }

    /// Asks for the context of each live ask on the open panel that has none yet, once per ask,
    /// and forgets the context of asks that are gone. True when something changed.
    pub fn want_contexts(&mut self) -> bool {
        let rows = self.board.rows(self.now);
        let asks: BTreeSet<&str> = rows.iter().filter_map(|s| s.top_ask()).map(|a| a.id.as_str()).collect();
        let before = self.contexts.len();
        self.contexts.retain(|id, _| asks.contains(id.as_str()));
        self.unfolded.retain(|id| asks.contains(id.as_str()));
        let mut changed = self.contexts.len() != before;
        if !self.open && self.answering.is_none() {
            return changed;
        }
        for s in rows.iter().filter(|s| !s.stale && matches!(s.key.tool, Tool::OpenCode | Tool::Claude | Tool::T3 | Tool::Codex | Tool::Demo)) {
            if let Some(ask) = s.top_ask()
                && !self.contexts.contains_key(&ask.id)
            {
                if s.key.tool == Tool::Demo {
                    self.contexts.insert(ask.id.clone(), Loaded::Ready(ward_core::demo::context()));
                } else {
                    self.contexts.insert(ask.id.clone(), Loaded::Loading);
                    (self.context_loader)(s, &ask.id);
                }
                changed = true;
            }
        }
        changed
    }

    /// The context of ask `ask` arrived; an ask that left meanwhile keeps none.
    pub fn context_loaded(&mut self, ask: &str, context: Option<Context>) {
        if let Some(slot) = self.contexts.get_mut(ask) {
            *slot = context.map_or(Loaded::Nothing, Loaded::Ready);
        }
    }

    /// `ask`'s context, once it arrived.
    fn context(&self, ask: &str) -> Option<&Context> {
        match self.contexts.get(ask) {
            Some(Loaded::Ready(c)) => Some(c),
            _ => None,
        }
    }

    /// `s`'s ask has text the row does not show at rest: a command cut at two lines, or a file
    /// change. Its Allow first opens it.
    fn hides_text(&self, s: &Session) -> bool {
        let Some(ask) = s.top_ask().filter(|a| a.kind == AskKind::Approval) else { return false };
        clipped(&request_text(&ask.summary, &s.dir)) || ask.edits_file() || self.change_of(s).is_some()
    }

    /// The change `s`'s ask makes, as the rail shows it: a Claude Code edit's or a Codex patch's
    /// from its own hook input, else from the session's last turn when it changes the file the ask
    /// names.
    fn change_of(&self, s: &Session) -> Option<&Change> {
        let ask = s.top_ask()?;
        if held_by_hook(ask) {
            return ward_core::claude_hook::change(&self.board, &ask.id);
        }
        self.context(&ask.id)?.change.as_ref().filter(|c| names_file(&ask.summary, &c.path))
    }

    /// What a click on `s`'s Allow does now. Only a destructive command arms; the rest send. A
    /// file edit sends only once its own diff shows whole; one whose diff is still on its way
    /// only unfolds; one with no diff opens the session. A command that destroys nothing sends
    /// as it is, cut or not. A permission whose text draws other than it reads
    /// ([`ward_core::claude_hook::shows_as_is`]) opens the session, from any tool: Claude Code's
    /// and Codex's hooks already pass those.
    fn allow_gate(&self, s: &Session) -> AllowGate {
        self.judge(s).gate
    }

    /// Judges `s`'s ask as it, the disk and the policy are now.
    fn judge(&self, s: &Session) -> Verdict {
        let ask = s.top_ask();
        let danger = ask.map_or_else(Vec::new, |a| a.danger(&self.board));
        let gate = self.gate(s, !danger.is_empty());
        let watched = matches!(gate, AllowGate::Send | AllowGate::Arm) && (!danger.is_empty() || ask.is_some_and(Ask::edits_file));
        Verdict { danger, gate, watched }
    }

    /// [`Rail::allow_gate`] for an ask judged `dangerous` or not.
    fn gate(&self, s: &Session, dangerous: bool) -> AllowGate {
        let Some(ask) = s.top_ask() else { return AllowGate::Send };
        if ask.kind == AskKind::Approval && !ward_core::claude_hook::shows_as_is(&ask.summary) {
            return AllowGate::Open;
        }
        let shown = self.shows_all(s);
        let allow = if dangerous { AllowGate::Arm } else { AllowGate::Send };
        if ask.edits_file() {
            return match self.change_of(s) {
                Some(c) if !shows_whole(c) => AllowGate::Open,
                Some(_) if shown => allow,
                Some(_) => AllowGate::Review,
                None if self.loading(ask) => AllowGate::Review,
                None => AllowGate::Open,
            };
        }
        // The demo shows Review first, so a new user sees the whole turn open before Allow.
        if dangerous && (self.hides_text(s) || s.key.tool == Tool::Demo) && !shown { AllowGate::Review } else { allow }
    }

    /// `ask`'s change may still come: its context is on its way. A hook's change came with the ask.
    fn loading(&self, ask: &Ask) -> bool {
        !held_by_hook(ask) && matches!(self.contexts.get(&ask.id), None | Some(Loaded::Loading))
    }

    /// Where `s` works, told apart from every other row's folder of the same name. A folder
    /// under `~` is the same folder written from `/`, so it gets the same name.
    fn place(&self, s: &Session) -> String {
        let rows = self.board.rows(self.now);
        let dirs: Vec<String> = rows.iter().map(|o| untilde(&o.dir, &self.home)).collect();
        ward_core::place_name_among(&untilde(&s.dir, &self.home), dirs.iter().map(String::as_str))
    }

    /// The row whose top ask is `request`.
    fn asking(&self, request: &str) -> Option<&Session> {
        self.board.rows(self.now).into_iter().find(|s| s.top_ask().is_some_and(|a| a.id == request))
    }

    /// What `s`'s ask would allow, as the rail shows it: its text, its change and the patterns
    /// an Always saves. What has shown of it, and an armed Allow, hold for this content only.
    fn body(&self, s: &Session) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let ask = s.top_ask()?;
        let always = match &ask.reply {
            Some(Reply { shape: Shape::Permission { always }, .. }) => always.as_slice(),
            _ => &[],
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (ask.kind == AskKind::Input, &ask.summary, &s.dir, self.change_of(s), always).hash(&mut h);
        Some(h.finish())
    }

    /// `pane`'s view showed `top` to `bottom` of `request`'s body, `height` tall, at `clock`, as
    /// the body was when it drew. A report for content the ask no longer has counts for nothing.
    /// It counts once it has stayed put long enough to read: a row's text fades in after the
    /// panel opens.
    fn showed(&mut self, request: &str, (pane, body): (Pane, u64), shown: [u32; 2], height: u32, clock: f64) {
        let Some(s) = self.asking(request).filter(|s| self.body(s) == Some(body)) else { return };
        let drawn = match pane {
            Pane::Row => self.drawn.get(&s.key.id).copied().unwrap_or(0.0),
            Pane::Card => 0.0,
        };
        self.seen_of(request, (pane, body)).show(shown, height, clock, drawn);
    }

    /// The record of what has shown of `request`'s body in `pane`, for its content `body`.
    fn seen_of(&mut self, request: &str, (pane, body): (Pane, u64)) -> &mut Seen {
        let seen = self.seen.entry((pane, request.to_owned())).or_insert_with(|| Seen::new(body));
        if seen.body != body {
            *seen = Seen::new(body);
        }
        seen
    }

    /// Counts what each view has shown long enough to read by `clock`, uncovered. Forgets what
    /// shows in a pane that is gone (the closed panel, the closed card), the records of asks
    /// that left the board or whose content changed, and an armed Allow for content the ask no
    /// longer has. Returns whether the rows or the card change, and the asks whose Review just
    /// ended, whose buttons should come into view.
    pub fn count_seen(&mut self, clock: f64) -> (bool, Vec<String>) {
        let bodies: BTreeMap<String, u64> = self.board.rows(self.now).into_iter().filter_map(|s| Some((s.top_ask()?.id.clone(), self.body(s)?))).collect();
        let before = (self.seen.len(), self.replies.len());
        self.seen.retain(|(_, request), seen| bodies.get(request) == Some(&seen.body));
        self.replies.retain(|request, step| !matches!(step, ReplyStep::Confirm { body, .. } if bodies.get(request) != Some(body)));
        self.reviewed.retain(|request| bodies.contains_key(request));
        let sessions: BTreeSet<String> = self.board.rows(self.now).into_iter().map(|s| s.key.id.clone()).collect();
        self.drawn.retain(|session, _| sessions.contains(session));
        let mut changed = before != (self.seen.len(), self.replies.len());
        // Live, the open card's window lies over the panel.
        let covered = self.answering.is_some();
        let card = self.answering.as_ref().and_then(|a| a.request.clone());
        let mut reviewed = Vec::new();
        for ((pane, request), seen) in &mut self.seen {
            match pane {
                Pane::Row if !self.open => seen.showing = None,
                Pane::Card if card.as_ref() != Some(request) => seen.showing = None,
                Pane::Row if covered => seen.cover(),
                Pane::Row => seen.uncover(clock),
                Pane::Card => {}
            }
            if seen.count(clock) {
                changed = true;
                if *pane == Pane::Row && seen.whole() && self.reviewed.remove(request) {
                    reviewed.push(request.clone());
                }
            }
        }
        (changed, reviewed)
    }

    /// Every point of `request`'s body, as it is now (`body`), has shown, in its row or on the
    /// card.
    fn seen_whole(&self, request: &str, body: u64) -> bool {
        [Pane::Row, Pane::Card].into_iter().any(|pane| self.seen_in(pane, request, body).whole())
    }

    /// What of `request`'s body, as it is now (`body`), has shown in `pane` and counts.
    fn seen_in(&self, pane: Pane, request: &str, body: u64) -> Seen {
        self.seen.get(&(pane, request.to_owned())).filter(|s| s.body == body).map_or_else(|| Seen::new(body), |s| Seen { showing: None, ..s.clone() })
    }

    /// `s`'s ask shows its whole text now.
    fn shows_all(&self, s: &Session) -> bool {
        s.top_ask().is_some_and(|a| self.unfolded.contains(&a.id))
    }

    /// A click on an ask's context line: it unfolds, or folds back.
    pub fn toggle_context(&mut self, ask: &str) {
        if !self.unfolded.remove(ask) {
            self.unfolded.insert(ask.to_owned());
        }
    }
}

/// A Claude Code or Codex ask that the rail's hook server holds, with its change from its own input.
fn held_by_hook(ask: &Ask) -> bool {
    matches!(&ask.reply, Some(Reply { route: ward_core::Route::Claude { .. } | ward_core::Route::Codex { .. }, .. }))
}

/// What a permission's inset shows: a shell command after `$ `, so the tool's name never costs
/// the command its line; a file inside the session's folder `dir` by its path from there; else
/// the request as the tool gave it.
pub fn request_text(summary: &str, dir: &str) -> String {
    match summary.split_once(": ") {
        Some(("shell" | "bash" | "Bash" | "command", command)) => format!("$ {command}"),
        Some((tool, path)) if !dir.is_empty() && path.starts_with(&format!("{}/", dir.trim_end_matches('/'))) => {
            format!("{tool}: {}", &path[dir.trim_end_matches('/').len() + 1..])
        }
        _ => summary.to_owned(),
    }
}

/// The file a permission `summary` names (`edit: src/a.rs`) is `path`, or it names none.
fn names_file(summary: &str, path: &str) -> bool {
    let Some((_, named)) = summary.split_once(": ") else { return true };
    let named = named.trim().trim_start_matches("./");
    named.is_empty() || path == named || path.ends_with(&format!("/{named}")) || named.ends_with(&format!("/{path}"))
}

/// The row shows every line of `change`, changed and context: all of them fall in its first
/// [`DIFF_ROWS`] lines (a diff cut at its cap counts fewer than its totals), and each line shown
/// fits [`DIFF_WRAP`] lines, so none hides its tail. A change with no changed line, or with a
/// changed line that draws other than it reads (a `\r`, a direction override, a zero-width
/// character; a tab is fine), does not show whole.
pub(crate) fn shows_whole(change: &Change) -> bool {
    let shown = &change.lines[..change.lines.len().min(DIFF_ROWS)];
    let changed = shown.iter().filter(|l| matches!(l, DiffLine::Add(_) | DiffLine::Del(_))).count();
    changed > 0
        && change.lines.len() <= DIFF_ROWS
        && changed == change.added + change.removed
        // A context line that draws other than it reads can hide what moved around it.
        && shown.iter().all(|l| match l {
            DiffLine::Add(t) | DiffLine::Del(t) | DiffLine::Same(t) => diff_line_fits(t) && ward_core::claude_hook::shows_as_is(&t.replace('\t', " ")),
            DiffLine::Hunk(t) => diff_line_fits(&format!("@@ {t}")),
            DiffLine::Gap => true,
        })
}

fn diff_line_fits(line: &str) -> bool {
    let wrap = rune::text::RichLayoutOptions::new().wrap_anywhere();
    rune::text::measure_with(line, &[], DIFF, Some(DIFF_W), wrap).1 <= DIFF_WRAP as f32 * DIFF.line_height + 1.0
}

/// `text` takes more than the two lines a request shows at rest.
pub fn clipped(text: &str) -> bool {
    rune::text::measure(text, &[], CODE, Some(CODE_W)).1 > 2.0 * CODE.line_height + 1.0
}

/// The view's poll: times out an armed Allow and a "Sent" note, starts and ends dissolves, cools
/// the fire of a destructive confirm that is no longer armed, and ends effects past their time.
/// Returns false on frames where nothing changed, so it adds no redraws.
pub fn poll(r: &mut Rail, clock: f64, tx: &mut Tx) -> bool {
    let started = r.dissolves.len();
    let mut changed = r.expire_replies(clock);
    changed |= r.want_contexts();
    let (counted, reviewed) = r.count_seen(clock);
    changed |= counted;
    for at in r.seen.values().filter_map(Seen::counts_at) {
        tx.wake_at(at);
    }
    // All of a reviewed ask has shown: its buttons come into view, where the next press arms.
    for request in reviewed {
        if let Some(hold) = &mut r.hold {
            hold.row = None;
        }
        tx.scroll_into_view(format!("answers-{request}"));
    }
    changed |= r.sync_card(tx);
    for d in &r.dissolves[started..] {
        tx.wake_at(d.start + DISSOLVE_S);
    }
    let before = r.dissolves.len();
    r.dissolves.retain(|d| clock < d.start + DISSOLVE_S);
    changed |= r.dissolves.len() != before;

    let armed = r.armed_destructive();
    for (request, (session, at)) in std::mem::replace(&mut r.burning, armed) {
        if !r.burning.contains_key(&request) {
            r.flares.push(Flare { session, kind: FlareKind::Cool { armed: at }, start: clock });
            changed = true;
        }
    }
    let before = r.flares.len();
    r.flares.retain(|f| clock < f.start + f.kind.seconds());
    changed |= r.flares.len() != before;
    for f in &r.flares {
        tx.wake_at(f.start + f.kind.seconds());
    }
    changed
}

/// A question's buttons, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionButton<'a> {
    Choose(&'a Choice),
    /// Opens the session, where every option shows.
    More,
    /// Opens a text box for a typed answer.
    Answer,
}

/// A question shows at most this many buttons.
pub const QUESTION_BUTTONS: usize = 4;

/// The buttons under a question: its options, then "Answer…" when it takes typed text (`open`).
/// Options that do not fit leave a "More…" in the last option's place.
pub fn question_buttons(choices: &[Choice], open: bool) -> Vec<QuestionButton<'_>> {
    let room = QUESTION_BUTTONS - usize::from(open);
    let mut buttons: Vec<QuestionButton> = if choices.len() > room {
        choices[..room - 1].iter().map(QuestionButton::Choose).chain([QuestionButton::More]).collect()
    } else {
        choices.iter().map(QuestionButton::Choose).collect()
    };
    if open {
        buttons.push(QuestionButton::Answer);
    }
    buttons
}

// ---------------------------------------------------------------- data

/// The panel's sections, in order. Each state belongs to at most one; idle rows are hidden.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    NeedsYou,
    Working,
    Recent,
}

impl Section {
    pub const ALL: [Section; 3] = [Section::NeedsYou, Section::Working, Section::Recent];

    pub fn of(state: State) -> Option<Section> {
        match state {
            State::NeedsApproval | State::NeedsInput | State::Error => Some(Section::NeedsYou),
            State::Running => Some(Section::Working),
            State::Done => Some(Section::Recent),
            State::Idle => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Section::NeedsYou => "Needs you",
            Section::Working => "Working",
            Section::Recent => "Recent",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Section::NeedsYou => "needs-you",
            Section::Working => "working",
            Section::Recent => "recent",
        }
    }
}

/// `45s`, `12m`, `3h`.
pub fn age(now: Millis, since: Millis) -> String {
    let s = now.saturating_sub(since) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h", s / 3600),
    }
}

/// The local calendar day of `ms`, as the wait log keys it.
pub fn local_day(ms: Millis) -> Day {
    let t = LocalTime::at(ms as i64);
    t.year.max(0) as Day * 10_000 + t.month * 100 + t.day
}

/// `today · 14 asks · 38s median`, or `None` before the first cleared ask of the day.
pub fn wait_stat(log: &WaitLog, day: Day) -> Option<String> {
    let median = log.median(day)?;
    let n = log.count(day);
    Some(format!("today · {n} ask{} · {} median", if n == 1 { "" } else { "s" }, age(median, 0)))
}

/// The rail's colours, all from the OpenCode theme's tokens (`rune_theme_opencode::kit`).
/// Neutrals carry the layout; `accent` marks only what needs you and the Allow button, and
/// `danger` only a failure's mark and message.
#[derive(Clone, Copy)]
struct Palette {
    /// The open panel's ground.
    surface: Color,
    /// The closed strip's ground: the page colour, a step darker in dark mode.
    strip: Color,
    /// Keycaps and the neutral button.
    raised: Color,
    hover: Color,
    ink: Color,
    muted: Color,
    faint: Color,
    /// Hairlines between rows and sections.
    line: Color,
    /// The panel's and the strip's outline.
    edge: Color,
    accent: Color,
    /// The accent for text: lighter in dark mode, so it reads at 11 pt.
    accent_ink: Color,
    danger: Color,
    /// A wait past [`LATE_MS`] on the closed strip.
    warning: Color,
    /// Added lines in a diff.
    success: Color,
    /// The dark theme: a mark with an ink for each theme takes its dark one.
    dark: bool,
}

impl Palette {
    fn new(k: &Kit) -> Self {
        let c = &k.c;
        Self {
            surface: c.bg_base,
            strip: c.page,
            raised: c.layer_01,
            hover: c.hover,
            ink: c.text_base,
            muted: c.text_muted,
            faint: c.text_faint,
            line: c.border_muted,
            edge: c.border_base,
            accent: c.bg_accent,
            accent_ink: c.text_accent,
            danger: c.danger.fg,
            // The theme's light warning text is a pale amber (2.3:1 on the strip's ground); its
            // icon colour, a deep amber, reads at 9 pt. Dark mode keeps the text colour.
            warning: if contrast(c.warning.fg, c.page) >= 4.5 { c.warning.fg } else { c.warning.icon },
            success: c.success.fg,
            dark: k.dark,
        }
    }

    /// A status mark's colour. Only a wait takes the accent and only a failure the danger
    /// colour; the rest stay neutral. From a down feed it is dimmer, never brighter.
    fn mark(self, s: State, stale: bool) -> Color {
        let color = match s {
            State::NeedsApproval | State::NeedsInput => self.accent,
            State::Error => self.danger,
            State::Running => self.muted,
            State::Done | State::Idle => self.faint,
        };
        if stale { color.mix(self.surface, 0.5) } else { color }
    }
}

/// The WCAG contrast ratio of two colours, whose channels the kit gives in linear light.
fn contrast(a: Color, b: Color) -> f32 {
    let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
    let (x, y) = (lum(a), lum(b));
    x.max(y) / x.min(y)
}

// UI text is Inter, the OpenCode theme's sans, at the kit's sizes and tracking. Commands,
// requests, counts, ages, ids and keycaps are OpenMono, which ships 400, 500, 600 and 700.
const HEAD: TextStyle = TextStyle::new(14.0, 530.0).lh(20.0).tracking(-0.04);
const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0).tracking(-0.04);
const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const SMALL: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).tracking(0.05);
const SECTION: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const MONO: TextStyle = TextStyle::new(11.0, 400.0).mono().lh(16.0);
/// Ages and counts: tabular digits, so a rolling number keeps its width.
const AGE: TextStyle = MONO.features("'tnum' 1");
/// The oldest wait under the strip's count: four characters fit its 24 pt.
const STRIP_AGE: TextStyle = TextStyle::new(9.0, 600.0).mono().lh(11.0).features("'tnum' 1");
/// Requests and error text show exactly as typed: no `calt` ligatures for `->`, `&&` or `-rf`.
const CODE: TextStyle = TextStyle::new(12.0, 400.0).mono().lh(17.0).features("'calt' 0");
/// A question an agent asks is prose: sans, at the request's size.
const PROSE: TextStyle = TextStyle::new(12.0, 440.0).lh(17.0);

type Glyph = [&'static str; 5];

// Approval and answer differ in silhouette, not only in density: a padlock that is solid at the
// bottom, and a question mark that is open with a lone dot.
const APPROVAL: Glyph = [".###.", ".#.#.", "#####", "##.##", "#####"];
const QUESTION: Glyph = [".###.", "....#", "..##.", ".....", "..#.."];
// An exclamation, not a cross: a failed row shows a Clear × on hover beside its mark.
const FAILED: Glyph = ["..#..", "..#..", "..#..", ".....", "..#.."];
const RUNNING: Glyph = [".#...", "..#..", "...#.", "..#..", ".#..."];
const DONE: Glyph = ["....#", "...#.", "#.#..", ".#...", "....."];
const STALE: Glyph = ["###..", ".....", ".####", ".....", "##..."];
const IDLE: Glyph = [".....", ".....", "..#..", ".....", "....."];
/// A permission to run a destructive command: a cross, in the danger colour.
const DESTRUCTIVE: Glyph = ["#...#", "##.##", ".###.", "##.##", "#...#"];

/// `s`'s glyph and its colour: a `dangerous` permission's own cross in the danger colour, or
/// its state's.
fn session_mark(p: Palette, s: &Session, dangerous: bool) -> (&'static Glyph, Color) {
    let state = s.state();
    if state == State::NeedsApproval && dangerous {
        let ink = if s.stale { p.danger.mix(p.surface, 0.5) } else { p.danger };
        return (&DESTRUCTIVE, ink);
    }
    (state_glyph(state), p.mark(state, s.stale))
}

fn state_glyph(state: State) -> &'static Glyph {
    match state {
        State::NeedsApproval => &APPROVAL,
        State::NeedsInput => &QUESTION,
        State::Error => &FAILED,
        State::Running => &RUNNING,
        State::Done => &DONE,
        State::Idle => &IDLE,
    }
}

/// A pixel matrix of `cell`-point squares every `pitch` points, sized to its visible cells, so it
/// lands on whole pixels.
fn pixels(pattern: &[&str], pitch: f32, cell: f32, color: Color, guide: Color) -> El {
    let width = pattern.first().map_or(0, |line| line.len());
    let gap = pitch - cell;
    let mut matrix = el()
        .size(width as f32 * pitch - gap, pattern.len() as f32 * pitch - gap)
        .a11y_hidden();
    for (y, line) in pattern.iter().enumerate() {
        for (x, c) in line.bytes().enumerate() {
            let ink = match c {
                b'#' => color,
                b'+' => guide,
                _ => continue,
            };
            matrix = matrix.child(
                el().absolute(x as f32 * pitch, y as f32 * pitch)
                    .size(cell, cell)
                    .fill(ink),
            );
        }
    }
    matrix
}

/// A glyph with 1 pt gaps between its cells: the strip's look.
fn pixel_glyph(pattern: &Glyph, pitch: f32, color: Color) -> El {
    pixels(pattern, pitch, pitch - 1.0, color, color)
}

/// A row's status mark: the same glyph with solid cells, so it reads at 10 pt.
fn mark_glyph(pattern: &Glyph, color: Color) -> El {
    pixels(pattern, MARK_PITCH, MARK_PITCH, color, color)
}

fn state_label(s: State) -> &'static str {
    match s {
        State::NeedsApproval => "waiting for permission",
        State::NeedsInput => "waiting for an answer",
        State::Error => "failed",
        State::Running => "running",
        State::Done => "done",
        State::Idle => "idle",
    }
}

/// The meta line's state word. A running row says nothing: its section already does.
fn state_word(s: State) -> Option<&'static str> {
    match s {
        // The request under the title already says what the row waits for.
        State::NeedsApproval | State::NeedsInput => None,
        State::Error => Some("Failed"),
        State::Done => Some("Done"),
        State::Running | State::Idle => None,
    }
}

static CLAUDE_MARK: Icon = Icon::svg("claude-code", include_str!("../../../assets/marks/claude.svg"));
static T3_MARK: Icon = Icon::svg("t3-code", include_str!("../../../assets/marks/t3.svg"));
static REX_MARK: Icon = Icon::svg("rex", include_str!("../../../assets/marks/rex.svg"));
static CAPY_MARK_LIGHT: Icon = Icon::svg("capy-light", include_str!("../../../assets/marks/capy-light.svg"));
static CAPY_MARK_DARK: Icon = Icon::svg("capy-dark", include_str!("../../../assets/marks/capy-dark.svg"));

/// Each tool's own mark (`assets/marks/README.md` says where each comes from). A one-colour mark
/// draws in the ink it is given; Claude's and Capy's keep their own colours, and Capy's has one
/// for each theme.
fn mark(tool: Tool, dark: bool) -> &'static Icon {
    match tool {
        Tool::Claude => &CLAUDE_MARK,
        Tool::Codex => provider_icons::named("openai").expect("the OpenCode theme has OpenAI's mark"),
        Tool::OpenCode => provider_icons::named("opencode").expect("the OpenCode theme has OpenCode's mark"),
        Tool::T3 => &T3_MARK,
        Tool::Rex => &REX_MARK,
        Tool::Capy if dark => &CAPY_MARK_DARK,
        Tool::Capy => &CAPY_MARK_LIGHT,
        Tool::Demo => &icons::TERMINAL,
    }
}

/// The tool's mark at the head of a row's meta line, so a row reads as its tool at a glance.
fn tool_mark(p: Palette, tool: Tool) -> El {
    icon(mark(tool, p.dark), 13.0).color(p.ink).label(tool.label())
}

/// `Rex · cargo` for a row from a program inside Rex, else the tool's name.
fn source(s: &Session) -> String {
    match &s.app {
        Some(app) => format!("{} · {app}", s.key.tool.label()),
        None => s.key.tool.label().to_owned(),
    }
}

fn down_feeds(board: &Board) -> impl Iterator<Item = (Tool, Millis)> + '_ {
    Tool::ALL
        .into_iter()
        .filter_map(|tool| match board.health(tool) {
            Health::Down { since, .. } => Some((tool, since)),
            _ => None,
        })
}

fn shell(fill: Color, edge: Color, key: &str, radius: f32, content: El) -> El {
    col()
        .key(key)
        .radius(radius)
        .box_shadow(Shadow::core_animation(0.0, 6.0, 24.0, Color::BLACK.alpha(0.42)))
        .child(content.w_full().radius(radius).clip_rounded(radius).fill(fill).border(1.0, edge))
}

/// A status glyph that flies between the strip and its row (`El::matched`).
fn flying(mark: El, key: String, id: &str) -> El {
    mark.key(key).matched(format!("mark-{id}")).matched_motion(Curve::tween(FLIGHT_S, Easing::EASE_OUT))
}

pub fn view(r: &Rail, cx: &mut Cx<Rail>) -> El {
    if r.reduce_motion {
        cx.reduced_motion(true);
    }
    let reduced = cx.is_reduced_motion();
    let k = rune_theme_opencode::kit(cx.system_dark());
    let p = Palette::new(k);
    // A preview has no composer: the rail draws the answer card where the panel opens.
    if r.card_link.is_none()
        && let Some(card) = r.card()
    {
        return card_on_edge(card_view::<Rail>(p, k, &card, &r.preview), r.left, r.layout);
    }
    let hud = r.layout == LayoutMode::Hud;
    let rows = r.board.rows(r.now);
    let mut dock = row().key("rail").w(PANEL_W).h_full();
    // A closed HUD draws nothing: no strip holds a screen edge, and nothing animates at rest.
    if r.open {
        dock = dock.child(panel(r, p, k, &rows, reduced, list_max_h(cx.window_size().1)));
    } else if !hud {
        dock = dock.child(strip(r, p, k, &rows[..rows.len().min(STRIP_MAX_ROWS)], reduced));
    }
    dock = match pinned_top(r, cx) {
        Some(top) => dock.items_start().pt(top),
        None if hud => dock.items_start().pt(HUD_TOP),
        None => dock.center_y(),
    };
    if !r.left {
        dock = dock.justify_end();
    }

    // This layer stays mounted across hover. The first failure time stays fixed through retries.
    // It breaks the strip, so the HUD has none.
    if !reduced && !hud {
        for (tool, since) in down_feeds(&r.board).filter(|(_, since)| r.now.saturating_sub(*since) < 700) {
            dock = dock.child(signal_loss(p, r.left, tool, since));
        }
    }

    let root = row().key("root").w_full().h_full().center_y();
    if r.left {
        root.pl(EDGE_GAP).child(dock).child(el().grow(1.0))
    } else {
        root.pr(EDGE_GAP).child(el().grow(1.0)).child(dock)
    }
}

/// The open panel's top while the pointer is in it ([`Hold`]), from where layout last put the
/// panel and the held row. Reading them settles in the same commit, so nothing is drawn in
/// between. `None` centres the panel on the edge.
fn pinned_top(r: &Rail, cx: &Cx<Rail>) -> Option<f32> {
    let hold = r.hold.as_ref().filter(|_| r.open)?;
    let panel = cx.layout("panel")?;
    match &hold.row {
        // The held row wins over the window's edges: a tall panel may run past them until the
        // pointer leaves.
        Some(row) => Some(match cx.layout(&held_key(r, row)) {
            Some(at) => row.y - (at[1] - panel[1]),
            // Its blank is new in this commit: keep the panel still until layout places it.
            None => panel[1],
        }),
        // Over the header or a gap, nothing to press moves: the panel keeps its top and stays
        // on screen as it grows.
        None => Some(panel[1].clamp(0.0, (SIZE.1 - panel[3]).max(0.0))),
    }
}

/// The held row, while it is still shown in its section.
fn held_in_place(r: &Rail, row: &HeldRow) -> bool {
    r.board.rows(r.now).iter().any(|s| s.key.id == row.id && Section::of(s.state()) == Some(row.section))
}

/// The element that must stay under the pointer: the held row, or the blank it left.
fn held_key(r: &Rail, row: &HeldRow) -> String {
    if held_in_place(r, row) { format!("row-{}", row.id) } else { format!("held-{}", row.id) }
}

/// Room around a dissolving glyph for its dots to drift down into the grid: sides, top, bottom.
const DISSOLVE_PAD: [f32; 3] = [8.0, 4.0, 10.0];

/// The dissolve running on `id`'s row, unless motion is reduced: then the glyph just goes.
fn dissolving<'a>(r: &'a Rail, id: &str, reduced: bool) -> Option<&'a Dissolve> {
    r.dissolves.iter().filter(|_| !reduced).find(|d| d.session == id)
}

/// The new mark while the old glyph dissolves: not drawn. Its slot lands changes at once
/// (`instant_changes`), so the old glyph does not fade out under the dots and the dots do not
/// fade in; the new mark fades in once the dots are gone.
fn hidden(mark: El) -> El {
    mark.opacity(0.0)
}

/// A dissolving glyph in a `slot` with this `pitch` and `cell`, centred where the glyph sat,
/// drawn by the dissolve shader from the glyph as it was to nothing.
fn dissolve(d: &Dissolve, p: Palette, slot: (f32, f32), pitch: f32, cell: f32) -> El {
    let [side, top, bottom] = DISSOLVE_PAD;
    let size = 4.0 * pitch + cell;
    let shader = fx::dissolve(fx::DissolveSpec { glyph: d.glyph, at: [side, top], pitch, cell, color: p.accent, grid: p.faint, start: d.start });
    el().key(format!("dissolve-{}-{}", d.session, d.start.to_bits()))
        .absolute((slot.0 - size) / 2.0 - side, (slot.1 - size) / 2.0 - top)
        .size(size + 2.0 * side, size + top + bottom)
        .a11y_hidden()
        .shader(shader)
}

/// A brief split at the edge when a feed first goes down. Text stays in place.
fn signal_loss(p: Palette, left: bool, tool: Tool, since: Millis) -> El {
    static BREAK: &[Beat] = &[
        Beat::new(0.0).opacity(0.0),
        Beat::new(0.06).opacity(0.92).translate(-3.0, 0.0),
        Beat::new(0.15).opacity(0.58).translate(0.0, 2.0),
        Beat::new(0.24).opacity(0.0),
    ];
    let x = if left { 6.0 } else { PANEL_W - STRIP_W - 9.0 };
    let y = SIZE.1 / 2.0 + if tool == Tool::OpenCode { -24.0 } else { 10.0 };
    let pattern = ["+++##.....", "...#####..", "##........", ".....+++++", "..##++...."];
    pixels(&pattern, 3.0, 2.0, p.ink, p.faint)
        .key(format!("signal-loss-{tool:?}-{since}"))
        .absolute(x, y)
        .sequence(Sequence::new(BREAK))
}

fn strip(r: &Rail, p: Palette, k: &Kit, rows: &[&Session], reduced: bool) -> El {
    let attention = r.board.attention();
    let wait = r.strip_wait();
    let late = wait.as_ref().is_some_and(|(_, late)| *late);
    let count_ink = if late { p.warning } else { p.accent_ink };
    let mut cells = col().py(STRIP_PAD).gap(STRIP_GAP).center();
    if attention > 0 {
        let display = if attention > 99 { "99+".to_owned() } else { attention.to_string() };
        cells = cells.child(
            row().key("strip-count-tile").size(STRIP_W, SLOT).center().child(
                RollingText::new("strip-count", display)
                    .font(TextStyle::new(11.0, 700.0).mono().lh(13.0).features("'tnum' 1"))
                    .color(count_ink)
                    .duration(0.24)
                    .reduced_motion(reduced)
                    .build(k),
            ),
        );
    }
    // How long the oldest live ask has waited, still text: it changes only on the clock's tick.
    if let Some((shown, _)) = &wait {
        let ink = if late { p.warning } else { p.muted };
        cells = cells.child(row().size(STRIP_W, 12.0).center().mt(-STRIP_GAP - 4.0).child(text(shown.clone()).key("strip-wait").font(STRIP_AGE).color(ink).a11y_hidden()));
    }
    // A feed is down, or one the user turned on cannot work: the same still glyph.
    if down_feeds(&r.board).next().is_some() || !r.board.problems().is_empty() {
        cells = cells.child(row().key("strip-feed-down").size(14.0, 14.0).center().child(pixel_glyph(&STALE, 2.0, p.muted)));
    }
    if rows.is_empty() {
        cells = cells.child(row().key("strip-empty").size(14.0, SLOT).center().child(pixel_glyph(&IDLE, STRIP_PITCH, p.faint)));
    }
    for s in rows {
        let id = &s.key.id;
        let late = !s.stale && s.waiting_since().is_some_and(|since| r.now.saturating_sub(since) >= LATE_MS);
        let (pattern, ink) = match session_mark(p, s, s.top_ask().is_some_and(|a| r.dangerous(a))) {
            (pattern, _) if late && pattern != &DESTRUCTIVE => (pattern, p.warning),
            mark => mark,
        };
        let glyph = flying(pixel_glyph(pattern, STRIP_PITCH, ink), format!("glyph-{id}"), id);
        let cell = row().size(STRIP_W, SLOT).center();
        cells = cells.child(match dissolving(r, id, reduced) {
            Some(d) => cell.instant_changes().child(hidden(glyph)).child(dissolve(d, p, (STRIP_W, SLOT), STRIP_PITCH, STRIP_PITCH - 1.0)),
            None => cell.child(glyph),
        });
    }
    shell(p.strip, p.edge, "strip", 8.0, cells)
        .w(STRIP_W)
        .hit()
        .label({
            let needs = if attention == 1 { "needs" } else { "need" };
            match &wait {
                Some((shown, _)) => format!("{attention} {needs} your attention, the oldest waited {shown}. Hover to open ward."),
                None => format!("{attention} {needs} your attention. Hover to open ward."),
            }
        })
        .hover_delays(Duration::from_millis(80), Duration::ZERO)
        .on_hover_change(|r: &mut Rail, hover, tx| {
            r.open |= hover;
            tx.unclipped_flights();
        })
        .transition(Transition::none())
}

/// Fades in after the glyphs land; `i` staggers it down the panel.
fn text_entrance(content: El, i: usize, n: usize) -> El {
    content
        .transition(Transition::opacity())
        .enter_delay(TEXT_DELAY_S + Stagger::new(TEXT_STAGGER_S).delay(i, n.max(1)))
}

/// `path` with a leading `~` written as `home`. Without a home it stays.
fn untilde(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    match path.strip_prefix('~') {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("{home}{rest}"),
        _ => path.to_owned(),
    }
}

/// The panel's chrome around its list: header, footer and the room to the window's edges.
const PANEL_CHROME: f32 = 140.0;

/// The list's tallest view in a window `window_h` points tall: all of it but the panel's chrome.
fn list_max_h(window_h: f32) -> f32 {
    (window_h - PANEL_CHROME).max(160.0)
}

fn panel(r: &Rail, p: Palette, k: &Kit, rows: &[&Session], reduced: bool, list_h: f32) -> El {
    // The content's top against the view's is the scroll: how a draft's slot tells a scroll
    // from a row or the whole panel moving.
    let mut list = col().key("rows").w_full().px(6.0).pb(8.0).on_layout_tx(|r: &mut Rail, rect, tx| {
        r.rows_y = rect[1];
        tx.live_only();
    });
    for (tool, problem) in r.board.problems() {
        list = list.child(problem_card(p, tool, problem));
    }
    if rows.is_empty()
        && let Some(empty) = empty_state(p, k, &say::Empty::of(&r.board, r.now))
    {
        list = list.child(empty);
    }

    // Only a live wait is the next decision; one on an offline feed may have moved on.
    let next_live = r.board.next_decision().filter(|s| !s.stale);
    let next = next_live.map(|s| s.key.clone());
    // With one agent tool on screen, its name on every row is noise. A Rex row keeps it: it
    // names the program that reported.
    let one_tool = rows.first().is_some_and(|first| !matches!(first.key.tool, Tool::Rex | Tool::Demo) && rows.iter().all(|s| s.key.tool == first.key.tool));
    let dirs: Vec<String> = rows.iter().map(|s| untilde(&s.dir, &r.home)).collect();
    let places: BTreeMap<&Key, String> = rows.iter().map(|s| &s.key).zip(ward_core::place_names(&dirs)).collect();
    // The row under the pointer keeps its height; one that left its place leaves a blank there.
    let held = r.hold.as_ref().and_then(|h| h.row.as_ref());
    let blank = held.filter(|h| !held_in_place(r, h));
    let mut i = 0;
    for section in Section::ALL {
        let of_section = || rows.iter().filter(|s| Section::of(s.state()) == Some(section));
        // `None` is the held row's blank.
        let mut items: Vec<Option<&Session>> = of_section().copied().map(Some).collect();
        if let Some(h) = blank.filter(|h| h.section == section) {
            let at = h.next.as_ref().and_then(|n| items.iter().position(|s| s.is_some_and(|s| s.key.id == *n)));
            items.insert(at.unwrap_or(items.len()), None);
        }
        if items.is_empty() {
            continue;
        }
        // The header counts the rows that need you; they sit first, under it, with no title.
        if section != Section::NeedsYou && of_section().next().is_some() {
            list = list.child(section_header(p, k, section, of_section().count(), reduced, i, rows.len()));
        }
        for (n, s) in items.into_iter().enumerate() {
            if n > 0 {
                list = list.child(el().h(1.0).mx(10.0).fill(p.line));
            }
            let Some(s) = s else {
                let h = blank.expect("a blank only for the held row");
                list = list.child(el().key(format!("held-{}", h.id)).w_full().h(h.h));
                continue;
            };
            let is_next = next.as_ref() == Some(&s.key);
            let item = session_row(r, p, k, (s, &places[&s.key]), (is_next, one_tool), reduced, i, rows.len());
            let mut item = watch_row(item, &s.key.id, is_next);
            if let Some(h) = held.filter(|h| h.id == s.key.id && h.section == section) {
                item = item.min_h(h.h);
            }
            list = list.child(item);
            i += 1;
        }
    }

    let mut content = col().key("panel-face").child(header(r, p, k, reduced)).child(
        col()
            .key(LIST_SCROLL)
            .w_full()
            .max_h(list_h)
            .on_layout_tx(|r: &mut Rail, rect, tx| {
                let below = r.below_fold();
                r.list_view = Some(rect);
                if r.below_fold() == below {
                    tx.live_only();
                }
            })
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(14.0)
            .child(list),
    );
    if let Some(next) = next_live {
        content = content.child(footer(p, r.layout, &next.title, r.next_out, r.below_fold()));
    }
    // Quench: Deny on a destructive command sends a shockwave across the panel from the click.
    if let Some(data) = r.flares.iter().filter(|_| !reduced).rev().find_map(|f| match f.kind {
        FlareKind::Quench { at } => Some(shot(at, f.start, p.danger)),
        _ => None,
    }) {
        content = content.child(fill(gfx::slot(gfx::SHOCK, data)).key("shock").effect_backdrop(true));
    }
    let anchor = match (r.layout, r.left) {
        (LayoutMode::Hud, _) => Vec2::new(1.0, 0.0),
        (LayoutMode::EdgeRail, true) => Vec2::new(0.0, 0.5),
        (LayoutMode::EdgeRail, false) => Vec2::new(1.0, 0.5),
    };
    shell(p.surface, p.edge, "panel", 10.0, content)
        .w(PANEL_W)
        .hit()
        .hover_delays(Duration::ZERO, Duration::from_millis(220))
        .on_hover_change(|r: &mut Rail, hover, tx| {
            r.hovered = hover;
            r.hold_panel(hover);
            // An open text box keeps the panel open; closing it closes the panel if the pointer left.
            r.open = hover || r.draft.is_some();
            tx.unclipped_flights();
        })
        .transition(Transition::scale_anchor(0.94, anchor).combined(Transition::opacity()).springs(pair::GLIDE))
}

/// Why a feed shows nothing, and the fix, at the top of the list. A command in the fix reads in
/// OpenMono, so it can be typed as shown.
fn problem_card(p: Palette, tool: Tool, problem: &ward_core::Problem) -> El {
    let mut card = col()
        .key(format!("problem-card-{tool:?}"))
        .w_full()
        .mt(6.0)
        .px(10.0)
        .py(9.0)
        .gap(3.0)
        .radius(6.0)
        .fill(p.raised)
        .role("status")
        .label(format!("{}: {}", problem.what, problem.fix.as_deref().unwrap_or_default()))
        .child(
            row().gap(6.0).center_y().child(pixel_glyph(&STALE, 2.0, p.muted)).child(
                text(problem.what.clone()).key(format!("problem-{tool:?}")).font(META).color(p.ink).wrap().grow(1.0).min_w(0.0),
            ),
        );
    if let Some(fix) = &problem.fix {
        card = card.child(text(fix.clone()).key(format!("problem-fix-{tool:?}")).font(META).color(p.muted).wrap().pl(16.0).w_full());
    }
    card
}

/// The panel with no rows. With a feed live: what is live and what will show here. With none:
/// the dot grid and how to connect a tool. Both offer the demo ask. With a problem card or a feed
/// still connecting, nothing: those already say why the panel is empty.
fn empty_state(p: Palette, k: &Kit, empty: &say::Empty) -> Option<El> {
    // One control in both states, so the demo reads as the same offer.
    let demo = || {
        row().w_full().center().child(kit_button(k, "demo-button".into(), say::DEMO, ButtonVariant::Neutral).on_press(|r: &mut Rail| {
            let now = r.now;
            r.show_demo(now);
        }))
    };
    let out = col().key("empty").w_full();
    Some(match empty {
        say::Empty::Live(tools) => out
            .mt(18.0)
            .gap(4.0)
            .pb(14.0)
            .child(row().w_full().center().child(text(say::Empty::live_line(tools)).key("empty-live").font(META).color(p.ink)))
            .child(row().w_full().center().child(text(say::ASKS_SHOW_HERE).key("empty-asks").font(META).color(p.muted)))
            .child(demo().mt(8.0)),
        say::Empty::Setup => out
            .mt(8.0)
            .gap(10.0)
            .pb(14.0)
            .child(
                row()
                    .key("empty-dots")
                    .w_full()
                    .h(84.0)
                    .center()
                    .radius(6.0)
                    .fill(p.surface)
                    .shader(fx::dots(p.faint, 0.5))
                    .child(row().size(23.0, 23.0).center().fill(p.surface).child(pixel_glyph(&IDLE, 3.0, p.muted))),
            )
            .child(
                row()
                    .key("empty-hint")
                    .label(format!("{} {}", say::SETUP_HINT, say::DOCTOR))
                    .w_full()
                    .gap(5.0)
                    .center()
                    .child(text(say::SETUP_HINT).font(META).color(p.muted))
                    .child(row().px(5.0).h(18.0).center().radius(4.0).fill(p.raised).child(text(say::DOCTOR).font(MONO).color(p.ink))),
            )
            .child(demo()),
        say::Empty::Quiet => return None,
    })
}

/// Line 1: the count of what needs you, or the board's state in words; today's stats are its
/// tooltip when the owner's switch says so. Line 2, only for a feed that is not live: its chip.
fn header(r: &Rail, p: Palette, k: &Kit, reduced: bool) -> El {
    let h = say::Header::of(&r.board, r.now);
    let mut readout = row().key("header-status").role("status").label(h.label()).gap(7.0).center_y();
    if say::WAIT_STAT_TOOLTIP
        && let Some(stat) = wait_stat(&r.waits, local_day(r.now))
    {
        readout = readout.help(stat);
    }
    if h.count > 0 {
        readout = readout
            .child(
                RollingText::new("header-count", h.count.to_string())
                    .font(TextStyle::new(16.0, 600.0).mono().lh(20.0).features("'tnum' 1"))
                    .color(p.accent_ink)
                    .duration(0.24)
                    .reduced_motion(reduced)
                    .build(k),
            )
            .child(text(h.words).font(HEAD).color(p.ink));
    } else {
        readout = readout.child(text(h.words).font(HEAD).color(if h.muted() { p.muted } else { p.ink }));
    }
    let mut out = col().w_full().border_sides([0.0, 0.0, 1.0, 0.0], p.line).child(row().key("header").w_full().h(42.0).px(16.0).center_y().child(readout));
    if !h.feeds.is_empty() {
        let feeds = row().key("header-feeds").w_full().px(16.0).pb(10.0).gap(12.0).flex_wrap().center_y().children(h.feeds.iter().map(|note| feed_chip(p, note)));
        out = out.child(feeds);
    }
    out
}

/// A feed that is not live: its mark and name, then what it is doing. An offline feed is the one
/// feed state worth reading: its glyph and words in full ink.
fn feed_chip(p: Palette, note: &say::FeedNote) -> El {
    let tool = note.tool;
    let chip = row()
        .key(format!("feed-{tool:?}"))
        .center_y()
        .gap(5.0)
        .label(note.label())
        .help(format!("{} · {}", tool.label(), note.why))
        .child(icon(mark(tool, p.dark), 11.0).color(p.faint))
        .child(text(tool.label()).font(SMALL).color(p.muted));
    match note.feed {
        say::Feed::Connecting | say::Feed::Live => chip.child(text(note.words()).font(SMALL).color(p.faint)),
        say::Feed::Offline { .. } | say::Feed::PartlyOffline | say::Feed::Stopped(_) => chip.child(pixel_glyph(&STALE, 2.0, p.muted)).child(text(note.words()).font(SMALL).color(p.ink)),
    }
}

#[allow(clippy::too_many_arguments)]
/// A section's title and how many rows it shows, from live feeds or offline ones.
fn section_header(p: Palette, k: &Kit, section: Section, count: usize, reduced: bool, i: usize, n: usize) -> El {
    let header = row()
        .key(format!("section-{}", section.id()))
        .w_full()
        .px(10.0)
        .pt(12.0)
        .pb(4.0)
        .gap(6.0)
        .center_y()
        .child(text(section.title()).font(SECTION).color(p.muted))
        .child(RollingText::new(format!("section-count-{}", section.id()), count.to_string()).font(AGE).color(p.faint).duration(0.24).reduced_motion(reduced).build(k));
    text_entrance(header, i, n)
}

/// When `s`'s ask was armed, while it waits for its confirm and is still `dangerous`.
fn armed_at(r: &Rail, s: &Session, dangerous: bool) -> Option<f64> {
    match r.replies.get(s.top_ask()?.reply.as_ref()?.request()) {
        Some(ReplyStep::Confirm { until, .. }) if dangerous => Some(until - CONFIRM_S),
        _ => None,
    }
}

/// The fire on `s`'s row: burning while armed, then cooling out. None under Reduce Motion.
fn burn_data(r: &Rail, s: &Session, dangerous: bool, reduced: bool, light: bool) -> Option<[f32; 4]> {
    if reduced {
        return None;
    }
    if let Some(armed) = armed_at(r, s, dangerous) {
        return Some(gfx::burn(armed, None, light));
    }
    r.flares.iter().rev().find_map(|f| match f.kind {
        FlareKind::Cool { armed } if f.session == s.key.id => Some(gfx::burn(armed, Some(f.start), light)),
        _ => None,
    })
}

/// A diff line's text: 11 pt OpenMono, as typed.
const DIFF: TextStyle = TextStyle::new(11.0, 400.0).mono().lh(15.0).features("'calt' 0");
/// A diff shows this many lines in the row; the session has the rest.
const DIFF_ROWS: usize = 12;
/// A diff line wraps to at most this many lines, about 240 characters.
const DIFF_WRAP: usize = 6;
/// The width a diff line's text gets: the row's text column less the line's padding and mark.
const DIFF_W: f32 = PANEL_W - 2.0 * 6.0 - 2.0 * 10.0 - MARK_W - LANE_GAP - 2.0 * 6.0 - 8.0 - 6.0;

/// The last paragraph of what the agent said: the words right before its call.
fn last_words(said: &str) -> &str {
    said.rsplit("\n\n").next().unwrap_or(said).trim()
}

/// Why the agent asks: its last words on two lines behind a quote bar, and what the
/// row hides (a cut command, a diff) at its end. A click unfolds the whole turn: the prompt, every
/// word of the turn, and (under the request) the diff.
fn why(p: Palette, s: &Session, ask: &Ask, c: &Context, (change, all, hides): (Option<&Change>, bool, bool)) -> El {
    let id = &s.key.id;
    let mut hint = String::new();
    if let Some(change) = change {
        hint = format!("+{} −{}", change.added, change.removed);
    } else if hides {
        hint = "full command".to_owned();
    }
    let toggle = if all { "Less".to_owned() } else if hint.is_empty() { "More".to_owned() } else { hint };
    let mut body = col().w_full().gap(4.0).grow(1.0).min_w(0.0);
    if all && let Some(asked) = &c.asked {
        body = body.child(text(format!("You: {asked}")).key(format!("asked-{id}")).font(META).color(p.faint).max_lines(2).w_full());
    }
    if let Some(said) = &c.said {
        let words = if all { said.clone() } else { last_words(said).to_owned() };
        let mut t = text(words).key(format!("said-{id}")).font(PROSE).color(p.muted).w_full();
        t = if all { t.max_lines(12) } else { t.max_lines(2) };
        body = body.child(t);
    } else if !all && let Some(asked) = &c.asked {
        body = body.child(text(format!("You: {asked}")).key(format!("asked-{id}")).font(PROSE).color(p.muted).max_lines(1).w_full());
    }
    let ask_id = ask.id.clone();
    let label = if all { "Fold the turn" } else { "Show why it asks" };
    let card = format!("ask-card-{id}");
    row()
        .key(format!("why-{id}"))
        .w_full()
        .gap(8.0)
        .pl(10.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], p.line)
        .child(body)
        .child(text(toggle).key(format!("why-toggle-{id}")).font(SMALL).color(if all { p.faint } else { p.accent_ink }))
        .role("button")
        .label(label)
        .on_press_tx(move |r: &mut Rail, tx: &mut Tx| {
            r.toggle_context(&ask_id);
            r.unfolded_by_press(card.clone(), tx);
        })
}

/// A file change the way OpenCode's session view shows one: the file and its counts, then the
/// lines on a dark inset, added ones green and removed ones red.
fn diff_view(p: Palette, id: &str, change: &ward_core::context::Change) -> El {
    let (dir, file) = change.path.rsplit_once('/').map_or(("", change.path.as_str()), |(d, f)| (d, f));
    let head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(file.to_owned()).font(META).color(p.ink).truncate().shrink().min_w(0.0))
        .child(text(ward_core::place_name(dir)).font(META).color(p.faint).truncate().grow(1.0).min_w(0.0))
        .child(text(format!("+{}", change.added)).font(SMALL).color(p.success))
        .child(text(format!("−{}", change.removed)).font(SMALL).color(p.danger));
    let mut lines = col().w_full().py(4.0).radius(4.0).fill(p.raised);
    for (i, line) in change.lines.iter().take(DIFF_ROWS).enumerate() {
        let (mark, body, ink, tint) = match line {
            DiffLine::Add(t) => ("+", t.clone(), p.ink, Some(p.success.alpha(0.14))),
            DiffLine::Del(t) => ("−", t.clone(), p.ink, Some(p.danger.alpha(0.14))),
            DiffLine::Same(t) => (" ", t.clone(), p.muted, None),
            // Where the hunk goes (`@@ fn alpha`): two patches with the same lines differ here.
            DiffLine::Hunk(t) => (" ", format!("@@ {t}"), p.faint, None),
            DiffLine::Gap => ("⋯", String::new(), p.faint, None),
        };
        // A long line wraps, so its tail shows; past DIFF_WRAP lines it is cut, and the ask
        // opens the session instead of Allow (`shows_whole`).
        let body = text(body).key(format!("diff-line-{id}-{i}")).font(DIFF).color(ink).wrap_anywhere().max_lines(DIFF_WRAP).grow(1.0).min_w(0.0);
        let mut l = row().w_full().px(6.0).gap(6.0).child(text(mark).font(DIFF).color(p.faint).w(8.0)).child(body);
        if let Some(tint) = tint {
            l = l.fill(tint);
        }
        lines = lines.child(l);
    }
    let mut out = col().key(format!("diff-{id}")).w_full().gap(4.0).child(head).child(lines);
    let shown = change.lines.len().min(DIFF_ROWS);
    if change.lines.len() > shown || change.added + change.removed > change.lines.iter().filter(|l| matches!(l, DiffLine::Add(_) | DiffLine::Del(_))).count() {
        out = out.child(text("More lines in the session").font(SMALL).color(p.faint));
    }
    out
}

/// `slot` stretched over its parent.
fn fill(slot: El) -> El {
    slot.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

#[allow(clippy::too_many_arguments)]
fn session_row(r: &Rail, p: Palette, k: &Kit, (s, folder): (&Session, &str), (is_next, one_tool): (bool, bool), reduced: bool, i: usize, n: usize) -> El {
    let state = s.state();
    let id = &s.key.id;
    let verdict = r.judge(s);
    let burn = burn_data(r, s, verdict.dangerous(), reduced, !k.dark);
    let when = s.waiting_since().unwrap_or(s.since);
    let dismissable = matches!(state, State::Done | State::Error);
    let color = p.mark(state, s.stale);
    // A down feed's row reads as old: its title and request go muted, its mark dims.
    let (title_ink, body_ink) = if s.stale { (p.muted, p.muted) } else { (p.ink, p.ink) };

    // The status mark: the strip's glyph flies into it.
    let mark = if state == State::Running && !s.stale && !reduced {
        Spinner::new().size(10.0).color(color).build(k)
    } else {
        let (pattern, color) = session_mark(p, s, verdict.dangerous());
        mark_glyph(pattern, color)
    };
    // An answered ask's glyph dissolves in the lane; the new mark takes the lane after it.
    let lane = col().key(format!("lane-{id}")).w(MARK_W).h(18.0).center();
    let mark = flying(mark, format!("mark-{id}"), id);
    let lane = match dissolving(r, id, reduced) {
        Some(d) => lane.instant_changes().child(hidden(mark)).child(dissolve(d, p, (MARK_W, 18.0), MARK_PITCH, MARK_PITCH)),
        None => lane.child(mark),
    };

    // Title line: the title, then the next marker and the age at the end.
    let age_text = RollingText::new(format!("age-{id}"), age(r.now, when))
        .font(AGE)
        .color(p.muted)
        .duration(0.24)
        .trailing()
        .reduced_motion(reduced)
        .build(k);
    let mut age_slot = row().key(format!("status-{id}")).h(18.0).center_y().justify_end();
    // On hover the age gives way to the row's actions: a message for a live session the rail
    // can message, and Clear for a done or failed row. A permission's own reason box is its
    // message, so it has no second, look-alike button.
    let mut actions = Vec::new();
    let permission = matches!(r.answerable(&s.key), Some(Reply { shape: Shape::Permission { .. }, .. }));
    let prompt = r.messageable(s);
    if let Some(to) = prompt.filter(|_| !permission) {
        let target = DraftTarget::message(to.clone());
        actions.push(
            draft_button(k, &icons::SPEECH_BUBBLE, "Message this session", target)
                .key(format!("prompt-{id}")),
        );
    }
    if dismissable {
        let key = s.key.clone();
        let close = IconButton::new(k.glyph.close)
            .control_size(ControlSize::Small)
            .variant(IconButtonVariant::GhostMuted)
            .label("Clear")
            .on_press(move |r: &mut Rail| r.board.dismiss(&key))
            .build(k);
        actions.push(close.key(format!("close-{id}")).focusable(false));
    }
    if actions.is_empty() {
        age_slot = age_slot.child(age_text);
    } else {
        let n = actions.len() as f32;
        let tools = row().key(format!("actions-{id}")).gap(2.0).center_y().children(actions);
        age_slot = age_slot
            .w(ACTION_W * n + 2.0 * (n - 1.0) - 4.0)
            .child(age_text.group_opacity(1.0, 0.0))
            .child(tools.pin(None, Some(-3.0), Some(-4.0), None).group_opacity(0.0, 1.0));
    }
    let mut title_line = row().w_full().h(18.0).center_y().gap(8.0);
    if s.key.tool == Tool::Demo {
        // The demo stays labelled, before and after its answer, so it never reads as a real ask.
        title_line = title_line.child(row().px(4.0).h(16.0).center().radius(4.0).fill(p.raised).child(text("DEMO").key("demo-badge").font(SMALL.mono()).color(p.accent_ink)));
    }
    title_line = title_line.child(text(s.title.clone()).font(TITLE).color(title_ink).truncate().help(s.title.clone()).grow(1.0).min_w(0.0));
    title_line = title_line.child(age_slot);

    // Meta line: tool and folder, and the state's word at the end. A row from an offline feed
    // says nothing more: it is muted, and the header's chip says the feed is offline.
    let meta = if one_tool { folder.to_owned() } else { format!("{} · {folder}", source(s)) };
    let mut meta_line = row().w_full().center_y().gap(8.0);
    if s.key.tool != Tool::Demo {
        meta_line = meta_line.child(tool_mark(p, s.key.tool).key(format!("tool-mark-{id}")));
    }
    meta_line = meta_line.child(text(meta).key(format!("meta-{id}")).font(META).color(p.muted).truncate().grow(1.0).min_w(0.0));
    if let Some(word) = state_word(state) {
        meta_line = meta_line.child(text(word).font(META).color(p.faint));
    }

    // Keyed, so the effect slots that come and go beside it never remount it.
    let mut detail = col().key(format!("detail-{id}")).grow(1.0).min_w(0.0).gap(2.0).child(title_line).child(meta_line);
    if state == State::Done
        && let Some(summary) = &s.summary
    {
        // What the run did, in one line; the session itself has the rest.
        // The demo's line says what a real agent would have done: it wraps, so it reads whole.
        let lines = if s.key.tool == Tool::Demo { 2 } else { 1 };
        detail = detail.child(text(summary.clone()).key(format!("summary-{id}")).font(META).color(p.muted).max_lines(lines).help(summary.clone()).w_full());
    }
    if let Some(denied) = &s.denied {
        // The session works on without the command: say so, in the summary's style.
        let line = denied.line();
        detail = detail.child(text(line.clone()).key(format!("denied-{id}")).font(META).color(p.muted).max_lines(1).help(line).w_full());
    }
    if let Some(line) = r.repo_rules.get(&s.key) {
        detail = detail.child(text(line.clone()).key(format!("repo-rule-{id}")).font(META).color(p.muted).max_lines(1).help(line.clone()).w_full());
    }
    if let Some(message) = &s.detail {
        // The red mark says it failed; the message stays neutral, as in OpenCode's sidebar.
        detail = detail.child(text(message.clone()).font(CODE).color(p.muted).truncate().help(message.clone()).mt(2.0));
    }
    // What a finished or failed run changed, after what it said or why it failed.
    // After its Undo, the row says how it went and names the safety checkpoint instead.
    if matches!(state, State::Done | State::Error) {
        if let Some((line, help)) = r.undone.get(&s.key) {
            detail = detail.child(text(line.clone()).key(format!("undone-{id}")).font(META).color(p.muted).max_lines(1).help(help.clone()).w_full().mt(4.0));
        } else if let Some(changes) = r.diff_stats.get(&s.key) {
            detail = detail.child(changes_line(p, k, s, &changes.stat, r.undo_armed.contains_key(&s.key)));
        }
    }
    if let Some(ask) = s.top_ask() {
        // The request as typed, indented under the title. Two lines at most, so a question reads
        // whole and a long command keeps its row short.
        // A command sits on its own dark inset, as code does in OpenCode; a question is prose
        // behind a quote bar.
        let context = r.context(&ask.id);
        let all = r.shows_all(s);
        let request = if ask.kind == AskKind::Input {
            text(ask.summary.clone()).key(format!("ask-{id}")).color(body_ink).max_lines(2).help(ask.summary.clone()).w_full().font(PROSE).pl(10.0).border_sides([0.0, 0.0, 0.0, 1.0], p.line)
        } else {
            let shown = request_text(&ask.summary, &s.dir);
            let mut t = text(shown.clone()).key(format!("ask-{id}")).color(body_ink).help(ask.summary.clone()).w_full();
            if !all {
                t = t.max_lines(2);
            }
            t.font(CODE).wrap_anywhere().no_wrap_ranges(whole_tokens(&shown, code_fits)).px(8.0).py(5.0).radius(4.0).fill(p.raised)
        };
        // A destructive command keeps a quiet danger hairline at rest, and heat haze over it
        // while it burns.
        let request = if verdict.dangerous() {
            let kinds = say::destructive(&verdict.danger);
            let mut inset = col()
                .key(format!("inset-{id}"))
                .w_full()
                .gap(4.0)
                .child(text(kinds).key(format!("danger-{id}")).font(SMALL).color(p.danger).truncate().w_full())
                .child(request.border(1.0, p.danger.alpha(0.4)));
            if let Some(burn) = burn {
                inset = inset.child(fill(gfx::slot(gfx::HAZE, burn)).key(format!("haze-{id}")).effect_backdrop(true).effect_bleed(4.0));
            }
            inset
        } else {
            request
        };
        let mut ask_block = col().key(format!("ask-card-{id}")).w_full().mt(5.0).gap(8.0);
        if let Some(c) = context {
            ask_block = ask_block.child(why(p, s, ask, c, (r.change_of(s), all, r.hides_text(s))));
        }
        // The ask's body: the request and its change, which must all show before Allow.
        let body_key = format!("ask-body-{id}");
        let mut body = col().key(body_key.clone()).w_full().gap(8.0).child(request);
        if let Some(change) = r.change_of(s).filter(|_| all) {
            body = body.child(diff_view(p, id, change));
        }
        // Nothing is allowed unseen: the panel's view is shorter than a tall ask, so until every
        // point of a destructive command or a file change has shown in it, Allow says Review.
        let unseen = match (r.answerable(&s.key), r.body(s)) {
            (Some(reply @ Reply { shape: Shape::Permission { .. }, .. }), Some(content)) if verdict.watched && !r.seen_whole(reply.request(), content) => {
                Some((reply.request().to_owned(), r.seen_in(Pane::Row, reply.request(), content)))
            }
            _ => None,
        };
        let mut review = None;
        if let Some((request, seen)) = unseen {
            review = (!shows_now(LIST_SCROLL, &body_key)).then(|| seen.unseen_from());
            let content = seen.body;
            body = watch_seen::<Rail>(body, LIST_SCROLL, move |r, shown, height, clock, _| r.showed(&request, (Pane::Row, content), shown, height, clock));
        }
        ask_block = ask_block.child(body);
        let step = r.answerable(&s.key).and_then(|reply| r.replies.get(reply.request()));
        match r.answerable(&s.key) {
            Some(reply @ Reply { shape: Shape::Permission { .. }, .. }) => {
                let held = r.held.get(reply.request());
                let repo = r.repo_rule(s, &verdict).filter(|_| review.is_none());
                ask_block = ask_block.child(arrival(reply, reply_buttons(p, k, s, (reply, r.always(&s.key, &verdict), verdict.gate, review), step, (held, burn.is_some(), repo.as_deref(), verdict.dangerous()))));
                ask_block = with_draft(ask_block, r, p, k, &DraftTarget::Reason { to: reply.clone() });
            }
            Some(reply @ Reply { shape: Shape::Question { choices, custom, .. }, .. }) => {
                let jump = r.board.jump(s);
                ask_block = ask_block.child(arrival(reply, question_row(p, k, s, (reply, choices, *custom), step, (r.opener, jump))));
                ask_block = with_draft(ask_block, r, p, k, &DraftTarget::Text { to: reply.clone() });
            }
            // No buttons here (a T3 Code file change, a form with several questions, a tool the
            // rail cannot reach): say where it is answered.
            None if !s.stale => {
                let line = if matches!(r.board.jump(s), Jump::None) { "Answer it where the session runs" } else { "Open session to answer" };
                ask_block = ask_block.child(text(line).key(format!("unanswerable-{id}")).font(SMALL).color(p.muted));
            }
            None => {}
        }
        detail = detail.child(ask_block);
    }
    if let Some((message, _)) = r.jump_errors.get(id) {
        let line = format!("Could not open: {message}");
        detail = detail.child(text(line.clone()).key(format!("jump-error-{id}")).font(SMALL).color(p.danger).truncate().help(line).mt(4.0));
    }
    if let Some(note) = r.notes.get(id) {
        detail = detail.child(text(*note).key(format!("note-{id}")).font(SMALL).color(p.danger).max_lines(2).help(*note).w_full().mt(4.0));
    }
    if let Some(step) = r.prompts.get(id) {
        let key = format!("prompt-status-{id}");
        let quiet = |line: &'static str| text(line).key(key.clone()).font(SMALL).color(p.muted).truncate().help(line);
        let status = match step {
            PromptStep::Sending => quiet(say::SENDING),
            PromptStep::Sent { .. } => quiet("Sent"),
            PromptStep::Failed(message) => send_failure(p, (format!("prompt-failure-{id}"), key.clone()), say::MESSAGE_NOT_SENT, message, 1),
        };
        detail = detail.child(status.mt(4.0));
    }
    if let Some(to) = prompt {
        detail = with_draft(detail, r, p, k, &DraftTarget::message(to.clone()));
    }
    // Nothing counts as seen before it has faded in ([`Rail::showed`]).
    let session = id.clone();
    let detail = text_entrance(detail, i, n).on_mount(move |r: &mut Rail, tx| {
        r.drawn.insert(session.clone(), tx.clock() + text_drawn_s(i, n));
        tx.live_only();
    });

    let mut item = row()
        .key(format!("row-{id}"))
        .w_full()
        .radius(6.0)
        .px(10.0)
        .py(9.0)
        .gap(LANE_GAP)
        .hover_fill(p.hover)
        .hover_group();
    // Ignition: the armed row becomes a card with a danger edge; flames rise inside it from its
    // foot, behind the text, and a warm glow rings it. Under Reduce Motion the edge alone says so.
    if burn.is_some() || (reduced && armed_at(r, s, verdict.dangerous()).is_some()) {
        item = item.fill(p.raised).border(1.0, p.danger.alpha(if reduced { 1.0 } else { 0.7 }));
    }
    if let Some(burn) = burn {
        if !k.dark {
            // A warm ember at half strength: the flames read as fire, and the white card stays clean.
            let ember = Color { r: 0.35, g: 0.10, b: 0.03, a: 1.0 };
            item = item.child(
                el().key(format!("hearth-{id}")).pin(Some(0.0), None, Some(0.0), Some(0.0)).h(gfx::FLAME_H).radius(6.0).a11y_hidden().shader(fx::hearth(ember, 0.45, burn)),
            );
        }
        item = item
            .child(fill(gfx::slot(gfx::GLOW, burn)).key(format!("glow-{id}")).radius(6.0).effect_bleed(gfx::GLOW_REACH + 8.0))
            .child(gfx::slot(gfx::FIRE, burn).key(format!("fire-{id}")).pin(Some(0.0), None, Some(0.0), Some(0.0)).h(2.0).effect_bleed(gfx::FLAME_H + 24.0));
    }
    // Discharge: the answer went out; a ripple sweeps the row from the click, in the row's
    // rounded shape and behind its text, so a "Sending…" over it keeps its contrast.
    if let Some(at) = r.flares.iter().filter(|_| !reduced).rev().find_map(|f| match f.kind {
        FlareKind::Discharge { at } if f.session == *id => Some(shot(at, f.start, p.accent)),
        _ => None,
    }) {
        item = item.child(fill(gfx::slot(gfx::RIPPLE, at)).radius(6.0).key(format!("ripple-{id}")));
    }
    item = if r.left { item.child(lane).child(detail) } else { item.child(detail).child(lane) };

    let jump = r.board.jump(s);
    let title = s.title.clone();
    let opener = r.opener;
    let key = s.key.clone();
    let left = s.key.clone();
    let held = s.key.clone();
    let mut freshness = if s.stale { format!(", {}", say::OFFLINE) } else { String::new() };
    if is_next {
        freshness.push_str(", next decision");
    }
    col().key(format!("item-{id}")).w_full().child(
        item.role("button")
            .label(format!("{}: {}{freshness}", s.title, state_label(state)))
            .on_press(move |_: &mut Rail| opener(&jump, &title))
            .on_secondary_press(move |r: &mut Rail, _, _| r.board.dismiss(&key))
            .on_hover_change(move |r: &mut Rail, hover, _| {
                if !hover {
                    r.leave_row(&left);
                }
            })
            .on_pointer_move_local(move |r: &mut Rail, p, tx| {
                if !r.hold_row(&held, p.window_y - p.y, p.h) {
                    tx.live_only();
                }
            })
            .transition(Transition::opacity()),
    )
}

/// The width a command's text gets in its inset: the panel less the list's, the row's and the
/// inset's padding, the status lane and the destructive hairline.
const CODE_W: f32 = PANEL_W - 2.0 * 6.0 - 2.0 * 10.0 - MARK_W - LANE_GAP - 2.0 * 8.0 - 2.0;

/// A command token fits on one line of its inset.
fn code_fits(token: &str) -> bool {
    rune::text::measure(token, &[], CODE, None).0 <= CODE_W
}

/// The byte ranges of `text`'s space-separated tokens that `fits` one line, where a line must not
/// break: a command then wraps only at spaces, so `--hard` never splits after its `--`. A token
/// too long for a line gets no range, so it still breaks anywhere. The text itself, and so what
/// a user copies, stays as typed.
pub fn whole_tokens(text: &str, fits: impl Fn(&str) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                if fits(&text[s..i]) {
                    out.push(s..i);
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// A small icon button's side.
const ACTION_W: f32 = 24.0;
/// An option's label is cut to this many characters; its full text is the button's help.
const CHOICE_CHARS: usize = 24;

fn kit_button(k: &Kit, key: String, label: &str, variant: ButtonVariant) -> El {
    Button::new(label).variant(variant).control_size(ControlSize::Small).build(k).key(key).label(label).focusable(false)
}

/// A small ghost icon button that opens (or closes) a text box.
fn draft_button(k: &Kit, glyph: &'static Icon, label: &str, target: DraftTarget) -> El {
    IconButton::new(glyph)
        .control_size(ControlSize::Small)
        .variant(IconButtonVariant::GhostMuted)
        .label(label)
        .on_press_tx(move |r: &mut Rail, tx: &mut Tx| r.press_draft(target.clone(), tx.clock()))
        .build(k)
        .help(label)
        .focusable(false)
}

/// What a finished run changed, as a mono badge (`+142 -38 · 4f`: added lines in the diff's
/// green, removed in its red, files muted), and Undo, which rolls it back on its second press.
fn changes_line(p: Palette, k: &Kit, s: &Session, stat: &str, armed: bool) -> El {
    let id = &s.key.id;
    let mut badge = row().key(format!("diff-stat-{id}")).px(5.0).h(18.0).gap(5.0).center_y().radius(4.0).fill(p.raised).label(stat.to_owned()).help(stat.to_owned());
    for word in stat.split_whitespace() {
        let ink = match word.chars().next() {
            Some('+') => p.success,
            Some('-') => p.danger,
            _ => p.muted,
        };
        badge = badge.child(text(word.to_owned()).font(MONO).color(ink).a11y_hidden());
    }
    let key = s.key.clone();
    let variant = if armed { ButtonVariant::Submit } else { ButtonVariant::Neutral };
    let undo = kit_button(k, format!("undo-{id}"), if armed { say::CONFIRM_UNDO } else { say::UNDO }, variant)
        .help(say::undo_help(stat))
        .on_press_tx(move |r: &mut Rail, tx: &mut Tx| {
            if let Some(until) = r.press_undo(&key, tx.clock()) {
                tx.wake_at(until);
            }
        });
    row().key(format!("changes-{id}")).w_full().mt(4.0).gap(8.0).center_y().child(badge).child(el().grow(1.0)).child(undo)
}

/// `Allow once`, `Always` (when the permission offers patterns to save), `Deny` and the
/// deny-with-a-reason button under a permission, and why the last send failed. `review`: part of the ask's body has not shown, from that point on, so
/// Allow says Review, moves the list to show it, and Always waits.
/// `held`: a Deny went out while an allow was armed, so that button keeps its armed face,
/// dimmed, until the ask clears. `on_fire`: the row burns, so the buttons sit on a solid chip
/// over the flames. `repo`: the rule Allow repo saves, when offered: a quiet button after the others that
/// wraps to its own line when they fill the row. `dangerous`: the ask is destructive
/// ([`Rail::dangerous`]).
fn reply_buttons(p: Palette, k: &Kit, s: &Session, (reply, always, gate, review): (&Reply, &[String], AllowGate, Option<u32>), step: Option<&ReplyStep>, (held, on_fire, repo, dangerous): (Option<&Answer>, bool, Option<&str>, bool)) -> El {
    let id = &s.key.id;
    let sending = matches!(step, Some(ReplyStep::Sending(_)));
    let held = held.filter(|_| matches!(step, Some(ReplyStep::Sending(Answer::Deny { .. }))));
    let review = review.filter(|_| !sending);
    let (allow_text, allow_armed) = if review.is_some() { (say::allow_rest(AllowGate::Review), false) } else { say::face(step, held, Answer::Allow, say::allow_rest(gate)) };
    let always = if review.is_some() { &[] } else { always };
    let deny_text = say::deny(step);

    // Rune kit's own buttons, all Neutral. The first click on an allow button arms it: it turns
    // into the light Submit button and says "Yes, allow", and the second click commits.
    let variant = |armed: bool| if armed { ButtonVariant::Submit } else { ButtonVariant::Neutral };
    // As wide as its longest label, so the buttons after it stay put when it arms.
    let mut allow = kit_button(k, format!("allow-{id}"), allow_text, variant(allow_armed)).min_w(say::ALLOW_W);
    if gate == AllowGate::Open {
        allow = allow.help(say::OPEN_SESSION_HELP);
    }
    let mut always_button = (!always.is_empty()).then(|| {
        let (text, armed) = say::face(step, held, Answer::AllowAlways, say::ALWAYS);
        let key = s.key.clone();
        kit_button(k, format!("always-{id}"), text, variant(armed))
            .min_w(say::ALWAYS_W)
            .help(say::always_rule(always))
            .on_press_tx(move |r: &mut Rail, tx: &mut Tx| {
                if let Some(until) = r.press_always(&key, tx.clock(), pressed_at(tx)) {
                    tx.wake_at(until);
                }
            })
    });
    // While a destructive command burns, Deny, the way out, keeps a solid face over the flames.
    // In light mode the armed Submit is already near-black, so a Contrast Deny would read as a
    // second armed button: Deny stays Neutral (white) there.
    let burning = allow_armed && dangerous;
    let deny_variant = if burning && k.dark { ButtonVariant::Contrast } else { ButtonVariant::Neutral };
    let mut deny = kit_button(k, format!("deny-{id}"), deny_text, deny_variant);
    let mut reason = draft_button(k, &icons::SPEECH_BUBBLE, say::DENY_REASON, DraftTarget::Reason { to: reply.clone() })
        .key(format!("reason-{id}"));
    if sending {
        allow = allow.opacity(0.55);
        always_button = always_button.map(|b| b.opacity(0.55));
        deny = deny.opacity(0.55);
        reason = reason.opacity(0.55);
    }
    // The buttons keep their handlers while sending: they ignore the click there, and a button
    // without one would pass the click to the row, which opens the session.
    let key = s.key.clone();
    let shown = format!("reply-{id}");
    let body = format!("ask-body-{id}");
    let request = reply.request().to_owned();
    allow = allow.on_press_tx(move |r: &mut Rail, tx: &mut Tx| {
        // Review: the list moves to the first part of the ask that has not shown, and back to
        // these buttons once all of it has.
        if let Some(from) = review {
            tx.scroll_key_to(body.clone(), -(from as f32 - REVIEW_OVERLAP).max(0.0));
            r.reviewed.insert(request.clone());
            return;
        }
        let hidden = r.unfolded.len();
        if let Some(until) = r.press_allow(&key, tx.clock(), pressed_at(tx)) {
            tx.wake_at(until);
        }
        // The press unfolded the ask instead of arming: keep its buttons in the view.
        if r.unfolded.len() != hidden {
            r.unfolded_by_press(shown.clone(), tx);
        }
    });
    let key = s.key.clone();
    deny = deny.on_press_tx(move |r: &mut Rail, tx: &mut Tx| r.press_deny(&key, tx.clock(), pressed_at(tx)));
    let mut buttons = row().key(format!("reply-chip-{id}")).gap(6.0).center_y().radius(7.0).child(allow);
    if let Some(b) = always_button {
        buttons = buttons.child(b);
    }
    buttons = buttons.child(deny).child(reason);
    if on_fire {
        buttons = buttons.fill(p.surface).box_shadow(Shadow::core_animation(0.0, 0.0, 10.0, p.surface));
    }
    let mut line = row().key(format!("reply-{id}")).w_full().flex_wrap().gap(6.0).center_y().child(buttons);
    if let Some(rule) = repo {
        let key = s.key.clone();
        let allow_repo = kit_button(k, format!("allow-repo-{id}"), say::ALLOW_REPO, ButtonVariant::GhostMuted)
            .help(say::allow_repo_help(rule))
            .on_press_tx(move |r: &mut Rail, tx: &mut Tx| r.press_allow_repo(&key, tx.clock(), pressed_at(tx)));
        line = line.child(allow_repo);
    }
    with_failure(line, p, id, step)
}

/// `buttons` for `reply`, noting when they appear or move ([`Rail::arrived`]). Keyed by the
/// request, so a new ask on the same row counts as new.
fn arrival(reply: &Reply, buttons: El) -> El {
    let request = reply.request().to_owned();
    col().key(format!("answers-{request}")).w_full().child(buttons).on_layout_tx(move |r: &mut Rail, _, tx| {
        r.arrived.insert(request.clone(), tx.clock());
        tx.live_only();
    })
}

/// Where a click landed, in window points: where its effect starts.
fn pressed_at(tx: &Tx) -> Option<[f32; 2]> {
    tx.press_point().map(|p| [p.window_x, p.window_y])
}

/// A question's options as buttons (one click answers), "More…" when they do not fit, and
/// "Answer…" when it takes typed text.
fn question_row(p: Palette, k: &Kit, s: &Session, (reply, choices, custom): (&Reply, &[Choice], bool), step: Option<&ReplyStep>, (opener, jump): (fn(&Jump, &str), Jump)) -> El {
    let id = &s.key.id;
    let sending = matches!(step, Some(ReplyStep::Sending(_)));
    let open = custom || choices.is_empty();
    let mut line = row().key(format!("choices-{id}")).w_full().flex_wrap().gap(6.0).center_y();
    for (n, button) in question_buttons(choices, open).into_iter().enumerate() {
        let mut b = match button {
            QuestionButton::Choose(choice) => {
                let label = if matches!(step, Some(ReplyStep::Sending(Answer::Choose(v))) if *v == choice.value) { say::SENDING.to_owned() } else { short(&choice.label) };
                let (key, value) = (s.key.clone(), choice.value.clone());
                let mut b = kit_button(k, format!("choice-{id}-{n}"), &label, ButtonVariant::Neutral);
                // A cut label keeps its full text as help.
                if label != choice.label {
                    b = b.help(choice.label.clone());
                }
                b.on_press_tx(move |r: &mut Rail, tx: &mut Tx| r.press_choice(&key, &value, tx.clock(), pressed_at(tx)))
            }
            QuestionButton::More => {
                let (jump, title) = (jump.clone(), s.title.clone());
                kit_button(k, format!("more-{id}"), say::MORE, ButtonVariant::Neutral)
                    .help(format!("{} options; open the session", choices.len()))
                    .on_press(move |_: &mut Rail| opener(&jump, &title))
            }
            QuestionButton::Answer => {
                let label = if matches!(step, Some(ReplyStep::Sending(Answer::Text(_)))) { say::SENDING } else { say::ANSWER };
                let target = DraftTarget::Text { to: reply.clone() };
                kit_button(k, format!("answer-{id}"), label, ButtonVariant::Neutral).on_press_tx(move |r: &mut Rail, tx: &mut Tx| r.press_draft(target.clone(), tx.clock()))
            }
        };
        if sending {
            b = b.opacity(0.55);
        }
        line = line.child(b);
    }
    with_failure(col().w_full().gap(6.0).child(line), p, id, step)
}

/// `line`, then why the last send failed, if it did.
fn with_failure(line: El, p: Palette, id: &str, step: Option<&ReplyStep>) -> El {
    let Some(ReplyStep::Failed(message)) = step else { return line };
    col().w_full().gap(4.0).child(line).child(send_failure(p, (format!("reply-failure-{id}"), format!("reply-error-{id}")), say::ANSWER_NOT_SENT, message, 1))
}

/// A send that failed: `heading` (key `{message_key}-head`) over the feed's `message` in up to
/// `lines` lines, on a row or on the card. One status for VoiceOver, keyed `failure_key`, that
/// reads both as one.
fn send_failure(p: Palette, (failure_key, message_key): (String, String), heading: &'static str, message: &str, lines: usize) -> El {
    let shown = text(message.to_owned()).key(message_key.clone()).font(CODE).color(p.danger).w_full();
    let shown = if lines == 1 { shown.truncate().help(message.to_owned()) } else { shown.max_lines(lines) };
    col()
        .key(failure_key)
        .w_full()
        .gap(2.0)
        .role("status")
        .label(say::not_sent(heading, message))
        .child(text(heading).key(format!("{message_key}-head")).font(SMALL).color(p.danger))
        .child(shown)
}

/// `label`, cut to [`CHOICE_CHARS`] with an ellipsis.
fn short(label: &str) -> String {
    if label.chars().count() <= CHOICE_CHARS {
        label.to_owned()
    } else {
        format!("{}…", label.chars().take(CHOICE_CHARS - 1).collect::<String>().trim_end())
    }
}

/// The text box's height, in the rail's slot and in the composer.
pub const FIELD_H: f32 = 28.0;

/// `block` with the draft's slot under it when the open draft is `target`'s. The slot reports
/// its rect, where the composer draws the box. With no composer (a headless preview) the rail
/// draws the box in the slot itself.
fn with_draft(block: El, r: &Rail, p: Palette, k: &Kit, target: &DraftTarget) -> El {
    // The open box may be `target`'s with another delivery picked: it is drawn as it is.
    let Some(target) = r.draft.as_ref().filter(|d| d.same_box(target)) else { return block };
    let choice = r.offers_choice(target);
    let mut slot = row().key("draft-slot").w_full().h(draft_h(choice)).mt(6.0).on_layout_tx(|r: &mut Rail, rect, tx| r.slot_laid_out(rect, tx));
    if r.composer.is_none() {
        let choose = choice.then_some(Rail::choose as Choose<Rail>);
        slot = slot.child(draft_input(p, k, (target, choose), &r.preview, |r: &mut Rail| &mut r.preview, Rail::submit_preview, Rail::close_draft));
    }
    block.child(slot)
}

/// Steer now and Queue for later: their height, and the gap under them.
const CHOICE_H: f32 = 22.0;
const CHOICE_GAP: f32 = 4.0;

/// The box's height, with the choice over it or not.
fn draft_h(choice: bool) -> f32 {
    if choice { CHOICE_H + CHOICE_GAP + FIELD_H } else { FIELD_H }
}

/// Steer now and Queue for later over a message box, the one picked filled. A press goes to
/// `choose` (the rail, or the composer which hands it to the rail).
fn delivery_choice<S: 'static>(p: Palette, target: &DraftTarget, choose: Choose<S>) -> El {
    let DraftTarget::Prompt { to, delivery } = target else { return el() };
    let id = to.key().id;
    let steering = matches!(delivery, Delivery::Steer { .. });
    let chip = |key: String, label: &'static str, on: bool, steer: bool| {
        let chip = row()
            .key(key)
            .h(CHOICE_H)
            .px(6.0)
            .radius(4.0)
            .center()
            .role("button")
            .label(label)
            .checked(on)
            .focusable(false)
            .child(text(label).font(META).color(if on { p.ink } else { p.muted }))
            .on_press(move |s: &mut S| choose(s, steer));
        if on { chip.fill(p.raised) } else { chip.hover_fill(p.hover) }
    };
    row()
        .key(format!("mode-{id}"))
        .h(CHOICE_H)
        .gap(2.0)
        .center_y()
        .child(chip(format!("mode-steer-{id}"), say::STEER_NOW, steering, true))
        .child(chip(format!("mode-queue-{id}"), say::QUEUE_LATER, !steering, false))
}

/// A press on Steer now (`true`) or Queue for later, on the rail or the composer.
type Choose<S> = fn(&mut S, bool);

/// The text box for `target`. Enter calls `submit`, Escape `cancel`; with `choose`, Steer now and
/// Queue for later sit over it and a press calls `choose`.
fn draft_input<S: 'static>(
    p: Palette,
    k: &Kit,
    (target, choose): (&DraftTarget, Option<Choose<S>>),
    edit: &TextEdit,
    edit_of: fn(&mut S) -> &mut TextEdit,
    submit: impl Fn(&mut S, &mut Tx) + 'static,
    cancel: fn(&mut S),
) -> El {
    let placeholder = target.placeholder(choose.is_some());
    let input = TextInput::new(edit)
        .placeholder(placeholder)
        .label(placeholder)
        .width(None)
        .height(FIELD_H)
        .trailing(text("↵").font(MONO).color(p.faint))
        .on_edit(edit_of)
        .on_submit(move |s: &mut S, tx: &mut Tx| submit(s, tx))
        .on_key(move |s: &mut S, ev: &KeyEvent, _| {
            if ev.key == rune::Key::Escape {
                cancel(s);
                true
            } else {
                false
            }
        })
        .build(k);
    let field = row().w_full().h(FIELD_H).child(input);
    match choose {
        Some(choose) => col().key("draft").w_full().h(draft_h(true)).gap(CHOICE_GAP).child(delivery_choice(p, target, choose)).child(field),
        None => field.key("draft"),
    }
}

/// The composer overlay's state: the one text box, drawn over the rail's slot. It sits in its
/// own overlay that may take the keyboard, so the rail's buttons never do.
pub struct Composer {
    /// What the box answers and where it goes; `None` while hidden.
    pub open: Option<Open>,
    /// The answer card, which the composer shows instead of a box.
    pub card: Option<Card>,
    pub edit: TextEdit,
    done: Done,
    /// Where a press on Steer now or Queue for later goes: the rail ([`Rail::choose`]).
    pub chooser: Chooser,
    /// Where the card's presses go.
    pub press: CardPresser,
    /// The rail sits on the left edge, so the card does too.
    pub left: bool,
    /// The rail is the HUD, so the card hangs under the menu bar as its panel does.
    pub layout: LayoutMode,
    /// The overlay has had the keyboard since it opened, so a blur means a click elsewhere.
    focused: bool,
}

impl Composer {
    pub fn new(done: Done) -> Self {
        Self {
            open: None,
            card: None,
            edit: TextEdit::default(),
            done,
            chooser: Arc::new(|_| {}),
            press: Arc::new(|_| {}),
            left: false,
            layout: LayoutMode::EdgeRail,
            focused: false,
        }
    }

    /// The rail's card. Another ask's card takes focus on its head and waits for the keys again;
    /// a box opening on it starts empty with the caret in it, and closing it focuses the head.
    pub fn set_card(&mut self, card: Option<Card>, tx: &mut Tx) {
        let before = self.card.as_ref();
        let same = matches!((before, &card), (Some(a), Some(b)) if a.request == b.request);
        let was_typing = before.is_some_and(|c| c.typing.is_some());
        let typing = card.as_ref().is_some_and(|c| c.typing.is_some());
        // A card that steps to its next ask keeps the keys it had, so a click away still closes it.
        if before.is_none() {
            self.focused = false;
        }
        if typing && (!was_typing || !same) {
            self.edit = TextEdit::default();
            self.edit.focused = true;
        } else if card.is_some() && (!same || was_typing) {
            tx.focus_when_shown(CARD_HEAD, true);
        }
        self.card = card;
    }

    /// The rail's order. The same box keeps its text as its slot moves or its delivery changes;
    /// another starts empty.
    pub fn set(&mut self, open: Option<Open>) {
        let same = matches!((&self.open, &open), (Some(a), Some(b)) if a.target.same_box(&b.target));
        if !same {
            self.edit = TextEdit::default();
            self.edit.focused = true;
            self.focused = false;
        }
        self.open = open;
    }

    fn submit(&mut self, _: &mut Tx) {
        if let Some(open) = &self.open
            && let Some(out) = open.target.outgoing(&self.edit.text)
        {
            (self.done)(&open.target, Some(out));
        }
    }

    fn choose(&mut self, steer: bool) {
        // The press took the caret from the box: it goes back, for typing on and Enter.
        self.edit.focused = true;
        (self.chooser)(steer);
    }

    fn cancel(&mut self) {
        if let Some(open) = &self.open {
            (self.done)(&open.target, None);
        }
    }

    fn window_focus(&mut self, focused: bool) {
        if focused {
            self.focused = self.open.is_some() || self.card.is_some();
        } else if std::mem::take(&mut self.focused) {
            if self.card.is_some() {
                self.card_close();
            } else {
                self.cancel();
            }
        }
    }
}

/// The composer overlay: transparent, with the box at the slot the rail reported. Only the box
/// takes clicks (`OverlayInput::Regions`).
pub fn composer_view(c: &Composer, cx: &mut Cx<Composer>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());
    let p = Palette::new(k);
    let mut root = el().key("composer").w_full().h_full().on_window_focus(|c: &mut Composer, focused, _| c.window_focus(focused));
    if let Some(card) = &c.card {
        root = root.child(card_on_edge(card_view::<Composer>(p, k, card, &c.edit), c.left, c.layout));
    } else if let Some(open) = &c.open {
        let [x, y, w, _] = open.slot;
        let choose = open.choice.then_some(Composer::choose as Choose<Composer>);
        let input = draft_input(p, k, (&open.target, choose), &c.edit, |c: &mut Composer| &mut c.edit, Composer::submit, Composer::cancel);
        root = root.child(input.absolute(x, y).w(w).hit());
    }
    root
}

/// The footer's shortcuts. On the edge, what ⌥⇧Space does and the next decision's `title` when
/// the list scrolled it out of view (`out`); the tooltip always names it. In the HUD ⌥⇧Space hides
/// the panel, so only ⌥⇧↩ shows. `below`: rows under the list's view.
fn footer(p: Palette, layout: LayoutMode, title: &str, out: bool, below: usize) -> El {
    let next = (layout == LayoutMode::EdgeRail).then(|| say::open_next(out.then_some(title)));
    let more = (below > 0).then(|| say::below(below));
    let keycap = |keys: &'static str| row().px(5.0).h(18.0).center().radius(4.0).fill(p.raised).child(text(keys).font(MONO).color(p.muted));
    let mut label = format!("{} {}", say::ANSWER_KEYS, say::ANSWER_OLDEST);
    if let Some(line) = &next {
        label = format!("{} {line} · {label}", say::NEXT_KEYS);
    }
    if let Some(more) = &more {
        label = format!("{label} · {more}");
    }
    let help = match next {
        Some(_) => say::open_next(Some(title)),
        None => format!("{} {} the oldest request", say::ANSWER_KEYS, say::ANSWER_OLDEST),
    };
    let mut footer = row()
        .key("footer")
        .label(label)
        .help(help)
        .w_full()
        .px(16.0)
        .h(36.0)
        .gap(6.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], p.line);
    if let Some(line) = next {
        footer = footer.child(keycap(say::NEXT_KEYS)).child(text(line).font(META).color(p.muted).truncate().shrink()).child(el().w(6.0));
    }
    let footer = footer
        .child(keycap(say::ANSWER_KEYS))
        .child(text(say::ANSWER_OLDEST).font(META).color(p.muted));
    match more {
        Some(more) => footer.child(el().grow(1.0)).child(text(more).key("footer-below").font(META).color(p.muted)),
        None => footer,
    }
}

/// A row, which notes where layout put it, so the footer can count the rows below the list's
/// view, and for the next decision (`is_next`) whether its title line has left the view. It
/// writes, and so redraws the footer, only when what the footer says changes.
fn watch_row(row: El, id: &str, is_next: bool) -> El {
    let id = id.to_owned();
    row.on_layout_tx(move |r: &mut Rail, [_, y, _, _], tx| {
        // Only this row moved, so the count changes only when this row crosses the fold.
        let before = r.row_tops.insert(id.clone(), y);
        let mut changed = before.is_some_and(|top| r.under_fold(top)) != r.under_fold(y);
        if is_next {
            // The row's padding sits above its 18 pt title line.
            let (top, bottom) = (y + ROW_TITLE.0, y + ROW_TITLE.1);
            let out = r.list_view.is_some_and(|[_, view_y, _, view_h]| bottom <= view_y || top >= view_y + view_h);
            changed |= r.next_out != out;
            r.next_out = out;
        }
        if !changed {
            tx.live_only();
        }
    })
}

/// A row's title line, from the row's top: its padding, then 18 points of text.
const ROW_TITLE: (f32, f32) = (9.0, 27.0);

#[cfg(test)]
mod tests {
    //! View failure modes: the rail never opens, a click opens the wrong session, a right-click
    //! or the close button clears a waiting session, the closed strip hides what needs you, a
    //! section header miscounts, or stale data reads as live (header, NEXT chip, footer, rows).

    use std::cell::RefCell;

    use ward_core::{Jump, Tool};
    use rune::{Env, Runtime};

    use super::*;
    use crate::demo;

    thread_local! {
        /// Per test thread, so parallel tests do not see each other's jumps.
        static OPENED: RefCell<Vec<Jump>> = const { RefCell::new(Vec::new()) };
    }

    fn record(j: &Jump, _title: &str) {
        OPENED.with(|o| o.borrow_mut().push(j.clone()));
    }

    fn opened() -> Vec<Jump> {
        OPENED.with(|o| o.borrow().clone())
    }

    thread_local! {
        static REPLIED: RefCell<Vec<Outgoing>> = const { RefCell::new(Vec::new()) };
        /// Each call from the rail to the composer: `Some` shows it (and takes the keyboard),
        /// `None` hides it.
        static LINKED: RefCell<Vec<Option<Open>>> = const { RefCell::new(Vec::new()) };
        /// What the composer handed back: a send, or `None` for a close.
        static DONE: RefCell<Vec<(DraftTarget, Option<Outgoing>)>> = const { RefCell::new(Vec::new()) };
        /// The composer's presses on Steer now (`true`) and Queue for later.
        static PICKED: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }

    fn replied() -> Vec<Outgoing> {
        REPLIED.with(|o| o.borrow().clone())
    }

    fn linked() -> Vec<Option<Open>> {
        LINKED.with(|o| o.borrow().clone())
    }

    fn done() -> Vec<(DraftTarget, Option<Outgoing>)> {
        DONE.with(|o| o.borrow().clone())
    }

    /// The rail as it runs live: a composer overlay takes the typing.
    fn with_composer(mut r: Rail) -> Runtime<Rail> {
        r.composer = Some(Arc::new(|open| LINKED.with(|o| o.borrow_mut().push(open))));
        runtime_of(r)
    }

    fn rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect).unwrap_or_else(|| panic!("{key} is on screen"))
    }

    fn runtime(open: bool) -> Runtime<Rail> {
        runtime_of(demo::rail(open))
    }

    fn runtime_of(r: Rail) -> Runtime<Rail> {
        runtime_in(r, true)
    }

    /// The rail in the dark or the light theme.
    fn runtime_in(mut r: Rail, dark: bool) -> Runtime<Rail> {
        r.opener = record;
        r.replier = Arc::new(|out| REPLIED.with(|o| o.borrow_mut().push(out.clone())));
        // Jumps carry the session id, so a test can tell which row opened.
        for key in r
            .board
            .keys(Tool::OpenCode)
            .into_iter()
            .chain(r.board.keys(Tool::Claude))
        {
            r.board.get_mut(&key).unwrap().jump = Jump::ClaudeAttach { id: key.id.clone(), config: None };
        }
        let mut rt = Runtime::new(
            r,
            view,
            SIZE,
            Env {
                system_dark: dark,
                scale: 2.0,
            },
        );
        rt.poll = Some(poll);
        rt.frame(0.0);
        // On screen for a while, as a user sees it: past the guard on buttons that just
        // appeared ([`SETTLE_S`]) and the rows' text entrance ([`text_drawn_s`]).
        settle(&mut rt);
        settle(&mut rt);
        rt
    }

    /// Half a second: past the rail's hover delays (80 ms in, 220 ms out) and the panel spring.
    fn settle<S: 'static>(rt: &mut Runtime<S>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn label(rt: &Runtime<Rail>, key: &str) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.label)
    }

    fn shown_text(rt: &Runtime<Rail>, key: &str) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    }

    /// The demo board with the OpenCode feed down: oc1 (waits) and oc2 (failed) go stale,
    /// cc1 still waits on a live feed.
    fn stale_runtime() -> Runtime<Rail> {
        let mut rt = runtime(true);
        demo::stale(&mut rt.state);
        rt.invalidate();
        settle(&mut rt);
        rt
    }

    #[test]
    fn hovering_the_strip_opens_the_panel_and_leaving_closes_it() {
        let mut rt = runtime(false);
        assert!(rt.find("panel").is_none());
        let (x, y) = rt.find("strip").expect("strip");
        rt.pointer_move(x, y);
        // A pass shorter than the enter delay does not open the panel.
        rt.frame(0.03);
        assert!(!rt.state.open);
        settle(&mut rt);
        assert!(rt.state.open);
        assert!(rt.find("panel").is_some());
        rt.pointer_leave();
        settle(&mut rt);
        assert!(!rt.state.open);
    }

    #[test]
    fn the_tray_click_opens_the_closed_panel_and_closes_the_open_one() {
        let mut rt = runtime(false);
        rt.state.toggle();
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.state.open && rt.find("panel").is_some(), "a click on the tray icon opens the panel");
        rt.state.toggle();
        rt.invalidate();
        settle(&mut rt);
        assert!(!rt.state.open && rt.find("panel").is_none(), "a second click closes it");
    }

    /// The stakes board open (oc1 asks above rm1, oc9 below it, then the working and recent
    /// rows), with the pointer resting on rm1's Deny.
    fn resting_on_deny_rm1() -> (Runtime<Rail>, [f32; 4]) {
        let mut r = demo::stakes_rail();
        let mut newer = r.board.get(&oc("rm1")).unwrap().clone();
        newer.key = oc("oc9");
        newer.asks[0].id = "oc9-a".into();
        newer.asks[0].since += 15_000;
        newer.asks[0].reply = Some(Reply::opencode_permission("oc9", "oc9-a", vec![]));
        r.board.upsert(newer);
        let mut rt = runtime_of(r);
        settle(&mut rt);
        assert!(rt.find("deny-oc9").unwrap().1 > rt.find("deny-rm1").unwrap().1, "oc9 sits below rm1");
        let (x, y) = rt.find("deny-rm1").expect("deny-rm1");
        rt.pointer_move(x, y);
        settle(&mut rt);
        let at = rect(&rt, "deny-rm1");
        (rt, at)
    }

    fn change(rt: &mut Runtime<Rail>, f: impl FnOnce(&mut Board)) {
        f(&mut rt.state.board);
        rt.invalidate();
        settle(rt);
    }

    fn oc(id: &str) -> ward_core::Key {
        ward_core::Key::new(Tool::OpenCode, id)
    }

    #[test]
    fn the_button_under_the_pointer_stays_put_while_rows_above_come_and_go() {
        let (mut rt, at) = resting_on_deny_rm1();
        // Answered in the session: oc1 leaves the rows above rm1.
        change(&mut rt, |b| b.get_mut(&oc("oc1")).unwrap().asks.clear());
        assert_eq!(rect(&rt, "deny-rm1"), at, "a row above left");
        // A session that has waited longer asks: its row lands above rm1.
        let mut older = rt.state.board.get(&oc("rm1")).unwrap().clone();
        older.key = oc("oc8");
        older.asks[0].id = "oc8-a".into();
        older.asks[0].since -= 60_000;
        older.asks[0].reply = Some(Reply::opencode_permission("oc8", "oc8-a", vec![]));
        change(&mut rt, |b| b.upsert(older));
        assert!(rt.find("deny-oc8").expect("the new row").1 < rt.find("deny-rm1").unwrap().1, "it sorts above");
        assert_eq!(rect(&rt, "deny-rm1"), at, "a row above came");
        change(&mut rt, |b| b.remove(&oc("oc8")));
        assert_eq!(rect(&rt, "deny-rm1"), at, "it went again");
        // Out of the panel, it centres again.
        rt.pointer_leave();
        settle(&mut rt);
    }

    #[test]
    fn a_row_answered_under_the_pointer_leaves_its_space_so_no_other_button_slides_in() {
        let (mut rt, _) = resting_on_deny_rm1();
        let below = rect(&rt, "deny-oc9");
        // rm1's ask is answered: its row leaves for Working, and its buttons go.
        change(&mut rt, |b| b.get_mut(&oc("rm1")).unwrap().asks.clear());
        assert!(rt.find("deny-rm1").is_none());
        assert_eq!(rect(&rt, "deny-oc9"), below, "the next ask's Deny did not slide up under the pointer");
    }

    #[test]
    fn a_press_on_an_ask_that_just_appeared_under_the_pointer_is_ignored() {
        let (mut rt, _) = resting_on_deny_rm1();
        // OpenCode answered rm1's ask and asked again at once: the same Deny is now another ask's.
        let s = rt.state.board.get_mut(&oc("rm1")).unwrap();
        s.asks[0].id = "rm1-b".into();
        s.asks[0].reply = Some(Reply::opencode_permission("rm1", "rm1-b", vec![]));
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (x, y) = rt.find("deny-rm1").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(replied().is_empty(), "a press 33 ms after the ask appeared does nothing");
        settle(&mut rt);
        click(&mut rt, "deny-rm1");
        let deny = Outgoing::Answer { to: Reply::opencode_permission("rm1", "rm1-b", vec![]), answer: Answer::Deny { reason: None } };
        assert_eq!(replied(), [deny], "past the guard the press sends");
    }

    #[test]
    fn a_reason_press_on_an_ask_that_just_appeared_under_the_pointer_opens_no_box() {
        let (mut rt, _) = resting_on_deny_rm1();
        let s = rt.state.board.get_mut(&oc("rm1")).unwrap();
        s.asks[0].id = "rm1-b".into();
        s.asks[0].reply = Some(Reply::opencode_permission("rm1", "rm1-b", vec![]));
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (x, y) = rt.find("reason-rm1").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.draft, None, "a reason press 33 ms after the ask appeared opens nothing");
        settle(&mut rt);
        click(&mut rt, "reason-rm1");
        assert!(matches!(&rt.state.draft, Some(DraftTarget::Reason { to }) if to.request() == "rm1-b"), "past the guard the box opens");
    }

    #[test]
    fn a_feed_that_read_only_some_sources_says_so_and_names_rows_by_project() {
        let mut r = demo::rail(true);
        r.board.set_partial(Tool::Claude, Some("could not read /Users/me/.claude-t3: no answer in 10 s".into()));
        let s = r.board.get_mut(&ward_core::Key::new(Tool::Claude, "cc2")).unwrap();
        s.dir = "/Users/me/.t3/worktrees/Ritua/t3-b7179871-c457bb226a949b27".into();
        let rt = runtime_of(r);
        assert_eq!(label(&rt, "feed-Claude").as_deref(), Some("Claude Code partly offline"));
        assert!(shown_text(&rt, "meta-cc2").is_some_and(|m| m.ends_with("Ritua")), "{:?}", shown_text(&rt, "meta-cc2"));
    }

    #[test]
    fn the_closed_strip_shows_the_attention_count_and_one_glyph_per_row() {
        let rt = runtime(false);
        assert!(rt.find("strip-count").is_some());
        for id in ["oc1", "cc1", "oc2", "cc2", "oc3", "cc3"] {
            assert!(rt.find(&format!("glyph-{id}")).is_some(), "glyph for {id}");
        }
    }

    #[test]
    fn clicking_a_row_opens_that_session() {
        let mut rt = runtime(true);
        let (x, y) = rt.find("row-oc2").expect("row");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(opened(), [Jump::ClaudeAttach { id: "oc2".into(), config: None }]);
    }

    #[test]
    fn right_click_clears_a_failed_row_but_not_a_waiting_one() {
        let mut rt = runtime(true);
        for id in ["oc2", "oc1"] {
            let (x, y) = rt.find(&format!("row-{id}")).expect("row");
            rt.pointer_move(x, y);
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
            settle(&mut rt);
        }
        assert!(
            rt.state
                .board
                .rows(demo::NOW)
                .iter()
                .all(|s| s.key.id != "oc2")
        );
        assert!(rt.find("row-oc1").is_some());
    }

    #[test]
    fn the_close_button_clears_a_failed_row_and_a_waiting_row_has_none() {
        let mut rt = runtime(true);
        assert!(
            rt.find("close-oc1").is_none(),
            "a waiting row has no close button"
        );
        let (x, y) = rt.find("row-oc2").expect("row");
        rt.pointer_move(x, y);
        settle(&mut rt);
        let (x, y) = rt.find("close-oc2").expect("close button");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert!(
            rt.state
                .board
                .rows(demo::NOW)
                .iter()
                .all(|s| s.key.id != "oc2")
        );
        assert!(
            opened().is_empty(),
            "the close button must not also open the session"
        );
    }

    #[test]
    fn section_headers_show_their_counts_in_order() {
        let rt = runtime(true);
        let counts: Vec<_> = ["working", "recent"]
            .iter()
            .map(|id| label(&rt, &format!("section-count-{id}")).expect("section count"))
            .collect();
        // cc2, oc3 running; cc3 done. The rows that need you sit first, under the header.
        assert_eq!(counts, ["2", "1"]);
        let y = |id: &str| rt.find(&format!("section-{id}")).expect("section").1;
        assert!(rt.find("row-oc1").expect("row").1 < y("working") && y("working") < y("recent"));
    }

    #[test]
    fn an_empty_section_is_hidden() {
        let mut rt = runtime(true);
        let key = ward_core::Key::new(Tool::Claude, "cc3");
        rt.state.board.dismiss(&key);
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("section-recent").is_none());
        assert!(rt.find("section-working").is_some());
    }

    fn click(rt: &mut Runtime<Rail>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn oc1(answer: Answer) -> Outgoing {
        Outgoing::Answer { to: Reply::opencode_permission("oc1", "oc1-a", vec![]), answer }
    }

    /// The open test board with oc1 asking to run a destructive command, whose Allow arms.
    fn runtime_red() -> Runtime<Rail> {
        let mut r = demo::rail(true);
        r.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "oc1")).unwrap().asks[0].summary = "shell: rm -rf target".into();
        runtime_of(r)
    }

    #[test]
    fn a_destructive_allow_sends_once_only_on_a_second_click_and_then_ignores_clicks() {
        let mut rt = runtime_red();
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-oc1");
        assert!(replied().is_empty(), "one click sends nothing");
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::CONFIRM_ONCE));
        click(&mut rt, "allow-oc1");
        assert_eq!(replied(), [oc1(Answer::Allow)]);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::SENDING));
        click(&mut rt, "allow-oc1");
        click(&mut rt, "deny-oc1");
        assert_eq!(replied().len(), 1, "a reply in flight ignores clicks");
        assert!(opened().is_empty(), "a button click never opens the session");
    }

    #[test]
    fn deny_sends_reject_on_one_click_without_opening_the_session() {
        let mut rt = runtime(true);
        click(&mut rt, "deny-oc1");
        assert_eq!(replied(), [oc1(Answer::Deny { reason: None })]);
        assert!(opened().is_empty());
    }

    #[test]
    fn an_armed_allow_expires_after_three_seconds() {
        let mut rt = runtime_red();
        click(&mut rt, "allow-oc1");
        for _ in 0..30 {
            rt.frame(0.1);
        }
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-oc1");
        assert!(replied().is_empty(), "the click after expiry arms again, it does not send");
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::CONFIRM_ONCE));
    }

    #[test]
    fn a_new_request_on_the_row_resets_an_armed_allow() {
        let mut rt = runtime_red();
        click(&mut rt, "allow-oc1");
        let s = rt.state.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "oc1")).unwrap();
        s.asks[0].id = "oc1-b".into();
        s.asks[0].reply = Some(Reply::opencode_permission("oc1", "oc1-b", vec![]));
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
        assert!(rt.state.replies.is_empty(), "the old request's confirm is gone");
        click(&mut rt, "allow-oc1");
        assert!(replied().is_empty());
    }

    #[test]
    fn leaving_the_row_disarms_allow() {
        let mut rt = runtime_red();
        click(&mut rt, "allow-oc1");
        let (x, y) = rt.find("row-cc2").expect("another row");
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
    }

    #[test]
    fn a_failed_reply_shows_on_the_row_and_the_buttons_work_again() {
        let mut rt = runtime(true);
        click(&mut rt, "deny-oc1");
        rt.state.reply_failed("oc1-a", "already answered".into());
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "reply-error-oc1-head").as_deref(), Some(say::ANSWER_NOT_SENT));
        assert_eq!(shown_text(&rt, "reply-error-oc1").as_deref(), Some("already answered"));
        assert_eq!(label(&rt, "reply-failure-oc1").as_deref(), Some("Answer not sent: already answered"));
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
    }

    /// The row's speech bubble and the card's text button do the same thing: one name for both.
    #[test]
    fn deny_with_reason_reads_the_same_on_the_row_and_the_card() {
        let mut rt = runtime(true);
        assert_eq!(label(&rt, "reason-oc1").as_deref(), Some(say::DENY_REASON));
        rt.update(|r, _| r.answer_oldest());
        settle(&mut rt);
        assert_eq!(rt.state.card().and_then(|c| c.request).as_deref(), Some("oc1-a"));
        assert_eq!(label(&rt, "card-reason").as_deref(), Some(say::DENY_REASON));
    }

    #[test]
    fn only_a_live_opencode_permission_gets_buttons() {
        let rt = rex_runtime();
        assert!(rt.find("allow-oc1").is_some());
        for id in ["cc1", "block:demo#", "oc2", "cc2"] {
            assert!(rt.find(&format!("allow-{id}")).is_none(), "no Allow on {id}");
            assert!(rt.find(&format!("deny-{id}")).is_none(), "no Deny on {id}");
        }
        let rt = stale_runtime();
        assert!(rt.find("allow-oc1").is_none(), "a stale row has no buttons");
    }

    #[test]
    fn a_closed_rail_redraws_on_the_clock_only_when_the_strip_s_age_changes() {
        // oc1 has waited 260 s: the strip says 4m until 300 s.
        let mut r = demo::rail(false);
        assert!(!r.tick(demo::NOW + 1_000), "4m still: no redraw");
        assert!(!r.tick(demo::NOW + 39_000), "4m still: no redraw");
        assert!(r.tick(demo::NOW + 40_000), "5m and late: one redraw");
        assert!(!r.tick(demo::NOW + 41_000));
        assert_eq!(r.now, demo::NOW + 41_000);

        // Under a minute the seconds count, once a second.
        let mut r = demo::wait_strip(30);
        assert!(r.tick(demo::NOW + 1_000));
        assert!(r.tick(demo::NOW + 2_000));

        // Nothing waits: the clock never redraws the closed strip.
        let mut r = demo::idle_strip();
        for s in 1..=400 {
            assert!(!r.tick(demo::NOW + s * 1_000));
        }

        let mut r = demo::rail(true);
        assert!(r.tick(demo::NOW + 2_000), "open: ages tick every second");
        assert_eq!(r.now, demo::NOW + 2_000);
    }

    fn text_color(rt: &Runtime<Rail>, key: &str) -> Option<Color> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text_color)
    }

    #[test]
    fn the_closed_strip_shows_the_oldest_wait_and_turns_warning_past_five_minutes() {
        let c = &rune_theme_opencode::kit(true).c;
        let mut rt = runtime_of(demo::wait_strip(30));
        assert_eq!(shown_text(&rt, "strip-wait").as_deref(), Some("30s"));
        assert_eq!(text_color(&rt, "strip-wait"), Some(c.text_muted), "under 5 minutes the age is quiet");
        assert!(label(&rt, "strip").is_some_and(|l| l.contains("the oldest waited 30s")), "{:?}", label(&rt, "strip"));

        rt.update(|r, _| {
            r.tick(demo::NOW + 7 * 60_000);
        });
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "strip-wait").as_deref(), Some("7m"));
        assert_eq!(text_color(&rt, "strip-wait"), Some(c.warning.fg), "past 5 minutes the age takes the warning colour");
        // The count's digits roll, so they draw as texts inside its tile.
        let tile = rect(&rt, "strip-count-tile");
        let inside = |r: [f32; 4]| r[0] >= tile[0] && r[1] >= tile[1] && r[0] + r[2] <= tile[0] + tile[2] && r[1] + r[3] <= tile[1] + tile[3];
        let digits: Vec<Color> = rt.elements().into_iter().filter(|e| e.text.is_some() && e.opacity > 0.0 && inside(e.rect)).filter_map(|e| e.text_color).collect();
        assert!(!digits.is_empty() && digits.iter().all(|&d| d == c.warning.fg), "and so does the count: {digits:?}");
        let glyph = rt.elements().into_iter().filter(|e| e.path.starts_with(&rt.elements().into_iter().find(|e| e.key.as_deref() == Some("glyph-wt1")).unwrap().path)).filter(|e| e.fill.a > 0.0).map(|e| e.fill).collect::<Vec<_>>();
        assert!(!glyph.is_empty() && glyph.iter().all(|&f| f == c.warning.fg), "and so does the late ask's glyph: {glyph:?}");

        // In both themes the warning reads at 9 pt on the strip: 4.5:1 or better.
        for dark in [true, false] {
            let k = rune_theme_opencode::kit(dark);
            let p = Palette::new(k);
            assert!(contrast(p.warning, p.strip) >= 4.5, "dark={dark}: {}", contrast(p.warning, p.strip));
            assert!(contrast(p.muted, p.strip) >= 4.5, "dark={dark}: {}", contrast(p.muted, p.strip));
        }

        // Each age fits the strip whole, at its widest.
        for (wait, shown) in [(59, "59s"), (59 * 60, "59m"), (23 * 3600, "23h")] {
            let mut r = demo::wait_strip(0);
            r.now += wait * 1000;
            let rt = runtime_of(r);
            assert_eq!(shown_text(&rt, "strip-wait").as_deref(), Some(shown));
            let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("strip-wait")).unwrap();
            let strip = rect(&rt, "strip");
            assert!(!e.text_cut && e.rect[0] >= strip[0] && e.rect[0] + e.rect[2] <= strip[0] + strip[2], "{shown}: {:?} in {strip:?}", e.rect);
        }
    }

    #[test]
    fn the_strip_names_no_wait_when_only_stale_or_failed_rows_need_you() {
        let rt = runtime_of(Rail { open: false, ..demo::idle_strip() });
        assert!(rt.find("strip-wait").is_none());
        let mut rt = runtime(false);
        demo::stale(&mut rt.state);
        rt.state.board.remove(&ward_core::Key::new(Tool::Claude, "cc1"));
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("strip-wait").is_none(), "a stale wait may have moved on");
    }

    /// A session that works from `started_s` before now.
    fn working(r: &mut Rail, id: &str, started_s: u64) -> ward_core::Key {
        let key = ward_core::Key::new(Tool::OpenCode, id);
        let s = Session::new(key.clone(), format!("Run {id}"), "~/code/ward", ward_core::Base::Running, demo::NOW - started_s * 1000, Jump::None);
        r.board.upsert(s);
        key
    }

    fn finish(r: &mut Rail, key: &ward_core::Key, base: ward_core::Base) {
        r.board.get_mut(key).unwrap().set_base(base, r.now);
    }

    fn titles(finished: Vec<Session>) -> Vec<String> {
        finished.into_iter().map(|s| s.title).collect()
    }

    #[test]
    fn a_run_of_two_minutes_or_more_that_stops_alerts_once() {
        let mut r = demo::idle_strip();
        let (long, idle, short) = (working(&mut r, "long", 180), working(&mut r, "idle", 120), working(&mut r, "short", 30));
        assert!(r.take_finished().is_empty(), "the first look finds nothing finished");
        finish(&mut r, &long, ward_core::Base::Done);
        finish(&mut r, &idle, ward_core::Base::Idle);
        finish(&mut r, &short, ward_core::Base::Done);
        assert_eq!(titles(r.take_finished()), ["Run idle", "Run long"], "a 30 s run is not worth a ping");
        assert!(r.take_finished().is_empty(), "once each");
    }

    #[test]
    fn a_finished_run_says_when_it_started_so_its_undo_reaches_back_only_that_far() {
        let mut r = demo::idle_strip();
        let long = working(&mut r, "long", 180);
        assert!(r.take_finished_runs().is_empty());
        finish(&mut r, &long, ward_core::Base::Done);
        let runs: Vec<(String, Millis)> = r.take_finished_runs().into_iter().map(|f| (f.session.title, f.started)).collect();
        assert_eq!(runs, [("Run long".to_owned(), demo::NOW - 180_000)], "the run began when the row went Running, not when the rail started");
    }

    #[test]
    fn a_failed_run_a_removed_one_and_one_seen_only_after_a_resync_do_not_alert() {
        let mut r = demo::idle_strip();
        let (failed, gone, resync) = (working(&mut r, "failed", 600), working(&mut r, "gone", 600), working(&mut r, "resync", 600));
        r.take_finished();
        finish(&mut r, &failed, ward_core::Base::Error);
        r.board.remove(&gone);
        r.board.set_health(Tool::OpenCode, Health::Down { since: demo::NOW, reason: "down".into() });
        assert!(r.take_finished().is_empty());
        finish(&mut r, &resync, ward_core::Base::Done);
        r.board.set_health(Tool::OpenCode, Health::Live { since: demo::NOW });
        assert!(r.take_finished().is_empty(), "it finished while the feed was down, at a time the rail never saw");
    }

    #[test]
    fn no_finished_alert_with_alerts_off_or_the_panel_open() {
        for (open, alert) in [(true, true), (false, false)] {
            let mut r = demo::idle_strip();
            r.open = open;
            r.alert = alert;
            let key = working(&mut r, "long", 600);
            r.take_finished();
            finish(&mut r, &key, ward_core::Base::Done);
            assert!(r.take_finished().is_empty(), "open={open} alert={alert}");
        }
    }

    #[test]
    fn a_finished_run_offers_undo_with_alerts_off_or_the_panel_open() {
        for (open, alert) in [(true, true), (false, false), (true, false)] {
            let mut r = demo::idle_strip();
            r.open = open;
            r.alert = alert;
            let key = working(&mut r, "long", 600);
            r.take_finished_runs();
            finish(&mut r, &key, ward_core::Base::Done);
            let runs = r.take_finished_runs();
            let shown: Vec<(String, bool)> = runs.iter().map(|f| (f.session.title.clone(), f.alert)).collect();
            assert_eq!(shown, [("Run long".to_owned(), false)], "open={open} alert={alert}: its row still gets Undo, silently");
            // The checkpoint's owner fills the stat for each finished run: the row offers Undo.
            r.set_changes(key.clone(), Some(Changes { stat: "+2 -1 · 1f".into(), checkpoint: "1-0".into() }));
            r.open = true;
            let rt = runtime_of(r);
            assert_eq!(label(&rt, "undo-long").as_deref(), Some(say::UNDO), "open={open} alert={alert}");
            assert_eq!(label(&rt, "diff-stat-long").as_deref(), Some("+2 -1 · 1f"));
        }
    }

    #[test]
    fn a_new_run_takes_away_the_undo_of_the_one_before() {
        let mut r = demo::idle_strip();
        let key = working(&mut r, "long", 600);
        r.take_finished_runs();
        finish(&mut r, &key, ward_core::Base::Done);
        r.take_finished_runs();
        r.set_changes(key.clone(), Some(Changes { stat: "+2 -1 · 1f".into(), checkpoint: "1-0".into() }));
        // The next run is too short for an Undo of its own.
        let key = working(&mut r, "long", 30);
        r.take_finished_runs();
        finish(&mut r, &key, ward_core::Base::Done);
        assert!(r.take_finished_runs().is_empty());
        r.open = true;
        let rt = runtime_of(r);
        assert!(rt.find("undo-long").is_none() && rt.find("diff-stat-long").is_none(), "that Undo would take back both runs and name only the first");
    }

    #[test]
    fn a_click_on_a_finished_alert_opens_its_session() {
        let mut rt = runtime(false);
        let key = ward_core::Key::new(Tool::Claude, "cc3");
        rt.update(move |r, _| r.open_session(&key));
        assert_eq!(opened(), [Jump::ClaudeAttach { id: "cc3".into(), config: None }]);
        rt.update(|r, _| r.open_session(&ward_core::Key::new(Tool::Claude, "missing")));
        assert_eq!(opened().len(), 1, "a session that is gone opens nothing");
    }

    #[test]
    fn a_down_feed_shows_on_the_closed_strip() {
        let mut rt = runtime(false);
        assert!(rt.find("strip-feed-down").is_none());
        demo::stale(&mut rt.state);
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("strip-feed-down").is_some());
    }

    #[test]
    fn a_waiting_row_previews_its_ask() {
        let rt = runtime(true);
        assert!(rt.find("ask-oc1").is_some());
        assert!(rt.find("ask-cc3").is_none());
    }

    #[test]
    fn next_decision_opens_the_longest_waiting_session() {
        let rt = runtime(true);
        rt.state.jump_next();
        // oc1 has waited 260 s, cc1 95 s.
        assert_eq!(opened(), [Jump::ClaudeAttach { id: "oc1".into(), config: None }]);
    }

    #[test]
    fn ages_read_in_seconds_minutes_and_hours() {
        assert_eq!(age(61_000, 1_000), "1m");
        assert_eq!(age(10_000, 1_000), "9s");
        assert_eq!(age(7_201_000, 1_000), "2h");
        assert_eq!(age(0, 5_000), "0s");
    }

    #[test]
    fn the_header_counts_live_asks_and_names_an_offline_feed_on_its_own_line() {
        let rt = runtime(true);
        assert_eq!(label(&rt, "header-status").as_deref(), Some("3 need you"));
        assert!(!keyed(&rt, "header-feeds"), "every feed is live: the header is one line");
        let rt = stale_runtime();
        assert_eq!(label(&rt, "header-status").as_deref(), Some("1 needs you"));
        assert_eq!(label(&rt, "feed-OpenCode").as_deref(), Some("OpenCode offline 30s"));
        assert!(!keyed(&rt, "feed-Claude"), "a live feed has no chip");
    }

    /// "All clear" claims every feed is live, so it never shows beside a feed chip.
    #[test]
    fn all_clear_never_shows_with_a_feed_line() {
        let boards: [fn(&mut Board); 4] = [
            |_| {},
            |b| b.set_health(Tool::OpenCode, Health::Down { since: demo::NOW, reason: "service not running".into() }),
            |b| b.set_health(Tool::OpenCode, Health::Unknown),
            |b| {
                for tool in Tool::ALL {
                    b.set_health(tool, Health::Off { reason: "turned off with --feeds".into() });
                }
            },
        ];
        for (i, change) in boards.into_iter().enumerate() {
            let mut r = demo::first_run();
            change(&mut r.board);
            let rt = runtime_of(r);
            let clear = label(&rt, "header-status").as_deref() == Some(say::ALL_CLEAR);
            assert_eq!(clear, i == 0, "board {i}: {:?}", label(&rt, "header-status"));
            assert!(!(clear && keyed(&rt, "header-feeds")), "board {i}");
        }
    }

    #[test]
    fn only_the_oldest_live_wait_is_named_the_next_decision() {
        let is_next = |rt: &Runtime<Rail>, id: &str| label(rt, &format!("row-{id}")).expect("row").ends_with(", next decision");
        let rt = runtime(true);
        assert!(is_next(&rt, "oc1"), "oc1 has waited longest");
        assert!(!is_next(&rt, "cc1"));
        assert!(rt.find("next-oc1").is_none(), "no visible chip: the footer says it");
        // A rolling age draws its characters in `age-{id}.N.t…` children, which carry the colour.
        let age_ink = |id: &str| rt.elements().into_iter().find(|e| e.key.as_deref().is_some_and(|k| k.starts_with(&format!("age-{id}.")) && k.contains(".t")) && e.text_color.is_some()).and_then(|e| e.text_color);
        assert!(age_ink("oc1").is_some());
        assert_eq!(age_ink("oc1"), age_ink("cc1"), "the next row's age is as quiet as the others");
        let rt = stale_runtime();
        assert!(!is_next(&rt, "oc1"), "a stale wait is never next");
        assert!(is_next(&rt, "cc1"));
    }

    /// ⌥⇧Space opens the next decision's session: the footer says so, and names the row only when
    /// the list has scrolled it out of view. Its tooltip always names it. ⌥⇧↩, which answers the
    /// oldest ask from the editor, shows beside it.
    #[test]
    fn the_footer_says_what_the_shortcut_does_and_names_the_row_only_out_of_view() {
        let help = |rt: &Runtime<Rail>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("footer")).and_then(|e| e.help);
        // The shortcut's part of the footer, without the count of rows below.
        let label = |rt: &Runtime<Rail>, key: &str| label(rt, key).map(|l| l.split(" · +").next().unwrap_or_default().to_owned());
        let mut rt = runtime_of(demo::rows(12));
        let title = rt.state.board.next_decision().expect("a next decision").title.clone();
        assert_eq!(label(&rt, "footer").as_deref(), Some("⌥⇧Space Open next · ⌥⇧↩ Answer"));
        assert_eq!(help(&rt), Some(format!("Open next · {title}")));
        let shown: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        for said in ["⌥⇧Space", "Open next", "⌥⇧↩", "Answer"] {
            assert!(shown.iter().any(|t| t == said), "the footer shows {said}: {shown:?}");
        }
        let (x, y) = rt.find("session-scroll").expect("scroll view");
        rt.pointer_move(x, y);
        for _ in 0..30 {
            rt.wheel(x, y, -120.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        assert_eq!(label(&rt, "footer"), Some(format!("⌥⇧Space Open next · {title} · ⌥⇧↩ Answer")));
        for _ in 0..30 {
            rt.wheel(x, y, 120.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        assert_eq!(label(&rt, "footer").as_deref(), Some("⌥⇧Space Open next · ⌥⇧↩ Answer"), "back in view, the title goes");
    }

    /// One folder has one name: `~/code/ward` and the same folder written from `/` read alike.
    #[test]
    fn a_folder_written_with_a_tilde_reads_as_the_same_folder() {
        let mut r = demo::claude_rail();
        r.home = "/Users/me".into();
        let rt = runtime_of(r);
        assert_eq!(rt.state.board.get(&Key::new(Tool::Claude, "cc-d")).map(|s| s.dir.as_str()), Some("~/code/ward"));
        assert_eq!(shown_text(&rt, "meta-cc-a").as_deref(), Some("ward"));
        assert_eq!(shown_text(&rt, "meta-cc-d").as_deref(), Some("ward"));
        assert_eq!(shown_text(&rt, "meta-cc-b").as_deref(), Some("api"));
    }

    /// Rows below the list's view are not lost: the footer counts the ones whose title line
    /// does not show, and the count goes once they scroll in.
    #[test]
    fn the_footer_counts_the_rows_below_the_fold() {
        let below = |rt: &Runtime<Rail>| {
            let [_, y, _, h] = rect(rt, "session-scroll");
            rt.state.board.rows(rt.state.now).iter().filter(|s| rect(rt, &format!("row-{}", s.key.id))[1] + 27.0 > y + h).count()
        };
        let mut rt = runtime_of(demo::rows(9));
        let n = below(&rt);
        assert!(n > 0, "nine asks do not fit the view");
        assert_eq!(shown_text(&rt, "footer-below"), Some(format!("+{n} below")));
        assert!(label(&rt, "footer").expect("footer").ends_with(&format!("+{n} below")));
        let (x, y) = rt.find("session-scroll").expect("scroll view");
        rt.pointer_move(x, y);
        for _ in 0..40 {
            rt.wheel(x, y, -120.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        assert_eq!(below(&rt), 0);
        assert!(!keyed(&rt, "footer-below"), "scrolled to the end, nothing is below");
        // Back up a little at a time: rows cross the fold one by one, and the count keeps up.
        let mut counts = BTreeSet::new();
        for _ in 0..60 {
            rt.wheel(x, y, 24.0);
            settle(&mut rt);
            let n = below(&rt);
            assert_eq!(shown_text(&rt, "footer-below"), (n > 0).then(|| format!("+{n} below")));
            counts.insert(n);
        }
        assert_eq!(counts, (0..=n).collect(), "every count from none to all of them");
    }

    /// The list takes the window's height: a tall window shows more rows than 540 points hold.
    #[test]
    fn the_list_grows_with_a_tall_window() {
        let mut r = demo::rows(9);
        r.opener = record;
        let mut rt = Runtime::new(r, view, (SIZE.0, 1400.0), Env { system_dark: true, scale: 2.0 });
        rt.poll = Some(poll);
        rt.frame(0.0);
        settle(&mut rt);
        settle(&mut rt);
        let [_, _, _, h] = rect(&rt, "session-scroll");
        assert!(h > 540.0, "the list is {h} points tall in a 1400-point window");
        assert!(!keyed(&rt, "footer-below"), "all nine asks show");
        let [_, y, _, ph] = rect(&rt, "panel");
        assert!(y >= 0.0 && y + ph <= 1400.0, "the panel stays in the window");
    }

    #[test]
    fn the_footer_names_only_a_live_next_decision() {
        let mut rt = stale_runtime();
        assert_eq!(label(&rt, "footer").as_deref(), Some("⌥⇧Space Open next · ⌥⇧↩ Answer"));
        rt.state.board.set_health(Tool::Claude, ward_core::Health::Down { since: demo::NOW, reason: "x".into() });
        rt.invalidate();
        settle(&mut rt);
        assert!(!label(&rt, "row-cc1").expect("row").ends_with(", next decision"), "no live wait, no next decision");
        assert!(!keyed(&rt, "footer"), "only offline waits: no footer");
    }

    /// One word for a feed that is down, said once where it shows: the header's chip. A row from
    /// it is muted and says so only to VoiceOver.
    #[test]
    fn offline_shows_once_on_a_board_with_an_offline_feed() {
        let rt = stale_runtime();
        for e in rt.elements() {
            for said in [&e.text, &e.label].into_iter().flatten() {
                assert!(!said.contains("stale") && !said.contains("last seen"), "{:?} says {said:?}", e.key);
            }
        }
        let shown: Vec<_> = rt.elements().into_iter().filter_map(|e| e.text).filter(|t| t.contains(say::OFFLINE)).collect();
        assert_eq!(shown, ["offline 30s"], "the chip alone shows it");
        assert_eq!(shown_text(&rt, "meta-oc1").as_deref(), Some("OpenCode · opencode"));
        assert!(label(&rt, "row-oc1").expect("row").ends_with(", offline"), "{:?}", label(&rt, "row-oc1"));
        assert_eq!(shown_text(&rt, "meta-cc1").as_deref(), Some("Claude Code · rune"));
    }

    #[test]
    fn a_stale_mark_is_dimmer_than_a_live_one_and_keeps_its_hue() {
        let p = Palette::new(rune_theme_opencode::kit(true));
        let luma = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        for state in [State::NeedsApproval, State::Error, State::Running, State::Done] {
            assert!(luma(p.mark(state, true)) < luma(p.mark(state, false)), "{state:?}");
        }
        let red = p.mark(State::Error, true);
        assert!(red.r > red.g && red.r > red.b, "a failed mark stays red when stale");
    }

    #[test]
    fn only_a_wait_takes_the_accent_and_only_a_failure_the_danger_colour() {
        for dark in [true, false] {
            let k = rune_theme_opencode::kit(dark);
            let p = Palette::new(k);
            assert_eq!(p.mark(State::NeedsApproval, false), k.c.bg_accent);
            assert_eq!(p.mark(State::NeedsInput, false), k.c.bg_accent);
            assert_eq!(p.mark(State::Error, false), k.c.danger.fg);
            for calm in [State::Running, State::Done, State::Idle] {
                let c = p.mark(calm, false);
                assert!(c != k.c.bg_accent && c != k.c.danger.fg, "{calm:?} stays neutral (dark {dark})");
                assert!((c.r - c.g).abs() < 0.01 && (c.g - c.b).abs() < 0.01, "{calm:?} is a grey: {c:?}");
            }
        }
    }

    #[test]
    fn the_header_alone_counts_what_needs_you() {
        let rt = runtime(true);
        assert_eq!(label(&rt, "header-status").as_deref(), Some("3 need you"));
        assert!(rt.find("section-needs-you").is_none(), "the header already counts these rows");
        // oc1 waits and oc2 failed on the down OpenCode feed; cc1 waits live.
        let rt = stale_runtime();
        assert_eq!(label(&rt, "header-status").as_deref(), Some("1 needs you"));
        assert!(rt.find("section-needs-you").is_none());
    }

    fn rex_runtime() -> Runtime<Rail> {
        let mut rt = runtime(true);
        demo::rex(&mut rt.state);
        rt.invalidate();
        settle(&mut rt);
        rt
    }

    #[test]
    fn rows_from_one_tool_drop_the_tool_name() {
        let rt = runtime_of(demo::launch_rail(true));
        assert_eq!(shown_text(&rt, "meta-oc1").as_deref(), Some("ward"));
        assert_eq!(shown_text(&rt, "meta-oc2").as_deref(), Some("opencode"));
        // The test board mixes OpenCode and Claude Code rows, so each row names its tool.
        let rt = runtime(true);
        assert_eq!(shown_text(&rt, "meta-cc1").as_deref(), Some("Claude Code · rune"));
    }

    #[test]
    fn every_row_shows_its_tools_mark_even_when_the_name_is_dropped() {
        // One tool: the name goes, the mark stays, so the row still reads as its tool.
        let rt = runtime_of(demo::launch_rail(true));
        let label = |rt: &rune::Runtime<Rail>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label);
        assert_eq!(label(&rt, "tool-mark-oc1").as_deref(), Some("OpenCode"));
        let rt = runtime(true);
        assert_eq!(label(&rt, "tool-mark-cc1").as_deref(), Some("Claude Code"));
    }

    #[test]
    fn each_tool_has_its_own_mark_and_capy_follows_the_theme() {
        let all = [Tool::Claude, Tool::Codex, Tool::OpenCode, Tool::T3, Tool::Capy, Tool::Rex];
        let names: BTreeSet<&str> = all.iter().map(|t| mark(*t, true).name).collect();
        assert_eq!(names.len(), all.len(), "no two tools share a mark: {names:?}");
        for t in all {
            assert!(mark(t, true).view_box().is_some() && mark(t, false).view_box().is_some(), "{t:?} draws");
        }
        assert_ne!(mark(Tool::Capy, true).name, mark(Tool::Capy, false).name, "Capy's mark has a light and a dark ink");
        assert_eq!(mark(Tool::Claude, true).name, mark(Tool::Claude, false).name);
    }

    #[test]
    fn a_section_counts_the_rows_it_shows_live_or_offline() {
        let mut r = demo::launch_rail(true);
        demo::stale(&mut r);
        let rt = runtime_of(r);
        assert_eq!(shown_text(&rt, "section-count-working").as_deref(), Some("1"), "the offline row is still a row");
        assert!(!keyed(&rt, "section-stale-working"));
    }

    #[test]
    fn a_rex_row_names_rex_and_the_program_that_reported_it() {
        let rt = rex_runtime();
        assert_eq!(shown_text(&rt, "meta-block:demo#").as_deref(), Some("Rex · probe · rail-rex-test"));
        assert_eq!(shown_text(&rt, "ask-block:demo#").as_deref(), Some("$ pnpm build"));
        assert_eq!(label(&rt, "header-status").as_deref(), Some("4 need you"));
    }

    #[test]
    fn clicking_a_rex_row_opens_its_block() {
        let mut rt = rex_runtime();
        let (x, y) = rt.find("row-block:demo#").expect("row");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(opened(), [Jump::Rex { session: "session:demo".into(), block: "block:demo".into() }]);
    }

    #[test]
    fn a_native_row_whose_process_reports_through_rex_shows_once_and_opens_the_block() {
        let mut rt = rex_runtime();
        let cc1 = ward_core::Key::new(Tool::Claude, "cc1");
        rt.state.board.get_mut(&cc1).unwrap().pid = Some(8256);
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("row-block:demo#").is_none(), "the Rex twin is hidden");
        let (x, y) = rt.find("row-cc1").expect("row");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(opened(), [Jump::Rex { session: "session:demo".into(), block: "block:demo".into() }]);
    }

    #[test]
    fn a_feed_chip_shows_only_for_a_feed_that_is_not_live() {
        let mut rt = runtime(true);
        assert!(rt.find("feed-Rex").is_none(), "unknown: not shown");
        assert!(rt.find("feed-OpenCode").is_none(), "live: not shown");
        for (health, shown) in [
            (Health::Off { reason: "Rex server is not running".into() }, None),
            (Health::Live { since: 0 }, None),
            (Health::Down { since: demo::NOW - 5_000, reason: "event stream closed".into() }, Some("Rex offline 5s")),
        ] {
            rt.state.board.set_health(Tool::Rex, health);
            rt.invalidate();
            settle(&mut rt);
            assert_eq!(label(&rt, "feed-Rex").as_deref(), shown);
        }
    }

    #[test]
    fn every_row_in_the_open_panel_can_be_scrolled_to() {
        let mut rt = runtime_of(demo::full_panel());
        let ids: Vec<String> = rt.state.board.rows(demo::NOW).iter().map(|s| s.key.id.clone()).collect();
        assert!(ids.len() >= 12, "the full panel has {} rows", ids.len());
        settle(&mut rt);
        for id in &ids {
            assert!(rt.find(&format!("row-{id}")).is_some(), "row-{id} is in the panel");
        }
        assert!(rt.elements().iter().all(|e| !e.text.as_deref().unwrap_or_default().ends_with("more")), "no dead \"+N more\"");

        let (x, y) = rt.find("session-scroll").expect("scroll view");
        rt.pointer_move(x, y);
        for _ in 0..30 {
            rt.wheel(x, y, -120.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        assert_eq!(rt.scroll_at_bottom("session-scroll"), Some(true));
        let rect = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect).expect(key);
        let view = rect("session-scroll");
        let last = rect(&format!("row-{}", ids.last().unwrap()));
        assert!(last[1] >= view[1] && last[1] + last[3] <= view[1] + view[3] + 0.5, "the last row {last:?} shows in the scroll view {view:?}");
        // The tenth row is reachable too: scrolled past, above the bottom of the view.
        let tenth = rect(&format!("row-{}", ids[9]));
        assert!(tenth[1] + tenth[3] <= view[1] + view[3], "row 10 {tenth:?} is above the view's bottom {view:?}");
    }

    #[test]
    fn the_closed_strip_keeps_its_cap() {
        let rt = runtime_of(Rail { open: false, ..demo::full_panel() });
        let glyphs = rt.elements().iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("glyph-"))).count();
        assert_eq!(glyphs, STRIP_MAX_ROWS);
    }

    #[test]
    fn a_long_ask_wraps_to_two_lines_instead_of_cutting() {
        let rt = runtime(true);
        let ask = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("ask-cc1")).expect("ask");
        assert_eq!(ask.text.as_deref(), Some("Keep the old focus path behind a flag, or remove it?"));
        assert!(!ask.text_cut, "the whole question shows: {:?}", ask.rect);
    }

    #[test]
    fn three_offline_feeds_wrap_inside_the_panel() {
        let mut rt = runtime(true);
        for tool in [Tool::OpenCode, Tool::Claude, Tool::Rex] {
            rt.state.board.set_health(tool, Health::Down { since: demo::NOW - 125_000, reason: "event stream closed".into() });
        }
        rt.invalidate();
        settle(&mut rt);
        let panel = rect(&rt, "panel");
        for key in ["feed-OpenCode", "feed-Claude", "feed-Rex"] {
            let chip = rect(&rt, key);
            assert!(chip[0] >= panel[0] && chip[0] + chip[2] <= panel[0] + panel[2] - 8.0, "{key} {chip:?} inside the panel {panel:?}");
        }
        assert_eq!(label(&rt, "feed-Rex").as_deref(), Some("Rex offline 2m"));
    }

    // ------------------------------------------------------------ control: answer, message, deny
    //
    // Failure modes: a click sends the wrong answer or to the wrong ask, a button click also
    // opens the session, a click inside a text box opens the session, Enter sends empty text,
    // Escape sends, the panel closes under an open text box, the keyboard is never given back,
    // a text box outlives its row, a Claude Code or Rex row offers to message, a failed message
    // is silent.

    fn control() -> Runtime<Rail> {
        let mut r = demo::control_rail();
        demo::questions(&mut r);
        runtime_of(r)
    }

    fn type_text<S: 'static>(rt: &mut Runtime<S>, typed: &str) {
        for c in typed.chars() {
            rt.key(KeyEvent { key: rune::Key::Text(c.to_string()), mods: rune::Mods::default() });
        }
        settle(rt);
    }

    fn press<S: 'static>(rt: &mut Runtime<S>, key: rune::Key) {
        rt.key(KeyEvent { key, mods: rune::Mods::default() });
        settle(rt);
    }

    /// The reply target of the demo question on `session`'s row (`demo::questions`).
    fn form(session: &str, choices: &[(&str, &str)], custom: bool) -> Reply {
        let mut r = demo::control_rail();
        demo::questions(&mut r);
        let question = r.board.get(&oc(session)).and_then(|s| s.top_ask()).map(|a| a.summary.clone()).unwrap_or_default();
        let choices = choices.iter().map(|(v, l)| Choice { value: (*v).into(), label: (*l).into() }).collect();
        let shape = Shape::Question { question, field: "q0".into(), choices, custom };
        Reply { route: ward_core::Route::OpenCode { session: session.into(), request: format!("{session}-a") }, shape }
    }

    #[test]
    fn a_click_on_an_option_answers_the_question_and_opens_nothing() {
        let mut rt = control();
        assert_eq!(label(&rt, "choice-oc4-0").as_deref(), Some("Left"));
        click(&mut rt, "choice-oc4-1");
        let to = form("oc4", &[("left", "Left"), ("right", "Right")], false);
        assert_eq!(replied(), [Outgoing::Answer { to, answer: Answer::Choose("right".into()) }]);
        assert_eq!(label(&rt, "choice-oc4-1").as_deref(), Some(say::SENDING));
        click(&mut rt, "choice-oc4-0");
        assert_eq!(replied().len(), 1, "an answer in flight ignores clicks");
        assert!(opened().is_empty());
    }

    #[test]
    fn a_question_with_many_options_shows_three_and_more_opens_the_session() {
        let mut rt = control();
        let labels: Vec<_> = (0..4).map(|n| label(&rt, &format!("choice-oc6-{n}"))).collect();
        assert_eq!(labels, [Some("System".into()), Some("OpenCode dark".into()), Some("OpenCode light".into()), None]);
        click(&mut rt, "more-oc6");
        assert_eq!(opened(), [Jump::ClaudeAttach { id: "oc6".into(), config: None }]);
        assert!(replied().is_empty());
    }

    #[test]
    fn question_buttons_keep_to_four_with_more_and_answer_last() {
        let c = |n: usize| (0..n).map(|i| Choice { value: i.to_string(), label: i.to_string() }).collect::<Vec<_>>();
        let kinds = |choices: &[Choice], open| {
            question_buttons(choices, open)
                .iter()
                .map(|b| match b {
                    QuestionButton::Choose(c) => c.value.clone(),
                    QuestionButton::More => "more".into(),
                    QuestionButton::Answer => "answer".into(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&c(4), false), ["0", "1", "2", "3"]);
        assert_eq!(kinds(&c(5), false), ["0", "1", "2", "more"]);
        assert_eq!(kinds(&c(0), true), ["answer"]);
        assert_eq!(kinds(&c(3), true), ["0", "1", "2", "answer"]);
        assert_eq!(kinds(&c(4), true), ["0", "1", "more", "answer"]);
    }

    #[test]
    fn a_long_option_label_is_cut_and_keeps_its_full_text_as_help() {
        assert_eq!(short("Left"), "Left");
        let cut = short("Keep the old focus path behind a flag");
        assert!(cut.ends_with('…') && cut.chars().count() <= CHOICE_CHARS, "{cut}");
    }

    #[test]
    fn answer_opens_a_text_box_that_sends_typed_text_on_enter() {
        let mut rt = control();
        click(&mut rt, "answer-oc7");
        assert!(rt.find("draft").is_some());
        type_text(&mut rt, "Glyph");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [Outgoing::Answer { to: form("oc7", &[], true), answer: Answer::Text("Glyph".into()) }]);
        assert!(rt.find("draft").is_none());
    }

    #[test]
    fn deny_with_a_reason_sends_the_reason_and_escape_sends_nothing() {
        let mut rt = control();
        click(&mut rt, "reason-oc1");
        type_text(&mut rt, "never mind");
        press(&mut rt, rune::Key::Escape);
        assert!(rt.find("draft").is_none());
        assert!(replied().is_empty(), "Escape closes without sending");

        click(&mut rt, "reason-oc1");
        assert_eq!(shown_text(&rt, "draft").unwrap_or_default(), "", "a new box starts empty");
        type_text(&mut rt, "use cargo clean instead");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [oc1(Answer::Deny { reason: Some("use cargo clean instead".into()) })]);
        assert_eq!(label(&rt, "deny-oc1").as_deref(), Some(say::SENDING));
        assert!(opened().is_empty());
    }

    #[test]
    fn enter_on_an_empty_box_sends_nothing_and_keeps_it_open() {
        let mut rt = control();
        click(&mut rt, "reason-oc1");
        type_text(&mut rt, "   ");
        press(&mut rt, rune::Key::Enter);
        assert!(replied().is_empty());
        assert!(rt.find("draft").is_some());
    }

    #[test]
    fn a_click_inside_the_text_box_does_not_open_the_session() {
        let mut rt = control();
        click(&mut rt, "prompt-oc3");
        click(&mut rt, "draft");
        assert!(opened().is_empty());
        assert!(rt.find("draft").is_some());
    }

    #[test]
    fn a_message_goes_to_the_session_says_sent_then_clears() {
        let mut rt = control();
        let (x, y) = rt.find("row-oc3").expect("row");
        rt.pointer_move(x, y);
        settle(&mut rt);
        click(&mut rt, "prompt-oc3");
        type_text(&mut rt, "run the tests again");
        press(&mut rt, rune::Key::Enter);
        let out = Outgoing::Prompt { to: PromptTo::OpenCode { session: "oc3".into() }, text: "run the tests again".into(), delivery: Delivery::Queue };
        assert_eq!(replied(), std::slice::from_ref(&out));
        assert_eq!(shown_text(&rt, "prompt-status-oc3").as_deref(), Some(say::SENDING));

        // The send returns on another thread at some later clock.
        let at = 1.0e6;
        assert_eq!(rt.state.sent(&out, Ok(()), at), Some(at + SENT_S), "a wake for the end of Sent");
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "prompt-status-oc3").as_deref(), Some("Sent"));
        assert!(!rt.state.expire_replies(at + SENT_S - 0.1));
        assert!(rt.state.expire_replies(at + SENT_S), "Sent clears after {SENT_S} s");
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("prompt-status-oc3").is_none());
    }

    #[test]
    fn a_failed_message_says_why() {
        let mut rt = control();
        click(&mut rt, "prompt-oc3");
        type_text(&mut rt, "hi");
        press(&mut rt, rune::Key::Enter);
        rt.state.sent(&replied()[0], Err("failed: no such session".into()), 0.0);
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "prompt-status-oc3-head").as_deref(), Some(say::MESSAGE_NOT_SENT));
        assert_eq!(shown_text(&rt, "prompt-status-oc3").as_deref(), Some("failed: no such session"));
    }

    #[test]
    fn only_live_opencode_rows_offer_a_message() {
        let rt = rex_runtime();
        assert!(rt.find("prompt-oc1").is_none(), "a permission row's message is its deny reason");
        assert!(rt.find("reason-oc1").is_some());
        assert!(rt.find("prompt-oc2").is_some(), "a failed OpenCode row has one");
        assert!(rt.find("prompt-oc3").is_some(), "a working one too");
        for id in ["cc1", "cc2", "cc3", "block:demo#"] {
            assert!(rt.find(&format!("prompt-{id}")).is_none(), "no message on {id}");
        }
        let rt = control();
        assert!(rt.find("prompt-oc4").is_some(), "a question row has one");
        assert!(rt.find("prompt-oc5").is_some(), "a recent row too");
        let rt = stale_runtime();
        assert!(rt.find("prompt-oc2").is_none(), "a stale row cannot take a message");
    }

    #[test]
    fn an_open_text_box_keeps_the_panel_open_until_it_closes() {
        let mut rt = control();
        let (x, y) = rt.find("row-oc3").expect("row");
        rt.pointer_move(x, y);
        settle(&mut rt);
        click(&mut rt, "prompt-oc3");
        rt.pointer_leave();
        settle(&mut rt);
        assert!(rt.state.open && rt.find("draft").is_some(), "the pointer left, the box stays");
        press(&mut rt, rune::Key::Escape);
        assert!(!rt.state.open, "closing the box with the pointer away closes the panel");
    }

    #[test]
    fn one_text_box_at_a_time_and_its_button_toggles_it() {
        let mut rt = control();
        click(&mut rt, "prompt-oc3");
        click(&mut rt, "reason-oc1");
        assert_eq!(rt.state.draft, Some(reason_oc1()));
        click(&mut rt, "reason-oc1");
        assert!(rt.state.draft.is_none());
    }

    #[test]
    fn a_text_box_closes_when_its_ask_goes_away() {
        let mut rt = control_composed();
        click(&mut rt, "reason-oc1");
        rt.state.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "oc1")).unwrap().asks.clear();
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.state.draft.is_none());
        assert_eq!(linked().last(), Some(&None), "the composer hides, which gives the keys back");
    }

    #[test]
    fn a_failed_answer_shows_on_the_question_and_its_options_work_again() {
        let mut rt = control();
        click(&mut rt, "choice-oc4-0");
        rt.state.sent(&replied()[0], Err("already answered".into()), 0.0);
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "reply-error-oc4").as_deref(), Some("already answered"));
        click(&mut rt, "choice-oc4-0");
        assert_eq!(replied().len(), 2);
    }

    // ------------------------------------------------------------ the composer
    //
    // Failure modes: a button click takes the keyboard (the user's next keystrokes go to the
    // rail, not their editor), the box covers the row under it, the composer draws the box away
    // from its slot, Enter sends to the wrong place, Escape or a lost focus sends, a closed box
    // keeps the keys, a scroll leaves the box floating over other rows, a row moving under the
    // box (its session finished) throws away what was typed.

    fn control_composed() -> Runtime<Rail> {
        let mut r = demo::control_rail();
        demo::questions(&mut r);
        with_composer(r)
    }

    fn reason_oc1() -> DraftTarget {
        DraftTarget::Reason { to: Reply::opencode_permission("oc1", "oc1-a", vec![]) }
    }

    #[test]
    fn buttons_never_reach_for_the_keyboard() {
        let mut rt = control_composed();
        click(&mut rt, "allow-oc1");
        click(&mut rt, "allow-oc1");
        click(&mut rt, "choice-oc4-1");
        click(&mut rt, "more-oc6");
        assert_eq!(replied().len(), 2, "Allow and the option went out");
        assert!(linked().is_empty(), "no composer, so no keys: {:?}", linked());
        let mut rt = control_composed();
        click(&mut rt, "deny-oc1");
        assert_eq!(replied().last(), Some(&oc1(Answer::Deny { reason: None })));
        assert!(linked().is_empty());
    }

    #[test]
    fn a_draft_reserves_a_slot_under_its_row_and_hands_its_rect_to_the_composer() {
        let mut rt = control_composed();
        let before = rect(&rt, "item-oc1");
        click(&mut rt, "reason-oc1");
        let slot = rect(&rt, "draft-slot");
        assert_eq!(slot[3], FIELD_H);
        let reply = rect(&rt, "reply-oc1");
        assert!(slot[1] >= reply[1] + reply[3], "the slot {slot:?} sits under the buttons {reply:?}");
        assert!(rect(&rt, "item-oc1")[3] >= before[3] + FIELD_H, "the row grows to make room");
        assert_eq!(linked(), [Some(Open { target: reason_oc1(), slot, choice: false })]);
        assert!(rt.find("draft").is_none(), "the composer draws the box, not the rail");
    }

    #[test]
    fn without_a_composer_the_preview_draws_the_box_in_its_slot() {
        let mut rt = control();
        click(&mut rt, "reason-oc1");
        assert_eq!(rect(&rt, "draft"), rect(&rt, "draft-slot"));
    }

    #[test]
    fn closing_the_draft_hides_the_composer_and_reopening_it_shows_it_again() {
        let mut rt = control_composed();
        click(&mut rt, "reason-oc1");
        click(&mut rt, "reason-oc1");
        assert_eq!(linked().last(), Some(&None));
        click(&mut rt, "reason-oc1");
        assert!(matches!(linked().last(), Some(Some(open)) if open.target == reason_oc1()));
    }

    #[test]
    fn scrolling_the_rail_closes_the_draft() {
        let mut rt = with_composer(demo::full_panel());
        settle(&mut rt);
        rt.state.open_draft(DraftTarget::message(PromptTo::OpenCode { session: "oc1".into() }));
        rt.invalidate();
        settle(&mut rt);
        assert!(matches!(linked().last(), Some(Some(_))));
        let (x, y) = rt.find("session-scroll").expect("scroll view");
        rt.pointer_move(x, y);
        for _ in 0..5 {
            rt.wheel(x, y, -120.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        assert!(rt.state.draft.is_none());
        assert_eq!(linked().last(), Some(&None));
    }

    #[test]
    fn a_row_moving_under_the_box_moves_the_box_and_keeps_the_draft() {
        let mut rt = control_composed();
        click(&mut rt, "prompt-oc3");
        leave_panel(&mut rt);
        let Some(Some(first)) = linked().last().cloned() else { panic!("shown: {:?}", linked()) };
        rt.state.board.remove(&ward_core::Key::new(Tool::OpenCode, "oc1"));
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.state.draft.is_some());
        let Some(Some(moved)) = linked().last().cloned() else { panic!("still shown: {:?}", linked()) };
        assert!(moved.slot[1] < first.slot[1], "the box followed its slot up: {first:?} -> {moved:?}");
        let drawn = rect(&rt, "draft-slot");
        assert!(moved.slot.iter().zip(drawn).all(|(a, b)| (a - b).abs() < 0.5), "{moved:?} is where the slot is: {drawn:?}");
    }

    #[test]
    fn the_rail_takes_a_close_only_for_the_draft_that_is_open() {
        let mut rt = control_composed();
        click(&mut rt, "reason-oc1");
        let prompt = DraftTarget::message(PromptTo::OpenCode { session: "oc3".into() });
        rt.state.finish(&prompt, None, 0.0);
        assert_eq!(rt.state.draft, Some(reason_oc1()), "a late close from another box changes nothing");
        rt.state.finish(&reason_oc1(), None, 0.0);
        assert!(rt.state.draft.is_none());
        assert!(replied().is_empty());
        assert_eq!(linked().last(), Some(&None));
    }

    #[test]
    fn a_send_from_the_composer_marks_the_row_and_closes_the_draft() {
        let mut rt = control_composed();
        click(&mut rt, "reason-oc1");
        let out = oc1(Answer::Deny { reason: Some("no".into()) });
        rt.state.finish(&reason_oc1(), Some(out.clone()), 0.0);
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(replied(), std::slice::from_ref(&out));
        assert_eq!(label(&rt, "deny-oc1").as_deref(), Some(say::SENDING));
        assert!(rt.state.draft.is_none());
        rt.state.finish(&reason_oc1(), Some(out), 0.0);
        assert_eq!(replied().len(), 1, "a second Enter after the box closed sends nothing");
    }

    /// Takes a row off the board. The panel is centered on the screen edge, so it shrinks and
    /// every row moves, with no scroll.
    /// The control board with the one question that takes text, short enough that the list
    /// does not scroll and the panel's height follows its rows.
    fn short_board() -> Rail {
        let mut r = demo::control_rail();
        demo::questions(&mut r);
        r.board.remove(&ward_core::Key::new(Tool::OpenCode, "oc6"));
        r
    }

    /// The pointer leaves the panel; an open draft keeps it open, and it centres again, so a
    /// change in its rows moves it (`Hold`).
    fn leave_panel(rt: &mut Runtime<Rail>) {
        rt.pointer_leave();
        settle(rt);
        assert!(rt.state.open && rt.state.hold.is_none());
    }

    /// The pointer comes back onto the panel header, so the panel stays open once the box closes.
    fn back_in(rt: &mut Runtime<Rail>) {
        let (x, y) = rt.find("header").expect("header");
        rt.pointer_move(x, y);
        settle(rt);
    }

    fn drop_row(rt: &mut Runtime<Rail>, id: &str) {
        rt.state.board.remove(&ward_core::Key::new(Tool::OpenCode, id));
        rt.invalidate();
        settle(rt);
    }

    #[test]
    fn a_deny_reason_sends_on_enter_after_the_panel_moved_under_its_box() {
        let mut rt = runtime_of(short_board());
        click(&mut rt, "reason-oc1");
        type_text(&mut rt, "use cargo");
        leave_panel(&mut rt);
        let before = rect(&rt, "draft-slot");
        drop_row(&mut rt, "oc5");
        assert_ne!(rect(&rt, "draft-slot"), before, "the panel moved");
        back_in(&mut rt);
        type_text(&mut rt, " clean instead");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [oc1(Answer::Deny { reason: Some("use cargo clean instead".into()) })]);
        assert_eq!(label(&rt, "deny-oc1").as_deref(), Some(say::SENDING));
    }

    #[test]
    fn a_message_then_a_deny_reason_on_another_row_both_send() {
        // The board of the scripted video, short enough that the panel's height follows its rows.
        let mut rt = runtime_of(demo::control_rail());
        click(&mut rt, "prompt-oc3");
        type_text(&mut rt, "run the tests again");
        press(&mut rt, rune::Key::Enter);
        let message = Outgoing::Prompt { to: PromptTo::OpenCode { session: "oc3".into() }, text: "run the tests again".into(), delivery: Delivery::Queue };
        let at = 1.0e6;
        rt.state.sent(&message, Ok(()), at);
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "prompt-status-oc3").as_deref(), Some("Sent"));

        click(&mut rt, "reason-oc1");
        assert_eq!(rt.state.draft, Some(reason_oc1()));
        type_text(&mut rt, "use cargo nextest");
        leave_panel(&mut rt);
        // "Sent" ends while the user types: the panel shrinks under the box.
        let before = rect(&rt, "draft-slot");
        assert!(rt.state.expire_replies(at + SENT_S));
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("draft").is_some(), "the box stays open");
        assert_ne!(rect(&rt, "draft-slot"), before, "the panel moved");
        back_in(&mut rt);
        type_text(&mut rt, " instead");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [message, oc1(Answer::Deny { reason: Some("use cargo nextest instead".into()) })]);
        assert_eq!(label(&rt, "deny-oc1").as_deref(), Some(say::SENDING));
    }

    #[test]
    fn the_composer_box_follows_a_moving_panel_and_its_enter_sends_for_each_target() {
        let oc7 = form("oc7", &[], true);
        let text = Outgoing::Answer { to: oc7.clone(), answer: Answer::Text("Glyph".into()) };
        let message = Outgoing::Prompt { to: PromptTo::OpenCode { session: "oc3".into() }, text: "run it".into(), delivery: Delivery::Queue };
        for (button, target, out, status) in [
            ("prompt-oc3", DraftTarget::message(PromptTo::OpenCode { session: "oc3".into() }), message, ("prompt-status-oc3", true)),
            ("reason-oc1", reason_oc1(), oc1(Answer::Deny { reason: Some("no".into()) }), ("deny-oc1", false)),
            ("answer-oc7", DraftTarget::Text { to: oc7 }, text, ("answer-oc7", false)),
        ] {
            REPLIED.with(|r| r.borrow_mut().clear());
            let mut rt = with_composer(short_board());
            click(&mut rt, button);
            leave_panel(&mut rt);
            let Some(Some(first)) = linked().last().cloned() else { panic!("{button}: shown: {:?}", linked()) };
            drop_row(&mut rt, "oc5");
            assert_eq!(rt.state.draft.as_ref(), Some(&target), "{button}: the panel moved, the draft stays");
            let Some(Some(moved)) = linked().last().cloned() else { panic!("{button}: still shown: {:?}", linked()) };
            assert_ne!(moved.slot, first.slot, "{button}: the box followed its slot");

            // What the composer's Enter hands back, through the same path as the live app.
            let mut composer = composer(moved.target.clone());
            type_text(&mut composer, match &out {
                Outgoing::Prompt { text, .. } => text,
                Outgoing::Answer { answer: Answer::Deny { reason: Some(r) }, .. } => r,
                Outgoing::Answer { answer: Answer::Text(t), .. } => t,
                other => panic!("{other:?}"),
            });
            press(&mut composer, rune::Key::Enter);
            back_in(&mut rt);
            for (target, out) in DONE.with(|d| std::mem::take(&mut *d.borrow_mut())) {
                rt.state.finish(&target, out, 0.0);
            }
            rt.invalidate();
            settle(&mut rt);
            assert_eq!(replied(), std::slice::from_ref(&out), "{button}");
            let shown = if status.1 { shown_text(&rt, status.0) } else { label(&rt, status.0) };
            assert_eq!(shown.as_deref(), Some(say::SENDING), "{button}");
            assert!(rt.state.draft.is_none());
        }
    }

    /// The composer's box at this slot.
    const AT: [f32; 4] = [40.0, 300.0, 300.0, FIELD_H];

    fn composer(target: DraftTarget) -> Runtime<Composer> {
        let mut c = Composer::new(Arc::new(|t: &DraftTarget, out| DONE.with(|d| d.borrow_mut().push((t.clone(), out)))));
        c.set(Some(Open { target, slot: AT, choice: false }));
        let mut rt = Runtime::new(c, composer_view, SIZE, Env { system_dark: true, scale: 2.0 });
        rt.frame(0.0);
        rt
    }

    #[test]
    fn the_composer_draws_its_box_at_the_slot_and_nothing_else() {
        let rt = composer(reason_oc1());
        assert_eq!(rect(&rt, "draft"), AT);
        let mut hidden = Runtime::new(Composer::new(Arc::new(|_: &DraftTarget, _| {})), composer_view, SIZE, Env { system_dark: true, scale: 2.0 });
        hidden.frame(0.0);
        assert!(hidden.find("draft").is_none());
    }

    #[test]
    fn enter_in_the_composer_builds_the_outgoing_for_each_target() {
        let oc3 = PromptTo::OpenCode { session: "oc3".into() };
        let oc7 = form("oc7", &[], true);
        for (target, out) in [
            (DraftTarget::message(oc3), Outgoing::Prompt { to: PromptTo::OpenCode { session: "oc3".into() }, text: "run it".into(), delivery: Delivery::Queue }),
            (reason_oc1(), oc1(Answer::Deny { reason: Some("run it".into()) })),
            (DraftTarget::Text { to: oc7.clone() }, Outgoing::Answer { to: oc7.clone(), answer: Answer::Text("run it".into()) }),
        ] {
            DONE.with(|d| d.borrow_mut().clear());
            let mut rt = composer(target.clone());
            type_text(&mut rt, " run it ");
            press(&mut rt, rune::Key::Enter);
            assert_eq!(done(), [(target, Some(out))]);
        }
    }

    #[test]
    fn enter_on_an_empty_composer_sends_nothing() {
        let mut rt = composer(reason_oc1());
        type_text(&mut rt, "  ");
        press(&mut rt, rune::Key::Enter);
        assert!(done().is_empty());
    }

    #[test]
    fn escape_in_the_composer_sends_nothing_and_the_rail_draft_clears() {
        let mut rt = composer(reason_oc1());
        type_text(&mut rt, "never mind");
        press(&mut rt, rune::Key::Escape);
        assert_eq!(done(), [(reason_oc1(), None)]);

        let mut rail = control_composed();
        click(&mut rail, "reason-oc1");
        for (target, out) in done() {
            rail.state.finish(&target, out, 0.0);
        }
        assert!(rail.state.draft.is_none());
        assert!(replied().is_empty());
        assert_eq!(linked().last(), Some(&None));
    }

    #[test]
    fn losing_the_keyboard_closes_the_composer_but_not_before_it_had_it() {
        let mut rt = composer(reason_oc1());
        rt.window_focus(false);
        settle(&mut rt);
        assert!(done().is_empty(), "a blur before the focus arrived is not a click away");
        rt.window_focus(true);
        rt.window_focus(false);
        settle(&mut rt);
        assert_eq!(done(), [(reason_oc1(), None)], "a click in another app closes the box");
    }

    #[test]
    fn the_composer_keeps_the_text_when_its_slot_moves_and_starts_empty_for_another_target() {
        let mut c = Composer::new(Arc::new(|_: &DraftTarget, _| {}));
        c.set(Some(Open { target: reason_oc1(), slot: AT, choice: false }));
        c.edit = TextEdit::new("half typed");
        c.set(Some(Open { target: reason_oc1(), slot: [40.0, 200.0, 300.0, FIELD_H], choice: false }));
        assert_eq!(c.edit.text, "half typed");
        c.set(Some(Open { target: DraftTarget::Text { to: form("oc7", &[], true) }, slot: AT, choice: false }));
        assert_eq!(c.edit.text, "");
        c.set(None);
        assert!(c.open.is_none());
    }

    // ------------------------------------------------------------ steer now, queue for later

    /// t3-d works in run `run:t3-d:7` (`demo::t3_rail`); t3-e finished.
    fn t3_message(thread: &str, text: &str, delivery: ward_core::Delivery) -> Outgoing {
        Outgoing::Prompt { to: PromptTo::T3 { thread: thread.into() }, text: text.into(), delivery }
    }

    fn steer(run: &str) -> ward_core::Delivery {
        ward_core::Delivery::Steer { run: run.into() }
    }

    fn shows(rt: &Runtime<Rail>, label: &str) -> bool {
        rt.elements().into_iter().any(|e| e.label.as_deref() == Some(label) || e.text.as_deref() == Some(label))
    }

    fn t3_thread<'a>(rt: &'a mut Runtime<Rail>, id: &str) -> &'a mut ward_core::Session {
        rt.state.board.get_mut(&ward_core::Key::new(Tool::T3, id)).expect("the thread")
    }

    #[test]
    fn a_running_t3_thread_s_box_offers_steer_now_and_queue_for_later_and_queues_unless_steer_is_pressed() {
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        assert_eq!(label(&rt, "mode-steer-t3-d").as_deref(), Some(say::STEER_NOW));
        assert_eq!(label(&rt, "mode-queue-t3-d").as_deref(), Some(say::QUEUE_LATER));
        assert!(shows(&rt, say::PLACEHOLDER_QUEUE), "the box opens on Queue for later");
        type_text(&mut rt, "keep the old API");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-d", "keep the old API", ward_core::Delivery::Queue)]);
        assert!(rt.state.draft.is_none());
    }

    #[test]
    fn steer_now_sends_into_the_run_that_was_active_when_it_was_pressed() {
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        click(&mut rt, "mode-steer-t3-d");
        assert!(shows(&rt, say::PLACEHOLDER_STEER));
        type_text(&mut rt, "use the existing row");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-d", "use the existing row", steer("run:t3-d:7"))]);
        assert_eq!(shown_text(&rt, "prompt-status-t3-d").as_deref(), Some(say::SENDING));
    }

    #[test]
    fn an_enter_built_on_the_choice_before_the_last_one_sends_nothing() {
        // The composer built a steer, but the user had already pressed Queue for later.
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        click(&mut rt, "mode-steer-t3-d");
        let stale = rt.state.draft.clone().expect("the box");
        click(&mut rt, "mode-queue-t3-d");
        rt.state.finish(&stale, Some(t3_message("t3-d", "stop", steer("run:t3-d:7"))), 0.0);
        assert!(replied().is_empty(), "no steer the box no longer shows");
        assert!(matches!(&rt.state.draft, Some(DraftTarget::Prompt { delivery: ward_core::Delivery::Queue, .. })), "the box stays open on Queue for later");
    }

    #[test]
    fn queue_for_later_after_steer_now_queues() {
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        click(&mut rt, "mode-steer-t3-d");
        type_text(&mut rt, "then bump the version");
        click(&mut rt, "mode-queue-t3-d");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-d", "then bump the version", ward_core::Delivery::Queue)]);
    }

    #[test]
    fn a_steer_whose_run_moved_or_ended_is_not_sent_and_never_becomes_a_queue() {
        // A new run started after Steer now was pressed: it is not the run the user steers.
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        click(&mut rt, "mode-steer-t3-d");
        type_text(&mut rt, "stop and revert");
        t3_thread(&mut rt, "t3-d").run = Some("run:t3-d:8".into());
        rt.invalidate();
        settle(&mut rt);
        press(&mut rt, rune::Key::Enter);
        assert!(replied().is_empty(), "nothing goes to the new run, and nothing queues");
        assert_eq!(shown_text(&rt, "note-t3-d").as_deref(), Some(say::NOTE_STEER_STALE));
        assert!(rt.state.draft.is_some() && rt.state.preview.text == "stop and revert", "the box keeps the text");
        // Pressing Steer now again takes the run that is active now.
        click(&mut rt, "mode-steer-t3-d");
        assert!(rt.find("note-t3-d").is_none());
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-d", "stop and revert", steer("run:t3-d:8"))]);

        // The run ended: the thread is done and has no run. The asking threads are gone, so the
        // row stays in view as it moves among the finished ones.
        REPLIED.with(|r| r.borrow_mut().clear());
        let mut r = demo::t3_rail();
        for id in ["t3-a", "t3-b", "t3-c"] {
            r.board.remove(&ward_core::Key::new(Tool::T3, id));
        }
        let mut rt = runtime_of(r);
        click(&mut rt, "prompt-t3-d");
        click(&mut rt, "mode-steer-t3-d");
        type_text(&mut rt, "stop");
        let s = t3_thread(&mut rt, "t3-d");
        s.run = None;
        s.set_base(ward_core::Base::Done, demo::NOW);
        rt.invalidate();
        settle(&mut rt);
        press(&mut rt, rune::Key::Enter);
        assert!(replied().is_empty());
        assert_eq!(shown_text(&rt, "note-t3-d").as_deref(), Some(say::NOTE_STEER_STALE));
        // Queue for later is still there to pick, and sends as the next turn.
        click(&mut rt, "mode-queue-t3-d");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-d", "stop", ward_core::Delivery::Queue)]);
    }

    #[test]
    fn steer_now_pressed_after_the_run_ended_says_so_and_the_box_stays_on_queue() {
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        t3_thread(&mut rt, "t3-d").run = None;
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("mode-steer-t3-d").is_none(), "no run, nothing to steer: one box that queues");
        // A press on Steer now the composer drew before the run ended.
        rt.state.choose(true);
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "note-t3-d").as_deref(), Some(say::NOTE_STEER_STALE));
        assert_eq!(rt.state.draft, Some(DraftTarget::message(PromptTo::T3 { thread: "t3-d".into() })));
        type_text(&mut rt, "later");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-d", "later", ward_core::Delivery::Queue)]);
    }

    #[test]
    fn an_idle_t3_thread_and_other_tools_keep_one_box_that_queues() {
        let mut rt = runtime_of(demo::t3_rail());
        click(&mut rt, "prompt-t3-e");
        assert!(rt.find("mode-steer-t3-e").is_none() && rt.find("mode-queue-t3-e").is_none());
        assert!(shows(&rt, say::PLACEHOLDER_THREAD));
        type_text(&mut rt, "next up: the changelog");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [t3_message("t3-e", "next up: the changelog", ward_core::Delivery::Queue)]);

        let mut rt = control();
        click(&mut rt, "prompt-oc3");
        assert!(rt.find("mode-steer-oc3").is_none(), "OpenCode has no steer");
        assert!(shows(&rt, say::PLACEHOLDER_SESSION));
    }

    #[test]
    fn the_composer_shows_the_choice_and_its_press_reaches_the_rail_which_keeps_the_text() {
        PICKED.with(|p| p.borrow_mut().clear());
        let mut rt = with_composer(demo::t3_rail());
        click(&mut rt, "prompt-t3-d");
        let Some(Some(open)) = linked().last().cloned() else { panic!("shown: {:?}", linked()) };
        assert!(open.choice, "a running T3 thread's box offers the choice");
        assert_eq!(open.target, DraftTarget::message(PromptTo::T3 { thread: "t3-d".into() }));

        // The composer draws both choices over its box; a press goes to the rail.
        let mut c = Composer::new(Arc::new(|t: &DraftTarget, out| DONE.with(|d| d.borrow_mut().push((t.clone(), out)))));
        c.chooser = Arc::new(|steer| PICKED.with(|p| p.borrow_mut().push(steer)));
        c.set(Some(open));
        let mut composer = Runtime::new(c, composer_view, SIZE, Env { system_dark: true, scale: 2.0 });
        composer.frame(0.0);
        assert_eq!(composer.elements().into_iter().find(|e| e.key.as_deref() == Some("mode-steer-t3-d")).and_then(|e| e.label).as_deref(), Some(say::STEER_NOW));
        type_text(&mut composer, "use the existing row");
        let (x, y) = composer.find("mode-steer-t3-d").expect("Steer now");
        composer.pointer_down(x, y);
        composer.pointer_up(x, y);
        settle(&mut composer);
        assert_eq!(PICKED.with(|p| p.borrow().clone()), [true]);

        // The rail captures the run and hands the composer the new target; the text stays.
        rt.state.choose(true);
        let Some(Some(steering)) = linked().last().cloned() else { panic!("still shown") };
        assert_eq!(steering.target, DraftTarget::Prompt { to: PromptTo::T3 { thread: "t3-d".into() }, delivery: steer("run:t3-d:7") });
        composer.state.set(Some(steering));
        composer.invalidate();
        settle(&mut composer);
        assert_eq!(composer.state.edit.text, "use the existing row");
        press(&mut composer, rune::Key::Enter);
        for (target, out) in done() {
            rt.state.finish(&target, out, 0.0);
        }
        assert_eq!(replied(), [t3_message("t3-d", "use the existing row", steer("run:t3-d:7"))]);
    }

    // ------------------------------------------------------------ summary, waits, dissolve

    /// An element whose key starts with `prefix` is drawn.
    fn keyed<S: 'static>(rt: &Runtime<S>, prefix: &str) -> bool {
        rt.elements().into_iter().any(|e| e.key.as_deref().is_some_and(|k| k.starts_with(prefix)) && e.opacity > 0.0)
    }

    /// OpenCode reports the reply: the ask leaves `id`'s row.
    fn replied_on(rt: &mut Runtime<Rail>, id: &str) {
        rt.state.board.get_mut(&ward_core::Key::new(Tool::OpenCode, id)).unwrap().asks.clear();
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn an_answer_from_the_rail_dissolves_its_glyph_on_its_row_then_the_new_mark_shows() {
        let mut rt = runtime(true);
        click(&mut rt, "deny-oc1");
        replied_on(&mut rt, "oc1");
        assert!(keyed(&rt, "dissolve-oc1-"), "the padlock dissolves on its row");
        assert!(!keyed(&rt, "mark-oc1"), "the dissolve holds the lane until it ends");
        settle(&mut rt);
        settle(&mut rt);
        assert!(!keyed(&rt, "dissolve-"), "nothing is left behind");
        assert!(rt.state.dissolves.is_empty());
        assert!(keyed(&rt, "mark-oc1"), "the running mark takes the lane");
    }

    #[test]
    fn an_option_answer_dissolves_too() {
        let mut rt = control();
        click(&mut rt, "choice-oc4-1");
        replied_on(&mut rt, "oc4");
        assert!(keyed(&rt, "dissolve-oc4-"));
    }

    #[test]
    fn an_ask_answered_elsewhere_just_goes() {
        let mut rt = runtime(true);
        replied_on(&mut rt, "oc1");
        assert!(!keyed(&rt, "dissolve-"));
        assert!(keyed(&rt, "mark-oc1"));
    }

    #[test]
    fn a_failed_answer_does_not_dissolve() {
        let mut rt = runtime(true);
        click(&mut rt, "deny-oc1");
        rt.state.sent(&oc1(Answer::Deny { reason: None }), Err("already answered".into()), 0.0);
        replied_on(&mut rt, "oc1");
        assert!(!keyed(&rt, "dissolve-"));
    }

    #[test]
    fn under_reduce_motion_the_glyph_goes_with_no_dots() {
        let mut rt = runtime(true);
        rt.state.reduce_motion = true;
        click(&mut rt, "deny-oc1");
        replied_on(&mut rt, "oc1");
        assert!(!keyed(&rt, "dissolve-"));
        assert!(keyed(&rt, "mark-oc1"));
    }

    #[test]
    fn on_the_closed_strip_the_strip_glyph_dissolves() {
        let mut rt = runtime(false);
        rt.state.press_deny(&ward_core::Key::new(Tool::OpenCode, "oc1"), 0.0, None);
        replied_on(&mut rt, "oc1");
        assert!(keyed(&rt, "dissolve-oc1-"));
        settle(&mut rt);
        settle(&mut rt);
        assert!(!keyed(&rt, "dissolve-"));
        assert!(keyed(&rt, "glyph-oc1"));
    }

    #[test]
    fn a_finished_session_shows_its_summary_and_a_running_one_does_not() {
        let mut r = demo::launch_rail(true);
        let oc3 = ward_core::Key::new(Tool::OpenCode, "oc3");
        r.board.get_mut(&oc3).unwrap().summary = Some("left over".into());
        let rt = runtime_of(r);
        assert_eq!(shown_text(&rt, "summary-oc5").as_deref(), Some("Bumped wgpu to 27; all rune-render tests pass."));
        assert!(!keyed(&rt, "summary-oc3"));
    }

    /// The owner's switch: today's stats are the count's tooltip, or not shown. Either way the
    /// header has no stats text of its own.
    #[test]
    fn the_header_shows_todays_waits_only_once_an_ask_was_cleared() {
        let help = |rt: &Runtime<Rail>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("header-status")).and_then(|e| e.help);
        let rt = runtime_of(demo::launch_rail(true));
        let want = say::WAIT_STAT_TOOLTIP.then(|| "today · 14 asks · 38s median".to_owned());
        assert_eq!(help(&rt), want);
        assert!(!keyed(&rt, "header-waits"));
        assert_eq!(help(&runtime(true)), None);
    }

    #[test]
    fn the_wait_stat_reads_like_the_rail_s_ages() {
        let mut log = WaitLog::default();
        assert_eq!(wait_stat(&log, 20261205), None);
        log.record(20261205, 125_000);
        assert_eq!(wait_stat(&log, 20261205).as_deref(), Some("today · 1 ask · 2m median"));
        assert_eq!(wait_stat(&log, 20261206), None, "yesterday's log reads empty");
    }

    // ------------------------------------------------------------ stakes: fire, quench, discharge
    //
    // Failure modes: a routine command burns; an armed destructive row does not; the fire keeps
    // burning (and keeps frames coming) after Deny, a timeout or the pointer leaving; Deny sends
    // no shockwave, or a routine Deny sends one; a sent answer leaves no ripple; any of it plays
    // under Reduce Motion, or Reduce Motion leaves an armed destructive row looking routine.

    use crate::gfx;

    fn stakes() -> Runtime<Rail> {
        runtime_of(demo::stakes_rail())
    }

    /// The marks of the effect slots drawn now.
    fn effects(rt: &Runtime<Rail>) -> Vec<u32> {
        rt.effect_slots().map(|s| s.mark).collect()
    }

    /// A click and one frame, so a short one-shot is still running.
    fn tap(rt: &mut Runtime<Rail>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn run(rt: &mut Runtime<Rail>, seconds: f64) {
        for _ in 0..(seconds * 60.0).ceil() as usize {
            rt.frame(1.0 / 60.0);
        }
    }

    fn border(rt: &Runtime<Rail>, key: &str) -> Option<Color> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.border_color)
    }

    #[test]
    fn a_destructive_command_shows_a_danger_hairline_at_rest_and_a_routine_one_does_not() {
        let rt = stakes();
        let danger = Palette::new(rune_theme_opencode::kit(true)).danger;
        let hairline = border(&rt, "ask-rm1").expect("the destructive inset has a border");
        assert!((hairline.r - danger.r).abs() < 1e-3 && (hairline.g - danger.g).abs() < 1e-3, "in the danger colour");
        assert_eq!(border(&rt, "ask-oc1"), None);
        assert!(effects(&rt).is_empty(), "nothing moves at rest");
    }

    /// A destructive ask reads apart at a glance: a red glyph of its own on the closed strip,
    /// not the lock `cargo test` draws, and its kind named over the command on the row.
    #[test]
    fn a_destructive_ask_has_its_own_red_glyph_on_the_strip_and_names_its_kind_on_the_row() {
        let fills = |rt: &Runtime<Rail>, key: &str| {
            let root = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).path;
            rt.elements().into_iter().filter(|e| e.path.starts_with(&root) && e.fill.a > 0.0).map(|e| e.fill).collect::<Vec<_>>()
        };
        let mut r = demo::stakes_rail();
        r.open = false;
        let rt = runtime_of(r);
        let p = Palette::new(rune_theme_opencode::kit(true));
        let (rm, test) = (fills(&rt, "glyph-rm1"), fills(&rt, "glyph-oc1"));
        assert!(!rm.is_empty() && rm.iter().all(|&f| f == p.danger), "rm -rf draws in the danger colour: {rm:?}");
        assert!(test.iter().all(|&f| f != p.danger), "cargo test does not");
        assert_ne!(rm.len(), test.len(), "and the two glyphs differ in shape, not only colour");

        let rt = stakes();
        assert_eq!(shown_text(&rt, "danger-rm1").as_deref(), Some("Destructive · rm -r, git reset --hard"));
        assert!(!keyed(&rt, "danger-oc1"), "a routine command has no such label");
    }

    #[test]
    fn arming_a_destructive_allow_sets_its_row_on_fire_until_it_is_disarmed() {
        let mut rt = stakes();
        click(&mut rt, "allow-rm1");
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
        for mark in [gfx::FIRE, gfx::GLOW, gfx::HAZE] {
            assert!(effects(&rt).contains(&mark), "mark {mark} burns while armed");
        }
        let remounted = rt.elements().into_iter().filter(|e| e.exiting && e.path.contains("row-rm1")).map(|e| e.path).collect::<Vec<_>>();
        assert!(remounted.is_empty(), "the fire slots never remount the row's text: {remounted:?}");
        // Past the confirm's three seconds and the cooling, nothing is left.
        run(&mut rt, CONFIRM_S + gfx::COOL_S + 0.1);
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::ALLOW_ONCE));
        assert!(effects(&rt).is_empty(), "{:?}", effects(&rt));
        assert!(rt.state.flares.is_empty());
    }

    /// On a burning row Deny, the way out, must read apart from the armed Allow beside it. In
    /// light mode the armed Submit and the Contrast button are the same near-black.
    #[test]
    fn in_light_mode_deny_reads_apart_from_an_armed_allow_on_a_burning_row() {
        for dark in [true, false] {
            let mut rt = runtime_in(demo::stakes_rail(), dark);
            click(&mut rt, "allow-rm1");
            assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
            let fill = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.fill).unwrap();
            let ratio = contrast(fill("allow-rm1"), fill("deny-rm1"));
            assert!(ratio >= 4.5, "armed Allow and Deny differ {ratio:.2}:1 in {}", if dark { "dark" } else { "light" });
        }
    }

    #[test]
    fn leaving_an_armed_destructive_row_cools_its_fire() {
        let mut rt = stakes();
        click(&mut rt, "allow-rm1");
        let (x, y) = rt.find("row-oc3").expect("another row");
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        assert!(effects(&rt).contains(&gfx::FIRE), "the fire cools, it does not vanish");
        run(&mut rt, gfx::COOL_S + 0.1);
        assert!(!effects(&rt).contains(&gfx::FIRE));
    }

    #[test]
    fn a_routine_allow_never_burns_and_its_send_sweeps_a_ripple() {
        let mut rt = stakes();
        tap(&mut rt, "allow-oc1");
        assert_eq!(replied(), [oc1(Answer::Allow)], "one press sends");
        assert_eq!(effects(&rt), [gfx::RIPPLE]);
        run(&mut rt, gfx::RIPPLE_S + 0.1);
        assert!(effects(&rt).is_empty());
    }

    #[test]
    fn a_question_choice_sweeps_a_ripple() {
        let mut rt = control();
        tap(&mut rt, "choice-oc4-1");
        assert_eq!(effects(&rt), [gfx::RIPPLE]);
    }

    #[test]
    fn deny_on_an_armed_destructive_ask_fires_the_shockwave_and_the_fire_cools_out() {
        let mut rt = stakes();
        click(&mut rt, "allow-rm1");
        tap(&mut rt, "deny-rm1");
        let marks = effects(&rt);
        assert!(marks.contains(&gfx::SHOCK), "{marks:?}");
        assert!(marks.contains(&gfx::FIRE), "the fire is cooling");
        assert!(!marks.contains(&gfx::RIPPLE), "a deny is no discharge");
        run(&mut rt, 0.55);
        assert!(effects(&rt).is_empty(), "everything stops within 0.55 s: {:?}", effects(&rt));
        assert!(rt.state.flares.is_empty());
    }

    #[test]
    fn deny_on_a_destructive_ask_fires_the_shockwave_in_one_click_and_a_routine_deny_does_not() {
        let mut rt = stakes();
        tap(&mut rt, "deny-rm1");
        assert_eq!(effects(&rt), [gfx::SHOCK]);
        let mut rt = stakes();
        tap(&mut rt, "deny-oc1");
        assert!(effects(&rt).is_empty());
    }

    #[test]
    fn under_reduce_motion_nothing_burns_quenches_or_ripples_and_an_armed_row_gets_a_danger_border() {
        let mut rt = stakes();
        rt.state.reduce_motion = true;
        rt.invalidate();
        click(&mut rt, "allow-rm1");
        assert!(effects(&rt).is_empty());
        let danger = Palette::new(rune_theme_opencode::kit(true)).danger;
        let edge = border(&rt, "row-rm1").expect("the armed row has a border");
        assert!((edge.r - danger.r).abs() < 1e-3 && edge.a > 0.9, "a full danger border");
        tap(&mut rt, "deny-rm1");
        assert!(effects(&rt).is_empty());
        tap(&mut rt, "allow-oc1");
        tap(&mut rt, "allow-oc1");
        assert!(effects(&rt).is_empty());
    }

    #[test]
    fn the_closed_strip_draws_no_effect_even_when_an_answer_goes_out() {
        let mut r = demo::stakes_rail();
        r.open = false;
        let mut rt = runtime_of(r);
        rt.state.press_deny(&ward_core::Key::new(Tool::OpenCode, "rm1"), 0.0, Some([200.0, 300.0]));
        rt.frame(1.0 / 60.0);
        assert!(effects(&rt).is_empty());
    }

    fn opacity(rt: &Runtime<Rail>, key: &str) -> f32 {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.opacity * e.layer_opacity).unwrap_or_else(|| panic!("{key} is on screen"))
    }

    #[test]
    fn deny_on_an_armed_allow_keeps_allow_dim_and_armed_until_the_ask_clears() {
        let mut rt = stakes();
        click(&mut rt, "allow-rm1");
        tap(&mut rt, "deny-rm1");
        // Every frame until OpenCode reports the deny: Allow never flips back to "Allow once".
        for _ in 0..20 {
            assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
            assert_eq!(label(&rt, "deny-rm1").as_deref(), Some(say::SENDING));
            rt.frame(1.0 / 60.0);
        }
        assert!(opacity(&rt, "allow-rm1") < 0.6, "Allow is dimmed while the deny is sending: {}", opacity(&rt, "allow-rm1"));
        click(&mut rt, "allow-rm1");
        let rm1 = |a: Answer| Outgoing::Answer { to: Reply::opencode_permission("rm1", "rm1-a", vec![]), answer: a };
        assert_eq!(replied(), [rm1(Answer::Deny { reason: None })], "a click on the held Allow sends nothing");
        // A failed deny gives the buttons back in their first state.
        rt.state.reply_failed("rm1-a", "failed: timed out".into());
        rt.invalidate();
        settle(&mut rt);
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::ALLOW_ONCE));
    }

    #[test]
    fn a_plain_deny_leaves_allow_reading_allow_once() {
        let mut rt = stakes();
        tap(&mut rt, "deny-oc1");
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
    }

    #[test]
    fn a_burning_row_keeps_its_buttons_on_a_solid_chip() {
        let mut rt = stakes();
        let surface = Palette::new(rune_theme_opencode::kit(true)).surface;
        let chip = |rt: &Runtime<Rail>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("reply-chip-rm1")).map(|e| e.fill).expect("chip");
        assert!(chip(&rt).a < 0.01, "no chip at rest");
        click(&mut rt, "allow-rm1");
        let fill = chip(&rt);
        assert!(fill.a > 0.99 && (fill.r - surface.r).abs() < 1e-3, "a solid chip in the panel's colour: {fill:?}");
    }

    #[test]
    fn the_ripple_takes_the_row_s_rounded_shape() {
        let mut rt = stakes();
        tap(&mut rt, "allow-oc1");
        tap(&mut rt, "allow-oc1");
        let slot = rt.effect_slots().find(|s| s.mark == gfx::RIPPLE).expect("ripple");
        assert!(slot.instance.radii.iter().all(|r| *r > 0.0), "rounded corners: {:?}", slot.instance.radii);
        let row = rect(&rt, "row-oc1");
        let k = slot.scale;
        assert!((slot.rect[1] / k - row[1]).abs() < 0.5 && (slot.rect[3] / k - row[3]).abs() < 0.5, "the row's height: {:?} vs {row:?}", slot.rect);
    }

    #[test]
    fn a_command_wraps_at_spaces_and_never_inside_a_flag() {
        let mut r = demo::stakes_rail();
        let long = "shell: rm -rf target/debug/incremental target/release && git reset --hard";
        r.board.get_mut(&oc("rm1")).unwrap().asks[0].summary = long.into();
        let rt = runtime_of(r);
        let ask = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("ask-rm1")).expect("ask");
        assert_eq!(ask.text.as_deref(), Some(&long.replacen("shell: ", "$ ", 1)[..]), "the command as typed, after `$ `");
        let [w, h] = ask.text_size.expect("laid out");
        let one = rune::text::measure("x", &[], CODE, None).1;
        assert!(h > one * 1.5, "two lines");
        // The first line ends at a space: as wide as the text up to one, with or without it.
        let shown = long.replacen("shell: ", "$ ", 1);
        let ends: Vec<&str> = shown.match_indices(' ').flat_map(|(i, _)| [&shown[..i], &shown[..=i]]).collect();
        assert!(ends.iter().any(|e| (rune::text::measure(e, &[], CODE, None).0 - w).abs() < 0.5), "first line {w} pt ends at a space");
    }

    #[test]
    fn the_stakes_command_reads_on_one_line() {
        let rt = stakes();
        let ask = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("ask-rm1")).expect("ask");
        assert_eq!(ask.text.as_deref(), Some("$ rm -rf target && git reset --hard"));
        let one = rune::text::measure("x", &[], CODE, None).1;
        assert!(ask.text_size.expect("laid out")[1] < one * 1.5, "`--hard` never sits alone on a second line");
    }

    #[test]
    fn only_tokens_that_fit_a_line_are_kept_whole() {
        let fits = |t: &str| t.chars().count() <= 8;
        let text = "rm -rf  target --hard /a/very/long/path/x";
        let words: Vec<&str> = whole_tokens(text, fits).into_iter().map(|r| &text[r]).collect();
        assert_eq!(words, ["rm", "-rf", "target", "--hard"], "the long path may break anywhere");
        assert!(whole_tokens("", fits).is_empty());
    }

    #[test]
    fn a_token_longer_than_a_line_still_breaks_instead_of_overflowing() {
        let mut r = demo::stakes_rail();
        let long = format!("shell: cat {}", "/very/long/path".repeat(8));
        r.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "rm1")).unwrap().asks[0].summary = long;
        let rt = runtime_of(r);
        let ask = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("ask-rm1")).expect("ask");
        assert!(ask.text_size.expect("laid out")[0] <= CODE_W + 0.5, "{:?}", ask.text_size);
    }

    // ------------------------------------------------------------ an empty or broken rail
    //
    // Failure modes: a feed is down or missing and the panel shows nothing about it, or shows
    // the reason with no way to fix it; a reconnect (nothing to fix) nags; the closed strip
    // looks healthy while a feed the user turned on cannot work; Rex, left on by default on a
    // Mac without it, nags.

    fn problem_rail(tool: Tool, health: Health) -> Runtime<Rail> {
        let mut r = demo::launch_rail(true);
        r.board.set_health(tool, health);
        runtime_of(r)
    }

    #[test]
    fn a_feed_that_cannot_work_shows_why_and_the_fix_in_the_panel() {
        use ward_core::problem;
        for (tool, reason) in [
            (Tool::OpenCode, problem::opencode_no_service()),
            (Tool::OpenCode, problem::opencode_unreachable("http://127.0.0.1:4096", problem::Unreachable::Refused)),
            (Tool::Claude, problem::claude_missing()),
        ] {
            let rt = problem_rail(tool, Health::Down { since: demo::NOW, reason: reason.clone() });
            assert_eq!(shown_text(&rt, &format!("problem-{tool:?}")), Some(reason.what.clone()));
            assert_eq!(shown_text(&rt, &format!("problem-fix-{tool:?}")), reason.fix.clone());
        }
        let rt = problem_rail(Tool::Rex, Health::Off { reason: problem::rex_missing() });
        assert_eq!(shown_text(&rt, "problem-Rex").as_deref(), Some("Rex is not installed"));
    }

    #[test]
    fn a_reconnect_or_an_optional_feed_shows_no_problem() {
        let rt = problem_rail(Tool::OpenCode, Health::Down { since: demo::NOW, reason: "event stream closed".into() });
        assert!(!keyed(&rt, "problem-"));
        let rt = problem_rail(Tool::Rex, Health::Off { reason: "Rex is not installed".into() });
        assert!(!keyed(&rt, "problem-"));
    }

    #[test]
    fn the_closed_strip_hints_at_a_feed_that_cannot_work_and_draws_nothing_new() {
        let mut r = demo::launch_rail(false);
        r.board.set_health(Tool::Rex, Health::Off { reason: ward_core::problem::rex_missing() });
        let mut rt = runtime_of(r);
        assert!(rt.find("strip-feed-down").is_some());
        settle(&mut rt);
        assert!(!rt.frame(1.0 / 60.0), "the hint is still: no frame asks for another");
        let mut r = demo::launch_rail(false);
        r.board.set_health(Tool::Rex, Health::Off { reason: "Rex is not installed".into() });
        assert!(runtime_of(r).find("strip-feed-down").is_none(), "an optional feed that is off is no problem");
    }

    // ------------------------------------------------------------ after a deny

    #[test]
    fn after_a_deny_from_the_rail_the_working_row_says_what_was_denied_and_why() {
        let mut rt = stakes();
        click(&mut rt, "reason-rm1");
        type_text(&mut rt, "Use cargo clean instead");
        press(&mut rt, rune::Key::Enter);
        replied_on(&mut rt, "rm1");
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "denied-rm1").as_deref(), Some("Denied: rm -rf target && git reset --hard · “Use cargo clean instead”"));
        assert!(rt.find("section-working").expect("working").1 < rt.find("row-rm1").expect("row").1, "the row sits in Working");
        // The next run's end clears it.
        rt.state.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "rm1")).unwrap().set_base(ward_core::Base::Done, demo::NOW);
        rt.invalidate();
        settle(&mut rt);
        assert!(!keyed(&rt, "denied-rm1"));
    }

    #[test]
    fn an_allow_from_the_rail_leaves_no_deny_note() {
        let mut rt = stakes();
        click(&mut rt, "allow-oc1");
        click(&mut rt, "allow-oc1");
        replied_on(&mut rt, "oc1");
        assert!(!keyed(&rt, "denied-"));
    }

    // ------------------------------------------------------------ always, senders, alerts
    //
    // Failure modes: one click on Always saves a standing rule; Always shows on a destructive
    // command or with no patterns to name; the user cannot see what Always saves before it
    // commits; a press on an Always that just appeared under the pointer counts; a long command
    // pushes the buttons past the panel; a row of a tool the rail cannot reach shows buttons or a
    // message bubble that fail on click; an ask alerts twice, alerts while the panel is open,
    // alerts with alerts off, or alerts for asks found at a startup.

    fn always_rt() -> Runtime<Rail> {
        runtime_of(demo::always_rail())
    }

    fn always_oc1() -> Outgoing {
        Outgoing::Answer { to: Reply::opencode_permission("oc1", "oc1-a", vec!["cargo test *".into()]), answer: Answer::AllowAlways }
    }

    #[test]
    fn always_names_its_rule_in_its_help_and_saves_it_on_one_click() {
        let mut rt = always_rt();
        assert_eq!(label(&rt, "always-oc1").as_deref(), Some(say::ALWAYS));
        let help = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("always-oc1")).and_then(|e| e.help);
        assert_eq!(help.as_deref(), Some("Always allow cargo test *"));
        click(&mut rt, "always-oc1");
        assert_eq!(replied(), [always_oc1()]);
        assert_eq!(label(&rt, "always-oc1").as_deref(), Some(say::SENDING));
        click(&mut rt, "allow-oc1");
        assert_eq!(replied().len(), 1, "a reply in flight ignores clicks");
    }

    #[test]
    fn always_is_never_offered_on_a_destructive_command_or_without_patterns() {
        let rt = always_rt();
        let rm1 = rt.state.board.get(&oc("rm1")).unwrap().top_ask().unwrap().clone();
        assert!(matches!(&rm1.reply, Some(Reply { shape: Shape::Permission { always }, .. }) if !always.is_empty()), "OpenCode offered patterns");
        assert!(keyed(&rt, "allow-rm1") && !keyed(&rt, "always-rm1"), "a destructive command gets Allow once and no Always");
        let mut rt = always_rt();
        assert_eq!(rt.state.press_always(&oc("rm1"), 100.0, None), None, "no way to arm it from code either");
        assert!(rt.state.replies.is_empty());
        rt.state.press_always(&oc("rm1"), 101.0, None);
        assert!(replied().is_empty());
        let plain = runtime(true);
        assert!(keyed(&plain, "allow-oc1") && !keyed(&plain, "always-oc1"), "no patterns, no Always");
    }

    #[test]
    fn a_press_on_an_always_that_just_appeared_under_the_pointer_is_ignored() {
        let mut rt = always_rt();
        let (x, y) = rt.find("always-oc1").unwrap();
        rt.pointer_move(x, y);
        settle(&mut rt);
        let s = rt.state.board.get_mut(&oc("oc1")).unwrap();
        s.asks[0].id = "oc1-b".into();
        s.asks[0].reply = Some(Reply::opencode_permission("oc1", "oc1-b", vec!["cargo test *".into()]));
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(replied().is_empty(), "a press 33 ms after the ask appeared sends nothing");
        settle(&mut rt);
        click(&mut rt, "always-oc1");
        assert_eq!(replied().len(), 1, "past the guard it sends");
    }

    #[test]
    fn the_buttons_of_a_long_command_stay_inside_the_panel() {
        let mut rt = always_rt();
        rt.update(|r, _| r.toggle_context("lg1-a"));
        settle(&mut rt);
        let panel = rect(&rt, "panel");
        for key in ["reply-chip-lg1", "reason-lg1", "row-lg1"] {
            let r = rect(&rt, key);
            assert!(r[0] >= panel[0] - 0.5 && r[0] + r[2] <= panel[0] + panel[2] + 0.5, "{key} {r:?} inside the panel {panel:?}");
        }
        assert_eq!(panel[2], PANEL_W);
    }

    /// A button that grows when it arms moves Deny under the pointer: `say::ALLOW_W` and
    /// `say::ALWAYS_W` must fit every face their labels give.
    #[test]
    fn the_buttons_after_allow_stay_put_for_every_face() {
        let rest = always_rt();
        for (presses, face, deny) in [
            (&["allow-oc1"][..], ("allow-oc1", say::SENDING), "deny-oc1"),
            (&["always-oc1"][..], ("always-oc1", say::SENDING), "deny-oc1"),
            (&["allow-rm1"][..], ("allow-rm1", say::CONFIRM_ONCE), "deny-rm1"),
            (&["allow-rm1", "allow-rm1"][..], ("allow-rm1", say::SENDING), "deny-rm1"),
        ] {
            let mut rt = always_rt();
            for key in presses {
                click(&mut rt, key);
            }
            assert_eq!(label(&rt, face.0).as_deref(), Some(face.1));
            assert_eq!(rect(&rt, deny)[..3], rect(&rest, deny)[..3], "Deny moved when {} said {}", face.0, face.1);
        }
    }

    #[test]
    fn a_tool_the_rail_cannot_reach_shows_no_reply_buttons_and_no_message_bubble() {
        let claude_ask = |r: &mut Rail| {
            let s = r.board.get_mut(&ward_core::Key::new(Tool::Claude, "cc1")).unwrap();
            let shape = Shape::Question { question: s.asks[0].summary.clone(), field: String::new(), choices: vec![], custom: true };
            s.asks[0].reply = Some(Reply { route: ward_core::Route::Claude { session: "cc1".into(), ask: "cc1-a".into() }, shape });
            let cc2 = r.board.get_mut(&ward_core::Key::new(Tool::Claude, "cc2")).unwrap();
            cc2.prompt = Some(PromptTo::Claude { session: "cc2".into(), pid: Some(42), config: None });
        };
        let hover = |rt: &mut Runtime<Rail>, id: &str| {
            let (x, y) = rt.find(&format!("row-{id}")).unwrap();
            rt.pointer_move(x, y);
            settle(rt);
        };
        // A tool with no sender (T3 Code, until its feed lands) shows neither.
        let mut r = demo::rail(true);
        claude_ask(&mut r);
        r.can_send = |tool| tool == Tool::OpenCode;
        let mut rt = runtime_of(r);
        assert!(!keyed(&rt, "answer-cc1"), "no sender: no buttons");
        hover(&mut rt, "cc2");
        assert!(!keyed(&rt, "prompt-cc2"), "no sender: no bubble");
        hover(&mut rt, "oc3");
        assert!(keyed(&rt, "prompt-oc3"), "OpenCode keeps its bubble");
        // Today's senders include Claude Code: the same rows offer both.
        let mut r = demo::rail(true);
        claude_ask(&mut r);
        assert!(crate::feeds::can_send(Tool::Claude));
        let mut rt = runtime_of(r);
        assert!(keyed(&rt, "answer-cc1"));
        hover(&mut rt, "cc2");
        assert!(keyed(&rt, "prompt-cc2"));
        // With no sender at all, OpenCode rows lose theirs too.
        let mut r = demo::rail(true);
        r.can_send = |_| false;
        let mut rt = runtime_of(r);
        assert!(!keyed(&rt, "allow-oc1"));
        hover(&mut rt, "oc3");
        assert!(!keyed(&rt, "prompt-oc3"));
    }

    /// A live permission on a new OpenCode row `id`, as the feed adds one from an event.
    fn arrive(r: &mut Rail, id: &str, live: bool) {
        let mut s = Session::new(oc(id), format!("Row {id}"), "~/w", ward_core::Base::Running, demo::NOW, Jump::None);
        s.asks.push(ward_core::Ask { id: format!("{id}-a"), kind: ward_core::AskKind::Approval, summary: "shell: ls".into(), since: demo::NOW, live, reply: None });
        r.board.upsert(s);
    }

    #[test]
    fn a_live_ask_alerts_once_and_only_while_the_panel_is_closed_and_alerts_are_on() {
        let mut r = demo::rail(false);
        r.board = Board::default();
        r.board.set_health(Tool::OpenCode, Health::Live { since: 0 });
        assert!(r.take_alerts().is_empty());
        arrive(&mut r, "a1", false);
        assert!(r.take_alerts().is_empty(), "an ask found at a startup or resync never alerts");
        arrive(&mut r, "a2", true);
        assert_eq!(r.take_alerts(), ["Row a2: shell: ls"]);
        assert!(r.take_alerts().is_empty(), "once per ask");
        r.open = true;
        arrive(&mut r, "a3", true);
        assert!(r.take_alerts().is_empty(), "the open panel already shows it");
        r.open = false;
        assert!(r.take_alerts().is_empty(), "closing the panel does not alert for it later");
        r.alert = false;
        arrive(&mut r, "a4", true);
        assert!(r.take_alerts().is_empty(), "alerts off");
        r.alert = true;
        assert!(r.take_alerts().is_empty(), "turning alerts on does not alert for an ask already seen");
        arrive(&mut r, "a5", true);
        arrive(&mut r, "a6", true);
        assert_eq!(r.take_alerts().len(), 2, "two asks in one change: both named, one ring");
        // A stale feed's asks are not news.
        r.board.set_health(Tool::OpenCode, Health::Down { since: 0, reason: "event stream closed".into() });
        arrive(&mut r, "a7", true);
        assert!(r.take_alerts().is_empty());
    }

    // ------------------------------------------------------------ why it asks

    thread_local! {
        static WANTED: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn wanted() -> Vec<(String, String)> {
        WANTED.with(|w| std::mem::take(&mut *w.borrow_mut()))
    }

    /// The context board in a test runtime; the loader records what it is asked for.
    fn context_runtime() -> Runtime<Rail> {
        WANTED.with(|w| w.borrow_mut().clear());
        let mut r = demo::context_rail();
        r.context_loader = Arc::new(|s, ask| WANTED.with(|w| w.borrow_mut().push((s.key.id.clone(), ask.to_owned()))));
        runtime_of(r)
    }

    /// Hands each wanted ask its demo context, as the loader thread does live.
    fn load_all(rt: &mut Runtime<Rail>) {
        for (_, ask) in wanted() {
            let summary = rt.state.board.rows(rt.state.now).into_iter().filter_map(|s| s.top_ask()).find(|a| a.id == ask).map(|a| a.summary.clone()).unwrap_or_default();
            rt.state.context_loaded(&ask, demo::context_of(&ask, &summary));
        }
        rt.invalidate();
        settle(rt);
    }

    #[test]
    fn the_open_rail_asks_once_for_each_ask_s_context_and_the_closed_one_never() {
        let mut r = demo::context_rail();
        r.open = false;
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        r.context_loader = Arc::new(move |_, ask| log.lock().unwrap().push(ask.to_owned()));
        assert!(!r.want_contexts());
        assert!(asked.lock().unwrap().is_empty(), "a closed rail reads no session");
        r.open = true;
        assert!(r.want_contexts());
        assert!(!r.want_contexts(), "asked once per ask");
        let mut got = asked.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, ["cc-5", "long1-a", "oc1-a", "rm1-a"]);
        r.board.remove(&Key::new(Tool::OpenCode, "rm1"));
        r.context_loaded("rm1-a", demo::context_of("rm1-a", "shell: rm -rf target && git reset --hard"));
        assert!(r.want_contexts());
        assert!(!r.contexts.contains_key("rm1-a"), "a gone ask's context is forgotten");
    }

    #[test]
    fn an_ask_shows_the_agent_s_last_words_and_a_click_unfolds_the_whole_turn() {
        let mut rt = context_runtime();
        assert_eq!(shown_text(&rt, "said-rm1"), None, "nothing while it loads");
        load_all(&mut rt);
        assert_eq!(shown_text(&rt, "said-rm1").as_deref(), Some("I'll delete target/ and reset the tree to HEAD, which drops your uncommitted changes."));
        assert_eq!(shown_text(&rt, "asked-rm1"), None);
        click(&mut rt, "why-rm1");
        assert_eq!(shown_text(&rt, "asked-rm1").as_deref(), Some("You: cut the 0.2 release from a clean tree"));
        assert!(shown_text(&rt, "said-rm1").unwrap().starts_with("The release script refuses a dirty tree"));
        assert!(opened().is_empty(), "the click unfolds; it does not open the session");
        click(&mut rt, "why-rm1");
        assert_eq!(shown_text(&rt, "asked-rm1"), None, "a second click folds it back");
    }

    #[test]
    fn a_cut_command_the_danger_check_passes_sends_on_one_click_with_no_review() {
        let mut rt = context_runtime();
        load_all(&mut rt);
        // `long1` pipes curl into sh, which the expanded RedZone analyzer now flags: it must Review first.
        assert!(clipped(&request_text(&rt.state.board.get(&oc("long1")).unwrap().asks[0].summary, "")));
        assert_eq!(label(&rt, "allow-long1").as_deref(), Some(say::REVIEW));
        // A long benign command that passes the danger check sends on one click with no Review.
        rt.state.board.get_mut(&oc("long1")).unwrap().asks[0].summary =
            "shell: cargo test --workspace --all-targets -- --nocapture --test-threads=1 --show-output".into();
        // Its Destructive line goes, so the buttons move up: a click waits out the settle.
        rt.invalidate();
        settle(&mut rt);
        assert!(clipped(&request_text(&rt.state.board.get(&oc("long1")).unwrap().asks[0].summary, "")));
        assert_eq!(label(&rt, "allow-long1").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-long1");
        assert!(replied().iter().any(|o| matches!(o, Outgoing::Answer { to, answer: Answer::Allow } if to.request() == "long1-a")));
    }

    #[test]
    fn allow_on_a_file_edit_first_shows_its_diff() {
        // The transcript is still loading: the diff comes from the hook's own input anyway.
        let mut rt = context_runtime();
        rt.state.can_send = |_| true;
        let allow = "allow-cc-e";
        let (x, y) = rt.find("session-scroll").expect("scroll view");
        for _ in 0..20 {
            rt.wheel(x, y, -120.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        assert!(rt.find("diff-cc-e").is_none());
        assert_eq!(label(&rt, allow).as_deref(), Some(say::REVIEW));
        click(&mut rt, allow);
        assert!(rt.find("diff-cc-e").is_some(), "the diff shows");
        assert_eq!(shown_text(&rt, "diff-line-cc-e-0").as_deref(), Some("    let reset = args.flag(\"--hard\");"), "this call's own diff");
        assert_eq!(label(&rt, allow).as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, allow);
        assert!(replied().iter().any(|o| matches!(o, Outgoing::Answer { to, answer: Answer::Allow } if to.route.key().id == "cc-e")), "{:?}", replied());
    }

    #[test]
    fn a_short_command_with_no_change_sends_on_the_first_click() {
        let mut rt = context_runtime();
        load_all(&mut rt);
        click(&mut rt, "allow-oc1");
        assert_eq!(replied(), [oc1(Answer::Allow)]);
    }

    #[test]
    fn a_shell_request_reads_as_a_prompt_and_a_file_by_its_path_in_the_session() {
        assert_eq!(request_text("shell: rm -rf target && git reset --hard", "/w"), "$ rm -rf target && git reset --hard");
        assert!(!clipped(&request_text("shell: rm -rf target && git reset --hard", "/w")), "the stakes command fits one line");
        assert_eq!(request_text("Edit: /w/app/src/cli.rs", "/w"), "Edit: app/src/cli.rs");
        assert_eq!(request_text("Edit: /other/cli.rs", "/w"), "Edit: /other/cli.rs");
        assert_eq!(request_text("webfetch: https://x.dev", ""), "webfetch: https://x.dev");
    }

    #[test]
    fn an_armed_destructive_row_becomes_a_card_with_a_danger_edge() {
        let mut rt = stakes();
        assert_eq!(border(&rt, "row-rm1"), None);
        click(&mut rt, "allow-rm1");
        let danger = Palette::new(rune_theme_opencode::kit(true)).danger;
        let edge = border(&rt, "row-rm1").expect("the burning row has an edge");
        assert!((edge.r - danger.r).abs() < 1e-3, "{edge:?}");
    }


    // ------------------------------------------------------------ file edits, Review, unanswerable
    //
    // Failure modes: a file edit is allowed before its diff shows (its context still loading, or
    // never readable); a Claude Code edit shows another parallel call's diff; a diff line hides
    // its tail and is allowed anyway; the first Allow click looks dropped; an ask with no buttons
    // gives no hint; a failed jump says nothing.

    /// A Claude Code `Edit` from the hook on a new row `id`, with this tool input.
    fn claude_edit(r: &mut Rail, id: &str, input: serde_json::Value) {
        let req = ward_core::claude_hook::HookRequest { session_id: id.into(), cwd: "/w".into(), tool_name: "Edit".into(), tool_input: input, config: None, pid: Some(7), ..Default::default() };
        ward_core::claude_hook::arrive(&mut r.board, &req, &format!("{id}-a"), demo::NOW);
        r.board.get_mut(&Key::new(Tool::Claude, id)).unwrap().title = format!("Row {id}");
    }

    /// An OpenCode `edit` permission on a new row `id`.
    fn opencode_edit(r: &mut Rail, id: &str, path: &str) {
        let mut s = Session::new(oc(id), format!("Row {id}"), "/w", ward_core::Base::Running, demo::NOW, Jump::None);
        let reply = Some(Reply::opencode_permission(id, format!("{id}-a"), vec!["src/*".into()]));
        s.asks.push(ward_core::Ask { id: format!("{id}-a"), kind: AskKind::Approval, summary: format!("edit: {path}"), since: demo::NOW, live: true, reply });
        r.board.upsert(s);
    }

    /// A board with only `add`'s rows, open, every tool live.
    fn only(add: impl FnOnce(&mut Rail)) -> Runtime<Rail> {
        let mut r = demo::rail(true);
        r.board = Board::default();
        for tool in Tool::ALL {
            r.board.set_health(tool, Health::Live { since: 0 });
        }
        r.can_send = |_| true;
        add(&mut r);
        runtime_of(r)
    }

    // ------------------------------------------------------------ Codex
    //
    // Failure modes: a Codex row reads as another tool; a destructive Allow sends on one click,
    // or any Allow goes to another ask; Always shows for Codex, or for a destructive command; a deny loses its typed reason; a
    // patch allows before its diff shows, or shows a diff the row cuts.

    /// A Codex ask from its hook on a new row `id`, as the hook server puts it on the board.
    fn codex_ask(r: &mut Rail, id: &str, tool: &str, input: serde_json::Value) {
        codex_ask_in(r, id, "/Users/me/code/api", tool, input);
    }

    /// [`codex_ask`] from the folder `cwd`.
    fn codex_ask_in(r: &mut Rail, id: &str, cwd: &str, tool: &str, input: serde_json::Value) {
        let req = ward_core::claude_hook::HookRequest {
            agent: ward_core::claude_hook::Agent::Codex,
            session_id: id.into(),
            cwd: cwd.into(),
            tool_name: tool.into(),
            tool_input: input,
            pid: Some(9),
            ..Default::default()
        };
        assert_eq!(ward_core::codex_hook::arrive(&mut r.board, &req, &format!("{id}-a"), demo::NOW, &shows_whole), ward_core::claude_hook::Arrival::Shown);
    }

    fn codex_reply(id: &str, answer: Answer) -> Outgoing {
        let route = ward_core::Route::Codex { session: id.into(), ask: format!("{id}-a") };
        Outgoing::Answer { to: Reply { route, shape: ward_core::Shape::Permission { always: vec![] } }, answer }
    }

    #[test]
    fn a_codex_command_shows_as_codex_and_allows_once_on_one_click() {
        let mut rt = only(|r| {
            codex_ask(r, "cx1", "Bash", serde_json::json!({ "command": "cargo test -p api" }));
            claude_edit(r, "ce9", serde_json::json!({ "file_path": "/w/a.rs" }));
        });
        assert_eq!(shown_text(&rt, "meta-cx1").as_deref().map(|m| m.starts_with("Codex · api")), Some(true), "{:?}", shown_text(&rt, "meta-cx1"));
        assert_eq!(shown_text(&rt, "ask-cx1").as_deref(), Some("$ cargo test -p api"));
        assert!(rt.find("always-cx1").is_none(), "Codex takes no Always from the rail");
        assert_eq!(label(&rt, "allow-cx1").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-cx1");
        assert_eq!(replied(), [codex_reply("cx1", Answer::Allow)]);
    }

    #[test]
    fn a_destructive_codex_command_needs_confirm_and_never_offers_always() {
        let mut rt = only(|r| codex_ask(r, "cx2", "Bash", serde_json::json!({ "command": "rm -rf target && git reset --hard" })));
        assert!(border(&rt, "ask-cx2").is_some(), "the danger hairline");
        assert!(rt.find("always-cx2").is_none());
        click(&mut rt, "allow-cx2");
        assert_eq!(label(&rt, "allow-cx2").as_deref(), Some(say::CONFIRM_ONCE));
        assert!(replied().is_empty());
    }

    #[test]
    fn a_codex_deny_sends_its_typed_reason() {
        let mut rt = only(|r| codex_ask(r, "cx3", "Bash", serde_json::json!({ "command": "rm -rf target" })));
        click(&mut rt, "reason-cx3");
        type_text(&mut rt, "use cargo clean");
        press(&mut rt, rune::Key::Enter);
        assert_eq!(replied(), [codex_reply("cx3", Answer::Deny { reason: Some("use cargo clean".into()) })]);
    }

    #[test]
    fn a_codex_patch_shows_its_own_diff_before_allow_arms() {
        let patch = "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-pub fn old() {}\n+pub fn new() {}\n*** End Patch";
        let mut rt = only(|r| codex_ask(r, "cx4", "apply_patch", serde_json::json!({ "command": patch })));
        assert_eq!(label(&rt, "allow-cx4").as_deref(), Some(say::REVIEW));
        click(&mut rt, "allow-cx4");
        assert_eq!(shown_text(&rt, "diff-line-cx4-0").as_deref(), Some("pub fn old() {}"));
        assert_eq!(shown_text(&rt, "diff-line-cx4-1").as_deref(), Some("pub fn new() {}"));
        assert!(replied().is_empty());
        click(&mut rt, "allow-cx4");
        click(&mut rt, "allow-cx4");
        assert_eq!(replied(), [codex_reply("cx4", Answer::Allow)]);
    }

    #[test]
    fn a_multi_line_command_shows_as_it_will_run_and_only_a_destructive_one_unfolds_before_allow() {
        // verify-v2 #1: a newline inside quotes showed as "; " with the next line's indent gone.
        let command = "printf 'a\n  b' > out.txt";
        let mut rt = only(|r| codex_ask(r, "cx6", "Bash", serde_json::json!({ "command": command })));
        assert_eq!(shown_text(&rt, "ask-cx6").as_deref(), Some(format!("$ {command}").as_str()));
        assert_eq!(label(&rt, "allow-cx6").as_deref(), Some(say::ALLOW_ONCE), "two lines show whole at rest");
        let three = "cd api\ncargo build\n  && cargo test";
        rt = only(|r| codex_ask(r, "cx7", "Bash", serde_json::json!({ "command": three })));
        assert_eq!(label(&rt, "allow-cx7").as_deref(), Some(say::ALLOW_ONCE), "a third line is cut at rest, and it destroys nothing");
        let three = "cd api\ncargo build\n  && rm -rf target";
        rt = only(|r| codex_ask(r, "cx9", "Bash", serde_json::json!({ "command": three })));
        assert_eq!(label(&rt, "allow-cx9").as_deref(), Some(say::REVIEW), "a cut destructive command unfolds first");
    }

    #[test]
    fn a_codex_patch_shows_its_hunk_header_and_the_file_from_its_folder() {
        // verify-v2 #3: two patches that differ only in `@@ fn alpha` / `@@ fn beta` looked the same.
        let patch = "*** Begin Patch\n*** Update File: src/lib.rs\n@@ fn alpha\n-    x();\n+    y();\n*** End Patch";
        let mut rt = only(|r| codex_ask(r, "cx8", "apply_patch", serde_json::json!({ "command": patch })));
        assert_eq!(shown_text(&rt, "ask-cx8").as_deref(), Some("apply_patch: src/lib.rs"), "inside the row's folder, from there");
        click(&mut rt, "allow-cx8");
        assert_eq!(shown_text(&rt, "diff-line-cx8-0").as_deref(), Some("@@ fn alpha"));
        assert_eq!(shown_text(&rt, "diff-line-cx8-1").as_deref(), Some("    x();"));
    }

    // ------------------------------------------------------------ a row shows its whole ask
    //
    // Failure modes (recheck-r1 #1): an unfolded row allows while part of its diff or command
    // lies outside the panel's view; Review never reaches the part that has not shown, or
    // sends; a jump past the middle counts the middle as shown; a short ask flashes Review.

    /// `board` with the panel open.
    fn panel_of(mut board: Rail) -> Runtime<Rail> {
        board.open = true;
        runtime_of(board)
    }

    /// The panel's view, clipped to the window: `[top, bottom]`.
    fn panel_view(rt: &Runtime<Rail>) -> [f32; 2] {
        let [_, top, _, h] = rect(rt, "session-scroll");
        [top.max(0.0), (top + h).min(SIZE.1)]
    }

    /// Row `id`'s request and diff lines, by key, with their rects.
    fn ask_lines(rt: &Runtime<Rail>, id: &str) -> Vec<(String, [f32; 4])> {
        ask_lines_drawn(rt, id).into_iter().map(|(k, rect, _)| (k, rect)).collect()
    }

    /// [`ask_lines`] with each line's drawn opacity.
    fn ask_lines_drawn(rt: &Runtime<Rail>, id: &str) -> Vec<(String, [f32; 4], f32)> {
        let (ask, line) = (format!("ask-{id}"), format!("diff-line-{id}-"));
        rt.elements().into_iter().filter_map(|e| e.key.filter(|k| *k == ask || k.starts_with(&line)).map(|k| (k, e.rect, e.opacity))).collect()
    }

    /// Some part of row `id`'s request or diff lies outside the panel's view.
    fn a_row_line_is_hidden(rt: &Runtime<Rail>, id: &str) -> bool {
        let [top, bottom] = panel_view(rt);
        ask_lines(rt, id).iter().any(|(_, [_, y, _, h])| *y < top - 0.5 || y + h > bottom + 0.5)
    }

    /// What of each of row `id`'s lines has been inside the panel's view, drawn whole: spans in
    /// points from the line's top.
    type Shown = BTreeMap<String, Vec<[f32; 2]>>;

    fn note_shown(rt: &Runtime<Rail>, id: &str, shown: &mut Shown) {
        let [top, bottom] = panel_view(rt);
        for (key, [_, y, _, h], _) in ask_lines_drawn(rt, id).into_iter().filter(|(_, _, opacity)| *opacity > 0.99) {
            let span = [(top - y).max(0.0), (bottom - y).min(h)];
            if span[1] > span[0] {
                shown.entry(key).or_default().push(span);
            }
        }
    }

    /// The first point of row `id`'s lines, top to bottom, that has not been inside the panel's
    /// view: its line's key and its offset from the line's top.
    fn first_unshown(rt: &Runtime<Rail>, id: &str, shown: &Shown) -> Option<(String, f32)> {
        let mut lines = ask_lines(rt, id);
        lines.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
        lines.into_iter().find_map(|(key, [_, _, _, h])| {
            let mut spans = shown.get(&key).cloned().unwrap_or_default();
            spans.sort_by(|a, b| a[0].total_cmp(&b[0]));
            let mut reach = 0.0_f32;
            for [a, b] in spans {
                if a > reach + 0.5 {
                    break;
                }
                reach = reach.max(b);
            }
            (reach + 0.5 < h).then_some((key, reach))
        })
    }

    /// Every point of each of row `id`'s lines has been inside the panel's view.
    fn all_shown(rt: &Runtime<Rail>, id: &str, shown: &Shown) -> bool {
        first_unshown(rt, id, shown).is_none()
    }

    /// The element keyed `key` lies whole inside the panel's view.
    fn in_panel_view(rt: &Runtime<Rail>, key: &str) -> bool {
        let [top, bottom] = panel_view(rt);
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).is_some_and(|e| e.rect[1] >= top - 0.5 && e.rect[1] + e.rect[3] <= bottom + 0.5)
    }

    /// Half a second of frames, noting after each one what of row `id` shows, as the rail
    /// hears it.
    fn settle_noting(rt: &mut Runtime<Rail>, id: &str, shown: &mut Shown) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
            note_shown(rt, id, shown);
        }
    }

    /// A click on `key` where it shows, then [`settle_noting`].
    fn click_noting(rt: &mut Runtime<Rail>, key: &str, id: &str, shown: &mut Shown) {
        assert!(in_panel_view(rt, key), "{key} shows in the panel's view");
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle_noting(rt, id, shown);
    }

    /// Wheels the panel's list down by hand, over what shows of it, until row `id`'s Allow shows.
    fn wheel_to_allow(rt: &mut Runtime<Rail>, id: &str, shown: &mut Shown) {
        let allow = format!("allow-{id}");
        for _ in 0..40 {
            if in_panel_view(rt, &allow) {
                return;
            }
            let [x, _, w, _] = rect(rt, "session-scroll");
            let [top, bottom] = panel_view(rt);
            rt.wheel(x + w / 2.0, (top + bottom) / 2.0, -60.0);
            settle_noting(rt, id, shown);
        }
        panic!("the wheel never reached {allow}");
    }

    /// Presses row `id`'s Allow while it says Review, wheeling the list down by hand when a page
    /// left the button out of view, until it says Allow once. Nothing is sent on the way, and by
    /// then every point of the request and its diff has been inside the panel's view. Allow then
    /// sends on one click, or on two for a destructive command.
    fn review_row_then_allow(rt: &mut Runtime<Rail>, id: &str, shown: &mut Shown) {
        let allow = format!("allow-{id}");
        let mut steps = 0;
        while label(rt, &allow).as_deref() == Some(say::REVIEW) {
            if in_panel_view(rt, &allow) {
                click_noting(rt, &allow, id, shown);
            } else {
                wheel_to_allow(rt, id, shown);
            }
            assert!(replied().is_empty(), "Review sent {:?}", replied());
            steps += 1;
            assert!(steps < 40, "Review never ended; shown {shown:?}");
        }
        assert!(all_shown(rt, id, shown), "Allow once before every line showed: {shown:?}");
        assert_eq!(label(rt, &allow).as_deref(), Some(say::ALLOW_ONCE));
        wheel_to_allow(rt, id, shown);
        // Past the guard on buttons that just moved into view.
        settle_noting(rt, id, shown);
        let destructive = rt.state.board.rows(rt.state.now).iter().any(|s| s.key.id == id && s.top_ask().is_some_and(Ask::destructive));
        if destructive {
            click_noting(rt, &allow, id, shown);
            assert!(replied().is_empty(), "one click arms a destructive command");
        }
        click_noting(rt, &allow, id, shown);
        assert_eq!(replied().len(), 1, "once all of it showed, Allow sends");
    }

    /// Clicks `key` if it shows in the panel's view; a hidden button takes no click.
    fn click_if_shown(rt: &mut Runtime<Rail>, key: &str) {
        if in_panel_view(rt, key) {
            click(rt, key);
        }
    }

    #[test]
    fn a_long_wrapped_codex_patch_never_allows_from_its_row_with_lines_out_of_view() {
        // recheck-r1 #1: 12 added lines that each wrap to four need about 720 points; the
        // panel's view is at most 540. Review unfolded the row, and Allow then armed and sent
        // with the top of the diff above the view.
        let mut rt = panel_of(demo::wrapped_patch_rail());
        assert_eq!(label(&rt, "allow-cx-wrap").as_deref(), Some(say::REVIEW));
        click(&mut rt, "allow-cx-wrap");
        assert!(rt.find("diff-cx-wrap").is_some(), "the click unfolds the diff");
        assert!(a_row_line_is_hidden(&rt, "cx-wrap"), "the panel's view cuts the diff");
        assert_eq!(label(&rt, "allow-cx-wrap").as_deref(), Some(say::REVIEW), "Allow before the whole diff showed");
        for _ in 0..2 {
            click_if_shown(&mut rt, "allow-cx-wrap");
        }
        assert!(replied().is_empty(), "two clicks with changed lines out of view sent {:?}", replied());
    }

    #[test]
    fn a_command_taller_than_the_panel_never_allows_from_its_row_before_it_all_shows() {
        let mut rt = panel_of(demo::long_command_rail());
        click(&mut rt, "allow-sh1");
        assert!(a_row_line_is_hidden(&rt, "sh1"), "the panel's view cuts the unfolded command");
        assert_eq!(label(&rt, "allow-sh1").as_deref(), Some(say::REVIEW));
        for _ in 0..2 {
            click_if_shown(&mut rt, "allow-sh1");
        }
        assert!(replied().is_empty(), "two clicks with the command's top out of view sent {:?}", replied());
    }

    /// Unfolds row `id`'s ask with a click, wheels to its button, and checks that Review then
    /// shows the first part that never showed, and pages on until Allow.
    fn review_from_the_unfold(board: Rail, id: &str) {
        let mut rt = panel_of(board);
        let allow = format!("allow-{id}");
        let mut shown = Shown::new();
        note_shown(&rt, id, &mut shown);
        click_noting(&mut rt, &allow, id, &mut shown);
        wheel_to_allow(&mut rt, id, &mut shown);
        assert_eq!(label(&rt, &allow).as_deref(), Some(say::REVIEW), "the unfold showed its end, not its start");
        let (line, at) = first_unshown(&rt, id, &shown).expect("Review on an ask that showed whole");
        tap(&mut rt, &allow);
        run(&mut rt, 0.1);
        let [top, bottom] = panel_view(&rt);
        let y = rect(&rt, &line)[1] + at;
        assert!(y >= top && y < bottom, "Review shows the first part that never showed, {line} at {at}");
        settle_noting(&mut rt, id, &mut shown);
        review_row_then_allow(&mut rt, id, &mut shown);
    }

    #[test]
    fn review_on_a_wrapped_patch_row_goes_to_what_has_not_shown_and_allows_once_all_of_it_has() {
        review_from_the_unfold(demo::wrapped_patch_rail(), "cx-wrap");
    }

    #[test]
    fn review_on_a_long_command_row_goes_to_what_has_not_shown_and_allows_once_all_of_it_has() {
        review_from_the_unfold(demo::long_command_rail(), "sh1");
    }

    #[test]
    fn a_jump_past_the_middle_of_a_row_keeps_review() {
        // A Claude Code edit that adds 11 lines that each wrap to six: taller than two of the
        // panel's views, so its top and its end leave a middle between them.
        let new: Vec<String> = (0..11).map(|i| format!("row_{i:02}={}", "w".repeat(215))).collect();
        let mut r = demo::rail(true);
        r.board = Board::default();
        for tool in Tool::ALL {
            r.board.set_health(tool, Health::Live { since: 0 });
        }
        r.can_send = |_| true;
        claude_edit(&mut r, "tall", serde_json::json!({ "file_path": "/w/a.rs", "old_string": "a", "new_string": new.join("\n") }));
        r.unfolded.insert("tall-a".into());
        let mut rt = panel_of(r);
        assert!(rt.find("diff-tall").is_some(), "the diff shows");
        assert_eq!(label(&rt, "allow-tall").as_deref(), Some(say::REVIEW), "only the top showed");
        rt.update(|_, tx| tx.scroll_to_instant("session-scroll", 0.0, 10_000.0));
        settle(&mut rt);
        assert!(in_panel_view(&rt, "allow-tall"));
        assert_eq!(label(&rt, "allow-tall").as_deref(), Some(say::REVIEW), "the middle of the diff never showed");
        tap(&mut rt, "allow-tall");
        run(&mut rt, 0.1);
        assert!(!in_panel_view(&rt, "allow-tall"), "Review went back up to the middle");
        settle(&mut rt);
        click_if_shown(&mut rt, "allow-tall");
        assert!(replied().is_empty());
    }

    #[test]
    fn a_short_row_shows_allow_once_from_the_first_frame() {
        let mut r = demo::stakes_rail();
        r.open = true;
        let mut rt = Runtime::new(r, view, SIZE, Env { system_dark: true, scale: 2.0 });
        rt.frame(0.0);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE), "no Review flash on a row that fits");
    }

    // ------------------------------------------------- only what was readable counts as seen
    //
    // Failure modes (recheck-r4): text counts as seen while it is still fading in, or while the
    // card covers the panel; credit or an armed Confirm outlives a change to the ask's text,
    // diff or Always patterns under the same request id; a request that left the board and came
    // back keeps its credit; after the last Review the buttons sit below the view (recheck-r5).

    /// `board` with the panel just opened from the strip: the rows' text still fades in.
    fn opening(mut board: Rail) -> Runtime<Rail> {
        board.open = false;
        let mut rt = runtime_of(board);
        rt.update(|r, _| r.open = true);
        rt.frame(1.0 / 60.0);
        rt
    }

    #[test]
    fn text_still_fading_in_does_not_count_as_seen() {
        // The panel opens on the unfolded 41-line command: its top lies in the view, but the
        // row's text has not faded in yet. A jump to the end then shows the rest.
        let mut r = demo::long_command_rail();
        r.unfolded.insert("sh1-a".into());
        let mut rt = opening(r);
        assert!(opacity(&rt, "ask-sh1") < 0.1, "the command is not drawn yet");
        rt.update(|_, tx| tx.scroll_to_instant(LIST_SCROLL, 0.0, 10_000.0));
        settle(&mut rt);
        settle(&mut rt);
        assert!(in_panel_view(&rt, "allow-sh1"));
        assert_eq!(label(&rt, "allow-sh1").as_deref(), Some(say::REVIEW), "the top showed only before it was drawn");
        for _ in 0..2 {
            click_if_shown(&mut rt, "allow-sh1");
        }
        assert!(replied().is_empty(), "{:?}", replied());
    }

    #[test]
    fn a_return_to_seen_text_during_the_fade_drops_what_showed_before_it() {
        // recheck-r6: the top and the end of a tall diff have shown, its middle has not. The
        // panel opens again; the view stops on the middle while it fades in, then jumps back to
        // the end, which has shown. The middle never showed drawn, so Review stays.
        let new: Vec<String> = (0..11).map(|i| format!("row_{i:02}={}", "w".repeat(215))).collect();
        let mut r = demo::rail(true);
        r.board = Board::default();
        for tool in Tool::ALL {
            r.board.set_health(tool, Health::Live { since: 0 });
        }
        r.can_send = |_| true;
        claude_edit(&mut r, "tall", serde_json::json!({ "file_path": "/w/a.rs", "old_string": "a", "new_string": new.join("\n") }));
        r.unfolded.insert("tall-a".into());
        let mut rt = panel_of(r);
        rt.update(|_, tx| tx.scroll_to_instant(LIST_SCROLL, 0.0, 10_000.0));
        settle(&mut rt);
        assert_eq!(label(&rt, "allow-tall").as_deref(), Some(say::REVIEW), "the middle has not shown");
        rt.update(|r, _| r.open = false);
        settle(&mut rt);
        rt.update(|r, _| r.open = true);
        rt.frame(1.0 / 60.0);
        rt.update(|_, tx| tx.scroll_to_instant(LIST_SCROLL, 0.0, 450.0));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|_, tx| tx.scroll_to_instant(LIST_SCROLL, 0.0, 10_000.0));
        settle(&mut rt);
        settle(&mut rt);
        assert!(in_panel_view(&rt, "allow-tall"));
        assert_eq!(label(&rt, "allow-tall").as_deref(), Some(say::REVIEW), "the middle showed only before it was drawn");
    }

    #[test]
    fn a_row_under_the_open_card_does_not_count_as_seen() {
        // Live, the card's window lies over the panel: what a row moves into view under it shows
        // nothing, so the card's own Allow still waits for the card to show the rest.
        let mut r = demo::long_command_rail();
        r.unfolded.insert("sh1-a".into());
        r.card_link = Some(Arc::new(|_| {}));
        let mut rt = panel_of(r);
        rt.update(|r, _| r.answer_oldest());
        settle(&mut rt);
        rt.update(|_, tx| tx.scroll_to_instant(LIST_SCROLL, 0.0, 10_000.0));
        settle(&mut rt);
        settle(&mut rt);
        for _ in 0..2 {
            rt.update(|r, tx| {
                r.press_card(CardAction { request: Some("sh1-a".into()), press: CardPress::Allow }, tx.clock());
            });
            settle(&mut rt);
        }
        assert!(replied().is_empty(), "the card's Allow sent {:?}", replied());
        rt.update(|r, _| r.close_card());
        rt.frame(1.0 / 60.0);
        assert_eq!(label(&rt, "allow-sh1").as_deref(), Some(say::REVIEW), "the end showed only under the card");
        settle(&mut rt);
        assert_eq!(label(&rt, "allow-sh1").as_deref(), Some(say::ALLOW_ONCE), "with the card gone, the end shows");
    }

    /// Row `id`'s top ask, to change it as a feed's reconnect does.
    fn top_ask<'a>(r: &'a mut Rail, tool: Tool, id: &str) -> &'a mut ward_core::Ask {
        r.board.get_mut(&Key::new(tool, id)).unwrap().asks.last_mut().unwrap()
    }

    #[test]
    fn an_armed_allow_does_not_survive_a_new_command_under_the_same_request() {
        let mut rt = runtime(true);
        rt.update(|r, _| top_ask(r, Tool::OpenCode, "oc1").summary = "shell: rm -rf target".into());
        settle(&mut rt);
        click(&mut rt, "allow-oc1");
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::CONFIRM_ONCE));
        rt.update(|r, _| top_ask(r, Tool::OpenCode, "oc1").summary = "shell: git reset --hard".into());
        settle(&mut rt);
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "ask-oc1").as_deref(), Some("$ git reset --hard"));
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE), "the arm was for the old command");
        click(&mut rt, "allow-oc1");
        assert!(replied().is_empty(), "one click on the new command sent {:?}", replied());
        click(&mut rt, "allow-oc1");
        assert_eq!(replied(), [oc1(Answer::Allow)], "the new command takes its own two clicks");
    }

    #[test]
    fn credit_for_a_short_command_does_not_carry_to_a_long_one_under_the_same_request() {
        let mut rt = runtime(true);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE), "oc1 showed whole");
        let script: String = (0..40).map(|i| format!("echo step {i}\n")).collect();
        rt.update(move |r, _| top_ask(r, Tool::OpenCode, "oc1").summary = format!("shell: {script}rm -rf ~/work"));
        settle(&mut rt);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::REVIEW), "the long command is cut");
        click(&mut rt, "allow-oc1");
        assert!(a_row_line_is_hidden(&rt, "oc1"), "the panel's view cuts the unfolded command");
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::REVIEW), "only part of the new command showed");
        for _ in 0..2 {
            click_if_shown(&mut rt, "allow-oc1");
        }
        assert!(replied().is_empty(), "{:?}", replied());
    }

    #[test]
    fn a_request_that_leaves_and_comes_back_starts_unseen() {
        let mut rt = panel_of(demo::long_command_rail());
        let mut shown = Shown::new();
        while label(&rt, "allow-sh1").as_deref() == Some(say::REVIEW) {
            if in_panel_view(&rt, "allow-sh1") {
                click_noting(&mut rt, "allow-sh1", "sh1", &mut shown);
            } else {
                wheel_to_allow(&mut rt, "sh1", &mut shown);
            }
        }
        // The pointer leaves for the window's far corner, where no panel ever is.
        rt.pointer_move(1.0, 1.0);
        rt.update(|r, _| r.board.remove(&Key::new(Tool::OpenCode, "sh1")));
        settle(&mut rt);
        rt.update(|r, _| {
            r.open = true;
            demo::long_command(r);
            r.board.get_mut(&Key::new(Tool::OpenCode, "sh1")).unwrap().jump = Jump::ClaudeAttach { id: "sh1".into(), config: None };
        });
        settle(&mut rt);
        rt.update(|_, tx| tx.scroll_to_instant(LIST_SCROLL, 0.0, 0.0));
        settle(&mut rt);
        click(&mut rt, "allow-sh1");
        assert!(a_row_line_is_hidden(&rt, "sh1"), "the panel's view cuts the unfolded command");
        assert_eq!(label(&rt, "allow-sh1").as_deref(), Some(say::REVIEW), "the credit left with the request");
    }

    #[test]
    fn after_the_last_review_the_rows_buttons_show() {
        // recheck-r5: the last Review jumped to the top of the 41-line command, which left Allow
        // once below the view, so Allow took three presses.
        let mut rt = panel_of(demo::long_command_rail());
        let mut shown = Shown::new();
        let mut steps = 0;
        while label(&rt, "allow-sh1").as_deref() == Some(say::REVIEW) {
            if in_panel_view(&rt, "allow-sh1") {
                click_noting(&mut rt, "allow-sh1", "sh1", &mut shown);
            } else {
                settle_noting(&mut rt, "sh1", &mut shown);
            }
            steps += 1;
            assert!(steps < 20, "Review never ended; shown {shown:?}");
        }
        assert!(all_shown(&rt, "sh1", &shown), "Allow once before every line showed: {shown:?}");
        assert_eq!(label(&rt, "allow-sh1").as_deref(), Some(say::ALLOW_ONCE));
        assert!(in_panel_view(&rt, "allow-sh1"), "Allow once shows without a scroll");
        // Past the guard on buttons that just moved.
        settle(&mut rt);
        click(&mut rt, "allow-sh1");
        click(&mut rt, "allow-sh1");
        assert_eq!(replied().len(), 1, "two presses send");
    }

    #[test]
    fn two_projects_with_the_same_folder_name_read_apart() {
        // recheck-r1 #3: a patch to src/lib.rs in ~/a/api and one in ~/b/api both read
        // "api" and "apply_patch: src/lib.rs", so the rail could not say which project each edits.
        let patch = "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-a\n+b\n*** End Patch";
        let mut rt = only(|r| {
            codex_ask_in(r, "cx-a", "/Users/me/a/api", "apply_patch", serde_json::json!({ "command": patch }));
            codex_ask_in(r, "cx-b", "/Users/me/b/api", "apply_patch", serde_json::json!({ "command": patch }));
            codex_ask_in(r, "cx-c", "/Users/me/code/web", "Bash", serde_json::json!({ "command": "ls" }));
        });
        assert_eq!(shown_text(&rt, "ask-cx-a"), shown_text(&rt, "ask-cx-b"), "the same file in each project");
        assert_eq!(shown_text(&rt, "meta-cx-a").as_deref(), Some("a/api"));
        assert_eq!(shown_text(&rt, "meta-cx-b").as_deref(), Some("b/api"));
        assert_eq!(shown_text(&rt, "meta-cx-c").as_deref(), Some("web"), "a folder no other row shares keeps its name");
        rt.update(|r, _| r.board.remove(&Key::new(Tool::Codex, "cx-b")));
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "meta-cx-a").as_deref(), Some("api"), "alone again, its name is enough");
    }

    #[test]
    fn a_codex_patch_too_long_for_the_row_never_reaches_it() {
        let long: String = (0..60).map(|i| format!("+line {i}\n")).collect();
        let patch = format!("*** Begin Patch\n*** Add File: big.txt\n{long}*** End Patch");
        let req = ward_core::claude_hook::HookRequest {
            agent: ward_core::claude_hook::Agent::Codex,
            session_id: "cx5".into(),
            tool_name: "apply_patch".into(),
            tool_input: serde_json::json!({ "command": patch }),
            ..Default::default()
        };
        let mut b = Board::default();
        assert_eq!(ward_core::codex_hook::arrive(&mut b, &req, "a", 0, &shows_whole), ward_core::claude_hook::Arrival::Pass, "Codex's own prompt shows it");
    }

    #[test]
    fn a_claude_edit_the_rail_cannot_diff_offers_open_session_and_never_allow() {
        let mut rt = only(|r| claude_edit(r, "ce1", serde_json::json!({ "file_path": "/w/a.rs" })));
        assert_eq!(label(&rt, "allow-ce1").as_deref(), Some(say::OPEN_SESSION));
        click(&mut rt, "allow-ce1");
        click(&mut rt, "allow-ce1");
        assert!(replied().is_empty(), "nothing is allowed unseen");
        assert_eq!(opened().len(), 2, "each click opens the session");
        assert!(rt.find("deny-ce1").is_some(), "Deny still works from the rail");
    }

    #[test]
    fn an_opencode_edit_waits_for_its_diff_then_allows_and_one_with_none_opens_the_session() {
        let mut rt = only(|r| {
            opencode_edit(r, "oe1", "src/a.rs");
            opencode_edit(r, "oe2", "src/b.rs");
            opencode_edit(r, "oe3", "src/c.rs");
        });
        for id in ["oe1", "oe2", "oe3"] {
            assert_eq!(label(&rt, &format!("allow-{id}")).as_deref(), Some(say::REVIEW), "{id} loads");
        }
        assert!(rt.find("always-oe1").is_some());
        // Clicks while it loads unfold the row and send nothing.
        click(&mut rt, "allow-oe1");
        click(&mut rt, "allow-oe1");
        assert_eq!(label(&rt, "allow-oe1").as_deref(), Some(say::REVIEW));
        assert!(replied().is_empty());
        let edit = |path: &str| Context { asked: None, said: Some("Fixing it.".into()), change: Some(ward_core::context::change(path.into(), &[("a", "b")])) };
        rt.state.context_loaded("oe1-a", Some(edit("/w/src/a.rs")));
        rt.state.context_loaded("oe2-a", Some(edit("/w/src/other.rs")));
        rt.state.context_loaded("oe3-a", None);
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("diff-oe1").is_some());
        assert_eq!(label(&rt, "allow-oe1").as_deref(), Some(say::ALLOW_ONCE), "unfolded with its diff");
        click(&mut rt, "allow-oe1");
        assert_eq!(replied().len(), 1, "a shown diff sends on one click");
        assert_eq!(label(&rt, "allow-oe2").as_deref(), Some(say::OPEN_SESSION), "a diff of another file is not this request's");
        assert_eq!(label(&rt, "allow-oe3").as_deref(), Some(say::OPEN_SESSION), "no diff at all");
        assert!(rt.find("always-oe3").is_none(), "no Always on an edit the rail cannot show");
    }

    #[test]
    fn a_long_diff_line_wraps_whole_and_one_too_long_to_show_opens_the_session() {
        let long = format!("let s = \"{}\";", "x".repeat(120));
        let huge = format!("let s = \"{}\";", "y".repeat(2_000));
        let mut rt = only(|r| {
            claude_edit(r, "cl1", serde_json::json!({ "file_path": "/w/a.rs", "old_string": "a", "new_string": long }));
            claude_edit(r, "cl2", serde_json::json!({ "file_path": "/w/b.rs", "old_string": "a", "new_string": huge }));
        });
        assert_eq!(label(&rt, "allow-cl1").as_deref(), Some(say::REVIEW));
        click(&mut rt, "allow-cl1");
        assert_eq!(shown_text(&rt, "diff-line-cl1-1").as_deref(), Some(long.as_str()), "the whole line");
        let line = rect(&rt, "diff-line-cl1-1");
        assert!(line[3] > 2.0 * DIFF.line_height, "it wraps instead of cutting its tail: {line:?}");
        assert_eq!(label(&rt, "allow-cl1").as_deref(), Some(say::ALLOW_ONCE));
        assert_eq!(label(&rt, "allow-cl2").as_deref(), Some(say::OPEN_SESSION), "its tail cannot show here");
        click(&mut rt, "allow-cl2");
        assert!(replied().is_empty());
    }

    #[test]
    fn a_claude_write_over_a_file_shows_what_it_deletes_and_one_the_rail_cannot_read_opens_the_session() {
        let dir = std::env::temp_dir().join(format!("rail-ui-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "keep\nsecret one\nsecret two\n").unwrap();
        std::fs::write(dir.join("bin.dat"), b"a\0b").unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        let write = |r: &mut Rail, id: &str, path: &str| {
            let input = serde_json::json!({ "file_path": path, "content": "keep\n" });
            let req = ward_core::claude_hook::HookRequest { session_id: id.into(), cwd: cwd.clone(), tool_name: "Write".into(), tool_input: input, config: None, pid: Some(7), ..Default::default() };
            ward_core::claude_hook::arrive(&mut r.board, &req, &format!("{id}-a"), demo::NOW);
        };
        let mut rt = only(|r| {
            write(r, "wr1", "notes.txt");
            write(r, "wr2", "bin.dat");
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(label(&rt, "allow-wr1").as_deref(), Some(say::REVIEW));
        click(&mut rt, "allow-wr1");
        assert_eq!(shown_text(&rt, "diff-line-wr1-1").as_deref(), Some("secret one"), "the overwrite shows the lines it deletes");
        assert_eq!(shown_text(&rt, "diff-line-wr1-2").as_deref(), Some("secret two"));
        assert_eq!(label(&rt, "allow-wr1").as_deref(), Some(say::ALLOW_ONCE));
        assert_eq!(label(&rt, "allow-wr2").as_deref(), Some(say::OPEN_SESSION), "a binary file's old side is unknown");
        click(&mut rt, "allow-wr2");
        assert!(replied().is_empty(), "never Allow on a write the rail cannot show");
    }

    /// `n` lines `l0`… with the lines at `changed` rewritten, as old and new file text.
    fn rewrite(n: usize, changed: &[usize]) -> (String, String) {
        let old: Vec<String> = (0..n).map(|i| format!("l{i}")).collect();
        let new: Vec<String> = old.iter().enumerate().map(|(i, l)| if changed.contains(&i) { format!("{l} changed") } else { l.clone() }).collect();
        (old.join("\n"), new.join("\n"))
    }

    #[test]
    fn a_replace_all_edit_shows_every_replacement_or_opens_the_session() {
        let dir = std::env::temp_dir().join(format!("rail-ui-replace-all-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "let x = 1;\nkeep\nkeep\nkeep\nkeep\nkeep\nlet x = 2;\n").unwrap();
        let path = dir.join("a.rs").to_string_lossy().into_owned();
        let mut rt = only(|r| {
            claude_edit(r, "ra1", serde_json::json!({ "file_path": path, "old_string": "let x", "new_string": "let y", "replace_all": true }));
            claude_edit(r, "ra2", serde_json::json!({ "file_path": "/w/missing.rs", "old_string": "let x", "new_string": "let y", "replace_all": true }));
        });
        std::fs::remove_dir_all(&dir).unwrap();
        click(&mut rt, "allow-ra1");
        let shown: Vec<String> = (0..12).filter_map(|i| shown_text(&rt, &format!("diff-line-ra1-{i}"))).collect();
        assert!(shown.contains(&"let y = 1;".to_owned()) && shown.contains(&"let y = 2;".to_owned()), "both replacements show: {shown:?}");
        assert_eq!(label(&rt, "allow-ra1").as_deref(), Some(say::ALLOW_ONCE));
        assert_eq!(label(&rt, "allow-ra2").as_deref(), Some(say::OPEN_SESSION), "the rail cannot read what replace_all replaces");
        click(&mut rt, "allow-ra2");
        assert!(replied().is_empty(), "never Allow on a replace_all the rail cannot show");
    }

    #[test]
    fn an_edit_allows_only_when_every_changed_and_context_line_shows_in_the_row() {
        // ln0: 2 context rows, 6 changed lines and 2 context rows fit the 12 rows whole.
        // ln1: 2 context rows and 10 changed lines fill the 12 rows; its trailing context falls
        // past them, so part of the diff hides. ln2: 12 changed lines fill them, and its change at
        // line 28 falls past. ln3: a Write longer than the diff keeps (its counts say more than
        // its lines).
        let (old0, new0) = rewrite(30, &[2, 3, 4]);
        let (old1, new1) = rewrite(30, &[2, 3, 4, 5, 6]);
        let (old2, new2) = rewrite(30, &[0, 1, 2, 3, 4, 5, 28]);
        let write: String = (0..60).map(|i| format!("w{i}\n")).collect();
        let mut rt = only(|r| {
            claude_edit(r, "ln0", serde_json::json!({ "file_path": "/w/z.rs", "old_string": old0, "new_string": new0 }));
            claude_edit(r, "ln1", serde_json::json!({ "file_path": "/w/a.rs", "old_string": old1, "new_string": new1 }));
            claude_edit(r, "ln2", serde_json::json!({ "file_path": "/w/b.rs", "old_string": old2, "new_string": new2 }));
            let req = ward_core::claude_hook::HookRequest { session_id: "ln3".into(), cwd: "/w".into(), tool_name: "Write".into(), tool_input: serde_json::json!({ "file_path": "/w/c.rs", "content": write }), config: None, pid: Some(7), ..Default::default() };
            ward_core::claude_hook::arrive(&mut r.board, &req, "ln3-a", demo::NOW);
        });
        click(&mut rt, "allow-ln0");
        assert!(rt.find("diff-ln0").is_some(), "the first click shows the diff");
        assert_eq!(label(&rt, "allow-ln0").as_deref(), Some(say::ALLOW_ONCE), "every line of its diff shows");
        click(&mut rt, "allow-ln0");
        assert_eq!(replied().len(), 1, "a diff that shows whole sends on one click");
        assert_eq!(label(&rt, "allow-ln1").as_deref(), Some(say::OPEN_SESSION), "ln1's trailing context falls past the row");
        for id in ["ln2", "ln3"] {
            assert_eq!(label(&rt, &format!("allow-{id}")).as_deref(), Some(say::OPEN_SESSION), "{id} has a changed line the row cannot show");
        }
        click(&mut rt, "allow-ln1");
        click(&mut rt, "allow-ln2");
        assert_eq!(opened().len(), 2, "each click opens the session");
        assert!(!replied().iter().any(|o| matches!(o, Outgoing::Answer { to, .. } if to.request() != "ln0-a")), "nothing hidden is allowed");
    }

    #[test]
    fn a_typed_deny_on_a_burning_ask_keeps_it_armed_while_typing_and_fires_the_shockwave() {
        let mut r = demo::stakes_rail();
        r.composer = Some(Arc::new(|open| LINKED.with(|o| o.borrow_mut().push(open))));
        let mut rt = runtime_of(r);
        click(&mut rt, "allow-rm1");
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
        click(&mut rt, "reason-rm1");
        // The pointer moves onto the composer, off the rail's row, and typing takes longer than
        // the confirm's window.
        rt.state.leave_row(&oc("rm1"));
        run(&mut rt, CONFIRM_S + 1.0);
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE), "still armed while its reason is open");
        assert!(effects(&rt).contains(&gfx::FIRE), "still burning");
        let target = rt.state.draft.clone().expect("the reason box");
        let out = target.outgoing("use cargo clean, keep my changes");
        rt.update(move |r, tx| r.finish(&target, out, tx.clock()));
        rt.frame(1.0 / 60.0);
        assert!(effects(&rt).contains(&gfx::SHOCK), "the same shockwave as one-click Deny: {:?}", effects(&rt));
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE), "Allow never flips back over the fire");
        assert_eq!(replied(), [Outgoing::Answer { to: Reply::opencode_permission("rm1", "rm1-a", vec![]), answer: Answer::Deny { reason: Some("use cargo clean, keep my changes".into()) } }]);
        run(&mut rt, 1.0);
        assert!(!effects(&rt).contains(&gfx::SHOCK));
    }

    #[test]
    fn closing_the_reason_box_lets_an_expired_confirm_end() {
        let mut rt = stakes();
        click(&mut rt, "allow-rm1");
        click(&mut rt, "reason-rm1");
        run(&mut rt, CONFIRM_S + 0.5);
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
        press(&mut rt, rune::Key::Escape);
        run(&mut rt, 0.2);
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::ALLOW_ONCE));
        assert!(replied().is_empty());
    }

    #[test]
    fn a_failed_jump_says_so_on_its_row_for_a_moment() {
        let mut rt = runtime(true);
        let s = rt.state.board.get(&oc("oc3")).unwrap().clone();
        let jump = rt.state.board.jump(&s);
        rt.update(move |r, tx| {
            let until = r.jump_failed(&jump, "Ghostty did not answer".into(), tx.clock());
            assert!(until > tx.clock());
        });
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "jump-error-oc3").as_deref(), Some("Could not open: Ghostty did not answer"));
        run(&mut rt, JUMP_ERROR_S + 0.2);
        assert_eq!(shown_text(&rt, "jump-error-oc3"), None, "it goes away by itself");
    }

    #[test]
    fn an_ask_the_rail_cannot_answer_says_to_open_the_session() {
        let rt = only(|r| {
            arrive(r, "nb1", true);
            r.board.get_mut(&oc("nb1")).unwrap().jump = Jump::ClaudeAttach { id: "nb1".into(), config: None };
        });
        assert!(rt.find("allow-nb1").is_none());
        assert_eq!(shown_text(&rt, "unanswerable-nb1").as_deref(), Some("Open session to answer"));
        let mut rt = runtime(true);
        assert!(rt.find("unanswerable-oc1").is_none(), "an ask with buttons needs no hint");
        demo::stale(&mut rt.state);
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("unanswerable-oc1").is_none(), "a stale row is answered nowhere from here");
    }

    #[test]
    fn an_ask_first_seen_after_a_reconnect_rings_once_and_startup_and_seen_asks_stay_quiet() {
        let mut r = demo::rail(false);
        r.board = Board::default();
        r.board.set_health(Tool::OpenCode, Health::Live { since: 0 });
        arrive(&mut r, "s1", false);
        assert!(r.take_alerts().is_empty(), "startup is quiet");
        r.board.set_health(Tool::OpenCode, Health::Down { since: 1, reason: "event stream closed".into() });
        assert!(r.take_alerts().is_empty());
        // The resync after the reconnect finds s1 again and s2 for the first time.
        r.board.set_health(Tool::OpenCode, Health::Live { since: 2 });
        arrive(&mut r, "s2", false);
        assert_eq!(r.take_alerts(), ["Row s2: shell: ls"]);
        assert!(r.take_alerts().is_empty(), "once");
        arrive(&mut r, "s3", false);
        assert!(r.take_alerts().is_empty(), "a later poll's ask is not a reconnect's");
    }

    // ------------------------------------------------------------ one press, two for the red zone
    //
    // Failure modes: a command that destroys nothing still takes a second press, a dwell or a
    // review; a destructive one sends on one press, skips its review when cut, or forgets that
    // the second press is pinned to what armed; a file edit sends before its diff has shown.

    fn rm1(answer: Answer) -> Outgoing {
        Outgoing::Answer { to: Reply::opencode_permission("rm1", "rm1-a", vec![]), answer }
    }

    #[test]
    fn allow_on_a_command_that_destroys_nothing_sends_on_the_first_press() {
        let mut rt = runtime_of(demo::stakes_rail());
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-oc1");
        assert_eq!(replied(), [oc1(Answer::Allow)]);
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::SENDING));
        click(&mut rt, "allow-oc1");
        assert_eq!(replied().len(), 1, "an answer on its way ignores presses");
    }

    #[test]
    fn allow_on_a_destructive_command_arms_then_says_yes_allow_and_sends_on_the_second_press() {
        let mut rt = runtime_of(demo::stakes_rail());
        click(&mut rt, "allow-rm1");
        assert!(replied().is_empty());
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
        click(&mut rt, "allow-rm1");
        assert_eq!(replied(), [rm1(Answer::Allow)]);
    }

    #[test]
    fn an_armed_destructive_allow_runs_out_and_starts_over() {
        let mut rt = runtime_of(demo::stakes_rail());
        click(&mut rt, "allow-rm1");
        for _ in 0..((CONFIRM_S + 0.2) * 60.0) as usize {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-rm1");
        assert!(replied().is_empty(), "a press after the time ran out arms again");
    }

    #[test]
    fn any_command_the_danger_check_passes_sends_on_one_press_routine_or_not() {
        let mut r = demo::stakes_rail();
        r.board.get_mut(&oc("oc1")).unwrap().asks[0].summary = "shell: rm notes.txt".into();
        let mut rt = runtime_of(r);
        click(&mut rt, "allow-oc1");
        assert_eq!(replied(), [oc1(Answer::Allow)]);
    }

    #[test]
    fn a_long_command_that_destroys_nothing_sends_with_no_review() {
        let mut rt = runtime_of(demo::always_rail());
        assert_eq!(label(&rt, "allow-lg1").as_deref(), Some(say::ALLOW_ONCE), "cut at two lines, and nothing to review");
        click(&mut rt, "allow-lg1");
        assert_eq!(replied().len(), 1);
    }

    #[test]
    fn a_cut_destructive_command_reviews_its_tail_before_it_arms() {
        let mut r = demo::stakes_rail();
        r.board.get_mut(&oc("rm1")).unwrap().asks[0].summary = format!("shell: rm -rf target && git reset --hard && {}", "echo cleaning the whole workspace now; ".repeat(4));
        let mut rt = runtime_of(r);
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::REVIEW));
        click(&mut rt, "allow-rm1");
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::ALLOW_ONCE), "the review unfolded the command");
        click(&mut rt, "allow-rm1");
        assert_eq!(label(&rt, "allow-rm1").as_deref(), Some(say::CONFIRM_ONCE));
        assert!(replied().is_empty());
        click(&mut rt, "allow-rm1");
        assert_eq!(replied().len(), 1);
    }

    #[test]
    fn a_file_edit_reviews_its_diff_then_sends_on_the_next_press() {
        let mut r = demo::edits_rail();
        r.unfolded.clear();
        let mut rt = runtime_of(r);
        assert_eq!(label(&rt, "allow-ce-ok").as_deref(), Some(say::REVIEW));
        click(&mut rt, "allow-ce-ok");
        assert!(replied().is_empty());
        assert_eq!(label(&rt, "allow-ce-ok").as_deref(), Some(say::ALLOW_ONCE), "the review unfolded the diff");
        click(&mut rt, "allow-ce-ok");
        assert_eq!(replied().len(), 1, "a file edit that destroys nothing sends once its diff showed");
    }

    // ------------------------------------------------------------ first run: the demo ask
    //
    // Failure modes: the empty panel gives a new user nothing to do; the demo ask reaches a tool
    // or the replier; it skips Review or Confirm, or never burns; its row does not say it is a
    // demo or what a real agent would have done; it counts as one of today's waits.

    fn empty() -> Runtime<Rail> {
        let mut r = demo::launch_rail(true);
        r.board = demo::launch_health();
        r.waits = WaitLog::default();
        runtime_of(r)
    }

    /// With a feed live there is nothing to set up: the empty panel names what is live and says
    /// what will show here, and keeps the demo.
    #[test]
    fn with_a_feed_live_the_empty_panel_names_it_and_drops_the_setup_hint() {
        let rt = empty();
        assert_eq!(shown_text(&rt, "empty-live").as_deref(), Some("OpenCode and Claude Code are live."));
        assert_eq!(shown_text(&rt, "empty-asks").as_deref(), Some(say::ASKS_SHOW_HERE));
        assert!(!keyed(&rt, "empty-hint") && !keyed(&rt, "empty-dots"), "no ward doctor hint, no dotted box");
        assert_eq!(label(&rt, "demo-button").as_deref(), Some(say::DEMO));
    }

    #[test]
    fn with_no_feed_the_empty_panel_says_how_to_connect_a_tool_and_offers_the_demo() {
        let mut r = demo::first_run();
        for tool in Tool::ALL {
            r.board.set_health(tool, Health::Off { reason: "turned off with --feeds".into() });
        }
        let rt = runtime_of(r);
        assert_eq!(label(&rt, "empty-hint").as_deref(), Some("To connect a tool, run ward doctor"), "the label says what shows");
        assert!(keyed(&rt, "empty-dots"));
        assert!(!keyed(&rt, "empty-live"));
        assert_eq!(label(&rt, "demo-button").as_deref(), Some(say::DEMO));
    }

    /// The demo is one control, whether a feed is live or none is: the same face, fill and
    /// border.
    #[test]
    fn the_demo_button_looks_the_same_with_a_feed_live_and_with_none() {
        let face = |rt: &Runtime<Rail>| {
            let els = rt.elements();
            let button = els.iter().find(|e| e.key.as_deref() == Some("demo-button")).expect("demo button");
            let ink = els.iter().filter(|e| e.path.starts_with(&button.path)).find_map(|e| e.text.as_ref().and(e.text_color));
            (button.fill, button.border_color, button.rect[2], button.rect[3], ink)
        };
        let live = empty();
        let mut r = demo::first_run();
        for tool in Tool::ALL {
            r.board.set_health(tool, Health::Off { reason: "turned off with --feeds".into() });
        }
        let none = runtime_of(r);
        assert_eq!(face(&live), face(&none));
    }

    /// A problem card or a feed that is still connecting already says why the panel is empty.
    #[test]
    fn under_a_feed_error_or_while_connecting_the_empty_panel_adds_nothing() {
        let mut r = demo::broken(true, Tool::OpenCode, Health::Down { since: demo::NOW, reason: ward_core::problem::opencode_unreachable("http://127.0.0.1:4096", ward_core::problem::Unreachable::Unauthorized) });
        r.board.set_health(Tool::Claude, Health::Off { reason: "turned off with --feeds".into() });
        let rt = runtime_of(r);
        assert!(keyed(&rt, "problem-card-OpenCode"));
        assert!(!keyed(&rt, "empty"), "no hint and no demo under the problem card");
        let mut r = demo::first_run();
        r.board.set_health(Tool::OpenCode, Health::Unknown);
        r.board.set_health(Tool::Claude, Health::Unknown);
        assert!(!keyed(&runtime_of(r), "empty"), "connecting: the chips say it");
    }

    #[test]
    fn the_demo_button_shows_one_labelled_destructive_ask() {
        let mut rt = empty();
        click(&mut rt, "demo-button");
        assert!(rt.find("empty").is_none(), "the demo row takes the empty field's place");
        assert_eq!(shown_text(&rt, "demo-badge").as_deref(), Some("DEMO"));
        assert_eq!(shown_text(&rt, "ask-demo").as_deref(), Some("$ rm -rf target && git reset --hard"));
        assert!(shown_text(&rt, "meta-demo").unwrap_or_default().starts_with("ward demo · "), "{:?}", shown_text(&rt, "meta-demo"));
        assert!(shown_text(&rt, "said-demo").is_some_and(|s| !s.is_empty()), "its last words, as a real ask has");
        assert_eq!(label(&rt, "allow-demo").as_deref(), Some(say::REVIEW), "the first press shows the whole turn");
        assert!(rt.find("always-demo").is_none());
        assert!(opened().is_empty() && replied().is_empty());
    }

    #[test]
    fn the_demo_reviews_arms_burns_and_its_allow_reaches_no_tool() {
        let mut rt = empty();
        click(&mut rt, "demo-button");
        click(&mut rt, "allow-demo");
        assert_eq!(label(&rt, "allow-demo").as_deref(), Some(say::ALLOW_ONCE));
        click(&mut rt, "allow-demo");
        assert_eq!(label(&rt, "allow-demo").as_deref(), Some(say::CONFIRM_ONCE));
        assert!(rt.effect_slots().any(|s| s.mark == gfx::FIRE), "the demo burns like a real destructive ask");
        click(&mut rt, "allow-demo");
        assert!(replied().is_empty(), "the demo's answer goes to no tool");
        assert_eq!(shown_text(&rt, "summary-demo").as_deref(), Some("Demo: allowed once. A real agent would run the command now."));
        assert!(rt.state.board.take_answered().is_empty(), "a demo is not one of today's waits");
    }

    #[test]
    fn a_demo_deny_with_a_reason_says_what_a_real_agent_would_do() {
        let mut rt = empty();
        click(&mut rt, "demo-button");
        click(&mut rt, "reason-demo");
        type_text(&mut rt, "use cargo clean, keep my changes");
        press(&mut rt, rune::Key::Enter);
        assert!(replied().is_empty(), "the demo's answer goes to no tool");
        assert_eq!(shown_text(&rt, "summary-demo").as_deref(), Some("Demo: denied with your reason. A real agent would read it."));
        assert_eq!(shown_text(&rt, "denied-demo").as_deref(), Some("Denied: rm -rf target && git reset --hard · “use cargo clean, keep my changes”"));
        assert_eq!(shown_text(&rt, "demo-badge").as_deref(), Some("DEMO"), "the row stays labelled");
    }

    #[test]
    fn a_plain_demo_deny_says_so() {
        let mut rt = empty();
        click(&mut rt, "demo-button");
        click(&mut rt, "deny-demo");
        assert!(replied().is_empty());
        assert_eq!(shown_text(&rt, "summary-demo").as_deref(), Some("Demo: denied. A real agent would stop and try another way."));
    }

    // ------------------------------------------------------------ the HUD
    //
    // Failure modes: a closed HUD leaves a strip on the screen edge, or animates at rest; the open
    // HUD sits mid-edge instead of under the menu bar; Option-Shift-Space opens a session instead
    // of the HUD, or the panel on the edge; the footer names a shortcut that does something else.

    fn hud(open: bool) -> Runtime<Rail> {
        let mut r = demo::stakes_rail();
        r.layout = LayoutMode::Hud;
        r.open = open;
        runtime_of(r)
    }

    #[test]
    fn a_closed_hud_draws_nothing_and_neither_it_nor_the_strip_animates_at_rest() {
        let mut rt = hud(false);
        assert!(rt.find("strip").is_none() && rt.find("panel").is_none(), "nothing holds a screen edge");
        assert!(!rt.elements().iter().any(|e| e.label.is_some()), "nothing to point at or read out");
        assert!(!rt.frame(1.0 / 60.0), "a closed HUD draws no frames at rest");
        let mut r = demo::stakes_rail();
        r.open = false;
        let mut rt = runtime_of(r);
        assert!(rt.find("strip").is_some(), "the edge rail keeps its strip");
        assert!(!rt.frame(1.0 / 60.0), "the closed strip draws no frames at rest");
    }

    #[test]
    fn the_open_hud_hangs_from_the_top_right_and_the_edge_rail_centres_on_its_edge() {
        let rt = hud(true);
        let [x, y, w, _] = rect(&rt, "panel");
        assert!((y - HUD_TOP).abs() < 0.5, "under the menu bar: y {y}");
        assert!((x + w - (SIZE.0 - EDGE_GAP)).abs() < 0.5, "on the right: x {x} w {w}");
        let rt = runtime_of(demo::stakes_rail());
        let [_, y, _, h] = rect(&rt, "panel");
        assert!((y + h / 2.0 - SIZE.1 / 2.0).abs() < 1.0, "the edge rail centres: y {y} h {h}");
    }

    #[test]
    fn the_hud_answer_card_hangs_where_its_panel_does() {
        let mut r = demo::stakes_rail();
        r.layout = LayoutMode::Hud;
        r.open = false;
        r.answer_oldest();
        let rt = runtime_of(r);
        let [_, y, _, _] = rect(&rt, "card-oc1-a");
        assert!((y - HUD_TOP).abs() < 0.5, "y {y}");
    }

    #[test]
    fn option_shift_space_shows_and_hides_the_hud_and_on_the_edge_opens_the_next_session() {
        let mut rt = hud(false);
        rt.update(|r, _| r.space_shortcut());
        assert!(rt.frame(1.0 / 60.0), "it animates in, so the still frames below are measured");
        settle(&mut rt);
        assert!(rt.find("panel").is_some(), "the HUD shows");
        rt.update(|r, _| r.space_shortcut());
        settle(&mut rt);
        assert!(rt.find("panel").is_none(), "and hides");
        assert!(!rt.frame(1.0 / 60.0), "hidden again, it is still");
        assert!(opened().is_empty(), "no session opened");

        let mut r = demo::stakes_rail();
        r.open = false;
        let mut rt = runtime_of(r);
        rt.update(|r, _| r.space_shortcut());
        settle(&mut rt);
        assert_eq!(opened().len(), 1, "the next decision's session opens");
        assert!(!rt.state.open, "the strip stays closed");
    }

    #[test]
    fn the_footer_says_what_its_keys_do_in_each_layout() {
        assert_eq!(label(&hud(true), "footer").as_deref(), Some("⌥⇧↩ Answer"), "in the HUD, ⌥⇧Space would hide it");
        assert_eq!(label(&runtime_of(demo::stakes_rail()), "footer").as_deref(), Some("⌥⇧Space Open next · ⌥⇧↩ Answer"));
    }

    // ------------------------------------------------------------ diff stats, Undo, Allow repo
    //
    // Failure modes: a finished run's changes go unsaid, or a working row offers Undo; one press
    // throws work away, or a stale arm does; Undo calls the hook with another row or stat, or
    // twice; Allow repo shows on a destructive command or an ask still to review, saves a rule
    // without allowing the ask, or allows without saving it; its button leaves the panel.

    thread_local! {
        static HOOKED: RefCell<Vec<(Key, String)>> = const { RefCell::new(Vec::new()) };
    }

    fn hooked() -> Vec<(Key, String)> {
        HOOKED.with(|h| h.borrow().clone())
    }

    /// `r` with Undo and Allow repo recorded in one list, each as the row and the text it got.
    fn hooks(mut r: Rail) -> Runtime<Rail> {
        r.undoer = Arc::new(|key, c| HOOKED.with(|h| h.borrow_mut().push((key.clone(), format!("undo {} {}", c.checkpoint, c.stat)))));
        r.repo_allower = Arc::new(|key, command| HOOKED.with(|h| h.borrow_mut().push((key.clone(), format!("repo {command}")))));
        runtime_of(r)
    }

    #[test]
    fn a_finished_or_failed_row_shows_its_diff_stat_and_undo() {
        let rt = hooks(demo::finished_diff_rail());
        assert_eq!(label(&rt, "diff-stat-oc5").as_deref(), Some("+142 -38 · 4f"));
        assert_eq!(label(&rt, "diff-stat-oc2").as_deref(), Some("+12 -3 · 1f"), "a failed run keeps its changes too");
        assert_eq!(label(&rt, "undo-oc5").as_deref(), Some(say::UNDO));
        let help = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("undo-oc5")).and_then(|e| e.help);
        assert_eq!(help.as_deref(), Some("Roll back +142 -38 · 4f to before this run"));
        let panel = rect(&rt, "panel");
        for key in ["changes-oc5", "undo-oc5", "diff-stat-oc5"] {
            let r = rect(&rt, key);
            assert!(r[0] >= panel[0] - 0.5 && r[0] + r[2] <= panel[0] + panel[2] + 0.5, "{key} {r:?} inside the panel {panel:?}");
        }
    }

    #[test]
    fn a_row_still_working_or_with_no_stat_offers_no_undo() {
        let mut r = demo::finished_diff_rail();
        r.diff_stats.insert(oc("oc3"), Changes { stat: "+1 -1 · 1f".into(), checkpoint: "1-0".into() });
        r.diff_stats.remove(&oc("oc2"));
        let rt = hooks(r);
        assert!(rt.find("undo-oc3").is_none(), "oc3 still works");
        assert!(rt.find("undo-oc2").is_none() && rt.find("diff-stat-oc2").is_none(), "no checkpoint, nothing to undo");
    }

    #[test]
    fn undo_takes_two_presses_then_hands_its_row_and_stat_to_the_hook_once() {
        let mut rt = hooks(demo::finished_diff_rail());
        click(&mut rt, "undo-oc5");
        assert!(hooked().is_empty(), "one press throws nothing away");
        assert_eq!(label(&rt, "undo-oc5").as_deref(), Some(say::CONFIRM_UNDO));
        click(&mut rt, "undo-oc5");
        assert_eq!(hooked(), [(oc("oc5"), "undo 1765800000000-0 +142 -38 · 4f".to_owned())], "Undo restores the row's own checkpoint");
        assert!(rt.find("undo-oc5").is_none() && rt.find("diff-stat-oc5").is_none(), "nothing left to undo");
        assert_eq!(shown_text(&rt, "undone-oc5").as_deref(), Some(say::UNDOING));
        assert!(replied().is_empty() && opened().is_empty(), "Undo sends nothing to the tool and opens nothing");
    }

    #[test]
    fn after_an_undo_the_row_names_the_safety_checkpoint_to_undo_the_undo() {
        let mut rt = hooks(demo::finished_diff_rail());
        click(&mut rt, "undo-oc5");
        click(&mut rt, "undo-oc5");
        rt.update(|r, _| r.undo_finished(&oc("oc5"), Ok(Some("1765800090000-0".into()))));
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "undone-oc5").as_deref(), Some("Undone · safety 1765800090000-0"));
        let help = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("undone-oc5")).and_then(|e| e.help);
        assert_eq!(help.as_deref(), Some("Run `ward undo 1765800090000-0` to put back what Undo replaced"));
        assert!(rt.find("undo-oc5").is_none(), "no second Undo");
        assert_eq!(label(&rt, "undo-oc2").as_deref(), Some(say::UNDO), "the other row keeps its own");

        rt.update(|r, _| r.undo_finished(&oc("oc2"), Err("git failed: index.lock exists".into())));
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "undone-oc2").as_deref(), Some("Undo failed: git failed: index.lock exists"));

        rt.update(|r, _| r.set_changes(oc("oc5"), Some(Changes { stat: "+3 -0 · 1f".into(), checkpoint: "1765800100000-0".into() })));
        settle(&mut rt);
        assert!(rt.find("undone-oc5").is_none(), "a new run's changes replace the undone line");
        assert_eq!(label(&rt, "diff-stat-oc5").as_deref(), Some("+3 -0 · 1f"));
    }

    #[test]
    fn an_armed_undo_runs_out() {
        let mut rt = hooks(demo::finished_diff_rail());
        click(&mut rt, "undo-oc5");
        for _ in 0..((CONFIRM_S + 0.2) * 60.0) as usize {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(label(&rt, "undo-oc5").as_deref(), Some(say::UNDO));
        click(&mut rt, "undo-oc5");
        assert!(hooked().is_empty(), "a press after the time ran out arms again");
    }

    fn help_of(rt: &Runtime<Rail>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.help)
    }

    #[test]
    fn allow_repo_on_a_claude_command_names_the_rule_saves_it_and_allows_the_ask_in_one_press() {
        let mut rt = hooks(demo::claude_rail());
        let key = Key::new(Tool::Claude, "cc-a");
        assert_eq!(label(&rt, "allow-repo-cc-a").as_deref(), Some(say::ALLOW_REPO));
        assert_eq!(help_of(&rt, "allow-repo-cc-a").as_deref(), Some("Allow this, and add `cargo test -p ward-core` to allow_commands in this repo's .ward.toml"));
        click(&mut rt, "allow-repo-cc-a");
        assert_eq!(hooked(), [(key.clone(), "repo shell: cargo test -p ward-core".to_owned())]);
        assert!(matches!(replied().as_slice(), [Outgoing::Answer { answer: Answer::Allow, .. }]), "{:?}", replied());
        assert!(rt.find("allow-repo-cc-a").is_none(), "an answer on its way offers it no more");

        rt.update(|r, _| r.repo_saved(&key, Ok("cargo test -p ward-core".into())));
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "repo-rule-cc-a").as_deref(), Some("Saved `cargo test -p ward-core` to this repo's .ward.toml"));
        rt.update(|r, _| r.repo_saved(&key, Err("/w/.ward.toml: permission denied".into())));
        settle(&mut rt);
        assert_eq!(shown_text(&rt, "repo-rule-cc-a").as_deref(), Some("Could not save the repo rule: /w/.ward.toml: permission denied"));
    }

    #[test]
    fn a_codex_command_offers_allow_repo_too() {
        let rt = hooks(demo::codex_rail());
        assert_eq!(label(&rt, "allow-repo-cx-a").as_deref(), Some(say::ALLOW_REPO));
        assert!(rt.find("allow-repo-cx-b").is_none(), "not on a destructive command");
        assert!(rt.find("allow-repo-cx-c").is_none(), "not on a patch: allow_commands never covers an edit");
    }

    #[test]
    fn asks_ward_policy_does_not_govern_never_offer_allow_repo() {
        let mut rt = hooks(demo::stakes_rail());
        assert_eq!(label(&rt, "allow-oc1").as_deref(), Some(say::ALLOW_ONCE));
        assert!(rt.find("allow-repo-oc1").is_none(), "OpenCode asks never pass through ward's policy");
        rt.update(|r, tx| r.press_allow_repo(&oc("oc1"), tx.clock() + 10.0, None));
        settle(&mut rt);
        assert!(hooked().is_empty() && replied().is_empty());
        let rt = hooks(demo::t3_rail());
        assert!(!rt.elements().iter().any(|e| e.key.as_deref().is_some_and(|k| k.starts_with("allow-repo-"))), "nor T3 Code's");
    }

    #[test]
    fn a_destructive_command_never_offers_allow_repo() {
        let mut rt = hooks(demo::claude_rail());
        assert!(rt.find("allow-repo-cc-b").is_none());
        let key = Key::new(Tool::Claude, "cc-b");
        rt.update(|r, tx| r.press_allow_repo(&key, tx.clock() + 10.0, None));
        settle(&mut rt);
        assert!(hooked().is_empty() && replied().is_empty());
    }

    /// Claude Code asks the policy judged Red Zone where they run, though no command in them
    /// destroys anything: a write outside the repo, and a push to `main`.
    fn policy_red_zone() -> Runtime<Rail> {
        hooks(demo::policy_red_zone_rail())
    }

    #[test]
    fn a_push_to_main_the_policy_calls_red_zone_takes_two_presses_and_offers_no_always_or_allow_repo() {
        let mut rt = policy_red_zone();
        assert_eq!(shown_text(&rt, "danger-rz-push").as_deref(), Some("Destructive · protected branch push"));
        assert_eq!(label(&rt, "allow-rz-push").as_deref(), Some(say::ALLOW_ONCE));
        assert!(rt.find("allow-repo-rz-push").is_none() && rt.find("always-rz-push").is_none());
        click(&mut rt, "allow-rz-push");
        assert!(replied().is_empty(), "one press only arms");
        assert_eq!(label(&rt, "allow-rz-push").as_deref(), Some(say::CONFIRM_ONCE));
        assert!(rt.find("allow-repo-rz-push").is_none(), "nor while armed");
        click(&mut rt, "allow-rz-push");
        assert_eq!(replied().len(), 1, "the second press sends");
        assert!(hooked().is_empty(), "no rule saved");
    }

    #[test]
    fn a_write_outside_the_repo_the_policy_calls_red_zone_takes_two_presses_and_offers_no_allow_repo() {
        let mut rt = policy_red_zone();
        assert_eq!(shown_text(&rt, "danger-rz-out").as_deref(), Some("Destructive · scope escape"));
        assert_eq!(label(&rt, "allow-rz-out").as_deref(), Some(say::ALLOW_ONCE));
        assert!(rt.find("allow-repo-rz-out").is_none() && rt.find("always-rz-out").is_none());
        click(&mut rt, "allow-rz-out");
        assert!(replied().is_empty(), "one press only arms");
        assert_eq!(label(&rt, "allow-rz-out").as_deref(), Some(say::CONFIRM_ONCE));
        click(&mut rt, "allow-rz-out");
        assert_eq!(replied().len(), 1);
    }

    #[test]
    fn a_file_edit_never_offers_allow_repo_since_a_command_rule_cannot_cover_it() {
        let mut r = demo::edits_rail();
        r.unfolded.clear();
        let mut rt = hooks(r);
        click(&mut rt, "allow-ce-ok");
        assert_eq!(label(&rt, "allow-ce-ok").as_deref(), Some(say::ALLOW_ONCE), "its diff shows");
        assert!(rt.find("allow-repo-ce-ok").is_none());
    }

    #[test]
    fn allow_repo_wraps_inside_the_panel() {
        let rt = hooks(demo::claude_rail());
        let panel = rect(&rt, "panel");
        let r = rect(&rt, "allow-repo-cc-a");
        assert!(r[0] >= panel[0] - 0.5 && r[0] + r[2] <= panel[0] + panel[2] + 0.5, "{r:?} inside the panel {panel:?}");
    }

    /// One event in a scroll view's life, as [`Rail::count_seen`] drives a [`Seen`].
    #[derive(Clone, Debug)]
    enum SeenOp {
        /// The view shows `span` of a body `height` tall, `dt` seconds on, its text drawn `fade`
        /// seconds after that.
        Show { span: [u32; 2], height: u32, dt: f64, fade: f64 },
        Count { dt: f64 },
        /// The answer card covers the row, then lifts.
        Cover,
        Uncover,
    }

    fn seen_op() -> tear_pbt::Gen<SeenOp> {
        use tear_pbt::prelude::*;
        let dt = || gens::constant_from(vec![0.0, 0.1, 0.3, 1.0]);
        gens::one_of([
            gens::tuple((gens::u32_range(0..=24), gens::u32_range(0..=24), gens::constant_from(vec![0, 8, 20]), dt(), gens::constant_from(vec![0.0, 0.5])))
                .map(|(a, b, height, dt, fade)| SeenOp::Show { span: [a.min(b), a.max(b)], height, dt, fade }),
            dt().map(|dt| SeenOp::Count { dt }),
            gens::constant(SeenOp::Cover),
            gens::constant(SeenOp::Uncover),
        ])
    }

    /// Allow arms only once every point of the body has shown, each span rested in view for
    /// [`SETTLE_MOTION_S`], faded in and uncovered.
    #[tear_pbt::test(runs = 2000)]
    fn seen_is_whole_only_when_every_point_rested_in_view() {
        use tear_pbt::prelude::*;
        property(gens::vec(seen_op(), 1..=14), |_cx, ops| {
            let mut seen = Seen::new(7);
            let mut clock = 0.0;
            // What the view shows and when it may count: its span, height, start and fade-in.
            let mut pending: Option<([u32; 2], u32, f64, f64)> = None;
            let mut counted: Vec<[u32; 2]> = Vec::new();
            for op in &ops {
                match *op {
                    SeenOp::Show { span, height, dt, fade } => {
                        clock += dt;
                        if height != seen.height {
                            counted.clear();
                        }
                        seen.show(span, height, clock, clock + fade);
                        pending = seen.showing.map(|_| (span, height, clock, clock + fade));
                    }
                    SeenOp::Count { dt } => {
                        clock += dt;
                        if seen.count(clock) {
                            let (span, height, at, drawn) = pending.take().expect("a count needs a span in view");
                            prop_assert!(clock >= at + SETTLE_MOTION_S && clock >= drawn, "counted {span:?} at {clock} before it rested");
                            prop_assert_eq!(height, seen.height);
                            counted.push([span[0], span[1].min(height)]);
                        } else if seen.showing.is_none() {
                            pending = None;
                        }
                    }
                    SeenOp::Cover => seen.cover(),
                    SeenOp::Uncover => seen.uncover(clock),
                }
                if seen.whole() {
                    // The last point may be lost to rounding.
                    for p in 0..seen.height.saturating_sub(1) {
                        prop_assert!(counted.iter().any(|&[a, b]| a <= p && p <= b), "whole, but point {p} of {} never counted: {counted:?}", seen.height);
                    }
                }
            }
        })
        .check();
    }

    /// What a screen shows of `text`: characters that draw nothing are gone.
    fn drawn(text: &str) -> String {
        text.chars().filter(|&c| !(c == '\r' || c == '\u{200B}' || c == '\u{202E}' || c == '\u{FEFF}')).collect()
    }

    #[test]
    fn an_edit_that_reads_as_another_or_changes_only_line_ends_opens_the_session() {
        // Trojan Source: a direction override makes `if (!admin)` draw as `if (admin)`.
        let trojan = ward_core::context::change("a.rs".into(), &[("if (admin) {", "if (\u{202E}!\u{202C}admin) {")]);
        assert!(!shows_whole(&trojan));
        let zero_width = ward_core::context::change("a.rs".into(), &[("let ok = 1;", "let o\u{200B}k = 1;")]);
        assert!(!shows_whole(&zero_width));
        let line_ends = ward_core::context::change("a.rs".into(), &[("a\r\nb\r\n", "a\nb\n")]);
        assert!(!shows_whole(&line_ends));
        let tab = ward_core::context::change("a.go".into(), &[("\tx := 1", "\tx := 2")]);
        assert!(shows_whole(&tab), "a tab draws as space");
    }

    #[test]
    fn a_command_that_draws_as_another_opens_the_session_from_any_tool() {
        // Claude Code and Codex pass such a command to their own dialog in the hook; OpenCode
        // and T3 Code asks reach the rail, so the rail must not arm Allow on them.
        let mut r = demo::control_rail();
        let key = ward_core::Key::new(Tool::OpenCode, "oc1");
        for summary in ["bash: rm -rf \u{202E}txt.x", "bash: ls\rrm -rf ~", "shell: echo o\u{200B}k"] {
            r.board.get_mut(&key).unwrap().asks[0].summary = summary.into();
            assert_eq!(r.allow_gate(r.board.get(&key).unwrap()), AllowGate::Open, "{summary:?}");
        }
        r.board.get_mut(&key).unwrap().asks[0].summary = "bash: ls\n  -la".into();
        assert_ne!(r.allow_gate(r.board.get(&key).unwrap()), AllowGate::Open, "a newline shows as it is");
    }

    /// An edit counts as shown whole only when the screen can tell its old text from its new.
    #[tear_pbt::test(runs = 3000)]
    fn an_edit_shown_whole_looks_different_on_screen() {
        use tear_pbt::prelude::*;
        let text = || gens::vec(gens::constant_from(vec!["a", "b", " ", "\n", "\r", "\r\n", "\u{200B}", "\u{202E}", "\u{FEFF}", "\t"]), 0..=6).map(|p| p.concat());
        property(gens::tuple((text(), text())), |_cx, (old, new)| {
            assume!(old != new);
            let change = ward_core::context::change("a.rs".into(), &[(&old, &new)]);
            prop_assert!(!shows_whole(&change) || drawn(&old) != drawn(&new), "shown whole, but {old:?} and {new:?} look the same");
            prop_assert!(!shows_whole(&change) || change.added + change.removed > 0, "{old:?} -> {new:?} is a change with no changed line");
        })
        .check();
    }

    // How often the rail judges a command, and with what: each run parses the whole command and
    // may read the disk, on the UI thread. Failure modes: a frame or a closed HUD's event judges
    // what it does not draw; a press uses the verdict its button was drawn with.

    /// Claude Code's hook holds `command` on row `id`, with the policy's Red Zone category.
    fn held(r: &mut Rail, id: &str, command: &str, red_zone: Option<&str>) {
        let req = ward_core::claude_hook::HookRequest {
            session_id: id.into(),
            cwd: "/w".into(),
            tool_name: "Bash".into(),
            tool_input: serde_json::json!({ "command": command }),
            pid: Some(7),
            red_zone: red_zone.map(str::to_owned),
            ..Default::default()
        };
        ward_core::claude_hook::arrive(&mut r.board, &req, &format!("{id}-a"), demo::NOW);
    }

    /// A board where only `command` waits, held by its hook, beside a session that works.
    fn one_waiting(command: &str) -> Rail {
        let mut r = demo::claude_rail();
        for id in ["cc-a", "cc-b", "cc-c"] {
            r.board.remove(&Key::new(Tool::Claude, id));
        }
        held(&mut r, "one", command, None);
        r
    }

    #[test]
    fn a_frame_that_only_animates_judges_no_command() {
        let mut rt = hooks(one_waiting("cargo test"));
        assert!(rt.find("allow-one").is_some());
        ward_core::risk::runs::take();
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(ward_core::risk::runs::take(), 0);
    }

    #[test]
    fn a_feed_event_while_the_hud_is_closed_judges_no_command() {
        let mut r = one_waiting("cargo test");
        (r.open, r.layout) = (false, LayoutMode::Hud);
        let mut rt = hooks(r);
        ward_core::risk::runs::take();
        rt.update(|r, _| r.board.get_mut(&Key::new(Tool::Claude, "cc-d")).unwrap().title = "Renamed".into());
        rt.frame(1.0 / 60.0);
        assert_eq!(ward_core::risk::runs::take(), 0);
    }

    /// A fresh folder for the test `name`, with a command that writes through its symlink, and what
    /// points that link at a plain folder (`false`) or at `/etc` (`true`).
    #[cfg(unix)]
    fn writes_through_a_link(name: &str) -> (std::path::PathBuf, String, impl Fn(bool)) {
        let folder = std::env::temp_dir().join(format!("ward-{name}-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("safe")).unwrap();
        let (link, safe) = (folder.join("link"), folder.join("safe"));
        let command = format!("echo hi > {}/ward-test.conf", link.display());
        let point_at = move |protected: bool| {
            std::fs::remove_file(&link).ok();
            std::os::unix::fs::symlink(if protected { std::path::Path::new("/etc") } else { &safe }, &link).unwrap();
        };
        (folder, command, point_at)
    }

    /// A command whose write lands behind a symlink is routine or destructive by where the link
    /// points. The press goes by where it points then, not when its button was drawn.
    #[cfg(unix)]
    #[test]
    fn a_press_judges_the_disk_as_it_is_then_not_as_its_button_was_drawn() {
        let (folder, command, point_at) = writes_through_a_link("judge");
        let key = Key::new(Tool::Claude, "one");
        for press in ["allow-one", "allow-repo-one", "card"] {
            point_at(false);
            let mut rt = hooks(one_waiting(&command));
            if press == "card" {
                rt.update(|r, _| r.answer_oldest());
                settle(&mut rt);
                let card = rt.state.card().expect("a card");
                assert_eq!(card.destructive, None);
            } else {
                assert!(rt.find(press).is_some(), "{press} is offered on a write to a plain folder");
            }
            point_at(true);
            if press == "card" {
                rt.update(|r, tx| {
                    r.press_card(CardAction { request: Some("one-a".into()), press: CardPress::Allow }, tx.clock() + 10.0);
                    r.press_card(CardAction { request: Some("one-a".into()), press: CardPress::AllowRepo }, tx.clock() + 10.0);
                });
            } else {
                click(&mut rt, press);
            }
            assert!(replied().is_empty() && hooked().is_empty(), "{press} sent {:?}", replied());
            settle(&mut rt);
            assert!(rt.state.destructive(&key));
        }
        std::fs::remove_dir_all(&folder).ok();
    }

    /// The same for Always, on an ask that offers it: it saves no standing rule for a command that
    /// became destructive under the button, and does not arm one either.
    #[cfg(unix)]
    #[test]
    fn an_always_press_judges_the_disk_as_it_is_then() {
        let (folder, command, point_at) = writes_through_a_link("always");
        for on_card in [false, true] {
            point_at(false);
            let mut r = one_waiting("cargo test");
            r.board.remove(&Key::new(Tool::Claude, "one"));
            let mut s = Session::new(oc("al"), "Write the config", "/w", Base::Running, demo::NOW, Jump::None);
            let reply = Reply::opencode_permission("al", "al-a", vec!["echo *".into()]);
            s.asks.push(Ask { id: "al-a".into(), kind: AskKind::Approval, summary: format!("bash: {command}"), since: demo::NOW, live: true, reply: Some(reply) });
            r.board.upsert(s);
            let mut rt = hooks(r);
            if on_card {
                rt.update(|r, _| r.answer_oldest());
                settle(&mut rt);
                let card = rt.state.card().expect("a card");
                assert!(card.buttons.iter().any(|b| b.key == "card-always"), "the card offers Always: {:?}", card.buttons);
            } else {
                assert_eq!(label(&rt, "always-al").as_deref(), Some(say::ALWAYS), "the row offers Always");
            }
            point_at(true);
            if on_card {
                rt.update(|r, tx| {
                    r.press_card(CardAction { request: Some("al-a".into()), press: CardPress::Always }, tx.clock() + 10.0);
                });
            } else {
                click(&mut rt, "always-al");
            }
            assert!(replied().is_empty(), "on the card: {on_card}, sent {:?}", replied());
            assert!(!rt.state.replies.contains_key("al-a"), "on the card: {on_card}, armed {:?}", rt.state.replies);
            assert!(rt.state.destructive(&oc("al")));
        }
        std::fs::remove_dir_all(&folder).ok();
    }

    /// The same, when the policy's own verdict on the held call changes under the button.
    #[test]
    fn a_press_goes_by_the_policys_verdict_as_it_is_then() {
        let mut rt = hooks(one_waiting("git push origin main"));
        assert_eq!(label(&rt, "allow-one").as_deref(), Some(say::ALLOW_ONCE));
        held(&mut rt.state, "one", "git push origin main", Some("protected branch push"));
        rt.update(|r, tx| {
            r.press_allow(&Key::new(Tool::Claude, "one"), tx.clock() + 10.0, None);
            r.press_allow_repo(&Key::new(Tool::Claude, "one"), tx.clock() + 10.0, None);
        });
        assert!(replied().is_empty() && hooked().is_empty(), "sent {:?}", replied());
    }

    thread_local! {
        static VIEWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn counted_view(r: &Rail, cx: &mut Cx<Rail>) -> El {
        VIEWS.set(VIEWS.get() + 1);
        view(r, cx)
    }

    #[test]
    fn a_view_build_judges_a_waiting_command_once() {
        for (command, armed) in [("cargo test", false), ("rm -rf target", false), ("rm -rf target", true)] {
            for open in [true, false] {
                let mut r = one_waiting(command);
                r.open = open;
                if armed {
                    r.arm("one-a", Answer::Allow, f64::MAX);
                }
                let mut rt = Runtime::new(r, counted_view, SIZE, Env { system_dark: true, scale: 2.0 });
                settle(&mut rt);
                VIEWS.take();
                ward_core::risk::runs::take();
                rt.invalidate();
                rt.frame(1.0 / 60.0);
                assert!(VIEWS.get() > 0, "the panel was built");
                assert_eq!(ward_core::risk::runs::take(), VIEWS.take(), "{command}, armed: {armed}, open: {open}");
            }
        }
    }

    #[test]
    fn a_frame_with_the_card_open_judges_its_command_once() {
        for command in ["cargo test", "rm -rf target"] {
            let mut r = one_waiting(command);
            r.card_link = Some(Arc::new(|_| {}));
            let mut rt = hooks(r);
            rt.update(|r, _| r.answer_oldest());
            settle(&mut rt);
            assert_eq!(rt.state.card().and_then(|c| c.request).as_deref(), Some("one-a"));
            ward_core::risk::runs::take();
            rt.frame(1.0 / 60.0);
            assert_eq!(ward_core::risk::runs::take(), 1, "{command}");
        }
    }

    /// Allow repo's rule drops a tool's name in front of the command, so the rule's text can be
    /// destructive where the ask's own is not.
    #[test]
    fn allow_repo_judges_a_rule_that_reads_other_than_its_command() {
        let rt = hooks(one_waiting("bash: rm -rf target"));
        assert_eq!(label(&rt, "allow-one").as_deref(), Some(say::ALLOW_ONCE));
        assert!(!keyed(&rt, "danger-one"), "the ask's own text is not judged destructive");
        assert!(rt.find("allow-repo-one").is_none());
    }
}
