//! The dock around the page: the Tools panel, the toolbar rail and the side panels
//! ([`crate::RightPanel`]) as panels of one [`Workspace`], shown by a [`DockArea`].
//!
//! The workspace is the one record of which panels are open and where they sit. Settings written
//! by earlier versions (`side_panels`, `docking`) are read once by [`migrate`].

use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use craft::automation::dock as dock_rpc;
use craft::behavior::dock::{
    Action, Column, DockEdge, DockError, DockPlacement, Floating, Group, Layout, Node, PanelPlace, PanelState, Permissions, SplitSize, Target,
    Workspace, node_at,
};
use craft::behavior::{Axis, DockSide, IconId};
use craft::keymap::CommandRef;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Bind, BodyCx, PlainData, Props as _, Show as _, SizeLimits};
use craft::ui::docking::{DockConfig, DockGrid, DockPanels, DockSizes, GroupAt, HidePanels, IconicMode, PanelKey, PanelSpec, PanelSpecs};
use craft::ui::menu::PanelRow;
use craft::ui::patterns::dock::DockArea;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::{Env, in_room};
use egui::Ui;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{LeftPanel, Mode, PdfCraftApp, RightPanel};

/// Deepest split tree the old layout migration walks; the old renderer allowed far fewer.
const MAX_DEPTH: usize = 32;

/// A panel of the dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelId {
    /// The tool panels (All tools, a tool's options).
    Tools,
    /// The rail of panel buttons and page navigation.
    Toolbar,
    /// The page area: the document canvas, which no action closes or moves.
    Document,
    /// [`RightPanel::Comments`].
    Comments,
    /// [`RightPanel::Bookmarks`].
    Bookmarks,
    /// [`RightPanel::Pages`].
    Pages,
    /// [`RightPanel::Fields`].
    Fields,
    /// [`RightPanel::Layers`].
    Layers,
    /// [`RightPanel::Attachments`].
    Attachments,
    /// [`RightPanel::Signatures`].
    Signatures,
    /// [`RightPanel::Accessibility`].
    Accessibility,
    /// [`RightPanel::Tags`].
    Tags,
    /// [`RightPanel::Search`].
    Search,
    /// [`RightPanel::Compare`].
    Compare,
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(rename = "reading_chat")]
    ReadingChat,
}

/// The side panels, in the order the rail lists them.
const SIDE: &[PanelId] = &[
    #[cfg(not(target_arch = "wasm32"))]
    PanelId::ReadingChat,
    PanelId::Comments,
    PanelId::Bookmarks,
    PanelId::Pages,
    PanelId::Fields,
    PanelId::Layers,
    PanelId::Attachments,
    PanelId::Signatures,
    PanelId::Accessibility,
    PanelId::Tags,
    PanelId::Search,
    PanelId::Compare,
];

impl PanelId {
    /// The name `ui.panel` and the panel's toggle command use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Toolbar => "toolbar",
            Self::Document => "document",
            Self::Comments => "comments",
            Self::Bookmarks => "bookmarks",
            Self::Pages => "pages",
            Self::Fields => "fields",
            Self::Layers => "layers",
            Self::Attachments => "attachments",
            Self::Signatures => "signatures",
            Self::Accessibility => "accessibility",
            Self::Tags => "tags",
            Self::Search => "search",
            Self::Compare => "compare",
            #[cfg(not(target_arch = "wasm32"))]
            Self::ReadingChat => "reading_chat",
        }
    }

    /// The panel `name` names.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Tools, Self::Toolbar].into_iter().chain(SIDE.iter().copied()).find(|panel| panel.name() == name)
    }

    /// The side panel this is, `None` for Tools and the toolbar.
    pub fn side(self) -> Option<RightPanel> {
        Some(match self {
            Self::Comments => RightPanel::Comments,
            Self::Bookmarks => RightPanel::Bookmarks,
            Self::Pages => RightPanel::Pages,
            Self::Fields => RightPanel::Fields,
            Self::Layers => RightPanel::Layers,
            Self::Attachments => RightPanel::Attachments,
            Self::Signatures => RightPanel::Signatures,
            Self::Accessibility => RightPanel::Accessibility,
            Self::Tags => RightPanel::Tags,
            Self::Search => RightPanel::Search,
            Self::Compare => RightPanel::Compare,
            #[cfg(not(target_arch = "wasm32"))]
            Self::ReadingChat => RightPanel::ReadingChat,
            Self::Tools | Self::Toolbar | Self::Document => return None,
        })
    }
}

impl From<RightPanel> for PanelId {
    /// The panel of side panel `panel`.
    fn from(panel: RightPanel) -> Self {
        match panel {
            RightPanel::Comments => Self::Comments,
            RightPanel::Bookmarks => Self::Bookmarks,
            RightPanel::Pages => Self::Pages,
            RightPanel::Fields => Self::Fields,
            RightPanel::Layers => Self::Layers,
            RightPanel::Attachments => Self::Attachments,
            RightPanel::Signatures => Self::Signatures,
            RightPanel::Accessibility => Self::Accessibility,
            RightPanel::Tags => Self::Tags,
            RightPanel::Search => Self::Search,
            RightPanel::Compare => Self::Compare,
            #[cfg(not(target_arch = "wasm32"))]
            RightPanel::ReadingChat => Self::ReadingChat,
        }
    }
}

impl From<LeftPanel> for PanelId {
    /// Every left panel is a view of the Tools panel.
    fn from(_: LeftPanel) -> Self {
        Self::Tools
    }
}

/// What may happen to `panel`. Tools and the toolbar never collapse to icons and never share their column; the page
/// area is protected; every other panel may close.
fn permissions(panel: &PanelId) -> Permissions {
    match panel {
        PanelId::Document => Permissions::PROTECTED,
        PanelId::Tools | PanelId::Toolbar => Permissions::ALL.collapses(false).shares_column(false),
        _ => Permissions::ALL,
    }
}

/// The edge of the rail's dock; the rail is on the start or the end side, never above or below.
fn rail_edge(side: DockSide) -> DockEdge {
    if side == DockSide::Start { DockEdge::Start } else { DockEdge::End }
}

/// Share of the window the start dock takes.
const START_SHARE: f32 = 0.2;
/// Share of the rest the page area takes beside the end dock.
const PAGE_SHARE: f32 = 0.8;

/// The Tools pane's default width: production's 272 points at every window width (the framework's Format text row keeps the
/// size field readable in it).
pub(crate) const TOOLS_WIDTH: f32 = 272.0;

/// Room for the editable zoom value (e.g. 117.75%) and its unit in the navigation rail.
const NAVIGATION_RAIL_WIDTH: f32 = 76.0;
/// How far past the Tools pane the floating toolbar starts. Production's quick bar stood 14 points into a narrow margin
/// and was 46 points wide, so its page-side edge was 60 points into the page area (which starts 3 points past the pane,
/// after the splitter); the rail is 52 points wide, so it starts 10 points past the pane to end just inside that edge
/// and leave the page's margin beyond it to the page.
const TOOLBAR_INSET: f32 = 10.0;

/// The arrangement of a new install: Tools at the start edge, the side-panel rail at the window edge,
/// and the toolbar floating at the start of the page area. The side panels form one collapsed group.
pub fn default_workspace(rail_side: DockSide) -> Workspace<PanelId> {
    let single = |panel| Column::new(vec![Group::new(vec![panel], 0)]);
    // The rail is one tool column wide: its column keeps the toolbar's grid, never the theme's column width.
    // The Tools pane opens at production's width (272 points, the old `TOOLS_WIDTH`), not the theme's column width.
    let (tools, toolbar) = (single(PanelId::Tools).with_width(TOOLS_WIDTH), single(PanelId::Toolbar).with_steps(1));
    let mut side = Column::new(vec![Group::new(SIDE.to_vec(), 0)]).with_iconic(true);
    side.iconic_width = Some(NAVIGATION_RAIL_WIDTH);
    let (start, end) = if rail_edge(rail_side) == DockEdge::Start { (vec![side, tools], Vec::new()) } else { (vec![tools], vec![side]) };
    let page = Node::split(Axis::X, SplitSize::Ratio(PAGE_SHARE), Node::tabs(vec![PanelId::Document], 0), Node::dock(DockEdge::End, end));
    let root = Node::split(Axis::X, SplitSize::Ratio(START_SHARE), Node::dock(DockEdge::Start, start), page);
    let rect = egui::Rect::from_min_size(egui::pos2(TOOLS_WIDTH + TOOLBAR_INSET, 14.0), egui::vec2(48.0, 400.0));
    let floating = Floating::new(1, toolbar, rect);
    Workspace::new(Layout::new(Some(root), vec![floating]))
}

/// The desktop reader's initial layout. The embedding host can still choose the floating toolbar.
pub(crate) fn desktop_workspace(rail: DockSide) -> Workspace<PanelId> {
    let mut workspace = default_workspace(rail);
    move_editing_to_page_top(&mut workspace);
    workspace
}

/// Move only the toolbar, relative to the document so open inspectors keep their own columns.
pub(crate) fn move_editing_to_page_top(workspace: &mut Workspace<PanelId>) {
    if toolbar_above_document(workspace) {
        return;
    }
    let toolbar = PanelId::Toolbar;
    if workspace.layout().contains(&toolbar) {
        let _ = dock_toolbar_on_top(workspace);
    } else if workspace.hidden().iter().any(|(panel, _)| *panel == toolbar) {
        // Replace the restore location without opening a toolbar the reader explicitly closed.
        let mut restored = workspace.clone();
        if set_shown(&mut restored, toolbar, true).is_ok()
            && dock_toolbar_on_top(&mut restored).is_ok()
            && set_shown(&mut restored, toolbar, false).is_ok()
        {
            workspace.replace(restored);
        }
    }
}

fn dock_toolbar_on_top(workspace: &mut Workspace<PanelId>) -> Result<(), DockError> {
    let action = Action::move_beside(PanelId::Toolbar, PanelId::Document, DockPlacement::Split(DockSide::Top));
    workspace.apply(action, false, toolbar_restore_permissions).map(drop)
}

fn toolbar_restore_permissions(panel: &PanelId) -> Permissions {
    // Only this placement of the editing toolbar may split the otherwise protected page frame.
    if *panel == PanelId::Document { permissions(panel).accepts_splits(true) } else { permissions(panel) }
}

fn toolbar_above_document(workspace: &Workspace<PanelId>) -> bool {
    let layout = workspace.layout();
    let (Some(PanelPlace::Node(tool)), Some(PanelPlace::Node(doc))) = (layout.place(&PanelId::Toolbar), layout.place(&PanelId::Document)) else {
        return workspace.hidden().iter().any(|(panel, location)| {
            *panel == PanelId::Toolbar && location.anchor == Some(PanelId::Document) && location.placement == DockPlacement::Split(DockSide::Top)
        });
    };
    let Some((&false, parent)) = tool.split_last() else { return false };
    doc.strip_prefix(parent).and_then(|tail| tail.first()) == Some(&true)
        && matches!(layout.root.as_ref().and_then(|root| node_at(root, parent)), Some(Node::Split { axis: Axis::Y, .. }))
}

pub(crate) fn top_editing_layout(app: &PdfCraftApp) -> bool {
    app.desktop_toolbar_layout && !app.hidden_interface().toolbar && toolbar_above_document(&app.dock)
}

