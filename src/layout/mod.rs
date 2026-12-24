//! Pure layout engine: computes screen geometry, pane rectangles, divider bands and
//! hit-testing for the current layout snapshot.
//!
//! Nothing in this module depends on ratatui or the terminal emulator; the resulting
//! [`LayoutSnapshot`] is serialized inside [`SessionView`](crate::protocol::SessionView) so the
//! client and the server always agree on where things are.

pub mod floating;
pub mod hit;
pub mod menu;
pub mod panels;
pub mod rect;
pub mod split;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{Config, SIDEBAR_WIDTH_RANGE};
use crate::i18n;
use crate::model::ops::tiled_panes;
use crate::model::state::Axis;
use crate::model::view::{pane_display_title, pane_title_custom, tab_custom_title};
use crate::model::{
    Edge, FloatingPane, PaneId, PersistedState, SplitNode, Tab, TabId, WorkspaceId,
};

pub use crate::config::DEFAULT_SIDEBAR_WIDTH;
pub use crate::model::{RATIO_EVEN, RATIO_MAX, RATIO_MIN, SplitPath};
pub use hit::{DividerTarget, EdgeMask, Hit, hit_test, hit_test_ignoring_dividers};
pub use menu::place_menu_at;
pub use panels::{display_width, truncate_to_width};
pub use rect::{Rect, SignedPos, SignedRect};
pub use split::{find_neighbor, ratio_from_pointer, split_tree_insert_at_edge};

/// Screens narrower than this hide the workspaces sidebar entirely.
pub const SIDEBAR_MIN_COLS: u16 = 40;
/// Minimum visible width of the sidebar when it is shown; matches the config range.
pub const SIDEBAR_MIN_WIDTH: u16 = SIDEBAR_WIDTH_RANGE.0;
/// Maximum width of the sidebar; matches the config range.
pub const SIDEBAR_MAX_WIDTH: u16 = SIDEBAR_WIDTH_RANGE.1;
/// Dragging the sidebar border to at most this width collapses the sidebar.
pub const SIDEBAR_COLLAPSE_COL: u16 = 4;
/// Width of the sidebar expand/collapse arrow shown at the left of the tab bar.
pub const SIDEBAR_TOGGLE_WIDTH: u16 = 3;
/// Thickness of the application-owned pane border in cells.
pub const BORDER: u16 = 1;
/// Frame cells contributed by the borders on both sides of a pane along one axis.
pub const BORDER_TOTAL: u16 = 2 * BORDER;
/// Height of the bordered tab bar (tabs are 2-row outlined widgets).
pub const TAB_BAR_HEIGHT: u16 = 2;
/// Minimum width of a tab title slot: tabs size to their title content, so a non-empty title
/// only needs one cell.
pub const TAB_MIN_TITLE_COLS: u16 = 1;
/// Maximum width reserved for a tab title in the tab bar.
pub const TAB_MAX_TITLE_COLS: u16 = 28;
/// Non-title cells of a bordered tab: `╭─ ` prefix (3) and ` ─ ✕ ─╮` suffix (7).
pub const TAB_OVERHEAD: u16 = 10;
/// Bigger close glyph drawn on the tab top border (one cell wide).
pub const TAB_CLOSE_GLYPH: &str = "✕";
/// Width of the tab close hit area covering the glyph and one padding cell on each side.
pub const TAB_CLOSE_HIT_WIDTH: u16 = 3;
/// Width of the add-tab button (`" + "`).
pub const ADD_TAB_BUTTON_WIDTH: u16 = 3;
/// Width of the keyboard-shortcuts help button (`" ? "`) at the right of the tab bar.
pub const HELP_BUTTON_WIDTH: u16 = 3;
/// Height of a sidebar entry with a visible path.
pub const SIDEBAR_ITEM_HEIGHT_WITH_PATH: u16 = 2;
/// Height of the contextual key-hint bar at the bottom of the screen.
pub const HINT_BAR_HEIGHT: u16 = 1;

/// One workspace entry in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarItemLayout {
    pub workspace: WorkspaceId,
    pub rect: Rect,
    pub show_path: bool,
}

/// One tab entry in the tab bar, including its close button area.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabItemLayout {
    pub tab: TabId,
    pub rect: Rect,
    pub close: Rect,
}

/// One visible pane: its outer frame, the terminal content area inside and floating data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneLayout {
    pub pane: PaneId,
    pub outer: Rect,
    pub content: Rect,
    /// Full signed screen-space outer frame for a non-zoomed floating pane whose geometry
    /// extends outside the workspace; None for tiled/zoomed/fully-inside panes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<SignedRect>,
    pub floating: bool,
    pub z: u32,
    /// Legacy floating title-bar buttons retained for wire compatibility; computed layouts
    /// always set this to `None`.
    #[serde(default)]
    pub buttons: Option<FloatingButtons>,
}

impl PaneLayout {
    /// Full signed outer frame of the pane: the unclipped floating frame when present, otherwise
    /// the legacy unsigned outer rectangle.
    pub fn signed_outer(&self) -> SignedRect {
        self.frame
            .unwrap_or_else(|| SignedRect::from_rect(self.outer))
    }

    /// Signed content rectangle of the pane (the full unclipped floating content when the pane
    /// has a signed frame).
    pub fn signed_content(&self) -> SignedRect {
        if let Some(frame) = self.frame {
            frame.shrink(BORDER)
        } else {
            SignedRect::from_rect(self.content)
        }
    }

    /// Content size in cells, independent of clipping.
    pub fn content_size(&self) -> (u16, u16) {
        let content = self.signed_content();
        (content.w, content.h)
    }
}

/// Legacy clickable floating title-bar buttons retained only so older layout payloads decode.
///
/// Computed layouts always emit `PaneLayout.buttons: null` and hit-testing never consults this
/// structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingButtons {
    #[serde(default)]
    pub close: Rect,
    #[serde(default)]
    pub minimize: Rect,
}

/// One minimized floating pane in the right side of the bottom bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinimizedPaneLayout {
    pub pane: PaneId,
    pub rect: Rect,
}

/// Draggable split boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DividerLayout {
    pub path: SplitPath,
    pub axis: Axis,
    pub band: Rect,
    pub split_rect: Rect,
}

/// Transient destination preview shown while dragging a floating pane toward a dock edge.
///
/// `edge` is the selected workspace or tiled-pane side and `rect` is the destination outer
/// rectangle of the incoming (dragged) pane. `panes` holds the simulated post-dock layout of the
/// tab's existing tiled panes so the client can reflow them live, exactly as they will appear
/// after docking; the incoming pane is not included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockPreview {
    pub edge: Edge,
    pub rect: Rect,
    #[serde(default)]
    pub panes: Vec<PaneLayout>,
}

/// Pointer drag currently in progress, echoed to clients for persistent drag highlighting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActiveDrag {
    Divider { path: SplitPath, axis: Axis },
    DividerJunction { dividers: Vec<DividerTarget> },
    FloatingResize { pane: PaneId, edges: EdgeMask },
    PaneTitle { pane: PaneId },
    SidebarResize,
}

/// Geometry snapshot for one screen size; sent to clients inside `SessionView`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayoutSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub sidebar: Rect,
    pub tab_bar: Rect,
    pub workspace: Rect,
    /// Contextual key-hint bar at the bottom of the screen.
    #[serde(default)]
    pub hint_bar: Rect,
    #[serde(default)]
    pub minimized_panes: Vec<MinimizedPaneLayout>,
    pub sidebar_items: Vec<SidebarItemLayout>,
    pub tab_items: Vec<TabItemLayout>,
    pub add_tab_button: Option<Rect>,
    /// Keyboard-shortcuts help button at the right end of the tab bar.
    #[serde(default)]
    pub help_button: Option<Rect>,
    /// Sidebar expand/collapse arrow shown at the left of the tab bar.
    #[serde(default)]
    pub sidebar_toggle: Option<Rect>,
    pub panes: Vec<PaneLayout>,
    pub dividers: Vec<DividerLayout>,
    /// Destination preview for the floating pane currently being docked, if any.
    #[serde(default)]
    pub dock_preview: Option<DockPreview>,
    /// Pane (tiled or floating) temporarily zoomed to fill the workspace (transient, not
    /// persisted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed_pane: Option<PaneId>,
    /// Pointer drag currently in progress (transient, omitted when idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_drag: Option<ActiveDrag>,
}

impl LayoutSnapshot {
    /// The part of the bottom bar available to key hints.
    pub fn hint_area(&self) -> Rect {
        let mut area = self.hint_bar;
        if let Some(first) = self.minimized_panes.first() {
            area.w = first.rect.x.saturating_sub(area.x).saturating_sub(1);
        }
        area
    }
}

/// Computes the layout for a `cols` × `rows` screen.
///
/// Tiled panes of the active tab come first in tree order, followed by its floating panes in
/// ascending `z` order. Floating geometry is stored workspace-relative and may extend outside the
/// workspace: the full signed frame is exposed through [`PaneLayout::frame`] while `outer`/`content`
/// are clipped to the workspace (the persisted values are never modified here).
pub fn compute_layout(
    state: &PersistedState,
    config: &Config,
    cols: u16,
    rows: u16,
) -> LayoutSnapshot {
    compute_layout_with(state, config, cols, rows, None, None)
}

