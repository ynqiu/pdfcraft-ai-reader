//! Persistent message editor at the bottom of the reading assistant.
use craft::ui::runtime::env::Env;
use craft::ui::style::rgba_color;
use egui::{Align, Button, Frame, Label, Layout, Margin, RichText, Stroke, Ui, vec2};

use super::{Conversation, DocId, Service, Source, question_field, slash, sources};

pub(super) struct Composer<'a> {
    pub doc: DocId,
    pub service: Service,
    pub epoch: u64,
    pub source: &'a Source,
    pub forced_image: bool,
    pub has_layer: bool,
    pub configured: bool,
    pub restoring: bool,
    pub host: Option<&'a str>,
    pub note: Option<&'a str>,
    pub paths: &'a [std::path::PathBuf],
}

impl Composer<'_> {
    pub(super) fn show(&self, ui: &mut Ui, chat: &mut Conversation, focus: &mut bool, concise: &mut bool, model: &str) -> (bool, egui::Response) {
        ui.vertical(|ui| Frame::new().inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| self.body(ui, chat, focus, concise, model)).inner).inner
    }

    fn body(&self, ui: &mut Ui, chat: &mut Conversation, focus: &mut bool, concise: &mut bool, model: &str) -> (bool, egui::Response) {
        ui.set_width(ui.available_width());
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let muted = rgba_color(colors.text.muted);
        let scale = super::text_zoom::scale(ui);
        let searching = slash::search_query(&chat.draft).is_some();
        if searching {
            ui.add(Label::new(RichText::new(tl!("Search papers on Crossref")).size(12.0 * scale).color(muted)).truncate());
        } else if chat.page_only {
            ui.horizontal(|ui| {
                self.attachment(ui, chat, scale);
                let scope = self.source.label();
                ui.add(Label::new(RichText::new(&scope).size(12.0 * scale).color(muted)).truncate()).on_hover_text(scope);
            });
        }
        if !searching && let Some(note) = self.note {
            ui.add(Label::new(RichText::new(note).size(12.0 * scale)).wrap());
        }
        // Keep the command list next to the field and out of the empty transcript.
        let mut completion = None;
        for (name, cmd) in slash::completions(&chat.draft) {
            let label = format!("{name}   {}", cmd.description(self.source.scope()));
            if ui.add(Button::new(label).frame_when_inactive(false).wrap()).clicked() {
                completion = Some(name);
            }
        }
        let completed = completion.filter(|_| !ui.is_sizing_pass());
        if let Some(name) = completed {
            chat.draft = format!("{name} ");
            *focus = true;
        }
        let search = slash::search_query(&chat.draft);
        if search == Some("") {
            ui.add(Label::new(tl!("Add keywords after /search, e.g. /search quantum circuit synthesis")).wrap());
        } else if !self.configured && search.is_none() && slash::is_command(&chat.draft) {
            ui.add(Label::new(tl!("Choose a model in Model settings to run this command.")).wrap());
        }
        if search.is_some() && !chat.images.is_empty() {
            ui.weak(tl!("Remove the screenshots to search Crossref by keyword."));
        }
        let tokens = &env.tokens;
        ui.add_space(tokens.space.gap.tight);
        let pad = tokens.space.pad;
        let radius = tokens.shape.radius.window + tokens.shape.radius.sm;
        let mut card = Frame::new()
            .fill(rgba_color(colors.surface.sunken))
            .stroke((tokens.stroke.thin, rgba_color(colors.line.control_edge)))
            .corner_radius(radius)
            .inner_margin(Margin::symmetric(pad.regular.round() as i8, pad.control.round() as i8))
            .begin(ui);
        let editor = &mut card.content_ui;
        editor.set_width(editor.available_width());
        if !searching && !self.paths.is_empty() {
            let names = self.paths.iter().map(|p| sources::name(p)).collect::<Vec<_>>().join(", ");
            let caption = crate::i18n::fmt(tl!("Local sources: {names}"), &[("names", &names)]);
            editor.add(Label::new(RichText::new(&caption).color(muted)).truncate()).on_hover_text(caption);
        }
        if slash::web_query(&chat.draft).is_some() {
            let caption = if self.service == Service::Codex {
                tl!("Codex searches the first line after /web. Put private follow-up instructions on the next line.")
            } else {
                tl!("Exa searches the first line after /web. Put private follow-up instructions on the next line.")
            };
            editor.add(Label::new(RichText::new(caption).small().color(muted)).wrap());
        }
        if !chat.images.is_empty() {
            let mut remove = None;
            editor.horizontal_wrapped(|ui| {
                for (index, img) in chat.images.iter().enumerate() {
                    ui.push_id(index, |ui| {
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                ui.add(egui::Image::new(&img.preview).max_size(vec2(72.0, 42.0)).alt_text(tl!("Pasted screenshot")))
                                    .on_hover_text(format!("{} × {}", img.size[0], img.size[1]));
                                if ui.small_button("×").accessible_name(tl!("Remove screenshot")).on_hover_text(tl!("Remove screenshot")).clicked() {
                                    remove = Some(index);
                                }
                            })
                        });
                    });
                }
            });
            if let Some(index) = remove {
                chat.images.remove(index);
            }
        }
        if chat.preparing_image() {
            editor.weak(tl!("Preparing screenshot…"));
        }
        let edit = question_field(editor, &mut chat.draft, self.doc, self.service, self.epoch, focus, completed.is_some());
        editor.add_space(tokens.space.gap.tight);
        let submit = editor
            .horizontal_wrapped(|ui| {
                let search = slash::search_query(&chat.draft);
                if search.is_none() {
                    let mut full_document = !chat.page_only;
                    // Switching scope adds or removes the page controls above this card.
                    // Keep keyboard focus on the checkbox as those widgets change position.
                    let id = ui.make_persistent_id(("reading-scope", self.doc.0, self.service));
                    let scope = ui
                        .scope_builder(egui::UiBuilder::new().scope_id(id), |ui| {
                            super::picker_rows::checkbox(ui, &mut full_document, tl!("Full document"))
                        })
                        .inner
                        .on_hover_text(tl!("Clear to use the current page or the selected text."));
                    if !ui.is_sizing_pass() && scope.changed() {
                        chat.page_only = !full_document;
                    }
                    let label = tl!("Concise");
                    if ui.available_size_before_wrap().x < super::picker_rows::checkbox_width(ui, label) {
                        ui.end_row();
                    }
                    ui.push_id("reading-concise", |ui| {
                        super::picker_rows::checkbox(ui, concise, label)
                            .on_hover_text(tl!("Lead with the answer and include only essential supporting detail."));
                    });
                    // Reserve a readable model label beside Send, including at larger chat text sizes.
                    let action_width = tokens.size.control.md + super::model_picker::minimum_trigger_width(ui) + ui.spacing().item_spacing.x;
                    if ui.available_size_before_wrap().x < action_width {
                        ui.end_row();
                    }
                }
                let can_answer = match search {
                    Some(query) => !query.is_empty() && chat.images.is_empty(),
                    None => {
                        self.configured
                            && slash::web_query(&chat.draft) != Some("")
                            && (!self.paths.is_empty()
                                || slash::web_query(&chat.draft).is_some()
                                || !chat.page_only
                                || self.has_layer
                                || self.forced_image
                                || chat.include_image
                                || !chat.images.is_empty())
                    }
                };
                let ready = slash::completions(&chat.draft).next().is_none()
                    && !self.restoring
                    && can_answer
                    && !chat.preparing_image()
                    && (!chat.draft.trim().is_empty() || !chat.images.is_empty());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let clicked = send_button(ui, ready, chat.pending.is_some() || !chat.queued.is_empty());
                    let models = super::model_picker::trigger(ui, model, !chat.preparing_image());
                    (!ui.is_sizing_pass() && ready && (clicked || edit.submit), models)
                })
                .inner
            })
            .inner;
        if edit.focused {
            card.frame.stroke.color = rgba_color(colors.line.focus);
        }
        card.end(ui);
        if slash::search_query(&chat.draft).is_none()
            && self.service != Service::Local
            && let Some(host) = self.host
        {
            let caption = crate::i18n::fmt(tl!("Send to {host}"), &[("host", host)]);
            ui.add(Label::new(RichText::new(&caption).size(11.5 * scale).color(muted)).truncate()).on_hover_text(caption);
        }
        if submit.0 {
            *focus = true;
        }
        submit
    }

    fn attachment(&self, ui: &mut Ui, chat: &mut Conversation, scale: f32) {
        let attached = self.forced_image || chat.include_image;
        let label = tl!("Attach image");
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let ink = rgba_color(if self.forced_image { colors.text.disabled } else { colors.text.normal });
        let mut button = Button::selectable(attached, RichText::new(label).color(ink).size(13.0 * scale))
            .right_text(RichText::new(if attached { "✓" } else { "+" }).color(ink))
            .min_size(vec2(0.0, 26.0))
            .stroke(Stroke::NONE)
            .corner_radius(8);
        if attached {
            button = button.fill(rgba_color(colors.state.stripe));
        }
        let response = ui.add_enabled(!self.forced_image, button).accessible_name(label).on_hover_text(tl!("Include page image"));
        if response.has_focus() {
            ui.painter().rect_stroke(response.rect, 8, Stroke::new(env.tokens.stroke.focus, rgba_color(colors.line.focus)), egui::StrokeKind::Inside);
        }
        if response.clicked() && !ui.is_sizing_pass() {
            chat.include_image = !attached;
        }
    }
}

