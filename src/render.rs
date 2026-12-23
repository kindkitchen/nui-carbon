use crate::activities::{format_pi_badge, ActiveToast, NotificationEntry};
use crate::decoration::{EffectiveDecoration, IconSet};
use crate::git_worker::GitStatusWorker;
use crate::lua_plugin::{LuaDrawPrimitive, LuaPluginEngine};
use crate::model::*;
use crate::pty::RuntimeTerminal;
use crate::search::*;
use crate::vt_stream::{vt100_cell_style, TerminalEmulator};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};
use std::collections::{BTreeMap, BTreeSet};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone)]
pub struct SplitDividerHit {
    pub window_idx_0: usize,
    pub split_idx: usize,
    pub path: Vec<bool>,
    pub axis: SplitAxis,
    pub container_rect: Rect,
    pub divider_rect: Rect,
}

#[derive(Debug, Clone)]
pub struct PaneHitBox {
    pub pane_uid: u64,
    pub terminal_id: String,
    pub outer_rect: Rect,
    pub inner_rect: Rect,
    pub pi_badge_rect: Option<(Rect, String)>,
}

#[derive(Debug, Clone)]
pub struct DrawerHitBox {
    pub edge: Edge,
    pub rect: Rect,
    pub resize_border_rect: Rect,
    pub global_rect: Rect,
    pub content_rect: Rect,
    pub local_rect: Rect,
}

#[derive(Debug, Clone, Default)]
pub struct ViewerHitMap {
    pub panes: Vec<PaneHitBox>,
    pub split_dividers: Vec<SplitDividerHit>,
    pub drawers: Vec<DrawerHitBox>,
    pub toast_rect: Option<(Rect, String, Option<u64>)>,
}

#[derive(Debug, Clone)]
pub struct FrozenLine {
    pub cells: Vec<(String, Style)>,
    pub plain: String,
}

#[derive(Debug, Clone)]
pub struct ActiveVimcpBuffer {
    pub kind: VimcpKind,
    pub lines: Vec<FrozenLine>,
    pub cols: u16,
    pub cursor_x: u16,
    pub cursor_y: usize,
    pub viewport_top: usize,
    pub anchor: Option<(u16, usize)>,
    pub rectangular: bool,
}

impl ActiveVimcpBuffer {
    pub fn from_ratatui_buffer(buf: &Buffer, rectangular: bool, kind: VimcpKind) -> Self {
        let mut lines = Vec::with_capacity(buf.area.height as usize);
        for y in 0..buf.area.height {
            let mut cells = Vec::with_capacity(buf.area.width as usize);
            let mut plain = String::new();
            for x in 0..buf.area.width {
                let c = &buf[(buf.area.x + x, buf.area.y + y)];
                let sym = c.symbol().to_string();
                plain.push_str(&sym);
                cells.push((sym, c.style()));
            }
            lines.push(FrozenLine { cells, plain });
        }
        let cx = buf.area.width / 2;
        let cy = (buf.area.height / 2) as usize;
        Self {
            kind,
            lines,
            cols: buf.area.width.max(1),
            cursor_x: cx,
            cursor_y: cy,
            viewport_top: 0,
            anchor: if rectangular { Some((cx, cy)) } else { None },
            rectangular,
        }
    }

    pub fn from_terminal_emulator(emu: &mut TerminalEmulator, view_rows: u16) -> Self {
        let raw_lines = emu.collect_all_lines_with_scrollback();
        let (_, cols) = emu.size();
        let mut lines = Vec::with_capacity(raw_lines.len());
        for line in raw_lines {
            let mut cells = Vec::with_capacity(cols as usize);
            for g in line.graphemes(true) {
                let w = UnicodeWidthStr::width(g).max(1);
                cells.push((g.to_string(), Style::default()));
                for _ in 1..w {
                    cells.push((" ".to_string(), Style::default()));
                }
            }
            while cells.len() < cols as usize {
                cells.push((" ".to_string(), Style::default()));
            }
            cells.truncate(cols as usize);
            lines.push(FrozenLine { cells, plain: line });
        }
        if lines.is_empty() {
            lines.push(FrozenLine {
                cells: vec![(" ".to_string(), Style::default()); cols as usize],
                plain: String::new(),
            });
        }
        let last_y = lines.len().saturating_sub(1);
        let vtop = lines.len().saturating_sub(view_rows as usize);
        Self {
            kind: VimcpKind::Terminal,
            lines,
            cols: cols.max(1),
            cursor_x: 0,
            cursor_y: last_y,
            viewport_top: vtop,
            anchor: None,
            rectangular: false,
        }
    }

    pub fn is_selected(&self, x: u16, y: usize) -> bool {
        let Some((ax, ay)) = self.anchor else {
            return false;
        };
        if self.rectangular {
            let min_x = ax.min(self.cursor_x);
            let max_x = ax.max(self.cursor_x);
            let min_y = ay.min(self.cursor_y);
            let max_y = ay.max(self.cursor_y);
            (min_x..=max_x).contains(&x) && (min_y..=max_y).contains(&y)
        } else {
            let ((sx, sy), (ex, ey)) = if (ay, ax) <= (self.cursor_y, self.cursor_x) {
                ((ax, ay), (self.cursor_x, self.cursor_y))
            } else {
                ((self.cursor_x, self.cursor_y), (ax, ay))
            };
            if y < sy || y > ey {
                return false;
            }
            if sy == ey {
                x >= sx && x <= ex
            } else if y == sy {
                x >= sx
            } else if y == ey {
                x <= ex
            } else {
                true
            }
        }
    }

    pub fn extract_selected_text(&self) -> String {
        let Some((ax, ay)) = self.anchor else {
            return self
                .lines
                .get(self.cursor_y)
                .map(|l| l.plain.trim_end().to_string())
                .unwrap_or_default();
        };
        if self.rectangular {
            let min_x = ax.min(self.cursor_x) as usize;
            let max_x = ax.max(self.cursor_x) as usize;
            let min_y = ay.min(self.cursor_y);
            let max_y = ay.max(self.cursor_y).min(self.lines.len().saturating_sub(1));
            let mut out = Vec::new();
            for row in self.lines.iter().take(max_y + 1).skip(min_y) {
                let mut s = String::new();
                let col_end = max_x.min(row.cells.len().saturating_sub(1));
                if min_x <= col_end && min_x < row.cells.len() {
                    for cell in &row.cells[min_x..=col_end] {
                        s.push_str(&cell.0);
                    }
                }
                out.push(s.trim_end().to_string());
            }
            out.join("\n")
        } else {
            let ((sx, sy), (ex, ey)) = if (ay, ax) <= (self.cursor_y, self.cursor_x) {
                ((ax as usize, ay), (self.cursor_x as usize, self.cursor_y))
            } else {
                ((self.cursor_x as usize, self.cursor_y), (ax as usize, ay))
            };
            let max_y = ey.min(self.lines.len().saturating_sub(1));
            let mut out = Vec::new();
            for (y, row) in self.lines.iter().enumerate().take(max_y + 1).skip(sy) {
                let start = if y == sy { sx } else { 0 };
                let end = if y == max_y {
                    ex.min(row.cells.len().saturating_sub(1))
                } else {
                    row.cells.len().saturating_sub(1)
                };
                if start <= end && start < row.cells.len() {
                    let mut s = String::new();
                    for cell in &row.cells[start..=end] {
                        s.push_str(&cell.0);
                    }
                    out.push(s.trim_end().to_string());
                } else {
                    out.push(String::new());
                }
            }
            out.join("\n")
        }
    }
}

/// Grapheme-aware inline text editor used for rename (`r`), cascading add (`a`), and filter prompts.
#[derive(Debug, Clone, Default)]
pub struct GraphemeEditor {
    pub text: String,
    pub cursor_grapheme: usize,
}

impl GraphemeEditor {
    pub fn new(initial: &str) -> Self {
        let count = initial.graphemes(true).count();
        Self {
            text: initial.to_string(),
            cursor_grapheme: count,
        }
    }

    pub fn insert_str(&mut self, s: &str) {
        let graphemes: Vec<&str> = self.text.graphemes(true).collect();
        let idx = self.cursor_grapheme.min(graphemes.len());
        let mut out = String::with_capacity(self.text.len() + s.len());
        for g in &graphemes[..idx] {
            out.push_str(g);
        }
        out.push_str(s);
        for g in &graphemes[idx..] {
            out.push_str(g);
        }
        self.text = out;
        self.cursor_grapheme = idx + s.graphemes(true).count();
    }

    pub fn backspace(&mut self) {
        if self.cursor_grapheme == 0 {
            return;
        }
        let mut graphemes: Vec<&str> = self.text.graphemes(true).collect();
        let idx = self.cursor_grapheme.min(graphemes.len());
        if idx > 0 {
            graphemes.remove(idx - 1);
            self.cursor_grapheme = idx - 1;
            self.text = graphemes.concat();
        }
    }

    pub fn delete(&mut self) {
        let mut graphemes: Vec<&str> = self.text.graphemes(true).collect();
        if self.cursor_grapheme < graphemes.len() {
            graphemes.remove(self.cursor_grapheme);
            self.text = graphemes.concat();
        }
    }

