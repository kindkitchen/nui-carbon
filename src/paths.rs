use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};

/// Maximum safe Unix domain socket path length on macOS (104 bytes) and Linux (108 bytes).
const MAX_DIRECT_SUN_PATH: usize = 96;

#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    pub global_state: PathBuf,
    pub config_dir: PathBuf,
    pub global_decoration: PathBuf,
    pub profile_name: Option<String>,
}

impl ResolvedPaths {
    pub fn resolve(
        state_override: Option<&Path>,
        config_override: Option<&Path>,
        profile: Option<&str>,
    ) -> io::Result<Self> {
        let home = home_dir()?;

        let raw_state = if let Some(p) = state_override {
            p.to_path_buf()
        } else if let Some(env_val) = non_empty_env("NUI_CARBON_STATE") {
            PathBuf::from(env_val)
        } else if let Some(xdg) = non_empty_env("XDG_STATE_HOME") {
            PathBuf::from(xdg)
                .join("nui-carbon")
                .join("global-state.kdl")
        } else {
            home.join(".local")
                .join("state")
                .join("nui-carbon")
                .join("global-state.kdl")
        };
        let global_state = absolutize(&raw_state)?;

        let raw_config = if let Some(p) = config_override {
            p.to_path_buf()
        } else if let Some(env_val) = non_empty_env("NUI_CARBON_CONFIG") {
            PathBuf::from(env_val)
        } else if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
            PathBuf::from(xdg).join("nui-carbon")
        } else {
            home.join(".config").join("nui-carbon")
        };
        let abs_config = absolutize(&raw_config)?;
        let (config_dir, global_decoration) = if abs_config
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("kdl"))
        {
            let dir = abs_config
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (dir, abs_config)
        } else {
            let file = abs_config.join("decoration.kdl");
            (abs_config, file)
        };

        Ok(Self {
            global_state,
            config_dir,
            global_decoration,
            profile_name: profile.map(str::to_string),
        })
    }

    pub fn sessions_dir(&self) -> PathBuf {
        append_suffix(&self.global_state, ".sessions")
    }

    pub fn session_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_dir().join(sanitize_id_component(session_id))
    }

    pub fn session_state_path(&self, session_id: &str) -> PathBuf {
        self.session_dir(session_id).join("state.kdl")
    }

    pub fn session_decoration_path(&self, session_id: &str) -> PathBuf {
        self.session_dir(session_id).join("decoration.kdl")
    }

    pub fn session_bin_dir(&self, session_id: &str) -> PathBuf {
        self.session_dir(session_id).join("bin")
    }

    pub fn server_log_path(&self) -> PathBuf {
        append_suffix(&self.global_state, ".server.log")
    }

    pub fn catalog_lock_path(&self) -> PathBuf {
        append_suffix(&self.global_state, ".lock")
    }

    pub fn direct_socket_path(&self) -> PathBuf {
        append_suffix(&self.global_state, ".sock")
    }

    pub fn socket_path(&self) -> PathBuf {
        let direct = self.direct_socket_path();
        if direct.as_os_str().len() <= MAX_DIRECT_SUN_PATH {
            return direct;
        }
        let uid = unsafe { libc::geteuid() };
        let key = stable_fnv1a_64(self.global_state.to_string_lossy().as_bytes());
        PathBuf::from(format!("/tmp/nui-carbon-{uid}/{key:016x}.sock"))
    }

    pub fn legacy_monolithic_state_path(&self) -> Option<PathBuf> {
        let file_name = self.global_state.file_name()?.to_str()?;
        if file_name == "state.kdl" {
            return None;
        }
        Some(self.global_state.with_file_name("state.kdl"))
    }

    pub fn profile_decoration_path(&self, name: &str) -> PathBuf {
        self.config_dir
            .join("profiles")
            .join(format!("{}.kdl", sanitize_id_component(name)))
    }

    pub fn active_profile_path(&self) -> Option<PathBuf> {
        self.profile_name
            .as_deref()
            .map(|n| self.profile_decoration_path(n))
    }

    pub fn edits_dir(&self) -> PathBuf {
        self.config_dir.join(".edits")
    }

    pub fn cache_dir() -> io::Result<PathBuf> {
        if let Some(xdg) = non_empty_env("XDG_CACHE_HOME") {
            Ok(PathBuf::from(xdg).join("nui-carbon"))
        } else {
            Ok(home_dir()?.join(".cache").join("nui-carbon"))
        }
    }
}

