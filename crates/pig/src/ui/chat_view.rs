//! The chat view: transcript above, composer below.
//!
//! Rendering only. Which turn changed and what a submit means are decided in
//! [`crate::conversation`] and [`crate::project_host`], which are plain Rust and
//! unit tested.

use adw::prelude::*;
use gtk::glib;

use std::cell::RefCell;
use std::rc::Rc;

use crate::conversation::{Block, Change, Conversation, Role, ToolCall, ToolStatus, Turn};

/// Height of one line in the composer, chosen to match the send button so an
/// empty field and the button are the same size.
const COMPOSER_LINE_HEIGHT: i32 = 34;

/// Height of the input area when empty, in pixels.
///
/// Deliberately taller than one line. At a single 34px line the input was the
/// same height as the controls row directly beneath it, and the two read as
/// one strip of chrome rather than as a text field with its settings — the
/// field is the primary thing on the screen and has to look like it.
const COMPOSER_MIN_HEIGHT: i32 = 76;

/// Lines the composer grows to before it starts scrolling.
const COMPOSER_MAX_LINES: i32 = 8;

/// Tallest the composer may become before it scrolls.
///
/// Enforced by the scroller around the text view, not by `height_request`,
/// which is only a minimum — measured, a 10,000-character paste grew the
/// composer to 1103px against a request of 76 and swallowed the window up to
/// the header bar.
pub const COMPOSER_MAX_HEIGHT: i32 = COMPOSER_MAX_LINES * COMPOSER_LINE_HEIGHT;

/// Vertical gap between the blocks of one turn.
///
/// Three code blocks in a row sat almost flush at the previous 6px, reading as
/// a single run of text rather than separate blocks.
const BLOCK_SPACING: i32 = 14;

