use crate::model::*;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::collections::BTreeMap;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone)]
pub struct SearchCandidate {
    pub target: StableTarget,
    pub session_name: String,
    pub workspace_name: String,
    pub window_name: String,
    pub pane_name: String,
    pub cwd: String,
    pub program: String,
    pub title: String,
    pub command: String,
    pub args: String,
    pub status: TerminalStatus,
}

impl SearchCandidate {
    pub fn fields(&self) -> [&str; 9] {
        [
            &self.session_name,
            &self.workspace_name,
            &self.window_name,
            &self.pane_name,
            &self.cwd,
            &self.program,
            &self.title,
            &self.command,
            &self.args,
        ]
    }

    pub fn combined_haystack(&self) -> String {
        format!(
            "{} {} {} {} {} {} {} {} {}",
            self.session_name,
            self.workspace_name,
            self.window_name,
            self.pane_name,
            self.cwd,
            self.program,
            self.title,
            self.command,
            self.args
        )
    }
}

#[derive(Debug, Clone)]
enum AtomKind {
    Fuzzy(String),
    Exact(String),
    Prefix(String),
    Suffix(String),
}

#[derive(Debug, Clone)]
struct QueryAtom {
    negated: bool,
    smart_case_sensitive: bool,
    kind: AtomKind,
}

/// An AND-group of OR-alternatives (or vice versa): top-level `|` splits OR-branches,
/// and whitespace inside each branch splits AND-atoms (standard fzf / boolean query semantics,
/// also handling `a b|c` token-level OR!).
#[derive(Debug, Clone)]
pub struct CompiledQuery {
    or_branches: Vec<Vec<QueryAtom>>,
}

impl CompiledQuery {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self {
                or_branches: Vec::new(),
            };
        }

        // Support both `foo bar | baz` (branch OR) and `foo bar|baz` (token OR expanded).
        let mut or_branches: Vec<Vec<QueryAtom>> = Vec::new();
        for branch_raw in trimmed.split('|') {
            let mut atoms = Vec::new();
            for tok in branch_raw.split_whitespace() {
                if let Some(atom) = parse_atom(tok) {
                    atoms.push(atom);
                }
            }
            if !atoms.is_empty() {
                or_branches.push(atoms);
            }
        }

        Self { or_branches }
    }

    pub fn is_empty(&self) -> bool {
        self.or_branches.is_empty()
    }

    pub fn score_candidate(&self, cand: &SearchCandidate, matcher: &mut Matcher) -> Option<u32> {
        if self.or_branches.is_empty() {
            return Some(1);
        }
        let fields = cand.fields();
        let combined = cand.combined_haystack();

        let mut best_branch_score: Option<u32> = None;
        'branch: for branch in &self.or_branches {
            let mut total = 1u32;
            for atom in branch {
                let matched_score = eval_atom(atom, &fields, &combined, matcher);
                if atom.negated {
                    if matched_score.is_some() {
                        continue 'branch;
                    }
                } else {
                    match matched_score {
                        Some(sc) => total = total.saturating_add(sc),
                        None => continue 'branch,
                    }
                }
            }
            best_branch_score = Some(best_branch_score.map_or(total, |prev| prev.max(total)));
        }
        best_branch_score
    }
}

fn parse_atom(mut tok: &str) -> Option<QueryAtom> {
    if tok.is_empty() {
        return None;
    }
    let mut negated = false;
    if let Some(rest) = tok.strip_prefix('!') {
        negated = true;
        tok = rest;
    }
    if tok.is_empty() {
        return None;
    }

    let (kind, needle) = if let Some(rest) = tok.strip_prefix('\'') {
        if rest.is_empty() {
            return None;
        }
        (AtomKind::Exact(rest.to_string()), rest)
    } else if let Some(rest) = tok.strip_prefix('^') {
        if rest.is_empty() {
            return None;
        }
        (AtomKind::Prefix(rest.to_string()), rest)
    } else if let Some(rest) = tok.strip_suffix('$') {
        if rest.is_empty() {
            return None;
        }
        (AtomKind::Suffix(rest.to_string()), rest)
    } else {
        (AtomKind::Fuzzy(tok.to_string()), tok)
    };

    let smart_case_sensitive = needle.chars().any(char::is_uppercase);
    Some(QueryAtom {
        negated,
        smart_case_sensitive,
        kind,
    })
}

