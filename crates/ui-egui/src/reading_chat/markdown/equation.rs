//! Typeset a parsed equation on native text baselines. A linear reading of each line
//! also participates in the transcript's normal text selection and accessibility.
use std::borrow::Cow;
use std::sync::Arc;

use craft_math::math::{self, ColJc, FracKind, LimLoc, MClass, MNode, MRun, MScr, MSty, ScriptKind};
use egui::cache::{ComputerMut, FrameCache};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Galley, Pos2, Rect, Response, Sense, Ui, Vec2, pos2, vec2};

#[derive(Default)]
struct Parse;

struct Equation {
    nodes: Vec<MNode>,
    cached: egui::epaint::mutex::Mutex<Option<(LayoutKey, Arc<Layout>)>>,
}

impl ComputerMut<&str, Arc<Equation>> for Parse {
    fn compute(&mut self, tex: &str) -> Arc<Equation> {
        Arc::new(Equation { nodes: parse(tex), cached: Default::default() })
    }
}

// TeX's legacy roman declaration applies to the remainder of its group. The
// importer treats it as a one-argument command unless the group is made explicit.
fn parse(tex: &str) -> Vec<MNode> {
    if tex.len() > 20_000 && tex.chars().nth(20_000).is_some() {
        return Vec::new();
    }
    // A reply can arrive in the middle of a group. Keep that TeX visible until the group closes.
    let mut chars = tex.chars();
    let mut depth = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '{' if depth < math::MAX_DEPTH => depth += 1,
            '}' if depth > 0 => depth -= 1,
            '{' | '}' => return Vec::new(),
            _ => {}
        }
    }
    if depth != 0 {
        return Vec::new();
    }
    let mut rest = tex;
    let mut normalized = String::new();
    while let Some((prefix, suffix)) = rest.split_once(r"{\rm") {
        normalized.push_str(prefix);
        if suffix.starts_with(char::is_whitespace) {
            normalized.push_str(r"\mathrm{");
            rest = suffix.trim_start();
        } else {
            normalized.push_str(r"{\rm");
            rest = suffix;
        }
    }
    let source = if normalized.is_empty() {
        tex
    } else {
        normalized.push_str(rest);
        normalized.as_str()
    };
    let nodes = craft_math::math_latex::parse_latex(source);
    // The importer preserves unknown commands as literal runs. Showing the original keeps their
    // arguments and delimiters intact instead of flattening them into a different-looking equation.
    if source.contains('\\') && math::to_linear(&nodes).as_bytes().windows(2).any(|s| s[0] == b'\\' && s[1].is_ascii_alphabetic()) {
        return Vec::new();
    }
    semantic_alphabets(nodes)
}

// The reading and paint paths share the actual Unicode letter. This also lets
// the on-demand font provider discover the math glyph from the visible shape.
fn semantic_alphabets(nodes: Vec<MNode>) -> Vec<MNode> {
    nodes
        .into_iter()
        .map(|node| match node {
            MNode::Run(mut run) => {
                if run.scr != MScr::Roman {
                    let bold = matches!(run.sty, Some(MSty::Bold | MSty::BoldItalic));
                    let italic = matches!(run.sty, Some(MSty::Italic | MSty::BoldItalic));
                    run.text = run.text.chars().map(|c| math::math_alnum(c, bold, italic, run.scr)).collect();
                }
                MNode::Run(run)
            }
            other => craft_math::math_linear::map_args(other, &semantic_alphabets),
        })
        .collect()
}

#[derive(PartialEq)]
struct LayoutKey {
    width: f32,
    size: f32,
    display: bool,
    ink: Color32,
    scale: f32,
    fonts: egui::epaint::text::FontCacheRevision,
    language: Option<String>,
}

// Coordinates are relative to the baseline. Above and below include all children.
#[derive(Default)]
struct MathBox {
    width: f32,
    above: f32,
    below: f32,
    paint: Vec<(Vec2, Mark)>,
}

enum Mark {
    Text(Arc<Galley>),
    Rule { width: f32, weight: f32 },
    Path { points: Vec<Vec2>, weight: f32 },
}

impl MathBox {
    fn place(&mut self, other: Self, x: f32, y: f32) {
        self.width = self.width.max(x + other.width);
        self.above = self.above.max(other.above - y);
        self.below = self.below.max(other.below + y);
        self.paint.extend(other.paint.into_iter().map(|(pos, mark)| (pos + vec2(x, y), mark)));
    }

    fn append(&mut self, other: Self) {
        self.place(other, self.width, 0.);
    }

    fn rule(&mut self, x: f32, y: f32, width: f32, weight: f32) {
        self.paint.push((vec2(x, y), Mark::Rule { width, weight }));
    }

    fn height(&self) -> f32 {
        self.above + self.below
    }

    fn ink_bounds(&self) -> Rect {
        let mut ink = Rect::NOTHING;
        for (offset, mark) in &self.paint {
            let bounds = match mark {
                Mark::Text(galley) => galley.mesh_bounds,
                Mark::Rule { width, weight } => Rect::from_two_pos(Pos2::ZERO, pos2(*width, 0.)).expand(weight * 0.5),
                Mark::Path { points, weight } => {
                    let mut bounds = Rect::NOTHING;
                    for point in points {
                        bounds.extend_with(point.to_pos2());
                    }
                    bounds.expand(weight * 0.5)
                }
            };
            ink = ink.union(bounds.translate(*offset));
        }
        ink
    }
}

struct Line {
    content: MathBox,
    selection: Arc<Galley>,
}

