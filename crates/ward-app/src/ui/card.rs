//! The answer card: the oldest ask the rail can answer, in a panel that takes the keyboard, so
//! an ask can be read and answered with Tab, Return and Escape (and VoiceOver) from the tray's
//! "Answer oldest request" or its shortcut. The rail keeps what the card answers
//! ([`Rail::answering`]) and every rule a click follows; the card is a snapshot of it
//! ([`Card`]) that the composer overlay draws live, and the rail itself draws in a headless
//! preview. Each press comes back as a [`CardAction`], named by the request its card showed,
//! through the same calls the pointer uses.

use super::*;

/// The card the rail has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answering {
    /// The ask it answers; `None` when none waited when it opened.
    pub(super) request: Option<String>,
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
    /// `Destructive · rm -r` over a destructive command; `None` for any other ask.
    pub destructive: Option<String>,
    /// The file change, shown whole, as the row's unfolded ask shows it.
    pub change: Option<Change>,
    /// A file change that may still come.
    pub loading: bool,
    /// For a destructive command or a file change whose ask has not all shown
    /// ([`Rail::seen_whole`]), how much of it has shown in the card's view. While it is taller than the view, the card
    /// shows Allow as Review, which moves the view to what has not shown, and hides Always.
    pub seen: Option<Seen>,
    pub buttons: Vec<CardButton>,
    /// The box open under the buttons, and what Return sends from it.
    pub typing: Option<DraftTarget>,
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
    AllowRepo,
    Deny,
    Choose(String),
    /// Opens the box for a deny reason or a typed answer.
    Type,
    /// Return in the box, with its text.
    Send(String),
    /// Opens the session (a question with more options than the card shows).
    Open,
    Close,
    /// Allow while part of the ask has not shown: the card moves its view to show the body from
    /// `from`, the first point that has not shown. It never reaches the rail.
    Review { from: u32 },
    /// Not a press: the card's view showed its body, whose content is `body` ([`Rail::body`]),
    /// from `top` to `bottom` points of `height`.
    Showed { top: u32, bottom: u32, height: u32, body: u64 },
}

/// A press on the card, with the request the card showed when it was taken (`None` on the card
/// that says nothing waits). The rail drops one whose request is no longer the card's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardAction {
    pub request: Option<String>,
    pub press: CardPress,
}

/// Shows the card in the composer overlay and gives it the keyboard, or hides it.
pub type CardLink = Arc<dyn Fn(Option<Card>) + Send + Sync>;
/// What the composer's card hands back to the rail.
pub type CardPresser = Arc<dyn Fn(CardAction) + Send + Sync>;

/// The card's scroll view, which shows the ask and its change.
const CARD_SCROLL: &str = "card-scroll";

/// The card's first Tab stop, which VoiceOver reads as the ask.
pub const CARD_HEAD: &str = "card-head";

