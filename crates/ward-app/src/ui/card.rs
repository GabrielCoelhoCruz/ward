//! The answer card: the oldest ask the rail can answer, in a panel that takes the keyboard, so
//! an ask can be read and answered with Tab, Return and Escape (and VoiceOver) from the tray's
//! "Answer oldest request" or its shortcut. The rail keeps what the card answers
//! ([`Rail::answering`]) and every rule a click follows; the card is a snapshot of it
//! ([`Card`]) that the composer overlay draws live, and the rail itself draws in a headless
//! preview. Each press comes back as a [`CardPress`] through the same calls the pointer uses.

use super::*;

/// The card the rail has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answering {
    /// The ask it answers; `None` when none waited when it opened.
    request: Option<String>,
    /// Its reason (or typed answer) box is open.
    typing: bool,
    /// An answer to it went out from the card: once the ask leaves, the card steps to the next.
    answered: bool,
}

/// What the card shows, built by [`Rail::card`].
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// The ask; `None` for the card that says nothing waits.
    pub request: Option<String>,
    pub title: String,
    pub meta: String,
    /// The request, whole: a command as the row's inset shows it, or the question.
    pub text: String,
    /// A question, read as prose rather than a command.
    pub prose: bool,
    pub destructive: bool,
    /// The file change, shown whole, as the row's unfolded ask shows it.
    pub change: Option<Change>,
    /// A file change that may still come.
    pub loading: bool,
    pub buttons: Vec<CardButton>,
    /// The box open under the buttons, and what Return sends from it.
    pub typing: Option<DraftTarget>,
    /// What an armed Always saves.
    pub note: Option<String>,
    /// Why the last send failed.
    pub failed: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardButton {
    pub key: String,
    pub label: String,
    pub press: CardPress,
    /// Armed: the next press commits.
    pub armed: bool,
    /// An answer is on its way; the press does nothing.
    pub dim: bool,
    pub help: Option<String>,
}

/// A press on the card, which the rail turns into the pointer's own call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardPress {
    Allow,
    Always,
    Deny,
    Choose(String),
    /// Opens the box for a deny reason or a typed answer.
    Type,
    /// Return in the box, with its text.
    Send(String),
    /// Opens the session (a question with more options than the card shows).
    Open,
    Close,
}

/// Shows the card in the composer overlay and gives it the keyboard, or hides it.
pub type CardLink = Arc<dyn Fn(Option<Card>) + Send + Sync>;
/// What the composer's card hands back to the rail.
pub type CardPresser = Arc<dyn Fn(CardPress) + Send + Sync>;

/// The card's first Tab stop, which VoiceOver reads as the ask.
pub const CARD_HEAD: &str = "card-head";

impl Rail {
    /// The tray's "Answer oldest request" and its shortcut: opens the card on the oldest live ask
    /// the rail can answer, or closes the card that is open. A text box open under a row closes,
    /// so one box at a time takes the keys. The card shows the ask whole, so its Allow needs no
    /// Review first; a file change still arms only once its diff shows ([`Rail::allow_gate`]).
    pub fn answer_oldest(&mut self) {
        if self.answering.take().is_some() {
            return;
        }
        self.close_draft();
        let request = self.open_asks().first().cloned();
        self.answer_on_card(request);
    }

    /// The asks the card can take, oldest first: each row's top ask that the rail can answer and
    /// that has no answer on its way.
    fn open_asks(&self) -> Vec<String> {
        let mut asks: Vec<&Ask> = self
            .board
            .rows(self.now)
            .into_iter()
            .filter_map(|s| {
                let reply = self.answerable(&s.key)?;
                (!self.sending(reply)).then(|| s.top_ask()).flatten()
            })
            .collect();
        asks.sort_by_key(|a| a.since);
        asks.into_iter().map(|a| a.id.clone()).collect()
    }

    /// Opens the card on `request`, shown whole.
    fn answer_on_card(&mut self, request: Option<String>) {
        if let Some(request) = &request {
            self.unfolded.insert(request.clone());
        }
        self.answering = Some(Answering { request, typing: false, answered: false });
    }

    pub fn close_card(&mut self) {
        self.answering = None;
    }

    /// The row whose ask the card answers.
    fn card_row(&self) -> Option<&Session> {
        let request = self.answering.as_ref()?.request.as_ref()?;
        self.board.rows(self.now).into_iter().find(|s| s.top_ask().is_some_and(|a| a.id == *request))
    }

