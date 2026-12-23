use crate::model::*;
use crate::paths::{atomic_write_0600, ResolvedPaths};
use kdl::{KdlDocument, KdlEntry, KdlNode, KdlValue};
use std::collections::BTreeMap;
use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::{Path, PathBuf};

pub fn parse_kdl_v2_or_v1(src: &str) -> Result<KdlDocument, String> {
    KdlDocument::parse_v2(src)
        .or_else(|_| KdlDocument::parse(src))
        .map_err(|e| format!("invalid KDL syntax: {e}"))
}

pub fn kdl_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn kdl_bool(b: bool) -> &'static str {
    if b {
        "#true"
    } else {
        "#false"
    }
}

pub fn entry_str(entry: &KdlEntry) -> Option<&str> {
    match entry.value() {
        KdlValue::String(s) => Some(s.as_str()),
        _ => None,
    }
}

pub fn entry_id_string(entry: &KdlEntry) -> Option<String> {
    match entry.value() {
        KdlValue::String(s) => Some(s.clone()),
        KdlValue::Integer(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn entry_i64(entry: &KdlEntry) -> Option<i64> {
    match entry.value() {
        KdlValue::Integer(n) => i64::try_from(*n).ok(),
        _ => None,
    }
}

pub fn entry_bool(entry: &KdlEntry) -> Option<bool> {
    match entry.value() {
        KdlValue::Bool(b) => Some(*b),
        _ => None,
    }
}

pub fn positional_entries(node: &KdlNode) -> impl Iterator<Item = &KdlEntry> {
    node.entries().iter().filter(|e| e.name().is_none())
}

pub fn first_arg_str(node: &KdlNode) -> Option<&str> {
    positional_entries(node).next().and_then(entry_str)
}

pub fn first_arg_id_string(node: &KdlNode) -> Option<String> {
    positional_entries(node).next().and_then(entry_id_string)
}

pub fn first_arg_i64(node: &KdlNode) -> Option<i64> {
    positional_entries(node).next().and_then(entry_i64)
}

pub fn prop_str<'a>(node: &'a KdlNode, name: &str) -> Option<&'a str> {
    node.entries()
        .iter()
        .find(|e| e.name().is_some_and(|id| id.value() == name))
        .and_then(entry_str)
}

pub fn prop_id_string(node: &KdlNode, name: &str) -> Option<String> {
    node.entries()
        .iter()
        .find(|e| e.name().is_some_and(|id| id.value() == name))
        .and_then(entry_id_string)
}

pub fn prop_i64(node: &KdlNode, name: &str) -> Option<i64> {
    node.entries()
        .iter()
        .find(|e| e.name().is_some_and(|id| id.value() == name))
        .and_then(entry_i64)
}

pub fn prop_u64(node: &KdlNode, name: &str) -> Option<u64> {
    prop_i64(node, name).and_then(|v| u64::try_from(v).ok())
}

pub fn prop_usize(node: &KdlNode, name: &str) -> Option<usize> {
    prop_i64(node, name).and_then(|v| usize::try_from(v).ok())
}

pub fn prop_bool(node: &KdlNode, name: &str) -> Option<bool> {
    node.entries()
        .iter()
        .find(|e| e.name().is_some_and(|id| id.value() == name))
        .and_then(entry_bool)
}

// ---------- Formatting: Global Catalog ----------

pub fn format_catalog_kdl(catalog: &CatalogState) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "catalog {{");
    for sid in &catalog.sessions {
        let _ = writeln!(s, "    session {}", kdl_quote(sid));
    }

    let _ = writeln!(s, "    containers {{");
    for edge in Edge::ALL {
        let p = catalog.containers.get(edge);
        let dim_key = if edge.is_horizontal_bar() {
            "height"
        } else {
            "width"
        };
        let _ = writeln!(
            s,
            "        {} {}={} shows={}",
            edge.as_str(),
            dim_key,
            p.size,
            kdl_quote(p.shows.as_str())
        );
    }
    let _ = writeln!(s, "    }}");

    let _ = writeln!(s, "    activities {{");
    for ev in ActivityEvent::ALL {
        if let Some(routes) = catalog.activities.routes.get(&ev) {
            let _ = writeln!(s, "        {} {{", ev.as_str());
            for r in routes {
                match &r.target {
                    ActivityTarget::Builtin(b) => {
                        let _ = writeln!(
                            s,
                            "            activity {} builtin={}",
                            kdl_quote(&r.name),
                            kdl_quote(b.as_str())
                        );
                    }
                    ActivityTarget::Script(path) => {
                        let _ = writeln!(
                            s,
                            "            activity {} script={}",
                            kdl_quote(&r.name),
                            kdl_quote(path)
                        );
                    }
                }
            }
            let _ = writeln!(s, "        }}");
        }
    }
    let _ = writeln!(s, "    }}");

    for client in &catalog.clients {
        format_client_kdl(&mut s, client);
    }

    let _ = writeln!(s, "}}");
    s
}

