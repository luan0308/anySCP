//! Asking the Talktoall Files app before a command runs.
//!
//! The app shows the confirmation dialog and keeps the command history; this
//! side only talks to it over the local channel (see `ttf-approval`). If the
//! app is closed it is started and given a few seconds to come up.

use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use ttf_approval::{
    CommandRequest, CommandResult, Decision, DecisionKind, LogEntry, Message, APP_EXE,
};

use crate::store::Server;

/// How long the user has to answer the dialog.
const ANSWER_WAIT: Duration = Duration::from_secs(10 * 60);
const QUICK_WAIT: Duration = Duration::from_secs(10);
const STARTUP_WAIT: Duration = Duration::from_secs(30);

pub struct Approvals {
    /// Servers the user allowed for this session ("Permitir nesta sessão").
    /// Lives as long as this process, i.e. until Claude/Codex closes it.
    session: Mutex<HashSet<String>>,
    /// The installed app next to this executable (verified on the pipe).
    app: Option<PathBuf>,
}

pub enum Outcome {
    /// Run it; complete this history row afterwards.
    Run {
        history_id: Option<i64>,
    },
    Denied(String),
}

impl Approvals {
    pub fn new() -> Self {
        Self {
            session: Mutex::new(HashSet::new()),
            app: ttf_approval::sibling(APP_EXE),
        }
    }

    fn session_allows(&self, server: &Server) -> bool {
        !server.is_production() && self.session.lock().unwrap().contains(&server.id)
    }

    /// Ask (or, when allowed for the session, just record) before running.
    pub async fn ask(
        &self,
        server: &Server,
        cwd: Option<&str>,
        command: &str,
        client: Option<&str>,
    ) -> Result<Outcome> {
        self.ensure_app().await?;
        if self.session_allows(server) {
            let reply = ttf_approval::exchange(
                &Message::Log(LogEntry {
                    host_id: Some(server.id.clone()),
                    host_label: server.label.clone(),
                    cwd: cwd.map(str::to_string),
                    command: command.to_string(),
                    client: client.map(str::to_string),
                    decision: "auto_session".into(),
                    note: None,
                }),
                self.app.as_deref(),
                QUICK_WAIT,
            )
            .await
            .map_err(unreachable)?;
            return match reply {
                Message::Logged { history_id } => Ok(Outcome::Run {
                    history_id: Some(history_id),
                }),
                Message::Error { message } => Ok(Outcome::Denied(message)),
                other => bail!("unexpected answer from Talktoall Files: {other:?}"),
            };
        }

        let reply = ttf_approval::exchange(
            &Message::Request(CommandRequest {
                host_id: server.id.clone(),
                host_label: server.label.clone(),
                target: format!("{}@{}:{}", server.username, server.host, server.port),
                cwd: cwd.map(str::to_string),
                command: command.to_string(),
                client: client.map(str::to_string),
            }),
            self.app.as_deref(),
            ANSWER_WAIT,
        )
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                anyhow!("Nobody answered the confirmation in Talktoall Files, so the command was not run.")
            } else {
                unreachable(e)
            }
        })?;
        match reply {
            Message::Decision(Decision {
                decision,
                history_id,
                reason,
            }) => match decision {
                DecisionKind::Deny => Ok(Outcome::Denied(
                    reason.unwrap_or_else(|| "Denied by the user.".into()),
                )),
                DecisionKind::Session => {
                    if !server.is_production() {
                        self.session.lock().unwrap().insert(server.id.clone());
                    }
                    Ok(Outcome::Run { history_id })
                }
                DecisionKind::Once => Ok(Outcome::Run { history_id }),
            },
            Message::Error { message } => Ok(Outcome::Denied(message)),
            other => bail!("unexpected answer from Talktoall Files: {other:?}"),
        }
    }

    /// Record a command that was refused before asking (commands switched
    /// off for the server). Best effort: the app is not started for this.
    pub async fn log_refused(
        &self,
        server: &Server,
        cwd: Option<&str>,
        command: &str,
        client: Option<&str>,
        note: &str,
    ) {
        let _ = ttf_approval::exchange(
            &Message::Log(LogEntry {
                host_id: Some(server.id.clone()),
                host_label: server.label.clone(),
                cwd: cwd.map(str::to_string),
                command: command.to_string(),
                client: client.map(str::to_string),
                decision: "refused".into(),
                note: Some(note.to_string()),
            }),
            self.app.as_deref(),
            Duration::from_secs(3),
        )
        .await;
    }

    /// Fill in how the command ended. Best effort.
    pub async fn report(
        &self,
        history_id: i64,
        exit_code: Option<i64>,
        duration: Duration,
        note: Option<String>,
    ) {
        let _ = ttf_approval::exchange(
            &Message::Result(CommandResult {
                history_id,
                exit_code,
                duration_ms: duration.as_millis() as i64,
                note,
            }),
            self.app.as_deref(),
            QUICK_WAIT,
        )
        .await;
    }

    /// Make sure the app is listening, starting it when it is closed.
    async fn ensure_app(&self) -> Result<()> {
        if ttf_approval::app_listening(self.app.as_deref()).await {
            return Ok(());
        }
        let Some(exe) = &self.app else {
            bail!(
                "Talktoall Files is not open, and it is not installed next to this MCP server. \
                 Open Talktoall Files so it can ask the user to confirm the command."
            );
        };
        std::process::Command::new(exe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| anyhow!("could not start Talktoall Files to ask for confirmation: {e}"))?;
        let until = tokio::time::Instant::now() + STARTUP_WAIT;
        while tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if ttf_approval::app_listening(self.app.as_deref()).await {
                return Ok(());
            }
        }
        bail!("Talktoall Files did not open in time to confirm the command. Ask the user to open it and try again.")
    }
}

fn unreachable(e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        anyhow!("Refused to ask for confirmation: {e}")
    } else {
        anyhow!("Could not reach the Talktoall Files app to confirm the command ({e}). Ask the user to open Talktoall Files and try again.")
    }
}
