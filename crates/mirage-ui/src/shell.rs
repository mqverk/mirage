//! The desktop shell: glass rail, floating URL pill, split view, Zen mode,
//! Quick Peek and the global command palette.
//!
//! The shell is a pure function of [`ShellState`] plus the engine's tab list: it
//! draws chrome, reports where each page should be composited
//! ([`ShellOutput::pane_rects`]), reports which rectangles need frosting
//! ([`ShellOutput::glass_panels`]), and returns the [`ShellAction`]s the user
//! asked for. It never touches the engine directly.

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Id, Layout, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};

use mirage_core::{Container, ContainerId, SecurityState, TabId, TabState, Workspace};

use crate::glass::{GlassMaterial, GlassSurface, Palette, OBSIDIAN};

// ---------------------------------------------------------------------------
// Fuzzy matching
// ---------------------------------------------------------------------------

/// Score `query` against `candidate` as a subsequence match.
///
/// Higher is better. Bonuses: consecutive matches, matches at word starts, and a
/// prefix match. Returns `None` when the query is not a subsequence. An empty
/// query matches everything with score 0.
#[must_use]
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let query: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let candidate_chars: Vec<char> = candidate.chars().flat_map(char::to_lowercase).collect();
    if query.len() > candidate_chars.len() {
        return None;
    }

    let mut score = 0i32;
    let mut qi = 0usize;
    let mut last_match: Option<usize> = None;

    for (ci, &ch) in candidate_chars.iter().enumerate() {
        if qi == query.len() {
            break;
        }
        if ch != query[qi] {
            continue;
        }
        // Base point per matched character.
        score += 10;
        // Consecutive run.
        if last_match == Some(ci.wrapping_sub(1)) {
            score += 15;
        }
        // Word start: beginning of string or after a separator.
        let word_start = ci == 0
            || matches!(
                candidate_chars[ci - 1],
                ' ' | '-' | '_' | '/' | '.' | ':' | '(' | '['
            );
        if word_start {
            score += 20;
        }
        // Exact-case bonus.
        if candidate.chars().nth(ci) == Some(query[qi].to_ascii_uppercase())
            || candidate.chars().nth(ci) == Some(query[qi])
        {
            score += 2;
        }
        last_match = Some(ci);
        qi += 1;
    }

    if qi != query.len() {
        return None;
    }
    // Prefer shorter candidates and earlier matches.
    score -= (candidate_chars.len() as i32) / 4;
    if candidate_chars.first() == query.first() {
        score += 25;
    }
    Some(score)
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/// Something the user asked the shell to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellAction {
    Navigate(String),
    NewTab,
    CloseTab(TabId),
    FocusTab(TabId),
    Reload,
    ReloadBypassCache,
    Back,
    Forward,
    Stop,
    ToggleZen,
    ToggleRailPin,
    SetSplit(usize),
    RotateExit,
    OpenPalette,
    ClosePalette,
    QuickPeek(TabId),
    CloseQuickPeek,
    ToggleDevTools,
    CopyUrl,
    HibernateTab(TabId),
}

// ---------------------------------------------------------------------------
// Rail
// ---------------------------------------------------------------------------

/// The collapsible left rail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RailState {
    pub collapsed: bool,
    pub pinned: bool,
    pub hovered: bool,
    /// Width when collapsed, in points.
    pub collapsed_width: f32,
    /// Width when expanded, in points.
    pub expanded_width: f32,
}

impl Default for RailState {
    fn default() -> Self {
        Self {
            collapsed: true,
            pinned: false,
            hovered: false,
            collapsed_width: 56.0,
            expanded_width: 232.0,
        }
    }
}

impl RailState {
    /// The width the rail occupies this frame.
    #[must_use]
    pub fn width(&self) -> f32 {
        if self.pinned || self.hovered {
            self.expanded_width
        } else {
            self.collapsed_width
        }
    }

    #[must_use]
    pub fn is_expanded(&self) -> bool {
        self.pinned || self.hovered
    }

    /// Toggle the pin. Pinning also expands.
    pub fn toggle_pin(&mut self) {
        self.pinned = !self.pinned;
        if self.pinned {
            self.collapsed = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Split layout
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitOrientation {
    Horizontal,
    Vertical,
}

/// 1–4 panes with draggable dividers.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitLayout {
    pub panes: Vec<TabId>,
    /// Fractions of the free space, one per pane, summing to 1.
    pub fractions: Vec<f32>,
    pub orientation: SplitOrientation,
    /// Gap between panes, in points.
    pub gap: f32,
    /// Smallest fraction a pane may be dragged to.
    pub min_fraction: f32,
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self {
            panes: Vec::new(),
            fractions: vec![1.0],
            orientation: SplitOrientation::Horizontal,
            gap: 8.0,
            min_fraction: 0.15,
        }
    }
}

impl SplitLayout {
    /// Replace the pane list, normalising the fractions.
    pub fn set_panes(&mut self, panes: Vec<TabId>) {
        let count = panes.len().clamp(1, 4);
        self.panes = panes.into_iter().take(count).collect();
        self.fractions = vec![1.0 / self.panes.len() as f32; self.panes.len()];
    }

    /// Set the pane count, keeping the existing tabs where possible.
    pub fn set_count(&mut self, count: usize, available: &[TabId]) {
        let count = count.clamp(1, 4);
        let mut panes: Vec<TabId> = self.panes.iter().copied().take(count).collect();
        for tab in available {
            if panes.len() == count {
                break;
            }
            if !panes.contains(tab) {
                panes.push(*tab);
            }
        }
        while panes.len() < count {
            // Not enough tabs: repeat the last one so the grid stays rectangular.
            if let Some(last) = panes.last().copied() {
                panes.push(last);
            } else {
                break;
            }
        }
        self.set_panes(panes);
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.panes.len().max(1)
    }

