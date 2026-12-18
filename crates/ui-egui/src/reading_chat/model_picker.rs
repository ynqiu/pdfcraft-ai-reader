//! Switch the unsent question's destination without moving conversation history.
use std::collections::HashMap;

use craft::behavior::IconId;
use craft::theme::ControlSize;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _, Show as _};
use egui::{Button, Frame, Margin, Popup, PopupCloseBehavior, Response, Stroke, Ui, vec2};

use super::picker_rows;
use craft::ui::{runtime::env::Env, style::rgba_color};

use super::{Conversation, DocId, PastedImage, Politeness, ReadingChat, Service, announce};

#[derive(Default)]
pub(super) struct Picker {
    group: Group,
    request_catalog: bool,
    focus_harness_navigation: bool,
    last_catalog: Option<Service>,
    // Keep a manually configured CLI model available when trying its default this session.
    explicit_models: HashMap<Service, String>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Group {
    #[default]
    Ollama,
    Compatible,
    Harnesses,
    CliModels(Service),
}

impl From<Service> for Group {
    fn from(service: Service) -> Self {
        match service {
            Service::Local => Self::Ollama,
            Service::Compatible => Self::Compatible,
            Service::Codex | Service::ClaudeCode => Self::CliModels(service),
            _ => Self::Harnesses,
        }
    }
}

pub(super) struct Draft {
    text: String,
    images: Vec<PastedImage>,
    page_image: bool,
    page_only: bool,
}

impl Draft {
    pub(super) fn for_retry(text: String, images: Vec<PastedImage>, page_image: bool, page_only: bool) -> Self {
        Self { text, images, page_image, page_only }
    }

    fn take(chat: &mut Conversation) -> Self {
        Self {
            text: std::mem::take(&mut chat.draft),
            images: std::mem::take(&mut chat.images),
            page_image: std::mem::take(&mut chat.include_image),
            page_only: chat.page_only,
        }
    }

    fn put(self, chat: &mut Conversation) {
        chat.draft = self.text;
        chat.images = self.images;
        chat.include_image = self.page_image;
        chat.page_only = self.page_only;
    }
}

impl Conversation {
    fn has_draft(&self) -> bool {
        !self.draft.is_empty() || !self.images.is_empty() || self.include_image
    }

    pub(super) fn resume_saved_draft(&mut self) {
        if let Some(previous) = self.saved_drafts.pop() {
            previous.put(self);
        }
    }
}

const TRIGGER_PADDING: f32 = 30.0;

pub(super) fn minimum_trigger_width(ui: &Ui) -> f32 {
    TRIGGER_PADDING + 3.0 * egui::TextStyle::Button.resolve(ui.style()).size
}

pub(super) fn trigger(ui: &mut Ui, model: &str, enabled: bool) -> Response {
    let colors = Env::of(ui).tokens.color;
    let font = egui::TextStyle::Button.resolve(ui.style());
    let mut job = egui::text::LayoutJob::simple_singleline(model.into(), font, egui::Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width((ui.available_width().min(192.0) - TRIGGER_PADDING).max(1.0));
    let galley = ui.painter().layout_job(job);
    let width = (galley.size().x + TRIGGER_PADDING).min(ui.available_width().max(0.0));
    let height = ui.spacing().interact_size.y.max(26.0);
    let response = ui
        .add_enabled_ui(enabled, |ui| ui.add_sized([width, height], Button::new("").corner_radius(8).frame_when_inactive(false)))
        .inner
        .accessible_name(tl!("Switch model"));
    let rect = response.rect;
    let opened = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    let color = if !enabled {
        ui.visuals().weak_text_color()
    } else if opened || response.hovered() {
        rgba_color(colors.text.normal)
    } else {
        rgba_color(colors.text.muted)
    };
    let painter = ui.painter_at(rect);
    painter.galley(egui::pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, color);
    let center = egui::pos2(rect.right() - 10.0, rect.center().y);
    let dy = if opened { -1.7 } else { 1.7 };
    painter.add(egui::Shape::line(vec![center + vec2(-3.4, -dy), center + vec2(0.0, dy), center + vec2(3.4, -dy)], Stroke::new(1.35, color)));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_value(model);
        node.set_has_popup(egui::accesskit::HasPopup::Menu);
        node.set_expanded(opened);
    });
    response.on_hover_text(format!("{model} · {}", tl!("Switch model")))
}

