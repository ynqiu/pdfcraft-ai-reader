//! Keep reading text at its own size while the document uses its usual zoom commands.
use std::sync::Arc;

use egui::{Context, Event, Id, Key, LayerId, Modifiers, MouseWheelSource, MouseWheelUnit, Pos2, RawInput, Rect, Style, TouchPhase, Ui};

fn step_id() -> Id {
    Id::unique("reading-chat-text-zoom")
}

pub(super) fn scale(ui: &Ui) -> f32 {
    let steps = ui.data(|data| data.get_temp::<i8>(step_id()).unwrap_or_default());
    1.0 + f32::from(steps) / 10.0
}

fn adjust(ctx: &Context, delta: i8) {
    let Some(step) = ctx.data_mut(|data| {
        let steps = data.get_temp_mut_or_default::<i8>(step_id());
        let next = steps.saturating_add(delta).clamp(-3, 10);
        let changed = *steps != next;
        *steps = next;
        changed.then_some(next)
    }) else {
        return;
    };
    let percent = (100 + i16::from(step) * 10).to_string();
    let message = crate::i18n::fmt(tl!("Reading assistant text size: {percent}%"), &[("percent", &percent)]);
    craft::ui::runtime::access::announce(ctx, message, craft::ui::runtime::access::Politeness::Polite);
    ctx.request_repaint();
}

#[derive(Clone)]
struct Styles {
    base: Arc<Style>,
    scaled: Arc<Style>,
    factor: f32,
}

pub(super) fn scope(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    let factor = scale(ui);
    // Keep the same child IDs across zoom steps so typing, selection and open controls keep focus.
    craft::ui::runtime::env::with_env(
        ui,
        |set| set.text_zoom = Some(factor),
        |ui| {
            if factor != 1.0 {
                let id = ui.scope_id().with("reader-fonts");
                let base = ui.style().clone();
                let scaled = ui.data_mut(|data| {
                    let cache = data.get_temp_mut_or_default::<Option<Styles>>(id);
                    if let Some(prev) = cache
                        && prev.factor == factor
                        && prev.base == base
                    {
                        return prev.scaled.clone();
                    }
                    let mut style = (*base).clone();
                    for font in style.text_styles.values_mut().chain(style.override_font_id.iter_mut()) {
                        font.size *= factor;
                    }
                    let scaled = Arc::new(style);
                    *cache = Some(Styles { base, scaled: scaled.clone(), factor });
                    scaled
                });
                ui.set_style(scaled);
            }
            content(ui);
        },
    );
}

#[derive(Default)]
pub(crate) struct Target {
    body: Option<(LayerId, Rect)>,
    footer: Option<(LayerId, Rect)>,
    frame: Option<u64>,
    clicked_inside: bool,
    wheel_remainder: f32,
}

fn region(ui: &Ui) -> Option<Rect> {
    (!ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()))
        .then(|| ui.max_rect().intersect(ui.clip_rect()))
        .filter(|rect| rect.is_positive())
}

impl Target {
    fn remember(&mut self, ui: &Ui) {
        let frame = ui.ctx().cumulative_frame_nr();
        if self.frame != Some(frame) {
            self.body = None;
            self.footer = None;
            self.frame = Some(frame);
        }
    }

    pub(super) fn body(&mut self, ui: &Ui) {
        if let Some(rect) = region(ui) {
            self.remember(ui);
            self.body = Some((ui.layer_id(), rect));
        }
    }

    pub(super) fn footer(&mut self, ui: &Ui) {
        if let Some(rect) = region(ui) {
            self.remember(ui);
            self.footer = Some((ui.layer_id(), rect));
        }
    }

    fn contains(&self, pos: Pos2) -> bool {
        [self.body, self.footer].into_iter().flatten().any(|(_, rect)| rect.contains(pos))
    }

    fn wheel_target(&self, ctx: &Context, pos: Pos2) -> bool {
        // A model picker can cover the pane. Leave its wheel available for scrolling the list.
        let layer = ctx.layer_id_at(pos);
        [self.body, self.footer].into_iter().flatten().any(|(id, rect)| Some(id) == layer && rect.contains(pos))
    }

