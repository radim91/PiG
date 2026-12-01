//! The chat view: transcript above, composer below.
//!
//! Rendering only. Which turn changed and what a submit means are decided in
//! [`crate::conversation`] and [`crate::project_host`], which are plain Rust and
//! unit tested.

use adw::prelude::*;
use gtk::glib;

use crate::conversation::{Block, Change, Conversation, Role, ToolCall, ToolStatus, Turn};

/// Transcript + composer for one chat.
pub struct ChatView {
    pub root: gtk::Box,
    list: gtk::Box,
    scroller: gtk::ScrolledWindow,
    entry: gtk::TextView,
    send_button: gtk::Button,
    stop_button: gtk::Button,
    status: gtk::Label,
    /// Widgets currently rendered, parallel to `Conversation::turns()`, so an
    /// incremental `Change` can replace exactly one row.
    rows: std::cell::RefCell<Vec<gtk::Widget>>,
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
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(8)
            .right_margin(8)
            .build();

        let entry_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(44)
            .max_content_height(180)
            .propagate_natural_height(true)
            .child(&entry)
            .css_classes(["card"])
            .build();

        let send_button = gtk::Button::builder()
            .icon_name("document-send-symbolic")
            .tooltip_text("Send")
            .valign(gtk::Align::End)
            .css_classes(["suggested-action", "circular"])
            .build();

        // Every long-running operation is cancellable from the UI.
        let stop_button = gtk::Button::builder()
            .icon_name("process-stop-symbolic")
            .tooltip_text("Stop")
            .valign(gtk::Align::End)
            .visible(false)
            .css_classes(["destructive-action", "circular"])
            .build();

        let composer = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        composer.append(&entry_scroller);
        composer.append(&stop_button);
        composer.append(&send_button);

        let status = gtk::Label::builder()
            .xalign(0.0)
            .visible(false)
            .margin_start(14)
            .css_classes(["dim-label", "caption"])
            .build();

        let composer_clamp = adw::Clamp::builder()
            .maximum_size(860)
            .child(&composer)
            .build();

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&scroller);
        root.append(&status);
        root.append(&composer_clamp);

        Self {
            root,
            list,
            scroller,
            entry,
            send_button,
            stop_button,
            status,
            rows: std::cell::RefCell::new(Vec::new()),
        }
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

    /// Trigger submit as if the Send button were clicked.
    pub fn emit_submit(&self) {
        self.send_button.emit_clicked();
    }

    /// Run `f` when the user submits (Send, or Enter without Shift).
    pub fn connect_submit<F: Fn() + Clone + 'static>(&self, f: F) {
        self.send_button.connect_clicked({
            let f = f.clone();
            move |_| f()
        });

        // Enter sends; Shift+Enter inserts a newline.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, modifier| {
            let is_enter = matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter);
            if is_enter && !modifier.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                f();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.entry.add_controller(keys);
    }

    pub fn connect_stop<F: Fn() + 'static>(&self, f: F) {
        self.stop_button.connect_clicked(move |_| f());
    }

    pub fn focus_input(&self) {
        self.entry.grab_focus();
    }

    /// Apply one incremental change from the conversation model.
    pub fn apply(&self, conversation: &Conversation, change: &Change) {
        match change {
            Change::None => return,
            Change::Reset => self.rebuild(conversation),
            Change::Appended(idx) => {
                if let Some(turn) = conversation.turns().get(*idx) {
                    let widget = turn_widget(turn);
                    self.list.append(&widget);
                    self.rows.borrow_mut().push(widget);
                }
            }
            Change::Updated(idx) => self.replace_row(conversation, *idx),
            Change::RunState => {}
        }
        self.update_run_state(conversation);
        self.scroll_to_bottom();
    }

    fn rebuild(&self, conversation: &Conversation) {
        let mut rows = self.rows.borrow_mut();
        for widget in rows.drain(..) {
            self.list.remove(&widget);
        }
        for turn in conversation.turns() {
            let widget = turn_widget(turn);
            self.list.append(&widget);
            rows.push(widget);
        }
    }

    fn replace_row(&self, conversation: &Conversation, idx: usize) {
        let Some(turn) = conversation.turns().get(idx) else {
            return;
        };
        let mut rows = self.rows.borrow_mut();
        let Some(old) = rows.get(idx).cloned() else {
            // Out of sync (e.g. a load raced an update): rebuild instead of
            // rendering a half-correct transcript.
            drop(rows);
            self.rebuild(conversation);
            return;
        };
        let new = turn_widget(turn);
        self.list.insert_child_after(&new, Some(&old));
        self.list.remove(&old);
        rows[idx] = new;
    }

    fn update_run_state(&self, conversation: &Conversation) {
        let running = conversation.is_running();
        self.stop_button.set_visible(running);
        self.send_button
            .set_tooltip_text(Some(if running { "Steer" } else { "Send" }));

        let queued = conversation.queued();
        if queued.is_empty() {
            self.status.set_visible(false);
        } else {
            self.status.set_text(&format!(
                "{} message{} queued",
                queued.len(),
                if queued.len() == 1 { "" } else { "s" }
            ));
            self.status.set_visible(true);
        }
    }

    fn scroll_to_bottom(&self) {
        // Defer: the new row has no allocation until the next layout pass, so
        // scrolling now would land short of the true bottom.
        let adj = self.scroller.vadjustment();
        glib::idle_add_local_once(move || {
            adj.set_value(adj.upper() - adj.page_size());
        });
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new()
    }
}

/// Render one turn.
fn turn_widget(turn: &Turn) -> gtk::Widget {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();

    let label = match turn.role {
        Role::User => "You",
        Role::Assistant => "Assistant",
        Role::System => "System",
    };
    let header = gtk::Label::builder()
        .label(label)
        .xalign(0.0)
        .css_classes(["heading", "dim-label"])
        .build();
    container.append(&header);

    for block in &turn.blocks {
        container.append(&block_widget(block));
    }

    if turn.streaming && turn.blocks.is_empty() {
        let spinner = adw::Spinner::new();
        spinner.set_size_request(16, 16);
        spinner.set_halign(gtk::Align::Start);
        container.append(&spinner);
    }

    if let Some(error) = &turn.error {
        let banner = gtk::Label::builder()
            .label(error)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["error", "caption"])
            .build();
        container.append(&banner);
    }

    if turn.role == Role::User {
        container.add_css_class("card");
        container.set_margin_start(32);
    }

    container.upcast()
}

fn block_widget(block: &Block) -> gtk::Widget {
    match block {
        Block::Text(text) => gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .build()
            .upcast(),

        // Reasoning is collapsed by default: it is context, not the answer.
        Block::Thinking(text) => {
            let body = gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .wrap(true)
                .selectable(true)
                .css_classes(["dim-label", "caption"])
                .build();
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
    boxed_list(&row).upcast()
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