pub(super) struct Layout {
    lines: Vec<Line>,
    size: Vec2,
}

#[derive(Clone, Copy)]
struct Typesetter<'a> {
    ui: &'a Ui,
    ink: Color32,
    display: bool,
    math_face: bool,
}

impl Typesetter<'_> {
    fn new(ui: &Ui, display: bool) -> Typesetter<'_> {
        let math_face = ui.fonts(|f| f.definitions().families.contains_key(&egui::FontFamily::Name(crate::fonts::EQUATION_FAMILY.into())));
        Typesetter { ui, ink: ui.visuals().text_color(), display, math_face }
    }

    fn text_style(self) -> Self {
        Self { display: false, ..self }
    }

    fn text(&self, text: &str, size: f32, italic: bool, bold: bool, alphabet: MScr) -> MathBox {
        let font = if alphabet == MScr::Monospace {
            FontId::monospace(size)
        } else if self.math_face {
            FontId::new(size, egui::FontFamily::Name(crate::fonts::EQUATION_FAMILY.into()))
        } else if bold {
            FontId::new(size, egui::FontFamily::Name(craft::ui::fonts::SEMIBOLD.into()))
        } else {
            FontId::proportional(size)
        };
        let styled = self.math_face && alphabet == MScr::Roman && (italic || bold);
        let text = if styled {
            Cow::Owned(text.chars().map(|c| math::math_alnum(c, bold, italic, MScr::Roman)).collect::<String>())
        } else {
            Cow::Borrowed(text)
        };
        let format = TextFormat { font_id: font, italics: !styled && italic && alphabet == MScr::Roman, color: self.ink, ..Default::default() };
        let galley = self.ui.painter().layout_job(LayoutJob::single_section(text.into_owned(), format));
        let above = galley.rows.first().and_then(|r| r.glyphs.first().map(|g| r.pos.y + g.pos.y)).unwrap_or(size * 0.8);
        MathBox { width: galley.size().x, above, below: galley.size().y - above, paint: vec![(vec2(0., -above), Mark::Text(galley))] }
    }

    // The parser merges adjacent characters in one run. Keep words and numbers
    // together but allow a long equation to wrap at its operators and punctuation.
    fn runs(&self, run: &MRun, text: &str, size: f32, mut add: impl FnMut(MathBox, String)) {
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let mut chars = rest.char_indices();
            let Some((_, first)) = chars.next() else { break };
            let class = math::math_class(first);
            let variable = |c: char| c.is_ascii_alphabetic() || ('α'..='ω').contains(&c) || ('Α'..='Ω').contains(&c);
            let stop = if class == MClass::Ord && !first.is_whitespace() {
                chars
                    .find(|(_, c)| c.is_whitespace() || math::math_class(*c) != MClass::Ord || variable(*c) != variable(first))
                    .map_or(rest.len(), |(i, _)| i)
            } else {
                first.len_utf8()
            };
            let raw = &rest[..stop];
            let italic = matches!(run.sty, Some(MSty::Italic | MSty::BoldItalic)) || (run.sty.is_none() && !run.nor && variable(first));
            let bold = matches!(run.sty, Some(MSty::Bold | MSty::BoldItalic));
            let glyphs = if raw == "-" && !run.nor && !run.lit { "−" } else { raw };
            // Embedded prose uses the interface's full script stack, including the user's CJK fonts.
            let typesetter = Self { math_face: self.math_face && !run.nor, ..*self };
            let mut item = typesetter.text(glyphs, size, italic, bold, run.scr);
            if !run.lit && !run.nor && matches!(class, MClass::Rel | MClass::Bin) {
                let gap = size * if class == MClass::Rel { 0.15 } else { 0.09 };
                let mut spaced = MathBox::default();
                spaced.place(item, gap, 0.);
                spaced.width += gap;
                item = spaced;
            }
            add(item, raw.to_owned());
            at += stop;
        }
    }

    fn sequence(&self, nodes: &[MNode], size: f32) -> MathBox {
        let mut out = MathBox::default();
        for node in nodes {
            if let MNode::Run(run) = node {
                self.runs(run, &run.text, size, |part, _| out.append(part));
            } else {
                out.append(self.node(node, size));
            }
        }
        out
    }

    fn scripts(&self, mut base: MathBox, sub: &[MNode], sup: &[MNode], size: f32, before: bool) -> MathBox {
        let small = (size * 0.73).max(6.);
        let sub = self.text_style().sequence(sub, small);
        let sup = self.text_style().sequence(sup, small);
        let prefix = if before { sub.width.max(sup.width) } else { 0. };
        let x = if before { 0. } else { base.width };
        let up = -(base.above * 0.6).max(sup.below + size * 0.28);
        // A text row reserves room for every ascender and descender in its font.
        // Place the script against the actual ink so a capital's index meets its stem.
        let sub_ink = sub.ink_bounds();
        let base_ink = base.ink_bounds();
        let mut down = (size * 0.21).max(base_ink.bottom() + size * 0.16).max(-sub_ink.top() - size * 0.37);
        if sup.width > 0. {
            down = down.max(up + sup.ink_bounds().bottom() + size * 0.15 - sub_ink.top());
        }
        let mut out = MathBox::default();
        if prefix > 0. {
            out.place(base, prefix, 0.);
            base = out;
        }
        if sup.width > 0. {
            base.place(sup, x, up);
        }
        if sub.width > 0. {
            base.place(sub, x, down);
        }
        base
    }

    fn limits(&self, base: MathBox, sub: &[MNode], sup: &[MNode], size: f32) -> MathBox {
        let small = (size * 0.73).max(6.);
        let lower = self.text_style().sequence(sub, small);
        let upper = self.text_style().sequence(sup, small);
        let width = base.width.max(lower.width).max(upper.width);
        let gap = size * 0.08;
        let mut out = MathBox::default();
        if upper.width > 0. {
            let at = vec2((width - upper.width) / 2., -base.above - gap - upper.below);
            out.place(upper, at.x, at.y);
        }
        if lower.width > 0. {
            let at = vec2((width - lower.width) / 2., base.below + gap + lower.above);
            out.place(lower, at.x, at.y);
        }
        let x = (width - base.width) / 2.;
        out.place(base, x, 0.);
        out
    }

    /// Rows share column edges and individual baselines. Center the whole array on the math axis.
    fn grid(&self, rows: Vec<Vec<MathBox>>, size: f32, align: impl Fn(usize) -> ColJc, gap: impl Fn(usize) -> f32) -> MathBox {
        let mut widths: Vec<f32> = Vec::new();
        for row in &rows {
            widths.resize(row.len().max(widths.len()), 0.);
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = width.max(cell.width);
            }
        }
        let mut grid = MathBox::default();
        for (index, row) in rows.into_iter().enumerate() {
            let y = grid.below + if index > 0 { size * 0.18 } else { 0. } + row.iter().map(|cell| cell.above).fold(0., f32::max);
            let mut x = 0.;
            for (col, cell) in row.into_iter().enumerate() {
                let extra = widths[col] - cell.width;
                let offset = match align(col) {
                    ColJc::Left => 0.,
                    ColJc::Right => extra,
                    ColJc::Center => extra / 2.,
                };
                grid.place(cell, x + offset, y);
                x += widths[col] + gap(col);
            }
        }
        let y = -grid.height() / 2. - size * 0.25;
        let mut out = MathBox::default();
        out.place(grid, 0., y);
        out
    }

    fn aligned_row(&self, row: &[MNode], size: f32) -> Vec<MathBox> {
        let mut cells = Vec::new();
        let mut cell = MathBox::default();
        for node in row {
            if let MNode::Run(run) = node {
                if !run.nor && run.text.contains('&') {
                    for (i, segment) in run.text.split('&').enumerate() {
                        if i > 0 {
                            cells.push(std::mem::take(&mut cell));
                        }
                        self.runs(run, segment, size, |part, _| cell.append(part));
                    }
                } else {
                    self.runs(run, &run.text, size, |part, _| cell.append(part));
                }
            } else {
                cell.append(self.node(node, size));
            }
        }
        cells.push(cell);
        cells
    }

    /// Extend the stems between the curls. The first coordinate runs from the
    /// central tip (0) towards the expression (1), the second along the brace.
    fn brace_points(start: f32, end: f32, size: f32, point: impl Fn(f32, f32) -> Pos2) -> Vec<Vec2> {
        let mid = (start + end) * 0.5;
        let curl = (size * 0.56).min((end - start) / 4.);
        let mut points = Vec::new();
        for (from, c1, c2, to) in [
            ((1., start), (0.52, start), (0.5, start + curl * 0.5), (0.5, start + curl)),
            ((0.5, mid - curl), (0.5, mid - curl * 0.5), (0.48, mid), (0., mid)),
            ((0., mid), (0.48, mid), (0.5, mid + curl * 0.5), (0.5, mid + curl)),
            ((0.5, end - curl), (0.5, end - curl * 0.5), (0.52, end), (1., end)),
        ] {
            let curve = egui::epaint::CubicBezierShape::from_points_stroke(
                [from, c1, c2, to].map(|(x, y)| point(x, y)),
                false,
                Color32::TRANSPARENT,
                egui::Stroke::NONE,
            );
            points.extend(curve.flatten(Some(size * 0.009)).into_iter().map(|pos| pos.to_vec2()));
        }
        points.dedup();
        points
    }

    fn brace_cases(body: MathBox, size: f32, right: bool) -> MathBox {
        let ink = body.ink_bounds();
        if !ink.is_finite() || ink.height() <= 0. {
            return body;
        }
        let weight = size * 0.068;
        let width = size * 0.43;
        let bearing = size * 0.16;
        let top = ink.top() - weight;
        let bottom = ink.bottom() + weight;
        let points = Self::brace_points(top, bottom, size, |x, y| pos2(bearing + width * if right { 1. - x } else { x }, y));
        let brace = MathBox {
            width: width + bearing * 2.,
            above: (-top + weight / 2.).max(0.),
            below: (bottom + weight / 2.).max(0.),
            paint: vec![(Vec2::ZERO, Mark::Path { points, weight })],
        };
        // Italic glyphs and fraction rules can protrude beyond their advance.
        let brace_ink = brace.ink_bounds();
        let (mut out, trailing, clearance) =
            if right { (body, brace, ink.right() + bearing - brace_ink.left()) } else { (brace, body, brace_ink.right() + bearing - ink.left()) };
        out.place(trailing, out.width.max(clearance), 0.);
        out
    }

    /// Size the brace to the expression alone. The enclosing limit centers the
    /// caption independently, even if it is wider than the expression.
    fn horizontal_brace(body: MathBox, size: f32, top: bool) -> MathBox {
        let ink = body.ink_bounds();
        if !ink.is_finite() || body.width <= 0. {
            return body;
        }
        let left = ink.left().min(0.);
        let width = body.width.max(ink.right()) - left;
        let weight = size * 0.055;
        let depth = (size * 0.29).min(width * 0.32);
        // Keep adjacent captions level across words with and without descenders,
        // while clearing tall fractions and any protruding glyphs.
        let extent = if top { body.above.max(-ink.top()) } else { body.below.max(ink.bottom()) };
        let tip = extent + size * 0.06 + weight / 2. + depth;
        let sign = if top { -1. } else { 1. };
        let points = Self::brace_points(0., width, size, |toward, x| pos2(x, sign * (tip - depth * toward)));
        let mut out = MathBox { width, ..Default::default() };
        out.place(body, -left, 0.);
        out.paint.push((Vec2::ZERO, Mark::Path { points, weight }));
        if top {
            out.above = tip + weight / 2.;
        } else {
            out.below = tip + weight / 2.;
        }
        out
    }

    /// Place the accent relative to the actual ink so a small x and a tall fraction both clear it.
    fn accent(&self, chr: char, mut base: MathBox, size: f32) -> MathBox {
        let ink_top = base.ink_bounds().top();
        let y = if ink_top.is_finite() { ink_top } else { -base.above } - size * 0.1;
        let width = base.width.max(size * 0.3);
        let weight = (size * 0.065).max(0.7);
        let peak = y - size * 0.18;
        match chr {
            '\u{305}' => base.rule(0., y, width, weight),
            '\u{302}' | '\u{30c}' => {
                let (outer, middle) = if chr == '\u{302}' { (y, peak) } else { (peak, y) };
                let points = vec![vec2(0., outer), vec2(width / 2., middle), vec2(width, outer)];
                base.paint.push((Vec2::ZERO, Mark::Path { points, weight }));
            }
            '\u{20d6}' | '\u{20d7}' | '\u{20e1}' => {
                base.rule(0., peak, width, weight);
                let head = (size * 0.22).min(width * 0.4);
                for (tip, tail, draw) in [(0., head, chr != '\u{20d7}'), (width, width - head, chr != '\u{20d6}')] {
                    if draw {
                        let points = vec![vec2(tail, peak - head / 2.), vec2(tip, peak), vec2(tail, peak + head / 2.)];
                        base.paint.push((Vec2::ZERO, Mark::Path { points, weight }));
                    }
                }
                base.above = base.above.max(-peak + head / 2. + weight);
            }
            _ => {
                let glyph = match chr {
                    '\u{303}' => "˜",
                    '\u{307}' => "·",
                    '\u{308}' => "¨",
                    '\u{20db}' => "…",
                    '\u{306}' => "˘",
                    '\u{301}' => "´",
                    '\u{300}' => "`",
                    '\u{30a}' => "˚",
                    _ => return base,
                };
                let accent = self.text(glyph, size * 0.8, false, false, MScr::Roman);
                let ink_bottom = accent
                    .paint
                    .iter()
                    .filter_map(|(p, m)| match m {
                        Mark::Text(g) if g.mesh_bounds.is_finite() => Some(p.y + g.mesh_bounds.bottom()),
                        _ => None,
                    })
                    .fold(f32::NEG_INFINITY, f32::max);
                let dy = y - if ink_bottom.is_finite() { ink_bottom } else { accent.below };
                let x = ((width - accent.width) / 2.).max(0.);
                base.place(accent, x, dy);
                return base;
            }
        }
        base.above = base.above.max(-peak + weight);
        base.width = width;
        base
    }

    fn node(&self, node: &MNode, size: f32) -> MathBox {
        match node {
            MNode::Frac { kind: FracKind::Bar | FracKind::NoBar, num, den } => {
                let small = (size * 0.87).max(6.);
                let top = self.text_style().sequence(num, small);
                let bottom = self.text_style().sequence(den, small);
                let width = top.width.max(bottom.width) + size * 0.32;
                let axis = -size * 0.26;
                let gap = size * 0.12;
                let mut out = MathBox { width, ..Default::default() };
                let (x, y) = ((width - top.width) * 0.5, axis - gap - top.below);
                out.place(top, x, y);
                let (x, y) = ((width - bottom.width) * 0.5, axis + gap + bottom.above);
                out.place(bottom, x, y);
                if matches!(node, MNode::Frac { kind: FracKind::Bar, .. }) {
                    out.rule(0., axis, width, (size * 0.065).max(0.7));
                }
                out
            }
            MNode::Script { kind, base, sub, sup } => self.scripts(self.sequence(base, size), sub, sup, size, *kind == ScriptKind::Pre),
            MNode::Nary { chr, lim_loc, sub_hide, sup_hide, sub, sup, e, .. } => {
                let symbol = self.text(&chr.to_string(), size * if self.display { 1.4 } else { 1.0 }, false, false, MScr::Roman);
                let stacked = lim_loc.map_or(self.display && !math::is_integral(*chr), |loc| loc == LimLoc::UndOvr);
                let sub = if *sub_hide { &[][..] } else { sub.as_slice() };
                let sup = if *sup_hide { &[][..] } else { sup.as_slice() };
                let mut out = if stacked { self.limits(symbol, sub, sup, size) } else { self.scripts(symbol, sub, sup, size, false) };
                out.width += size * 0.12;
                out.append(self.sequence(e, size));
                out
            }
            MNode::Lim { upper, e, lim } => {
                let base = self.sequence(e, size);
                let (sub, sup) = if *upper { (&[][..], lim.as_slice()) } else { (lim.as_slice(), &[][..]) };
                self.limits(base, sub, sup, size)
            }
            MNode::Matrix { rows, col_jc } => {
                let rows = rows.iter().map(|row| row.iter().map(|cell| self.text_style().sequence(cell, size)).collect()).collect();
                self.grid(rows, size, |col| col_jc.get(col).copied().unwrap_or_default(), |_| size * 0.8)
            }
            MNode::EqArr { rows } => {
                let rows = rows.iter().map(|row| self.aligned_row(row, size)).collect();
                self.grid(
                    rows,
                    size,
                    |col| if col.is_multiple_of(2) { ColJc::Right } else { ColJc::Left },
                    |col| if col.is_multiple_of(2) { 0. } else { size },
                )
            }
            MNode::Func { name, e } => {
                let mut out = self.sequence(name, size);
                out.width += size * 0.1;
                out.append(self.sequence(e, size));
                out
            }
            MNode::Delim { beg, end, sep, grow, elems, .. } => {
                if *grow
                    && sep.is_none()
                    && matches!((beg, end), (Some('{'), None) | (None, Some('}')))
                    && let [arg] = elems.as_slice()
                    && let [grid] = arg.as_slice()
                    && match grid {
                        MNode::EqArr { rows } => rows.len() > 1,
                        MNode::Matrix { rows, .. } => rows.len() > 1,
                        _ => false,
                    }
                {
                    return Self::brace_cases(self.node(grid, size), size, end.is_some());
                }
                let parts: Vec<_> = elems.iter().map(|arg| self.sequence(arg, size)).collect();
                let above = parts.iter().map(|part| part.above).fold(0., f32::max);
                let below = parts.iter().map(|part| part.below).fold(0., f32::max);
                let mut out = MathBox::default();
                let fence = |c: char| {
                    let mut glyph = self.text(&c.to_string(), size, false, false, MScr::Roman);
                    if *grow && above + below > glyph.height() * 1.15 {
                        glyph = self.text(&c.to_string(), (size * (above + below) / glyph.height().max(1.)).min(256.), false, false, MScr::Roman);
                        let dy = (below - above + glyph.above - glyph.below) / 2.;
                        let mut centered = MathBox::default();
                        centered.place(glyph, 0., dy);
                        return centered;
                    }
                    glyph
                };
                if let Some(c) = beg {
                    out.append(fence(*c));
                }
                for (i, part) in parts.into_iter().enumerate() {
                    if i > 0
                        && let Some(c) = sep
                    {
                        out.append(fence(*c));
                    }
                    out.append(part);
                }
                if let Some(c) = end {
                    out.append(fence(*c));
                }
                out
            }
            MNode::Rad { deg, deg_hide, e } => {
                let body = self.sequence(e, size);
                let top = -body.above - size * 0.12;
                let bottom = body.below.max(0.);
                let hook = size * 0.8;
                let weight = (size * 0.065).max(0.7);
                let mut out = MathBox::default();
                if !deg_hide && !deg.is_empty() {
                    let degree = self.text_style().sequence(deg, (size * 0.62).max(6.));
                    let y = bottom - (bottom - top) * 0.55 - degree.below;
                    out.place(degree, 0., y);
                }
                let x = (out.width - hook * 0.3).max(0.);
                let shoulder = bottom - (bottom - top) * 0.43;
                let points = vec![vec2(0., shoulder + size * 0.09), vec2(hook * 0.2, shoulder), vec2(hook * 0.43, bottom), vec2(hook, top)];
                out.paint.push((vec2(x, 0.), Mark::Path { points, weight }));
                out.rule(x + hook, top, body.width + size * 0.08, weight);
                out.width = x + hook + body.width + size * 0.08;
                out.above = out.above.max(-top + weight / 2.);
                out.below = out.below.max(bottom + weight / 2.);
                out.place(body, x + hook, 0.);
                out
            }
            MNode::Acc { chr, e } => self.accent(*chr, self.sequence(e, size), size),
            MNode::GroupChr { chr: '⏞' | '⏟', top, e } => Self::horizontal_brace(self.sequence(e, size), size, *top),
            MNode::Bar { top, e } => {
                let mut out = self.sequence(e, size);
                let y = if *top {
                    out.above += 2.;
                    -out.above + 1.
                } else {
                    out.below += 2.;
                    out.below - 1.
                };
                out.rule(0., y, out.width, 1.);
                out
            }
            // Keep less common structures legible in the shared UnicodeMath notation.
            _ => self.text(&math::to_linear(std::slice::from_ref(node)), size, false, false, MScr::Roman),
        }
    }

    fn layout(&self, nodes: &[MNode], size: f32, width: f32) -> Layout {
        let mut rows = Vec::new();
        let mut row = MathBox::default();
        let mut reading = String::new();
        let mut push = |part: MathBox, text: String| {
            if row.width > 0. && row.width + part.width > width {
                rows.push((std::mem::take(&mut row), std::mem::take(&mut reading)));
            }
            row.append(part);
            reading.push_str(&text);
        };
        for node in nodes {
            if let MNode::Run(run) = node {
                self.runs(run, &run.text, size, &mut push);
            } else {
                push(self.node(node, size), math::to_linear(std::slice::from_ref(node)));
            }
        }
        if !reading.is_empty() {
            rows.push((row, reading));
        }

        let mut extent = Vec2::ZERO;
        let lines = rows
            .into_iter()
            .map(|(content, reading)| {
                // Use one linear selection hit-map per visual line, including its fraction
                // slash and script markers. The positioned math ink is painted separately.
                let font = FontId::proportional(size);
                let natural = self.ui.painter().layout_no_wrap(reading.clone(), font.clone(), self.ink).size().x;
                let font = FontId { size: (size * content.width / natural.max(1.)).clamp(1., size * 2.), ..font };
                let style = TextFormat { font_id: font, line_height: Some(content.height()), color: Color32::TRANSPARENT, ..Default::default() };
                let selection = self.ui.painter().layout_job(LayoutJob::single_section(reading, style));
                extent.x = extent.x.max(content.width);
                extent.y += content.height();
                Line { content, selection }
            })
            .collect();
        Layout { lines, size: extent }
    }
}

