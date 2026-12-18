//! The reading pane keeps each question distinct from its answer and original page reference.
use craft::behavior::IconId;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::runtime::env::Env;
use craft::ui::style::rgba_color;
use egui::{Align, Frame, Label, Layout, Margin, RichText, Ui};
use std::cell::Cell;

use super::{Conversation, Source, Turn};

/// Offscreen rows must occupy exactly the space their widgets used at this width.
#[derive(Default)]
pub(super) struct MeasuredRow {
    size: egui::Vec2,
    focus: Option<egui::Id>,
    blocks: super::markdown::Measurements,
}

#[derive(PartialEq)]
pub(super) struct TranscriptLayout {
    width: f32,
    text_scale: f32,
    pixels_per_point: f32,
    fonts: egui::epaint::text::FontCacheRevision,
    style: std::sync::Arc<egui::Style>,
    tokens: std::sync::Arc<craft::ui::style::UiTokens>,
    language: crate::i18n::Lang,
    generation: u64,
}

// A location is the turn, block, and (for tables) cell in reading order. Remember
// the visible spans containing the two native selection endpoints. Unlike pixel
// offsets, these locations survive a font or width change and a subsequent reflow.
type Location = [usize; 3];

#[derive(Clone, Copy)]
struct Span {
    first: Location,
    last: Location,
}

impl Span {
    fn union(self, other: Self) -> Self {
        Self { first: self.first.min(other.first), last: self.last.max(other.last) }
    }

    fn overlaps(self, other: Self) -> bool {
        self.first <= other.last && other.first <= self.last
    }
}

#[derive(Clone, Copy)]
struct SelectionEnds {
    anchor: Span,
    head: Span,
}

struct SelectingFrame {
    id: egui::Id,
    ends: Option<SelectionEnds>,
    record: bool,
    collect: bool,
    seen: Cell<Option<Span>>,
}

impl SelectingFrame {
    fn new(ui: &Ui) -> Self {
        let id = ui.make_persistent_id("text-selection-ends");
        let mut ends = ui.data(|d| d.get_temp::<SelectionEnds>(id));
        let (pressed, down, released, shift, pointer, copy) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.modifiers.shift,
                i.pointer.interact_pos(),
                i.events.iter().any(|e| matches!(e, egui::Event::Copy | egui::Event::Cut)),
            )
        });
        if ends.is_some()
            && ((pressed && !shift) || (!down && !ui.ctx().plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection()))
        {
            ends = None;
            ui.data_mut(|d| d.remove::<SelectionEnds>(id));
        }
        let start = pressed && pointer.is_some_and(|p| ui.clip_rect().contains(p) && ui.ctx().layer_id_at(p) == Some(ui.layer_id()));
        Self { id, ends, record: start || (ends.is_some() && (down || released)), collect: copy || released, seen: Cell::default() }
    }

    fn viewport(&self, ui: &Ui) -> HistoryViewport<'_> {
        let mut view = HistoryViewport::from(ui.clip_rect().expand2(egui::vec2(0.0, ui.spacing().interact_size.y)));
        view.pinned = self.ends.map(|ends| {
            // egui collects the complete selected text for Copy and TextSelectionSettled.
            // While dragging or reading, only keep the two endpoints and visible content.
            if self.collect { SelectionEnds { anchor: ends.anchor.union(ends.head), ..ends } } else { ends }
        });
        view.seen = self.record.then_some(&self.seen);
        view
    }

    fn finish(self, ui: &Ui) {
        if let Some(head) = self.seen.get() {
            let anchor = self.ends.map_or(head, |ends| ends.anchor);
            ui.data_mut(|d| d.insert_temp(self.id, SelectionEnds { anchor, head }));
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct HistoryViewport<'a> {
    visible: egui::Rect,
    item: Span,
    pinned: Option<SelectionEnds>,
    seen: Option<&'a Cell<Option<Span>>>,
}

impl From<egui::Rect> for HistoryViewport<'_> {
    fn from(visible: egui::Rect) -> Self {
        Self { visible, item: Span { first: [0; 3], last: [usize::MAX; 3] }, pinned: None, seen: None }
    }
}