/// Add registered panels introduced since this layout was saved, preserving the reader's arrangement.
pub(crate) fn restore(workspace: &mut Workspace<PanelId>, rail: DockSide) {
    workspace.reconcile(|_| true, permissions, &default_workspace(rail));
    // Earlier layouts used the theme's icon width. Only migrate a rail without an explicit width.
    let anchor = dock_columns(workspace, rail_edge(rail))
        .iter()
        .find_map(|column| column.panels().find(|p| SIDE.contains(p)).copied().map(|panel| (panel, column.iconic_width)));
    if let Some((panel, None)) = anchor {
        let _ = workspace.apply(Action::resize_iconic(panel, Some(NAVIGATION_RAIL_WIDTH)), false, permissions);
    }
}

/// The floating quick toolbar sits in the left margin of the page area, as production's does. The page area starts where
/// the Tools pane ends, so the toolbar moves by the pane's width when the pane closes and opens, and stays clear of the
/// page text. A toolbar the user has dragged elsewhere (not in the strip the pane's edge defines) stays where it is.
fn keep_toolbar_in_the_margin(app: &mut PdfCraftApp) {
    let open = app.dock.layout().contains(&PanelId::Tools);
    if open == app.toolbar_tools_open {
        return;
    }
    app.toolbar_tools_open = open;
    let Some(rect) = toolbar_rect(&app.dock) else { return };
    let x = rect.min.x;
    let target = if open {
        (x < app.default_tools_width).then_some(x + app.default_tools_width)
    } else {
        (x >= app.default_tools_width).then_some((x - app.default_tools_width).max(0.0))
    };
    if let Some(x) = target.filter(|x| x.is_finite()) {
        move_toolbar(app, rect.translate(egui::vec2(x - rect.min.x, 0.0)));
    }
}

/// Puts the floating toolbar `TOOLBAR_INSET` past the page area's left edge as the dock placed it this pass, once the
/// dock is reset. `default_workspace` places it by the Tools pane's width alone, and the rail on the start side moves the
/// pane, and the page area's edge, one rail width further (#9386). `columns` are where the pass placed the dock's
/// columns, and `area` the dock's rect, `None` on a pass the dock reported nothing. A right-to-left language mirrors the
/// dock (`rtl`), which puts the start edge on the right: the toolbar then stays where `default_workspace` put it, as
/// `keep_toolbar_in_the_margin` and `fit_tools_to_window` also assume left to right. Returns whether the toolbar moved.
fn place_toolbar_by_the_page(app: &mut PdfCraftApp, columns: &[(PanelId, egui::Rect)], area: Option<egui::Rect>, rtl: bool) -> bool {
    let Some(area) = area else { return false };
    app.place_toolbar = false;
    let Some(rect) = toolbar_rect(&app.dock).filter(|_| !rtl) else { return false };
    let edge = columns
        .iter()
        .filter(|(panel, _)| edge_of(&app.dock, *panel) == Some(DockEdge::Start))
        .map(|(_, column)| column.right())
        .fold(area.left(), f32::max);
    let shift = edge + TOOLBAR_INSET - rect.left();
    if shift.abs() < 0.5 || !shift.is_finite() {
        return false;
    }
    move_toolbar(app, rect.translate(egui::vec2(shift, 0.0)));
    true
}

/// Drops a reset's pending toolbar placement once the user's dock gestures or an automation dock method moved the
/// toolbar from `before`, its rect when they began: a toolbar put somewhere while the placement waits (for the window
/// controls to come back, say) stays where it was put.
fn keep_a_placed_toolbar(app: &mut PdfCraftApp, before: Option<egui::Rect>) {
    if app.place_toolbar && toolbar_rect(&app.dock) != before {
        app.place_toolbar = false;
    }
}

/// The floating toolbar's window rect, `None` when the toolbar is docked or closed.
fn toolbar_rect(workspace: &Workspace<PanelId>) -> Option<egui::Rect> {
    workspace.layout().floating.iter().find(|window| window.contains(&PanelId::Toolbar)).map(|window| window.rect)
}

/// Moves the floating toolbar's window to `rect`. A refused move (a locked layout) leaves it where it is.
fn move_toolbar(app: &mut PdfCraftApp, rect: egui::Rect) {
    drop(Arc::make_mut(&mut app.dock).apply(Action::move_floating(PanelId::Toolbar, rect), false, permissions));
}

/// Older workspaces stored a width in points. Fit it to whole toolbar cells, including the one-cell minimum.
fn restore_toolbar_steps(app: &mut PdfCraftApp, ui: &Ui) {
    let layout = app.dock.layout();
    let Some(place) = layout.place(&PanelId::Toolbar) else { return };
    let Some(column) = layout.column(&place).filter(|column| column.steps.is_none()) else { return };
    let width = match place {
        PanelPlace::Floating { window, .. } => layout.floating.get(window).map(|window| window.rect.width()),
        _ => column.width,
    };
    let grid = DockGrid::rail(crate::hotbar::rail_cells(app)).resolved(&DockSizes::of_scope(ui));
    let steps = grid.steps_within(width.unwrap_or_default());
    drop(Arc::make_mut(&mut app.dock).apply(Action::set_column_steps(PanelId::Toolbar, steps), false, permissions));
}

/// Home fits the localized tool list. An open document also needs room for the editing controls
/// that share this dock, so switching tools keeps both the controls and the page in place.
fn fit_tools_to_window(app: &mut PdfCraftApp, ui: &Ui) {
    let list_width = super::tools::all_tools_width(ui, app.all_tools_expanded);
    let width = if app.active.is_some() { list_width.max(TOOLS_WIDTH) } else { list_width };
    let previous = app.default_tools_width;
    if (width - previous).abs() < 1.0 {
        return;
    }
    let Some(edge) = edge_of(&app.dock, PanelId::Tools) else { return };
    let column_width = dock_columns(&app.dock, edge).iter().find(|col| col.panels().any(|p| *p == PanelId::Tools)).and_then(|col| col.width);
    if column_width.is_some_and(|current| (current - width).abs() < 1.0) {
        app.default_tools_width = width;
        return;
    }
    if column_width.is_some_and(|current| (current - previous).abs() >= 1.0) {
        return;
    }
    if Arc::make_mut(&mut app.dock).apply(Action::resize_column(PanelId::Tools, width), false, permissions).is_ok() {
        app.default_tools_width = width;
        if app.toolbar_tools_open
            && let Some(rect) = toolbar_rect(&app.dock)
            && (rect.left() - previous - TOOLBAR_INSET).abs() <= 1.0
        {
            move_toolbar(app, rect.translate(egui::vec2(width - previous, 0.0)));
        }
    }
}

/// The window edge whose dock holds `panel`, `None` when it is closed or floating.
fn edge_of(workspace: &Workspace<PanelId>, panel: PanelId) -> Option<DockEdge> {
    let mut pending: Vec<(&Node<PanelId>, usize)> = workspace.layout().root.iter().map(|node| (node, 0)).collect();
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        match node {
            Node::Split { first, second, .. } => {
                pending.push((&**first, depth + 1));
                pending.push((&**second, depth + 1));
            }
            Node::Dock { side, columns, .. } if columns.iter().any(|column| column.panels().any(|p| *p == panel)) => {
                return Some(*side);
            }
            _ => {}
        }
    }
    None
}

/// The columns of the dock at `edge`, from the window edge inward; empty when there is no such dock.
fn dock_columns(workspace: &Workspace<PanelId>, edge: DockEdge) -> &[Column<PanelId>] {
    let mut pending: Vec<(&Node<PanelId>, usize)> = workspace.layout().root.iter().map(|node| (node, 0)).collect();
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        match node {
            Node::Split { first, second, .. } => {
                pending.push((&**first, depth + 1));
                pending.push((&**second, depth + 1));
            }
            Node::Dock { side, columns, .. } if *side == edge => return columns,
            _ => {}
        }
    }
    &[]
}

/// Where a column moved to the `edge` dock goes: a dock holding columns takes it as a new column of its own (a new
/// dock is refused there), inward of the rail as in the default arrangement, else at the window edge.
fn edge_target(workspace: &Workspace<PanelId>, edge: DockEdge) -> Target<PanelId> {
    let columns = dock_columns(workspace, edge);
    if columns.iter().any(|column| column.panels().any(|p| *p == PanelId::Toolbar)) {
        return Target::at(PanelId::Toolbar, DockPlacement::column(true));
    }
    match columns.first().and_then(|column| column.panels().next()) {
        Some(outer) => Target::at(*outer, DockPlacement::column(false)),
        None => Target::new_dock(edge),
    }
}

fn edge_name(edge: Option<DockEdge>) -> &'static str {
    if edge == Some(DockEdge::End) { "right" } else { "left" }
}

/// The side panel that is open, if any: the front tab of the side panels' expanded column. Collapsed to its icons,
/// the column shows none.
fn open_side(workspace: &Workspace<PanelId>) -> Option<PanelId> {
    SIDE.iter().copied().find(|panel| workspace.layout().panel_state(panel) == PanelState::Front)
}

/// The label of a side panel, which its icon in the collapsed column and its tab share: production's rail button name.
fn side_label(panel: RightPanel) -> String {
    let title = match panel {
        RightPanel::Comments => "Comments",
        RightPanel::Bookmarks => "Bookmarks",
        RightPanel::Pages => "Page thumbnails",
        RightPanel::Fields => "Form fields",
        RightPanel::Layers => "Layers",
        RightPanel::Attachments => "Attachments",
        RightPanel::Signatures => "Signatures",
        RightPanel::Accessibility => "Accessibility Checker",
        RightPanel::Tags => "Tags",
        RightPanel::Search => "Search",
        RightPanel::Compare => "Compare",
        #[cfg(not(target_arch = "wasm32"))]
        RightPanel::ReadingChat => "Reading assistant",
    };
    crate::i18n::t(title).to_owned()
}

/// The icon of a side panel's cell in its collapsed column, production's rail icon.
fn side_icon(panel: RightPanel) -> &'static str {
    match panel {
        RightPanel::Comments => "message-square-text",
        RightPanel::Bookmarks => "bookmark",
        RightPanel::Pages => "files",
        RightPanel::Fields => "text-cursor-input",
        RightPanel::Layers => "layers",
        RightPanel::Attachments => "paperclip",
        RightPanel::Signatures => "signature",
        RightPanel::Accessibility => "accessibility",
        RightPanel::Tags => "tag",
        RightPanel::Search => "search",
        RightPanel::Compare => "git-compare",
        #[cfg(not(target_arch = "wasm32"))]
        RightPanel::ReadingChat => "sparkles",
    }
}

/// What the dock reads of the panels: the app state their specs show, read from the app before each pass
/// ([`DockSpecs::of`]) and written to the app's [`Tracked`] only when it changed, so an idle pass reads no spec.
#[derive(Clone, Debug, Default, PartialEq, PlainData)]
pub(crate) struct DockSpecs {
    /// The side panels' labels, in [`SIDE`]'s order.
    side_labels: Vec<String>,
    /// The layer entries presented by the document's default configuration.
    listed_layers: Option<usize>,
    /// The Comments panel's comment count, with a document open.
    comments: Option<usize>,
    /// Document totals shown alongside their inspector titles.
    pages: Option<usize>,
    attachments: Option<usize>,
    signed: Option<usize>,
    /// The Tools panel's heading: the tool's name, All tools or Calculation order.
    tools_title: String,
    /// Whether the Tools panel shows its footer bar.
    tools_footer: bool,
    /// The toolbar's title.
    toolbar_title: String,
    /// The number of cells of the toolbar's rail.
    toolbar_cells: usize,
    /// Maximum body height for a toolbar docked across the page. The dock adds its strip allowance.
    toolbar_body_height: Option<f32>,
    /// The page area's title.
    document_title: String,
}