fn format_client_kdl(s: &mut String, c: &ClientPresence) {
    let _ = write!(
        s,
        "    client {} session={}",
        kdl_quote(&c.id),
        kdl_quote(&c.session)
    );
    if let Some(ref prof) = c.profile {
        let _ = write!(s, " profile={}", kdl_quote(prof));
    }
    let _ = writeln!(s, " {{");

    let _ = write!(
        s,
        "        overlays fullscreen={} help={}",
        kdl_bool(c.pane_fullscreen),
        kdl_bool(c.help_open)
    );
    if let Some(ds) = c.direct_surface {
        let _ = write!(s, " direct={}", kdl_quote(ds.as_str()));
    }
    for d in &c.open_drawers {
        let _ = write!(s, " {}", kdl_quote(d.as_str()));
    }
    let _ = writeln!(s);

    let _ = writeln!(s, "        navigation {}", kdl_bool(c.navigation));

    let _ = writeln!(s, "        nav-tabs active={} {{", c.active_nav_tab.max(1));
    for tab in &c.nav_tabs {
        let _ = writeln!(
            s,
            "            tab {} repr={} col={} s={} ws={} win={} p={} query={} frozen={}",
            kdl_quote(&tab.title),
            kdl_quote(tab.repr.as_str()),
            kdl_quote(tab.cursor.column.as_str()),
            tab.cursor.session,
            tab.cursor.workspace,
            tab.cursor.window,
            tab.cursor.pane,
            kdl_quote(&tab.query),
            kdl_bool(tab.query_frozen),
        );
    }
    let _ = writeln!(s, "        }}");

    let _ = writeln!(
        s,
        "        nav-list mode={} ascending={} sort={} cursor={}",
        kdl_quote(c.nav_list.mode.as_str()),
        kdl_bool(c.nav_list.ascending),
        kdl_quote(c.nav_list.sort_tab.as_str()),
        c.nav_list.cursor
    );
    let _ = writeln!(
        s,
        "        ls-all mode={} ascending={} sort={} cursor={}",
        kdl_quote(c.ls_all.mode.as_str()),
        kdl_bool(c.ls_all.ascending),
        kdl_quote(c.ls_all.sort_tab.as_str()),
        c.ls_all.cursor
    );

    let _ = writeln!(
        s,
        "        visits tab={} cursor={} seq={} {{",
        kdl_quote(c.visits.tab.as_str()),
        c.visits.cursor,
        c.visits.seq
    );
    for v in &c.visits.entries {
        let _ = writeln!(
            s,
            "            visit session={} frame={} pane={} label={} count={} dwell-ms={} seq={}",
            kdl_quote(&v.session_id),
            v.frame_token,
            v.pane_uid,
            kdl_quote(&v.label),
            v.visit_count,
            v.dwell_ms,
            v.last_seq
        );
    }
    let _ = writeln!(s, "        }}");

    if let Some(ref shelf) = c.shelf {
        let mode_str = match shelf.mode {
            ShelfMode::Cut => "cut",
            ShelfMode::Copy => "copy",
        };
        let json = serde_json::to_string(shelf).unwrap_or_default();
        let _ = writeln!(
            s,
            "        shelf mode={} count={} payload={}",
            kdl_quote(mode_str),
            shelf.items.len(),
            kdl_quote(&json)
        );
    }

    if let Some(ref vimcp) = c.vimcp {
        let _ = write!(
            s,
            "        vimcp kind={} x={} y={} rect={}",
            kdl_quote(vimcp.kind.as_str()),
            vimcp.cursor_x,
            vimcp.cursor_y,
            kdl_bool(vimcp.rectangular)
        );
        if let Some((ax, ay)) = vimcp.anchor {
            let _ = write!(s, " anchor-x={ax} anchor-y={ay}");
        }
        let _ = writeln!(s);
    }

    let _ = writeln!(
        s,
        "        search-popup open={} query={} browsing={} column={}",
        kdl_bool(c.search_popup.open),
        kdl_quote(&c.search_popup.query),
        kdl_bool(c.search_popup.browsing),
        kdl_quote(c.search_popup.column.as_str()),
    );

    if let Some(ref msg) = c.message {
        let _ = writeln!(s, "        message {}", kdl_quote(msg));
    }

    let _ = writeln!(s, "    }}");
}

// ---------- Parsing: Global Catalog ----------

pub struct ParsedCatalogOrMonolithic {
    pub catalog: CatalogState,
    pub inline_sessions: Vec<SessionState>,
}

pub fn parse_catalog_kdl(src: &str) -> Result<ParsedCatalogOrMonolithic, String> {
    let doc = parse_kdl_v2_or_v1(src)?;
    let root_nodes: &[KdlNode] = if let Some(cat_node) =
        doc.nodes().iter().find(|n| n.name().value() == "catalog")
    {
        cat_node.children().map_or(&[], KdlDocument::nodes)
    } else {
        doc.nodes()
    };

    let mut catalog = CatalogState {
        sessions: Vec::new(),
        containers: ContainerDefaults::default(),
        activities: CatalogActivities::default(),
        clients: Vec::new(),
    };
    let mut inline_sessions = Vec::new();
    let mut saw_activities = false;

    for node in root_nodes {
        match node.name().value() {
            "session" => {
                if node
                    .children()
                    .is_some_and(|ch| ch.nodes().iter().any(|cn| cn.name().value() == "workspace"))
                {
                    let sess = parse_session_node(node, &catalog.containers)?;
                    if !catalog.sessions.contains(&sess.id) {
                        catalog.sessions.push(sess.id.clone());
                    }
                    inline_sessions.push(sess);
                } else {
                    let id = prop_id_string(node, "id")
                        .or_else(|| first_arg_id_string(node))
                        .ok_or_else(|| "catalog session entry missing id".to_string())?;
                    if id.trim().is_empty() {
                        return Err("catalog session id must not be empty".to_string());
                    }
                    if !catalog.sessions.iter().any(|s| s == &id) {
                        catalog.sessions.push(id);
                    }
                }
            }
            "containers" => {
                if let Some(children) = node.children() {
                    parse_container_defaults(children, &mut catalog.containers)?;
                }
            }
            "activities" => {
                saw_activities = true;
                let mut routes: BTreeMap<ActivityEvent, Vec<ActivityRoute>> = BTreeMap::new();
                if let Some(children) = node.children() {
                    parse_activities_doc(children, &mut routes)?;
                }
                catalog.activities = CatalogActivities { routes };
            }
            "client" => {
                catalog.clients.push(parse_client_node(node)?);
            }
            _ => {}
        }
    }

    if !saw_activities {
        catalog.activities = CatalogActivities::default();
    }

    Ok(ParsedCatalogOrMonolithic {
        catalog,
        inline_sessions,
    })
}