    /// Pane rectangles inside `total`, in points.
    #[must_use]
    pub fn rects(&self, total: Rect) -> Vec<Rect> {
        let count = self.count();
        if count == 1 {
            return vec![total];
        }
        let gap_total = self.gap * (count as f32 - 1.0);
        let mut out = Vec::with_capacity(count);
        match self.orientation {
            SplitOrientation::Horizontal => {
                let free = (total.width() - gap_total).max(0.0);
                let mut x = total.min.x;
                for (index, fraction) in self.fractions.iter().enumerate().take(count) {
                    let width = free * fraction;
                    let last = index + 1 == count;
                    let right = if last { total.max.x } else { x + width };
                    out.push(Rect::from_min_max(
                        Pos2::new(x, total.min.y),
                        Pos2::new(right, total.max.y),
                    ));
                    x = right + self.gap;
                }
            }
            SplitOrientation::Vertical => {
                let free = (total.height() - gap_total).max(0.0);
                let mut y = total.min.y;
                for (index, fraction) in self.fractions.iter().enumerate().take(count) {
                    let height = free * fraction;
                    let last = index + 1 == count;
                    let bottom = if last { total.max.y } else { y + height };
                    out.push(Rect::from_min_max(
                        Pos2::new(total.min.x, y),
                        Pos2::new(total.max.x, bottom),
                    ));
                    y = bottom + self.gap;
                }
            }
        }
        out
    }

    /// Divider rectangles, one between each pair of panes.
    #[must_use]
    pub fn divider_rects(&self, total: Rect) -> Vec<Rect> {
        let rects = self.rects(total);
        let mut out = Vec::new();
        for pair in rects.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            out.push(match self.orientation {
                SplitOrientation::Horizontal => Rect::from_min_max(
                    Pos2::new(a.max.x, total.min.y),
                    Pos2::new(b.min.x, total.max.y),
                ),
                SplitOrientation::Vertical => Rect::from_min_max(
                    Pos2::new(total.min.x, a.max.y),
                    Pos2::new(total.max.x, b.min.y),
                ),
            });
        }
        out
    }

    /// Move divider `index` by `delta` points, clamping both neighbours.
    ///
    /// Returns the delta actually applied.
    pub fn drag_divider(&mut self, index: usize, delta: f32, total: Rect) -> f32 {
        if index + 1 >= self.fractions.len() {
            return 0.0;
        }
        let extent = match self.orientation {
            SplitOrientation::Horizontal => total.width(),
            SplitOrientation::Vertical => total.height(),
        };
        let gap_total = self.gap * (self.count() as f32 - 1.0);
        let free = (extent - gap_total).max(1.0);
        let requested = delta / free;

        let left = self.fractions[index];
        let right = self.fractions[index + 1];
        let min = self.min_fraction;
        // Both panes must stay above the minimum.
        let applied = requested
            .max(min - left)
            .min(right - min);
        if applied.abs() < f32::EPSILON {
            return 0.0;
        }
        self.fractions[index] = left + applied;
        self.fractions[index + 1] = right - applied;
        applied * free
    }
}

// ---------------------------------------------------------------------------
// Command palette
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Tab,
    Workspace,
    Container,
    Command,
}

impl ItemKind {
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Tab => "▤",
            Self::Workspace => "◫",
            Self::Container => "◉",
            Self::Command => "⌘",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandItem {
    pub kind: ItemKind,
    pub label: String,
    pub hint: String,
    pub action: ShellAction,
}

/// The Ctrl+K palette.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CommandPalette {
    pub query: String,
    pub items: Vec<CommandItem>,
    pub selected: usize,
}

impl CommandPalette {
    /// Replace the item list (tabs, workspaces, containers, commands).
    pub fn set_items(&mut self, items: Vec<CommandItem>) {
        self.items = items;
        self.selected = 0;
    }

    /// Items matching the current query, best first.
    #[must_use]
    pub fn filtered(&self) -> Vec<(usize, i32)> {
        let mut scored: Vec<(usize, i32)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let haystack = format!("{} {}", item.label, item.hint);
                fuzzy_score(&self.query, &haystack).map(|score| (index, score))
            })
            .collect();
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored
    }

    /// Move the selection by `delta`, wrapping.
    pub fn move_selection(&mut self, delta: i32) {
        let len = self.filtered().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let current = self.selected.min(len - 1) as i32;
        self.selected = ((current + delta).rem_euclid(len as i32)) as usize;
    }

    /// The action for the current selection, if any.
    #[must_use]
    pub fn selected_action(&self) -> Option<ShellAction> {
        let filtered = self.filtered();
        filtered
            .get(self.selected)
            .map(|(index, _)| self.items[*index].action.clone())
    }

    pub fn reset(&mut self) {
        self.query.clear();
        self.selected = 0;
    }
}

// ---------------------------------------------------------------------------
// Exit / network status
// ---------------------------------------------------------------------------

/// The Tor/VPN exit shown in the pill.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExitInfo {
    /// e.g. "Tor", "WireGuard", "Direct".
    pub label: String,
    /// Exit IP, if known.
    pub ip: Option<String>,
    /// Exit country code, if known.
    pub country: Option<String>,
}

impl ExitInfo {
    #[must_use]
    pub fn direct() -> Self {
        Self {
            label: "Direct".to_string(),
            ip: None,
            country: None,
        }
    }