impl Layout {
    pub(super) fn inline_metrics(&self) -> Option<(Vec2, f32)> {
        let [line] = self.lines.as_slice() else { return None };
        Some((self.size, line.content.above))
    }

    pub(super) fn show(&self, ui: &mut Ui, display: bool, width: f32) -> Response {
        let ink = ui.visuals().text_color();
        let box_width = if display { width.max(self.size.x) } else { self.size.x };
        let (rect, response) = ui.allocate_exact_size(vec2(box_width, self.size.y), Sense::hover());
        let has_selection = ui.ctx().plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection();
        let mut y = rect.top();
        for (index, line) in self.lines.iter().enumerate() {
            let size = vec2(line.content.width, line.content.height());
            let x = if display { rect.center().x - size.x / 2. } else { rect.left() };
            let top = pos2(x, y);
            let hit = ui.interact(Rect::from_min_size(top, size), response.id.with(index), Sense::click_and_drag());
            hit.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), line.selection.text()));
            if ui.is_rect_visible(hit.rect) || (ui.is_visible() && has_selection) {
                // egui recolours even transparent glyphs on selection. Show the highlight
                // behind the typeset formula while keeping its linear copy text invisible.
                let selected_ink = std::mem::replace(&mut ui.visuals_mut().selection.stroke.color, Color32::TRANSPARENT);
                egui::text_selection::LabelSelectionState::label_text_selection(ui, &hit, top, Arc::clone(&line.selection), ink, egui::Stroke::NONE);
                ui.visuals_mut().selection.stroke.color = selected_ink;
                #[cfg(target_os = "macos")]
                if hit.dragged_by(egui::PointerButton::Primary) {
                    crate::app::note_text_drag(ui.ctx());
                }
            }
            if ui.is_rect_visible(hit.rect) {
                let baseline = Pos2::new(x, y + line.content.above);
                for (offset, mark) in &line.content.paint {
                    let pos = baseline + *offset;
                    match mark {
                        Mark::Text(galley) => ui.painter().galley(pos, Arc::clone(galley), ink),
                        Mark::Path { points, weight } => {
                            ui.painter().add(egui::Shape::line(points.iter().map(|pt| pos + *pt).collect(), (*weight, ink)));
                        }
                        Mark::Rule { width, weight } => {
                            ui.painter().hline(pos.x..=pos.x + width, pos.y, (*weight, ink));
                        }
                    }
                }
            }
            y += size.y;
        }
        response
    }
}