fn resolve_container_edge(node: &KdlNode) -> Result<Edge, String> {
    if node.name().value() == "container" {
        let edge_raw = prop_str(node, "edge")
            .or_else(|| first_arg_str(node))
            .ok_or_else(|| "container node missing edge name".to_string())?;
        Edge::parse(edge_raw).ok_or_else(|| format!("unknown container edge '{edge_raw}'"))
    } else {
        Edge::parse(node.name().value())
            .ok_or_else(|| format!("unknown container edge '{}'", node.name().value()))
    }
}

fn parse_container_defaults(doc: &KdlDocument, defs: &mut ContainerDefaults) -> Result<(), String> {
    for node in doc.nodes() {
        let edge = resolve_container_edge(node)?;
        let slot = defs.get_mut(edge);
        let size_opt = prop_i64(node, "height")
            .or_else(|| prop_i64(node, "width"))
            .or_else(|| prop_i64(node, "size"));
        if let Some(sz) = size_opt {
            if !(1..=100).contains(&sz) {
                return Err(format!(
                    "container '{}' size {sz} out of 1..=100",
                    edge.as_str()
                ));
            }
            slot.size = sz as u16;
        }
        if let Some(shows_str) = prop_str(node, "shows") {
            slot.shows = ContainerSurface::parse(shows_str)
                .ok_or_else(|| format!("unknown container surface '{shows_str}'"))?;
        }
    }
    Ok(())
}

fn parse_activities_doc(
    doc: &KdlDocument,
    routes: &mut BTreeMap<ActivityEvent, Vec<ActivityRoute>>,
) -> Result<(), String> {
    let mut named_defs: BTreeMap<String, ActivityRoute> = BTreeMap::new();
    for node in doc.nodes() {
        let name = node.name().value();
        if let Some(ev) = ActivityEvent::parse(name) {
            let entry = routes.entry(ev).or_default();
            if let Some(children) = node.children() {
                for act_node in children.nodes() {
                    if act_node.name().value() == "activity" {
                        entry.push(parse_activity_route_node(act_node)?);
                    }
                }
            }
        } else if name == "activity" {
            let route = parse_activity_route_node(node)?;
            if let Some(ev_str) = prop_str(node, "event").or_else(|| prop_str(node, "on")) {
                let ev = ActivityEvent::parse(ev_str)
                    .ok_or_else(|| format!("unknown activity event '{ev_str}'"))?;
                routes.entry(ev).or_default().push(route);
            } else {
                named_defs.insert(route.name.clone(), route);
            }
        } else if name == "on" {
            let ev_str = first_arg_str(node)
                .or_else(|| prop_str(node, "event"))
                .ok_or_else(|| "`on` activity block requires an event name".to_string())?;
            let ev = ActivityEvent::parse(ev_str)
                .ok_or_else(|| format!("unknown activity event '{ev_str}'"))?;
            let entry = routes.entry(ev).or_default();
            if let Some(children) = node.children() {
                for cnode in children.nodes() {
                    match cnode.name().value() {
                        "run" => {
                            let target_name = first_arg_str(cnode)
                                .ok_or_else(|| "`run` requires an activity name".to_string())?;
                            if let Some(def) = named_defs.get(target_name) {
                                entry.push(def.clone());
                            } else {
                                entry.push(parse_activity_route_node(cnode)?);
                            }
                        }
                        "activity" => {
                            entry.push(parse_activity_route_node(cnode)?);
                        }
                        _ => {}
                    }
                }
            }
        } else {
            return Err(format!("unknown activity event or node '{name}'"));
        }
    }
    Ok(())
}

fn parse_activity_route_node(node: &KdlNode) -> Result<ActivityRoute, String> {
    let act_name = first_arg_str(node)
        .or_else(|| prop_str(node, "name"))
        .unwrap_or("Activity")
        .to_string();
    if let Some(builtin_s) = prop_str(node, "builtin") {
        let b = BuiltinActivity::parse(builtin_s)
            .ok_or_else(|| format!("unknown builtin activity '{builtin_s}'"))?;
        Ok(ActivityRoute {
            name: act_name,
            target: ActivityTarget::Builtin(b),
        })
    } else if let Some(script_s) = prop_str(node, "script") {
        Ok(ActivityRoute {
            name: act_name,
            target: ActivityTarget::Script(script_s.to_string()),
        })
    } else {
        // Infer builtin from canonical activity name like `GitStatus`, `Welcome`, etc.
        let inferred = match act_name.as_str() {
            "Welcome" | "welcome" => Some(BuiltinActivity::Welcome),
            "GitStatus" | "git-status" => Some(BuiltinActivity::GitStatus),
            "Notification" | "Notice" | "notification" => Some(BuiltinActivity::Notification),
            "Vimcp" | "VimcpBlock" | "VimcpTerminal" | "vimcp" => Some(BuiltinActivity::Vimcp),
            "PiLastSessionByPane" | "PiLastSession" | "pi-last-session-by-pane" => {
                Some(BuiltinActivity::PiLastSessionByPane)
            }
            _ => None,
        };
        if let Some(b) = inferred {
            Ok(ActivityRoute {
                name: act_name,
                target: ActivityTarget::Builtin(b),
            })
        } else {
            Err(format!(
                "activity '{act_name}' must specify builtin=\"...\" or script=\"...\""
            ))
        }
    }
}

