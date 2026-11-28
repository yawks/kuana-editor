//! OpenCode-only operations not exposed by ACP. Its CLI owns service discovery
//! and authentication; never write the provider's database directly.

use std::{
    io::Read as _,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn can_rename(summary: &super::history::Summary) -> bool {
    summary.agent == "opencode" && summary.acp_session.as_deref().is_some_and(valid_id) && !crate::fs::is_remote(&summary.cwd)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Runs off the UI thread, with a bounded wait even if the service is stuck.
pub fn rename(cwd: &Path, session: &str, title: &str) -> Result<(), String> {
    let program = crate::lsp::servers::which("opencode").ok_or("OpenCode's CLI isn't available on PATH")?;
    let mut command = crate::process::command(program);
    configure(&mut command, cwd, session, title)?;
    run(command, Duration::from_secs(15))
}

fn configure(command: &mut Command, cwd: &Path, session: &str, title: &str) -> Result<(), String> {
    if !valid_id(session) {
        return Err("Invalid OpenCode session id".into());
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("The session title can't be empty".into());
    }
    command.current_dir(cwd).args(["api", "patch", &format!("/api/session/{session}"), "--data", &serde_json::json!({ "title": title }).to_string()]);
    Ok(())
}

fn run(mut command: Command, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Couldn't start OpenCode: {e}"))?;
    let stderr = child.stderr.take().ok_or("Couldn't read OpenCode's response")?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    if let Err(error) = std::thread::Builder::new().name("opencode rename".into()).spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(64 * 1024).read_to_end(&mut bytes);
        let _ = send.send(String::from_utf8_lossy(&bytes).trim().to_string());
    }) {
        crate::process::kill_tree(&mut child);
        return Err(format!("Couldn't read OpenCode's response: {error}"));
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let detail = receive.recv_timeout(timeout.saturating_sub(started.elapsed())).unwrap_or_default();
                return Err(if detail.is_empty() { format!("OpenCode exited with {status}") } else { detail });
            }
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
            result => {
                crate::process::kill_tree(&mut child);
                return Err(match result {
                    Err(error) => format!("Couldn't wait for OpenCode: {error}"),
                    _ => "Renaming the OpenCode session timed out; refresh to check its title".into(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_is_only_available_for_existing_local_opencode_sessions() {
        let mut summary = super::super::history::Summary {
            id: "local".into(),
            agent: "opencode".into(),
            agent_name: "OpenCode".into(),
            acp_session: Some("ses_123".into()),
            cwd: "/project".into(),
            title: "Title".into(),
            created: 1,
            updated: 1,
            worktree: None,
        };
        assert!(can_rename(&summary));
        summary.agent = "claude-acp".into();
        assert!(!can_rename(&summary));
        summary.agent = "opencode".into();
        summary.acp_session = None;
        assert!(!can_rename(&summary));
    }

    #[test]
    fn request_uses_json_and_never_a_shell() {
        let mut command = Command::new("opencode");
        configure(&mut command, Path::new("/project"), "ses_123", "  Un titre \"cité\"\n二  ").unwrap();
        let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
        assert_eq!(&args[..4], ["api", "patch", "/api/session/ses_123", "--data"]);
        let body: serde_json::Value = serde_json::from_str(args[4]).unwrap();
        assert_eq!(body["title"], "Un titre \"cité\"\n二");
        assert_eq!(command.get_current_dir(), Some(Path::new("/project")));
        assert!(configure(&mut command, Path::new("/"), "../bad", "Title").is_err());
        assert!(configure(&mut command, Path::new("/"), "ses_123", " \n ").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn cli_success_failure_and_timeout() {
        let command = |script| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        };
        assert!(run(command("exit 0"), Duration::from_secs(2)).is_ok());
        assert_eq!(run(command("echo 'Session not found' >&2; exit 1"), Duration::from_secs(2)).unwrap_err(), "Session not found");
        assert!(run(command("exec sleep 2"), Duration::from_millis(30)).unwrap_err().contains("timed out"));
    }
}