pub fn history_dir_for(file: &Path) -> PathBuf {
    append_suffix(file, ".history")
}

pub fn file_lock_path_for(file: &Path) -> PathBuf {
    append_suffix(file, ".wlock")
}

pub fn managed_cargo_root() -> io::Result<PathBuf> {
    if let Some(root) = non_empty_env("NUI_CARBON_INSTALL_ROOT") {
        return absolutize(Path::new(&root));
    }
    if let Some(root) = non_empty_env("CARGO_INSTALL_ROOT") {
        return absolutize(Path::new(&root));
    }
    if let Some(root) = non_empty_env("CARGO_HOME") {
        return absolutize(Path::new(&root));
    }
    Ok(home_dir()?.join(".cargo"))
}

pub fn managed_binary_path() -> io::Result<PathBuf> {
    Ok(managed_cargo_root()?.join("bin").join("nui-carbon"))
}

pub fn home_dir() -> io::Result<PathBuf> {
    if let Some(h) = non_empty_env("HOME") {
        return Ok(PathBuf::from(h));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "HOME environment variable is not set",
    ))
}

pub fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

pub fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

pub fn sanitize_id_component(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "default".to_string();
    }
    trimmed
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_matches('.')
        .to_string()
        .chars()
        .collect::<String>()
}

pub fn is_plain_command_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.chars().any(char::is_whitespace)
}

pub fn expand_path(raw: &str, base_dir: &Path) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = home_dir() {
            return home.join(rest);
        }
    } else if raw == "~" {
        if let Ok(home) = home_dir() {
            return home;
        }
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

pub fn absolutize(path: &Path) -> io::Result<PathBuf> {
    let base = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for comp in base.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(c) => out.push(c),
        }
    }
    Ok(out)
}

pub fn stable_fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok(())
}

/// Exclusive advisory file lock backed by `flock(2)`.
#[derive(Debug)]
pub struct FileLock {
    file: File,
    path: PathBuf,
}