fn parse_client_node(node: &KdlNode) -> Result<ClientPresence, String> {
    let id = prop_id_string(node, "id")
        .or_else(|| first_arg_id_string(node))
        .ok_or_else(|| "client node missing id".to_string())?;
    let session = prop_id_string(node, "session").unwrap_or_else(|| "1".to_string());
    let profile = prop_str(node, "profile").map(str::to_string);
    let mut c = ClientPresence::new(id, session, profile);

    if let Some(children) = node.children() {
        for cn in children.nodes() {
            match cn.name().value() {
                "overlays" => {
                    c.pane_fullscreen = prop_bool(cn, "fullscreen").unwrap_or(false);
                    c.help_open = prop_bool(cn, "help").unwrap_or(false);
                    c.direct_surface = prop_str(cn, "direct").and_then(DirectSurface::parse);
                    c.open_drawers.clear();
                    for e in positional_entries(cn) {
                        if let Some(es) = entry_str(e).and_then(Edge::parse) {
                            if !c.open_drawers.contains(&es) {
                                c.open_drawers.push(es);
                            }
                        }
                    }
                }
                "navigation" => {
                    c.navigation = positional_entries(cn)
                        .next()
                        .and_then(entry_bool)
                        .or_else(|| prop_bool(cn, "open"))
                        .unwrap_or(false);
                }
                "nav-tabs" => {
                    c.active_nav_tab = prop_usize(cn, "active").unwrap_or(1).max(1);
                    if let Some(tchildren) = cn.children() {
                        let mut tabs = Vec::new();
                        for tn in tchildren.nodes() {
                            if tn.name().value() == "tab" {
                                let mut t = NavTab::default();
                                if let Some(title) = first_arg_str(tn) {
                                    t.title = title.to_string();
                                }
                                if let Some(r) = prop_str(tn, "repr").and_then(NavRepr::parse) {
                                    t.repr = r;
                                }
                                if let Some(col) =
                                    prop_str(tn, "col").and_then(HierarchyLevel::parse)
                                {
                                    t.cursor.column = col;
                                }
                                t.cursor.session = prop_usize(tn, "s").unwrap_or(1).max(1);
                                t.cursor.workspace = prop_usize(tn, "ws").unwrap_or(1).max(1);
                                t.cursor.window = prop_usize(tn, "win").unwrap_or(1).max(1);
                                t.cursor.pane = prop_usize(tn, "p").unwrap_or(1).max(1);
                                t.query = prop_str(tn, "query").unwrap_or("").to_string();
                                t.query_frozen = prop_bool(tn, "frozen").unwrap_or(false);
                                tabs.push(t);
                            }
                        }
                        if !tabs.is_empty() {
                            c.nav_tabs = tabs;
                        }
                    }
                }
                "nav-list" => {
                    c.nav_list = parse_ls_all_node(cn);
                }
                "ls-all" => {
                    c.ls_all = parse_ls_all_node(cn);
                }
                "visits" => {
                    if let Some(t) = prop_str(cn, "tab").and_then(VisitsTab::parse) {
                        c.visits.tab = t;
                    }
                    c.visits.cursor = prop_usize(cn, "cursor").unwrap_or(0);
                    c.visits.seq = prop_u64(cn, "seq").unwrap_or(0);
                    if let Some(vch) = cn.children() {
                        c.visits.entries.clear();
                        for vn in vch.nodes() {
                            if vn.name().value() == "visit" {
                                c.visits.entries.push(VisitRecord {
                                    session_id: prop_str(vn, "session")
                                        .unwrap_or("1")
                                        .to_string(),
                                    frame_token: prop_u64(vn, "frame").unwrap_or(1),
                                    pane_uid: prop_u64(vn, "pane").unwrap_or(1),
                                    label: prop_str(vn, "label").unwrap_or("").to_string(),
                                    visit_count: prop_u64(vn, "count").unwrap_or(1),
                                    dwell_ms: prop_u64(vn, "dwell-ms").unwrap_or(0),
                                    last_seq: prop_u64(vn, "seq").unwrap_or(1),
                                });
                            }
                        }
                    }
                }
                "shelf" => {
                    if let Some(payload) = prop_str(cn, "payload") {
                        c.shelf = serde_json::from_str(payload).ok();
                    }
                }
                "vimcp" => {
                    let kind = prop_str(cn, "kind")
                        .and_then(VimcpKind::parse)
                        .unwrap_or(VimcpKind::View);
                    let cursor_x = prop_u64(cn, "x").unwrap_or(0) as u16;
                    let cursor_y = prop_usize(cn, "y").unwrap_or(0);
                    let rectangular = prop_bool(cn, "rect").unwrap_or(false);
                    let anchor = match (prop_u64(cn, "anchor-x"), prop_usize(cn, "anchor-y")) {
                        (Some(ax), Some(ay)) => Some((ax as u16, ay)),
                        _ => None,
                    };
                    c.vimcp = Some(VimcpPresence {
                        kind,
                        cursor_x,
                        cursor_y,
                        anchor,
                        rectangular,
                    });
                }
                "search-popup" => {
                    c.search_popup.open = prop_bool(cn, "open").unwrap_or(false);
                    c.search_popup.query = prop_str(cn, "query").unwrap_or("").to_string();
                    c.search_popup.browsing = prop_bool(cn, "browsing").unwrap_or(false);
                    if let Some(col) = prop_str(cn, "column").and_then(SearchColumn::parse) {
                        c.search_popup.column = col;
                    }
                }
                "message" => {
                    c.message = first_arg_str(cn).map(str::to_string);
                }
                _ => {}
            }
        }
    }

    Ok(c)
}

