//! Native presentation of model answers. The archive, model context and Copy answer retain the source.
mod equation;
mod inline_flow;
mod math_source;
mod plain;
mod table;

use super::transcript::{HistoryViewport, selectable_label};

use std::sync::Arc;

use craft::ui::{runtime::env::Env, style::rgba_color};
use craft_flow::{FBlock, FTable, Fmt, Inline, Kind, ListInfo, Para};
use egui::cache::{ComputerMut, FrameCache};
use egui::text::{LayoutJob, TextFormat};
use egui::{FontId, Frame, Label, RichText, Stroke, Ui};

#[derive(Default)]
struct Parse;

enum Answer {
    Plain(plain::PlainAnswer),
    Markdown { blocks: Vec<Block>, fingerprint: u64 },
}

enum Block {
    Paragraph(Box<Para>, Option<(usize, String)>),
    Table(FTable),
    Code(String),
}

#[derive(Default)]
pub(super) struct Measurements {
    fingerprint: Option<u64>,
    sizes: Vec<egui::Vec2>,
    tables: std::collections::HashMap<usize, table::Measurements>,
}

impl ComputerMut<&str, Arc<Answer>> for Parse {
    fn compute(&mut self, source: &str) -> Arc<Answer> {
        let math = math_source::prepare(source);
        let markdown = math.as_ref().map_or(source, |m| m.markdown.as_str());
        let prepared = cjk_boundaries(markdown);
        let mut flow = craft_markdown::parse(prepared.as_ref().map_or(markdown, |(s, _)| s.as_str()));
        if let Some((_, marker)) = prepared {
            strip_boundaries(&mut flow.blocks, marker);
        }
        if let Some(math) = math {
            math.restore(&mut flow.blocks);
        }
        // A plain reply retains the original line breaks, selectable as a single block.
        let plain = flow.blocks.iter().all(|b| {
            matches!(b, FBlock::Para(p) if p.kind == Kind::Normal && p.list.is_none()
            && p.inlines.iter().all(|i| matches!(i, Inline::Text(_, fmt) if *fmt == Fmt::default())))
        }) && flow
            .blocks
            .iter()
            .filter_map(|b| if let FBlock::Para(p) = b { Some(p) } else { None })
            .flat_map(|p| &p.inlines)
            .filter_map(|i| if let Inline::Text(s, _) = i { Some(s) } else { None })
            .flat_map(|s| s.split_whitespace())
            .eq(source.split_whitespace());
        Arc::new(if plain {
            Answer::Plain(Default::default())
        } else {
            Answer::Markdown { blocks: group_blocks(flow.blocks), fingerprint: egui::util::hash(source) }
        })
    }
}

// The importer follows CommonMark punctuation and whitespace rules. Models often write
// "**方法： ** 正文" or "**方法：**正文", which can consume the *next* valid strong pair.
// Supply letter boundaries only for the parse. Keep all original characters, including
// code/escaped text, and remove the boundaries from the resulting runs and link targets.
fn cjk_boundaries(source: &str) -> Option<(String, char)> {
    if !source.contains("**") {
        return None;
    }
    let marker = ['\u{20000}', '\u{20001}', '\u{20002}'].into_iter().find(|c| !source.contains(*c))?;
    let mut previous = None;
    let mut copied = 0;
    let mut result = String::new();
    for (at, _) in source.match_indices("**") {
        if source.as_bytes().get(at.wrapping_sub(1)) == Some(&b'*')
            || source.as_bytes().get(at + 2) == Some(&b'*')
            || source[..at].bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
        {
            previous = None;
            continue;
        }
        let Some(start) = previous.replace(at) else { continue };
        let inner = &source[start + 2..at];
        if inner.is_empty() || inner.starts_with(char::is_whitespace) || inner.contains(['\n', '\r', '*', '`', '\\']) {
            continue;
        }
        previous = None;
        let label = inner.trim_end();
        if !label.chars().any(|c| matches!(c, '\u{3400}'..='\u{9fff}')) {
            continue;
        }
        let next = source[at + 2..].chars().next();
        let punct = |c: char| "：。！？（）「」《》【】，、；:".contains(c);
        let edge = inner.len() != label.len()
            || (label.ends_with(punct) && next.is_some_and(char::is_alphanumeric))
            || (label.starts_with(punct) && source[..start].chars().next_back().is_some_and(char::is_alphanumeric));
        if !edge {
            continue;
        }
        result.push_str(&source[copied..start + 2]);
        result.push(marker);
        result.push_str(inner);
        result.push(marker);
        copied = at;
    }
    if result.is_empty() {
        return None;
    }
    result.push_str(&source[copied..]);
    Some((result, marker))
}

