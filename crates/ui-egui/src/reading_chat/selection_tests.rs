//! Exercise a real page selection while the reading assistant shares its window.
mod inline_baselines;

use std::cell::Cell;
use std::time::{Duration, Instant};

use egui::{Event, Modifiers, PointerButton};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::{PdfCraftApp, Service, harness::Harnesses, tests::sent};
use crate::RightPanel;

thread_local! {
    // Count the actual paragraph widget/layout path, including widgets clipped before paint.
    pub(super) static PARAGRAPH_LAYOUTS: Cell<usize> = const { Cell::new(0) };
}

fn reader() -> Harness<'static, PdfCraftApp> {
    let pdf = pdfcraft_testkit::Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 540] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>")
        .obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        .stream("", b"BT /F1 14 Tf 48 396 Td (Drag selection across these words.) Tj ET")
        .build();
    Harness::builder().with_size(egui::vec2(1400., 900.)).with_step_dt(1. / 60.).build_eframe(move |cc| {
        PdfCraftApp::install_runtime(&cc.egui_ctx);
        let mut app = PdfCraftApp::for_unit_tests();
        app.reading_chat.harnesses = Harnesses::unavailable();
        app.reading_chat.models.asked = true;
        app.set_option(&cc.egui_ctx, "left", "closed").unwrap();
        app.open_bytes(&cc.egui_ctx, "selection.pdf", None, pdf).unwrap();
        app.set_right(None);
        app
    })
}

#[test]
fn local_sources_are_managed_in_model_settings() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::NodeT as _;

    let mut h = reader();
    h.set_size(egui::vec2(1400., 1200.));
    let ctx = h.ctx.clone();
    let app = h.state_mut();
    app.set_option(&ctx, "language", "en").unwrap();
    let (_, id) = app.active_ids().unwrap();
    app.reading_chat.local_sources.insert(id, vec![std::env::temp_dir().join("notes.md")]);
    app.set_right(Some(RightPanel::ReadingChat));
    h.run_steps(12);

    assert!(h.query_all_by_label("Sources").next().is_none());
    assert!(h.query_all_by_value("Local sources: notes.md").next().is_some());
    h.get_by_label("Model settings").click();
    h.run_steps(4);
    assert!(h.query_all_by_role_and_label(Role::MultilineTextInput, "Question").next().is_none());
    h.get_by_role_and_label(Role::Button, "Sources").click();
    h.run_steps(4);
    let automatic = h.get_by_role_and_label(Role::CheckBox, "Automatic search");
    assert_eq!(automatic.accesskit_node().toggled(), Some(Toggled::True));
    // The full row also receives clicks when a narrow, inline checkmark is painted by mistake.
    let row = automatic.rect();
    assert!(h.output().shapes.iter().any(|entry| {
        matches!(&entry.shape, egui::Shape::Path(mark) if mark.points.len() == 3 && mark.points.iter().all(|point| row.contains(*point) && point.x > row.center().x))
    }));
    automatic.click();
    h.run_steps(3);
    assert!(h.state().reading_chat.conversations[&(id, Service::Local)].search_disabled);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);

    // Files belong to the PDF. The search preference belongs to this provider's conversation.
    h.get_by_role_and_label(Role::Button, "Model service").click();
    h.run_steps(3);
    h.get_by_label("OpenAI-compatible").click();
    h.run_steps(4);
    h.get_by_role_and_label(Role::Button, "Sources").click();
    h.run_steps(4);
    assert_eq!(h.get_by_role_and_label(Role::CheckBox, "Automatic search").accesskit_node().toggled(), Some(Toggled::True));
    h.get_by_label("Remove source notes.md").click();
    h.run_steps(4);
    assert!(h.state().reading_chat.local_sources[&id].is_empty());
    h.get_by_role_and_label(Role::Button, "Done").click();
    h.run_steps(4);
    assert!(h.query_all_by_role_and_label(Role::MultilineTextInput, "Question").next().is_some());
    assert!(h.query_all_by_label("Sources").next().is_none());
    assert!(h.query_all_by_value("Local sources: notes.md").next().is_none());
}