impl DockSpecs {
    /// The specs' inputs as `app` stands.
    fn of(app: &PdfCraftApp) -> Self {
        let doc = app.active_ids().and_then(|(_, id)| app.session.get(id));
        let info = doc.map(|doc| &doc.info);
        let calc_order = app.left == LeftPanel::CalculationOrder;
        let tools_title = if calc_order {
            crate::i18n::t("Calculation order")
        } else {
            // The panel is headed by what it shows: the tool's name, or All tools (production's heading).
            match app.left {
                LeftPanel::Navigation(nav) => crate::i18n::t(nav.title()),
                LeftPanel::Tool(id) => super::catalog::group(id).map_or_else(|| crate::i18n::t("All tools"), |g| crate::i18n::t(g.label)),
                _ => crate::i18n::t("All tools"),
            }
        };
        DockSpecs {
            side_labels: SIDE.iter().copied().filter_map(PanelId::side).map(side_label).collect(),
            listed_layers: info.map(|info| info.layer_order.iter().filter(|row| matches!(row.item, pdfcraft_render::LayerItem::Layer(_))).count()),
            comments: info.map(crate::comments_panel::count),
            pages: info.map(|info| info.pages.len()),
            attachments: info.map(|info| info.attachments.len()),
            signed: doc.map(|doc| doc.signatures.iter().filter(|signature| signature.signed).count()),
            tools_title: tools_title.to_owned(),
            tools_footer: !calc_order && super::tools::has_footer(app),
            toolbar_title: tl!("Toolbar").to_string(),
            toolbar_cells: crate::hotbar::rail_cells(app),
            toolbar_body_height: None,
            document_title: crate::i18n::t("Document").to_owned(),
        }
    }
}

impl PanelSpecs<PanelId> for DockSpecs {
    fn spec(&self, panel: &PanelId) -> PanelSpec {
        match panel {
            PanelId::Toolbar => {
                let spec = crate::hotbar::panel_spec(&self.toolbar_title, self.toolbar_cells);
                match self.toolbar_body_height {
                    Some(height) => spec.limits(SizeLimits::at_most(egui::vec2(SizeLimits::BOUND, height))),
                    None => spec,
                }
            }
            PanelId::Document => PanelSpec::new(self.document_title.clone()).canvas(),
            PanelId::Tools => {
                let spec =
                    PanelSpec::new(self.tools_title.clone()).command(CommandRef::with_params(crate::menus::PANEL, json!({ "panel": panel.name() })));
                if self.tools_footer { spec.footer() } else { spec }
            }
            side => {
                let label = SIDE.iter().position(|p| p == side).and_then(|i| self.side_labels.get(i)).cloned().unwrap_or_default();
                let icon = side.side().map_or("", side_icon);
                let mut spec = PanelSpec::new(label).icon(IconSpec::svg(IconId::new(icon))).command(crate::menus::panel_command(panel.name()));
                let count = match side {
                    PanelId::Comments => self.comments,
                    PanelId::Layers => self.listed_layers,
                    PanelId::Pages => self.pages,
                    PanelId::Attachments => self.attachments,
                    PanelId::Signatures => self.signed,
                    _ => None,
                };
                #[cfg(not(target_arch = "wasm32"))]
                if *side == PanelId::ReadingChat {
                    spec = spec.footer();
                }
                if let Some(count) = count {
                    spec = spec.count(count);
                }
                spec
            }
        }
    }

    fn permissions(&self, panel: &PanelId) -> Permissions {
        permissions(panel)
    }
}

/// Reads the specs' inputs from the app, moving the specs' revision only when one changed.
fn refresh_specs(app: &mut PdfCraftApp, ui: &Ui) {
    let mut specs = DockSpecs::of(app);
    let layout = app.dock.layout();
    if !top_editing_layout(app)
        && let Some(PanelPlace::Node(path)) = layout.place(&PanelId::Toolbar)
        && let Some((_, parent)) = path.split_last()
        && let Some(Node::Split { axis: Axis::Y, .. }) = layout.root.as_ref().and_then(|root| node_at(root, parent))
    {
        // A top/bottom edge drop starts with a quarter of the page. Cap that frame at the
        // height of the wrapped tools, footer and grip, including for already saved layouts.
        let sizes = DockSizes::of_scope(ui);
        let width = app.hotbar.layout_width.unwrap_or(ui.available_width()).max(1.0);
        let measured = crate::hotbar::measure_rail(app, ui, width);
        specs.toolbar_body_height = Some((measured + sizes.grip - sizes.strip).max(0.0));
    }
    if *app.dock_specs != specs {
        *app.dock_specs = specs;
    }
}

/// Whether the current document shows editing tools in the workspace header.
pub(crate) fn header_toolbar(app: &PdfCraftApp) -> bool {
    top_editing_layout(app) && toolbar_visible(app) && app.dock.layout().contains(&PanelId::Toolbar)
}

/// The floating quick tools need room beside the paper in their document pane.
pub(crate) fn toolbar_over_page(app: &PdfCraftApp, pane: egui::Rect) -> bool {
    toolbar_visible(app) && toolbar_rect(&app.dock).is_some_and(|toolbar| toolbar.intersects(pane))
}

fn toolbar_visible(app: &PdfCraftApp) -> bool {
    app.active_ids().is_some_and(|(i, _)| !app.views[i].organize) && !app.hotbar_hidden() && !(app.mode == Mode::AllTools && app.all_tools_full)
}

/// The tool's properties stay at the edge of the page when the toolbar is in the window header.
fn document_with_tools(app: &mut PdfCraftApp, ui: &mut Ui, rect: egui::Rect) {
    if !crate::hotbar::has_tool_options(app) {
        document_view(app, ui, rect);
        return;
    }
    let env = Env::of(ui);
    let tokens = &env.tokens;
    let inset = tokens.space.gap.tight;
    let width = (tokens.size.rail.button + 2.0 * inset).min(rect.width() * 0.5);
    let (narrowed, options) = rect.split_left_right_at_x(rect.right() - width);
    let collapsed = app.hotbar.options_collapsed;
    let page = if collapsed { rect } else { narrowed };
    in_room(ui, page, |ui| document_view(app, ui, page));
    let (toggle, controls) = options.split_top_bottom_at_y(options.top() + width.min(options.height()));
    let chrome = craft::ui::style::rgba_color(tokens.color.surface.chrome);
    ui.painter().rect_filled(if collapsed { toggle } else { options }, 0.0, chrome);
    let (icon, label) =
        if collapsed { ("chevron_left", tl!("Show annotation settings")) } else { ("chevron_right", tl!("Hide annotation settings")) };
    if IconButton::new(IconId::new(icon)).label(label).expanded(!collapsed).show_at(ui, toggle.shrink(inset)).clicked() {
        app.hotbar.options_collapsed = !collapsed;
    }
    if !collapsed {
        in_room(ui, controls, |ui| {
            egui::ScrollArea::vertical().id_salt("page-tool-properties").auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(inset);
                crate::hotbar::show_tool_options(app, ui);
            });
        });
    }
}

/// The dock's panels over the app in one pass.
struct Panels<'a> {
    app: &'a mut PdfCraftApp,
    page_tools: bool,
}

impl DockPanels<PanelId> for Panels<'_> {
    fn footer(&mut self, panel: &PanelId, ui: &mut Ui, _cx: &mut BodyCx<'_>) {
        match panel {
            PanelId::Tools => super::tools::footer(self.app, ui),
            #[cfg(not(target_arch = "wasm32"))]
            PanelId::ReadingChat => crate::reading_chat::composer(self.app, ui),
            _ => {}
        }
    }

    fn rail_footer(&mut self, _: &PanelId, ui: &mut Ui, _: &mut BodyCx<'_>) {
        crate::chrome::view_rail::show(self.app, ui);
    }

    fn body(&mut self, panel: &PanelId, ui: &mut Ui, cx: &mut BodyCx<'_>) {
        match panel {
            PanelId::Tools => crate::panels::left_panel(self.app, ui, cx),
            // The rail and the page area are their groups' `group_view`.
            PanelId::Toolbar | PanelId::Document => {}
            side => {
                if let Some(side) = side.side() {
                    super::right::panel_body(self.app, ui, cx, side);
                }
            }
        }
    }

    fn group_view(&mut self, panels: &[PanelId], _active: usize, ui: &mut Ui, at: GroupAt, _cx: &mut BodyCx<'_>) -> Option<f32> {
        match at {
            GroupAt::Measure(width) if panels.contains(&PanelId::Toolbar) => Some(crate::hotbar::measure_rail(self.app, ui, width)),
            GroupAt::Show(rect) if panels.contains(&PanelId::Toolbar) => {
                if self.app.hotbar.layout_width != Some(rect.width()) {
                    self.app.hotbar.layout_width = Some(rect.width());
                    ui.ctx().request_repaint();
                }
                crate::hotbar::show_rail(self.app, ui);
                Some(rect.height())
            }
            GroupAt::Show(rect) if panels.contains(&PanelId::Document) => {
                if self.page_tools {
                    document_with_tools(self.app, ui, rect);
                } else {
                    document_view(self.app, ui, rect);
                }
                Some(rect.height())
            }
            _ => None,
        }
    }

    fn group_header(&mut self, panels: &[PanelId], active: usize, ui: &mut Ui, _cx: &mut BodyCx<'_>) {
        let Some(panel) = panels.get(active) else { return };
        match panel {
            // PLAN: assumed `calc_order_ui::header(ui)` (pdf-forms-w12).
            PanelId::Tools => {
                if self.app.left == LeftPanel::CalculationOrder {
                    crate::calc_order_ui::header(ui);
                } else if crate::organize_panel::showing(self.app) {
                    IconButton::command(IconSpec::svg(IconId::new("chevron_left")), CommandRef::new("tools.all"))
                        .label(crate::commands::control_label("tools.all"))
                        .show(ui);
                } else if (self.app.left == LeftPanel::Tool("edit") && self.app.mode != Mode::Edit)
                    || (self.app.mode == Mode::AllTools && matches!(self.app.left, LeftPanel::Tool(_)))
                {
                    // A tool opened from All tools returns to its list; workspace tabs keep their own panels.
                    IconButton::command(IconSpec::svg(IconId::new("chevron_left")), CommandRef::new("tools.all")).show(ui);
                } else if self.app.left == LeftPanel::AllTools {
                    IconButton::command(IconSpec::svg(IconId::new("maximize_2")), CommandRef::new("tools.expand"))
                        .label(crate::commands::control_label("tools.expand"))
                        .show(ui);
                }
                if self.app.left == LeftPanel::Tool("edit") && !crate::organize_panel::showing(self.app) {
                    IconButton::command(IconId::new("settings"), "app.preferences").show(ui);
                }
            }
            PanelId::Bookmarks => super::bookmarks::header(self.app, ui),
            PanelId::Comments => self.comments_header(ui),
            _ => {}
        }
    }

    fn panel_rows(&mut self, panel: &PanelId) -> Vec<PanelRow> {
        match panel {
            PanelId::Pages => super::pages::tools_menu(&*self.app),
            PanelId::Layers => super::layers::menu_rows(&*self.app),
            PanelId::Bookmarks => super::bookmarks::options_menu(&*self.app),
            _ => Vec::new(),
        }
    }
}