fn strip_boundaries(blocks: &mut [FBlock], marker: char) {
    for block in blocks {
        match block {
            FBlock::Table(t) => {
                for cell in t.rows.iter_mut().flatten() {
                    strip_boundaries(&mut cell.blocks, marker);
                }
            }
            FBlock::Para(p) => {
                for inline in &mut p.inlines {
                    match inline {
                        Inline::Text(text, fmt) => {
                            if fmt.bold && !fmt.code && text.ends_with(marker) {
                                text.pop();
                                text.truncate(text.trim_end().len());
                            }
                            text.retain(|c| c != marker);
                            if let Some(target) = &mut fmt.link
                                && target.contains(marker)
                            {
                                *target = target.replace(marker, "").into();
                            }
                        }
                        Inline::Image(image) => image.alt.retain(|c| c != marker),
                        _ => {}
                    }
                }
            }
        }
    }
}

// Assign list numbers and join code lines once so every display block can be drawn independently.
fn group_blocks(blocks: Vec<FBlock>) -> Vec<Block> {
    let mut numbers = Vec::new();
    let mut blocks = blocks.into_iter().peekable();
    let mut grouped = Vec::new();
    while let Some(block) = blocks.next() {
        grouped.push(match block {
            FBlock::Table(table) => {
                numbers.clear();
                Block::Table(table)
            }
            FBlock::Para(p) => {
                let marker = list_marker(&mut numbers, p.list);
                if p.kind == Kind::Code {
                    let mut code = p.text();
                    while let Some(FBlock::Para(line)) = blocks.next_if(|b| matches!(b, FBlock::Para(p) if p.kind == Kind::Code && p.list.is_none()))
                    {
                        code.push('\n');
                        code.push_str(&line.text());
                    }
                    Block::Code(code)
                } else {
                    Block::Paragraph(Box::new(p), marker)
                }
            }
        });
    }
    grouped
}

pub(super) fn show(ui: &mut Ui, source: &str, measured: &mut Measurements, visible: Option<HistoryViewport<'_>>) {
    let env = Env::of(ui);
    let tokens = &env.tokens;
    let em = tokens.typography.body_large.size;
    let answer = ui.memory_mut(|memory| Arc::clone(memory.caches.cache::<FrameCache<Arc<Answer>, Parse>>().get(source)));
    ui.scope(|ui| {
        // Readable ink also reaches the native labels used by code, links and equations.
        let visuals = ui.visuals_mut();
        visuals.override_text_color = Some(rgba_color(tokens.color.text.normal));
        visuals.hyperlink_color = rgba_color(tokens.color.accent.text);
        let (blocks, fingerprint) = match answer.as_ref() {
            Answer::Plain(plain) => {
                let response = plain.show(ui, source, em);
                if let Some(v) = visible {
                    v.item(1, 1).record(response.rect, ui.clip_rect());
                }
                return;
            }
            Answer::Markdown { blocks, fingerprint } => (blocks, *fingerprint),
        };
        if measured.fingerprint != Some(fingerprint) {
            measured.sizes.clear();
            measured.tables.clear();
            measured.fingerprint = Some(fingerprint);
        }
        let widget_gap = ui.spacing().item_spacing.y;
        ui.spacing_mut().item_spacing.y = 0.0;
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                ui.add_space(block_gap(&blocks[index - 1], block) * em);
            }
            let visible = visible.map(|v| v.item(1, index + 1));
            if let Some(size) = measured.sizes.get(index)
                && let Some(visible) = visible
            {
                let top = ui.next_widget_position().y;
                if !visible.keeps_row(top, size.y) {
                    ui.allocate_space(*size);
                    continue;
                }
            }
            let rect = ui
                .push_id(index, |ui| {
                    ui.spacing_mut().item_spacing.y = widget_gap;
                    show_block(ui, block, measured, index, visible, em);
                })
                .response
                .rect;
            if let Some(v) = visible
                && !matches!(block, Block::Table(_))
            {
                v.record(rect, ui.clip_rect());
            }
            let size = rect.size();
            if let Some(old) = measured.sizes.get_mut(index) {
                *old = size;
            } else {
                measured.sizes.push(size);
            }
        }
    });
}