    /// The open card as it shows now.
    pub fn card(&self) -> Option<Card> {
        let answering = self.answering.as_ref()?;
        let Some(s) = self.card_row() else {
            return Some(Card {
                request: None,
                title: "Nothing to answer".into(),
                meta: String::new(),
                text: "No request waits for an answer the rail can send.".into(),
                prose: true,
                destructive: false,
                change: None,
                loading: false,
                buttons: Vec::new(),
                typing: None,
                note: None,
                failed: None,
            });
        };
        let ask = s.top_ask()?;
        let reply = self.answerable(&s.key)?;
        let step = self.replies.get(reply.request());
        let sending = matches!(step, Some(ReplyStep::Sending(_)));
        let button = |key: &str, label: &str, press: CardPress| CardButton { key: key.into(), label: label.into(), press, armed: false, dim: sending, help: None };
        let mut buttons = Vec::new();
        let mut note = None;
        let typing = match &reply.shape {
            Shape::Permission { .. } => {
                let gate = self.allow_gate(s);
                let held = self.held.get(reply.request()).filter(|_| matches!(step, Some(ReplyStep::Sending(Answer::Deny { .. }))));
                let (label, armed) = face(step, held, Answer::Allow, allow_rest(gate));
                let mut allow = CardButton { armed, ..button("card-allow", label, CardPress::Allow) };
                if gate == AllowGate::Open {
                    allow.help = Some("The rail cannot show this change whole. Answer it in the session.".into());
                }
                buttons.push(allow);
                let always = self.always(&s.key);
                if !always.is_empty() {
                    let rule = format!("Always allow {}", always.join(", "));
                    let (label, armed) = face(step, held, Answer::AllowAlways, "Always");
                    buttons.push(CardButton { armed, help: Some(rule.clone()), ..button("card-always", label, CardPress::Always) });
                    if matches!(step, Some(ReplyStep::Confirm { answer: Answer::AllowAlways, .. })) {
                        note = Some(rule);
                    }
                }
                let deny = if matches!(step, Some(ReplyStep::Sending(Answer::Deny { .. }))) { "Sending…" } else { "Deny" };
                buttons.push(button("card-deny", deny, CardPress::Deny));
                buttons.push(button("card-reason", "Deny with reason…", CardPress::Type));
                DraftTarget::Reason { to: reply.clone() }
            }
            Shape::Question { choices, custom, .. } => {
                for (n, b) in question_buttons(choices, *custom || choices.is_empty()).into_iter().enumerate() {
                    buttons.push(match b {
                        QuestionButton::Choose(c) => {
                            let label = if matches!(step, Some(ReplyStep::Sending(Answer::Choose(v))) if *v == c.value) { "Sending…".to_owned() } else { short(&c.label) };
                            let mut b = button(&format!("card-choice-{n}"), &label, CardPress::Choose(c.value.clone()));
                            b.help = (label != c.label).then(|| c.label.clone());
                            b
                        }
                        QuestionButton::More => CardButton { help: Some(format!("{} options; open the session", choices.len())), ..button("card-more", "More…", CardPress::Open) },
                        QuestionButton::Answer => {
                            let label = if matches!(step, Some(ReplyStep::Sending(Answer::Text(_)))) { "Sending…" } else { "Answer…" };
                            button("card-answer", label, CardPress::Type)
                        }
                    });
                }
                DraftTarget::Text { to: reply.clone() }
            }
        };
        let prose = ask.kind == AskKind::Input;
        let change = self.change_of(s).cloned();
        Some(Card {
            request: Some(ask.id.clone()),
            title: s.title.clone(),
            meta: {
                let more = self.open_asks().iter().filter(|a| **a != ask.id).count();
                let more = if more > 0 { format!(" · {more} more") } else { String::new() };
                format!("{} · {} · waiting {}{more}", source(s), ward_core::place_name(&s.dir), age(self.now, ask.since))
            },
            text: if prose { ask.summary.clone() } else { request_text(&ask.summary, &s.dir) },
            prose,
            destructive: ask.destructive(),
            loading: change.is_none() && ask.edits_file() && self.loading(ask),
            change,
            buttons,
            typing: answering.typing.then_some(typing),
            note,
            failed: match step {
                Some(ReplyStep::Failed(message)) => Some(message.clone()),
                _ => None,
            },
        })
    }

    /// A press on the card at `clock`, through the call a click on the row makes. Returns when
    /// an armed allow runs out, for a wake.
    pub fn press_card(&mut self, press: CardPress, clock: f64) -> Option<f64> {
        if press == CardPress::Close {
            self.close_card();
            return None;
        }
        let s = self.card_row()?;
        let (key, jump, title) = (s.key.clone(), self.board.jump(s), s.title.clone());
        let request = s.top_ask()?.id.clone();
        let until = self.press_on_card(press, &key, (jump, title), clock);
        if let Some(a) = &mut self.answering
            && matches!(self.replies.get(&request), Some(ReplyStep::Sending(_)))
        {
            a.answered = true;
        }
        until
    }