#[test]
fn enter_and_send_queue_followups_without_replacing_the_pending_turn() {
    use egui::accesskit::Role;

    let mut h = reader();
    let ctx = h.ctx.clone();
    let app = h.state_mut();
    app.set_option(&ctx, "language", "en").unwrap();
    let (_, id) = app.active_ids().unwrap();
    let key = (id, Service::Local);
    app.reading_chat.models.selected = "test-model".into();
    app.reading_chat.models.names.push("test-model".into());
    let (_keep_pending, receiver) = std::sync::mpsc::channel();
    let chat = app.reading_chat.conversations.entry(key).or_default();
    let mut first = sent(0, app.session.get(id).unwrap().edit_generation());
    first.question = "Original question".into();
    chat.turns.push(first);
    chat.pending = Some(receiver);
    app.set_right(Some(RightPanel::ReadingChat));
    h.run_steps(10);

    let enter_text = |h: &mut Harness<'_, PdfCraftApp>, text: &str| {
        h.get_by_role_and_label(Role::MultilineTextInput, "Question").click();
        h.run_steps(2);
        h.event(Event::Text(text.into()));
        h.run_steps(2);
    };
    enter_text(&mut h, "First follow-up");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    enter_text(&mut h, "Second follow-up");
    h.get_by_role_and_label(Role::Button, "Queue message").click();
    h.run_steps(4);

    assert!(h.get_by_role_and_label(Role::MultilineTextInput, "Question").is_focused());
    let chat = &h.state().reading_chat.conversations[&key];
    assert_eq!(chat.queued.iter().map(|q| q.question.as_str()).collect::<Vec<_>>(), ["First follow-up", "Second follow-up"]);
    assert!(chat.draft.is_empty());
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.turns[0].question, "Original question");
    assert!(chat.pending.is_some() && chat.turns[0].result.is_none());

    h.get_by_role_and_label(Role::Button, "Remove queued message: First follow-up").click();
    h.run_steps(3);
    let chat = &h.state().reading_chat.conversations[&key];
    assert_eq!(chat.queued.len(), 1);
    assert_eq!(chat.queued[0].question, "Second follow-up");
    assert!(h.query_all_by_label("Remove queued message: First follow-up").next().is_none());
}