impl Panels<'_> {
    fn comments_header(&mut self, ui: &mut Ui) {
        let Some((index, id)) = self.app.active_ids() else { return };
        let enabled: Vec<&str> = ["comment.hide_all", "comment.summarize", "comment.export", "comment.import", "comment.flatten"]
            .into_iter()
            .filter(|id| pdfcraft_engine::commands::command(id).is_some_and(|spec| self.app.command_enabled(spec)))
            .collect();
        let command = {
            let Some(doc) = self.app.session.get(id) else { return };
            crate::comments_panel::header(ui, doc, &mut self.app.views[index], &self.app.comment_prefs, |id| enabled.contains(&id))
        };
        if let Some(command) = command {
            self.app.run_command(&ui.ctx().clone(), command);
        }
    }
}

/// The document panel's view in `rect`: the active document alone on black in full screen, the OCR Verify screen
/// (its four panes under the window's tabs, menus and toolbar, which stay, #6485), the expanded All tools view, or
/// the page area.
fn document_view(app: &mut PdfCraftApp, ui: &mut Ui, rect: egui::Rect) {
    app.settle_document_view();
    if app.full_screen_document() {
        ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
        if let Some(i) = app.active {
            match crate::compare_ui::side_by_side(app, i) {
                Some((old, new)) => crate::compare_ui::compare_area(app, old, new, ui),
                None => crate::canvas::document_area(app, i, ui),
            }
        }
    } else if app.ocr_verify.open {
        crate::ocr_verify::show(app, ui);
    } else if app.mode == Mode::AllTools && app.all_tools_full && !app.hidden_interface().window_ui {
        crate::all_tools_ui::show(app, ui);
    } else {
        crate::panes::page_area(app, ui);
    }
}

/// A visible panel in the navigation rail anchors the fixed view controls. If all panels have
/// moved away or are hidden, the shell keeps the controls available on its own rail.
pub(crate) fn rail_anchor(app: &PdfCraftApp) -> Option<PanelId> {
    if app.active.is_none() || app.full_screen_document() || app.hidden_interface().window_ui || (app.mode == Mode::AllTools && app.all_tools_full) {
        return None;
    }
    let open = open_side(&app.dock);
    let checked = app.active_ids().is_some_and(|(_, id)| app.a11y.report.as_ref().is_some_and(|(d, _)| *d == id));
    dock_columns(&app.dock, rail_edge(app.rail_side)).iter().flat_map(|column| column.panels()).copied().find(|panel| {
        SIDE.contains(panel)
            && match panel {
                PanelId::Accessibility => checked || open == Some(*panel),
                PanelId::Search | PanelId::Compare => open == Some(*panel),
                _ => true,
            }
    })
}

/// Draws the dock. Call after the top bars and before the central panel.
///
/// The area gets the app's workspace `Arc` and reports every change of the pass; they are applied to `app.dock` here,
/// the area's own actions first, then the ones the bodies requested. A pass applies only what it reported.
pub fn dock(app: &mut PdfCraftApp, ui: &mut Ui) {
    let active = app.active.is_some();
    let read = app.mode == Mode::Read;
    // The expanded All tools view covers the panels but keeps the rail.
    let expanded = app.mode == Mode::AllTools && app.all_tools_full;
    // Full screen shows the document alone, and a document can hide the toolbars, the menu and the panels around it
    // in its tab (ISO 32000-2 Table 147); the tab strip stays, and F8 brings the rest back (`viewer_prefs`).
    let bare = app.full_screen_document() || app.hidden_interface().window_ui;
    let toolbar = toolbar_visible(app);
    let page_toolbar = top_editing_layout(app);
    let anchor = if page_toolbar { None } else { rail_anchor(app) };
    keep_toolbar_in_the_margin(app);
    fit_tools_to_window(app, ui);
    if toolbar {
        restore_toolbar_steps(app, ui);
    }
    refresh_specs(app, ui);
    let workspace = Arc::clone(&app.dock);
    // The rail lists the Accessibility Checker once the document has a report, and Search and Compare only while
    // they show; their commands open them.
    let open = open_side(&workspace);
    let checked = app.active_ids().is_some_and(|(_, id)| app.a11y.report.as_ref().is_some_and(|(d, _)| *d == id));
    let listed = |panel: &PanelId| match panel {
        PanelId::Accessibility => checked || open == Some(*panel),
        PanelId::Search | PanelId::Compare => open == Some(*panel),
        _ => true,
    };
    let inset = app.notice_inset;
    // The specs leave the app while its panels borrow it, and come back with their revision.
    // Home and Combine have no side panel and no toolbar, and Read mode hides the tools and the quick toolbar, not the
    // navigation panels. A document that hides the window controls keeps the quick toolbar on its pages; full screen
    // hides it (`hotbar_hidden`), and so does the expanded All tools view, which takes the pages' place.
    let shown = |panel: &PanelId| match panel {
        PanelId::Document => true,
        PanelId::Toolbar => toolbar && !page_toolbar,
        _ if bare => false,
        PanelId::Tools => (!read || matches!(app.left, LeftPanel::Navigation(_))) && !expanded,
        _ => active && !expanded && listed(panel) && (!page_toolbar || workspace.layout().panel_state(panel) == PanelState::Front),
    };
    // A reset places the toolbar by the page's edge on a pass that shows the toolbar and the Tools pane: a document that
    // hides the window controls hides the pane and the rail, and the toolbar would be placed over the pane once F8
    // brings them back.
    let place = app.place_toolbar && toolbar && shown(&PanelId::Tools);
    // The panels shown, as the set the dock keeps; its revision moves only when the set changes.
    let keep: BTreeSet<PanelKey> =
        [PanelId::Tools, PanelId::Toolbar, PanelId::Document].iter().chain(SIDE.iter()).filter(|panel| shown(panel)).map(PanelKey::of).collect();
    if *app.dock_shown != keep {
        *app.dock_shown = keep;
    }
    let shown = std::mem::take(&mut app.dock_shown);
    let specs = std::mem::take(&mut app.dock_specs);
    let page_tools = toolbar && page_toolbar && workspace.layout().contains(&PanelId::Toolbar);
    let mut panels = Panels { app: &mut *app, page_tools };
    // The side panels' icons are production's rail: they stay beside the expanded column, a click on one opens its
    // panel docked, and a click on the open panel's icon closes it.
    let config = DockConfig::default()
        .native_windows(false)
        .iconic_mode(if page_toolbar { IconicMode::Flyouts } else { IconicMode::Rail })
        .titled_headers(true)
        .tab_close_buttons(true)
        .floating_grip(true)
        .floating_rounded_body(true);
    let area = DockArea::new(tl!("Dock"), Bind::given(workspace), &specs, &mut panels, config).hide(HidePanels::Except(&shown)).top_inset(inset);
    let output = match anchor {
        Some(panel) => area.rail_footer(panel).show(ui),
        None => area.show(ui),
    };
    app.dock_specs = specs;
    app.dock_shown = shown;
    // The rail shows only beside a document, so a reset waits for a pass that shows the toolbar.
    let rtl = Env::of(ui).direction.is_rtl();
    if place && place_toolbar_by_the_page(app, &output.columns, output.float_space.as_ref().map(|space| space.area), rtl) {
        ui.ctx().request_repaint();
    }
    let before = right_of(&app.dock);
    let toolbar_before = toolbar_rect(&app.dock);
    let actions: Vec<_> = output.actions.into_iter().chain(output.requested).filter_map(keep_rail_icons).collect();
    if !actions.is_empty() {
        let dock = Arc::make_mut(&mut app.dock);
        for action in actions {
            // The area drops what the workspace refuses; one refused here is stale, not the user's mistake.
            drop(dock.apply(action, false, permissions));
        }
    }
    keep_a_placed_toolbar(app, toolbar_before);
    let after = right_of(&app.dock);
    if after != before {
        app.right_panel_chosen(before, after);
    }
    if let Some(panel) = open_side(&app.dock).and_then(PanelId::side) {
        app.last_right = panel;
    }
}

/// A side panel's close collapses the rail to its icons instead of taking panels out of the layout, which would drop
/// their rail icons and leave no way back to them; Close Others in the rail's group closes nothing.
fn keep_rail_icons(action: Action<PanelId>) -> Option<Action<PanelId>> {
    match action {
        Action::Close { panel, .. } | Action::CloseGroup { panel, .. } if SIDE.contains(&panel) => Some(Action::set_iconic(panel, true)),
        Action::CloseOthers { panel, .. } if SIDE.contains(&panel) => None,
        action => Some(action),
    }
}

/// What `ui.panel` and `ui.state` report.
pub fn state(app: &PdfCraftApp) -> Value {
    let side = open_side(&app.dock);
    json!({
        "tools_side": edge_name(tools_edge(&app.dock)),
        "tools_open": app.dock.layout().contains(&PanelId::Tools),
        "rail_side": edge_name(Some(rail_edge(app.rail_side))),
        "rail_controls": if app.rail_controls_top { "top" } else { "rail" },
        "side_open": side.is_some(),
        "side_panel": side.and_then(PanelId::side).map(|r| format!("{r:?}")),
    })
}

/// The reply when the dock does not allow a change to a panel.
fn refused() -> String {
    crate::i18n::t("The dock does not allow that change to this panel").to_owned()
}

/// Opens or closes `panel` in the workspace, the one write path for panel visibility.
fn show_panel(app: &mut PdfCraftApp, panel: PanelId, visible: bool) -> Result<(), String> {
    set_shown(Arc::make_mut(&mut app.dock), panel, visible).map_err(|_| refused())
}

/// Shows or hides `panel` in `workspace`. A side panel stays in the layout as an icon of its column: showing it
/// expands the column with it in front, hiding it collapses the column to its icons. One closed from its tab comes
/// back to its recorded place first.
fn set_shown(workspace: &mut Workspace<PanelId>, panel: PanelId, visible: bool) -> Result<(), DockError> {
    let fallback = (panel != PanelId::Toolbar && workspace.layout().contains(&PanelId::Toolbar)).then_some(PanelId::Toolbar);
    if panel == PanelId::Toolbar && toolbar_above_document(workspace) {
        workspace.set_visible(panel, visible, fallback, false, toolbar_restore_permissions)?;
        if visible && !toolbar_above_document(workspace) {
            // Restoring a frame from its surviving sibling can reverse the two halves of the split.
            dock_toolbar_on_top(workspace)?;
        }
        return Ok(());
    }
    if panel.side().is_none() {
        return workspace.set_visible(panel, visible, fallback, false, permissions);
    }
    if visible {
        workspace.set_visible(panel, true, fallback, false, permissions)?;
        return workspace.apply(Action::set_iconic(panel, false), false, permissions).map(drop);
    }
    if workspace.layout().panel_state(&panel) != PanelState::Front {
        return Ok(());
    }
    workspace.apply(Action::set_iconic(panel, true), false, permissions).map(drop)
}