const PARAGRAPH_GAP_EM: f32 = 0.85;

fn block_gap(previous: &Block, next: &Block) -> f32 {
    let heading = |b: &Block| matches!(b, Block::Paragraph(p, _) if matches!(p.kind, Kind::Title | Kind::Heading(_)));
    if heading(previous) {
        0.38
    } else if heading(next) {
        1.15
    } else if matches!((previous, next), (Block::Paragraph(_, Some(_)), Block::Paragraph(_, Some(_)))) {
        0.28
    } else if matches!((previous, next), (Block::Paragraph(a, _), Block::Paragraph(b, _)) if a.kind == Kind::Quote && b.kind == Kind::Quote) {
        0.0
    } else {
        PARAGRAPH_GAP_EM
    }
}

fn show_block(ui: &mut Ui, block: &Block, measured: &mut Measurements, index: usize, visible: Option<HistoryViewport<'_>>, em: f32) {
    match block {
        Block::Table(table) => table::show(ui, table, measured.tables.entry(index).or_default(), visible, em),
        Block::Code(code) => {
            Frame::new().inner_margin(Env::of(ui).tokens.space.pad.control).corner_radius(4).fill(ui.visuals().code_bg_color).show(ui, |ui| {
                selectable_label(ui, Label::new(RichText::new(code).monospace().size(em * 0.93).line_height(Some(em * 1.45))).wrap());
            });
        }
        Block::Paragraph(p, marker) => {
            if p.kind == Kind::Rule {
                ui.separator();
            } else if let Some((depth, marker)) = marker {
                ui.horizontal_top(|ui| {
                    let inset = (*depth as f32 * em).min(ui.available_width() * 0.25);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(inset);
                    let gutter = (em * 1.45)
                        .max(ui.fonts_mut(|f| f.layout_no_wrap(marker.clone(), FontId::proportional(em), ui.visuals().text_color())).size().x);
                    let align = if ui.layout().prefer_right_to_left() { egui::Align::Min } else { egui::Align::Max };
                    ui.allocate_ui_with_layout(egui::vec2(gutter, 0.0), egui::Layout::top_down(align), |ui| {
                        selectable_label(ui, Label::new(RichText::new(marker).size(em).line_height(Some(body_leading(em)))).halign(align));
                    });
                    ui.add_space(em * 0.4);
                    ui.vertical(|ui| inlines(ui, p, false, em));
                });
            } else if p.kind == Kind::Quote {
                let margin = egui::Margin::symmetric((em * 0.8).round() as i8, (em * 0.18).round() as i8);
                let r = Frame::new().inner_margin(margin).show(ui, |ui| inlines(ui, p, false, em)).response.rect;
                let x = if ui.style().right_to_left { r.right() } else { r.left() };
                let tokens = &Env::of(ui).tokens;
                ui.painter().vline(x, r.y_range(), Stroke::new(tokens.stroke.thick, rgba_color(tokens.color.line.control_edge)));
            } else {
                inlines(ui, p, false, em);
            }
        }
    }
}

fn body_leading(em: f32) -> f32 {
    em * 1.6
}

fn list_marker(numbers: &mut Vec<Option<u32>>, list: Option<ListInfo>) -> Option<(usize, String)> {
    let Some(list) = list else {
        numbers.clear();
        return None;
    };
    let depth = usize::from(list.level);
    numbers.resize(depth + 1, None);
    let previous = &mut numbers[depth];
    let marker = if list.ordered {
        let number = previous.map_or(list.start, |n| n.saturating_add(1));
        *previous = Some(number);
        format!("{number}.")
    } else {
        *previous = None;
        "•".into()
    };
    Some((depth, marker))
}