/// Keep the send control square even when the platform gives text buttons a larger intrinsic width.
fn send_button(ui: &mut Ui, ready: bool, queueing: bool) -> bool {
    let env = Env::of(ui);
    let tokens = &env.tokens;
    let colors = &tokens.color;
    let fill = rgba_color(if ready { colors.accent.strong } else { colors.state.disabled_fill });
    let size = tokens.size.control.md;
    let radius = tokens.shape.radius.surface;
    let button = Button::new(()).min_size(vec2(size, size)).fill(fill).stroke(Stroke::NONE).corner_radius(radius);
    let response = ui.add_enabled(ready, button).accessible_name(if queueing { tl!("Queue message") } else { tl!("Send") });
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.expand(tokens.stroke.focus),
            radius,
            (tokens.stroke.focus, rgba_color(colors.line.focus)),
            egui::StrokeKind::Inside,
        );
    }
    let center = response.rect.center();
    let color = rgba_color(if ready { colors.text.on_strong } else { colors.text.disabled });
    let stroke = Stroke::new(1.8, color);
    let tip = center - vec2(0.0, 5.5);
    ui.painter().line_segment([center + vec2(0.0, 5.5), tip], stroke);
    ui.painter().line_segment([tip + vec2(-4.6, 4.6), tip], stroke);
    ui.painter().line_segment([tip, tip + vec2(4.6, 4.6)], stroke);
    let hint = if queueing { tl!("Enter to queue, Shift+Enter for a new line") } else { tl!("Enter to send, Shift+Enter for a new line") };
    response.on_hover_text(hint).clicked()
}