fn eval_atom(
    atom: &QueryAtom,
    fields: &[&str],
    combined: &str,
    matcher: &mut Matcher,
) -> Option<u32> {
    match &atom.kind {
        AtomKind::Exact(needle) => {
            if atom.smart_case_sensitive {
                if combined.contains(needle.as_str()) {
                    return Some(100 + needle.len() as u32);
                }
            } else {
                let low_needle = needle.to_lowercase();
                if combined.to_lowercase().contains(&low_needle) {
                    return Some(100 + needle.len() as u32);
                }
            }
            None
        }
        AtomKind::Prefix(needle) => {
            if atom.smart_case_sensitive {
                if fields.iter().any(|f| f.starts_with(needle.as_str()))
                    || combined.starts_with(needle.as_str())
                {
                    return Some(120 + needle.len() as u32);
                }
            } else {
                let low = needle.to_lowercase();
                if fields
                    .iter()
                    .any(|f| f.to_lowercase().starts_with(&low))
                    || combined.to_lowercase().starts_with(&low)
                {
                    return Some(120 + needle.len() as u32);
                }
            }
            None
        }
        AtomKind::Suffix(needle) => {
            if atom.smart_case_sensitive {
                if fields.iter().any(|f| f.ends_with(needle.as_str()))
                    || combined.trim_end().ends_with(needle.as_str())
                {
                    return Some(120 + needle.len() as u32);
                }
            } else {
                let low = needle.to_lowercase();
                if fields.iter().any(|f| f.to_lowercase().ends_with(&low))
                    || combined.trim_end().to_lowercase().ends_with(&low)
                {
                    return Some(120 + needle.len() as u32);
                }
            }
            None
        }
        AtomKind::Fuzzy(needle) => {
            // Note: for `!exclude`, exact substring exclusion is checked first so `!foo` reliably excludes `foo`
            // without over-excluding unrelated fuzzy subsequences!
            if atom.negated {
                if atom.smart_case_sensitive {
                    return combined.contains(needle.as_str()).then_some(1);
                }
                return combined
                    .to_lowercase()
                    .contains(&needle.to_lowercase())
                    .then_some(1);
            }
            let case_mode = if atom.smart_case_sensitive {
                CaseMatching::Respect
            } else {
                CaseMatching::Ignore
            };
            let pat = Pattern::parse(needle, case_mode, Normalization::Smart);
            let mut buf = Vec::new();
            let hay = Utf32Str::new(combined, &mut buf);
            pat.score(hay, matcher)
        }
    }
}

pub fn rank_navigation_candidates(
    query: &str,
    candidates: &[SearchCandidate],
) -> Vec<(u32, SearchCandidate)> {
    let compiled = CompiledQuery::parse(query);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut hits = Vec::new();
    for c in candidates {
        if let Some(score) = compiled.score_candidate(c, &mut matcher) {
            hits.push((score, c.clone()));
        }
    }
    if !compiled.is_empty() {
        hits.sort_by_key(|a| std::cmp::Reverse(a.0));
    }
    hits
}

// ---------- `ls-all` Flat List & Display-Width Alignment ----------

#[derive(Debug, Clone)]
pub struct LsAllRow {
    pub target: StableTarget,
    pub frame_token: u64,
    pub is_split_frame: bool,
    pub leaf_count: usize,
    pub session_name: String,
    pub workspace_name: String,
    pub window_name: String,
    pub item_name: String,
    pub cwd: String,
    pub program: String,
    pub status: TerminalStatus,
}

impl LsAllRow {
    pub fn path_segment_count(&self) -> usize {
        self.cwd
            .split('/')
            .filter(|seg| !seg.is_empty())
            .count()
    }
}

