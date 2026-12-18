//! Measured cells retain the original grid's row heights, column widths and widget IDs.
use super::{Env, HistoryViewport, rgba_color};
use craft_flow::{FBlock, FTable};
use egui::{Rect, Stroke, Ui};

#[derive(Default)]
pub(super) struct Measurements {
    col_width: f32,
    cells: Vec<Rect>,
}

pub(super) fn show(ui: &mut Ui, table: &FTable, measured: &mut Measurements, visible: Option<HistoryViewport<'_>>, em: f32) {
    let cols = table.rows.first().map_or(1, |r| r.len().max(1));
    let spacing = egui::vec2(em * 0.9, em * 0.66);
    let col_width = ((ui.available_width() - spacing.x * (cols - 1) as f32) / cols as f32).floor().max(4.0 * em);
    let env = Env::of(ui);
    let tokens = &env.tokens;
    let divider = Stroke::new(tokens.stroke.thin, rgba_color(tokens.color.line.divider));
    if col_width != measured.col_width {
        measured.col_width = col_width;
        measured.cells.clear();
    }
    egui::ScrollArea::horizontal().id_salt("answer-table-scroll").auto_shrink([false, true]).show(ui, |ui| {
        let grid = egui::Grid::new(ui.scope_id().with("answer-table")).striped(false).spacing(spacing);
        grid.min_col_width(col_width).max_col_width(col_width).show(ui, |ui| {
            let viewport = visible.filter(|_| !ui.is_sizing_pass());
            let mut next_cell = 0;
            for (row_index, row) in table.rows.iter().enumerate() {
                if row_index > 0 {
                    let y = ui.cursor().top() - spacing.y * 0.5;
                    if ui.clip_rect().y_range().contains(y) {
                        ui.painter().hline(ui.min_rect().x_range(), y, divider);
                    }
                }
                for cell in row {
                    let index = next_cell;
                    let viewport = viewport.map(|v| v.item(2, index));
                    next_cell += 1;
                    let origin = ui.cursor().min.to_vec2();
                    if let (Some(local), Some(viewport)) = (measured.cells.get(index), viewport) {
                        let rect = local.translate(origin);
                        if !viewport.keeps_cell(rect, ui.clip_rect()) {
                            // Match Ui::vertical's single parent allocation, including its auto ID.
                            ui.advance_cursor_after_rect(rect);
                            continue;
                        }
                    }
                    let response = ui.vertical(|ui| {
                        ui.set_width(col_width);
                        for block in &cell.blocks {
                            if let FBlock::Para(p) = block {
                                super::inlines(ui, p, cell.header, em);
                            }
                        }
                    });
                    if let Some(v) = viewport {
                        v.record(response.response.rect, ui.clip_rect());
                    }
                    if !ui.is_sizing_pass() {
                        let local = response.response.rect.translate(-origin);
                        if let Some(old) = measured.cells.get_mut(index) {
                            *old = local;
                        } else {
                            measured.cells.push(local);
                        }
                    }
                }
                ui.end_row();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Instant;

    use super::super::{Measurements, show};
    use crate::reading_chat::selection_tests::PARAGRAPH_LAYOUTS;
    use craft::ui::testing::Fixture;

    #[test]
    fn scrolling_a_long_table_only_lays_out_visible_cells() {
        let mut source = "| Sample | Observation | Reference |\n| --- | --- | --- |\n".to_string();
        for row in 0..160 {
            let note = if row % 3 == 0 { "A long observation that wraps across several lines in a narrow column." } else { "OK" };
            source.push_str(&format!("| [Sample {row}](https://example.org/s{row}) | {note} | Run {row} |\n"));
        }
        let filtered = Rc::new(Cell::new(false));
        let offset = Rc::new(Cell::new(0.0));
        let extent = Rc::new(Cell::new(egui::Vec2::ZERO));
        let max_offset = Rc::new(Cell::new(0.0));
        let mut f = Fixture::new({
            let (filtered, offset, extent) = (filtered.clone(), offset.clone(), extent.clone());
            let max_offset = max_offset.clone();
            let mut cache = Measurements::default();
            move |ui| {
                let area = egui::ScrollArea::vertical().vertical_scroll_offset(offset.get()).show(ui, |ui| {
                    show(ui, &source, &mut cache, filtered.get().then(|| ui.clip_rect().into()));
                });
                extent.set(area.content_size);
                max_offset.set((area.content_size.y - area.inner_rect.height()).max(0.));
            }
        });
        f.room(egui::vec2(320., 240.)).idle(4);
        let full_extent = extent.get();
        let profile = |f: &mut Fixture, mode| {
            PARAGRAPH_LAYOUTS.with(Cell::take);
            let start = Instant::now();
            f.idle(12);
            let work = PARAGRAPH_LAYOUTS.with(Cell::take);
            eprintln!("Markdown table {mode}: 12 frames in {:?}, {work} cell paragraphs", start.elapsed());
            work
        };
        let full = profile(&mut f, "full");
        filtered.set(true);
        f.idle(3);
        let clipped = profile(&mut f, "visible");
        assert!(clipped * 4 < full, "offscreen cells should not be laid out, full {full}, clipped {clipped}");
        assert_eq!(full_extent, extent.get(), "culling keeps the width and every wrapped row's height");
        let first = f.by_label("Sample 0").unwrap();
        assert!(first.center().y < 240.);
        assert!(f.by_label("Sample 159").is_none());
        offset.set(max_offset.get());
        f.idle(4);
        let last = f.by_label("Sample 159").unwrap();
        assert!((0.0..240.).contains(&last.center().y));
        assert!(f.by_label("Sample 0").is_none());
        filtered.set(false);
        f.idle(2);
        assert_eq!(
            last.center(),
            f.by_label("Sample 159").unwrap().center(),
            "a link keeps its layout when full keyboard or selection access resumes"
        );
        assert!(f.by_label("Sample 0").is_some(), "full traversal exposes offscreen cells");
    }

    #[test]
    fn a_wide_table_preserves_links_and_selection_across_cells() {
        let source = "| A | B | C | D | E | F | G | H |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n| Alpha | Bravo | C | D | E | F | G | [Last link](https://example.org/last) |";
        let full = Rc::new(Cell::new(false));
        let mut f = Fixture::new({
            let full = full.clone();
            let mut cache = Measurements::default();
            move |ui| show(ui, source, &mut cache, (!full.get()).then(|| ui.clip_rect().into()))
        });
        f.room(egui::vec2(250., 230.)).idle(4);
        let endpoints = |target: &str, right: bool, f: &mut Fixture| {
            f.frame_shapes()
                .into_iter()
                .find_map(|shape| match shape {
                    egui::Shape::Text(t) if t.galley.text() == target => {
                        let x = if right { t.galley.size().x - 0.1 } else { 0.1 };
                        Some(t.pos + egui::vec2(x, t.galley.size().y * 0.5))
                    }
                    _ => None,
                })
                .unwrap()
        };
        let left = endpoints("Alpha", false, &mut f);
        assert!(f.by_label("Last link").is_none());
        let shift = |x| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(x, 0.),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        };
        f.frame_through(vec![egui::Event::PointerMoved(left), shift(-1000.)]).idle(24);
        let last = f.by_label("Last link").unwrap();
        assert!((0.0..250.).contains(&last.center().x));
        let right_id = last.node;
        full.set(true);
        f.idle(2);
        assert_eq!(f.by_label("Last link").unwrap().node, right_id, "horizontal culling preserves focus IDs");
        for _ in 0..24 {
            f.key(egui::Key::Tab, egui::Modifiers::NONE);
            if f.ctx().memory(|m| m.focused()).is_some_and(|id| id.value() == right_id.raw()) {
                break;
            }
        }
        assert!(f.ctx().memory(|m| m.focused()).is_some_and(|id| id.value() == right_id.raw()), "the link is a keyboard focus stop");
        f.key(egui::Key::Enter, egui::Modifiers::NONE);

        assert!(f.opened().iter().any(|(url, _)| url == "https://example.org/last"));
        f.frame_through(vec![egui::Event::PointerMoved(last.center()), shift(1000.)]).idle(24);
        let from = endpoints("Alpha", false, &mut f);
        let to = endpoints("Bravo", true, &mut f);
        f.drag_at(from, to - from).frame(vec![egui::Event::Copy]);
        assert!(f.copied().iter().any(|s| s.contains("Alpha") && s.contains("Bravo")), "selection across two cells can be copied");
    }
}