    /// One-line summary for the pill.
    #[must_use]
    pub fn summary(&self) -> String {
        match (&self.ip, &self.country) {
            (Some(ip), Some(country)) => format!("{} · {} · {}", self.label, country, ip),
            (Some(ip), None) => format!("{} · {}", self.label, ip),
            (None, Some(country)) => format!("{} · {}", self.label, country),
            (None, None) => self.label.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Shell state
// ---------------------------------------------------------------------------

/// Everything the shell remembers between frames.
#[derive(Debug, Clone)]
pub struct ShellState {
    pub palette: Palette,
    pub rail: RailState,
    pub zen: bool,
    pub split: SplitLayout,
    pub command: CommandPalette,
    pub palette_open: bool,
    pub quick_peek: Option<TabId>,
    pub url_input: String,
    pub url_focused: bool,
    pub ambient: [u8; 4],
    pub exit: ExitInfo,
    pub blocked: u32,
    pub security: SecurityState,
    pub media_chip: Option<String>,
    /// An honest, user-visible error line (e.g. a typed `EngineError`).
    pub status: Option<String>,
    /// Pointer position, used for Zen edge reveal.
    pub pointer: Option<Pos2>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            palette: OBSIDIAN,
            rail: RailState::default(),
            zen: false,
            split: SplitLayout::default(),
            command: CommandPalette::default(),
            palette_open: false,
            quick_peek: None,
            url_input: String::new(),
            url_focused: false,
            ambient: [0, 0, 0, 255],
            exit: ExitInfo::direct(),
            blocked: 0,
            security: SecurityState::Unknown,
            media_chip: None,
            status: None,
            pointer: None,
        }
    }
}

impl ShellState {
    /// Toggle Zen mode (Alt+Z).
    pub fn toggle_zen(&mut self) {
        self.zen = !self.zen;
        if self.zen {
            self.palette_open = false;
            self.rail.pinned = false;
            self.rail.hovered = false;
        }
    }

    /// True when the rail should be drawn this frame.
    #[must_use]
    pub fn rail_visible(&self) -> bool {
        if !self.zen {
            return true;
        }
        // In Zen, the rail only appears when the pointer is near the left edge.
        self.pointer
            .is_some_and(|p| p.x < self.rail.collapsed_width + 8.0)
    }

    /// True when the URL pill should be drawn this frame.
    #[must_use]
    pub fn pill_visible(&self, screen: Rect) -> bool {
        if !self.zen {
            return true;
        }
        self.pointer
            .is_some_and(|p| p.y < screen.min.y + 72.0)
    }

    /// The material for a panel, tinted by the page's ambient colour.
    #[must_use]
    pub fn material(&self) -> GlassMaterial {
        GlassMaterial::from_palette(&self.palette).with_ambient(self.ambient)
    }

    /// The raised material, for the palette and popovers.
    #[must_use]
    pub fn raised_material(&self) -> GlassMaterial {
        GlassMaterial::raised(&self.palette).with_ambient(self.ambient)
    }
}

// ---------------------------------------------------------------------------
// Shell data + output
// ---------------------------------------------------------------------------

/// Read-only engine state the shell renders.
#[derive(Debug, Clone, Copy)]
pub struct ShellData<'a> {
    pub tabs: &'a [TabState],
    pub active: Option<TabId>,
    pub containers: &'a [Container],
    pub workspaces: &'a [Workspace],
}

impl<'a> ShellData<'a> {
    #[must_use]
    pub fn new(tabs: &'a [TabState], active: Option<TabId>) -> Self {
        Self {
            tabs,
            active,
            containers: &[],
            workspaces: &[],
        }
    }

    #[must_use]
    pub fn with_containers(mut self, containers: &'a [Container]) -> Self {
        self.containers = containers;
        self
    }

    #[must_use]
    pub fn with_workspaces(mut self, workspaces: &'a [Workspace]) -> Self {
        self.workspaces = workspaces;
        self
    }

    #[must_use]
    pub fn tab(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|t| t.id == id)
    }

    #[must_use]
    pub fn container(&self, id: ContainerId) -> Option<&Container> {
        self.containers.iter().find(|c| c.id == id)
    }
}

/// What the shell produced this frame.
#[derive(Debug, Clone)]
pub struct ShellOutput {
    pub actions: Vec<ShellAction>,
    /// Where each page should be composited, in points.
    pub pane_rects: Vec<(TabId, Rect)>,
    /// Rectangles that need frosting, with their material.
    pub glass_panels: Vec<(Rect, GlassMaterial)>,
    /// The content area, excluding the rail.
    pub content_rect: Rect,
}

impl Default for ShellOutput {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            pane_rects: Vec::new(),
            glass_panels: Vec::new(),
            content_rect: Rect::NOTHING,
        }
    }
}

// ---------------------------------------------------------------------------
// Shell
// ---------------------------------------------------------------------------

/// Stateless renderer; all memory lives in [`ShellState`].
#[derive(Debug, Default, Clone, Copy)]
pub struct Shell;

impl Shell {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Draw the whole shell and return what the user asked for.
    pub fn ui(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        data: &ShellData<'_>,
    ) -> ShellOutput {
        let screen = ctx.content_rect();
        state.pointer = ctx.input(|i| i.pointer.hover_pos());
        let mut output = ShellOutput {
            content_rect: screen,
            ..Default::default()
        };

        // Keyboard shortcuts that belong to the shell.
        self.shortcuts(ctx, state, &mut output);

        // Rail.
        let rail_width = if state.rail_visible() {
            state.rail.width()
        } else {
            0.0
        };
        if state.rail_visible() {
            self.rail(ctx, state, data, screen, rail_width, &mut output);
        }
        output.content_rect = Rect::from_min_max(
            Pos2::new(screen.min.x + rail_width, screen.min.y),
            screen.max,
        );

        // Panes.
        self.panes(ctx, state, data, &mut output);

        // URL pill.
        if state.pill_visible(screen) {
            self.pill(ctx, state, data, output.content_rect, &mut output);
        }

        // Quick Peek.
        if let Some(tab) = state.quick_peek {
            self.quick_peek(ctx, state, data, tab, &mut output);
        }

        // Command palette.
        if state.palette_open {
            self.command_palette(ctx, state, data, &mut output);
        }

        // Status line.
        if let Some(status) = state.status.clone() {
            self.status_line(ctx, state, &status, &mut output);
        }

        output
    }

