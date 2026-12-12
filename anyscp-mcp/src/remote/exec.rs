//! Running one command on an SSH server, without a terminal.
//!
//! The command goes through `sh -c` with stdin closed right away, so anything
//! that waits for input (a sudo password, a y/n prompt) gets end-of-file and
//! fails instead of hanging. When the server has coreutils `timeout`, the time
//! limit is enforced there (the process is killed on the server); a local
//! deadline a little later closes the channel in any case.

use anyhow::{anyhow, Result};
use russh::client::Msg;
use russh::{Channel, ChannelMsg, Sig};
use std::time::{Duration, Instant};

/// Bytes kept per stream (stdout and stderr each). The end is kept.
pub const OUTPUT_LIMIT: usize = 256 * 1024;
/// Exit code `cd` failures report, so they can be told apart.
const CD_FAILED: u32 = 97;
/// Extra time the local deadline gives the server-side `timeout` to act.
const GRACE: Duration = Duration::from_secs(10);

/// Keeps the last `limit` bytes written to it.
#[derive(Default)]
pub struct Tail {
    buf: Vec<u8>,
    total: u64,
    limit: usize,
}

impl Tail {
    pub fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            total: 0,
            limit,
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        self.buf.extend_from_slice(data);
        // Trim in batches so a chatty command does not cost a copy per chunk.
        if self.buf.len() > self.limit * 2 {
            let cut = self.buf.len() - self.limit;
            self.buf.drain(..cut);
        }
    }

    pub fn truncated(&self) -> bool {
        self.total > self.limit as u64
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// The kept text (lossy UTF-8), starting at a line break when it was cut.
    pub fn text(&self) -> String {
        let start = self.buf.len().saturating_sub(self.limit);
        let mut slice = &self.buf[start..];
        if self.truncated() {
            if let Some(i) = slice.iter().position(|&b| b == b'\n') {
                if i < 4096 {
                    slice = &slice[i + 1..];
                }
            }
        }
        String::from_utf8_lossy(slice).into_owned()
    }
}

pub struct Output {
    pub exit_code: Option<u32>,
    pub exit_signal: Option<String>,
    pub stdout: Tail,
    pub stderr: Tail,
    pub timed_out: bool,
    pub cwd_missing: bool,
    pub duration: Duration,
}

/// Single-quote `s` for a POSIX shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The line sent to the server for `command`.
pub fn build_script(command: &str, cwd: Option<&str>, timeout_secs: u64) -> String {
    let mut script = String::new();
    if let Some(dir) = cwd {
        script.push_str(&format!("cd -- {} || exit {CD_FAILED}\n", sh_quote(dir)));
    }
    let inner = sh_quote(command);
    script.push_str(&format!(
        "if command -v timeout >/dev/null 2>&1; then exec timeout -k 5 {timeout_secs} sh -c {inner}; \
         else exec sh -c {inner}; fi"
    ));
    // The login shell may not be POSIX; hand everything to sh.
    format!("sh -c {} </dev/null", sh_quote(&script))
}