impl FileLock {
    pub fn try_acquire_exclusive(path: &Path) -> io::Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            }))
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                Ok(None)
            } else {
                Err(err)
            }
        }
    }

    pub fn acquire_exclusive_blocking(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            Ok(Self {
                file,
                path: path.to_path_buf(),
            })
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn write_pid(&mut self) -> io::Result<()> {
        use std::io::Seek;
        self.file.set_len(0)?;
        self.file.seek(io::SeekFrom::Start(0))?;
        writeln!(self.file, "{}", std::process::id())?;
        self.file.sync_all()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Discovers live OS PIDs holding an exclusive lock on `lock_path` (via recorded PID or `lsof -t`).
pub fn find_lock_holder_pids(lock_path: &Path) -> Vec<i32> {
    let self_pid = std::process::id() as i32;
    let mut pids = Vec::new();

    if let Ok(txt) = fs::read_to_string(lock_path) {
        if let Ok(pid) = txt.trim().parse::<i32>() {
            if pid > 1 && pid != self_pid && unsafe { libc::kill(pid, 0) } == 0 {
                pids.push(pid);
            }
        }
    }

    if pids.is_empty() && lock_path.exists() {
        if let Ok(out) = std::process::Command::new("lsof")
            .arg("-t")
            .arg(lock_path)
            .output()
        {
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Ok(pid) = line.trim().parse::<i32>() {
                        if pid > 1 && pid != self_pid && !pids.contains(&pid) {
                            pids.push(pid);
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    if pids.is_empty() && lock_path.exists() {
        use std::os::unix::fs::MetadataExt;
        if let Ok(target_meta) = fs::metadata(lock_path) {
            let target_ino = target_meta.ino();
            let target_dev = target_meta.dev();
            if let Ok(proc_entries) = fs::read_dir("/proc") {
                for pe in proc_entries.flatten() {
                    let Ok(pid) = pe.file_name().to_string_lossy().parse::<i32>() else {
                        continue;
                    };
                    if pid <= 1 || pid == self_pid {
                        continue;
                    }
                    if let Ok(fds) = fs::read_dir(pe.path().join("fd")) {
                        for fd_ent in fds.flatten() {
                            if let Ok(m) = fs::metadata(fd_ent.path()) {
                                if m.ino() == target_ino && m.dev() == target_dev {
                                    if !pids.contains(&pid) {
                                        pids.push(pid);
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pids
}

pub fn terminate_pids_gracefully(pids: &[i32], wait_limit: std::time::Duration) {
    if pids.is_empty() {
        return;
    }
    for &pid in pids {
        unsafe {
            let _ = libc::kill(pid, libc::SIGTERM);
        }
    }
    let deadline = std::time::Instant::now() + wait_limit;
    while std::time::Instant::now() < deadline {
        if pids.iter().all(|&pid| unsafe { libc::kill(pid, 0) } != 0) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    for &pid in pids {
        if unsafe { libc::kill(pid, 0) } == 0 {
            unsafe {
                let _ = libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

/// Atomically writes `bytes` to `target` with mode `0600` using a locked writer.
pub fn atomic_write_0600(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no parent dir"))?;
    fs::create_dir_all(parent)?;

    let lock_path = file_lock_path_for(target);
    let _lock = FileLock::acquire_exclusive_blocking(&lock_path)?;

    let pid = std::process::id();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("state.kdl");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{nonce}"));

    {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp_path, target)?;
    let _ = fs::set_permissions(target, fs::Permissions::from_mode(0o600));
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WipeOutcome {
    Missing,
    Protected(String),
    UnlinkedSymlink,
    RemovedFile,
    RemovedDir,
}

/// Checks whether a directory is protected against destructive `uninstall` wipes
/// (system roots, `$HOME`, ancestor of `$HOME`, or a source/git repository).
pub fn is_protected_directory(path: &Path) -> Option<String> {
    let abs = absolutize(path).unwrap_or_else(|_| path.to_path_buf());
    if abs.parent().is_none() {
        return Some("filesystem root".to_string());
    }
    let s = abs.to_string_lossy();
    if matches!(
        s.as_ref(),
        "/" | "/tmp" | "/private/tmp" | "/var" | "/private/var" | "/Users" | "/home" | "/etc" | "/usr"
    ) {
        return Some("system directory".to_string());
    }
    if let Ok(home) = home_dir().and_then(|h| absolutize(&h)) {
        if abs == home {
            return Some("home directory".to_string());
        }
        if home.starts_with(&abs) {
            return Some("ancestor of home directory".to_string());
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&abs) {
        if meta.is_dir()
            && !meta.file_type().is_symlink()
            && (abs.join("Cargo.toml").exists() || abs.join(".git").exists())
        {
            return Some("source repository directory".to_string());
        }
    }
    if let Ok(cwd) = env::current_dir().and_then(|c| absolutize(&c)) {
        if (cwd.join("Cargo.toml").exists() || cwd.join(".git").exists()) && cwd.starts_with(&abs) {
            return Some("ancestor of active source repository".to_string());
        }
    }
    None
}

/// Safely removes a file, symlink, or directory for `uninstall --apply`.
/// Directory symlinks are unlinked without following them; protected directories are never wiped.
pub fn safe_wipe_path(path: &Path) -> io::Result<WipeOutcome> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(WipeOutcome::Missing),
        Err(e) => return Err(e),
    };

    if meta.file_type().is_symlink() {
        fs::remove_file(path)?;
        return Ok(WipeOutcome::UnlinkedSymlink);
    }

    if let Some(reason) = is_protected_directory(path) {
        return Ok(WipeOutcome::Protected(reason));
    }

    if meta.is_file() || !meta.is_dir() {
        fs::remove_file(path)?;
        return Ok(WipeOutcome::RemovedFile);
    }

    remove_dir_without_following_symlinks(path)?;
    Ok(WipeOutcome::RemovedDir)
}

fn remove_dir_without_following_symlinks(dir: &Path) -> io::Result<()> {
    if is_protected_directory(dir).is_some() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let child_path = entry.path();
        let meta = fs::symlink_metadata(&child_path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            fs::remove_file(&child_path)?;
        } else {
            remove_dir_without_following_symlinks(&child_path)?;
        }
    }
    fs::remove_dir(dir)
}
