//! Read-only discovery through ACP. No session is created and no prompt is sent.

use futures::StreamExt as _;
use sha2::{Digest as _, Sha256};

use crate::acp::{Agent, Launch, schema};

use super::history::Summary;

pub async fn discover(launch: &Launch, agent_id: &str, name: &str) -> Result<Vec<Summary>, String> {
    let (agent, mut events) = Agent::spawn(launch).await?;
    // Drain notifications and reject unexpected client requests rather than
    // leaving a listing agent waiting for an answer.
    let drain = async { while events.next().await.is_some() {} };
    let list = agent.list_sessions(&launch.cwd);
    let result = match futures::future::select(std::pin::pin!(list), std::pin::pin!(drain)).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), list)) => list.await,
    };
    result.map_err(|e| e.message).map(|sessions| {
        sessions.into_iter()
            .filter(|s| s.cwd.is_absolute() && s.cwd.starts_with(&launch.cwd))
            .map(|s| summary(agent_id, name, s))
            .collect()
    })
}

fn summary(agent: &str, name: &str, session: schema::SessionInfo) -> Summary {
    let remote = session.session_id.to_string();
    // Safe file names, deterministic across refreshes, namespaced by agent.
    let mut hash = Sha256::new();
    hash.update(agent.as_bytes());
    hash.update([0]);
    hash.update(remote.as_bytes());
    let id = format!("acp-{:x}", hash.finalize());
    let updated = session.updated_at.as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .and_then(|t| u64::try_from(t.timestamp()).ok())
        .unwrap_or(0);
    Summary {
        id,
        agent: agent.into(),
        agent_name: name.into(),
        acp_session: Some(remote),
        cwd: session.cwd,
        title: session.title.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Untitled session".into()),
        created: updated,
        updated,
        worktree: None,
    }
}

pub fn same_session(a: &Summary, b: &Summary) -> bool {
    a.id == b.id || (a.agent == b.agent && a.acp_session.is_some() && a.acp_session == b.acp_session)
}

pub fn in_folders(summary: &Summary, folders: &[std::path::PathBuf]) -> bool {
    folders.iter().any(|f| summary.folder().starts_with(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(agent: &str, id: &str) -> Summary {
        summary(agent, agent, serde_json::from_value(json!({
            "sessionId": id, "cwd": "/project", "title": "Existing conversation",
            "updatedAt": "2026-11-27T10:00:00+01:00"
        })).unwrap())
    }

    #[test]
    fn stable_safe_ids_and_agent_namespacing() {
        let a = session("opencode", "../../s1");
        assert_eq!(a.id, session("opencode", "../../s1").id);
        assert!(a.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert!(!same_session(&a, &session("other", "../../s1")));
        assert_eq!(a.updated, 1795770000);
    }

    #[test]
    fn local_and_external_sessions_deduplicate_by_agent_id() {
        let a = session("opencode", "s1");
        let mut local = a.clone();
        local.id = "kuana-local-id".into();
        assert!(same_session(&a, &local));
        local.acp_session = None;
        assert!(!same_session(&a, &local));
        assert!(in_folders(&a, &["/project".into()]));
        assert!(!in_folders(&a, &["/projects".into()]));
    }

    #[test]
    fn missing_metadata_is_safe() {
        let a = summary("a", "Agent", schema::SessionInfo::new("s1", std::path::Path::new("/project")));
        assert_eq!(a.title, "Untitled session");
        assert_eq!(a.updated, 0);
    }
}
