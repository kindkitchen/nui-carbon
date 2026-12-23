use crate::decoration::KeyBase;
use crate::ipc::ClientEvent;
use crate::key_encode::{TtyInputParser, WireKeyEvent, WireKeyKind};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, Paragraph};
use ratatui::Terminal;
use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltReplCommand {
    Attach(Option<String>),
    List,
    Reload,
    ConfigPath,
    ConfigShow,
    ConfigInit { apply: bool },
    ConfigCheck,
    Skill,
    PiExtension,
    Kill { apply: bool },
    Install { version: Option<String>, apply: bool },
    Update { version: Option<String>, apply: bool },
    Uninstall { apply: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplChoice {
    Attach,
    List,
    Reload,
    ConfigPath,
    ConfigShow,
    ConfigInitObserve,
    ConfigInitApply,
    ConfigCheck,
    Skill,
    PiExtension,
    KillObserve,
    KillApply,
    InstallObserve,
    InstallApply,
    UpdateObserve,
    UpdateApply,
    UninstallObserve,
    UninstallApply,
}

impl ReplChoice {
    const ALL: [ReplChoice; 18] = [
        ReplChoice::Attach,
        ReplChoice::List,
        ReplChoice::Reload,
        ReplChoice::ConfigPath,
        ReplChoice::ConfigShow,
        ReplChoice::ConfigInitObserve,
        ReplChoice::ConfigInitApply,
        ReplChoice::ConfigCheck,
        ReplChoice::Skill,
        ReplChoice::PiExtension,
        ReplChoice::KillObserve,
        ReplChoice::KillApply,
        ReplChoice::InstallObserve,
        ReplChoice::InstallApply,
        ReplChoice::UpdateObserve,
        ReplChoice::UpdateApply,
        ReplChoice::UninstallObserve,
        ReplChoice::UninstallApply,
    ];

    fn label(self) -> &'static str {
        match self {
            ReplChoice::Attach => "attach [<session>]        Connect to or create a session",
            ReplChoice::List => "list                      List sessions and connected clients",
            ReplChoice::Reload => "reload                    Validate and reload decoration & Lua plugins",
            ReplChoice::ConfigPath => "config path               Print resolved state and decoration paths",
            ReplChoice::ConfigShow => "config show               Print effective decoration KDL",
            ReplChoice::ConfigInitObserve => "config init               Preview starter decoration draft",
            ReplChoice::ConfigInitApply => "config init --apply       Create non-destructive starter decoration",
            ReplChoice::ConfigCheck => "config check              Validate syntax, key conflicts, and plugins",
            ReplChoice::Skill => "skill                     Print bundled agent skill Markdown",
            ReplChoice::PiExtension => "pi-extension              Print bundled TypeScript agent extension",
            ReplChoice::KillObserve => "kill                      Observe running catalog sessions/clients",
            ReplChoice::KillApply => "kill --apply              Stop all session owners and clients",
            ReplChoice::InstallObserve => "install [<version>]       Observe managed Cargo root installation",
            ReplChoice::InstallApply => "install [<version>] --apply  Install into managed Cargo root",
            ReplChoice::UpdateObserve => "update [<version>]        Observe update plan",
            ReplChoice::UpdateApply => "update [<version>] --apply   Install & verify before stopping servers",
            ReplChoice::UninstallObserve => "uninstall                 Observe full wipe plan",
            ReplChoice::UninstallApply => "uninstall --apply         Stop servers and wipe state/config/binary",
        }
    }

    fn optional_arg_prompt(self) -> Option<&'static str> {
        match self {
            ReplChoice::Attach => Some("Optional <session> name (empty for default):"),
            ReplChoice::InstallObserve
            | ReplChoice::InstallApply
            | ReplChoice::UpdateObserve
            | ReplChoice::UpdateApply => Some("Optional <version> (empty for current/latest):"),
            _ => None,
        }
    }

    fn build(self, arg: &str) -> BuiltReplCommand {
        let opt = (!arg.trim().is_empty()).then(|| arg.trim().to_string());
        match self {
            ReplChoice::Attach => BuiltReplCommand::Attach(opt),
            ReplChoice::List => BuiltReplCommand::List,
            ReplChoice::Reload => BuiltReplCommand::Reload,
            ReplChoice::ConfigPath => BuiltReplCommand::ConfigPath,
            ReplChoice::ConfigShow => BuiltReplCommand::ConfigShow,
            ReplChoice::ConfigInitObserve => BuiltReplCommand::ConfigInit { apply: false },
            ReplChoice::ConfigInitApply => BuiltReplCommand::ConfigInit { apply: true },
            ReplChoice::ConfigCheck => BuiltReplCommand::ConfigCheck,
            ReplChoice::Skill => BuiltReplCommand::Skill,
            ReplChoice::PiExtension => BuiltReplCommand::PiExtension,
            ReplChoice::KillObserve => BuiltReplCommand::Kill { apply: false },
            ReplChoice::KillApply => BuiltReplCommand::Kill { apply: true },
            ReplChoice::InstallObserve => BuiltReplCommand::Install {
                version: opt,
                apply: false,
            },
            ReplChoice::InstallApply => BuiltReplCommand::Install {
                version: opt,
                apply: true,
            },
            ReplChoice::UpdateObserve => BuiltReplCommand::Update {
                version: opt,
                apply: false,
            },
            ReplChoice::UpdateApply => BuiltReplCommand::Update {
                version: opt,
                apply: true,
            },
            ReplChoice::UninstallObserve => BuiltReplCommand::Uninstall { apply: false },
            ReplChoice::UninstallApply => BuiltReplCommand::Uninstall { apply: true },
        }
    }

    fn preview_cli(self, arg: &str) -> String {
        let a = arg.trim();
        match self {
            ReplChoice::Attach => {
                if a.is_empty() {
                    "nui-carbon attach".to_string()
                } else {
                    format!("nui-carbon attach {a}")
                }
            }
            ReplChoice::List => "nui-carbon list".to_string(),
            ReplChoice::Reload => "nui-carbon reload".to_string(),
            ReplChoice::ConfigPath => "nui-carbon config path".to_string(),
            ReplChoice::ConfigShow => "nui-carbon config show".to_string(),
            ReplChoice::ConfigInitObserve => "nui-carbon config init".to_string(),
            ReplChoice::ConfigInitApply => "nui-carbon config init --apply".to_string(),
            ReplChoice::ConfigCheck => "nui-carbon config check".to_string(),
            ReplChoice::Skill => "nui-carbon skill".to_string(),
            ReplChoice::PiExtension => "nui-carbon pi-extension".to_string(),
            ReplChoice::KillObserve => "nui-carbon kill".to_string(),
            ReplChoice::KillApply => "nui-carbon kill --apply".to_string(),
            ReplChoice::InstallObserve => {
                if a.is_empty() {
                    "nui-carbon install".to_string()
                } else {
                    format!("nui-carbon install {a}")
                }
            }
            ReplChoice::InstallApply => {
                if a.is_empty() {
                    "nui-carbon install --apply".to_string()
                } else {
                    format!("nui-carbon install {a} --apply")
                }
            }
            ReplChoice::UpdateObserve => {
                if a.is_empty() {
                    "nui-carbon update".to_string()
                } else {
                    format!("nui-carbon update {a}")
                }
            }
            ReplChoice::UpdateApply => {
                if a.is_empty() {
                    "nui-carbon update --apply".to_string()
                } else {
                    format!("nui-carbon update {a} --apply")
                }
            }
            ReplChoice::UninstallObserve => "nui-carbon uninstall".to_string(),
            ReplChoice::UninstallApply => "nui-carbon uninstall --apply".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplStage {
    PickCommand,
    EditArg,
    ConfirmApply,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplStepOutcome {
    Continue,
    Quit,
    Execute(BuiltReplCommand),
}

#[derive(Debug, Clone)]
pub struct ReplState {
    pub cursor: usize,
    pub stage: ReplStage,
    pub arg_input: String,
}

impl Default for ReplState {
    fn default() -> Self {
        Self {
            cursor: 0,
            stage: ReplStage::PickCommand,
            arg_input: String::new(),
        }
    }
}

impl ReplState {
    fn selected_choice(&self) -> ReplChoice {
        ReplChoice::ALL[self.cursor.min(ReplChoice::ALL.len() - 1)]
    }

    pub fn handle_key(&mut self, kev: KeyEvent) -> ReplStepOutcome {
        if kev.kind == KeyEventKind::Release {
            return ReplStepOutcome::Continue;
        }
        if kev.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(kev.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            return ReplStepOutcome::Quit;
        }

        match self.stage {
            ReplStage::PickCommand => match kev.code {
                KeyCode::Esc | KeyCode::Char('q') => ReplStepOutcome::Quit,
                KeyCode::Down | KeyCode::Char('j') => {
                    self.cursor = (self.cursor + 1).min(ReplChoice::ALL.len() - 1);
                    ReplStepOutcome::Continue
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.cursor = self.cursor.saturating_sub(1);
                    ReplStepOutcome::Continue
                }
                KeyCode::Enter => {
                    self.arg_input.clear();
                    if self.selected_choice().optional_arg_prompt().is_some() {
                        self.stage = ReplStage::EditArg;
                    } else {
                        self.stage = ReplStage::ConfirmApply;
                    }
                    ReplStepOutcome::Continue
                }
                _ => ReplStepOutcome::Continue,
            },
            ReplStage::EditArg => match kev.code {
                KeyCode::Esc => {
                    self.stage = ReplStage::PickCommand;
                    ReplStepOutcome::Continue
                }
                KeyCode::Backspace => {
                    self.arg_input.pop();
                    ReplStepOutcome::Continue
                }
                KeyCode::Enter => {
                    self.stage = ReplStage::ConfirmApply;
                    ReplStepOutcome::Continue
                }
                KeyCode::Char(c)
                    if !kev.modifiers.contains(KeyModifiers::CONTROL)
                        && !kev.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.arg_input.push(c);
                    ReplStepOutcome::Continue
                }
                _ => ReplStepOutcome::Continue,
            },
            ReplStage::ConfirmApply => {
                // Requires EXPLICIT lowercase `y` (no Shift, no uppercase `Y`) at `Apply? (N/y)`!
                if kev.code == KeyCode::Char('y')
                    && !kev.modifiers.contains(KeyModifiers::SHIFT)
                    && !kev.modifiers.contains(KeyModifiers::CONTROL)
                    && !kev.modifiers.contains(KeyModifiers::ALT)
                {
                    let cmd = self.selected_choice().build(&self.arg_input);
                    ReplStepOutcome::Execute(cmd)
                } else {
                    // Any other key (`N`, `n`, `Y`, `Enter`, `Esc`) declines and returns to picker!
                    self.stage = ReplStage::PickCommand;
                    ReplStepOutcome::Continue
                }
            }
        }
    }
}

pub fn run_interactive_repl() -> Result<Option<BuiltReplCommand>, String> {
    enable_raw_mode().map_err(|e| format!("enable_raw_mode failed: {e}"))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)
        .map_err(|e| format!("EnterAlternateScreen failed: {e}"))?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal =
        Terminal::new(backend).map_err(|e| format!("ratatui Terminal init failed: {e}"))?;

    let mut state = ReplState::default();
    let mut parser = TtyInputParser::new();
    let mut raw_buf = [0u8; 256];
    let result = 'repl_loop: loop {
        terminal
            .draw(|f| {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(8), Constraint::Length(4)])
                    .split(f.area());

                let items: Vec<ListItem> = ReplChoice::ALL
                    .iter()
                    .enumerate()
                    .map(|(i, ch)| {
                        let style = if i == state.cursor {
                            Style::default()
                                .fg(Color::Black)
                                .bg(Color::Blue)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(Color::White)
                        };
                        let prefix = if i == state.cursor { "▸ " } else { "  " };
                        ListItem::new(Line::from(Span::styled(
                            format!("{prefix}{}", ch.label()),
                            style,
                        )))
                    })
                    .collect();

                let list = List::new(items).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Thick)
                        .border_style(Style::default().fg(Color::Blue))
                        .title(" nui-carbon --repl (j/k or arrows, Enter select, Esc back/quit) "),
                );
                f.render_widget(list, chunks[0]);

                let choice = state.selected_choice();
                let preview = choice.preview_cli(&state.arg_input);
                let bottom_text = match state.stage {
                    ReplStage::PickCommand => {
                        vec![
                            Line::from(format!("Command: {preview}")),
                            Line::from("Press Enter to configure / confirm."),
                        ]
                    }
                    ReplStage::EditArg => {
                        let prompt = choice.optional_arg_prompt().unwrap_or("Argument:");
                        vec![
                            Line::from(format!("{prompt} {}", state.arg_input)),
                            Line::from("Press Enter to continue, Esc to go back."),
                        ]
                    }
                    ReplStage::ConfirmApply => {
                        vec![
                            Line::from(format!("Ready: {preview}")),
                            Line::from(Span::styled(
                                "Apply? (N/y) ",
                                Style::default()
                                    .fg(Color::Yellow)
                                    .add_modifier(Modifier::BOLD),
                            )),
                        ]
                    }
                };
                let bottom = Paragraph::new(bottom_text).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::DarkGray)),
                );
                f.render_widget(bottom, chunks[1]);
            })
            .map_err(|e| format!("repl draw failed: {e}"))?;

        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = if parser.has_pending_esc() { 25 } else { 250 };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        let events = if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    libc::STDIN_FILENO,
                    raw_buf.as_mut_ptr().cast(),
                    raw_buf.len(),
                )
            };
            if n <= 0 {
                break 'repl_loop Ok(None);
            }
            parser.feed_bytes(&raw_buf[..n as usize])
        } else if rc == 0 && parser.has_pending_esc() {
            parser.flush_pending_esc()
        } else {
            Vec::new()
        };

        for cev in events {
            if let ClientEvent::Key(wkev) = cev {
                if let Some(kev) = wire_key_to_crossterm(&wkev) {
                    match state.handle_key(kev) {
                        ReplStepOutcome::Continue => {}
                        ReplStepOutcome::Quit => break 'repl_loop Ok(None),
                        ReplStepOutcome::Execute(cmd) => break 'repl_loop Ok(Some(cmd)),
                    }
                }
            }
        }
    };

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    result
}

fn wire_key_to_crossterm(w: &WireKeyEvent) -> Option<KeyEvent> {
    if w.kind == WireKeyKind::Release {
        return None;
    }
    let mut mods = KeyModifiers::empty();
    if w.chord.mods.ctrl {
        mods |= KeyModifiers::CONTROL;
    }
    if w.chord.mods.alt {
        mods |= KeyModifiers::ALT;
    }
    if w.chord.mods.shift {
        mods |= KeyModifiers::SHIFT;
    }
    let code = match w.chord.key {
        KeyBase::Esc => KeyCode::Esc,
        KeyBase::Enter => KeyCode::Enter,
        KeyBase::Backspace => KeyCode::Backspace,
        KeyBase::Up => KeyCode::Up,
        KeyBase::Down => KeyCode::Down,
        KeyBase::Left => KeyCode::Left,
        KeyBase::Right => KeyCode::Right,
        KeyBase::Space => KeyCode::Char(' '),
        KeyBase::Char(c) => {
            let actual = if w.chord.mods.shift && c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c
            };
            KeyCode::Char(actual)
        }
        _ => return None,
    };
    Some(KeyEvent::new(code, mods))
}