fn parse_ls_all_node(cn: &KdlNode) -> LsAllState {
    LsAllState {
        mode: prop_str(cn, "mode")
            .and_then(LsAllItemMode::parse)
            .unwrap_or(LsAllItemMode::Pane),
        ascending: prop_bool(cn, "ascending").unwrap_or(true),
        sort_tab: prop_str(cn, "sort")
            .and_then(LsAllSortTab::parse)
            .unwrap_or(LsAllSortTab::Fs),
        cursor: prop_usize(cn, "cursor").unwrap_or(0),
    }
}

// ---------- Formatting: Session State ----------

pub fn format_session_kdl(sess: &SessionState) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "session {} name={} sequence={} active={} {{",
        kdl_quote(&sess.id),
        kdl_quote(&sess.name),
        sess.sequence,
        sess.active
    );

    let _ = writeln!(s, "    containers {{");
    for edge in Edge::ALL {
        let c = sess.containers.get(edge);
        let dim_key = if edge.is_horizontal_bar() {
            "height"
        } else {
            "width"
        };
        let _ = writeln!(
            s,
            "        {} {}={} shows={} focused-row={} {{",
            edge.as_str(),
            dim_key,
            c.size,
            kdl_quote(c.shows.as_str()),
            kdl_quote(c.focused_row.as_str())
        );
        let _ = writeln!(s, "            global active={} {{", c.global_tabs.active);
        for tab in &c.global_tabs.tabs {
            let _ = writeln!(
                s,
                "                tab {} terminal={}",
                kdl_quote(&tab.name),
                kdl_quote(&tab.terminal)
            );
        }
        let _ = writeln!(s, "            }}");
        for (&pane_uid, list) in &c.local_tabs {
            if !list.tabs.is_empty() {
                let _ = writeln!(
                    s,
                    "            local pane={} active={} {{",
                    pane_uid, list.active
                );
                for tab in &list.tabs {
                    let _ = writeln!(
                        s,
                        "                tab {} terminal={}",
                        kdl_quote(&tab.name),
                        kdl_quote(&tab.terminal)
                    );
                }
                let _ = writeln!(s, "            }}");
            }
        }
        let _ = writeln!(s, "        }}");
    }
    let _ = writeln!(s, "    }}");

    for term in &sess.terminals {
        let _ = write!(
            s,
            "    terminal {} command={} cwd={}",
            kdl_quote(&term.id),
            kdl_quote(&term.command),
            kdl_quote(&term.cwd)
        );
        if let Some(pid) = term.pid {
            let _ = write!(s, " pid={pid}");
        }
        let _ = write!(
            s,
            " program={} title={} status={}",
            kdl_quote(&term.program),
            kdl_quote(&term.title),
            kdl_quote(term.status.as_str())
        );
        if term.args.is_empty() {
            let _ = writeln!(s);
        } else {
            let _ = writeln!(s, " {{");
            let _ = write!(s, "        args");
            for a in &term.args {
                let _ = write!(s, " {}", kdl_quote(a));
            }
            let _ = writeln!(s);
            let _ = writeln!(s, "    }}");
        }
    }

    for ws in &sess.workspaces {
        let _ = writeln!(
            s,
            "    workspace {} layout={} active={} {{",
            kdl_quote(&ws.name),
            kdl_quote(&ws.layout),
            ws.active
        );
        for win in &ws.windows {
            let _ = writeln!(
                s,
                "        window {} layout={} active={} {{",
                kdl_quote(&win.name),
                kdl_quote(&win.layout),
                win.active
            );
            for pane in &win.panes {
                let _ = write!(
                    s,
                    "            pane {} uid={} terminal={}",
                    kdl_quote(&pane.name),
                    pane.uid,
                    kdl_quote(&pane.terminal)
                );
                if let Some(ref pi_cmd) = pane.pi_command {
                    let _ = write!(s, " pi-command={}", kdl_quote(pi_cmd));
                }
                if let Some(ref pi_sess) = pane.pi_session {
                    let _ = write!(s, " pi-session={}", kdl_quote(pi_sess));
                }
                let _ = writeln!(s);
            }
            for split in &win.splits {
                format_split_node(&mut s, split, 12);
            }
            let _ = writeln!(s, "        }}");
        }
        let _ = writeln!(s, "    }}");
    }

    let _ = writeln!(s, "}}");
    s
}

fn format_split_node(s: &mut String, node: &SplitNode, indent: usize) {
    let pad = " ".repeat(indent);
    match node {
        SplitNode::Leaf(uid) => {
            let _ = writeln!(s, "{pad}leaf {uid}");
        }
        SplitNode::Split {
            axis,
            share,
            first,
            second,
        } => {
            let _ = writeln!(s, "{pad}split {} share={} {{", axis.as_str(), share);
            format_split_node(s, first, indent + 4);
            format_split_node(s, second, indent + 4);
            let _ = writeln!(s, "{pad}}}");
        }
    }
}

// ---------- Parsing: Session State ----------

pub fn parse_session_kdl(
    src: &str,
    container_defaults: &ContainerDefaults,
) -> Result<SessionState, String> {
    let doc = parse_kdl_v2_or_v1(src)?;
    if let Some(snode) = doc.nodes().iter().find(|n| n.name().value() == "session") {
        let sess = parse_session_node(snode, container_defaults)?;
        sess.validate()?;
        Ok(sess)
    } else {
        // Also support top-level session properties/nodes without outer `session` wrapper.
        let sess = parse_session_children("1", "1", 1, 1, &doc, container_defaults)?;
        sess.validate()?;
        Ok(sess)
    }
}