pub(super) fn measure(ui: &Ui, tex: &str, display: bool, font_size: f32, width: f32) -> Option<Arc<Layout>> {
    let equation = ui.memory_mut(|m| Arc::clone(m.caches.cache::<FrameCache<Arc<Equation>, Parse>>().get(tex)));
    // Preserve incomplete or oversized TeX, including while an answer is streaming.
    if equation.nodes.is_empty() {
        return None;
    }
    let key = LayoutKey {
        width,
        size: font_size,
        display,
        ink: ui.visuals().text_color(),
        scale: ui.pixels_per_point(),
        fonts: ui.fonts_mut(|f| f.cache_revision_and_mark_used()),
        language: ui.language(),
    };
    let mut cached = equation.cached.lock();
    let layout = if let Some((previous, layout)) = &*cached
        && *previous == key
    {
        Arc::clone(layout)
    } else {
        let layout = Arc::new(Typesetter::new(ui, display).layout(&equation.nodes, font_size, width));
        *cached = Some((key, Arc::clone(&layout)));
        layout
    };
    Some(layout)
}

pub(super) fn show(ui: &mut Ui, tex: &str, display: bool, font_size: f32) -> Response {
    let width = ui.available_width().max(1.);
    let Some(layout) = measure(ui, tex, display, font_size, width) else {
        return super::selectable_label(ui, egui::Label::new(tex).wrap());
    };
    show_measured(ui, &layout, display, width)
}