pub async fn run(
    mut channel: Channel<Msg>,
    command: &str,
    cwd: Option<&str>,
    timeout: Duration,
) -> Result<Output> {
    let started = Instant::now();
    let script = build_script(command, cwd, timeout.as_secs().max(1));
    channel
        .exec(true, script.as_bytes())
        .await
        .map_err(|e| anyhow!("the server did not accept the command: {e}"))?;
    let _ = channel.eof().await;

    let mut out = Output {
        exit_code: None,
        exit_signal: None,
        stdout: Tail::new(OUTPUT_LIMIT),
        stderr: Tail::new(OUTPUT_LIMIT),
        timed_out: false,
        cwd_missing: false,
        duration: Duration::ZERO,
    };
    let deadline = tokio::time::Instant::now() + timeout + GRACE;

    loop {
        let msg = match tokio::time::timeout_at(deadline, channel.wait()).await {
            Ok(Some(m)) => m,
            Ok(None) => break,
            Err(_) => {
                // The server-side limit did not end it: kill and leave.
                out.timed_out = true;
                let _ = channel.signal(Sig::KILL).await;
                let _ = channel.close().await;
                break;
            }
        };
        match msg {
            ChannelMsg::Data { data } => out.stdout.push(&data),
            ChannelMsg::ExtendedData { data, ext } if ext == 1 => out.stderr.push(&data),
            ChannelMsg::ExtendedData { data, .. } => out.stderr.push(&data),
            ChannelMsg::ExitStatus { exit_status } => out.exit_code = Some(exit_status),
            ChannelMsg::ExitSignal { signal_name, .. } => {
                out.exit_signal = Some(format!("{signal_name:?}"))
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    out.duration = started.elapsed();
    // coreutils timeout: 124 after TERM, 137 after the -k KILL.
    if matches!(out.exit_code, Some(124) | Some(137))
        && out.duration + Duration::from_secs(1) >= timeout
    {
        out.timed_out = true;
    }
    if out.exit_code == Some(CD_FAILED) && cwd.is_some() && out.stdout.total() == 0 {
        out.cwd_missing = true;
    }
    Ok(out)
}

/// Hint for the model when the command waited for input it cannot get.
pub fn input_hint(stderr: &str) -> Option<&'static str> {
    let s = stderr.to_lowercase();
    if s.contains("a terminal is required")
        || s.contains("no tty present")
        || s.contains("a password is required")
        || s.contains("askpass")
    {
        Some(
            "The command asked for a password, but there is no terminal to type it. \
             Use passwordless sudo (sudo -n) or run it without sudo.",
        )
    } else if s.contains("not a tty") || s.contains("inappropriate ioctl for device") {
        Some(
            "The command expected an interactive terminal, which run_command does not provide. \
             Use a non-interactive form (for example -y / --yes flags, or batch options).",
        )
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_end() {
        let mut t = Tail::new(10);
        t.push(b"0123456789");
        assert!(!t.truncated());
        t.push(b"abcdefghij");
        t.push(b"KLMNO");
        assert!(t.truncated());
        assert_eq!(t.total(), 25);
        assert_eq!(t.text(), "fghijKLMNO");
    }

    #[test]
    fn tail_starts_at_a_line_when_cut() {
        let mut t = Tail::new(12);
        t.push(b"line one\nline two\nend\n");
        assert_eq!(t.text(), "end\n");
    }

    #[test]
    fn quoting_survives_single_quotes() {
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        let s = build_script("echo 'a b' && ls", Some("/var/www/it's"), 60);
        assert!(s.starts_with("sh -c '"));
        assert!(s.ends_with("</dev/null"));
        assert!(s.contains("timeout -k 5 60"));
    }

    #[test]
    fn script_runs_in_a_real_shell() {
        // The generated line must be valid sh and reproduce the command's
        // behaviour, quotes included.
        let dir = std::env::temp_dir();
        let line = build_script(
            r#"printf '%s|' "$PWD" 'x y' "it's""#,
            Some(dir.to_str().unwrap()),
            5,
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&line)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let pwd = std::fs::canonicalize(&dir).unwrap();
        assert!(text.contains("|x y|it's|"), "{text}");
        assert!(
            text.starts_with(pwd.to_str().unwrap())
                || text.starts_with(dir.to_str().unwrap().trim_end_matches('/')),
            "{text}"
        );

        let missing = build_script("true", Some("/definitely/not/here"), 5);
        let st = std::process::Command::new("sh")
            .arg("-c")
            .arg(&missing)
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(CD_FAILED as i32));

        // stdin is closed: a read gets EOF immediately instead of waiting.
        let read = build_script("read x; echo \"got:$x\"", None, 5);
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&read)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "got:\n");

        // Server-side timeout ends long commands.
        let slow = build_script("sleep 5", None, 1);
        let t = Instant::now();
        let st = std::process::Command::new("sh")
            .arg("-c")
            .arg(&slow)
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(124));
        assert!(t.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn input_hints() {
        assert!(input_hint("sudo: a terminal is required to read the password").is_some());
        assert!(input_hint("all good").is_none());
    }
}