    fn shortcuts(&self, ctx: &egui::Context, state: &mut ShellState, output: &mut ShellOutput) {
        let (cmd_k, alt_z, cmd_t, cmd_w, cmd_r, cmd_l, esc) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::K),
                i.modifiers.alt && i.key_pressed(egui::Key::Z),
                i.modifiers.command && i.key_pressed(egui::Key::T),
                i.modifiers.command && i.key_pressed(egui::Key::W),
                i.modifiers.command && i.key_pressed(egui::Key::R),
                i.modifiers.command && i.key_pressed(egui::Key::L),
                i.key_pressed(egui::Key::Escape),
            )
        });

        if cmd_k {
            state.palette_open = !state.palette_open;
            if state.palette_open {
                state.command.reset();
                output.actions.push(ShellAction::OpenPalette);
            } else {
                output.actions.push(ShellAction::ClosePalette);
            }
        }
        if alt_z {
            state.toggle_zen();
            output.actions.push(ShellAction::ToggleZen);
        }
        if cmd_t {
            output.actions.push(ShellAction::NewTab);
        }
        if cmd_w {
            if let Some(active) = state.split.panes.first().copied() {
                output.actions.push(ShellAction::CloseTab(active));
            }
        }
        if cmd_r {
            output.actions.push(ShellAction::Reload);
        }
        if cmd_l {
            state.url_focused = true;
        }
        if esc {
            if state.palette_open {
                state.palette_open = false;
                output.actions.push(ShellAction::ClosePalette);
            } else if state.quick_peek.is_some() {
                state.quick_peek = None;
                output.actions.push(ShellAction::CloseQuickPeek);
            } else if state.zen {
                state.toggle_zen();
                output.actions.push(ShellAction::ToggleZen);
            }
        }
    }

    fn rail(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        data: &ShellData<'_>,
        screen: Rect,
        width: f32,
        output: &mut ShellOutput,
    ) {
        let rect = Rect::from_min_max(
            screen.min,
            Pos2::new(screen.min.x + width, screen.max.y),
        );
        let material = state.material();
        output.glass_panels.push((rect, material));

        let area = egui::Area::new(Id::unique("mirage-rail"))
            .fixed_pos(rect.min)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.set_min_height(screen.height());
                GlassSurface::new(material).show(ui, |ui| {
                    ui.set_width(width - material.padding * 2.0);
                    ui.vertical(|ui| {
                        // Pin / collapse.
                        let pin_label = if state.rail.pinned { "◧ pinned" } else { "◧ pin" };
                        if ui
                            .add(egui::Button::new(RichText::new(pin_label).size(12.0)).frame(false))
                            .clicked()
                        {
                            state.rail.toggle_pin();
                            output.actions.push(ShellAction::ToggleRailPin);
                        }
                        ui.add_space(6.0);

                        if ui
                            .add(egui::Button::new(
                                RichText::new("＋  New tab").color(state.palette.accent),
                            ))
                            .clicked()
                        {
                            output.actions.push(ShellAction::NewTab);
                        }
                        ui.add_space(8.0);

                        // Tabs.
                        egui::ScrollArea::vertical()
                            .max_height(screen.height() * 0.5)
                            .show(ui, |ui| {
                                for tab in data.tabs {
                                    let active = data.active == Some(tab.id);
                                    let title = if tab.title.is_empty() {
                                        tab.url
                                            .as_ref()
                                            .map_or_else(|| "New tab".to_string(), |u| u.to_string())
                                    } else {
                                        tab.title.clone()
                                    };
                                    let color = if active {
                                        state.palette.accent
                                    } else {
                                        state.palette.text
                                    };
                                    let label = if state.rail.is_expanded() {
                                        format!("{}  {}", container_glyph(tab.container), title)
                                    } else {
                                        container_glyph(tab.container).to_string()
                                    };
                                    let response = ui.add(
                                        egui::Button::new(
                                            RichText::new(truncate(&label, 26))
                                                .color(color)
                                                .size(13.0),
                                        )
                                        .frame(active),
                                    );
                                    if response.clicked() {
                                        output.actions.push(ShellAction::FocusTab(tab.id));
                                    }
                                    if response.secondary_clicked() {
                                        output.actions.push(ShellAction::CloseTab(tab.id));
                                    }
                                }
                            });

                        ui.add_space(8.0);
                        ui.separator();

                        // Workspaces.
                        for workspace in data.workspaces {
                            let label = format!("◫  {}", workspace.name);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(truncate(&label, 24))
                                            .color(state.palette.text_dim)
                                            .size(12.0),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                output.actions.push(ShellAction::FocusTab(TabId::new(
                                    workspace.id.raw(),
                                )));
                            }
                        }

                        ui.add_space(8.0);
                        ui.separator();

                        // Split view.
                        ui.horizontal(|ui| {
                            for count in 1..=4usize {
                                let selected = state.split.count() == count;
                                let text = RichText::new(format!("{count}"))
                                    .size(12.0)
                                    .color(if selected {
                                        state.palette.accent
                                    } else {
                                        state.palette.text_dim
                                    });
                                if ui.add(egui::Button::new(text).frame(selected)).clicked() {
                                    output.actions.push(ShellAction::SetSplit(count));
                                }
                            }
                        });

                        ui.add_space(6.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("⌥Z  Zen").color(state.palette.text_dim).size(12.0),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            state.toggle_zen();
                            output.actions.push(ShellAction::ToggleZen);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("⌘K  Commands")
                                        .color(state.palette.text_dim)
                                        .size(12.0),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            state.palette_open = true;
                            state.command.reset();
                            output.actions.push(ShellAction::OpenPalette);
                        }
                    });
                });
            });

        // Hover detection for hover-expand.
        let response = ctx.input(|i| i.pointer.hover_pos());
        state.rail.hovered = response.is_some_and(|p| rect.contains(p));
        let _ = area;
    }

    fn panes(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        data: &ShellData<'_>,
        output: &mut ShellOutput,
    ) {
        let content = output.content_rect;
        // Leave room for the floating pill.
        let top_inset = if state.zen { 8.0 } else { 64.0 };
        let area = Rect::from_min_max(
            Pos2::new(content.min.x + 8.0, content.min.y + top_inset),
            Pos2::new(content.max.x - 8.0, content.max.y - 8.0),
        );
        if area.width() <= 0.0 || area.height() <= 0.0 {
            return;
        }

        let rects = state.split.rects(area);
        for (index, rect) in rects.iter().enumerate() {
            if let Some(tab) = state.split.panes.get(index).copied() {
                output.pane_rects.push((tab, *rect));
            }
        }

        // Dividers.
        let dividers = state.split.divider_rects(area);
        for (index, divider) in dividers.iter().enumerate() {
            let response = ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| divider.expand(2.0).contains(p));
            let cursor = match state.split.orientation {
                SplitOrientation::Horizontal => egui::CursorIcon::ResizeHorizontal,
                SplitOrientation::Vertical => egui::CursorIcon::ResizeVertical,
            };
            if response {
                ctx.set_cursor_icon(cursor);
            }
            let id = Id::unique(("mirage-divider", index));
            let drag = egui::Area::new(id)
                .fixed_pos(divider.min)
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let sense = Sense::drag();
                    let (rect, response) =
                        ui.allocate_exact_size(divider.size(), sense);
                    if response.hovered() || response.dragged() {
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::same(2),
                            state.palette.accent.gamma_multiply(0.55),
                        );
                    }
                    response.drag_delta()
                })
                .inner;
            let delta = match state.split.orientation {
                SplitOrientation::Horizontal => drag.x,
                SplitOrientation::Vertical => drag.y,
            };
            if delta.abs() > 0.0 {
                state.split.drag_divider(index, delta, area);
            }
        }

        // Empty-state hint when there are no tabs.
        if state.split.panes.is_empty() {
            egui::Area::new(Id::unique("mirage-empty"))
                .fixed_pos(area.center() - Vec2::new(120.0, 20.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new("No tabs — press ⌘T")
                            .color(state.palette.text_dim)
                            .size(15.0),
                    );
                });
        }

        let _ = data;
    }

    fn pill(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        data: &ShellData<'_>,
        content: Rect,
        output: &mut ShellOutput,
    ) {
        let width = (content.width() * 0.62).clamp(360.0, 880.0);
        let rect = Rect::from_min_size(
            Pos2::new(content.center().x - width / 2.0, content.min.y + 10.0),
            Vec2::new(width, 44.0),
        );
        let material = state.material();
        output.glass_panels.push((rect, material));

        egui::Area::new(Id::unique("mirage-pill"))
            .fixed_pos(rect.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_width(width);
                GlassSurface::new(material).show(ui, |ui| {
                    ui.set_width(width - material.padding * 2.0);
                    ui.horizontal(|ui| {
                        // Security indicator.
                        let (glyph, color, tip) = security_badge(state.security);
                        ui.label(RichText::new(glyph).color(color).size(14.0))
                            .on_hover_text(tip);

                        // Blocked count.
                        if state.blocked > 0 {
                            ui.label(
                                RichText::new(format!("⛨ {}", state.blocked))
                                    .color(state.palette.ok)
                                    .size(12.0),
                            )
                            .on_hover_text(format!("{} requests blocked", state.blocked));
                        }

                        // URL field.
                        let field_width = (width - 260.0).max(120.0);
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut state.url_input)
                                .id(Id::unique("mirage-url"))
                                .desired_width(field_width)
                                .hint_text("Search or enter address")
                                .font(egui::TextStyle::Monospace),
                        );
                        if response.gained_focus() {
                            state.url_focused = true;
                        }
                        if response.lost_focus() {
                            state.url_focused = false;
                            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                let text = state.url_input.trim().to_string();
                                if !text.is_empty() {
                                    output.actions.push(ShellAction::Navigate(text));
                                }
                            }
                        }

                        // Media chip.
                        if let Some(chip) = state.media_chip.clone() {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!("▶ {chip}"))
                                            .color(state.palette.accent)
                                            .size(12.0),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                output.actions.push(ShellAction::ToggleDevTools);
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            // Rotate exit.
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("⟳").color(state.palette.text_dim).size(14.0),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("Rotate exit node")
                                .clicked()
                            {
                                output.actions.push(ShellAction::RotateExit);
                            }
                            ui.label(
                                RichText::new(state.exit.summary())
                                    .color(exit_color(&state.exit, &state.palette))
                                    .size(11.0),
                            )
                            .on_hover_text("Current network exit");
                        });
                    });
                });
            });

        // Container badge under the pill.
        if let Some(active) = data.active {
            if let Some(tab) = data.tab(active) {
                if let Some(container) = data.container(tab.container) {
                    let badge = Rect::from_min_size(
                        Pos2::new(rect.min.x, rect.max.y + 6.0),
                        Vec2::new(180.0, 20.0),
                    );
                    egui::Area::new(Id::unique("mirage-container-badge"))
                        .fixed_pos(badge.min)
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            let color = Color32::from_rgba_unmultiplied(
                                container.color.0,
                                container.color.1,
                                container.color.2,
                                container.color.3,
                            );
                            ui.label(
                                RichText::new(format!("◉ {}", container.name))
                                    .color(color)
                                    .size(11.0),
                            )
                            .on_hover_text(format!(
                                "container {} · storage {}",
                                container.id, container.storage_key
                            ));
                        });
                }
            }
        }
    }

    fn quick_peek(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        data: &ShellData<'_>,
        tab: TabId,
        output: &mut ShellOutput,
    ) {
        let screen = ctx.content_rect();
        let rect = Rect::from_center_size(screen.center(), Vec2::new(520.0, 300.0));
        let material = state.raised_material();
        output.glass_panels.push((rect, material));

        egui::Area::new(Id::unique("mirage-quick-peek"))
            .fixed_pos(rect.min)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.set_width(rect.width());
                GlassSurface::new(material).show(ui, |ui| {
                    ui.set_width(rect.width() - material.padding * 2.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Quick Peek")
                                .color(state.palette.text_dim)
                                .size(11.0),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new("✕").frame(false))
                                .clicked()
                            {
                                output.actions.push(ShellAction::CloseQuickPeek);
                            }
                        });
                    });
                    match data.tab(tab) {
                        Some(tab_state) => {
                            ui.label(
                                RichText::new(if tab_state.title.is_empty() {
                                    "Untitled"
                                } else {
                                    &tab_state.title
                                })
                                .color(state.palette.text)
                                .size(18.0),
                            );
                            if let Some(url) = &tab_state.url {
                                ui.label(
                                    RichText::new(url.as_str())
                                        .color(state.palette.text_dim)
                                        .size(12.0),
                                );
                            }
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui.button("Switch to tab").clicked() {
                                    output.actions.push(ShellAction::FocusTab(tab));
                                    output.actions.push(ShellAction::CloseQuickPeek);
                                }
                                if ui.button("Hibernate").clicked() {
                                    output.actions.push(ShellAction::HibernateTab(tab));
                                }
                            });
                        }
                        None => {
                            ui.label(
                                RichText::new("That tab is gone.")
                                    .color(state.palette.danger)
                                    .size(14.0),
                            );
                        }
                    }
                });
            });
    }

    fn command_palette(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        data: &ShellData<'_>,
        output: &mut ShellOutput,
    ) {
        // Rebuild the item list from live state.
        state.command.set_items(build_items(state, data));

        let screen = ctx.content_rect();
        let rect = Rect::from_min_size(
            Pos2::new(screen.center().x - 320.0, screen.min.y + 96.0),
            Vec2::new(640.0, 420.0),
        );
        let material = state.raised_material();
        output.glass_panels.push((rect, material));

        egui::Area::new(Id::unique("mirage-command-palette"))
            .fixed_pos(rect.min)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.set_width(rect.width());
                GlassSurface::new(material).show(ui, |ui| {
                    ui.set_width(rect.width() - material.padding * 2.0);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut state.command.query)
                            .id(Id::unique("mirage-command-query"))
                            .desired_width(f32::INFINITY)
                            .hint_text("Jump to a tab, workspace, container or command…"),
                    );
                    response.request_focus();

                    let (up, down, enter) = ui.input(|i| {
                        (
                            i.key_pressed(egui::Key::ArrowUp),
                            i.key_pressed(egui::Key::ArrowDown),
                            i.key_pressed(egui::Key::Enter),
                        )
                    });
                    if up {
                        state.command.move_selection(-1);
                    }
                    if down {
                        state.command.move_selection(1);
                    }
                    if enter {
                        if let Some(action) = state.command.selected_action() {
                            output.actions.push(action);
                            state.palette_open = false;
                        }
                    }

                    ui.add_space(6.0);
                    let filtered = state.command.filtered();
                    if filtered.is_empty() {
                        ui.label(
                            RichText::new("No matches")
                                .color(state.palette.text_dim)
                                .size(13.0),
                        );
                    }
                    egui::ScrollArea::vertical()
                        .max_height(rect.height() - 110.0)
                        .show(ui, |ui| {
                            for (rank, (index, _score)) in filtered.iter().enumerate() {
                                let item = &state.command.items[*index];
                                let selected = rank == state.command.selected;
                                let color = if selected {
                                    state.palette.accent
                                } else {
                                    state.palette.text
                                };
                                let text = format!(
                                    "{}  {}",
                                    item.kind.glyph(),
                                    item.label
                                );
                                let response = ui.add(
                                    egui::Button::new(
                                        RichText::new(text).color(color).size(13.0),
                                    )
                                    .frame(selected),
                                );
                                if response.clicked() {
                                    output.actions.push(item.action.clone());
                                    state.palette_open = false;
                                }
                                if !item.hint.is_empty() {
                                    ui.label(
                                        RichText::new(format!("    {}", item.hint))
                                            .color(state.palette.text_dim)
                                            .size(10.0),
                                    );
                                }
                            }
                        });
                });
            });
    }

    fn status_line(
        &self,
        ctx: &egui::Context,
        state: &mut ShellState,
        status: &str,
        output: &mut ShellOutput,
    ) {
        let screen = ctx.content_rect();
        let rect = Rect::from_min_size(
            Pos2::new(screen.min.x + 16.0, screen.max.y - 34.0),
            Vec2::new((screen.width() - 32.0).min(720.0), 26.0),
        );
        egui::Area::new(Id::unique("mirage-status"))
            .fixed_pos(rect.min)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(status)
                            .color(state.palette.danger)
                            .size(12.0),
                    );
                    if ui
                        .add(egui::Button::new("✕").frame(false))
                        .clicked()
                    {
                        state.status = None;
                    }
                });
            });
        let _ = output;
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn build_items(state: &ShellState, data: &ShellData<'_>) -> Vec<CommandItem> {
    let mut items = Vec::new();
    for tab in data.tabs {
        items.push(CommandItem {
            kind: ItemKind::Tab,
            label: if tab.title.is_empty() {
                tab.url
                    .as_ref()
                    .map_or_else(|| format!("Tab {}", tab.id.raw()), |u| u.to_string())
            } else {
                tab.title.clone()
            },
            hint: tab.url.as_ref().map(|u| u.to_string()).unwrap_or_default(),
            action: ShellAction::FocusTab(tab.id),
        });
    }
    for workspace in data.workspaces {
        items.push(CommandItem {
            kind: ItemKind::Workspace,
            label: workspace.name.clone(),
            hint: format!("workspace {}", workspace.id),
            action: ShellAction::FocusTab(TabId::new(workspace.id.raw())),
        });
    }
    for container in data.containers {
        items.push(CommandItem {
            kind: ItemKind::Container,
            label: container.name.clone(),
            hint: format!("container {} · {}", container.id, container.storage_key),
            action: ShellAction::NewTab,
        });
    }
    let commands: [(&str, &str, ShellAction); 10] = [
        ("New tab", "⌘T", ShellAction::NewTab),
        ("Reload", "⌘R", ShellAction::Reload),
        ("Reload bypassing cache", "⇧⌘R", ShellAction::ReloadBypassCache),
        ("Back", "⌘[", ShellAction::Back),
        ("Forward", "⌘]", ShellAction::Forward),
        ("Stop loading", "Esc", ShellAction::Stop),
        ("Toggle Zen mode", "⌥Z", ShellAction::ToggleZen),
        ("Split view: 2 panes", "", ShellAction::SetSplit(2)),
        ("Split view: 4 panes", "", ShellAction::SetSplit(4)),
        ("Developer tools", "⌥⌘I", ShellAction::ToggleDevTools),
    ];
    for (label, hint, action) in commands {
        items.push(CommandItem {
            kind: ItemKind::Command,
            label: label.to_string(),
            hint: hint.to_string(),
            action,
        });
    }
    let _ = state;
    items
}