fn inlines(ui: &mut Ui, paragraph: &Para, header: bool, em: f32) {
    #[cfg(test)]
    super::selection_tests::PARAGRAPH_LAYOUTS.with(|count| count.set(count.get() + 1));
    let heading = match paragraph.kind {
        Kind::Heading(n) => Some(n),
        Kind::Title => Some(1),
        _ => None,
    };
    if let Some(level) = heading {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(egui::accesskit::Role::Heading);
            node.set_level(usize::from(level));
            node.set_label(paragraph.text());
        });
    }
    let size = em
        * match heading {
            Some(1) => 1.36,
            Some(2) => 1.2,
            Some(_) => 1.12,
            None => 1.0,
        };
    let leading = if heading.is_some() { size * 1.3 } else { body_leading(em) };
    let strong = header || heading.is_some();
    if paragraph.inlines.iter().any(|i| matches!(i, Inline::Equation { .. })) {
        inline_flow::show(ui, paragraph, size, leading, strong);
        return;
    }
    let draw = |ui: &mut Ui| {
        let mut job = LayoutJob::default();
        for inline in &paragraph.inlines {
            let default = Fmt::default();
            let (text, fmt) = match inline {
                Inline::Text(text, fmt) => (text, fmt),
                Inline::Image(img) => (&img.alt, &default),
                _ => continue,
            };
            let (style, url) = run_style(ui, fmt, size, leading, strong);
            if let Some(url) = url {
                if !job.is_empty() {
                    selectable_label(ui, Label::new(std::mem::take(&mut job)).wrap());
                }
                ui.hyperlink_to(LayoutJob::single_section(text.clone(), style), url);
            } else {
                job.append(text, 0., style);
            }
        }
        if !job.is_empty() {
            selectable_label(ui, Label::new(job).wrap());
        }
    };
    if paragraph.inlines.iter().any(|i| matches!(i, Inline::Text(_, fmt) if fmt.link.is_some())) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            draw(ui);
        });
    } else {
        draw(ui);
    }
}

