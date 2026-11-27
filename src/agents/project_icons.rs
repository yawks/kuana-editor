//! OpenCode's project artwork, read through its authenticated CLI, never its database.
//! Shared by project, not copied into each saved transcript.

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use gpui::{Image, ImageFormat};
use serde::Deserialize;

#[derive(Clone)]
pub struct ProjectIcon {
    roots: Vec<PathBuf>,
    pub name: String,
    pub image: Arc<Image>,
}

#[derive(Deserialize)]
struct Project {
    canonical: PathBuf,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    sandboxes: Vec<PathBuf>,
    #[serde(default)]
    icon: Option<Icon>,
}

#[derive(Default, Deserialize)]
struct Icon {
    #[serde(default)]
    r#override: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

/// Runs off the UI thread. The CLI owns service discovery and authentication.
/// No remote image URLs are fetched, and a stalled service can't hang the view.
pub fn load() -> Vec<ProjectIcon> {
    let started = Instant::now();
    let Some(program) = crate::lsp::servers::which("opencode") else { return Vec::new() };
    let Ok(mut child) = crate::process::command(program)
        .args(["api", "get", "/api/project"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
    else { return Vec::new() };
    let Some(stdout) = child.stdout.take() else {
        crate::process::kill_tree(&mut child);
        return Vec::new();
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::Builder::new().name("opencode project icons".into()).spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes);
        let _ = send.send(result.map(|_| bytes));
    });
    if reader.is_err() {
        crate::process::kill_tree(&mut child);
        return Vec::new();
    }
    let result = receive.recv_timeout(Duration::from_secs(10));
    // Reap the helper even on timeout or oversized/invalid output.
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < Duration::from_secs(10) && result.is_ok() => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break false,
        }
    };
    crate::process::kill_tree(&mut child);
    match result {
        Ok(Ok(bytes)) if success && bytes.len() <= 16 * 1024 * 1024 => parse(&bytes),
        _ => Vec::new(),
    }
}

fn parse(bytes: &[u8]) -> Vec<ProjectIcon> {
    let Ok(projects) = serde_json::from_slice::<Vec<serde_json::Value>>(bytes) else { return Vec::new() };
    projects.into_iter().filter_map(|value| {
        let project: Project = serde_json::from_value(value).ok()?;
        if !project.canonical.is_absolute() || project.canonical.parent().is_none() {
            return None;
        }
        let icon = project.icon?;
        // User overrides take precedence over auto-discovered artwork.
        let image = icon.r#override.as_deref().and_then(decode)
            .or_else(|| icon.url.as_deref().and_then(decode))?;
        let name = project.name.filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| project.canonical.file_name().unwrap_or_default().to_string_lossy().into_owned());
        let mut roots = vec![project.canonical];
        roots.extend(project.sandboxes.into_iter().filter(|p| p.is_absolute() && p.parent().is_some()));
        Some(ProjectIcon { roots, name, image: Arc::new(image) })
    }).collect()
}

fn decode(uri: &str) -> Option<Image> {
    if uri.len() > 2 * 1024 * 1024 {
        return None;
    }
    let (header, body) = uri.strip_prefix("data:")?.split_once(',')?;
    let mime = header.strip_suffix(";base64")?;
    let format = ImageFormat::from_mime_type(mime)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(Image::from_bytes(format, bytes))
}

pub fn for_folder<'a>(icons: &'a [ProjectIcon], folder: &Path) -> Option<&'a ProjectIcon> {
    icons.iter().filter_map(|icon| {
        let depth = icon.roots.iter().filter(|root| folder.starts_with(root)).map(|root| root.components().count()).max()?;
        Some((depth, icon))
    }).max_by_key(|(depth, _)| *depth).map(|(_, icon)| icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn artwork(text: &str) -> String {
        format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(text))
    }

    #[test]
    fn custom_icons_win_and_worktrees_share_the_project_icon() {
        let icons = parse(&serde_json::to_vec(&json!([{
            "canonical": "/projects/a", "name": "Project A", "sandboxes": ["/worktrees/a"],
            "icon": { "override": artwork("<svg>custom</svg>"), "url": artwork("<svg>auto</svg>") }
        }])).unwrap());
        let icon = for_folder(&icons, Path::new("/worktrees/a/src")).unwrap();
        assert_eq!(icon.name, "Project A");
        assert_eq!(icon.image.bytes, b"<svg>custom</svg>");
        assert!(for_folder(&icons, Path::new("/projects/another")).is_none());
    }

    #[test]
    fn longest_root_wins_and_global_project_never_matches() {
        let icons = parse(&serde_json::to_vec(&json!([
            { "canonical": "/", "icon": { "url": artwork("global") } },
            { "canonical": "/projects", "icon": { "url": artwork("parent") } },
            { "canonical": "/projects/a", "icon": { "url": artwork("child") } }
        ])).unwrap());
        assert_eq!(for_folder(&icons, Path::new("/projects/a/src")).unwrap().name, "a");
        assert!(for_folder(&icons, Path::new("/unrelated")).is_none());
    }

    #[test]
    fn missing_invalid_or_remote_artwork_is_ignored() {
        assert!(decode("https://example.com/icon.png").is_none());
        assert!(decode("data:image/png;base64,invalid!").is_none());
        assert!(decode("data:text/html;base64,SGk=").is_none());
        assert!(decode("data:image/png;base64,").is_none());
        assert!(parse(br#"[{"canonical":"/a"},{"canonical":"/b","icon":{"url":"invalid"}}]"#).is_empty());
        assert!(parse(b"not json").is_empty());
    }

    #[test]
    fn bad_override_falls_back_to_the_discovered_icon() {
        let icons = parse(&serde_json::to_vec(&json!([{
            "canonical": "/project", "icon": { "override": "", "url": artwork("<svg/>") }
        }])).unwrap());
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].image.bytes, b"<svg/>");
    }
}