fn container_glyph(id: ContainerId) -> &'static str {
    match id.raw() % 4 {
        0 => "◉",
        1 => "◎",
        2 => "◍",
        _ => "❂",
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn security_badge(state: SecurityState) -> (&'static str, Color32, &'static str) {
    match state {
        SecurityState::Secure => (
            "🔒",
            Color32::from_rgb(0x7A, 0xE0, 0xC0),
            "Connection is encrypted (HTTPS)",
        ),
        SecurityState::Insecure => (
            "⚠",
            Color32::from_rgb(0xF8, 0xC4, 0x6A),
            "Connection is not encrypted (HTTP)",
        ),
        SecurityState::Local => (
            "◍",
            Color32::from_rgb(0x8B, 0x93, 0xA8),
            "Local or internal page",
        ),
        SecurityState::Unknown => (
            "◌",
            Color32::from_rgb(0x8B, 0x93, 0xA8),
            "Security state unknown",
        ),
    }
}

fn exit_color(exit: &ExitInfo, palette: &Palette) -> Color32 {
    if exit.label.eq_ignore_ascii_case("direct") {
        palette.text_dim
    } else {
        palette.ok
    }
}

/// Draw a thin focus ring, used by tests to assert the palette is applied.
pub fn focus_ring(rect: Rect, palette: &Palette) -> egui::Shape {
    egui::Shape::rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.5, palette.accent),
        StrokeKind::Outside,
    )
}