    pub fn move_left(&mut self) {
        self.cursor_grapheme = self.cursor_grapheme.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.text.graphemes(true).count();
        if self.cursor_grapheme < len {
            self.cursor_grapheme += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_grapheme = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_grapheme = self.text.graphemes(true).count();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor_grapheme = 0;
    }
}

#[derive(Debug, Clone)]
pub enum PromptPurpose {
    RenamePane { pane_uid: u64 },
    RenameNavItem {
        level: HierarchyLevel,
        session_idx: usize,
        ws_idx: usize,
        win_idx: usize,
        pane_idx: usize,
    },
    AddNavCascade {
        level: HierarchyLevel,
        session_idx: usize,
        ws_idx: usize,
        win_idx: usize,
        cwd: String,
    },
    AddDrawerTab {
        edge: Edge,
        row: DrawerRow,
    },
    RenameDrawerTab {
        edge: Edge,
        row: DrawerRow,
    },
}

#[derive(Debug, Clone)]
pub struct ActivePrompt {
    pub label: String,
    pub editor: GraphemeEditor,
    pub purpose: PromptPurpose,
}

#[derive(Debug, Clone)]
pub struct MouseDragSelection {
    pub terminal_key: (String, String), // (session_id, terminal_id)
    pub pane_rect: Rect,
    pub start: (u16, u16),
    pub current: (u16, u16),
    pub frozen_lines: Vec<FrozenLine>,
    pub scroll_offset: usize,
}

pub struct RenderViewContext<'a> {
    pub cols: u16,
    pub rows: u16,
    pub mode: ClientMode,
    pub passthrough: bool,
    pub split_prefix_pending: bool,
    pub presence: &'a ClientPresence,
    pub decoration: &'a EffectiveDecoration,
    pub lua_engine: Option<&'a LuaPluginEngine>,
    pub all_sessions: &'a [SessionState],
    pub runtime_terminals: &'a mut BTreeMap<(String, String), RuntimeTerminal>,
    pub scroll_offsets: &'a BTreeMap<(String, String), usize>,
    pub welcome_panes: &'a BTreeSet<u64>,
    pub notifications: &'a [NotificationEntry],
    pub notif_cursor: usize,
    pub toast: Option<&'a ActiveToast>,
    pub prompt: Option<&'a ActivePrompt>,
    pub help_filter: &'a str,
    pub help_filtering: bool,
    pub help_scroll: usize,
    pub vimcp_buf: Option<&'a ActiveVimcpBuffer>,
    pub mouse_drag: Option<&'a MouseDragSelection>,
    pub editor_emu: Option<&'a mut TerminalEmulator>,
    pub git_worker: Option<&'a GitStatusWorker>,
}

pub struct RenderedClientFrame {
    pub buffer: Buffer,
    pub cursor: Option<(u16, u16)>,
    pub title: Option<String>,
    pub hit_map: ViewerHitMap,
}

pub fn render_client_frame(ctx: &mut RenderViewContext<'_>) -> RenderedClientFrame {
    let full_area = Rect::new(0, 0, ctx.cols.max(1), ctx.rows.max(1));
    let mut buf = Buffer::empty(full_area);
    let mut hit_map = ViewerHitMap::default();
    let mut cursor: Option<(u16, u16)> = None;
    let mut outer_title: Option<String> = None;

    // 1. Private fullscreen config editor (`Ctrl+Alt+,`) overrides the entire viewport for this client.
    if let Some(ref mut ed_emu) = ctx.editor_emu {
        ed_emu.resize(full_area.height, full_area.width);
        let c = draw_vt_screen(&mut buf, full_area, ed_emu, 0, None);
        cursor = c;
        return RenderedClientFrame {
            buffer: buf,
            cursor,
            title: Some("nui-carbon: decoration.kdl".to_string()),
            hit_map,
        };
    }

    // 2. Vimcp copy mode overlay (`Ctrl+Alt+V`, `Ctrl+Alt+Shift+V`, `Ctrl+Alt+Super+V`).
    if let Some(vimcp) = ctx.vimcp_buf {
        let c = draw_vimcp_buffer(&mut buf, full_area, vimcp, &ctx.decoration.theme);
        draw_status_badge(
            &mut buf,
            full_area,
            &format!(
                " VIMCP ({}) {} ",
                vimcp.kind.as_str(),
                if vimcp.anchor.is_some() {
                    if vimcp.rectangular { "[BLOCK]" } else { "[VISUAL]" }
                } else {
                    "[MOVE]"
                }
            ),
            ctx.decoration.theme.accent,
        );
        return RenderedClientFrame {
            buffer: buf,
            cursor: Some(c),
            title: None,
            hit_map,
        };
    }

    // 3. Base workspace/window/split panes for the client's active session.
    if let Some(sess) = ctx
        .all_sessions
        .iter()
        .find(|s| s.id == ctx.presence.session)
        .or_else(|| ctx.all_sessions.first())
    {
        let main_cursor = draw_session_workspace(
            &mut buf,
            full_area,
            sess,
            ctx,
            &mut hit_map,
            &mut outer_title,
        );
        if ctx.presence.direct_surface.is_none()
            && !ctx.presence.navigation
            && ctx.presence.open_drawers.is_empty()
            && !ctx.presence.search_popup.open
            && !ctx.presence.help_open
            && ctx.prompt.is_none()
        {
            cursor = main_cursor;
        }

        // 4. Flush Edge Drawers (`top`, `bottom`, `left`, `right`) in z-order (do NOT resize underlying panes!).
        let front = ctx.presence.front_drawer();
        for &edge in &ctx.presence.open_drawers {
            let is_front = Some(edge) == front;
            let dc = draw_edge_drawer(
                &mut buf,
                full_area,
                sess,
                edge,
                is_front,
                ctx,
                &mut hit_map,
            );
            if is_front
                && ctx.presence.direct_surface.is_none()
                && !ctx.presence.search_popup.open
                && !ctx.presence.help_open
                && ctx.prompt.is_none()
                && dc.is_some()
            {
                cursor = dc;
            }
        }
    }

    // 5. Direct fullscreen surfaces (`Ctrl+Alt+T`, `Ctrl+Alt+F`, `Ctrl+Alt+\`, `Ctrl+Alt+B`, or `navigation` open without top drawer).
    if let Some(ds) = ctx.presence.direct_surface {
        Clear.render(full_area, &mut buf);
        match ds {
            DirectSurface::NativeNav => {
                draw_navigation_surface(
                    &mut buf,
                    full_area,
                    Some(NavRepr::Native),
                    ctx,
                );
            }
            DirectSurface::FsNav => {
                draw_navigation_surface(
                    &mut buf,
                    full_area,
                    Some(NavRepr::Fs),
                    ctx,
                );
            }
            DirectSurface::LsAll => {
                draw_ls_all_surface(&mut buf, full_area, &ctx.presence.ls_all, ctx);
            }
            DirectSurface::Visits => {
                draw_visits_surface(&mut buf, full_area, ctx);
            }
        }
    } else if ctx.presence.navigation && ctx.presence.open_drawers.is_empty() {
        Clear.render(full_area, &mut buf);
        draw_navigation_surface(&mut buf, full_area, None, ctx);
    }

    // 6. Global 3-column search popup (`Ctrl+Alt+/`).
    if ctx.presence.search_popup.open {
        let popup_area = centered_rect(86, 80, full_area);
        draw_global_search_popup(&mut buf, popup_area, ctx);
    }

    // 7. Shortcut Help popup (`?`).
    if ctx.presence.help_open {
        let help_area = centered_rect(76, 80, full_area);
        draw_help_popup(&mut buf, help_area, ctx);
    }

    // 8. Clickable 8-second agent/notice toast at top-right.
    if let Some(toast) = ctx.toast {
        let tw = full_area.width.clamp(20, 48);
        let th = 4.min(full_area.height);
        if full_area.width >= tw && full_area.height >= th {
            let ty = u16::from(full_area.height > th);
            let trect = Rect::new(full_area.width - tw, ty, tw, th);
            Clear.render(trect, &mut buf);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Thick)
                .border_style(Style::default().fg(ctx.decoration.theme.notice))
                .title(format!(" {} settled ", toast.entry.provider));
            let inner = block.inner(trect);
            block.render(trect, &mut buf);
            if inner.height >= 1 {
                write_clipped(
                    &mut buf,
                    inner.x,
                    inner.y,
                    inner.width,
                    &format!("> {}", toast.entry.prompt),
                    Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                );
            }
            if inner.height >= 2 {
                write_clipped(
                    &mut buf,
                    inner.x,
                    inner.y + 1,
                    inner.width,
                    &toast.entry.answer,
                    Style::default().fg(Color::Gray),
                );
            }
            hit_map.toast_rect = Some((
                trect,
                toast.entry.session_id.clone(),
                toast.entry.pane_uid,
            ));
        }
    }

    // 9. Inline grapheme-aware prompt (`a` add / `r` rename).
    if let Some(prompt) = ctx.prompt {
        let ph = 3.min(full_area.height);
        let pw = full_area.width.clamp(16, 64);
        let px = full_area.x + (full_area.width.saturating_sub(pw)) / 2;
        let py = full_area.y + (full_area.height.saturating_sub(ph)) / 2;
        let prect = Rect::new(px, py, pw, ph);
        Clear.render(prect, &mut buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(ctx.decoration.theme.accent))
            .title(format!(" {} ", prompt.label));
        let inner = block.inner(prect);
        block.render(prect, &mut buf);
        if inner.height >= 1 && inner.width >= 1 {
            write_clipped(
                &mut buf,
                inner.x,
                inner.y,
                inner.width,
                &prompt.editor.text,
                Style::default().fg(Color::White),
            );
            let prefix_cols: usize = prompt
                .editor
                .text
                .graphemes(true)
                .take(prompt.editor.cursor_grapheme)
                .map(UnicodeWidthStr::width)
                .sum();
            let cx = inner.x + (prefix_cols as u16).min(inner.width.saturating_sub(1));
            cursor = Some((cx, inner.y));
        }
    }

    // 10. Mode / Notice indicator badge when not in plain Insert mode (or when message is active).
    if ctx.passthrough {
        draw_status_badge(
            &mut buf,
            full_area,
            " PASS-THROUGH (Ctrl+Alt+Space to exit) ",
            ctx.decoration.theme.notice,
        );
    } else if ctx.split_prefix_pending {
        draw_status_badge(
            &mut buf,
            full_area,
            " SPLIT: s/v/h/j/k/l/r/x/y ",
            ctx.decoration.theme.accent,
        );
    } else if let Some(ref msg) = ctx.presence.message {
        draw_status_badge(
            &mut buf,
            full_area,
            &format!(" {msg} "),
            ctx.decoration.theme.notice,
        );
    } else if ctx.mode == ClientMode::Normal
        && ctx.presence.direct_surface.is_none()
        && !ctx.presence.navigation
    {
        draw_status_badge(
            &mut buf,
            full_area,
            " NORMAL │ i/Enter: insert │ t: nav │ /: search │ ?: help │ q: detach ",
            ctx.decoration.theme.accent,
        );
    }

    RenderedClientFrame {
        buffer: buf,
        cursor,
        title: outer_title,
        hit_map,
    }
}