enum Action {
    Pick(Service, String),
    Settings(Service),
    Resume,
}

impl ReadingChat {
    pub(super) fn picker_label(&self) -> &str {
        let label = match self.service {
            Service::Local => self.models.selected.as_str(),
            Service::Compatible => self.remote.model(),
            service => self.harnesses.get(service).map_or("", |client| client.label()),
        };
        if label.is_empty() { tl!("Choose model") } else { label }
    }

    pub(super) fn model_popup(&mut self, id: DocId, trigger: &Response, panel_width: f32) {
        if !trigger.enabled() {
            return;
        }
        if trigger.clicked() {
            self.picker.group = self.service.into();
            self.picker.request_catalog = self.service == Service::Compatible;
            self.picker.focus_harness_navigation = matches!(self.picker.group, Group::CliModels(_));
        }
        let outer_width = (panel_width - 10.0).clamp(264.0, 318.0).min((trigger.ctx.content_rect().width() - 12.0).max(1.0));
        let colors = Env::of_root(&trigger.ctx).tokens.color;
        let frame = Frame::popup(&trigger.ctx.global_style())
            .inner_margin(Margin::same(7))
            .corner_radius(13)
            .fill(rgba_color(colors.surface.raised))
            .stroke(Stroke::new(1.0, rgba_color(colors.line.border)));
        let popup = Popup::menu(trigger)
            .align(egui::emath::RectAlign::TOP_END)
            .width(outer_width)
            .frame(frame)
            .gap(5.0)
            .accessible_name(tl!("Switch model"))
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside);
        let Some(action) = popup
            .show(|ui| {
                // The popup Area uses its default width only for the first layout proposal.
                // Fix the content width too, so a short tab cannot shrink the whole menu.
                ui.set_width((outer_width - frame.total_margin().sum().x).max(1.0));
                ui.spacing_mut().item_spacing.y = 3.0;
                let mut action = self.picker_header(ui);
                ui.add_space(2.0);
                match self.picker.group {
                    Group::Ollama => {
                        self.models.update(ui.ctx());
                        let selected = self.models.choices(ui, self.service == Service::Local);
                        action = action.or_else(|| selected.map(|name| Action::Pick(Service::Local, name)));
                        if self.models.reply.is_some() {
                            ui.spinner();
                        } else {
                            if self.models.names.is_empty() {
                                ui.weak(tl!("Start Ollama on this computer and install a chat model, then refresh the list."));
                            }
                            if picker_rows::action(ui, tl!("Refresh models")).clicked() {
                                self.models.refresh(ui.ctx());
                            }
                        }
                    }
                    Group::Compatible => {
                        self.update_model_key(ui.ctx(), true);
                        let model = self.remote.model();
                        if self.memory.loading() {
                            ui.spinner();
                        } else {
                            let configured =
                                !model.is_empty() || !self.remote.key.is_empty() || self.remote.url != super::model_settings::DEFAULT_BASE_URL;
                            let fetch = std::mem::take(&mut self.picker.request_catalog) && configured;
                            if let Some(selected) =
                                self.remote_models.picker(ui, &self.remote.url, &self.remote.key, fetch, model, self.service == Service::Compatible)
                            {
                                action = Some(Action::Pick(Service::Compatible, selected));
                            }
                        }
                    }
                    Group::Harnesses => action = action.or_else(|| self.harness_choices(ui)),
                    Group::CliModels(service) => {
                        let client = self.harnesses.get_mut(service)?;
                        ui.horizontal(|ui| {
                            let back = IconButton::new(IconId::new("chevron_left")).size(ControlSize::Sm).label(tl!("Back")).show(ui).response;
                            if std::mem::take(&mut self.picker.focus_harness_navigation) {
                                back.request_focus();
                            }
                            if back.clicked() {
                                self.picker.group = Group::Harnesses;
                                self.picker.last_catalog = Some(service);
                                self.picker.focus_harness_navigation = true;
                            }
                            ui.strong(client.name());
                        });
                        let model = client.model.trim();
                        if !model.is_empty() && !client.known_models().iter().any(|entry| entry.id == model) {
                            self.picker.explicit_models.insert(service, model.to_owned());
                        }
                        let saved = self.picker.explicit_models.get(&service).map(String::as_str);
                        let picked = cli_choices_with_saved(ui, client, self.service == service, saved);
                        action = action.or_else(|| picked.map(|name| Action::Pick(service, name)));
                    }
                }
                if self.picker.group == Group::from(self.service) {
                    self.effort_menu(ui);
                }
                if self.conversations.get(&(id, self.service)).is_some_and(|chat| !chat.saved_drafts.is_empty()) {
                    ui.separator();
                    if picker_rows::action(ui, tl!("Switch to saved draft")).clicked() {
                        action = Some(Action::Resume);
                    }
                }
                if action.is_some() {
                    ui.close();
                }
                action
            })
            .and_then(|response| response.inner)
        else {
            return;
        };
        if let Action::Pick(target, _) | Action::Settings(target) = &action
            && self.conversations.get(&(id, *target)).is_some_and(Conversation::preparing_image)
        {
            announce(&trigger.ctx, tl!("Preparing screenshot…"), Politeness::Polite);
            return;
        }
        match action {
            Action::Pick(service, name) => {
                self.move_draft(id, service);
                match service {
                    Service::Local => {
                        self.models.selected = name;
                        self.models.user_selected = true;
                    }
                    Service::Compatible => self.remote.model = name,
                    service => {
                        if let Some(client) = self.harnesses.get_mut(service) {
                            client.model = name;
                        }
                    }
                }
                self.finish_model_settings(&trigger.ctx);
                announce(&trigger.ctx, self.picker_label().to_owned(), Politeness::Polite);
            }
            Action::Settings(service) => {
                self.move_draft(id, service);
                self.settings_open = true;
            }
            Action::Resume => {
                let chat = self.conversations.entry((id, self.service)).or_default();
                let active = chat.has_draft().then(|| Draft::take(chat));
                chat.resume_saved_draft();
                chat.saved_drafts.extend(active);
                self.focus_requested = true;
            }
        }
    }

    fn picker_header(&mut self, ui: &mut Ui) -> Option<Action> {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let tab_width = ((ui.available_width() - 45.0) / 3.0).max(1.0);
            picker_rows::tab_frame(ui).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 1.0;
                    for (group, label) in
                        [(Group::Ollama, "Ollama"), (Group::Compatible, tl!("API service")), (Group::Harnesses, tl!("Local assistants"))]
                    {
                        let selected = self.picker.group == group || (group == Group::Harnesses && matches!(self.picker.group, Group::CliModels(_)));
                        if picker_rows::tab(ui, label, selected, Some(tab_width)).clicked() && self.picker.group != group {
                            self.picker.group = group;
                            self.picker.request_catalog = group == Group::Compatible;
                            self.picker.focus_harness_navigation = false;
                        }
                    }
                });
            });
            let settings = IconButton::new(IconId::new("settings")).size(ControlSize::Sm).label(tl!("Model settings")).show(ui);
            if !settings.response.on_hover_text(tl!("Model settings")).clicked() {
                return None;
            }
            let service = match self.picker.group {
                Group::Ollama => Service::Local,
                Group::Compatible => Service::Compatible,
                Group::CliModels(service) => service,
                Group::Harnesses if self.harnesses.get(self.service).is_some() => self.service,
                Group::Harnesses => Service::Codex,
            };
            Some(Action::Settings(service))
        })
        .inner
    }

    fn move_draft(&mut self, id: DocId, destination: Service) {
        if self.service == destination {
            return;
        }
        let source = self.conversations.entry((id, self.service)).or_default();
        let page_only = source.page_only;
        let active = source.has_draft().then(|| Draft::take(source));
        source.resume_saved_draft();
        let target = self.conversations.entry((id, destination)).or_default();
        if let Some(active) = active {
            if target.has_draft() {
                let previous = Draft::take(target);
                target.saved_drafts.push(previous);
            }
            active.put(target);
        } else if !target.has_draft() {
            target.page_only = page_only;
        }
        self.service = destination;
        self.focus_requested = true;
    }

    fn harness_choices(&mut self, ui: &mut Ui) -> Option<Action> {
        self.harnesses.discover();
        let mut found = false;
        let mut action = None;
        for service in [Service::Codex, Service::ClaudeCode, Service::OpenCode] {
            let Some(client) = self.harnesses.get(service).filter(|client| client.available()) else { continue };
            let name = client.name();
            found = true;
            if matches!(service, Service::Codex | Service::ClaudeCode) {
                let row = picker_rows::submenu(ui, name);
                if self.picker.last_catalog == Some(service) && std::mem::take(&mut self.picker.focus_harness_navigation) {
                    row.request_focus();
                }
                if row.clicked() {
                    self.picker.group = Group::CliModels(service);
                    self.picker.focus_harness_navigation = true;
                }
                continue;
            }
            let active = self.service == service;
            let model = client.model.trim();
            if !model.is_empty() && client.destination().0.is_ok() {
                self.picker.explicit_models.insert(service, model.to_owned());
            }
            let configured = self.picker.explicit_models.get(&service);
            let default = client.detected_model();
            if let Some(default) = default {
                let label = format!("{name} · {default}");
                if picker_rows::model(ui, &label, active && (model.is_empty() || model == default)).clicked() {
                    action = Some(Action::Pick(service, String::new()));
                }
            }
            if let Some(saved) = configured.filter(|id| default != Some(id.as_str())) {
                if picker_rows::model(ui, &format!("{name} · {saved}"), active && model == saved).clicked() {
                    action = Some(Action::Pick(service, saved.clone()));
                }
            } else if default.is_none() && picker_rows::action(ui, &format!("{name} · {}", tl!("Set model…"))).clicked() {
                action = Some(Action::Settings(service));
            }
        }
        if !found {
            ui.weak(tl!("No supported local assistants found."));
        }
        if picker_rows::action(ui, tl!("Check again")).clicked() {
            self.harnesses.recheck();
        }
        action
    }
}

