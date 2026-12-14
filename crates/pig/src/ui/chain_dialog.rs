//! The chain library and the chain editor.
//!
//! A chain is a recipe, not a chat: this is where one is written and started,
//! and the result lands in an ordinary session. Two dialogs rather than one
//! because choosing which chain to run and composing a four-step prompt are
//! different tasks, and a list that is also a text editor is neither.

use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

use pi_client::chain::{Chain, RunMode, Step};

/// Redraw the step list.
///
/// Shared by every control that changes the step count or their order, and
/// held behind a cell because each of those controls is built *by* the
/// redraw and so cannot capture it directly.
type Redraw = Rc<RefCell<Option<Box<dyn Fn()>>>>;

/// What the library dialog asks the application to do.
pub enum LibraryAction {
    Run(String),
    Edit(String),
    Delete(String),
    New,
}

/// Show the saved chains.
pub fn present_library<F>(parent: &impl IsA<gtk::Widget>, chains: &[Chain], on_action: F)
where
    F: Fn(LibraryAction) + Clone + 'static,
{
    let dialog = adw::Dialog::builder()
        .title("Prompt Chains")
        .content_width(560)
        .content_height(520)
        .build();

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    if chains.is_empty() {
        // Named, not blank: "none saved yet" and "the dialog is broken" look
        // identical as an empty box.
        body.append(
            &adw::StatusPage::builder()
                .icon_name("view-list-ordered-symbolic")
                .title("No Chains Yet")
                .description(
                    "A chain runs several prompts one after another in one chat, \
                     each on a model you choose.",
                )
                .build(),
        );
    } else {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();

        for chain in chains {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&chain.name))
                .subtitle(glib::markup_escape_text(&chain.summary()))
                .build();

            let buttons = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .valign(gtk::Align::Center)
                .build();

            for (icon, tooltip, action) in [
                (
                    "media-playback-start-symbolic",
                    "Run this chain",
                    LibraryAction::Run(chain.id.clone()),
                ),
                (
                    "document-edit-symbolic",
                    "Edit",
                    LibraryAction::Edit(chain.id.clone()),
                ),
                (
                    "user-trash-symbolic",
                    "Delete",
                    LibraryAction::Delete(chain.id.clone()),
                ),
            ] {
                let button = gtk::Button::builder()
                    .icon_name(icon)
                    .tooltip_text(tooltip)
                    .valign(gtk::Align::Center)
                    .css_classes(["flat", "circular"])
                    .build();
                let handler = on_action.clone();
                let dialog_ref = dialog.clone();
                let action = RefCell::new(Some(action));
                button.connect_clicked(move |_| {
                    if let Some(action) = action.borrow_mut().take() {
                        dialog_ref.close();
                        handler(action);
                    }
                });
                buttons.append(&button);
            }

            // A chain that cannot run says so on its row rather than only
            // when the run is refused.
            if !chain.is_runnable() {
                row.add_prefix(
                    &gtk::Image::builder()
                        .icon_name("dialog-warning-symbolic")
                        .tooltip_text(
                            chain
                                .problems()
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                        .build(),
                );
            }

            row.add_suffix(&buttons);
            list.append(&row);
        }
        body.append(&list);
    }

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&body)
        .build();

    let header = adw::HeaderBar::new();
    let new_button = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("New chain")
        .build();
    let handler = on_action.clone();
    let dialog_ref = dialog.clone();
    new_button.connect_clicked(move |_| {
        dialog_ref.close();
        handler(LibraryAction::New);
    });
    header.pack_start(&new_button);

    let toolbar = adw::ToolbarView::builder().content(&scroller).build();
    toolbar.add_top_bar(&header);
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