/// The side panel `workspace` has open, `None` when every side panel is closed.
pub(crate) fn right_of(workspace: &Workspace<PanelId>) -> Option<RightPanel> {
    open_side(workspace).and_then(PanelId::side)
}

/// Opens or closes `panel`, telling the user when the dock refuses.
pub(crate) fn set_panel_visible(app: &mut PdfCraftApp, panel: PanelId, visible: bool) {
    if let Err(error) = show_panel(app, panel, visible) {
        app.notify(error);
    }
}

/// Whether the left panel `panel` is the one the tool panels show and the dock has them open.
pub(crate) fn panel_visible(app: &PdfCraftApp, panel: LeftPanel) -> bool {
    app.left == panel && app.dock.layout().contains(&PanelId::Tools)
}

/// Moves the column holding `panel` to the `edge` dock.
fn move_to_edge(app: &mut PdfCraftApp, panel: PanelId, edge: DockEdge) -> Result<(), String> {
    if !app.dock.layout().contains(&panel) {
        return Err(format!("open the {} panel first", panel.name()));
    }
    if edge_of(&app.dock, panel) == Some(edge) {
        return Ok(());
    }
    let to = if SIDE.contains(&panel) && edge_of(&app.dock, PanelId::Toolbar) == Some(edge) {
        Target::at(PanelId::Toolbar, DockPlacement::column(false))
    } else {
        edge_target(&app.dock, edge)
    };
    let action = if matches!(app.dock.layout().place(&panel), Some(PanelPlace::Node(_))) {
        Action::move_panel(panel, to)
    } else {
        Action::move_column(panel, to)
    };
    Arc::make_mut(&mut app.dock).apply(action, false, permissions).map(drop).map_err(|_| refused())
}

/// Puts the rail, and the side panels that share its edge, on `side`.
pub(crate) fn set_rail_side(app: &mut PdfCraftApp, side: DockSide) -> Result<(), String> {
    let edge = rail_edge(side);
    let toolbar = (!toolbar_above_document(&app.dock)).then_some(PanelId::Toolbar);
    for panel in toolbar.into_iter().chain(SIDE.iter().copied()) {
        if app.dock.layout().contains(&panel) {
            move_to_edge(app, panel, edge)?;
        }
    }
    app.rail_side = side;
    Ok(())
}

/// The edge the tools panel is docked at, or for a closed one the edge it opens at; `None` when it floats.
fn tools_edge(workspace: &Workspace<PanelId>) -> Option<DockEdge> {
    if workspace.layout().contains(&PanelId::Tools) {
        return edge_of(workspace, PanelId::Tools);
    }
    let mut opened = workspace.clone();
    set_shown(&mut opened, PanelId::Tools, true).ok()?;
    edge_of(&opened, PanelId::Tools)
}

/// Whether the tools panel is docked at the end edge, or a closed one opens there; `false` at the start edge.
pub(crate) fn tools_on_right(app: &PdfCraftApp) -> bool {
    tools_edge(&app.dock) == Some(DockEdge::End)
}

/// Docks the tools panel at the end (`on_right`) or the start edge. A closed panel stays closed and opens at that edge
/// (#9451): it is opened, moved and closed again, so the dock records the new place.
pub(crate) fn set_tools_on_right(app: &mut PdfCraftApp, on_right: bool) -> Result<(), String> {
    let edge = if on_right { DockEdge::End } else { DockEdge::Start };
    if app.dock.layout().contains(&PanelId::Tools) {
        return move_to_edge(app, PanelId::Tools, edge);
    }
    // A closed pane that floats has no edge and reads as the start edge: leave it alone unless the side changes.
    if tools_on_right(app) == on_right {
        return Ok(());
    }
    let move_closed = |workspace: &mut Workspace<PanelId>| -> Result<(), DockError> {
        set_shown(workspace, PanelId::Tools, true)?;
        let to = edge_target(workspace, edge);
        workspace.apply(Action::move_column(PanelId::Tools, to), false, permissions)?;
        set_shown(workspace, PanelId::Tools, false)
    };
    // Tried on a copy first, so a refused step leaves the dock as it was.
    move_closed(&mut (*app.dock).clone()).map_err(|_| refused())?;
    move_closed(Arc::make_mut(&mut app.dock)).map_err(|_| refused())
}

fn edge_param(value: &str, key: &str) -> Result<DockEdge, String> {
    match value {
        "left" => Ok(DockEdge::Start),
        "right" => Ok(DockEdge::End),
        _ => Err(format!("{key} must be left or right")),
    }
}

/// `ui.panel {panel, open?, edge?}`, `ui.panel {rail_side}`, `ui.panel {rail_controls: "rail" | "top"}` (the view
/// controls in the rail or in a bar above the document) and `ui.dock.reset` (`reset`).
///
/// A request is checked whole before anything changes. Panel sizes are not parameters: they are the dock's, set by
/// dragging a divider or by `ui.dock.apply`.
pub fn command(app: &mut PdfCraftApp, reset: bool, params: &Value) -> Result<Value, String> {
    if reset {
        let workspace = if app.desktop_toolbar_layout { desktop_workspace(app.rail_side) } else { default_workspace(app.rail_side) };
        Arc::make_mut(&mut app.dock).replace(workspace);
        app.place_toolbar = !app.desktop_toolbar_layout;
        return Ok(json!({ "side_panels": state(app) }));
    }
    if params.get("width").is_some_and(|width| !width.is_null()) {
        return Err("panel sizes are set by dragging a divider or by ui.dock.apply".into());
    }
    let rail = match params.get("rail_side") {
        None | Some(Value::Null) => None,
        Some(Value::String(side)) if side == "toggle" => {
            Some(if rail_edge(app.rail_side) == DockEdge::Start { DockSide::End } else { DockSide::Start })
        }
        Some(value) => {
            let edge = edge_param(value.as_str().unwrap_or_default(), "rail_side")?;
            Some(if edge == DockEdge::Start { DockSide::Start } else { DockSide::End })
        }
    };
    let controls = match params.get("rail_controls") {
        None | Some(Value::Null) => None,
        Some(Value::String(place)) if place == "top" || place == "rail" => Some(place == "top"),
        Some(_) => return Err("rail_controls must be \"rail\" or \"top\"".into()),
    };
    let panel = match params.get("panel") {
        None | Some(Value::Null) if rail.is_some() || controls.is_some() => None,
        value => {
            let name = value.and_then(Value::as_str).ok_or("panel must be \"tools\", \"toolbar\", \"side\" or a side panel's name")?;
            Some(if name == "side" {
                PanelId::from(app.last_right)
            } else {
                PanelId::parse(name).ok_or("panel must be \"tools\", \"toolbar\", \"side\" or a side panel's name")?
            })
        }
    };
    let open = match params.get("open") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_bool().ok_or("open must be a boolean")?),
    };
    let edge = match params.get("edge") {
        None | Some(Value::Null) => None,
        Some(value) => Some(edge_param(value.as_str().unwrap_or_default(), "edge")?),
    };
    if let Some(panel) = panel {
        if let Some(open) = open {
            show_panel(app, panel, open)?;
        }
        if let Some(edge) = edge {
            move_to_edge(app, panel, edge)?;
        }
    }
    if let Some(side) = rail {
        set_rail_side(app, side)?;
    }
    if let Some(top) = controls {
        app.set_live_rail_controls_top(top);
    }
    Ok(json!({ "side_panels": state(app) }))
}

/// `ui.dock.apply {action}`: one dock action applied to the workspace under the panels' permissions.
#[cfg(not(target_arch = "wasm32"))]
pub fn dock_method(app: &mut PdfCraftApp, method: &str, params: &Value) -> Option<Result<Value, String>> {
    let toolbar_before = toolbar_rect(&app.dock);
    let result = dock_rpc::dock_method(Arc::make_mut(&mut app.dock), &*app.dock_specs, false, method, params);
    keep_a_placed_toolbar(app, toolbar_before);
    result
}

/// The framework's dock table is the desktop's (`craft::automation::dock`): the web answers no dock method.
#[cfg(target_arch = "wasm32")]
pub fn dock_method(_app: &mut PdfCraftApp, _method: &str, _params: &Value) -> Option<Result<Value, String>> {
    None
}

/// The dock's layout for `ui.inspect`.
#[cfg(not(target_arch = "wasm32"))]
pub fn dock_inspect(app: &PdfCraftApp) -> Value {
    dock_rpc::inspect(&app.dock)
}

/// The dock's layout for `ui.inspect`: the web has no dock table to read it with.
#[cfg(target_arch = "wasm32")]
pub fn dock_inspect(_app: &PdfCraftApp) -> Value {
    Value::Null
}

/// What [`migrate`] read from settings written before the dock.
pub(crate) struct Migrated {
    /// The arrangement the old layout stood for.
    pub workspace: Workspace<PanelId>,
    /// The side the old rail was on.
    pub rail_side: DockSide,
}

/// The old layout's facts, from either old format.
struct Old {
    tools_right: bool,
    rail: DockSide,
    tools_open: bool,
    tools_width: Option<f64>,
    side_open: bool,
    side_width: Option<f64>,
}

/// Where the old docking tree held a panel.
struct Found {
    /// The panel's group held only it: a tab group or stack of its own.
    alone: bool,
    /// The innermost split around the panel's own group.
    split: Option<Split>,
}

struct Split {
    horizontal: bool,
    /// The panel is in the split's second (right or bottom) child.
    second: bool,
    /// The split's fixed size, when it is the panel's side.
    size: Option<f64>,
}

/// The pixel size of `size` (`{"FixedFirst": w}` or `{"FixedSecond": w}`) when it fixes the side
/// the panel is on.
fn fixed_size(size: Option<&Value>, second: bool) -> Option<f64> {
    let key = if second { "FixedSecond" } else { "FixedFirst" };
    size?.get(key)?.as_f64()
}

fn group_ids(node: &Value) -> Option<Vec<&str>> {
    if let Some(tabs) = node.get("Tabs") {
        return Some(tabs.get("panels")?.as_array()?.iter().filter_map(Value::as_str).collect());
    }
    let entries = node.get("Stack")?.get("entries")?.as_array()?;
    Some(entries.iter().filter_map(|entry| entry.get("panel")?.as_str()).collect())
}

fn find(node: &Value, panel: &str, depth: usize) -> Option<Found> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(ids) = group_ids(node) {
        return ids.contains(&panel).then(|| Found { alone: ids.iter().all(|id| *id == panel), split: None });
    }
    let split = node.get("Split")?;
    for (key, second) in [("first", false), ("second", true)] {
        if let Some(mut found) = split.get(key).and_then(|child| find(child, panel, depth + 1)) {
            // A panel sharing its group was placed by its group, not by a split.
            if found.alone && found.split.is_none() {
                let horizontal = split.get("axis").and_then(Value::as_str) == Some("Horizontal");
                found.split = Some(Split { horizontal, second, size: fixed_size(split.get("size"), second) });
            }
            return Some(found);
        }
    }
    None
}

/// Whether `node`'s splits nest deeper than [`find`] walks.
fn too_deep(node: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    node.get("Split").is_some_and(|split| ["first", "second"].into_iter().any(|key| split.get(key).is_some_and(|child| too_deep(child, depth + 1))))
}