impl Rail {
    /// The tray's "Answer oldest request" and its shortcut: opens the card on the oldest live ask
    /// the rail can answer, or closes the card that is open. A text box open under a row closes,
    /// so one box at a time takes the keys. On a destructive command or a file change, the card's
    /// Allow says Review until every point of the ask has shown, in the card's view or its row
    /// ([`Rail::seen_whole`]); a file change sends only once its diff shows ([`Rail::allow_gate`]).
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
        self.asking(self.answering.as_ref()?.request.as_ref()?)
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
                destructive: None,
                change: None,
                loading: false,
                seen: None,
                buttons: Vec::new(),
                typing: None,
                failed: None,
            });
        };
        let ask = s.top_ask()?;
        let reply = self.answerable(&s.key)?;
        let verdict = self.judge(s);
        let step = self.replies.get(reply.request());
        let sending = matches!(step, Some(ReplyStep::Sending(_)));
        let button = |key: &str, label: &str, press: CardPress| CardButton { key: key.into(), label: label.into(), press, armed: false, dim: sending, help: None };
        let mut buttons = Vec::new();
        let mut seen = None;
        let typing = match &reply.shape {
            Shape::Permission { .. } => {
                // Nothing is allowed unseen: the card's view is 380 points tall, so the card shows
                // this Allow as Review until every point of the ask has shown.
                let body = self.body(s)?;
                seen = (verdict.watched && !self.seen_whole(&ask.id, body)).then(|| self.seen_in(Pane::Card, &ask.id, body));
                let held = self.held.get(reply.request()).filter(|_| matches!(step, Some(ReplyStep::Sending(Answer::Deny { .. }))));
                let (label, armed) = say::face(step, held, Answer::Allow, say::allow_rest(verdict.gate));
                let mut allow = CardButton { armed, ..button("card-allow", label, CardPress::Allow) };
                if verdict.gate == AllowGate::Open {
                    allow.help = Some(say::OPEN_SESSION_HELP.into());
                }
                buttons.push(allow);
                let always = self.always(&s.key, &verdict);
                if !always.is_empty() {
                    let rule = say::always_rule(always);
                    let (label, armed) = say::face(step, held, Answer::AllowAlways, say::ALWAYS);
                    buttons.push(CardButton { armed, help: Some(rule), ..button("card-always", label, CardPress::Always) });
                }
                buttons.push(button("card-deny", say::deny(step), CardPress::Deny));
                buttons.push(button("card-reason", say::DENY_REASON, CardPress::Type));
                if let Some(rule) = self.repo_rule(s, &verdict) {
                    buttons.push(CardButton { help: Some(say::allow_repo_help(&rule)), ..button("card-allow-repo", say::ALLOW_REPO, CardPress::AllowRepo) });
                }
                DraftTarget::Reason { to: reply.clone() }
            }
            Shape::Question { choices, custom, .. } => {
                for (n, b) in question_buttons(choices, *custom || choices.is_empty()).into_iter().enumerate() {
                    buttons.push(match b {
                        QuestionButton::Choose(c) => {
                            let label = if matches!(step, Some(ReplyStep::Sending(Answer::Choose(v))) if *v == c.value) { say::SENDING.to_owned() } else { short(&c.label) };
                            let mut b = button(&format!("card-choice-{n}"), &label, CardPress::Choose(c.value.clone()));
                            b.help = (label != c.label).then(|| c.label.clone());
                            b
                        }
                        QuestionButton::More => CardButton { help: Some(format!("{} options; open the session", choices.len())), ..button("card-more", say::MORE, CardPress::Open) },
                        QuestionButton::Answer => {
                            let label = if matches!(step, Some(ReplyStep::Sending(Answer::Text(_)))) { say::SENDING } else { say::ANSWER };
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
                format!("{} · {} · waiting {}{more}", source(s), self.place(s), age(self.now, ask.since))
            },
            text: if prose { ask.summary.clone() } else { request_text(&ask.summary, &s.dir) },
            prose,
            destructive: verdict.dangerous().then(|| say::destructive(&verdict.danger)),
            loading: change.is_none() && ask.edits_file() && self.loading(ask),
            change,
            seen,
            buttons,
            typing: answering.typing.then_some(typing),
            failed: match step {
                Some(ReplyStep::Failed(message)) => Some(message.clone()),
                _ => None,
            },
        })
    }

    /// A press on the card at `clock`, through the call a click on the row makes. Returns when
    /// an armed allow runs out, for a wake. A press taken on the card for another request (it
    /// reached the rail after the card stepped on) does nothing; Close closes any card, since it
    /// answers nothing and gives the keys back.
    pub fn press_card(&mut self, CardAction { request, press }: CardAction, clock: f64) -> Option<f64> {
        if press == CardPress::Close {
            self.close_card();
            return None;
        }
        self.answering.as_ref().filter(|a| a.request == request)?;
        if let CardPress::Showed { top, bottom, height, body } = press {
            self.showed(&request?, (Pane::Card, body), [top, bottom], height, clock);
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
            CardPress::AllowRepo => self.press_allow_repo(key, clock, None),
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
            CardPress::Close | CardPress::Review { .. } | CardPress::Showed { .. } => {}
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
    /// `action` taken at `clock` (the host's frame clock: a layout read's own `Tx` has none).
    fn card_press(&mut self, action: CardAction, clock: f64, tx: &mut Tx);
    fn card_close(&mut self);
}

impl CardHost for Rail {
    fn card_edit(&mut self) -> &mut TextEdit {
        &mut self.preview
    }
    fn card_press(&mut self, action: CardAction, clock: f64, tx: &mut Tx) {
        if let Some(until) = self.press_card(action, clock) {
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
    /// The rail takes the press on its own clock.
    fn card_press(&mut self, action: CardAction, _: f64, _: &mut Tx) {
        (self.press)(action);
    }
    fn card_close(&mut self) {
        let request = self.card.as_ref().and_then(|c| c.request.clone());
        (self.press)(CardAction { request, press: CardPress::Close });
    }
}

/// `press` on the card shown for `request`. Review moves the card's own view; the rest go to
/// the host.
fn card_press<S: CardHost>(s: &mut S, request: Option<String>, press: CardPress, tx: &mut Tx) {
    match press {
        CardPress::Review { from } => tx.scroll_to_y(CARD_SCROLL, (from as f32 - REVIEW_OVERLAP).max(0.0)),
        press => s.card_press(CardAction { request, press }, tx.clock(), tx),
    }
}

fn card_submit<S: CardHost>(s: &mut S, request: Option<String>, tx: &mut Tx) {
    let text = s.card_edit().text.clone();
    card_press(s, request, CardPress::Send(text), tx);
}

/// Room between the card head's focus ring and its text: sides, then top and bottom.
const HEAD_INSET: (f32, f32) = (6.0, 4.0);

/// The card, as wide as the open panel. Tab moves through the ask and its buttons and stays in
/// the card; Return presses; Escape closes it.
pub(super) fn card_view<S: CardHost>(p: Palette, k: &Kit, card: &Card, edit: &TextEdit) -> El {
    let kind = match (&card.request, card.prose) {
        (None, _) => "",
        (Some(_), true) => "Question",
        (Some(_), false) => "Permission",
    };
    let danger = if card.destructive.is_some() { " Destructive command." } else { "" };
    let announce = if kind.is_empty() { format!("{}. {}", card.title, card.text) } else { format!("{kind}: {}.{danger} {}", card.title, card.text) };
    // The head pads its text so the focus ring clears the title, and gives the padding back in
    // its margins so the title lines up with the ask.
    let mut head = tab_stop(col())
        .key(CARD_HEAD)
        .gap(2.0)
        .px(HEAD_INSET.0)
        .py(HEAD_INSET.1)
        .mx(-HEAD_INSET.0)
        .my(-HEAD_INSET.1)
        .radius(6.0)
        .focusable(true)
        .autofocus()
        .role("group")
        .label(announce)
        .child(text(card.title.clone()).font(HEAD).color(p.ink).max_lines(2).w_full());
    if !card.meta.is_empty() {
        head = head.child(text(card.meta.clone()).font(META).color(p.muted).truncate().w_full());
    }

    let request = if card.prose {
        text(card.text.clone()).key("card-text").font(PROSE).color(p.ink).wrap().w_full().pl(10.0).border_sides([0.0, 0.0, 0.0, 1.0], p.line)
    } else {
        let t = text(card.text.clone()).key("card-text").font(CODE).color(p.ink).w_full().wrap_anywhere().no_wrap_ranges(whole_tokens(&card.text, code_fits)).px(8.0).py(5.0).radius(4.0).fill(p.raised);
        if card.destructive.is_some() { t.border(1.0, p.danger.alpha(0.6)) } else { t }
    };
    let mut body = col().key("card-body").w_full().gap(8.0);
    if let Some(kinds) = &card.destructive {
        body = body.child(text(kinds.clone()).key("card-danger").font(SMALL).color(p.danger).w_full().mb(-4.0));
    }
    let mut body = body.child(request);
    if let Some(change) = &card.change {
        body = body.child(diff_view(p, "card", change));
    } else if card.loading {
        body = body.child(text("Loading the change…").key("card-loading").font(SMALL).color(p.muted));
    }
    // The ask has not all shown, and the view does not show all of it now.
    let review = card.seen.as_ref().filter(|seen| !seen.whole() && !shows_now(CARD_SCROLL, "card-body")).map(Seen::unseen_from);
    if let Some(seen) = &card.seen {
        let (request, content) = (card.request.clone(), seen.body);
        body = watch_seen::<S>(body, CARD_SCROLL, move |s, [top, bottom], height, clock, tx| {
            s.card_press(CardAction { request: request.clone(), press: CardPress::Showed { top, bottom, height, body: content } }, clock, tx);
        });
    }

    let mut buttons = row().key("card-buttons").w_full().flex_wrap().gap(6.0).center_y();
    for b in &card.buttons {
        let review_face;
        let b = match (review, b.press.clone()) {
            (Some(_), CardPress::Always | CardPress::AllowRepo) => continue,
            (Some(from), CardPress::Allow) => {
                let help = "Shows the rest of the request. Allow comes once all of it has shown.".to_owned();
                review_face = CardButton { label: say::allow_rest(AllowGate::Review).into(), press: CardPress::Review { from }, armed: false, help: Some(help), ..b.clone() };
                &review_face
            }
            _ => b,
        };
        let variant = if b.armed { ButtonVariant::Submit } else { ButtonVariant::Neutral };
        let (press, request) = (b.press.clone(), card.request.clone());
        let mut button = tab_stop(Button::new(b.label.clone()).variant(variant).control_size(ControlSize::Small).build(k))
            .key(b.key.clone())
            .label(b.label.clone())
            // Return presses the focused button as Space does; the card has no default button,
            // so Return on its head presses nothing.
            .press_on_return()
            .on_press_tx(move |s: &mut S, tx: &mut Tx| card_press(s, request.clone(), press.clone(), tx));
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
        .child(col().key(CARD_SCROLL).w_full().max_h(380.0).scroll(ScrollSpec::default()).scroll_edge_fade(14.0).child(body));
    if !card.buttons.is_empty() {
        content = content.child(buttons);
    }
    if let Some(target) = &card.typing {
        let request = card.request.clone();
        let submit = move |s: &mut S, tx: &mut Tx| card_submit(s, request.clone(), tx);
        content = content.child(draft_input(p, k, (target, None), edit, S::card_edit, submit, S::card_close));
    }
    if let Some(message) = &card.failed {
        content = content.child(send_failure(p, ("card-failure".into(), "card-error".into()), say::ANSWER_NOT_SENT, message, 3));
    }
    // A card with nothing to move to or press says only how to close it.
    let keys = if card.buttons.is_empty() && card.typing.is_none() { say::CARD_KEYS_CLOSE } else { say::CARD_KEYS };
    content = content.child(text(keys).key("card-keys").font(SMALL).color(p.faint).a11y_hidden());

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

/// `card` where the open panel sits: on the screen edge, or under the menu bar in the HUD.
pub(super) fn card_on_edge(card: El, left: bool, layout: LayoutMode) -> El {
    let root = row().key("card-root").w_full().h_full();
    let root = if layout == LayoutMode::Hud { root.items_start().pt(HUD_TOP) } else { root.center_y() };
    if left { root.pl(EDGE_GAP).child(card).child(el().grow(1.0)) } else { root.pr(EDGE_GAP).child(el().grow(1.0)).child(card) }
}

#[cfg(test)]
mod tests {
    //! Card failure modes: it opens on a newer ask, or one the rail cannot send; Return arms a
    //! command that destroys nothing, or sends a destructive one in one press; a file change sends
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
        static PRESSES: RefCell<Vec<CardAction>> = const { RefCell::new(Vec::new()) };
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

    fn shown_text<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text)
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
    fn a_card_with_buttons_says_how_the_keys_move_through_them() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        assert_eq!(shown_text(&rt, "card-keys").as_deref(), Some("Tab moves · Return presses · Esc closes"));
    }

    #[test]
    fn the_card_names_a_destructive_commands_kind_over_it() {
        let mut rt = rail(rm1_only());
        open_card(&mut rt);
        assert_eq!(shown_text(&rt, "card-danger").as_deref(), Some("Destructive · rm -r, git reset --hard"));
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        assert!(rt.find("card-danger").is_none(), "cargo test has no such label");
    }

    /// A question longer than the card wraps inside it, as the row's does, so it reads whole.
    #[test]
    fn a_long_question_wraps_inside_the_card() {
        let mut r = demo::control_rail();
        r.board.remove(&oc("oc1"));
        let mut rt = rail(r);
        open_card(&mut rt);
        assert!(rt.state.card().is_some_and(|c| c.prose), "the card shows a question");
        let rect = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect).unwrap_or_else(|| panic!("{key}"));
        let ([tx, _, tw, th], [cx, _, cw, _]) = (rect("card-text"), rect(CARD_HEAD));
        assert!(tx + tw <= cx + cw + 0.5, "the question ends inside the card: {tx}+{tw} past {cx}+{cw}");
        assert!(th > 17.0 * 1.5, "and takes a second line: {th}");
    }

    /// The focus ring on the card's head clears its title: the head pads its text, and the title
    /// still lines up with the ask under it.
    #[test]
    fn the_focus_ring_on_the_head_clears_the_title() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        let title = rt.state.card().expect("a card").title;
        let els = rt.elements();
        let head = els.iter().find(|e| e.key.as_deref() == Some(CARD_HEAD)).expect("head");
        let text = els.iter().find(|e| e.path.starts_with(&head.path) && e.text.as_deref() == Some(title.as_str())).expect("title");
        let ask = els.iter().find(|e| e.key.as_deref() == Some("card-text")).expect("ask");
        assert!(text.rect[0] - head.rect[0] >= 4.0 && text.rect[1] - head.rect[1] >= 3.0, "title {:?} in head {:?}", text.rect, head.rect);
        assert!((text.rect[0] - ask.rect[0]).abs() < 0.5, "the title lines up with the ask: {} vs {}", text.rect[0], ask.rect[0]);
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
        assert_eq!(shown_text(&rt, "card-keys").as_deref(), Some("Esc closes"), "nothing to move to or press");
        key(&mut rt, K::Escape);
        assert!(rt.state.card().is_none());
    }

    #[test]
    fn allow_on_a_command_that_destroys_nothing_takes_one_return_and_then_ignores_presses() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        enter_on(&mut rt, "card-allow");
        assert_eq!(sent(), [allow("oc1")], "one Return sends");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::SENDING));
        key(&mut rt, K::Enter);
        assert_eq!(sent().len(), 1, "an answer on its way ignores presses");
    }

    #[test]
    fn a_failed_answer_heads_its_reason_on_the_card_and_allow_works_again() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        enter_on(&mut rt, "card-allow");
        assert_eq!(sent(), [allow("oc1")]);
        rt.state.reply_failed("oc1-a", "already answered".into());
        rt.invalidate();
        settle(&mut rt);
        let shown = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text);
        assert_eq!(shown("card-error-head").as_deref(), Some(say::ANSWER_NOT_SENT));
        assert_eq!(shown("card-error").as_deref(), Some("already answered"));
        assert_eq!(label(&rt, "card-failure").as_deref(), Some("Answer not sent: already answered"));
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE));
    }

    #[test]
    fn the_card_closes_when_its_last_ask_is_answered_and_its_glyph_dissolves_on_the_row() {
        let mut r = demo::stakes_rail();
        r.board.remove(&oc("rm1"));
        let mut rt = linked(r);
        open_card(&mut rt);
        from_composer(&mut rt, CardPress::Allow);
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
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE), "the next ask is not armed");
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
        assert_eq!(pressed(), [on("rm1-a", CardPress::Close)]);
    }

    #[test]
    fn a_destructive_command_needs_allow_then_yes_allow() {
        let mut rt = rail(rm1_only());
        open_card(&mut rt);
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty(), "the first Return arms");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::CONFIRM_ONCE));
        key(&mut rt, K::Enter);
        assert_eq!(sent(), [allow("rm1")]);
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
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::OPEN_SESSION));
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty());
        assert_eq!(OPENED.with(|o| o.borrow().len()), 1, "Allow on a change the rail cannot show opens the session");

        let mut r = demo::edits_rail();
        r.unfolded.clear();
        r.board.remove(&Key::new(Tool::Claude, "ce-none"));
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("ce-ok-a"));
        assert!(rt.find("diff-card").is_some(), "the card shows the diff");
        enter_on(&mut rt, "card-allow");
        assert_eq!(sent().len(), 1, "a shown diff that destroys nothing sends on one Return");

        let mut r = demo::edits_rail();
        for id in ["ce-none", "ce-ok"] {
            r.board.remove(&Key::new(Tool::Claude, id));
        }
        let mut rt = rail(r);
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("oe1-a"));
        assert!(rt.find("card-loading").is_some());
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::REVIEW));
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Enter);
        assert!(sent().is_empty(), "no Allow before the diff arrives");
    }

    /// A board with only `add`'s asks, every tool live and answerable.
    fn only(add: impl FnOnce(&mut Rail)) -> Rail {
        let mut r = demo::rail(false);
        r.board = ward_core::Board::default();
        for tool in Tool::ALL {
            r.board.set_health(tool, ward_core::Health::Live { since: 0 });
        }
        r.can_send = |_| true;
        add(&mut r);
        r
    }

    /// A line of `n` characters, which wraps in a diff.
    fn long_line(n: usize, tag: usize) -> String {
        let word = format!("value_{tag:02}_");
        word.repeat(n / word.len() + 1)[..n].to_owned()
    }

    /// A Claude Code edit that swaps one line for 10 that each wrap to four: 11 changed lines,
    /// within the 12 the row's fit test counts.
    fn claude_long_edit(r: &mut Rail) {
        let new: Vec<String> = (0..10).map(|i| long_line(150, i)).collect();
        let req = ward_core::claude_hook::HookRequest {
            session_id: "ce-long".into(),
            cwd: "/w".into(),
            tool_name: "Edit".into(),
            tool_input: serde_json::json!({ "file_path": "/w/src/table.rs", "old_string": "let table = [];", "new_string": new.join("\n") }),
            pid: Some(7),
            ..Default::default()
        };
        ward_core::claude_hook::arrive(&mut r.board, &req, "ce-long-a", demo::NOW);
    }

    /// The window rect of the element keyed `key`.
    fn rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}")).rect
    }

    /// Some changed line of the card's diff lies outside the card's scroll view.
    fn a_diff_line_is_hidden(rt: &Runtime<Rail>) -> bool {
        let [_, top, _, h] = rect(rt, "card-scroll");
        let lines = rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("diff-line-card-")));
        lines.into_iter().any(|e| e.rect[1] < top - 0.5 || e.rect[1] + e.rect[3] > top + h + 0.5)
    }

    /// The card's view is at the end of its body.
    fn at_the_end(rt: &Runtime<Rail>) -> bool {
        let [_, top, _, h] = rect(rt, "card-scroll");
        let [_, body_top, _, body_h] = rect(rt, "card-body");
        body_top + body_h <= top + h + 0.5
    }

    /// Return on the card's Allow, which says Review, pages its view down and sends nothing,
    /// until the view has shown the whole ask; then Allow sends on one Return, or on two for a
    /// destructive command.
    fn review_then_allow(rt: &mut Runtime<Rail>) {
        tab_to(rt, "card-allow");
        assert_eq!(label(rt, "card-allow").as_deref(), Some(say::REVIEW));
        assert!(rt.find("card-always").is_none(), "no Always before the ask has shown");
        let mut pages = 0;
        while label(rt, "card-allow").as_deref() == Some(say::REVIEW) {
            assert!(!at_the_end(rt), "Review at the end of the ask");
            key(rt, K::Enter);
            pages += 1;
            assert!(sent().is_empty(), "Review sent {:?}", sent());
            assert!(pages < 10, "Review never reached the end");
        }
        assert!(at_the_end(rt), "Allow before the end of the ask showed");
        assert_eq!(focus(rt).as_deref(), Some("card-allow"), "focus stays on the button");
        assert_eq!(label(rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE));
        if rt.state.card().is_some_and(|c| c.destructive.is_some()) {
            key(rt, K::Enter);
            assert!(sent().is_empty(), "one Return arms a destructive command");
        }
        key(rt, K::Enter);
        assert_eq!(sent().len(), 1);
    }

    #[test]
    fn a_long_wrapped_codex_patch_never_allows_with_lines_outside_the_card() {
        // verify-v2 finding 2: 12 added lines that each wrap to four in the diff.
        let mut rt = rail(demo::wrapped_patch_rail());
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("cx-wrap-a"), "the row's fit test passes it");
        assert!(a_diff_line_is_hidden(&rt), "the card's view cuts the diff");
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty(), "a Return with changed lines out of view sent {:?}", sent());
    }

    #[test]
    fn a_long_claude_edit_never_allows_with_lines_outside_the_card() {
        let mut rt = rail(only(claude_long_edit));
        open_card(&mut rt);
        assert_eq!(rt.state.card().unwrap().request.as_deref(), Some("ce-long-a"));
        assert!(a_diff_line_is_hidden(&rt), "the card's view cuts the diff");
        enter_on(&mut rt, "card-allow");
        assert!(sent().is_empty(), "a Return with changed lines out of view sent {:?}", sent());
    }

    #[test]
    fn review_pages_a_long_ask_until_all_of_it_showed_and_only_then_allows() {
        let mut rt = rail(demo::wrapped_patch_rail());
        open_card(&mut rt);
        review_then_allow(&mut rt);
        let mut rt = rail(only(claude_long_edit));
        open_card(&mut rt);
        review_then_allow(&mut rt);
        let mut rt = rail(only(demo::long_command));
        open_card(&mut rt);
        review_then_allow(&mut rt);
    }

    #[test]
    fn a_short_ask_shows_allow_once_from_the_first_frame() {
        let mut r = demo::stakes_rail();
        r.open = false;
        r.answer_oldest();
        let mut rt = Runtime::new(r, view, SIZE, Env { system_dark: true, scale: 2.0 });
        rt.frame(0.0);
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE), "no Review flash on a card that fits");
    }

    #[test]
    fn scrolling_the_card_by_hand_through_the_ask_unlocks_allow_but_a_jump_to_its_end_does_not() {
        let mut rt = rail(demo::wrapped_patch_rail());
        open_card(&mut rt);
        rt.update(|_, tx| tx.scroll_to_instant(CARD_SCROLL, 0.0, 10_000.0));
        settle(&mut rt);
        assert!(at_the_end(&rt));
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::REVIEW), "the middle of the diff never showed");
        enter_on(&mut rt, "card-allow");
        assert!(!at_the_end(&rt), "Review goes back to the part that never showed");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE), "that was the last part");
        assert!(sent().is_empty());

        let mut rt = rail(demo::wrapped_patch_rail());
        open_card(&mut rt);
        let [x, y, w, h] = rect(&rt, CARD_SCROLL);
        for _ in 0..40 {
            rt.wheel(x + w / 2.0, y + h / 2.0, -40.0);
            settle(&mut rt);
        }
        assert!(at_the_end(&rt), "the wheel scrolled to the end");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE));
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Enter);
        assert_eq!(sent().len(), 1);
    }

    #[test]
    fn a_command_longer_than_the_card_never_allows_before_it_all_shows() {
        let mut rt = rail(only(demo::long_command));
        open_card(&mut rt);
        let [_, top, _, h] = rect(&rt, "card-scroll");
        let [_, text_top, _, text_h] = rect(&rt, "card-text");
        assert!(text_top + text_h > top + h + 0.5, "the card's view cuts the command");
        enter_on(&mut rt, "card-allow");
        key(&mut rt, K::Enter);
        assert!(sent().is_empty(), "two Returns with the command's tail out of view sent {:?}", sent());
    }

    /// oc1's routine `cargo test` (40 s), then oc5's routine `cargo check` (20 s).
    fn two_routine() -> Rail {
        let mut r = demo::stakes_rail();
        r.board.remove(&oc("rm1"));
        let mut s = ward_core::Session::new(oc("oc5"), "Check the build", "~/code/ward", ward_core::Base::Running, demo::NOW - 60_000, Jump::None);
        let reply = Some(Reply::opencode_permission("oc5", "oc5-a", vec![]));
        s.asks.push(ward_core::Ask { id: "oc5-a".into(), kind: AskKind::Approval, summary: "shell: cargo check".into(), since: demo::NOW - 20_000, live: true, reply });
        r.board.upsert(s);
        r
    }

    #[test]
    fn a_late_press_for_an_earlier_request_never_answers_the_next() {
        // verify-v2 finding 4: Return on oc1's card sends its Allow; a second Return
        // for oc1 reaches the rail only after the card stepped to oc5.
        let mut rt = linked(two_routine());
        open_card(&mut rt);
        from_composer(&mut rt, CardPress::Allow);
        assert_eq!(sent(), [allow("oc1")]);
        answered(&mut rt, "oc1");
        assert_eq!(rt.state.card().and_then(|c| c.request).as_deref(), Some("oc5-a"));
        late(&mut rt, CardPress::Allow);
        assert_eq!(sent(), [allow("oc1")], "the late Allow answered oc5");
    }

    #[test]
    fn a_late_deny_reason_or_choice_never_reaches_the_next_request() {
        for press in [CardPress::Deny, CardPress::Type, CardPress::Send("use cargo clean".into()), CardPress::Choose("yes".into()), CardPress::Open] {
            let mut rt = linked(two_routine());
            open_card(&mut rt);
            from_composer(&mut rt, CardPress::Allow);
            answered(&mut rt, "oc1");
            late(&mut rt, press.clone());
            assert_eq!(sent(), [allow("oc1")], "{press:?} answered oc5");
            let card = rt.state.card().unwrap();
            assert_eq!((card.request.as_deref(), card.typing.is_some()), (Some("oc5-a"), false), "{press:?} changed oc5's card");
            assert!(OPENED.with(|o| o.borrow().is_empty()), "{press:?} opened oc5's session");
        }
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
        let mut rt = linked(rm1_only());
        open_card(&mut rt);
        assert_eq!(CARDS.with(|c| c.borrow().clone()), [Some(Some("rm1-a".into()))], "the composer shows the card");
        from_composer(&mut rt, CardPress::Allow);
        from_composer(&mut rt, CardPress::Close);
        assert!(sent().is_empty());
        assert!(rt.state.card().is_none());
        assert_eq!(CARDS.with(|c| c.borrow().last().cloned()), Some(None));
        assert!(!rt.state.replies.values().any(|s| matches!(s, ReplyStep::Confirm { .. })) || rt.state.card().is_none());

        // In a preview the rail takes the keys: Escape on a button, and in the reason box.
        let mut rt = rail(rm1_only());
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

    /// What the composer handed the rail: each press, without the view's reports of what showed.
    fn pressed() -> Vec<CardAction> {
        PRESSES.with(|q| q.borrow().iter().filter(|a| !matches!(a.press, CardPress::Showed { .. })).cloned().collect())
    }

    fn on(request: &str, press: CardPress) -> CardAction {
        CardAction { request: Some(request.into()), press }
    }

    /// The composer draws the rail's card, and what its view shows reaches the rail, as live.
    fn composer_shows(rt: &mut Runtime<Rail>) {
        let Some(card) = rt.state.card() else { return };
        PRESSES.with(|q| q.borrow_mut().clear());
        drop(composer_of(card));
        for action in PRESSES.with(|q| std::mem::take(&mut *q.borrow_mut())) {
            rt.update(move |r, tx| r.card_press(action, tx.clock(), tx));
        }
        settle(rt);
    }

    /// A press on the card in the composer, as `main` hands it to the rail.
    fn from_composer(rt: &mut Runtime<Rail>, press: CardPress) {
        composer_shows(rt);
        let request = rt.state.card().and_then(|c| c.request);
        rt.update(move |r, tx| r.card_press(CardAction { request, press }, tx.clock(), tx));
        settle(rt);
    }

    /// A press the composer took on oc1's card, handed to the rail after the card stepped on.
    fn late(rt: &mut Runtime<Rail>, press: CardPress) {
        rt.update(move |r, tx| r.card_press(on("oc1-a", press), tx.clock(), tx));
        settle(rt);
    }

    #[test]
    fn tab_stays_in_the_card_in_order() {
        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        let mut order = vec![focus(&rt).unwrap()];
        for _ in 0..5 {
            key(&mut rt, K::Tab);
            order.push(focus(&rt).unwrap());
        }
        assert_eq!(order, [CARD_HEAD, "card-allow", "card-deny", "card-reason", CARD_HEAD, "card-allow"]);
        shift_tab(&mut rt);
        assert_eq!(focus(&rt).as_deref(), Some(CARD_HEAD));
    }

    #[test]
    fn the_shortcut_toggles_the_card_and_one_box_takes_the_keys_at_a_time() {
        let mut rt = linked(demo::stakes_rail());
        rt.update(|r, _| {
            r.open = true;
            r.open_draft(DraftTarget::message(PromptTo::OpenCode { session: "oc3".into() }));
        });
        settle(&mut rt);
        open_card(&mut rt);
        assert!(rt.state.draft.is_none(), "the card closes the row's text box");
        assert_eq!(BOXES.with(|b| b.borrow().last().cloned()), Some(None));
        rt.update(|r, _| r.open_draft(DraftTarget::message(PromptTo::OpenCode { session: "oc3".into() })));
        settle(&mut rt);
        assert!(rt.state.card().is_none(), "a row's text box closes the card");
        open_card(&mut rt);
        assert!(rt.state.card().is_some());
        open_card(&mut rt);
        assert!(rt.state.card().is_none(), "the shortcut again closes it");
        assert_eq!(CARDS.with(|c| c.borrow().last().cloned()), Some(None));
    }

    /// The composer showing `card`; what it hands the rail goes to `PRESSES`.
    fn composer_of(card: Card) -> Runtime<Composer> {
        let press: CardPresser = Arc::new(|p| PRESSES.with(|q| q.borrow_mut().push(p)));
        let mut c = Composer::new(Arc::new(|_: &DraftTarget, _| {}));
        c.press = press;
        let mut rt = Runtime::new(c, composer_view, SIZE, Env { system_dark: true, scale: 2.0 });
        rt.update(move |c, tx| c.set_card(Some(card), tx));
        settle(&mut rt);
        rt
    }

    /// The composer showing oc1's card once its view reported it whole to the rail.
    fn composer_card() -> (Runtime<Composer>, Card) {
        let mut r = demo::stakes_rail();
        r.answer_oldest();
        drop(composer_of(r.card().unwrap()));
        for action in PRESSES.with(|q| std::mem::take(&mut *q.borrow_mut())) {
            r.press_card(action, 0.0);
        }
        r.count_seen(1.0);
        assert!(r.card().is_some_and(|c| c.seen.is_none()), "the composer's view showed oc1 whole");
        let card = r.card().unwrap();
        let rt = composer_of(card.clone());
        PRESSES.with(|q| q.borrow_mut().clear());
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
        let each = [CardPress::Allow, CardPress::Type, CardPress::Send("why".into()), CardPress::Close];
        assert_eq!(pressed(), each.map(|p| on("oc1-a", p)), "each press names the request its card showed");
    }

    #[test]
    fn in_the_composer_review_scrolls_the_card_and_reports_what_showed_to_the_rail() {
        // Live: the composer draws the card, Review moves its view, and what the view shows
        // reaches the rail, which hands back the card with Allow once all of it has shown.
        let mut r = demo::wrapped_patch_rail();
        r.answer_oldest();
        let mut rt = composer_of(r.card().unwrap());
        // The rail's clock: a second passes between the composer's reports and the next press.
        let mut clock = 0.0;
        for _ in 0..10 {
            for action in PRESSES.with(|q| std::mem::take(&mut *q.borrow_mut())) {
                assert!(matches!(action.press, CardPress::Showed { .. }), "Review went to the rail: {action:?}");
                assert_eq!(action.request.as_deref(), Some("cx-wrap-a"));
                r.press_card(action, clock);
            }
            clock += 1.0;
            r.count_seen(clock);
            let card = r.card().unwrap();
            rt.update(move |c, tx| c.set_card(Some(card), tx));
            settle(&mut rt);
            if label(&rt, "card-allow").as_deref() != Some(say::REVIEW) {
                break;
            }
            enter_on(&mut rt, "card-allow");
        }
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE));
        r.press_card(on("cx-wrap-a", CardPress::Allow), clock);
        assert!(r.replies.get("cx-wrap-a").is_some_and(|s| matches!(s, ReplyStep::Sending(Answer::Allow))), "the rail sends it");
        let [_, top, _, h] = rect(&rt, CARD_SCROLL);
        let [_, body_top, _, body_h] = rect(&rt, "card-body");
        assert!(body_top + body_h <= top + h + 0.5, "the composer's view reached the end");
    }

    /// oc1's command, replaced under the same request as a feed's reconnect can.
    fn replace_oc1(r: &mut Rail, summary: String) {
        r.board.get_mut(&oc("oc1")).unwrap().asks.last_mut().unwrap().summary = summary;
    }

    #[test]
    fn what_the_composer_showed_of_an_old_command_does_not_count_for_a_new_one() {
        // The composer showed oc1's short destructive card whole, but the rail's oc1 became a
        // 41-line command under the same request before that report arrived.
        let mut r = demo::stakes_rail();
        replace_oc1(&mut r, "shell: rm -rf target".into());
        r.answer_oldest();
        let card = r.card().unwrap();
        let script: String = (0..40).map(|i| format!("echo step {i}\n")).collect();
        replace_oc1(&mut r, format!("shell: {script}rm -rf ~/work"));
        drop(composer_of(card));
        let shown = PRESSES.with(|q| std::mem::take(&mut *q.borrow_mut()));
        assert!(shown.iter().any(|a| matches!(a.press, CardPress::Showed { .. })), "the composer reported its view");
        for (i, action) in shown.into_iter().enumerate() {
            r.press_card(action, i as f64);
        }
        for clock in [10.0, 10.5] {
            r.press_card(on("oc1-a", CardPress::Allow), clock);
        }
        assert!(sent().is_empty() && r.replies.is_empty(), "the new command never showed: {:?}", r.replies);
    }

    #[test]
    fn the_cards_armed_allow_does_not_survive_a_new_command_under_the_same_request() {
        let mut r = demo::stakes_rail();
        replace_oc1(&mut r, "shell: rm -rf target".into());
        let mut rt = rail(r);
        open_card(&mut rt);
        settle(&mut rt);
        enter_on(&mut rt, "card-allow");
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::CONFIRM_ONCE));
        rt.update(|r, _| replace_oc1(r, "shell: git reset --hard".into()));
        settle(&mut rt);
        assert_eq!(label(&rt, "card-allow").as_deref(), Some(say::ALLOW_ONCE), "the arm was for the old command");
        key(&mut rt, K::Enter);
        assert!(sent().is_empty(), "one press on the new command sent {:?}", sent());
    }

    #[test]
    fn a_click_in_another_app_closes_the_card_but_a_stale_blur_does_not() {
        let (mut rt, _) = composer_card();
        rt.window_focus(false);
        settle(&mut rt);
        assert!(pressed().is_empty(), "a blur before the card had the keys is not a click away");
        rt.window_focus(true);
        rt.window_focus(false);
        settle(&mut rt);
        assert_eq!(pressed(), [on("oc1-a", CardPress::Close)]);
    }

    #[test]
    fn tab_reaches_the_buttons_with_keyboard_navigation_off() {
        // macOS ships with Keyboard navigation off, where Tab skips buttons. The card is
        // answered from the keyboard, so its Tab stops stay Tab stops there, live in the
        // composer and in a preview.
        let (mut rt, _) = composer_card();
        rt.set_full_keyboard_access(false);
        let mut order = vec![focus(&rt).unwrap()];
        for _ in 0..5 {
            key(&mut rt, K::Tab);
            order.push(focus(&rt).unwrap());
        }
        assert_eq!(order, [CARD_HEAD, "card-allow", "card-deny", "card-reason", CARD_HEAD, "card-allow"]);
        enter_on(&mut rt, "card-allow");
        assert_eq!(pressed(), [on("oc1-a", CardPress::Allow)], "Return presses the focused button");

        let mut rt = rail(demo::stakes_rail());
        rt.set_full_keyboard_access(false);
        open_card(&mut rt);
        key(&mut rt, K::Tab);
        assert_eq!(focus(&rt).as_deref(), Some("card-allow"));
    }

    #[test]
    fn the_card_offers_allow_repo_only_on_a_claude_or_codex_command_whose_allow_sends_at_once() {
        thread_local! {
            static REPO: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        }
        let mut r = demo::claude_rail();
        r.repo_allower = Arc::new(|_, command| REPO.with(|c| c.borrow_mut().push(command.to_owned())));
        let mut rt = rail(r);
        open_card(&mut rt);
        let help = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card-allow-repo")).and_then(|e| e.help);
        assert_eq!(help.as_deref(), Some("Allow this, and add `cargo test -p ward-core` to allow_commands in this repo's .ward.toml"));
        enter_on(&mut rt, "card-allow-repo");
        assert_eq!(REPO.with(|c| c.borrow().clone()), ["shell: cargo test -p ward-core"]);
        assert_eq!(sent().len(), 1);

        let mut rt = rail(demo::stakes_rail());
        open_card(&mut rt);
        assert!(rt.find("card-allow-repo").is_none(), "an OpenCode ask offers none: ward's policy never sees it");

        let mut rt = rail(rm1_only());
        open_card(&mut rt);
        assert!(rt.find("card-allow-repo").is_none(), "a destructive command offers none");
    }
}