pub fn build_ls_all_rows(sessions: &[SessionState], prefs: &LsAllState) -> Vec<LsAllRow> {
    let mut rows = Vec::new();
    for sess in sessions {
        for ws in &sess.workspaces {
            for win in &ws.windows {
                match prefs.mode {
                    LsAllItemMode::Pane => {
                        for pane in &win.panes {
                            let (cwd, program, status) = sess
                                .terminal_by_id(&pane.terminal)
                                .map(|t| (t.cwd.clone(), t.program.clone(), t.status))
                                .unwrap_or_else(|| {
                                    ("/".to_string(), String::new(), TerminalStatus::Exited)
                                });
                            let frame_tok = win
                                .frames()
                                .into_iter()
                                .find(|f| f.contains_pane(pane.uid))
                                .map_or(pane.uid, |f| f.frame_token());
                            rows.push(LsAllRow {
                                target: StableTarget {
                                    session_id: sess.id.clone(),
                                    pane_uid: pane.uid,
                                    terminal_id: pane.terminal.clone(),
                                },
                                frame_token: frame_tok,
                                is_split_frame: false,
                                leaf_count: 1,
                                session_name: sess.name.clone(),
                                workspace_name: ws.name.clone(),
                                window_name: win.name.clone(),
                                item_name: pane.name.clone(),
                                cwd,
                                program,
                                status,
                            });
                        }
                    }
                    LsAllItemMode::Frame => {
                        let active_uid = win.active_pane().map(|p| p.uid);
                        for frame in win.frames() {
                            let primary_uid = frame.primary_pane_uid(active_uid);
                            let Some(pane) = win.pane_by_uid(primary_uid) else {
                                continue;
                            };
                            let (is_split, leaf_count, label) = match &frame {
                                WindowFrame::Standalone(_) => (false, 1, pane.name.clone()),
                                WindowFrame::Split { tree, .. } => {
                                    let mut leaves = Vec::new();
                                    tree.collect_leaves(&mut leaves);
                                    let names: Vec<&str> = leaves
                                        .iter()
                                        .filter_map(|u| win.pane_by_uid(*u).map(|p| p.name.as_str()))
                                        .collect();
                                    (true, leaves.len(), format!("[{}]", names.join("|")))
                                }
                            };
                            let (cwd, program, status) = sess
                                .terminal_by_id(&pane.terminal)
                                .map(|t| (t.cwd.clone(), t.program.clone(), t.status))
                                .unwrap_or_else(|| {
                                    ("/".to_string(), String::new(), TerminalStatus::Exited)
                                });
                            rows.push(LsAllRow {
                                target: StableTarget {
                                    session_id: sess.id.clone(),
                                    pane_uid: pane.uid,
                                    terminal_id: pane.terminal.clone(),
                                },
                                frame_token: frame.frame_token(),
                                is_split_frame: is_split,
                                leaf_count,
                                session_name: sess.name.clone(),
                                workspace_name: ws.name.clone(),
                                window_name: win.name.clone(),
                                item_name: label,
                                cwd,
                                program,
                                status,
                            });
                        }
                    }
                }
            }
        }
    }

    rows.sort_by(|a, b| {
        let ord = match prefs.sort_tab {
            LsAllSortTab::Fs => a
                .path_segment_count()
                .cmp(&b.path_segment_count())
                .then_with(|| a.cwd.cmp(&b.cwd))
                .then_with(|| a.item_name.cmp(&b.item_name)),
            LsAllSortTab::WorkspaceWindow => a
                .session_name
                .cmp(&b.session_name)
                .then_with(|| a.workspace_name.cmp(&b.workspace_name))
                .then_with(|| a.window_name.cmp(&b.window_name))
                .then_with(|| a.item_name.cmp(&b.item_name)),
        };
        if prefs.ascending {
            ord
        } else {
            ord.reverse()
        }
    });

    rows
}

pub fn pad_display_width(s: &str, target_cols: usize) -> String {
    let w = UnicodeWidthStr::width(s);
    if w >= target_cols {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(target_cols - w))
    }
}

// ---------- Yazi-Style Compressed `fs` Folder Tree ----------

#[derive(Debug, Clone)]
pub struct FsTreeEntry {
    pub depth: usize,
    pub compressed_dir: String,
    pub pane_label: String,
    pub program: String,
    pub target: StableTarget,
}

#[derive(Default)]
struct DirTrie {
    children: BTreeMap<String, DirTrie>,
    terminals: Vec<(String, String, StableTarget)>,
}

pub fn build_compressed_fs_entries(sessions: &[SessionState]) -> Vec<FsTreeEntry> {
    let mut root = DirTrie::default();
    for sess in sessions {
        for ws in &sess.workspaces {
            for win in &ws.windows {
                for pane in &win.panes {
                    let Some(term) = sess.terminal_by_id(&pane.terminal) else {
                        continue;
                    };
                    if term.status != TerminalStatus::Running {
                        continue;
                    }
                    let mut cur = &mut root;
                    for seg in term.cwd.split('/').filter(|s| !s.is_empty()) {
                        cur = cur.children.entry(seg.to_string()).or_default();
                    }
                    cur.terminals.push((
                        format!("{}:{}/{}", sess.name, win.name, pane.name),
                        term.program.clone(),
                        StableTarget {
                            session_id: sess.id.clone(),
                            pane_uid: pane.uid,
                            terminal_id: term.id.clone(),
                        },
                    ));
                }
            }
        }
    }

    let mut out = Vec::new();
    flatten_compressed_trie(&root, String::from("/"), 0, &mut out);
    out
}

fn flatten_compressed_trie(
    node: &DirTrie,
    prefix: String,
    depth: usize,
    out: &mut Vec<FsTreeEntry>,
) {
    for (label, prog, target) in &node.terminals {
        out.push(FsTreeEntry {
            depth,
            compressed_dir: prefix.clone(),
            pane_label: label.clone(),
            program: prog.clone(),
            target: target.clone(),
        });
    }
    for (seg, child) in &node.children {
        // Compress single-child directories that have no terminals directly inside them!
        let mut comp_path = if prefix == "/" {
            format!("/{seg}")
        } else {
            format!("{prefix}/{seg}")
        };
        let mut cur = child;
        while cur.terminals.is_empty() && cur.children.len() == 1 {
            let (next_seg, next_child) = cur.children.iter().next().unwrap();
            comp_path.push('/');
            comp_path.push_str(next_seg);
            cur = next_child;
        }
        flatten_compressed_trie(cur, comp_path, depth + 1, out);
    }
}