pub(super) fn show_measured(ui: &mut Ui, layout: &Layout, display: bool, width: f32) -> Response {
    if layout.size.x > width + 0.5 {
        // A single indivisible structure, such as a wide denominator, can exceed a
        // whole line. Keep the original type size and make its full width reachable.
        let scroll = egui::ScrollArea::horizontal()
            .id_salt(ui.next_auto_id())
            .max_width(width)
            .auto_shrink([false, true])
            .show(ui, |ui| layout.show(ui, display, width));
        scroll.inner.with_new_rect(scroll.inner_rect)
    } else {
        layout.show(ui, display, width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scripts_and_fraction_occupy_distinct_vertical_positions() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let layout = Typesetter::new(ui, false).layout(&craft_math::math_latex::parse_latex(r"I_{k}^{2}=\frac{a}{b}"), 16., 600.);
            let content = &layout.lines[0].content;
            let glyph_y = |needle| {
                content
                    .paint
                    .iter()
                    .find_map(|(p, m)| match m {
                        Mark::Text(g) if g.text() == needle => Some(p.y + g.rows[0].glyphs[0].pos.y),
                        _ => None,
                    })
                    .unwrap()
            };
            assert!(glyph_y("2") < glyph_y("I") && glyph_y("k") > glyph_y("I"));
            let axis = content.paint.iter().find_map(|(p, m)| matches!(m, Mark::Rule { .. }).then_some(p.y)).unwrap();
            assert!(glyph_y("a") < axis && axis < glyph_y("b"));
            assert!(layout.lines[0].selection.text().contains('/') && layout.lines[0].selection.text().contains('^'));
        });
        out.textures_delta.clear();
    }
    #[test]
    fn explicit_alphabets_reach_the_font_provider_and_roman_groups_keep_their_style() {
        let nodes = parse(r"\mathcal E+\mathbb S_{\rm noisy}");
        let runs = match nodes.last().unwrap() {
            MNode::Script { sub, .. } => sub,
            other => panic!("expected a subscript, got {other:?}"),
        };
        assert!(matches!(runs.as_slice(), [MNode::Run(r)] if r.text == "noisy" && r.sty == Some(MSty::Plain)));
        assert!(math::to_linear(&nodes).contains('ℰ') && math::to_linear(&nodes).contains('𝕊'));
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let content = Typesetter::new(ui, false).sequence(&nodes, 16.);
            let painted: String = content.paint.iter().filter_map(|(_, m)| if let Mark::Text(g) = m { Some(g.text()) } else { None }).collect();
            assert!(painted.contains('ℰ') && painted.contains('𝕊'));
        });
        out.textures_delta.clear();
    }

    #[test]
    fn display_sums_stack_limits_while_inline_sums_and_integrals_keep_side_scripts() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let placed = |source, display, op: &str| {
                let body = Typesetter::new(ui, display).sequence(&parse(source), 20.);
                let glyph = |label: &str| {
                    body.paint
                        .iter()
                        .find_map(|(pos, m)| match m {
                            Mark::Text(g) if g.text() == label => Some(egui::Rect::from_min_size(pos.to_pos2(), g.size())),
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("missing {label}"))
                };
                (glyph(op), glyph("n"), glyph("k"))
            };
            let (op, sup, sub) = placed(r"\sum_{k}^{n} x", true, "∑");
            assert!(sup.bottom() < op.top() && sub.top() > op.bottom());
            assert!((op.center().x - sup.center().x).abs() < 1.);
            for (source, display, symbol) in [(r"\sum_{k}^{n} x", false, "∑"), (r"\int_{k}^{n}x", true, "∫"), (r"\sum\nolimits_{k}^{n} x", true, "∑")]
            {
                let (op, sup, sub) = placed(source, display, symbol);
                assert!(sup.left() >= op.right() && sub.left() >= op.right(), "{source}");
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn matrices_align_cells_and_radicals_cover_their_full_radicand() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ts = Typesetter::new(ui, true);
            let body = ts.sequence(&parse(r"\sqrt[3]{\begin{bmatrix}a & b \\ c & d\end{bmatrix}}"), 20.);
            let glyph = |needle| {
                body.paint
                    .iter()
                    .find_map(|(at, mark)| match mark {
                        Mark::Text(g) if g.text() == needle => Some(egui::Rect::from_min_size(at.to_pos2(), g.size())),
                        _ => None,
                    })
                    .unwrap()
            };
            let (a, b, c, d) = (glyph("a"), glyph("b"), glyph("c"), glyph("d"));
            assert!(a.bottom() < c.top() && b.bottom() < d.top());
            assert!(a.right() < b.left() && (a.center().x - c.center().x).abs() < 1.);
            let (bar, width) = body
                .paint
                .iter()
                .find_map(|(at, mark)| match mark {
                    Mark::Rule { width, .. } => Some((*at, *width)),
                    _ => None,
                })
                .unwrap();
            assert!(bar.y < a.top() && bar.x + width >= d.right());
            assert!(glyph("3").bottom() < c.center().y);
            let aligned = ts.sequence(&parse(r"\begin{aligned}10&=a\\2&=b\end{aligned}"), 20.);
            let equals: Vec<_> =
                aligned.paint.iter().filter_map(|(at, mark)| matches!(mark, Mark::Text(g) if g.text() == "=").then_some(*at)).collect();
            assert!(matches!(equals.as_slice(), [first, second] if (first.x - second.x).abs() < 1. && first.y < second.y));
        });
        output.textures_delta.clear();
    }

    fn take_brace(body: &mut MathBox) -> (Rect, f32) {
        let path = body.paint.iter().position(|(_, m)| matches!(m, Mark::Path { .. })).expect("brace path");
        let (offset, Mark::Path { points, weight }) = body.paint.remove(path) else { unreachable!() };
        let bounds = Rect::from_points(&points.iter().map(|p| (offset + *p).to_pos2()).collect::<Vec<_>>());
        (bounds.expand(weight / 2.), weight)
    }

    #[test]
    fn horizontal_braces_span_the_expression_and_center_the_caption() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ts = Typesetter::new(ui, true);
            let measure = |source, caption, over| {
                let mut body = ts.sequence(&parse(source), 20.);
                let (brace, weight) = take_brace(&mut body);
                let index = body.paint.iter().position(|(_, m)| matches!(m, Mark::Text(g) if g.text() == caption)).unwrap();
                let (at, Mark::Text(label)) = body.paint.remove(index) else { unreachable!() };
                let label = Rect::from_min_size(at.to_pos2(), label.size());
                let ink = body.ink_bounds();
                assert!((brace.center().x - label.center().x).abs() < 1.);
                assert!(brace.left() <= ink.left() && brace.right() >= ink.right(), "{source}: {brace:?} vs {ink:?}");
                if over {
                    assert!(label.bottom() < brace.top() && brace.bottom() < ink.top());
                } else {
                    assert!(ink.bottom() < brace.top() && brace.bottom() < label.top());
                }
                (brace, weight, label.top())
            };
            let (short, light, y) = measure(r"\underbrace{\text{SFT}}_{\text{监督微调}}", "监督微调", false);
            let (long, heavy, other_y) = measure(r"\underbrace{\text{Preference Optimization}}_{\text{偏好优化}}", "偏好优化", false);
            assert!(long.width() > short.width() && (light - heavy).abs() < 0.1);
            assert!((y - other_y).abs() < 1.);
            measure(r"\overbrace{\frac{a}{b}+c}^{\text{合计}}", "合计", true);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn piecewise_braces_follow_branch_ink_without_growing_heavier_or_wider() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ts = Typesetter::new(ui, true);
            let measure = |source, size, right| {
                let mut body = ts.sequence(&parse(source), size);
                let (brace, weight) = take_brace(&mut body);
                let ink = body.ink_bounds();
                assert!(brace.top() <= ink.top() && brace.bottom() >= ink.bottom());
                assert!(brace.height() - ink.height() < size * 0.4);
                assert!(if right { ink.right() < brace.left() } else { brace.right() < ink.left() }, "{source}: branch {ink:?}, brace {brace:?}");
                (brace.size(), weight)
            };
            let short = r"\begin{cases}0,&\text{否}\\1,&\text{是}\end{cases}";
            let tall = r"\begin{cases}-1,&\text{语法错误}\\0,&\text{验证失败}\\\sum_i w_i\frac{a_i-b_i}{a_i},&\text{通过验证}\end{cases}";
            let (small, light) = measure(short, 18., false);
            let (big, heavy) = measure(tall, 18., false);
            assert!(big.y > small.y && (big.x - small.x).abs() < 1. && (light - heavy).abs() < 0.1);
            let (zoomed, stroke) = measure(short, 30., false);
            assert!(zoomed.x > small.x && stroke > light);
            measure(r"\begin{rcases}a&x\\b&y\end{rcases}", 18., true);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn accents_paint_separately_from_the_base_and_chinese_text_uses_the_prose_font() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ts = Typesetter::new(ui, false);
            let plain = ts.sequence(&parse(r"\operatorname{SE}(x)"), 16.);
            let barred = ts.sequence(&parse(r"\operatorname{SE}(\bar{x})"), 16.);
            let letters = |body: &MathBox| {
                body.paint
                    .iter()
                    .filter_map(|(_, m)| match m {
                        Mark::Text(g) => Some(g.text()),
                        _ => None,
                    })
                    .collect::<String>()
            };
            assert_eq!(letters(&plain), letters(&barred));
            assert!(barred.paint.iter().any(|(at, m)| at.y < 0. && matches!(m, Mark::Rule { width, .. } if *width > 0.)));
            for source in [r"\hat{x}", r"\vec{v}"] {
                let body = ts.sequence(&parse(source), 16.);
                assert!(body.paint.iter().any(|(_, m)| matches!(m, Mark::Path { points, .. } if points.len() >= 3)));
            }
            let body = Typesetter { math_face: true, ..ts }.sequence(&parse(r"\text{样本数}"), 16.);
            assert!(body.paint.iter().any(|(_, m)| matches!(m, Mark::Text(g) if g.text() == "样本数"
                && g.job.sections[0].format.font_id.family == egui::FontFamily::Proportional)));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn only_a_formula_wider_than_its_panel_gets_a_local_horizontal_scroll_area() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let width = 140.;
            let matrix = r"\begin{bmatrix}12345678&22345678&32345678&42345678\\a&b&c&d\end{bmatrix}";
            for (source, needs_scroll) in [(matrix, true), (r"\sqrt{x}", false)] {
                ui.push_id(source, |ui| {
                    ui.set_width(width);
                    let scroll_id = ui.make_persistent_id(egui::IdSalt::new(ui.next_auto_id()));
                    let shown = show(ui, source, true, 16.);
                    assert!(shown.rect.width() <= width + 1. && ui.min_rect().width() <= width + 1.);
                    assert_eq!(egui::scroll_area::State::load(ui.ctx(), scroll_id).is_some(), needs_scroll);
                });
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn an_unfinished_streamed_group_keeps_its_source_until_complete() {
        assert!(parse(r"\frac{a}{b").is_empty());
        assert!(parse(r"\unknowncommand{a}{b}").is_empty());
        assert!(!parse(r"\frac{a}{b}").is_empty());
        assert!(!parse(r"\{x\}").is_empty());
    }

    #[test]
    fn wrapped_math_keeps_relations_and_the_last_operand() {
        let ctx = craft::ui::testing::Frames::new().ctx;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let typesetter = Typesetter::new(ui, false);
            let nodes = craft_math::math_latex::parse_latex(r"p_1\approx p_2\to p_3+\text{final}");
            let wide = typesetter.layout(&nodes, 16., 600.);
            let narrow = typesetter.layout(&nodes, 16., 70.);
            assert!(wide.lines.len() < narrow.lines.len());
            let read = |v: &Layout| v.lines.iter().map(|l| l.selection.text()).collect::<String>();
            assert_eq!(read(&wide), read(&narrow));
            assert!(read(&narrow).contains('≈') && read(&narrow).ends_with("final"));
        });
        out.textures_delta.clear();
    }
}