thread_local! {
    /// Whether reasoning blocks are rendered at all.
    ///
    /// Thread-local rather than threaded through every call: block rendering
    /// is a free function reached from several places, and the setting is a
    /// single global preference belonging to the one GTK thread.
    static SHOW_THINKING: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Whether reasoning blocks are currently shown.
pub fn thinking_shown() -> bool {
    SHOW_THINKING.with(|c| c.get())
}

/// Show or hide reasoning blocks. Callers must rebuild the view afterwards.
pub fn set_thinking_shown(shown: bool) {
    SHOW_THINKING.with(|c| c.set(shown));
}

/// How many turns of a transcript are rendered.
///
/// Building a turn costs a widget tree and a markdown pass, on the UI thread,
/// which is the stall when switching chats: an 887-turn chat measured 544ms
/// unwindowed and 133ms at 120 turns. Anything above the window is off-screen
/// on arrival, since the view opens at the bottom, and a screenful is well
/// under this even on a tall display.
pub const VISIBLE_TURNS: usize = 40;

/// Whether a scroll position counts as "at the end".
///
/// Pulled out of the widget so the rule can be tested without a display: it
/// decides whether streaming output follows the view, which is the difference
/// between reading back over a reply and being yanked to the bottom on every
/// delta.
///
/// The tolerance matters. An adjustment settles a fraction short of `upper`
/// after a layout pass, so an equality test reports "not at the bottom" when
/// it plainly is. A view with nothing to scroll is at the bottom by
/// definition — otherwise a fresh chat would never follow along.
fn is_at_bottom(value: f64, upper: f64, page_size: f64) -> bool {
    if upper <= page_size {
        return true;
    }
    upper - page_size - value <= SCROLL_BUTTON_THRESHOLD
}

/// How far the user must scroll *up* to stop following.
///
/// Deliberately larger than `SCROLL_BUTTON_THRESHOLD`: following is given up
/// only on a deliberate movement, not on the few pixels a layout pass shifts
/// things by. Inferring "the user scrolled away" from proximity to the bottom
/// is what made following unreliable — a block arriving in one piece (a
/// collapsed reasoning row is 72px) reads as a gap the user never created.
const UNFOLLOW_THRESHOLD: f64 = 180.0;

/// Whether a scroll movement means the user wants to stop following.
///
/// Only upward movement counts. Content growing below, or a scroll that lands
/// *nearer* the end, is not someone asking to read history.
fn stops_following(previous: f64, current: f64) -> bool {
    previous - current > UNFOLLOW_THRESHOLD
}

/// Side of an attachment thumbnail, in pixels.
///
/// Big enough to recognise a screenshot by its shape and colour, small
/// enough that three attachments do not push the composer off the window.
pub const THUMBNAIL_PX: i32 = 32;

/// How far from the bottom the transcript must be before the jump-to-bottom
/// button appears, in pixels.
///
/// Not zero: after a layout pass the adjustment settles a fraction short of
/// `upper - page_size`, so an equality test would leave the button showing
/// even when already at the end.
const SCROLL_BUTTON_THRESHOLD: f64 = 64.0;

/// Transcript + composer for one chat.
pub struct ChatView {
    pub root: gtk::Box,
    list: gtk::Box,
    scroller: gtk::ScrolledWindow,
    /// Floating jump-to-bottom, visible only when scrolled away from the end.
    scroll_down_button: gtk::Button,
    /// Whether the view is pinned to the end of the transcript.
    ///
    /// Explicit state rather than something inferred from the scrollbar each
    /// time. Deriving it from position made following unreliable: the
    /// adjustment moves on its own during a layout pass, so the same question
    /// got different answers between two deltas of one reply. It is set by
    /// opening a chat and by pressing jump-to-bottom, and cleared only when
    /// the user scrolls up deliberately.
    following: std::rc::Rc<std::cell::Cell<bool>>,
    /// Last value the follow logic saw, to tell a user scroll from a layout
    /// shift.
    last_scroll: std::rc::Rc<std::cell::Cell<f64>>,
    entry: gtk::TextView,
    send_button: gtk::Button,
    stop_button: gtk::Button,
    /// Interrupts a running shell command, leaving the run itself alive.
    stop_tool_button: gtk::Button,
    attach_button: gtk::Button,
    attachments_box: gtk::Box,
    /// Model and reasoning controls, under the composer.
    pub model_button: gtk::MenuButton,
    pub thinking_button: gtk::MenuButton,
    /// Chooses how tool calls are approved.
    pub permission_button: gtk::MenuButton,
    /// The label inside `permission_button`; the button itself holds a box.
    permission_label: gtk::Label,
    status: gtk::Label,
    /// Why this chat is not sending yet, when it is holding a message.
    ///
    /// Takes precedence over "Working…": the two look the same to a user
    /// otherwise, and "waiting for a server another chat is using" is the
    /// one of them that explains why nothing is happening.
    waiting_note: std::cell::RefCell<Option<String>>,
    /// A running chain's status line and its controls.
    chain_bar: gtk::Box,
    chain_label: gtk::Label,
    chain_buttons: gtk::Box,
    /// Runs in other chats of the same project.
    background_status: gtk::Label,
    /// Shown while a run is in flight, including before it produces output.
    busy_spinner: adw::Spinner,
    /// Slash-command completions, anchored under the composer.
    command_popover: gtk::Popover,
    command_list: gtk::ListBox,
    /// Completions currently listed, so a click knows what it picked.
    command_names: Rc<RefCell<Vec<String>>>,
    /// Files staged for the next message.
    attachments: Rc<RefCell<Vec<crate::attachment::Attachment>>>,
    /// Widgets currently rendered, parallel to `Conversation::turns()`, so an
    /// incremental `Change` can replace exactly one row.
    rows: std::cell::RefCell<Vec<gtk::Widget>>,
    /// Conversation index of the first turn that has a widget.
    ///
    /// Non-zero when a long transcript was elided, so `rows` indices have to
    /// be offset from conversation indices.
    first_row: std::cell::Cell<usize>,
    /// The "N earlier messages not shown" label, when one is present.
    elision_note: std::cell::RefCell<Option<gtk::Widget>>,
    /// The "Start a chat" placeholder, shown while the transcript is empty.
    empty_state: std::cell::RefCell<Option<gtk::Widget>>,
    /// Called when the user clicks the queued-message count.
    on_recall_queue: SharedCallback,
    /// Called when the user asks to continue a truncated reply.
    on_continue: std::cell::RefCell<Option<OnContinue>>,
    /// Called when the user asks to send a failed message again.
    on_retry: std::cell::RefCell<Option<OnRetry>>,
    search_bar: gtk::Box,
    search_entry: gtk::SearchEntry,
    search_count: gtk::Label,
    search_prev: gtk::Button,
    search_next: gtk::Button,
    search_close: gtk::Button,
    /// Matches for the current query, and which one is on screen.
    search_hits: std::cell::RefCell<Vec<crate::search::Match>>,
    search_current: std::cell::Cell<usize>,
    /// The "N later messages not shown" label, when the window is anchored
    /// above the newest turn.
    trailing_note: std::cell::RefCell<Option<gtk::Widget>>,
    /// Turn the window is deliberately anchored at, set by a search hit.
    ///
    /// Without this a rebuild always shows the tail, so picking a match four
    /// hundred turns back would move the window and then immediately be
    /// undone by the next event.
    anchor: std::cell::Cell<Option<usize>>,
}

impl ChatView {
    pub fn new() -> Self {
        let list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();

        let clamp = adw::Clamp::builder()
            .maximum_size(860)
            .tightening_threshold(640)
            .child(&list)
            .build();

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();

        // ---- composer ----
        let entry = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .hexpand(true)
            .top_margin(12)
            .bottom_margin(8)
            .left_margin(14)
            .right_margin(14)
            .build();

        // `hexpand` is what makes the input take the leftover width. Without
        // it a GtkBox gives the scroller only its minimum size and the buttons
        // claim the rest, leaving a sliver that is hard even to click into.
        //
        // Height follows the text: one line by default, growing to `max`
        // before it scrolls. `min_content_height` is deliberately unset, so a
        // single line really is one line tall.
        // No GtkScrolledWindow around the entry. Measured here, a scrolled
        // window reports a 58px minimum however it is configured — the text
        // view itself asks for only 26 — which left the empty field nearly
        // twice the height of the 34px send button. The text view is placed
        // directly instead and its height driven from the line count, which is
        // both predictable and exactly what was wanted.
        //
        // `height_request` alone does **not** cap it: it is a minimum, and a
        // GtkTextView's natural height is its whole content. Measured, a
        // 10,000-character paste grew the composer to 1103px against a
        // request of 76, swallowing the window up to the header bar. The cap
        // therefore needs `size_request` *plus* a vertical scroll policy, so
        // the overflow scrolls instead of expanding.
        // Wrapped lines are what the user sees, and `line_count()` does not
        // count them: text pasted without newlines is one "line" however wide
        // the window makes it. The height is therefore driven from the
        // view's own measurement, clamped to the cap.
        // The scroller is what actually enforces the cap. `max_content_height`
        // bounds it, `propagate_natural_height` lets it shrink to one line
        // when the text is short, and the policy makes the overflow scroll.
        let entry_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(true)
            .max_content_height(COMPOSER_MAX_HEIGHT.max(COMPOSER_MIN_HEIGHT))
            .hexpand(true)
            .vexpand(false)
            .child(&entry)
            .build();

        // A scrolled window reports a 58px minimum of its own (measured), so
        // the one-line case is pinned by the text view's own request rather
        // than left to it.
        let set_height = {
            let entry = entry.clone();
            move |_lines: i32| {
                entry.set_size_request(-1, -1);
                let (_, natural, _, _) = entry.measure(gtk::Orientation::Vertical, -1);
                if natural < COMPOSER_MIN_HEIGHT {
                    entry.set_size_request(-1, COMPOSER_MIN_HEIGHT);
                }
            }
        };
        set_height(1);

        // Grow with the text, up to `COMPOSER_MAX_LINES`; beyond that the text
        // view scrolls internally as the cursor moves.
        {
            let set_height = set_height.clone();
            entry.buffer().connect_changed(move |buffer| {
                set_height(buffer.line_count());
            });
        }

        let send_button = gtk::Button::builder()
            .icon_name("document-send-symbolic")
            .tooltip_text("Send")
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action", "circular"])
            .build();

        // Every long-running operation is cancellable from the UI.
        let stop_button = gtk::Button::builder()
            .icon_name("process-stop-symbolic")
            .tooltip_text("Stop")
            .valign(gtk::Align::Center)
            .visible(false)
            .css_classes(["destructive-action", "circular"])
            .build();

        // Shown only while a shell command is executing. Flat rather than
        // destructive: it interrupts one command and lets the agent carry on,
        // which is the milder of the two stops sitting side by side.
        let stop_tool_button = gtk::Button::builder()
            .icon_name("edit-delete-symbolic")
            .tooltip_text("Stop the running command")
            .valign(gtk::Align::Center)
            .visible(false)
            .css_classes(["circular", "flat"])
            .build();

        let attach_button = gtk::Button::builder()
            .icon_name("mail-attachment-symbolic")
            .tooltip_text("Attach files")
            .valign(gtk::Align::Center)
            .css_classes(["circular", "flat"])
            .build();

        // Model and reasoning controls live inside the card on the left: they
        // describe what you are about to send.
        //
        // All three open upwards. The controls sit at the bottom of the
        // window, so GTK's automatic placement flips them above or below
        // depending on the space left, and a menu that moves between clicks
        // is hard to aim at.
        let model_button = gtk::MenuButton::builder()
            .label("Model")
            .tooltip_text("Switch model")
            .visible(false)
            .valign(gtk::Align::Center)
            .direction(gtk::ArrowType::Up)
            .css_classes(["flat"])
            .build();
        let thinking_button = gtk::MenuButton::builder()
            .label("Thinking")
            .tooltip_text("Reasoning effort")
            .visible(false)
            .valign(gtk::Align::Center)
            .direction(gtk::ArrowType::Up)
            .css_classes(["flat"])
            .build();

        // How tool calls are approved. Previously only reachable by answering
        // each dialog, which meant a long run was a stream of popups.
        // Shield plus label: the word alone ("Ask") does not say what it is
        // about, and this sits next to the attachment button where the icon
        // carries the meaning. `shield-symbolic` is not in Adwaita;
        // `security-high-symbolic` is the shield it ships.
        let permission_icon = gtk::Image::from_icon_name("security-high-symbolic");
        let permission_label = gtk::Label::new(Some("Ask"));
        let permission_content = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        permission_content.append(&permission_icon);
        permission_content.append(&permission_label);

        let permission_button = gtk::MenuButton::builder()
            .tooltip_text("How tool calls are approved")
            .valign(gtk::Align::Center)
            .direction(gtk::ArrowType::Up)
            .css_classes(["flat"])
            .build();
        permission_button.set_child(Some(&permission_content));

        let busy_spinner = adw::Spinner::builder()
            .visible(false)
            .valign(gtk::Align::Center)
            .build();
        busy_spinner.set_size_request(14, 14);

        let status = gtk::Label::builder()
            .xalign(1.0)
            .halign(gtk::Align::End)
            .visible(false)
            .css_classes(["dim-label", "caption"])
            .build();

        // Runs in *other* chats of this project. The sidebar marks them, but
        // the sidebar is a different place to look: from inside a chat there
        // was no sign that the chat next to it was still working, which reads
        // as the run having been dropped when it was left.
        let background_status = gtk::Label::builder()
            .xalign(1.0)
            .halign(gtk::Align::End)
            .visible(false)
            .css_classes(["dim-label", "caption"])
            .build();

        // Clicking the queue count takes the queued messages back into the
        // composer. Without this the queue is state the user can see the size
        // of and cannot touch — the one place the application holds something
        // about their input that they cannot act on.
        // The controller is attached to the status label; the callback is
        // filled in by `connect_recall_queue` once the view exists.

        // Controls sit on their own row inside the card, so they read as part
        // of the input rather than floating beside it.
        // Attach on the left; model, reasoning, then stop and send on the
        // right. `status` is the spacer that pushes the right-hand group over.
        let controls = gtk::CenterBox::builder()
            .margin_start(8)
            .margin_end(8)
            .margin_top(10)
            .margin_bottom(8)
            .build();
        // Everything that describes the message sits together on the left —
        // attach, approval, model, reasoning — and the actions that send or
        // stop it stay on the right.
        let controls_start = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        controls_start.append(&attach_button);
        controls_start.append(&permission_button);
        controls_start.append(&model_button);
        controls_start.append(&thinking_button);

        let controls_end = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        // A spinner beside the text: "Working…" alone is static, and a run
        // that produces nothing for 14s needs something that visibly moves to
        // distinguish it from a frozen window.
        controls_end.append(&background_status);
        controls_end.append(&busy_spinner);
        // `status` rides with the right-hand group: it describes the queue,
        // which is what the send and stop buttons act on.
        controls_end.append(&status);
        controls_end.append(&stop_tool_button);
        controls_end.append(&stop_button);
        controls_end.append(&send_button);

        controls.set_start_widget(Some(&controls_start));
        controls.set_end_widget(Some(&controls_end));

        // Slash-command completions. Parented to the entry and explicitly
        // non-focusable: the list is a hint, and stealing focus mid-typing
        // would break the very input it is completing.
        let command_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let command_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(260)
            .propagate_natural_height(true)
            .width_request(420)
            .child(&command_list)
            .build();
        let command_popover = gtk::Popover::builder()
            .autohide(false)
            .has_arrow(false)
            .position(gtk::PositionType::Top)
            .child(&command_scroller)
            .build();
        command_popover.set_parent(&entry);

        // A running chain's own controls, above the composer.
        //
        // Not in the transcript, where they would scroll out of reach just as
        // the chain needs an answer, and not in the menu, where a paused
        // chain would wait on something the user cannot see. Hidden entirely
        // unless a chain is running: an empty bar on every chat is chrome
        // that says nothing.
        let chain_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption"])
            .build();
        let chain_buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let chain_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_start(14)
            .margin_end(14)
            .margin_top(6)
            .visible(false)
            .build();
        chain_bar.append(&chain_label);
        chain_bar.append(&chain_buttons);

        // One card holding the text and its controls.
        let composer_card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(false)
            .valign(gtk::Align::End)
            .css_classes(["card"])
            .build();
        // The text view carries its own background so it reads as the field,
        // with the controls row sitting on the card beneath it rather than
        // looking like part of the same strip.
        entry.add_css_class("pig-composer-input");
        composer_card.append(&entry_scroller);
        composer_card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        composer_card.append(&controls);

        let composer = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .vexpand(false)
            .margin_top(6)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .build();
        composer.append(&composer_card);

        // Pending attachments, shown above the composer until sent.
        let attachments_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_start(14)
            .margin_end(14)
            .margin_top(4)
            .visible(false)
            .build();

        // Jump-to-bottom, floating over the transcript's lower edge.
        //
        // Shown only when scrolled away from the bottom: a button that is
        // always there would cover content to say nothing. Overlaid rather
        // than packed into the column so appearing and disappearing never
        // reflows the transcript under the pointer.
        let scroll_down_button = gtk::Button::builder()
            .icon_name("go-bottom-symbolic")
            .tooltip_text("Scroll to latest")
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(12)
            .visible(false)
            .css_classes(["circular", "osd"])
            .build();

        let transcript = gtk::Overlay::builder().child(&scroller).build();
        transcript.add_overlay(&scroll_down_button);

        // Search bar, hidden until asked for.
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Search this chat")
            .hexpand(true)
            .build();
        let search_count = gtk::Label::builder()
            .css_classes(["dim-label", "caption", "numeric"])
            .build();
        let search_prev = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .tooltip_text("Previous match")
            .css_classes(["flat"])
            .build();
        let search_next = gtk::Button::builder()
            .icon_name("go-down-symbolic")
            .tooltip_text("Next match")
            .css_classes(["flat"])
            .build();
        let search_close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close search")
            .css_classes(["flat"])
            .build();

        let search_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .visible(false)
            .css_classes(["toolbar"])
            .build();
        search_bar.append(&search_entry);
        search_bar.append(&search_count);
        search_bar.append(&search_prev);
        search_bar.append(&search_next);
        search_bar.append(&search_close);

        // Following starts on, and is given up only by scrolling up.
        let following = std::rc::Rc::new(std::cell::Cell::new(true));
        let last_scroll = std::rc::Rc::new(std::cell::Cell::new(f64::NAN));

        // Track how far the transcript is from its end, and reveal the button
        // only when there is somewhere to jump to.
        {
            let adj = scroller.vadjustment();
            let button = scroll_down_button.clone();
            let following = following.clone();
            let last_scroll = last_scroll.clone();

            let update = move |adj: &gtk::Adjustment| {
                // A tolerance, not equality: the adjustment lands a fraction
                // short of `upper` after a layout pass, which would leave the
                // button up permanently at the true bottom.
                let distance = adj.upper() - adj.page_size() - adj.value();
                button.set_visible(distance > SCROLL_BUTTON_THRESHOLD);
            };

            adj.connect_value_changed({
                let update = update.clone();
                let following = following.clone();
                let last_scroll = last_scroll.clone();
                move |adj| {
                    let previous = last_scroll.replace(adj.value());
                    // Scrolling up by a deliberate amount is the only thing
                    // that stops following. Everything else — growth below,
                    // a layout pass, our own scroll-to-bottom — leaves it on.
                    if !previous.is_nan() && stops_following(previous, adj.value()) {
                        following.set(false);
                    }
                    // Arriving back at the end resumes it, so scrolling down
                    // by hand works as well as the button does.
                    if is_at_bottom(adj.value(), adj.upper(), adj.page_size()) {
                        following.set(true);
                    }
                    update(adj);
                }
            });

            // Also on content growth: a streaming reply moves the bottom away
            // from a user who is reading history, without them scrolling.
            // Deliberately does not touch `following`: the user did nothing.
            adj.connect_changed(move |adj| update(adj));
        }

        {
            let adj = scroller.vadjustment();
            let following = following.clone();
            let last_scroll = last_scroll.clone();
            scroll_down_button.connect_clicked(move |_| {
                // Pressing this is a request to keep watching the end, not
                // just to go there once.
                let target = adj.upper() - adj.page_size();
                last_scroll.set(target);
                following.set(true);
                adj.set_value(target);
            });
        }

        // Full width: the composer is the primary input, and a narrow column
        // wastes the window. Only the transcript is clamped, for readable
        // line length; the composer spans the whole container.
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&search_bar);
        root.append(&transcript);
        root.append(&attachments_box);
        root.append(&chain_bar);
        root.append(&composer);

        let view = Self {
            root,
            list,
            scroller,
            scroll_down_button,
            following,
            last_scroll,
            entry,
            send_button,
            stop_button,
            stop_tool_button,
            attach_button,
            attachments_box,
            model_button,
            thinking_button,
            permission_button,
            permission_label,
            status,
            waiting_note: std::cell::RefCell::new(None),
            chain_bar,
            chain_label,
            chain_buttons,
            background_status,
            busy_spinner,
            command_popover,
            command_list,
            command_names: Rc::new(RefCell::new(Vec::new())),
            rows: std::cell::RefCell::new(Vec::new()),
            first_row: std::cell::Cell::new(0),
            elision_note: std::cell::RefCell::new(None),
            empty_state: std::cell::RefCell::new(None),
            anchor: std::cell::Cell::new(None),
            trailing_note: std::cell::RefCell::new(None),
            on_continue: std::cell::RefCell::new(None),
            on_retry: std::cell::RefCell::new(None),
            on_recall_queue: std::rc::Rc::new(std::cell::RefCell::new(None)),
            search_bar,
            search_entry,
            search_count,
            search_prev,
            search_next,
            search_close,
            search_hits: std::cell::RefCell::new(Vec::new()),
            search_current: std::cell::Cell::new(0),
            attachments: Rc::new(RefCell::new(Vec::new())),
        };
        view.show_empty_state();
        view.install_drop_target();
        view.install_paste();
        view
    }

    /// Accept files dropped anywhere on the chat view.
    fn install_drop_target(&self) {
        let target =
            gtk::DropTarget::new(gtk::gio::File::static_type(), gtk::gdk::DragAction::COPY);
        // A multi-file drop arrives as a FileList, a single one as a File.
        target.set_types(&[
            gtk::gdk::FileList::static_type(),
            gtk::gio::File::static_type(),
        ]);

        let attachments = Rc::clone(&self.attachments);
        let strip = self.attachments_box.clone();
        target.connect_drop(move |_, value, _, _| {
            let paths: Vec<std::path::PathBuf> = if let Ok(list) = value.get::<gtk::gdk::FileList>()
            {
                list.files().iter().filter_map(|f| f.path()).collect()
            } else if let Ok(file) = value.get::<gtk::gio::File>() {
                file.path().into_iter().collect()
            } else {
                return false;
            };
            if paths.is_empty() {
                return false;
            }
            add_paths(&attachments, &strip, &paths);
            true
        });
        self.root.add_controller(target);
    }

    /// Ctrl+V: an image on the clipboard attaches it, and a wall of text is
    /// staged as an attachment rather than dropped into the entry.
    ///
    /// A long paste in the composer is unreadable and uneditable — the
    /// message being written scrolls out of sight above it, and the entry is
    /// capped at a few lines, so the only way to see what is in there is to
    /// scroll a one-line input. Staged as a chip it stays visible, stays
    /// removable, and reaches the model exactly as the inline text would
    /// have done. The threshold is the one the transcript folds at, so what
    /// is staged here is precisely what would have been folded there.
    fn install_paste(&self) {
        let keys = gtk::EventControllerKey::new();
        let attachments = Rc::clone(&self.attachments);
        let strip = self.attachments_box.clone();
        keys.connect_key_pressed(move |controller, key, _, modifier| {
            if key != gtk::gdk::Key::v || !modifier.contains(gtk::gdk::ModifierType::CONTROL_MASK) {
                return glib::Propagation::Proceed;
            }
            let Some(clipboard) = controller.widget().map(|w| w.clipboard()) else {
                return glib::Propagation::Proceed;
            };

            if clipboard
                .formats()
                .contains_type(gtk::gdk::Texture::static_type())
            {
                let attachments = Rc::clone(&attachments);
                let strip = strip.clone();
                clipboard.read_texture_async(
                    gtk::gio::Cancellable::NONE,
                    move |result| match result {
                        Ok(Some(texture)) => {
                            let bytes = texture.save_to_png_bytes();
                            match crate::attachment::Attachment::from_image_bytes(
                                "pasted-image.png",
                                "image/png",
                                &bytes,
                            ) {
                                Ok(a) => {
                                    attachments.borrow_mut().push(a);
                                    refresh_strip(&attachments, &strip);
                                }
                                Err(e) => tracing::warn!(error = %e, "cannot attach pasted image"),
                            }
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!(error = %e, "cannot read clipboard image"),
                    },
                );
                return glib::Propagation::Stop;
            }

            // Text. The clipboard is read asynchronously, so the decision
            // about whether this paste is long cannot be made before letting
            // the key through — which means *this* path always handles the
            // insertion, including the short case.
            let attachments = Rc::clone(&attachments);
            let strip = strip.clone();
            let Some(entry) = controller
                .widget()
                .and_then(|w| w.downcast::<gtk::TextView>().ok())
            else {
                return glib::Propagation::Proceed;
            };
            clipboard.read_text_async(gtk::gio::Cancellable::NONE, move |result| match result {
                Ok(Some(text)) => {
                    let text = text.to_string();
                    if crate::long_text::is_long(&text) {
                        let index = attachments
                            .borrow()
                            .iter()
                            .filter(|a| a.is_pasted())
                            .count()
                            + 1;
                        attachments.borrow_mut().push(
                            crate::attachment::Attachment::from_pasted_text(index, &text),
                        );
                        refresh_strip(&attachments, &strip);
                    } else {
                        // Short paste: ordinary insertion at the cursor,
                        // done here because the key press was already
                        // consumed deciding this.
                        entry.buffer().insert_at_cursor(&text);
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "cannot read clipboard text"),
            });
            glib::Propagation::Stop
        });
        self.entry.add_controller(keys);
    }

    /// Open a file chooser and attach whatever is picked.
    pub fn connect_attach(&self, parent: &impl IsA<gtk::Window>) {
        let parent = parent.clone().upcast::<gtk::Window>();
        let attachments = Rc::clone(&self.attachments);
        let strip = self.attachments_box.clone();
        self.attach_button.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::builder().title("Attach Files").build();
            let attachments = Rc::clone(&attachments);
            let strip = strip.clone();
            dialog.open_multiple(Some(&parent), gtk::gio::Cancellable::NONE, move |result| {
                match result {
                    Ok(files) => {
                        let paths: Vec<std::path::PathBuf> = (0..files.n_items())
                            .filter_map(|i| files.item(i))
                            .filter_map(|o| o.downcast::<gtk::gio::File>().ok())
                            .filter_map(|f| f.path())
                            .collect();
                        add_paths(&attachments, &strip, &paths);
                    }
                    Err(e) => tracing::debug!(error = %e, "attach dialog dismissed"),
                }
            });
        });
    }

    /// Take the pending attachments, clearing the strip.
    pub fn take_attachments(&self) -> Vec<crate::attachment::Attachment> {
        let taken = std::mem::take(&mut *self.attachments.borrow_mut());
        refresh_strip(&self.attachments, &self.attachments_box);
        taken
    }

    /// Put attachments back on the strip.
    ///
    /// The counterpart to [`Self::take_attachments`], for a submission that
    /// was taken apart and then refused: the user's attachments must not
    /// disappear just because the message was not sent.
    pub fn restore_attachments(&self, attachments: Vec<crate::attachment::Attachment>) {
        *self.attachments.borrow_mut() = attachments;
        refresh_strip(&self.attachments, &self.attachments_box);
    }

    /// Pending attachments, without consuming them.
    /// Paste through the real clipboard path, for the self-test.
    ///
    /// Drives the same decision the Ctrl+V handler makes, so the threshold
    /// and the staging are exercised rather than reimplemented in the test.
    pub fn paste_text(&self, text: &str) {
        if crate::long_text::is_long(text) {
            let index = self
                .attachments
                .borrow()
                .iter()
                .filter(|a| a.is_pasted())
                .count()
                + 1;
            self.attachments
                .borrow_mut()
                .push(crate::attachment::Attachment::from_pasted_text(index, text));
            refresh_strip(&self.attachments, &self.attachments_box);
        } else {
            self.entry.buffer().insert_at_cursor(text);
        }
    }

    /// How many staged chips drew a real thumbnail, for the self-test.
    pub fn attachment_thumbnails(&self) -> usize {
        fn count(w: &gtk::Widget) -> usize {
            let mut found = usize::from(
                w.downcast_ref::<gtk::Image>()
                    .is_some_and(|i| i.paintable().is_some()),
            );
            let mut child = w.first_child();
            while let Some(c) = child {
                found += count(&c);
                child = c.next_sibling();
            }
            found
        }
        let mut total = 0;
        let mut child = self.attachments_box.first_child();
        while let Some(c) = child {
            total += count(&c);
            child = c.next_sibling();
        }
        total
    }

    /// What the staged attachment chips say, for the self-test.
    pub fn attachment_labels(&self) -> Vec<String> {
        self.attachments
            .borrow()
            .iter()
            .map(|a| {
                if a.is_pasted() {
                    crate::attachment::pasted_label(a.text_length(), a.text_lines())
                } else {
                    a.display_name()
                }
            })
            .collect()
    }

    pub fn attachment_count(&self) -> usize {
        self.attachments.borrow().len()
    }

    /// Number of turn widgets currently rendered.
    ///
    /// Used by the self-test to check the view really tracks the model;
    /// `rows` is the view's own bookkeeping, so this also catches it drifting
    /// out of step with the widget tree.
    pub fn rendered_rows(&self) -> usize {
        self.rows.borrow().len()
    }

    /// Every label in the rendered transcript, flattened.
    ///
    /// Lets the self-test assert that tool names, arguments and output
    /// actually reached the widget tree — the layer unit tests cannot see.
    /// Labels of every button in the transcript, for the self-test.
    pub fn transcript_buttons(&self) -> Vec<String> {
        fn walk(w: &gtk::Widget, out: &mut Vec<String>) {
            if let Some(button) = w.downcast_ref::<gtk::Button>() {
                if let Some(label) = button.label() {
                    out.push(label.to_string());
                }
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                walk(&c, out);
                child = c.next_sibling();
            }
        }
        let mut out = Vec::new();
        for row in self.rows.borrow().iter() {
            walk(row, &mut out);
        }
        out
    }

    /// Press a transcript button by label, for the self-test.
    pub fn click_transcript_button(&self, label: &str) -> bool {
        fn find(w: &gtk::Widget, label: &str) -> Option<gtk::Button> {
            if let Some(button) = w.downcast_ref::<gtk::Button>() {
                if button.label().is_some_and(|l| l == label) {
                    return Some(button.clone());
                }
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                if let Some(found) = find(&c, label) {
                    return Some(found);
                }
                child = c.next_sibling();
            }
            None
        }
        // The button is found first and the borrow dropped before clicking:
        // the handler submits, which applies a change to the transcript and
        // takes `rows` mutably. Holding the shared borrow across the click
        // panics.
        let found = self.rows.borrow().iter().find_map(|row| find(row, label));
        match found {
            Some(button) => {
                button.emit_clicked();
                true
            }
            None => false,
        }
    }

    pub fn rendered_text(&self) -> Vec<String> {
        let mut out = Vec::new();
        for widget in self.rows.borrow().iter() {
            collect_labels(widget, &mut out);
        }
        out
    }

    /// Titles of every expander row in the transcript (tool calls, reasoning).
    ///
    /// `rendered_text` deliberately skips these to avoid double-counting, so
    /// the self-test needs its own way to see them.
    /// Actual and requested composer height, for the self-test.
    /// Height the composer asks the window for.
    ///
    /// The *natural* height of whatever sits in the composer card, measured
    /// rather than read from an allocation: that is what decides how much of
    /// the window the composer takes, and it is defined even before a layout
    /// pass has run.
    pub fn entry_height(&self) -> i32 {
        let widget: gtk::Widget = match self.entry.parent() {
            Some(p) if p.is::<gtk::ScrolledWindow>() => p,
            _ => self.entry.clone().upcast(),
        };
        let (_, natural, _, _) = widget.measure(gtk::Orientation::Vertical, -1);
        natural
    }

    /// Expand every expander row, for the self-test.
    pub fn expand_all(&self) {
        fn walk(widget: &gtk::Widget) {
            if let Some(row) = widget.downcast_ref::<adw::ExpanderRow>() {
                row.set_expanded(true);
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                walk(&c);
                child = c.next_sibling();
            }
        }
        for widget in self.rows.borrow().iter() {
            walk(widget);
        }
    }

    pub fn expander_titles(&self) -> Vec<String> {
        fn walk(widget: &gtk::Widget, out: &mut Vec<String>) {
            if let Some(row) = widget.downcast_ref::<adw::ExpanderRow>() {
                out.push(row.title().to_string());
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                walk(&c, out);
                child = c.next_sibling();
            }
        }
        let mut out = Vec::new();
        for widget in self.rows.borrow().iter() {
            walk(widget, &mut out);
        }
        out
    }

    /// Attach files directly, used by the self-test driver.
    pub fn attach_paths(&self, paths: &[std::path::PathBuf]) {
        add_paths(&self.attachments, &self.attachments_box, paths);
    }

    /// Current composer text, trimmed. `None` when empty.
    pub fn take_input(&self) -> Option<String> {
        let buffer = self.entry.buffer();
        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, false).trim().to_string();
        if text.is_empty() {
            return None;
        }
        buffer.set_text("");
        Some(text)
    }

    /// Replace the composer contents. Used by the self-test driver.
    pub fn set_input(&self, text: &str) {
        self.entry.buffer().set_text(text);
    }

    /// Hide the model controls, e.g. when no project is connected.
    pub fn hide_model_controls(&self) {
        self.model_button.set_visible(false);
        self.thinking_button.set_visible(false);
    }

    /// Allocated width of the composer row, for layout checks.
    pub fn composer_width(&self) -> i32 {
        self.entry.parent().map(|p| p.width()).unwrap_or(0)
    }

    /// Allocated width of the input itself.
    pub fn input_width(&self) -> i32 {
        self.entry.width()
    }

    /// Allocated height of the input area, for layout checks.
    pub fn input_height(&self) -> i32 {
        self.entry.height()
    }

    pub fn send_button_height(&self) -> i32 {
        self.send_button.height()
    }

    /// Allocated height of the whole composer card.
    pub fn composer_height(&self) -> i32 {
        self.entry.parent().map(|p| p.height()).unwrap_or(0)
    }

    /// Height the composer would request for `text`, for layout checks.
    ///
    /// Measures the request rather than the allocation, since a synthetic
    /// resize does not settle within one main-loop pass.
    pub fn requested_height_for(&self, text: &str) -> i32 {
        let previous = {
            let buffer = self.entry.buffer();
            let (s, e) = buffer.bounds();
            buffer.text(&s, &e, false).to_string()
        };
        self.entry.buffer().set_text(text);
        let height = self.entry.height_request();
        self.entry.buffer().set_text(&previous);
        height
    }

    /// Inset between a user turn's card edge and its text, for layout checks.
    pub fn user_card_padding(&self) -> String {
        for widget in self.rows.borrow().iter() {
            if !widget.has_css_class("card") {
                continue;
            }
            // Measure against the header label, not the inner box: GTK folds a
            // widget's margin into its own allocation, so the box and its
            // parent share bounds and the gap would read as zero.
            let Some(inner) = widget.first_child().and_then(|b| b.first_child()) else {
                continue;
            };
            let (Some(outer), Some(text)) = (
                widget.compute_bounds(&self.root),
                inner.compute_bounds(&self.root),
            ) else {
                continue;
            };
            return format!(
                "left={:.0} top={:.0} right={:.0} bottom={:.0}",
                text.x() - outer.x(),
                text.y() - outer.y(),
                (outer.x() + outer.width()) - (text.x() + text.width()),
                (outer.y() + outer.height()) - (text.y() + text.height()),
            );
        }
        "no user card found".into()
    }

    /// Horizontal position of each control, for layout checks.
    pub fn control_positions(&self) -> String {
        let at = |w: &gtk::Widget, name: &str| {
            let b = w.compute_bounds(&self.root);
            match b {
                Some(b) => format!("{name}@{:.0}..{:.0}", b.x(), b.x() + b.width()),
                None => format!("{name}@hidden"),
            }
        };
        format!(
            "{} {} {} {} {}",
            at(self.attach_button.upcast_ref(), "attach"),
            at(self.permission_button.upcast_ref(), "policy"),
            at(self.model_button.upcast_ref(), "model"),
            at(self.stop_button.upcast_ref(), "stop"),
            at(self.send_button.upcast_ref(), "send"),
        )
    }

    /// Whether the composer currently holds anything.
    pub fn has_input(&self) -> bool {
        let buffer = self.entry.buffer();
        let (start, end) = buffer.bounds();
        !buffer.text(&start, &end, false).trim().is_empty()
    }

    /// Trigger submit as if the Send button were clicked.
    pub fn emit_submit(&self) {
        self.send_button.emit_clicked();
    }

    /// Run `f` when the user submits (Send, or Enter without Shift).
    /// Put `text` in the composer and send it, as pressing Enter would.
    ///
    /// Used by the "Continue" affordance on a reply that stopped at the output
    /// limit: the user does not have to work out what happened and type it.
    pub fn submit_text(&self, text: &str) {
        self.entry.buffer().set_text(text);
        self.send_button.emit_clicked();
    }

    /// Connect the "Send again" action offered on a message that failed.
    pub fn connect_retry<F: Fn(String) + 'static>(&self, f: F) {
        self.on_retry.replace(Some(std::rc::Rc::new(f)));
    }

    /// Connect the "Continue" action offered on a truncated reply.
    /// Run `f` when the queued-message count is clicked.
    pub fn connect_recall_queue<F: Fn() + 'static>(&self, f: F) {
        self.on_recall_queue
            .borrow_mut()
            .replace(std::rc::Rc::new(f));

        let handler = self.on_recall_queue.clone();
        let click = gtk::GestureClick::new();
        click.connect_released(move |_, _, _, _| {
            let callback = handler.borrow().clone();
            if let Some(callback) = callback {
                callback();
            }
        });
        self.status.add_controller(click);
    }

    pub fn connect_continue<F: Fn() + 'static>(&self, f: F) {
        self.on_continue.replace(Some(std::rc::Rc::new(f)));
    }

    pub fn connect_submit<F: Fn() + Clone + 'static>(&self, f: F) {
        self.send_button.connect_clicked({
            let f = f.clone();
            move |_| f()
        });

        // Enter sends; Shift+Enter inserts a newline.
        let keys = gtk::EventControllerKey::new();
        let popover = self.command_popover.clone();
        keys.connect_key_pressed(move |_, key, _, modifier| {
            // Escape dismisses the completion list without touching the text.
            // The popover is `autohide(false)` — so it never steals focus —
            // which also means it will not close itself.
            if key == gtk::gdk::Key::Escape && popover.is_visible() {
                popover.popdown();
                return glib::Propagation::Stop;
            }
            let is_enter = matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter);
            if is_enter && !modifier.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                popover.popdown();
                f();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.entry.add_controller(keys);
    }

    /// The composer's current text, uninterpreted.
    pub fn input_text(&self) -> String {
        let buffer = self.entry.buffer();
        let (start, end) = buffer.bounds();
        buffer.text(&start, &end, false).to_string()
    }

    /// Show completions for what is being typed, or hide the popover.
    ///
    /// Takes already-resolved completions rather than the registry: deciding
    /// *what* matches is `pi-client`'s job and is unit tested there, so this
    /// is only rendering.
    pub fn show_completions(&self, completions: Option<Vec<(String, Option<String>)>>) {
        self.show_completion_rows(completions, "/", "No matching command")
    }

    /// Show `@` file completions, or hide the popover.
    ///
    /// Shares the command popover: two popovers over one entry would need
    /// rules about which wins, and only one kind of reference can be under
    /// the cursor at a time.
    pub fn show_file_completions(&self, completions: Option<Vec<(String, Option<String>)>>) {
        self.show_completion_rows(completions, "@", "No matching file")
    }

    fn show_completion_rows(
        &self,
        completions: Option<Vec<(String, Option<String>)>>,
        prefix: &str,
        empty_label: &str,
    ) {
        let Some(completions) = completions else {
            self.command_popover.popdown();
            return;
        };

        while let Some(child) = self.command_list.first_child() {
            self.command_list.remove(&child);
        }
        self.command_names.borrow_mut().clear();

        if completions.is_empty() {
            // Say so rather than hiding: a silent popover looks the same as a
            // valid command, which is how a typo reaches submission.
            let row = adw::ActionRow::builder()
                .title(empty_label)
                .css_classes(["dim-label"])
                .build();
            self.command_list.append(&row);
        } else {
            for (name, description) in &completions {
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&format!("{prefix}{name}")))
                    .activatable(true)
                    .build();
                if let Some(d) = description {
                    row.set_subtitle(&glib::markup_escape_text(d));
                }
                self.command_list.append(&row);
                self.command_names.borrow_mut().push(name.clone());
            }
        }

        self.command_popover.popup();
    }

    /// True while the completion popover is on screen.
    pub fn completions_visible(&self) -> bool {
        self.command_popover.is_visible()
    }

    /// Completions currently offered, for the self-test.
    pub fn completion_names(&self) -> Vec<String> {
        self.command_names.borrow().clone()
    }

    pub fn hide_completions(&self) {
        self.command_popover.popdown();
    }

    /// Replace the composer's text with `name`'s invocation, ready for args.
    pub fn accept_completion(&self, name: &str) {
        // Routed through the deferred path for the same reason: this also
        // runs inside `row-activated`.
        let text = format!("/{name} ");
        let end = text.len();
        self.set_input_with_cursor(&text, end);
    }

    /// Where the cursor is, as a byte offset into `input_text`.
    ///
    /// A byte offset because the completion rules work on `&str`; GTK counts
    /// characters, so the two have to be converted rather than assumed equal.
    pub fn cursor_offset(&self) -> usize {
        let buffer = self.entry.buffer();
        let iter = buffer.iter_at_mark(&buffer.get_insert());
        let chars = iter.offset() as usize;
        self.input_text()
            .char_indices()
            .nth(chars)
            .map(|(i, _)| i)
            .unwrap_or_else(|| self.input_text().len())
    }

    /// Replace the text and put the cursor at `offset` bytes.
    pub fn set_input_with_cursor(&self, text: &str, offset: usize) {
        // Deferred, because this is called from `row-activated` while GTK is
        // still inside the row that was clicked. Setting the text fires
        // `changed`, which rebuilds the completion list and removes that very
        // row — destroying a widget mid-signal, which crashes.
        //
        // Dismissing the popover first is not enough: `changed` still runs.
        let buffer = self.entry.buffer();
        let entry = self.entry.clone();
        let popover = self.command_popover.clone();
        let text = text.to_string();
        let offset = offset.min(text.len());
        glib::idle_add_local_once(move || {
            buffer.set_text(&text);
            let chars = text[..offset].chars().count() as i32;
            let iter = buffer.iter_at_offset(chars);
            buffer.place_cursor(&iter);
            entry.grab_focus();
            // After the text, not before: setting it fires `changed`, which
            // reopens the popover for whatever is now under the cursor.
            popover.popdown();
        });
    }

    /// Activate a completion row, as a click would. For the self-test.
    pub fn activate_completion_row(&self, index: i32) {
        if let Some(row) = self.command_list.row_at_index(index) {
            self.command_list
                .emit_by_name::<()>("row-activated", &[&row]);
        }
    }

    /// Run `f` when a completion row is activated.
    pub fn connect_completion_picked<F: Fn(String) + 'static>(&self, f: F) {
        let names = self.command_names.clone();
        self.command_list.connect_row_activated(move |_, row| {
            if let Some(name) = names.borrow().get(row.index() as usize) {
                f(name.clone());
            }
        });
    }

    /// Run `f` whenever the composer's text changes.
    pub fn connect_input_changed<F: Fn() + 'static>(&self, f: F) {
        self.entry.buffer().connect_changed(move |_| f());
    }

    pub fn connect_stop<F: Fn() + 'static>(&self, f: F) {
        self.stop_button.connect_clicked(move |_| f());
    }

    /// Run `f` when the user asks to interrupt the running shell command.
    pub fn connect_stop_tool<F: Fn() + 'static>(&self, f: F) {
        self.stop_tool_button.connect_clicked(move |_| f());
    }

    /// Set the approval control's text, leaving its shield in place.
    ///
    /// `MenuButton::set_label` replaces the whole child, which would discard
    /// the icon; the label is held separately for that reason.
    pub fn set_permission_label(&self, text: &str) {
        self.permission_label.set_text(text);
    }

    /// Put the "Start a chat" placeholder up.
    ///
    /// Also called when the view is built, not only from `rebuild`: selecting
    /// a project shows a session that has never been rendered — no `Reset`
    /// has run — which left a blank area with nothing to say what it was or
    /// where to type.
    fn show_empty_state(&self) {
        if self.empty_state.borrow().is_some() {
            return;
        }
        let placeholder = adw::StatusPage::builder()
            .icon_name("chat-bubbles-text-symbolic")
            .title("Start a chat")
            .description("Type a message below to begin.")
            .vexpand(true)
            .build();
        self.list.append(&placeholder);
        self.empty_state.replace(Some(placeholder.upcast()));
    }

    /// Whether the "Start a chat" placeholder is on screen.
    pub fn empty_state_shown(&self) -> bool {
        self.empty_state.borrow().is_some()
    }

    /// Whether the interrupt-command button is offered.
    pub fn stop_tool_visible(&self) -> bool {
        self.stop_tool_button.is_visible()
    }

    pub fn focus_input(&self) {
        self.entry.grab_focus();
    }

    /// Apply one incremental change from the conversation model.
    pub fn apply(&self, conversation: &Conversation, change: &Change) {
        // Read, not inferred: `following` is explicit state, so it no longer
        // matters whether this is asked before or after the change. The old
        // version sampled the scrollbar and had to be sampled *before*,
        // because adding a row grows the extent and the new content then
        // reads as a gap the user never created. Measured: the first
        // reasoning block added 72px at once, past the tolerance, and
        // following stopped for the rest of the reply.
        let was_following = self.following.get();

        match change {
            Change::None => return,
            Change::Reset => self.rebuild(conversation),
            Change::Appended(idx) => {
                // The first message clears the placeholder. Only `rebuild`
                // would otherwise remove it, and an append does not go
                // through there, so it would sit above the conversation.
                if let Some(placeholder) = self.empty_state.take() {
                    self.list.remove(&placeholder);
                }
                if let Some(turn) = conversation.turns().get(*idx) {
                    set_render_turn(*idx);
                    let widget = turn_widget(
                        turn,
                        self.on_continue.borrow().as_ref(),
                        self.on_retry.borrow().as_ref(),
                    );
                    self.list.append(&widget);
                    self.rows.borrow_mut().push(widget);
                }
            }
            Change::Updated(idx) => {
                // An update to a turn above the window has no widget. That is
                // normal for an elided turn, but it is also what a lost reply
                // looks like, so say which.
                if *idx < self.first_row.get() {
                    tracing::debug!(
                        idx,
                        first_row = self.first_row.get(),
                        "update to an elided turn; not rendered"
                    );
                }
                self.replace_row(conversation, *idx)
            }
            Change::RunState => {}
        }
        self.update_run_state(conversation);

        // Only follow the output when the user is already at the bottom.
        // Scrolling unconditionally made it impossible to read back over a
        // reply while it was still being written: every delta yanked the view
        // down again. A reset is the exception — a different chat opens at
        // its end, wherever the previous one was scrolled to.
        // A reset opens a chat at its end, and re-arms following: a chat the
        // user just opened is one they want to watch.
        if matches!(change, Change::Reset) {
            self.following.set(true);
        }
        if matches!(change, Change::Reset) || was_following {
            self.scroll_to_bottom();
        }
    }

    /// All text rendered in the visible rows, for the self-test.
    pub fn visible_text(&self) -> String {
        fn walk(w: &gtk::Widget, out: &mut String) {
            if let Some(label) = w.downcast_ref::<gtk::Label>() {
                out.push_str(&label.text());
                out.push('\n');
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                walk(&c, out);
                child = c.next_sibling();
            }
        }
        let mut out = String::new();
        for row in self.rows.borrow().iter() {
            walk(row, &mut out);
        }
        out
    }

    /// Whether the busy indicator is showing, for the self-test.
    pub fn busy_visible(&self) -> bool {
        self.busy_spinner.is_visible()
    }

    /// Every download bar's fraction, in row order, for the self-test.
    ///
    /// Read off the real widgets rather than off the model: the model being
    /// right is already covered by unit tests, while a bar that never
    /// reaches the row is exactly the fault they cannot see.
    pub fn download_fractions(&self) -> Vec<f64> {
        fn walk(w: &gtk::Widget, out: &mut Vec<f64>) {
            if let Some(bar) = w.downcast_ref::<gtk::ProgressBar>() {
                out.push(bar.fraction());
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                walk(&c, out);
                child = c.next_sibling();
            }
        }
        let mut out = Vec::new();
        for row in self.rows.borrow().iter() {
            walk(row, &mut out);
        }
        out
    }

    /// Visible row count and window offset, for the self-test.
    pub fn row_window(&self) -> (usize, usize) {
        (self.first_row.get(), self.rows.borrow().len())
    }

    /// Run `f` when the query changes.
    pub fn connect_search_changed<F: Fn(String) + 'static>(&self, f: F) {
        self.search_entry
            .connect_search_changed(move |entry| f(entry.text().to_string()));
    }

    /// Run `f(forward)` for the next/previous buttons.
    pub fn connect_search_step<F: Fn(bool) + 'static>(&self, f: F) {
        let forward = std::rc::Rc::new(f);
        self.search_next.connect_clicked({
            let forward = forward.clone();
            move |_| forward(true)
        });
        self.search_prev.connect_clicked(move |_| forward(false));
    }

    /// Run `f` when the close button is pressed.
    pub fn connect_search_closed<F: Fn() + 'static>(&self, f: F) {
        self.search_close.connect_clicked(move |_| f());
    }

    /// Run `f` when Escape is pressed in the search entry.
    pub fn connect_search_escape<F: Fn() + 'static>(&self, f: F) {
        let controller = gtk::EventControllerKey::new();
        let open = self.search_bar.clone();
        controller.connect_key_pressed(move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape && open.is_visible() {
                f();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.search_entry.add_controller(controller);
    }

    /// Open the search bar and focus it.
    pub fn open_search(&self) {
        self.search_bar.set_visible(true);
        self.search_entry.grab_focus();
    }

    /// Close the search bar and put the window back at the tail.
    pub fn close_search(&self, conversation: &Conversation) {
        self.search_bar.set_visible(false);
        self.search_entry.set_text("");
        set_highlight(None);
        set_current_match(None);
        self.search_hits.borrow_mut().clear();
        self.search_current.set(0);
        self.search_count.set_label("");
        // Back to the tail: leaving the window parked mid-history after a
        // search would strand the reader away from the newest output.
        self.anchor.set(None);
        self.following.set(true);
        self.rebuild(conversation);
        self.scroll_to_bottom();
    }

    pub fn search_visible(&self) -> bool {
        self.search_bar.is_visible()
    }

    /// Set the query without a keystroke, for the self-test.
    pub fn set_search_text(&self, text: &str) {
        self.search_entry.set_text(text);
    }

    /// Whether the row at `index` is inside the visible part of the scroller.
    ///
    /// The question the feature is actually judged on: the window may contain
    /// the match while the viewport is scrolled somewhere else inside it.
    pub fn row_in_viewport(&self, index: usize) -> bool {
        let Some(widget) = self.rows.borrow().get(index).cloned() else {
            return false;
        };
        let Some(bounds) = widget.compute_bounds(&self.list) else {
            return false;
        };
        let adj = self.scroller.vadjustment();
        let top = bounds.y() as f64;
        let bottom = top + bounds.height() as f64;
        top < adj.value() + adj.page_size() && bottom > adj.value()
    }

    /// Labels carrying a search highlight, for the self-test.
    pub fn highlighted_labels(&self) -> usize {
        fn walk(w: &gtk::Widget) -> usize {
            let mut n = usize::from(
                w.downcast_ref::<gtk::Label>()
                    .and_then(|l| l.attributes())
                    .is_some(),
            );
            let mut c = w.first_child();
            while let Some(child) = c {
                n += walk(&child);
                c = child.next_sibling();
            }
            n
        }
        self.rows.borrow().iter().map(walk).sum()
    }

    /// Where the transcript is scrolled to, for persisting.
    pub fn scroll_value(&self) -> f64 {
        self.scroller.vadjustment().value()
    }

    /// Put the transcript back where it was.
    ///
    /// Deferred like the search scroll: the rows have no height until the
    /// layout pass, so setting the adjustment now would be clamped to zero.
    pub fn restore_scroll(&self, value: f64) {
        if value <= 0.0 {
            return;
        }
        let adj = self.scroller.vadjustment();
        let attempts = std::cell::Cell::new(0u8);
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            attempts.set(attempts.get() + 1);
            let reachable = adj.upper() - adj.page_size();
            if reachable <= 0.0 {
                return if attempts.get() < 10 {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                };
            }
            // Clamped: the chat may have shrunk since, and a stored value
            // past the end would otherwise leave the view at the bottom
            // without saying so.
            adj.set_value(value.min(reachable));
            glib::ControlFlow::Break
        });
    }

    /// How many spans the last render drew as the current match.
    ///
    /// One when the search is on a hit, zero otherwise. A count of zero while
    /// stepping is the bug where the control looks like it does nothing.
    pub fn current_marks(&self) -> usize {
        CURRENT_MARKED.get()
    }

    /// Whether every highlight range in the rendered rows selects exactly
    /// `query`.
    ///
    /// The visual bug this guards against: attribute indices are bytes, so a
    /// character offset shifts the mark along in any non-ASCII text. Checking
    /// the sliced text is the only way to see that from a test.
    pub fn highlights_select(&self, query: &str) -> bool {
        fn walk(w: &gtk::Widget, query: &str, out: &mut bool, seen: &mut usize) {
            if let Some(label) = w.downcast_ref::<gtk::Label>() {
                if let Some(attributes) = label.attributes() {
                    let text = label.text().to_string();
                    for attribute in attributes.attributes() {
                        let (start, end) = (
                            attribute.start_index() as usize,
                            attribute.end_index() as usize,
                        );
                        *seen += 1;
                        let sliced = text.get(start..end).unwrap_or("<out of bounds>");
                        if sliced != query {
                            *out = false;
                        }
                    }
                }
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                walk(&child, query, out, seen);
                c = child.next_sibling();
            }
        }
        let mut ok = true;
        let mut seen = 0;
        for row in self.rows.borrow().iter() {
            walk(row, query, &mut ok, &mut seen);
        }
        ok && seen > 0
    }

    /// How many "copy this reply" buttons are inside each rendered row.
    ///
    /// One per assistant turn: rendered twice, it appears at the top and the
    /// bottom of the same reply.
    pub fn copy_button_counts(&self) -> Vec<usize> {
        fn count(w: &gtk::Widget) -> usize {
            let mut n = usize::from(
                w.downcast_ref::<gtk::Button>()
                    .and_then(|b| b.tooltip_text())
                    .is_some_and(|t| t == "Copy this reply"),
            );
            let mut c = w.first_child();
            while let Some(child) = c {
                n += count(&child);
                c = child.next_sibling();
            }
            n
        }
        self.rows.borrow().iter().map(count).collect()
    }

    /// Diagnostic for the self-test: allocation and scroll state.
    pub fn scroll_report(&self) -> String {
        let adj = self.scroller.vadjustment();
        let allocated = self
            .rows
            .borrow()
            .iter()
            .map(|w| w.height())
            .collect::<Vec<_>>();
        format!(
            "value={:.0} page={:.0} upper={:.0} rows_allocated={} first_h={:?}",
            adj.value(),
            adj.page_size(),
            adj.upper(),
            allocated.iter().filter(|h| **h > 0).count(),
            allocated.first(),
        )
    }

    /// The count label, for the self-test.
    pub fn search_status(&self) -> String {
        self.search_count.text().to_string()
    }

    pub fn search_hit_count(&self) -> usize {
        self.search_hits.borrow().len()
    }

    pub fn search_text(&self) -> String {
        self.search_entry.text().to_string()
    }

    /// Run `query` over `texts` and show the first hit.
    ///
    /// `texts` is one entry per turn of the *whole* conversation, not the
    /// rendered window: only `VISIBLE_TURNS` exist as widgets, and searching
    /// those would miss everything older.
    pub fn run_search(&self, conversation: &Conversation, texts: &[String], case_sensitive: bool) {
        let query = crate::search::Query::new(self.search_text(), case_sensitive);
        let hits = crate::search::find(texts, &query);
        let total = hits.len();
        self.search_hits.replace(hits);
        self.search_current.set(0);
        self.update_search_label();

        if total == 0 {
            self.search_count
                .set_label(if query.is_empty() { "" } else { "No matches" });
            return;
        }
        self.show_hit(conversation, 0);
    }

    /// Move to the next (`forward`) or previous match, wrapping.
    pub fn step_search(&self, conversation: &Conversation, forward: bool) {
        let total = self.search_hits.borrow().len();
        if total == 0 {
            return;
        }
        let current = self.search_current.get();
        // Wrapping rather than stopping: at the last match, "next" going
        // dead would read as the search having failed.
        let next = if forward {
            (current + 1) % total
        } else {
            (current + total - 1) % total
        };
        self.show_hit(conversation, next);
    }

    fn update_search_label(&self) {
        let total = self.search_hits.borrow().len();
        if total == 0 {
            return;
        }
        self.search_count
            .set_label(&format!("{} / {total}", self.search_current.get() + 1));
    }

    fn show_hit(&self, conversation: &Conversation, index: usize) {
        let Some(hit) = self.search_hits.borrow().get(index).cloned() else {
            return;
        };
        self.search_current.set(index);
        self.update_search_label();

        // Highlighted as part of the rebuild, so every occurrence in the
        // rendered window is marked. The current one is drawn in a stronger
        // colour: without that, stepping between two matches already on
        // screen changes nothing visible and the button looks broken.
        set_highlight(Some(&self.search_text()));
        set_current_match(Some((hit.turn, hit.offset)));

        // Anchored, then rebuilt: the matched turn may not be rendered at all,
        // so this is a window move rather than a scroll.
        self.anchor.set(Some(hit.turn));
        self.following.set(false);
        self.rebuild(conversation);
        // Into view within the rebuilt list.
        if let Some(row) = hit.turn.checked_sub(self.first_row.get()) {
            if let Some(widget) = self.rows.borrow().get(row).cloned() {
                self.scroll_to_widget(widget);
            }
        }
    }

    /// Scroll just enough that `widget` is visible.
    ///
    /// Deferred to the next main-loop pass. Measuring straight after a
    /// rebuild finds nothing to measure: the rows have no allocation until
    /// the layout pass runs, so `compute_bounds` yields nothing and the
    /// scroll silently does not happen — which is exactly what "it does not
    /// take me to the match" looks like.
    ///
    /// Deliberately not centred: a match is read with the lines around it,
    /// and centring pushes the start of a turn off the top.
    fn scroll_to_widget(&self, widget: gtk::Widget) {
        let widget = std::rc::Rc::new(widget);
        let scroller = self.scroller.clone();
        let list = self.list.clone();
        let attempts = std::cell::Cell::new(0u8);
        // A timeout rather than an idle: an idle callback can run repeatedly
        // before the layout pass, so four "attempts" can all see an
        // unallocated widget and give up. Measured — with `idle_add_local`
        // the scroll happened in two runs out of three.
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            attempts.set(attempts.get() + 1);
            let adj = scroller.vadjustment();
            let Some(bounds) = widget.compute_bounds(&list) else {
                // Not laid out yet; try again next pass, a bounded number of
                // times so a widget that never allocates cannot spin here.
                return if attempts.get() < 10 {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                };
            };
            let top = bounds.y() as f64;
            let bottom = top + bounds.height() as f64;
            let visible_top = adj.value();
            let visible_bottom = visible_top + adj.page_size();

            if top < visible_top {
                adj.set_value(top);
            } else if bottom > visible_bottom {
                adj.set_value((bottom - adj.page_size()).max(0.0));
            }
            glib::ControlFlow::Break
        });
    }

    /// A dim caption row used for the elision notices.
    fn note_row(&self, text: &str) -> gtk::Widget {
        let note = gtk::Label::builder()
            .label(text)
            .css_classes(["dim-label", "caption"])
            .margin_top(6)
            .margin_bottom(6)
            .build();
        self.list.append(&note);
        note.upcast()
    }

    fn rebuild(&self, conversation: &Conversation) {
        let started = std::time::Instant::now();
        let mut rows = self.rows.borrow_mut();
        for widget in rows.drain(..) {
            self.list.remove(&widget);
        }

        // Only the tail is built. A long chat costs hundreds of widgets, each
        // with its own markdown pass, and that runs on the UI thread:
        // measured at 544ms for 887 turns, which is the lag when switching
        // chats. Everything above the window is off-screen anyway.
        let turns = conversation.turns();
        let first = match self.anchor.take() {
            // Anchored by a search hit: show around it rather than the tail.
            Some(turn) => crate::search::window_anchor(turn, VISIBLE_TURNS, turns.len()),
            None => turns.len().saturating_sub(VISIBLE_TURNS),
        };
        self.first_row.set(first);

        // The window does not always end at the newest turn any more: a
        // search hit moves it, and then the note has to say what is below as
        // well, or the transcript silently appears to stop mid-conversation.
        //
        // Each note sits on its own side, since "N earlier" at the bottom
        // reads as a caption on the wrong thing.
        CURRENT_MARKED.set(0);
        let end = (first + VISIBLE_TURNS).min(turns.len());
        let hidden_after = turns.len().saturating_sub(end);

        if first > 0 {
            self.elision_note.replace(Some(
                self.note_row(&format!("{first} earlier messages not shown")),
            ));
        } else if let Some(note) = self.elision_note.take() {
            self.list.remove(&note);
        }

        // A new chat is otherwise a blank area with no hint that the composer
        // below is where to begin, so say so.
        if let Some(previous) = self.empty_state.take() {
            self.list.remove(&previous);
        }
        if turns.is_empty() {
            self.show_empty_state();
        }

        // Only the window, not everything from `first` onward: anchoring on a
        // search hit four hundred turns back would otherwise build the whole
        // remaining transcript.
        for (offset, turn) in turns[first..end].iter().enumerate() {
            set_render_turn(first + offset);
            let widget = turn_widget(
                turn,
                self.on_continue.borrow().as_ref(),
                self.on_retry.borrow().as_ref(),
            );
            self.list.append(&widget);
            rows.push(widget);
        }

        if let Some(note) = self.trailing_note.take() {
            self.list.remove(&note);
        }
        if hidden_after > 0 {
            let note = self.note_row(&format!("{hidden_after} later messages not shown"));
            self.list.append(&note);
            self.trailing_note.replace(Some(note));
        }

        tracing::debug!(
            built = rows.len(),
            total = turns.len(),
            elapsed = ?started.elapsed(),
            "rebuilt transcript"
        );
    }

    fn replace_row(&self, conversation: &Conversation, idx: usize) {
        let Some(turn) = conversation.turns().get(idx) else {
            return;
        };
        let mut rows = self.rows.borrow_mut();
        // `rows` holds only the visible tail, so a conversation index has to
        // be shifted; an update to an elided turn has no widget to replace.
        let Some(row_idx) = idx.checked_sub(self.first_row.get()) else {
            return;
        };
        let Some(old) = rows.get(row_idx).cloned() else {
            // Out of sync (e.g. a load raced an update): rebuild instead of
            // rendering a half-correct transcript.
            //
            // Logged at warn, not silently repaired: a reply that only
            // appears after switching chats and back is this going wrong, and
            // without a record there is nothing to diagnose it from.
            tracing::warn!(
                idx,
                row_idx,
                first_row = self.first_row.get(),
                rows = rows.len(),
                turns = conversation.turns().len(),
                "transcript rows out of sync; rebuilding"
            );
            drop(rows);
            self.rebuild(conversation);
            return;
        };
        set_render_turn(idx);
        let new = turn_widget(
            turn,
            self.on_continue.borrow().as_ref(),
            self.on_retry.borrow().as_ref(),
        );
        self.list.insert_child_after(&new, Some(&old));
        self.list.remove(&old);

        // A replaced row that never gets allocated draws as nothing, which
        // is what "the reply only appeared after switching chats" looks
        // like. Not reproduced deterministically — timing-dependent, and
        // sampling it too early reports a false positive — so this records
        // it rather than claiming a fix.
        if self.following.get() {
            let (_, natural, _, _) = new.measure(gtk::Orientation::Vertical, -1);
            if natural > 0 && new.height() == 0 {
                tracing::debug!(
                    idx,
                    natural,
                    "replaced row not allocated yet while following"
                );
            }
        }

        rows[row_idx] = new;
    }

    fn update_run_state(&self, conversation: &Conversation) {
        let running = conversation.is_running();
        self.stop_button.set_visible(running);
        // Visible for the whole run, not only the silent part: it is the one
        // thing on screen that says the agent is still working.
        self.busy_spinner.set_visible(running);
        // A separate control, not a mode of Stop: aborting the run and
        // interrupting one shell command are different outcomes, and a button
        // that silently changed meaning would make the destructive one
        // reachable by muscle memory.
        self.stop_tool_button
            .set_visible(conversation.running_bash());
        self.send_button
            .set_tooltip_text(Some(if running { "Steer" } else { "Send" }));

        // A held message outranks both: it is the only one of the three
        // that says *why* nothing is happening.
        if let Some(note) = self.waiting_note.borrow().clone() {
            self.status.set_text(&note);
            self.status.set_visible(true);
            return;
        }

        let queued = conversation.queued();
        if queued.is_empty() {
            // A prompt that has been sent but produced nothing yet looks
            // exactly like an idle chat. Measured against a local qwen: 547ms
            // to `agent_start` and 14s to the first output, which is long
            // enough to read as "nothing happened".
            if conversation.is_awaiting_agent() {
                self.status.set_text("Working\u{2026}");
                self.status.set_visible(true);
            } else {
                self.status.set_visible(false);
            }
        } else {
            self.status.set_text(&format!(
                "{} message{} queued",
                queued.len(),
                if queued.len() == 1 { "" } else { "s" }
            ));
            self.status.set_visible(true);
        }
    }

    /// Explain that this chat is holding a message, or stop explaining.
    pub fn set_waiting_note(&self, note: Option<&str>) {
        *self.waiting_note.borrow_mut() = note.map(str::to_owned);
        match note {
            Some(text) => {
                self.status.set_text(text);
                self.status.set_visible(true);
            }
            None => self.status.set_visible(false),
        }
    }

    /// What the composer is saying about a held message, for the self-test.
    pub fn waiting_note(&self) -> Option<String> {
        self.waiting_note.borrow().clone()
    }

    /// Show a running chain's state and the actions it offers.
    ///
    /// `None` hides the bar: a chat with no chain in it should look exactly
    /// as it did before chains existed.
    pub fn set_chain_bar(&self, status: Option<(&str, Vec<(String, String)>)>) {
        while let Some(child) = self.chain_buttons.first_child() {
            self.chain_buttons.remove(&child);
        }
        let Some((label, actions)) = status else {
            self.chain_bar.set_visible(false);
            return;
        };
        self.chain_label.set_text(label);
        for (title, action) in actions {
            let button = gtk::Button::builder()
                .label(&title)
                .action_name(&action)
                .css_classes(["flat"])
                .build();
            self.chain_buttons.append(&button);
        }
        self.chain_bar.set_visible(true);
    }

    /// The chain bar's text and buttons, for the self-test.
    pub fn chain_bar(&self) -> Option<(String, Vec<String>)> {
        if !self.chain_bar.is_visible() {
            return None;
        }
        let mut labels = Vec::new();
        let mut child = self.chain_buttons.first_child();
        while let Some(widget) = child {
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                labels.push(button.label().map(|l| l.to_string()).unwrap_or_default());
            }
            child = widget.next_sibling();
        }
        Some((self.chain_label.text().to_string(), labels))
    }

    /// Say how many other chats in this project are still working.
    pub fn set_background_runs(&self, count: usize) {
        if count == 0 {
            self.background_status.set_visible(false);
            return;
        }
        self.background_status.set_text(&format!(
            "{count} other chat{} working",
            if count == 1 { "" } else { "s" }
        ));
        self.background_status.set_visible(true);
    }

    /// What that indicator says, for the self-test.
    pub fn background_runs_label(&self) -> Option<String> {
        self.background_status
            .is_visible()
            .then(|| self.background_status.text().to_string())
    }

    /// Width the transcript is laid out at, for the self-test.
    ///
    /// The details panel overlays the chat rather than taking width from it,
    /// because a width change re-wraps every built row — once per frame of
    /// the reveal animation. This is how that stays true.
    pub fn transcript_width(&self) -> i32 {
        self.scroller.width()
    }

    /// Row count and the last row's allocated height, for the self-test.
    ///
    /// A widget that exists but was never allocated draws as nothing, which
    /// is indistinguishable from missing text when only the label is read.
    pub fn row_heights(&self) -> (usize, i32) {
        let rows = self.rows.borrow();
        // Measured height, not allocated: a row scrolled out of view is
        // legitimately unallocated, and reading that as "drew as nothing"
        // would be a false positive.
        let last = rows.last().map(|w| {
            let (_, natural, _, _) = w.measure(gtk::Orientation::Vertical, -1);
            natural
        });
        (rows.len(), last.unwrap_or(-1))
    }

    /// Allocated height of the last row — what actually reached the screen.
    pub fn last_row_allocated_height(&self) -> i32 {
        self.rows.borrow().last().map(|w| w.height()).unwrap_or(-1)
    }

    /// Whether the view is pinned to the end of the transcript.
    pub fn is_following(&self) -> bool {
        self.following.get()
    }

    /// Go to the end and keep watching it, as the button does.
    pub fn jump_to_end(&self) {
        self.following.set(true);
        self.scroll_to_bottom();
    }

    /// Whether the jump-to-bottom button is currently offered.
    pub fn scroll_button_visible(&self) -> bool {
        self.scroll_down_button.is_visible()
    }

    /// Scroll the transcript, for the self-test (no pointer to drag with).
    pub fn scroll_to(&self, value: f64) {
        self.scroller.vadjustment().set_value(value);
    }

    /// The transcript's scroll extent, as `(value, upper - page_size)`.
    pub fn scroll_position(&self) -> (f64, f64) {
        let adj = self.scroller.vadjustment();
        (adj.value(), adj.upper() - adj.page_size())
    }

    fn scroll_to_bottom(&self) {
        // Defer: the new row has no allocation until the next layout pass, so
        // scrolling now would land short of the true bottom.
        //
        // One pass is not always enough. A row whose height depends on its own
        // content — a wrapped label, an expander — is measured after the first
        // allocation, which raises `upper` again; a single deferred scroll then
        // lands short. Measured on a long transcript: 84px short, enough to
        // leave the jump-to-bottom button showing when already at the end.
        //
        // So re-assert until the value stops moving, bounded so a transcript
        // that keeps growing cannot spin here.
        //
        // The retry also has to let go: if the user scrolls up while it is
        // still running, continuing would drag them straight back down. That
        // is now the `following` flag rather than a guess from the scroll
        // position — the old version compared distances and cancelled itself
        // whenever a block arrived in one piece.
        let adj = self.scroller.vadjustment();
        let attempts = std::cell::Cell::new(0u8);
        let following = self.following.clone();
        let last_scroll = self.last_scroll.clone();
        glib::idle_add_local(move || {
            if !following.get() {
                return glib::ControlFlow::Break;
            }
            let target = adj.upper() - adj.page_size();
            let settled = (adj.value() - target).abs() < 1.0;
            // Recorded before the move so the value-changed handler sees this
            // as our own scroll, not as the user jumping somewhere.
            last_scroll.set(target);
            adj.set_value(target);
            attempts.set(attempts.get() + 1);
            if settled || attempts.get() >= 4 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new()
    }
}

/// Walk a widget subtree, collecting label and expander-row text.
fn collect_labels(widget: &gtk::Widget, out: &mut Vec<String>) {
    // An ExpanderRow renders its title through an internal GtkLabel, so
    // collecting both would double-count it. Walk its children only.
    if widget.downcast_ref::<adw::ExpanderRow>().is_none() {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            let text = label.label().to_string();
            if !text.is_empty() {
                out.push(text);
            }
        }
    }

    let mut child = widget.first_child();
    while let Some(c) = child {
        collect_labels(&c, out);
        child = c.next_sibling();
    }
}