    fn press_on_card(&mut self, press: CardPress, key: &Key, (jump, title): (Jump, String), clock: f64) -> Option<f64> {
        match press {
            CardPress::Allow => return self.press_allow(key, clock, None),
            CardPress::Always => return self.press_always(key, clock, None),
            CardPress::Deny => self.press_deny(key, clock, None),
            CardPress::Choose(value) => self.press_choice(key, &value, clock, None),
            CardPress::Type => {
                if let Some(a) = &mut self.answering {
                    a.typing = true;
                }
                self.preview = TextEdit::default();
                self.preview.focused = true;
            }
            CardPress::Send(text) => {
                let out = self.card().and_then(|c| c.typing).and_then(|target| target.outgoing(&text));
                match out {
                    Some(Outgoing::Answer { to, answer: Answer::Deny { reason } }) if !self.sending(&to) => self.deny(to, reason, clock, None),
                    Some(Outgoing::Answer { to, answer }) => self.answer(to, answer),
                    _ => return None,
                }
                if let Some(a) = &mut self.answering {
                    a.typing = false;
                }
            }
            CardPress::Open => {
                (self.opener)(&jump, &title);
                self.close_card();
            }
            CardPress::Close => {}
        }
        None
    }

    /// Moves a card whose ask the card answered to the next oldest ask, and closes it when none
    /// is left; closes a card whose ask left otherwise or can no longer be answered here. Hands
    /// the card to the composer when it changed. In a preview, with no composer, the rail draws
    /// the card and focuses it. True when something changed.
    pub(super) fn sync_card(&mut self, tx: &mut Tx) -> bool {
        if let Some(a) = &self.answering
            && a.request.is_some()
            && self.card_row().is_none_or(|s| self.answerable(&s.key).is_none())
        {
            let next = if a.answered { self.open_asks().first().cloned() } else { None };
            self.answering = None;
            if next.is_some() {
                self.answer_on_card(next);
            }
        }
        let card = self.card();
        if card == self.card_shown {
            return false;
        }
        let refocus = card.as_ref().is_some_and(|c| {
            let before = self.card_shown.as_ref();
            before.is_none_or(|b| b.request != c.request) || (before.is_some_and(|b| b.typing.is_some()) && c.typing.is_none())
        });
        self.card_shown = card.clone();
        match &self.card_link {
            Some(link) => link(card),
            None if refocus => tx.focus_when_shown(CARD_HEAD, true),
            None => {}
        }
        true
    }
}

/// Where the card's presses and text go: the rail in a preview, the composer live.
pub trait CardHost: 'static {
    fn card_edit(&mut self) -> &mut TextEdit;
    fn card_press(&mut self, press: CardPress, tx: &mut Tx);
    fn card_close(&mut self);
}

impl CardHost for Rail {
    fn card_edit(&mut self) -> &mut TextEdit {
        &mut self.preview
    }
    fn card_press(&mut self, press: CardPress, tx: &mut Tx) {
        if let Some(until) = self.press_card(press, tx.clock()) {
            tx.wake_at(until);
        }
    }
    fn card_close(&mut self) {
        self.close_card();
    }
}

impl CardHost for Composer {
    fn card_edit(&mut self) -> &mut TextEdit {
        &mut self.edit
    }
    fn card_press(&mut self, press: CardPress, _: &mut Tx) {
        (self.press)(press);
    }
    fn card_close(&mut self) {
        (self.press)(CardPress::Close);
    }
}

fn card_submit<S: CardHost>(s: &mut S, tx: &mut Tx) {
    let text = s.card_edit().text.clone();
    s.card_press(CardPress::Send(text), tx);
}

