use crate::client::{run_thin_attach_client, send_control_request, try_connect_raw};
use crate::decoration::{
    load_static_layer_with_history, parse_decoration_layer, starter_decoration_kdl,
    DecorationLayerKind, EffectiveDecoration,
};
use crate::ipc::{Request, Response};
use crate::kdl_state::{parse_catalog_kdl, parse_session_kdl};
use crate::lua_plugin::LuaPluginEngine;
use crate::model::TerminalStatus;
use crate::paths::{
    absolutize, atomic_write_0600, history_dir_for, is_protected_directory, managed_binary_path,
    managed_cargo_root, non_empty_env, safe_wipe_path, FileLock, ResolvedPaths, WipeOutcome,
};
use crate::repl::{run_interactive_repl, BuiltReplCommand};
use crate::server::Coordinator;
use crate::{BUNDLED_PI_EXTENSION_TS, BUNDLED_SKILL_MD};
use clap::{Parser, Subcommand};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Parser)]
#[command(
    name = "nui-carbon",
    version,
    about = "A Unix terminal multiplexer derived from authoritative KDL state and layered decoration."
)]
pub struct Cli {
    /// Override global state catalog file path (`$NUI_CARBON_STATE`)
    #[arg(long, global = true, value_name = "GLOBAL.KDL")]
    pub state: Option<PathBuf>,

    /// Override decoration configuration directory or file (`$NUI_CARBON_CONFIG`)
    #[arg(long, global = true, value_name = "DIR")]
    pub config: Option<PathBuf>,

    /// Per-client viewer profile name (`<config>/profiles/<name>.kdl`)
    #[arg(long, global = true, value_name = "NAME")]
    pub profile: Option<String>,