type Attachments = Rc<RefCell<Vec<crate::attachment::Attachment>>>;

/// Load and stage files, reporting any that cannot be attached.
fn add_paths(attachments: &Attachments, strip: &gtk::Box, paths: &[std::path::PathBuf]) {
    for path in paths {
        match crate::attachment::Attachment::load(path) {
            Ok(a) => {
                tracing::debug!(path = %path.display(), kind = ?a.kind, "attached");
                attachments.borrow_mut().push(a);
            }
            // Never a silent swallow: a file the user picked that cannot be
            // attached has to say why.
            Err(e) => tracing::error!(error = %e, path = %path.display(), "cannot attach"),
        }
    }
    refresh_strip(attachments, strip);
}

/// Rebuild the chip row from the staged attachments.
fn refresh_strip(attachments: &Attachments, strip: &gtk::Box) {
    while let Some(child) = strip.first_child() {
        strip.remove(&child);
    }

    let staged = attachments.borrow();
    strip.set_visible(!staged.is_empty());

    for (index, attachment) in staged.iter().enumerate() {
        let chip = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .css_classes(["card"])
            .build();

        // A thumbnail for an image, an icon for everything else. "Did I
        // attach the right screenshot?" is otherwise only answerable by
        // removing it and doing it again — the filename of a pasted image is
        // always `pasted-image.png`, so it answers nothing.
        let preview: gtk::Widget = match attachment
            .image_bytes()
            .and_then(|bytes| gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok())
        {
            Some(texture) => {
                // `GtkImage` with a pixel size, not `GtkPicture` with a size
                // request: a request is a *minimum*, and a picture's natural
                // size is the image's own — measured, a 256px icon made the
                // chip 256px tall and pushed the transcript off the window.
                // The same mistake the composer's height cap was built from.
                let image = gtk::Image::from_paintable(Some(&texture));
                image.set_pixel_size(THUMBNAIL_PX);
                image.set_margin_start(6);
                image.set_margin_top(2);
                image.set_margin_bottom(2);
                // Rounded, so it reads as part of the chip rather than as a
                // picture dropped on top of it.
                image.add_css_class("pig-thumbnail");
                image.upcast()
            }
            None => {
                let icon = if attachment.is_image() {
                    // An image whose bytes will not decode is still an
                    // image, and saying so is better than calling it text.
                    "image-missing-symbolic"
                } else if attachment.is_pasted() {
                    "edit-paste-symbolic"
                } else {
                    "text-x-generic-symbolic"
                };
                let image = gtk::Image::from_icon_name(icon);
                image.set_margin_start(6);
                image.upcast()
            }
        };
        chip.append(&preview);

        // A pasted block has no filename to show, so the chip says what it
        // is made of instead — otherwise "pasted-1" tells the user nothing
        // about which of two pastes they are about to remove.
        let (label, tooltip) = if attachment.is_pasted() {
            (
                crate::attachment::pasted_label(attachment.text_length(), attachment.text_lines()),
                attachment.preview(200),
            )
        } else {
            (
                attachment.display_name(),
                attachment.path.to_string_lossy().into_owned(),
            )
        };
        chip.append(
            &gtk::Label::builder()
                .label(glib::markup_escape_text(&label))
                // Middle for a filename, where the extension is half the
                // identity; end for a paste, where the label is a sentence
                // and the middle is the part that says how big it is —
                // measured, "Pasted text · 2…hars, 300 lines" hid exactly
                // the number it exists to show.
                .ellipsize(if attachment.is_pasted() {
                    gtk::pango::EllipsizeMode::End
                } else {
                    gtk::pango::EllipsizeMode::Middle
                })
                .max_width_chars(if attachment.is_pasted() { 32 } else { 24 })
                .tooltip_text(tooltip)
                .build(),
        );

        let remove = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Remove")
            .css_classes(["flat", "circular"])
            .build();
        let attachments = Rc::clone(attachments);
        let strip_ref = strip.clone();
        remove.connect_clicked(move |_| {
            // Index stays valid because the strip is rebuilt after every edit.
            if index < attachments.borrow().len() {
                attachments.borrow_mut().remove(index);
            }
            refresh_strip(&attachments, &strip_ref);
        });
        chip.append(&remove);

        strip.append(&chip);
    }
}