/// The card, as wide as the open panel. Tab moves through the ask and its buttons and stays in
/// the card; Return presses; Escape closes it.
pub(super) fn card_view<S: CardHost>(p: Palette, k: &Kit, card: &Card, edit: &TextEdit) -> El {
    let kind = match (&card.request, card.prose) {
        (None, _) => "",
        (Some(_), true) => "Question",
        (Some(_), false) => "Permission",
    };
    let danger = if card.destructive { " Destructive command." } else { "" };
    let announce = if kind.is_empty() { format!("{}. {}", card.title, card.text) } else { format!("{kind}: {}.{danger} {}", card.title, card.text) };
    let mut head = tab_stop(col())
        .key(CARD_HEAD)
        .w_full()
        .gap(2.0)
        .radius(4.0)
        .focusable(true)
        .autofocus()
        .role("group")
        .label(announce)
        .child(text(card.title.clone()).font(HEAD).color(p.ink).max_lines(2).w_full());
    if !card.meta.is_empty() {
        head = head.child(text(card.meta.clone()).font(META).color(p.muted).truncate().w_full());
    }

    let request = if card.prose {
        text(card.text.clone()).key("card-text").font(PROSE).color(p.ink).w_full().pl(10.0).border_sides([0.0, 0.0, 0.0, 1.0], p.line)
    } else {
        let t = text(card.text.clone()).key("card-text").font(CODE).color(p.ink).w_full().wrap_anywhere().no_wrap_ranges(whole_tokens(&card.text, code_fits)).px(8.0).py(5.0).radius(4.0).fill(p.raised);
        if card.destructive { t.border(1.0, p.danger.alpha(0.6)) } else { t }
    };
    let mut body = col().w_full().gap(8.0).child(request);
    if let Some(change) = &card.change {
        body = body.child(diff_view(p, "card", change));
    } else if card.loading {
        body = body.child(text("Loading the change…").key("card-loading").font(SMALL).color(p.muted));
    }

    let mut buttons = row().key("card-buttons").w_full().flex_wrap().gap(6.0).center_y();
    for b in &card.buttons {
        let variant = if b.armed { ButtonVariant::Submit } else { ButtonVariant::Neutral };
        let press = b.press.clone();
        let mut button = tab_stop(Button::new(b.label.clone()).variant(variant).control_size(ControlSize::Small).build(k))
            .key(b.key.clone())
            .label(b.label.clone())
            // Return presses the focused button as Space does; the card has no default button,
            // so Return on its head presses nothing.
            .press_on_return()
            .on_press_tx(move |s: &mut S, tx: &mut Tx| s.card_press(press.clone(), tx));
        if let Some(help) = &b.help {
            button = button.help(help.clone());
        }
        if b.dim {
            button = button.opacity(0.55);
        }
        buttons = buttons.child(button);
    }

    let mut content = col()
        .w_full()
        .px(16.0)
        .py(16.0)
        .gap(10.0)
        .child(head)
        .child(col().key("card-scroll").w_full().max_h(380.0).scroll(ScrollSpec::default()).scroll_edge_fade(14.0).child(body));
    if !card.buttons.is_empty() {
        content = content.child(buttons);
    }
    if let Some(target) = &card.typing {
        content = content.child(draft_input(p, k, target, edit, S::card_edit, card_submit::<S>, S::card_close));
    }
    if let Some(note) = &card.note {
        content = content.child(text(note.clone()).key("card-note").font(META).color(p.muted).truncate().help(note.clone()).w_full());
    }
    if let Some(message) = &card.failed {
        content = content.child(text(message.clone()).key("card-error").font(CODE).color(p.danger).max_lines(3).w_full());
    }
    content = content.child(text("Tab moves · Return presses · Esc closes").key("card-keys").font(SMALL).color(p.faint).a11y_hidden());

    shell(p.surface, p.edge, &format!("card-{}", card.request.as_deref().unwrap_or("none")), 10.0, content)
        .w(PANEL_W)
        .hit()
        .role("dialog")
        .label(format!("Answer {}", card.title))
        .modal(false, |s: &mut S| s.card_close())
}

/// Keeps `e` a Tab stop with macOS Keyboard navigation off (the default). There Tab visits only
/// text fields, lists and controls that take their own keys, so it would skip the card's head
/// and buttons; a key handler that takes no key makes each one such a control. The composer is
/// an overlay, which does not get the app's `tab_visits_controls`.
fn tab_stop(e: El) -> El {
    e.on_key_any(|_, _| false)
}

/// `card` on the screen edge, where the open panel sits.
pub(super) fn card_on_edge(card: El, left: bool) -> El {
    let root = row().key("card-root").w_full().h_full().center_y();
    if left { root.pl(EDGE_GAP).child(card).child(el().grow(1.0)) } else { root.pr(EDGE_GAP).child(el().grow(1.0)).child(card) }
}

#[cfg(test)]
mod tests {
    //! Card failure modes: it opens on a newer ask, or one the rail cannot send; Return sends an
    //! Allow at once, or a destructive one in one press with one-click on; a file change arms
    //! before its diff shows; Always shows where the row hides it; a deny reason is lost or sent
    //! empty; Escape sends something or leaves the keys taken; the card outlives its ask; two
    //! boxes take the keys at once; Tab leaves the card, or skips its buttons with macOS Keyboard
    //! navigation off; a stale blur closes a new card.

    use std::cell::RefCell;

    use ward_core::{Jump, Key, Tool};
    use rune::{Env, Key as K, KeyEvent, Mods, Runtime};

    use super::*;
    use crate::demo;

    thread_local! {
        static SENT: RefCell<Vec<Outgoing>> = const { RefCell::new(Vec::new()) };
        static OPENED: RefCell<Vec<Jump>> = const { RefCell::new(Vec::new()) };
        static CARDS: RefCell<Vec<Option<Option<String>>>> = const { RefCell::new(Vec::new()) };
        static BOXES: RefCell<Vec<Option<Open>>> = const { RefCell::new(Vec::new()) };
        static PRESSES: RefCell<Vec<CardPress>> = const { RefCell::new(Vec::new()) };
    }

    fn sent() -> Vec<Outgoing> {
        SENT.with(|s| s.borrow().clone())
    }

    /// The rail as a headless preview runs it: it draws the card and takes the keys itself.
    fn rail(mut r: Rail) -> Runtime<Rail> {
        SENT.with(|s| s.borrow_mut().clear());
        OPENED.with(|o| o.borrow_mut().clear());
        r.opener = |j, _| OPENED.with(|o| o.borrow_mut().push(j.clone()));
        r.replier = Arc::new(|out| SENT.with(|s| s.borrow_mut().push(out.clone())));
        r.open = false;
        let mut rt = Runtime::new(r, view, SIZE, Env { system_dark: true, scale: 2.0 });
        rt.poll = Some(poll);
        rt.frame(0.0);
        settle(&mut rt);
        rt
    }