/// The old layout's saved place of a closed panel: whether it was on the right and its width.
fn hidden_place<'a>(old: &'a Value, panel: &str) -> Option<&'a Value> {
    old.get("hidden")?.as_array()?.iter().find_map(|entry| {
        let pair = entry.as_array()?;
        (pair.first()?.as_str()? == panel).then(|| pair.get(1)).flatten()
    })
}

fn floating_contains(old: &Value, panel: &str) -> bool {
    old.get("layout").and_then(|l| l.get("floating")).and_then(Value::as_array).is_some_and(|groups| {
        groups.iter().any(|group| group.get("panels").and_then(Value::as_array).is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(panel))))
    })
}

/// A panel of the old layout: on the right edge, open, and its width where the layout stated it
/// in points. A floating or tabbed panel counts as on the left, as the old Tools side reading did.
fn old_panel(old: &Value, panel: &str) -> (bool, bool, Option<f64>) {
    let root = old.get("layout").and_then(|l| l.get("root"));
    if let Some(found) = root.and_then(|root| find(root, panel, 0)) {
        return match found.split {
            Some(split) if split.horizontal => (split.second, true, split.size),
            _ => (false, true, None),
        };
    }
    if floating_contains(old, panel) {
        return (false, true, None);
    }
    let Some(place) = hidden_place(old, panel) else { return (false, false, None) };
    let right = place.get("placement").and_then(|p| p.get("Split")).and_then(Value::as_str) == Some("Right");
    let left = place.get("placement").and_then(|p| p.get("Split")).and_then(Value::as_str) == Some("Left");
    let size = if right || left { fixed_size(place.get("size"), right) } else { None };
    (right, false, size)
}

/// The `side_panels` value of version 1.
fn read_side_panels(value: &Value) -> Option<Old> {
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let width = |key: &str| value.get(key).and_then(Value::as_f64);
    Some(Old {
        tools_right: text("tools_side") == Some("right"),
        rail: if text("rail_side") == Some("left") { DockSide::Start } else { DockSide::End },
        tools_open: value.get("tools_open").and_then(Value::as_bool).unwrap_or(true),
        tools_width: width("tools_width"),
        side_open: true,
        side_width: width("side_width"),
    })
}

/// The old `docking` value (craft-ui's `Workspace`) as plain JSON. `None` when it has no document view, which the
/// old layout always held.
fn read_docking(saved: &Value) -> Option<Old> {
    let old = saved.get("docking")?;
    let root = old.get("layout")?.get("root")?;
    // A tree deeper than the walk reads is cut off whole, not read as one that lacks its panels.
    if too_deep(root, 0) {
        return None;
    }
    find(root, "canvas", 0)?;
    let (tools_right, tools_open, tools_width) = old_panel(old, "tools");
    let (_, side_open, side_width) = old_panel(old, "inspector");
    Some(Old {
        tools_right,
        rail: DockSide::End,
        tools_open: saved.get("docking_left_open").and_then(Value::as_bool).unwrap_or(tools_open),
        tools_width,
        side_open,
        side_width,
    })
}

/// The workspace `old` stands for, with its pixel widths when `widths`.
fn build(old: &Old, right: Option<RightPanel>, widths: bool) -> Option<Workspace<PanelId>> {
    let mut workspace = default_workspace(old.rail);
    let apply = |workspace: &mut Workspace<PanelId>, action| workspace.apply(action, false, permissions).ok();
    if old.tools_right {
        let to = edge_target(&workspace, DockEdge::End);
        let moved = workspace.apply(Action::move_column(PanelId::Tools, to), false, permissions);
        moved.ok()?;
    }
    let side = right.filter(|_| old.side_open).map(PanelId::from);
    if let Some(side) = side {
        set_shown(&mut workspace, side, true).ok()?;
    }
    if !old.tools_open {
        workspace.set_visible(PanelId::Tools, false, None, false, permissions).ok()?;
    }
    if widths {
        if let (true, Some(width)) = (old.tools_open, old.tools_width) {
            apply(&mut workspace, Action::resize_column(PanelId::Tools, width as f32))?;
        }
        if let (Some(side), Some(width)) = (side, old.side_width) {
            apply(&mut workspace, Action::resize_column(side, width as f32))?;
        }
    }
    Some(workspace)
}