fn drag(h: &mut Harness<'static, PdfCraftApp>, scenario: &str) -> (String, usize) {
    h.state_mut().views[0].clear_selection();
    h.run_steps(30); // Settle dock geometry and separate the successive presses from a double-click.
    let deadline = Instant::now() + Duration::from_secs(30);
    while h.state().views[0].glyph_screen_pos(0, 25).is_none() || h.state().render_pending() {
        assert!(Instant::now() < deadline, "the generated page and its text layer must be ready for the drag");
        h.step();
        std::thread::yield_now();
    }
    let glyph = |index| h.state().views[0].glyph_screen_pos(0, index).unwrap();
    let (start, end) = (glyph(0), glyph(25));
    h.hover_at(start);
    h.step();
    h.drag_at(start);
    h.step();
    let mut times = Vec::new();
    let mut most_paragraphs = 0;
    let mut halfway_selection = None;
    for position in 1..=24 {
        PARAGRAPH_LAYOUTS.with(Cell::take);
        h.hover_at(start.lerp(end, position as f32 / 24.));
        let begin = Instant::now();
        h.step(); // One queued PointerMoved and the full application frame that consumes it.
        times.push(begin.elapsed());
        most_paragraphs = most_paragraphs.max(PARAGRAPH_LAYOUTS.with(Cell::get));
        if position == 12 {
            halfway_selection = h.state().views[0].selected_text();
        }
    }
    h.event(Event::PointerButton { pos: end, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    times.sort_unstable();
    let percentile = |p: usize| times[(p * times.len()).div_ceil(100) - 1];
    eprintln!("{scenario}: pointer-move frame p50 {:?}, p90 {:?}, peak paragraph layouts {most_paragraphs}", percentile(50), percentile(90));
    let selected = h.state().views[0].selected_text().expect("the real pointer drag must select page text");
    let halfway = halfway_selection.expect("the page must extend its selection before the pointer is released");
    assert!(!halfway.is_empty() && selected.starts_with(&halfway) && selected.len() > halfway.len());
    (selected, most_paragraphs)
}

#[test]
fn pdf_text_drag_keeps_sidebar_layout_bounded() {
    let mut h = reader();
    let (expected, closed_work) = drag(&mut h, "closed sidebar");
    assert!(expected.contains("selection across"), "select the words painted on the PDF");
    assert_eq!(closed_work, 0, "the hidden transcript should do no layout work");

    const PARAGRAPHS: usize = 128;
    let app = h.state_mut();
    let (_, id) = app.active_ids().unwrap();
    let revision = app.session.get(id).unwrap().edit_generation();
    let mut reply = sent(0, revision);
    let visible_tail: String = (0..PARAGRAPHS).map(|i| format!("**Finding {i}**. Compare the reported results.\n\n")).collect();
    reply.result = Some(Ok(visible_tail.clone()));
    let chat_key = (id, Service::Local);
    app.reading_chat.conversations.entry(chat_key).or_default().turns.push(reply);
    app.set_right(Some(RightPanel::ReadingChat));
    let (selected, history_work) = drag(&mut h, "long Markdown reply");
    assert_eq!(selected, expected);
    let last_finding = format!("Finding {}", PARAGRAPHS - 1);
    assert!(h.query_all_by_label_contains(&last_finding).next().is_some());

    // Hold an unanswered request in memory. Its visible pending turn shares the viewport with the previous reply.
    let (_sender, receiver) = std::sync::mpsc::channel();
    let chat = h.state_mut().reading_chat.conversations.get_mut(&chat_key).unwrap();
    let mut pending = sent(0, revision);
    pending.created_ms = 1;
    chat.turns.push(pending);
    chat.pending = Some(receiver);
    let (selected, pending_work) = drag(&mut h, "waiting for a reply");
    assert_eq!(selected, expected);
    assert!(h.state().reading_chat.conversations[&chat_key].pending.is_some());
    assert!(h.query_all_by_label_contains(&last_finding).next().is_some());
    for work in [history_work, pending_work] {
        assert!(work < PARAGRAPHS / 2, "dragging should lay out only the visible part of the long reply, observed {work} of {PARAGRAPHS}");
    }

    let mut longer_reply = sent(0, revision);
    let prefix = "**Earlier finding**. Compare the reported results.\n\n".repeat(3 * PARAGRAPHS);
    longer_reply.result = Some(Ok(prefix + &visible_tail));
    h.state_mut().reading_chat.conversations.get_mut(&chat_key).unwrap().turns[0] = longer_reply;
    let (selected, longer_work) = drag(&mut h, "waiting with four times the history");
    assert_eq!(selected, expected);
    assert!(h.query_all_by_label_contains(&last_finding).next().is_some());
    assert!(longer_work <= pending_work + 1, "the same visible tail should require the same layout work: {pending_work} grew to {longer_work}");
}

#[test]
fn selecting_an_answer_does_not_restart_dock_layout() {
    let mut h = reader();
    let ctx = h.ctx.clone();
    let app = h.state_mut();
    let (_, id) = app.active_ids().unwrap();
    let mut turn = sent(0, app.session.get(id).unwrap().edit_generation());
    let target = "Compare the measured signals.";
    turn.result = Some(Ok(format!("> An observation.\n\n1. A wrapped explanation of the observations.\n\n{target}")));
    app.reading_chat.conversations.entry((id, Service::Local)).or_default().turns.push(turn);
    app.set_right(Some(RightPanel::ReadingChat));
    app.set_option(&ctx, "zoom", "400%").unwrap();
    h.run_steps(20);
    let (from, to) = h
        .output()
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == target => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                Some((rect.left_center().lerp(rect.center(), 0.2), rect.center()))
            }
            _ => None,
        })
        .expect("the answer is visible");
    let view = &h.state().views[0];
    assert!(view.page_screen_rect(0).unwrap().contains(to) && !view.viewport_rect().contains(to), "the page extends behind the sidebar");
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    // One pointer move is one normal UI frame. Allow a transition pass as selection begins.
    const MOVES: u32 = 24;
    let first_pass = h.ctx.cumulative_pass_nr();
    for i in 1..=MOVES {
        h.hover_at(from.lerp(to, i as f32 / MOVES as f32));
        h.step();
    }
    let drag_passes = h.ctx.cumulative_pass_nr() - first_pass;
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    assert!(h.ctx.plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection());
    assert!(drag_passes <= u64::from(MOVES) + 1, "a stable chat dock ran {drag_passes} layout passes for {MOVES} moves");
    let settled = h.ctx.cumulative_pass_nr();
    h.run_steps(12);
    assert_eq!(h.ctx.cumulative_pass_nr() - settled, 12, "keeping the selected answer visible should take one pass per frame");
}