fn draw_session_workspace(
    buf: &mut Buffer,
    area: Rect,
    sess: &SessionState,
    ctx: &mut RenderViewContext<'_>,
    hit_map: &mut ViewerHitMap,
    outer_title: &mut Option<String>,
) -> Option<(u16, u16)> {
    let ws = sess.active_workspace()?;
    let win_idx_0 = ws.active.saturating_sub(1).min(ws.windows.len().saturating_sub(1));
    let win = ws.windows.get(win_idx_0)?;
    let focused_pane = win.active_pane()?;

    if let Some(t) = sess.terminal_by_id(&focused_pane.terminal) {
        if !t.title.is_empty() {
            *outer_title = Some(t.title.clone());
        } else {
            *outer_title = Some(format!("{}:{}", sess.name, focused_pane.name));
        }
    }

    // Viewer-local fullscreen (`Ctrl+Alt+Enter`): render focused pane across full area!
    if ctx.presence.pane_fullscreen {
        return draw_single_pane(
            buf,
            area,
            sess,
            focused_pane,
            true,
            false,
            ctx,
            hit_map,
        );
    }

    // Check custom Lua window layout if `win.layout != "tabs"`.
    if win.layout != "tabs" {
        if let Some(engine) = ctx.lua_engine {
            let child_names: Vec<String> = win.panes.iter().map(|p| p.name.clone()).collect();
            if let Ok(Some(lua_out)) = engine.compute_layout(
                &win.layout,
                area,
                "window",
                win.active,
                &child_names,
                &ctx.decoration.theme,
            ) {
                let mut focused_cursor = None;
                for (i, pane) in win.panes.iter().enumerate() {
                    if let Some(Some(prect)) = lua_out.areas.get(i).copied() {
                        let clipped = intersect_rect(area, prect);
                        if clipped.width > 0 && clipped.height > 0 {
                            let is_foc = pane.uid == focused_pane.uid;
                            let c = draw_single_pane(
                                buf,
                                clipped,
                                sess,
                                pane,
                                is_foc,
                                false,
                                ctx,
                                hit_map,
                            );
                            if is_foc {
                                focused_cursor = c;
                            }
                        }
                    }
                }
                apply_lua_draw_primitives(buf, area, &lua_out.draw);
                return focused_cursor;
            }
        }
    }

    // Built-in `"tabs"` layout: render active frame (either standalone pane or binary split tree!).
    let frames = win.frames();
    let work_area = if frames.len() > 1 || ws.windows.len() > 1 || sess.workspaces.len() > 1 {
        if area.height > 2 {
            draw_top_tab_strip(buf, Rect::new(area.x, area.y, area.width, 1), sess, ws, win, &ctx.decoration.theme);
            Rect::new(area.x, area.y + 1, area.width, area.height - 1)
        } else {
            area
        }
    } else {
        area
    };

    let active_frame = frames
        .into_iter()
        .find(|f| f.contains_pane(focused_pane.uid))
        .unwrap_or(WindowFrame::Standalone(focused_pane.uid));

    match active_frame {
        WindowFrame::Standalone(uid) => {
            let pane = win.pane_by_uid(uid).unwrap_or(focused_pane);
            let show_header = pane.pi_session.is_some()
                || ctx
                    .git_worker
                    .zip(sess.terminal_by_id(&pane.terminal))
                    .and_then(|(gw, t)| gw.get_for_cwd(&t.cwd))
                    .is_some();
            draw_single_pane(
                buf,
                work_area,
                sess,
                pane,
                true,
                show_header,
                ctx,
                hit_map,
            )
        }
        WindowFrame::Split { split_index, tree } => {
            let mut path = Vec::new();
            draw_split_tree(
                buf,
                work_area,
                sess,
                win,
                win_idx_0,
                split_index,
                &tree,
                &mut path,
                focused_pane.uid,
                ctx,
                hit_map,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_split_tree(
    buf: &mut Buffer,
    area: Rect,
    sess: &SessionState,
    win: &WindowState,
    win_idx_0: usize,
    split_idx: usize,
    node: &SplitNode,
    path: &mut Vec<bool>,
    focused_uid: u64,
    ctx: &mut RenderViewContext<'_>,
    hit_map: &mut ViewerHitMap,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    match node {
        SplitNode::Leaf(uid) => {
            let pane = win.pane_by_uid(*uid)?;
            draw_single_pane(
                buf,
                area,
                sess,
                pane,
                *uid == focused_uid,
                true,
                ctx,
                hit_map,
            )
        }
        SplitNode::Split {
            axis,
            share,
            first,
            second,
        } => {
            let ratio = u32::from((*share).clamp(1, 999));
            match axis {
                SplitAxis::Vertical => {
                    if area.width < 3 {
                        return draw_split_tree(
                            buf, area, sess, win, win_idx_0, split_idx, first, path, focused_uid,
                            ctx, hit_map,
                        );
                    }
                    let usable = u32::from(area.width - 1);
                    let w1 = ((usable * ratio) / 1000).clamp(1, usable.saturating_sub(1)) as u16;
                    let w2 = area.width - 1 - w1;
                    let r1 = Rect::new(area.x, area.y, w1, area.height);
                    let div = Rect::new(area.x + w1, area.y, 1, area.height);
                    let r2 = Rect::new(area.x + w1 + 1, area.y, w2, area.height);

                    for y in div.y..div.y + div.height {
                        buf[(div.x, y)]
                            .set_symbol("│")
                            .set_style(Style::default().fg(ctx.decoration.theme.muted));
                    }
                    hit_map.split_dividers.push(SplitDividerHit {
                        window_idx_0: win_idx_0,
                        split_idx,
                        path: path.clone(),
                        axis: SplitAxis::Vertical,
                        container_rect: area,
                        divider_rect: div,
                    });

                    path.push(false);
                    let c1 = draw_split_tree(
                        buf, r1, sess, win, win_idx_0, split_idx, first, path, focused_uid, ctx,
                        hit_map,
                    );
                    path.pop();

                    path.push(true);
                    let c2 = draw_split_tree(
                        buf, r2, sess, win, win_idx_0, split_idx, second, path, focused_uid, ctx,
                        hit_map,
                    );
                    path.pop();
                    c1.or(c2)
                }
                SplitAxis::Horizontal => {
                    if area.height < 3 {
                        return draw_split_tree(
                            buf, area, sess, win, win_idx_0, split_idx, first, path, focused_uid,
                            ctx, hit_map,
                        );
                    }
                    let usable = u32::from(area.height - 1);
                    let h1 = ((usable * ratio) / 1000).clamp(1, usable.saturating_sub(1)) as u16;
                    let h2 = area.height - 1 - h1;
                    let r1 = Rect::new(area.x, area.y, area.width, h1);
                    let div = Rect::new(area.x, area.y + h1, area.width, 1);
                    let r2 = Rect::new(area.x, area.y + h1 + 1, area.width, h2);

                    for x in div.x..div.x + div.width {
                        buf[(x, div.y)]
                            .set_symbol("─")
                            .set_style(Style::default().fg(ctx.decoration.theme.muted));
                    }
                    hit_map.split_dividers.push(SplitDividerHit {
                        window_idx_0: win_idx_0,
                        split_idx,
                        path: path.clone(),
                        axis: SplitAxis::Horizontal,
                        container_rect: area,
                        divider_rect: div,
                    });

                    path.push(false);
                    let c1 = draw_split_tree(
                        buf, r1, sess, win, win_idx_0, split_idx, first, path, focused_uid, ctx,
                        hit_map,
                    );
                    path.pop();

                    path.push(true);
                    let c2 = draw_split_tree(
                        buf, r2, sess, win, win_idx_0, split_idx, second, path, focused_uid, ctx,
                        hit_map,
                    );
                    path.pop();
                    c1.or(c2)
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_single_pane(
    buf: &mut Buffer,
    area: Rect,
    sess: &SessionState,
    pane: &PaneState,
    is_focused: bool,
    with_title_bar: bool,
    ctx: &mut RenderViewContext<'_>,
    hit_map: &mut ViewerHitMap,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }

    let mut pi_badge_rect = None;
    let inner = if with_title_bar && area.height >= 2 {
        let bar_y = area.y;
        let bar_fg = if is_focused {
            ctx.decoration.theme.active
        } else {
            ctx.decoration.theme.muted
        };
        for x in area.x..area.x + area.width {
            buf[(x, bar_y)]
                .set_symbol(" ")
                .set_style(Style::default().fg(bar_fg));
        }
        let mut title = format!(" {} ", pane.name);
        if let Some(term) = sess.terminal_by_id(&pane.terminal) {
            if term.status != TerminalStatus::Running {
                title.push_str(&format!("[{}] ", term.status.as_str()));
            }
        }
        let mut cur_x = write_clipped(
            buf,
            area.x,
            bar_y,
            area.width,
            &title,
            Style::default().fg(bar_fg).add_modifier(if is_focused {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        );

        // Git status bar spans on pane header (nothing written to state files).
        if let (Some(gw), Some(term)) = (ctx.git_worker, sess.terminal_by_id(&pane.terminal)) {
            if let Some(summary) = gw.get_for_cwd(&term.cwd) {
                for (glyph, col) in summary.bar_spans() {
                    if cur_x < area.x + area.width {
                        cur_x = write_clipped(
                            buf,
                            cur_x,
                            bar_y,
                            (area.x + area.width).saturating_sub(cur_x),
                            &glyph,
                            Style::default().fg(col),
                        );
                    }
                }
            }
        }

        // Resumable Pi session badge `[pi:…suffix]` at top right!
        if let Some(ref pi_sess) = pane.pi_session {
            let badge = format_pi_badge(pane.pi_command.as_deref(), pi_sess);
            let bw = UnicodeWidthStr::width(badge.as_str()) as u16;
            if area.width > bw + 1 {
                let bx = area.x + area.width - bw;
                write_clipped(
                    buf,
                    bx,
                    bar_y,
                    bw,
                    &badge,
                    Style::default()
                        .fg(ctx.decoration.theme.accent)
                        .add_modifier(Modifier::BOLD),
                );
                pi_badge_rect = Some((Rect::new(bx, bar_y, bw, 1), pi_sess.clone()));
            }
        }

        Rect::new(area.x, area.y + 1, area.width, area.height - 1)
    } else {
        area
    };

    hit_map.panes.push(PaneHitBox {
        pane_uid: pane.uid,
        terminal_id: pane.terminal.clone(),
        outer_rect: area,
        inner_rect: inner,
        pi_badge_rect,
    });

    let key = (sess.id.clone(), pane.terminal.clone());
    let scroll = ctx.scroll_offsets.get(&key).copied().unwrap_or(0);
    let drag_for_this = ctx
        .mouse_drag
        .filter(|d| d.terminal_key == key);

    let term_spec = sess.terminal_by_id(&pane.terminal);
    let term_dead = term_spec.is_some_and(|t| t.status != TerminalStatus::Running)
        || ctx
            .runtime_terminals
            .get(&key)
            .is_none_or(|rt| rt.process.is_none());

    let term_cursor = if let Some(rt) = ctx.runtime_terminals.get_mut(&key) {
        draw_vt_screen(buf, inner, &mut rt.emulator, scroll, drag_for_this)
    } else {
        None
    };

    if term_dead && inner.width >= 38 && inner.height >= 7 {
        let status_label = term_spec
            .map(|t| t.status.as_str())
            .unwrap_or("exited");
        let cmd_label = term_spec
            .map(|t| format!("{} ({})", t.command, t.cwd))
            .unwrap_or_default();
        let cw = 54.min(inner.width - 2);
        let ch = 7;
        let card = Rect::new(
            inner.x + (inner.width - cw) / 2,
            inner.y + (inner.height - ch) / 2,
            cw,
            ch,
        );
        Clear.render(card, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(ctx.decoration.theme.notice))
            .title(format!(" Pane '{}' — {} ", pane.name, status_label));
        let ci = block.inner(card);
        block.render(card, buf);
        let lines = [
            (cmd_label.as_str(), ctx.decoration.theme.muted),
            ("Enter        Restart shell in place", Color::White),
            ("t / Esc      Open navigation", Color::White),
            ("?            Open shortcut help", Color::White),
            ("q            Detach viewer   (x: close pane)", Color::Gray),
        ];
        for (idx, (txt, col)) in lines.iter().enumerate() {
            if (idx as u16) < ci.height {
                write_clipped(buf, ci.x, ci.y + idx as u16, ci.width, txt, Style::default().fg(*col));
            }
        }
    } else if ctx.welcome_panes.contains(&pane.uid) && inner.width >= 40 && inner.height >= 6 {
        let cw = 42.min(inner.width - 2);
        let ch = 6;
        let cx = inner.x + inner.width - cw - 1;
        let cy = inner.y + inner.height - ch - 1;
        let card = Rect::new(cx, cy, cw, ch);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ctx.decoration.theme.muted))
            .title(" nui-carbon (auto-hides on typing) ");
        let cinner = block.inner(card);
        block.render(card, buf);
        let hints = [
            "Type directly in shell (Insert mode)",
            "Ctrl+Alt+BS  Normal mode (? for help)",
            "Ctrl+Alt+T   Sessions & navigation",
            "Ctrl+Alt+P   Splits (s/v/hjkl/x)",
        ];
        for (idx, h) in hints.iter().enumerate() {
            if (idx as u16) < cinner.height {
                write_clipped(
                    buf,
                    cinner.x,
                    cinner.y + idx as u16,
                    cinner.width,
                    h,
                    Style::default().fg(ctx.decoration.theme.muted),
                );
            }
        }
    }

    if is_focused {
        term_cursor
    } else {
        None
    }
}

pub fn draw_vt_screen(
    buf: &mut Buffer,
    area: Rect,
    emu: &mut TerminalEmulator,
    scroll_offset: usize,
    drag: Option<&MouseDragSelection>,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }

    if let Some(d) = drag {
        // Output frozen during pointer drag selection under `mouse selection`!
        let total = d.frozen_lines.len();
        let vis = area.height as usize;
        let start_idx = total
            .saturating_sub(vis)
            .saturating_sub(d.scroll_offset.min(total.saturating_sub(vis)));
        let ((sx, sy), (ex, ey)) = if (d.start.1, d.start.0) <= (d.current.1, d.current.0) {
            (d.start, d.current)
        } else {
            (d.current, d.start)
        };
        for row_off in 0..area.height {
            let line_idx = start_idx + row_off as usize;
            for col_off in 0..area.width {
                let (sym, mut style) = d
                    .frozen_lines
                    .get(line_idx)
                    .and_then(|l| l.cells.get(col_off as usize))
                    .cloned()
                    .unwrap_or_else(|| (" ".to_string(), Style::default()));
                let in_sel = if row_off < sy || row_off > ey {
                    false
                } else if sy == ey {
                    col_off >= sx && col_off <= ex
                } else if row_off == sy {
                    col_off >= sx
                } else if row_off == ey {
                    col_off <= ex
                } else {
                    true
                };
                if in_sel {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                buf[(area.x + col_off, area.y + row_off)]
                    .set_symbol(&sym)
                    .set_style(style);
            }
        }
        return None;
    }

    emu.with_scrollback_offset(scroll_offset, |screen, actual_sb| {
        let (s_rows, s_cols) = screen.size();
        let max_r = area.height.min(s_rows.get());
        let max_c = area.width.min(s_cols.get());

        for r in 0..max_r {
            for c in 0..max_c {
                let dst = &mut buf[(area.x + c, area.y + r)];
                if let Some(cell) = screen.cell(r, c) {
                    if cell.is_wide_continuation() {
                        dst.set_symbol("");
                    } else {
                        let contents = cell.contents();
                        dst.set_symbol(if contents.is_empty() { " " } else { contents });
                    }
                    dst.set_style(vt100_cell_style(cell));
                } else {
                    dst.set_symbol(" ").set_style(Style::default());
                }
            }
        }

        if actual_sb > 0 && area.width >= 8 {
            let tag = format!(" [-{actual_sb}] ");
            let tw = tag.len() as u16;
            write_clipped(
                buf,
                area.x + area.width.saturating_sub(tw),
                area.y,
                tw,
                &tag,
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );
        }

        if actual_sb == 0 && !screen.hide_cursor() {
            let (cr, cc) = screen.cursor_position();
            if cr < area.height && cc < area.width {
                return Some((area.x + cc, area.y + cr));
            }
        }
        None
    })
}

fn draw_edge_drawer(
    buf: &mut Buffer,
    screen_area: Rect,
    sess: &SessionState,
    edge: Edge,
    is_front: bool,
    ctx: &mut RenderViewContext<'_>,
    hit_map: &mut ViewerHitMap,
) -> Option<(u16, u16)> {
    let cfg = sess.containers.get(edge);
    let pct = cfg.size.clamp(1, 100);
    let rect = match edge {
        Edge::Top => {
            let h = ((u32::from(screen_area.height) * u32::from(pct)) / 100)
                .max(6)
                .min(u32::from(screen_area.height)) as u16;
            Rect::new(screen_area.x, screen_area.y, screen_area.width, h)
        }
        Edge::Bottom => {
            let h = ((u32::from(screen_area.height) * u32::from(pct)) / 100)
                .max(6)
                .min(u32::from(screen_area.height)) as u16;
            Rect::new(
                screen_area.x,
                screen_area.y + screen_area.height - h,
                screen_area.width,
                h,
            )
        }
        Edge::Left => {
            let w = ((u32::from(screen_area.width) * u32::from(pct)) / 100)
                .max(16)
                .min(u32::from(screen_area.width)) as u16;
            Rect::new(screen_area.x, screen_area.y, w, screen_area.height)
        }
        Edge::Right => {
            let w = ((u32::from(screen_area.width) * u32::from(pct)) / 100)
                .max(16)
                .min(u32::from(screen_area.width)) as u16;
            Rect::new(
                screen_area.x + screen_area.width - w,
                screen_area.y,
                w,
                screen_area.height,
            )
        }
    };

    Clear.render(rect, buf);
    let border_type = if is_front {
        BorderType::Thick
    } else {
        BorderType::Plain
    };
    let border_color = if is_front {
        ctx.decoration.theme.accent
    } else {
        ctx.decoration.theme.muted
    };
    let front_mark = if is_front { "▸ " } else { "" };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(border_type)
        .border_style(Style::default().fg(border_color))
        .title(format!(
            " {}{} [{}] ({}) ",
            front_mark,
            edge.as_str(),
            cfg.shows.as_str(),
            cfg.focused_row.as_str()
        ));
    let inner = block.inner(rect);
    block.render(rect, buf);

    let resize_border_rect = match edge {
        Edge::Top => Rect::new(rect.x, rect.y + rect.height.saturating_sub(1), rect.width, 1),
        Edge::Bottom => Rect::new(rect.x, rect.y, rect.width, 1),
        Edge::Left => Rect::new(rect.x + rect.width.saturating_sub(1), rect.y, 1, rect.height),
        Edge::Right => Rect::new(rect.x, rect.y, 1, rect.height),
    };

    if inner.height < 3 || inner.width < 4 {
        return None;
    }

    // Three rows inside every drawer (`global`, `content`, `local`): focused row expands if terminal!
    let constraints = match cfg.focused_row {
        DrawerRow::Global => [
            Constraint::Percentage(55),
            Constraint::Percentage(30),
            Constraint::Min(1),
        ],
        DrawerRow::Content => [
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(1),
        ],
        DrawerRow::Local => [
            Constraint::Length(1),
            Constraint::Percentage(30),
            Constraint::Min(2),
        ],
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    hit_map.drawers.push(DrawerHitBox {
        edge,
        rect,
        resize_border_rect,
        global_rect: chunks[0],
        content_rect: chunks[1],
        local_rect: chunks[2],
    });

    let c_global = draw_drawer_terminal_row(
        buf,
        chunks[0],
        "global",
        &cfg.global_tabs,
        cfg.focused_row == DrawerRow::Global && is_front,
        &sess.id,
        ctx,
    );

    draw_drawer_content_surface(buf, chunks[1], cfg.shows, ctx);

    let active_pane_uid = sess.active_pane().map(|p| p.uid).unwrap_or(1);
    let empty_list = DrawerTabList::default();
    let local_list = cfg.local_tabs.get(&active_pane_uid).unwrap_or(&empty_list);
    let c_local = draw_drawer_terminal_row(
        buf,
        chunks[2],
        &format!("local(uid={active_pane_uid})"),
        local_list,
        cfg.focused_row == DrawerRow::Local && is_front,
        &sess.id,
        ctx,
    );

    match cfg.focused_row {
        DrawerRow::Global => c_global,
        DrawerRow::Local => c_local,
        DrawerRow::Content => None,
    }
}

fn draw_drawer_terminal_row(
    buf: &mut Buffer,
    area: Rect,
    row_label: &str,
    list: &DrawerTabList,
    focused: bool,
    session_id: &str,
    ctx: &mut RenderViewContext<'_>,
) -> Option<(u16, u16)> {
    if area.height == 0 || area.width == 0 {
        return None;
    }
    let header_style = if focused {
        Style::default()
            .fg(ctx.decoration.theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(ctx.decoration.theme.muted)
    };
    let mut bar = format!("{row_label}:");
    if list.tabs.is_empty() {
        bar.push_str(" (empty — a: add tab | Tab: switch row | Esc: close)");
    } else {
        for (i, t) in list.tabs.iter().enumerate() {
            if i + 1 == list.active {
                bar.push_str(&format!(" [{}]", t.name));
            } else {
                bar.push_str(&format!(" {}", t.name));
            }
        }
        if focused {
            bar.push_str("  (Enter: type | a: add | r: rename | x: close | [/]: switch | Tab: row)");
        }
    }
    write_clipped(buf, area.x, area.y, area.width, &bar, header_style);

    if area.height >= 2 {
        if let Some(tab) = list.active_tab() {
            let term_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
            let key = (session_id.to_string(), tab.terminal.clone());
            let scroll = ctx.scroll_offsets.get(&key).copied().unwrap_or(0);
            if let Some(rt) = ctx.runtime_terminals.get_mut(&key) {
                return draw_vt_screen(buf, term_area, &mut rt.emulator, scroll, None);
            }
        }
    }
    None
}

fn draw_drawer_content_surface(
    buf: &mut Buffer,
    area: Rect,
    surface: ContainerSurface,
    ctx: &mut RenderViewContext<'_>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    match surface {
        ContainerSurface::Navigation => draw_navigation_surface(buf, area, None, ctx),
        ContainerSurface::LsAll => draw_ls_all_surface(buf, area, &ctx.presence.ls_all, ctx),
        ContainerSurface::Visits => draw_visits_surface(buf, area, ctx),
        ContainerSurface::Notifications => draw_notifications_surface(buf, area, ctx),
        ContainerSurface::Empty => {
            write_clipped(
                buf,
                area.x,
                area.y,
                area.width,
                "(empty container)",
                Style::default().fg(ctx.decoration.theme.muted),
            );
        }
    }
}

fn draw_navigation_surface(
    buf: &mut Buffer,
    area: Rect,
    override_repr: Option<NavRepr>,
    ctx: &mut RenderViewContext<'_>,
) {
    if area.height < 2 || area.width < 8 {
        return;
    }
    let tab = ctx.presence.current_nav_tab();
    let repr = override_repr.unwrap_or(tab.repr);

    // Top bar: Navigation tabs + representation + shelf status + `/` search query
    let mut header = String::from("Nav ");
    for (i, nt) in ctx.presence.nav_tabs.iter().enumerate() {
        if i + 1 == ctx.presence.active_nav_tab {
            header.push_str(&format!("[{}:{}] ", nt.title, repr.as_str()));
        } else {
            header.push_str(&format!("{} ", nt.title));
        }
    }
    if let Some(ref shelf) = ctx.presence.shelf {
        let m = match shelf.mode {
            ShelfMode::Cut => "cut",
            ShelfMode::Copy => "copy",
        };
        header.push_str(&format!("| shelf({m}:{}) ", shelf.items.len()));
    }
    if tab.query_typing || !tab.query.is_empty() {
        header.push_str(&format!(
            "| /{}{}",
            tab.query,
            if tab.query_frozen { " [FROZEN]" } else { "" }
        ));
    }
    write_clipped(
        buf,
        area.x,
        area.y,
        area.width,
        &header,
        Style::default()
            .fg(ctx.decoration.theme.accent)
            .add_modifier(Modifier::BOLD),
    );

    let body = if area.height >= 4 {
        let footer_y = area.y + area.height - 1;
        let hint = if tab.query_typing {
            " Type query (AND, |, 'exact, ^pre, suf$, !not) │ Enter: freeze list │ Esc: cancel "
        } else if tab.query_frozen {
            " j/k: browse frozen matches │ Enter: jump │ /: edit query │ Esc: clear "
        } else {
            " hjkl/Arrows: move │ Enter: open/restart │ a: add │ r: rename │ x: remove │ [/]: view │ /: search │ ?: help │ q: detach │ Esc: close "
        };
        write_clipped(
            buf,
            area.x,
            footer_y,
            area.width,
            hint,
            Style::default().fg(ctx.decoration.theme.muted),
        );
        Rect::new(area.x, area.y + 1, area.width, area.height - 2)
    } else {
        Rect::new(area.x, area.y + 1, area.width, area.height - 1)
    };

    // If search query is active or frozen, display fuzzy search results + live preview!
    if tab.query_typing || tab.query_frozen || !tab.query.is_empty() {
        draw_nav_search_results(buf, body, tab, ctx);
        return;
    }

    match repr {
        NavRepr::Native => draw_native_five_columns(buf, body, tab, ctx),
        NavRepr::Fs => draw_fs_three_columns(buf, body, tab, ctx),
        NavRepr::LsAll => draw_ls_all_surface(buf, body, &ctx.presence.nav_list, ctx),
    }
}

fn draw_native_five_columns(
    buf: &mut Buffer,
    area: Rect,
    tab: &NavTab,
    ctx: &mut RenderViewContext<'_>,
) {
    let [w0, w1, w2, w3, w4] = ctx.decoration.native_columns;
    let total = (w0 + w1 + w2 + w3 + w4).max(5);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Ratio(u32::from(w0), u32::from(total)),
            Constraint::Ratio(u32::from(w1), u32::from(total)),
            Constraint::Ratio(u32::from(w2), u32::from(total)),
            Constraint::Ratio(u32::from(w3), u32::from(total)),
            Constraint::Ratio(u32::from(w4), u32::from(total)),
        ])
        .split(area);

    let icon_fold = match ctx.decoration.icons {
        IconSet::Nerd => "▸",
        IconSet::Plain => "+",
    };

    let s_idx = tab
        .cursor
        .session
        .saturating_sub(1)
        .min(ctx.all_sessions.len().saturating_sub(1));

    // Column 1: Sessions (with inactive folding count)
    draw_column_header(buf, cols[0], "session", tab.cursor.column == HierarchyLevel::Session, &ctx.decoration.theme);
    for (i, sess) in ctx.all_sessions.iter().enumerate() {
        let y = cols[0].y + 1 + i as u16;
        if y >= cols[0].y + cols[0].height {
            break;
        }
        let selected = i == s_idx;
        let marked = tab.cursor.column == HierarchyLevel::Session && tab.marks.contains(&(i + 1));
        let label = if selected {
            format!("{}{}", if marked { "* " } else { "> " }, sess.name)
        } else {
            format!(
                "{}{} ({})",
                if marked { "*" } else { icon_fold },
                sess.name,
                sess.workspaces.len()
            )
        };
        write_clipped(
            buf,
            cols[0].x,
            y,
            cols[0].width,
            &label,
            row_item_style(selected, tab.cursor.column == HierarchyLevel::Session, &ctx.decoration.theme),
        );
    }

    let Some(sess) = ctx.all_sessions.get(s_idx) else {
        return;
    };
    let ws_idx = tab
        .cursor
        .workspace
        .saturating_sub(1)
        .min(sess.workspaces.len().saturating_sub(1));

    // Column 2: Workspaces (with inactive folding)
    draw_column_header(buf, cols[1], "workspace", tab.cursor.column == HierarchyLevel::Workspace, &ctx.decoration.theme);
    for (i, ws) in sess.workspaces.iter().enumerate() {
        let y = cols[1].y + 1 + i as u16;
        if y >= cols[1].y + cols[1].height {
            break;
        }
        let selected = i == ws_idx;
        let marked = tab.cursor.column == HierarchyLevel::Workspace && tab.marks.contains(&(i + 1));
        let label = if selected {
            format!("{}{}", if marked { "* " } else { "> " }, ws.name)
        } else {
            format!(
                "{}{} ({})",
                if marked { "*" } else { icon_fold },
                ws.name,
                ws.windows.len()
            )
        };
        write_clipped(
            buf,
            cols[1].x,
            y,
            cols[1].width,
            &label,
            row_item_style(selected, tab.cursor.column == HierarchyLevel::Workspace, &ctx.decoration.theme),
        );
    }

    let Some(ws) = sess.workspaces.get(ws_idx) else {
        return;
    };
    let win_idx = tab
        .cursor
        .window
        .saturating_sub(1)
        .min(ws.windows.len().saturating_sub(1));

    // Column 3: Windows
    draw_column_header(buf, cols[2], "window", tab.cursor.column == HierarchyLevel::Window, &ctx.decoration.theme);
    for (i, win) in ws.windows.iter().enumerate() {
        let y = cols[2].y + 1 + i as u16;
        if y >= cols[2].y + cols[2].height {
            break;
        }
        let selected = i == win_idx;
        let marked = tab.cursor.column == HierarchyLevel::Window && tab.marks.contains(&(i + 1));
        let label = format!("{}{}", if marked { "* " } else if selected { "> " } else { "  " }, win.name);
        write_clipped(
            buf,
            cols[2].x,
            y,
            cols[2].width,
            &label,
            row_item_style(selected, tab.cursor.column == HierarchyLevel::Window, &ctx.decoration.theme),
        );
    }

    let Some(win) = ws.windows.get(win_idx) else {
        return;
    };
    let p_idx = tab
        .cursor
        .pane
        .saturating_sub(1)
        .min(win.panes.len().saturating_sub(1));

    // Column 4: Panes (showing bell, progress, status, merge marker)
    draw_column_header(buf, cols[3], "pane", tab.cursor.column == HierarchyLevel::Pane, &ctx.decoration.theme);
    for (i, pane) in win.panes.iter().enumerate() {
        let y = cols[3].y + 1 + i as u16;
        if y >= cols[3].y + cols[3].height {
            break;
        }
        let selected = i == p_idx;
        let marked = tab.cursor.column == HierarchyLevel::Pane && tab.marks.contains(&(i + 1));
        let mut suffix = String::new();
        if tab.merge_source_uid == Some(pane.uid) {
            suffix.push_str(" [M]");
        }
        if let Some(term) = sess.terminal_by_id(&pane.terminal) {
            if term.status != TerminalStatus::Running {
                suffix.push_str(&format!(" ({})", term.status.as_str()));
            }
        }
        if let Some(rt) = ctx.runtime_terminals.get(&(sess.id.clone(), pane.terminal.clone())) {
            if rt.emulator.unread_bell {
                suffix.push_str(" !");
            }
            if let Some(prog) = rt.emulator.progress {
                if let Some(pct) = prog.percent {
                    suffix.push_str(&format!(" {pct}%"));
                } else {
                    suffix.push_str(" …");
                }
            }
        }
        let label = format!(
            "{}{}{}",
            if marked { "* " } else if selected { "> " } else { "  " },
            pane.name,
            suffix
        );
        write_clipped(
            buf,
            cols[3].x,
            y,
            cols[3].width,
            &label,
            row_item_style(selected, tab.cursor.column == HierarchyLevel::Pane, &ctx.decoration.theme),
        );
    }

    // Column 5: Live Preview
    draw_column_header(buf, cols[4], "preview", false, &ctx.decoration.theme);
    if cols[4].height >= 2 {
        if let Some(pane) = win.panes.get(p_idx) {
            let prev_area = Rect::new(cols[4].x, cols[4].y + 1, cols[4].width, cols[4].height - 1);
            let key = (sess.id.clone(), pane.terminal.clone());
            if let Some(rt) = ctx.runtime_terminals.get_mut(&key) {
                let _ = draw_vt_screen(buf, prev_area, &mut rt.emulator, 0, None);
            }
        }
    }
}

fn draw_fs_three_columns(
    buf: &mut Buffer,
    area: Rect,
    tab: &NavTab,
    ctx: &mut RenderViewContext<'_>,
) {
    let entries = build_compressed_fs_entries(ctx.all_sessions);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(22),
            Constraint::Percentage(33),
            Constraint::Percentage(45),
        ])
        .split(area);

    draw_column_header(buf, cols[0], "parent", false, &ctx.decoration.theme);
    draw_column_header(buf, cols[1], "fs tree", true, &ctx.decoration.theme);
    draw_column_header(buf, cols[2], "preview", false, &ctx.decoration.theme);

    if entries.is_empty() {
        if cols[1].height >= 2 {
            write_clipped(
                buf,
                cols[1].x,
                cols[1].y + 1,
                cols[1].width,
                "(no running terminals)",
                Style::default().fg(ctx.decoration.theme.muted),
            );
        }
        return;
    }

    let sel_idx = tab.cursor.fs_index.min(entries.len() - 1);
    let sel_entry = &entries[sel_idx];

    // Column 1: Parent compressed path
    if cols[0].height >= 2 {
        let parent = std::path::Path::new(&sel_entry.compressed_dir)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_string());
        write_clipped(
            buf,
            cols[0].x,
            cols[0].y + 1,
            cols[0].width,
            &parent,
            Style::default().fg(ctx.decoration.theme.muted),
        );
    }

    // Column 2: Compressed folder tree & terminals
    for (i, e) in entries.iter().enumerate() {
        let y = cols[1].y + 1 + i as u16;
        if y >= cols[1].y + cols[1].height {
            break;
        }
        let line = format!(
            "{}{} -> {} ({})",
            "  ".repeat(e.depth.saturating_sub(1)),
            e.compressed_dir,
            e.pane_label,
            e.program
        );
        write_clipped(
            buf,
            cols[1].x,
            y,
            cols[1].width,
            &line,
            row_item_style(i == sel_idx, true, &ctx.decoration.theme),
        );
    }

    // Column 3: Live preview
    if cols[2].height >= 2 {
        let prev_area = Rect::new(cols[2].x, cols[2].y + 1, cols[2].width, cols[2].height - 1);
        let key = (
            sel_entry.target.session_id.clone(),
            sel_entry.target.terminal_id.clone(),
        );
        if let Some(rt) = ctx.runtime_terminals.get_mut(&key) {
            let _ = draw_vt_screen(buf, prev_area, &mut rt.emulator, 0, None);
        }
    }
}

fn draw_ls_all_surface(
    buf: &mut Buffer,
    area: Rect,
    state: &LsAllState,
    ctx: &mut RenderViewContext<'_>,
) {
    if area.height < 2 || area.width < 10 {
        return;
    }
    let rows = build_ls_all_rows(ctx.all_sessions, state);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);

    let header = format!(
        "ls-all mode={} (l) order={} (h) sort=[{}] ([/])",
        state.mode.as_str(),
        if state.ascending { "asc" } else { "desc" },
        state.sort_tab.as_str()
    );
    write_clipped(
        buf,
        cols[0].x,
        cols[0].y,
        cols[0].width,
        &header,
        Style::default()
            .fg(ctx.decoration.theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    draw_column_header(buf, cols[1], "preview", false, &ctx.decoration.theme);

    if rows.is_empty() {
        return;
    }

    let w_loc = rows
        .iter()
        .map(|r| UnicodeWidthStr::width(format!("{}:{}/{}", r.session_name, r.workspace_name, r.window_name).as_str()))
        .max()
        .unwrap_or(8)
        .min(24);
    let w_item = rows
        .iter()
        .map(|r| UnicodeWidthStr::width(r.item_name.as_str()))
        .max()
        .unwrap_or(6)
        .min(20);

    let sel_idx = state.cursor.min(rows.len() - 1);
    for (i, r) in rows.iter().enumerate() {
        let y = cols[0].y + 1 + i as u16;
        if y >= cols[0].y + cols[0].height {
            break;
        }
        let loc_col = pad_display_width(
            &format!("{}:{}/{}", r.session_name, r.workspace_name, r.window_name),
            w_loc,
        );
        let name_col = pad_display_width(&r.item_name, w_item);
        let line = match state.sort_tab {
            LsAllSortTab::Fs => format!("{}  {}  {}", pad_display_width(&r.cwd, 22), name_col, loc_col),
            LsAllSortTab::WorkspaceWindow => format!("{}  {}  {}", loc_col, name_col, r.cwd),
        };
        write_clipped(
            buf,
            cols[0].x,
            y,
            cols[0].width,
            &line,
            row_item_style(i == sel_idx, true, &ctx.decoration.theme),
        );
    }

    if cols[1].height >= 2 {
        let sel = &rows[sel_idx];
        let prev_area = Rect::new(cols[1].x, cols[1].y + 1, cols[1].width, cols[1].height - 1);
        let key = (sel.target.session_id.clone(), sel.target.terminal_id.clone());
        if let Some(rt) = ctx.runtime_terminals.get_mut(&key) {
            let _ = draw_vt_screen(buf, prev_area, &mut rt.emulator, 0, None);
        }
    }
}

fn draw_visits_surface(
    buf: &mut Buffer,
    area: Rect,
    ctx: &mut RenderViewContext<'_>,
) {
    if area.height < 2 || area.width < 10 {
        return;
    }
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);

    let header = format!(
        "Visits [{}] ([/] tabs, J/K reorder)",
        ctx.presence.visits.tab.as_str()
    );
    write_clipped(
        buf,
        cols[0].x,
        cols[0].y,
        cols[0].width,
        &header,
        Style::default()
            .fg(ctx.decoration.theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    draw_column_header(buf, cols[1], "preview", false, &ctx.decoration.theme);

    let ordered = ctx.presence.visits.ordered_for_active_tab();
    if ordered.is_empty() {
        if cols[0].height >= 2 {
            write_clipped(
                buf,
                cols[0].x,
                cols[0].y + 1,
                cols[0].width,
                "(no visits recorded yet)",
                Style::default().fg(ctx.decoration.theme.muted),
            );
        }
        return;
    }

    let sel_idx = ctx.presence.visits.cursor.min(ordered.len() - 1);
    for (i, rec) in ordered.iter().enumerate() {
        let y = cols[0].y + 1 + i as u16;
        if y >= cols[0].y + cols[0].height {
            break;
        }
        let secs = rec.dwell_ms / 1000;
        let line = format!(
            "{}  ({}x, {}s)",
            rec.label, rec.visit_count, secs
        );
        write_clipped(
            buf,
            cols[0].x,
            y,
            cols[0].width,
            &line,
            row_item_style(i == sel_idx, true, &ctx.decoration.theme),
        );
    }

    let sel = &ordered[sel_idx];
    if cols[1].height >= 2 {
        if let Some(sess) = ctx.all_sessions.iter().find(|s| s.id == sel.session_id) {
            let tid = sess
                .workspaces
                .iter()
                .flat_map(|w| &w.windows)
                .flat_map(|w| &w.panes)
                .find(|p| p.uid == sel.pane_uid)
                .map(|p| p.terminal.clone());
            if let Some(tid) = tid {
                let prev_area =
                    Rect::new(cols[1].x, cols[1].y + 1, cols[1].width, cols[1].height - 1);
                if let Some(rt) = ctx.runtime_terminals.get_mut(&(sess.id.clone(), tid)) {
                    let _ = draw_vt_screen(buf, prev_area, &mut rt.emulator, 0, None);
                }
            }
        }
    }
}

fn draw_notifications_surface(
    buf: &mut Buffer,
    area: Rect,
    ctx: &mut RenderViewContext<'_>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    write_clipped(
        buf,
        area.x,
        area.y,
        area.width,
        &format!("Notifications ({}/50)", ctx.notifications.len()),
        Style::default()
            .fg(ctx.decoration.theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    if ctx.notifications.is_empty() && area.height >= 2 {
        write_clipped(
            buf,
            area.x,
            area.y + 1,
            area.width,
            "(no notifications)",
            Style::default().fg(ctx.decoration.theme.muted),
        );
        return;
    }
    let sel = ctx.notif_cursor.min(ctx.notifications.len().saturating_sub(1));
    for (i, n) in ctx.notifications.iter().enumerate() {
        let y = area.y + 1 + i as u16;
        if y >= area.y + area.height {
            break;
        }
        let line = format!("[{}] {} -> {}", n.provider, n.prompt, n.answer);
        write_clipped(
            buf,
            area.x,
            y,
            area.width,
            &line,
            row_item_style(i == sel, true, &ctx.decoration.theme),
        );
    }
}

fn draw_nav_search_results(
    buf: &mut Buffer,
    area: Rect,
    tab: &NavTab,
    ctx: &mut RenderViewContext<'_>,
) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);

    let all_cands = collect_nav_candidates(ctx.all_sessions);
    let targets: Vec<(String, StableTarget)> = if tab.query_frozen {
        tab.frozen_targets
            .iter()
            .map(|t| {
                let label = all_cands
                    .iter()
                    .find(|c| {
                        c.target.session_id == t.session_id && c.target.pane_uid == t.pane_uid
                    })
                    .map(|c| {
                        format!(
                            "{}:{}/{}/{} ({})",
                            c.session_name, c.workspace_name, c.window_name, c.pane_name, c.cwd
                        )
                    })
                    .unwrap_or_else(|| format!("{}:uid={}", t.session_id, t.pane_uid));
                (label, t.clone())
            })
            .collect()
    } else {
        rank_navigation_candidates(&tab.query, &all_cands)
            .into_iter()
            .map(|(_, c)| {
                (
                    format!(
                        "{}:{}/{}/{} ({})",
                        c.session_name, c.workspace_name, c.window_name, c.pane_name, c.cwd
                    ),
                    c.target,
                )
            })
            .collect()
    };

    if targets.is_empty() {
        write_clipped(
            buf,
            cols[0].x,
            cols[0].y,
            cols[0].width,
            "(no matches)",
            Style::default().fg(ctx.decoration.theme.muted),
        );
        return;
    }

    let sel_idx = tab.search_cursor.min(targets.len() - 1);
    for (i, (label, _)) in targets.iter().enumerate() {
        let y = cols[0].y + i as u16;
        if y >= cols[0].y + cols[0].height {
            break;
        }
        write_clipped(
            buf,
            cols[0].x,
            y,
            cols[0].width,
            label,
            row_item_style(i == sel_idx, true, &ctx.decoration.theme),
        );
    }

    let (_, ref target) = targets[sel_idx];
    if let Some(rt) = ctx
        .runtime_terminals
        .get_mut(&(target.session_id.clone(), target.terminal_id.clone()))
    {
        let _ = draw_vt_screen(buf, cols[1], &mut rt.emulator, 0, None);
    }
}

pub fn collect_nav_candidates(sessions: &[SessionState]) -> Vec<SearchCandidate> {
    let mut out = Vec::new();
    for sess in sessions {
        for ws in &sess.workspaces {
            for win in &ws.windows {
                for pane in &win.panes {
                    let (cwd, program, title, command, args, status) = sess
                        .terminal_by_id(&pane.terminal)
                        .map(|t| {
                            (
                                t.cwd.clone(),
                                t.program.clone(),
                                t.title.clone(),
                                t.command.clone(),
                                t.args.join(" "),
                                t.status,
                            )
                        })
                        .unwrap_or_else(|| {
                            (
                                "/".to_string(),
                                String::new(),
                                String::new(),
                                String::new(),
                                String::new(),
                                TerminalStatus::Exited,
                            )
                        });
                    out.push(SearchCandidate {
                        target: StableTarget {
                            session_id: sess.id.clone(),
                            pane_uid: pane.uid,
                            terminal_id: pane.terminal.clone(),
                        },
                        session_name: sess.name.clone(),
                        workspace_name: ws.name.clone(),
                        window_name: win.name.clone(),
                        pane_name: pane.name.clone(),
                        cwd,
                        program,
                        title,
                        command,
                        args,
                        status,
                    });
                }
            }
        }
    }
    out
}

pub fn collect_global_search_sources(
    sessions: &[SessionState],
    runtime_terminals: &mut BTreeMap<(String, String), RuntimeTerminal>,
) -> Vec<GlobalSearchSource> {
    let mut sources = Vec::new();
    for sess in sessions {
        for ws in &sess.workspaces {
            for win in &ws.windows {
                for pane in &win.panes {
                    let (cwd, prog, title) = sess
                        .terminal_by_id(&pane.terminal)
                        .map(|t| (t.cwd.clone(), t.program.clone(), t.title.clone()))
                        .unwrap_or_default();
                    let (lines, vis_rows) = runtime_terminals
                        .get_mut(&(sess.id.clone(), pane.terminal.clone()))
                        .map(|rt| {
                            let (r, _) = rt.emulator.size();
                            (rt.emulator.collect_all_lines_with_scrollback(), r as usize)
                        })
                        .unwrap_or_else(|| (Vec::new(), 24));
                    sources.push(GlobalSearchSource {
                        jump: GlobalJumpTarget::MainPane {
                            session_id: sess.id.clone(),
                            pane_uid: pane.uid,
                            scrollback_offset: None,
                        },
                        name_text: format!(
                            "{}:{}/{}/{} {}",
                            sess.name, ws.name, win.name, pane.name, title
                        ),
                        location_text: format!("{cwd} ({prog})"),
                        screen_and_scrollback_lines: lines,
                        visible_rows: vis_rows,
                    });
                }
            }
        }

        // Also include global & local drawer terminal tabs!
        for edge in Edge::ALL {
            let c = sess.containers.get(edge);
            for (ti, tab) in c.global_tabs.tabs.iter().enumerate() {
                let (cwd, prog) = sess
                    .terminal_by_id(&tab.terminal)
                    .map(|t| (t.cwd.clone(), t.program.clone()))
                    .unwrap_or_default();
                let (lines, vis_rows) = runtime_terminals
                    .get_mut(&(sess.id.clone(), tab.terminal.clone()))
                    .map(|rt| {
                        let (r, _) = rt.emulator.size();
                        (rt.emulator.collect_all_lines_with_scrollback(), r as usize)
                    })
                    .unwrap_or_else(|| (Vec::new(), 12));
                sources.push(GlobalSearchSource {
                    jump: GlobalJumpTarget::DrawerTab {
                        session_id: sess.id.clone(),
                        edge,
                        row: DrawerRow::Global,
                        pane_uid: None,
                        tab_index_1based: ti + 1,
                        scrollback_offset: None,
                    },
                    name_text: format!("{}:drawer({}/global):{}", sess.name, edge.as_str(), tab.name),
                    location_text: format!("{cwd} ({prog})"),
                    screen_and_scrollback_lines: lines,
                    visible_rows: vis_rows,
                });
            }
            for (&pane_uid, list) in &c.local_tabs {
                for (ti, tab) in list.tabs.iter().enumerate() {
                    let (cwd, prog) = sess
                        .terminal_by_id(&tab.terminal)
                        .map(|t| (t.cwd.clone(), t.program.clone()))
                        .unwrap_or_default();
                    let (lines, vis_rows) = runtime_terminals
                        .get_mut(&(sess.id.clone(), tab.terminal.clone()))
                        .map(|rt| {
                            let (r, _) = rt.emulator.size();
                            (rt.emulator.collect_all_lines_with_scrollback(), r as usize)
                        })
                        .unwrap_or_else(|| (Vec::new(), 12));
                    sources.push(GlobalSearchSource {
                        jump: GlobalJumpTarget::DrawerTab {
                            session_id: sess.id.clone(),
                            edge,
                            row: DrawerRow::Local,
                            pane_uid: Some(pane_uid),
                            tab_index_1based: ti + 1,
                            scrollback_offset: None,
                        },
                        name_text: format!(
                            "{}:drawer({}/local#{}):{}",
                            sess.name,
                            edge.as_str(),
                            pane_uid,
                            tab.name
                        ),
                        location_text: format!("{cwd} ({prog})"),
                        screen_and_scrollback_lines: lines,
                        visible_rows: vis_rows,
                    });
                }
            }
        }
    }
    sources
}

fn draw_global_search_popup(
    buf: &mut Buffer,
    area: Rect,
    ctx: &mut RenderViewContext<'_>,
) {
    Clear.render(area, buf);
    let sp = &ctx.presence.search_popup;
    let mode_tag = if sp.browsing {
        "BROWSING (h/l col, j/k row, Enter open, Tab type)"
    } else {
        "TYPING (Tab browse, Esc close)"
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(ctx.decoration.theme.accent))
        .title(format!(" Global Search — {mode_tag} "));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.height < 3 {
        return;
    }

    write_clipped(
        buf,
        inner.x,
        inner.y,
        inner.width,
        &format!("Query: {}", sp.query),
        Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
    );

    let sources = collect_global_search_sources(ctx.all_sessions, ctx.runtime_terminals);
    let results = run_global_three_column_search(&sp.query, &sources);

    let body = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
        ])
        .split(body);

    let lists = [
        ("Name", SearchColumn::Name, &results.name_hits),
        ("Location", SearchColumn::Location, &results.location_hits),
        ("Content", SearchColumn::Content, &results.content_hits),
    ];

    for (idx, (title, col_enum, hits)) in lists.into_iter().enumerate() {
        let active_col = sp.column == col_enum;
        draw_column_header(
            buf,
            cols[idx],
            &format!("{title} ({})", hits.len()),
            active_col,
            &ctx.decoration.theme,
        );
        let sel = sp.cursors[idx].min(hits.len().saturating_sub(1));
        for (row_i, h) in hits.iter().enumerate() {
            let y = cols[idx].y + 1 + row_i as u16;
            if y >= cols[idx].y + cols[idx].height {
                break;
            }
            let line = format!("{} — {}", h.primary, h.secondary);
            write_clipped(
                buf,
                cols[idx].x,
                y,
                cols[idx].width,
                &line,
                row_item_style(row_i == sel, active_col, &ctx.decoration.theme),
            );
        }
    }
}

fn draw_help_popup(buf: &mut Buffer, area: Rect, ctx: &RenderViewContext<'_>) {
    Clear.render(area, buf);
    let title = if ctx.help_filtering || !ctx.help_filter.is_empty() {
        format!(" Shortcut Help — filter: /{} ", ctx.help_filter)
    } else {
        " Shortcut Help (/ to filter, j/k scroll, Esc close) ".to_string()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(ctx.decoration.theme.accent))
        .title(title);
    let inner = block.inner(area);
    block.render(area, buf);

    let needle = ctx.help_filter.trim().to_lowercase();
    let mut lines = Vec::new();
    for (act, chords) in &ctx.decoration.keys {
        if chords.is_empty() {
            continue;
        }
        let chord_str: Vec<String> = chords.iter().map(|c| c.format_canonical()).collect();
        let entry = format!(
            "{:<26} {:<20} {}",
            chord_str.join(", "),
            act.as_kdl_name(),
            act.description()
        );
        if needle.is_empty() || entry.to_lowercase().contains(&needle) {
            lines.push(entry);
        }
    }

    for (i, line) in lines.iter().skip(ctx.help_scroll).enumerate() {
        let y = inner.y + i as u16;
        if y >= inner.y + inner.height {
            break;
        }
        write_clipped(buf, inner.x, y, inner.width, line, Style::default().fg(Color::White));
    }
}

fn draw_vimcp_buffer(
    buf: &mut Buffer,
    area: Rect,
    vimcp: &ActiveVimcpBuffer,
    theme: & crate::decoration::ThemeConfig,
) -> (u16, u16) {
    for row_off in 0..area.height {
        let line_idx = vimcp.viewport_top + row_off as usize;
        for col_off in 0..area.width {
            let (sym, mut style) = vimcp
                .lines
                .get(line_idx)
                .and_then(|l| l.cells.get(col_off as usize))
                .cloned()
                .unwrap_or_else(|| (" ".to_string(), Style::default()));
            if vimcp.is_selected(col_off, line_idx) {
                style = Style::default()
                    .fg(Color::Black)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD);
            }
            buf[(area.x + col_off, area.y + row_off)]
                .set_symbol(&sym)
                .set_style(style);
        }
    }
    let cy = vimcp
        .cursor_y
        .saturating_sub(vimcp.viewport_top)
        .min(area.height.saturating_sub(1) as usize) as u16;
    let cx = vimcp.cursor_x.min(area.width.saturating_sub(1));
    (area.x + cx, area.y + cy)
}

fn draw_top_tab_strip(
    buf: &mut Buffer,
    area: Rect,
    sess: &SessionState,
    ws: &WorkspaceState,
    win: &WindowState,
    theme: &crate::decoration::ThemeConfig,
) {
    let mut text = format!(" {} / {} / {} |", sess.name, ws.name, win.name);
    let active_uid = win.active_pane().map(|p| p.uid);
    for (idx, f) in win.frames().iter().enumerate() {
        let is_act = active_uid.is_some_and(|u| f.contains_pane(u));
        let label = match f {
            WindowFrame::Standalone(u) => win
                .pane_by_uid(*u)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("frame-{}", idx + 1)),
            WindowFrame::Split { tree, .. } => {
                let mut leaves = Vec::new();
                tree.collect_leaves(&mut leaves);
                format!("split({})", leaves.len())
            }
        };
        if is_act {
            text.push_str(&format!(" [{label}]"));
        } else {
            text.push_str(&format!(" {label}"));
        }
    }
    write_clipped(
        buf,
        area.x,
        area.y,
        area.width,
        &text,
        Style::default().fg(theme.muted),
    );
}

fn apply_lua_draw_primitives(buf: &mut Buffer, clip: Rect, prims: &[LuaDrawPrimitive]) {
    for p in prims {
        match p {
            LuaDrawPrimitive::Border {
                area,
                title,
                fg,
                bg,
                thick,
            } => {
                let r = intersect_rect(clip, *area);
                if r.width >= 2 && r.height >= 2 {
                    let mut style = Style::default();
                    if let Some(c) = fg {
                        style = style.fg(*c);
                    }
                    if let Some(c) = bg {
                        style = style.bg(*c);
                    }
                    let mut block = Block::default()
                        .borders(Borders::ALL)
                        .border_type(if *thick {
                            BorderType::Thick
                        } else {
                            BorderType::Plain
                        })
                        .border_style(style);
                    if let Some(t) = title {
                        block = block.title(t.as_str());
                    }
                    block.render(r, buf);
                }
            }
            LuaDrawPrimitive::Text {
                x,
                y,
                text,
                fg,
                bg,
                bold,
            } => {
                if *y >= clip.y && *y < clip.y + clip.height && *x >= clip.x && *x < clip.x + clip.width {
                    let mut style = Style::default();
                    if let Some(c) = fg {
                        style = style.fg(*c);
                    }
                    if let Some(c) = bg {
                        style = style.bg(*c);
                    }
                    if *bold {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    write_clipped(buf, *x, *y, (clip.x + clip.width).saturating_sub(*x), text, style);
                }
            }
            LuaDrawPrimitive::Fill { area, ch, fg, bg } => {
                let r = intersect_rect(clip, *area);
                let mut style = Style::default();
                if let Some(c) = fg {
                    style = style.fg(*c);
                }
                if let Some(c) = bg {
                    style = style.bg(*c);
                }
                let s = ch.to_string();
                for y in r.y..r.y + r.height {
                    for x in r.x..r.x + r.width {
                        buf[(x, y)].set_symbol(&s).set_style(style);
                    }
                }
            }
        }
    }
}

fn draw_column_header(
    buf: &mut Buffer,
    area: Rect,
    title: &str,
    focused: bool,
    theme: &crate::decoration::ThemeConfig,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::UNDERLINED)
    };
    write_clipped(buf, area.x, area.y, area.width, title, style);
}

