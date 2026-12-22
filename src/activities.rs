use crate::model::{
    ActivityEvent, ActivityTarget, BuiltinActivity, CatalogActivities,
};
use crate::paths::{expand_path, ResolvedPaths};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const TOAST_DURATION: Duration = Duration::from_secs(8);
pub const MAX_NOTIFICATIONS_PER_CLIENT: usize = 50;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AgentOscPayload {
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(rename = "sessionId", alias = "session_id", default)]
    pub session_id: Option<String>,
    #[serde(rename = "sessionFile", alias = "session_file", default)]
    pub session_file: Option<String>,
    #[serde(rename = "sessionExists", alias = "session_exists", default)]
    pub session_exists: Option<bool>,
    #[serde(default)]
    pub aborted: bool,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default, alias = "excerpt")]
    pub answer: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NotificationEntry {
    pub session_id: String,
    pub pane_uid: Option<u64>,
    pub provider: String,
    pub prompt: String,
    pub answer: String,
}

#[derive(Debug, Clone)]
pub struct ActiveToast {
    pub entry: NotificationEntry,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct ActivityContext {
    pub session_id: Option<String>,
    pub pane_uid: Option<u64>,
    pub terminal_id: Option<String>,
    pub pi_command: Option<String>,
    pub pi_session_id: Option<String>,
    pub pi_session_file: Option<String>,
    pub settled: bool,
    pub aborted: bool,
    pub notice_title: Option<String>,
    pub notice_prompt: Option<String>,
    pub notice_answer: Option<String>,
}

#[derive(Debug, Default)]
pub struct ActivitySideEffects {
    pub show_welcome_on_pane: Option<u64>,
    pub refresh_git_status: bool,
    pub record_pi_session: Option<(String, String)>, // (pi_command, pi_session_id)
    pub broadcast_notification: Option<NotificationEntry>,
}

pub fn dispatch_catalog_activities(
    activities: &CatalogActivities,
    paths: &ResolvedPaths,
    event: ActivityEvent,
    ctx: &ActivityContext,
) -> ActivitySideEffects {
    let mut out = ActivitySideEffects::default();
    let base_dir = paths
        .global_state
        .parent()
        .unwrap_or_else(|| Path::new("."));

    for route in activities.routes_for(event) {
        match &route.target {
            ActivityTarget::Builtin(builtin) => match builtin {
                BuiltinActivity::Welcome => {
                    if event == ActivityEvent::PaneCreated {
                        out.show_welcome_on_pane = ctx.pane_uid;
                    }
                }
                BuiltinActivity::GitStatus => {
                    out.refresh_git_status = true;
                }
                BuiltinActivity::Vimcp => {}
                BuiltinActivity::Notification => {
                    if event == ActivityEvent::PiSession {
                        if ctx.settled && !ctx.aborted {
                            let prompt = ctx.notice_prompt.clone().unwrap_or_default();
                            let answer = ctx.notice_answer.clone().unwrap_or_default();
                            if !prompt.is_empty() || !answer.is_empty() {
                                out.broadcast_notification = Some(NotificationEntry {
                                    session_id: ctx.session_id.clone().unwrap_or_default(),
                                    pane_uid: ctx.pane_uid,
                                    provider: ctx
                                        .pi_command
                                        .clone()
                                        .unwrap_or_else(|| "pi".to_string()),
                                    prompt,
                                    answer,
                                });
                            }
                        }
                    } else if event == ActivityEvent::Notice {
                        let title = ctx.notice_title.clone().unwrap_or_default();
                        let body = ctx.notice_answer.clone().unwrap_or_default();
                        if !title.is_empty() || !body.is_empty() {
                            out.broadcast_notification = Some(NotificationEntry {
                                session_id: ctx.session_id.clone().unwrap_or_default(),
                                pane_uid: ctx.pane_uid,
                                provider: "notice".to_string(),
                                prompt: title,
                                answer: body,
                            });
                        }
                    }
                }
                BuiltinActivity::PiLastSessionByPane => {
                    if event == ActivityEvent::PiSession {
                        if let (Some(ref cmd), Some(ref sid)) =
                            (&ctx.pi_command, &ctx.pi_session_id)
                        {
                            let exists_on_disk = ctx
                                .pi_session_file
                                .as_deref()
                                .is_some_and(|p| Path::new(p).exists());
                            if exists_on_disk && !sid.trim().is_empty() {
                                out.record_pi_session = Some((cmd.clone(), sid.clone()));
                            }
                        }
                    }
                }
            },
            ActivityTarget::Script(raw_script) => {
                let script_path = expand_path(raw_script, base_dir);
                let state_env = paths.global_state.clone();
                let config_env = paths.config_dir.clone();
                let ev_str = event.as_str().to_string();
                let ctx_clone = ctx.clone();

                // Execute asynchronously without blocking later activities or the event loop.
                let _ = thread::Builder::new()
                    .name(format!("activity-{}", route.name))
                    .spawn(move || {
                        let mut cmd = Command::new(&script_path);
                        cmd.stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .env("NUI_CARBON_STATE", state_env)
                            .env("NUI_CARBON_CONFIG", config_env)
                            .env("NUI_CARBON_EVENT", ev_str);
                        if let Some(s) = ctx_clone.session_id {
                            cmd.env("NUI_CARBON_SESSION", s);
                        }
                        if let Some(p) = ctx_clone.pane_uid {
                            cmd.env("NUI_CARBON_PANE", p.to_string());
                        }
                        if let Some(t) = ctx_clone.terminal_id {
                            cmd.env("NUI_CARBON_TERMINAL", t);
                        }
                        if let Some(pc) = ctx_clone.pi_command {
                            cmd.env("NUI_CARBON_PI_COMMAND", pc);
                        }
                        if let Some(ps) = ctx_clone.pi_session_id {
                            cmd.env("NUI_CARBON_PI_SESSION_ID", ps);
                        }
                        if let Ok(mut child) = cmd.spawn() {
                            let _ = child.wait();
                        }
                    });
            }
        }
    }

    out
}

pub fn format_pi_badge(pi_command: Option<&str>, pi_session: &str) -> String {
    let prefix = pi_command.unwrap_or("pi");
    let trimmed = pi_session.trim();
    let suffix: String = if trimmed.chars().count() > 6 {
        let skip = trimmed.chars().count() - 6;
        format!("…{}", trimmed.chars().skip(skip).collect::<String>())
    } else {
        trimmed.to_string()
    };
    format!("[{prefix}:{suffix}]")
}