    /// Interactive TUI command builder requiring explicit lowercase `y` at `Apply? (N/y)`
    #[arg(long)]
    pub repl: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Connect to or create `<session>` (default command; switches viewer when inside a pane)
    Attach {
        /// Session id or name
        session: Option<String>,
    },
    /// Inside a pane, invoke a decoration command for the last-typing viewer
    Call {
        /// Plain decoration command name (e.g. `t`)
        command: String,
        /// Optional extra arguments
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print sessions and connected clients without starting a daemon
    List,
    /// Validate and reload global/profile decoration snapshots and Lua plugin sources
    Reload,
    /// Inspect paths, print effective config, initialize drafts, or validate decoration
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Print bundled agent skill Markdown to stdout without writing files
    Skill,
    /// Print bundled TypeScript agent notification extension to stdout
    PiExtension,
    /// Run the catalog coordinator in the foreground
    Server,
    /// Preview or stop all session owners and clients in the selected catalog
    Kill {
        /// Execute the stop instead of observing only
        #[arg(long)]
        apply: bool,
    },
    /// Install into the managed Cargo root without overwriting an existing managed binary
    Install {
        /// Optional crate version to install
        version: Option<String>,
        /// Execute installation instead of observing only
        #[arg(long)]
        apply: bool,
    },
    /// Install and verify a new binary before stopping old servers
    Update {
        /// Optional crate version to install
        version: Option<String>,
        /// Execute update instead of observing only
        #[arg(long)]
        apply: bool,
        /// Restart only the current catalog from inside a pane and reopen the viewer in place
        #[arg(long)]
        relaunch: bool,
    },
    /// Stop servers, unregister the managed binary, and wipe state, config, logs, caches, and sockets
    #[command(visible_alias = "remove")]
    Uninstall {
        /// Execute removal instead of observing only
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum ConfigAction {
    /// Print resolved state, session, decoration, history, and draft paths
    Path,
    /// Print effective merged decoration (or starter config)
    Show,
    /// Create non-destructive starter decoration or `.edits/` draft
    Init {
        /// Write starter decoration / draft instead of observing only
        #[arg(long)]
        apply: bool,
    },
    /// Validate KDL syntax, schema, key conflicts, and Lua 5.4 plugins
    Check,
}

pub fn run_cli(cli: Cli) -> Result<(), String> {
    let paths = ResolvedPaths::resolve(
        cli.state.as_deref(),
        cli.config.as_deref(),
        cli.profile.as_deref(),
    )
    .map_err(|e| format!("failed resolving paths: {e}"))?;

    if cli.repl {
        let Some(built) = run_interactive_repl()? else {
            return Ok(());
        };
        return dispatch_repl_command(&paths, built);
    }

    match cli.command.unwrap_or(Commands::Attach { session: None }) {
        Commands::Attach { session } => cmd_attach(&paths, session),
        Commands::Call { command, args } => cmd_call(&paths, command, args),
        Commands::List => cmd_list(&paths),
        Commands::Reload => cmd_reload(&paths),
        Commands::Config { action } => {
            cmd_config(&paths, action.unwrap_or(ConfigAction::Path))
        }
        Commands::Skill => {
            print!("{BUNDLED_SKILL_MD}");
            let _ = io::stdout().flush();
            Ok(())
        }
        Commands::PiExtension => {
            print!("{BUNDLED_PI_EXTENSION_TS}");
            let _ = io::stdout().flush();
            Ok(())
        }
        Commands::Server => Coordinator::start_foreground(paths),
        Commands::Kill { apply } => cmd_kill(&paths, apply),
        Commands::Install { version, apply } => cmd_install(&paths, version.as_deref(), apply),
        Commands::Update {
            version,
            apply,
            relaunch,
        } => cmd_update(&paths, version.as_deref(), apply, relaunch),
        Commands::Uninstall { apply } => cmd_uninstall(&paths, apply),
    }
}

fn dispatch_repl_command(paths: &ResolvedPaths, cmd: BuiltReplCommand) -> Result<(), String> {
    match cmd {
        BuiltReplCommand::Attach(s) => cmd_attach(paths, s),
        BuiltReplCommand::List => cmd_list(paths),
        BuiltReplCommand::Reload => cmd_reload(paths),
        BuiltReplCommand::ConfigPath => cmd_config(paths, ConfigAction::Path),
        BuiltReplCommand::ConfigShow => cmd_config(paths, ConfigAction::Show),
        BuiltReplCommand::ConfigInit { apply } => cmd_config(paths, ConfigAction::Init { apply }),
        BuiltReplCommand::ConfigCheck => cmd_config(paths, ConfigAction::Check),
        BuiltReplCommand::Skill => {
            print!("{BUNDLED_SKILL_MD}");
            Ok(())
        }
        BuiltReplCommand::PiExtension => {
            print!("{BUNDLED_PI_EXTENSION_TS}");
            Ok(())
        }
        BuiltReplCommand::Kill { apply } => cmd_kill(paths, apply),
        BuiltReplCommand::Install { version, apply } => {
            cmd_install(paths, version.as_deref(), apply)
        }
        BuiltReplCommand::Update { version, apply } => {
            cmd_update(paths, version.as_deref(), apply, false)
        }
        BuiltReplCommand::Uninstall { apply } => cmd_uninstall(paths, apply),
    }
}

fn cmd_attach(paths: &ResolvedPaths, target_session: Option<String>) -> Result<(), String> {
    // Check if running *inside* a `nui-carbon` pane for the same state catalog!
    if let (Some(env_state), Some(from_sess), Some(term_id)) = (
        non_empty_env("NUI_CARBON_STATE"),
        non_empty_env("NUI_CARBON_SESSION"),
        non_empty_env("NUI_CARBON_TERMINAL"),
    ) {
        let env_abs = absolutize(Path::new(&env_state)).unwrap_or_else(|_| PathBuf::from(&env_state));
        if env_abs == paths.global_state {
            let dst = target_session.unwrap_or_else(|| from_sess.clone());
            let resp = send_control_request(
                paths,
                &Request::SwitchViewerSession {
                    from_session: from_sess,
                    terminal_id: term_id,
                    target_session: dst,
                },
            )?;
            return match resp {
                Response::Ack { message } => {
                    println!("{message}");
                    Ok(())
                }
                Response::Error { message } => Err(message),
                _ => Ok(()),
            };
        }
    }

    run_thin_attach_client(paths, target_session)
}

fn cmd_call(paths: &ResolvedPaths, command: String, args: Vec<String>) -> Result<(), String> {
    let from_session = non_empty_env("NUI_CARBON_SESSION")
        .ok_or_else(|| "`nui-carbon call` must be executed inside a nui-carbon session pane".to_string())?;
    let terminal_id = non_empty_env("NUI_CARBON_TERMINAL")
        .ok_or_else(|| "`nui-carbon call` requires NUI_CARBON_TERMINAL".to_string())?;

    let resp = send_control_request(
        paths,
        &Request::CallCommand {
            from_session,
            terminal_id,
            command,
            args,
        },
    )?;
    match resp {
        Response::Ack { .. } => Ok(()),
        Response::Error { message } => Err(message),
        _ => Ok(()),
    }
}

fn cmd_list(paths: &ResolvedPaths) -> Result<(), String> {
    // Query running coordinator if reachable; NEVER start a daemon!
    if try_connect_raw(paths).is_some() {
        if let Ok(Response::ListReport { sessions, clients }) =
            send_control_request(paths, &Request::List)
        {
            println!("Catalog: {} (running)", paths.global_state.display());
            println!("Sessions ({}):", sessions.len());
            for s in &sessions {
                println!(
                    "  {} (name={}) — {} workspace(s), {} window(s), {} pane(s), {}/{} running terminal(s)",
                    s.id,
                    s.name,
                    s.workspaces,
                    s.windows,
                    s.panes,
                    s.running_terminals,
                    s.total_terminals
                );
            }
            println!("Clients ({}):", clients.len());
            for c in &clients {
                println!(
                    "  client {} -> session={} profile={} ({}x{})",
                    c.id,
                    c.session,
                    c.profile.as_deref().unwrap_or("-"),
                    c.cols,
                    c.rows
                );
            }
            return Ok(());
        }
    }

    // Offline read directly from state files without starting any daemon!
    println!("Catalog: {} (offline)", paths.global_state.display());
    if !paths.global_state.exists() {
        println!("Sessions (0):");
        println!("Clients (0):");
        return Ok(());
    }

    let text = fs::read_to_string(&paths.global_state)
        .map_err(|e| format!("failed reading '{}': {e}", paths.global_state.display()))?;
    let parsed = parse_catalog_kdl(&text)?;
    println!("Sessions ({}):", parsed.catalog.sessions.len());
    for sid in &parsed.catalog.sessions {
        let spath = paths.session_state_path(sid);
        if let Ok(stext) = fs::read_to_string(&spath) {
            if let Ok(sess) = parse_session_kdl(&stext, &parsed.catalog.containers) {
                let wins: usize = sess.workspaces.iter().map(|w| w.windows.len()).sum();
                let panes: usize = sess
                    .workspaces
                    .iter()
                    .flat_map(|w| &w.windows)
                    .map(|w| w.panes.len())
                    .sum();
                let running = sess
                    .terminals
                    .iter()
                    .filter(|t| t.status == TerminalStatus::Running)
                    .count();
                println!(
                    "  {} (name={}) — {} workspace(s), {} window(s), {} pane(s), {}/{} terminal(s)",
                    sess.id,
                    sess.name,
                    sess.workspaces.len(),
                    wins,
                    panes,
                    running,
                    sess.terminals.len()
                );
                continue;
            }
        }
        println!("  {sid}");
    }
    println!("Clients (0):");
    Ok(())
}

fn cmd_reload(paths: &ResolvedPaths) -> Result<(), String> {
    // Validate & record numbered snapshots locally first so errors fail fast before touching server.
    let _ = validate_and_snapshot_static_decorations(paths, true)?;

    if try_connect_raw(paths).is_some() {
        match send_control_request(
            paths,
            &Request::Reload {
                profile: paths.profile_name.clone(),
            },
        )? {
            Response::ReloadReport { ok: true, message } => {
                println!("{message}");
                Ok(())
            }
            Response::ReloadReport { ok: false, message } | Response::Error { message } => {
                Err(message)
            }
            _ => Ok(()),
        }
    } else {
        println!("validated and snapshotted decoration files (no running coordinator)");
        Ok(())
    }
}

fn validate_and_snapshot_static_decorations(
    paths: &ResolvedPaths,
    record_snapshots: bool,
) -> Result<EffectiveDecoration, String> {
    let mut eff = EffectiveDecoration::default();

    if record_snapshots {
        let gsnap = load_static_layer_with_history(
            &paths.global_decoration,
            DecorationLayerKind::Global,
            true,
            |layer| {
                let mut probe = EffectiveDecoration::default();
                probe.apply_layer(layer)?;
                let _ = LuaPluginEngine::load(&probe)?;
                Ok(())
            },
        )?;
        eff.apply_layer(&gsnap.layer)?;
    } else if paths.global_decoration.exists() {
        let gtext = fs::read_to_string(&paths.global_decoration)
            .map_err(|e| format!("failed reading '{}': {e}", paths.global_decoration.display()))?;
        let glayer = parse_decoration_layer(
            &gtext,
            DecorationLayerKind::Global,
            &paths.global_decoration,
        )?;
        eff.apply_layer(&glayer)?;
    }

    if let Some(pfile) = paths.active_profile_path() {
        if record_snapshots {
            if !pfile.exists() && !history_dir_for(&pfile).exists() {
                return Err(format!("profile decoration '{}' does not exist", pfile.display()));
            }
            let base_eff = eff.clone();
            let psnap = load_static_layer_with_history(
                &pfile,
                DecorationLayerKind::Profile,
                true,
                |layer| {
                    let mut probe = base_eff.clone();
                    probe.apply_layer(layer)?;
                    let _ = LuaPluginEngine::load(&probe)?;
                    Ok(())
                },
            )?;
            eff.apply_layer(&psnap.layer)?;
        } else if pfile.exists() {
            let ptext = fs::read_to_string(&pfile)
                .map_err(|e| format!("failed reading '{}': {e}", pfile.display()))?;
            let player = parse_decoration_layer(&ptext, DecorationLayerKind::Profile, &pfile)?;
            eff.apply_layer(&player)?;
        } else {
            return Err(format!("profile decoration '{}' does not exist", pfile.display()));
        }
    }

    let _ = LuaPluginEngine::load(&eff)?;
    Ok(eff)
}

fn cmd_config(paths: &ResolvedPaths, action: ConfigAction) -> Result<(), String> {
    match action {
        ConfigAction::Path => {
            println!("state: {}", paths.global_state.display());
            println!("sessions: {}", paths.sessions_dir().display());
            println!("server-log: {}", paths.server_log_path().display());
            println!("socket: {}", paths.socket_path().display());
            println!("config-dir: {}", paths.config_dir.display());
            println!("global-decoration: {}", paths.global_decoration.display());
            println!(
                "global-history: {}",
                history_dir_for(&paths.global_decoration).display()
            );
            println!("edits-dir: {}", paths.edits_dir().display());
            if let Some(pfile) = paths.active_profile_path() {
                println!("profile-decoration: {}", pfile.display());
            }
            Ok(())
        }
        ConfigAction::Show => {
            let eff = validate_and_snapshot_static_decorations(paths, false)?;
            print!("{}", eff.format_kdl());
            Ok(())
        }
        ConfigAction::Init { apply } => {
            let starter = starter_decoration_kdl();
            // Non-destructive: if `decoration.kdl` already exists, write draft in `<config>/.edits/`!
            let (target, is_draft) = if paths.global_decoration.exists() {
                (paths.edits_dir().join("starter.kdl"), true)
            } else {
                (paths.global_decoration.clone(), false)
            };

            if !apply {
                println!(
                    "Observe only (add --apply to write): would create {} '{}'",
                    if is_draft {
                        "non-destructive draft"
                    } else {
                        "starter decoration"
                    },
                    target.display()
                );
                print!("{starter}");
                return Ok(());
            }

            atomic_write_0600(&target, starter.as_bytes())
                .map_err(|e| format!("failed writing '{}': {e}", target.display()))?;
            if !is_draft {
                let _ = validate_and_snapshot_static_decorations(paths, true)?;
            }
            println!("wrote '{}'", target.display());
            Ok(())
        }
        ConfigAction::Check => {
            let _ = validate_and_snapshot_static_decorations(paths, false)?;
            println!("decoration OK: {}", paths.global_decoration.display());
            Ok(())
        }
    }
}

fn cmd_kill(paths: &ResolvedPaths, apply: bool) -> Result<(), String> {
    if try_connect_raw(paths).is_some() {
        match send_control_request(paths, &Request::Kill { apply }) {
            Ok(Response::KillReport {
                applied, message, ..
            }) => {
                println!("{message}");
                if applied {
                    wait_for_server_stop(paths, Duration::from_secs(3));
                }
                return Ok(());
            }
            Ok(Response::Error { message }) => return Err(message),
            Ok(_) => {}
            Err(e) if apply => {
                eprintln!("warning: IPC kill error ({e}), checking lock PID");
            }
            Err(e) => return Err(e),
        }
    }

    // Check lock file PID fallback if unresponsive
    let lock_path = paths.catalog_lock_path();
    let lock_held = FileLock::try_acquire_exclusive(&lock_path)
        .ok()
        .flatten()
        .is_none()
        && lock_path.exists();

    if !lock_held {
        if apply {
            let _ = fs::remove_file(paths.socket_path());
            println!("no running coordinator for '{}'", paths.global_state.display());
        } else {
            println!(
                "observe only: no running coordinator for '{}'",
                paths.global_state.display()
            );
        }
        return Ok(());
    }

    let pid_opt = fs::read_to_string(&lock_path)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok());
    if !apply {
        println!(
            "observe only (add --apply to stop): coordinator lock held for '{}' (pid={:?})",
            paths.global_state.display(),
            pid_opt
        );
        return Ok(());
    }

    if let Some(pid) = pid_opt {
        unsafe {
            let _ = libc::kill(pid, libc::SIGTERM);
        }
    }
    wait_for_server_stop(paths, Duration::from_secs(3));
    let _ = fs::remove_file(paths.socket_path());
    println!("stopped coordinator for '{}'", paths.global_state.display());
    Ok(())
}

fn wait_for_server_stop(paths: &ResolvedPaths, timeout: Duration) {
    let lock_path = paths.catalog_lock_path();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if try_connect_raw(paths).is_none()
            && FileLock::try_acquire_exclusive(&lock_path)
                .ok()
                .flatten()
                .is_some()
        {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn build_cargo_install_command(root: &Path, version: Option<&str>, force: bool) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.arg("install").arg("--locked").arg("--root").arg(root);
    if force {
        cmd.arg("--force");
    }
    if let Some(src_path) = non_empty_env("NUI_CARBON_SOURCE_PATH") {
        cmd.arg("--path").arg(src_path);
    } else if let Some(ver) = version {
        cmd.arg("nui-carbon").arg("--version").arg(ver);
    } else {
        cmd.arg("nui-carbon");
    }
    cmd
}

fn cmd_install(_paths: &ResolvedPaths, version: Option<&str>, apply: bool) -> Result<(), String> {
    let root = managed_cargo_root().map_err(|e| e.to_string())?;
    let bin = managed_binary_path().map_err(|e| e.to_string())?;

    if bin.exists() || fs::symlink_metadata(&bin).is_ok() {
        return Err(format!(
            "managed binary already exists at '{}' (use `nui-carbon update --apply` to overwrite)",
            bin.display()
        ));
    }

    if !apply {
        println!(
            "Observe only (add --apply to install): would install nui-carbon{} into '{}'",
            version.map_or(String::new(), |v| format!("@{v}")),
            bin.display()
        );
        return Ok(());
    }

    let mut cmd = build_cargo_install_command(&root, version, false);
    let status = cmd
        .status()
        .map_err(|e| format!("failed running `cargo install`: {e}"))?;
    if !status.success() {
        return Err(format!("`cargo install` failed with status {status}"));
    }
    verify_installed_binary(&bin)?;
    println!("installed '{}'", bin.display());
    Ok(())
}

fn cmd_update(
    paths: &ResolvedPaths,
    version: Option<&str>,
    apply: bool,
    relaunch: bool,
) -> Result<(), String> {
    let root = managed_cargo_root().map_err(|e| e.to_string())?;
    let bin = managed_binary_path().map_err(|e| e.to_string())?;

    if relaunch && non_empty_env("NUI_CARBON_SESSION").is_none() && !paths.global_state.exists() {
        return Err("`--relaunch` must be invoked inside an active nui-carbon pane or catalog".to_string());
    }

    if !apply {
        println!(
            "Observe only (add --apply to update): would run `cargo install --locked --force` into '{}', verify the new binary, and {} running server(s)",
            bin.display(),
            if relaunch {
                "relaunch current catalog in place"
            } else {
                "stop old"
            }
        );
        return Ok(());
    }

    // 1. Install the new binary FIRST via `cargo install --locked --force`
    let mut cmd = build_cargo_install_command(&root, version, true);
    let status = cmd
        .status()
        .map_err(|e| format!("failed running `cargo install --locked --force`: {e}"))?;
    if !status.success() {
        return Err(format!(
            "`cargo install --locked --force` failed ({status}); running servers were not stopped"
        ));
    }

    // 2. Verify the new binary BEFORE stopping any old servers!
    verify_installed_binary(&bin)?;

    // 3. Stop old server(s) / relaunch current catalog in place
    let reopen_session = non_empty_env("NUI_CARBON_SESSION");
    let _ = cmd_kill(paths, true);

    if relaunch {
        let mut relaunch_cmd = Command::new(&bin);
        relaunch_cmd
            .arg("--state")
            .arg(&paths.global_state)
            .arg("--config")
            .arg(&paths.config_dir)
            .env_remove("NUI_CARBON_SESSION")
            .env_remove("NUI_CARBON_TERMINAL");
        if let Some(ref prof) = paths.profile_name {
            relaunch_cmd.arg("--profile").arg(prof);
        }
        relaunch_cmd.arg("attach");
        if let Some(sess) = reopen_session {
            relaunch_cmd.arg(sess);
        }
        let st = relaunch_cmd
            .status()
            .map_err(|e| format!("failed relaunching '{}': {e}", bin.display()))?;
        if !st.success() {
            return Err(format!("relaunch exited with {st}"));
        }
    } else {
        println!("updated and verified '{}'", bin.display());
    }

    Ok(())
}

fn verify_installed_binary(bin: &Path) -> Result<(), String> {
    if !bin.exists() {
        return Err(format!(
            "verification failed: expected binary '{}' was not produced",
            bin.display()
        ));
    }
    let out = Command::new(bin)
        .arg("--version")
        .output()
        .map_err(|e| format!("verification failed executing '{} --version': {e}", bin.display()))?;
    if !out.status.success() {
        return Err(format!(
            "verification failed: '{} --version' exited with {}",
            bin.display(),
            out.status
        ));
    }
    Ok(())
}

fn cmd_uninstall(paths: &ResolvedPaths, apply: bool) -> Result<(), String> {
    let root = managed_cargo_root().map_err(|e| e.to_string())?;
    let bin = managed_binary_path().map_err(|e| e.to_string())?;
    let cache_dir = ResolvedPaths::cache_dir().ok();
    let uid = unsafe { libc::geteuid() };
    let tmp_sock_dir = PathBuf::from(format!("/tmp/nui-carbon-{uid}"));

    let mut wipe_targets: Vec<PathBuf> = vec![
        paths.socket_path(),
        paths.direct_socket_path(),
        paths.catalog_lock_path(),
        paths.server_log_path(),
        paths.sessions_dir(),
        history_dir_for(&paths.global_state),
        paths.global_state.clone(),
        history_dir_for(&paths.global_decoration),
        paths.config_dir.clone(),
        tmp_sock_dir,
    ];
    if let Some(parent) = paths.global_state.parent() {
        if parent
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n == "nui-carbon")
        {
            wipe_targets.push(parent.to_path_buf());
        }
    }
    if let Some(cdir) = cache_dir {
        wipe_targets.push(cdir);
    }

    if !apply {
        println!("Observe only (add --apply to uninstall):");
        println!("  stop server for '{}'", paths.global_state.display());
        println!("  unregister binary '{}'", bin.display());
        for t in &wipe_targets {
            if let Ok(meta) = fs::symlink_metadata(t) {
                if meta.file_type().is_symlink() {
                    println!("  unlink symlink (without following): '{}'", t.display());
                } else if let Some(reason) = is_protected_directory(t) {
                    println!("  PROTECTED ({reason}, will NOT delete): '{}'", t.display());
                } else {
                    println!("  remove: '{}'", t.display());
                }
            } else {
                println!("  skip (absent): '{}'", t.display());
            }
        }
        return Ok(());
    }

    // 1. Stop running server(s)
    let _ = cmd_kill(paths, true);

    // 2. Unregister managed binary (`cargo uninstall` + safe symlink/file unlink)
    if root.join(".crates.toml").exists() && bin.exists() {
        let _ = Command::new("cargo")
            .args(["uninstall", "--root"])
            .arg(&root)
            .arg("nui-carbon")
            .output();
    }
    if fs::symlink_metadata(&bin).is_ok() {
        let _ = safe_wipe_path(&bin);
    }

    // 3. Wipe state, sessions, config, logs, caches, and sockets safely!
    for target in &wipe_targets {
        match safe_wipe_path(target) {
            Ok(WipeOutcome::Protected(reason)) => {
                println!("preserved protected directory '{}' ({reason})", target.display());
            }
            Ok(WipeOutcome::UnlinkedSymlink) => {
                println!("unlinked symlink '{}'", target.display());
            }
            Ok(WipeOutcome::RemovedFile | WipeOutcome::RemovedDir) => {
                println!("removed '{}'", target.display());
            }
            Ok(WipeOutcome::Missing) => {}
            Err(e) => {
                eprintln!("warning: could not remove '{}': {e}", target.display());
            }
        }
    }

    Ok(())
}