fn parse_session_node(
    node: &KdlNode,
    container_defaults: &ContainerDefaults,
) -> Result<SessionState, String> {
    let id = prop_id_string(node, "id")
        .or_else(|| first_arg_id_string(node))
        .ok_or_else(|| "session missing id".to_string())?;
    let name = prop_str(node, "name")
        .map(str::to_string)
        .or_else(|| first_arg_str(node).map(str::to_string))
        .unwrap_or_else(|| id.clone());
    let sequence = prop_u64(node, "sequence").unwrap_or(1);
    let active = prop_usize(node, "active").unwrap_or(1);
    let empty_doc = KdlDocument::new();
    let children = node.children().unwrap_or(&empty_doc);
    parse_session_children(&id, &name, sequence, active, children, container_defaults)
}

fn parse_session_children(
    id: &str,
    name: &str,
    mut sequence: u64,
    active: usize,
    doc: &KdlDocument,
    container_defaults: &ContainerDefaults,
) -> Result<SessionState, String> {
    let mut containers = SessionContainers::from_defaults(container_defaults);
    let mut terminals = Vec::new();
    let mut workspaces = Vec::new();
    let mut resolved_id = id.to_string();
    let mut resolved_name = name.to_string();
    let mut resolved_active = active;

    for node in doc.nodes() {
        match node.name().value() {
            "id" => {
                if let Some(v) = first_arg_str(node) {
                    resolved_id = v.to_string();
                }
            }
            "name" => {
                if let Some(v) = first_arg_str(node) {
                    resolved_name = v.to_string();
                }
            }
            "sequence" => {
                if let Some(v) = first_arg_i64(node).and_then(|x| u64::try_from(x).ok()) {
                    sequence = v;
                }
            }
            "active" => {
                if let Some(v) = first_arg_i64(node).and_then(|x| usize::try_from(x).ok()) {
                    resolved_active = v;
                }
            }
            "containers" => {
                if let Some(ch) = node.children() {
                    parse_session_containers(ch, &mut containers)?;
                }
            }
            "terminal" => {
                terminals.push(parse_terminal_node(node)?);
            }
            "workspace" => {
                workspaces.push(parse_workspace_node(node, &mut sequence)?);
            }
            _ => {}
        }
    }

    for ws in &workspaces {
        for win in &ws.windows {
            for p in &win.panes {
                if p.uid > sequence {
                    sequence = p.uid;
                }
            }
        }
    }

    let sess = SessionState {
        id: resolved_id,
        name: resolved_name,
        sequence,
        active: resolved_active,
        containers,
        terminals,
        workspaces,
    };
    Ok(sess)
}