/// Computes the layout with a transiently zoomed tiled or floating pane and optional runtime
/// pane titles (used for compact minimized-floating-pane labels on the server).
pub fn compute_layout_with(
    state: &PersistedState,
    config: &Config,
    cols: u16,
    rows: u16,
    zoomed_pane: Option<PaneId>,
    pane_titles: Option<&BTreeMap<PaneId, String>>,
) -> LayoutSnapshot {
    let sidebar_visible = !state.sidebar_collapsed && cols >= SIDEBAR_MIN_COLS;
    let sidebar_w = if sidebar_visible {
        config.sidebar_width.clamp(SIDEBAR_MIN_WIDTH, cols / 2)
    } else {
        0
    };
    let hint_bar = Rect::new(
        0,
        rows.saturating_sub(HINT_BAR_HEIGHT),
        cols,
        u16::from(rows > 0),
    );
    let sidebar = Rect::new(0, 0, sidebar_w, rows.saturating_sub(HINT_BAR_HEIGHT));
    let bar_w = cols.saturating_sub(sidebar_w);
    let tab_bar_h = TAB_BAR_HEIGHT.min(rows);
    let tab_bar = Rect::new(sidebar_w, 0, bar_w, tab_bar_h);
    let workspace = Rect::new(
        sidebar_w,
        TAB_BAR_HEIGHT,
        bar_w,
        rows.saturating_sub(TAB_BAR_HEIGHT + HINT_BAR_HEIGHT),
    );

    // Wide screens always show the sidebar toggle at the left of the tab bar (pointing left to
    // collapse a visible sidebar, right to expand a collapsed one); narrow screens have no
    // sidebar at all.
    let sidebar_toggle = if cols >= SIDEBAR_MIN_COLS && rows > 0 {
        Some(Rect::new(tab_bar.x, 0, SIDEBAR_TOGGLE_WIDTH, tab_bar_h))
    } else {
        None
    };
    let toggle_w = sidebar_toggle.map_or(0, |rect| rect.w);

    let sidebar_items = compute_sidebar_items(state, config, sidebar);
    let help_button = if tab_bar_h >= TAB_BAR_HEIGHT && bar_w >= HELP_BUTTON_WIDTH {
        let x = tab_bar
            .x
            .saturating_add(bar_w.saturating_sub(HELP_BUTTON_WIDTH));
        Some(Rect::new(x, tab_bar.y, HELP_BUTTON_WIDTH, TAB_BAR_HEIGHT))
    } else {
        None
    };
    let help_w = help_button.map_or(0, |rect| rect.w);
    let (tab_items, add_tab_button) = compute_tab_items(state, config, tab_bar, toggle_w, help_w);

    let active_tab = state.active_tab();
    let zoomed_pane = zoomed_pane.filter(|pane| {
        active_tab.is_some_and(|tab| {
            !workspace.is_empty()
                && tab.pane_ids().len() > 1
                && !tab.is_minimized(*pane)
                && (tab.is_floating(*pane) || tiled_panes(&tab.root).contains(pane))
        })
    });

    let mut panes = Vec::new();
    let mut dividers = Vec::new();
    if let Some(tab) = active_tab
        && !workspace.is_empty()
    {
        if let Some(pane) = zoomed_pane {
            let floating = tab.is_floating(pane);
            let z = tab
                .floating
                .iter()
                .find(|entry| entry.pane == pane)
                .map_or(0, |entry| entry.z);
            panes.push(PaneLayout {
                pane,
                outer: workspace,
                content: workspace.shrink(BORDER),
                frame: None,
                floating,
                z,
                buttons: None,
            });
        } else {
            let min_outer = (
                config.min_pane_width.saturating_add(BORDER_TOTAL),
                config.min_pane_height.saturating_add(BORDER_TOTAL),
            );
            compute_tiled(
                &tab.root,
                workspace,
                min_outer,
                &mut SplitPath::default(),
                &mut panes,
                &mut dividers,
            );
            compute_floating(&tab.floating, workspace, min_outer, &mut panes);
        }
    }

    let minimized_panes = if zoomed_pane.is_some() {
        Vec::new()
    } else {
        active_tab
            .map(|tab| compute_minimized_panes(tab, hint_bar, config, pane_titles))
            .unwrap_or_default()
    };

    LayoutSnapshot {
        cols,
        rows,
        sidebar,
        tab_bar,
        workspace,
        hint_bar,
        minimized_panes,
        sidebar_items,
        tab_items,
        add_tab_button,
        help_button,
        sidebar_toggle,
        panes,
        dividers,
        dock_preview: None,
        zoomed_pane,
        active_drag: None,
    }
}

/// Maximum width of one compact minimized-pane chip (including brackets).
const MINIMIZED_PANE_MAX_WIDTH: u16 = 28;
/// Horizontal gap between adjacent minimized-pane chips.
const MINIMIZED_PANE_GAP: u16 = 1;

fn minimized_pane_label(
    tab: &Tab,
    pane: PaneId,
    config: &Config,
    pane_titles: Option<&BTreeMap<PaneId, String>>,
) -> String {
    let title = pane_titles
        .and_then(|titles| titles.get(&pane))
        .cloned()
        .unwrap_or_else(|| {
            let custom = tab.panes.get(&pane).and_then(pane_title_custom);
            pane_display_title(custom, None, false, config.language)
        });
    let max_title = usize::from(MINIMIZED_PANE_MAX_WIDTH.saturating_sub(2));
    format!("[{}]", truncate_to_width(&title, max_title))
}

fn compute_minimized_panes(
    tab: &Tab,
    bar: Rect,
    config: &Config,
    pane_titles: Option<&BTreeMap<PaneId, String>>,
) -> Vec<MinimizedPaneLayout> {
    let mut ids: Vec<_> = tab
        .floating
        .iter()
        .filter(|pane| pane.minimized)
        .map(|pane| pane.pane)
        .collect();
    ids.sort_unstable();
    if bar.is_empty() || ids.is_empty() {
        return Vec::new();
    }

    // Each chip is only as wide as its own `[title]` label (capped for very long titles), with
    // a single-cell gap between chips. When the chips fit in half the bar, the other half stays
    // available for hints; otherwise the cluster may grow toward the full bar width.
    let entries: Vec<(PaneId, u16)> = ids
        .into_iter()
        .map(|pane| {
            let label = minimized_pane_label(tab, pane, config, pane_titles);
            let width = u16::try_from(display_width(&label))
                .unwrap_or(u16::MAX)
                .clamp(1, MINIMIZED_PANE_MAX_WIDTH);
            (pane, width)
        })
        .collect();
    let ideal_total = |items: &[(PaneId, u16)]| -> u16 {
        let widths = items
            .iter()
            .fold(0u16, |sum, (_, width)| sum.saturating_add(*width));
        let gaps = u16::try_from(items.len().saturating_sub(1))
            .unwrap_or(u16::MAX)
            .saturating_mul(MINIMIZED_PANE_GAP);
        widths.saturating_add(gaps)
    };
    let max_group = if ideal_total(&entries) <= bar.w / 2 {
        ideal_total(&entries)
    } else {
        bar.w
    };

    let mut chosen: Vec<(PaneId, u16)> = Vec::new();
    let mut used: u16 = 0;
    for (pane, ideal_width) in entries {
        if chosen.len() >= usize::from(bar.w) {
            break;
        }
        let gap = if chosen.is_empty() {
            0
        } else {
            MINIMIZED_PANE_GAP
        };
        let remaining = max_group.saturating_sub(used.saturating_add(gap));
        if remaining == 0 {
            break;
        }
        if ideal_width > remaining {
            if chosen.is_empty() {
                chosen.push((pane, remaining));
                used = remaining;
            }
            break;
        }
        used = used.saturating_add(gap).saturating_add(ideal_width);
        chosen.push((pane, ideal_width));
    }
    if chosen.is_empty() {
        return Vec::new();
    }

    let start = bar.right().saturating_sub(used);
    let mut x = start;
    chosen
        .into_iter()
        .map(|(pane, width)| {
            let rect = Rect::new(x, bar.y, width, bar.h);
            x = x.saturating_add(width).saturating_add(MINIMIZED_PANE_GAP);
            MinimizedPaneLayout { pane, rect }
        })
        .collect()
}

fn compute_sidebar_items(
    state: &PersistedState,
    config: &Config,
    sidebar: Rect,
) -> Vec<SidebarItemLayout> {
    let mut items = Vec::new();
    if sidebar.is_empty() || state.workspaces.is_empty() {
        return items;
    }
    let inner = sidebar;
    if inner.is_empty() {
        return items;
    }
    let item_h = if config.show_paths {
        SIDEBAR_ITEM_HEIGHT_WITH_PATH
    } else {
        1
    };
    let capacity = (inner.h / item_h) as usize;
    if capacity == 0 {
        return items;
    }

    let active = state
        .active_workspace
        .and_then(|id| state.workspaces.iter().position(|ws| ws.id == id))
        .unwrap_or(0);
    let mut lo = active;
    let mut hi = active;
    let mut count = 1usize;
    let mut prefer_left = true;
    while count < capacity {
        let can_left = lo > 0;
        let can_right = hi + 1 < state.workspaces.len();
        if !can_left && !can_right {
            break;
        }
        if prefer_left && can_left {
            lo -= 1;
        } else if can_right {
            hi += 1;
        } else {
            lo -= 1;
        }
        count += 1;
        prefer_left = !prefer_left;
    }

    for (offset, ws) in state.workspaces[lo..=hi].iter().enumerate() {
        let y = inner
            .y
            .saturating_add((offset as u16).saturating_mul(item_h));
        let rect = Rect::new(inner.x, y, inner.w, item_h);
        if let Some(clipped) = rect.intersection(&inner) {
            items.push(SidebarItemLayout {
                workspace: ws.id,
                rect: clipped,
                show_path: config.show_paths,
            });
        }
    }
    items
}

/// Effective title used to size a tab: custom tab title, else the active pane's custom title,
/// else the localized default title.
fn layout_tab_title(tab: &Tab, config: &Config) -> String {
    if let Some(custom) = tab_custom_title(tab) {
        return custom.to_string();
    }
    if let Some(custom) = tab
        .active_pane
        .and_then(|pane| tab.panes.get(&pane))
        .and_then(pane_title_custom)
    {
        return custom.to_string();
    }
    i18n::t(config.language, "tab.default_title").to_string()
}

fn tab_title_slot(tab: &Tab, config: &Config) -> u16 {
    let width = display_width(&layout_tab_title(tab, config));
    width.clamp(TAB_MIN_TITLE_COLS as usize, TAB_MAX_TITLE_COLS as usize) as u16
}

fn tab_item_width(tab: &Tab, config: &Config) -> u16 {
    tab_title_slot(tab, config).saturating_add(TAB_OVERHEAD)
}

