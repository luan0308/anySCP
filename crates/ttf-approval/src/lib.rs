//! Local channel between `talktoall-files-mcp` (started by Claude or Codex)
//! and the Talktoall Files app.
//!
//! The MCP server cannot show a window, so before running a command on a
//! server it asks the app, which shows the confirmation dialog and records the
//! command in its history. One message per connection: the client writes one
//! JSON line and reads one JSON line back.
//!
//! Transport: a named pipe per Windows user (`\\.\pipe\talktoall-files-approval-<user>`),
//! a Unix socket in the user's runtime folder elsewhere. On Windows each side
//! checks the executable on the other end of the pipe when the expected one is
//! installed next to it, so another program cannot answer in the app's place
//! or pose as the MCP server.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// File name of the app executable (next to the MCP server).
pub const APP_EXE: &str = if cfg!(windows) {
    "talktoall-files.exe"
} else {
    "talktoall-files"
};
/// File name of the MCP server executable (next to the app).
pub const MCP_EXE: &str = if cfg!(windows) {
    "talktoall-files-mcp.exe"
} else {
    "talktoall-files-mcp"
};

const MAX_LINE: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// MCP → app: ask the user. Answered with `Decision`.
    Request(CommandRequest),
    /// MCP → app: record a command that needed no dialog (already allowed for
    /// the session) or that was refused. Answered with `Logged`.
    Log(LogEntry),
    /// MCP → app: how an allowed command ended. Answered with `Ack`.
    Result(CommandResult),
    /// App → MCP.
    Decision(Decision),
    /// App → MCP: history row created.
    Logged { history_id: i64 },
    /// App → MCP.
    Ack,
    /// Either side: the message could not be handled.
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandRequest {
    pub host_id: String,
    pub host_label: String,
    /// `user@host:port`, shown in the dialog.
    pub target: String,
    pub cwd: Option<String>,
    pub command: String,
    /// MCP client that asked ("claude-ai", "codex", ...).
    pub client: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// Run this command only.
    Once,
    /// Run it, and stop asking for this server until the MCP server exits.
    Session,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    pub decision: DecisionKind,
    /// History row to complete with [`CommandResult`] (allowed commands).
    pub history_id: Option<i64>,
    /// Why it was denied without asking (commands switched off, unknown
    /// server, no answer in time...). `None` when the user clicked Deny.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LogEntry {
    pub host_id: Option<String>,
    pub host_label: String,
    pub cwd: Option<String>,
    pub command: String,
    pub client: Option<String>,
    /// "auto_session" or "refused".
    pub decision: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandResult {
    pub history_id: i64,
    pub exit_code: Option<i64>,
    pub duration_ms: i64,
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &Message) -> io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(io::Error::other)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    w.flush().await
}

pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut BufReader<R>) -> io::Result<Message> {
    let mut buf = Vec::new();
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "channel closed",
            ));
        }
        if let Some(i) = chunk.iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&chunk[..i]);
            r.consume(i + 1);
            break;
        }
        let n = chunk.len();
        buf.extend_from_slice(chunk);
        r.consume(n);
        if buf.len() > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too large",
            ));
        }
    }
    serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Executable expected at the other end: `name` next to the current
/// executable, when it is installed there. `None` in development builds.
pub fn sibling(name: &str) -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.with_file_name(name);
    p.is_file().then_some(p)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .to_lowercase()
    };
    norm(a) == norm(b)
}

// ---------------------------------------------------------------------------
// Endpoint
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub fn endpoint() -> String {
    let user: String = std::env::var("USERNAME")
        .unwrap_or_else(|_| "user".into())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    format!(r"\\.\pipe\talktoall-files-approval-{user}")
}

#[cfg(unix)]
pub fn endpoint() -> String {
    // Override for tests and development.
    if let Ok(p) = std::env::var("TALKTOALL_FILES_APPROVAL_SOCKET") {
        return p;
    }
    let uid = current_uid();
    let dir = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| std::env::temp_dir().display().to_string());
    format!(
        "{}/talktoall-files-approval-{uid}.sock",
        dir.trim_end_matches('/')
    )
}

#[cfg(unix)]
fn current_uid() -> String {
    // The owner of /proc/self is the current user; avoids a libc dependency.
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid().to_string())
        .unwrap_or_else(|_| std::env::var("USER").unwrap_or_else(|_| "user".into()))
}

// ---------------------------------------------------------------------------
// Client (MCP side)
// ---------------------------------------------------------------------------

/// Send one message to the app and wait for its answer (up to `wait`).
/// `expected_app`: when set, the process serving the pipe must be this
/// executable (Windows only; ignored elsewhere).
pub async fn exchange(
    msg: &Message,
    expected_app: Option<&Path>,
    wait: Duration,
) -> io::Result<Message> {
    let fut = async {
        let stream = connect(expected_app).await?;
        let (r, mut w) = tokio::io::split(stream);
        write_msg(&mut w, msg).await?;
        read_msg(&mut BufReader::new(r)).await
    };
    tokio::time::timeout(wait, fut)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no answer from Talktoall Files"))?
}

/// True when the app is listening.
pub async fn app_listening(expected_app: Option<&Path>) -> bool {
    connect(expected_app).await.is_ok()
}