fn parse_session_containers(
    doc: &KdlDocument,
    containers: &mut SessionContainers,
) -> Result<(), String> {
    for node in doc.nodes() {
        let edge = resolve_container_edge(node)?;
        let slot = containers.get_mut(edge);
        if let Some(sz) = prop_i64(node, "height")
            .or_else(|| prop_i64(node, "width"))
            .or_else(|| prop_i64(node, "size"))
        {
            if !(1..=100).contains(&sz) {
                return Err(format!(
                    "container '{}' size {sz} out of 1..=100",
                    edge.as_str()
                ));
            }
            slot.size = sz as u16;
        }
        if let Some(sh) = prop_str(node, "shows") {
            slot.shows = ContainerSurface::parse(sh)
                .ok_or_else(|| format!("unknown container surface '{sh}'"))?;
        }
        if let Some(fr) = prop_str(node, "focused-row") {
            slot.focused_row = DrawerRow::parse(fr)
                .ok_or_else(|| format!("unknown drawer row '{fr}'"))?;
        }
        if let Some(ch) = node.children() {
            for rnode in ch.nodes() {
                match rnode.name().value() {
                    "global" => {
                        slot.global_tabs = parse_drawer_tab_list(rnode)?;
                    }
                    "local" => {
                        let pane_uid = prop_u64(rnode, "pane")
                            .or_else(|| first_arg_i64(rnode).and_then(|v| u64::try_from(v).ok()))
                            .ok_or_else(|| "local drawer tabs missing pane uid".to_string())?;
                        let list = parse_drawer_tab_list(rnode)?;
                        slot.local_tabs.insert(pane_uid, list);
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn parse_drawer_tab_list(node: &KdlNode) -> Result<DrawerTabList, String> {
    let mut tabs = Vec::new();
    if let Some(ch) = node.children() {
        for tn in ch.nodes() {
            if tn.name().value() == "tab" {
                let name = first_arg_id_string(tn).unwrap_or_else(|| "tab".to_string());
                let terminal = prop_id_string(tn, "terminal")
                    .ok_or_else(|| "drawer tab missing terminal=\"...\"".to_string())?;
                tabs.push(DrawerTerminalTab { name, terminal });
            }
        }
    }
    let active = prop_usize(node, "active").unwrap_or(usize::from(!tabs.is_empty()));
    let mut list = DrawerTabList { active, tabs };
    list.clamp_active();
    Ok(list)
}

fn parse_terminal_node(node: &KdlNode) -> Result<TerminalSpec, String> {
    let id = prop_id_string(node, "id")
        .or_else(|| first_arg_id_string(node))
        .ok_or_else(|| "terminal node missing id".to_string())?;
    let command = prop_str(node, "command")
        .map(str::to_string)
        .unwrap_or_else(default_shell_string);
    let cwd = prop_str(node, "cwd").unwrap_or("/").to_string();
    let pid = prop_u64(node, "pid").and_then(|v| u32::try_from(v).ok());
    let program = prop_str(node, "program").unwrap_or("").to_string();
    let title = prop_str(node, "title").unwrap_or("").to_string();
    let status = match prop_str(node, "status") {
        Some(s) => TerminalStatus::parse(s)
            .ok_or_else(|| format!("invalid terminal status '{s}'"))?,
        None => TerminalStatus::Running,
    };
    let mut args = Vec::new();
    if let Some(ch) = node.children() {
        for cn in ch.nodes() {
            if cn.name().value() == "args" {
                for e in positional_entries(cn) {
                    if let Some(s) = entry_str(e) {
                        args.push(s.to_string());
                    }
                }
            }
        }
    }
    Ok(TerminalSpec {
        id,
        command,
        args,
        cwd,
        pid,
        program,
        title,
        status,
    })
}

fn parse_workspace_node(node: &KdlNode, seq: &mut u64) -> Result<WorkspaceState, String> {
    let name = first_arg_str(node)
        .or_else(|| prop_str(node, "name"))
        .unwrap_or("workspace")
        .to_string();
    let layout = prop_str(node, "layout").unwrap_or("tabs").to_string();
    let active = prop_usize(node, "active").unwrap_or(1);
    let mut windows = Vec::new();
    if let Some(ch) = node.children() {
        for cn in ch.nodes() {
            if cn.name().value() == "window" {
                windows.push(parse_window_node(cn, seq)?);
            }
        }
    }
    Ok(WorkspaceState {
        name,
        layout,
        active,
        windows,
    })
}

fn parse_window_node(node: &KdlNode, seq: &mut u64) -> Result<WindowState, String> {
    let name = first_arg_str(node)
        .or_else(|| prop_str(node, "name"))
        .unwrap_or("window")
        .to_string();
    let layout = prop_str(node, "layout").unwrap_or("tabs").to_string();
    let active = prop_usize(node, "active").unwrap_or(1);
    let mut panes = Vec::new();
    let mut splits = Vec::new();
    if let Some(ch) = node.children() {
        for cn in ch.nodes() {
            match cn.name().value() {
                "pane" => {
                    let uid = match prop_u64(cn, "uid") {
                        Some(u) => u,
                        None => {
                            *seq += 1;
                            *seq
                        }
                    };
                    let pname = first_arg_id_string(cn)
                        .or_else(|| prop_id_string(cn, "name"))
                        .unwrap_or_else(|| format!("pane-{uid}"));
                    let terminal = prop_id_string(cn, "terminal")
                        .ok_or_else(|| format!("pane '{pname}' missing terminal=\"...\""))?;
                    let pi_session = prop_str(cn, "pi-session").map(str::to_string);
                    let pi_command = prop_str(cn, "pi-command").map(str::to_string);
                    panes.push(PaneState {
                        uid,
                        name: pname,
                        terminal,
                        pi_session,
                        pi_command,
                    });
                }
                "split" => {
                    splits.push(parse_split_node(cn)?);
                }
                _ => {}
            }
        }
    }
    Ok(WindowState {
        name,
        layout,
        active,
        panes,
        splits,
    })
}

fn parse_split_node(node: &KdlNode) -> Result<SplitNode, String> {
    match node.name().value() {
        "leaf" => {
            let uid = first_arg_i64(node)
                .and_then(|v| u64::try_from(v).ok())
                .or_else(|| prop_u64(node, "uid"))
                .ok_or_else(|| "split leaf missing pane uid".to_string())?;
            Ok(SplitNode::Leaf(uid))
        }
        "split" => {
            let axis_s = first_arg_str(node)
                .or_else(|| prop_str(node, "axis"))
                .ok_or_else(|| "split node missing horizontal|vertical axis".to_string())?;
            let axis = SplitAxis::parse(axis_s)
                .ok_or_else(|| format!("invalid split axis '{axis_s}'"))?;
            let share_raw = prop_i64(node, "share").unwrap_or(500);
            if !(1..=999).contains(&share_raw) {
                return Err(format!("split share {share_raw} out of 1..=999"));
            }
            let ch = node
                .children()
                .ok_or_else(|| "split node missing children".to_string())?;
            let child_nodes: Vec<&KdlNode> = ch
                .nodes()
                .iter()
                .filter(|n| matches!(n.name().value(), "leaf" | "split"))
                .collect();
            if child_nodes.len() != 2 {
                return Err(format!(
                    "binary split node must have exactly 2 children, found {}",
                    child_nodes.len()
                ));
            }
            let first = parse_split_node(child_nodes[0])?;
            let second = parse_split_node(child_nodes[1])?;
            Ok(SplitNode::Split {
                axis,
                share: share_raw as u16,
                first: Box::new(first),
                second: Box::new(second),
            })
        }
        other => Err(format!("unexpected node '{other}' inside split tree")),
    }
}

pub fn default_shell_string() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string())
}

// ---------- Tracked Single-Writer Persistence ----------

#[derive(Debug)]
pub enum ExternalSync<T> {
    Unchanged,
    Adopted(T),
    Invalid(String),
}

/// Single-writer tracked KDL file with content-comparison external edit detection.
/// Never overwrites an invalid external edit on disk.
#[derive(Debug, Clone)]
pub struct TrackedKdlFile {
    path: PathBuf,
    last_written: Option<Vec<u8>>,
    invalid_external_error: Option<String>,
}

impl TrackedKdlFile {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_written: None,
            invalid_external_error: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record_initial_bytes(&mut self, bytes: Vec<u8>) {
        self.last_written = Some(bytes);
        self.invalid_external_error = None;
    }

    pub fn invalid_error(&self) -> Option<&str> {
        self.invalid_external_error.as_deref()
    }

    pub fn check_external<T, F>(&mut self, parser: F) -> ExternalSync<T>
    where
        F: FnOnce(&str) -> Result<T, String>,
    {
        let disk_bytes = match fs::read(&self.path) {
            Ok(b) => b,
            Err(_) => return ExternalSync::Unchanged,
        };
        if self
            .last_written
            .as_ref()
            .is_some_and(|prev| prev == &disk_bytes)
        {
            return ExternalSync::Unchanged;
        }
        let text = match std::str::from_utf8(&disk_bytes) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("external edit in '{}' is not UTF-8: {e}", self.path.display());
                self.invalid_external_error = Some(msg.clone());
                return ExternalSync::Invalid(msg);
            }
        };
        match parser(text) {
            Ok(parsed) => {
                self.last_written = Some(disk_bytes);
                self.invalid_external_error = None;
                ExternalSync::Adopted(parsed)
            }
            Err(err) => {
                let msg = format!(
                    "invalid external edit in '{}': {err}",
                    self.path.display()
                );
                self.invalid_external_error = Some(msg.clone());
                ExternalSync::Invalid(msg)
            }
        }
    }

    pub fn write_validated(&mut self, formatted_kdl: &str) -> Result<(), String> {
        if let Some(ref err) = self.invalid_external_error {
            // Re-check whether user still has invalid bytes on disk; never overwrite invalid external file!
            return Err(err.clone());
        }
        let bytes = formatted_kdl.as_bytes().to_vec();
        atomic_write_0600(&self.path, &bytes)
            .map_err(|e| format!("failed writing '{}': {e}", self.path.display()))?;
        self.last_written = Some(bytes);
        Ok(())
    }
}

/// Loads or initializes the global catalog on server startup, automatically importing
/// legacy monolithic `state.kdl` files on first start and clearing disconnected clients.
pub type BootstrappedCatalog = (CatalogState, TrackedKdlFile, Vec<(SessionState, TrackedKdlFile)>);

pub fn load_or_bootstrap_catalog(
    paths: &ResolvedPaths,
) -> Result<BootstrappedCatalog, String> {
    let mut catalog_tracker = TrackedKdlFile::new(paths.global_state.clone());
    let mut loaded_sessions = Vec::new();

    if paths.global_state.exists() {
        let bytes = fs::read(&paths.global_state)
            .map_err(|e| format!("failed reading '{}': {e}", paths.global_state.display()))?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|e| format!("'{}' is not UTF-8: {e}", paths.global_state.display()))?;
        let mut parsed = parse_catalog_kdl(text)?;
        // Disconnected clients are cleared on restart.
        parsed.catalog.clients.clear();

        // If `global-state.kdl` held inline monolithic sessions, split them out automatically.
        for mut sess in parsed.inline_sessions {
            for t in &mut sess.terminals {
                t.pid = None;
                if t.status == TerminalStatus::Running {
                    t.status = TerminalStatus::Running;
                }
            }
            let s_path = paths.session_state_path(&sess.id);
            let mut s_tracker = TrackedKdlFile::new(s_path);
            let formatted = format_session_kdl(&sess);
            s_tracker.write_validated(&formatted)?;
            loaded_sessions.push((sess, s_tracker));
        }

        for sid in &parsed.catalog.sessions {
            if loaded_sessions.iter().any(|(s, _)| &s.id == sid) {
                continue;
            }
            let s_path = paths.session_state_path(sid);
            if s_path.exists() {
                let s_bytes = fs::read(&s_path)
                    .map_err(|e| format!("failed reading '{}': {e}", s_path.display()))?;
                let s_text = std::str::from_utf8(&s_bytes)
                    .map_err(|e| format!("'{}' is not UTF-8: {e}", s_path.display()))?;
                let mut sess = parse_session_kdl(s_text, &parsed.catalog.containers)?;
                for t in &mut sess.terminals {
                    t.pid = None;
                }
                let mut s_tracker = TrackedKdlFile::new(s_path);
                s_tracker.record_initial_bytes(s_bytes);
                loaded_sessions.push((sess, s_tracker));
            }
        }

        let cat_kdl = format_catalog_kdl(&parsed.catalog);
        catalog_tracker.write_validated(&cat_kdl)?;
        return Ok((parsed.catalog, catalog_tracker, loaded_sessions));
    }

    // Check legacy monolithic `state.kdl` in the same directory on first start!
    if let Some(legacy_path) = paths.legacy_monolithic_state_path() {
        if legacy_path.exists() {
            let bytes = fs::read(&legacy_path)
                .map_err(|e| format!("failed reading legacy '{}': {e}", legacy_path.display()))?;
            let text = std::str::from_utf8(&bytes)
                .map_err(|e| format!("legacy '{}' is not UTF-8: {e}", legacy_path.display()))?;
            let mut parsed = parse_catalog_kdl(text)?;
            parsed.catalog.clients.clear();
            for mut sess in parsed.inline_sessions {
                for t in &mut sess.terminals {
                    t.pid = None;
                }
                let s_path = paths.session_state_path(&sess.id);
                let mut s_tracker = TrackedKdlFile::new(s_path);
                let formatted = format_session_kdl(&sess);
                s_tracker.write_validated(&formatted)?;
                loaded_sessions.push((sess, s_tracker));
            }
            let cat_kdl = format_catalog_kdl(&parsed.catalog);
            catalog_tracker.write_validated(&cat_kdl)?;
            return Ok((parsed.catalog, catalog_tracker, loaded_sessions));
        }
    }

    let catalog = CatalogState::default();
    let cat_kdl = format_catalog_kdl(&catalog);
    catalog_tracker.write_validated(&cat_kdl)?;
    Ok((catalog, catalog_tracker, loaded_sessions))
}