/// Render one turn.
/// Extra actions a turn can offer, passed in rather than reached for.
///
/// `turn_widget` is a free function so it can be called from three places;
/// giving it the callback keeps it that way.
pub type OnContinue = std::rc::Rc<dyn Fn()>;

/// Called with the text of a message that failed to send.
pub type OnRetry = std::rc::Rc<dyn Fn(String)>;

/// A callback that can be set after the view is built.
///
/// The controller has to exist when the widget does, but the handler needs
/// the `Ui`, which does not exist yet at that point.
pub type SharedCallback = std::rc::Rc<std::cell::RefCell<Option<OnContinue>>>;

fn turn_widget(
    turn: &Turn,
    on_continue: Option<&OnContinue>,
    on_retry: Option<&OnRetry>,
) -> gtk::Widget {
    // Roomier than the 6px used elsewhere: consecutive code blocks, tool rows
    // and paragraphs are all boxed, and at 6px they read as one block.
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(BLOCK_SPACING)
        .build();

    // "You" and "Assistant" are not labelled: the card styling and alignment
    // already say whose turn it is, so the words were noise repeated down the
    // whole transcript. "System" stays — that one is not obvious.
    if turn.role == Role::System {
        container.append(
            &gtk::Label::builder()
                .label("System")
                .xalign(0.0)
                .css_classes(["heading", "dim-label"])
                .build(),
        );
    }

    for block in &turn.blocks {
        if matches!(block, Block::Thinking(_)) && !thinking_shown() {
            continue;
        }
        // Only the user's own text is folded. An assistant reply is the
        // answer — hiding it behind an expander would be hiding the thing
        // being read — whereas a pasted file is input the model needs and
        // the reader does not.
        if turn.role == Role::User {
            if let Block::Text(text) = block {
                if let Some(folded) = crate::long_text::fold(text) {
                    container.append(&folded_widget(&folded));
                    continue;
                }
            }
        }
        container.append(&block_widget(block));
    }

    if turn.streaming && turn.blocks.is_empty() {
        let spinner = adw::Spinner::new();
        spinner.set_size_request(16, 16);
        spinner.set_halign(gtk::Align::Start);
        container.append(&spinner);
    }

    if let Some(error) = &turn.error {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        row.append(
            &gtk::Label::builder()
                .label(error)
                .xalign(0.0)
                .wrap(true)
                .hexpand(true)
                .css_classes(["error", "caption"])
                .build(),
        );
        // A message that never reached the agent is still on screen, and
        // retyping it is the user paying for a failure that was not theirs.
        // Offered only on the user's own turn: an assistant turn that failed
        // has no text of the user's to send again, and "retry" there would
        // mean something else.
        let text = turn.text();
        if turn.role == Role::User && !text.trim().is_empty() {
            if let Some(handler) = on_retry {
                let button = gtk::Button::builder()
                    .label("Send again")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let handler = handler.clone();
                button.connect_clicked(move |_| handler(text.clone()));
                row.append(&button);
            }
        }
        container.append(&row);
    }

    // A reply cut off at the output limit is the one case where the obvious
    // next step is to carry on, and asking the reader to type "continue"
    // themselves is asking them to work out what happened.
    if turn.truncated && turn.role == Role::Assistant {
        if let Some(handler) = on_continue {
            let banner = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();
            banner.append(
                &gtk::Label::builder()
                    .label("Reply stopped at the output limit.")
                    .xalign(0.0)
                    .wrap(true)
                    .css_classes(["dim-label", "caption"])
                    .hexpand(true)
                    .build(),
            );
            let button = gtk::Button::builder()
                .label("Continue")
                .css_classes(["flat"])
                .build();
            let handler = handler.clone();
            button.connect_clicked(move |_| handler());
            banner.append(&button);
            container.append(&banner);
        }
    }

    // Copying the answer: code blocks have their own button, but the reply
    // around them had no way out at all.
    //
    // Only turns that actually carry an answer. A turn of pure reasoning or
    // tool calls is machinery, and offering to copy it invites the reader to
    // paste scaffolding into a document.
    if turn.role == Role::Assistant && turn.has_answer() {
        container.append(&copy_row(&turn.text_for_copy()));
    }

    if turn.role == Role::User {
        // Padding has to go inside the card: margins on the card itself move
        // it rather than separating its border from the text. The assistant's
        // turns need none, since they are not boxed.
        container.set_margin_top(12);
        container.set_margin_bottom(12);
        container.set_margin_start(12);
        container.set_margin_end(12);

        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card"])
            .margin_start(32)
            .build();
        card.append(&container);
        return card.upcast();
    }

    container.upcast()
}

