use crate::decoration::{
    format_ratatui_color, parse_ratatui_color, DecorationLayerKind, EffectiveDecoration, KeyChord,
    KeyScope, PluginDecl, ThemeConfig,
};
use crate::kdl_state::default_shell_string;
use crate::model::*;
use mlua::{Function, Lua, LuaSerdeExt, RegistryKey, Table, Value};
use ratatui::layout::Rect;
use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub enum LuaDrawPrimitive {
    Border {
        area: Rect,
        title: Option<String>,
        fg: Option<Color>,
        bg: Option<Color>,
        thick: bool,
    },
    Text {
        x: u16,
        y: u16,
        text: String,
        fg: Option<Color>,
        bg: Option<Color>,
        bold: bool,
    },
    Fill {
        area: Rect,
        ch: char,
        fg: Option<Color>,
        bg: Option<Color>,
    },
}

#[derive(Debug, Clone)]
pub struct LuaLayoutOutput {
    pub areas: Vec<Option<Rect>>,
    pub draw: Vec<LuaDrawPrimitive>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaTerminalProj {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub pid: Option<u32>,
    pub program: String,
    pub title: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaPaneProj {
    pub uid: u64,
    pub name: String,
    pub terminal: String,
    #[serde(default)]
    pub pi_session: Option<String>,
    #[serde(default)]
    pub pi_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaWindowProj {
    pub name: String,
    #[serde(default = "default_tabs_str")]
    pub layout: String,
    pub active: usize,
    pub panes: Vec<LuaPaneProj>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaWorkspaceProj {
    pub name: String,
    #[serde(default = "default_tabs_str")]
    pub layout: String,
    pub active: usize,
    pub windows: Vec<LuaWindowProj>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaSessionProj {
    pub id: String,
    pub name: String,
    pub sequence: u64,
    pub active: usize,
    pub terminals: Vec<LuaTerminalProj>,
    pub workspaces: Vec<LuaWorkspaceProj>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaStateProj {
    pub active_session: Option<usize>,
    pub sessions: Vec<LuaSessionProj>,
}

fn default_tabs_str() -> String {
    "tabs".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaClientProj {
    pub id: String,
    pub session: String,
    pub mode: String,
    pub navigation: bool,
    pub location: LuaLocationProj,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LuaLocationProj {
    pub session: usize,
    pub workspace: usize,
    pub window: usize,
    pub pane: usize,
}

pub struct LuaActionOutcome {
    pub updated_state: Option<LuaStateProj>,
    pub entered_session_idx: Option<usize>,
    pub notice: Option<String>,
}

struct LoadedPlugin {
    decl: PluginDecl,
    layouts: BTreeMap<String, RegistryKey>,
    view_keys: BTreeMap<KeyChord, RegistryKey>,
    navigate_keys: BTreeMap<KeyChord, RegistryKey>,
    update_fn: Option<RegistryKey>,
}

pub struct LuaPluginEngine {
    lua: Lua,
    plugins: Vec<LoadedPlugin>,
    notice_sink: Arc<Mutex<Vec<String>>>,
    entered_session_sink: Arc<Mutex<Option<usize>>>,
}

impl LuaPluginEngine {
    pub fn load(effective: &EffectiveDecoration) -> Result<Self, String> {
        let lua = Lua::new();
        let notice_sink: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let entered_session_sink: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));

        install_globals(&lua, Arc::clone(&notice_sink), Arc::clone(&entered_session_sink))
            .map_err(|e| format!("failed initializing Lua 5.4 runtime: {e}"))?;

        let mut loaded_plugins = Vec::new();
        let mut seen_view_keys: BTreeMap<KeyChord, String> = BTreeMap::new();
        let mut seen_nav_keys: BTreeMap<KeyChord, String> = BTreeMap::new();

        // Pre-populate built-in chords to reject conflicts with plugin keys in the same mode.
        for (act, chords) in &effective.keys {
            for ch in chords {
                match act.scope() {
                    KeyScope::Global | KeyScope::Normal => {
                        seen_view_keys.insert(ch.clone(), act.as_kdl_name().to_string());
                    }
                    KeyScope::Navigate => {
                        seen_nav_keys.insert(ch.clone(), act.as_kdl_name().to_string());
                    }
                    KeyScope::NavigateRestart
                    | KeyScope::DrawerRowSwitch
                    | KeyScope::SplitPrefix
                    | KeyScope::Vimcp => {}
                }
            }
        }

        for decl in &effective.plugins {
            let src = fs::read_to_string(&decl.resolved_path).map_err(|e| {
                format!(
                    "failed reading plugin '{}': {e}",
                    decl.resolved_path.display()
                )
            })?;
            let chunk_name = decl.resolved_path.to_string_lossy().to_string();
            let val: Value = lua
                .load(&src)
                .set_name(&chunk_name)
                .eval()
                .map_err(|e| format!("error loading plugin '{}': {e}", chunk_name))?;
            let Value::Table(tbl) = val else {
                return Err(format!(
                    "plugin '{}' must return a Lua table",
                    decl.resolved_path.display()
                ));
            };

            let mut layouts = BTreeMap::new();
            if let Ok(Value::Table(ltbl)) = tbl.get::<Value>("layouts") {
                for pair in ltbl.pairs::<String, Value>() {
                    let (lname, lval) =
                        pair.map_err(|e| format!("invalid layouts table in '{}': {e}", chunk_name))?;
                    let Value::Function(func) = lval else {
                        return Err(format!(
                            "layout '{lname}' in '{}' must be a function",
                            chunk_name
                        ));
                    };
                    let key = lua
                        .create_registry_value(func)
                        .map_err(|e| format!("registry error: {e}"))?;
                    layouts.insert(lname, key);
                }
            }

            let mut view_keys = BTreeMap::new();
            let mut navigate_keys = BTreeMap::new();
            if let Ok(Value::Table(ktbl)) = tbl.get::<Value>("keys") {
                if let Ok(Value::Table(vtbl)) = ktbl.get::<Value>("view") {
                    for pair in vtbl.pairs::<String, Value>() {
                        let (kstr, kval) = pair
                            .map_err(|e| format!("invalid keys.view in '{}': {e}", chunk_name))?;
                        let chord = KeyChord::parse(&kstr).map_err(|e| {
                            format!("invalid chord '{kstr}' in keys.view of '{}': {e}", chunk_name)
                        })?;
                        if chord == KeyChord::reserved_passthrough() {
                            return Err("ctrl-alt-space is reserved for pass-through".to_string());
                        }
                        if let Some(prev) = seen_view_keys.get(&chord) {
                            return Err(format!(
                                "plugin key conflict in view mode: '{}' conflicts with '{}'",
                                chord.format_canonical(),
                                prev
                            ));
                        }
                        let Value::Function(func) = kval else {
                            return Err(format!("keys.view['{kstr}'] must be a function"));
                        };
                        seen_view_keys
                            .insert(chord.clone(), format!("plugin:{}", decl.raw_path));
                        let key = lua
                            .create_registry_value(func)
                            .map_err(|e| format!("registry error: {e}"))?;
                        view_keys.insert(chord, key);
                    }
                }
                if let Ok(Value::Table(ntbl)) = ktbl.get::<Value>("navigate") {
                    for pair in ntbl.pairs::<String, Value>() {
                        let (kstr, kval) = pair.map_err(|e| {
                            format!("invalid keys.navigate in '{}': {e}", chunk_name)
                        })?;
                        let chord = KeyChord::parse(&kstr).map_err(|e| {
                            format!(
                                "invalid chord '{kstr}' in keys.navigate of '{}': {e}",
                                chunk_name
                            )
                        })?;
                        if chord == KeyChord::reserved_passthrough() {
                            return Err("ctrl-alt-space is reserved for pass-through".to_string());
                        }
                        if let Some(prev) = seen_nav_keys.get(&chord) {
                            return Err(format!(
                                "plugin key conflict in navigate mode: '{}' conflicts with '{}'",
                                chord.format_canonical(),
                                prev
                            ));
                        }
                        let Value::Function(func) = kval else {
                            return Err(format!("keys.navigate['{kstr}'] must be a function"));
                        };
                        seen_nav_keys
                            .insert(chord.clone(), format!("plugin:{}", decl.raw_path));
                        let key = lua
                            .create_registry_value(func)
                            .map_err(|e| format!("registry error: {e}"))?;
                        navigate_keys.insert(chord, key);
                    }
                }
            }

            let update_fn = match tbl.get::<Value>("update") {
                Ok(Value::Function(func)) => {
                    // Profile plugins never run automatic `update` hooks!
                    if decl.layer == DecorationLayerKind::Profile {
                        None
                    } else {
                        Some(
                            lua.create_registry_value(func)
                                .map_err(|e| format!("registry error: {e}"))?,
                        )
                    }
                }
                Ok(Value::Nil) | Err(_) => None,
                Ok(_) => {
                    return Err(format!("`update` in '{}' must be a function", chunk_name));
                }
            };

            loaded_plugins.push(LoadedPlugin {
                decl: decl.clone(),
                layouts,
                view_keys,
                navigate_keys,
                update_fn,
            });
        }

        Ok(Self {
            lua,
            plugins: loaded_plugins,
            notice_sink,
            entered_session_sink,
        })
    }

    pub fn has_layout(&self, name: &str) -> bool {
        self.plugins.iter().any(|p| p.layouts.contains_key(name))
    }

    pub fn has_view_key(&self, chord: &KeyChord) -> bool {
        self.plugins.iter().any(|p| p.view_keys.contains_key(chord))
    }

    pub fn has_navigate_key(&self, chord: &KeyChord) -> bool {
        self.plugins
            .iter()
            .any(|p| p.navigate_keys.contains_key(chord))
    }

    pub fn compute_layout(
        &self,
        name: &str,
        area: Rect,
        level: &str,
        active_1based: usize,
        child_names: &[String],
        theme: &ThemeConfig,
    ) -> Result<Option<LuaLayoutOutput>, String> {
        let Some(plugin) = self
            .plugins
            .iter()
            .rev()
            .find(|p| p.layouts.contains_key(name))
        else {
            return Ok(None);
        };
        let rkey = &plugin.layouts[name];
        let func: Function = self
            .lua
            .registry_value(rkey)
            .map_err(|e| format!("lua registry error: {e}"))?;

        let container = self
            .lua
            .create_table()
            .map_err(|e| format!("lua table error: {e}"))?;
        let area_tbl = self
            .lua
            .create_table()
            .map_err(|e| format!("lua table error: {e}"))?;
        let _ = area_tbl.set("x", area.x);
        let _ = area_tbl.set("y", area.y);
        let _ = area_tbl.set("width", area.width);
        let _ = area_tbl.set("height", area.height);
        let _ = container.set("area", area_tbl);
        let _ = container.set("x", area.x);
        let _ = container.set("y", area.y);
        let _ = container.set("width", area.width);
        let _ = container.set("height", area.height);
        let _ = container.set("level", level);
        let _ = container.set("active", active_1based);
        let _ = container.set("count", child_names.len());

        let children_tbl = self
            .lua
            .create_table()
            .map_err(|e| format!("lua table error: {e}"))?;
        for (i, cname) in child_names.iter().enumerate() {
            let ctbl = self
                .lua
                .create_table()
                .map_err(|e| format!("lua table error: {e}"))?;
            let _ = ctbl.set("index", i + 1);
            let _ = ctbl.set("name", cname.as_str());
            let _ = ctbl.set("active", i + 1 == active_1based);
            let _ = children_tbl.set(i + 1, ctbl);
        }
        let _ = container.set("children", children_tbl);

        let theme_tbl = self
            .lua
            .create_table()
            .map_err(|e| format!("lua table error: {e}"))?;
        let _ = theme_tbl.set("accent", format_ratatui_color(theme.accent));
        let _ = theme_tbl.set("active", format_ratatui_color(theme.active));
        let _ = theme_tbl.set("muted", format_ratatui_color(theme.muted));
        let _ = theme_tbl.set("notice", format_ratatui_color(theme.notice));
        let _ = theme_tbl.set("error", format_ratatui_color(theme.error));
        let _ = container.set("theme", theme_tbl);

        let out_val: Value = func
            .call(container)
            .map_err(|e| format!("layout '{name}' failed: {e}"))?;
        let Value::Table(out_tbl) = out_val else {
            return Err(format!("layout '{name}' must return a table"));
        };

        let mut areas = vec![None; child_names.len()];
        if let Ok(Value::Table(atbl)) = out_tbl.get::<Value>("areas") {
            for (idx, slot) in areas.iter_mut().enumerate() {
                if let Ok(Value::Table(rt)) = atbl.get::<Value>(idx + 1) {
                    *slot = parse_lua_rect(&rt);
                }
            }
        }

        let mut draw = Vec::new();
        if let Ok(Value::Table(dtbl)) = out_tbl.get::<Value>("draw") {
            for item in dtbl.sequence_values::<Value>().flatten() {
                if let Value::Table(pt) = item {
                    if let Some(prim) = parse_lua_draw_primitive(&pt) {
                        draw.push(prim);
                    }
                }
            }
        }

        Ok(Some(LuaLayoutOutput { areas, draw }))
    }

    pub fn invoke_key(
        &self,
        navigate_mode: bool,
        chord: &KeyChord,
        state: &LuaStateProj,
        client: &LuaClientProj,
    ) -> Result<Option<LuaActionOutcome>, String> {
        let found = self.plugins.iter().rev().find_map(|p| {
            if navigate_mode {
                p.navigate_keys.get(chord)
            } else {
                p.view_keys.get(chord)
            }
        });
        let Some(rkey) = found else {
            return Ok(None);
        };

        self.clear_sinks();
        let func: Function = self
            .lua
            .registry_value(rkey)
            .map_err(|e| format!("lua registry error: {e}"))?;
        let state_val = self
            .lua
            .to_value(state)
            .map_err(|e| format!("lua serialize state error: {e}"))?;
        let client_val = self
            .lua
            .to_value(client)
            .map_err(|e| format!("lua serialize client error: {e}"))?;

        let ret: Value = func
            .call((state_val, client_val))
            .map_err(|e| format!("plugin key '{}' error: {e}", chord.format_canonical()))?;

        let updated_state = match ret {
            Value::Nil => None,
            other => Some(
                self.lua
                    .from_value::<LuaStateProj>(other)
                    .map_err(|e| format!("plugin key returned invalid state table: {e}"))?,
            ),
        };

        Ok(Some(LuaActionOutcome {
            updated_state,
            entered_session_idx: self.take_entered_session(),
            notice: self.take_notice(),
        }))
    }

    /// Runs automatic post-mutation `update(state, session_id)` hooks strictly scoped
    /// to `state.sessions[1]`, and only for global & session plugins (never profile plugins).
    pub fn run_update_hooks(
        &self,
        mut session: SessionState,
    ) -> Result<(SessionState, Option<String>), String> {
        if !self.plugins.iter().any(|p| p.update_fn.is_some()) {
            return Ok((session, None));
        }

        self.clear_sinks();
        let session_id = session.id.clone();

        for plugin in &self.plugins {
            if plugin.decl.layer == DecorationLayerKind::Profile {
                continue;
            }
            let Some(ref rkey) = plugin.update_fn else {
                continue;
            };
            let func: Function = self
                .lua
                .registry_value(rkey)
                .map_err(|e| format!("lua registry error: {e}"))?;

            let proj = LuaStateProj {
                active_session: Some(1),
                sessions: vec![project_session(&session)],
            };
            let state_val = self
                .lua
                .to_value(&proj)
                .map_err(|e| format!("lua serialize error: {e}"))?;

            let ret: Value = func
                .call((state_val, session_id.as_str()))
                .map_err(|e| format!("plugin update hook error in '{}': {e}", plugin.decl.raw_path))?;

            if !matches!(ret, Value::Nil) {
                let updated: LuaStateProj = self
                    .lua
                    .from_value(ret)
                    .map_err(|e| format!("plugin update hook returned invalid state: {e}"))?;
                // Strictly scoped to `state.sessions[1]`!
                if let Some(first) = updated.sessions.first() {
                    let mut candidate = apply_session_projection(&session, first);
                    candidate.id = session.id.clone();
                    candidate.validate()?;
                    session = candidate;
                }
            }
        }

        Ok((session, self.take_notice()))
    }

    fn clear_sinks(&self) {
        if let Ok(mut n) = self.notice_sink.lock() {
            n.clear();
        }
        if let Ok(mut e) = self.entered_session_sink.lock() {
            *e = None;
        }
    }

    fn take_notice(&self) -> Option<String> {
        let mut n = self.notice_sink.lock().ok()?;
        if n.is_empty() {
            None
        } else {
            let joined = n.join(" | ");
            n.clear();
            Some(joined)
        }
    }

    fn take_entered_session(&self) -> Option<usize> {
        self.entered_session_sink.lock().ok()?.take()
    }
}

pub fn project_session(s: &SessionState) -> LuaSessionProj {
    LuaSessionProj {
        id: s.id.clone(),
        name: s.name.clone(),
        sequence: s.sequence,
        active: s.active,
        terminals: s
            .terminals
            .iter()
            .map(|t| LuaTerminalProj {
                id: t.id.clone(),
                command: t.command.clone(),
                args: t.args.clone(),
                cwd: t.cwd.clone(),
                pid: t.pid,
                program: t.program.clone(),
                title: t.title.clone(),
                status: t.status.as_str().to_string(),
            })
            .collect(),
        workspaces: s
            .workspaces
            .iter()
            .map(|ws| LuaWorkspaceProj {
                name: ws.name.clone(),
                layout: ws.layout.clone(),
                active: ws.active,
                windows: ws
                    .windows
                    .iter()
                    .map(|win| LuaWindowProj {
                        name: win.name.clone(),
                        layout: win.layout.clone(),
                        active: win.active,
                        panes: win
                            .panes
                            .iter()
                            .map(|p| LuaPaneProj {
                                uid: p.uid,
                                name: p.name.clone(),
                                terminal: p.terminal.clone(),
                                pi_session: p.pi_session.clone(),
                                pi_command: p.pi_command.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

pub fn apply_session_projection(base: &SessionState, proj: &LuaSessionProj) -> SessionState {
    let mut seq = base.sequence.max(proj.sequence);
    let terminals: Vec<TerminalSpec> = proj
        .terminals
        .iter()
        .map(|tp| {
            let prev = base.terminal_by_id(&tp.id);
            TerminalSpec {
                id: tp.id.clone(),
                command: if tp.command.trim().is_empty() {
                    default_shell_string()
                } else {
                    tp.command.clone()
                },
                args: tp.args.clone(),
                cwd: if tp.cwd.trim().is_empty() {
                    "/".to_string()
                } else {
                    tp.cwd.clone()
                },
                pid: prev.and_then(|p| p.pid),
                program: tp.program.clone(),
                title: tp.title.clone(),
                status: TerminalStatus::parse(&tp.status).unwrap_or(TerminalStatus::Running),
            }
        })
        .collect();

    let workspaces: Vec<WorkspaceState> = proj
        .workspaces
        .iter()
        .enumerate()
        .map(|(ws_i, wsp)| {
            let prev_ws = base.workspaces.get(ws_i);
            let windows: Vec<WindowState> = wsp
                .windows
                .iter()
                .enumerate()
                .map(|(win_i, winp)| {
                    let prev_win = prev_ws.and_then(|w| w.windows.get(win_i));
                    let panes: Vec<PaneState> = winp
                        .panes
                        .iter()
                        .map(|pp| {
                            let uid = if pp.uid == 0 {
                                seq += 1;
                                seq
                            } else {
                                if pp.uid > seq {
                                    seq = pp.uid;
                                }
                                pp.uid
                            };
                            PaneState {
                                uid,
                                name: pp.name.clone(),
                                terminal: pp.terminal.clone(),
                                pi_session: pp.pi_session.clone(),
                                pi_command: pp.pi_command.clone(),
                            }
                        })
                        .collect();
                    let valid_uids: BTreeSet<u64> = panes.iter().map(|p| p.uid).collect();
                    let mut splits = Vec::new();
                    if let Some(pw) = prev_win {
                        for sp in &pw.splits {
                            let mut leaves = Vec::new();
                            sp.collect_leaves(&mut leaves);
                            if leaves.iter().all(|u| valid_uids.contains(u)) {
                                splits.push(sp.clone());
                            }
                        }
                    }
                    WindowState {
                        name: winp.name.clone(),
                        layout: if winp.layout.trim().is_empty() {
                            "tabs".to_string()
                        } else {
                            winp.layout.clone()
                        },
                        active: winp.active.max(1),
                        panes,
                        splits,
                    }
                })
                .collect();
            WorkspaceState {
                name: wsp.name.clone(),
                layout: if wsp.layout.trim().is_empty() {
                    "tabs".to_string()
                } else {
                    wsp.layout.clone()
                },
                active: wsp.active.max(1),
                windows,
            }
        })
        .collect();

    let mut out = SessionState {
        id: proj.id.clone(),
        name: proj.name.clone(),
        sequence: seq,
        active: proj.active.max(1),
        containers: base.containers.clone(),
        terminals,
        workspaces,
    };
    out.clamp_active();
    let _ = out.drop_unreferenced_terminals();
    out
}

fn parse_lua_rect(rt: &Table) -> Option<Rect> {
    let x = rt.get::<u16>("x").ok()?;
    let y = rt.get::<u16>("y").ok()?;
    let width = rt.get::<u16>("width").ok().or_else(|| rt.get::<u16>("w").ok())?;
    let height = rt
        .get::<u16>("height")
        .ok()
        .or_else(|| rt.get::<u16>("h").ok())?;
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}

fn parse_lua_draw_primitive(pt: &Table) -> Option<LuaDrawPrimitive> {
    let kind = pt
        .get::<String>("kind")
        .or_else(|_| pt.get::<String>("type"))
        .unwrap_or_else(|_| "text".to_string());
    let fg = pt
        .get::<String>("fg")
        .or_else(|_| pt.get::<String>("color"))
        .ok()
        .and_then(|s| parse_ratatui_color(&s).ok());
    let bg = pt
        .get::<String>("bg")
        .ok()
        .and_then(|s| parse_ratatui_color(&s).ok());

    match kind.to_ascii_lowercase().as_str() {
        "border" | "box" => {
            let area = if let Ok(Value::Table(at)) = pt.get::<Value>("area") {
                parse_lua_rect(&at)?
            } else {
                parse_lua_rect(pt)?
            };
            let title = pt.get::<String>("title").ok();
            let thick = pt.get::<bool>("thick").unwrap_or(false);
            Some(LuaDrawPrimitive::Border {
                area,
                title,
                fg,
                bg,
                thick,
            })
        }
        "fill" | "clear" | "bar" if pt.get::<Value>("text").ok().is_none_or(|v| matches!(v, Value::Nil)) => {
            let area = if let Ok(Value::Table(at)) = pt.get::<Value>("area") {
                parse_lua_rect(&at)?
            } else {
                parse_lua_rect(pt)?
            };
            let ch = pt
                .get::<String>("char")
                .ok()
                .and_then(|s| s.chars().next())
                .unwrap_or(' ');
            Some(LuaDrawPrimitive::Fill { area, ch, fg, bg })
        }
        _ => {
            let x = pt.get::<u16>("x").ok()?;
            let y = pt.get::<u16>("y").ok()?;
            let text = pt.get::<String>("text").ok()?;
            let bold = pt.get::<bool>("bold").unwrap_or(false);
            Some(LuaDrawPrimitive::Text {
                x,
                y,
                text,
                fg,
                bg,
                bold,
            })
        }
    }
}

fn install_globals(
    lua: &Lua,
    notice_sink: Arc<Mutex<Vec<String>>>,
    entered_sink: Arc<Mutex<Option<usize>>>,
) -> mlua::Result<()> {
    let globals = lua.globals();

    // Override `print(...)` so plugin prints set the viewer notice message.
    let print_fn = lua.create_function(move |lua_ctx, args: mlua::Variadic<Value>| {
        let tostring: Function = lua_ctx.globals().get("tostring")?;
        let mut parts = Vec::with_capacity(args.len());
        for v in args {
            let s: String = tostring.call(v)?;
            parts.push(s);
        }
        if let Ok(mut guard) = notice_sink.lock() {
            guard.push(parts.join("\t"));
        }
        Ok(())
    })?;
    globals.set("print", print_fn)?;

    let nui = lua.create_table()?;
    nui.set("shell", default_shell_string())?;

    // nui.next_id(state)
    let next_id_fn = lua.create_function(|_, state: Table| {
        if let Ok(Value::Table(sessions)) = state.get::<Value>("sessions") {
            if let Ok(Value::Table(s1)) = sessions.get::<Value>(1) {
                let seq = s1.get::<u64>("sequence").unwrap_or(0) + 1;
                s1.set("sequence", seq)?;
                return Ok(seq.to_string());
            }
        }
        let seq = state.get::<u64>("sequence").unwrap_or(0) + 1;
        state.set("sequence", seq)?;
        Ok(seq.to_string())
    })?;
    nui.set("next_id", next_id_fn)?;

    // nui.rename(state, level, location, name)
    let rename_fn = lua.create_function(
        |lua_ctx, (state_val, level, loc, new_name): (Value, String, Table, String)| {
            let mut st: LuaStateProj = lua_ctx.from_value(state_val)?;
            let s_idx = loc.get::<usize>("session").unwrap_or(1).saturating_sub(1);
            let ws_idx = loc.get::<usize>("workspace").unwrap_or(1).saturating_sub(1);
            let win_idx = loc.get::<usize>("window").unwrap_or(1).saturating_sub(1);
            let p_idx = loc.get::<usize>("pane").unwrap_or(1).saturating_sub(1);
            if let Some(sess) = st.sessions.get_mut(s_idx) {
                match level.as_str() {
                    "session" => sess.name = new_name,
                    "workspace" => {
                        if let Some(ws) = sess.workspaces.get_mut(ws_idx) {
                            ws.name = new_name;
                        }
                    }
                    "window" => {
                        if let Some(win) = sess
                            .workspaces
                            .get_mut(ws_idx)
                            .and_then(|w| w.windows.get_mut(win_idx))
                        {
                            win.name = new_name;
                        }
                    }
                    "pane" => {
                        if let Some(pane) = sess
                            .workspaces
                            .get_mut(ws_idx)
                            .and_then(|w| w.windows.get_mut(win_idx))
                            .and_then(|win| win.panes.get_mut(p_idx))
                        {
                            pane.name = new_name;
                        }
                    }
                    _ => {}
                }
            }
            lua_ctx.to_value(&st)
        },
    )?;
    nui.set("rename", rename_fn)?;

    // nui.stop(state, level, location)
    let stop_fn =
        lua.create_function(|lua_ctx, (state_val, level, loc): (Value, String, Table)| {
            let mut st: LuaStateProj = lua_ctx.from_value(state_val)?;
            let s_idx = loc.get::<usize>("session").unwrap_or(1).saturating_sub(1);
            let ws_idx = loc.get::<usize>("workspace").unwrap_or(1).saturating_sub(1);
            let win_idx = loc.get::<usize>("window").unwrap_or(1).saturating_sub(1);
            let p_idx = loc.get::<usize>("pane").unwrap_or(1).saturating_sub(1);
            if let Some(sess) = st.sessions.get_mut(s_idx) {
                let mut target_tids = BTreeSet::new();
                match level.as_str() {
                    "session" => {
                        for t in &sess.terminals {
                            target_tids.insert(t.id.clone());
                        }
                    }
                    "workspace" => {
                        if let Some(ws) = sess.workspaces.get(ws_idx) {
                            for win in &ws.windows {
                                for p in &win.panes {
                                    target_tids.insert(p.terminal.clone());
                                }
                            }
                        }
                    }
                    "window" => {
                        if let Some(win) = sess
                            .workspaces
                            .get(ws_idx)
                            .and_then(|w| w.windows.get(win_idx))
                        {
                            for p in &win.panes {
                                target_tids.insert(p.terminal.clone());
                            }
                        }
                    }
                    "pane" => {
                        if let Some(p) = sess
                            .workspaces
                            .get(ws_idx)
                            .and_then(|w| w.windows.get(win_idx))
                            .and_then(|win| win.panes.get(p_idx))
                        {
                            target_tids.insert(p.terminal.clone());
                        }
                    }
                    "terminal" => {
                        if let Ok(tid) = loc.get::<String>("terminal") {
                            target_tids.insert(tid);
                        }
                    }
                    _ => {}
                }
                for t in &mut sess.terminals {
                    if target_tids.contains(&t.id) {
                        t.status = "stopped".to_string();
                    }
                }
            }
            lua_ctx.to_value(&st)
        })?;
    nui.set("stop", stop_fn)?;

    // nui.remove(state, level, location)
    let remove_fn =
        lua.create_function(|lua_ctx, (state_val, level, loc): (Value, String, Table)| {
            let mut st: LuaStateProj = lua_ctx.from_value(state_val)?;
            let s_idx = loc.get::<usize>("session").unwrap_or(1).saturating_sub(1);
            let ws_idx = loc.get::<usize>("workspace").unwrap_or(1).saturating_sub(1);
            let win_idx = loc.get::<usize>("window").unwrap_or(1).saturating_sub(1);
            let p_idx = loc.get::<usize>("pane").unwrap_or(1).saturating_sub(1);
            if level == "session" {
                if s_idx < st.sessions.len() && st.sessions.len() > 1 {
                    st.sessions.remove(s_idx);
                }
                return lua_ctx.to_value(&st);
            }
            if let Some(sess) = st.sessions.get_mut(s_idx) {
                match level.as_str() {
                    "workspace" => {
                        if ws_idx < sess.workspaces.len() {
                            sess.workspaces.remove(ws_idx);
                        }
                    }
                    "window" => {
                        if let Some(ws) = sess.workspaces.get_mut(ws_idx) {
                            if win_idx < ws.windows.len() {
                                ws.windows.remove(win_idx);
                            }
                        }
                    }
                    "pane" => {
                        if let Some(win) = sess
                            .workspaces
                            .get_mut(ws_idx)
                            .and_then(|w| w.windows.get_mut(win_idx))
                        {
                            if p_idx < win.panes.len() {
                                win.panes.remove(p_idx);
                            }
                        }
                    }
                    _ => {}
                }
                // Cascade empty windows & workspaces and drop unreferenced terminals.
                for ws in &mut sess.workspaces {
                    ws.windows.retain(|w| !w.panes.is_empty());
                    for w in &mut ws.windows {
                        w.active = w.active.clamp(1, w.panes.len());
                    }
                }
                sess.workspaces.retain(|ws| !ws.windows.is_empty());
                for ws in &mut sess.workspaces {
                    ws.active = ws.active.clamp(1, ws.windows.len());
                }
                if !sess.workspaces.is_empty() {
                    sess.active = sess.active.clamp(1, sess.workspaces.len());
                }
                let mut refs = BTreeSet::new();
                for ws in &sess.workspaces {
                    for win in &ws.windows {
                        for p in &win.panes {
                            refs.insert(p.terminal.clone());
                        }
                    }
                }
                sess.terminals.retain(|t| refs.contains(&t.id));
            }
            st.sessions.retain(|s| !s.workspaces.is_empty());
            lua_ctx.to_value(&st)
        })?;
    nui.set("remove", remove_fn)?;

    // nui.enter(state, location)
    let enter_fn = lua.create_function(move |lua_ctx, (state_val, loc): (Value, Table)| {
        let mut st: LuaStateProj = lua_ctx.from_value(state_val)?;
        let s_1 = loc.get::<usize>("session").unwrap_or(1).max(1);
        let s_idx = s_1 - 1;
        if let Some(sess) = st.sessions.get_mut(s_idx) {
            st.active_session = Some(s_1);
            if let Ok(mut guard) = entered_sink.lock() {
                *guard = Some(s_1);
            }
            if let Ok(ws_1) = loc.get::<usize>("workspace") {
                if (1..=sess.workspaces.len()).contains(&ws_1) {
                    sess.active = ws_1;
                }
            }
            let ws_idx = sess.active.saturating_sub(1);
            if let Some(ws) = sess.workspaces.get_mut(ws_idx) {
                if let Ok(win_1) = loc.get::<usize>("window") {
                    if (1..=ws.windows.len()).contains(&win_1) {
                        ws.active = win_1;
                    }
                }
                let win_idx = ws.active.saturating_sub(1);
                if let Some(win) = ws.windows.get_mut(win_idx) {
                    if let Ok(p_1) = loc.get::<usize>("pane") {
                        if (1..=win.panes.len()).contains(&p_1) {
                            win.active = p_1;
                        }
                    }
                    if let Some(pane) = win.panes.get(win.active.saturating_sub(1)) {
                        let tid = pane.terminal.clone();
                        if let Some(t) = sess.terminals.iter_mut().find(|t| t.id == tid) {
                            t.status = "running".to_string();
                        }
                    }
                }
            }
        }
        lua_ctx.to_value(&st)
    })?;
    nui.set("enter", enter_fn)?;

    globals.set("nui", nui)?;
    Ok(())
}
