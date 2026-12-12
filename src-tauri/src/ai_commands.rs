//! Commands that Claude/Codex run on SSH servers through `talktoall-files-mcp`.
//!
//! The MCP server asks this app over a local channel (`ttf-approval`) before
//! each command. The app checks the server's own settings, shows the
//! confirmation dialog, and keeps the history of every request: allowed,
//! denied, refused or unanswered.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::oneshot;
use ttf_approval::{CommandRequest, Decision, DecisionKind, LogEntry, Message};

use crate::db::{AiCommandEntry, HostDb, SavedHost};

/// A little less than the MCP side waits, so the history records the timeout.
const ANSWER_WAIT: Duration = Duration::from_secs(9 * 60 + 30);

pub const EVENT_REQUEST: &str = "ai-command-request";
pub const EVENT_RESOLVED: &str = "ai-command-resolved";
pub const EVENT_HISTORY: &str = "ai-command-history-changed";

/// What the dialog shows.
#[derive(Debug, Clone, Serialize)]
pub struct PendingView {
    pub id: String,
    pub host_id: String,
    pub host_label: String,
    pub target: String,
    pub cwd: Option<String>,
    pub command: String,
    pub client: Option<String>,
    /// Production servers never get "Permitir nesta sessão".
    pub production: bool,
    pub requested_at: String,
}

struct Pending {
    view: PendingView,
    reply: oneshot::Sender<DecisionKind>,
}

#[derive(Default)]
pub struct AiCommands {
    pending: Mutex<HashMap<String, Pending>>,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn is_production(host: &SavedHost) -> bool {
    host.environment.as_deref() == Some("production")
}

/// Why a server cannot run commands right now, if it cannot.
fn refusal(host: Option<&SavedHost>) -> Option<&'static str> {
    match host {
        None => Some("Servidor não encontrado no Talktoall Files"),
        Some(h) if h.protocol == "ftp" => Some("Servidor FTP/FTPS não tem terminal"),
        Some(h) if h.allow_ai_commands != Some(true) => {
            Some("Execução de comandos desligada para este servidor")
        }
        Some(_) => None,
    }
}

fn record(app: &AppHandle, db: &HostDb, entry: AiCommandEntry) -> Option<i64> {
    let id = db.insert_ai_command(&entry).ok();
    let _ = app.emit(EVENT_HISTORY, ());
    id
}

fn bring_to_front(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        let _ = w.request_user_attention(Some(tauri::UserAttentionType::Critical));
    }
}

async fn handle(app: AppHandle, msg: Message) -> Message {
    let db = app.state::<Arc<HostDb>>().inner().clone();
    match msg {
        Message::Request(req) => handle_request(app, db, req).await,
        Message::Log(entry) => handle_log(&app, &db, entry),
        Message::Result(r) => {
            let _ = db.finish_ai_command(
                r.history_id,
                r.exit_code,
                Some(r.duration_ms),
                r.note.as_deref(),
            );
            let _ = app.emit(EVENT_HISTORY, ());
            Message::Ack
        }
        _ => Message::Error {
            message: "mensagem inesperada".into(),
        },
    }
}

fn handle_log(app: &AppHandle, db: &HostDb, entry: LogEntry) -> Message {
    let host = entry
        .host_id
        .as_deref()
        .and_then(|id| db.get_host(id).ok().flatten());
    // A session allowance is only honoured while the server still allows it.
    if entry.decision == "auto_session" {
        let why = refusal(host.as_ref()).or_else(|| {
            host.as_ref()
                .filter(|h| is_production(h))
                .map(|_| "Servidor de produção pede confirmação a cada comando")
        });
        if let Some(why) = why {
            record(
                app,
                db,
                AiCommandEntry {
                    requested_at: now_iso(),
                    host_id: entry.host_id,
                    host_label: entry.host_label,
                    cwd: entry.cwd,
                    command: entry.command,
                    client: entry.client,
                    decision: "refused".into(),
                    note: Some(why.into()),
                    ..Default::default()
                },
            );
            return Message::Error {
                message: why.into(),
            };
        }
    }
    let decision = if entry.decision == "auto_session" {
        "auto_session"
    } else {
        "refused"
    };
    match record(
        app,
        db,
        AiCommandEntry {
            requested_at: now_iso(),
            host_id: entry.host_id,
            host_label: host.map(|h| h.label).unwrap_or(entry.host_label),
            cwd: entry.cwd,
            command: entry.command,
            client: entry.client,
            decision: decision.into(),
            note: entry.note,
            ..Default::default()
        },
    ) {
        Some(history_id) => Message::Logged { history_id },
        None => Message::Error {
            message: "não foi possível gravar o histórico".into(),
        },
    }
}