/// A pasted wall of text: an opening, what was left out, and the whole thing
/// behind an expander.
///
/// The full text stays in the widget — selectable and copyable — because a
/// transcript that silently discards what was sent is worse than a long one.
fn folded_widget(folded: &crate::long_text::Folded) -> gtk::Widget {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();

    container.append(
        &gtk::Label::builder()
            .label(&folded.preview)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .build(),
    );

    // The body is built only when the row is first expanded. Measured: a
    // 108,000-character paste took 1.66s to render on the UI thread when the
    // full text was laid out up front — the stall this whole feature exists
    // to remove, merely moved out of sight.
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let row = expander(&format!("Pasted text — {}", folded.summary), &body, false);

    {
        let full = folded.full.clone();
        let body = body.clone();
        let built = std::cell::Cell::new(false);
        row.connect_expanded_notify(move |row| {
            if !row.is_expanded() || built.replace(true) {
                return;
            }
            body.append(
                &gtk::Label::builder()
                    .label(&full)
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .selectable(true)
                    .css_classes(["caption"])
                    .build(),
            );
        });
    }

    // Collapsed: the point is that this is not what the reader came for.
    // The title states the size, so it can be judged without expanding.
    container.append(&boxed_list(&row));

    container.upcast()
}

/// A small "Copy" affordance under an assistant turn.
fn copy_row(text: &str) -> gtk::Widget {
    let button = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy this reply")
        .halign(gtk::Align::Start)
        .css_classes(["flat", "dim-label"])
        .build();
    let text = text.to_string();
    let copied = std::rc::Rc::new(std::cell::Cell::new(false));
    button.connect_clicked(move |button| {
        button.clipboard().set_text(&text);
        // Say it worked: a clipboard write is otherwise invisible, and the
        // next paste is a long way from here.
        if !copied.replace(true) {
            button.set_icon_name("object-select-symbolic");
            let button = button.clone();
            glib::timeout_add_seconds_local_once(2, move || {
                button.set_icon_name("edit-copy-symbolic");
            });
        }
    });
    button.upcast()
}