/// The font used for the URL pill.
#[must_use]
pub fn pill_font() -> FontId {
    FontId::monospace(13.0)
}

/// Alignment helper for the pill's right-hand cluster.
#[must_use]
pub fn pill_align() -> Align2 {
    Align2::RIGHT_CENTER
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u64) -> TabId {
        TabId::new(id)
    }

    fn area() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(1000.0, 600.0))
    }

    #[test]
    fn fuzzy_matches_subsequences() {
        assert!(fuzzy_score("gtb", "Go to bed").is_some());
        assert!(fuzzy_score("zzz", "Go to bed").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }

    #[test]
    fn fuzzy_prefers_prefix_and_word_starts() {
        let prefix = fuzzy_score("git", "git status").unwrap();
        let middle = fuzzy_score("git", "legitimate").unwrap();
        assert!(prefix > middle, "{prefix} should beat {middle}");
    }

    #[test]
    fn fuzzy_is_case_insensitive() {
        assert!(fuzzy_score("GITHUB", "github.com").is_some());
        assert!(fuzzy_score("github", "GITHUB.COM").is_some());
    }

    #[test]
    fn fuzzy_rejects_longer_queries() {
        assert!(fuzzy_score("abcdef", "abc").is_none());
    }

    #[test]
    fn palette_filters_and_orders() {
        let mut palette = CommandPalette::default();
        palette.set_items(vec![
            CommandItem {
                kind: ItemKind::Tab,
                label: "GitHub".into(),
                hint: "github.com".into(),
                action: ShellAction::FocusTab(tab(1)),
            },
            CommandItem {
                kind: ItemKind::Tab,
                label: "Docs".into(),
                hint: "docs.rs".into(),
                action: ShellAction::FocusTab(tab(2)),
            },
        ]);
        palette.query = "hub".into();
        let filtered = palette.filtered();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, 0);
        assert_eq!(palette.selected_action(), Some(ShellAction::FocusTab(tab(1))));
    }

    #[test]
    fn palette_selection_wraps() {
        let mut palette = CommandPalette::default();
        palette.set_items(vec![
            CommandItem {
                kind: ItemKind::Command,
                label: "a".into(),
                hint: String::new(),
                action: ShellAction::NewTab,
            },
            CommandItem {
                kind: ItemKind::Command,
                label: "b".into(),
                hint: String::new(),
                action: ShellAction::Reload,
            },
        ]);
        palette.move_selection(1);
        assert_eq!(palette.selected, 1);
        palette.move_selection(1);
        assert_eq!(palette.selected, 0, "wraps to the top");
        palette.move_selection(-1);
        assert_eq!(palette.selected, 1, "wraps to the bottom");
    }

    #[test]
    fn palette_with_no_matches_has_no_action() {
        let mut palette = CommandPalette::default();
        palette.set_items(vec![CommandItem {
            kind: ItemKind::Command,
            label: "Reload".into(),
            hint: String::new(),
            action: ShellAction::Reload,
        }]);
        palette.query = "qqqq".into();
        assert!(palette.filtered().is_empty());
        assert_eq!(palette.selected_action(), None);
    }

    #[test]
    fn split_single_pane_fills_the_area() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1)]);
        let rects = split.rects(area());
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0], area());
    }

    #[test]
    fn split_two_panes_are_equal_and_gapped() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1), tab(2)]);
        let rects = split.rects(area());
        assert_eq!(rects.len(), 2);
        assert!((rects[0].width() - rects[1].width()).abs() < 0.01);
        assert!((rects[1].min.x - rects[0].max.x - split.gap).abs() < 0.01);
        assert_eq!(rects[1].max.x, area().max.x);
    }

    #[test]
    fn split_four_panes_tile_without_overlap() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1), tab(2), tab(3), tab(4)]);
        let rects = split.rects(area());
        assert_eq!(rects.len(), 4);
        for pair in rects.windows(2) {
            assert!(pair[0].max.x <= pair[1].min.x);
        }
        assert_eq!(rects[3].max.x, area().max.x);
    }

    #[test]
    fn split_vertical_stacks_panes() {
        let mut split = SplitLayout::default();
        split.orientation = SplitOrientation::Vertical;
        split.set_panes(vec![tab(1), tab(2)]);
        let rects = split.rects(area());
        assert!(rects[0].max.y <= rects[1].min.y);
        assert_eq!(rects[1].max.y, area().max.y);
    }

    #[test]
    fn divider_drag_moves_the_boundary() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1), tab(2)]);
        let before = split.rects(area())[0].width();
        let applied = split.drag_divider(0, 100.0, area());
        assert!((applied - 100.0).abs() < 0.01);
        let after = split.rects(area())[0].width();
        assert!((after - before - 100.0).abs() < 0.5);
        assert!((split.fractions.iter().sum::<f32>() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn divider_drag_clamps_at_the_minimum() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1), tab(2)]);
        // Try to collapse the left pane entirely.
        split.drag_divider(0, -10_000.0, area());
        assert!((split.fractions[0] - split.min_fraction).abs() < 1e-5);
        assert!((split.fractions.iter().sum::<f32>() - 1.0).abs() < 1e-5);

        // And the other way.
        split.drag_divider(0, 10_000.0, area());
        assert!((split.fractions[1] - split.min_fraction).abs() < 1e-5);
    }

    #[test]
    fn divider_drag_past_the_end_is_a_no_op() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1), tab(2)]);
        assert_eq!(split.drag_divider(1, 50.0, area()), 0.0);
    }

    #[test]
    fn set_count_pads_with_existing_tabs() {
        let mut split = SplitLayout::default();
        split.set_panes(vec![tab(1)]);
        split.set_count(3, &[tab(1), tab(2), tab(3), tab(4)]);
        assert_eq!(split.panes, vec![tab(1), tab(2), tab(3)]);
        assert_eq!(split.fractions.len(), 3);
    }

    #[test]
    fn set_count_is_capped_at_four() {
        let mut split = SplitLayout::default();
        split.set_count(9, &[tab(1), tab(2), tab(3), tab(4), tab(5)]);
        assert_eq!(split.count(), 4);
    }

    #[test]
    fn rail_expands_on_hover_and_pin() {
        let mut rail = RailState::default();
        assert_eq!(rail.width(), rail.collapsed_width);
        rail.hovered = true;
        assert_eq!(rail.width(), rail.expanded_width);
        rail.hovered = false;
        rail.toggle_pin();
        assert!(rail.pinned);
        assert_eq!(rail.width(), rail.expanded_width);
        rail.toggle_pin();
        assert_eq!(rail.width(), rail.collapsed_width);
    }

    #[test]
    fn zen_hides_the_rail_until_the_edge_is_hovered() {
        let mut state = ShellState::default();
        assert!(state.rail_visible());
        state.toggle_zen();
        assert!(state.zen);
        state.pointer = Some(Pos2::new(400.0, 300.0));
        assert!(!state.rail_visible());
        state.pointer = Some(Pos2::new(4.0, 300.0));
        assert!(state.rail_visible());
    }

    #[test]
    fn zen_hides_the_pill_until_the_top_is_hovered() {
        let mut state = ShellState::default();
        let screen = area();
        assert!(state.pill_visible(screen));
        state.toggle_zen();
        state.pointer = Some(Pos2::new(500.0, 400.0));
        assert!(!state.pill_visible(screen));
        state.pointer = Some(Pos2::new(500.0, 20.0));
        assert!(state.pill_visible(screen));
    }

    #[test]
    fn zen_closes_the_command_palette() {
        let mut state = ShellState::default();
        state.palette_open = true;
        state.toggle_zen();
        assert!(!state.palette_open);
        assert!(state.zen);
    }

    #[test]
    fn exit_summary_reads_naturally() {
        assert_eq!(ExitInfo::direct().summary(), "Direct");
        let exit = ExitInfo {
            label: "Tor".into(),
            ip: Some("185.220.101.4".into()),
            country: Some("NL".into()),
        };
        assert_eq!(exit.summary(), "Tor · NL · 185.220.101.4");
    }

    #[test]
    fn material_carries_the_ambient_tint() {
        let mut state = ShellState::default();
        let plain = state.material();
        state.ambient = [240, 60, 60, 255];
        let tinted = state.material();
        assert!(tinted.tint[0] > plain.tint[0]);
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("日本語のテキスト", 3), "日本…");
    }

    #[test]
    fn security_badges_are_distinct() {
        let secure = security_badge(SecurityState::Secure);
        let insecure = security_badge(SecurityState::Insecure);
        assert_ne!(secure.0, insecure.0);
        assert_ne!(secure.1, insecure.1);
    }

    #[test]
    fn build_items_includes_tabs_containers_and_commands() {
        let state = ShellState::default();
        let tabs = vec![TabState::empty(tab(1), ContainerId::new(1))];
        let containers = vec![Container::new(
            ContainerId::new(1),
            "Personal",
            mirage_core::ContainerKind::Personal,
            mirage_core::Rgba::DEFAULT,
        )];
        let data = ShellData::new(&tabs, Some(tab(1))).with_containers(&containers);
        let items = build_items(&state, &data);
        assert!(items.iter().any(|i| i.kind == ItemKind::Tab));
        assert!(items.iter().any(|i| i.kind == ItemKind::Container));
        assert!(items.iter().any(|i| i.kind == ItemKind::Command));
        assert!(items.iter().any(|i| i.label == "Toggle Zen mode"));
    }
}
