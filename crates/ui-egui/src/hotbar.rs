//! The toolbar: a tool rail in the dock, with a searchable drawer that edits which commands sit on it.
use craft::behavior::overlay::Side;
use craft::behavior::{DockSide, IconId};
use craft::keymap::CommandRef;
use craft::theme::Srgba;
use craft::ui::buttons::{ControlPlace, IconButton, RibbonLook};
use craft::ui::choice::Swatch;
use craft::ui::contract::{Bind, Entry, PopupKind, Props as _, Show, Tracked};
use craft::ui::docking::{DockGrid, PanelSpec};
use craft::ui::form::SliderField;
use craft::ui::pickers::Select;
use craft::ui::rails::{
    DrawerGroup, DrawerKind, LastUsed, RailTool, SlotId, ToolDropped, ToolRail, ToolRailOutput, ToolSlot, ToolbarDrawer, apply_toolbar_edit,
};
use craft::ui::runtime::env::{Env, ToolSelectionStyle, UnitKind, with_env};
use craft::ui::value_drag::SliderScale;
use pdfcraft_engine::commands::{COMMANDS, command};
use pdfcraft_engine::{Edit, Rgb};
use serde::{Deserialize, Serialize};

use crate::fill_sign::{FILL_TOOLS, FillTool};
use crate::{Mode, PdfCraftApp, QuickTool, comments};

/// The tool ids of the tools that are not registry commands; the rail's current tool and its slots are keyed by
/// command id.
const TOOL_SELECT: &str = "view.select_tool";
const TOOL_HAND: &str = "view.hand_tool";
const TOOL_CROP: &str = "page.crop";
const TOOL_EDIT_TEXT: &str = "edit.edit_text";

const SLOT_SELECT: SlotId = 0;
const SLOT_HAND: SlotId = 1;
const SLOT_CROP: SlotId = 2;
const SLOT_PAGE_ANNOTATION: SlotId = 3;
const PAGE_ANNOTATIONS: [comments::CommentTool; 4] =
    [comments::CommentTool::TextBox, comments::CommentTool::Highlight, comments::CommentTool::Underline, comments::CommentTool::StrikeOut];
/// The first comment group's slot; group `g` is `SLOT_COMMENT + g`.
const SLOT_COMMENT: SlotId = 10;
const SLOT_EDIT_TEXT: SlotId = 20;
const SLOT_FILL: SlotId = 30;
/// The first user slot; the user's `i`-th command is `SLOT_USER + i`.
const SLOT_USER: SlotId = 100;

/// Persistent state and UI state for the toolbar.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Hotbar {
    #[serde(skip)]
    pub(crate) options_collapsed: bool,
    /// The width offered by the dock for laying out the toolbar on the last pass.
    #[serde(skip)]
    pub(crate) layout_width: Option<f32>,
    /// The commands the user put on the toolbar, in order.
    pub tools: Vec<String>,
    /// The tool each slot showed last.
    #[serde(skip)]
    last_used: LastUsed<String>,
    /// Whether the drawer that edits the toolbar is open.
    #[serde(skip)]
    drawer_open: bool,
    /// The rail's slots as last shown, written only when they change, so a settled rail repaints its last run.
    #[serde(skip)]
    rail_slots: Tracked<Vec<ToolSlot<String>>>,
    /// The tool each slot showed last, as the rail was last given it; written only when it changes.
    #[serde(skip)]
    rail_last_used: Tracked<LastUsed<String>>,
}

impl Hotbar {
    /// Drops tool ids the command registry no longer has, and duplicates.
    pub fn normalize(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.tools.retain(|id| command(id).is_some() && seen.insert(id.clone()));
    }

    /// Parse and validate a comma-separated list of command identifiers for the hotbar.
    pub fn set_tools(&mut self, value: &str) -> Result<(), String> {
        let tools: Vec<String> = value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
        if let Some(id) = tools.iter().find(|id| command(id).is_none()) {
            return Err(format!("Unknown hotbar command: {id}"));
        }
        self.tools = tools;
        self.normalize();
        Ok(())
    }
}