fn block_widget(block: &Block) -> gtk::Widget {
    match block {
        // Assistant replies are markdown; rendering them raw makes code,
        // lists and emphasis unreadable.
        Block::Text(text) => markdown_widget(text),

        // Collapsed: the count answers the question most of the time, and
        // the list is as long as the run was busy. Deliberately a list, not
        // a diff — reading a diff is a task for a tool built for it.
        Block::FileChanges(files) => {
            let list = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .build();
            for file in files {
                let row = gtk::Label::builder()
                    .label(format!("{}  \u{2014}  {}", file.path, file.kind))
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .selectable(true)
                    .css_classes(["caption", "monospace"])
                    .build();
                list.append(&row);
            }
            let title = format!(
                "Agent changed {} {}",
                files.len(),
                if files.len() == 1 { "file" } else { "files" }
            );
            boxed_list(&expander(&title, &list, false)).upcast()
        }

        // Reasoning is collapsed by default: it is context, not the answer.
        // Reasoning is hidden entirely when the user turns it off, rather
        // than collapsed: a collapsed row is still a row, and a transcript
        // full of them is what the toggle exists to get rid of.
        Block::Thinking(text) => {
            let body = gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .wrap(true)
                .selectable(true)
                .css_classes(["dim-label", "caption"])
                .build();
            highlight_plain(&body);
            boxed_list(&expander("Reasoning", &body, false)).upcast()
        }

        Block::ToolCall(call) => tool_widget(call),

        Block::Image { mime_type, .. } => gtk::Label::builder()
            .label(format!("[image: {mime_type}]"))
            .xalign(0.0)
            .css_classes(["dim-label", "caption"])
            .build()
            .upcast(),
    }
}

