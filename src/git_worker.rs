use ratatui::style::Color;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const GIT_POLL_INTERVAL: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitWorktreeSummary {
    pub branch: String,
    pub unchanged: usize,
    pub staged_added: usize,
    pub staged_modified: usize,
    pub staged_deleted: usize,
    pub unstaged_added: usize,
    pub unstaged_modified: usize,
    pub unstaged_deleted: usize,
    pub conflicts: usize,
    pub submodules_clean: usize,
    pub submodules_dirty: usize,
}

impl GitWorktreeSummary {
    /// Produces compact `(glyph, Color)` spans for pane titles and navigation previews:
    /// gray unchanged, green added, blue modified, red deleted, yellow conflict,
    /// solid `━` staged vs. broken `╌` unstaged, `◇`/`◆` clean/dirty submodules.
    pub fn bar_spans(&self) -> Vec<(String, Color)> {
        let mut spans = Vec::new();
        if self.unchanged > 0 {
            spans.push(("━".to_string(), Color::DarkGray));
        }
        if self.staged_added > 0 {
            spans.push(("━".to_string(), Color::Green));
        }
        if self.unstaged_added > 0 {
            spans.push(("╌".to_string(), Color::Green));
        }
        if self.staged_modified > 0 {
            spans.push(("━".to_string(), Color::Blue));
        }
        if self.unstaged_modified > 0 {
            spans.push(("╌".to_string(), Color::Blue));
        }
        if self.staged_deleted > 0 {
            spans.push(("━".to_string(), Color::Red));
        }
        if self.unstaged_deleted > 0 {
            spans.push(("╌".to_string(), Color::Red));
        }
        if self.conflicts > 0 {
            spans.push(("━".to_string(), Color::Yellow));
        }
        if self.submodules_clean > 0 {
            spans.push(("◇".to_string(), Color::DarkGray));
        }
        if self.submodules_dirty > 0 {
            spans.push(("◆".to_string(), Color::Yellow));
        }
        spans
    }
}

enum WorkerCmd {
    SetPaths(BTreeSet<String>),
    Stop,
}

pub struct GitStatusWorker {
    tx: Sender<WorkerCmd>,
    cache: Arc<Mutex<BTreeMap<String, GitWorktreeSummary>>>,
}

impl GitStatusWorker {
    pub fn spawn() -> Self {
        let (tx, rx): (Sender<WorkerCmd>, Receiver<WorkerCmd>) = mpsc::channel();
        let cache: Arc<Mutex<BTreeMap<String, GitWorktreeSummary>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let cache_clone = Arc::clone(&cache);

        let _ = thread::Builder::new()
            .name("nui-carbon-git-status".to_string())
            .spawn(move || worker_loop(rx, cache_clone));

        Self { tx, cache }
    }

    pub fn update_watched_cwds(&self, cwds: BTreeSet<String>) {
        let _ = self.tx.send(WorkerCmd::SetPaths(cwds));
    }

    pub fn get_for_cwd(&self, cwd: &str) -> Option<GitWorktreeSummary> {
        self.cache.lock().ok()?.get(cwd).cloned()
    }
}

impl Drop for GitStatusWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerCmd::Stop);
    }
}

fn worker_loop(rx: Receiver<WorkerCmd>, cache: Arc<Mutex<BTreeMap<String, GitWorktreeSummary>>>) {
    let mut watched: BTreeSet<String> = BTreeSet::new();
    loop {
        match rx.recv_timeout(GIT_POLL_INTERVAL) {
            Ok(WorkerCmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(WorkerCmd::SetPaths(mut next)) => {
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        WorkerCmd::SetPaths(newer) => next = newer,
                        WorkerCmd::Stop => return,
                    }
                }
                watched = next;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if watched.is_empty() {
            continue;
        }

        // Deduplicate by git worktree toplevel so multiple panes in the same repo run `git` once!
        let mut by_root: BTreeMap<String, GitWorktreeSummary> = BTreeMap::new();
        let mut cwd_to_summary: BTreeMap<String, GitWorktreeSummary> = BTreeMap::new();

        for cwd in &watched {
            if !Path::new(cwd).is_dir() {
                continue;
            }
            let Some(root) = resolve_git_toplevel(cwd) else {
                continue;
            };
            if let Some(existing) = by_root.get(&root) {
                cwd_to_summary.insert(cwd.clone(), existing.clone());
                continue;
            }
            if let Some(summary) = inspect_git_worktree(&root) {
                by_root.insert(root, summary.clone());
                cwd_to_summary.insert(cwd.clone(), summary);
            }
        }

        if let Ok(mut guard) = cache.lock() {
            *guard = cwd_to_summary;
        }
    }
}

fn resolve_git_toplevel(cwd: &str) -> Option<String> {
    let out = Command::new("git")
        .args(["-C", cwd, "rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!root.is_empty()).then_some(root)
}

pub fn inspect_git_worktree(root: &str) -> Option<GitWorktreeSummary> {
    let status_out = Command::new("git")
        .args(["-C", root, "status", "--porcelain=v2", "--branch"])
        .output()
        .ok()?;
    if !status_out.status.success() {
        return None;
    }

    let mut summary = GitWorktreeSummary::default();
    let mut dirty_files = 0usize;

    for line in String::from_utf8_lossy(&status_out.stdout).lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            summary.branch = head.trim().to_string();
        } else if line.starts_with("u ") {
            summary.conflicts += 1;
            dirty_files += 1;
        } else if let Some(rest) = line.strip_prefix("? ") {
            let _ = rest;
            summary.unstaged_added += 1;
            dirty_files += 1;
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            // Format: `1 XY sub ...`
            let mut parts = line.split_whitespace();
            let _ = parts.next();
            if let Some(xy) = parts.next() {
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                match x {
                    'A' => summary.staged_added += 1,
                    'M' | 'R' | 'C' | 'T' => summary.staged_modified += 1,
                    'D' => summary.staged_deleted += 1,
                    _ => {}
                }
                match y {
                    'A' => summary.unstaged_added += 1,
                    'M' | 'R' | 'C' | 'T' => summary.unstaged_modified += 1,
                    'D' => summary.unstaged_deleted += 1,
                    _ => {}
                }
                if x != '.' || y != '.' {
                    dirty_files += 1;
                }
            }
        }
    }

    if let Ok(ls_out) = Command::new("git").args(["-C", root, "ls-files"]).output() {
        if ls_out.status.success() {
            let tracked = bytecount_newlines(&ls_out.stdout);
            summary.unchanged = tracked.saturating_sub(dirty_files);
        }
    }

    if Path::new(root).join(".gitmodules").exists() {
        if let Ok(sub_out) = Command::new("git")
            .args(["-C", root, "submodule", "status"])
            .output()
        {
            if sub_out.status.success() {
                for line in String::from_utf8_lossy(&sub_out.stdout).lines() {
                    if line.is_empty() {
                        continue;
                    }
                    match line.chars().next().unwrap_or(' ') {
                        ' ' => summary.submodules_clean += 1,
                        '+' | '-' | 'U' => summary.submodules_dirty += 1,
                        _ => {}
                    }
                }
            }
        }
    }

    Some(summary)
}

fn bytecount_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}