async fn handle_request(app: AppHandle, db: Arc<HostDb>, req: CommandRequest) -> Message {
    let host = db.get_host(&req.host_id).ok().flatten();
    let base = AiCommandEntry {
        requested_at: now_iso(),
        host_id: Some(req.host_id.clone()),
        host_label: host
            .as_ref()
            .map(|h| h.label.clone())
            .unwrap_or_else(|| req.host_label.clone()),
        cwd: req.cwd.clone(),
        command: req.command.clone(),
        client: req.client.clone(),
        ..Default::default()
    };
    if let Some(why) = refusal(host.as_ref()) {
        record(
            &app,
            &db,
            AiCommandEntry {
                decision: "refused".into(),
                note: Some(why.into()),
                ..base
            },
        );
        return Message::Decision(Decision {
            decision: DecisionKind::Deny,
            history_id: None,
            reason: Some(format!("{why}.")),
        });
    }
    let host = host.expect("checked above");
    let production = is_production(&host);

    let id = uuid::Uuid::new_v4().to_string();
    let view = PendingView {
        id: id.clone(),
        host_id: host.id.clone(),
        host_label: host.label.clone(),
        target: format!("{}@{}:{}", host.username, host.host, host.port),
        cwd: req.cwd.clone(),
        command: req.command.clone(),
        client: req.client.clone(),
        production,
        requested_at: base.requested_at.clone(),
    };
    let (tx, rx) = oneshot::channel();
    let state = app.state::<Arc<AiCommands>>().inner().clone();
    state.pending.lock().unwrap().insert(
        id.clone(),
        Pending {
            view: view.clone(),
            reply: tx,
        },
    );
    let _ = app.emit(EVENT_REQUEST, &view);
    bring_to_front(&app);

    let answer = tokio::time::timeout(ANSWER_WAIT, rx).await;
    state.pending.lock().unwrap().remove(&id);
    let _ = app.emit(EVENT_RESOLVED, &id);

    let decision = match answer {
        Ok(Ok(d)) => d,
        _ => {
            record(
                &app,
                &db,
                AiCommandEntry {
                    decision: "timeout".into(),
                    note: Some("Sem resposta a tempo".into()),
                    ..base
                },
            );
            return Message::Decision(Decision {
                decision: DecisionKind::Deny,
                history_id: None,
                reason: Some("The user did not answer in time.".into()),
            });
        }
    };
    // Never remember a production server for the session.
    let decision = if production && decision == DecisionKind::Session {
        DecisionKind::Once
    } else {
        decision
    };
    let label = match decision {
        DecisionKind::Once => "allowed_once",
        DecisionKind::Session => "allowed_session",
        DecisionKind::Deny => "denied",
    };
    let history_id = record(
        &app,
        &db,
        AiCommandEntry {
            decision: label.into(),
            ..base
        },
    );
    Message::Decision(Decision {
        decision,
        history_id: if decision == DecisionKind::Deny {
            None
        } else {
            history_id
        },
        reason: if decision == DecisionKind::Deny {
            Some("Denied by the user.".into())
        } else {
            None
        },
    })
}

/// Start listening for the MCP server. Called once from setup.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let expected = ttf_approval::sibling(ttf_approval::MCP_EXE);
        let handler = move |msg: Message| {
            let app = app.clone();
            async move { handle(app, msg).await }
        };
        if let Err(e) = ttf_approval::serve(handler, expected).await {
            // Usually another copy of the app already holds the channel.
            tracing::warn!("command approval channel not started: {e}");
        }
    });
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Requests waiting for an answer (the dialog reads these on start, in case
/// the app was opened by the request itself).
#[tauri::command]
pub fn ai_command_pending(state: State<'_, Arc<AiCommands>>) -> Vec<PendingView> {
    let mut v: Vec<PendingView> = state
        .pending
        .lock()
        .unwrap()
        .values()
        .map(|p| p.view.clone())
        .collect();
    v.sort_by(|a, b| a.requested_at.cmp(&b.requested_at));
    v
}

/// The user's answer: "once", "session" or "deny".
#[tauri::command]
pub fn ai_command_decide(
    state: State<'_, Arc<AiCommands>>,
    id: String,
    decision: String,
) -> Result<(), String> {
    let kind = match decision.as_str() {
        "once" => DecisionKind::Once,
        "session" => DecisionKind::Session,
        "deny" => DecisionKind::Deny,
        other => return Err(format!("decisão inválida: {other}")),
    };
    let pending = state
        .pending
        .lock()
        .unwrap()
        .remove(&id)
        .ok_or_else(|| "Esse pedido já foi respondido ou expirou.".to_string())?;
    let _ = pending.reply.send(kind);
    Ok(())
}

#[tauri::command]
pub fn ai_command_history(
    db: State<'_, Arc<HostDb>>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Vec<AiCommandEntry>, String> {
    db.list_ai_commands(limit.unwrap_or(200).min(1000), offset.unwrap_or(0))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn ai_command_history_clear(app: AppHandle, db: State<'_, Arc<HostDb>>) -> Result<(), String> {
    db.clear_ai_commands().map_err(|e| e.to_string())?;
    let _ = app.emit(EVENT_HISTORY, ());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(protocol: &str, allow: Option<bool>) -> SavedHost {
        SavedHost {
            protocol: protocol.into(),
            allow_ai_commands: allow,
            ..serde_json::from_value(serde_json::json!({
                "id": "h", "label": "VPS", "host": "vps", "port": 22, "username": "root",
                "auth_type": "password", "created_at": "", "updated_at": ""
            }))
            .unwrap()
        }
    }

    #[test]
    fn refusals() {
        assert!(refusal(None).is_some());
        assert!(refusal(Some(&host("ftp", Some(true)))).is_some());
        assert!(refusal(Some(&host("ssh", None))).is_some());
        assert!(refusal(Some(&host("ssh", Some(false)))).is_some());
        assert!(refusal(Some(&host("ssh", Some(true)))).is_none());
    }
}