impl HistoryViewport<'_> {
    // Narrow the parent span to a turn (depth 0), block (1), or cell (2).
    pub(super) fn item(mut self, depth: usize, index: usize) -> Self {
        self.item.first[depth] = index;
        self.item.last[depth] = index;
        self
    }

    fn pinned(&self) -> bool {
        self.pinned.is_some_and(|p| p.anchor.overlaps(self.item) || p.head.overlaps(self.item))
    }

    pub(super) fn keeps_row(&self, top: f32, height: f32) -> bool {
        self.visible.y_range().intersects(egui::emath::Rangef::new(top, top + height)) || self.pinned()
    }

    pub(super) fn keeps_cell(&self, rect: egui::Rect, clip: egui::Rect) -> bool {
        self.visible.intersect(clip).intersects(rect) || self.pinned()
    }

    pub(super) fn record(&self, rect: egui::Rect, clip: egui::Rect) {
        if let Some(seen) = self.seen
            && self.visible.intersect(clip).intersects(rect)
        {
            seen.set(Some(seen.get().map_or(self.item, |span| span.union(self.item))));
        }
    }
}

/// Register retained offscreen labels with the native selection engine. Its regular
/// Label widget skips this step for clipped text, which would lose a scrolled-off
/// endpoint or omit intervening paragraphs from Copy. Painting uses the scroll clip.
pub(super) fn selectable_label(ui: &mut Ui, label: Label) -> egui::Response {
    let (pos, galley, response) = label.selectable(true).layout_in_ui(ui);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), galley.text()));
    let visible = ui.is_rect_visible(response.rect);
    if visible || (ui.is_visible() && ui.ctx().plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection()) {
        let underline =
            if response.has_focus() || response.highlighted() { egui::Stroke::new(1.0, ui.visuals().text_color()) } else { egui::Stroke::NONE };
        egui::text_selection::LabelSelectionState::label_text_selection(ui, &response, pos, galley, ui.visuals().text_color(), underline);
        #[cfg(target_os = "macos")]
        if response.dragged_by(egui::PointerButton::Primary) && ui.ctx().plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection()
        {
            crate::app::note_text_drag(ui.ctx());
        }
    }
    response
}