/// A collapsible tool call with its input and output.
fn tool_widget(call: &ToolCall) -> gtk::Widget {
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();

    if !call.arguments.is_empty() {
        body.append(&monospace_block(&call.arguments));
    }
    if let Some(output) = &call.output {
        body.append(&monospace_block(output));
    }

    let (icon, title) = match call.status {
        ToolStatus::Pending => ("content-loading-symbolic", format!("{}…", call.name)),
        ToolStatus::Running => (
            "media-playback-start-symbolic",
            format!("{} running", call.name),
        ),
        ToolStatus::Ok => ("object-select-symbolic", call.name.clone()),
        ToolStatus::Error => ("dialog-error-symbolic", format!("{} failed", call.name)),
    };

    let title = match call.duration_ms {
        Some(ms) if call.status == ToolStatus::Ok => format!("{title} · {ms} ms"),
        _ => title,
    };

    // Failures are expanded by default; successes stay out of the way.
    let row = expander(&title, &body, call.status == ToolStatus::Error);
    // `set_icon_name` is deprecated since libadwaita 1.3; add a prefix instead.
    row.add_prefix(&gtk::Image::from_icon_name(icon));

    // How far a download has got. On the collapsed row, because that is
    // where "is this nearly done?" is asked — expanding to find out would
    // mean reading the downloader's raw meter, which is the thing this
    // replaces.
    if let Some(progress) = &call.progress {
        row.add_suffix(&download_progress_widget(progress));
    }

    // How big the change was, for the tools that make one. A suffix rather
    // than part of the title so it sits on the right, away from the tool
    // name, and so each side can carry its own colour — markup in a row
    // title is escaped, so one label could not be two colours.
    if let Some((added, removed)) =
        crate::edit_summary::summarize(&call.name, &call.arguments).and_then(|s| s.parts())
    {
        let stat = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        for (text, class) in [(added, "success"), (removed, "error")] {
            let Some(text) = text else { continue };
            stat.append(
                &gtk::Label::builder()
                    .label(text)
                    .css_classes(["numeric", "caption", class])
                    .build(),
            );
        }
        row.add_suffix(&stat);
    }
    boxed_list(&row).upcast()
}

/// A determinate bar and its reading, for a download still in flight.
///
/// Determinate only: every format PiG parses carries a real percentage, and
/// a pulsing bar would need a timer per row to animate — machinery for a
/// state that says nothing the existing "running" title does not.
fn download_progress_widget(progress: &crate::download_progress::DownloadProgress) -> gtk::Widget {
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .valign(gtk::Align::Center)
        // The row is activated by clicking it, and a suffix sits inside that
        // clickable area. Without this the bar ate the press and the tool
        // call could not be expanded while it was downloading — exactly the
        // moment someone wants to look at what is running. The bar reports
        // state and is not a control, so it should never take input.
        .can_target(false)
        .build();

    let bar = gtk::ProgressBar::builder()
        .fraction(progress.fraction())
        .valign(gtk::Align::Center)
        // A bar with no width request collapses to nothing in a row suffix,
        // and one with a height request grows the row: a progress bar's
        // natural height is already its own.
        .width_request(120)
        .build();
    column.append(&bar);

    let reading = progress.label();
    column.append(
        &gtk::Label::builder()
            .label(&reading)
            .xalign(1.0)
            // The reading is a sentence of its own, so it ellipsizes at the
            // end; a filename would ellipsize in the middle.
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption", "numeric"])
            .build(),
    );

    column.set_tooltip_text(Some(&reading));
    column.upcast()
}

fn expander(title: &str, body: &impl IsA<gtk::Widget>, expanded: bool) -> adw::ExpanderRow {
    let row = adw::ExpanderRow::builder()
        .title(glib::markup_escape_text(title))
        .expanded(expanded)
        .build();

    let wrapper = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    wrapper.append(body);
    row.add_row(&wrapper);
    row
}

/// Wrap a row so it picks up libadwaita's boxed-list styling, which
/// `AdwExpanderRow` only receives inside a `GtkListBox`.
fn boxed_list(row: &impl IsA<gtk::Widget>) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(row);
    list
}