    /// The rail as it runs live: the card goes to the composer.
    fn linked(mut r: Rail) -> Runtime<Rail> {
        r.card_link = Some(Arc::new(|card: Option<Card>| CARDS.with(|c| c.borrow_mut().push(card.map(|c| c.request)))));
        r.composer = Some(Arc::new(|open| BOXES.with(|b| b.borrow_mut().push(open))));
        rail(r)
    }

    fn settle<S: 'static>(rt: &mut Runtime<S>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn open_card(rt: &mut Runtime<Rail>) {
        rt.update(|r, _| r.answer_oldest());
        settle(rt);
    }

    fn key<S: 'static>(rt: &mut Runtime<S>, key: K) {
        rt.key(KeyEvent { key, mods: Mods::default() });
        settle(rt);
    }

    fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
        rt.key(KeyEvent { key: K::Tab, mods: Mods { shift: true, ..Mods::default() } });
        settle(rt);
    }

    fn type_text<S: 'static>(rt: &mut Runtime<S>, typed: &str) {
        for c in typed.chars() {
            rt.key(KeyEvent { key: K::Text(c.to_string()), mods: Mods::default() });
        }
        settle(rt);
    }

    fn focus<S: 'static>(rt: &Runtime<S>) -> Option<String> {
        rt.presented_focus_key().map(str::to_owned)
    }

    fn label<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label)
    }

    /// Tabs from the card's head to the button keyed `to`, and presses Return on it.
    fn tab_to<S: 'static>(rt: &mut Runtime<S>, to: &str) {
        for _ in 0..8 {
            if focus(rt).as_deref() == Some(to) {
                return;
            }
            key(rt, K::Tab);
        }
        panic!("Tab never reached {to}; focus is on {:?}", focus(rt));
    }

    fn enter_on<S: 'static>(rt: &mut Runtime<S>, to: &str) {
        tab_to(rt, to);
        key(rt, K::Enter);
    }

    fn oc(id: &str) -> Key {
        Key::new(Tool::OpenCode, id)
    }

    fn allow(session: &str) -> Outgoing {
        Outgoing::Answer { to: Reply::opencode_permission(session, format!("{session}-a"), vec![]), answer: Answer::Allow }
    }

    /// The stakes board with only the destructive rm1 waiting.
    fn rm1_only() -> Rail {
        let mut r = demo::stakes_rail();
        r.board.remove(&oc("oc1"));
        r
    }

    #[test]
    fn the_card_opens_on_the_oldest_answerable_ask_and_says_what_it_is() {
        // oc1 (`cargo test`, 40 s) waits longer than rm1 (20 s).
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        assert_eq!(rt.state.card().and_then(|c| c.request).as_deref(), Some("oc1-a"));
        assert_eq!(focus(&rt).as_deref(), Some(CARD_HEAD), "the card takes focus on its head");
        let head = label(&rt, CARD_HEAD).unwrap();
        assert!(head.starts_with("Permission: Verify the reconnect path."), "{head}");
        assert!(head.contains("$ cargo test -p ward-core"), "{head}");

        // An ask already on its way is skipped; a stale one cannot be answered from here.
        let mut r = demo::stakes_rail();
        r.replies.insert("oc1-a".into(), ReplyStep::Sending(Answer::Allow));
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().and_then(|c| c.request).as_deref(), Some("rm1-a"));
        let head = label(&rt, CARD_HEAD).unwrap();
        assert!(head.contains("Destructive command."), "{head}");
    }

    #[test]
    fn with_nothing_to_answer_the_card_says_so() {
        let mut r = demo::stakes_rail();
        r.board.remove(&oc("oc1"));
        r.board.remove(&oc("rm1"));
        let mut rt = rail(r);
        open_card(&mut rt);
        let card = rt.state.card().expect("a card opens");
        assert_eq!(card.request, None);
        assert!(card.buttons.is_empty());
        assert!(label(&rt, CARD_HEAD).unwrap().contains("No request waits"));
        key(&mut rt, K::Escape);
        assert!(rt.state.card().is_none());
    }

    #[test]
    fn allow_takes_two_returns_and_then_ignores_presses() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty(), "one Return arms, it sends nothing");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some("Confirm?"));
        key(&mut rt, K::Enter);
        assert_eq!(sent(), [allow("oc1")]);
        assert_eq!(label(&rt, "card-allow").as_deref(), Some("Sending…"));
        key(&mut rt, K::Enter);
        assert_eq!(sent().len(), 1, "an answer on its way ignores presses");
    }

    #[test]
    fn the_card_closes_when_its_last_ask_is_answered_and_its_glyph_dissolves_on_the_row() {
        let mut r = demo::stakes_rail();
        r.board.remove(&oc("rm1"));
        let mut rt = linked(r);
        open_card(&mut rt);
        for _ in 0..2 {
            from_composer(&mut rt, CardPress::Allow);
        }
        assert_eq!(sent(), [allow("oc1")]);
        rt.update(|r, _| r.board.get_mut(&oc("oc1")).unwrap().asks.clear());
        settle(&mut rt);
        assert!(rt.state.card().is_none());
        assert_eq!(CARDS.with(|c| c.borrow().last().cloned()), Some(None), "the composer hides, which gives the keys back");
        assert!(rt.state.dissolves.iter().any(|d| d.session == "oc1"));
    }

    /// The ask `id` leaves its row, as when its tool reports the answer.
    fn answered(rt: &mut Runtime<Rail>, id: &str) {
        let key = oc(id);
        rt.update(move |r, _| r.board.get_mut(&key).unwrap().asks.clear());
        settle(rt);
    }

    #[test]
    fn after_an_answer_the_card_steps_to_the_next_oldest_ask_until_none_is_left() {
        // oc1 (40 s) then rm1 (20 s).
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        let card = rt.state.card().unwrap();
        assert_eq!(card.request.as_deref(), Some("oc1-a"));
        assert!(card.meta.ends_with("· 1 more"), "{}", card.meta);
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Enter);
        assert_eq!(sent(), [allow("oc1")]);
        answered(&mut rt, "oc1");

        let card = rt.state.card().expect("the card stays open on the next ask");
        assert_eq!(card.request.as_deref(), Some("rm1-a"));
        assert!(!card.meta.contains("more"), "{}", card.meta);
        assert_eq!(focus(&rt).as_deref(), Some(CARD_HEAD), "focus starts on the new ask, not on a button");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some("Allow once"), "the next ask is not armed");
        key(&mut rt, K::Enter);
        assert_eq!(sent().len(), 1, "Return on the head sends nothing");
        enter_on(&mut rt, "card-allow");
        assert_eq!(sent().len(), 1, "its own first press only arms");
        key(&mut rt, K::Enter);
        assert_eq!(sent(), [allow("oc1"), allow("rm1")]);
        answered(&mut rt, "rm1");
        assert!(rt.state.card().is_none(), "nothing left: the card closes");
    }

    #[test]
    fn the_last_step_hides_the_composer_and_gives_the_keys_back() {
        CARDS.with(|c| c.borrow_mut().clear());
        let mut rt = linked(demo::stakes_rail());
        open_card(&mut rt);
        from_composer(&mut rt, CardPress::Deny);
        answered(&mut rt, "oc1");
        let mut shown = CARDS.with(|c| c.borrow().clone());
        shown.dedup();
        assert_eq!(shown, [Some(Some("oc1-a".into())), Some(Some("rm1-a".into()))], "the composer steps, still shown");
        from_composer(&mut rt, CardPress::Deny);
        answered(&mut rt, "rm1");
        assert_eq!(CARDS.with(|c| c.borrow().last().cloned()), Some(None));
        assert_eq!(sent().len(), 2);
    }

    #[test]
    fn escape_mid_run_closes_the_card_and_sends_nothing_more() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        enter_on(&mut rt, "card-deny");
        answered(&mut rt, "oc1");
        assert_eq!(rt.state.card().and_then(|c| c.request).as_deref(), Some("rm1-a"));
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Escape);
        assert!(rt.state.card().is_none());
        assert_eq!(sent().len(), 1);
    }

    #[test]
    fn an_ask_that_leaves_without_an_answer_from_the_card_closes_it() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        answered(&mut rt, "oc1");
        assert!(rt.state.card().is_none(), "answered elsewhere: the run ends rather than move on unasked");
    }

    #[test]
    fn a_click_in_another_app_closes_a_card_that_stepped_to_its_next_ask() {
        let (mut rt, card) = composer_card();
        rt.window_focus(true);
        let next = Card { request: Some("rm1-a".into()), ..card };
        rt.update(move |c, tx| c.set_card(Some(next), tx));
        settle(&mut rt);
        rt.window_focus(false);
        settle(&mut rt);
        assert_eq!(PRESSES.with(|q| q.borrow().clone()), [CardPress::Close]);
    }

    #[test]
    fn a_destructive_command_needs_allow_then_confirm_even_with_one_click_on() {
        for one_click in [false, true] {
            let mut r = rm1_only();
            r.one_click = one_click;
            let mut rt = rail(r);
            open_card(&mut rt);
            enter_on(&mut rt, "card-allow");
            assert!(sent().is_empty(), "one_click={one_click}: the first Return arms");
            assert_eq!(label(&rt, "card-allow").as_deref(), Some("Confirm?"));
            key(&mut rt, K::Enter);
            assert_eq!(sent(), [allow("rm1")]);
        }
    }

    #[test]
    fn one_click_sends_a_routine_allow_on_the_first_return() {
        let mut r = demo::stakes_rail();
        r.one_click = true;
        let mut rt = rail(r);
        open_card(&mut rt);
        enter_on(&mut rt, "card-allow");
        assert_eq!(sent(), [allow("oc1")]);
    }

    #[test]
    fn always_shows_on_the_card_only_where_the_row_shows_it() {
        let mut r = demo::always_rail();
        r.board.remove(&oc("lg1"));
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("oc1-a"));
        assert!(rt.find("card-always").is_some(), "routine oc1 offers Always");
        assert!(rt.find("always-oc1").is_none() || rt.state.open, "the panel stays closed under the card");
        key(&mut rt, K::Escape);

        let mut r = demo::always_rail();
        r.board.remove(&oc("oc1"));
        r.board.remove(&oc("lg1"));
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("rm1-a"));
        assert!(rt.find("card-always").is_none(), "a destructive command offers no Always");
    }

    #[test]
    fn a_file_change_arms_only_once_its_diff_shows() {
        // edits_rail: ce-none (9 s, no diff: opens the session), ce-ok (6 s, diff), oe1 (4 s,
        // OpenCode diff never arrives).
        let mut r = demo::edits_rail();
        r.unfolded.clear();
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("ce-none-a"));
        assert_eq!(label(&rt, "card-allow").as_deref(), Some("Open session"));
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty());
        assert_eq!(OPENED.with(|o| o.borrow().len()), 1, "Allow on a change the rail cannot show opens the session");

        let mut r = demo::edits_rail();
        r.unfolded.clear();
        r.board.remove(&Key::new(Tool::Claude, "ce-none"));
        r.one_click = true;
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("ce-ok-a"));
        assert!(rt.find("diff-card").is_some(), "the card shows the diff");
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty(), "a file edit arms first, one-click or not");
        key(&mut rt, K::Enter);
        assert_eq!(sent().len(), 1);

        let mut r = demo::edits_rail();
        for id in ["ce-none", "ce-ok"] {
            r.board.remove(&Key::new(Tool::Claude, id));
        }
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("oe1-a"));
        assert!(rt.find("card-loading").is_some());
        assert_eq!(label(&rt, "card-allow").as_deref(), Some("Review"));
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Enter);
        assert!(sent().is_empty(), "no Allow before the diff arrives");
    }

    #[test]
    fn deny_with_a_reason_sends_the_typed_reason_and_an_empty_one_sends_nothing() {
        let mut rt = rail(rm1_only());
        open_card(&mut rt);
        enter_on(&mut rt, "card-reason");
        key(&mut rt, K::Enter);
        assert!(sent().is_empty(), "Return in an empty box sends nothing");
        type_text(&mut rt, "use cargo clean");
        key(&mut rt, K::Enter);
        let to = Reply::opencode_permission("rm1", "rm1-a", vec![]);
        assert_eq!(sent(), [Outgoing::Answer { to, answer: Answer::Deny { reason: Some("use cargo clean".into()) } }]);
        assert!(rt.state.card().is_some_and(|c| c.typing.is_none()), "the box closes");
    }

    #[test]
    fn deny_sends_on_one_return() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        enter_on(&mut rt, "card-deny");
        let to = Reply::opencode_permission("oc1", "oc1-a", vec![]);
        assert_eq!(sent(), [Outgoing::Answer { to, answer: Answer::Deny { reason: None } }]);
    }

    #[test]
    fn a_question_is_answered_by_its_option() {
        let mut r = demo::control_rail();
        r.board.remove(&oc("oc1"));
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("oc4-a"));
        assert!(label(&rt, CARD_HEAD).unwrap().starts_with("Question:"));
        enter_on(&mut rt, "card-choice-1");
        assert!(matches!(sent().as_slice(), [Outgoing::Answer { answer: Answer::Choose(v), .. }] if v == "right"), "{:?}", sent());
    }

    #[test]
    fn escape_closes_the_card_sends_nothing_and_hides_the_composer() {
        let mut rt = linked(demo::stakes_rail());
        open_card(&mut rt);
        assert_eq!(CARDS.with(|c| c.borrow().clone()), [Some(Some("oc1-a".into()))], "the composer shows the card");
        from_composer(&mut rt, CardPress::Allow);
        from_composer(&mut rt, CardPress::Close);
        assert!(sent().is_empty());
        assert!(rt.state.card().is_none());
        assert_eq!(CARDS.with(|c| c.borrow().last().cloned()), Some(None));
        assert!(!rt.state.replies.values().any(|s| matches!(s, ReplyStep::Confirm { .. })) || rt.state.card().is_none());

        // In a preview the rail takes the keys: Escape on a button, and in the reason box.
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Escape);
        assert!(sent().is_empty() && rt.state.card().is_none());
        open_card(&mut rt);
        enter_on(&mut rt, "card-reason");
        type_text(&mut rt, "no");
        key(&mut rt, K::Escape);
        assert!(sent().is_empty() && rt.state.card().is_none());
    }

    /// A press on the card in the composer, as `main` hands it to the rail.
    fn from_composer(rt: &mut Runtime<Rail>, press: CardPress) {
        rt.update(move |r, tx| r.card_press(press, tx));
        settle(rt);
    }

    #[test]
    fn tab_stays_in_the_card_in_order() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        let mut order = vec![focus(&rt).unwrap()];
        for _ in 0..4 {
            key(&mut rt, K::Tab);
            order.push(focus(&rt).unwrap());
        }
        assert_eq!(order, [CARD_HEAD, "card-allow", "card-deny", "card-reason", CARD_HEAD]);
        shift_tab(&mut rt);
        assert_eq!(focus(&rt).as_deref(), Some("card-reason"));
    }

    #[test]
    fn the_shortcut_toggles_the_card_and_one_box_takes_the_keys_at_a_time() {
        let mut rt = linked(demo::stakes_rail());
        rt.update(|r, _| {
            r.open = true;
            r.open_draft(DraftTarget::Prompt { to: PromptTo::OpenCode { session: "oc3".into() } });
        });
        settle(&mut rt);
        open_card(&mut rt);
        assert!(rt.state.draft.is_none(), "the card closes the row's text box");
        assert_eq!(BOXES.with(|b| b.borrow().last().cloned()), Some(None));
        rt.update(|r, _| r.open_draft(DraftTarget::Prompt { to: PromptTo::OpenCode { session: "oc3".into() } }));
        settle(&mut rt);
        assert!(rt.state.card().is_none(), "a row's text box closes the card");
        open_card(&mut rt);
        assert!(rt.state.card().is_some());
        open_card(&mut rt);
        assert!(rt.state.card().is_none(), "the shortcut again closes it");
        assert_eq!(CARDS.with(|c| c.borrow().last().cloned()), Some(None));
    }

    fn composer_card() -> (Runtime<Composer>, Card) {
        let mut r = demo::stakes_rail();
        r.answer_oldest();
        let card = r.card().unwrap();
        let press: CardPresser = Arc::new(|p| PRESSES.with(|q| q.borrow_mut().push(p)));
        let mut c = Composer::new(Arc::new(|_: &DraftTarget, _| {}));
        c.press = press;
        let mut rt = Runtime::new(c, composer_view, SIZE, Env { system_dark: true, scale: 2.0 });
        let shown = card.clone();
        rt.update(move |c, tx| c.set_card(Some(shown), tx));
        settle(&mut rt);
        (rt, card)
    }

    #[test]
    fn the_composer_draws_the_card_and_hands_each_press_to_the_rail() {
        let (mut rt, card) = composer_card();
        assert_eq!(focus(&rt).as_deref(), Some(CARD_HEAD));
        enter_on(&mut rt, "card-allow");
        enter_on(&mut rt, "card-reason");
        let typing = Card { typing: Some(DraftTarget::Reason { to: Reply::opencode_permission("oc1", "oc1-a", vec![]) }), ..card };
        rt.update(move |c, tx| c.set_card(Some(typing), tx));
        settle(&mut rt);
        type_text(&mut rt, "why");
        key(&mut rt, K::Enter);
        key(&mut rt, K::Escape);
        assert_eq!(PRESSES.with(|q| q.borrow().clone()), [CardPress::Allow, CardPress::Type, CardPress::Send("why".into()), CardPress::Close]);
    }

    #[test]
    fn a_click_in_another_app_closes_the_card_but_a_stale_blur_does_not() {
        let (mut rt, _) = composer_card();
        rt.window_focus(false);
        settle(&mut rt);
        assert!(PRESSES.with(|q| q.borrow().is_empty()), "a blur before the card had the keys is not a click away");
        rt.window_focus(true);
        rt.window_focus(false);
        settle(&mut rt);
        assert_eq!(PRESSES.with(|q| q.borrow().clone()), [CardPress::Close]);
    }

    #[test]
    fn tab_reaches_the_buttons_with_keyboard_navigation_off() {
        // macOS ships with Keyboard navigation off, where Tab skips buttons. The card is
        // answered from the keyboard, so its Tab stops stay Tab stops there, live in the
        // composer and in a preview.
        let (mut rt, _) = composer_card();
        rt.set_full_keyboard_access(false);
        let mut order = vec![focus(&rt).unwrap()];
        for _ in 0..4 {
            key(&mut rt, K::Tab);
            order.push(focus(&rt).unwrap());
        }
        assert_eq!(order, [CARD_HEAD, "card-allow", "card-deny", "card-reason", CARD_HEAD]);
        enter_on(&mut rt, "card-allow");
        assert_eq!(PRESSES.with(|q| q.borrow().clone()), [CardPress::Allow], "Return presses the focused button");

        let mut rt = rail(demo::stakes_rail());
        rt.set_full_keyboard_access(false);
        open_card(&mut rt);
        key(&mut rt, K::Tab);
        assert_eq!(focus(&rt).as_deref(), Some("card-allow"));
    }
}