    fn wheel(&mut self, ctx: &Context, unit: MouseWheelUnit, dy: f32, source: MouseWheelSource, phase: TouchPhase) {
        if phase == TouchPhase::Start || self.wheel_remainder * dy < 0.0 {
            self.wheel_remainder = 0.0;
        }
        // Small movements add up to the same text-size step as the keyboard. Lifting the
        // fingers ends the adjustment even when the OS keeps sending inertial scroll events.
        if source != MouseWheelSource::Momentum && phase != TouchPhase::Cancel {
            let notches = match unit {
                MouseWheelUnit::Line | MouseWheelUnit::Page => dy,
                MouseWheelUnit::Point => dy / craft::behavior::WheelNotch::DEFAULT.points(0.0),
            };
            self.wheel_remainder += notches;
            let whole = self.wheel_remainder.trunc();
            self.wheel_remainder -= whole;
            if whole != 0.0 {
                adjust(ctx, whole as i8);
            }
        }
        if matches!(phase, TouchPhase::End | TouchPhase::Cancel) {
            self.wheel_remainder = 0.0;
        }
    }

    fn active(&self, ctx: &Context, pointer: Option<Pos2>) -> bool {
        let focus = ctx.memory(|memory| memory.focused()).and_then(|id| ctx.read_response(id));
        if let Some(widget) = focus {
            return self.contains(widget.interact_rect.center());
        }
        pointer.or_else(|| ctx.input(|input| input.pointer.hover_pos())).map_or(self.clicked_inside, |p| self.contains(p))
    }

    pub(crate) fn filter(&mut self, ctx: &Context, raw: &mut RawInput) {
        if !raw.focused || !self.visible_last_frame(ctx) {
            self.wheel_remainder = 0.0;
            return;
        }
        let mut click = None;
        let mut pointer = ctx.input(|i| i.pointer.hover_pos());
        raw.events.retain(|event| {
            match event {
                Event::PointerMoved(pos) => {
                    pointer = Some(*pos);
                    if !self.contains(*pos) {
                        self.wheel_remainder = 0.0;
                    }
                }
                Event::PointerGone => {
                    pointer = None;
                    self.wheel_remainder = 0.0;
                }
                Event::PointerButton { pos, pressed: true, .. } => {
                    pointer = Some(*pos);
                    self.clicked_inside = self.contains(*pos);
                    click = Some(self.clicked_inside);
                }
                Event::MouseWheel { unit, delta, source, phase, modifiers } => {
                    if modifiers.matches_exact(Modifiers::ALT)
                        && delta.is_finite()
                        && delta.y.abs() >= delta.x.abs()
                        && pointer.is_some_and(|pos| self.wheel_target(ctx, pos))
                    {
                        self.wheel(ctx, *unit, delta.y, *source, *phase);
                        return false;
                    }
                    self.wheel_remainder = 0.0;
                }
                Event::Key { key, pressed: true, modifiers, .. } => {
                    let plain = modifiers.matches_exact(Modifiers::COMMAND);
                    let plus = plain || modifiers.matches_exact(Modifiers::COMMAND | Modifiers::SHIFT);
                    let delta = match key {
                        Key::Plus | Key::Equals if plus => 1,
                        Key::Minus if plain => -1,
                        _ => return true,
                    };
                    if click.unwrap_or_else(|| self.active(ctx, pointer)) {
                        adjust(ctx, delta);
                        return false;
                    }
                }
                _ => {}
            }
            true
        });
    }

    fn visible_last_frame(&self, ctx: &Context) -> bool {
        self.frame.is_some_and(|last| last + 1 == ctx.cumulative_frame_nr())
    }

    /// The macOS menu can replay a key equivalent through the command board after raw input.
    pub(crate) fn take_command(&self, ctx: &Context, enlarge: bool) -> bool {
        if !self.visible_last_frame(ctx) || !self.active(ctx, None) {
            return false;
        }
        adjust(ctx, if enlarge { 1 } else { -1 });
        true
    }
}