// ---------- Global 3-Column Search Popup (`Name`, `Location`, `Content`) ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalJumpTarget {
    MainPane {
        session_id: String,
        pane_uid: u64,
        scrollback_offset: Option<usize>,
    },
    DrawerTab {
        session_id: String,
        edge: Edge,
        row: DrawerRow,
        pane_uid: Option<u64>,
        tab_index_1based: usize,
        scrollback_offset: Option<usize>,
    },
}

#[derive(Debug, Clone)]
pub struct GlobalSearchSource {
    pub jump: GlobalJumpTarget,
    pub name_text: String,
    pub location_text: String,
    /// Lines ordered from oldest scrollback line (`0`) to bottom of live screen (`len - 1`).
    pub screen_and_scrollback_lines: Vec<String>,
    pub visible_rows: usize,
}

#[derive(Debug, Clone)]
pub struct GlobalSearchHit {
    pub jump: GlobalJumpTarget,
    pub score: u32,
    pub primary: String,
    pub secondary: String,
}

#[derive(Debug, Clone, Default)]
pub struct GlobalSearchResults {
    pub name_hits: Vec<GlobalSearchHit>,
    pub location_hits: Vec<GlobalSearchHit>,
    pub content_hits: Vec<GlobalSearchHit>,
}

pub fn run_global_three_column_search(
    query: &str,
    sources: &[GlobalSearchSource],
) -> GlobalSearchResults {
    let q = query.trim();
    if q.is_empty() {
        let mut res = GlobalSearchResults::default();
        for src in sources {
            res.name_hits.push(GlobalSearchHit {
                jump: src.jump.clone(),
                score: 1,
                primary: src.name_text.clone(),
                secondary: src.location_text.clone(),
            });
            res.location_hits.push(GlobalSearchHit {
                jump: src.jump.clone(),
                score: 1,
                primary: src.location_text.clone(),
                secondary: src.name_text.clone(),
            });
        }
        return res;
    }

    let case_sensitive = q.chars().any(char::is_uppercase);
    let case_mode = if case_sensitive {
        CaseMatching::Respect
    } else {
        CaseMatching::Ignore
    };
    let pat = Pattern::parse(q, case_mode, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();
    let q_lower = q.to_lowercase();

    let mut res = GlobalSearchResults::default();

    for src in sources {
        buf.clear();
        if let Some(sc) = pat.score(Utf32Str::new(&src.name_text, &mut buf), &mut matcher) {
            res.name_hits.push(GlobalSearchHit {
                jump: src.jump.clone(),
                score: sc,
                primary: src.name_text.clone(),
                secondary: src.location_text.clone(),
            });
        }

        buf.clear();
        if let Some(sc) = pat.score(Utf32Str::new(&src.location_text, &mut buf), &mut matcher) {
            res.location_hits.push(GlobalSearchHit {
                jump: src.jump.clone(),
                score: sc,
                primary: src.location_text.clone(),
                secondary: src.name_text.clone(),
            });
        }

        // `Content` matches literal text across live screens + 10,000 scrollback rows in memory!
        let total_lines = src.screen_and_scrollback_lines.len();
        let vis = src.visible_rows.max(1);
        let max_scrollback = total_lines.saturating_sub(vis);

        for (line_idx, line) in src.screen_and_scrollback_lines.iter().enumerate().rev() {
            let matched = if case_sensitive {
                line.contains(q)
            } else {
                line.to_lowercase().contains(&q_lower)
            };
            if matched {
                let offset_from_bottom = max_scrollback.saturating_sub(line_idx);
                let mut jump = src.jump.clone();
                match &mut jump {
                    GlobalJumpTarget::MainPane {
                        scrollback_offset, ..
                    }
                    | GlobalJumpTarget::DrawerTab {
                        scrollback_offset, ..
                    } => {
                        *scrollback_offset = Some(offset_from_bottom);
                    }
                }
                res.content_hits.push(GlobalSearchHit {
                    jump,
                    score: 1,
                    primary: line.trim().to_string(),
                    secondary: format!("{} (-{})", src.name_text, offset_from_bottom),
                });
                if res.content_hits.len() >= 250 {
                    break;
                }
            }
        }
    }

    res.name_hits.sort_by_key(|a| std::cmp::Reverse(a.score));
    res.location_hits.sort_by_key(|a| std::cmp::Reverse(a.score));
    res
}