impl Conversation {
    pub(super) fn transcript(&mut self, ui: &mut Ui, generation: u64) -> Option<Source> {
        if self.turns.is_empty() && self.restored.is_empty() && self.queued.is_empty() {
            return None;
        }
        let height = ui.available_rect_before_wrap().intersect(ui.clip_rect()).height().max(0.0);
        // The non-shrinking scroll area reserves the viewport regardless of the messages.
        // Dock measurement only needs that extent, never the text or controls inside it.
        if ui.is_sizing_pass() {
            ui.allocate_space(egui::vec2(ui.available_width(), height));
            return None;
        }
        let mut jump = None;
        let progress = *self.progress.lock().unwrap_or_else(|e| e.into_inner());
        egui::ScrollArea::vertical()
            .id_salt("reading-chat-history")
            .max_height(height)
            .min_scrolled_height(0.0)
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let tokens = &Env::of(ui).tokens;
                Frame::new().inner_margin(tokens.space.pad.regular).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let layout = TranscriptLayout {
                        width: ui.available_width(),
                        text_scale: super::text_zoom::scale(ui),
                        pixels_per_point: ui.pixels_per_point(),
                        fonts: ui.fonts_mut(|fonts| fonts.cache_revision_and_mark_used()),
                        style: ui.style().clone(),
                        tokens: tokens.clone(),
                        language: crate::i18n::current(),
                        generation,
                    };
                    if self.transcript_layout.as_ref() != Some(&layout) {
                        self.transcript_layout = Some(layout);
                        for turn in self.restored.iter().chain(&self.turns) {
                            turn.measured_row.take();
                        }
                    }
                    let selection = SelectingFrame::new(ui);
                    let viewport = selection.viewport(ui);
                    let (focused, screen_reader) = ui.memory(|m| (m.focused(), m.options.screen_reader));
                    let keyboard_access = ui.input(|i| i.key_pressed(egui::Key::Tab));
                    for (i, turn) in self.chronological().into_iter().enumerate() {
                        if i > 0 {
                            ui.add_space(tokens.space.gap.section + tokens.space.gap.stack);
                        }
                        let mut measured = turn.measured_row.borrow_mut();
                        let has_focus = focused.is_some() && focused == measured.as_ref().and_then(|r| r.focus);
                        let clipped = (!screen_reader && !has_focus && !keyboard_access).then_some(viewport.item(0, i));
                        if let Some(row) = measured.as_ref() {
                            let top = ui.next_widget_position().y;
                            if clipped.is_some_and(|v| !v.keeps_row(top, row.size.y)) {
                                ui.allocate_space(row.size);
                                continue;
                            }
                        }
                        let cache = measured.get_or_insert_with(MeasuredRow::default);
                        let row = ui.push_id(i, |ui| exchange(ui, turn, generation, &mut cache.blocks, clipped, progress));
                        if let Some(source) = row.inner {
                            jump = Some(source);
                        }
                        // A pending reply changes height when its result arrives. Completed turns
                        // retain immutable content, and restored records get fresh measurements.
                        if turn.result.is_some() {
                            let rect = row.response.rect;
                            cache.focus = ui
                                .memory(|m| m.focused())
                                .filter(|id| ui.ctx().read_response(*id).is_some_and(|r| r.layer_id == ui.layer_id() && rect.intersects(r.rect)));
                            cache.size = rect.size();
                        } else {
                            *measured = None;
                        }
                    }
                    selection.finish(ui);
                    self.show_queued(ui);
                });
            });
        jump
    }

    fn show_queued(&mut self, ui: &mut Ui) {
        if self.queued.is_empty() {
            return;
        }
        ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.stack);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let status = if self.queue_paused { tl!("Queue paused") } else { tl!("Queued") };
            ui.label(RichText::new(status).strong());
            if self.queue_paused && ui.button(tl!("Resume queue")).clicked() {
                self.resume_queue(ui.ctx());
            }
        });
        let mut removed = None;
        for item in &self.queued {
            let id = ui.make_persistent_id(("queued-reading-message", item.id));
            let trailing = if ui.style().right_to_left { Layout::left_to_right(Align::Center) } else { Layout::right_to_left(Align::Center) };
            let row = egui::Rect::from_min_size(ui.available_rect_before_wrap().min, egui::vec2(ui.available_width(), ui.spacing().interact_size.y));
            ui.scope_builder(egui::UiBuilder::new().scope_id(id).max_rect(row).layout(trailing), |ui| {
                let remove = crate::i18n::fmt(tl!("Remove queued message: {question}"), &[("question", &item.question)]);
                if IconButton::new(IconId::new("close")).label(remove).show(ui).clicked() {
                    removed = Some(item.id);
                }
                let leading = if ui.style().right_to_left { Align::Max } else { Align::Min };
                ui.add_sized(egui::vec2(ui.available_width(), ui.spacing().interact_size.y), Label::new(&item.question).truncate().halign(leading))
                    .on_hover_text(&item.question);
            });
        }
        if let Some(id) = removed {
            self.queued.retain(|q| q.id != id);
            super::announce(ui.ctx(), tl!("Queued message removed").to_owned(), super::Politeness::Polite);
        }
    }
}