/// The settings dropdown and composer both use the same live catalog and the same model IDs.
pub(super) fn cli_choices(ui: &mut Ui, client: &mut super::harness::Client, active: bool) -> Option<String> {
    cli_choices_with_saved(ui, client, active, None)
}

fn cli_choices_with_saved(ui: &mut Ui, client: &mut super::harness::Client, active: bool, saved: Option<&str>) -> Option<String> {
    let current = client.model.trim().to_owned();
    let name = client.name();
    let catalog =
        if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) { client.cached_catalog() } else { client.models(ui.ctx(), false) };
    let mut picked = None;
    ui.push_id(("cli-model-choices", name), |ui| {
        picker_rows::catalog_scroll(ui, "cli-model-scroll").show(ui, |ui| {
            if picker_rows::model(ui, &catalog.default_choice_label(), active && current.is_empty()).clicked() {
                picked = Some(String::new());
            }
            let manual = (!current.is_empty()).then_some(current.as_str());
            for id in manual.into_iter().chain(saved.filter(|id| Some(*id) != manual)) {
                if !catalog.models.iter().any(|item| item.id == id) && picker_rows::model(ui, id, active && current == id).clicked() {
                    picked = Some(id.to_owned());
                }
            }
            for item in catalog.models.iter().filter(|item| !item.id.is_empty()) {
                let row = picker_rows::model(ui, &item.name, active && current == item.id);
                ui.ctx().accesskit_node_builder(row.id, |node| node.set_value(item.id.as_str()));
                if row.on_hover_text(&item.id).clicked() {
                    picked = Some(item.id.clone());
                }
            }
        });
    });
    if catalog.loading() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak(tl!("Fetching models…"));
        });
    } else {
        if let Some(error) = &catalog.error {
            ui.add(egui::Label::new(error.as_str()).wrap());
        } else if catalog.models.is_empty() {
            ui.weak(tl!("No models listed. Enter a model ID in Model settings."));
        }
        if picker_rows::action(ui, tl!("Refresh models")).clicked() {
            client.models(ui.ctx(), true);
        }
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_tabs_share_one_row_in_a_reader_sidebar() {
        use craft::ui::testing::Fixture;

        let mut reading = ReadingChat::default();
        reading.models.asked = true;
        reading.models.names = vec!["a-model-with-a-longer-display-name".into()];
        let mut fixture = Fixture::new(move |ui| {
            let button = trigger(ui, reading.picker_label(), true);
            reading.model_popup(DocId(1), &button, 360.0);
        });
        fixture.settle();
        let opener = fixture.by_label(tl!("Switch model")).unwrap();
        fixture.click(&opener);
        fixture.settle();
        let local = fixture.by_label("Ollama").unwrap().rect;
        let remote = fixture.by_label(tl!("API service")).unwrap().rect;
        let assistants = fixture.by_label(tl!("Local assistants")).unwrap().rect;
        let model = fixture.by_label("a-model-with-a-longer-display-name").unwrap().rect;
        assert!(local.right() <= remote.left() && remote.right() <= assistants.left());
        assert!(remote.y_range().contains(local.center().y) && assistants.y_range().contains(local.center().y));
        assert!(model.width() >= assistants.right() - local.left());
    }

    #[test]
    fn codex_models_can_be_chosen_from_another_service_and_reopened_directly() {
        use super::super::harness::{Harnesses, model_catalog::Model};
        use craft::ui::testing::Fixture;
        use std::{cell::RefCell, rc::Rc};

        let id = DocId(3);
        let reading = Rc::new(RefCell::new(ReadingChat::default()));
        {
            let mut chat = reading.borrow_mut();
            chat.models.asked = true;
            chat.harnesses = Harnesses::unavailable();
            chat.harnesses.codex.with_models(vec![Model {
                id: "example-reasoner".into(),
                name: "Example Reasoner".into(),
                is_default: false,
                efforts: vec!["low".into(), "high".into()],
                default_effort: Some("low".into()),
            }]);
            chat.harnesses.codex.model = "saved-custom-id".into();
            chat.conversations.entry((id, Service::Local)).or_default().draft = "unsent question".into();
        }
        let panel = reading.clone();
        let mut fixture = Fixture::new(move |ui| {
            let mut panel = panel.borrow_mut();
            let button = trigger(ui, panel.picker_label(), true);
            panel.model_popup(id, &button, 330.0);
        });
        fixture.settle();
        let click = |fixture: &mut Fixture, label: &str| {
            let item = fixture.by_label(label).unwrap_or_else(|| panic!("missing {label}"));
            fixture.click(&item);
            fixture.settle();
        };
        click(&mut fixture, tl!("Switch model"));
        click(&mut fixture, tl!("Local assistants"));
        click(&mut fixture, tl!("Codex CLI"));
        assert!(fixture.by_label("saved-custom-id").is_some());
        assert!(fixture.by_label(tl!("Default model")).is_some());
        click(&mut fixture, "Example Reasoner");
        {
            let chat = reading.borrow();
            assert_eq!(chat.service, Service::Codex);
            assert_eq!(chat.harnesses.codex.model, "example-reasoner");
            assert_eq!(chat.conversations[&(id, Service::Codex)].draft, "unsent question");
        }
        click(&mut fixture, tl!("Switch model"));
        let model = fixture.by_label("Example Reasoner").unwrap();
        assert_eq!(fixture.tree().value_of(model.node), Some("example-reasoner"));
        assert!(fixture.by_label("saved-custom-id").is_some());
        click(&mut fixture, tl!("Reasoning effort"));
        let high = fixture.by_label("high").unwrap();
        let model = fixture.by_label("Example Reasoner").unwrap();
        assert_eq!(fixture.tree().role_of(high.node), fixture.tree().role_of(model.node));
        assert!(high.rect.x_range().contains(model.rect.center().x), "an effort can be picked across the row, including past its text");
        click(&mut fixture, "high");
        assert_eq!(reading.borrow().selected_effort(), Some("high"));
        let high = fixture.by_label("high").unwrap();
        let default = fixture.by_label(tl!("Default")).unwrap();
        assert_eq!(fixture.tree().toggled_of(high.node), fixture.tree().toggled_of(model.node));
        assert_ne!(fixture.tree().toggled_of(high.node), fixture.tree().toggled_of(default.node));
        let effort = fixture.by_label(tl!("Reasoning effort")).expect("the effort choice keeps the model menu open");
        assert_eq!(fixture.tree().value_of(effort.node), Some("high"));
        click(&mut fixture, tl!("Back"));
        assert!(fixture.by_label(tl!("Codex CLI")).is_some());
        fixture.key(egui::Key::Enter, egui::Modifiers::NONE);
        fixture.settle();
        assert!(fixture.by_label("Example Reasoner").is_some(), "Enter on the focused assistant reopens its model list");
        click(&mut fixture, tl!("Default model"));
        assert!(reading.borrow().harnesses.codex.model.is_empty());
    }

    #[test]
    fn claude_settings_show_resolved_versions_and_keep_the_selected_cli_argument() {
        use super::super::harness::{Harnesses, model_catalog::Model};
        use craft::ui::testing::Fixture;
        use std::{cell::RefCell, rc::Rc};

        let mut chat = ReadingChat { service: Service::ClaudeCode, harnesses: Harnesses::unavailable(), ..Default::default() };
        chat.harnesses.claude.model = "opus".into();
        let recipient = chat.access_destination();
        let entry =
            |id: &str, name: &str| Model { id: id.into(), name: name.into(), is_default: id.is_empty(), efforts: vec![], default_effort: None };
        chat.harnesses.claude.with_models(vec![entry("", "Opus 5.1"), entry("opus", "Opus 5.1"), entry("sonnet", "Sonnet 5.0")]);
        let reading = Rc::new(RefCell::new(chat));
        let panel = reading.clone();
        let mut ui = Fixture::new(move |ui| panel.borrow_mut().harnesses.claude.settings(ui));
        ui.settle();
        let label = tl!("Claude model (optional)");
        let default = format!("{} · Opus 5.1", tl!("Default model"));
        let field = ui.by_label(label).unwrap();
        assert_eq!(ui.tree().value_of(field.node), Some("Opus 5.1"));
        assert_eq!(reading.borrow().picker_label(), "Opus 5.1");
        assert_eq!(reading.borrow().access_destination(), recipient);
        ui.click(&field).settle();
        let sonnet = ui.by_label("Sonnet 5.0").unwrap();
        assert_eq!(ui.tree().value_of(sonnet.node), Some("sonnet"));
        ui.click(&sonnet).settle();
        assert_eq!(reading.borrow().harnesses.claude.effective_model(), "sonnet");
        assert_eq!(reading.borrow().picker_label(), "Sonnet 5.0");
        ui.click(&ui.by_label(label).unwrap()).settle();
        ui.click(&ui.by_label(&default).unwrap()).settle();
        assert!(reading.borrow().harnesses.claude.effective_model().is_empty());
        assert_eq!(ui.tree().value_of(ui.by_label(label).unwrap().node), Some(default.as_str()));
    }

    #[test]
    fn current_draft_follows_the_choice_and_restores_each_earlier_draft() {
        let id = DocId(2);
        let mut reading = ReadingChat::default();
        for (service, text) in [(Service::Local, "live"), (Service::Compatible, "remote draft"), (Service::Codex, "CLI draft")] {
            reading.conversations.entry((id, service)).or_default().draft = text.into();
        }
        let origin = reading.conversations.get_mut(&(id, Service::Local)).unwrap();
        origin.include_image = true;
        origin.page_only = true;
        origin.error = Some("local conversation".into());
        let ctx = egui::Context::default();
        origin.images.push(PastedImage {
            png: std::sync::Arc::from(b"one synthetic payload".as_slice()),
            size: [1, 1],
            preview: ctx.load_texture("own test image", egui::ColorImage::filled([1, 1], egui::Color32::WHITE), Default::default()),
        });
        reading.move_draft(id, Service::Compatible);
        reading.move_draft(id, Service::Codex);
        let remote = &reading.conversations[&(id, Service::Compatible)];
        assert_eq!(remote.draft, "remote draft");
        assert!(!remote.include_image && remote.images.is_empty());
        assert_eq!(reading.conversations[&(id, Service::Local)].error.as_deref(), Some("local conversation"));
        let cli = reading.conversations.get_mut(&(id, Service::Codex)).unwrap();
        assert_eq!(cli.draft, "live");
        assert!(cli.include_image && cli.page_only);
        assert_eq!(cli.images[0].png.as_ref(), b"one synthetic payload");
        assert_eq!(cli.error, None);
        let _submitted = Draft::take(cli);
        cli.resume_saved_draft();
        assert_eq!(cli.draft, "CLI draft");
        assert!(!cli.include_image && !cli.page_only && cli.images.is_empty());
    }
}