/// Reads a `hotbar` object saved before the toolbar became a dock panel: its tool list (filtered as `normalize`
/// does) and the side it was docked to. Position, size, full-side and placement are dropped. The old physical
/// `"left"` maps to `Start`, as `DockSide`'s own aliases do, so a right-to-left window docks it on the right.
pub(crate) fn migrate_legacy(value: &serde_json::Value) -> (Vec<String>, Option<DockSide>) {
    let mut bar = Hotbar {
        tools: value
            .get("tools")
            .and_then(|tools| tools.as_array())
            .map(|tools| tools.iter().filter_map(|id| id.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
        ..Hotbar::default()
    };
    bar.normalize();
    let side = match value.get("dock").and_then(|dock| dock.as_str()) {
        Some("left") => Some(DockSide::Start),
        Some("right") => Some(DockSide::End),
        Some("top") => Some(DockSide::Top),
        Some("bottom") => Some(DockSide::Bottom),
        _ => None,
    };
    (bar.tools, side)
}

fn rail_tool(id: &str) -> RailTool<String> {
    RailTool::new(id.to_owned(), CommandRef::new(id))
}

/// The id of the rail tool the app's current tool stands for; empty when the rail has none for it.
fn current_tool(app: &PdfCraftApp) -> String {
    match app.quick_tool {
        QuickTool::Select => TOOL_SELECT.to_owned(),
        QuickTool::Hand => TOOL_HAND.to_owned(),
        QuickTool::Crop => TOOL_CROP.to_owned(),
        QuickTool::EditText => TOOL_EDIT_TEXT.to_owned(),
        QuickTool::Comment(tool) => tool.command().to_owned(),
        QuickTool::Fill(tool) => tool.command().to_owned(),
        _ => String::new(),
    }
}

/// The tool each slot shows while its tools aren't current. The comment groups and Fill & Sign show the app's own last
/// tool of theirs, which every pick sets (a command, a menu, the control channel), with the toolbar shown or not; the
/// other slots show the rail's own memory.
fn last_used(app: &PdfCraftApp) -> LastUsed<String> {
    let mut last = app.hotbar.last_used.clone();
    for (g, tool) in app.comment_prefs.group_tool.iter().enumerate() {
        last.set(SLOT_COMMENT + g as SlotId, tool.command().to_owned());
    }
    last.set(SLOT_FILL, app.fill_tool.command().to_owned());
    last
}

/// The built-in slots, then one slot for each of `user` commands.
fn slots_with(app: &PdfCraftApp, user: &[String]) -> Vec<ToolSlot<String>> {
    let mut slots = vec![ToolSlot::new(SLOT_SELECT, vec![rail_tool(TOOL_SELECT)]), ToolSlot::new(SLOT_HAND, vec![rail_tool(TOOL_HAND)])];
    let page_toolbar = crate::side_panels::top_editing_layout(app);
    if page_toolbar {
        for (i, tool) in PAGE_ANNOTATIONS.iter().enumerate() {
            let id = tool.command();
            // A reader who pinned this command already has a single-click button in their chosen position.
            if !user.iter().any(|pinned| pinned == id) {
                slots.push(ToolSlot::new(SLOT_PAGE_ANNOTATION + i as SlotId, vec![rail_tool(id)]));
            }
        }
    }
    slots.push(ToolSlot::ending_group(SLOT_CROP, vec![rail_tool(TOOL_CROP)]));
    let groups = comments::GROUPS.len();
    for (g, tools) in comments::GROUPS.iter().enumerate() {
        // The desktop row has direct text markup buttons and a drawing flyout. Other
        // comment tools remain in the tool drawer and can be pinned individually.
        if page_toolbar && !tools.contains(&comments::CommentTool::Ink) {
            continue;
        }
        let tools = tools.iter().map(|tool| rail_tool(tool.command())).collect();
        let id = SLOT_COMMENT + g as SlotId;
        slots.push(if g + 1 == groups { ToolSlot::ending_group(id, tools) } else { ToolSlot::new(id, tools) });
    }
    if app.mode == Mode::Edit || app.quick_tool == QuickTool::EditText {
        slots.push(ToolSlot::new(SLOT_EDIT_TEXT, vec![rail_tool(TOOL_EDIT_TEXT)]));
    }
    if !page_toolbar {
        slots.push(ToolSlot::ending_group(SLOT_FILL, FILL_TOOLS.iter().map(|tool| rail_tool(tool.command())).collect()));
    }
    for (i, id) in user.iter().enumerate() {
        slots.push(ToolSlot::new(SLOT_USER + i as SlotId, vec![rail_tool(id)]));
    }
    slots
}

/// The toolbar's slots: the built-in tools and the user's commands.
pub(crate) fn slots(app: &PdfCraftApp) -> Vec<ToolSlot<String>> {
    slots_with(app, &app.hotbar.tools)
}

/// Command ids identify groups, but abbreviations such as "a11y" are not UI labels.
fn family_title(family: &str) -> &str {
    match family {
        "ai" => tl!("AI assistant"),
        "reader" => tl!("Read"),
        "view" => tl!("View"),
        "file" => tl!("File"),
        "window" => tl!("Window"),
        "print" => tl!("Print"),
        "create" => tl!("Create"),
        "export" => tl!("Export"),
        "ui" => tl!("Interface"),
        "comment" => tl!("Comments"),
        "measure" => tl!("Measure"),
        "edit" => tl!("Edit"),
        "form" => tl!("Forms"),
        "standards" => tl!("Standards"),
        "actions" => tl!("Actions"),
        "doc" => tl!("Document"),
        "sign" => tl!("Sign"),
        "optimize" => tl!("Optimize"),
        "app" => tl!("Application"),
        "tools" => tl!("Tools"),
        "ocr" => tl!("Recognize text"),
        "a11y" => tl!("Accessibility"),
        "protect" => tl!("Protect"),
        "redact" => tl!("Redact"),
        "page" => tl!("Pages"),
        "bookmark" => tl!("Bookmarks"),
        "prepress" => tl!("Print production"),
        "help" => tl!("Help"),
        _ => tl!(family),
    }
}

/// The registry's commands grouped by family (the id up to its first dot) for the drawer.
fn drawer_groups() -> Vec<DrawerGroup<String>> {
    let mut families: Vec<(&str, Vec<RailTool<String>>)> = Vec::new();
    for spec in COMMANDS {
        let family = spec.id.split('.').next().unwrap_or(spec.id);
        match families.iter_mut().find(|(name, _)| *name == family) {
            Some((_, tools)) => tools.push(rail_tool(spec.id)),
            None => families.push((family, vec![rail_tool(spec.id)])),
        }
    }
    families.into_iter().map(|(family, tools)| DrawerGroup::new(family_title(family), tools)).collect()
}

/// The toolbar's dock panel, titled `title`: its column is whole tool columns wide (a rail grid of `cells` cells, which
/// the dock sizes from its style), and its tab shows the marker of the command that toggles panels.
pub(crate) fn panel_spec(title: &str, cells: usize) -> PanelSpec {
    PanelSpec::new(title.to_owned())
        .grid(DockGrid::rail(cells))
        .command(CommandRef::with_params("view.panel", serde_json::json!({ "panel": "toolbar" })))
}

/// The number of cells the toolbar's rail shows.
pub(crate) fn rail_cells(app: &PdfCraftApp) -> usize {
    slots(app).len()
}

/// Whether the active tool exposes style or annotation controls.
pub(crate) fn has_tool_options(app: &PdfCraftApp) -> bool {
    matches!(app.quick_tool, QuickTool::Fill(FillTool::Text | FillTool::Date) | QuickTool::AddText | QuickTool::Comment(_))
}

/// The rail's slots and last-used tools as `app` stands, taken out of the app while the rail's footer borrows it
/// ([`keep_rail_model`] puts them back). Each is written only when it changed, keeping its revision otherwise.
fn take_rail_model(app: &mut PdfCraftApp) -> (Tracked<Vec<ToolSlot<String>>>, Tracked<LastUsed<String>>) {
    let (now_slots, now_last) = (slots(app), last_used(app));
    let mut kept = (std::mem::take(&mut app.hotbar.rail_slots), std::mem::take(&mut app.hotbar.rail_last_used));
    if *kept.0 != now_slots {
        *kept.0 = now_slots;
    }
    if *kept.1 != now_last {
        *kept.1 = now_last;
    }
    kept
}

/// Puts back what [`take_rail_model`] took.
fn keep_rail_model(app: &mut PdfCraftApp, (slots, last_used): (Tracked<Vec<ToolSlot<String>>>, Tracked<LastUsed<String>>)) {
    app.hotbar.rail_slots = slots;
    app.hotbar.rail_last_used = last_used;
}

/// Measures the toolbar and active tool controls so the dock gives the rail its full height.
pub(crate) fn measure_rail(app: &mut PdfCraftApp, ui: &egui::Ui, width: f32) -> f32 {
    app.hotbar.normalize();
    let model = take_rail_model(app);
    let current = current_tool(app);
    let mut rail = ToolRail::new(tl!("Toolbar").to_string(), &model.0, &current, &model.1)
        .edit_toolbar(tl!("Edit toolbar").to_string())
        .edit_icon(IconId::new("settings"));
    if app.hotbar.drawer_open {
        rail = rail.editing();
    }
    let height = rail.measure_rail(ui, width, |ui, _footer| footer_controls(ui, app)).y;
    keep_rail_model(app, model);
    height
}

// Every conversion between the engine's `f64` colour and the framework's goes through these two.
fn to_srgba(color: Rgb) -> Srgba {
    Srgba::rgb(color[0] as f32, color[1] as f32, color[2] as f32)
}

fn from_srgba(color: Srgba) -> Rgb {
    let [r, g, b] = color.to_rgb_array();
    [f64::from(r), f64::from(g), f64::from(b)]
}

/// Opens the colour picker in the main window, the window the rail's footer lives in, and runs `then` with the answer.
fn open_picker(
    app: &mut PdfCraftApp,
    request: craft::ui::runtime::requests::ColorRequest,
    then: impl FnOnce(&mut PdfCraftApp, &egui::Context, Srgba) + 'static,
) {
    app.open_colour_picker(crate::colour_picker::PickerHost::App, request, then);
}

/// Shows the toolbar's rail in the width `ui` has left, with the active tool's controls under it, and applies what
/// the user did: a drawer pick runs its command, a drawer edit changes the tool list.
pub(crate) fn show_rail(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    app.hotbar.normalize();
    let model = take_rail_model(app);
    let output = draw_rail(app, ui, &model, false);
    if output.edit_toolbar.as_ref().is_some_and(craft::ui::contract::clicked) {
        app.hotbar.drawer_open = true;
    }
    if app.hotbar.drawer_open {
        show_drawer(app, ui, &model.0, output.response.rect, output.edit_toolbar.as_ref(), output.dropped, Side::End);
    }
    keep_rail_model(app, model);
}

/// Show the annotation group using the same glyph size as the adjacent header buttons.
/// Its tool cells keep their larger hit targets, including the corner that opens a flyout.
pub(crate) fn show_header_rail(app: &mut PdfCraftApp, ui: &mut egui::Ui) -> Option<ToolDropped> {
    app.hotbar.normalize();
    let model = take_rail_model(app);
    let output = with_header_tool_glyphs(ui, |ui| draw_rail(app, ui, &model, true));
    keep_rail_model(app, model);
    output.dropped
}

/// Toolbar actions share a neutral glyph and a heavier accent glyph for feedback.
pub(crate) fn with_header_tool_glyphs<R>(ui: &mut egui::Ui, draw: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let glyph = Env::of(ui).tokens.size.icon.glyph_md.round() as u8;
    with_env(
        ui,
        |scope| {
            scope.values.set(ControlPlace::Ribbon);
            scope.values.set(RibbonLook::new(0, glyph));
            scope.values.set(ToolSelectionStyle::Glyph { normal_percent: 125, selected_percent: 165 });
        },
        draw,
    )
}

fn draw_rail(
    app: &mut PdfCraftApp,
    ui: &mut egui::Ui,
    model: &(Tracked<Vec<ToolSlot<String>>>, Tracked<LastUsed<String>>),
    header: bool,
) -> ToolRailOutput<String> {
    let current = current_tool(app);
    let mut rail = ToolRail::new(tl!("Toolbar").to_string(), &model.0, &current, &model.1);
    if header {
        rail = rail.opens(Side::Below);
    } else {
        rail = rail.opens(Side::End).edit_toolbar(tl!("Edit toolbar").to_string()).edit_icon(IconId::new("settings"));
    }
    if app.hotbar.drawer_open {
        rail = rail.editing();
    }
    let mut output = rail.show_rail(ui, |ui, _footer| {
        if !header {
            footer_controls(ui, app);
        }
    });
    if let Some(next) = output.last_used.take() {
        app.hotbar.last_used = next;
    }
    output
}

/// Keep the toolbar editor reachable at the right edge even when the centered tools are folded.
pub(crate) fn show_header_editor(app: &mut PdfCraftApp, ui: &mut egui::Ui, dropped: Option<ToolDropped>) {
    let opener =
        IconButton::new(IconId::new("settings")).label(tl!("Edit toolbar")).popup(PopupKind::Dialog).expanded(app.hotbar.drawer_open).show(ui);
    if opener.clicked() {
        app.hotbar.drawer_open = true;
    }
    if app.hotbar.drawer_open {
        let toolbar = slots(app);
        show_drawer(app, ui, &toolbar, opener.response.rect, Some(&opener.response), dropped, Side::Below);
    }
}

fn show_drawer(
    app: &mut PdfCraftApp,
    ui: &mut egui::Ui,
    toolbar: &[ToolSlot<String>],
    anchor: egui::Rect,
    opener: Option<&egui::Response>,
    dropped: Option<ToolDropped>,
    opens: Side,
) {
    let groups = drawer_groups();
    let mut drawer = ToolbarDrawer::new(anchor, &groups, toolbar, dropped)
        .opens(opens)
        .kind(DrawerKind::Searchable)
        // A tool held only inside a group stays draggable, so it can get a slot of its own (L-323).
        .grouped_tools_drag();
    if let Some(opener) = opener {
        drawer = drawer.opened_by(opener);
    }
    let drawer = drawer.show(ui);
    let defaults = slots_with(app, &[]);
    let mut edited: Option<Vec<ToolSlot<String>>> = None;
    for edit in &drawer.edits {
        let base = edited.as_deref().unwrap_or(toolbar);
        edited = Some(apply_toolbar_edit(base, edit, &defaults));
    }
    if let Some(edited) = edited {
        // Built-in slots are not the user's list; only commands the registry has are kept.
        app.hotbar.tools = edited
            .iter()
            .filter(|slot| !defaults.iter().any(|built_in| built_in.id == slot.id))
            .flat_map(|slot| slot.tools.iter())
            .map(|tool| tool.id.clone())
            .collect();
        app.hotbar.normalize();
    }
    if let Some(id) = drawer.select {
        app.execute(ui.ctx(), &id);
    }
    if drawer.closed {
        app.hotbar.drawer_open = false;
    }
}

fn selected_fill_text(app: &PdfCraftApp) -> Option<(usize, usize)> {
    let (index, id) = app.active_ids()?;
    let (page, annotation) = app.views.get(index)?.session.comments.primary()?;
    let doc = app.session.get(id).filter(|doc| doc.allows_annotation())?;
    doc.info
        .annotations
        .iter()
        .any(|a| a.page == page && a.index == annotation && a.fill_sign && a.subtype == "FreeText" && !a.locked)
        .then_some((page, annotation))
}

/// The active tool's properties, in the document's vertical options rail.
pub(crate) fn show_tool_options(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let rail = egui::UiBuilder::new()
        .layout(egui::Layout::top_down(egui::Align::Center))
        .ui_stack_info(egui::UiStackInfo::default().with_tag(comments::TOOL_OPTIONS_RAIL));
    ui.scope_builder(rail, |ui| footer_controls(ui, app));
}

/// Options shared by the docked toolbar and the document's properties rail.
fn footer_controls(ui: &mut egui::Ui, app: &mut PdfCraftApp) {
    match app.quick_tool {
        QuickTool::Fill(FillTool::Text | FillTool::Date) => fill_text_controls(ui, app),
        QuickTool::AddText => comments::pin_button(ui, &mut app.comment_prefs),
        QuickTool::Comment(tool) => comment_controls(ui, app, tool),
        _ => {}
    }
}

/// The colour of new Fill & Sign text, and of the selected text.
fn set_fill_text_colour(app: &mut PdfCraftApp, ctx: &egui::Context, color: Rgb) {
    app.fill_text_color = color;
    if let Some((page, index)) = selected_fill_text(app) {
        app.apply_edit(ctx, Edit::StyleAnnotation { page, index, color: Some(color), opacity: None, width: None, endings: None });
    }
}

/// Fill & Sign's text controls: its colour, font size and border, for the selected text, or for new text when none
/// is selected. Each opens a popover from the bar, as the comment tools' controls do.
fn fill_text_controls(ui: &mut egui::Ui, app: &mut PdfCraftApp) {
    let picked = selected_fill_text(app);
    let mut colour = comments::colours::PalettePick::default();
    let current = app.fill_text_color;
    comments::popover_from(
        ui,
        tl!("Colour"),
        |ui| Swatch::new(tl!("Colour").to_string(), to_srgba(current)).show(ui).response,
        |ui| {
            let pick = comments::palette(ui, tl!("Colour"), Some(current), "hotbar.fill-text-colour", &app.recent_colours);
            let done = pick.picked.is_some();
            colour.picked = colour.picked.take().or(pick.picked);
            colour.request = colour.request.take().or(pick.request);
            done
        },
    );
    if let Some(color) = colour.picked {
        set_fill_text_colour(app, ui.ctx(), color);
    }
    if let Some(request) = colour.request {
        open_picker(app, request, move |app: &mut PdfCraftApp, ctx: &egui::Context, picked_colour: Srgba| {
            set_fill_text_colour(app, ctx, from_srgba(picked_colour));
        });
    }

    let (min, max) = (crate::fill_sign::MIN_TEXT_SIZE, crate::fill_sign::MAX_TEXT_SIZE);
    let mut size = app.fill_text_size;
    // #1274: the size also applies to the Fill & Sign text that is selected, once per committed change (a typed
    // value, or the end of a drag), so a drag adds one undo step and not one per frame.
    let committed = font_size_control(ui, &mut size, min..=max);
    app.fill_text_size = size;
    if committed
        && let Some((page, index)) = picked
        && app
            .active_ids()
            .and_then(|(_, id)| app.session.get(id)?.comment_props(page, index)?.font_size)
            .is_none_or(|stored| format!("{stored:.3}") != format!("{size:.3}"))
    {
        app.apply_edit(ui.ctx(), Edit::FontSizeAnnotation { page, index, size });
    }

    comments::popover_from(
        ui,
        tl!("Border"),
        |ui| IconButton::new(IconId::new("square")).label(tl!("Border")).show(ui).response,
        |ui| {
            fill_text_border_controls(ui, app, picked);
            false
        },
    );
}

/// Keep the slider editable across frames, and commit only once when typing or dragging ends.
fn font_size_control(ui: &mut egui::Ui, size: &mut f64, range: std::ops::RangeInclusive<f64>) -> bool {
    let mut committed = false;
    comments::popover_from(
        ui,
        tl!("Font size"),
        |ui| IconButton::new(IconId::new("a-large-small")).label(tl!("Font size")).show(ui).response,
        |ui| {
            let field = SliderField::new(tl!("Font size"), Bind::bound(size), range.clone())
                .scale(SliderScale::Log)
                .typed_decimals(12)
                .unit_kind(UnitKind::Points)
                .show(ui);
            committed |= field.edit.events.committed().is_some();
            false
        },
    );
    committed
}

/// Fill & Sign's Border controls for typed text: its width, colour and shape, for the selected text (`picked`), or
/// for new text when none is selected.
fn fill_text_border_controls(ui: &mut egui::Ui, app: &mut PdfCraftApp, picked: Option<(usize, usize)>) {
    // The selected text's own border (Comment Properties may have changed it since): the controls below show it and
    // change only it. Without one they set what new text gets until PdfCraft quits; Make Current Properties Default
    // on typed text keeps it.
    let selected = picked.and_then(|(page, annotation)| {
        let p = app.active_ids().and_then(|(_, id)| app.session.get(id))?.comment_props(page, annotation)?;
        let own = crate::fill_sign::TextBorder { width: p.width.unwrap_or(0.0), color: p.border_color, shape: p.border_shape.unwrap_or_default() };
        Some((page, annotation, own))
    });
    let was = selected.map_or(
        crate::fill_sign::TextBorder { width: app.fill_text_border, color: app.fill_text_border_color, shape: app.fill_text_border_shape },
        |(_, _, own)| own,
    );
    let mut border = was;
    let border_label = |w: f64| if w > 0.0 { format!("{w} pt") } else { tl!("None").to_string() };
    let widths: Vec<Entry<usize>> = crate::fill_sign::TEXT_BORDERS.iter().enumerate().map(|(i, w)| Entry::new(i, border_label(*w))).collect();
    let mut width_at = crate::fill_sign::TEXT_BORDERS.iter().position(|w| *w == was.width).unwrap_or(0);
    Select::new(tl!("Border:").to_string(), Bind::bound(&mut width_at), &widths).show(ui);
    if let Some(width) = crate::fill_sign::TEXT_BORDERS.get(width_at) {
        border.width = *width;
    }
    // The border's own colour (the text's unless picked).
    if was.width > 0.0 {
        let text_colour = selected
            .and_then(|(page, index, _)| app.active_ids().and_then(|(_, id)| app.session.get(id))?.comment_props(page, index)?.color)
            .unwrap_or(app.fill_text_color);
        let pick = border_colour_control(ui, was.color, text_colour, "hotbar.fill-border-colour", &app.recent_colours);
        if let Some(color) = pick.choice {
            border.color = color;
        }
        if let Some(request) = pick.request {
            let target = selected.map(|(page, index, _)| (page, index));
            open_picker(app, request, move |app: &mut PdfCraftApp, ctx: &egui::Context, picked_colour: Srgba| {
                let color = from_srgba(picked_colour);
                match target {
                    Some((page, index)) => {
                        app.apply_edit(ctx, Edit::BorderColorAnnotation { page, index, color: Some(color) });
                    }
                    None => app.fill_text_border_color = Some(color),
                }
            });
        }
        // Its shape: an oval or a circle goes around the text, which keeps its place.
        let shapes: Vec<Entry<usize>> =
            pdfcraft_engine::BorderShape::ALL.iter().enumerate().map(|(i, shape)| Entry::new(i, tl!(shape.name()).to_string())).collect();
        let mut shape_at = pdfcraft_engine::BorderShape::ALL.iter().position(|shape| *shape == was.shape).unwrap_or(0);
        Select::new(tl!("Border shape").to_string(), Bind::bound(&mut shape_at), &shapes).show(ui);
        if let Some(shape) = pdfcraft_engine::BorderShape::ALL.get(shape_at) {
            border.shape = *shape;
        }
    }
    // No border, no shape: an oval or a circle left without its line would keep its box grown around a shape that
    // isn't drawn.
    if border.width <= 0.0 {
        border.shape = pdfcraft_engine::BorderShape::Rectangle;
    }
    match selected {
        Some((page, index, _)) => {
            // One undo step for what one choice changed (Border ▸ None takes a circle's line and its shape).
            let mut edits = Vec::new();
            if border.width != was.width {
                edits.push(Edit::StyleAnnotation { page, index, color: None, opacity: None, width: Some(border.width), endings: None });
            }
            if border.color != was.color {
                edits.push(Edit::BorderColorAnnotation { page, index, color: border.color });
            }
            if border.shape != was.shape {
                edits.push(Edit::BorderShapeAnnotation { page, index, shape: border.shape });
            }
            if edits.len() > 1 {
                app.apply_edit(ui.ctx(), Edit::Batch { label: "Change comment properties".into(), edits });
            } else if let Some(edit) = edits.pop() {
                app.apply_edit(ui.ctx(), edit);
            }
        }
        None => {
            app.fill_text_border = border.width;
            app.fill_text_border_color = border.color;
            app.fill_text_border_shape = border.shape;
        }
    }
}

/// The Border colour control: a swatch of the border as drawn (`own`, else the text's colour `text`) that opens
/// "Same as text" over the palette. `choice` is `Some(None)` for Same as text, `Some(Some(c))` for a colour; a choice
/// closes the popover.
fn border_colour_control(
    ui: &mut egui::Ui,
    own: Option<Rgb>,
    text: Rgb,
    key: &str,
    recent: &comments::RecentColours,
) -> comments::colours::ColourChoice {
    let mut pick = comments::colours::ColourChoice::default();
    comments::popover_from(
        ui,
        tl!("Border colour"),
        |ui| Swatch::new(tl!("Border colour").to_string(), to_srgba(own.unwrap_or(text))).show(ui).response,
        |ui| {
            let this = comments::border_choice(ui, own, key, recent);
            let done = this.choice.is_some();
            pick.choice = pick.choice.take().or(this.choice);
            pick.request = pick.request.take().or(this.request);
            done
        },
    );
    pick
}

/// The controls of the active comment tool: its border colour (text boxes and callouts), and the quick bar's.
fn comment_controls(ui: &mut egui::Ui, app: &mut PdfCraftApp, tool: comments::CommentTool) {
    // Text boxes and callouts: the border's own colour, for new ones and the selected one this tool made (not a
    // locked one). With one selected the well shows its colours (Comment Properties may have changed them), else the
    // tool's.
    if tool.has_border_color() {
        let style = app.comment_prefs.style(tool);
        let selected = app.active_ids().and_then(|(index, id)| {
            let (page, annotation) = app.views.get(index)?.session.comments.primary()?;
            let doc = app.session.get(id)?;
            let made = doc.allows_annotation()
                && doc.info.annotations.iter().any(|a| a.page == page && a.index == annotation && !a.locked && comments::made_by(a, tool));
            made.then(|| (page, annotation, doc.comment_props(page, annotation)))
        });
        let (own, text) = match selected.as_ref().and_then(|(.., p)| p.as_ref()) {
            Some(p) => (p.border_color, p.color.unwrap_or(style.color)),
            None => (style.border_color, style.color),
        };
        if let Some(default_size) = app.comment_prefs.font_size(tool) {
            let stored = selected.as_ref().and_then(|(.., p)| p.as_ref()?.font_size);
            // While dragging, keep the draft separate from the existing annotation's saved size.
            let draft = ui.make_persistent_id(("annotation-font-size", tool, selected.as_ref().map(|(page, index, _)| (*page, *index))));
            let mut size = ui.data(|d| d.get_temp::<f64>(draft)).or(stored).unwrap_or(default_size);
            let before = size;
            let committed = font_size_control(ui, &mut size, comments::MIN_FONT_SIZE..=comments::MAX_FONT_SIZE);
            if committed {
                ui.data_mut(|d| d.remove::<f64>(draft));
                app.comment_prefs.set_font_size(tool, size);
                if let Some((page, index, _)) = &selected
                    && stored.is_none_or(|old| (old - size).abs() > 0.0005)
                {
                    app.apply_edit(ui.ctx(), Edit::FontSizeAnnotation { page: *page, index: *index, size });
                }
            } else if size != before {
                ui.data_mut(|d| d.insert_temp(draft, size));
            }
        }
        let pick = border_colour_control(ui, own, text, "hotbar.comment-border-colour", &app.recent_colours);
        if let Some(color) = pick.choice {
            app.comment_prefs.set_border_color(tool, color);
            if let Some((page, annotation, _)) = &selected {
                app.apply_edit(ui.ctx(), Edit::BorderColorAnnotation { page: *page, index: *annotation, color });
            }
        }
        if let Some(request) = pick.request {
            let target = selected.map(|(page, annotation, _)| (page, annotation));
            open_picker(app, request, move |app: &mut PdfCraftApp, ctx: &egui::Context, picked_colour: Srgba| {
                let color = from_srgba(picked_colour);
                app.comment_prefs.set_border_color(tool, Some(color));
                if let Some((page, annotation)) = target {
                    app.apply_edit(ctx, Edit::BorderColorAnnotation { page, index: annotation, color: Some(color) });
                }
            });
        }
    }
    // The selected comments this tool made take the colour too (locked ones keep theirs).
    let pick = comments::quick_bar_controls(ui, tool, &mut app.comment_prefs, &app.recent_colours);
    if let Some(color) = pick.colour
        && let Some((_, id)) = app.active_ids()
        && app.session.get(id).is_some_and(|doc| doc.allows_annotation())
    {
        app.colour_selection(ui.ctx(), color, |a| comments::made_by(a, tool));
    }
    if let Some(request) = pick.colour_request {
        open_picker(app, request, move |app: &mut PdfCraftApp, ctx: &egui::Context, picked_colour: Srgba| {
            let color = from_srgba(picked_colour);
            app.comment_prefs.set_color(tool, color);
            if app.active_ids().and_then(|(_, id)| app.session.get(id)).is_some_and(|doc| doc.allows_annotation()) {
                app.colour_selection(ctx, color, |a| comments::made_by(a, tool));
            }
        });
    }
    if let Some(request) = pick.fill_request {
        open_picker(app, request, move |app: &mut PdfCraftApp, _: &egui::Context, picked_colour: Srgba| {
            app.comment_prefs.set_fill(tool, Some(from_srgba(picked_colour)));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saved shortcut keeps its position when its command becomes a standard page toolbar button.
    #[test]
    fn restored_page_toolbar_keeps_pinned_markup_once_and_all_other_comment_tools_available() {
        let mut old = PdfCraftApp::for_unit_tests();
        old.hotbar.set_tools("edit.undo,comment.underline").unwrap();
        let mut app = PdfCraftApp::for_unit_tests();
        app.desktop_toolbar_layout = true;
        app.apply_settings(&old.settings_snapshot());
        let slots = slots(&app);
        let drawer = drawer_groups();
        for tool in comments::ALL {
            let available: Vec<_> = slots.iter().filter(|slot| slot.tools.iter().any(|item| item.id == tool.command())).collect();
            assert!(drawer.iter().flat_map(|group| &group.tools).any(|item| item.id == tool.command()), "the drawer includes {}", tool.command());
            if PAGE_ANNOTATIONS.contains(&tool) {
                assert_eq!(available.len(), 1, "one place for {} on the page toolbar", tool.command());
                assert_eq!(available[0].tools.len(), 1, "{} takes one click", tool.command());
            } else if comments::GROUPS.iter().any(|group| group.contains(&comments::CommentTool::Ink) && group.contains(&tool)) {
                assert_eq!(available.len(), 1, "the drawing flyout includes {}", tool.command());
            } else {
                assert!(available.is_empty(), "the compact row omits {}", tool.command());
            }
        }
        assert!(slots.iter().all(|slot| slot.id != SLOT_FILL));
        let position = |id| slots.iter().position(|slot| slot.tools.iter().any(|tool| tool.id == id)).unwrap();
        assert!(position("edit.undo") < position("comment.underline"), "the saved buttons keep their order");
        assert_eq!(app.hotbar.tools, old.hotbar.tools);
    }

    /// An old `hotbar` object keeps its tools and the side it was docked to, drops what the dock workspace owns now
    /// (position, size, full-side, placement), and a side the dock has no name for docks nowhere.
    #[test]
    fn hotbar_preferences_round_trip() {
        let old = serde_json::json!({
            "tools": ["comment.freehand_highlight", "comment.ink"],
            "position": [0.0, 0.5], "vertical": true, "button_size": 48.0, "dock": "left", "full_side": true, "placed": true,
        });
        let (tools, side) = migrate_legacy(&old);
        assert_eq!(tools, ["comment.freehand_highlight", "comment.ink"]);
        assert_eq!(side, Some(DockSide::Start));
        assert_eq!(migrate_legacy(&serde_json::json!({ "dock": "top" })).1, Some(DockSide::Top));
        assert_eq!(migrate_legacy(&serde_json::json!({ "dock": "float" })).1, None);

        // The list survives a save and a restore, and nothing but the list is saved.
        let mut bar = Hotbar::default();
        bar.set_tools("comment.freehand_highlight,comment.ink").unwrap();
        let saved = serde_json::to_value(&bar).unwrap();
        assert_eq!(saved, serde_json::json!({ "tools": ["comment.freehand_highlight", "comment.ink"] }));
        let restored: Hotbar = serde_json::from_value(old).unwrap();
        assert_eq!(restored.tools, bar.tools, "an old object with the dropped keys still deserializes");

        // The floating bar's options are gone from the control channel.
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::for_unit_tests();
        for key in ["hotbar-size", "hotbar-side", "hotbar-full-side"] {
            assert!(app.set_option(&ctx, key, "left").is_err(), "{key} is removed");
        }
        app.set_option(&ctx, "hotbar-tools", "comment.freehand_highlight,comment.ink").unwrap();
        let saved = app.settings_snapshot();
        let mut fresh = PdfCraftApp::for_unit_tests();
        fresh.apply_settings(&saved);
        assert_eq!(fresh.hotbar.tools, app.hotbar.tools);
    }

    /// Ids the registry no longer has, and duplicates, are dropped on restore; an unknown id given to the control
    /// channel is refused and leaves the list as it was.
    #[test]
    fn hotbar_restore_filters_unknown_tools_and_offscreen_positions() {
        let (tools, _) = migrate_legacy(&serde_json::json!({ "tools": ["invalid", "comment.ink", "comment.ink"] }));
        assert_eq!(tools, ["comment.ink"]);

        let mut app = PdfCraftApp::for_unit_tests();
        app.hotbar.set_tools("comment.ink").unwrap();
        assert!(app.set_option(&egui::Context::default(), "hotbar-tools", "does.not.exist").is_err());
        assert_eq!(app.hotbar.tools, ["comment.ink"]);
    }
}