/// Close button rectangle on the top border row of a tab widget.
///
/// Covers the close glyph plus one padding cell on each side (clamped to the tab width).
pub fn tab_close_rect(rect: Rect) -> Rect {
    if rect.w == 0 {
        return Rect::new(rect.x, rect.y, 0, 1);
    }
    let start = rect.x.saturating_add(rect.w.saturating_sub(5));
    let width = rect.w.min(TAB_CLOSE_HIT_WIDTH);
    Rect::new(start, rect.y, width, 1)
}

fn close_rect(rect: Rect) -> Rect {
    tab_close_rect(rect)
}

/// Returns the vertical divider whose lower band row (the lower pane's top border) is `row`.
///
/// Such non-title border cells resize the split instead of detaching the pane.
pub fn adjacent_vertical_divider(
    layout: &LayoutSnapshot,
    col: u16,
    row: u16,
) -> Option<&DividerLayout> {
    layout.dividers.iter().find(|divider| {
        divider.axis == Axis::Vertical
            && divider.band.y.saturating_add(1) == row
            && divider.band.contains(col, row)
    })
}

/// Signed screen rectangle of the zoomed-pane badge anchored at the right end of a pane's top
/// border.
///
/// Mirrors the renderer conditions: the badge is visible when the outer width leaves room for
/// the badge plus eight cells and its right anchor (`frame.right() - 2`) leaves a two-cell
/// margin left of the starting corner. Returns `None` when it does not fit.
pub fn signed_zoom_badge_rect(frame: SignedRect, text: &str) -> Option<SignedRect> {
    let width = u16::try_from(display_width(text)).unwrap_or(u16::MAX);
    let anchor_right = frame.right().saturating_sub(2);
    if frame.w >= width.saturating_add(8)
        && anchor_right >= frame.x.saturating_add(i32::from(width)).saturating_add(2)
    {
        Some(SignedRect::new(
            anchor_right.saturating_sub(i32::from(width)),
            frame.y,
            width,
            1,
        ))
    } else {
        None
    }
}

/// Screen rectangle of the zoomed-pane badge anchored at the right end of a pane's top border.
///
/// Unsigned wrapper around [`signed_zoom_badge_rect`] for positive on-screen frames.
pub fn zoom_badge_rect(outer: Rect, text: &str) -> Option<Rect> {
    signed_zoom_badge_rect(SignedRect::from_rect(outer), text)
        .and_then(|rect| rect.to_rect_checked())
}

/// Signed screen rectangle of the title glyph cells drawn on a pane's top border.
///
/// The label starts two cells after the outer left edge and is clipped to the base inner width
/// (`frame.w - 2`), minus the zoom badge width plus a two-cell gap when the badge is visible.
/// Returns `None` when the outer rect cannot show a title or the label is empty.
pub fn signed_pane_title_span(
    frame: SignedRect,
    label: &str,
    zoom_badge_width: Option<u16>,
) -> Option<SignedRect> {
    if frame.h == 0 || frame.w < 4 {
        return None;
    }
    let mut title_width = frame.w.saturating_sub(2);
    if let Some(badge_width) = zoom_badge_width {
        title_width = title_width.saturating_sub(badge_width.saturating_add(2));
    }
    if title_width <= 1 {
        return None;
    }
    let max_label = usize::from(title_width - 1);
    let width = display_width(label).min(max_label);
    if width == 0 {
        return None;
    }
    let width = u16::try_from(width)
        .unwrap_or(u16::MAX)
        .min(title_width - 1);
    Some(SignedRect::new(
        frame.x.saturating_add(2),
        frame.y,
        width,
        1,
    ))
}

/// Screen rectangle of the title glyph cells drawn on a pane's top border.
///
/// Unsigned wrapper around [`signed_pane_title_span`] for positive on-screen frames.
pub fn pane_title_span(outer: Rect, label: &str, zoom_badge_width: Option<u16>) -> Option<Rect> {
    signed_pane_title_span(SignedRect::from_rect(outer), label, zoom_badge_width)
        .and_then(|span| span.to_rect_checked())
}

fn add_button_at(x: u16, y: u16) -> Rect {
    Rect::new(x, y, ADD_TAB_BUTTON_WIDTH, TAB_BAR_HEIGHT)
}

fn compute_tab_items(
    state: &PersistedState,
    config: &Config,
    tab_bar: Rect,
    toggle_w: u16,
    help_w: u16,
) -> (Vec<TabItemLayout>, Option<Rect>) {
    let mut items = Vec::new();
    let start_x = tab_bar.x.saturating_add(toggle_w);
    let available_total = tab_bar.w.saturating_sub(toggle_w).saturating_sub(help_w);
    if tab_bar.h < TAB_BAR_HEIGHT || available_total < ADD_TAB_BUTTON_WIDTH {
        return (items, None);
    }
    let tabs_available = available_total.saturating_sub(ADD_TAB_BUTTON_WIDTH);
    let Some(ws) = state.active_workspace() else {
        return (items, Some(add_button_at(start_x, tab_bar.y)));
    };
    if ws.tabs.is_empty() || tabs_available == 0 {
        return (items, Some(add_button_at(start_x, tab_bar.y)));
    }

    let widths: Vec<u16> = ws
        .tabs
        .iter()
        .map(|tab| tab_item_width(tab, config))
        .collect();
    let active = ws
        .active_tab
        .and_then(|id| ws.tabs.iter().position(|tab| tab.id == id))
        .unwrap_or(0);
    let active_w = widths[active];

    if active_w > tabs_available {
        let rect = Rect::new(start_x, tab_bar.y, tabs_available, TAB_BAR_HEIGHT);
        items.push(TabItemLayout {
            tab: ws.tabs[active].id,
            rect,
            close: close_rect(rect),
        });
        let add = add_button_at(rect.right(), tab_bar.y);
        let add = (add.right() <= tab_bar.right()).then_some(add);
        return (items, add);
    }

    let mut lo = active;
    let mut hi = active;
    let mut used = active_w;
    while hi + 1 < ws.tabs.len() && used.saturating_add(widths[hi + 1]) <= tabs_available {
        hi += 1;
        used = used.saturating_add(widths[hi]);
    }
    while lo > 0 && used.saturating_add(widths[lo - 1]) <= tabs_available {
        lo -= 1;
        used = used.saturating_add(widths[lo]);
    }

    let mut x = start_x;
    for idx in lo..=hi {
        let w = widths[idx];
        let rect = Rect::new(x, tab_bar.y, w, TAB_BAR_HEIGHT);
        items.push(TabItemLayout {
            tab: ws.tabs[idx].id,
            rect,
            close: close_rect(rect),
        });
        x = x.saturating_add(w);
    }
    let add = add_button_at(x, tab_bar.y);
    let add = (add.right() <= tab_bar.right()).then_some(add);
    (items, add)
}

/// Minimum outer size required by `node` along `axis`.
fn required_along(node: &SplitNode, axis: Axis, min_outer: (u16, u16)) -> u16 {
    match node {
        SplitNode::Empty => 0,
        SplitNode::Leaf { .. } => match axis {
            Axis::Horizontal => min_outer.0,
            Axis::Vertical => min_outer.1,
        },
        SplitNode::Split {
            axis: split_axis,
            first,
            second,
            ..
        } => {
            let a = required_along(first, axis, min_outer);
            let b = required_along(second, axis, min_outer);
            if *split_axis == axis {
                a.saturating_add(b)
            } else {
                a.max(b)
            }
        }
    }
}

pub(super) fn compute_tiled(
    node: &SplitNode,
    rect: Rect,
    min_outer: (u16, u16),
    path: &mut SplitPath,
    panes: &mut Vec<PaneLayout>,
    dividers: &mut Vec<DividerLayout>,
) {
    match node {
        SplitNode::Empty => {}
        SplitNode::Leaf { pane } => {
            if !rect.is_empty() {
                panes.push(PaneLayout {
                    pane: *pane,
                    outer: rect,
                    content: rect.shrink(BORDER),
                    frame: None,
                    floating: false,
                    z: 0,
                    buttons: None,
                });
            }
        }
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let total = match axis {
                Axis::Horizontal => rect.w,
                Axis::Vertical => rect.h,
            };
            if total == 0 {
                return;
            }
            let req_first = u32::from(required_along(first, *axis, min_outer));
            let req_second = u32::from(required_along(second, *axis, min_outer));
            let total_u32 = u32::from(total);
            let ideal = crate::model::state::split_offset(total, *ratio);
            let first_size = if total_u32 >= req_first.saturating_add(req_second) {
                ideal.clamp(req_first, total_u32 - req_second)
            } else {
                ideal
            };
            let first_size = first_size.min(total_u32) as u16;
            let second_size = total - first_size;

            let (first_rect, second_rect) = match axis {
                Axis::Horizontal => (
                    Rect::new(rect.x, rect.y, first_size, rect.h),
                    Rect::new(
                        rect.x.saturating_add(first_size),
                        rect.y,
                        second_size,
                        rect.h,
                    ),
                ),
                Axis::Vertical => (
                    Rect::new(rect.x, rect.y, rect.w, first_size),
                    Rect::new(
                        rect.x,
                        rect.y.saturating_add(first_size),
                        rect.w,
                        second_size,
                    ),
                ),
            };

            if first_size > 0 && second_size > 0 {
                let band = match axis {
                    Axis::Horizontal => {
                        let x = rect.x.saturating_add(first_size.saturating_sub(1));
                        let w = 2.min(rect.right().saturating_sub(x)).min(rect.w);
                        Rect::new(x, rect.y, w, rect.h)
                    }
                    Axis::Vertical => {
                        let y = rect.y.saturating_add(first_size.saturating_sub(1));
                        let h = 2.min(rect.bottom().saturating_sub(y)).min(rect.h);
                        Rect::new(rect.x, y, rect.w, h)
                    }
                };
                dividers.push(DividerLayout {
                    path: path.clone(),
                    axis: *axis,
                    band,
                    split_rect: rect,
                });
            }

            path.0.push(false);
            compute_tiled(first, first_rect, min_outer, path, panes, dividers);
            path.0.pop();
            path.0.push(true);
            compute_tiled(second, second_rect, min_outer, path, panes, dividers);
            path.0.pop();
        }
    }
}