fn run_style(ui: &Ui, fmt: &Fmt, size: f32, leading: f32, strong: bool) -> (TextFormat, Option<String>) {
    let url = fmt.link.as_deref().and_then(|s| pdfcraft_engine::links::document_url(s).ok());
    let ink = if url.is_some() { ui.visuals().hyperlink_color } else { ui.visuals().text_color() };
    let font = if fmt.code {
        FontId::monospace(size)
    } else if fmt.bold || strong {
        FontId::new(size, egui::FontFamily::Name(craft::ui::fonts::SEMIBOLD.into()))
    } else {
        FontId::proportional(size)
    };
    let style = TextFormat {
        font_id: font,
        line_height: Some(leading),
        color: ink,
        italics: fmt.italic,
        underline: if url.is_some() { Stroke::new(1.0, ink) } else { Stroke::NONE },
        strikethrough: if fmt.strike { Stroke::new(1.0, ink) } else { Stroke::NONE },
        background: if fmt.code { ui.visuals().code_bg_color } else { egui::Color32::TRANSPARENT },
        ..Default::default()
    };
    (style, url)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_reflow_with_the_panel_and_keep_heading_list_and_quote_alignment() {
        let body = "How light passes through the material depends on its thickness. ".repeat(12);
        let body = body.trim_end().to_owned();
        let source = format!("{body}\n\n## Observations\n\nResults below.\n\n9. First case\n10. Second case\n    - Nested case\n\n> Quoted result.");
        let plain = format!("In summary, {body}");
        let plain_reply = plain.clone();
        let mut measured = Measurements::default();
        let mut f = craft::ui::testing::Fixture::new(move |ui| {
            show(ui, &source, &mut measured, None);
            show(ui, &plain_reply, &mut Measurements::default(), None);
        });
        let lines = |f: &mut craft::ui::testing::Fixture| {
            f.frame_shapes()
                .into_iter()
                .filter_map(|shape| match shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
                    _ => None,
                })
                .collect::<std::collections::HashMap<_, _>>()
        };
        f.room(egui::vec2(1150.0, 1000.0)).settle();
        let tree = f.tree();
        assert!(tree.keys().into_iter().any(|key| tree.name_of(key) == Some("Observations") && tree.level_of(key) == Some(2)));
        let wide = lines(&mut f);
        let para = wide[&body];
        let heading = wide["Observations"];
        assert!(heading.top() - para.bottom() > wide["Results below."].top() - heading.bottom());
        assert!((wide["First case"].left() - wide["Second case"].left()).abs() < 1.0);
        assert!(wide["Nested case"].left() > wide["First case"].left());
        assert!(wide["Quoted result."].left() > para.left());

        f.room(egui::vec2(900.0, 1000.0)).settle();
        let medium = lines(&mut f);
        for reply in [&body, &plain] {
            assert!(wide[reply].width() > medium[reply].width() && wide[reply].height() < medium[reply].height());
        }
        f.room(egui::vec2(320.0, 1000.0)).settle();
        let narrow = lines(&mut f)[&body];
        assert!(narrow.width() < medium[&body].width() && narrow.height() > medium[&body].height());
    }

    #[test]
    fn reader_text_zoom_resizes_headings_links_equations_tables_and_code_together() {
        use crate::reading_chat::text_zoom;
        use craft::ui::testing::Fixture;
        use std::{cell::RefCell, rc::Rc};

        let source = "## Result\n\nSee [evidence](https://example.org).\n\n$$x^2$$\n\n| Case |\n| --- |\n| Alpha |\n\n```text\ntrace\n```";
        let target = Rc::new(RefCell::new(text_zoom::Target::default()));
        let panel = target.clone();
        let mut measured = Measurements::default();
        let mut fixture = Fixture::new(move |ui| {
            panel.borrow_mut().body(ui);
            text_zoom::scope(ui, |ui| show(ui, source, &mut measured, None));
        });
        fixture.settle();
        let sizes = |fixture: &mut Fixture| {
            let shapes = fixture.frame_shapes();
            ["Result", "evidence", "x", "2", "Alpha", "trace"].map(|label| {
                shapes
                    .iter()
                    .find_map(|s| match s {
                        egui::Shape::Text(text) if text.galley.text() == label => Some(text.galley.job.sections[0].format.font_id.size),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing rendered text: {label}"))
            })
        };
        let before = sizes(&mut fixture);
        fixture.frame(vec![egui::Event::PointerMoved(fixture.shown().center())]);
        assert!(target.borrow().take_command(fixture.ctx(), true));
        fixture.settle();
        let after = sizes(&mut fixture);
        assert!(after.into_iter().zip(before).all(|(new, old)| new > old));
    }

    #[test]
    fn cjk_labels_with_punctuation_and_stray_spaces_do_not_capture_adjacent_emphasis_or_code() {
        let markdown = "**对照室： ** 共记录 17 株兰花。两组采用**相同的计数方法**，可以直接比较。\n\n**观察：**记录。\n\n`**代码： **`\n\n```text\n**示例： **\n```\n\n\\*\\*原样：\\*\\*";
        let answer = Parse.compute(markdown);
        let Answer::Markdown { blocks, .. } = answer.as_ref() else { panic!("expected formatted answer") };
        let mut strong = vec![];
        let mut paragraphs = vec![];
        for block in blocks {
            if let Block::Code(code) = block {
                paragraphs.push(code.clone());
            } else if let Block::Paragraph(p, _) = block {
                paragraphs.push(p.text());
                strong.extend(p.inlines.iter().filter_map(|i| match i {
                    Inline::Text(t, f) if f.bold => Some(t.as_str()),
                    _ => None,
                }));
            }
        }
        assert_eq!(strong, ["对照室：", "相同的计数方法", "观察："]);
        assert_eq!(
            paragraphs,
            ["对照室： 共记录 17 株兰花。两组采用相同的计数方法，可以直接比较。", "观察：记录。", "**代码： **", "**示例： **", "**原样：**"]
        );
    }
}
