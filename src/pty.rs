use crate::paths::{atomic_write_0600, is_plain_command_name, ResolvedPaths};
use crate::vt_stream::TerminalEmulator;
use crate::BUNDLED_PI_EXTENSION_TS;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;

#[derive(Debug)]
pub enum PtyOutputMsg {
    Bytes {
        session_id: String,
        terminal_id: String,
        data: Vec<u8>,
    },
    Eof {
        session_id: String,
        terminal_id: String,
    },
}

pub struct LivePtyProcess {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    pub pid: Option<u32>,
    pub size: (u16, u16),
}

impl LivePtyProcess {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        session_id: &str,
        terminal_id: &str,
        command: &str,
        args: &[String],
        cwd: &str,
        rows: u16,
        cols: u16,
        paths: &ResolvedPaths,
        extra_env: &[(&str, &str)],
        tx: Sender<PtyOutputMsg>,
    ) -> Result<Self, String> {
        let pty_system = native_pty_system();
        let size = PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = pty_system
            .openpty(size)
            .map_err(|e| format!("openpty failed: {e}"))?;

        let bin_dir = paths.session_bin_dir(session_id);
        let _ = fs::create_dir_all(&bin_dir);

        let mut cmd = CommandBuilder::new(command);

        // Keep session `bin/` first on PATH even after Nushell config startup (`env.nu` / `config.nu`).
        let is_nushell = Path::new(command)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| name == "nu");
        let has_nu_exec = args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-c" | "--commands" | "-e" | "--execute"
            )
        });
        for a in args {
            cmd.arg(a);
        }
        if is_nushell && !has_nu_exec {
            cmd.arg("-e");
            cmd.arg(
                "if ('NUI_CARBON_SESSION_BIN' in $env) { $env.PATH = ($env.PATH | split row (char esep) | flatten | where $it != $env.NUI_CARBON_SESSION_BIN | prepend $env.NUI_CARBON_SESSION_BIN) }",
            );
        }

        let workdir = if Path::new(cwd).is_dir() {
            PathBuf::from(cwd)
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
        };
        cmd.cwd(workdir);

        let old_path = std::env::var("PATH").unwrap_or_default();
        let new_path = if old_path.is_empty() {
            bin_dir.to_string_lossy().into_owned()
        } else {
            format!("{}:{old_path}", bin_dir.display())
        };

        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("PATH", new_path);
        cmd.env("NUI_CARBON_STATE", paths.global_state.as_os_str());
        cmd.env("NUI_CARBON_CONFIG", paths.config_dir.as_os_str());
        cmd.env("NUI_CARBON_SESSION", session_id);
        cmd.env("NUI_CARBON_TERMINAL", terminal_id);
        cmd.env("NUI_CARBON_SESSION_BIN", bin_dir.as_os_str());
        for &(k, v) in extra_env {
            cmd.env(k, v);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("failed spawning '{command}': {e}"))?;
        drop(pair.slave);

        let pid = child.process_id();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("failed cloning pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("failed taking pty writer: {e}"))?;

        let sid = session_id.to_string();
        let tid = terminal_id.to_string();
        thread::Builder::new()
            .name(format!("pty-read-{sid}-{tid}"))
            .spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            let _ = tx.send(PtyOutputMsg::Eof {
                                session_id: sid,
                                terminal_id: tid,
                            });
                            break;
                        }
                        Ok(n) => {
                            if tx
                                .send(PtyOutputMsg::Bytes {
                                    session_id: sid.clone(),
                                    terminal_id: tid.clone(),
                                    data: buf[..n].to_vec(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            let _ = tx.send(PtyOutputMsg::Eof {
                                session_id: sid,
                                terminal_id: tid,
                            });
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed spawning pty reader thread: {e}"))?;

        Ok(Self {
            master: pair.master,
            writer,
            child,
            pid,
            size: (rows.max(1), cols.max(1)),
        })
    }

    pub fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let r = rows.max(1);
        let c = cols.max(1);
        if (r, c) != self.size {
            self.size = (r, c);
            let _ = self.master.resize(PtySize {
                rows: r,
                cols: c,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    pub fn try_wait_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub fn terminate(&mut self) {
        if let Some(pid) = self.pid {
            unsafe {
                let _ = libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.try_wait();
    }
}

impl Drop for LivePtyProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

pub struct RuntimeTerminal {
    pub emulator: TerminalEmulator,
    pub process: Option<LivePtyProcess>,
    pub last_typing_client: Option<String>,
}

impl RuntimeTerminal {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            emulator: TerminalEmulator::new(rows, cols),
            process: None,
            last_typing_client: None,
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.emulator.resize(rows, cols);
        if let Some(ref mut proc) = self.process {
            proc.resize(rows, cols);
        }
    }
}

/// Synchronizes `<global.kdl>.sessions/<id>/bin` executable scripts for decoration `commands`
/// and `pi` / `noopi` / custom `adapter=pi` agent launchers.
pub fn sync_session_bin_dir(
    paths: &ResolvedPaths,
    session_id: &str,
    command_names: &BTreeSet<String>,
    extra_pi_adapters: &BTreeSet<String>,
) -> io::Result<()> {
    let bin_dir = paths.session_bin_dir(session_id);
    fs::create_dir_all(&bin_dir)?;

    let ext_path = bin_dir.join(".nui-carbon-pi-extension.ts");
    atomic_write_0600(&ext_path, BUNDLED_PI_EXTENSION_TS.as_bytes())?;

    let self_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("nui-carbon"));
    let exe_escaped = shell_single_quote(&self_exe.to_string_lossy());
    let ext_escaped = shell_single_quote(&ext_path.to_string_lossy());
    let bin_escaped = shell_single_quote(&bin_dir.to_string_lossy());

    let mut desired_files = BTreeSet::new();
    desired_files.insert(".nui-carbon-pi-extension.ts".to_string());

    // Decoration commands (`t` -> `panel`, etc.)
    for name in command_names {
        if !is_plain_command_name(name) {
            continue;
        }
        desired_files.insert(name.clone());
        let name_escaped = shell_single_quote(name);
        let script = format!(
            "#!/bin/sh\nexec {exe_escaped} call {name_escaped} \"$@\"\n"
        );
        write_executable_0755(&bin_dir.join(name), script.as_bytes())?;
    }

    // Pi, Noopi, and custom `command <name> adapter=pi` launchers!
    let mut pi_names: BTreeSet<String> = ["pi".to_string(), "noopi".to_string()]
        .into_iter()
        .collect();
    for extra in extra_pi_adapters {
        if is_plain_command_name(extra) {
            pi_names.insert(extra.clone());
        }
    }

    for agent_cmd in pi_names {
        if desired_files.contains(&agent_cmd) {
            continue;
        }
        desired_files.insert(agent_cmd.clone());
        let script = build_pi_launcher_script(&agent_cmd, &bin_escaped, &ext_escaped);
        write_executable_0755(&bin_dir.join(&agent_cmd), script.as_bytes())?;
    }

    // Clean stale wrappers from session `bin/`.
    if let Ok(entries) = fs::read_dir(&bin_dir) {
        for entry in entries.flatten() {
            if let Some(fname) = entry.file_name().to_str() {
                if !fname.starts_with("..tmp")
                    && !fname.ends_with(".wlock")
                    && !desired_files.contains(fname)
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    Ok(())
}

/// Builds the POSIX `sh` launcher for `pi`, `noopi`, and `command <name> adapter=pi`:
/// - Resolves real binary after stripping session `bin/` from `PATH`
/// - Translates leading `--resume|-r <full-uuid>` into `--session <full-uuid>`
/// - Injects `-e <extension.ts>` unless `--no-extensions` is present
pub fn build_pi_launcher_script(
    agent_cmd: &str,
    quoted_bin_dir: &str,
    quoted_ext_path: &str,
) -> String {
    let quoted_cmd = shell_single_quote(agent_cmd);
    format!(
        r#"#!/bin/sh
SELF_BIN={quoted_bin_dir}
CLEAN_PATH=$(printf '%s' "$PATH" | awk -v RS=: -v ORS=: -v skip="$SELF_BIN" '$0 != skip && $0 != ""' | sed 's/:$//')
REAL_BIN=$(PATH="$CLEAN_PATH" command -v {quoted_cmd} 2>/dev/null)
if [ -z "$REAL_BIN" ]; then
    printf 'nui-carbon: %s not found in PATH\n' {quoted_cmd} >&2
    exit 127
fi
export NUI_CARBON_PI_COMMAND={quoted_cmd}

NO_EXT=0
for arg in "$@"; do
    if [ "$arg" = "--no-extensions" ]; then
        NO_EXT=1
        break
    fi
done

if [ "$1" = "--resume" ] || [ "$1" = "-r" ]; then
    case "$2" in
        [0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F]-[0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F]-[0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F]-[0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F]-[0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F])
            UUID_VAL="$2"
            shift 2
            set -- --session "$UUID_VAL" "$@"
            ;;
    esac
fi

if [ "$NO_EXT" -eq 0 ]; then
    exec "$REAL_BIN" -e {quoted_ext_path} "$@"
else
    exec "$REAL_BIN" "$@"
fi
"#
    )
}

fn write_executable_0755(path: &Path, content: &[u8]) -> io::Result<()> {
    atomic_write_0600(path, content)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

pub fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---------- Live OS `cwd` & `program` Polling (Linux & macOS) ----------

pub fn inspect_process_cwd(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(target_os = "macos")]
    {
        macos_proc_cwd(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

pub fn inspect_process_name(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        macos_proc_name(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_proc_cwd(pid: u32) -> Option<String> {
    const PROC_PIDVNODEPATHINFO: libc::c_int = 9;
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    let ret = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDVNODEPATHINFO,
            0,
            (&mut info as *mut libc::proc_vnodepathinfo).cast(),
            size,
        )
    };
    if ret != size {
        return None;
    }
    let raw_bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
            info.pvi_cdir.vip_path.len(),
        )
    };
    let nul = raw_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw_bytes.len());
    if nul == 0 {
        return None;
    }
    std::str::from_utf8(&raw_bytes[..nul])
        .ok()
        .map(str::to_string)
}

#[cfg(target_os = "macos")]
fn macos_proc_name(pid: u32) -> Option<String> {
    let mut buf = [0u8; 256];
    let ret = unsafe {
        libc::proc_name(
            pid as libc::c_int,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    if ret <= 0 {
        return None;
    }
    let slice = &buf[..(ret as usize).min(buf.len())];
    let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    std::str::from_utf8(&slice[..nul])
        .ok()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}