fn exchange(
    ui: &mut Ui,
    turn: &Turn,
    generation: u64,
    blocks: &mut super::markdown::Measurements,
    visible: Option<HistoryViewport<'_>>,
    progress: super::RequestStep,
) -> Option<Source> {
    // The question is shorter and set in from the reply column. The answer uses the full measure.
    let tokens = &Env::of(ui).tokens;
    let max_width = ui.available_width() * 0.86;
    let inset = Margin::from(egui::vec2(tokens.space.pad.segment, tokens.space.pad.control));
    let rtl = ui.style().right_to_left;
    let trailing = if rtl { Align::Min } else { Align::Max };
    let leading = if rtl { Align::Max } else { Align::Min };
    let radius = tokens.shape.radius;
    let mut corners = egui::CornerRadius::from(radius.window + radius.control);
    // The compact lower corner marks the sender's edge, including in a mirrored pane.
    if rtl {
        corners.sw = radius.control.round() as u8;
    } else {
        corners.se = radius.control.round() as u8;
    }
    let colors = &tokens.color;
    let fill = rgba_color(colors.surface.panel).lerp_to_gamma(rgba_color(colors.accent.solid), 0.12);
    let question = ui.with_layout(Layout::top_down(trailing), |ui| {
        Frame::new().fill(fill).corner_radius(corners).inner_margin(inset).show(ui, |ui| {
            // A selection inside the tinted bubble uses the solid accent and its paired ink.
            let selection = &mut ui.visuals_mut().selection;
            selection.bg_fill = rgba_color(colors.accent.strong);
            selection.stroke.color = rgba_color(colors.text.on_strong);
            ui.set_max_width((max_width - inset.sum().x).max(1.0));
            if !turn.previews.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for texture in &turn.previews {
                        ui.add(egui::Image::new(texture).max_size(egui::vec2(88.0, 48.0)).alt_text(tl!("Pasted screenshot")));
                    }
                });
            }
            let body = tokens.typography.body_large;
            let question = RichText::new(&turn.question)
                .font(egui::FontId::new(body.size, egui::FontFamily::Name(craft::ui::fonts::SEMIBOLD.into())))
                .line_height(Some(body.line_height))
                .color(rgba_color(colors.text.normal));
            selectable_label(ui, Label::new(question).wrap().halign(leading));
        });
    });
    if let Some(view) = visible {
        view.item(1, 0).record(question.response.rect, ui.clip_rect());
    }
    ui.add_space(tokens.space.gap.section);
    let search = super::slash::search_query(&turn.question).is_some();
    match &turn.result {
        None => {
            let status = if search {
                tl!("Searching Crossref…")
            } else {
                match progress {
                    super::RequestStep::Answering => tl!("Waiting for the model…"),
                    super::RequestStep::WebSearch => tl!("Searching the web…"),
                    super::RequestStep::PreparingSources => tl!("Preparing sources…"),
                    super::RequestStep::Reading if turn.source.document => tl!("Reading the document…"),
                    super::RequestStep::Reading => tl!("Reading the page…"),
                }
            };
            ui.label(RichText::new(status).color(rgba_color(colors.text.muted)));
        }
        Some(Ok(answer)) => {
            super::markdown::show(ui, answer, blocks, visible);
        }
        Some(Err(error)) => {
            let error = selectable_label(ui, Label::new(RichText::new(error).color(ui.visuals().error_fg_color)).wrap());
            if let Some(view) = visible {
                view.item(1, 1).record(error.rect, ui.clip_rect());
            }
        }
    }
    let mut jump = None;
    ui.add_space(tokens.space.gap.tight);
    let footer = ui.horizontal_wrapped(|ui| {
        let reference = turn.source.label();
        let caption = |text| RichText::new(text).size(tokens.typography.caption.size).color(rgba_color(tokens.color.text.muted));
        if search {
            ui.label(caption("Crossref".to_owned()));
        } else if turn.source.generation == generation && turn.source.document {
            ui.label(caption(reference));
        } else if turn.source.generation == generation {
            if ui.link(RichText::new(reference).size(tokens.typography.caption.size)).clicked() {
                jump = Some(turn.source.clone());
            }
        } else {
            ui.label(caption(format!("{reference} · {}", tl!("Earlier document revision"))));
        }
        if let Some(Ok(answer)) = &turn.result
            && IconButton::new(IconId::new("copy")).label(tl!("Copy answer")).show(ui).clicked()
        {
            ui.ctx().copy_text(answer.clone());
        }
    });
    if let Some(view) = visible {
        view.item(1, usize::MAX).record(footer.response.rect, ui.clip_rect());
    }
    jump
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use craft::ui::testing::Fixture;

    use super::*;

    #[test]
    fn a_short_question_hugs_its_text_and_has_legible_ink_in_both_themes() {
        use craft::theme::{Contrast, Mode, contrast_ratio};

        let mut turn = super::super::tests::sent(0, 1);
        turn.question = "Why?".into();
        let mut chat = Conversation { turns: vec![turn], ..Default::default() };
        let mut f = Fixture::new(move |ui| {
            chat.transcript(ui, 1);
        });
        for mode in [Mode::Light, Mode::Dark] {
            f.room(egui::vec2(450.0, 260.0)).theme(mode, Contrast::Standard).settle();
            let shapes = f.frame_shapes();
            let question = shapes
                .iter()
                .find_map(|s| match s {
                    egui::Shape::Text(t) if t.galley.text() == "Why?" => Some(t),
                    _ => None,
                })
                .expect("question");
            let text = question.galley.rect.translate(question.pos.to_vec2());
            let bubble = shapes
                .iter()
                .filter_map(|s| match s {
                    egui::Shape::Rect(r) if r.fill.a() != 0 && r.rect.contains_rect(text) => Some(r),
                    _ => None,
                })
                .min_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
                .expect("question background");
            assert!(bubble.rect.left() > f.shown().center().x && bubble.rect.width() > text.width());
            let ink = question.galley.job.sections[0].format.color;
            assert!(contrast_ratio(ink.into(), bubble.fill.into()) >= 4.5);
        }
    }

    #[test]
    fn zoom_reflows_both_sides_of_an_exchange_within_the_same_panel() {
        use crate::reading_chat::{tests::sent, text_zoom};

        let question = "How does the observed signal vary across the samples? ".repeat(3);
        let answer = "The first group shows a steadier signal than the second group across all samples. ".repeat(3);
        let mut turn = sent(0, 1);
        turn.question.clone_from(&question);
        turn.result = Some(Ok(answer.clone()));
        let mut chat = Conversation { turns: vec![turn], ..Default::default() };
        let target = Rc::new(RefCell::new(text_zoom::Target::default()));
        let panel = Rc::clone(&target);
        let mut f = Fixture::new(move |ui| {
            panel.borrow_mut().body(ui);
            text_zoom::scope(ui, |ui| {
                chat.transcript(ui, 1);
            });
        });
        f.room(egui::vec2(360., 1000.)).idle(4);
        let lines = |f: &mut Fixture| {
            let shapes = f.frame_shapes();
            [&question, &answer].map(|text| {
                shapes
                    .iter()
                    .find_map(|s| match s {
                        egui::Shape::Text(t) if t.galley.text() == text => Some(t.galley.rows.len()),
                        _ => None,
                    })
                    .expect("the question and answer are visible")
            })
        };
        let before = lines(&mut f);
        f.frame(vec![egui::Event::PointerMoved(f.shown().center())]);
        for _ in 0..5 {
            assert!(target.borrow().take_command(f.ctx(), true));
        }
        f.idle(4);
        assert!(lines(&mut f).into_iter().zip(before).all(|(new, old)| new > old));
    }

    #[test]
    fn scrolling_restores_offscreen_controls_after_a_resize_and_a_completed_reply() {
        let turns: Vec<_> = (0..18)
            .map(|page| Turn {
                measured_row: Default::default(),
                saved_id: None,
                created_ms: page as i64,
                context_allowed: true,
                question: format!("Question {}", page + 1),
                previews: vec![],
                source: Source {
                    page,
                    label: (page + 1).to_string(),
                    generation: 1,
                    document: false,
                    selection: None,
                    archived_selection: false,
                    passage_start: None,
                    page_text: true,
                    image: false,
                },
                result: (page != 17).then(|| Ok("A sentence with several words that can wrap. ".repeat(2 + page % 3))),
            })
            .collect();
        let first_link = turns[0].source.label();
        let last_link = turns[17].source.label();
        let chat = Rc::new(RefCell::new(Conversation { turns, ..Default::default() }));
        let history = chat.clone();
        let mut fixture = Fixture::new(move |ui| {
            history.borrow_mut().transcript(ui, 1);
        });
        fixture.room(egui::vec2(380.0, 260.0)).idle(5);
        assert!(fixture.by_label(&last_link).is_some());
        assert!(fixture.by_label(&first_link).is_none(), "offscreen links should not require a widget every frame");
        let wide = chat.borrow().turns[0].measured_row.borrow().as_ref().unwrap().size.y;

        fixture.room(egui::vec2(165.0, 260.0)).idle(5);
        assert!(chat.borrow().turns[0].measured_row.borrow().as_ref().unwrap().size.y > wide, "a width change must remeasure unseen replies");
        chat.borrow_mut().turns.last_mut().unwrap().result = Some(Ok("The final answer.".repeat(150)));
        fixture.idle(4);
        assert!(fixture.by_label(&last_link).is_some(), "following the bottom must survive the pending answer growing");

        // A wheel gesture at the top of the scroll view can reveal the original source link.
        let events = vec![
            egui::Event::PointerMoved(egui::pos2(80.0, 130.0)),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 20000.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
                source: egui::MouseWheelSource::Wheel,
            },
        ];
        fixture.frame_through(events).idle(30);
        assert!(fixture.by_label(&first_link).is_some(), "scrolling back instantiates the source link");
        assert!(fixture.by_label(&last_link).is_none());
    }

    #[test]
    fn long_markdown_keeps_list_numbers_code_and_links_while_scrolling() {
        let mut answer = String::from("[Start of report](https://example.org/start)\n\n");
        for i in 1..=32 {
            answer.push_str(&format!("1. Observation **{i}**\n   1. Detail A\n   2. Detail B\n"));
        }
        answer.push_str("\n```text\nfirst line\nsecond line\n```\n\n[End of report](https://example.org/end)");
        let turn = Turn {
            measured_row: Default::default(),
            saved_id: None,
            created_ms: 0,
            context_allowed: true,
            question: "What changed?".into(),
            previews: vec![],
            source: Source {
                page: 0,
                label: "1".into(),
                generation: 1,
                document: false,
                selection: None,
                archived_selection: false,
                passage_start: None,
                page_text: true,
                image: false,
            },
            result: Some(Ok(answer.clone())),
        };
        let mut chat = Conversation { turns: vec![turn], ..Default::default() };
        let mut fixture = Fixture::new(move |ui| {
            let _outside = ui.button("Outside the history");
            chat.transcript(ui, 1);
        });
        fixture.room(egui::vec2(380.0, 290.0)).idle(5);
        assert!(fixture.by_label("End of report").is_some());
        assert!(fixture.by_label("Start of report").is_none());
        let drawn =
            |fixture: &mut Fixture, text: &str| fixture.frame_shapes().iter().any(|s| matches!(s, egui::Shape::Text(t) if t.galley.text() == text));
        assert!(drawn(&mut fixture, "32."), "the outer list retains its numbering past skipped entries");
        assert!(drawn(&mut fixture, "2."), "the inner list restarts at each outer item");
        assert!(drawn(&mut fixture, "first line\nsecond line"), "the code fence remains one selectable block");

        let end_link = fixture.by_label("End of report").unwrap();
        let end = end_link.center();
        fixture.frame(vec![egui::Event::PointerMoved(end)]);
        let end_id = fixture.ctx().interaction_snapshot(|i| i.hovered.iter().copied().find(|id| id.value() == end_link.node.raw())).unwrap();
        let copy = fixture.by_label(tl!("Copy answer")).unwrap();
        fixture.press(&copy).release(&copy);
        assert!(fixture.copied().contains(&answer));

        fixture
            .frame_through(vec![
                egui::Event::PointerMoved(end),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 20000.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                    source: egui::MouseWheelSource::Wheel,
                },
            ])
            .idle(30);
        let start = fixture.by_label("Start of report").unwrap().center();
        let outside = fixture.by_label("Outside the history").unwrap().center();
        fixture.drag_hold_at(outside, start - outside);
        assert!(fixture.ctx().widget_rect_last_pass(end_id).is_none(), "dragging from outside must leave the distant link uninstantiated");
        fixture.release_at(start);
        fixture.ctx().options_mut(|o| o.screen_reader = true);
        fixture.idle(2);
        assert!(fixture.ctx().widget_rect_last_pass(end_id).is_some(), "screen reader navigation needs the complete transcript");
    }

    #[test]
    fn dragging_across_a_long_answer_keeps_both_ends_and_copies_the_offscreen_middle() {
        use crate::reading_chat::selection_tests::PARAGRAPH_LAYOUTS;

        let turns = (0..2)
            .map(|turn| Turn {
                measured_row: Default::default(),
                saved_id: None,
                created_ms: turn as i64,
                context_allowed: true,
                question: format!("Question {turn}"),
                previews: vec![],
                source: Source {
                    page: turn,
                    label: turn.to_string(),
                    generation: 1,
                    document: false,
                    selection: None,
                    archived_selection: false,
                    passage_start: None,
                    page_text: true,
                    image: false,
                },
                result: Some(Ok((turn * 64..(turn + 1) * 64)
                    .map(|n| {
                        if n == 63 {
                            return format!("**Marker {n:03}.** The measured variable is $z_i$.");
                        }
                        format!("**Marker {n:03}.** A short sentence.")
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"))),
            })
            .collect();
        let mut chat = Conversation { turns, ..Default::default() };
        let mut fixture = Fixture::new(move |ui| {
            chat.transcript(ui, 1);
        });
        fixture.room(egui::vec2(360., 270.)).idle(5);
        let point = |fixture: &mut Fixture, n, index| {
            let marker = format!("Marker {n:03}.");
            fixture
                .frame_shapes()
                .into_iter()
                .find_map(|shape| match shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(&marker) && (0.0..260.).contains(&t.pos.y) => {
                        Some(t.pos + t.galley.pos_from_cursor(egui::text::CCursor::new(index)).center().to_vec2())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("expected visible {marker}"))
        };
        let anchor = point(&mut fixture, 124, 11);
        let nearby = point(&mut fixture, 123, 0);
        fixture.drag_hold_at(anchor, nearby - anchor);
        PARAGRAPH_LAYOUTS.with(Cell::take);
        fixture.frame(vec![egui::Event::PointerMoved(nearby - egui::vec2(0., 1.))]);
        let during_drag = PARAGRAPH_LAYOUTS.with(Cell::take);
        assert!(during_drag < 64, "a text drag must not lay out a whole answer: {during_drag} paragraphs");

        fixture
            .frame_through(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0., 20_000.),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
                source: egui::MouseWheelSource::Wheel,
            }])
            .idle(30);
        let head = point(&mut fixture, 3, 0);
        fixture.frame(vec![egui::Event::PointerMoved(head)]).idle(2);
        fixture.release_at(head).idle(2);
        fixture.room(egui::vec2(145., 270.)).idle(4);

        PARAGRAPH_LAYOUTS.with(Cell::take);
        fixture.idle(1);
        let after_release = PARAGRAPH_LAYOUTS.with(Cell::take);
        eprintln!("Answer selection laid out {during_drag} paragraphs while dragging and {after_release} after release.");
        assert!(after_release < 64, "keeping the selection must not expand the entire transcript: {after_release} paragraphs");
        fixture.frame(vec![egui::Event::Copy]);
        let copied = fixture.copied();
        let text = copied.last().expect("native text selection survived scrolling the anchor offscreen and releasing");
        assert!(text.starts_with("Marker 003.") && text.ends_with("Marker 124."), "copied endpoints: {text}");
        for n in 3..=124 {
            assert!(text.contains(&format!("Marker {n:03}.")), "omitted paragraph {n}");
        }
        assert!(text.contains('z'), "copy should retain the equation in the offscreen paragraph");
    }

    #[test]
    fn copying_a_reply_keeps_its_paragraphs_and_its_earlier_source_is_inactive() {
        let answer = "第一段。\n\nSecond paragraph.\nAnother line.";
        let source = Source {
            page: 3,
            label: "iv".into(),
            generation: 1,
            document: false,
            selection: None,
            archived_selection: false,
            passage_start: None,
            page_text: true,
            image: false,
        };
        let page_link = source.label();
        let turn = Turn {
            measured_row: Default::default(),
            saved_id: None,
            created_ms: 0,
            context_allowed: true,
            question: "Why?".into(),
            previews: vec![],
            source,
            result: Some(Ok(answer.into())),
        };
        let generation = Rc::new(Cell::new(1));
        let revision = Rc::clone(&generation);
        let jumped = Rc::new(Cell::new(None));
        let target = Rc::clone(&jumped);
        let mut chat = Conversation { turns: vec![turn], ..Default::default() };
        let mut fixture = Fixture::new(move |ui| {
            if let Some(source) = chat.transcript(ui, revision.get()) {
                target.set(Some(source.page));
            }
        });
        fixture.settle();
        let (pos, reply) = fixture
            .frame_shapes()
            .into_iter()
            .find_map(|shape| match shape {
                egui::Shape::Text(text) if text.galley.text() == answer => Some((text.pos, text.galley)),
                _ => None,
            })
            .unwrap();
        assert!(reply.rows[1].height() < reply.rows[0].height(), "the paragraph gap has its own smaller leading");
        let point = |index| pos + reply.pos_from_cursor(egui::text::CCursor::new(index)).center().to_vec2();
        let (start, end) = (point(6), point(12));
        fixture.drag_at(start, end - start).frame(vec![egui::Event::Copy]);
        assert!(fixture.copied().iter().any(|s| s == "Second"), "a selection inside one paragraph can be copied");
        let copy = fixture.by_label(tl!("Copy answer")).unwrap();
        fixture.press(&copy).release(&copy);
        assert!(fixture.copied().iter().any(|text| text == answer));
        let link = fixture.by_label(&page_link).unwrap();
        fixture.click(&link);
        assert_eq!(jumped.get(), Some(3));
        generation.set(2);
        fixture.idle(2);
        assert!(fixture.by_label(&page_link).is_none());
        let earlier = format!("{page_link} · {}", tl!("Earlier document revision"));
        let earlier_text = fixture.texts().iter().find(|run| run.text == earlier).unwrap();
        let center = earlier_text.rect.center();
        jumped.set(None);
        fixture.click_at(center);
        assert_eq!(jumped.get(), None, "an earlier revision is visible without navigating");
    }
}
