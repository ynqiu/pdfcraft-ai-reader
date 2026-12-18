//! A plain reply is a single selectable label, even when it contains many paragraphs.
use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat};
use egui::{Galley, Label, Ui};

// A parsed answer owns this cache only while it is drawn. The enclosing egui frame
// cache releases the galley when the reply leaves the transcript viewport.
#[derive(Default)]
pub(super) struct PlainAnswer {
    layout: egui::epaint::mutex::Mutex<Option<(Layout, Arc<Galley>)>>,
}

#[derive(PartialEq)]
struct Layout {
    width: f32,
    font_size: f32,
    ink: egui::Color32,
    fonts: egui::epaint::text::FontCacheRevision,
    pixels_per_point: f32,
    language: Option<String>,
    align: egui::Align,
    justify: bool,
}

impl PlainAnswer {
    pub(super) fn show(&self, ui: &mut Ui, source: &str, em: f32) -> egui::Response {
        super::selectable_label(ui, Label::new(self.galley(ui, source, em)))
    }

    fn galley(&self, ui: &Ui, source: &str, em: f32) -> Arc<Galley> {
        let layout = Layout {
            width: ui.available_width(),
            font_size: em,
            ink: ui.visuals().text_color(),
            fonts: ui.fonts_mut(|fonts| fonts.cache_revision_and_mark_used()),
            pixels_per_point: ui.pixels_per_point(),
            language: ui.language(),
            align: ui.layout().horizontal_placement(),
            justify: ui.layout().horizontal_justify(),
        };
        let mut cached = self.layout.lock();
        if let Some((previous, galley)) = &*cached
            && previous == &layout
        {
            return Arc::clone(galley);
        }
        let mut job = answer_layout(source, layout.ink, em);
        job.wrap.max_width = layout.width;
        job.language.clone_from(&layout.language);
        job.halign = layout.align;
        job.justify = layout.justify;
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        *cached = Some((layout, Arc::clone(&galley)));
        galley
    }
}

/// Keep the original text in one selectable label. Blank lines separate paragraphs without
/// taking a second full line of leading; single newlines still preserve lists and line breaks.
fn answer_layout(answer: &str, ink: egui::Color32, em: f32) -> LayoutJob {
    let body = TextFormat { font_id: egui::FontId::proportional(em), color: ink, line_height: Some(super::body_leading(em)), ..Default::default() };
    let paragraph_gap = TextFormat { line_height: Some(em * super::PARAGRAPH_GAP_EM), ..body.clone() };
    let mut job = LayoutJob::default();
    for line in answer.split_inclusive('\n') {
        let format = if line.trim_end_matches(['\r', '\n']).is_empty() { &paragraph_gap } else { &body };
        job.append(line, 0.0, format.clone());
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_plain_text_rewraps_and_adopts_new_ink_alignment_and_font_metrics() {
        let source = "一段中文。\n\nThe answer contains enough words to wrap differently across the two widths.\nفقرة قصيرة.";
        let plain = PlainAnswer::default();
        let ctx = craft::ui::testing::Frames::new().ctx;
        let render = |width, ink, align, scale: f32| {
            let mut painted = None;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                ui.with_layout(egui::Layout::top_down(align), |ui| {
                    ui.set_width(width);
                    ui.visuals_mut().override_text_color = Some(ink);
                    painted = Some(plain.galley(ui, source, 15.0 * scale));
                });
            });
            output.textures_delta.clear();
            painted.unwrap()
        };
        let first = render(420., egui::Color32::BLACK, egui::Align::Min, 1.);
        assert!(Arc::ptr_eq(&first, &render(420., egui::Color32::BLACK, egui::Align::Min, 1.)));
        let enlarged = render(420., egui::Color32::BLACK, egui::Align::Min, 1.5);
        assert!(enlarged.size().y > first.size().y);
        assert!(Arc::ptr_eq(&enlarged, &render(420., egui::Color32::BLACK, egui::Align::Min, 1.5)));
        let narrow = render(110., egui::Color32::BLACK, egui::Align::Min, 1.);
        assert!(narrow.rows.len() > first.rows.len());
        let themed = render(110., egui::Color32::WHITE, egui::Align::Max, 1.);
        assert_eq!(themed.text(), source);
        assert_eq!(themed.job.halign, egui::Align::Max);
        assert!(themed.job.sections.iter().all(|s| s.format.color == egui::Color32::WHITE));

        let mut fonts = ctx.fonts_mut(|f| f.definitions().clone());
        let monospace = fonts.families[&egui::FontFamily::Monospace].clone();
        fonts.families.insert(egui::FontFamily::Proportional, monospace);
        ctx.set_fonts(fonts);
        assert!(!Arc::ptr_eq(&themed, &render(110., egui::Color32::WHITE, egui::Align::Max, 1.)));
    }
}
