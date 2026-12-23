use crate::kdl_state::{
    entry_i64, entry_str, kdl_bool, kdl_quote, parse_kdl_v2_or_v1, positional_entries, prop_bool,
    prop_i64, prop_str,
};
use crate::model::Edge;
use crate::paths::{atomic_write_0600, expand_path, history_dir_for, is_plain_command_name};
use kdl::KdlNode;
use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecorationLayerKind {
    Global,
    Profile,
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeyMods {
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
    pub shift: bool,
}

impl KeyMods {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        super_key: false,
        shift: false,
    };

    pub fn any_chord_mod(self) -> bool {
        self.ctrl || self.alt || self.super_key
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyBase {
    Char(char),
    Backspace,
    Enter,
    Esc,
    Space,
    Tab,
    BackTab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Insert,
    F(u8),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeyChord {
    pub mods: KeyMods,
    pub key: KeyBase,
}

impl KeyChord {
    pub fn reserved_passthrough() -> Self {
        Self {
            mods: KeyMods {
                ctrl: true,
                alt: true,
                super_key: false,
                shift: false,
            },
            key: KeyBase::Space,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty key chord".to_string());
        }
        // Single punctuation keys like `-`, `+`, `?`, `/`, `\`, `[`, `]`, `{`, `}`
        if trimmed.chars().count() == 1 {
            let ch = trimmed.chars().next().unwrap();
            if ch == ' ' {
                return Ok(Self {
                    mods: KeyMods::NONE,
                    key: KeyBase::Space,
                });
            }
            return Ok(Self::from_char_with_mods(KeyMods::NONE, ch));
        }

        // Split modifier prefixes (`ctrl-`, `alt-`, `super-`, `cmd-`, `shift-`, or `+` separators).
        let normalized = trimmed.replace('+', "-");
        let mut rest = normalized.as_str();
        let mut mods = KeyMods::NONE;
        loop {
            let lower = rest.to_ascii_lowercase();
            if lower.starts_with("ctrl-") && rest.len() > 5 {
                mods.ctrl = true;
                rest = &rest[5..];
            } else if lower.starts_with("control-") && rest.len() > 8 {
                mods.ctrl = true;
                rest = &rest[8..];
            } else if lower.starts_with("alt-") && rest.len() > 4 {
                mods.alt = true;
                rest = &rest[4..];
            } else if lower.starts_with("meta-") && rest.len() > 5 {
                mods.alt = true;
                rest = &rest[5..];
            } else if lower.starts_with("super-") && rest.len() > 6 {
                mods.super_key = true;
                rest = &rest[6..];
            } else if lower.starts_with("cmd-") && rest.len() > 4 {
                mods.super_key = true;
                rest = &rest[4..];
            } else if lower.starts_with("shift-") && rest.len() > 6 {
                mods.shift = true;
                rest = &rest[6..];
            } else {
                break;
            }
        }

        if rest.chars().count() == 1 {
            let ch = rest.chars().next().unwrap();
            return Ok(Self::from_char_with_mods(mods, ch));
        }

        let key = match rest.to_ascii_lowercase().as_str() {
            "backspace" | "bs" => KeyBase::Backspace,
            "enter" | "return" | "ret" => KeyBase::Enter,
            "esc" | "escape" => KeyBase::Esc,
            "space" => KeyBase::Space,
            "tab" => {
                if mods.shift {
                    mods.shift = false;
                    KeyBase::BackTab
                } else {
                    KeyBase::Tab
                }
            }
            "backtab" => {
                mods.shift = false;
                KeyBase::BackTab
            }
            "up" => KeyBase::Up,
            "down" => KeyBase::Down,
            "left" => KeyBase::Left,
            "right" => KeyBase::Right,
            "home" => KeyBase::Home,
            "end" => KeyBase::End,
            "pageup" | "pgup" => KeyBase::PageUp,
            "pagedown" | "pgdn" => KeyBase::PageDown,
            "delete" | "del" => KeyBase::Delete,
            "insert" | "ins" => KeyBase::Insert,
            "backslash" => KeyBase::Char('\\'),
            "slash" => KeyBase::Char('/'),
            "comma" => KeyBase::Char(','),
            "period" | "dot" => KeyBase::Char('.'),
            "minus" | "hyphen" => KeyBase::Char('-'),
            "plus" => KeyBase::Char('+'),
            s if s.starts_with('f') && s[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => {
                KeyBase::F(s[1..].parse::<u8>().unwrap())
            }
            other => return Err(format!("unknown key '{other}' in chord '{raw}'")),
        };

        Ok(Self { mods, key })
    }

    pub fn from_char_with_mods(mut mods: KeyMods, ch: char) -> Self {
        if ch.is_ascii_uppercase() {
            mods.shift = true;
            Self {
                mods,
                key: KeyBase::Char(ch.to_ascii_lowercase()),
            }
        } else if ch.is_ascii_alphabetic() {
            if mods.any_chord_mod() {
                Self {
                    mods,
                    key: KeyBase::Char(ch.to_ascii_lowercase()),
                }
            } else {
                Self {
                    mods,
                    key: KeyBase::Char(ch),
                }
            }
        } else {
            // Shifted punctuation (e.g. '?', '{', '}', '|', '+') already encodes shift in the char.
            if !mods.any_chord_mod() {
                mods.shift = false;
            }
            Self {
                mods,
                key: KeyBase::Char(ch),
            }
        }
    }

    pub fn format_canonical(&self) -> String {
        let mut out = String::new();
        if self.mods.ctrl {
            out.push_str("ctrl-");
        }
        if self.mods.alt {
            out.push_str("alt-");
        }
        if self.mods.super_key {
            out.push_str("super-");
        }
        if self.mods.shift {
            if let KeyBase::Char(c) = self.key {
                if !self.mods.any_chord_mod() && c.is_ascii_lowercase() {
                    out.push(c.to_ascii_uppercase());
                    return out;
                }
            }
            out.push_str("shift-");
        }
        match self.key {
            KeyBase::Char(c) => out.push(c),
            KeyBase::Backspace => out.push_str("backspace"),
            KeyBase::Enter => out.push_str("enter"),
            KeyBase::Esc => out.push_str("esc"),
            KeyBase::Space => out.push_str("space"),
            KeyBase::Tab => out.push_str("tab"),
            KeyBase::BackTab => out.push_str("shift-tab"),
            KeyBase::Up => out.push_str("up"),
            KeyBase::Down => out.push_str("down"),
            KeyBase::Left => out.push_str("left"),
            KeyBase::Right => out.push_str("right"),
            KeyBase::Home => out.push_str("home"),
            KeyBase::End => out.push_str("end"),
            KeyBase::PageUp => out.push_str("pageup"),
            KeyBase::PageDown => out.push_str("pagedown"),
            KeyBase::Delete => out.push_str("delete"),
            KeyBase::Insert => out.push_str("insert"),
            KeyBase::F(n) => {
                let _ = write!(out, "f{n}");
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ActionId {
    NormalMode,
    InsertMode,
    RawEscape,
    PassThrough,
    Help,
    ConfigEditor,
    SplitPrefix,
    Fullscreen,
    DetachPane,
    Panel,
    Container(Edge),
    NavNative,
    NavFs,
    NavLsAll,
    NavVisits,
    GlobalSearch,
    Vimcp,
    VimcpBlock,
    VimcpTerminal,
    ScrollUp,
    ScrollDown,
    // Split-prefix sub-actions
    SplitHorizontal,
    SplitVertical,
    SplitFocusLeft,
    SplitFocusDown,
    SplitFocusUp,
    SplitFocusRight,
    SplitRename,
    SplitClose,
    SplitYankPi,
    // Navigation & drawer sub-actions
    NavLeft,
    NavRight,
    NavDown,
    NavUp,
    NavBack,
    NavRestart,
    DrawerNextRow,
    DrawerPrevRow,
    JumpWorkspace,
    JumpPane,
    JumpVisits,
    ItemRaise,
    ItemLower,
    NavTabNew,
    NavTabClose,
    NavTabPrev,
    NavTabNext,
    NavReprPrev,
    NavReprNext,
    NavAdd,
    NavRename,
    NavRemove,
    NavStop,
    NavEnter,
    NavMark,
    NavCut,
    NavCopy,
    NavPasteAfter,
    NavPasteBefore,
    NavMerge,
    NavSearch,
    DetachClient,
    QuitCatalog,
    // Vimcp sub-actions
    VimcpSelectLinear,
    VimcpSelectBlock,
    VimcpYank,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyScope {
    Global,
    Normal,
    Navigate,
    NavigateRestart,
    DrawerRowSwitch,
    SplitPrefix,
    Vimcp,
}

impl ActionId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let lower = raw.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("container:") {
            let edge = Edge::parse(rest)
                .ok_or_else(|| format!("unknown container '{rest}' in action '{raw}'"))?;
            return Ok(ActionId::Container(edge));
        }
        match lower.as_str() {
            "normal-mode" | "normal" => Ok(ActionId::NormalMode),
            "insert-mode" | "insert" => Ok(ActionId::InsertMode),
            "raw-escape" | "send-escape" => Ok(ActionId::RawEscape),
            "pass-through" | "passthrough" => Ok(ActionId::PassThrough),
            "help" => Ok(ActionId::Help),
            "config-editor" | "edit-config" => Ok(ActionId::ConfigEditor),
            "split-prefix" | "pane-prefix" | "split" => Ok(ActionId::SplitPrefix),
            "fullscreen" | "toggle-fullscreen" | "split-fullscreen" => Ok(ActionId::Fullscreen),
            "detach-pane" | "split-detach" => Ok(ActionId::DetachPane),
            "panel" => Ok(ActionId::Panel),
            "nav-native" | "navigation" | "direct-nav" => Ok(ActionId::NavNative),
            "nav-fs" | "file-tree" | "direct-files" => Ok(ActionId::NavFs),
            "nav-ls-all" | "ls-all" | "direct-ls-all" => Ok(ActionId::NavLsAll),
            "nav-visits" | "direct-visits" => Ok(ActionId::NavVisits),
            "visits" => Ok(ActionId::JumpVisits),
            "global-search" | "search-all" => Ok(ActionId::GlobalSearch),
            "vimcp" => Ok(ActionId::Vimcp),
            "vimcp-block" => Ok(ActionId::VimcpBlock),
            "vimcp-terminal" => Ok(ActionId::VimcpTerminal),
            "scroll-up" => Ok(ActionId::ScrollUp),
            "scroll-down" => Ok(ActionId::ScrollDown),
            "split-horizontal" => Ok(ActionId::SplitHorizontal),
            "split-vertical" => Ok(ActionId::SplitVertical),
            "split-focus-left" => Ok(ActionId::SplitFocusLeft),
            "split-focus-down" => Ok(ActionId::SplitFocusDown),
            "split-focus-up" => Ok(ActionId::SplitFocusUp),
            "split-focus-right" => Ok(ActionId::SplitFocusRight),
            "split-rename" => Ok(ActionId::SplitRename),
            "split-close" => Ok(ActionId::SplitClose),
            "split-yank-pi" => Ok(ActionId::SplitYankPi),
            "left" => Ok(ActionId::NavLeft),
            "right" => Ok(ActionId::NavRight),
            "next" => Ok(ActionId::NavDown),
            "previous" => Ok(ActionId::NavUp),
            "back" => Ok(ActionId::NavBack),
            "restart" => Ok(ActionId::NavRestart),
            "next-row" => Ok(ActionId::DrawerNextRow),
            "previous-row" => Ok(ActionId::DrawerPrevRow),
            "workspace" => Ok(ActionId::JumpWorkspace),
            "pane" => Ok(ActionId::JumpPane),
            "raise" => Ok(ActionId::ItemRaise),
            "lower" => Ok(ActionId::ItemLower),
            "nav-tab-new" | "nav-new-tab" => Ok(ActionId::NavTabNew),
            "nav-tab-close" | "nav-close-tab" => Ok(ActionId::NavTabClose),
            "nav-tab-prev" | "nav-previous-tab" => Ok(ActionId::NavTabPrev),
            "nav-tab-next" | "nav-next-tab" => Ok(ActionId::NavTabNext),
            "nav-repr-prev" | "previous-tab" => Ok(ActionId::NavReprPrev),
            "nav-repr-next" | "next-tab" => Ok(ActionId::NavReprNext),
            "nav-add" | "add" => Ok(ActionId::NavAdd),
            "nav-rename" | "rename" => Ok(ActionId::NavRename),
            "nav-remove" | "remove" => Ok(ActionId::NavRemove),
            "nav-stop" | "stop" => Ok(ActionId::NavStop),
            "nav-enter" | "enter" => Ok(ActionId::NavEnter),
            "nav-mark" | "select" => Ok(ActionId::NavMark),
            "nav-cut" | "cut" => Ok(ActionId::NavCut),
            "nav-copy" | "copy" => Ok(ActionId::NavCopy),
            "nav-paste-after" | "paste" => Ok(ActionId::NavPasteAfter),
            "nav-paste-before" | "paste-before" => Ok(ActionId::NavPasteBefore),
            "nav-merge" | "split-merge" => Ok(ActionId::NavMerge),
            "nav-search" | "search" => Ok(ActionId::NavSearch),
            "detach" => Ok(ActionId::DetachClient),
            "quit" | "quit-catalog" => Ok(ActionId::QuitCatalog),
            "select-text" => Ok(ActionId::VimcpSelectLinear),
            "select-block" => Ok(ActionId::VimcpSelectBlock),
            "copy-text" => Ok(ActionId::VimcpYank),
            _ => Err(format!("unknown key action '{raw}'")),
        }
    }

    pub fn as_kdl_name(&self) -> &'static str {
        match self {
            ActionId::NormalMode => "normal-mode",
            ActionId::InsertMode => "insert-mode",
            ActionId::RawEscape => "raw-escape",
            ActionId::PassThrough => "pass-through",
            ActionId::Help => "help",
            ActionId::ConfigEditor => "config-editor",
            ActionId::SplitPrefix => "split-prefix",
            ActionId::Fullscreen => "fullscreen",
            ActionId::DetachPane => "detach-pane",
            ActionId::Panel => "panel",
            ActionId::Container(Edge::Top) => "container:top",
            ActionId::Container(Edge::Bottom) => "container:bottom",
            ActionId::Container(Edge::Left) => "container:left",
            ActionId::Container(Edge::Right) => "container:right",
            ActionId::NavNative => "nav-native",
            ActionId::NavFs => "nav-fs",
            ActionId::NavLsAll => "nav-ls-all",
            ActionId::NavVisits => "nav-visits",
            ActionId::GlobalSearch => "global-search",
            ActionId::Vimcp => "vimcp",
            ActionId::VimcpBlock => "vimcp-block",
            ActionId::VimcpTerminal => "vimcp-terminal",
            ActionId::ScrollUp => "scroll-up",
            ActionId::ScrollDown => "scroll-down",
            ActionId::SplitHorizontal => "split-horizontal",
            ActionId::SplitVertical => "split-vertical",
            ActionId::SplitFocusLeft => "split-focus-left",
            ActionId::SplitFocusDown => "split-focus-down",
            ActionId::SplitFocusUp => "split-focus-up",
            ActionId::SplitFocusRight => "split-focus-right",
            ActionId::SplitRename => "split-rename",
            ActionId::SplitClose => "split-close",
            ActionId::SplitYankPi => "split-yank-pi",
            ActionId::NavLeft => "left",
            ActionId::NavRight => "right",
            ActionId::NavDown => "next",
            ActionId::NavUp => "previous",
            ActionId::NavBack => "back",
            ActionId::NavRestart => "restart",
            ActionId::DrawerNextRow => "next-row",
            ActionId::DrawerPrevRow => "previous-row",
            ActionId::JumpWorkspace => "workspace",
            ActionId::JumpPane => "pane",
            ActionId::JumpVisits => "visits",
            ActionId::ItemRaise => "raise",
            ActionId::ItemLower => "lower",
            ActionId::NavTabNew => "nav-tab-new",
            ActionId::NavTabClose => "nav-tab-close",
            ActionId::NavTabPrev => "nav-tab-prev",
            ActionId::NavTabNext => "nav-tab-next",
            ActionId::NavReprPrev => "nav-repr-prev",
            ActionId::NavReprNext => "nav-repr-next",
            ActionId::NavAdd => "nav-add",
            ActionId::NavRename => "nav-rename",
            ActionId::NavRemove => "nav-remove",
            ActionId::NavStop => "nav-stop",
            ActionId::NavEnter => "nav-enter",
            ActionId::NavMark => "nav-mark",
            ActionId::NavCut => "nav-cut",
            ActionId::NavCopy => "nav-copy",
            ActionId::NavPasteAfter => "nav-paste-after",
            ActionId::NavPasteBefore => "nav-paste-before",
            ActionId::NavMerge => "nav-merge",
            ActionId::NavSearch => "nav-search",
            ActionId::DetachClient => "detach",
            ActionId::QuitCatalog => "quit-catalog",
            ActionId::VimcpSelectLinear => "select-text",
            ActionId::VimcpSelectBlock => "select-block",
            ActionId::VimcpYank => "copy-text",
        }
    }

    pub fn scope(&self) -> KeyScope {
        match self {
            ActionId::Help => KeyScope::Normal,
            ActionId::NavRestart => KeyScope::NavigateRestart,
            ActionId::DrawerNextRow | ActionId::DrawerPrevRow => KeyScope::DrawerRowSwitch,
            ActionId::VimcpSelectLinear
            | ActionId::VimcpSelectBlock
            | ActionId::VimcpYank => KeyScope::Vimcp,
            ActionId::SplitHorizontal
            | ActionId::SplitVertical
            | ActionId::SplitFocusLeft
            | ActionId::SplitFocusDown
            | ActionId::SplitFocusUp
            | ActionId::SplitFocusRight
            | ActionId::SplitRename
            | ActionId::SplitClose
            | ActionId::SplitYankPi => KeyScope::SplitPrefix,
            ActionId::NavLeft
            | ActionId::NavRight
            | ActionId::NavDown
            | ActionId::NavUp
            | ActionId::NavBack
            | ActionId::JumpWorkspace
            | ActionId::JumpPane
            | ActionId::JumpVisits
            | ActionId::ItemRaise
            | ActionId::ItemLower
            | ActionId::NavTabNew
            | ActionId::NavTabClose
            | ActionId::NavTabPrev
            | ActionId::NavTabNext
            | ActionId::NavReprPrev
            | ActionId::NavReprNext
            | ActionId::NavAdd
            | ActionId::NavRename
            | ActionId::NavRemove
            | ActionId::NavStop
            | ActionId::NavEnter
            | ActionId::NavMark
            | ActionId::NavCut
            | ActionId::NavCopy
            | ActionId::NavPasteAfter
            | ActionId::NavPasteBefore
            | ActionId::NavMerge
            | ActionId::NavSearch
            | ActionId::DetachClient
            | ActionId::QuitCatalog => KeyScope::Navigate,
            _ => KeyScope::Global,
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            ActionId::NormalMode => "Switch to Normal mode (double/hold opens navigation)",
            ActionId::InsertMode => "Return to Insert mode",
            ActionId::RawEscape => "Send raw Escape without switching modes",
            ActionId::PassThrough => "Toggle reserved pass-through mode",
            ActionId::Help => "Open shortcut help (? / live filter)",
            ActionId::ConfigEditor => "Open global decoration in private fullscreen editor",
            ActionId::SplitPrefix => "Enter split command prefix",
            ActionId::Fullscreen => "Toggle viewer-local pane fullscreen",
            ActionId::DetachPane => "Detach focused pane from split into standalone frame",
            ActionId::Panel => "Toggle top navigation panel",
            ActionId::Container(Edge::Top) => "Toggle top drawer (navigation)",
            ActionId::Container(Edge::Bottom) => "Toggle bottom drawer (visits)",
            ActionId::Container(Edge::Left) => "Toggle left drawer (notifications)",
            ActionId::Container(Edge::Right) => "Toggle right drawer (ls-all)",
            ActionId::NavNative => "Open direct fullscreen native navigation",
            ActionId::NavFs => "Open direct fullscreen fs folder-tree navigation",
            ActionId::NavLsAll => "Open direct fullscreen ls-all list",
            ActionId::NavVisits => "Open direct fullscreen visits history",
            ActionId::GlobalSearch => "Open 3-column global search popup",
            ActionId::Vimcp => "Freeze composed view in Vimcp copy mode",
            ActionId::VimcpBlock => "Freeze composed view with rectangular selection",
            ActionId::VimcpTerminal => "Freeze focused terminal + 10,000-row scrollback",
            ActionId::ScrollUp => "Scroll terminal history up",
            ActionId::ScrollDown => "Scroll terminal history down",
            ActionId::SplitHorizontal => "Split focused pane horizontally",
            ActionId::SplitVertical => "Split focused pane vertically",
            ActionId::SplitFocusLeft => "Focus split pane to the left",
            ActionId::SplitFocusDown => "Focus split pane below",
            ActionId::SplitFocusUp => "Focus split pane above",
            ActionId::SplitFocusRight => "Focus split pane to the right",
            ActionId::SplitRename => "Rename focused pane",
            ActionId::SplitClose => "Close focused pane",
            ActionId::SplitYankPi => "Copy saved Pi session UUID via OSC 52",
            ActionId::NavLeft => "Move cursor left",
            ActionId::NavRight => "Move cursor right",
            ActionId::NavDown => "Move cursor down",
            ActionId::NavUp => "Move cursor up",
            ActionId::NavBack => "Close or cancel current overlay",
            ActionId::NavRestart => "Restart stopped or exited terminal",
            ActionId::DrawerNextRow => "Focus next drawer row",
            ActionId::DrawerPrevRow => "Focus previous drawer row",
            ActionId::JumpWorkspace => "Focus workspace column",
            ActionId::JumpPane => "Focus pane column",
            ActionId::JumpVisits => "Open visits",
            ActionId::ItemRaise => "Move item earlier",
            ActionId::ItemLower => "Move item later",
            ActionId::NavTabNew => "New navigation tab",
            ActionId::NavTabClose => "Close navigation tab",
            ActionId::NavTabPrev => "Previous navigation tab",
            ActionId::NavTabNext => "Next navigation tab",
            ActionId::NavReprPrev => "Previous navigation representation",
            ActionId::NavReprNext => "Next navigation representation",
            ActionId::NavAdd => "Add cascading child levels down to shell",
            ActionId::NavRename => "Rename item",
            ActionId::NavRemove => "Remove item (cascading empty groups)",
            ActionId::NavStop => "Stop terminal process",
            ActionId::NavEnter => "Enter item or restart stopped/exited terminal",
            ActionId::NavMark => "Toggle sibling selection mark",
            ActionId::NavCut => "Cut item(s) to shared shelf",
            ActionId::NavCopy => "Copy item(s) to shared shelf",
            ActionId::NavPasteAfter => "Paste shelf item(s) after cursor",
            ActionId::NavPasteBefore => "Paste shelf item(s) before cursor",
            ActionId::NavMerge => "Merge pane into another pane's split",
            ActionId::NavSearch => "Live fuzzy navigation search",
            ActionId::DetachClient => "Detach this viewer client",
            ActionId::QuitCatalog => "Stop the entire catalog and all sessions",
            ActionId::VimcpSelectLinear => "Select linear text in Vimcp",
            ActionId::VimcpSelectBlock => "Select rectangular block in Vimcp",
            ActionId::VimcpYank => "Copy Vimcp selection via OSC 52",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorConfig {
    pub program: String,
    pub args: Vec<String>,
    pub shell: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        let program = std::env::var("VISUAL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "vi".to_string());
        Self {
            program,
            args: Vec::new(),
            shell: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GesturesConfig {
    pub double_escape_ms: u32, // 0..=60000
    pub hold_escape_ms: u32,   // 0..=60000
}

impl Default for GesturesConfig {
    fn default() -> Self {
        Self {
            double_escape_ms: 300,
            hold_escape_ms: 600,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MousePolicy {
    Selection,
    Outer,
}

impl MousePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            MousePolicy::Selection => "selection",
            MousePolicy::Outer => "outer",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "selection" => Ok(MousePolicy::Selection),
            "outer" => Ok(MousePolicy::Outer),
            other => Err(format!("invalid mouse policy '{other}' (expected selection | outer)")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconSet {
    Nerd,
    Plain,
}

impl IconSet {
    pub fn as_str(self) -> &'static str {
        match self {
            IconSet::Nerd => "nerd",
            IconSet::Plain => "plain",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "nerd" => Ok(IconSet::Nerd),
            "plain" => Ok(IconSet::Plain),
            other => Err(format!("invalid icons '{other}' (expected nerd | plain)")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeConfig {
    pub accent: Color,
    pub active: Color,
    pub muted: Color,
    pub notice: Color,
    pub error: Color,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            accent: Color::Blue,
            active: Color::Green,
            muted: Color::DarkGray,
            notice: Color::Yellow,
            error: Color::Red,
        }
    }
}

pub fn parse_ratatui_color(raw: &str) -> Result<Color, String> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("invalid hex color '{raw}' (expected #rrggbb)"));
        }
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap();
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap();
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap();
        return Ok(Color::Rgb(r, g, b));
    }
    match s.to_ascii_lowercase().as_str() {
        "black" => Ok(Color::Black),
        "red" => Ok(Color::Red),
        "green" => Ok(Color::Green),
        "yellow" => Ok(Color::Yellow),
        "blue" => Ok(Color::Blue),
        "magenta" => Ok(Color::Magenta),
        "cyan" => Ok(Color::Cyan),
        "gray" | "grey" => Ok(Color::Gray),
        "darkgray" | "darkgrey" | "dark-gray" => Ok(Color::DarkGray),
        "lightred" | "light-red" => Ok(Color::LightRed),
        "lightgreen" | "light-green" => Ok(Color::LightGreen),
        "lightyellow" | "light-yellow" => Ok(Color::LightYellow),
        "lightblue" | "light-blue" => Ok(Color::LightBlue),
        "lightmagenta" | "light-magenta" => Ok(Color::LightMagenta),
        "lightcyan" | "light-cyan" => Ok(Color::LightCyan),
        "white" => Ok(Color::White),
        "reset" => Ok(Color::Reset),
        _ => Err(format!("unknown color '{raw}'")),
    }
}

pub fn format_ratatui_color(c: Color) -> String {
    match c {
        Color::Black => "black".to_string(),
        Color::Red => "red".to_string(),
        Color::Green => "green".to_string(),
        Color::Yellow => "yellow".to_string(),
        Color::Blue => "blue".to_string(),
        Color::Magenta => "magenta".to_string(),
        Color::Cyan => "cyan".to_string(),
        Color::Gray => "gray".to_string(),
        Color::DarkGray => "darkgray".to_string(),
        Color::LightRed => "lightred".to_string(),
        Color::LightGreen => "lightgreen".to_string(),
        Color::LightYellow => "lightyellow".to_string(),
        Color::LightBlue => "lightblue".to_string(),
        Color::LightMagenta => "lightmagenta".to_string(),
        Color::LightCyan => "lightcyan".to_string(),
        Color::White => "white".to_string(),
        Color::Rgb(r, g, b) => format!("#{:02x}{:02x}{:02x}", r, g, b),
        _ => "reset".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDecl {
    pub layer: DecorationLayerKind,
    pub raw_path: String,
    pub resolved_path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct PartialDecorationLayer {
    pub editor: Option<EditorConfig>,
    pub keys: BTreeMap<ActionId, Vec<KeyChord>>,
    pub commands: Option<BTreeMap<ActionId, Vec<String>>>,
    pub pi_adapter_commands: Vec<String>,
    pub double_escape_ms: Option<u32>,
    pub hold_escape_ms: Option<u32>,
    pub native_columns: Option<[u16; 5]>,
    pub mouse: Option<MousePolicy>,
    pub theme_accent: Option<Color>,
    pub theme_active: Option<Color>,
    pub theme_muted: Option<Color>,
    pub theme_notice: Option<Color>,
    pub theme_error: Option<Color>,
    pub icons: Option<IconSet>,
    pub plugins: Vec<PluginDecl>,
}

#[derive(Debug, Clone)]
pub struct EffectiveDecoration {
    pub editor: EditorConfig,
    pub keys: BTreeMap<ActionId, Vec<KeyChord>>,
    pub commands: BTreeMap<ActionId, Vec<String>>, // action -> plain executable names in session bin/
    pub pi_adapter_commands: BTreeSet<String>,     // extra `adapter=pi` commands besides `pi`/`noopi`
    pub gestures: GesturesConfig,
    pub native_columns: [u16; 5],
    pub mouse: MousePolicy,
    pub theme: ThemeConfig,
    pub icons: IconSet,
    pub plugins: Vec<PluginDecl>,
}

impl Default for EffectiveDecoration {
    fn default() -> Self {
        let mut commands = BTreeMap::new();
        commands.insert(ActionId::Panel, vec!["t".to_string()]);
        Self {
            editor: EditorConfig::default(),
            keys: default_keybindings(),
            commands,
            pi_adapter_commands: BTreeSet::new(),
            gestures: GesturesConfig::default(),
            native_columns: [2, 3, 4, 5, 10],
            mouse: MousePolicy::Selection,
            theme: ThemeConfig::default(),
            icons: IconSet::Plain,
            plugins: Vec::new(),
        }
    }
}

pub fn default_keybindings() -> BTreeMap<ActionId, Vec<KeyChord>> {
    let mut m = BTreeMap::new();
    let parse_vec = |strs: &[&str]| -> Vec<KeyChord> {
        strs.iter().map(|s| KeyChord::parse(s).unwrap()).collect()
    };
    m.insert(ActionId::NormalMode, parse_vec(&["ctrl-alt-backspace"]));
    m.insert(ActionId::InsertMode, parse_vec(&["ctrl-alt-i"]));
    m.insert(ActionId::RawEscape, parse_vec(&["alt-esc"]));
    m.insert(ActionId::PassThrough, vec![KeyChord::reserved_passthrough()]);
    m.insert(ActionId::Help, parse_vec(&["?"]));
    m.insert(ActionId::ConfigEditor, parse_vec(&["ctrl-alt-,"]));
    m.insert(ActionId::SplitPrefix, parse_vec(&["ctrl-alt-p"]));
    m.insert(ActionId::Fullscreen, parse_vec(&["ctrl-alt-enter"]));
    m.insert(ActionId::DetachPane, parse_vec(&["ctrl-alt-m"]));
    m.insert(ActionId::Panel, parse_vec(&["ctrl-alt-super-space"]));
    m.insert(ActionId::Container(Edge::Top), parse_vec(&["ctrl-alt-k"]));
    m.insert(ActionId::Container(Edge::Bottom), parse_vec(&["ctrl-alt-j"]));
    m.insert(ActionId::Container(Edge::Left), parse_vec(&["ctrl-alt-h"]));
    m.insert(ActionId::Container(Edge::Right), parse_vec(&["ctrl-alt-l"]));
    m.insert(ActionId::NavNative, parse_vec(&["ctrl-alt-t"]));
    m.insert(ActionId::NavFs, parse_vec(&["ctrl-alt-f"]));
    m.insert(ActionId::NavLsAll, parse_vec(&["ctrl-alt-\\"]));
    m.insert(ActionId::NavVisits, parse_vec(&["ctrl-alt-b"]));
    m.insert(ActionId::GlobalSearch, parse_vec(&["ctrl-alt-/"]));
    m.insert(ActionId::Vimcp, parse_vec(&["ctrl-alt-v"]));
    m.insert(ActionId::VimcpBlock, parse_vec(&["ctrl-alt-shift-v"]));
    m.insert(ActionId::VimcpTerminal, parse_vec(&["ctrl-alt-super-v"]));
    m.insert(ActionId::ScrollUp, parse_vec(&["ctrl-alt-pageup"]));
    m.insert(ActionId::ScrollDown, parse_vec(&["ctrl-alt-pagedown"]));

    // Split-prefix defaults
    m.insert(ActionId::SplitHorizontal, parse_vec(&["s"]));
    m.insert(ActionId::SplitVertical, parse_vec(&["v"]));
    m.insert(ActionId::SplitFocusLeft, parse_vec(&["h", "left"]));
    m.insert(ActionId::SplitFocusDown, parse_vec(&["j", "down"]));
    m.insert(ActionId::SplitFocusUp, parse_vec(&["k", "up"]));
    m.insert(ActionId::SplitFocusRight, parse_vec(&["l", "right"]));
    m.insert(ActionId::SplitRename, parse_vec(&["r"]));
    m.insert(ActionId::SplitClose, parse_vec(&["x"]));
    m.insert(ActionId::SplitYankPi, parse_vec(&["y"]));

    // Navigation defaults
    m.insert(ActionId::NavTabNew, parse_vec(&["t"]));
    m.insert(ActionId::NavTabClose, parse_vec(&["T"]));
    m.insert(ActionId::NavTabPrev, parse_vec(&["{", "alt-left"]));
    m.insert(ActionId::NavTabNext, parse_vec(&["}", "alt-right"]));
    m.insert(ActionId::NavReprPrev, parse_vec(&["["]));
    m.insert(ActionId::NavReprNext, parse_vec(&["]"]));
    m.insert(ActionId::NavAdd, parse_vec(&["a"]));
    m.insert(ActionId::NavRename, parse_vec(&["r"]));
    m.insert(ActionId::NavRemove, parse_vec(&["x"]));
    m.insert(ActionId::NavStop, parse_vec(&["s"]));
    m.insert(ActionId::NavEnter, parse_vec(&["enter"]));
    m.insert(ActionId::NavMark, parse_vec(&["space"]));
    m.insert(ActionId::NavCut, parse_vec(&["d"]));
    m.insert(ActionId::NavCopy, parse_vec(&["y"]));
    m.insert(ActionId::NavPasteAfter, parse_vec(&["p"]));
    m.insert(ActionId::NavPasteBefore, parse_vec(&["P"]));
    m.insert(ActionId::NavMerge, parse_vec(&["m"]));
    m.insert(ActionId::NavSearch, parse_vec(&["/"]));
    m.insert(ActionId::DetachClient, parse_vec(&["q"]));
    m.insert(ActionId::QuitCatalog, parse_vec(&["Q"]));
    m
}

impl EffectiveDecoration {
    pub fn apply_layer(&mut self, layer: &PartialDecorationLayer) -> Result<(), String> {
        if let Some(ref ed) = layer.editor {
            self.editor = ed.clone();
        }
        for (action, chords) in &layer.keys {
            if *action == ActionId::PassThrough && chords != &[KeyChord::reserved_passthrough()] {
                return Err("ctrl-alt-space is reserved for pass-through and cannot be rebound".to_string());
            }
            self.keys.insert(action.clone(), chords.clone());
        }
        if let Some(ref cmds) = layer.commands {
            for (act, names) in cmds {
                self.commands.insert(act.clone(), names.clone());
            }
        }
        for pi_cmd in &layer.pi_adapter_commands {
            self.pi_adapter_commands.insert(pi_cmd.clone());
        }
        if let Some(d) = layer.double_escape_ms {
            self.gestures.double_escape_ms = d;
        }
        if let Some(h) = layer.hold_escape_ms {
            self.gestures.hold_escape_ms = h;
        }
        if let Some(cols) = layer.native_columns {
            self.native_columns = cols;
        }
        if let Some(mouse) = layer.mouse {
            self.mouse = mouse;
        }
        if let Some(c) = layer.theme_accent {
            self.theme.accent = c;
        }
        if let Some(c) = layer.theme_active {
            self.theme.active = c;
        }
        if let Some(c) = layer.theme_muted {
            self.theme.muted = c;
        }
        if let Some(c) = layer.theme_notice {
            self.theme.notice = c;
        }
        if let Some(c) = layer.theme_error {
            self.theme.error = c;
        }
        if let Some(icons) = layer.icons {
            self.icons = icons;
        }
        for p in &layer.plugins {
            self.plugins.push(p.clone());
        }
        self.validate_conflicts()
    }

    pub fn validate_conflicts(&self) -> Result<(), String> {
        let reserved = KeyChord::reserved_passthrough();
        let mut by_scope: BTreeMap<KeyScope, BTreeMap<KeyChord, ActionId>> = BTreeMap::new();
        for (action, chords) in &self.keys {
            let scope = action.scope();
            for chord in chords {
                if *chord == reserved && *action != ActionId::PassThrough {
                    return Err(format!(
                        "key chord 'ctrl-alt-space' is reserved for pass-through, cannot bind to '{}'",
                        action.as_kdl_name()
                    ));
                }
                let scope_map = by_scope.entry(scope).or_default();
                if let Some(existing) = scope_map.get(chord) {
                    if existing != action {
                        return Err(format!(
                            "keybinding conflict in {:?} mode: '{}' is bound to both '{}' and '{}'",
                            scope,
                            chord.format_canonical(),
                            existing.as_kdl_name(),
                            action.as_kdl_name()
                        ));
                    }
                }
                scope_map.insert(chord.clone(), action.clone());
            }
        }

        // Command executable names must also not collide across distinct actions.
        let mut seen_cmds: BTreeMap<String, ActionId> = BTreeMap::new();
        for (act, names) in &self.commands {
            for name in names {
                if !is_plain_command_name(name) {
                    return Err(format!("invalid command executable name '{name}'"));
                }
                if let Some(prev) = seen_cmds.get(name) {
                    if prev != act {
                        return Err(format!(
                            "command name '{name}' conflicts between '{}' and '{}'",
                            prev.as_kdl_name(),
                            act.as_kdl_name()
                        ));
                    }
                }
                seen_cmds.insert(name.clone(), act.clone());
            }
        }
        Ok(())
    }

    pub fn match_action(&self, scope: KeyScope, chord: &KeyChord) -> Option<ActionId> {
        for (action, chords) in &self.keys {
            if action.scope() == scope && chords.contains(chord) {
                return Some(action.clone());
            }
        }
        None
    }

    pub fn command_action(&self, name: &str) -> Option<ActionId> {
        for (act, names) in &self.commands {
            if names.iter().any(|n| n == name) {
                return Some(act.clone());
            }
        }
        None
    }

    pub fn format_kdl(&self) -> String {
        let mut s = String::new();
        let _ = write!(s, "editor {}", kdl_quote(&self.editor.program));
        for arg in &self.editor.args {
            let _ = write!(s, " {}", kdl_quote(arg));
        }
        if self.editor.shell {
            let _ = write!(s, " shell={}", kdl_bool(true));
        }
        let _ = writeln!(s);
        let _ = writeln!(
            s,
            "gestures double-escape-ms={} hold-escape-ms={}",
            self.gestures.double_escape_ms, self.gestures.hold_escape_ms
        );
        let [c0, c1, c2, c3, c4] = self.native_columns;
        let _ = writeln!(s, "native-columns {c0} {c1} {c2} {c3} {c4}");
        let _ = writeln!(s, "mouse {}", kdl_quote(self.mouse.as_str()));
        let _ = writeln!(
            s,
            "theme accent={} active={} muted={} notice={} error={}",
            kdl_quote(&format_ratatui_color(self.theme.accent)),
            kdl_quote(&format_ratatui_color(self.theme.active)),
            kdl_quote(&format_ratatui_color(self.theme.muted)),
            kdl_quote(&format_ratatui_color(self.theme.notice)),
            kdl_quote(&format_ratatui_color(self.theme.error)),
        );
        let _ = writeln!(s, "icons {}", kdl_quote(self.icons.as_str()));

        let _ = writeln!(s, "commands {{");
        for (act, names) in &self.commands {
            if names.is_empty() {
                let _ = writeln!(s, "    {}", kdl_quote(act.as_kdl_name()));
            } else {
                let _ = write!(s, "    {}", kdl_quote(act.as_kdl_name()));
                for n in names {
                    let _ = write!(s, " {}", kdl_quote(n));
                }
                let _ = writeln!(s);
            }
        }
        let _ = writeln!(s, "}}");

        for cmd in &self.pi_adapter_commands {
            let _ = writeln!(s, "command {} adapter=\"pi\"", kdl_quote(cmd));
        }

        let _ = writeln!(s, "keys {{");
        for (act, chords) in &self.keys {
            let _ = write!(s, "    {}", kdl_quote(act.as_kdl_name()));
            for ch in chords {
                let _ = write!(s, " {}", kdl_quote(&ch.format_canonical()));
            }
            let _ = writeln!(s);
        }
        let _ = writeln!(s, "}}");

        for p in &self.plugins {
            let _ = writeln!(s, "plugin {}", kdl_quote(&p.raw_path));
        }
        s
    }
}

pub fn starter_decoration_kdl() -> String {
    EffectiveDecoration::default().format_kdl()
}

pub fn parse_decoration_layer(
    src: &str,
    kind: DecorationLayerKind,
    declaring_file: &Path,
) -> Result<PartialDecorationLayer, String> {
    let doc = parse_kdl_v2_or_v1(src)?;
    let base_dir = declaring_file
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let mut out = PartialDecorationLayer::default();

    for node in doc.nodes() {
        match node.name().value() {
            "editor" => {
                if kind != DecorationLayerKind::Global {
                    return Err("`editor` may only be declared in the global decoration layer".to_string());
                }
                let mut pos = positional_entries(node);
                let program = pos
                    .next()
                    .and_then(entry_str)
                    .ok_or_else(|| "`editor` requires a program name string".to_string())?
                    .to_string();
                if program.trim().is_empty() {
                    return Err("`editor` program must not be empty".to_string());
                }
                let mut args = Vec::new();
                for e in pos {
                    let s = entry_str(e)
                        .ok_or_else(|| "`editor` arguments must be strings".to_string())?;
                    args.push(s.to_string());
                }
                let shell = prop_bool(node, "shell").unwrap_or(false);
                out.editor = Some(EditorConfig {
                    program,
                    args,
                    shell,
                });
            }
            "keys" => {
                let ch = node
                    .children()
                    .ok_or_else(|| "`keys` requires a `{ ... }` block".to_string())?;
                parse_keys_block(ch.nodes(), &mut out.keys)?;
            }
            "commands" => {
                let ch = node
                    .children()
                    .ok_or_else(|| "`commands` requires a `{ ... }` block".to_string())?;
                let map = out.commands.get_or_insert_with(BTreeMap::new);
                for cn in ch.nodes() {
                    if cn.name().value() == "command" {
                        parse_single_command_node(cn, &mut out.pi_adapter_commands)?;
                        continue;
                    }
                    let act = ActionId::parse(cn.name().value())?;
                    let mut names = Vec::new();
                    for e in positional_entries(cn) {
                        let n = entry_str(e)
                            .ok_or_else(|| "command executable names must be strings".to_string())?;
                        if !is_plain_command_name(n) {
                            return Err(format!(
                                "command '{n}' must be a plain executable name without path separators"
                            ));
                        }
                        names.push(n.to_string());
                    }
                    map.insert(act, names);
                }
            }
            "command" => {
                parse_single_command_node(node, &mut out.pi_adapter_commands)?;
            }
            "gestures" => {
                if let Some(d) = prop_i64(node, "double-escape-ms") {
                    if !(0..=60000).contains(&d) {
                        return Err(format!(
                            "gestures double-escape-ms={d} out of valid range 0..=60000"
                        ));
                    }
                    out.double_escape_ms = Some(d as u32);
                }
                if let Some(h) = prop_i64(node, "hold-escape-ms") {
                    if !(0..=60000).contains(&h) {
                        return Err(format!(
                            "gestures hold-escape-ms={h} out of valid range 0..=60000"
                        ));
                    }
                    out.hold_escape_ms = Some(h as u32);
                }
            }
            "native-columns" => {
                let vals: Result<Vec<i64>, String> = positional_entries(node)
                    .map(|e| {
                        entry_i64(e)
                            .ok_or_else(|| "`native-columns` requires 5 positive integers".to_string())
                    })
                    .collect();
                let vals = vals?;
                if vals.len() != 5 || vals.iter().any(|&v| !(1..=1000).contains(&v)) {
                    return Err(
                        "`native-columns` requires exactly 5 positive integers (e.g. `native-columns 2 3 4 5 10`)"
                            .to_string(),
                    );
                }
                out.native_columns = Some([
                    vals[0] as u16,
                    vals[1] as u16,
                    vals[2] as u16,
                    vals[3] as u16,
                    vals[4] as u16,
                ]);
            }
            "mouse" => {
                let val = positional_entries(node)
                    .next()
                    .and_then(entry_str)
                    .ok_or_else(|| "`mouse` requires `selection` or `outer`".to_string())?;
                out.mouse = Some(MousePolicy::parse(val)?);
            }
            "theme" => {
                for entry in node.entries() {
                    let Some(prop) = entry.name().map(|i| i.value()) else {
                        return Err("`theme` properties must be named (accent, active, muted, notice, error)".to_string());
                    };
                    let val = entry_str(entry)
                        .ok_or_else(|| format!("theme property '{prop}' must be a color name or \"#rrggbb\""))?;
                    let color = parse_ratatui_color(val)?;
                    match prop {
                        "accent" => out.theme_accent = Some(color),
                        "active" => out.theme_active = Some(color),
                        "muted" => out.theme_muted = Some(color),
                        "notice" => out.theme_notice = Some(color),
                        "error" => out.theme_error = Some(color),
                        other => return Err(format!("unknown theme color slot '{other}'")),
                    }
                }
            }
            "icons" => {
                let val = positional_entries(node)
                    .next()
                    .and_then(entry_str)
                    .ok_or_else(|| "`icons` requires `nerd` or `plain`".to_string())?;
                out.icons = Some(IconSet::parse(val)?);
            }
            "plugin" => {
                let raw = positional_entries(node)
                    .next()
                    .and_then(entry_str)
                    .ok_or_else(|| "`plugin` requires a path string".to_string())?;
                if raw.trim().is_empty() {
                    return Err("`plugin` path must not be empty".to_string());
                }
                let resolved = expand_path(raw, base_dir);
                out.plugins.push(PluginDecl {
                    layer: kind,
                    raw_path: raw.to_string(),
                    resolved_path: resolved,
                });
            }
            other => {
                return Err(format!("unknown decoration directive '{other}'"));
            }
        }
    }

    // Validate layer-local key conflicts too by testing on a fresh EffectiveDecoration.
    let mut probe = EffectiveDecoration::default();
    probe.apply_layer(&out)?;

    Ok(out)
}

fn parse_single_command_node(node: &KdlNode, pi_cmds: &mut Vec<String>) -> Result<(), String> {
    let name = positional_entries(node)
        .next()
        .and_then(entry_str)
        .ok_or_else(|| "`command` requires an executable name".to_string())?;
    if !is_plain_command_name(name) {
        return Err(format!("invalid command executable name '{name}'"));
    }
    let adapter = prop_str(node, "adapter").unwrap_or("");
    if adapter == "pi" {
        pi_cmds.push(name.to_string());
        Ok(())
    } else {
        Err(format!(
            "unsupported command adapter '{adapter}' for '{name}' (expected adapter=\"pi\")"
        ))
    }
}

fn parse_keys_block(
    nodes: &[KdlNode],
    out: &mut BTreeMap<ActionId, Vec<KeyChord>>,
) -> Result<(), String> {
    let mut seen_in_block: BTreeMap<(KeyScope, KeyChord), ActionId> = BTreeMap::new();
    for kn in nodes {
        let act = ActionId::parse(kn.name().value())?;
        let mut chords = Vec::new();
        for e in positional_entries(kn) {
            let s = entry_str(e)
                .ok_or_else(|| format!("key chord for '{}' must be a string", kn.name().value()))?;
            let chord = KeyChord::parse(s)?;
            if chord == KeyChord::reserved_passthrough() && act != ActionId::PassThrough {
                return Err("ctrl-alt-space is reserved for pass-through".to_string());
            }
            if let Some(prev) = seen_in_block.get(&(act.scope(), chord.clone())) {
                if *prev != act {
                    return Err(format!(
                        "keybinding conflict: '{}' bound to both '{}' and '{}'",
                        chord.format_canonical(),
                        prev.as_kdl_name(),
                        act.as_kdl_name()
                    ));
                }
            }
            seen_in_block.insert((act.scope(), chord.clone()), act.clone());
            if !chords.contains(&chord) {
                chords.push(chord);
            }
        }
        // Note: empty `chords` disables the action!
        out.insert(act, chords);
    }
    Ok(())
}

// ---------- Numbered History Snapshots (`<file>.history/`) & Rollback ----------

#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub layer: PartialDecorationLayer,
    pub revision: Option<u32>,
    pub source_text: String,
}

fn list_valid_snapshots(
    file: &Path,
    kind: DecorationLayerKind,
) -> Vec<(u32, PathBuf, String, PartialDecorationLayer)> {
    let hist_dir = history_dir_for(file);
    let Ok(entries) = fs::read_dir(&hist_dir) else {
        return Vec::new();
    };
    let mut raw_revs: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if path.extension().and_then(|e| e.to_str()) != Some("kdl") {
            continue;
        }
        if let Ok(rev) = stem.parse::<u32>() {
            raw_revs.push((rev, path));
        }
    }
    raw_revs.sort_by_key(|(rev, _)| *rev);
    let mut valid = Vec::new();
    for (rev, path) in raw_revs {
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(parsed) = parse_decoration_layer(&content, kind, file) {
                valid.push((rev, path, content, parsed));
            }
        }
    }
    valid
}

/// Validates and snapshots a static decoration file (`global` or `profile`) into `<file>.history/`.
/// If newer snapshots were deleted without modifying `<file>`, rolls back to the highest valid snapshot!
pub fn load_static_layer_with_history<V>(
    file: &Path,
    kind: DecorationLayerKind,
    strict_check: bool,
    mut extra_validator: V,
) -> Result<SnapshotResult, String>
where
    V: FnMut(&PartialDecorationLayer) -> Result<(), String>,
{
    let hist_dir = history_dir_for(file);
    let marker_path = hist_dir.join(".ingested");
    let valid_snaps = list_valid_snapshots(file, kind);

    if !file.exists() {
        if let Some((rev, _, text, layer)) = valid_snaps.into_iter().last() {
            extra_validator(&layer)?;
            return Ok(SnapshotResult {
                layer,
                revision: Some(rev),
                source_text: text,
            });
        }
        return Ok(SnapshotResult {
            layer: PartialDecorationLayer::default(),
            revision: None,
            source_text: String::new(),
        });
    }

    let disk_text = fs::read_to_string(file)
        .map_err(|e| format!("failed reading '{}': {e}", file.display()))?;
    let prev_ingested = fs::read_to_string(&marker_path).ok();

    // If `<file>` itself wasn't modified since last ingestion, use the highest valid revision
    // currently in `<file>.history/` (supporting rollback when newer snapshots are deleted!).
    if prev_ingested.as_deref() == Some(disk_text.as_str()) {
        if let Some((rev, _, snap_text, layer)) = valid_snaps.last() {
            if extra_validator(layer).is_ok() {
                return Ok(SnapshotResult {
                    layer: layer.clone(),
                    revision: Some(*rev),
                    source_text: snap_text.clone(),
                });
            }
        }
    }

    // Otherwise `<file>` was newly created or edited: validate it!
    match parse_decoration_layer(&disk_text, kind, file)
        .and_then(|layer| extra_validator(&layer).map(|()| layer))
    {
        Ok(layer) => {
            let highest = valid_snaps.last();
            let next_rev = if let Some((rev, _, last_text, _)) = highest {
                if last_text == &disk_text {
                    let _ = atomic_write_0600(&marker_path, disk_text.as_bytes());
                    return Ok(SnapshotResult {
                        layer,
                        revision: Some(*rev),
                        source_text: disk_text,
                    });
                }
                rev + 1
            } else {
                1
            };
            fs::create_dir_all(&hist_dir)
                .map_err(|e| format!("failed creating '{}': {e}", hist_dir.display()))?;
            let snap_path = hist_dir.join(format!("{next_rev:04}.kdl"));
            atomic_write_0600(&snap_path, disk_text.as_bytes())
                .map_err(|e| format!("failed writing snapshot '{}': {e}", snap_path.display()))?;
            let _ = atomic_write_0600(&marker_path, disk_text.as_bytes());
            Ok(SnapshotResult {
                layer,
                revision: Some(next_rev),
                source_text: disk_text,
            })
        }
        Err(err) => {
            if strict_check {
                Err(format!("in '{}': {err}", file.display()))
            } else if let Some((rev, _, snap_text, layer)) = valid_snaps.into_iter().last() {
                Ok(SnapshotResult {
                    layer,
                    revision: Some(rev),
                    source_text: snap_text,
                })
            } else {
                Err(format!("in '{}': {err}", file.display()))
            }
        }
    }
}