/// Render markdown as a stack of widgets.
///
/// GTK has no markdown widget: a `GtkLabel` takes Pango markup, which is
/// inline styling only, so block elements need widgets of their own.
fn markdown_widget(text: &str) -> gtk::Widget {
    let blocks = crate::markdown::parse(text);

    // The common case is one plain paragraph; skip the container entirely.
    if let [crate::markdown::MdBlock::Paragraph(markup)] = blocks.as_slice() {
        return markup_label(markup).upcast();
    }
    if blocks.is_empty() {
        return markup_label(&crate::markdown::escape(text)).upcast();
    }

    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .build();

    for block in &blocks {
        use crate::markdown::MdBlock;
        match block {
            MdBlock::Paragraph(markup) => container.append(&markup_label(markup)),

            MdBlock::Heading { level, markup } => {
                let label = markup_label(markup);
                // Adwaita's title classes run 1..4; deeper headings reuse the
                // smallest rather than losing their emphasis entirely.
                label.add_css_class(match level {
                    1 => "title-1",
                    2 => "title-2",
                    3 => "title-3",
                    _ => "title-4",
                });
                label.set_margin_top(4);
                container.append(&label);
            }

            MdBlock::Code { language, text } => {
                container.append(&code_block(language.as_deref(), text))
            }

            MdBlock::ListItem {
                marker,
                markup,
                depth,
            } => {
                let row = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(8)
                    .margin_start((*depth as i32) * 20)
                    .build();
                row.append(
                    &gtk::Label::builder()
                        .label(marker)
                        .xalign(1.0)
                        .valign(gtk::Align::Start)
                        .width_chars(2)
                        .css_classes(["dim-label"])
                        .build(),
                );
                let body = markup_label(markup);
                body.set_hexpand(true);
                row.append(&body);
                container.append(&row);
            }

            MdBlock::Quote(markup) => {
                let label = markup_label(markup);
                label.add_css_class("dim-label");
                label.set_margin_start(12);
                let quote = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .build();
                // A thin rule standing in for the quote bar.
                quote.append(&gtk::Separator::new(gtk::Orientation::Vertical));
                quote.append(&label);
                container.append(&quote);
            }

            MdBlock::Rule => {
                let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
                rule.set_margin_top(4);
                rule.set_margin_bottom(4);
                container.append(&rule);
            }

            MdBlock::Table { header, rows } => {
                let table = render_table(header, rows);
                container.append(&table);
            }
        }
    }

    container.upcast()
}

/// Render a markdown table using Grid with proper column layout.
///
/// Cell text is Pango markup, not plain text: the parser keeps inline styling
/// (`` `code` ``, **bold**, links) inside a cell, so the label has to be told
/// to interpret it. Rendering it as a plain label showed the tags themselves.
fn render_table(header: &[String], rows: &[Vec<String>]) -> gtk::Widget {
    let grid = gtk::Grid::builder()
        .row_spacing(0)
        .column_spacing(0)
        .hexpand(false)
        .css_classes(["view", "card"])
        .margin_top(8)
        .margin_bottom(8)
        .build();

    let col_count = header
        .len()
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
    if col_count == 0 {
        return grid.upcast();
    }

    // A narrow first column of short labels beside one wide column of prose is
    // the common shape (a file list, a settings table). Letting the Grid size
    // it from the widest first-column entry made that column as wide as the
    // longest path and squeezed the prose column to nothing.
    const FIRST_COLUMN_MIN_WIDTH: i32 = 140;

    let cell_label = |markup: &str, first_column: bool, heading: bool| {
        let label = gtk::Label::builder()
            .use_markup(true)
            .label(markup)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .margin_start(8)
            .margin_end(8)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        if heading {
            label.add_css_class("heading");
        }
        if first_column {
            label.set_size_request(FIRST_COLUMN_MIN_WIDTH, -1);
            label.set_hexpand(false);
        } else {
            label.set_hexpand(true);
        }
        label
    };
    let mut current_row = 0;

    // Header row
    if !header.is_empty() {
        for (col, cell) in header.iter().enumerate() {
            let label = cell_label(cell, col == 0, true);
            grid.attach(&label, col as i32, current_row, 1, 1);
        }
        current_row += 1;

        // Separator row
        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        grid.attach(&sep, 0, current_row, col_count as i32, 1);
        current_row += 1;
    }

    // Data rows
    for row in rows {
        for (col, cell) in row.iter().enumerate() {
            let label = cell_label(cell, col == 0, false);
            grid.attach(&label, col as i32, current_row, 1, 1);
        }
        current_row += 1;
    }

    grid.upcast()
}

thread_local! {
    /// The query currently being highlighted in the transcript.
    ///
    /// Thread-local rather than threaded through `turn_widget` and every
    /// block renderer: it is per-render state that every text label has to
    /// see, and the whole transcript is built on the main context. Held as a
    /// plain string so the renderers stay free functions.
    static HIGHLIGHT: std::cell::RefCell<Option<String>> = const {
        std::cell::RefCell::new(None)
    };

    /// Which occurrence is the one being stepped to: turn index and the
    /// character offset within it.
    ///
    /// Drawn differently from the rest. Without it, stepping between two
    /// matches in the same window changes nothing on screen — both are
    /// already marked and the view has no reason to move — so the button
    /// looks broken even when it worked.
    static CURRENT: std::cell::RefCell<Option<(usize, usize)>> = const {
        std::cell::RefCell::new(None)
    };

    /// Turn currently being rendered, so a label can tell whether the
    /// current match is inside it.
    static RENDER_TURN: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

thread_local! {
    /// How many spans were drawn as the current match in the last render.
    static CURRENT_MARKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Colours for an ordinary match and for the one being stepped to.
const MATCH_BG: (u16, u16, u16) = (0xFFFF, 0xE0, 0x8A);
const CURRENT_BG: (u16, u16, u16) = (0xFFFF, 0xA8, 0x2A);

fn background_for(span: &crate::search::Span) -> (u16, u16, u16) {
    let current = CURRENT.with(|c| *c.borrow());
    if crate::search::is_current(RENDER_TURN.get(), span, current) {
        CURRENT_MARKED.set(CURRENT_MARKED.get() + 1);
        CURRENT_BG
    } else {
        MATCH_BG
    }
}

/// Record which occurrence is the current one, or clear it.
fn set_current_match(current: Option<(usize, usize)>) {
    CURRENT.with(|c| *c.borrow_mut() = current);
}

/// Mark the turn about to be rendered.
fn set_render_turn(turn: usize) {
    RENDER_TURN.set(turn);
}

/// Set or clear the query that rendered labels highlight.
fn set_highlight(query: Option<&str>) {
    let query = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_string);
    HIGHLIGHT.with(|h| *h.borrow_mut() = query);
}

fn highlight_query() -> Option<String> {
    HIGHLIGHT.with(|h| h.borrow().clone())
}

/// Mark every occurrence of the current query in a plain-text label.
///
/// Used where the label holds text rather than markup — reasoning and tool
/// output. Markup labels go through `highlight_attributes` instead, since
/// their `text()` still holds the markup and positions would be wrong.
fn highlight_plain(label: &gtk::Label) {
    let Some(query) = highlight_query() else {
        return;
    };
    let text = label.text().to_string();
    let spans = crate::search::spans_in(&text, &query, false);
    if spans.is_empty() {
        return;
    }
    let attributes = gtk::pango::AttrList::new();
    for span in spans {
        let (start, end) = (span.start_byte, span.end_byte);
        let (r, g, b) = background_for(&span);
        let mut attribute = gtk::pango::AttrColor::new_background(r, g, b);
        attribute.set_start_index(start as u32);
        attribute.set_end_index(end as u32);
        attributes.insert(attribute);
    }
    label.set_attributes(Some(&attributes));
}

/// A label displaying Pango markup.
///
/// Pango refuses malformed markup and renders the label empty, so everything
/// reaching here is already escaped by the markdown layer.
fn markup_label(markup: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(markup)
        .use_markup(true)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .build();

    // Highlighting is applied to the *parsed* markup, not to the markup
    // string: searching the raw PNG would match inside a tag name and
    // corrupt the rendering, and positions have to be in the label's plain
    // text for Pango attributes to land on the right characters.
    if let Some(query) = highlight_query() {
        if let Some(attributes) = highlight_attributes(markup, &query) {
            label.set_use_markup(false);
            label.set_text(&attributes.0);
            label.set_attributes(Some(&attributes.1));
        }
    }

    label
}

/// Plain text and attributes for `markup`, with every occurrence of `query`
/// given a background.
///
/// `None` when the markup does not parse or nothing matches, so the label
/// keeps its ordinary rendering.
fn highlight_attributes(markup: &str, query: &str) -> Option<(String, gtk::pango::AttrList)> {
    let (attributes, text, _) = gtk::pango::parse_markup(markup, '\0').ok()?;

    let spans = crate::search::spans_in(&text, query, false);
    if spans.is_empty() {
        return None;
    }

    for span in spans {
        let (start, end) = (span.start_byte, span.end_byte);
        let (r, g, b) = background_for(&span);
        // A translucent background, so it reads as a marker over whatever the
        // theme already puts there rather than replacing the text colour.
        let mut attribute = gtk::pango::AttrColor::new_background(r, g, b);
        attribute.set_start_index(start as u32);
        attribute.set_end_index(end as u32);
        attributes.insert(attribute);
    }
    Some((text.to_string(), attributes))
}

/// A fenced code block: language label, copy button, highlighted source.
///
/// Not scrollable vertically. The block is exactly as tall as its code, so
/// the transcript scrolls as one document rather than trapping a scroll
/// region inside another — a nested scroller steals the wheel whenever the
/// pointer crosses it. Long lines still scroll sideways, because wrapping
/// code is worse than reaching for it.
fn code_block(language: Option<&str>, text: &str) -> gtk::Widget {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(0)
        .css_classes(["card"])
        .build();

    // Header: language on the left, copy on the right. Present even without a
    // language, so the copy button is always in the same place.
    let header = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .margin_top(2)
        .margin_start(10)
        .margin_end(4)
        .build();
    header.append(
        &gtk::Label::builder()
            .label(language.unwrap_or(""))
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["dim-label", "caption"])
            .build(),
    );

    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy")
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    {
        let code = text.to_string();
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&code);
            // Confirm in place: a toast for something this small would be
            // noise, but with no feedback at all a click looks ignored.
            button.set_icon_name("object-select-symbolic");
            let button = button.clone();
            glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
                button.set_icon_name("edit-copy-symbolic");
            });
        });
    }
    header.append(&copy);
    container.append(&header);

    // Code is verbatim: set as markup only when highlighting produced some,
    // otherwise as plain text so nothing in it can be read as markup.
    let dark = adw::StyleManager::default().is_dark();
    let label = gtk::Label::builder()
        .xalign(0.0)
        .selectable(true)
        .margin_top(2)
        .margin_bottom(8)
        .margin_start(10)
        .margin_end(10)
        .css_classes(["monospace"])
        .build();
    match crate::highlight::to_markup(language, text, dark) {
        Some(markup) => label.set_markup(&markup),
        None => label.set_text(text),
    }

    // Horizontal only: `propagate_natural_height` plus no vertical policy
    // makes the scroller take the label's full height.
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .overlay_scrolling(true)
        .propagate_natural_height(true)
        .child(&label)
        .build();
    container.append(&scroller);

    container.upcast()
}

fn monospace_block(text: &str) -> gtk::Widget {
    let label = gtk::Label::builder()
        .label(text.trim_end())
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .css_classes(["monospace", "caption"])
        .build();

    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(280)
        .propagate_natural_height(true)
        .child(&label)
        .build()
        .upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_below_never_stops_following() {
        // The bug this replaces: following was inferred from distance to the
        // bottom, so a block arriving in one piece — a collapsed reasoning
        // row is 72px measured — read as the user scrolling away, and
        // following stopped the moment the model started thinking.
        assert!(!stops_following(1000.0, 1000.0));
        assert!(!stops_following(1000.0, 1072.0), "content grew below");
        // Small upward drift from a layout pass is not a user action.
        assert!(!stops_following(1000.0, 1000.0 - SCROLL_BUTTON_THRESHOLD));
    }

    #[test]
    fn scrolling_up_deliberately_stops_following() {
        // The one gesture that means "let me read": a real upward movement.
        assert!(stops_following(1000.0, 1000.0 - UNFOLLOW_THRESHOLD - 1.0));
        assert!(stops_following(2000.0, 0.0));
    }

    #[test]
    fn the_button_can_appear_without_following_being_given_up() {
        // The two thresholds exist for different questions. A gap wide
        // enough to offer the jump-to-bottom button must not, on its own,
        // mean the user asked to stop following — otherwise a streaming
        // reply switches itself off.
        let gap = SCROLL_BUTTON_THRESHOLD + 1.0;
        assert!(gap > SCROLL_BUTTON_THRESHOLD, "button would show");
        assert!(!stops_following(1000.0, 1000.0 - gap), "but still follows");
    }

    #[test]
    fn a_view_with_nothing_to_scroll_is_at_the_bottom() {
        // Otherwise a fresh chat would never follow its own output.
        assert!(is_at_bottom(0.0, 500.0, 500.0));
        assert!(is_at_bottom(0.0, 100.0, 500.0));
    }

    #[test]
    fn resting_at_the_end_counts_as_the_bottom() {
        // An adjustment lands a fraction short after a layout pass, so exact
        // equality would say "not at the bottom" when it is.
        assert!(is_at_bottom(1500.0, 2000.0, 500.0));
        assert!(is_at_bottom(
            1500.0 - SCROLL_BUTTON_THRESHOLD,
            2000.0,
            500.0
        ));
    }

    #[test]
    fn scrolled_up_is_not_the_bottom() {
        // This is the case that matters: while the user reads back over a
        // reply, streaming must not drag the view down.
        assert!(!is_at_bottom(0.0, 2000.0, 500.0));
        assert!(!is_at_bottom(1000.0, 2000.0, 500.0));
        // Just past the tolerance.
        assert!(!is_at_bottom(
            1500.0 - SCROLL_BUTTON_THRESHOLD - 1.0,
            2000.0,
            500.0
        ));
    }
}