/// Edit one chain. `on_save` receives the edited chain; dismissing discards.
///
/// `models` is what pi will actually accept right now, so a step cannot be
/// pointed at something that does not resolve. A model the chain already
/// names is offered even when it is missing, or opening the editor on a
/// machine without that provider would silently rewrite the chain.
pub fn present_editor<F>(
    parent: &impl IsA<gtk::Widget>,
    chain: &Chain,
    models: &[String],
    on_save: F,
) where
    F: Fn(Chain) + 'static,
{
    let dialog = adw::Dialog::builder()
        .title(if chain.name.trim().is_empty() {
            "New Chain"
        } else {
            "Edit Chain"
        })
        .content_width(640)
        .content_height(620)
        .build();

    let working = Rc::new(RefCell::new(chain.clone()));

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    // --- name and run mode ---
    let settings = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();

    let name_row = adw::EntryRow::builder().title("Name").build();
    name_row.set_text(&chain.name);
    {
        let working = working.clone();
        name_row.connect_changed(move |row| {
            working.borrow_mut().name = row.text().to_string();
        });
    }
    settings.append(&name_row);

    let modes = [RunMode::Automatic, RunMode::Review];
    let mode_row = adw::ComboRow::builder()
        .title("When a step finishes")
        .model(&gtk::StringList::new(
            &modes.iter().map(RunMode::label).collect::<Vec<_>>(),
        ))
        .build();
    mode_row.set_selected(modes.iter().position(|m| *m == chain.run_mode).unwrap_or(0) as u32);
    {
        let working = working.clone();
        mode_row.connect_selected_notify(move |row| {
            working.borrow_mut().run_mode = modes
                .get(row.selected() as usize)
                .copied()
                .unwrap_or_default();
        });
    }
    settings.append(&mode_row);
    body.append(&settings);

    // --- steps ---
    let steps_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    body.append(&steps_box);

    let rebuild: Redraw = Rc::new(RefCell::new(None));
    {
        let working = working.clone();
        let steps_box = steps_box.clone();
        let models: Vec<String> = models.to_vec();
        let rebuild_ref = rebuild.clone();
        *rebuild.borrow_mut() = Some(Box::new(move || {
            while let Some(child) = steps_box.first_child() {
                steps_box.remove(&child);
            }
            let count = working.borrow().steps.len();
            for index in 0..count {
                steps_box.append(&step_widget(
                    index,
                    count,
                    &working,
                    &models,
                    rebuild_ref.clone(),
                ));
            }
        }));
    }
    if let Some(f) = rebuild.borrow().as_ref() {
        f();
    }

    let add = gtk::Button::builder()
        .label("Add step")
        .icon_name("list-add-symbolic")
        .halign(gtk::Align::Start)
        .css_classes(["flat"])
        .build();
    {
        let working = working.clone();
        let rebuild = rebuild.clone();
        add.connect_clicked(move |_| {
            working.borrow_mut().steps.push(Step {
                prompt: String::new(),
                model: None,
            });
            if let Some(f) = rebuild.borrow().as_ref() {
                f();
            }
        });
    }
    body.append(&add);

    body.append(
        &gtk::Label::builder()
            .label(
                "Every step runs in the same chat, one after another, so a step can \
                 refer to what the step before it produced.",
            )
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label", "caption"])
            .build(),
    );

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&body)
        .build();

    let header = adw::HeaderBar::new();
    let cancel = gtk::Button::with_label("Cancel");
    {
        let dialog_ref = dialog.clone();
        cancel.connect_clicked(move |_| {
            dialog_ref.close();
        });
    }
    header.pack_start(&cancel);

    let save = gtk::Button::builder()
        .label("Save")
        .css_classes(["suggested-action"])
        .build();
    {
        let dialog_ref = dialog.clone();
        let working = working.clone();
        save.connect_clicked(move |_| {
            dialog_ref.close();
            on_save(working.borrow().clone());
        });
    }
    header.pack_end(&save);

    let toolbar = adw::ToolbarView::builder().content(&scroller).build();
    toolbar.add_top_bar(&header);
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