fn painted_text(h: &Harness<'_, PdfCraftApp>, text: &str) -> Option<egui::Rect> {
    h.output().shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(run) if run.galley.text() == text => Some(run.galley.rect.translate(run.pos.to_vec2())),
        _ => None,
    })
}

#[test]
fn option_wheel_resizes_the_hovered_chat_and_leaves_plain_wheel_to_scroll() {
    use egui::{MouseWheelSource, MouseWheelUnit, TouchPhase, accesskit::Role};

    const LAST: &str = "Last observation.";
    let mut h = reader();
    let app = h.state_mut();
    let (_, id) = app.active_ids().unwrap();
    let mut turn = sent(0, app.session.get(id).unwrap().edit_generation());
    turn.result = Some(Ok("**Observation.**\n\n".repeat(60) + LAST));
    app.reading_chat.conversations.entry((id, Service::Local)).or_default().turns.push(turn);
    app.set_right(Some(RightPanel::ReadingChat));
    h.run_steps(12);
    let pdf_zoom = h.state().views[0].zoom();
    let before = painted_text(&h, LAST).unwrap();
    let wheel = |unit, source, dy, modifiers| Event::MouseWheel { unit, source, delta: egui::vec2(0.0, dy), modifiers, phase: TouchPhase::Move };

    h.hover_at(before.center());
    h.event(wheel(MouseWheelUnit::Line, MouseWheelSource::Wheel, 1.0, Modifiers::ALT));
    h.run_steps(4);
    let larger = painted_text(&h, LAST).unwrap();
    assert!(larger.width() > before.width());
    let composer = h.get_by_role_and_label(Role::MultilineTextInput, "Question");
    let footer = composer.rect().center();
    composer.click();
    h.run_steps(2);
    h.hover_at(footer);
    let point_delta = -craft::behavior::WheelNotch::DEFAULT.points(0.0) / 4.0;
    for _ in 0..4 {
        h.event(wheel(MouseWheelUnit::Point, MouseWheelSource::Trackpad, point_delta, Modifiers::ALT));
        h.step();
    }
    h.run_steps(4);
    assert_eq!(painted_text(&h, LAST).unwrap().width(), before.width(), "fine trackpad motion over the composer shrinks the answer");
    h.event(wheel(MouseWheelUnit::Point, MouseWheelSource::Momentum, point_delta * 8.0, Modifiers::ALT));
    h.run_steps(2);
    assert_eq!(painted_text(&h, LAST).unwrap().width(), before.width(), "zoom stops when the fingers lift");
    assert_eq!(h.state().views[0].zoom(), pdf_zoom);

    h.hover_at(h.state().views[0].viewport_rect().center());
    h.event(wheel(MouseWheelUnit::Line, MouseWheelSource::Wheel, 1.0, Modifiers::ALT));
    h.run_steps(4);
    assert_eq!(painted_text(&h, LAST).unwrap().width(), before.width(), "a focused composer cannot steal wheel input from the page");
    h.hover_at(painted_text(&h, LAST).unwrap().center());
    h.event(wheel(MouseWheelUnit::Point, MouseWheelSource::Trackpad, 1800.0, Modifiers::NONE));
    h.run_steps(30);
    assert!(painted_text(&h, LAST).is_none(), "ordinary wheel movement scrolls back through the transcript");
}