fn compute_floating(
    floating: &[FloatingPane],
    workspace: Rect,
    min_outer: (u16, u16),
    panes: &mut Vec<PaneLayout>,
) {
    let mut ordered: Vec<&FloatingPane> = floating.iter().filter(|fp| !fp.minimized).collect();
    ordered.sort_by_key(|fp| fp.z);
    let ws_x = i32::from(workspace.x);
    let ws_y = i32::from(workspace.y);
    let ws_right = i32::from(workspace.right());
    let ws_bottom = i32::from(workspace.bottom());
    for fp in ordered {
        let frame = floating::floating_frame(fp, workspace, min_outer);
        if frame.is_empty() {
            continue;
        }
        let fully_inside = frame.x >= ws_x
            && frame.y >= ws_y
            && frame.right() <= ws_right
            && frame.bottom() <= ws_bottom;
        if fully_inside {
            let Some(outer) = frame.to_rect_checked() else {
                continue;
            };
            panes.push(PaneLayout {
                pane: fp.pane,
                outer,
                content: outer.shrink(BORDER),
                frame: None,
                floating: true,
                z: fp.z,
                buttons: None,
            });
        } else {
            let empty = Rect::new(workspace.x, workspace.y, 0, 0);
            let outer = frame.intersection_rect(workspace).unwrap_or(empty);
            let content = frame
                .shrink(BORDER)
                .intersection_rect(workspace)
                .unwrap_or(empty);
            panes.push(PaneLayout {
                pane: fp.pane,
                outer,
                content,
                frame: Some(frame),
                floating: true,
                z: fp.z,
                buttons: None,
            });
        }
    }
}

/// Returns the sidebar item height for the given config.
pub fn sidebar_item_height(show_paths: bool) -> u16 {
    if show_paths {
        SIDEBAR_ITEM_HEIGHT_WITH_PATH
    } else {
        1
    }
}

/// Helper used by unit tests in sibling layout modules.
#[cfg(test)]
pub(crate) fn test_config() -> Config {
    Config::default()
}

/// A workspace named `proj` with one tab and one pane (id 3) in `/work/proj`.
#[cfg(test)]
pub(crate) fn test_state() -> PersistedState {
    PersistedState::single_pane(
        "proj",
        std::path::Path::new("/work/proj"),
        std::path::Path::new("/work/proj"),
    )
    .0
}