/// Reads the layout of settings written before the dock: `side_panels`, else the older `docking`, with the side panel
/// that was open in `docking_right`. Nothing in it is an error: a malformed or unknown value gives `None`, and the
/// caller takes [`default_workspace`]. A width the dock refuses is dropped and the rest kept.
pub(crate) fn migrate(saved: &Value) -> Option<Migrated> {
    let old = match saved.get("side_panels") {
        Some(value) => read_side_panels(value)?,
        None => read_docking(saved)?,
    };
    let right = saved.get("docking_right").and_then(|v| serde_json::from_value::<Option<RightPanel>>(v.clone()).ok()).flatten();
    let workspace = build(&old, right, true).or_else(|| build(&old, right, false))?;
    Some(Migrated { workspace, rail_side: old.rail })
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    #[test]
    fn new_workspace_floats_the_toolbar() {
        for side in [DockSide::Start, DockSide::End] {
            let workspace = default_workspace(side);
            assert!(workspace.layout().validate().is_ok());
            assert_eq!(edge_of(&workspace, PanelId::Toolbar), None);
            assert!(workspace.layout().floating.iter().any(|window| window.contains(&PanelId::Toolbar)));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn desktop_migrates_the_old_toolbar_once_preserving_visibility_and_later_placements() {
        for visible in [false, true] {
            let mut app = PdfCraftApp::for_unit_tests();
            move_to_edge(&mut app, PanelId::Toolbar, DockEdge::End).unwrap();
            show_panel(&mut app, PanelId::Toolbar, visible).unwrap();
            show_panel(&mut app, PanelId::Bookmarks, true).unwrap();
            let old = app.settings_snapshot();
            app.desktop_toolbar_layout = true;
            app.apply_settings(&old);
            assert_eq!(open_side(&app.dock), Some(PanelId::Bookmarks));
            assert_eq!(app.dock.layout().contains(&PanelId::Toolbar), visible);
            assert!(top_editing_layout(&app));
            show_panel(&mut app, PanelId::Toolbar, false).unwrap();
            show_panel(&mut app, PanelId::Toolbar, true).unwrap();
            assert!(top_editing_layout(&app), "showing the toolbar restores it above the page");
            set_rail_side(&mut app, DockSide::Start).unwrap();
            assert!(top_editing_layout(&app), "moving the side panels leaves the editing tools above the page");
            move_to_edge(&mut app, PanelId::Toolbar, DockEdge::End).unwrap();
            let saved = app.settings_snapshot();
            app.apply_settings(&saved);
            assert_eq!(edge_of(&app.dock, PanelId::Toolbar), Some(DockEdge::End));
            command(&mut app, true, &json!({})).unwrap();
            assert!(top_editing_layout(&app), "resetting the desktop workspace restores the page toolbar");
        }
    }

    #[test]
    fn saved_navigation_rails_gain_room_for_decimal_zoom_and_keep_explicit_widths() {
        for side in [DockSide::Start, DockSide::End] {
            let mut workspace = default_workspace(side);
            let panel = PanelId::Comments;
            let width = |w: &Workspace<_>| dock_columns(w, rail_edge(side)).iter().find(|c| c.panels().any(|p| *p == panel)).unwrap().iconic_width;
            assert_eq!(width(&workspace), Some(NAVIGATION_RAIL_WIDTH));
            for saved in [None, Some(96.0)] {
                workspace.apply(Action::resize_iconic(panel, saved), false, permissions).unwrap();
                restore(&mut workspace, side);
                assert_eq!(width(&workspace), saved.or(Some(NAVIGATION_RAIL_WIDTH)));
            }
        }
    }

    fn tabs(panels: &[&str]) -> Value {
        json!({"Tabs": {"panels": panels, "active": 0}})
    }

    fn split(size: Value, first: Value, second: Value) -> Value {
        json!({"Split": {"axis": "Horizontal", "size": size, "first": first, "second": second}})
    }

    fn workspace(root: Value, floating: Value, hidden: Value) -> Value {
        json!({"docking": {"layout": {"root": root, "floating": floating}, "hidden": hidden}})
    }

    fn with_side(mut saved: Value, panel: &str) -> Value {
        saved["docking_right"] = json!(panel);
        saved
    }

    /// An old layout migrates to the panels' edges and open state, whatever the old widths were.
    #[test]
    fn an_old_saved_layout_migrates_to_the_dock_workspace() {
        let hidden_place = |side: &str, size: f64| json!({"floating": null, "anchor": "canvas", "placement": {"Split": side}, "size": {"FixedSecond": size}, "stack": null, "sibling": ["canvas"]});
        // (case, saved, Tools open, Tools edge, side panel open)
        let cases = [
            (
                "docked default",
                with_side(
                    workspace(
                        split(
                            json!({"FixedFirst": 300.0}),
                            tabs(&["tools"]),
                            split(json!({"FixedSecond": 400.0}), tabs(&["canvas"]), tabs(&["inspector"])),
                        ),
                        json!([]),
                        json!([]),
                    ),
                    "Bookmarks",
                ),
                true,
                DockEdge::Start,
                true,
            ),
            (
                "tools on the right",
                workspace(
                    split(
                        json!({"FixedSecond": 330.0}),
                        tabs(&["canvas"]),
                        split(json!({"FixedSecond": 290.0}), tabs(&["inspector"]), tabs(&["tools"])),
                    ),
                    json!([]),
                    json!([]),
                ),
                true,
                DockEdge::End,
                false,
            ),
            (
                "floated tools",
                workspace(
                    split(json!({"FixedSecond": 360.0}), tabs(&["canvas"]), tabs(&["inspector"])),
                    json!([{"panels": ["tools"], "active": 0, "rect": [10.0, 20.0, 300.0, 400.0]}]),
                    json!([]),
                ),
                true,
                DockEdge::Start,
                false,
            ),
            (
                "tools tabbed with the inspector",
                with_side(
                    workspace(split(json!({"FixedSecond": 350.0}), tabs(&["canvas"]), tabs(&["inspector", "tools"])), json!([]), json!([])),
                    "Pages",
                ),
                true,
                DockEdge::Start,
                true,
            ),
            (
                "hidden inspector and tools",
                with_side(
                    workspace(
                        tabs(&["canvas"]),
                        json!([]),
                        json!([["inspector", hidden_place("Right", 380.0)], ["tools", hidden_place("Right", 300.0)]]),
                    ),
                    "Bookmarks",
                ),
                false,
                DockEdge::End,
                false,
            ),
            (
                "version 1 value",
                with_side(
                    json!({"side_panels": {"version": 1, "tools_side": "right", "tools_open": true, "tools_width": 300.0, "side_width": 400.0}}),
                    "Pages",
                ),
                true,
                DockEdge::End,
                true,
            ),
        ];
        for (name, saved, tools_open, edge, side_open) in cases {
            let migrated = migrate(&saved).unwrap_or_else(|| panic!("{name}: not migrated"));
            assert_eq!(migrated.workspace.layout().contains(&PanelId::Tools), tools_open, "{name}: Tools open");
            if tools_open {
                assert_eq!(edge_of(&migrated.workspace, PanelId::Tools), Some(edge), "{name}: Tools edge");
            }
            assert_eq!(open_side(&migrated.workspace).is_some(), side_open, "{name}: side panel open");
            assert_eq!(migrated.rail_side, DockSide::End, "{name}: rail side");
        }
        let left = migrate(&json!({"side_panels": {"version": 1, "rail_side": "left"}})).expect("migrates");
        assert_eq!(left.rail_side, DockSide::Start);
    }

    #[test]
    fn malformed_values_give_the_default_workspace() {
        let default = default_workspace(DockSide::End);
        let take = |saved: &Value| migrate(saved).map_or_else(|| default.clone(), |m| m.workspace);
        for saved in [
            json!({"docking": "not a layout"}),
            json!({"docking": {"layout": [1, 2]}}),
            json!({"docking": {"layout": {"root": {"Split": {"axis": 3, "size": {"FixedFirst": "wide"}, "first": null}}}}}),
            json!({"side_panels": {"version": 2, "tools_side": "right"}}),
            json!({"side_panels": "right"}),
        ] {
            assert_eq!(take(&saved), default, "{saved}");
        }
        // Deep trees are cut off rather than walked.
        let mut deep = tabs(&["tools"]);
        for _ in 0..200 {
            deep = split(json!({"Ratio": 0.5}), tabs(&["canvas"]), deep);
        }
        assert_eq!(take(&workspace(deep, json!([]), json!([]))), default);
    }

    fn harness(setup: impl FnOnce(&mut PdfCraftApp) + 'static) -> Harness<'static, PdfCraftApp> {
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            {
                let mut app = PdfCraftApp::for_unit_tests();
                app.set_option(&egui::Context::default(), "language", "en").unwrap();
                setup(&mut app);
                app
            }
        });
        h.run_steps(6);
        h
    }

    fn toolbar_x(h: &Harness<'static, PdfCraftApp>) -> f32 {
        h.state().dock.layout().floating.iter().find(|window| window.contains(&PanelId::Toolbar)).map_or(f32::NAN, |window| window.rect.min.x)
    }

    /// Page controls and the assistant remain reachable when the reading canvas uses a top toolbar.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_top_toolbar_opens_and_closes_the_assistant_at_wide_and_narrow_widths() {
        use egui::accesskit::Role;
        use egui_kittest::kittest::NodeT as _;
        let mut h = harness(|app| {
            app.desktop_toolbar_layout = true;
            command(app, true, &json!({})).unwrap();
            let bytes = app.session.create_blank(300.0, 400.0, 2).unwrap();
            app.open_bytes(&egui::Context::default(), "blank.pdf", None, bytes.as_ref().clone()).unwrap();
            app.views[0].interface.hidden.menubar = true;
            app.set_left_open(false);
        });
        for width in [1180.0, 480.0] {
            h.set_size(egui::vec2(width, 800.0));
            h.run_steps(6);
            let canvas = h.get_by_role_and_label(Role::Canvas, "Pages").rect();
            let assistant = h.get_by_role_and_label(Role::Button, "Reading assistant");
            let button = assistant.rect();
            let zoom = h.get_by_role_and_label(Role::SpinButton, "Zoom").rect();
            let page = h.get_by_role_and_label(Role::TextInput, "Current page").rect();
            for control in [page, zoom, button] {
                assert!(
                    control.bottom() <= canvas.top() && control.left() >= 0.0 && control.right() <= width,
                    "{width}: {control:?}, page {canvas:?}"
                );
            }
            assert!(h.query_by_role_and_label(Role::Button, "Page thumbnails").is_none());
            assistant.click();
            h.run_steps(4);
            assert_eq!(state(h.state())["side_panel"], "ReadingChat");
            let open_button = h.get_by_role_and_label(Role::Button, "Reading assistant");
            let rect = open_button.rect();
            assert_eq!(open_button.accesskit_node().is_selected(), Some(true));
            assert!(
                !h.output().shapes.iter().any(|s| {
                    matches!(&s.shape, egui::Shape::Rect(r) if rect.expand(1.0).contains_rect(r.rect)
                    && r.rect.contains_rect(rect.shrink(rect.width() / 4.0)) && (r.fill.a() > 0 || !r.stroke.is_empty()))
                }),
                "opening the assistant should highlight only its glyph"
            );
            open_button.click();
            h.run_steps(4);
            assert_eq!(state(h.state())["side_open"], false);
        }
    }

    fn editing_toolbar() -> Harness<'static, PdfCraftApp> {
        harness(|app| {
            app.desktop_toolbar_layout = true;
            command(app, true, &json!({})).unwrap();
            let bytes = app.session.create_blank(300.0, 400.0, 1).unwrap();
            app.open_bytes(&egui::Context::default(), "blank.pdf", None, bytes.as_ref().clone()).unwrap();
            app.views[0].interface.hidden.menubar = true;
        })
    }

    #[test]
    fn toolbar_drawer_follows_the_interface_language_and_searches_both_names() {
        use egui::accesskit::Role;

        if !crate::i18n::needs_catalogs() {
            return;
        }
        let mut h = editing_toolbar();
        // The default unit-test host has no catalogs. The drawer's own controls
        // read the host's vocabulary, independently of the app's command labels.
        h.state_mut().host = std::sync::Arc::new(craft::host::Host::builder(crate::APP_INFO).i18n(crate::i18n::host_catalogs()).build());
        h.state_mut().recent.push(crate::RecentFile { name: "one.pdf".into(), path: "/nowhere/one.pdf".into(), pages: 1, size: 0 });
        let ctx = h.ctx.clone();
        h.get_by_role_and_label(Role::Button, "Edit toolbar").click();
        h.run_steps(4);
        h.get_by_role_and_label(Role::ListItem, "Personal bookmarks");
        h.state_mut().set_option(&ctx, "language", "zh-hans").unwrap();
        h.run_steps(4);
        h.get_by_role_and_label(Role::ListItem, "阅读");
        h.get_by_role_and_label(Role::ListItem, "文档大纲");
        h.get_by_role_and_label(Role::Button, "恢复默认设置");
        for (query, expected) in [("Open Recent", "打开最近的文件"), ("书签", "个人书签"), ("Personal bookmarks", "个人书签")] {
            let field = h.get_by_role_and_label(Role::TextInput, "搜索工具");
            field.click();
            h.run_steps(2);
            h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
            h.get_by_role_and_label(Role::TextInput, "搜索工具").type_text(query);
            h.run_steps(4);
            h.get_by_role_and_label(Role::ListItem, expected);
            assert!(h.query_by_role_and_label(Role::ListItem, "文档大纲").is_none());
        }
        h.state_mut().set_option(&ctx, "language", "en").unwrap();
        h.run_steps(4);
        h.get_by_role_and_label(Role::ListItem, "Personal bookmarks");
        assert!(h.query_by_role_and_label(Role::ListItem, "个人书签").is_none());
    }

    #[test]
    fn the_header_fit_to_width_button_follows_zoom_and_tracks_the_window() {
        use crate::canvas::Fit;
        use egui::accesskit::Role;
        use egui_kittest::kittest::NodeT as _;

        let mut h = editing_toolbar();
        let ctx = h.ctx.clone();
        h.state_mut().set_left_open(false);
        h.state_mut().set_option(&ctx, "zoom", "50").unwrap();
        h.run_steps(4);

        let assert_beside_zoom = |h: &Harness<'_, PdfCraftApp>| {
            let button = h.get_by_role_and_label(Role::Button, "Fit to width").rect();
            let zoom = h.get_by_role_and_label(Role::SpinButton, "Zoom").rect();
            assert!(
                zoom.y_range().contains(button.center().y) && (0.0..button.width()).contains(&(button.left() - zoom.right())),
                "{zoom:?} {button:?}"
            );
            assert!(h.ctx.content_rect().contains_rect(button));
        };
        assert_beside_zoom(&h);
        let fit_glyph = |h: &Harness<'_, PdfCraftApp>| {
            let rect = h.get_by_role_and_label(Role::Button, "Fit to width").rect();
            h.output()
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) if rect.contains_rect(m.calc_bounds()) && m.texture_id != egui::TextureId::default() => Some(m.texture_id),
                    _ => None,
                })
                .expect("the fit icon draws its glyph")
        };
        let idle = fit_glyph(&h);
        h.get_by_role_and_label(Role::Button, "Fit to width").click();
        // Apply the click and paint its feedback on the next frame. The harness clock
        // advances a quarter second per frame, so four frames already pass the feedback.
        h.run_steps(2);
        let fitted_width = |h: &Harness<'_, PdfCraftApp>| {
            let view = &h.state().views[0];
            let paper = view.page_screen_rect(0).unwrap();
            let viewport = view.viewport_rect();
            let pixel = 1.0 / h.ctx.pixels_per_point();
            assert_eq!(view.fit(), Fit::Width);
            assert!((paper.left() - viewport.left()).abs() <= pixel, "{paper:?} in {viewport:?}");
            assert!((paper.right() - viewport.right()).abs() <= pixel, "{paper:?} in {viewport:?}");
            paper.width()
        };
        let wide = fitted_width(&h);
        assert_eq!(h.get_by_role_and_label(Role::Button, "Fit to width").accesskit_node().is_selected(), Some(true));
        assert_ne!(fit_glyph(&h), idle, "the action briefly uses the heavier glyph");
        h.input_mut().time = Some(h.ctx.input(|i| i.time) + 2.0);
        h.step();
        assert_eq!(fit_glyph(&h), idle, "the neutral glyph returns automatically");
        assert_eq!(h.state().views[0].fit(), Fit::Width, "the feedback expires while the page stays fitted");

        h.state_mut().set_left_open(true);
        h.run_steps(6);
        assert!(fitted_width(&h) < wide);
        h.state_mut().set_left_open(false);
        h.set_size(egui::vec2(crate::MIN_WINDOW_SIZE[0], 800.0));
        h.run_steps(6);
        assert_beside_zoom(&h);
        let narrow = fitted_width(&h);
        assert!(narrow < wide && narrow <= h.state().views[0].viewport_rect().width());

        h.get_by_role_and_label(Role::SpinButton, "Zoom").click();
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run_steps(1);
        h.get_by_role_and_label(Role::SpinButton, "Zoom").type_text("75");
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        assert_eq!((h.state().views[0].fit(), h.state().views[0].zoom()), (Fit::None, 0.75));
        assert_ne!(h.get_by_role_and_label(Role::Button, "Fit to width").accesskit_node().is_selected(), Some(true));
    }

    #[test]
    fn keyboard_focus_and_active_annotation_tool_are_visibly_distinct() {
        use egui::accesskit::Role;
        use egui_kittest::kittest::NodeT as _;

        let mut h = editing_toolbar();
        let hand = h.get_by_role_and_label(Role::Button, "Hand").rect();
        // Keep the icon and any decorations centred on this button. Exclude the toolbar and page behind it.
        let hand_ink = |h: &Harness<'_, PdfCraftApp>| {
            h.output()
                .shapes
                .iter()
                .filter(|s| {
                    let bounds = s.shape.visual_bounding_rect();
                    s.clip_rect.contains(hand.center()) && hand.contains(bounds.center()) && hand.expand(hand.width() / 2.0).contains_rect(bounds)
                })
                .map(|s| s.shape.clone())
                .collect::<Vec<_>>()
        };
        h.get_by_role_and_label(Role::Button, "Select").focus();
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        let unfocused = hand_ink(&h);
        assert!(!unfocused.is_empty(), "the unfocused Hand icon is painted");
        h.key_press(egui::Key::ArrowRight);
        h.run_steps(4);
        let focused = h.get_by_role_and_label(Role::Button, "Hand");
        assert!(focused.is_focused());
        assert_ne!(focused.accesskit_node().is_selected(), Some(true));
        assert_eq!(h.get_by_role_and_label(Role::Button, "Select").accesskit_node().is_selected(), Some(true));
        assert_ne!(hand_ink(&h), unfocused, "moving focus must visibly identify the next tool before it is activated");

        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        assert_eq!(h.state().quick_tool, crate::QuickTool::Hand);
        // Move keyboard focus away again. The active tool still has its own mark without a button-sized plate.
        h.key_press(egui::Key::ArrowLeft);
        h.run_steps(4);
        assert!(h.get_by_role_and_label(Role::Button, "Select").is_focused());
        assert_eq!(h.get_by_role_and_label(Role::Button, "Hand").accesskit_node().is_selected(), Some(true));
        let active = hand_ink(&h);
        assert_ne!(active, unfocused, "the selected icon remains identifiable after focus leaves");
        assert!(
            !active.iter().any(|s| {
                matches!(s, egui::Shape::Rect(r) if r.rect.contains_rect(hand.shrink(hand.width() / 4.0)) && (r.fill.a() > 0 || !r.stroke.is_empty()))
            }),
            "a selected tool must not paint a persistent background or border"
        );
    }

    #[test]
    fn editing_tools_share_the_mode_row_and_fold_when_the_window_is_narrow() {
        use egui::accesskit::Role;

        let mut h = editing_toolbar();
        for panel_open in [false, true] {
            show_panel(h.state_mut(), PanelId::Bookmarks, panel_open).unwrap();
            h.run_steps(5);
            let button = |label| h.get_by_role_and_label(Role::Button, label).rect();
            let select = button("Select");
            let ink_label = crate::commands::control_label("comment.ink");
            let ink =
                h.get_all_by_role_and_label(Role::Button, &ink_label).map(|node| node.rect()).max_by(|a, b| a.width().total_cmp(&b.width())).unwrap();
            let mode = h.get_by_role_and_label(Role::Tab, "E-Sign").rect();
            let search = h.get_by_label("Find tools and commands").rect();
            let panels = button("Side panels");
            let edit = button("Edit toolbar");
            assert!(mode.right() <= select.left() && select.right() < ink.left() && ink.right() <= panels.left());
            assert!(search.bottom() <= select.top(), "command search sits in the title bar above the tools");
            #[cfg(not(target_arch = "wasm32"))]
            {
                let assistant = button("Reading assistant");
                assert!(ink.right() <= assistant.left() && assistant.right() <= panels.left());
            }
            assert!(panels.right() <= edit.left() && h.ctx.content_rect().right() - edit.right() < edit.width(), "tools menu at the end");
            let midpoint = select.union(ink).center();
            assert!((h.ctx.content_rect().center().x - midpoint.x).abs() < select.width() * 0.5, "center of editing tools: {midpoint:?}");
            assert!(mode.y_range().contains(midpoint.y), "editing tools share the modes' row");
            for label in ["Document properties…", "Save", "Print…"] {
                assert!(h.query_by_role_and_label(Role::Button, label).is_none());
            }
            let top = h.state().views[0].viewport_rect().top();
            assert!(select.bottom() <= top && edit.bottom() <= top, "the page must not cover the editing tools");
            show_panel(h.state_mut(), PanelId::Toolbar, false).unwrap();
            h.run_steps(4);
            assert!(h.query_by_role_and_label(Role::Button, "Select").is_none());
            assert!((top - h.state().views[0].viewport_rect().top()).abs() < select.height(), "the toolbar does not reserve a second row");
            show_panel(h.state_mut(), PanelId::Toolbar, true).unwrap();
            h.run_steps(4);
        }

        let width = crate::MIN_WINDOW_SIZE[0];
        h.set_size(egui::vec2(width, 800.0));
        h.run_steps(6);
        let overflow = h.get_by_role_and_label(Role::Button, "Toolbar");
        let rect = overflow.rect();
        assert!(rect.right() <= width && rect.left() >= 0.0);
        overflow.click();
        h.run_steps(4);
        let popup = h.get_by_role_and_label(Role::Dialog, "Toolbar");
        let editor = h.get_by_role_and_label(Role::Button, "Edit toolbar");
        assert!(editor.rect().bottom() <= popup.rect().top() && editor.rect().right() <= width, "the editor stays in the header");
        let label = crate::commands::control_label("comment.highlight");
        let tool = popup.get_by_role_and_label(Role::Button, &label);
        assert!(tool.rect().right() <= width && tool.rect().left() >= 0.0);
        tool.click();
        h.run_steps(4);
        assert_eq!(h.state().quick_tool, crate::QuickTool::Comment(crate::comments::CommentTool::Highlight));
        h.key_press(egui::Key::Escape);
        h.run_steps(4);
        assert!(h.query_by_role_and_label(Role::Dialog, "Toolbar").is_none());

        // The editor is separate from the folded tools. Keyboard activation still opens
        // its drawer, and Esc returns the user to the button at the end of the header.
        h.get_by_role_and_label(Role::Button, "Edit toolbar").focus();
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        h.get_by_role_and_label(Role::Dialog, "Edit Toolbar");
        h.key_press(egui::Key::Escape);
        h.run_steps(4);
        assert!(h.query_by_role_and_label(Role::Dialog, "Edit Toolbar").is_none());
        assert!(h.get_by_role_and_label(Role::Button, "Edit toolbar").is_focused());
    }

    #[test]
    fn annotation_options_take_width_at_the_right_without_moving_the_toolbar_or_opening_a_side_panel() {
        use egui::accesskit::Role;

        let mut h = harness(|app| {
            app.desktop_toolbar_layout = true;
            command(app, true, &json!({})).unwrap();
            let bytes = app.session.create_blank(300.0, 400.0, 1).unwrap();
            app.open_bytes(&egui::Context::default(), "blank.pdf", None, bytes.as_ref().clone()).unwrap();
            app.set_left_open(false);
        });
        for bookmarks in [false, true] {
            show_panel(h.state_mut(), PanelId::Bookmarks, bookmarks).unwrap();
            h.run_steps(4);
            let page = h.state().views[0].viewport_rect();
            let toolbar_y = h.get_by_role_and_label(Role::Button, "Select").rect().center().y;
            let inspector = bookmarks.then_some(PanelId::Bookmarks);
            for (command, property) in [("comment.highlight", "Colour"), ("comment.freetext", "Font size")] {
                h.get_by_role_and_label(Role::Button, &crate::commands::control_label(command)).click();
                h.run_steps(4);
                let narrowed = h.state().views[0].viewport_rect();
                let control = h.get_by_label(property).rect();
                assert!(narrowed.width() < page.width() && control.left() >= narrowed.right());
                assert_eq!(narrowed.top(), page.top(), "changing tools must not push the PDF down");
                assert_eq!(h.get_by_role_and_label(Role::Button, "Select").rect().center().y, toolbar_y);
                assert_eq!(open_side(&h.state().dock), inspector);
            }
            h.get_by_role_and_label(Role::Button, "Hide annotation settings").click();
            h.run_steps(4);
            assert_eq!(h.state().views[0].viewport_rect(), page);
            assert!(h.query_by_label("Font size").is_none());
            h.get_by_role_and_label(Role::Button, "Show annotation settings").click();
            h.run_steps(4);
            assert!(h.get_by_label("Font size").rect().left() >= h.state().views[0].viewport_rect().right());
            h.get_by_role_and_label(Role::Button, "Select").click();
            h.run_steps(4);
            assert_eq!(h.state().views[0].viewport_rect(), page, "Select gives the page the space back");
            assert!(h.query_by_role_and_label(Role::Button, "Hide annotation settings").is_none());
            assert_eq!(open_side(&h.state().dock), inspector);
        }
    }

    /// A reset in a mirrored dock, whose start edge is on the right, leaves the toolbar where the default arrangement
    /// put it, instead of past the window's right edge.
    #[test]
    fn a_reset_in_a_mirrored_dock_leaves_the_toolbar_where_it_is() {
        let mut h = harness(|_| {});
        let area = egui::Rect::from_min_max(egui::pos2(0.0, 80.0), egui::pos2(1400.0, 900.0));
        let start = toolbar_x(&h);
        let tools = [(PanelId::Tools, egui::Rect::from_min_max(egui::pos2(area.right() - TOOLS_WIDTH, 80.0), egui::pos2(area.right(), 900.0)))];
        h.state_mut().place_toolbar = true;
        place_toolbar_by_the_page(h.state_mut(), &tools, Some(area), true);
        assert_eq!(toolbar_x(&h), start, "the mirrored dock moved the toolbar");
    }

    /// L-310: the floating quick toolbar stays in the page area's left margin: closing the Tools pane carries it to the
    /// window's start with the page area, and opening the pane puts it back beside the pane, never over the page text.
    #[test]
    fn the_toolbar_follows_the_page_areas_left_edge() {
        let mut closed = harness(|app| app.set_left_open(false));
        assert!(toolbar_x(&closed) < TOOLS_WIDTH * 0.5, "left closed: the toolbar at {}", toolbar_x(&closed));
        closed.state_mut().set_left_open(true);
        closed.run_steps(4);
        assert!(toolbar_x(&closed) > closed.state().default_tools_width, "left open again: the toolbar at {}", toolbar_x(&closed));
        let open = harness(|_| {});
        assert!(toolbar_x(&open) > open.state().default_tools_width, "the default arrangement keeps the toolbar beside the Tools pane");
    }

    fn tools_x(h: &Harness<'static, PdfCraftApp>) -> f32 {
        h.get_by_label("Expand all tools").rect().center().x
    }

    /// A panel moved to the other edge is there again in a new app restored from the saved settings.
    #[test]
    fn saved_value_round_trips() {
        let default = harness(|_| {});
        assert!(tools_x(&default) < 700.0, "Tools start at the left");
        let mut moved = harness(|app| {
            command(app, false, &json!({"panel": "tools", "edge": "right"})).unwrap();
        });
        moved.run_steps(3);
        assert!(tools_x(&moved) > 700.0);
        let snapshot = moved.state().settings_snapshot();
        let restored = harness(move |app| app.apply_settings(&snapshot));
        assert!(tools_x(&restored) > 700.0);
    }

    /// A side panel closed from its tab, its group's menu or Close Others keeps every rail icon to reopen it by.
    #[test]
    fn closing_a_side_panel_keeps_the_rail_icons() {
        for close in [Action::close(PanelId::Bookmarks), Action::close_group(PanelId::Bookmarks), Action::close_others(PanelId::Bookmarks)] {
            let mut workspace = default_workspace(DockSide::End);
            set_shown(&mut workspace, PanelId::Bookmarks, true).unwrap();
            if let Some(action) = keep_rail_icons(close.clone()) {
                workspace.apply(action, false, permissions).unwrap();
            }
            assert!(SIDE.iter().all(|panel| workspace.layout().contains(panel)), "{close:?} dropped a rail icon");
        }
    }
}