fn row_item_style(
    selected: bool,
    column_focused: bool,
    theme: &crate::decoration::ThemeConfig,
) -> Style {
    if selected && column_focused {
        Style::default()
            .fg(Color::Black)
            .bg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else if selected {
        Style::default()
            .fg(theme.active)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    }
}

fn draw_status_badge(buf: &mut Buffer, area: Rect, label: &str, color: Color) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let w = (UnicodeWidthStr::width(label) as u16).min(area.width);
    let x = area.x + area.width.saturating_sub(w);
    let y = area.y + area.height - 1;
    write_clipped(
        buf,
        x,
        y,
        w,
        label,
        Style::default()
            .fg(Color::Black)
            .bg(color)
            .add_modifier(Modifier::BOLD),
    );
}

pub fn write_clipped(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_width: u16,
    text: &str,
    style: Style,
) -> u16 {
    if max_width == 0 || y >= buf.area.y + buf.area.height {
        return x;
    }
    let limit = (x + max_width).min(buf.area.x + buf.area.width);
    let mut cur = x;
    for g in text.graphemes(true) {
        if g == "\n" || g == "\r" {
            continue;
        }
        let gw = UnicodeWidthStr::width(g) as u16;
        if gw == 0 {
            continue;
        }
        if cur + gw > limit {
            break;
        }
        buf[(cur, y)].set_symbol(g).set_style(style);
        for off in 1..gw {
            buf[(cur + off, y)].set_symbol("").set_style(style);
        }
        cur += gw;
    }
    cur
}

pub fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let w = ((u32::from(r.width) * u32::from(percent_x)) / 100)
        .max(12)
        .min(u32::from(r.width)) as u16;
    let h = ((u32::from(r.height) * u32::from(percent_y)) / 100)
        .max(6)
        .min(u32::from(r.height)) as u16;
    Rect::new(
        r.x + (r.width.saturating_sub(w)) / 2,
        r.y + (r.height.saturating_sub(h)) / 2,
        w,
        h,
    )
}

pub fn intersect_rect(a: Rect, b: Rect) -> Rect {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    if x2 > x1 && y2 > y1 {
        Rect::new(x1, y1, x2 - x1, y2 - y1)
    } else {
        Rect::new(x1, y1, 0, 0)
    }
}

pub fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}