/// One step: its prompt, its model, and the controls that move or remove it.
fn step_widget(
    index: usize,
    count: usize,
    working: &Rc<RefCell<Chain>>,
    models: &[String],
    rebuild: Redraw,
) -> gtk::Widget {
    let frame = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();

    let header = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    header.append(
        &gtk::Label::builder()
            // 1-based, as the error messages number them.
            .label(format!("Step {}", index + 1))
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );

    for (icon, tooltip, delta) in [
        ("go-up-symbolic", "Move up", -1_i32),
        ("go-down-symbolic", "Move down", 1),
    ] {
        let button = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(tooltip)
            .css_classes(["flat", "circular"])
            .sensitive(if delta < 0 {
                index > 0
            } else {
                index + 1 < count
            })
            .build();
        let working = working.clone();
        let rebuild = rebuild.clone();
        button.connect_clicked(move |_| {
            let target = (index as i32 + delta) as usize;
            working.borrow_mut().steps.swap(index, target);
            if let Some(f) = rebuild.borrow().as_ref() {
                f();
            }
        });
        header.append(&button);
    }

    let remove = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text("Remove step")
        .css_classes(["flat", "circular"])
        // A chain with no steps is not a chain; the last one stays.
        .sensitive(count > 1)
        .build();
    {
        let working = working.clone();
        let rebuild = rebuild.clone();
        remove.connect_clicked(move |_| {
            working.borrow_mut().steps.remove(index);
            if let Some(f) = rebuild.borrow().as_ref() {
                f();
            }
        });
    }
    header.append(&remove);
    frame.append(&header);

    // The prompt. A text view rather than an entry: these are paragraphs.
    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(6)
        .bottom_margin(6)
        .left_margin(6)
        .right_margin(6)
        .build();
    let prompt = working
        .borrow()
        .steps
        .get(index)
        .map(|s| s.prompt.clone())
        .unwrap_or_default();
    view.buffer().set_text(&prompt);
    {
        let working = working.clone();
        view.buffer().connect_changed(move |buffer| {
            let text = buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string();
            if let Some(step) = working.borrow_mut().steps.get_mut(index) {
                step.prompt = text;
            }
        });
    }
    // Capped by a scroller, not a height request: a request is a minimum, and
    // a text view's natural height is its whole content.
    let prompt_scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(140)
        .min_content_height(60)
        .propagate_natural_height(true)
        .css_classes(["card"])
        .child(&view)
        .build();
    frame.append(&prompt_scroller);

    // The model. "Whatever the chat is on" is first and is the default, so a
    // chain written without thinking about models still runs anywhere.
    let current = working
        .borrow()
        .steps
        .get(index)
        .and_then(|s| s.model.clone());
    let mut options = vec!["Keep the current model".to_string()];
    options.extend(models.iter().cloned());
    // A model the chain already names is offered even when it is missing, or
    // opening the editor would silently rewrite the step.
    if let Some(model) = &current {
        if !options.iter().any(|o| o == model) {
            options.push(format!("{model} (not available here)"));
        }
    }
    let strings: Vec<&str> = options.iter().map(String::as_str).collect();
    let model_row = adw::ComboRow::builder()
        .title("Model")
        .model(&gtk::StringList::new(&strings))
        .build();
    let selected = current
        .as_ref()
        .and_then(|m| options.iter().position(|o| o == m || o.starts_with(m)))
        .unwrap_or(0);
    model_row.set_selected(selected as u32);
    {
        let working = working.clone();
        let options = options.clone();
        model_row.connect_selected_notify(move |row| {
            let choice = row.selected() as usize;
            let model = match options.get(choice) {
                // Index 0 is the "keep" option, which is the absent model.
                Some(_) if choice == 0 => None,
                Some(name) => Some(
                    name.strip_suffix(" (not available here)")
                        .unwrap_or(name)
                        .to_string(),
                ),
                None => None,
            };
            if let Some(step) = working.borrow_mut().steps.get_mut(index) {
                step.model = model;
            }
        });
    }
    let model_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    model_list.append(&model_row);
    frame.append(&model_list);

    frame.upcast()
}