#[cfg(test)]
pub(crate) fn computed_layout_for_tests(cols: u16, rows: u16) -> LayoutSnapshot {
    compute_layout(&test_state(), &test_config(), cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ops::fixtures as ops;
    use std::path::PathBuf;

    fn state_with_workspaces(count: usize) -> PersistedState {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        };
        for i in 0..count {
            let pane = ops::alloc_id(&mut state);
            ops::new_workspace(
                &mut state,
                format!("ws{i}"),
                PathBuf::from(format!("/w{i}")),
                pane,
            );
        }
        state
    }

    fn state_with_tabs(titles: &[Option<&str>]) -> PersistedState {
        let mut state = test_state();
        for title in titles {
            let pane = ops::alloc_id(&mut state);
            let tab_id = ops::alloc_id(&mut state);
            let ws = state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, title.map(str::to_string), pane);
        }
        state
    }

    #[test]
    fn sidebar_hidden_on_narrow_screens_and_clamped_when_shown() {
        let state = test_state();
        let mut config = test_config();

        let narrow = compute_layout(&state, &config, 39, 24);
        assert_eq!(narrow.sidebar.w, 0);
        assert_eq!(narrow.sidebar_items.len(), 0);
        assert_eq!(narrow.tab_bar, Rect::new(0, 0, 39, 2));
        assert_eq!(narrow.workspace, Rect::new(0, 2, 39, 21));

        // At exactly the threshold sidebar_width=24 is clamped to cols/2 = 20.
        let threshold = compute_layout(&state, &config, 40, 24);
        assert_eq!(threshold.sidebar.w, 20);
        assert_eq!(threshold.sidebar_items.len(), 1);
        // Items fill the full sidebar width (no frame).
        assert_eq!(threshold.sidebar_items[0].rect, Rect::new(0, 0, 20, 2));

        // Wide enough: configured width used; the bottom row is the hint bar.
        let wide = compute_layout(&state, &config, 100, 30);
        assert_eq!(wide.sidebar, Rect::new(0, 0, 24, 29));
        assert_eq!(wide.tab_bar, Rect::new(24, 0, 76, 2));
        assert_eq!(wide.workspace, Rect::new(24, 2, 76, 27));
        assert_eq!(wide.hint_bar, Rect::new(0, 29, 100, 1));

        // Small configured width is raised to SIDEBAR_MIN_WIDTH.
        config.sidebar_width = 4;
        let clamped = compute_layout(&state, &config, 100, 30);
        assert_eq!(clamped.sidebar.w, SIDEBAR_MIN_WIDTH);
    }

    #[test]
    fn sidebar_bounds_match_config_range_and_small_widths_are_honored() {
        let (range_min, range_max) = crate::config::SIDEBAR_WIDTH_RANGE;
        assert_eq!(SIDEBAR_MIN_WIDTH, range_min);
        assert_eq!(SIDEBAR_MAX_WIDTH, range_max);
        assert_eq!(SIDEBAR_MIN_WIDTH, 8);
        assert_eq!(SIDEBAR_MAX_WIDTH, 80);

        let state = test_state();
        let mut config = test_config();
        // Widths 8..=11 used to be raised to 12; they are valid config values and must be kept.
        for width in [8, 9, 10, 11] {
            config.sidebar_width = width;
            let layout = compute_layout(&state, &config, 80, 24);
            assert_eq!(layout.sidebar.w, width, "sidebar_width {width} is honored");
            assert_eq!(layout.workspace.x, width);
            assert_eq!(layout.workspace.w, 80 - width);
        }
        // Below the config minimum the layout guard still clamps to SIDEBAR_MIN_WIDTH.
        config.sidebar_width = 0;
        let layout = compute_layout(&state, &config, 80, 24);
        assert_eq!(layout.sidebar.w, SIDEBAR_MIN_WIDTH);
        // On the narrowest screen showing a sidebar, cols / 2 still leaves room for it.
        config.sidebar_width = SIDEBAR_MAX_WIDTH;
        let layout = compute_layout(&state, &config, SIDEBAR_MIN_COLS, 24);
        assert_eq!(layout.sidebar.w, SIDEBAR_MIN_COLS / 2);
    }

    #[test]
    fn layout_handles_zero_and_tiny_rows() {
        let state = test_state();
        let config = test_config();
        let zero = compute_layout(&state, &config, 80, 0);
        assert_eq!(zero.tab_bar.h, 0);
        assert_eq!(zero.workspace.h, 0);
        assert!(zero.panes.is_empty());
        assert!(zero.add_tab_button.is_none());

        let one = compute_layout(&state, &config, 80, 1);
        assert_eq!(one.tab_bar, Rect::new(24, 0, 56, 1));
        assert_eq!(one.workspace, Rect::new(24, 2, 56, 0));
        assert_eq!(one.hint_bar, Rect::new(0, 0, 80, 1));
        assert!(one.panes.is_empty());
        assert!(one.add_tab_button.is_none());
    }

    #[test]
    fn sidebar_items_window_keeps_active_visible() {
        let mut state = state_with_workspaces(10);
        let config = test_config();
        // Inner sidebar height 8 / 2 rows per item = 4 visible.
        let active_id = state.workspaces[7].id;
        state.active_workspace = Some(active_id);
        let layout = compute_layout(&state, &config, 80, 10);
        assert_eq!(layout.sidebar_items.len(), 4);
        let ids: Vec<WorkspaceId> = layout.sidebar_items.iter().map(|i| i.workspace).collect();
        assert!(ids.contains(&active_id));
        // Items are stacked without gaps across the full sidebar width.
        for (i, item) in layout.sidebar_items.iter().enumerate() {
            assert_eq!(item.rect.x, 0);
            assert_eq!(item.rect.w, 24);
            assert_eq!(item.rect.y, (i as u16) * 2);
            assert_eq!(item.rect.h, 2);
            assert!(item.show_path);
        }
        assert_eq!(
            ids,
            vec![
                state.workspaces[5].id,
                state.workspaces[6].id,
                state.workspaces[7].id,
                state.workspaces[8].id
            ]
        );

        // Without paths each item is one row, so 9 fit in the 9-row sidebar area.
        let mut no_paths = config.clone();
        no_paths.show_paths = false;
        let layout = compute_layout(&state, &no_paths, 80, 10);
        assert_eq!(layout.sidebar_items.len(), 9);
        assert!(
            layout
                .sidebar_items
                .iter()
                .all(|i| i.rect.h == 1 && !i.show_path)
        );
        assert!(layout.sidebar_items.iter().all(|i| i.rect.bottom() <= 9));
        assert_eq!(layout.sidebar_items[0].rect.y, 0);
        assert_eq!(layout.sidebar_items[1].rect.y, 1);
    }

    #[test]
    fn sidebar_window_expands_around_active_start() {
        let mut state = state_with_workspaces(10);
        let config = test_config();
        state.active_workspace = Some(state.workspaces[0].id);
        let layout = compute_layout(&state, &config, 80, 8); // inner height 6 -> 3 items
        let ids: Vec<WorkspaceId> = layout.sidebar_items.iter().map(|i| i.workspace).collect();
        let expected: Vec<WorkspaceId> = state.workspaces[0..3].iter().map(|ws| ws.id).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn sidebar_window_centers_active_in_the_middle() {
        let mut state = state_with_workspaces(10);
        let config = test_config();
        state.active_workspace = Some(state.workspaces[4].id);
        let layout = compute_layout(&state, &config, 80, 6); // inner height 4 -> 2 items
        let ids: Vec<WorkspaceId> = layout.sidebar_items.iter().map(|i| i.workspace).collect();
        let expected: Vec<WorkspaceId> = state.workspaces[3..5].iter().map(|ws| ws.id).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn sidebar_toggle_collapses_and_expands_and_shifts_tabs() {
        let mut state = test_state();
        // Wide screen, uncollapsed: a left-pointing collapse button sits at the tab bar start.
        let open = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(open.sidebar, Rect::new(0, 0, 24, 23));
        assert_eq!(
            open.sidebar_toggle,
            Some(Rect::new(24, 0, SIDEBAR_TOGGLE_WIDTH, 2))
        );
        // Untitled bordered tab width 13 ("Tab" slot 3 + overhead 10), after the 3-cell toggle.
        assert_eq!(open.tab_items[0].rect, Rect::new(27, 0, 13, 2));
        assert_eq!(open.tab_items[0].close, Rect::new(35, 0, 3, 1));
        assert_eq!(open.add_tab_button, Some(Rect::new(40, 0, 3, 2)));

        state.sidebar_collapsed = true;
        let collapsed = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(collapsed.sidebar, Rect::new(0, 0, 0, 23));
        assert!(collapsed.sidebar_items.is_empty());
        assert_eq!(collapsed.tab_bar, Rect::new(0, 0, 80, 2));
        assert_eq!(collapsed.workspace, Rect::new(0, 2, 80, 21));
        let toggle = collapsed.sidebar_toggle.expect("expand arrow");
        assert_eq!(toggle, Rect::new(0, 0, SIDEBAR_TOGGLE_WIDTH, 2));
        assert_eq!(collapsed.tab_items[0].rect, Rect::new(3, 0, 13, 2));
        assert_eq!(collapsed.tab_items[0].close, Rect::new(11, 0, 3, 1));
        assert_eq!(collapsed.add_tab_button, Some(Rect::new(16, 0, 3, 2)));

        // Narrow screens have neither sidebar nor toggle even when collapsed.
        let narrow = compute_layout(&state, &test_config(), 39, 24);
        assert_eq!(narrow.sidebar.w, 0);
        assert_eq!(narrow.sidebar_toggle, None);
        assert_eq!(narrow.tab_items[0].rect.x, 0);

        // A collapsed flag does not matter on a narrow terminal.
        state.sidebar_collapsed = false;
        let narrow_open = compute_layout(&state, &test_config(), 39, 24);
        assert_eq!(narrow_open.sidebar_toggle, None);
    }

    #[test]
    fn tab_items_measure_titles_and_window_around_active() {
        let state = state_with_tabs(&[None]); // one extra untitled tab: 2 total
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Two untitled tabs show the localized "Tab": title slot 3 + 10 chrome = width 13.
        assert_eq!(layout.tab_items.len(), 2);
        assert_eq!(layout.tab_items[0].rect, Rect::new(27, 0, 13, 2));
        assert_eq!(layout.tab_items[0].close, Rect::new(35, 0, 3, 1));
        assert_eq!(layout.tab_items[1].rect, Rect::new(40, 0, 13, 2));
        let add = layout.add_tab_button.expect("add button");
        // The "+" button follows the last visible tab immediately.
        assert_eq!(add, Rect::new(53, 0, 3, 2));

        let config = test_config();
        let state = state_with_tabs(&[Some("tabs"), Some("a very long tab title indeed")]);
        let layout = compute_layout(&state, &config, 101, 24);
        // Untitled width 13, "tabs" (4 cells) width 14, long title clamped to 28+10=38.
        let ws = state.active_workspace().expect("ws");
        let widths: Vec<u16> = layout.tab_items.iter().map(|i| i.rect.w).collect();
        let expected: Vec<u16> = ws
            .tabs
            .iter()
            .map(|tab| tab_item_width(tab, &config))
            .collect();
        assert_eq!(widths, expected);
        assert_eq!(expected, vec![13, 14, 38]);
        assert_eq!(
            layout.tab_items[2].close,
            Rect::new(layout.tab_items[2].rect.x + 38 - 5, 0, 3, 1)
        );
        assert_eq!(
            layout.add_tab_button,
            Some(Rect::new(27 + 13 + 14 + 38, 0, 3, 2))
        );
    }

    #[test]
    fn tab_width_follows_title_content_including_single_char_titles() {
        let state = state_with_tabs(&[Some("4"), Some("ab")]);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // "Tab" = 3 + 10, "4" = 1 + 10, "ab" = 2 + 10: no fixed minimum slot floor.
        let widths: Vec<u16> = layout.tab_items.iter().map(|i| i.rect.w).collect();
        assert_eq!(widths, vec![13, 11, 12]);
        assert_eq!(layout.tab_items[1].rect, Rect::new(40, 0, 11, 2));
        assert_eq!(layout.tab_items[1].close, Rect::new(40 + 11 - 5, 0, 3, 1));
        assert_eq!(layout.tab_items[2].rect, Rect::new(51, 0, 12, 2));
        assert_eq!(layout.add_tab_button, Some(Rect::new(63, 0, 3, 2)));
        assert_eq!(TAB_MIN_TITLE_COLS, 1);
        for item in &layout.tab_items {
            assert!(item.rect.w >= TAB_MIN_TITLE_COLS + TAB_OVERHEAD);
        }
    }

    #[test]
    fn tab_items_window_fits_available_space() {
        let mut state = test_state();
        for _ in 0..6 {
            let pane = ops::alloc_id(&mut state);
            let tab_id = ops::alloc_id(&mut state);
            let ws = state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, Some("tab".to_string()), pane); // width 13 each
        }
        // 7 tabs total, each 13 wide. Screen 40 -> sidebar 20, tab_bar 20 wide, toggle 3,
        // help 3, so available space is 14 minus "+" 3 = 11; the active tab is clipped to 11.
        let layout = compute_layout(&state, &test_config(), 40, 24);
        assert_eq!(layout.tab_items.len(), 1);
        // Active is the last tab (index 6).
        let ws = state.active_workspace().expect("ws");
        assert_eq!(layout.tab_items[0].tab, ws.tabs[6].id);
        assert_eq!(layout.tab_items[0].rect, Rect::new(23, 0, 11, 2));
        assert_eq!(layout.add_tab_button, Some(Rect::new(23 + 11, 0, 3, 2)));
        assert_eq!(layout.help_button, Some(Rect::new(37, 0, 3, 2)));
        assert!(
            layout
                .tab_items
                .iter()
                .all(|i| i.rect.right() <= layout.add_tab_button.expect("add").x)
        );

        // Active tab wider than the available area is the only item and is clipped.
        let state = state_with_tabs(&[Some("a very long tab title indeed")]);
        let layout = compute_layout(&state, &test_config(), 41, 24);
        // sidebar 20 -> tab_bar 21, toggle 3, help 3; available 15 minus "+" 3 = 12;
        // active width 38 > 12.
        assert_eq!(layout.tab_items.len(), 1);
        assert_eq!(layout.tab_items[0].rect, Rect::new(23, 0, 12, 2));
        assert_eq!(layout.tab_items[0].close, Rect::new(30, 0, 3, 1));
        assert_eq!(layout.add_tab_button, Some(Rect::new(35, 0, 3, 2)));
        assert_eq!(layout.help_button, Some(Rect::new(38, 0, 3, 2)));
    }

    #[test]
    fn tab_bar_too_narrow_shows_no_tabs_or_add_button() {
        let state = test_state();
        let layout = compute_layout(&state, &test_config(), 42, 24);
        // sidebar 21 -> tab_bar 21 >= 4; add button exists right after the tab.
        assert!(layout.add_tab_button.is_some());

        // The help button alone fills a three-cell tab bar.
        let layout = compute_layout(&state, &test_config(), 3, 5);
        assert_eq!(layout.sidebar.w, 0);
        assert_eq!(layout.tab_bar.w, 3);
        assert!(layout.tab_items.is_empty());
        assert_eq!(layout.add_tab_button, None);
        assert_eq!(layout.help_button, Some(Rect::new(0, 0, 3, 2)));

        // With fewer than three cells not even the help button fits.
        let layout = compute_layout(&state, &test_config(), 2, 5);
        assert!(layout.tab_items.is_empty());
        assert!(layout.add_tab_button.is_none());
        assert!(layout.help_button.is_none());

        // Six cells fit the add button at the left and the help button at the right.
        let layout = compute_layout(&state, &test_config(), 6, 5);
        assert_eq!(layout.add_tab_button, Some(Rect::new(0, 0, 3, 2)));
        assert_eq!(layout.help_button, Some(Rect::new(3, 0, 3, 2)));
    }

    #[test]
    fn single_pane_fills_workspace_with_one_cell_border() {
        let layout = computed_layout_for_tests(80, 24);
        assert_eq!(layout.panes.len(), 1);
        let pane = &layout.panes[0];
        assert_eq!(pane.outer, Rect::new(24, 2, 56, 21));
        assert_eq!(pane.content, Rect::new(25, 3, 54, 19));
        assert_eq!(pane.pane, 3);
        assert!(!pane.floating);
        assert_eq!(pane.z, 0);
        assert!(pane.buttons.is_none());
        assert!(layout.dividers.is_empty());
    }

    #[test]
    fn pointer_places_the_rendered_boundary_on_the_nearest_allowed_cell() {
        for (total, target, min, expected) in [
            (80, 41, 1, 41),
            (81, 41, 1, 41),
            (120, 61, 1, 61),
            (80, 10, 20, 20),
            (81, 70, 20, 61),
            (120, 61, 70, 61),
            (3000, 1501, 1, 1500),
            (3000, 1502, 1, 1503),
            (3000, 1502, 1499, 1501),
        ] {
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let rect = Rect::new(3, 5, total, total);
                let ratio = ratio_from_pointer(rect, axis, rect.x + target, rect.y + target);
                let tree = SplitNode::Split {
                    axis,
                    ratio,
                    first: Box::new(SplitNode::leaf(1)),
                    second: Box::new(SplitNode::leaf(2)),
                };
                let mut panes = Vec::new();
                compute_tiled(
                    &tree,
                    rect,
                    (min, min),
                    &mut SplitPath(vec![]),
                    &mut panes,
                    &mut Vec::new(),
                );
                let (first, second) = (panes[0].outer, panes[1].outer);
                match axis {
                    Axis::Horizontal => assert_eq!(
                        (first.w, second.x, second.w),
                        (expected, rect.x + expected, total - expected)
                    ),
                    Axis::Vertical => assert_eq!(
                        (first.h, second.y, second.h),
                        (expected, rect.y + expected, total - expected)
                    ),
                }
            }
        }
    }

    #[test]
    fn horizontal_split_math_and_divider_band() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                500
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Workspace is (24,2,56,21).
        assert_eq!(layout.panes.len(), 2);
        assert_eq!(layout.panes[0].outer, Rect::new(24, 2, 28, 21));
        assert_eq!(layout.panes[0].content, Rect::new(25, 3, 26, 19));
        assert_eq!(layout.panes[1].outer, Rect::new(52, 2, 28, 21));
        assert_eq!(layout.panes[1].content, Rect::new(53, 3, 26, 19));
        assert_eq!(layout.dividers.len(), 1);
        let divider = &layout.dividers[0];
        assert_eq!(divider.path, SplitPath(vec![]));
        assert_eq!(divider.axis, Axis::Horizontal);
        assert_eq!(divider.split_rect, Rect::new(24, 2, 56, 21));
        assert_eq!(divider.band, Rect::new(24 + 28 - 1, 2, 2, 21));
        // Sum of child widths equals the workspace width.
        assert_eq!(layout.panes[0].outer.w + layout.panes[1].outer.w, 56);
    }

    #[test]
    fn split_ratio_is_clamped_to_minimum_pane_size() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                RATIO_MIN
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // min_outer width = 20 + 2 = 22; workspace width 56.
        assert_eq!(layout.panes[0].outer.w, 22);
        assert_eq!(layout.panes[1].outer.w, 34);

        // Ratio 900 clamps first to 56 - 22 = 34.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                RATIO_MAX
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(layout.panes[0].outer.w, 34);
        assert_eq!(layout.panes[1].outer.w, 22);
    }

    #[test]
    fn split_degrades_proportionally_when_space_is_insufficient() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Vertical, pane, 250));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        // 10 rows total -> workspace height 7. min_outer height = 5+2 = 7, 2*7=14 > 7.
        let layout = compute_layout(&state, &test_config(), 80, 10);
        assert_eq!(layout.panes.len(), 2);
        // ideal = 7 * 250 / 1000 = 1 -> first 1, second 6.
        assert_eq!(layout.panes[0].outer.h, 1);
        assert_eq!(layout.panes[1].outer.h, 6);
        assert_eq!(layout.dividers[0].band, Rect::new(24, 2, 56, 2));
    }

    #[test]
    fn zero_sized_split_children_do_not_produce_panes_or_dividers() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                400
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        // Workspace width 2 -> split ratio 400 gives first_size 0: only the second child fits.
        let layout = compute_layout(&state, &test_config(), 2, 5);
        assert_eq!(layout.workspace.w, 2);
        assert_eq!(layout.panes.len(), 1);
        assert_eq!(layout.panes[0].pane, pane);
        assert_eq!(layout.panes[0].outer.w, 2);
        assert!(layout.panes[0].content.is_empty());
        assert!(layout.dividers.is_empty());
    }

    #[test]
    fn nested_splits_use_requirement_max_for_perpendicular_axis() {
        // Root horizontal [ A (vertical [B, C]), D ].
        let mut state = test_state();
        let p1 = ops::alloc_id(&mut state);
        let p2 = ops::alloc_id(&mut state);
        let p3 = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Horizontal, p1, 500));
            // Splitting the first leaf nests a vertical split under the left child.
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Vertical, p2, 500));
            // The original right leaf (p1) gets a horizontal split (400).
            assert!(ops::split_leaf(
                &mut tab.root,
                p1,
                Axis::Horizontal,
                p3,
                400
            ));
            for id in [p1, p2, p3] {
                tab.panes.insert(
                    id,
                    crate::model::Pane {
                        id,
                        cwd: PathBuf::from("/work/proj"),
                        argv: Vec::new(),
                        startup_command: None,
                        startup_command_delay_ms: 0,
                        title: None,
                    },
                );
            }
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Left subtree (vertical split of 2 leaves) requires max(22,22)=22 horizontally.
        // Right subtree (horizontal split of 2 leaves) requires 22+22=44.
        // Total 66 > 56 -> proportional degradation (no clamping).
        // Root ideal = 56 * 500 / 1000 = 28 -> left 28, right 28.
        assert_eq!(layout.panes.len(), 4);
        assert_eq!(layout.panes[0].outer, Rect::new(24, 2, 28, 10));
        assert_eq!(layout.panes[1].outer, Rect::new(24, 12, 28, 11));
        assert_eq!(layout.panes[2].outer, Rect::new(52, 2, 11, 21)); // 28 * 400/1000 = 11
        assert_eq!(layout.panes[3].outer, Rect::new(63, 2, 17, 21));
        assert_eq!(layout.dividers.len(), 3);
        assert_eq!(layout.dividers[0].path, SplitPath(vec![]));
        assert_eq!(layout.dividers[1].path, SplitPath(vec![false]));
        assert_eq!(layout.dividers[1].axis, Axis::Vertical);
        assert_eq!(layout.dividers[2].path, SplitPath(vec![true]));
        assert_eq!(layout.dividers[2].axis, Axis::Horizontal);
        assert_eq!(layout.dividers[2].split_rect, Rect::new(52, 2, 28, 21));
        assert_eq!(layout.dividers[2].band, Rect::new(52 + 11 - 1, 2, 2, 21));
    }

    #[test]
    fn vertical_split_band_and_min_clamp() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Vertical, pane, 500));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // workspace height 21, min_outer height 7: ideal 10 -> first 10, second 11.
        assert_eq!(layout.panes[0].outer, Rect::new(24, 2, 56, 10));
        assert_eq!(layout.panes[1].outer, Rect::new(24, 12, 56, 11));
        assert_eq!(layout.dividers[0].axis, Axis::Vertical);
        assert_eq!(layout.dividers[0].band, Rect::new(24, 2 + 10 - 1, 56, 2));
        assert_eq!(layout.panes[0].outer.h + layout.panes[1].outer.h, 21);
    }

    #[test]
    fn tiny_panes_have_zero_sized_content() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                500
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        // Workspace width 2 -> one column per pane, content is empty.
        let layout = compute_layout(&state, &test_config(), 2, 5);
        assert_eq!(layout.workspace.w, 2);
        assert_eq!(layout.panes.len(), 2);
        assert_eq!(layout.panes[0].outer.w, 1);
        assert!(layout.panes[0].content.is_empty());
        assert!(layout.panes[1].content.is_empty());
    }

    #[test]
    fn empty_tree_produces_no_panes() {
        let mut state = test_state();
        state.active_tab_mut().expect("tab").root = SplitNode::Empty;
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert!(layout.panes.is_empty());
        assert!(layout.dividers.is_empty());
    }

    #[test]
    fn sidebar_item_height_helper() {
        assert_eq!(sidebar_item_height(true), 2);
        assert_eq!(sidebar_item_height(false), 1);
    }

    fn add_floating(
        state: &mut PersistedState,
        pane: PaneId,
        x: i32,
        y: i32,
        w: u16,
        h: u16,
        z: u32,
    ) {
        let tab = state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane,
            crate::model::Pane {
                id: pane,
                cwd: PathBuf::from("/work/proj"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        tab.floating.push(FloatingPane {
            pane,
            x,
            y,
            w,
            h,
            z,
            minimized: false,
        });
    }

    #[test]
    fn floating_panes_follow_tiled_in_z_order() {
        let mut state = test_state();
        let top = ops::alloc_id(&mut state);
        let bottom = ops::alloc_id(&mut state);
        // Pushed out of z order on purpose: the layout sorts by ascending z.
        add_floating(&mut state, top, 5, 4, 30, 10, 2);
        add_floating(&mut state, bottom, 1, 2, 24, 8, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);

        assert_eq!(layout.panes.len(), 3);
        assert_eq!(layout.panes[0].pane, 3);
        assert!(!layout.panes[0].floating);
        let first = &layout.panes[1];
        assert_eq!(first.pane, bottom);
        assert!(first.floating);
        assert_eq!(first.z, 1);
        assert_eq!(first.outer, Rect::new(24 + 1, 2 + 2, 24, 8));
        assert_eq!(first.content, Rect::new(26, 5, 22, 6));
        // Computed layouts never expose legacy floating header buttons anymore.
        assert!(first.buttons.is_none());
        let second = &layout.panes[2];
        assert_eq!(second.pane, top);
        assert_eq!(second.z, 2);
        assert_eq!(second.outer, Rect::new(24 + 5, 2 + 4, 30, 10));
        assert!(second.buttons.is_none());
    }

    #[test]
    fn floating_geometry_preserves_offscreen_frames_without_mutating_state() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        // Too small and hanging off the bottom-right corner of the workspace (24,2,56,21).
        add_floating(&mut state, pane, 90, 90, 4, 2, 1);
        let before = state.active_tab().expect("tab").floating.clone();
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        // min_outer = (22, 7); the signed frame keeps the unclamped position (24+90, 2+90).
        assert_eq!(floating.frame, Some(SignedRect::new(114, 92, 22, 7)));
        // Fully outside the workspace: the legacy unsigned rects are empty at the workspace origin.
        assert_eq!(floating.outer, Rect::new(24, 2, 0, 0));
        assert_eq!(floating.content, Rect::new(24, 2, 0, 0));
        assert_eq!(floating.signed_outer(), SignedRect::new(114, 92, 22, 7));
        assert_eq!(floating.signed_content(), SignedRect::new(115, 93, 20, 5));
        assert_eq!(floating.content_size(), (20, 5));
        assert_eq!(state.active_tab().expect("tab").floating, before);

        // Oversized floating pane covers exactly the workspace and has no extra signed frame.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 0, 0, 500, 500, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.outer, layout.workspace);
        assert_eq!(floating.content, layout.workspace.shrink(1));
        assert_eq!(floating.frame, None);
        assert_eq!(state.active_tab().expect("tab").floating[0].w, 500);

        // Partially offscreen on the left/top: frame keeps signed coords, legacy rects clip.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, -5, -2, 30, 10, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.frame, Some(SignedRect::new(19, 0, 30, 10)));
        assert_eq!(floating.outer, Rect::new(24, 2, 25, 8));
        assert_eq!(floating.content, Rect::new(24, 2, 24, 7));
        assert_eq!(floating.signed_outer(), SignedRect::new(19, 0, 30, 10));
        assert_eq!(floating.signed_content(), SignedRect::new(20, 1, 28, 8));
        assert_eq!(floating.content_size(), (28, 8));

        // Partially offscreen on the right/bottom.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 50, 4, 30, 10, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.frame, Some(SignedRect::new(74, 6, 30, 10)));
        assert_eq!(floating.outer, Rect::new(74, 6, 6, 10));
        assert_eq!(floating.content, Rect::new(75, 7, 5, 8));

        // Fully inside floating pane: legacy geometry only, frame None.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 5, 4, 30, 10, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.frame, None);
        assert_eq!(floating.outer, Rect::new(29, 6, 30, 10));
        assert_eq!(floating.content, Rect::new(30, 7, 28, 8));
        assert_eq!(floating.signed_outer(), SignedRect::new(29, 6, 30, 10));
        assert_eq!(floating.signed_content(), SignedRect::new(30, 7, 28, 8));
    }

    #[test]
    fn floating_panes_handle_tiny_workspaces() {
        // Workspace 22x9: equal to the minimum outer width, taller than the minimum height.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 50, 50, 3, 1, 1);
        // cols 44 -> sidebar w 22, workspace 22x8.
        let layout = compute_layout(&state, &test_config(), 44, 10);
        assert_eq!(layout.workspace, Rect::new(22, 2, 22, 7));
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        // Size clamps to the workspace, position stays unclamped until restore.
        assert_eq!(floating.frame, Some(SignedRect::new(72, 52, 22, 7)));
        assert_eq!(floating.outer, Rect::new(22, 2, 0, 0));
        assert_eq!(floating.content, Rect::new(22, 2, 0, 0));
        assert!(floating.buttons.is_none());

        // Workspace narrower than min_outer (21 columns) and only one row high (4 screen rows).
        let layout = compute_layout(&state, &test_config(), 41, 4);
        assert_eq!(layout.workspace, Rect::new(20, 2, 21, 1));
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.frame, Some(SignedRect::new(70, 52, 21, 1)));
        assert_eq!(floating.outer, Rect::new(20, 2, 0, 0));
        assert!(floating.content.is_empty());
        assert!(floating.buttons.is_none());

        // Workspace only 8 columns wide lays out the floating pane without header buttons.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 0, 0, 4, 2, 1);
        let layout = compute_layout(&state, &test_config(), 8, 5);
        assert_eq!(layout.workspace, Rect::new(0, 2, 8, 2));
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.frame, None);
        assert_eq!(floating.outer, Rect::new(0, 2, 8, 2));
        assert!(floating.content.is_empty());
        assert!(floating.buttons.is_none());

        // Empty workspace: floating panes are skipped entirely.
        let layout = compute_layout(&state, &test_config(), 80, 1);
        assert!(layout.workspace.is_empty());
        assert!(layout.panes.is_empty());
    }

    #[test]
    fn border_total_is_twice_the_border() {
        assert_eq!(BORDER_TOTAL, 2 * BORDER);
    }

    #[test]
    fn floating_panes_only_belong_to_the_active_tab() {
        let mut state = state_with_tabs(&[None]);
        let other_tab = state
            .active_workspace()
            .expect("ws")
            .tabs
            .iter()
            .find(|tab| tab.id != state.active_tab().expect("active").id)
            .expect("second tab")
            .id;
        let pane = ops::alloc_id(&mut state);
        {
            let ws = state.active_workspace_mut().expect("ws");
            let tab = ws.tabs.iter_mut().find(|t| t.id == other_tab).expect("tab");
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
            tab.floating.push(FloatingPane {
                pane,
                x: 0,
                y: 0,
                w: 20,
                h: 10,
                z: 1,
                minimized: false,
            });
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(layout.panes.len(), 1);
        assert!(!layout.panes[0].floating);
    }

    #[test]
    fn tab_close_rect_covers_glyph_and_padding_cells() {
        // 16-wide tab: close hit area spans 3 top-row cells around the glyph at rel 12.
        let tab = Rect::new(20, 0, 16, 2);
        let close = tab_close_rect(tab);
        assert_eq!(close, Rect::new(31, 0, 3, 1));
        // Narrow tabs clamp the hit rect to the tab width.
        assert_eq!(tab_close_rect(Rect::new(0, 0, 2, 2)), Rect::new(0, 0, 2, 1));
        assert_eq!(tab_close_rect(Rect::new(5, 1, 0, 2)), Rect::new(5, 1, 0, 1));
    }

    #[test]
    fn pane_title_span_covers_only_the_label_glyphs_without_badge() {
        let outer = Rect::new(10, 2, 80, 10);
        // Label starts one cell after the corner padding space: x+2.
        assert_eq!(
            pane_title_span(outer, "Shell", None),
            Some(Rect::new(12, 2, 5, 1))
        );
        // Clipped to the inner width minus the leading padding space.
        let narrow = Rect::new(10, 2, 10, 4);
        assert_eq!(
            pane_title_span(narrow, "a very long title", None),
            Some(Rect::new(12, 2, 7, 1))
        );
        // Too narrow or empty labels have no draggable title span.
        assert_eq!(pane_title_span(Rect::new(0, 0, 3, 2), "Shell", None), None);
        assert_eq!(pane_title_span(outer, "", None), None);
    }

    #[test]
    fn zoom_badge_rect_anchors_at_right_end_of_top_border() {
        let outer = Rect::new(10, 2, 20, 5);
        assert_eq!(zoom_badge_rect(outer, "zoom"), Some(Rect::new(24, 2, 4, 1)));
        // Right edge is two cells left of the outer right edge.
        assert_eq!(
            zoom_badge_rect(outer, "zoom").map(|rect| rect.right()),
            Some(outer.right() - 2)
        );
        // Exact minimum width: width + 8.
        assert_eq!(
            zoom_badge_rect(Rect::new(0, 0, 12, 1), "zoom"),
            Some(Rect::new(6, 0, 4, 1))
        );
        assert_eq!(zoom_badge_rect(Rect::new(0, 0, 11, 1), "zoom"), None);
        // Display width counts wide glyphs as two cells.
        assert_eq!(
            zoom_badge_rect(Rect::new(0, 0, 10, 1), "中"),
            Some(Rect::new(6, 0, 2, 1))
        );
    }

    #[test]
    fn pane_title_span_reserves_space_for_visible_zoom_badge() {
        let outer = Rect::new(10, 2, 80, 10);
        assert_eq!(
            pane_title_span(outer, "Shell", Some(4)),
            Some(Rect::new(12, 2, 5, 1))
        );
        // Narrow outer clips the title before the reserved badge area.
        let narrow = Rect::new(10, 2, 12, 4);
        assert_eq!(
            pane_title_span(narrow, "LongTitle", Some(4)),
            Some(Rect::new(12, 2, 3, 1))
        );
        // Effective width <= 1 leaves no title glyph cells.
        assert_eq!(
            pane_title_span(Rect::new(10, 2, 9, 4), "LongTitle", Some(4)),
            None
        );
        assert_eq!(
            pane_title_span(Rect::new(10, 2, 8, 4), "LongTitle", Some(4)),
            None
        );
        // Degenerate outer sizes and empty labels yield no span.
        assert_eq!(pane_title_span(Rect::new(0, 0, 3, 2), "Shell", None), None);
        assert_eq!(pane_title_span(Rect::new(0, 0, 8, 0), "Shell", None), None);
        assert_eq!(pane_title_span(outer, "", None), None);
        // Wide glyphs use their display width.
        assert_eq!(
            pane_title_span(Rect::new(10, 2, 10, 3), "中文", None),
            Some(Rect::new(12, 2, 4, 1))
        );
        // A long title stops before the badge anchor, leaving a gap cell.
        let wide = Rect::new(10, 2, 20, 5);
        let badge = zoom_badge_rect(wide, "zoom").expect("badge");
        let span = pane_title_span(wide, "a very long title", Some(badge.w)).expect("span");
        assert_eq!(badge, Rect::new(24, 2, 4, 1));
        assert_eq!(span, Rect::new(12, 2, 11, 1));
        assert!(span.right() <= badge.x);
    }

    #[test]
    fn signed_title_and_zoom_helpers_handle_negative_and_offscreen_frames() {
        let frame = SignedRect::new(-10, 3, 30, 10);
        assert_eq!(
            signed_pane_title_span(frame, "Shell", None),
            Some(SignedRect::new(-8, 3, 5, 1))
        );
        assert_eq!(
            signed_pane_title_span(frame, "Shell", Some(4)),
            Some(SignedRect::new(-8, 3, 5, 1))
        );
        let narrow = SignedRect::new(-10, 3, 10, 4);
        assert_eq!(
            signed_pane_title_span(narrow, "a very long title", None),
            Some(SignedRect::new(-8, 3, 7, 1))
        );
        assert_eq!(
            signed_pane_title_span(SignedRect::new(-10, 3, 3, 4), "Shell", None),
            None
        );
        assert_eq!(signed_pane_title_span(frame, "", None), None);
        assert_eq!(
            signed_pane_title_span(SignedRect::new(5, -4, 20, 5), "Shell", None),
            Some(SignedRect::new(7, -4, 5, 1))
        );

        assert_eq!(
            signed_zoom_badge_rect(SignedRect::new(-10, 3, 20, 5), "zoom"),
            Some(SignedRect::new(4, 3, 4, 1))
        );
        assert_eq!(
            signed_zoom_badge_rect(SignedRect::new(-30, 3, 20, 5), "zoom"),
            Some(SignedRect::new(-16, 3, 4, 1))
        );
        assert_eq!(
            signed_zoom_badge_rect(SignedRect::new(-50, -3, 20, 5), "zoom"),
            Some(SignedRect::new(-36, -3, 4, 1))
        );
        assert_eq!(
            signed_zoom_badge_rect(SignedRect::new(-10, 3, 11, 5), "zoom"),
            None
        );
        // Wide glyphs use display width for signed spans too.
        assert_eq!(
            signed_pane_title_span(SignedRect::new(-10, 3, 10, 3), "中文", None),
            Some(SignedRect::new(-8, 3, 4, 1))
        );
    }

    #[test]
    fn computed_layout_has_no_active_drag_and_never_sets_buttons() {
        let layout = computed_layout_for_tests(80, 24);
        assert_eq!(layout.active_drag, None);
        assert!(layout.panes.iter().all(|pane| pane.buttons.is_none()));

        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 1, 1, 20, 8, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(layout.active_drag, None);
        assert!(layout.panes.iter().any(|pane| pane.floating));
        assert!(layout.panes.iter().all(|pane| pane.buttons.is_none()));
    }

    #[test]
    fn dock_preview_layout_reflows_existing_panes_and_handles_empty_root() {
        let ws = Rect::new(0, 0, 80, 24);
        let min_outer = (22, 7);
        let root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };

        let right =
            floating::dock_preview_layout(&root, ws, min_outer, Edge::Right).expect("right");
        // Old root needs 44 columns (two panes at min width 22); new pane gets the remaining 36.
        assert_eq!(right.rect, Rect::new(44, 0, 36, 24));
        assert_eq!(right.panes.len(), 2);
        assert_eq!(right.panes[0].pane, 1);
        assert_eq!(right.panes[0].outer, Rect::new(0, 0, 22, 24));
        assert_eq!(right.panes[0].content, Rect::new(1, 1, 20, 22));
        assert_eq!(right.panes[1].pane, 2);
        assert_eq!(right.panes[1].outer, Rect::new(22, 0, 22, 24));
        assert_eq!(right.panes[1].content, Rect::new(23, 1, 20, 22));

        let top = floating::dock_preview_layout(&root, ws, min_outer, Edge::Top).expect("top");
        assert_eq!(top.rect, Rect::new(0, 0, 80, 12));
        assert_eq!(top.panes.len(), 2);
        assert_eq!(top.panes[0].outer, Rect::new(0, 12, 40, 12));
        assert_eq!(top.panes[0].content, Rect::new(1, 13, 38, 10));
        assert_eq!(top.panes[1].outer, Rect::new(40, 12, 40, 12));
        assert_eq!(top.panes[1].content, Rect::new(41, 13, 38, 10));

        // Empty root: no existing panes to reflow, destination is the whole workspace.
        let empty = floating::dock_preview_layout(&SplitNode::Empty, ws, min_outer, Edge::Left)
            .expect("empty root");
        assert_eq!(empty.rect, ws);
        assert!(empty.panes.is_empty());

        // Empty workspace never previews.
        assert!(
            floating::dock_preview_layout(&root, Rect::new(0, 0, 0, 0), min_outer, Edge::Left)
                .is_none()
        );
    }

    #[test]
    fn zoomed_pane_fills_workspace_and_hides_other_panes_without_changing_chrome() {
        let mut config = test_config();
        config.sidebar_width = 20;
        let mut state = test_state();
        let second = ops::alloc_id(&mut state);
        let floating = ops::alloc_id(&mut state);
        let minimized = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                second,
                RATIO_EVEN
            ));
            tab.panes.insert(
                second,
                crate::model::Pane {
                    id: second,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        add_floating(&mut state, floating, 4, 3, 20, 8, 1);
        add_floating(&mut state, minimized, 2, 2, 18, 6, 2);
        state
            .active_tab_mut()
            .expect("tab")
            .floating
            .iter_mut()
            .find(|entry| entry.pane == minimized)
            .expect("minimized entry")
            .minimized = true;

        let normal = compute_layout(&state, &config, 80, 24);
        let zoomed = compute_layout_with(&state, &config, 80, 24, Some(3), None);
        assert_eq!(zoomed.zoomed_pane, Some(3));
        assert_eq!(zoomed.workspace, normal.workspace);
        assert_eq!(zoomed.sidebar, normal.sidebar);
        assert_eq!(zoomed.tab_bar, normal.tab_bar);
        assert_eq!(zoomed.hint_bar, normal.hint_bar);
        assert_eq!(zoomed.panes.len(), 1);
        let pane = &zoomed.panes[0];
        assert_eq!(pane.pane, 3);
        assert_eq!(pane.outer, zoomed.workspace);
        assert_eq!(pane.content, zoomed.workspace.shrink(BORDER));
        assert!(!pane.floating);
        assert!(pane.buttons.is_none());
        assert!(zoomed.dividers.is_empty());
        assert!(zoomed.minimized_panes.is_empty());
        assert!(!normal.minimized_panes.is_empty());

        // A visible floating pane zooms to fill the workspace and keeps floating controls.
        let zoomed_floating = compute_layout_with(&state, &config, 80, 24, Some(floating), None);
        assert_eq!(zoomed_floating.zoomed_pane, Some(floating));
        assert_eq!(zoomed_floating.workspace, normal.workspace);
        assert_eq!(zoomed_floating.panes.len(), 1);
        let pane = &zoomed_floating.panes[0];
        assert_eq!(pane.pane, floating);
        assert_eq!(pane.outer, zoomed_floating.workspace);
        assert_eq!(pane.content, zoomed_floating.workspace.shrink(BORDER));
        assert!(pane.floating);
        assert_eq!(pane.z, 1);
        assert!(pane.buttons.is_none());
        assert!(zoomed_floating.dividers.is_empty());
        assert!(zoomed_floating.minimized_panes.is_empty());

        // Minimized floating panes and single-pane tabs cannot be zoomed.
        let ignored = compute_layout_with(&state, &config, 80, 24, Some(minimized), None);
        assert_eq!(ignored.zoomed_pane, None);
        assert_eq!(ignored.panes, normal.panes);
        assert_eq!(ignored.dividers, normal.dividers);
        let single = compute_layout_with(&test_state(), &config, 80, 24, Some(3), None);
        assert_eq!(single.zoomed_pane, None);
        assert_eq!(single.panes.len(), 1);
        assert_eq!(single.panes[0].outer, normal.workspace);
    }

    #[test]
    fn minimized_panes_are_as_wide_as_their_titles_with_single_cell_gaps() {
        let mut state = test_state();
        let short = ops::alloc_id(&mut state);
        let medium = ops::alloc_id(&mut state);
        let long = ops::alloc_id(&mut state);
        add_floating(&mut state, short, 0, 0, 20, 6, 1);
        add_floating(&mut state, medium, 1, 0, 20, 6, 2);
        add_floating(&mut state, long, 2, 0, 20, 6, 3);
        {
            let tab = state.active_tab_mut().expect("tab");
            tab.panes.get_mut(&short).expect("short").title = Some("api".to_string());
            tab.panes.get_mut(&medium).expect("medium").title = Some("logs".to_string());
            tab.panes.get_mut(&long).expect("long").title =
                Some("a very long minimized pane title".to_string());
            for entry in &mut tab.floating {
                entry.minimized = true;
            }
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let items = &layout.minimized_panes;
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].pane, short);
        assert_eq!(items[0].rect.w, "[api]".len() as u16);
        assert_eq!(items[1].pane, medium);
        assert_eq!(items[1].rect.w, "[logs]".len() as u16);
        assert_eq!(items[2].pane, long);
        assert_eq!(items[2].rect.w, MINIMIZED_PANE_MAX_WIDTH);
        for pair in items.windows(2) {
            assert_eq!(
                pair[1].rect.x,
                pair[0].rect.right() + MINIMIZED_PANE_GAP,
                "compact chips are separated by one cell"
            );
        }
        assert_eq!(items[0].rect.x, layout.hint_bar.right() - 41);
        assert_eq!(items[2].rect.right(), layout.hint_bar.right());
        assert_eq!(layout.hint_area().right() + 1, items[0].rect.x);

        // Runtime titles supplied by the server drive the width too (for example OSC titles).
        let mut titles = BTreeMap::new();
        titles.insert(short, "server".to_string());
        titles.insert(medium, "worker".to_string());
        let with_runtime = compute_layout_with(&state, &test_config(), 80, 24, None, Some(&titles));
        assert_eq!(
            with_runtime.minimized_panes[0].rect.w,
            "[server]".len() as u16
        );
        assert_eq!(
            with_runtime.minimized_panes[1].rect.w,
            "[worker]".len() as u16
        );

        // On a narrow bar, remaining chips are deferred rather than squeezing labels together
        // and each visible chip still stays on the bar with one-cell gaps.
        let narrow = compute_layout(&state, &test_config(), 20, 24);
        assert_eq!(narrow.minimized_panes.len(), 2);
        assert_eq!(narrow.minimized_panes[0].rect.w, 5);
        assert_eq!(narrow.minimized_panes[1].rect.w, 6);
        assert_eq!(
            narrow.minimized_panes[1].rect.x,
            narrow.minimized_panes[0].rect.right() + 1
        );
        assert_eq!(
            narrow.minimized_panes[1].rect.right(),
            narrow.hint_bar.right()
        );

        // A single chip wider than a very narrow bar is clipped to the bar instead of spilling.
        let tiny = compute_layout(&state, &test_config(), 3, 24);
        assert_eq!(tiny.minimized_panes.len(), 1);
        assert_eq!(tiny.minimized_panes[0].rect, tiny.hint_bar);
    }

    #[test]
    fn dock_destination_rect_matches_the_real_tiled_outer_rect() {
        let config = test_config();
        let min_outer = (
            config.min_pane_width.saturating_add(BORDER_TOTAL),
            config.min_pane_height.saturating_add(BORDER_TOTAL),
        );
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            let mut state = test_state();
            let pane = ops::alloc_id(&mut state);
            add_floating(&mut state, pane, 0, 0, 10, 5, 1);
            let layout_before = compute_layout(&state, &config, 80, 24);
            let root_before = state.active_tab().expect("tab").root.clone();
            let preview = floating::dock_destination_rect(
                &root_before,
                layout_before.workspace,
                min_outer,
                edge,
            )
            .expect("destination rect");
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::tile_back_with(tab, pane, Some(edge), Axis::Horizontal));
            let layout_after = compute_layout(&state, &config, 80, 24);
            let docked = layout_after
                .panes
                .iter()
                .find(|pane_layout| pane_layout.pane == pane && !pane_layout.floating)
                .expect("docked pane");
            assert_eq!(docked.outer, preview, "edge {edge:?}");
            assert!(layout_after.dock_preview.is_none());
        }
    }
}