#[test]
fn zoom_shortcuts_resize_the_answer_or_the_pdf_in_the_active_region() {
    use craft::keymap::{Chord, Key as NativeKey, Mods};
    use craft::ui::runtime::commands::{FireSource, fire};
    use craft::ui::runtime::windows::{KeyEquivalent, WindowHost};
    use egui::Key;
    use egui::accesskit::Role;

    const ANSWER: &str = "Compare the signals.";
    let mut h = reader();
    craft::ui::testing::windows::set_os(&h.ctx, craft::host::target::Os::Mac);
    let app = h.state_mut();
    let (_, id) = app.active_ids().unwrap();
    let mut turn = sent(0, app.session.get(id).unwrap().edit_generation());
    turn.result = Some(Ok(ANSWER.into()));
    app.reading_chat.conversations.entry((id, Service::Local)).or_default().turns.push(turn);
    app.set_right(Some(RightPanel::ReadingChat));
    h.run_steps(12);

    let painted = |h: &Harness<'_, PdfCraftApp>, text: &str| {
        painted_text(h, text).unwrap_or_else(|| panic!("the reading assistant must draw {text:?} at the current scale"))
    };
    let before = painted(&h, ANSWER);
    let pdf_zoom = h.state().views[0].zoom();
    h.hover_at(before.center());
    h.step();
    h.key_press_modifiers(Modifiers::MAC_CMD | Modifiers::COMMAND, Key::Equals);
    h.run_steps(4);
    let enlarged = painted(&h, ANSWER);
    assert!(enlarged.width() > before.width(), "typing ⌘= over the answer enlarges the rendered words");
    assert_eq!(h.state().views[0].zoom(), pdf_zoom);

    let question = h.get_by_role_and_label(Role::MultilineTextInput, "Question");
    question.click();
    h.run_steps(2);
    h.event(Event::Text("a draft".into()));
    h.run_steps(2);
    h.remove_cursor();
    h.step();
    let draft_width = painted(&h, "a draft").width();
    let host = WindowHost::of(&h.ctx);
    host.key_equivalent(host.key_window(), KeyEquivalent::Tap(Chord::new(Mods::CMD, NativeKey::Minus)));
    h.run_steps(4);
    assert!(painted(&h, ANSWER).width() < enlarged.width());
    assert!(painted(&h, "a draft").width() < draft_width, "the font in the focused editor follows the answer");
    let question = h.get_by_role_and_label(Role::MultilineTextInput, "Question");
    assert!(question.is_focused());
    assert_eq!(question.value().as_deref(), Some("a draft"));
    assert_eq!(h.state().views[0].zoom(), pdf_zoom);

    let smaller = painted(&h, ANSWER).width();
    host.key_equivalent(host.key_window(), KeyEquivalent::Tap(Chord::new(Mods::CMD, NativeKey::Equals)));
    h.run_steps(4);
    let native_equals = painted(&h, ANSWER).width();
    assert!(native_equals > smaller, "the unshifted ⌘= key equivalent enlarges the focused assistant");
    assert!(h.get_by_role_and_label(Role::MultilineTextInput, "Question").is_focused());
    assert_eq!(h.state().views[0].zoom(), pdf_zoom);

    // With a focused text field, AppKit's menu driver can also relay the shortcut as a menu command.
    fire(&h.ctx, "view.zoom.in", FireSource::Menu);
    h.run_steps(4);
    let width = painted(&h, ANSWER).width();
    assert!(width > native_equals);
    assert_eq!(h.state().views[0].zoom(), pdf_zoom);
    let page = h.state().views[0].viewport_rect().center();
    h.hover_at(page);
    h.step();
    h.drag_at(page);
    h.step();
    h.event(Event::PointerButton { pos: page, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    h.key_press_modifiers(Modifiers::MAC_CMD | Modifiers::COMMAND, Key::Plus);
    h.run_steps(4);
    assert!(h.state().views[0].zoom() > pdf_zoom);
    assert_eq!(painted(&h, ANSWER).width(), width, "a document zoom keeps the reading assistant at its chosen size");
}