#[cfg(windows)]
async fn connect(
    expected_app: Option<&Path>,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;
    let name = endpoint();
    let client = loop {
        match ClientOptions::new().open(&name) {
            Ok(c) => break c,
            // All instances busy: the app is serving another request.
            Err(e) if e.raw_os_error() == Some(231) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    };
    if let Some(expected) = expected_app {
        let actual = win::peer_image(client.as_raw_handle() as _, true).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "could not identify the app on the pipe",
            )
        })?;
        if !same_file(&actual, expected) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the approval channel is held by {}, not by Talktoall Files",
                    actual.display()
                ),
            ));
        }
    }
    Ok(client)
}

#[cfg(unix)]
async fn connect(_expected_app: Option<&Path>) -> io::Result<tokio::net::UnixStream> {
    tokio::net::UnixStream::connect(endpoint()).await
}

// ---------------------------------------------------------------------------
// Server (app side)
// ---------------------------------------------------------------------------

/// Serve requests until the process exits. `handler` turns each incoming
/// message into the reply. `expected_mcp`: when set, clients must be this
/// executable (Windows only).
pub async fn serve<F, Fut>(handler: F, expected_mcp: Option<PathBuf>) -> io::Result<()>
where
    F: Fn(Message) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = Message> + Send + 'static,
{
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use tokio::net::windows::named_pipe::ServerOptions;
        let name = endpoint();
        // first_pipe_instance: fail if another process already owns the name.
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        loop {
            server.connect().await?;
            let conn = server;
            server = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&name)?;
            if let Some(expected) = &expected_mcp {
                let ok = win::peer_image(conn.as_raw_handle() as _, false)
                    .map(|p| same_file(&p, expected))
                    .unwrap_or(false);
                if !ok {
                    continue; // drop the connection
                }
            }
            let h = handler.clone();
            tokio::spawn(async move {
                let _ = handle_conn(conn, h).await;
            });
        }
    }
    #[cfg(unix)]
    {
        let _ = expected_mcp;
        use std::os::unix::fs::PermissionsExt;
        let path = endpoint();
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        loop {
            let (conn, _) = listener.accept().await?;
            let h = handler.clone();
            tokio::spawn(async move {
                let _ = handle_conn(conn, h).await;
            });
        }
    }
}

async fn handle_conn<S, F, Fut>(stream: S, handler: F) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn(Message) -> Fut,
    Fut: std::future::Future<Output = Message>,
{
    let (r, mut w) = tokio::io::split(stream);
    let msg = read_msg(&mut BufReader::new(r)).await?;
    let reply = handler(msg).await;
    write_msg(&mut w, &reply).await
}

#[cfg(windows)]
mod win {
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Pipes::{
        GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// Image path of the process on the other end of a pipe.
    pub fn peer_image(pipe: HANDLE, peer_is_server: bool) -> Option<PathBuf> {
        let mut pid: u32 = 0;
        let ok = unsafe {
            if peer_is_server {
                GetNamedPipeServerProcessId(pipe, &mut pid)
            } else {
                GetNamedPipeClientProcessId(pipe, &mut pid)
            }
        };
        if ok == 0 || pid == 0 {
            return None;
        }
        unsafe {
            let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if proc.is_null() {
                return None;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(proc, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(proc);
            if ok == 0 {
                return None;
            }
            Some(PathBuf::from(String::from_utf16_lossy(
                &buf[..len as usize],
            )))
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn request_round_trip_over_socket() {
        let sock =
            std::env::temp_dir().join(format!("ttf-approval-test-{}.sock", std::process::id()));
        std::env::set_var("TALKTOALL_FILES_APPROVAL_SOCKET", &sock);
        tokio::spawn(serve(
            |m: Message| async move {
                match m {
                    Message::Request(r) if r.command == "uptime" => Message::Decision(Decision {
                        decision: DecisionKind::Once,
                        history_id: Some(7),
                        reason: None,
                    }),
                    Message::Result(_) => Message::Ack,
                    _ => Message::Error {
                        message: "?".into(),
                    },
                }
            },
            None,
        ));
        for _ in 0..50 {
            if app_listening(None).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let reply = exchange(
            &Message::Request(CommandRequest {
                host_id: "h".into(),
                host_label: "VPS".into(),
                target: "root@vps:22".into(),
                cwd: None,
                command: "uptime".into(),
                client: Some("claude-ai".into()),
            }),
            None,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(
            reply,
            Message::Decision(Decision {
                decision: DecisionKind::Once,
                history_id: Some(7),
                reason: None
            })
        );
        let ack = exchange(
            &Message::Result(CommandResult {
                history_id: 7,
                exit_code: Some(0),
                duration_ms: 5,
                note: None,
            }),
            None,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(ack, Message::Ack);
        let _ = std::fs::remove_file(&sock);
    }

    #[test]
    fn message_json_shape() {
        let m = Message::Decision(Decision {
            decision: DecisionKind::Session,
            history_id: None,
            reason: None,
        });
        let s = serde_json::to_string(&m).unwrap();
        assert!(
            s.contains("\"type\":\"decision\"") && s.contains("\"decision\":\"session\""),
            "{s}"
        );
    }
}
