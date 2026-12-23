use crate::activities::*;
use crate::decoration::*;
use crate::git_worker::GitStatusWorker;
use crate::ipc::*;
use crate::kdl_state::*;
use crate::key_encode::*;
use crate::lua_plugin::*;
use crate::model::*;
use crate::paths::*;
use crate::pty::*;
use crate::render::*;
use crate::search::*;
use crate::vt_stream::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

static SHUTDOWN_SIGNALED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN_SIGNALED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    SHUTDOWN_SIGNALED.store(false, Ordering::SeqCst);
    unsafe {
        let _ = libc::signal(libc::SIGTERM, handle_shutdown_signal as *const () as libc::sighandler_t);
        let _ = libc::signal(libc::SIGINT, handle_shutdown_signal as *const () as libc::sighandler_t);
        let _ = libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

pub struct SessionOwner {
    pub state: SessionState,
    pub tracker: TrackedKdlFile,
    pub session_decoration: Option<PartialDecorationLayer>,
    pub session_decoration_raw: Option<Vec<u8>>,
}

struct PrivateConfigEditor {
    draft_path: PathBuf,
    emu: TerminalEmulator,
    pty: LivePtyProcess,
    rx: Receiver<PtyOutputMsg>,
}

#[derive(Debug, Clone)]
enum ActiveMouseDragKind {
    SplitBorder {
        session_id: String,
        window_idx_0: usize,
        split_idx: usize,
        path: Vec<bool>,
        axis: SplitAxis,
        container_rect: Rect,
    },
    DrawerBorder {
        session_id: String,
        edge: Edge,
    },
}

struct ConnectedClient {
    conn: NonBlockingClientConn,
    presence: ClientPresence,
    cols: u16,
    rows: u16,
    mode: ClientMode,
    drawer_insert_mode: bool,
    passthrough: bool,
    split_prefix_pending: bool,
    kitty_enabled: bool,
    modify_other_keys: bool,
    fg_rgb: (u8, u8, u8),
    bg_rgb: (u8, u8, u8),
    indexed_palette: BTreeMap<u8, (u8, u8, u8)>,
    dark_mode: bool,
    // Gesture tracking for `Ctrl+Alt+Backspace`
    last_escape_press: Option<Instant>,
    escape_held_since: Option<Instant>,
    escape_hold_fired: bool,
    escape_repeat_last: Option<Instant>,
    // Per-viewer state
    scroll_offsets: BTreeMap<(String, String), usize>,
    notifications: Vec<NotificationEntry>,
    notif_cursor: usize,
    toast: Option<ActiveToast>,
    prompt: Option<ActivePrompt>,
    help_filter: GraphemeEditor,
    help_filtering: bool,
    help_scroll: usize,
    vimcp_buf: Option<ActiveVimcpBuffer>,
    mouse_selection: Option<MouseDragSelection>,
    border_drag: Option<ActiveMouseDragKind>,
    drawer_tab_shelf: Option<(DrawerTerminalTab, bool)>,
    config_editor: Option<PrivateConfigEditor>,
    // Outer terminal diff & screen-mode state
    prev_buffer: Option<Buffer>,
    last_hit_map: ViewerHitMap,
    outer_alternate: Option<bool>,
    outer_mouse_capture: Option<bool>,
    last_outer_title: Option<String>,
    synced_history_gen: BTreeMap<(String, String), u64>,
    dirty: bool,
}

pub struct Coordinator {
    paths: ResolvedPaths,
    _lock: FileLock,
    listener: UnixListener,
    catalog: CatalogState,
    catalog_tracker: TrackedKdlFile,
    sessions: BTreeMap<String, SessionOwner>,
    runtime_terminals: BTreeMap<(String, String), RuntimeTerminal>,
    pty_tx: Sender<PtyOutputMsg>,
    pty_rx: Receiver<PtyOutputMsg>,
    global_layer: PartialDecorationLayer,
    profile_layers: BTreeMap<String, PartialDecorationLayer>,
    clients: BTreeMap<String, ConnectedClient>,
    pending_conns: Vec<NonBlockingClientConn>,
    next_client_seq: u64,
    welcome_panes: BTreeSet<u64>,
    git_worker: Option<GitStatusWorker>,
    should_quit: bool,
}

impl Coordinator {
    pub fn start_foreground(paths: ResolvedPaths) -> Result<(), String> {
        install_signal_handlers();

        let lock_path = paths.catalog_lock_path();
        let Some(mut lock) = FileLock::try_acquire_exclusive(&lock_path)
            .map_err(|e| format!("failed locking '{}': {e}", lock_path.display()))?
        else {
            return Err(format!(
                "another nui-carbon coordinator is already running for '{}'",
                paths.global_state.display()
            ));
        };
        let _ = lock.write_pid();

        let sock_path = paths.socket_path();
        let listener = bind_socket_0600(&sock_path)
            .map_err(|e| format!("failed binding socket '{}': {e}", sock_path.display()))?;

        let (catalog, catalog_tracker, loaded_sessions) = load_or_bootstrap_catalog(&paths)?;

        let global_snap = load_static_layer_with_history(
            &paths.global_decoration,
            DecorationLayerKind::Global,
            false,
            |layer| {
                let mut eff = EffectiveDecoration::default();
                eff.apply_layer(layer)?;
                let _ = LuaPluginEngine::load(&eff)?;
                Ok(())
            },
        )
        .unwrap_or_else(|_| SnapshotResult {
            layer: PartialDecorationLayer::default(),
            revision: None,
            source_text: String::new(),
        });

        let (pty_tx, pty_rx) = mpsc::channel();
        let git_worker = catalog
            .activities
            .has_git_status_enabled()
            .then(GitStatusWorker::spawn);

        let mut coord = Self {
            paths,
            _lock: lock,
            listener,
            catalog,
            catalog_tracker,
            sessions: BTreeMap::new(),
            runtime_terminals: BTreeMap::new(),
            pty_tx,
            pty_rx,
            global_layer: global_snap.layer,
            profile_layers: BTreeMap::new(),
            clients: BTreeMap::new(),
            pending_conns: Vec::new(),
            next_client_seq: 0,
            welcome_panes: BTreeSet::new(),
            git_worker,
            should_quit: false,
        };

        for (sess, tracker) in loaded_sessions {
            coord.register_loaded_session(sess, tracker);
        }
        coord.refresh_git_watched_paths();

        let res = coord.event_loop();
        coord.shutdown_cleanly();
        res
    }

    fn register_loaded_session(&mut self, mut sess: SessionState, mut tracker: TrackedKdlFile) {
        let sid = sess.id.clone();
        let sdec_path = self.paths.session_decoration_path(&sid);
        let (sdec, sdec_raw) = if sdec_path.exists() {
            match fs::read(&sdec_path) {
                Ok(bytes) => {
                    let parsed = std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|t| {
                            parse_decoration_layer(t, DecorationLayerKind::Session, &sdec_path).ok()
                        });
                    (parsed, Some(bytes))
                }
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

        let mut owner = SessionOwner {
            state: sess.clone(),
            tracker: tracker.clone(),
            session_decoration: sdec,
            session_decoration_raw: sdec_raw,
        };
        self.sync_bin_for_session(&sid, owner.session_decoration.as_ref());

        let active_main_tid = sess.active_pane().map(|p| p.terminal.clone());
        for term in &mut sess.terminals {
            let key = (sid.clone(), term.id.clone());
            let mut rt = RuntimeTerminal::new(24, 80);
            // Auto-revive an exited active main-pane shell on cold server bootstrap
            // (preserving intentional `stopped` terminals).
            if term.status == TerminalStatus::Exited
                && active_main_tid.as_deref() == Some(term.id.as_str())
            {
                term.status = TerminalStatus::Running;
            }
            if term.status == TerminalStatus::Running {
                match LivePtyProcess::spawn(
                    &sid,
                    &term.id,
                    &term.command,
                    &term.args,
                    &term.cwd,
                    24,
                    80,
                    &self.paths,
                    &[],
                    self.pty_tx.clone(),
                ) {
                    Ok(proc) => {
                        term.pid = proc.pid;
                        rt.process = Some(proc);
                    }
                    Err(_) => {
                        term.status = TerminalStatus::Exited;
                        term.pid = None;
                    }
                }
            }
            self.runtime_terminals.insert(key, rt);
        }

        owner.state = sess;
        let _ = tracker.write_validated(&format_session_kdl(&owner.state));
        owner.tracker = tracker;
        self.sessions.insert(sid, owner);
    }

    fn sync_bin_for_session(&self, session_id: &str, session_layer: Option<&PartialDecorationLayer>) {
        let mut eff = EffectiveDecoration::default();
        let _ = eff.apply_layer(&self.global_layer);
        if let Some(sl) = session_layer {
            let _ = eff.apply_layer(sl);
        }
        let mut cmd_names = BTreeSet::new();
        for names in eff.commands.values() {
            for n in names {
                cmd_names.insert(n.clone());
            }
        }
        let _ = sync_session_bin_dir(&self.paths, session_id, &cmd_names, &eff.pi_adapter_commands);
    }

    fn effective_decoration_for_client(&self, client_id: &str) -> EffectiveDecoration {
        let mut eff = EffectiveDecoration::default();
        let _ = eff.apply_layer(&self.global_layer);
        if let Some(client) = self.clients.get(client_id) {
            if let Some(ref prof_name) = client.presence.profile {
                if let Some(pl) = self.profile_layers.get(prof_name) {
                    let _ = eff.apply_layer(pl);
                }
            }
            // Session decoration overrides all viewer profiles for that session!
            if let Some(owner) = self.sessions.get(&client.presence.session) {
                if let Some(ref sl) = owner.session_decoration {
                    let _ = eff.apply_layer(sl);
                }
            }
        }
        eff
    }

    fn event_loop(&mut self) -> Result<(), String> {
        let tick_interval = Duration::from_millis(250);
        let drain_budget = Duration::from_millis(16);
        let mut last_tick = Instant::now();

        while !self.should_quit && !SHUTDOWN_SIGNALED.load(Ordering::SeqCst) {
            let drain_start = Instant::now();
            let mut did_work = false;

            while drain_start.elapsed() < drain_budget {
                let mut round_work = false;

                // 1. Accept incoming IPC sockets
                if let Ok((stream, _)) = self.listener.accept() {
                    if let Ok(conn) = NonBlockingClientConn::new(stream) {
                        self.pending_conns.push(conn);
                        round_work = true;
                    }
                }

                // 2. Poll handshake / one-shot control connections
                if !self.pending_conns.is_empty() && self.poll_pending_connections() {
                    round_work = true;
                }

                // 3. Poll attached viewer requests
                let client_ids: Vec<String> = self.clients.keys().cloned().collect();
                for cid in client_ids {
                    let reqs = if let Some(c) = self.clients.get_mut(&cid) {
                        let _ = c.conn.flush_nonblocking();
                        c.conn.poll_requests()
                    } else {
                        Vec::new()
                    };
                    if !reqs.is_empty() {
                        round_work = true;
                        for req in reqs {
                            self.handle_attached_client_request(&cid, req);
                        }
                    }
                }

                // 4. Drain PTY output chunks (bounded by 16ms total loop budget!)
                let mut pty_batches = 0usize;
                while pty_batches < 64 && drain_start.elapsed() < drain_budget {
                    match self.pty_rx.try_recv() {
                        Ok(msg) => {
                            round_work = true;
                            pty_batches += 1;
                            self.handle_pty_output(msg);
                        }
                        Err(_) => break,
                    }
                }

                // 5. Drain private fullscreen config editor PTYs
                self.poll_private_config_editors(&mut round_work);

                if round_work {
                    did_work = true;
                } else {
                    break;
                }
            }

            // 6. Drop slow or closed clients without blocking session mutation
            self.prune_closed_clients();

            // 7. Periodic 250ms tick
            if last_tick.elapsed() >= tick_interval {
                let elapsed_ms = last_tick.elapsed().as_millis() as u64;
                last_tick = Instant::now();
                self.on_periodic_tick(elapsed_ms.min(1000));
            }

            // 8. Render dirty clients & stream frame diffs + screen-mode switches
            self.render_dirty_clients();

            if !did_work {
                thread::sleep(Duration::from_millis(4));
            }
        }

        Ok(())
    }

    fn poll_pending_connections(&mut self) -> bool {
        let mut any = false;
        let mut keep = Vec::new();
        let conns = std::mem::take(&mut self.pending_conns);

        for mut conn in conns {
            let _ = conn.flush_nonblocking();
            let reqs = conn.poll_requests();
            if reqs.is_empty() {
                if !conn.slow_or_closed {
                    keep.push(conn);
                }
                continue;
            }
            any = true;
            let mut conn_opt = Some(conn);
            let mut role_verified = false;

            for req in reqs {
                let Some(ref mut c_ref) = conn_opt else {
                    break;
                };
                match req {
                    Request::Hello {
                        protocol_version,
                        binary_release,
                        role,
                    } => {
                        if protocol_version != IPC_PROTOCOL_VERSION
                            || binary_release != BINARY_RELEASE
                        {
                            let _ = c_ref.enqueue(&Response::VersionMismatch {
                                server_protocol: IPC_PROTOCOL_VERSION,
                                server_release: BINARY_RELEASE.to_string(),
                                message: format!(
                                    "version mismatch: client (proto={protocol_version}, release={binary_release}) != server (proto={IPC_PROTOCOL_VERSION}, release={BINARY_RELEASE})"
                                ),
                            });
                            let _ = c_ref.flush_nonblocking();
                            c_ref.slow_or_closed = true;
                            break;
                        }
                        match role {
                            HelloRole::Control => {
                                role_verified = true;
                            }
                            HelloRole::Attach {
                                target_session,
                                profile,
                                cols,
                                rows,
                                kitty_enabled,
                                dark_mode,
                            } => {
                                if let Some(owned_conn) = conn_opt.take() {
                                    self.attach_viewer_connection(
                                        owned_conn,
                                        target_session,
                                        profile,
                                        cols,
                                        rows,
                                        kitty_enabled,
                                        dark_mode,
                                    );
                                }
                                break;
                            }
                        }
                    }
                    other => {
                        if !role_verified {
                            let _ = c_ref.enqueue(&Response::Error {
                                message: "missing Hello handshake".to_string(),
                            });
                            c_ref.slow_or_closed = true;
                            break;
                        }
                        self.handle_control_request(c_ref, other);
                    }
                }
            }

            if let Some(mut rem_conn) = conn_opt {
                if !rem_conn.slow_or_closed {
                    let _ = rem_conn.flush_nonblocking();
                    keep.push(rem_conn);
                }
            }
        }

        self.pending_conns = keep;
        any
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_viewer_connection(
        &mut self,
        mut conn: NonBlockingClientConn,
        target_session: Option<String>,
        profile: Option<String>,
        cols: u16,
        rows: u16,
        kitty_enabled: bool,
        dark_mode: Option<bool>,
    ) {
        if let Some(ref prof_name) = profile {
            let ppath = self.paths.profile_decoration_path(prof_name);
            if let Ok(snap) = load_static_layer_with_history(
                &ppath,
                DecorationLayerKind::Profile,
                false,
                |_| Ok(()),
            ) {
                self.profile_layers.insert(prof_name.clone(), snap.layer);
            }
        }

        let sid = match self.ensure_or_create_session(target_session.as_deref()) {
            Ok(id) => id,
            Err(err) => {
                let _ = conn.enqueue(&Response::Error { message: err });
                let _ = conn.flush_nonblocking();
                return;
            }
        };

        self.next_client_seq += 1;
        let cid = self.next_client_seq.to_string();
        let mut presence = ClientPresence::new(cid.clone(), sid.clone(), profile);
        self.record_visit_for_presence(&mut presence);

        let _ = conn.enqueue(&Response::Attached {
            client_id: cid.clone(),
            session_id: sid.clone(),
        });

        let client = ConnectedClient {
            conn,
            presence,
            cols: cols.max(20),
            rows: rows.max(6),
            mode: ClientMode::Insert,
            drawer_insert_mode: false,
            passthrough: false,
            split_prefix_pending: false,
            kitty_enabled,
            modify_other_keys: !kitty_enabled,
            fg_rgb: (220, 220, 220),
            bg_rgb: (18, 18, 22),
            indexed_palette: BTreeMap::new(),
            dark_mode: dark_mode.unwrap_or(true),
            last_escape_press: None,
            escape_held_since: None,
            escape_hold_fired: false,
            escape_repeat_last: None,
            scroll_offsets: BTreeMap::new(),
            notifications: Vec::new(),
            notif_cursor: 0,
            toast: None,
            prompt: None,
            help_filter: GraphemeEditor::default(),
            help_filtering: false,
            help_scroll: 0,
            vimcp_buf: None,
            mouse_selection: None,
            border_drag: None,
            drawer_tab_shelf: None,
            config_editor: None,
            prev_buffer: None,
            last_hit_map: ViewerHitMap::default(),
            outer_alternate: None,
            outer_mouse_capture: None,
            last_outer_title: None,
            synced_history_gen: BTreeMap::new(),
            dirty: true,
        };

        let active_pane_not_running = self
            .sessions
            .get(&sid)
            .and_then(|o| o.state.active_pane())
            .and_then(|p| self.sessions.get(&sid)?.state.terminal_by_id(&p.terminal))
            .is_some_and(|t| t.status != TerminalStatus::Running);

        self.clients.insert(cid.clone(), client);
        if active_pane_not_running {
            self.open_or_raise_navigation(&cid);
        }
        self.resize_active_terminals_for_viewer(&cid);
        self.persist_catalog_clients();
    }

    fn ensure_or_create_session(&mut self, requested: Option<&str>) -> Result<String, String> {
        if let Some(req_id) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            if self.sessions.contains_key(req_id) {
                return Ok(req_id.to_string());
            }
            // Recover removed session if `<id>/state.kdl` exists on disk!
            let s_path = self.paths.session_state_path(req_id);
            if s_path.exists() {
                let text = fs::read_to_string(&s_path)
                    .map_err(|e| format!("failed reading '{}': {e}", s_path.display()))?;
                let mut sess = parse_session_kdl(&text, &self.catalog.containers)?;
                for t in &mut sess.terminals {
                    if t.status == TerminalStatus::Exited {
                        t.status = TerminalStatus::Running;
                    }
                    t.pid = None;
                }
                let tracker = TrackedKdlFile::new(s_path);
                if !self.catalog.sessions.iter().any(|s| s == req_id) {
                    self.catalog.sessions.push(req_id.to_string());
                }
                self.register_loaded_session(sess, tracker);
                self.persist_catalog_clients();
                self.refresh_git_watched_paths();
                return Ok(req_id.to_string());
            }

            return self.create_new_session(req_id, req_id, None);
        }

        if let Some(first) = self.catalog.sessions.first().cloned() {
            if self.sessions.contains_key(&first) {
                return Ok(first);
            }
        }
        self.create_new_session("main", "main", None)
    }

    fn create_new_session(
        &mut self,
        id: &str,
        name: &str,
        cwd_override: Option<&str>,
    ) -> Result<String, String> {
        self.check_catalog_external_before_mutation()?;
        let shell = default_shell_string();
        let cwd = cwd_override
            .map(str::to_string)
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "/".to_string());
        let sess = SessionState::new_default(id, name, &shell, &cwd, &self.catalog.containers);
        let s_path = self.paths.session_state_path(id);
        let mut tracker = TrackedKdlFile::new(s_path);
        tracker.write_validated(&format_session_kdl(&sess))?;

        if !self.catalog.sessions.iter().any(|s| s == id) {
            self.catalog.sessions.push(id.to_string());
        }
        let pane_uid = sess.active_pane().map(|p| p.uid);
        let term_id = sess.active_pane().map(|p| p.terminal.clone());
        self.register_loaded_session(sess, tracker);
        self.persist_catalog_clients();

        self.fire_activity(
            ActivityEvent::PaneCreated,
            ActivityContext {
                session_id: Some(id.to_string()),
                pane_uid,
                terminal_id: term_id,
                ..Default::default()
            },
        );
        self.refresh_git_watched_paths();
        Ok(id.to_string())
    }

    fn handle_control_request(&mut self, conn: &mut NonBlockingClientConn, req: Request) {
        match req {
            Request::List => {
                let sessions = self
                    .catalog
                    .sessions
                    .iter()
                    .filter_map(|sid| self.sessions.get(sid))
                    .map(|o| {
                        let s = &o.state;
                        let windows: usize = s.workspaces.iter().map(|w| w.windows.len()).sum();
                        let panes: usize = s
                            .workspaces
                            .iter()
                            .flat_map(|w| &w.windows)
                            .map(|w| w.panes.len())
                            .sum();
                        let running = s
                            .terminals
                            .iter()
                            .filter(|t| t.status == TerminalStatus::Running)
                            .count();
                        SessionSummaryDto {
                            id: s.id.clone(),
                            name: s.name.clone(),
                            workspaces: s.workspaces.len(),
                            windows,
                            panes,
                            running_terminals: running,
                            total_terminals: s.terminals.len(),
                        }
                    })
                    .collect();
                let clients = self
                    .clients
                    .values()
                    .map(|c| ClientSummaryDto {
                        id: c.presence.id.clone(),
                        session: c.presence.session.clone(),
                        profile: c.presence.profile.clone(),
                        cols: c.cols,
                        rows: c.rows,
                    })
                    .collect();
                let _ = conn.enqueue(&Response::ListReport { sessions, clients });
            }
            Request::Reload { profile } => match self.reload_decorations(profile.as_deref()) {
                Ok(msg) => {
                    self.mark_all_clients_dirty();
                    let _ = conn.enqueue(&Response::ReloadReport {
                        ok: true,
                        message: msg,
                    });
                }
                Err(err) => {
                    let _ = conn.enqueue(&Response::ReloadReport {
                        ok: false,
                        message: err,
                    });
                }
            },
            Request::Kill { apply } => {
                let sessions_count = self.sessions.len();
                let terminals_count: usize = self
                    .sessions
                    .values()
                    .map(|s| s.state.terminals.len())
                    .sum();
                let clients_count = self.clients.len();
                let msg = if apply {
                    format!(
                        "stopping catalog: {sessions_count} session(s), {terminals_count} terminal(s), {clients_count} client(s)"
                    )
                } else {
                    format!(
                        "observe only (add --apply to stop): {sessions_count} session(s), {terminals_count} terminal(s), {clients_count} client(s)"
                    )
                };
                let _ = conn.enqueue(&Response::KillReport {
                    applied: apply,
                    sessions_count,
                    terminals_count,
                    clients_count,
                    message: msg,
                });
                let _ = conn.flush_nonblocking();
                if apply {
                    self.should_quit = true;
                }
            }
            Request::SwitchViewerSession {
                from_session,
                terminal_id,
                target_session,
            } => {
                let viewer_id = self.resolve_viewer_for_terminal(&from_session, &terminal_id);
                let Some(cid) = viewer_id else {
                    let _ = conn.enqueue(&Response::Error {
                        message: format!(
                            "no connected viewer found for session '{from_session}' terminal '{terminal_id}'"
                        ),
                    });
                    return;
                };
                match self.ensure_or_create_session(Some(&target_session)) {
                    Ok(sid) => {
                        self.switch_client_to_session(&cid, &sid, None);
                        let _ = conn.enqueue(&Response::Ack {
                            message: format!("switched viewer {cid} to session '{sid}'"),
                        });
                    }
                    Err(err) => {
                        let _ = conn.enqueue(&Response::Error { message: err });
                    }
                }
            }
            Request::CallCommand {
                from_session,
                terminal_id,
                command,
                args: _,
            } => {
                let Some(cid) = self.resolve_viewer_for_terminal(&from_session, &terminal_id) else {
                    let _ = conn.enqueue(&Response::Error {
                        message: "no connected viewer found for this terminal".to_string(),
                    });
                    return;
                };
                let eff = self.effective_decoration_for_client(&cid);
                let Some(action) = eff.command_action(&command) else {
                    let _ = conn.enqueue(&Response::Error {
                        message: format!("unknown decoration command '{command}'"),
                    });
                    return;
                };
                self.execute_action(&cid, action);
                let _ = conn.enqueue(&Response::Ack {
                    message: format!("invoked '{command}' on viewer {cid}"),
                });
            }
            _ => {}
        }
    }

    fn resolve_viewer_for_terminal(&self, session_id: &str, terminal_id: &str) -> Option<String> {
        if let Some(rt) = self
            .runtime_terminals
            .get(&(session_id.to_string(), terminal_id.to_string()))
        {
            if let Some(ref last_cid) = rt.last_typing_client {
                if self.clients.contains_key(last_cid) {
                    return Some(last_cid.clone());
                }
            }
        }
        // Fallback: any connected viewer currently viewing `session_id`
        self.clients
            .iter()
            .find(|(_, c)| c.presence.session == session_id)
            .map(|(cid, _)| cid.clone())
            .or_else(|| self.clients.keys().next().cloned())
    }

    fn reload_decorations(&mut self, profile_hint: Option<&str>) -> Result<String, String> {
        let global_snap = load_static_layer_with_history(
            &self.paths.global_decoration,
            DecorationLayerKind::Global,
            true,
            |layer| {
                let mut eff = EffectiveDecoration::default();
                eff.apply_layer(layer)?;
                let _ = LuaPluginEngine::load(&eff)?;
                Ok(())
            },
        )?;

        let mut profile_names: BTreeSet<String> = self.profile_layers.keys().cloned().collect();
        if let Some(p) = profile_hint {
            profile_names.insert(p.to_string());
        }
        for c in self.clients.values() {
            if let Some(ref p) = c.presence.profile {
                profile_names.insert(p.clone());
            }
        }

        let mut new_profiles = BTreeMap::new();
        for pname in profile_names {
            let ppath = self.paths.profile_decoration_path(&pname);
            let psnap = load_static_layer_with_history(
                &ppath,
                DecorationLayerKind::Profile,
                true,
                |layer| {
                    let mut eff = EffectiveDecoration::default();
                    eff.apply_layer(&global_snap.layer)?;
                    eff.apply_layer(layer)?;
                    let _ = LuaPluginEngine::load(&eff)?;
                    Ok(())
                },
            )?;
            new_profiles.insert(pname, psnap.layer);
        }

        self.global_layer = global_snap.layer;
        self.profile_layers = new_profiles;
        let sids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sids {
            let sdec = self
                .sessions
                .get(&sid)
                .and_then(|o| o.session_decoration.clone());
            self.sync_bin_for_session(&sid, sdec.as_ref());
        }
        Ok("reloaded decoration snapshots and Lua plugins".to_string())
    }

    fn handle_attached_client_request(&mut self, cid: &str, req: Request) {
        match req {
            Request::Detach => {
                if let Some(mut c) = self.clients.remove(cid) {
                    let _ = c.conn.enqueue(&Response::Detached {
                        reason: "detached".to_string(),
                    });
                    let _ = c.conn.flush_nonblocking();
                }
                self.persist_catalog_clients();
            }
            Request::Input(ev) => self.handle_client_input_event(cid, ev),
            _ => {}
        }
    }

    fn handle_client_input_event(&mut self, cid: &str, ev: ClientEvent) {
        match ev {
            ClientEvent::Resize { cols, rows } => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.cols = cols.max(10);
                    c.rows = rows.max(4);
                    c.prev_buffer = None;
                    c.dirty = true;
                }
                self.resize_active_terminals_for_viewer(cid);
            }
            ClientEvent::NegotiatedKeyboard {
                kitty_enabled,
                modify_other_keys,
            } => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.kitty_enabled = kitty_enabled;
                    c.modify_other_keys = modify_other_keys;
                }
            }
            ClientEvent::TerminalPalette {
                fg_rgb,
                bg_rgb,
                indexed,
                dark_mode,
            } => {
                let mut scheme_changed = None;
                if let Some(c) = self.clients.get_mut(cid) {
                    if let Some(fg) = fg_rgb {
                        c.fg_rgb = fg;
                    }
                    if let Some(bg) = bg_rgb {
                        c.bg_rgb = bg;
                    }
                    for (idx, rgb) in indexed {
                        c.indexed_palette.insert(idx, rgb);
                    }
                    if let Some(dm) = dark_mode {
                        if c.dark_mode != dm {
                            c.dark_mode = dm;
                            scheme_changed = Some(dm);
                        }
                    }
                }
                // Forward DEC 2031 color-scheme update to terminals where this client typed last!
                if let Some(dm) = scheme_changed {
                    let code = if dm { 1 } else { 2 };
                    let seq = format!("\x1b[?997;{code}n").into_bytes();
                    for rt in self.runtime_terminals.values_mut() {
                        if rt.emulator.wants_color_scheme_updates
                            && rt.last_typing_client.as_deref() == Some(cid)
                        {
                            if let Some(ref mut proc) = rt.process {
                                let _ = proc.write_all(&seq);
                            }
                        }
                    }
                }
            }
            ClientEvent::FocusGained | ClientEvent::FocusLost => {
                let seq: &[u8] = if matches!(ev, ClientEvent::FocusGained) {
                    b"\x1b[I"
                } else {
                    b"\x1b[O"
                };
                if let Some((sid, tid)) = self.active_terminal_for_client(cid) {
                    if let Some(rt) = self.runtime_terminals.get_mut(&(sid, tid)) {
                        if rt.emulator.wants_focus_events
                            && (rt.last_typing_client.as_deref() == Some(cid)
                                || rt.last_typing_client.is_none())
                        {
                            if let Some(ref mut proc) = rt.process {
                                let _ = proc.write_all(seq);
                            }
                        }
                    }
                }
            }
            ClientEvent::Paste(text) => self.handle_client_paste(cid, &text),
            ClientEvent::Mouse(mev) => self.handle_client_mouse(cid, mev),
            ClientEvent::Key(kev) => self.handle_client_key(cid, kev),
        }
    }

    fn handle_client_paste(&mut self, cid: &str, text: &str) {
        // Private fullscreen config editor receives paste first.
        if let Some(c) = self.clients.get_mut(cid) {
            if let Some(ref mut ed) = c.config_editor {
                let bytes = encode_paste_for_pty(text, ed.emu.bracketed_paste);
                let _ = ed.pty.write_all(&bytes);
                return;
            }
            if let Some(ref mut prompt) = c.prompt {
                prompt.editor.insert_str(text);
                c.dirty = true;
                return;
            }
            if c.presence.search_popup.open && !c.presence.search_popup.browsing {
                c.presence.search_popup.query.push_str(text);
                c.dirty = true;
                return;
            }
        }

        if let Some((sid, tid)) = self.active_input_terminal_for_client(cid) {
            self.record_client_typed(cid, &sid, &tid);
            if let Some(rt) = self.runtime_terminals.get_mut(&(sid, tid)) {
                let bytes = encode_paste_for_pty(text, rt.emulator.bracketed_paste);
                if let Some(ref mut proc) = rt.process {
                    let _ = proc.write_all(&bytes);
                }
            }
        }
    }

    fn handle_client_key(&mut self, cid: &str, kev: WireKeyEvent) {
        let eff = self.effective_decoration_for_client(cid);
        let reserved_pt = KeyChord::reserved_passthrough();

        // 0. Reserved Pass-through toggle (`Ctrl+Alt+Space`) always intercepts on Press!
        if kev.kind == WireKeyKind::Press
            && kev
                .candidate_chords()
                .into_iter()
                .flatten()
                .any(|c| *c == reserved_pt)
        {
            if let Some(c) = self.clients.get_mut(cid) {
                c.passthrough = !c.passthrough;
                c.dirty = true;
            }
            return;
        }

        // 1. If Pass-through is active, forward ALL keys directly to active editor, drawer tab, or pane!
        let is_pt = self.clients.get(cid).is_some_and(|c| c.passthrough);
        if is_pt {
            self.forward_key_to_active_target(cid, &kev);
            return;
        }

        // 2. Private fullscreen config editor (`Ctrl+Alt+,`) receives all keys when open!
        if let Some(c) = self.clients.get_mut(cid) {
            if let Some(ref mut ed) = c.config_editor {
                let bytes = encode_key_for_pty(
                    &kev,
                    ed.emu.active_kitty_flags(),
                    ed.emu.modify_other_keys_level(),
                );
                if !bytes.is_empty() {
                    let _ = ed.pty.write_all(&bytes);
                }
                return;
            }
        }

        // 3. Double-press (`300 ms`) & Hold (`600 ms`) gesture tracking on `Ctrl+Alt+Backspace` (`NormalMode` chord)!
        if self.handle_escape_gesture(cid, &kev, &eff) {
            return;
        }
        if kev.kind == WireKeyKind::Release {
            // Forward release events only when in Insert mode and inner app requested Kitty event types.
            if self.clients.get(cid).is_some_and(|c| {
                c.mode == ClientMode::Insert
                    && c.vimcp_buf.is_none()
                    && c.prompt.is_none()
                    && !c.presence.search_popup.open
                    && !c.presence.help_open
                    && c.presence.direct_surface.is_none()
                    && !c.presence.navigation
            }) {
                self.forward_key_to_active_target(cid, &kev);
            }
            return;
        }

        // Clear any ephemeral notice message on new user key press.
        if let Some(c) = self.clients.get_mut(cid) {
            if c.presence.message.is_some() {
                c.presence.message = None;
                c.dirty = true;
            }
        }

        // Allow `Ctrl+Alt+I` (`InsertMode`) to escape from ANY prompt, help, search, or drawer!
        if self.match_global_action(&eff, &kev) == Some(ActionId::InsertMode) {
            self.execute_action(cid, ActionId::InsertMode);
            return;
        }

        // 4. Inline grapheme-aware prompt (`a` / `r`)
        if self.clients.get(cid).is_some_and(|c| c.prompt.is_some()) {
            self.handle_prompt_key(cid, &kev.chord);
            return;
        }

        // 5. Shortcut Help popup (`?`)
        if self.clients.get(cid).is_some_and(|c| c.presence.help_open) {
            self.handle_help_key(cid, &kev.chord);
            return;
        }

        // 6. Global 3-column search popup (`Ctrl+Alt+/`)
        if self
            .clients
            .get(cid)
            .is_some_and(|c| c.presence.search_popup.open)
        {
            if let Some(act) = self.match_global_action(&eff, &kev) {
                if act == ActionId::GlobalSearch {
                    if let Some(c) = self.clients.get_mut(cid) {
                        c.presence.search_popup.open = false;
                        c.dirty = true;
                    }
                    return;
                }
            }
            self.handle_global_search_key(cid, &kev.chord);
            return;
        }

        // 7. Vimcp copy mode (`Ctrl+Alt+V`, `Ctrl+Alt+Shift+V`, `Ctrl+Alt+Super+V`)
        if self.clients.get(cid).is_some_and(|c| c.vimcp_buf.is_some()) {
            self.handle_vimcp_key(cid, &kev.chord);
            return;
        }

        // 8. Pending Split prefix (`Ctrl+Alt+P`)
        if self
            .clients
            .get(cid)
            .is_some_and(|c| c.split_prefix_pending)
        {
            if let Some(c) = self.clients.get_mut(cid) {
                c.split_prefix_pending = false;
                c.dirty = true;
            }
            if kev.chord.key == KeyBase::Esc {
                return;
            }
            if let Some(act) = self.match_scoped_action(&eff, KeyScope::SplitPrefix, &kev) {
                self.execute_action(cid, act);
            }
            return;
        }

        // 9. Global shortcuts (`Ctrl+Alt+...`, `Alt+Esc`, `container:<name>`, etc.)
        if let Some(act) = self.match_global_action(&eff, &kev) {
            self.execute_action(cid, act);
            return;
        }

        // 10. Direct fullscreen surface (`Ctrl+Alt+T/F/\/B`) or fullscreen `navigation`
        let direct = self.clients.get(cid).and_then(|c| c.presence.direct_surface);
        let nav_open = self.clients.get(cid).is_some_and(|c| c.presence.navigation);
        let front_drawer = self
            .clients
            .get(cid)
            .and_then(|c| c.presence.front_drawer());

        if let Some(ds) = direct {
            match ds {
                DirectSurface::NativeNav => self.handle_navigation_key(cid, &kev, &eff, Some(NavRepr::Native)),
                DirectSurface::FsNav => self.handle_navigation_key(cid, &kev, &eff, Some(NavRepr::Fs)),
                DirectSurface::LsAll => self.handle_ls_all_key(cid, &kev.chord, false),
                DirectSurface::Visits => self.handle_visits_key(cid, &kev.chord),
            }
            return;
        }

        // 11. Front open drawer receives input!
        if let Some(edge) = front_drawer {
            self.handle_front_drawer_key(cid, edge, &kev, &eff);
            return;
        }

        // 12. Standalone navigation overlay (e.g. opened by double/hold escape or process exit)
        if nav_open {
            self.handle_navigation_key(cid, &kev, &eff, None);
            return;
        }

        // 13. Main pane: if focused terminal is stopped/exited, provide direct interactive controls!
        if self.active_main_pane_is_dead(cid) {
            match (&kev.chord.key, kev.chord.mods.shift) {
                (KeyBase::Enter, _) => {
                    self.restart_active_main_pane(cid);
                    return;
                }
                (KeyBase::Char('?'), _) => {
                    self.execute_action(cid, ActionId::Help);
                    return;
                }
                (KeyBase::Char('q'), false) => {
                    self.execute_action(cid, ActionId::DetachClient);
                    return;
                }
                (KeyBase::Char('q'), true) => {
                    self.execute_action(cid, ActionId::QuitCatalog);
                    return;
                }
                (KeyBase::Char('x'), false) => {
                    self.close_focused_pane(cid);
                    return;
                }
                (KeyBase::Esc, _) | (KeyBase::Char('t'), false) => {
                    self.open_or_raise_navigation(cid);
                    return;
                }
                _ => {}
            }
        }

        // 14. Main pane: Normal vs Insert mode
        let mode = self
            .clients
            .get(cid)
            .map(|c| c.mode)
            .unwrap_or(ClientMode::Insert);
        match mode {
            ClientMode::Normal => {
                if let Some(act) = self.match_scoped_action(&eff, KeyScope::Normal, &kev) {
                    self.execute_action(cid, act);
                    return;
                }
                // Check Lua `keys.view.<key>` plugin action!
                if self.try_invoke_lua_key(cid, false, &kev, &eff) {
                    return;
                }
                // Ergonomic Normal-mode fallbacks (`i`/`Enter` -> Insert, `t` -> Nav, `/` -> Search, `q` -> Detach, `Q` -> Quit)
                if !kev.chord.mods.any_chord_mod() {
                    match (&kev.chord.key, kev.chord.mods.shift) {
                        (KeyBase::Char('i'), false) | (KeyBase::Enter, _) => {
                            self.execute_action(cid, ActionId::InsertMode);
                        }
                        (KeyBase::Char('t'), false) => {
                            self.open_or_raise_navigation(cid);
                        }
                        (KeyBase::Char('/'), false) => {
                            self.execute_action(cid, ActionId::GlobalSearch);
                        }
                        (KeyBase::Char('q'), false) => {
                            self.execute_action(cid, ActionId::DetachClient);
                        }
                        (KeyBase::Char('q'), true) => {
                            self.execute_action(cid, ActionId::QuitCatalog);
                        }
                        _ => {}
                    }
                }
            }
            ClientMode::Insert => {
                // Check modified Lua `keys.view.<key>` chords even in Insert mode if Ctrl/Alt/Super held.
                if kev.chord.mods.any_chord_mod()
                    && self.try_invoke_lua_key(cid, false, &kev, &eff)
                {
                    return;
                }
                self.forward_key_to_active_target(cid, &kev);
            }
        }
    }

    fn handle_escape_gesture(
        &mut self,
        cid: &str,
        kev: &WireKeyEvent,
        eff: &EffectiveDecoration,
    ) -> bool {
        let is_normal_chord = kev.candidate_chords().into_iter().flatten().any(|ch| {
            eff.match_action(KeyScope::Global, ch) == Some(ActionId::NormalMode)
        });

        let Some(c) = self.clients.get_mut(cid) else {
            return false;
        };

        if !is_normal_chord {
            if kev.kind == WireKeyKind::Press {
                c.escape_held_since = None;
                c.escape_hold_fired = false;
                c.escape_repeat_last = None;
            }
            return false;
        }

        let now = Instant::now();
        let double_ms = eff.gestures.double_escape_ms;
        let hold_ms = eff.gestures.hold_escape_ms;

        match kev.kind {
            WireKeyKind::Release => {
                c.escape_held_since = None;
                c.escape_hold_fired = false;
                c.escape_repeat_last = None;
                true
            }
            WireKeyKind::Repeat => {
                if hold_ms > 0 && !c.escape_hold_fired {
                    if let Some(since) = c.escape_held_since {
                        if now.duration_since(since) >= Duration::from_millis(u64::from(hold_ms)) {
                            c.escape_hold_fired = true;
                            self.open_or_raise_navigation(cid);
                        }
                    }
                }
                true
            }
            WireKeyKind::Press => {
                // Auto-repeat fallback when outer terminal sends consecutive Press events without Kitty Repeat/Release:
                let is_autorepeat_fallback = c
                    .escape_repeat_last
                    .is_some_and(|prev| now.duration_since(prev) <= Duration::from_millis(130))
                    && double_ms == 0;

                if is_autorepeat_fallback {
                    c.escape_repeat_last = Some(now);
                    if hold_ms > 0 && !c.escape_hold_fired {
                        if let Some(since) = c.escape_held_since {
                            if now.duration_since(since)
                                >= Duration::from_millis(u64::from(hold_ms))
                            {
                                c.escape_hold_fired = true;
                                self.open_or_raise_navigation(cid);
                            }
                        }
                    }
                    return true;
                }

                // Double-press gesture check (`double-escape-ms`, default 300ms):
                if double_ms > 0 {
                    if let Some(prev) = c.last_escape_press {
                        if now.duration_since(prev) <= Duration::from_millis(u64::from(double_ms))
                        {
                            c.last_escape_press = None;
                            c.escape_held_since = None;
                            self.open_or_raise_navigation(cid);
                            return true;
                        }
                    }
                }

                c.last_escape_press = Some(now);
                c.escape_held_since = Some(now);
                c.escape_repeat_last = Some(now);
                c.escape_hold_fired = false;

                // Switch active pane / drawer terminal to Normal mode!
                if c.drawer_insert_mode {
                    c.drawer_insert_mode = false;
                } else {
                    c.mode = ClientMode::Normal;
                }
                c.dirty = true;
                true
            }
        }
    }

    fn open_or_raise_navigation(&mut self, cid: &str) {
        let Some(c) = self.clients.get_mut(cid) else {
            return;
        };
        let sid = c.presence.session.clone();
        let top_shows_nav = self
            .sessions
            .get(&sid)
            .is_some_and(|o| o.state.containers.top.shows == ContainerSurface::Navigation);
        if top_shows_nav {
            c.presence.raise_drawer(Edge::Top);
            if let Some(owner) = self.sessions.get_mut(&sid) {
                owner.state.containers.top.focused_row = DrawerRow::Content;
            }
        } else {
            c.presence.navigation = true;
        }
        c.drawer_insert_mode = false;
        c.mode = ClientMode::Normal;
        c.dirty = true;
        self.sync_nav_cursor_to_active(cid);
        self.persist_catalog_clients();
    }

    fn sync_nav_cursor_to_active(&mut self, cid: &str) {
        let Some(c) = self.clients.get(cid) else {
            return;
        };
        let sid = c.presence.session.clone();
        let Some(s_pos) = self.catalog.sessions.iter().position(|s| s == &sid) else {
            return;
        };
        let Some(owner) = self.sessions.get(&sid) else {
            return;
        };
        let ws_1 = owner.state.active;
        let win_1 = owner
            .state
            .active_workspace()
            .map_or(1, |w| w.active);
        let p_1 = owner
            .state
            .active_workspace()
            .and_then(|w| w.active_window())
            .map_or(1, |w| w.active);
        if let Some(cm) = self.clients.get_mut(cid) {
            let tab = cm.presence.current_nav_tab_mut();
            tab.cursor.session = s_pos + 1;
            tab.cursor.workspace = ws_1;
            tab.cursor.window = win_1;
            tab.cursor.pane = p_1;
        }
    }

    fn match_global_action(&self, eff: &EffectiveDecoration, kev: &WireKeyEvent) -> Option<ActionId> {
        for cand in kev.candidate_chords().into_iter().flatten() {
            if let Some(act) = eff.match_action(KeyScope::Global, cand) {
                return Some(act);
            }
        }
        None
    }

    fn match_scoped_action(
        &self,
        eff: &EffectiveDecoration,
        scope: KeyScope,
        kev: &WireKeyEvent,
    ) -> Option<ActionId> {
        for cand in kev.candidate_chords().into_iter().flatten() {
            if let Some(act) = eff.match_action(scope, cand) {
                return Some(act);
            }
        }
        None
    }

    fn execute_action(&mut self, cid: &str, action: ActionId) {
        match action {
            ActionId::NormalMode => {
                if let Some(c) = self.clients.get_mut(cid) {
                    if c.drawer_insert_mode {
                        c.drawer_insert_mode = false;
                    } else {
                        c.mode = ClientMode::Normal;
                    }
                    c.dirty = true;
                }
            }
            ActionId::InsertMode => {
                let mut enter_drawer_term = false;
                if let Some(c) = self.clients.get(cid) {
                    if c.prompt.is_none()
                        && !c.presence.help_open
                        && !c.presence.search_popup.open
                        && c.presence.direct_surface.is_none()
                    {
                        if let Some(edge) = c.presence.front_drawer() {
                            let row = self
                                .sessions
                                .get(&c.presence.session)
                                .map(|o| o.state.containers.get(edge).focused_row)
                                .unwrap_or(DrawerRow::Content);
                            if matches!(row, DrawerRow::Global | DrawerRow::Local) {
                                enter_drawer_term = true;
                            }
                        }
                    }
                }
                if enter_drawer_term {
                    if let Some(c) = self.clients.get_mut(cid) {
                        c.drawer_insert_mode = true;
                        c.dirty = true;
                    }
                    return;
                }
                if let Some(c) = self.clients.get_mut(cid) {
                    c.prompt = None;
                    c.presence.help_open = false;
                    c.presence.search_popup.open = false;
                    c.presence.direct_surface = None;
                    c.presence.navigation = false;
                    c.presence.open_drawers.clear();
                    c.drawer_insert_mode = false;
                    c.mode = ClientMode::Insert;
                    c.dirty = true;
                }
                if self.active_main_pane_is_dead(cid) {
                    self.restart_active_main_pane(cid);
                }
                self.persist_catalog_clients();
            }
            ActionId::RawEscape => {
                if let Some((sid, tid)) = self.active_input_terminal_for_client(cid) {
                    self.record_client_typed(cid, &sid, &tid);
                    if let Some(rt) = self.runtime_terminals.get_mut(&(sid, tid)) {
                        if let Some(ref mut proc) = rt.process {
                            let _ = proc.write_all(b"\x1b");
                        }
                    }
                }
            }
            ActionId::PassThrough => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.passthrough = !c.passthrough;
                    c.dirty = true;
                }
            }
            ActionId::Help => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.presence.help_open = !c.presence.help_open;
                    c.help_filtering = false;
                    c.help_scroll = 0;
                    c.dirty = true;
                }
                self.persist_catalog_clients();
            }
            ActionId::ConfigEditor => {
                self.launch_private_config_editor(cid);
            }
            ActionId::SplitPrefix => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.split_prefix_pending = true;
                    c.dirty = true;
                }
            }
            ActionId::Fullscreen => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.presence.pane_fullscreen = !c.presence.pane_fullscreen;
                    c.dirty = true;
                }
                self.resize_active_terminals_for_viewer(cid);
                self.persist_catalog_clients();
            }
            ActionId::DetachPane => {
                self.detach_focused_pane_from_split(cid);
            }
            ActionId::Panel => {
                self.execute_action(cid, ActionId::Container(Edge::Top));
            }
            ActionId::Container(edge) => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.presence.toggle_drawer(edge);
                    c.drawer_insert_mode = false;
                    c.dirty = true;
                }
                self.sync_nav_cursor_to_active(cid);
                self.persist_catalog_clients();
            }
            ActionId::NavNative => self.toggle_direct_surface(cid, DirectSurface::NativeNav),
            ActionId::NavFs => self.toggle_direct_surface(cid, DirectSurface::FsNav),
            ActionId::NavLsAll => self.toggle_direct_surface(cid, DirectSurface::LsAll),
            ActionId::NavVisits => self.toggle_direct_surface(cid, DirectSurface::Visits),
            ActionId::GlobalSearch => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.presence.search_popup.open = !c.presence.search_popup.open;
                    if c.presence.search_popup.open {
                        c.presence.search_popup.browsing = false;
                    }
                    c.dirty = true;
                }
                self.persist_catalog_clients();
            }
            ActionId::Vimcp => self.enter_vimcp(cid, VimcpKind::View),
            ActionId::VimcpBlock => self.enter_vimcp(cid, VimcpKind::Block),
            ActionId::VimcpTerminal => self.enter_vimcp(cid, VimcpKind::Terminal),
            ActionId::ScrollUp => self.scroll_viewer_terminal(cid, 5, true),
            ActionId::ScrollDown => self.scroll_viewer_terminal(cid, 5, false),
            ActionId::SplitHorizontal => self.split_focused_pane(cid, SplitAxis::Horizontal),
            ActionId::SplitVertical => self.split_focused_pane(cid, SplitAxis::Vertical),
            ActionId::SplitFocusLeft => self.move_split_focus_directional(cid, -1, 0),
            ActionId::SplitFocusRight => self.move_split_focus_directional(cid, 1, 0),
            ActionId::SplitFocusUp => self.move_split_focus_directional(cid, 0, -1),
            ActionId::SplitFocusDown => self.move_split_focus_directional(cid, 0, 1),
            ActionId::SplitRename => self.start_rename_focused_pane(cid),
            ActionId::SplitClose => self.close_focused_pane(cid),
            ActionId::SplitYankPi => self.yank_focused_pane_pi_session(cid),
            ActionId::DetachClient => {
                if let Some(mut c) = self.clients.remove(cid) {
                    let _ = c.conn.enqueue(&Response::Detached {
                        reason: "detached".to_string(),
                    });
                    let _ = c.conn.flush_nonblocking();
                }
                self.persist_catalog_clients();
            }
            ActionId::QuitCatalog => {
                self.should_quit = true;
            }
            _ => {}
        }
    }

    fn toggle_direct_surface(&mut self, cid: &str, surface: DirectSurface) {
        if let Some(c) = self.clients.get_mut(cid) {
            if c.presence.direct_surface == Some(surface) {
                c.presence.direct_surface = None;
            } else {
                c.presence.direct_surface = Some(surface);
            }
            c.dirty = true;
        }
        self.sync_nav_cursor_to_active(cid);
        self.persist_catalog_clients();
    }

    fn active_terminal_for_client(&self, cid: &str) -> Option<(String, String)> {
        let c = self.clients.get(cid)?;
        let owner = self.sessions.get(&c.presence.session)?;
        let pane = owner.state.active_pane()?;
        Some((owner.state.id.clone(), pane.terminal.clone()))
    }

    fn active_main_pane_is_dead(&self, cid: &str) -> bool {
        let Some((sid, tid)) = self.active_terminal_for_client(cid) else {
            return false;
        };
        let status_dead = self
            .sessions
            .get(&sid)
            .and_then(|o| o.state.terminal_by_id(&tid))
            .is_some_and(|t| t.status != TerminalStatus::Running);
        let proc_dead = self
            .runtime_terminals
            .get(&(sid, tid))
            .is_none_or(|rt| rt.process.is_none());
        status_dead || proc_dead
    }

    fn restart_active_main_pane(&mut self, cid: &str) {
        let Some((sid, uid)) = self
            .clients
            .get(cid)
            .and_then(|c| self.sessions.get(&c.presence.session))
            .and_then(|o| Some((o.state.id.clone(), o.state.active_pane()?.uid)))
        else {
            return;
        };
        self.jump_client_to_pane(cid, &sid, uid, None, true);
    }

    fn active_input_terminal_for_client(&self, cid: &str) -> Option<(String, String)> {
        let c = self.clients.get(cid)?;
        let owner = self.sessions.get(&c.presence.session)?;
        if let Some(edge) = c.presence.front_drawer() {
            let cfg = owner.state.containers.get(edge);
            match cfg.focused_row {
                DrawerRow::Global => {
                    if let Some(tab) = cfg.global_tabs.active_tab() {
                        return Some((owner.state.id.clone(), tab.terminal.clone()));
                    }
                }
                DrawerRow::Local => {
                    if let Some(pane) = owner.state.active_pane() {
                        if let Some(tab) = cfg
                            .local_tabs
                            .get(&pane.uid)
                            .and_then(DrawerTabList::active_tab)
                        {
                            return Some((owner.state.id.clone(), tab.terminal.clone()));
                        }
                    }
                }
                DrawerRow::Content => {}
            }
        }
        let pane = owner.state.active_pane()?;
        Some((owner.state.id.clone(), pane.terminal.clone()))
    }

    fn forward_key_to_active_target(&mut self, cid: &str, kev: &WireKeyEvent) {
        // Dismiss non-blocking welcome card on first typing without swallowing the keystroke!
        if kev.kind == WireKeyKind::Press {
            if let Some(uid) = self
                .clients
                .get(cid)
                .and_then(|c| self.sessions.get(&c.presence.session))
                .and_then(|o| o.state.active_pane())
                .map(|p| p.uid)
            {
                if self.welcome_panes.remove(&uid) {
                    self.mark_all_clients_dirty();
                }
            }
        }

        let Some((sid, tid)) = self.active_input_terminal_for_client(cid) else {
            return;
        };
        if kev.kind == WireKeyKind::Press {
            self.record_client_typed(cid, &sid, &tid);
            // Snap viewer scrollback to bottom on typing.
            if let Some(c) = self.clients.get_mut(cid) {
                if c.scroll_offsets.remove(&(sid.clone(), tid.clone())).is_some() {
                    c.dirty = true;
                }
            }
        }

        if let Some(rt) = self.runtime_terminals.get_mut(&(sid, tid)) {
            let bytes = encode_key_for_pty(
                kev,
                rt.emulator.active_kitty_flags(),
                rt.emulator.modify_other_keys_level(),
            );
            if !bytes.is_empty() {
                if let Some(ref mut proc) = rt.process {
                    let _ = proc.write_all(&bytes);
                }
            }
        }
    }

    fn record_client_typed(&mut self, cid: &str, session_id: &str, terminal_id: &str) {
        let mut need_resize = false;
        if let Some(rt) = self
            .runtime_terminals
            .get_mut(&(session_id.to_string(), terminal_id.to_string()))
        {
            if rt.last_typing_client.as_deref() != Some(cid) {
                rt.last_typing_client = Some(cid.to_string());
                need_resize = true;
            }
        }
        if need_resize {
            self.resize_active_terminals_for_viewer(cid);
        }
    }

    /// Shared PTY dimensions follow the viewer that typed last!
    fn resize_active_terminals_for_viewer(&mut self, cid: &str) {
        // Trigger an immediate layout pass for `cid` to obtain exact pane inner rects, then resize
        // all terminals in `cid`'s session where `last_typing_client` is `None` or `Some(cid)`.
        self.render_single_client(cid, false);
        let Some(c) = self.clients.get(cid) else {
            return;
        };
        let sid = c.presence.session.clone();
        let panes = c.last_hit_map.panes.clone();
        for ph in panes {
            let key = (sid.clone(), ph.terminal_id);
            if let Some(rt) = self.runtime_terminals.get_mut(&key) {
                let owns_size = rt.last_typing_client.is_none()
                    || rt.last_typing_client.as_deref() == Some(cid)
                    || rt
                        .last_typing_client
                        .as_ref()
                        .is_some_and(|other| !self.clients.contains_key(other));
                if owns_size && ph.inner_rect.width > 0 && ph.inner_rect.height > 0 {
                    rt.resize(ph.inner_rect.height, ph.inner_rect.width);
                }
            }
        }
    }

    // ---------- Split, Fullscreen, Detach, Merge, Copy Pi ID ----------

    fn split_focused_pane(&mut self, cid: &str, axis: SplitAxis) {
        let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
            return;
        };
        if let Err(err) = self.check_session_external_before_mutation(&sid) {
            self.set_client_notice(cid, err);
            return;
        }
        let shell = default_shell_string();
        let (new_uid, new_tid, cwd) = {
            let Some(owner) = self.sessions.get_mut(&sid) else {
                return;
            };
            let Some(focused) = owner.state.active_pane().cloned() else {
                return;
            };
            let cwd = owner
                .state
                .terminal_by_id(&focused.terminal)
                .map(|t| t.cwd.clone())
                .unwrap_or_else(|| "/".to_string());
            let new_uid = owner.state.alloc_uid();
            let new_tid = owner.state.alloc_terminal_id();
            let new_term = TerminalSpec::new_shell(new_tid.clone(), &shell, &cwd);
            owner.state.terminals.push(new_term);
            let new_pane = PaneState {
                uid: new_uid,
                name: format!("pane-{new_uid}"),
                terminal: new_tid.clone(),
                pi_session: None,
                pi_command: None,
            };
            if let Some(win) = owner
                .state
                .active_workspace_mut()
                .and_then(WorkspaceState::active_window_mut)
            {
                let _ = win.split_pane(focused.uid, axis, new_pane);
            }
            (new_uid, new_tid, cwd)
        };

        self.spawn_terminal_process(&sid, &new_tid, &shell, &[], &cwd);
        self.after_session_mutated(cid, &sid);
        self.fire_activity(
            ActivityEvent::PaneCreated,
            ActivityContext {
                session_id: Some(sid),
                pane_uid: Some(new_uid),
                terminal_id: Some(new_tid),
                ..Default::default()
            },
        );
        self.resize_active_terminals_for_viewer(cid);
    }

    fn detach_focused_pane_from_split(&mut self, cid: &str) {
        let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
            return;
        };
        if let Err(err) = self.check_session_external_before_mutation(&sid) {
            self.set_client_notice(cid, err);
            return;
        }
        let mut detached = false;
        if let Some(owner) = self.sessions.get_mut(&sid) {
            if let Some(uid) = owner.state.active_pane().map(|p| p.uid) {
                if let Some(win) = owner
                    .state
                    .active_workspace_mut()
                    .and_then(WorkspaceState::active_window_mut)
                {
                    detached = win.detach_pane_from_split(uid);
                }
            }
        }
        if detached {
            self.after_session_mutated(cid, &sid);
            self.update_client_visit(cid);
            self.resize_active_terminals_for_viewer(cid);
        }
    }

    fn move_split_focus_directional(&mut self, cid: &str, dx: i32, dy: i32) {
        let Some((sid, panes, cur_uid)) = self.clients.get(cid).and_then(|c| {
            let o = self.sessions.get(&c.presence.session)?;
            let uid = o.state.active_pane()?.uid;
            Some((c.presence.session.clone(), c.last_hit_map.panes.clone(), uid))
        }) else {
            return;
        };
        let Some(cur_box) = panes.iter().find(|p| p.pane_uid == cur_uid) else {
            return;
        };
        let cx = i32::from(cur_box.outer_rect.x) + i32::from(cur_box.outer_rect.width) / 2;
        let cy = i32::from(cur_box.outer_rect.y) + i32::from(cur_box.outer_rect.height) / 2;

        let mut best: Option<(i32, u64)> = None;
        for cand in &panes {
            if cand.pane_uid == cur_uid {
                continue;
            }
            let tx = i32::from(cand.outer_rect.x) + i32::from(cand.outer_rect.width) / 2;
            let ty = i32::from(cand.outer_rect.y) + i32::from(cand.outer_rect.height) / 2;
            let vx = tx - cx;
            let vy = ty - cy;
            if (dx < 0 && vx >= 0)
                || (dx > 0 && vx <= 0)
                || (dy < 0 && vy >= 0)
                || (dy > 0 && vy <= 0)
            {
                continue;
            }
            let dist = vx.abs() + vy.abs() * 2;
            if best.is_none_or(|(b, _)| dist < b) {
                best = Some((dist, cand.pane_uid));
            }
        }

        if let Some((_, target_uid)) = best {
            if let Some(owner) = self.sessions.get_mut(&sid) {
                if let Some(win) = owner
                    .state
                    .active_workspace_mut()
                    .and_then(WorkspaceState::active_window_mut)
                {
                    if win.focus_pane_uid(target_uid) {
                        let _ = owner
                            .tracker
                            .write_validated(&format_session_kdl(&owner.state));
                    }
                }
            }
            // Note: focus switch inside the same split frame preserves `frame_token`,
            // so `update_client_visit` will NOT record a new visit!
            self.update_client_visit(cid);
            self.mark_all_clients_dirty();
        }
    }

    fn start_rename_focused_pane(&mut self, cid: &str) {
        let Some((uid, cur_name)) = self
            .clients
            .get(cid)
            .and_then(|c| self.sessions.get(&c.presence.session))
            .and_then(|o| o.state.active_pane())
            .map(|p| (p.uid, p.name.clone()))
        else {
            return;
        };
        if let Some(c) = self.clients.get_mut(cid) {
            c.prompt = Some(ActivePrompt {
                label: "Rename pane".to_string(),
                editor: GraphemeEditor::new(&cur_name),
                purpose: PromptPurpose::RenamePane { pane_uid: uid },
            });
            c.dirty = true;
        }
    }

    fn close_focused_pane(&mut self, cid: &str) {
        let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
            return;
        };
        if let Err(err) = self.check_session_external_before_mutation(&sid) {
            self.set_client_notice(cid, err);
            return;
        }
        let mut session_emptied = false;
        let mut dropped_tids = Vec::new();
        if let Some(owner) = self.sessions.get_mut(&sid) {
            if let Some(uid) = owner.state.active_pane().map(|p| p.uid) {
                if let Some(win) = owner
                    .state
                    .active_workspace_mut()
                    .and_then(WorkspaceState::active_window_mut)
                {
                    let _ = win.remove_pane_uid(uid);
                }
                if !owner.state.cascade_empty_groups() {
                    session_emptied = true;
                } else {
                    dropped_tids = owner.state.drop_unreferenced_terminals();
                }
            }
        }
        for tid in dropped_tids {
            self.runtime_terminals.remove(&(sid.clone(), tid));
        }
        if session_emptied {
            self.unregister_session_keep_on_disk(&sid);
        } else {
            self.after_session_mutated(cid, &sid);
            self.update_client_visit(cid);
            self.resize_active_terminals_for_viewer(cid);
        }
    }

    fn yank_focused_pane_pi_session(&mut self, cid: &str) {
        let pi_id = self
            .clients
            .get(cid)
            .and_then(|c| self.sessions.get(&c.presence.session))
            .and_then(|o| o.state.active_pane())
            .and_then(|p| p.pi_session.clone());
        if let Some(uuid) = pi_id {
            self.send_osc52_copy_to_client(cid, &uuid);
            self.set_client_notice(cid, format!("copied Pi session: {uuid}"));
        } else {
            self.set_client_notice(cid, "no saved Pi session on focused pane".to_string());
        }
    }

    fn send_osc52_copy_to_client(&mut self, cid: &str, text: &str) {
        let b64 = base64_encode(text.as_bytes());
        let seq = format!("\x1b]52;c;{b64}\x07");
        if let Some(c) = self.clients.get_mut(cid) {
            let _ = c.conn.enqueue(&Response::OuterPassthrough { sequence: seq });
        }
    }

    // ---------- Front Drawer & 3 Rows (`global`, `content`, `local`) ----------

    fn handle_front_drawer_key(
        &mut self,
        cid: &str,
        edge: Edge,
        kev: &WireKeyEvent,
        eff: &EffectiveDecoration,
    ) {
        let Some((sid, row, shows, drawer_insert)) = self.clients.get(cid).and_then(|c| {
            let o = self.sessions.get(&c.presence.session)?;
            let cfg = o.state.containers.get(edge);
            Some((
                c.presence.session.clone(),
                cfg.focused_row,
                cfg.shows,
                c.drawer_insert_mode,
            ))
        }) else {
            return;
        };

        if drawer_insert && matches!(row, DrawerRow::Global | DrawerRow::Local) {
            self.forward_key_to_active_target(cid, kev);
            return;
        }

        // `Tab` / `Shift+Tab` cycles the 3 drawer rows (`global` -> `content` -> `local`)
        // unless `content` is GlobalSearch typing, etc.
        if kev.chord.mods == KeyMods::NONE && kev.chord.key == KeyBase::Tab {
            if let Some(owner) = self.sessions.get_mut(&sid) {
                let next_row = owner.state.containers.get(edge).focused_row.next();
                owner.state.containers.get_mut(edge).focused_row = next_row;
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
            self.ensure_initial_drawer_tab(&sid, edge);
            self.mark_all_clients_dirty();
            return;
        }
        if kev.chord.key == KeyBase::BackTab {
            if let Some(owner) = self.sessions.get_mut(&sid) {
                let prev_row = owner.state.containers.get(edge).focused_row.prev();
                owner.state.containers.get_mut(edge).focused_row = prev_row;
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
            self.ensure_initial_drawer_tab(&sid, edge);
            self.mark_all_clients_dirty();
            return;
        }

        match row {
            DrawerRow::Global | DrawerRow::Local => {
                self.handle_drawer_terminal_row_key(cid, &sid, edge, row, &kev.chord);
            }
            DrawerRow::Content => match shows {
                ContainerSurface::Navigation => self.handle_navigation_key(cid, kev, eff, None),
                ContainerSurface::LsAll => self.handle_ls_all_key(cid, &kev.chord, true),
                ContainerSurface::Visits => self.handle_visits_key(cid, &kev.chord),
                ContainerSurface::Notifications => self.handle_notifications_key(cid, &kev.chord),
                ContainerSurface::Empty => {
                    if kev.chord.key == KeyBase::Esc {
                        if let Some(c) = self.clients.get_mut(cid) {
                            c.presence.open_drawers.retain(|&e| e != edge);
                            c.dirty = true;
                        }
                    }
                }
            },
        }
    }

    fn ensure_initial_drawer_tab(&mut self, sid: &str, edge: Edge) {
        let shell = default_shell_string();
        let mut to_spawn: Option<(String, String)> = None;
        if let Some(owner) = self.sessions.get_mut(sid) {
            let active_pane_uid = owner.state.active_pane().map(|p| p.uid).unwrap_or(1);
            let pane_cwd = owner
                .state
                .active_pane()
                .and_then(|p| owner.state.terminal_by_id(&p.terminal))
                .map(|t| t.cwd.clone())
                .unwrap_or_else(|| "/".to_string());
            let focused_row = owner.state.containers.get(edge).focused_row;
            match focused_row {
                DrawerRow::Global => {
                    if owner.state.containers.get(edge).global_tabs.tabs.is_empty() {
                        let tid = owner.state.alloc_terminal_id();
                        // First global tab starts at `/`!
                        owner
                            .state
                            .terminals
                            .push(TerminalSpec::new_shell(tid.clone(), &shell, "/"));
                        let cfg = owner.state.containers.get_mut(edge);
                        cfg.global_tabs.tabs.push(DrawerTerminalTab {
                            name: "global-1".to_string(),
                            terminal: tid.clone(),
                        });
                        cfg.global_tabs.active = 1;
                        to_spawn = Some((tid, "/".to_string()));
                    }
                }
                DrawerRow::Local => {
                    let is_empty = owner
                        .state
                        .containers
                        .get(edge)
                        .local_tabs
                        .get(&active_pane_uid)
                        .is_none_or(|l| l.tabs.is_empty());
                    if is_empty {
                        let tid = owner.state.alloc_terminal_id();
                        // First local tab starts in the pane's `cwd`, bound to pane `uid`!
                        owner
                            .state
                            .terminals
                            .push(TerminalSpec::new_shell(tid.clone(), &shell, &pane_cwd));
                        let list = owner
                            .state
                            .containers
                            .get_mut(edge)
                            .local_tabs
                            .entry(active_pane_uid)
                            .or_default();
                        list.tabs.push(DrawerTerminalTab {
                            name: "local-1".to_string(),
                            terminal: tid.clone(),
                        });
                        list.active = 1;
                        to_spawn = Some((tid, pane_cwd));
                    }
                }
                DrawerRow::Content => {}
            }
            if to_spawn.is_some() {
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
        }
        if let Some((tid, cwd)) = to_spawn {
            self.spawn_terminal_process(sid, &tid, &shell, &[], &cwd);
        }
    }

    fn handle_drawer_terminal_row_key(
        &mut self,
        cid: &str,
        sid: &str,
        edge: Edge,
        row: DrawerRow,
        chord: &KeyChord,
    ) {
        if chord.key == KeyBase::Esc {
            if let Some(c) = self.clients.get_mut(cid) {
                c.presence.open_drawers.retain(|&e| e != edge);
                c.dirty = true;
            }
            return;
        }
        if chord.key == KeyBase::Enter {
            // Enter Insert mode (restarting stopped/exited terminal if needed)
            self.restart_drawer_tab_if_stopped(sid, edge, row);
            if let Some(c) = self.clients.get_mut(cid) {
                c.drawer_insert_mode = true;
                c.dirty = true;
            }
            return;
        }
        let KeyBase::Char(ch) = chord.key else {
            return;
        };
        let shifted = chord.mods.shift;
        match (ch, shifted) {
            ('?', _) => self.execute_action(cid, ActionId::Help),
            ('[', false) | (']', false) => {
                if let Some(owner) = self.sessions.get_mut(sid) {
                    if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                        if !list.tabs.is_empty() {
                            if ch == '[' {
                                list.active = if list.active <= 1 {
                                    list.tabs.len()
                                } else {
                                    list.active - 1
                                };
                            } else {
                                list.active = if list.active >= list.tabs.len() {
                                    1
                                } else {
                                    list.active + 1
                                };
                            }
                        }
                    }
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
                self.mark_all_clients_dirty();
            }
            ('a', false) => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.prompt = Some(ActivePrompt {
                        label: format!("Add {} drawer tab", row.as_str()),
                        editor: GraphemeEditor::new("tab"),
                        purpose: PromptPurpose::AddDrawerTab { edge, row },
                    });
                    c.dirty = true;
                }
            }
            ('r', false) => {
                let cur_name = self
                    .sessions
                    .get_mut(sid)
                    .and_then(|o| drawer_tab_list_mut(&mut o.state, edge, row))
                    .and_then(|l| l.active_tab())
                    .map(|t| t.name.clone())
                    .unwrap_or_default();
                if !cur_name.is_empty() {
                    if let Some(c) = self.clients.get_mut(cid) {
                        c.prompt = Some(ActivePrompt {
                            label: "Rename drawer tab".to_string(),
                            editor: GraphemeEditor::new(&cur_name),
                            purpose: PromptPurpose::RenameDrawerTab { edge, row },
                        });
                        c.dirty = true;
                    }
                }
            }
            ('x', false) => {
                let mut dropped = Vec::new();
                if let Some(owner) = self.sessions.get_mut(sid) {
                    if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                        if list.active >= 1 && list.active <= list.tabs.len() {
                            list.tabs.remove(list.active - 1);
                            list.clamp_active();
                        }
                    }
                    dropped = owner.state.drop_unreferenced_terminals();
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
                for tid in dropped {
                    self.runtime_terminals.remove(&(sid.to_string(), tid));
                }
                self.mark_all_clients_dirty();
            }
            ('s', false) => {
                let mut stop_tid = None;
                if let Some(owner) = self.sessions.get_mut(sid) {
                    if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                        stop_tid = list.active_tab().map(|t| t.terminal.clone());
                    }
                    if let Some(ref tid) = stop_tid {
                        if let Some(t) = owner.state.terminal_by_id_mut(tid) {
                            t.status = TerminalStatus::Stopped;
                            t.pid = None;
                        }
                    }
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
                if let Some(tid) = stop_tid {
                    if let Some(rt) = self.runtime_terminals.get_mut(&(sid.to_string(), tid)) {
                        rt.process = None;
                    }
                }
                self.mark_all_clients_dirty();
            }
            ('k', true) | ('j', true) => {
                // `K` / `J` reorders drawer terminal tabs!
                if let Some(owner) = self.sessions.get_mut(sid) {
                    if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                        if list.tabs.len() >= 2 && list.active >= 1 {
                            let idx = list.active - 1;
                            if ch == 'k' && idx > 0 {
                                list.tabs.swap(idx, idx - 1);
                                list.active -= 1;
                            } else if ch == 'j' && idx + 1 < list.tabs.len() {
                                list.tabs.swap(idx, idx + 1);
                                list.active += 1;
                            }
                        }
                    }
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
                self.mark_all_clients_dirty();
            }
            ('d', false) => {
                // Cut drawer tab to reorder with `p` / `P`
                let mut cut_tab = None;
                if let Some(owner) = self.sessions.get_mut(sid) {
                    if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                        if list.active >= 1 && list.active <= list.tabs.len() {
                            cut_tab = Some(list.tabs.remove(list.active - 1));
                            list.clamp_active();
                        }
                    }
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
                if let (Some(tab), Some(c)) = (cut_tab, self.clients.get_mut(cid)) {
                    c.drawer_tab_shelf = Some((tab, true));
                    c.dirty = true;
                }
            }
            ('p', _) => {
                let before = shifted;
                let shelf_tab = self
                    .clients
                    .get_mut(cid)
                    .and_then(|c| c.drawer_tab_shelf.take());
                if let Some((tab, _)) = shelf_tab {
                    if let Some(owner) = self.sessions.get_mut(sid) {
                        if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                            let pos = if list.tabs.is_empty() {
                                0
                            } else if before {
                                list.active.saturating_sub(1)
                            } else {
                                list.active.min(list.tabs.len())
                            };
                            list.tabs.insert(pos, tab);
                            list.active = pos + 1;
                        }
                        let _ = owner
                            .tracker
                            .write_validated(&format_session_kdl(&owner.state));
                    }
                    self.mark_all_clients_dirty();
                }
            }
            _ => {}
        }
    }

    fn restart_drawer_tab_if_stopped(&mut self, sid: &str, edge: Edge, row: DrawerRow) {
        let mut to_restart = None;
        if let Some(owner) = self.sessions.get_mut(sid) {
            let tid = drawer_tab_list_mut(&mut owner.state, edge, row)
                .and_then(|l| l.active_tab())
                .map(|t| t.terminal.clone());
            if let Some(tid) = tid {
                if let Some(t) = owner.state.terminal_by_id_mut(&tid) {
                    if t.status != TerminalStatus::Running {
                        t.status = TerminalStatus::Running;
                        to_restart = Some((tid, t.command.clone(), t.args.clone(), t.cwd.clone()));
                    }
                }
            }
        }
        if let Some((tid, cmd, args, cwd)) = to_restart {
            self.spawn_terminal_process(sid, &tid, &cmd, &args, &cwd);
            if let Some(owner) = self.sessions.get_mut(sid) {
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
        }
    }

    // ---------- Navigation Tabs, Tree Operations, Search, `ls-all`, `visits`, `notifications` ----------

    fn handle_navigation_key(
        &mut self,
        cid: &str,
        kev: &WireKeyEvent,
        eff: &EffectiveDecoration,
        forced_repr: Option<NavRepr>,
    ) {
        // 1. Check if `/` live fuzzy search is currently typing or frozen!
        let (query_typing, query_frozen) = self
            .clients
            .get(cid)
            .map(|c| {
                let t = c.presence.current_nav_tab();
                (t.query_typing, t.query_frozen)
            })
            .unwrap_or((false, false));

        if query_typing {
            self.handle_nav_search_typing_key(cid, &kev.chord);
            return;
        }
        if query_frozen && self.handle_nav_search_frozen_key(cid, &kev.chord) {
            return;
        }

        // 2. `Esc` closes navigation / clears merge source / clears marks
        if kev.chord.key == KeyBase::Esc {
            if let Some(c) = self.clients.get_mut(cid) {
                let tab = c.presence.current_nav_tab_mut();
                if tab.merge_source_uid.take().is_some() || !tab.marks.is_empty() {
                    tab.marks.clear();
                    c.dirty = true;
                    return;
                }
                if !tab.query.is_empty() {
                    tab.query.clear();
                    tab.query_frozen = false;
                    c.dirty = true;
                    return;
                }
                c.presence.direct_surface = None;
                c.presence.navigation = false;
                if let Some(front) = c.presence.front_drawer() {
                    c.presence.open_drawers.retain(|&e| e != front);
                }
                c.mode = ClientMode::Insert;
                c.dirty = true;
            }
            self.persist_catalog_clients();
            return;
        }

        // 3. Check Lua `keys.navigate.<key>` plugin action!
        if self.try_invoke_lua_key(cid, true, kev, eff) {
            return;
        }

        // 4. Help `?`
        if kev.chord.key == KeyBase::Char('?') {
            self.execute_action(cid, ActionId::Help);
            return;
        }

        let repr = forced_repr.unwrap_or_else(|| {
            self.clients
                .get(cid)
                .map(|c| c.presence.current_nav_tab().repr)
                .unwrap_or(NavRepr::Native)
        });

        // 5. Navigation tab & representation controls from `eff`
        if let Some(nav_act) = self.match_scoped_action(eff, KeyScope::Navigate, kev) {
            match nav_act {
                ActionId::NavTabNew => {
                    if let Some(c) = self.clients.get_mut(cid) {
                        let idx = c.presence.nav_tabs.len() + 1;
                        let nt = NavTab {
                            title: format!("nav-{idx}"),
                            ..Default::default()
                        };
                        c.presence.nav_tabs.push(nt);
                        c.presence.active_nav_tab = idx;
                        c.dirty = true;
                    }
                    self.sync_nav_cursor_to_active(cid);
                    self.persist_catalog_clients();
                    return;
                }
                ActionId::NavTabClose => {
                    if let Some(c) = self.clients.get_mut(cid) {
                        if c.presence.nav_tabs.len() > 1 {
                            let idx = c.presence.active_nav_tab.saturating_sub(1);
                            if idx < c.presence.nav_tabs.len() {
                                c.presence.nav_tabs.remove(idx);
                            }
                            c.presence.active_nav_tab =
                                c.presence.active_nav_tab.clamp(1, c.presence.nav_tabs.len());
                            c.dirty = true;
                        }
                    }
                    self.persist_catalog_clients();
                    return;
                }
                ActionId::NavTabPrev | ActionId::NavTabNext => {
                    if let Some(c) = self.clients.get_mut(cid) {
                        let len = c.presence.nav_tabs.len().max(1);
                        if nav_act == ActionId::NavTabPrev {
                            c.presence.active_nav_tab = if c.presence.active_nav_tab <= 1 {
                                len
                            } else {
                                c.presence.active_nav_tab - 1
                            };
                        } else {
                            c.presence.active_nav_tab = if c.presence.active_nav_tab >= len {
                                1
                            } else {
                                c.presence.active_nav_tab + 1
                            };
                        }
                        c.dirty = true;
                    }
                    self.persist_catalog_clients();
                    return;
                }
                ActionId::NavReprPrev | ActionId::NavReprNext if forced_repr.is_none() => {
                    if let Some(c) = self.clients.get_mut(cid) {
                        let tab = c.presence.current_nav_tab_mut();
                        tab.repr = if nav_act == ActionId::NavReprPrev {
                            tab.repr.prev()
                        } else {
                            tab.repr.next()
                        };
                        c.dirty = true;
                    }
                    self.persist_catalog_clients();
                    return;
                }
                ActionId::NavSearch => {
                    if let Some(c) = self.clients.get_mut(cid) {
                        let tab = c.presence.current_nav_tab_mut();
                        tab.query_typing = true;
                        tab.query_frozen = false;
                        tab.search_cursor = 0;
                        c.dirty = true;
                    }
                    return;
                }
                ActionId::DetachClient | ActionId::QuitCatalog => {
                    self.execute_action(cid, nav_act);
                    return;
                }
                _ => {}
            }
        }

        // 6. Representation-specific movement & tree operations
        match repr {
            NavRepr::Native => self.handle_native_nav_ops(cid, kev, eff),
            NavRepr::Fs => self.handle_fs_nav_ops(cid, &kev.chord),
            NavRepr::LsAll => self.handle_ls_all_key(cid, &kev.chord, false),
        }
    }

    fn handle_native_nav_ops(&mut self, cid: &str, kev: &WireKeyEvent, eff: &EffectiveDecoration) {
        // Movement: h/j/k/l or Left/Down/Up/Right
        let move_dir = match (&kev.chord.key, kev.chord.mods) {
            (KeyBase::Left, KeyMods::NONE) | (KeyBase::Char('h'), KeyMods::NONE) => Some((-1, 0)),
            (KeyBase::Right, KeyMods::NONE) | (KeyBase::Char('l'), KeyMods::NONE) => Some((1, 0)),
            (KeyBase::Up, KeyMods::NONE) | (KeyBase::Char('k'), KeyMods::NONE) => Some((0, -1)),
            (KeyBase::Down, KeyMods::NONE) | (KeyBase::Char('j'), KeyMods::NONE) => Some((0, 1)),
            _ => None,
        };
        if let Some((dx, dy)) = move_dir {
            self.move_native_cursor(cid, dx, dy);
            return;
        }

        let Some(act) = self.match_scoped_action(eff, KeyScope::Navigate, kev) else {
            return;
        };

        match act {
            ActionId::NavEnter => self.nav_enter_selected(cid),
            ActionId::NavAdd => self.nav_start_cascading_add(cid),
            ActionId::NavRename => self.nav_start_rename(cid),
            ActionId::NavRemove => self.nav_remove_selected(cid),
            ActionId::NavStop => self.nav_stop_selected(cid),
            ActionId::NavMark => self.nav_toggle_mark(cid),
            ActionId::NavCut => self.nav_cut_or_copy_to_shelf(cid, ShelfMode::Cut),
            ActionId::NavCopy => self.nav_cut_or_copy_to_shelf(cid, ShelfMode::Copy),
            ActionId::NavPasteAfter => self.nav_paste_shelf(cid, false),
            ActionId::NavPasteBefore => self.nav_paste_shelf(cid, true),
            ActionId::NavMerge => self.nav_merge_pane(cid),
            _ => {}
        }
    }

    fn move_native_cursor(&mut self, cid: &str, dx: i32, dy: i32) {
        let all_sessions = self.ordered_sessions_snapshot();
        if all_sessions.is_empty() {
            return;
        }
        if let Some(c) = self.clients.get_mut(cid) {
            let tab = c.presence.current_nav_tab_mut();
            if dx < 0 {
                let next_col = tab.cursor.column.left();
                if next_col != tab.cursor.column {
                    tab.cursor.column = next_col;
                    tab.marks.clear();
                }
            } else if dx > 0 {
                let next_col = tab.cursor.column.right();
                if next_col != tab.cursor.column {
                    tab.cursor.column = next_col;
                    tab.marks.clear();
                }
            }

            let s_len = all_sessions.len();
            tab.cursor.session = tab.cursor.session.clamp(1, s_len);
            if dy != 0 && tab.cursor.column == HierarchyLevel::Session {
                tab.cursor.session = step_1based(tab.cursor.session, dy, s_len);
                tab.cursor.workspace = 1;
                tab.cursor.window = 1;
                tab.cursor.pane = 1;
            }
            let sess = &all_sessions[tab.cursor.session - 1];
            let ws_len = sess.workspaces.len().max(1);
            tab.cursor.workspace = tab.cursor.workspace.clamp(1, ws_len);
            if dy != 0 && tab.cursor.column == HierarchyLevel::Workspace {
                tab.cursor.workspace = step_1based(tab.cursor.workspace, dy, ws_len);
                tab.cursor.window = 1;
                tab.cursor.pane = 1;
            }
            let ws = &sess.workspaces[tab.cursor.workspace - 1];
            let win_len = ws.windows.len().max(1);
            tab.cursor.window = tab.cursor.window.clamp(1, win_len);
            if dy != 0 && tab.cursor.column == HierarchyLevel::Window {
                tab.cursor.window = step_1based(tab.cursor.window, dy, win_len);
                tab.cursor.pane = 1;
            }
            let win = &ws.windows[tab.cursor.window - 1];
            let p_len = win.panes.len().max(1);
            tab.cursor.pane = tab.cursor.pane.clamp(1, p_len);
            if dy != 0 && tab.cursor.column == HierarchyLevel::Pane {
                tab.cursor.pane = step_1based(tab.cursor.pane, dy, p_len);
            }
            c.dirty = true;
        }
    }

    fn nav_enter_selected(&mut self, cid: &str) {
        let all = self.ordered_sessions_snapshot();
        let Some(cur) = self
            .clients
            .get(cid)
            .map(|c| c.presence.current_nav_tab().cursor.clone())
        else {
            return;
        };
        let Some(sess) = all.get(cur.session.saturating_sub(1)) else {
            return;
        };
        let sid = sess.id.clone();
        let ws_1 = cur.workspace.clamp(1, sess.workspaces.len());
        let win_1 = cur.window.clamp(1, sess.workspaces[ws_1 - 1].windows.len());
        let p_1 = cur
            .pane
            .clamp(1, sess.workspaces[ws_1 - 1].windows[win_1 - 1].panes.len());
        let pane_uid = sess.workspaces[ws_1 - 1].windows[win_1 - 1].panes[p_1 - 1].uid;

        self.jump_client_to_pane(cid, &sid, pane_uid, None, true);
    }

    fn jump_client_to_pane(
        &mut self,
        cid: &str,
        session_id: &str,
        pane_uid: u64,
        scrollback_offset: Option<usize>,
        restart_if_stopped: bool,
    ) {
        let mut to_restart = None;
        let mut target_tid = None;
        if let Some(owner) = self.sessions.get_mut(session_id) {
            let _ = owner.state.focus_pane_uid(pane_uid);
            if let Some(pane_tid) = owner.state.active_pane().map(|p| p.terminal.clone()) {
                target_tid = Some(pane_tid.clone());
                if restart_if_stopped {
                    if let Some(t) = owner.state.terminal_by_id_mut(&pane_tid) {
                        if t.status != TerminalStatus::Running {
                            t.status = TerminalStatus::Running;
                            to_restart =
                                Some((t.id.clone(), t.command.clone(), t.args.clone(), t.cwd.clone()));
                        }
                    }
                }
            }
            let _ = owner
                .tracker
                .write_validated(&format_session_kdl(&owner.state));
        }

        if let Some((tid, cmd, args, cwd)) = to_restart {
            self.spawn_terminal_process(session_id, &tid, &cmd, &args, &cwd);
            if let Some(owner) = self.sessions.get_mut(session_id) {
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
        }

        if let Some(ref tid) = target_tid {
            if let Some(rt) = self
                .runtime_terminals
                .get_mut(&(session_id.to_string(), tid.clone()))
            {
                rt.emulator.unread_bell = false;
            }
        }

        self.switch_client_to_session(cid, session_id, scrollback_offset);
        if let Some(c) = self.clients.get_mut(cid) {
            c.presence.direct_surface = None;
            c.presence.navigation = false;
            c.presence.open_drawers.clear();
            c.presence.search_popup.open = false;
            c.mode = ClientMode::Insert;
            c.dirty = true;
        }
        self.persist_catalog_clients();
    }

    fn switch_client_to_session(
        &mut self,
        cid: &str,
        session_id: &str,
        scrollback_offset: Option<usize>,
    ) {
        let tid = self
            .sessions
            .get(session_id)
            .and_then(|o| o.state.active_pane())
            .map(|p| p.terminal.clone());
        if let Some(c) = self.clients.get_mut(cid) {
            c.presence.session = session_id.to_string();
            if let (Some(off), Some(t)) = (scrollback_offset, tid) {
                c.scroll_offsets
                    .insert((session_id.to_string(), t), off);
            }
            c.dirty = true;
        }
        self.update_client_visit(cid);
        self.resize_active_terminals_for_viewer(cid);
        self.persist_catalog_clients();
    }

    fn nav_start_cascading_add(&mut self, cid: &str) {
        let all = self.ordered_sessions_snapshot();
        let Some(cur) = self
            .clients
            .get(cid)
            .map(|c| c.presence.current_nav_tab().cursor.clone())
        else {
            return;
        };
        let hovered_cwd = all
            .get(cur.session.saturating_sub(1))
            .and_then(|s| {
                let ws = s.workspaces.get(cur.workspace.saturating_sub(1))?;
                let win = ws.windows.get(cur.window.saturating_sub(1))?;
                let pane = win.panes.get(cur.pane.saturating_sub(1))?;
                s.terminal_by_id(&pane.terminal).map(|t| t.cwd.clone())
            })
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "/".to_string())
            });

        let default_name = match cur.column {
            HierarchyLevel::Session => format!("session-{}", all.len() + 1),
            HierarchyLevel::Workspace => "workspace".to_string(),
            HierarchyLevel::Window => "window".to_string(),
            HierarchyLevel::Pane => "pane".to_string(),
        };

        if let Some(c) = self.clients.get_mut(cid) {
            c.prompt = Some(ActivePrompt {
                label: format!("Add {} (cwd: {})", cur.column.as_str(), hovered_cwd),
                editor: GraphemeEditor::new(&default_name),
                purpose: PromptPurpose::AddNavCascade {
                    level: cur.column,
                    session_idx: cur.session,
                    ws_idx: cur.workspace,
                    win_idx: cur.window,
                    cwd: hovered_cwd,
                },
            });
            c.dirty = true;
        }
    }

    fn nav_start_rename(&mut self, cid: &str) {
        let all = self.ordered_sessions_snapshot();
        let Some(cur) = self
            .clients
            .get(cid)
            .map(|c| c.presence.current_nav_tab().cursor.clone())
        else {
            return;
        };
        let Some(sess) = all.get(cur.session.saturating_sub(1)) else {
            return;
        };
        let initial = match cur.column {
            HierarchyLevel::Session => sess.name.clone(),
            HierarchyLevel::Workspace => sess
                .workspaces
                .get(cur.workspace.saturating_sub(1))
                .map(|w| w.name.clone())
                .unwrap_or_default(),
            HierarchyLevel::Window => sess
                .workspaces
                .get(cur.workspace.saturating_sub(1))
                .and_then(|w| w.windows.get(cur.window.saturating_sub(1)))
                .map(|w| w.name.clone())
                .unwrap_or_default(),
            HierarchyLevel::Pane => sess
                .workspaces
                .get(cur.workspace.saturating_sub(1))
                .and_then(|w| w.windows.get(cur.window.saturating_sub(1)))
                .and_then(|w| w.panes.get(cur.pane.saturating_sub(1)))
                .map(|p| p.name.clone())
                .unwrap_or_default(),
        };
        if let Some(c) = self.clients.get_mut(cid) {
            c.prompt = Some(ActivePrompt {
                label: format!("Rename {}", cur.column.as_str()),
                editor: GraphemeEditor::new(&initial),
                purpose: PromptPurpose::RenameNavItem {
                    level: cur.column,
                    session_idx: cur.session,
                    ws_idx: cur.workspace,
                    win_idx: cur.window,
                    pane_idx: cur.pane,
                },
            });
            c.dirty = true;
        }
    }

    fn nav_toggle_mark(&mut self, cid: &str) {
        if let Some(c) = self.clients.get_mut(cid) {
            let tab = c.presence.current_nav_tab_mut();
            let cur_idx = match tab.cursor.column {
                HierarchyLevel::Session => tab.cursor.session,
                HierarchyLevel::Workspace => tab.cursor.workspace,
                HierarchyLevel::Window => tab.cursor.window,
                HierarchyLevel::Pane => tab.cursor.pane,
            };
            if let Some(pos) = tab.marks.iter().position(|&m| m == cur_idx) {
                tab.marks.remove(pos);
            } else {
                tab.marks.push(cur_idx);
            }
            c.dirty = true;
        }
    }

    fn nav_target_indices(&self, cid: &str) -> Option<(HierarchyCursor, Vec<usize>)> {
        let tab = self.clients.get(cid)?.presence.current_nav_tab();
        let mut indices = if tab.marks.is_empty() {
            vec![match tab.cursor.column {
                HierarchyLevel::Session => tab.cursor.session,
                HierarchyLevel::Workspace => tab.cursor.workspace,
                HierarchyLevel::Window => tab.cursor.window,
                HierarchyLevel::Pane => tab.cursor.pane,
            }]
        } else {
            tab.marks.clone()
        };
        indices.sort_unstable();
        indices.dedup();
        Some((tab.cursor.clone(), indices))
    }

    fn nav_remove_selected(&mut self, cid: &str) {
        let Some((cur, mut indices)) = self.nav_target_indices(cid) else {
            return;
        };
        indices.reverse(); // Remove higher indices first!

        if cur.column == HierarchyLevel::Session {
            if let Err(err) = self.check_catalog_external_before_mutation() {
                self.set_client_notice(cid, err);
                return;
            }
            for s_1 in indices {
                if let Some(sid) = self.catalog.sessions.get(s_1.saturating_sub(1)).cloned() {
                    self.unregister_session_keep_on_disk(&sid);
                }
            }
            self.clear_nav_marks(cid);
            return;
        }

        let Some(sid) = self
            .catalog
            .sessions
            .get(cur.session.saturating_sub(1))
            .cloned()
        else {
            return;
        };
        if let Err(err) = self.check_session_external_before_mutation(&sid) {
            self.set_client_notice(cid, err);
            return;
        }

        let mut emptied = false;
        let mut dropped_tids = Vec::new();
        if let Some(owner) = self.sessions.get_mut(&sid) {
            for idx_1 in indices {
                let idx_0 = idx_1.saturating_sub(1);
                match cur.column {
                    HierarchyLevel::Workspace => {
                        if idx_0 < owner.state.workspaces.len() {
                            owner.state.workspaces.remove(idx_0);
                        }
                    }
                    HierarchyLevel::Window => {
                        if let Some(ws) = owner.state.workspaces.get_mut(cur.workspace - 1) {
                            if idx_0 < ws.windows.len() {
                                ws.windows.remove(idx_0);
                            }
                        }
                    }
                    HierarchyLevel::Pane => {
                        if let Some(win) = owner
                            .state
                            .workspaces
                            .get_mut(cur.workspace - 1)
                            .and_then(|w| w.windows.get_mut(cur.window - 1))
                        {
                            if let Some(uid) = win.panes.get(idx_0).map(|p| p.uid) {
                                let _ = win.remove_pane_uid(uid);
                            }
                        }
                    }
                    HierarchyLevel::Session => {}
                }
            }
            if !owner.state.cascade_empty_groups() {
                emptied = true;
            } else {
                dropped_tids = owner.state.drop_unreferenced_terminals();
            }
        }

        for tid in dropped_tids {
            self.runtime_terminals.remove(&(sid.clone(), tid));
        }
        self.clear_nav_marks(cid);
        if emptied {
            self.unregister_session_keep_on_disk(&sid);
        } else {
            self.after_session_mutated(cid, &sid);
        }
    }

    /// Unregisters a session from the catalog and stops its owner while keeping `<id>/state.kdl` on disk for recovery!
    fn unregister_session_keep_on_disk(&mut self, sid: &str) {
        self.catalog.sessions.retain(|s| s != sid);
        if let Some(owner) = self.sessions.remove(sid) {
            for term in &owner.state.terminals {
                self.runtime_terminals.remove(&(sid.to_string(), term.id.clone()));
            }
        }
        if self.catalog.sessions.is_empty() {
            let _ = self.create_new_session("main", "main", None);
        }
        let fallback = self
            .catalog
            .sessions
            .first()
            .cloned()
            .unwrap_or_else(|| "main".to_string());
        for c in self.clients.values_mut() {
            if c.presence.session == sid {
                c.presence.session = fallback.clone();
                c.dirty = true;
            }
        }
        self.persist_catalog_clients();
        self.refresh_git_watched_paths();
        self.mark_all_clients_dirty();
    }

    fn nav_stop_selected(&mut self, cid: &str) {
        let Some((cur, indices)) = self.nav_target_indices(cid) else {
            return;
        };
        let mut to_stop: Vec<(String, String)> = Vec::new();

        if cur.column == HierarchyLevel::Session {
            for s_1 in indices {
                if let Some(sid) = self.catalog.sessions.get(s_1 - 1).cloned() {
                    if let Some(owner) = self.sessions.get_mut(&sid) {
                        for t in &mut owner.state.terminals {
                            t.status = TerminalStatus::Stopped;
                            t.pid = None;
                            to_stop.push((sid.clone(), t.id.clone()));
                        }
                        let _ = owner
                            .tracker
                            .write_validated(&format_session_kdl(&owner.state));
                    }
                }
            }
        } else if let Some(sid) = self.catalog.sessions.get(cur.session - 1).cloned() {
            if let Some(owner) = self.sessions.get_mut(&sid) {
                let mut tids = BTreeSet::new();
                for idx_1 in indices {
                    let i0 = idx_1.saturating_sub(1);
                    match cur.column {
                        HierarchyLevel::Workspace => {
                            if let Some(ws) = owner.state.workspaces.get(i0) {
                                for win in &ws.windows {
                                    for p in &win.panes {
                                        tids.insert(p.terminal.clone());
                                    }
                                }
                            }
                        }
                        HierarchyLevel::Window => {
                            if let Some(win) = owner
                                .state
                                .workspaces
                                .get(cur.workspace - 1)
                                .and_then(|w| w.windows.get(i0))
                            {
                                for p in &win.panes {
                                    tids.insert(p.terminal.clone());
                                }
                            }
                        }
                        HierarchyLevel::Pane => {
                            if let Some(p) = owner
                                .state
                                .workspaces
                                .get(cur.workspace - 1)
                                .and_then(|w| w.windows.get(cur.window - 1))
                                .and_then(|w| w.panes.get(i0))
                            {
                                tids.insert(p.terminal.clone());
                            }
                        }
                        HierarchyLevel::Session => {}
                    }
                }
                for tid in tids {
                    if let Some(t) = owner.state.terminal_by_id_mut(&tid) {
                        t.status = TerminalStatus::Stopped;
                        t.pid = None;
                    }
                    to_stop.push((sid.clone(), tid));
                }
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
        }

        for key in to_stop {
            if let Some(rt) = self.runtime_terminals.get_mut(&key) {
                rt.process = None;
            }
        }
        self.clear_nav_marks(cid);
        self.mark_all_clients_dirty();
    }

    fn nav_cut_or_copy_to_shelf(&mut self, cid: &str, mode: ShelfMode) {
        let Some((cur, indices)) = self.nav_target_indices(cid) else {
            return;
        };
        let all = self.ordered_sessions_snapshot();
        let mut items = Vec::new();

        match cur.column {
            HierarchyLevel::Session => {
                for s_1 in &indices {
                    if let Some(s) = all.get(s_1 - 1) {
                        items.push(ShelfPayload::Session(s.clone()));
                    }
                }
            }
            HierarchyLevel::Workspace => {
                if let Some(s) = all.get(cur.session - 1) {
                    for ws_1 in &indices {
                        if let Some(ws) = s.workspaces.get(ws_1 - 1) {
                            items.push(ShelfPayload::Workspace {
                                source_session: s.id.clone(),
                                workspace: ws.clone(),
                                terminals: s.terminals.clone(),
                            });
                        }
                    }
                }
            }
            HierarchyLevel::Window => {
                if let Some(s) = all.get(cur.session - 1) {
                    if let Some(ws) = s.workspaces.get(cur.workspace - 1) {
                        for win_1 in &indices {
                            if let Some(win) = ws.windows.get(win_1 - 1) {
                                items.push(ShelfPayload::Window {
                                    source_session: s.id.clone(),
                                    source_ws_idx: cur.workspace,
                                    window: win.clone(),
                                    terminals: s.terminals.clone(),
                                });
                            }
                        }
                    }
                }
            }
            HierarchyLevel::Pane => {
                if let Some(s) = all.get(cur.session - 1) {
                    if let Some(win) = s
                        .workspaces
                        .get(cur.workspace - 1)
                        .and_then(|w| w.windows.get(cur.window - 1))
                    {
                        for p_1 in &indices {
                            if let Some(pane) = win.panes.get(p_1 - 1) {
                                if let Some(term) = s.terminal_by_id(&pane.terminal) {
                                    items.push(ShelfPayload::Pane {
                                        source_session: s.id.clone(),
                                        pane: pane.clone(),
                                        terminal: term.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        if items.is_empty() {
            return;
        }
        let count = items.len();
        if let Some(c) = self.clients.get_mut(cid) {
            c.presence.shelf = Some(ShelfState { mode, items });
            c.dirty = true;
        }
        self.clear_nav_marks(cid);
        self.set_client_notice(
            cid,
            format!(
                "{} {count} item(s) to shelf",
                if mode == ShelfMode::Cut { "cut" } else { "copied" }
            ),
        );
        self.persist_catalog_clients();
    }

    fn nav_paste_shelf(&mut self, cid: &str, before: bool) {
        let Some((cur, shelf)) = self.clients.get(cid).and_then(|c| {
            Some((
                c.presence.current_nav_tab().cursor.clone(),
                c.presence.shelf.clone()?,
            ))
        }) else {
            return;
        };

        let Some(dst_sid) = self
            .catalog
            .sessions
            .get(cur.session.saturating_sub(1))
            .cloned()
        else {
            return;
        };

        let mut to_spawn: Vec<(String, String, String, Vec<String>, String)> = Vec::new();
        let mut cut_removals_same_session: Vec<u64> = Vec::new();

        for item in &shelf.items {
            match item {
                ShelfPayload::Session(src_sess) => {
                    let new_id = format!("{}-copy-{}", src_sess.id, self.sessions.len() + 1);
                    let mut cloned = src_sess.clone();
                    cloned.id = new_id.clone();
                    cloned.name = format!("{}-copy", src_sess.name);
                    for t in &mut cloned.terminals {
                        t.pid = None;
                        t.status = TerminalStatus::Running;
                    }
                    let s_path = self.paths.session_state_path(&new_id);
                    let mut tracker = TrackedKdlFile::new(s_path);
                    if tracker.write_validated(&format_session_kdl(&cloned)).is_ok() {
                        let ins = if before {
                            cur.session.saturating_sub(1)
                        } else {
                            cur.session.min(self.catalog.sessions.len())
                        };
                        self.catalog.sessions.insert(ins, new_id);
                        self.register_loaded_session(cloned, tracker);
                    }
                }
                ShelfPayload::Pane {
                    source_session,
                    pane,
                    terminal,
                } => {
                    let same_session_cut =
                        shelf.mode == ShelfMode::Cut && source_session == &dst_sid;
                    if let Some(owner) = self.sessions.get_mut(&dst_sid) {
                        let (new_pane, spawn_opt) = if same_session_cut {
                            cut_removals_same_session.push(pane.uid);
                            // Move live placement within the same session!
                            let new_uid = owner.state.alloc_uid();
                            (
                                PaneState {
                                    uid: new_uid,
                                    name: pane.name.clone(),
                                    terminal: pane.terminal.clone(),
                                    pi_session: pane.pi_session.clone(),
                                    pi_command: pane.pi_command.clone(),
                                },
                                None,
                            )
                        } else {
                            // Copy (or cross-session): spawn a fresh terminal!
                            let new_uid = owner.state.alloc_uid();
                            let new_tid = owner.state.alloc_terminal_id();
                            let mut fresh_term = terminal.clone();
                            fresh_term.id = new_tid.clone();
                            fresh_term.pid = None;
                            fresh_term.status = TerminalStatus::Running;
                            owner.state.terminals.push(fresh_term.clone());
                            (
                                PaneState {
                                    uid: new_uid,
                                    name: pane.name.clone(),
                                    terminal: new_tid.clone(),
                                    pi_session: None,
                                    pi_command: None,
                                },
                                Some((
                                    dst_sid.clone(),
                                    new_tid,
                                    fresh_term.command,
                                    fresh_term.args,
                                    fresh_term.cwd,
                                )),
                            )
                        };

                        if let Some(win) = owner
                            .state
                            .workspaces
                            .get_mut(cur.workspace.saturating_sub(1))
                            .and_then(|w| w.windows.get_mut(cur.window.saturating_sub(1)))
                        {
                            let ins = if before {
                                cur.pane.saturating_sub(1).min(win.panes.len())
                            } else {
                                cur.pane.min(win.panes.len())
                            };
                            win.panes.insert(ins, new_pane);
                            win.active = ins + 1;
                        }
                        if let Some(sp) = spawn_opt {
                            to_spawn.push(sp);
                        }
                    }
                }
                ShelfPayload::Window {
                    window, terminals, ..
                } => {
                    if let Some(owner) = self.sessions.get_mut(&dst_sid) {
                        let mut new_win = window.clone();
                        new_win.splits.clear();
                        for p in &mut new_win.panes {
                            p.uid = owner.state.alloc_uid();
                            let new_tid = owner.state.alloc_terminal_id();
                            let base_t = terminals
                                .iter()
                                .find(|t| t.id == p.terminal)
                                .cloned()
                                .unwrap_or_else(|| {
                                    TerminalSpec::new_shell(
                                        new_tid.clone(),
                                        &default_shell_string(),
                                        "/",
                                    )
                                });
                            let mut ft = base_t;
                            ft.id = new_tid.clone();
                            ft.pid = None;
                            ft.status = TerminalStatus::Running;
                            p.terminal = new_tid.clone();
                            owner.state.terminals.push(ft.clone());
                            to_spawn.push((
                                dst_sid.clone(),
                                new_tid,
                                ft.command,
                                ft.args,
                                ft.cwd,
                            ));
                        }
                        if let Some(ws) = owner
                            .state
                            .workspaces
                            .get_mut(cur.workspace.saturating_sub(1))
                        {
                            let ins = if before {
                                cur.window.saturating_sub(1).min(ws.windows.len())
                            } else {
                                cur.window.min(ws.windows.len())
                            };
                            ws.windows.insert(ins, new_win);
                            ws.active = ins + 1;
                        }
                    }
                }
                ShelfPayload::Workspace {
                    workspace,
                    terminals,
                    ..
                } => {
                    if let Some(owner) = self.sessions.get_mut(&dst_sid) {
                        let mut new_ws = workspace.clone();
                        for win in &mut new_ws.windows {
                            win.splits.clear();
                            for p in &mut win.panes {
                                p.uid = owner.state.alloc_uid();
                                let new_tid = owner.state.alloc_terminal_id();
                                let base_t = terminals
                                    .iter()
                                    .find(|t| t.id == p.terminal)
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        TerminalSpec::new_shell(
                                            new_tid.clone(),
                                            &default_shell_string(),
                                            "/",
                                        )
                                    });
                                let mut ft = base_t;
                                ft.id = new_tid.clone();
                                ft.pid = None;
                                ft.status = TerminalStatus::Running;
                                p.terminal = new_tid.clone();
                                owner.state.terminals.push(ft.clone());
                                to_spawn.push((
                                    dst_sid.clone(),
                                    new_tid,
                                    ft.command,
                                    ft.args,
                                    ft.cwd,
                                ));
                            }
                        }
                        let ins = if before {
                            cur.workspace
                                .saturating_sub(1)
                                .min(owner.state.workspaces.len())
                        } else {
                            cur.workspace.min(owner.state.workspaces.len())
                        };
                        owner.state.workspaces.insert(ins, new_ws);
                        owner.state.active = ins + 1;
                    }
                }
            }
        }

        if !cut_removals_same_session.is_empty() {
            if let Some(owner) = self.sessions.get_mut(&dst_sid) {
                for old_uid in cut_removals_same_session {
                    if let Some((ws_1, win_1, _)) = owner.state.find_pane_location(old_uid) {
                        owner.state.workspaces[ws_1 - 1].windows[win_1 - 1]
                            .remove_pane_uid(old_uid);
                    }
                }
                let _ = owner.state.cascade_empty_groups();
                let _ = owner.state.drop_unreferenced_terminals();
            }
        }

        for (sid, tid, cmd, args, cwd) in to_spawn {
            self.spawn_terminal_process(&sid, &tid, &cmd, &args, &cwd);
        }

        if shelf.mode == ShelfMode::Cut {
            if let Some(c) = self.clients.get_mut(cid) {
                c.presence.shelf = None;
            }
        }
        self.after_session_mutated(cid, &dst_sid);
        self.persist_catalog_clients();
    }

    fn nav_merge_pane(&mut self, cid: &str) {
        let all = self.ordered_sessions_snapshot();
        let Some((cur, existing_src)) = self.clients.get(cid).map(|c| {
            let t = c.presence.current_nav_tab();
            (t.cursor.clone(), t.merge_source_uid)
        }) else {
            return;
        };
        let Some(sess) = all.get(cur.session.saturating_sub(1)) else {
            return;
        };
        let Some(hovered_pane) = sess
            .workspaces
            .get(cur.workspace.saturating_sub(1))
            .and_then(|w| w.windows.get(cur.window.saturating_sub(1)))
            .and_then(|w| w.panes.get(cur.pane.saturating_sub(1)))
        else {
            return;
        };

        if let Some(src_uid) = existing_src {
            if let Some(c) = self.clients.get_mut(cid) {
                c.presence.current_nav_tab_mut().merge_source_uid = None;
            }
            if src_uid == hovered_pane.uid {
                return;
            }
            let sid = sess.id.clone();
            if let Err(err) = self.check_session_external_before_mutation(&sid) {
                self.set_client_notice(cid, err);
                return;
            }
            let mut merged = false;
            if let Some(owner) = self.sessions.get_mut(&sid) {
                merged = owner.state.merge_pane_into_split(
                    src_uid,
                    hovered_pane.uid,
                    SplitAxis::Vertical,
                );
            }
            if merged {
                self.after_session_mutated(cid, &sid);
                self.set_client_notice(cid, "merged pane into split".to_string());
            }
        } else if let Some(c) = self.clients.get_mut(cid) {
            c.presence.current_nav_tab_mut().merge_source_uid = Some(hovered_pane.uid);
            c.presence.message = Some(format!(
                "merge source '{}': select target pane and press m (Esc cancel)",
                hovered_pane.name
            ));
            c.dirty = true;
        }
    }

    fn clear_nav_marks(&mut self, cid: &str) {
        if let Some(c) = self.clients.get_mut(cid) {
            c.presence.current_nav_tab_mut().marks.clear();
            c.dirty = true;
        }
    }

    fn handle_fs_nav_ops(&mut self, cid: &str, chord: &KeyChord) {
        let entries = build_compressed_fs_entries(&self.ordered_sessions_snapshot());
        if entries.is_empty() {
            return;
        }
        match chord.key {
            KeyBase::Down | KeyBase::Char('j') => {
                if let Some(c) = self.clients.get_mut(cid) {
                    let tab = c.presence.current_nav_tab_mut();
                    tab.cursor.fs_index = (tab.cursor.fs_index + 1).min(entries.len() - 1);
                    c.dirty = true;
                }
            }
            KeyBase::Up | KeyBase::Char('k') => {
                if let Some(c) = self.clients.get_mut(cid) {
                    let tab = c.presence.current_nav_tab_mut();
                    tab.cursor.fs_index = tab.cursor.fs_index.saturating_sub(1);
                    c.dirty = true;
                }
            }
            KeyBase::Enter => {
                let idx = self
                    .clients
                    .get(cid)
                    .map(|c| c.presence.current_nav_tab().cursor.fs_index)
                    .unwrap_or(0)
                    .min(entries.len() - 1);
                let target = &entries[idx].target;
                self.jump_client_to_pane(cid, &target.session_id, target.pane_uid, None, true);
            }
            _ => {}
        }
    }

    fn handle_ls_all_key(&mut self, cid: &str, chord: &KeyChord, in_drawer: bool) {
        if chord.key == KeyBase::Esc {
            if let Some(c) = self.clients.get_mut(cid) {
                if in_drawer {
                    if let Some(front) = c.presence.front_drawer() {
                        c.presence.open_drawers.retain(|&e| e != front);
                    }
                } else {
                    c.presence.direct_surface = None;
                }
                c.dirty = true;
            }
            return;
        }
        if chord.key == KeyBase::Char('?') {
            self.execute_action(cid, ActionId::Help);
            return;
        }
        let all = self.ordered_sessions_snapshot();
        let rows = {
            let Some(c) = self.clients.get(cid) else {
                return;
            };
            let st = if c.presence.direct_surface == Some(DirectSurface::LsAll) || in_drawer {
                &c.presence.ls_all
            } else {
                &c.presence.nav_list
            };
            build_ls_all_rows(&all, st)
        };

        if let Some(c) = self.clients.get_mut(cid) {
            let use_ls = c.presence.direct_surface == Some(DirectSurface::LsAll) || in_drawer;
            let st = if use_ls {
                &mut c.presence.ls_all
            } else {
                &mut c.presence.nav_list
            };
            match chord.key {
                KeyBase::Down | KeyBase::Char('j') => {
                    if !rows.is_empty() {
                        st.cursor = (st.cursor + 1).min(rows.len() - 1);
                        c.dirty = true;
                    }
                }
                KeyBase::Up | KeyBase::Char('k') => {
                    st.cursor = st.cursor.saturating_sub(1);
                    c.dirty = true;
                }
                KeyBase::Char('l') => {
                    st.mode = st.mode.toggle();
                    st.cursor = 0;
                    c.dirty = true;
                }
                KeyBase::Char('h') => {
                    st.ascending = !st.ascending;
                    c.dirty = true;
                }
                KeyBase::Char('[') | KeyBase::Char(']') | KeyBase::Char('s') => {
                    st.sort_tab = st.sort_tab.toggle();
                    c.dirty = true;
                }
                KeyBase::Char('q') => {
                    self.execute_action(cid, ActionId::DetachClient);
                }
                KeyBase::Enter if !rows.is_empty() => {
                    let sel = &rows[st.cursor.min(rows.len() - 1)];
                    let sid = sel.target.session_id.clone();
                    let uid = sel.target.pane_uid;
                    self.jump_client_to_pane(cid, &sid, uid, None, true);
                }
                _ => {}
            }
        }
    }

    fn handle_visits_key(&mut self, cid: &str, chord: &KeyChord) {
        if chord.key == KeyBase::Esc {
            if let Some(c) = self.clients.get_mut(cid) {
                if c.presence.direct_surface == Some(DirectSurface::Visits) {
                    c.presence.direct_surface = None;
                } else if let Some(front) = c.presence.front_drawer() {
                    c.presence.open_drawers.retain(|&e| e != front);
                }
                c.dirty = true;
            }
            return;
        }
        if chord.key == KeyBase::Char('?') {
            self.execute_action(cid, ActionId::Help);
            return;
        }

        let ordered = self
            .clients
            .get(cid)
            .map(|c| c.presence.visits.ordered_for_active_tab())
            .unwrap_or_default();

        if let Some(c) = self.clients.get_mut(cid) {
            match (&chord.key, chord.mods.shift) {
                (KeyBase::Char('['), false) => {
                    c.presence.visits.tab = c.presence.visits.tab.prev();
                    c.presence.visits.cursor = 0;
                    c.dirty = true;
                }
                (KeyBase::Char(']'), false) => {
                    c.presence.visits.tab = c.presence.visits.tab.next();
                    c.presence.visits.cursor = 0;
                    c.dirty = true;
                }
                (KeyBase::Down, _) | (KeyBase::Char('j'), false) => {
                    if !ordered.is_empty() {
                        c.presence.visits.cursor =
                            (c.presence.visits.cursor + 1).min(ordered.len() - 1);
                        c.dirty = true;
                    }
                }
                (KeyBase::Up, _) | (KeyBase::Char('k'), false) => {
                    c.presence.visits.cursor = c.presence.visits.cursor.saturating_sub(1);
                    c.dirty = true;
                }
                (KeyBase::Char('j'), true) => {
                    c.presence.visits.move_last_visited(true);
                    c.dirty = true;
                }
                (KeyBase::Char('k'), true) => {
                    c.presence.visits.move_last_visited(false);
                    c.dirty = true;
                }
                (KeyBase::Enter, _) if !ordered.is_empty() => {
                    let sel = &ordered[c.presence.visits.cursor.min(ordered.len() - 1)];
                    let sid = sel.session_id.clone();
                    let uid = self
                        .sessions
                        .get(&sid)
                        .and_then(|o| {
                            o.state
                                .workspaces
                                .iter()
                                .flat_map(|ws| &ws.windows)
                                .find_map(|win| {
                                    let active_uid = win.active_pane().map(|p| p.uid);
                                    win.frames()
                                        .into_iter()
                                        .find(|f| f.frame_token() == sel.frame_token)
                                        .map(|f| f.primary_pane_uid(active_uid))
                                })
                        })
                        .unwrap_or(sel.pane_uid);
                    self.jump_client_to_pane(cid, &sid, uid, None, true);
                }
                _ => {}
            }
        }
    }

    fn handle_notifications_key(&mut self, cid: &str, chord: &KeyChord) {
        let mut jump: Option<(String, Option<u64>)> = None;
        if let Some(c) = self.clients.get_mut(cid) {
            match chord.key {
                KeyBase::Esc => {
                    if let Some(front) = c.presence.front_drawer() {
                        c.presence.open_drawers.retain(|&e| e != front);
                    }
                    c.dirty = true;
                }
                KeyBase::Down | KeyBase::Char('j') => {
                    if !c.notifications.is_empty() {
                        c.notif_cursor = (c.notif_cursor + 1).min(c.notifications.len() - 1);
                        c.dirty = true;
                    }
                }
                KeyBase::Up | KeyBase::Char('k') => {
                    c.notif_cursor = c.notif_cursor.saturating_sub(1);
                    c.dirty = true;
                }
                KeyBase::Enter => {
                    if let Some(n) = c.notifications.get(c.notif_cursor) {
                        jump = Some((n.session_id.clone(), n.pane_uid));
                    }
                }
                _ => {}
            }
        }
        if let Some((sid, uid_opt)) = jump {
            if let Some(uid) = uid_opt {
                self.jump_client_to_pane(cid, &sid, uid, None, false);
            } else {
                self.switch_client_to_session(cid, &sid, None);
            }
        }
    }

    // ---------- Navigation `/` Search (Two-Stage Freeze -> Jump) & Global `Ctrl+Alt+/` Search ----------

    fn handle_nav_search_typing_key(&mut self, cid: &str, chord: &KeyChord) {
        let all = self.ordered_sessions_snapshot();
        if let Some(c) = self.clients.get_mut(cid) {
            let tab = c.presence.current_nav_tab_mut();
            match chord.key {
                KeyBase::Esc => {
                    tab.query_typing = false;
                    tab.query.clear();
                    tab.query_frozen = false;
                    c.dirty = true;
                }
                KeyBase::Backspace => {
                    tab.query.pop();
                    tab.search_cursor = 0;
                    c.dirty = true;
                }
                KeyBase::Enter => {
                    // First Enter freezes the list!
                    let cands = collect_nav_candidates(&all);
                    let hits = rank_navigation_candidates(&tab.query, &cands);
                    tab.frozen_targets = hits.into_iter().map(|(_, h)| h.target).collect();
                    tab.query_typing = false;
                    tab.query_frozen = true;
                    tab.search_cursor = 0;
                    c.dirty = true;
                }
                KeyBase::Space => {
                    tab.query.push(' ');
                    tab.search_cursor = 0;
                    c.dirty = true;
                }
                KeyBase::Char(ch) if !chord.mods.ctrl && !chord.mods.alt => {
                    let actual = if chord.mods.shift && ch.is_ascii_lowercase() {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    tab.query.push(actual);
                    tab.search_cursor = 0;
                    c.dirty = true;
                }
                _ => {}
            }
        }
    }

    fn handle_nav_search_frozen_key(&mut self, cid: &str, chord: &KeyChord) -> bool {
        let mut jump_target: Option<StableTarget> = None;
        let mut handled = true;
        if let Some(c) = self.clients.get_mut(cid) {
            let tab = c.presence.current_nav_tab_mut();
            match chord.key {
                KeyBase::Esc => {
                    tab.query_frozen = false;
                    tab.frozen_targets.clear();
                    tab.query.clear();
                    c.dirty = true;
                }
                KeyBase::Char('/') => {
                    tab.query_frozen = false;
                    tab.query_typing = true;
                    c.dirty = true;
                }
                KeyBase::Down | KeyBase::Char('j') => {
                    if !tab.frozen_targets.is_empty() {
                        tab.search_cursor =
                            (tab.search_cursor + 1).min(tab.frozen_targets.len() - 1);
                        c.dirty = true;
                    }
                }
                KeyBase::Up | KeyBase::Char('k') => {
                    tab.search_cursor = tab.search_cursor.saturating_sub(1);
                    c.dirty = true;
                }
                KeyBase::Enter => {
                    // Second Enter jumps by stable session/terminal identity!
                    if !tab.frozen_targets.is_empty() {
                        let idx = tab.search_cursor.min(tab.frozen_targets.len() - 1);
                        jump_target = Some(tab.frozen_targets[idx].clone());
                        tab.query_frozen = false;
                        tab.frozen_targets.clear();
                        tab.query.clear();
                    }
                }
                _ => handled = false,
            }
        }
        if let Some(t) = jump_target {
            // Resolve by stable pane_uid or fallback to terminal_id if pane placement moved!
            let pane_uid = self
                .sessions
                .get(&t.session_id)
                .and_then(|o| {
                    if o.state.find_pane_location(t.pane_uid).is_some() {
                        Some(t.pane_uid)
                    } else {
                        o.state
                            .workspaces
                            .iter()
                            .flat_map(|w| &w.windows)
                            .flat_map(|w| &w.panes)
                            .find(|p| p.terminal == t.terminal_id)
                            .map(|p| p.uid)
                    }
                })
                .unwrap_or(t.pane_uid);
            self.jump_client_to_pane(cid, &t.session_id, pane_uid, None, true);
        }
        handled
    }

    fn handle_global_search_key(&mut self, cid: &str, chord: &KeyChord) {
        if chord.key == KeyBase::Esc {
            if let Some(c) = self.clients.get_mut(cid) {
                c.presence.search_popup.open = false;
                c.dirty = true;
            }
            self.persist_catalog_clients();
            return;
        }
        if chord.key == KeyBase::Tab {
            if let Some(c) = self.clients.get_mut(cid) {
                c.presence.search_popup.browsing = !c.presence.search_popup.browsing;
                c.dirty = true;
            }
            return;
        }

        let browsing = self
            .clients
            .get(cid)
            .is_some_and(|c| c.presence.search_popup.browsing);
        if !browsing && chord.key != KeyBase::Enter {
            if let Some(c) = self.clients.get_mut(cid) {
                match chord.key {
                    KeyBase::Backspace => {
                        c.presence.search_popup.query.pop();
                        c.presence.search_popup.cursors = [0, 0, 0];
                        c.dirty = true;
                    }
                    KeyBase::Space => {
                        c.presence.search_popup.query.push(' ');
                        c.presence.search_popup.cursors = [0, 0, 0];
                        c.dirty = true;
                    }
                    KeyBase::Char(ch) if !chord.mods.ctrl && !chord.mods.alt => {
                        let actual = if chord.mods.shift && ch.is_ascii_lowercase() {
                            ch.to_ascii_uppercase()
                        } else {
                            ch
                        };
                        c.presence.search_popup.query.push(actual);
                        c.presence.search_popup.cursors = [0, 0, 0];
                        c.dirty = true;
                    }
                    _ => {}
                }
            }
            return;
        }

        let all = self.ordered_sessions_snapshot();
        let sources = collect_global_search_sources(&all, &mut self.runtime_terminals);
        let query = self
            .clients
            .get(cid)
            .map(|c| c.presence.search_popup.query.clone())
            .unwrap_or_default();
        let results = run_global_three_column_search(&query, &sources);

        let mut jump: Option<GlobalJumpTarget> = None;
        if let Some(c) = self.clients.get_mut(cid) {
            let sp = &mut c.presence.search_popup;
            let col_idx = sp.column.index();
            let col_len = match sp.column {
                SearchColumn::Name => results.name_hits.len(),
                SearchColumn::Location => results.location_hits.len(),
                SearchColumn::Content => results.content_hits.len(),
            };
            match chord.key {
                KeyBase::Left | KeyBase::Char('h') => {
                    sp.column = sp.column.left();
                    c.dirty = true;
                }
                KeyBase::Right | KeyBase::Char('l') => {
                    sp.column = sp.column.right();
                    c.dirty = true;
                }
                KeyBase::Down | KeyBase::Char('j') => {
                    if col_len > 0 {
                        sp.cursors[col_idx] = (sp.cursors[col_idx] + 1).min(col_len - 1);
                        c.dirty = true;
                    }
                }
                KeyBase::Up | KeyBase::Char('k') => {
                    sp.cursors[col_idx] = sp.cursors[col_idx].saturating_sub(1);
                    c.dirty = true;
                }
                KeyBase::Enter => {
                    let hits = match sp.column {
                        SearchColumn::Name => &results.name_hits,
                        SearchColumn::Location => &results.location_hits,
                        SearchColumn::Content => &results.content_hits,
                    };
                    if !hits.is_empty() {
                        let sel = sp.cursors[col_idx].min(hits.len() - 1);
                        jump = Some(hits[sel].jump.clone());
                        sp.open = false;
                    }
                }
                _ => {}
            }
        }

        if let Some(target) = jump {
            match target {
                GlobalJumpTarget::MainPane {
                    session_id,
                    pane_uid,
                    scrollback_offset,
                } => {
                    self.jump_client_to_pane(cid, &session_id, pane_uid, scrollback_offset, true);
                }
                GlobalJumpTarget::DrawerTab {
                    session_id,
                    edge,
                    row,
                    pane_uid,
                    tab_index_1based,
                    scrollback_offset,
                } => {
                    let mut tab_tid = None;
                    if let Some(owner) = self.sessions.get_mut(&session_id) {
                        if let Some(uid) = pane_uid {
                            let _ = owner.state.focus_pane_uid(uid);
                        }
                        let cfg = owner.state.containers.get_mut(edge);
                        cfg.focused_row = row;
                        match row {
                            DrawerRow::Global => {
                                cfg.global_tabs.active = tab_index_1based;
                                cfg.global_tabs.clamp_active();
                                tab_tid = cfg.global_tabs.active_tab().map(|t| t.terminal.clone());
                            }
                            DrawerRow::Local => {
                                if let Some(uid) = pane_uid {
                                    if let Some(list) = cfg.local_tabs.get_mut(&uid) {
                                        list.active = tab_index_1based;
                                        list.clamp_active();
                                        tab_tid = list.active_tab().map(|t| t.terminal.clone());
                                    }
                                }
                            }
                            DrawerRow::Content => {}
                        }
                        let _ = owner
                            .tracker
                            .write_validated(&format_session_kdl(&owner.state));
                    }
                    self.switch_client_to_session(cid, &session_id, None);
                    if let Some(c) = self.clients.get_mut(cid) {
                        c.presence.search_popup.open = false;
                        c.presence.raise_drawer(edge);
                        if let (Some(off), Some(t)) = (scrollback_offset, tab_tid) {
                            c.scroll_offsets.insert((session_id, t), off);
                        }
                        c.dirty = true;
                    }
                }
            }
        }
    }

    // ---------- Inline Prompt (`a` / `r`) & Help Popup (`?`) ----------

    fn handle_prompt_key(&mut self, cid: &str, chord: &KeyChord) {
        let mut committed: Option<(PromptPurpose, String)> = None;
        if let Some(c) = self.clients.get_mut(cid) {
            let Some(ref mut prompt) = c.prompt else {
                return;
            };
            match chord.key {
                KeyBase::Esc => {
                    c.prompt = None;
                    c.dirty = true;
                    return;
                }
                KeyBase::Enter => {
                    let val = prompt.editor.text.trim().to_string();
                    let purpose = prompt.purpose.clone();
                    c.prompt = None;
                    c.dirty = true;
                    if !val.is_empty() {
                        committed = Some((purpose, val));
                    }
                }
                KeyBase::Backspace => {
                    prompt.editor.backspace();
                    c.dirty = true;
                }
                KeyBase::Delete => {
                    prompt.editor.delete();
                    c.dirty = true;
                }
                KeyBase::Left => {
                    prompt.editor.move_left();
                    c.dirty = true;
                }
                KeyBase::Right => {
                    prompt.editor.move_right();
                    c.dirty = true;
                }
                KeyBase::Home => {
                    prompt.editor.move_home();
                    c.dirty = true;
                }
                KeyBase::End => {
                    prompt.editor.move_end();
                    c.dirty = true;
                }
                KeyBase::Char('u') if chord.mods.ctrl => {
                    prompt.editor.clear();
                    c.dirty = true;
                }
                KeyBase::Space => {
                    prompt.editor.insert_str(" ");
                    c.dirty = true;
                }
                KeyBase::Char(ch) if !chord.mods.ctrl && !chord.mods.alt => {
                    let actual = if chord.mods.shift && ch.is_ascii_lowercase() {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    prompt.editor.insert_str(&actual.to_string());
                    c.dirty = true;
                }
                _ => {}
            }
        }

        let Some((purpose, text)) = committed else {
            return;
        };
        match purpose {
            PromptPurpose::RenamePane { pane_uid } => {
                let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
                    return;
                };
                if let Some(owner) = self.sessions.get_mut(&sid) {
                    if let Some((ws_1, win_1, p_1)) = owner.state.find_pane_location(pane_uid) {
                        owner.state.workspaces[ws_1 - 1].windows[win_1 - 1].panes[p_1 - 1].name =
                            text;
                    }
                }
                self.after_session_mutated(cid, &sid);
            }
            PromptPurpose::RenameNavItem {
                level,
                session_idx,
                ws_idx,
                win_idx,
                pane_idx,
            } => {
                let Some(sid) = self
                    .catalog
                    .sessions
                    .get(session_idx.saturating_sub(1))
                    .cloned()
                else {
                    return;
                };
                if let Some(owner) = self.sessions.get_mut(&sid) {
                    match level {
                        HierarchyLevel::Session => owner.state.name = text,
                        HierarchyLevel::Workspace => {
                            if let Some(ws) = owner.state.workspaces.get_mut(ws_idx - 1) {
                                ws.name = text;
                            }
                        }
                        HierarchyLevel::Window => {
                            if let Some(win) = owner
                                .state
                                .workspaces
                                .get_mut(ws_idx - 1)
                                .and_then(|w| w.windows.get_mut(win_idx - 1))
                            {
                                win.name = text;
                            }
                        }
                        HierarchyLevel::Pane => {
                            if let Some(p) = owner
                                .state
                                .workspaces
                                .get_mut(ws_idx - 1)
                                .and_then(|w| w.windows.get_mut(win_idx - 1))
                                .and_then(|w| w.panes.get_mut(pane_idx - 1))
                            {
                                p.name = text;
                            }
                        }
                    }
                }
                self.after_session_mutated(cid, &sid);
            }
            PromptPurpose::AddNavCascade {
                level,
                session_idx,
                ws_idx,
                win_idx,
                cwd,
            } => {
                if level == HierarchyLevel::Session {
                    let clean_id = sanitize_id_component(&text);
                    let _ = self.create_new_session(&clean_id, &text, Some(&cwd));
                    self.mark_all_clients_dirty();
                    return;
                }
                let Some(sid) = self
                    .catalog
                    .sessions
                    .get(session_idx.saturating_sub(1))
                    .cloned()
                else {
                    return;
                };
                let shell = default_shell_string();
                let mut spawned = None;
                if let Some(owner) = self.sessions.get_mut(&sid) {
                    let new_uid = owner.state.alloc_uid();
                    let new_tid = owner.state.alloc_terminal_id();
                    owner
                        .state
                        .terminals
                        .push(TerminalSpec::new_shell(new_tid.clone(), &shell, &cwd));
                    match level {
                        HierarchyLevel::Workspace => {
                            let pane = PaneState {
                                uid: new_uid,
                                name: "pane-1".to_string(),
                                terminal: new_tid.clone(),
                                pi_session: None,
                                pi_command: None,
                            };
                            let win = WindowState {
                                name: "window-1".to_string(),
                                layout: "tabs".to_string(),
                                active: 1,
                                panes: vec![pane],
                                splits: Vec::new(),
                            };
                            owner.state.workspaces.push(WorkspaceState {
                                name: text,
                                layout: "tabs".to_string(),
                                active: 1,
                                windows: vec![win],
                            });
                            spawned = Some((new_uid, new_tid));
                        }
                        HierarchyLevel::Window => {
                            let pane = PaneState {
                                uid: new_uid,
                                name: "pane-1".to_string(),
                                terminal: new_tid.clone(),
                                pi_session: None,
                                pi_command: None,
                            };
                            if let Some(ws) = owner.state.workspaces.get_mut(ws_idx - 1) {
                                ws.windows.push(WindowState {
                                    name: text,
                                    layout: "tabs".to_string(),
                                    active: 1,
                                    panes: vec![pane],
                                    splits: Vec::new(),
                                });
                                spawned = Some((new_uid, new_tid));
                            }
                        }
                        HierarchyLevel::Pane => {
                            let pane = PaneState {
                                uid: new_uid,
                                name: text,
                                terminal: new_tid.clone(),
                                pi_session: None,
                                pi_command: None,
                            };
                            if let Some(win) = owner
                                .state
                                .workspaces
                                .get_mut(ws_idx - 1)
                                .and_then(|w| w.windows.get_mut(win_idx - 1))
                            {
                                win.panes.push(pane);
                                spawned = Some((new_uid, new_tid));
                            }
                        }
                        HierarchyLevel::Session => {}
                    }
                }
                if let Some((uid, tid)) = spawned {
                    self.spawn_terminal_process(&sid, &tid, &shell, &[], &cwd);
                    self.after_session_mutated(cid, &sid);
                    self.fire_activity(
                        ActivityEvent::PaneCreated,
                        ActivityContext {
                            session_id: Some(sid),
                            pane_uid: Some(uid),
                            terminal_id: Some(tid),
                            ..Default::default()
                        },
                    );
                }
            }
            PromptPurpose::AddDrawerTab { edge, row } => {
                let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
                    return;
                };
                let shell = default_shell_string();
                let mut spawned = None;
                if let Some(owner) = self.sessions.get_mut(&sid) {
                    let cwd = if row == DrawerRow::Global {
                        owner
                            .state
                            .containers
                            .get(edge)
                            .global_tabs
                            .active_tab()
                            .and_then(|t| owner.state.terminal_by_id(&t.terminal))
                            .map(|t| t.cwd.clone())
                            .unwrap_or_else(|| "/".to_string())
                    } else {
                        owner
                            .state
                            .active_pane()
                            .and_then(|p| owner.state.terminal_by_id(&p.terminal))
                            .map(|t| t.cwd.clone())
                            .unwrap_or_else(|| "/".to_string())
                    };
                    let tid = owner.state.alloc_terminal_id();
                    owner
                        .state
                        .terminals
                        .push(TerminalSpec::new_shell(tid.clone(), &shell, &cwd));
                    if let Some(list) = drawer_tab_list_mut(&mut owner.state, edge, row) {
                        list.tabs.push(DrawerTerminalTab {
                            name: text,
                            terminal: tid.clone(),
                        });
                        list.active = list.tabs.len();
                    }
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                    spawned = Some((tid, cwd));
                }
                if let Some((tid, cwd)) = spawned {
                    self.spawn_terminal_process(&sid, &tid, &shell, &[], &cwd);
                    self.mark_all_clients_dirty();
                }
            }
            PromptPurpose::RenameDrawerTab { edge, row } => {
                let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
                    return;
                };
                if let Some(owner) = self.sessions.get_mut(&sid) {
                    if let Some(tab) = drawer_tab_list_mut(&mut owner.state, edge, row)
                        .and_then(DrawerTabList::active_tab_mut)
                    {
                        tab.name = text;
                    }
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
                self.mark_all_clients_dirty();
            }
        }
    }

    fn handle_help_key(&mut self, cid: &str, chord: &KeyChord) {
        if let Some(c) = self.clients.get_mut(cid) {
            if c.help_filtering {
                match chord.key {
                    KeyBase::Esc => {
                        c.help_filtering = false;
                        c.help_filter.clear();
                        c.dirty = true;
                    }
                    KeyBase::Enter => {
                        c.help_filtering = false;
                        c.dirty = true;
                    }
                    KeyBase::Backspace => {
                        c.help_filter.backspace();
                        c.help_scroll = 0;
                        c.dirty = true;
                    }
                    KeyBase::Space => {
                        c.help_filter.insert_str(" ");
                        c.help_scroll = 0;
                        c.dirty = true;
                    }
                    KeyBase::Char(ch) if !chord.mods.ctrl && !chord.mods.alt => {
                        c.help_filter.insert_str(&ch.to_string());
                        c.help_scroll = 0;
                        c.dirty = true;
                    }
                    _ => {}
                }
                return;
            }

            match chord.key {
                KeyBase::Esc | KeyBase::Char('?') | KeyBase::Char('q') => {
                    if !c.help_filter.text.is_empty() && chord.key == KeyBase::Esc {
                        c.help_filter.clear();
                    } else {
                        c.presence.help_open = false;
                    }
                    c.dirty = true;
                }
                KeyBase::Char('/') => {
                    c.help_filtering = true;
                    c.dirty = true;
                }
                KeyBase::Down | KeyBase::Char('j') => {
                    c.help_scroll += 1;
                    c.dirty = true;
                }
                KeyBase::Up | KeyBase::Char('k') => {
                    c.help_scroll = c.help_scroll.saturating_sub(1);
                    c.dirty = true;
                }
                _ => {}
            }
        }
    }

    // ---------- Vimcp & Mouse Copy / Drag ----------

    fn enter_vimcp(&mut self, cid: &str, kind: VimcpKind) {
        // Ensure latest buffer is rendered before freezing!
        self.render_single_client(cid, false);
        let term_key = self.active_input_terminal_for_client(cid);

        let vimcp_buf = match kind {
            VimcpKind::View => self
                .clients
                .get(cid)
                .and_then(|c| c.prev_buffer.as_ref())
                .map(|b| ActiveVimcpBuffer::from_ratatui_buffer(b, false, VimcpKind::View)),
            VimcpKind::Block => self
                .clients
                .get(cid)
                .and_then(|c| c.prev_buffer.as_ref())
                .map(|b| ActiveVimcpBuffer::from_ratatui_buffer(b, true, VimcpKind::Block)),
            VimcpKind::Terminal => {
                let rows = self.clients.get(cid).map_or(24, |c| c.rows);
                term_key
                    .as_ref()
                    .and_then(|k| self.runtime_terminals.get_mut(k))
                    .map(|rt| ActiveVimcpBuffer::from_terminal_emulator(&mut rt.emulator, rows))
            }
        };

        let Some(vbuf) = vimcp_buf else {
            return;
        };

        if let Some(c) = self.clients.get_mut(cid) {
            c.presence.vimcp = Some(VimcpPresence {
                kind,
                cursor_x: vbuf.cursor_x,
                cursor_y: vbuf.cursor_y,
                anchor: vbuf.anchor,
                rectangular: vbuf.rectangular,
            });
            c.vimcp_buf = Some(vbuf);
            c.dirty = true;
        }

        let ev = match kind {
            VimcpKind::View => ActivityEvent::Vimcp,
            VimcpKind::Block => ActivityEvent::VimcpBlock,
            VimcpKind::Terminal => ActivityEvent::VimcpTerminal,
        };
        let sid = self.clients.get(cid).map(|c| c.presence.session.clone());
        self.fire_activity(
            ev,
            ActivityContext {
                session_id: sid,
                terminal_id: term_key.map(|(_, t)| t),
                ..Default::default()
            },
        );
        self.persist_catalog_clients();
    }

    fn handle_vimcp_key(&mut self, cid: &str, chord: &KeyChord) {
        let ctrl_alt_d = chord.mods.ctrl
            && chord.mods.alt
            && matches!(chord.key, KeyBase::Char('d'));
        let mut yanked: Option<String> = None;

        if let Some(c) = self.clients.get_mut(cid) {
            let view_h = c.rows as usize;
            let Some(ref mut vb) = c.vimcp_buf else {
                return;
            };
            let max_y = vb.lines.len().saturating_sub(1);
            let max_x = vb.cols.saturating_sub(1);

            if ctrl_alt_d {
                vb.rectangular = false;
                vb.anchor = Some((vb.cursor_x, vb.cursor_y));
                c.dirty = true;
                return;
            }

            match (&chord.key, chord.mods.shift) {
                (KeyBase::Esc, _) => {
                    // First Esc clears active selection; second Esc exits Vimcp!
                    if vb.anchor.take().is_some() {
                        c.dirty = true;
                    } else {
                        c.vimcp_buf = None;
                        c.presence.vimcp = None;
                        c.dirty = true;
                    }
                }
                (KeyBase::Left, _) | (KeyBase::Char('h'), false) => {
                    vb.cursor_x = vb.cursor_x.saturating_sub(1);
                    c.dirty = true;
                }
                (KeyBase::Right, _) | (KeyBase::Char('l'), false) => {
                    vb.cursor_x = (vb.cursor_x + 1).min(max_x);
                    c.dirty = true;
                }
                (KeyBase::Up, _) | (KeyBase::Char('k'), false) => {
                    vb.cursor_y = vb.cursor_y.saturating_sub(1);
                    if vb.cursor_y < vb.viewport_top {
                        vb.viewport_top = vb.cursor_y;
                    }
                    c.dirty = true;
                }
                (KeyBase::Down, _) | (KeyBase::Char('j'), false) => {
                    vb.cursor_y = (vb.cursor_y + 1).min(max_y);
                    if vb.cursor_y >= vb.viewport_top + view_h {
                        vb.viewport_top = vb.cursor_y + 1 - view_h;
                    }
                    c.dirty = true;
                }
                (KeyBase::PageUp, _) => {
                    let step = view_h.max(1) / 2;
                    vb.cursor_y = vb.cursor_y.saturating_sub(step);
                    vb.viewport_top = vb.viewport_top.saturating_sub(step);
                    c.dirty = true;
                }
                (KeyBase::PageDown, _) => {
                    let step = view_h.max(1) / 2;
                    vb.cursor_y = (vb.cursor_y + step).min(max_y);
                    if vb.cursor_y >= vb.viewport_top + view_h {
                        vb.viewport_top = vb.cursor_y + 1 - view_h;
                    }
                    c.dirty = true;
                }
                (KeyBase::Char('0'), false) | (KeyBase::Home, _) => {
                    vb.cursor_x = 0;
                    c.dirty = true;
                }
                (KeyBase::Char('$'), _) | (KeyBase::End, _) => {
                    vb.cursor_x = max_x;
                    c.dirty = true;
                }
                (KeyBase::Char('v'), false) => {
                    vb.rectangular = false;
                    vb.anchor = Some((vb.cursor_x, vb.cursor_y));
                    c.dirty = true;
                }
                (KeyBase::Char('v'), true) => {
                    vb.rectangular = true;
                    vb.anchor = Some((vb.cursor_x, vb.cursor_y));
                    c.dirty = true;
                }
                (KeyBase::Char('y'), false) => {
                    yanked = Some(vb.extract_selected_text());
                    c.vimcp_buf = None;
                    c.presence.vimcp = None;
                    c.dirty = true;
                }
                _ => {}
            }

            if let (Some(ref vb), Some(ref mut vp)) = (&c.vimcp_buf, &mut c.presence.vimcp) {
                vp.cursor_x = vb.cursor_x;
                vp.cursor_y = vb.cursor_y;
                vp.anchor = vb.anchor;
                vp.rectangular = vb.rectangular;
            }
        }

        if let Some(text) = yanked {
            let chars = text.chars().count();
            self.send_osc52_copy_to_client(cid, &text);
            self.set_client_notice(cid, format!("copied {chars} char(s)"));
            self.persist_catalog_clients();
        }
    }

    fn handle_client_mouse(&mut self, cid: &str, mev: WireMouseEvent) {
        let eff = self.effective_decoration_for_client(cid);
        let (sid, hit_map, screen_cols, screen_rows) = {
            let Some(c) = self.clients.get(cid) else {
                return;
            };
            (
                c.presence.session.clone(),
                c.last_hit_map.clone(),
                c.cols,
                c.rows,
            )
        };

        match mev.kind {
            WireMouseKind::ScrollUp | WireMouseKind::ScrollDown => {
                let up = mev.kind == WireMouseKind::ScrollUp;
                self.scroll_viewer_terminal(cid, 3, up);
            }
            WireMouseKind::Down(WireMouseButton::Left) => {
                // 1. Clickable 8-second toast!
                if let Some((trect, ref t_sid, t_uid)) = hit_map.toast_rect {
                    if rect_contains(trect, mev.col, mev.row) {
                        if let Some(c) = self.clients.get_mut(cid) {
                            c.toast = None;
                            c.dirty = true;
                        }
                        if let Some(uid) = t_uid {
                            self.jump_client_to_pane(cid, t_sid, uid, None, false);
                        } else {
                            self.switch_client_to_session(cid, t_sid, None);
                        }
                        return;
                    }
                }

                // 2. Drawer inner-border resize or raise-to-front click!
                for dh in hit_map.drawers.iter().rev() {
                    if rect_contains(dh.resize_border_rect, mev.col, mev.row) {
                        if let Some(c) = self.clients.get_mut(cid) {
                            c.presence.raise_drawer(dh.edge);
                            c.border_drag = Some(ActiveMouseDragKind::DrawerBorder {
                                session_id: sid.clone(),
                                edge: dh.edge,
                            });
                            c.dirty = true;
                        }
                        return;
                    }
                    if rect_contains(dh.rect, mev.col, mev.row) {
                        if let Some(c) = self.clients.get_mut(cid) {
                            c.presence.raise_drawer(dh.edge);
                            c.dirty = true;
                        }
                        if let Some(owner) = self.sessions.get_mut(&sid) {
                            let cfg = owner.state.containers.get_mut(dh.edge);
                            if rect_contains(dh.global_rect, mev.col, mev.row) {
                                cfg.focused_row = DrawerRow::Global;
                            } else if rect_contains(dh.local_rect, mev.col, mev.row) {
                                cfg.focused_row = DrawerRow::Local;
                            } else {
                                cfg.focused_row = DrawerRow::Content;
                            }
                            let _ = owner
                                .tracker
                                .write_validated(&format_session_kdl(&owner.state));
                        }
                        return;
                    }
                }

                // 3. Split border drag resize!
                for div in &hit_map.split_dividers {
                    if rect_contains(div.divider_rect, mev.col, mev.row) {
                        if let Some(c) = self.clients.get_mut(cid) {
                            c.border_drag = Some(ActiveMouseDragKind::SplitBorder {
                                session_id: sid.clone(),
                                window_idx_0: div.window_idx_0,
                                split_idx: div.split_idx,
                                path: div.path.clone(),
                                axis: div.axis,
                                container_rect: div.container_rect,
                            });
                        }
                        return;
                    }
                }

                // 4. Pane `[pi:…suffix]` badge click OR pane focus + `mouse selection` drag-freeze!
                for ph in &hit_map.panes {
                    if let Some((brect, ref uuid)) = ph.pi_badge_rect {
                        if rect_contains(brect, mev.col, mev.row) {
                            self.send_osc52_copy_to_client(cid, uuid);
                            self.set_client_notice(cid, format!("copied Pi session: {uuid}"));
                            return;
                        }
                    }
                    if rect_contains(ph.outer_rect, mev.col, mev.row) {
                        if let Some(owner) = self.sessions.get_mut(&sid) {
                            if owner.state.focus_pane_uid(ph.pane_uid) {
                                let _ = owner
                                    .tracker
                                    .write_validated(&format_session_kdl(&owner.state));
                            }
                        }
                        self.update_client_visit(cid);
                        self.mark_all_clients_dirty();

                        if eff.mouse == MousePolicy::Selection
                            && rect_contains(ph.inner_rect, mev.col, mev.row)
                        {
                            let key = (sid.clone(), ph.terminal_id.clone());
                            let frozen = self
                                .runtime_terminals
                                .get_mut(&key)
                                .map(|rt| {
                                    ActiveVimcpBuffer::from_terminal_emulator(
                                        &mut rt.emulator,
                                        ph.inner_rect.height,
                                    )
                                    .lines
                                })
                                .unwrap_or_default();
                            if let Some(c) = self.clients.get_mut(cid) {
                                let scroll = c.scroll_offsets.get(&key).copied().unwrap_or(0);
                                let rel = (mev.col - ph.inner_rect.x, mev.row - ph.inner_rect.y);
                                c.mouse_selection = Some(MouseDragSelection {
                                    terminal_key: key,
                                    pane_rect: ph.inner_rect,
                                    start: rel,
                                    current: rel,
                                    frozen_lines: frozen,
                                    scroll_offset: scroll,
                                });
                                c.dirty = true;
                            }
                        }
                        return;
                    }
                }
            }
            WireMouseKind::Drag(WireMouseButton::Left) => {
                let bdrag = self.clients.get(cid).and_then(|c| c.border_drag.clone());
                if let Some(kind) = bdrag {
                    match kind {
                        ActiveMouseDragKind::SplitBorder {
                            session_id,
                            window_idx_0,
                            split_idx,
                            path,
                            axis,
                            container_rect,
                        } => {
                            let new_share = match axis {
                                SplitAxis::Vertical => {
                                    let rel = mev.col.saturating_sub(container_rect.x);
                                    ((u32::from(rel) * 1000)
                                        / u32::from(container_rect.width.max(1)))
                                    .clamp(1, 999) as u16
                                }
                                SplitAxis::Horizontal => {
                                    let rel = mev.row.saturating_sub(container_rect.y);
                                    ((u32::from(rel) * 1000)
                                        / u32::from(container_rect.height.max(1)))
                                    .clamp(1, 999) as u16
                                }
                            };
                            if let Some(owner) = self.sessions.get_mut(&session_id) {
                                if let Some(split) = owner
                                    .state
                                    .active_workspace_mut()
                                    .and_then(|ws| ws.windows.get_mut(window_idx_0))
                                    .and_then(|win| win.splits.get_mut(split_idx))
                                {
                                    if split.set_share_at_path(&path, new_share) {
                                        let _ = owner.tracker.write_validated(
                                            &format_session_kdl(&owner.state),
                                        );
                                    }
                                }
                            }
                            self.resize_active_terminals_for_viewer(cid);
                            self.mark_all_clients_dirty();
                        }
                        ActiveMouseDragKind::DrawerBorder { session_id, edge } => {
                            let pct = match edge {
                                Edge::Top => {
                                    ((u32::from(mev.row + 1) * 100)
                                        / u32::from(screen_rows.max(1)))
                                    .clamp(1, 100) as u16
                                }
                                Edge::Bottom => {
                                    ((u32::from(screen_rows.saturating_sub(mev.row)) * 100)
                                        / u32::from(screen_rows.max(1)))
                                    .clamp(1, 100) as u16
                                }
                                Edge::Left => {
                                    ((u32::from(mev.col + 1) * 100)
                                        / u32::from(screen_cols.max(1)))
                                    .clamp(1, 100) as u16
                                }
                                Edge::Right => {
                                    ((u32::from(screen_cols.saturating_sub(mev.col)) * 100)
                                        / u32::from(screen_cols.max(1)))
                                    .clamp(1, 100) as u16
                                }
                            };
                            if let Some(owner) = self.sessions.get_mut(&session_id) {
                                owner.state.containers.get_mut(edge).size = pct;
                                let _ = owner
                                    .tracker
                                    .write_validated(&format_session_kdl(&owner.state));
                            }
                            self.mark_all_clients_dirty();
                        }
                    }
                    return;
                }

                // Update `mouse selection` drag + top/bottom edge auto-scroll!
                if let Some(c) = self.clients.get_mut(cid) {
                    if let Some(ref mut sel) = c.mouse_selection {
                        let rx = mev
                            .col
                            .saturating_sub(sel.pane_rect.x)
                            .min(sel.pane_rect.width.saturating_sub(1));
                        let ry = mev
                            .row
                            .saturating_sub(sel.pane_rect.y)
                            .min(sel.pane_rect.height.saturating_sub(1));
                        sel.current = (rx, ry);
                        let max_sb = sel
                            .frozen_lines
                            .len()
                            .saturating_sub(sel.pane_rect.height as usize);
                        if mev.row <= sel.pane_rect.y && sel.scroll_offset < max_sb {
                            sel.scroll_offset += 1;
                            c.scroll_offsets
                                .insert(sel.terminal_key.clone(), sel.scroll_offset);
                        } else if mev.row + 1 >= sel.pane_rect.y + sel.pane_rect.height
                            && sel.scroll_offset > 0
                        {
                            sel.scroll_offset -= 1;
                            c.scroll_offsets
                                .insert(sel.terminal_key.clone(), sel.scroll_offset);
                        }
                        c.dirty = true;
                    }
                }
            }
            WireMouseKind::Up(WireMouseButton::Left) => {
                let mut copied_text = None;
                if let Some(c) = self.clients.get_mut(cid) {
                    c.border_drag = None;
                    if let Some(sel) = c.mouse_selection.take() {
                        c.dirty = true;
                        if sel.start != sel.current {
                            copied_text = Some(extract_drag_selection_text(&sel));
                        }
                    }
                }
                if let Some(txt) = copied_text {
                    if !txt.is_empty() {
                        self.send_osc52_copy_to_client(cid, &txt);
                    }
                }
            }
            _ => {}
        }
    }

    fn scroll_viewer_terminal(&mut self, cid: &str, delta: usize, up: bool) {
        let Some(key) = self.active_input_terminal_for_client(cid) else {
            return;
        };
        let max_sb = self
            .runtime_terminals
            .get_mut(&key)
            .map(|rt| rt.emulator.available_scrollback())
            .unwrap_or(0);
        if let Some(c) = self.clients.get_mut(cid) {
            let cur = c.scroll_offsets.get(&key).copied().unwrap_or(0);
            let next = if up {
                (cur + delta).min(max_sb)
            } else {
                cur.saturating_sub(delta)
            };
            if next == 0 {
                c.scroll_offsets.remove(&key);
            } else {
                c.scroll_offsets.insert(key, next);
            }
            c.dirty = true;
        }
    }

    // ---------- Private Fullscreen Config Editor (`Ctrl+Alt+,`) ----------

    fn launch_private_config_editor(&mut self, cid: &str) {
        let eff = self.effective_decoration_for_client(cid);
        let edits_dir = self.paths.edits_dir();
        let _ = fs::create_dir_all(&edits_dir);
        let draft_path = edits_dir.join(format!("draft-client-{cid}.kdl"));

        if !draft_path.exists() {
            let initial = if self.paths.global_decoration.exists() {
                fs::read_to_string(&self.paths.global_decoration)
                    .unwrap_or_else(|_| starter_decoration_kdl())
            } else {
                starter_decoration_kdl()
            };
            let _ = atomic_write_0600(&draft_path, initial.as_bytes());
        }

        let (cols, rows) = self.clients.get(cid).map_or((80, 24), |c| (c.cols, c.rows));
        let (cmd, args) = if eff.editor.shell {
            let sh = default_shell_string();
            let mut full = eff.editor.program.clone();
            for a in &eff.editor.args {
                full.push(' ');
                full.push_str(&shell_single_quote(a));
            }
            full.push(' ');
            full.push_str(&shell_single_quote(&draft_path.to_string_lossy()));
            (sh, vec!["-c".to_string(), full])
        } else {
            let mut a = eff.editor.args.clone();
            a.push(draft_path.to_string_lossy().into_owned());
            (eff.editor.program.clone(), a)
        };

        let (tx, rx) = mpsc::channel();
        let cwd = self
            .paths
            .config_dir
            .to_string_lossy()
            .into_owned();
        let _ = fs::create_dir_all(&self.paths.config_dir);

        match LivePtyProcess::spawn(
            "config-editor",
            cid,
            &cmd,
            &args,
            &cwd,
            rows,
            cols,
            &self.paths,
            &[],
            tx,
        ) {
            Ok(pty) => {
                if let Some(c) = self.clients.get_mut(cid) {
                    c.config_editor = Some(PrivateConfigEditor {
                        draft_path,
                        emu: TerminalEmulator::new(rows, cols),
                        pty,
                        rx,
                    });
                    c.dirty = true;
                }
            }
            Err(err) => {
                self.set_client_notice(cid, format!("failed opening editor: {err}"));
            }
        }
    }

    fn poll_private_config_editors(&mut self, round_work: &mut bool) {
        let cids: Vec<String> = self.clients.keys().cloned().collect();
        for cid in cids {
            let mut finished_draft: Option<PathBuf> = None;
            if let Some(c) = self.clients.get_mut(&cid) {
                if let Some(ref mut ed) = c.config_editor {
                    let mut got = false;
                    while let Ok(msg) = ed.rx.try_recv() {
                        got = true;
                        match msg {
                            PtyOutputMsg::Bytes { data, .. } => {
                                let _ = ed.emu.process_bytes(&data);
                            }
                            PtyOutputMsg::Eof { .. } => {
                                finished_draft = Some(ed.draft_path.clone());
                            }
                        }
                    }
                    if finished_draft.is_none() && ed.pty.try_wait_exited() {
                        finished_draft = Some(ed.draft_path.clone());
                    }
                    if got {
                        *round_work = true;
                        c.dirty = true;
                    }
                }
                if finished_draft.is_some() {
                    c.config_editor = None;
                    c.dirty = true;
                }
            }

            if let Some(draft_path) = finished_draft {
                *round_work = true;
                self.finalize_config_editor_draft(&cid, &draft_path);
            }
        }
    }

    fn finalize_config_editor_draft(&mut self, cid: &str, draft_path: &PathBuf) {
        let Ok(draft_text) = fs::read_to_string(draft_path) else {
            return;
        };
        let validation = parse_decoration_layer(
            &draft_text,
            DecorationLayerKind::Global,
            &self.paths.global_decoration,
        )
        .and_then(|layer| {
            let mut eff = EffectiveDecoration::default();
            eff.apply_layer(&layer)?;
            let _ = LuaPluginEngine::load(&eff)?;
            Ok(layer)
        });

        match validation {
            Ok(_) => {
                if let Err(e) = atomic_write_0600(&self.paths.global_decoration, draft_text.as_bytes())
                {
                    self.set_client_notice(cid, format!("failed writing decoration.kdl: {e}"));
                    return;
                }
                match self.reload_decorations(None) {
                    Ok(_) => {
                        let _ = fs::remove_file(draft_path);
                        self.set_client_notice(cid, "saved and reloaded decoration.kdl".to_string());
                    }
                    Err(err) => {
                        self.set_client_notice(cid, format!("draft rejected (kept in .edits/): {err}"));
                    }
                }
            }
            Err(err) => {
                // Rejected drafts stay in `<config>/.edits/` without affecting the running snapshot!
                self.set_client_notice(
                    cid,
                    format!("draft rejected (saved in .edits/): {err}"),
                );
            }
        }
    }

    // ---------- Lua 5.4 Plugin Execution & `update` Hooks ----------

    fn try_invoke_lua_key(
        &mut self,
        cid: &str,
        navigate_mode: bool,
        kev: &WireKeyEvent,
        eff: &EffectiveDecoration,
    ) -> bool {
        if eff.plugins.is_empty() {
            return false;
        }
        let Ok(engine) = LuaPluginEngine::load(eff) else {
            return false;
        };
        let matched_chord = kev.candidate_chords().into_iter().flatten().find(|ch| {
            if navigate_mode {
                engine.has_navigate_key(ch)
            } else {
                engine.has_view_key(ch)
            }
        });
        let Some(chord) = matched_chord.cloned() else {
            return false;
        };

        let all = self.ordered_sessions_snapshot();
        let active_s_idx = self
            .clients
            .get(cid)
            .and_then(|c| {
                self.catalog
                    .sessions
                    .iter()
                    .position(|s| s == &c.presence.session)
            })
            .map_or(1, |i| i + 1);
        let state_proj = LuaStateProj {
            active_session: Some(active_s_idx),
            sessions: all.iter().map(project_session).collect(),
        };
        let client_proj = {
            let c = &self.clients[cid];
            let cur = &c.presence.current_nav_tab().cursor;
            LuaClientProj {
                id: c.presence.id.clone(),
                session: c.presence.session.clone(),
                mode: if c.mode == ClientMode::Insert {
                    "insert".to_string()
                } else {
                    "normal".to_string()
                },
                navigation: navigate_mode,
                location: LuaLocationProj {
                    session: cur.session,
                    workspace: cur.workspace,
                    window: cur.window,
                    pane: cur.pane,
                },
            }
        };

        match engine.invoke_key(navigate_mode, &chord, &state_proj, &client_proj) {
            Ok(Some(outcome)) => {
                if let Some(updated) = outcome.updated_state {
                    self.reconcile_lua_state_projection(cid, updated, outcome.entered_session_idx);
                }
                if let Some(notice) = outcome.notice {
                    self.set_client_notice(cid, notice);
                }
                true
            }
            Ok(None) => false,
            Err(err) => {
                self.set_client_notice(cid, err);
                true
            }
        }
    }

    fn reconcile_lua_state_projection(
        &mut self,
        cid: &str,
        proj: LuaStateProj,
        entered_idx: Option<usize>,
    ) {
        let mut to_spawn = Vec::new();
        for sp in &proj.sessions {
            if let Some(owner) = self.sessions.get_mut(&sp.id) {
                let candidate = apply_session_projection(&owner.state, sp);
                if candidate.validate().is_ok() {
                    for t in &candidate.terminals {
                        let key = (candidate.id.clone(), t.id.clone());
                        if t.status == TerminalStatus::Running
                            && self
                                .runtime_terminals
                                .get(&key)
                                .is_none_or(|rt| rt.process.is_none())
                        {
                            to_spawn.push((
                                candidate.id.clone(),
                                t.id.clone(),
                                t.command.clone(),
                                t.args.clone(),
                                t.cwd.clone(),
                            ));
                        } else if t.status == TerminalStatus::Stopped {
                            if let Some(rt) = self.runtime_terminals.get_mut(&key) {
                                rt.process = None;
                            }
                        }
                    }
                    owner.state = candidate;
                }
            }
        }
        for (sid, tid, cmd, args, cwd) in to_spawn {
            self.spawn_terminal_process(&sid, &tid, &cmd, &args, &cwd);
        }
        if let Some(s_1) = entered_idx.or(proj.active_session) {
            if let Some(sid) = proj.sessions.get(s_1.saturating_sub(1)).map(|s| s.id.clone()) {
                self.switch_client_to_session(cid, &sid, None);
            }
        }
        let sids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sids {
            self.after_session_mutated(cid, &sid);
        }
    }

    fn after_session_mutated(&mut self, initiating_cid: &str, sid: &str) {
        // Run automatic post-mutation `update(state, session_id)` hooks for global & session plugins ONLY (never profile)!
        let mut hook_eff = EffectiveDecoration::default();
        let _ = hook_eff.apply_layer(&self.global_layer);
        if let Some(sl) = self
            .sessions
            .get(sid)
            .and_then(|o| o.session_decoration.as_ref())
        {
            let _ = hook_eff.apply_layer(sl);
        }

        let mut hook_notice = None;
        let mut to_spawn = Vec::new();
        if !hook_eff.plugins.is_empty() {
            if let Ok(engine) = LuaPluginEngine::load(&hook_eff) {
                if let Some(owner) = self.sessions.get_mut(sid) {
                    if let Ok((updated, notice)) = engine.run_update_hooks(owner.state.clone()) {
                        for t in &updated.terminals {
                            let key = (updated.id.clone(), t.id.clone());
                            if t.status == TerminalStatus::Running
                                && self
                                    .runtime_terminals
                                    .get(&key)
                                    .is_none_or(|rt| rt.process.is_none())
                            {
                                to_spawn.push((
                                    updated.id.clone(),
                                    t.id.clone(),
                                    t.command.clone(),
                                    t.args.clone(),
                                    t.cwd.clone(),
                                ));
                            }
                        }
                        owner.state = updated;
                        hook_notice = notice;
                    }
                }
            }
        }

        for (s, tid, cmd, args, cwd) in to_spawn {
            self.spawn_terminal_process(&s, &tid, &cmd, &args, &cwd);
        }

        if let Some(owner) = self.sessions.get_mut(sid) {
            let formatted = format_session_kdl(&owner.state);
            let _ = owner.tracker.write_validated(&formatted);
        }
        if let Some(msg) = hook_notice {
            self.set_client_notice(initiating_cid, msg);
        }
        self.refresh_git_watched_paths();
        self.mark_all_clients_dirty();
    }

    // ---------- PTY Output, Side Effects, Activities, and Periodic 250ms Tick ----------

    fn spawn_terminal_process(
        &mut self,
        session_id: &str,
        terminal_id: &str,
        command: &str,
        args: &[String],
        cwd: &str,
    ) {
        let key = (session_id.to_string(), terminal_id.to_string());
        let (rows, cols) = self
            .runtime_terminals
            .get(&key)
            .map_or((24, 80), |rt| rt.emulator.size());
        let rt = self
            .runtime_terminals
            .entry(key)
            .or_insert_with(|| RuntimeTerminal::new(rows, cols));

        match LivePtyProcess::spawn(
            session_id,
            terminal_id,
            command,
            args,
            cwd,
            rows,
            cols,
            &self.paths,
            &[],
            self.pty_tx.clone(),
        ) {
            Ok(proc) => {
                let pid = proc.pid;
                rt.process = Some(proc);
                if let Some(owner) = self.sessions.get_mut(session_id) {
                    if let Some(t) = owner.state.terminal_by_id_mut(terminal_id) {
                        t.pid = pid;
                        t.status = TerminalStatus::Running;
                    }
                }
            }
            Err(_) => {
                rt.process = None;
                if let Some(owner) = self.sessions.get_mut(session_id) {
                    if let Some(t) = owner.state.terminal_by_id_mut(terminal_id) {
                        t.pid = None;
                        t.status = TerminalStatus::Exited;
                    }
                }
            }
        }
    }

    fn handle_pty_output(&mut self, msg: PtyOutputMsg) {
        match msg {
            PtyOutputMsg::Bytes {
                session_id,
                terminal_id,
                data,
            } => {
                let key = (session_id.clone(), terminal_id.clone());
                let (effects, last_typer) = {
                    let Some(rt) = self.runtime_terminals.get_mut(&key) else {
                        return;
                    };
                    (
                        rt.emulator.process_bytes(&data),
                        rt.last_typing_client.clone(),
                    )
                };

                for effect in effects {
                    self.apply_vt_side_effect(&session_id, &terminal_id, last_typer.as_deref(), effect);
                }

                for c in self.clients.values_mut() {
                    c.dirty = true;
                }
            }
            PtyOutputMsg::Eof {
                session_id,
                terminal_id,
            } => {
                self.mark_terminal_exited(&session_id, &terminal_id);
            }
        }
    }

    fn apply_vt_side_effect(
        &mut self,
        session_id: &str,
        terminal_id: &str,
        last_typer: Option<&str>,
        effect: VtSideEffect,
    ) {
        match effect {
            VtSideEffect::ReplyToPty(bytes) => {
                if let Some(rt) = self
                    .runtime_terminals
                    .get_mut(&(session_id.to_string(), terminal_id.to_string()))
                {
                    if let Some(ref mut proc) = rt.process {
                        let _ = proc.write_all(&bytes);
                    }
                }
            }
            VtSideEffect::TitleChanged(new_title) => {
                if let Some(owner) = self.sessions.get_mut(session_id) {
                    if let Some(t) = owner.state.terminal_by_id_mut(terminal_id) {
                        if t.title != new_title {
                            t.title = new_title;
                            let _ = owner
                                .tracker
                                .write_validated(&format_session_kdl(&owner.state));
                        }
                    }
                }
            }
            VtSideEffect::CwdChanged(new_cwd) => {
                let mut changed = false;
                if let Some(owner) = self.sessions.get_mut(session_id) {
                    if let Some(t) = owner.state.terminal_by_id_mut(terminal_id) {
                        if t.cwd != new_cwd {
                            t.cwd = new_cwd;
                            changed = true;
                            let _ = owner
                                .tracker
                                .write_validated(&format_session_kdl(&owner.state));
                        }
                    }
                }
                if changed {
                    self.refresh_git_watched_paths();
                }
            }
            VtSideEffect::Osc52Write {
                selection,
                base64_data,
            } => {
                let seq = format!("\x1b]52;{selection};{base64_data}\x07");
                self.forward_sequence_to_viewers(session_id, terminal_id, last_typer, &seq);
            }
            VtSideEffect::DesktopNotice {
                title,
                body,
                raw_osc,
            } => {
                self.forward_sequence_to_viewers(session_id, terminal_id, last_typer, &raw_osc);
                let pane_uid = self.first_pane_for_terminal(session_id, terminal_id);
                self.fire_activity(
                    ActivityEvent::Notice,
                    ActivityContext {
                        session_id: Some(session_id.to_string()),
                        pane_uid,
                        terminal_id: Some(terminal_id.to_string()),
                        notice_title: Some(title),
                        notice_answer: Some(body),
                        ..Default::default()
                    },
                );
            }
            VtSideEffect::ProgressChanged(_, raw_osc) => {
                self.forward_sequence_to_viewers(session_id, terminal_id, last_typer, &raw_osc);
            }
            VtSideEffect::Bell => {
                // Clear unread_bell immediately if a viewer is actively focused on this terminal!
                let actively_viewed = self.clients.values().any(|c| {
                    c.presence.session == session_id
                        && self
                            .sessions
                            .get(session_id)
                            .and_then(|o| o.state.active_pane())
                            .is_some_and(|p| p.terminal == terminal_id)
                });
                if actively_viewed {
                    if let Some(rt) = self
                        .runtime_terminals
                        .get_mut(&(session_id.to_string(), terminal_id.to_string()))
                    {
                        rt.emulator.unread_bell = false;
                    }
                }
                self.forward_sequence_to_viewers(session_id, terminal_id, last_typer, "\x07");
            }
            VtSideEffect::PaletteQuery(qkind) => {
                let viewer = last_typer
                    .and_then(|id| self.clients.get(id))
                    .or_else(|| {
                        self.clients
                            .values()
                            .find(|c| c.presence.session == session_id)
                    });
                let (fg, bg, indexed) = viewer
                    .map(|c| (c.fg_rgb, c.bg_rgb, c.indexed_palette.clone()))
                    .unwrap_or(((220, 220, 220), (18, 18, 22), BTreeMap::new()));
                let reply = match qkind {
                    PaletteQueryKind::Foreground => {
                        format!(
                            "\x1b]10;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x07",
                            fg.0, fg.0, fg.1, fg.1, fg.2, fg.2
                        )
                    }
                    PaletteQueryKind::Background => {
                        format!(
                            "\x1b]11;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x07",
                            bg.0, bg.0, bg.1, bg.1, bg.2, bg.2
                        )
                    }
                    PaletteQueryKind::IndexedColor(idx) => {
                        let (r, g, b) = indexed.get(&idx).copied().unwrap_or(fg);
                        format!(
                            "\x1b]4;{idx};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x07"
                        )
                    }
                };
                if let Some(rt) = self
                    .runtime_terminals
                    .get_mut(&(session_id.to_string(), terminal_id.to_string()))
                {
                    if let Some(ref mut proc) = rt.process {
                        let _ = proc.write_all(reply.as_bytes());
                    }
                }
            }
            VtSideEffect::ColorSchemeQuery => {
                let dark = last_typer
                    .and_then(|id| self.clients.get(id))
                    .or_else(|| {
                        self.clients
                            .values()
                            .find(|c| c.presence.session == session_id)
                    })
                    .is_none_or(|c| c.dark_mode);
                let code = if dark { 1 } else { 2 };
                let reply = format!("\x1b[?997;{code}n");
                if let Some(rt) = self
                    .runtime_terminals
                    .get_mut(&(session_id.to_string(), terminal_id.to_string()))
                {
                    if let Some(ref mut proc) = rt.process {
                        let _ = proc.write_all(reply.as_bytes());
                    }
                }
            }
            VtSideEffect::HistoryCleared => {
                let key = (session_id.to_string(), terminal_id.to_string());
                for c in self.clients.values_mut() {
                    c.scroll_offsets.remove(&key);
                    c.dirty = true;
                }
            }
            VtSideEffect::AgentEvent { provider, json } => {
                if let Ok(payload) = serde_json::from_str::<AgentOscPayload>(&json) {
                    let pane_uid = self.first_pane_for_terminal(session_id, terminal_id);
                    let pi_cmd = payload.command.unwrap_or(provider);
                    self.fire_activity(
                        ActivityEvent::PiSession,
                        ActivityContext {
                            session_id: Some(session_id.to_string()),
                            pane_uid,
                            terminal_id: Some(terminal_id.to_string()),
                            pi_command: Some(pi_cmd),
                            pi_session_id: payload.session_id,
                            pi_session_file: payload.session_file,
                            settled: payload.event == "settled",
                            aborted: payload.aborted,
                            notice_prompt: payload.prompt,
                            notice_answer: payload.answer,
                            ..Default::default()
                        },
                    );
                }
            }
        }
    }

    fn forward_sequence_to_viewers(
        &mut self,
        session_id: &str,
        _terminal_id: &str,
        last_typer: Option<&str>,
        seq: &str,
    ) {
        if let Some(cid) = last_typer {
            if let Some(c) = self.clients.get_mut(cid) {
                let _ = c.conn.enqueue(&Response::OuterPassthrough {
                    sequence: seq.to_string(),
                });
                return;
            }
        }
        for c in self.clients.values_mut() {
            if c.presence.session == session_id {
                let _ = c.conn.enqueue(&Response::OuterPassthrough {
                    sequence: seq.to_string(),
                });
            }
        }
    }

    fn first_pane_for_terminal(&self, session_id: &str, terminal_id: &str) -> Option<u64> {
        let owner = self.sessions.get(session_id)?;
        if let Some(ap) = owner.state.active_pane() {
            if ap.terminal == terminal_id {
                return Some(ap.uid);
            }
        }
        owner
            .state
            .workspaces
            .iter()
            .flat_map(|w| &w.windows)
            .flat_map(|w| &w.panes)
            .find(|p| p.terminal == terminal_id)
            .map(|p| p.uid)
    }

    fn fire_activity(&mut self, event: ActivityEvent, ctx: ActivityContext) {
        let effects =
            dispatch_catalog_activities(&self.catalog.activities, &self.paths, event, &ctx);

        if let Some(uid) = effects.show_welcome_on_pane {
            self.welcome_panes.insert(uid);
        }
        if effects.refresh_git_status {
            if self.git_worker.is_none() && self.catalog.activities.has_git_status_enabled() {
                self.git_worker = Some(GitStatusWorker::spawn());
            }
            self.refresh_git_watched_paths();
        }
        if let (Some((pi_cmd, pi_sid)), Some(ref sid)) =
            (effects.record_pi_session, &ctx.session_id)
        {
            if let Some(owner) = self.sessions.get_mut(sid) {
                let mut changed = false;
                for ws in &mut owner.state.workspaces {
                    for win in &mut ws.windows {
                        for p in &mut win.panes {
                            if Some(p.uid) == ctx.pane_uid
                                || ctx
                                    .terminal_id
                                    .as_deref()
                                    .is_some_and(|tid| p.terminal == tid)
                            {
                                p.pi_command = Some(pi_cmd.clone());
                                p.pi_session = Some(pi_sid.clone());
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }
            }
            self.mark_all_clients_dirty();
        }
        if let Some(notif) = effects.broadcast_notification {
            let expires_at = Instant::now() + TOAST_DURATION;
            for c in self.clients.values_mut() {
                c.notifications.insert(0, notif.clone());
                if c.notifications.len() > MAX_NOTIFICATIONS_PER_CLIENT {
                    c.notifications.truncate(MAX_NOTIFICATIONS_PER_CLIENT);
                }
                c.toast = Some(ActiveToast {
                    entry: notif.clone(),
                    expires_at,
                });
                c.dirty = true;
            }
        }
    }

    fn mark_terminal_exited(&mut self, session_id: &str, terminal_id: &str) {
        let mut was_running = false;
        let mut active_pane_matches = false;
        if let Some(owner) = self.sessions.get_mut(session_id) {
            if let Some(t) = owner.state.terminal_by_id_mut(terminal_id) {
                if t.status == TerminalStatus::Running {
                    t.status = TerminalStatus::Exited;
                    t.pid = None;
                    was_running = true;
                }
            }
            active_pane_matches = owner
                .state
                .active_pane()
                .is_some_and(|p| p.terminal == terminal_id);
            if was_running {
                let _ = owner
                    .tracker
                    .write_validated(&format_session_kdl(&owner.state));
            }
        }
        if let Some(rt) = self
            .runtime_terminals
            .get_mut(&(session_id.to_string(), terminal_id.to_string()))
        {
            rt.process = None;
        }

        // Process exit on a viewer's active pane opens navigation automatically!
        if was_running && active_pane_matches {
            let affected_cids: Vec<String> = self
                .clients
                .iter()
                .filter(|(_, c)| c.presence.session == session_id)
                .map(|(cid, _)| cid.clone())
                .collect();
            for cid in affected_cids {
                self.open_or_raise_navigation(&cid);
            }
        }
        self.mark_all_clients_dirty();
    }

    fn on_periodic_tick(&mut self, elapsed_ms: u64) {
        let now = Instant::now();

        // 1. Flush DEC 2026 synchronized output timeouts (`200 ms`) & reap exited processes & poll live OS `cwd`/`program`
        let mut exited_list = Vec::new();
        let mut cwd_changed = false;
        let sids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sids {
            let mut session_dirty_disk = false;
            if let Some(owner) = self.sessions.get_mut(&sid) {
                for term in &mut owner.state.terminals {
                    let key = (sid.clone(), term.id.clone());
                    if let Some(rt) = self.runtime_terminals.get_mut(&key) {
                        if rt.emulator.check_sync_timeout() {
                            for c in self.clients.values_mut() {
                                c.dirty = true;
                            }
                        }
                        if let Some(ref mut proc) = rt.process {
                            if proc.try_wait_exited() {
                                exited_list.push((sid.clone(), term.id.clone()));
                            } else if let Some(pid) = proc.pid {
                                if let Some(live_cwd) = inspect_process_cwd(pid) {
                                    if !live_cwd.is_empty() && term.cwd != live_cwd {
                                        term.cwd = live_cwd;
                                        session_dirty_disk = true;
                                        cwd_changed = true;
                                    }
                                }
                                if let Some(live_prog) = inspect_process_name(pid) {
                                    if term.program != live_prog {
                                        term.program = live_prog;
                                        session_dirty_disk = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if session_dirty_disk {
                    let _ = owner
                        .tracker
                        .write_validated(&format_session_kdl(&owner.state));
                }

                // Live watch `<session>/decoration.kdl`!
                let sdec_path = self.paths.session_decoration_path(&sid);
                let disk_raw = fs::read(&sdec_path).ok();
                if disk_raw != owner.session_decoration_raw {
                    owner.session_decoration_raw = disk_raw.clone();
                    if let Some(bytes) = disk_raw {
                        if let Ok(txt) = std::str::from_utf8(&bytes) {
                            match parse_decoration_layer(
                                txt,
                                DecorationLayerKind::Session,
                                &sdec_path,
                            ) {
                                Ok(parsed) => {
                                    owner.session_decoration = Some(parsed);
                                }
                                Err(err) => {
                                    for c in self.clients.values_mut() {
                                        if c.presence.session == sid {
                                            c.presence.message =
                                                Some(format!("session decoration error: {err}"));
                                            c.dirty = true;
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        owner.session_decoration = None;
                    }
                    let sdec_clone = owner.session_decoration.clone();
                    self.sync_bin_for_session(&sid, sdec_clone.as_ref());
                    self.mark_all_clients_dirty();
                }
            }
        }

        for (sid, tid) in exited_list {
            self.mark_terminal_exited(&sid, &tid);
        }
        if cwd_changed {
            self.refresh_git_watched_paths();
            self.mark_all_clients_dirty();
        }

        // 2. Poll external KDL edits on sessions & catalog
        let _ = self.check_catalog_external_before_mutation();
        let sids2: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sids2 {
            let _ = self.check_session_external_before_mutation(&sid);
        }

        // 3. Per-client dwell time (`long-visited`), `hold-escape-ms` timer, and 8s toast expiration!
        let mut open_nav_cids = Vec::new();
        let cids: Vec<String> = self.clients.keys().cloned().collect();
        for cid in cids {
            let hold_ms = self.effective_decoration_for_client(&cid).gestures.hold_escape_ms;
            if let Some(c) = self.clients.get_mut(&cid) {
                c.presence.visits.add_dwell(elapsed_ms);

                if let Some(ref toast) = c.toast {
                    if now >= toast.expires_at {
                        c.toast = None;
                        c.dirty = true;
                    }
                }

                // Kitty keyboard hold gesture timer (`hold-escape-ms`)
                if hold_ms > 0 && c.kitty_enabled && !c.escape_hold_fired {
                    if let Some(since) = c.escape_held_since {
                        if now.duration_since(since) >= Duration::from_millis(u64::from(hold_ms)) {
                            c.escape_hold_fired = true;
                            open_nav_cids.push(cid.clone());
                        }
                    }
                }
            }
        }
        for cid in open_nav_cids {
            self.open_or_raise_navigation(&cid);
        }
    }

    fn check_catalog_external_before_mutation(&mut self) -> Result<(), String> {
        match self.catalog_tracker.check_external(parse_catalog_kdl) {
            ExternalSync::Unchanged => {
                if let Some(err) = self.catalog_tracker.invalid_error() {
                    return Err(err.to_string());
                }
                Ok(())
            }
            ExternalSync::Adopted(parsed) => {
                self.catalog.containers = parsed.catalog.containers;
                self.catalog.activities = parsed.catalog.activities;
                for sid in parsed.catalog.sessions {
                    if !self.catalog.sessions.contains(&sid) {
                        let _ = self.ensure_or_create_session(Some(&sid));
                    }
                }
                if self.catalog.activities.has_git_status_enabled() && self.git_worker.is_none() {
                    self.git_worker = Some(GitStatusWorker::spawn());
                }
                self.refresh_git_watched_paths();
                self.mark_all_clients_dirty();
                Ok(())
            }
            ExternalSync::Invalid(err) => {
                self.broadcast_error_notice(&err);
                Err(err)
            }
        }
    }

    fn check_session_external_before_mutation(&mut self, sid: &str) -> Result<(), String> {
        let defaults = self.catalog.containers.clone();
        let sync = {
            let Some(owner) = self.sessions.get_mut(sid) else {
                return Ok(());
            };
            let res = owner
                .tracker
                .check_external(|txt| parse_session_kdl(txt, &defaults));
            if matches!(res, ExternalSync::Unchanged) {
                if let Some(err) = owner.tracker.invalid_error() {
                    return Err(err.to_string());
                }
            }
            res
        };

        match sync {
            ExternalSync::Unchanged => Ok(()),
            ExternalSync::Adopted(new_sess) => {
                let mut to_spawn = Vec::new();
                for t in &new_sess.terminals {
                    let key = (sid.to_string(), t.id.clone());
                    if t.status == TerminalStatus::Running
                        && self
                            .runtime_terminals
                            .get(&key)
                            .is_none_or(|rt| rt.process.is_none())
                    {
                        to_spawn.push((
                            t.id.clone(),
                            t.command.clone(),
                            t.args.clone(),
                            t.cwd.clone(),
                        ));
                    }
                }
                if let Some(owner) = self.sessions.get_mut(sid) {
                    owner.state = new_sess;
                }
                for (tid, cmd, args, cwd) in to_spawn {
                    self.spawn_terminal_process(sid, &tid, &cmd, &args, &cwd);
                }
                self.refresh_git_watched_paths();
                self.mark_all_clients_dirty();
                Ok(())
            }
            ExternalSync::Invalid(err) => {
                self.broadcast_error_notice(&err);
                Err(err)
            }
        }
    }

    fn refresh_git_watched_paths(&self) {
        if let Some(ref gw) = self.git_worker {
            if !self.catalog.activities.has_git_status_enabled() {
                gw.update_watched_cwds(BTreeSet::new());
                return;
            }
            let mut cwds = BTreeSet::new();
            for owner in self.sessions.values() {
                for t in &owner.state.terminals {
                    if t.status == TerminalStatus::Running && !t.cwd.is_empty() {
                        cwds.insert(t.cwd.clone());
                    }
                }
            }
            gw.update_watched_cwds(cwds);
        }
    }

    fn update_client_visit(&mut self, cid: &str) {
        let Some(sid) = self.clients.get(cid).map(|c| c.presence.session.clone()) else {
            return;
        };
        let Some((frame_tok, pane_uid, label)) = self.sessions.get(&sid).and_then(|o| {
            let ws = o.state.active_workspace()?;
            let win = ws.active_window()?;
            let pane = win.active_pane()?;
            let frame = win.active_frame()?;
            Some((
                frame.frame_token(),
                pane.uid,
                format!("{}:{}/{}/{}", o.state.name, ws.name, win.name, pane.name),
            ))
        }) else {
            return;
        };

        if let Some(c) = self.clients.get_mut(cid) {
            c.presence
                .visits
                .on_focus_frame(&sid, frame_tok, pane_uid, label);
        }
    }

    fn record_visit_for_presence(&self, presence: &mut ClientPresence) {
        if let Some(owner) = self.sessions.get(&presence.session) {
            if let (Some(ws), Some(win), Some(pane)) = (
                owner.state.active_workspace(),
                owner
                    .state
                    .active_workspace()
                    .and_then(WorkspaceState::active_window),
                owner.state.active_pane(),
            ) {
                if let Some(frame) = win.active_frame() {
                    presence.visits.on_focus_frame(
                        &presence.session,
                        frame.frame_token(),
                        pane.uid,
                        format!(
                            "{}:{}/{}/{}",
                            owner.state.name, ws.name, win.name, pane.name
                        ),
                    );
                }
            }
        }
    }

    fn persist_catalog_clients(&mut self) {
        self.catalog.clients = self
            .clients
            .values()
            .map(|c| c.presence.clone())
            .collect();
        let _ = self
            .catalog_tracker
            .write_validated(&format_catalog_kdl(&self.catalog));
    }

    fn set_client_notice(&mut self, cid: &str, msg: String) {
        if let Some(c) = self.clients.get_mut(cid) {
            c.presence.message = Some(msg);
            c.dirty = true;
        }
    }

    fn broadcast_error_notice(&mut self, msg: &str) {
        for c in self.clients.values_mut() {
            c.presence.message = Some(msg.to_string());
            c.dirty = true;
        }
    }

    fn mark_all_clients_dirty(&mut self) {
        for c in self.clients.values_mut() {
            c.dirty = true;
        }
    }

    fn ordered_sessions_snapshot(&self) -> Vec<SessionState> {
        let mut out = Vec::with_capacity(self.sessions.len());
        for sid in &self.catalog.sessions {
            if let Some(o) = self.sessions.get(sid) {
                out.push(o.state.clone());
            }
        }
        for (sid, o) in &self.sessions {
            if !self.catalog.sessions.contains(sid) {
                out.push(o.state.clone());
            }
        }
        out
    }

    fn render_dirty_clients(&mut self) {
        let dirty_ids: Vec<String> = self
            .clients
            .iter()
            .filter(|(_, c)| c.dirty)
            .map(|(id, _)| id.clone())
            .collect();
        for cid in dirty_ids {
            self.render_single_client(&cid, true);
        }
    }

    fn render_single_client(&mut self, cid: &str, transmit: bool) {
        let eff = self.effective_decoration_for_client(cid);
        let lua_engine = LuaPluginEngine::load(&eff).ok();
        let all_sessions = self.ordered_sessions_snapshot();
        let active_term_key = self.active_terminal_for_client(cid);

        let Some(client) = self.clients.get_mut(cid) else {
            return;
        };
        if transmit {
            client.dirty = false;
        }

        let mut editor_emu_opt = client.config_editor.as_mut().map(|e| &mut e.emu);
        let rendered = {
            let mut rctx = RenderViewContext {
                cols: client.cols,
                rows: client.rows,
                mode: client.mode,
                passthrough: client.passthrough,
                split_prefix_pending: client.split_prefix_pending,
                presence: &client.presence,
                decoration: &eff,
                lua_engine: lua_engine.as_ref(),
                all_sessions: &all_sessions,
                runtime_terminals: &mut self.runtime_terminals,
                scroll_offsets: &client.scroll_offsets,
                welcome_panes: &self.welcome_panes,
                notifications: &client.notifications,
                notif_cursor: client.notif_cursor,
                toast: client.toast.as_ref(),
                prompt: client.prompt.as_ref(),
                help_filter: &client.help_filter.text,
                help_filtering: client.help_filtering,
                help_scroll: client.help_scroll,
                vimcp_buf: client.vimcp_buf.as_ref(),
                mouse_drag: client.mouse_selection.as_ref(),
                editor_emu: editor_emu_opt.as_deref_mut(),
                git_worker: self.git_worker.as_ref(),
            };
            render_client_frame(&mut rctx)
        };

        client.last_hit_map = rendered.hit_map;

        if !transmit {
            return;
        }

        // Determine outer screen mode (alternate vs main screen + incremental scrollback sync + CSI 3 J history clear!)
        let focused_is_alt_or_overlay = editor_emu_opt.is_some()
            || client.vimcp_buf.is_some()
            || client.presence.direct_surface.is_some()
            || client.presence.navigation
            || !client.presence.open_drawers.is_empty()
            || client.presence.search_popup.open
            || client.presence.help_open
            || active_term_key
                .as_ref()
                .and_then(|k| self.runtime_terminals.get(k))
                .is_some_and(|rt| rt.emulator.is_alternate_screen());

        let want_mouse_capture = eff.mouse == MousePolicy::Selection;
        let mut clear_history = false;
        let mut scrollback_lines = Vec::new();

        if !focused_is_alt_or_overlay {
            if let Some(ref key) = active_term_key {
                if let Some(rt) = self.runtime_terminals.get_mut(key) {
                    let cur_gen = rt.emulator.history_generation;
                    let prev_gen = client.synced_history_gen.insert(key.clone(), cur_gen);
                    if prev_gen.is_some_and(|g| g != cur_gen) {
                        clear_history = true;
                    }
                    // Drain newly pushed scrollback lines to sync to outer terminal's main screen!
                    if rt.last_typing_client.as_deref() == Some(cid)
                        || rt.last_typing_client.is_none()
                    {
                        scrollback_lines =
                            std::mem::take(&mut rt.emulator.newly_pushed_scrollback_lines);
                    }
                }
            }
        }

        if client.outer_alternate != Some(focused_is_alt_or_overlay)
            || client.outer_mouse_capture != Some(want_mouse_capture)
            || clear_history
            || !scrollback_lines.is_empty()
        {
            let mode_switched = client.outer_alternate != Some(focused_is_alt_or_overlay);
            client.outer_alternate = Some(focused_is_alt_or_overlay);
            client.outer_mouse_capture = Some(want_mouse_capture);
            if mode_switched {
                client.prev_buffer = None;
            }
            let _ = client.conn.enqueue(&Response::ScreenMode {
                alternate: focused_is_alt_or_overlay,
                clear_history,
                scrollback_lines,
                mouse_capture: want_mouse_capture,
            });
        }

        let (full, cells) = diff_ratatui_buffers(client.prev_buffer.as_ref(), &rendered.buffer);
        let title_to_send = if rendered.title != client.last_outer_title {
            client.last_outer_title = rendered.title.clone();
            rendered.title
        } else {
            None
        };

        if full || !cells.is_empty() || title_to_send.is_some() {
            let _ = client.conn.enqueue(&Response::FrameDiff {
                cols: client.cols,
                rows: client.rows,
                full,
                cells,
                cursor: rendered.cursor,
                title: title_to_send,
            });
        }
        client.prev_buffer = Some(rendered.buffer);
    }

    fn prune_closed_clients(&mut self) {
        let dead: Vec<String> = self
            .clients
            .iter()
            .filter(|(_, c)| c.conn.slow_or_closed)
            .map(|(id, _)| id.clone())
            .collect();
        if !dead.is_empty() {
            for id in dead {
                self.clients.remove(&id);
            }
            self.persist_catalog_clients();
        }
    }

    fn shutdown_cleanly(&mut self) {
        for (_, mut c) in std::mem::take(&mut self.clients) {
            let _ = c.conn.enqueue(&Response::Detached {
                reason: "catalog stopped".to_string(),
            });
            let _ = c.conn.flush_nonblocking();
        }
        self.catalog.clients.clear();
        let _ = self
            .catalog_tracker
            .write_validated(&format_catalog_kdl(&self.catalog));
        for owner in self.sessions.values_mut() {
            for t in &mut owner.state.terminals {
                t.pid = None;
            }
            let _ = owner
                .tracker
                .write_validated(&format_session_kdl(&owner.state));
        }
        self.runtime_terminals.clear();
        let _ = fs::remove_file(self.paths.socket_path());
    }
}

fn step_1based(cur: usize, delta: i32, max_len: usize) -> usize {
    if max_len == 0 {
        return 1;
    }
    if delta < 0 {
        cur.saturating_sub(1).max(1)
    } else {
        (cur + 1).min(max_len)
    }
}

fn drawer_tab_list_mut(
    state: &mut SessionState,
    edge: Edge,
    row: DrawerRow,
) -> Option<&mut DrawerTabList> {
    let active_uid = state.active_pane().map(|p| p.uid).unwrap_or(1);
    let cfg = state.containers.get_mut(edge);
    match row {
        DrawerRow::Global => Some(&mut cfg.global_tabs),
        DrawerRow::Local => Some(cfg.local_tabs.entry(active_uid).or_default()),
        DrawerRow::Content => None,
    }
}

fn extract_drag_selection_text(sel: &MouseDragSelection) -> String {
    let total = sel.frozen_lines.len();
    let vis = sel.pane_rect.height as usize;
    let start_idx = total
        .saturating_sub(vis)
        .saturating_sub(sel.scroll_offset.min(total.saturating_sub(vis)));
    let ((sx, sy), (ex, ey)) = if (sel.start.1, sel.start.0) <= (sel.current.1, sel.current.0) {
        (sel.start, sel.current)
    } else {
        (sel.current, sel.start)
    };
    let mut lines = Vec::new();
    for r in sy..=ey {
        let Some(row) = sel.frozen_lines.get(start_idx + r as usize) else {
            continue;
        };
        let c_start = if r == sy { sx as usize } else { 0 };
        let c_end = if r == ey {
            (ex as usize).min(row.cells.len().saturating_sub(1))
        } else {
            row.cells.len().saturating_sub(1)
        };
        let mut s = String::new();
        if c_start <= c_end && c_start < row.cells.len() {
            for cell in &row.cells[c_start..=c_end] {
                s.push_str(&cell.0);
            }
        }
        lines.push(s.trim_end().to_string());
    }
    lines.join("\n")
}
