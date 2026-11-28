//! The app's agents and sessions, one store for every window: the agents
//! Kuana can run (its own and the ACP registry's), installs in progress, the
//! sessions open now and the saved ones' summaries.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};

use super::{
    history,
    session::{Launcher, Session, SessionEvent},
};
use crate::acp::{install, registry};
use crate::settings::Settings;

pub const KUANA_AGENT: &str = "kuana";

#[cfg(test)]
mod badge_tests {
    use super::*;

    #[gpui::test]
    fn badge_tracks_all_live_sessions_and_clears_on_read_or_close(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(crate::theme::Theme::blank_for_tests()));
        cx.update(init);
        let store = cx.update(|cx| store(cx).unwrap());
        let (first, second) = store.update(cx, |s, cx| {
            (
                s.new_session(KUANA_AGENT, Path::new("/project-one"), cx).unwrap(),
                s.new_session(KUANA_AGENT, Path::new("/project-two"), cx).unwrap(),
            )
        });
        for session in [&first, &second] {
            session.update(cx, |s, cx| {
                s.unread_completion = true;
                cx.notify();
            });
        }
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 2);
        first.update(cx, |s, cx| {
            s.unread_completion = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 1);
        let id = second.read_with(cx, |s, _| s.id.clone());
        store.update(cx, |s, cx| s.close(&id, cx));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 0);
        // The yellow light in Agents uses the same waiting/auth states.
        first.update(cx, |s, cx| {
            s.state = super::super::session::State::Waiting;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 1);
        first.update(cx, |s, cx| {
            s.attention_read = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 0);
        first.update(cx, |s, cx| {
            // Waiting and unread must still count as a single session.
            s.unread_completion = true;
            s.attention_read = false;
            s.state = super::super::session::State::NeedsAuth;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 1);
        first.update(cx, |s, cx| {
            s.unread_completion = false;
            s.state = super::super::session::State::Idle;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.badge_count), 0);
    }
}

/// An agent the user can start a session with.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentChoice {
    pub id: String,
    pub name: String,
    pub description: String,
    pub installed: bool,
    pub installing: bool,
    pub update: bool,
    /// Why the last install failed.
    pub error: Option<String>,
}

pub struct AgentStore {
    /// Installed agents' versions, by id, as last read (`refresh_installed`):
    /// what's installed is drawn every frame, the disk read only when it changes.
    installed: HashMap<String, String>,
    registry: Vec<registry::Entry>,
    installing: HashMap<String, Task<()>>,
    errors: HashMap<String, String>,
    sessions: Vec<Entity<Session>>,
    saved: Vec<history::Summary>,
    discovered: Vec<history::Summary>,
    discovery_tasks: HashMap<(String, PathBuf), Task<()>>,
    discovery_attempted: HashSet<(String, PathBuf)>,
    discovery_errors: HashMap<(String, PathBuf), String>,
    hidden: HashSet<String>,
    renaming: HashSet<String>,
    project_icons: Vec<super::project_icons::ProjectIcon>,
    project_icons_task: Option<Task<()>>,
    project_icons_attempted: bool,
    subscriptions: HashMap<String, Subscription>,
    /// Held while a session works (`agent_keep_awake`): the computer doesn't
    /// idle-sleep then. `keep_awake` says whether it's wanted (the hold is
    /// taken in the background).
    awake: Option<kuana_os::power::Awake>,
    keep_awake: bool,
    /// App-wide count, across windows; only update the Dock when it changes.
    badge_count: usize,
    _settings: Subscription,
    _quit: Subscription,
}

/// What the system shows where it lists what keeps the computer awake.
const AWAKE_REASON: &str = "Kuana: an agent session is working";

struct GlobalStore(Entity<AgentStore>);

impl Global for GlobalStore {}

/// Makes the store (from `main`); the saved sessions' index and the registry
/// are read in the background.
pub fn init(cx: &mut App) {
    // The Dock can retain the previous process's label. Our unread state
    // starts empty, so clear that label even before the count changes.
    kuana_os::notify::set_badge(0);
    let store = cx.new(|cx| {
        let index = cx.background_executor().spawn(async { (history::index(), registry::load()) });
        cx.spawn(async move |this, cx| {
            let (saved, registry) = index.await;
            this.update(cx, |s: &mut AgentStore, cx| {
                s.saved = saved;
                s.registry = registry;
                s.refresh_installed(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        AgentStore {
            installed: HashMap::new(),
            registry: registry::fallback(),
            installing: HashMap::new(),
            errors: HashMap::new(),
            sessions: Vec::new(),
            saved: Vec::new(),
            discovered: Vec::new(),
            discovery_tasks: HashMap::new(),
            discovery_attempted: HashSet::new(),
            discovery_errors: HashMap::new(),
            hidden: HashSet::new(),
            renaming: HashSet::new(),
            project_icons: Vec::new(),
            project_icons_task: None,
            project_icons_attempted: false,
            subscriptions: HashMap::new(),
            awake: None,
            keep_awake: false,
            badge_count: 0,
            _settings: cx.observe_global::<Settings>(|s, cx| s.sync_awake(cx)),
            _quit: cx.on_app_quit(|s, cx| {
                s.quit(cx);
                async {}
            }),
        }
    });
    store.update(cx, |s, cx| s.refresh_installed(cx));
    cx.set_global(GlobalStore(store));
}

pub fn store(cx: &App) -> Option<Entity<AgentStore>> {
    cx.try_global::<GlobalStore>().map(|g| g.0.clone())
}

impl AgentStore {
    #[cfg(test)]
    pub(crate) fn dock_badge_count(&self) -> usize {
        self.badge_count
    }

    /// Called as project folders/installed agents become available. A manual
    /// refresh retries completed requests; renders never spawn duplicate jobs.
    pub fn discover_sessions(&mut self, folders: &[PathBuf], refresh: bool, cx: &mut Context<Self>) {
        if folders.iter().any(|f| f.is_absolute() && !crate::fs::is_remote(f))
            && self.project_icons_task.is_none() && (refresh || !self.project_icons_attempted)
        {
            self.project_icons_attempted = true;
            let read = cx.background_executor().spawn(async { super::project_icons::load() });
            self.project_icons_task = Some(cx.spawn(async move |this, cx| {
                let icons = read.await;
                this.update(cx, |s, cx| {
                    s.project_icons = icons;
                    s.project_icons_task = None;
                    cx.notify();
                }).ok();
            }));
        }
        for choice in self.choices().into_iter().filter(|c| c.installed && c.id != KUANA_AGENT) {
            for folder in folders.iter().filter(|f| f.is_absolute() && !crate::fs::is_remote(f)) {
                let key = (choice.id.clone(), folder.clone());
                if self.discovery_tasks.contains_key(&key) || (!refresh && self.discovery_attempted.contains(&key)) {
                    continue;
                }
                self.discovery_attempted.insert(key.clone());
                self.discovery_errors.remove(&key);
                let launch = match self.launcher(&choice.id, folder, cx) {
                    Ok(Launcher::Process(launch)) => launch,
                    Ok(_) => continue,
                    Err(error) => {
                        self.discovery_errors.insert(key, error);
                        continue;
                    }
                };
                let (id, name) = (choice.id.clone(), choice.name.clone());
                let executor = cx.background_executor().clone();
                let read = cx.background_executor().spawn(async move {
                    let query = super::discovery::discover(&launch, &id, &name);
                    let timeout = executor.timer(std::time::Duration::from_secs(30));
                    match futures::future::select(std::pin::pin!(query), std::pin::pin!(timeout)).await {
                        futures::future::Either::Left((result, _)) => result,
                        futures::future::Either::Right(_) => Err("Session discovery timed out".into()),
                    }
                });
                let task = cx.spawn(async move |this, cx| {
                    let result = read.await;
                    this.update(cx, |s, cx| {
                        s.discovery_tasks.remove(&key);
                        match result {
                            Ok(sessions) => {
                                s.discovered.retain(|old| old.agent != key.0 || !old.cwd.starts_with(&key.1));
                                for summary in sessions {
                                    if !s.hidden.contains(&summary.id) && !s.discovered.iter().any(|old| super::discovery::same_session(old, &summary)) {
                                        s.discovered.push(summary);
                                    }
                                }
                            }
                            Err(error) => {
                                s.discovery_errors.insert(key, error);
                            }
                        }
                        cx.notify();
                    }).ok();
                });
                self.discovery_tasks.insert((choice.id.clone(), folder.clone()), task);
            }
        }
    }

    pub fn discovery_status(&self, folders: &[PathBuf]) -> (bool, Option<String>) {
        let relevant = |key: &(String, PathBuf)| folders.contains(&key.1);
        let loading = self.discovery_tasks.keys().any(relevant);
        let errors: Vec<String> = self.discovery_errors.iter().filter(|(k, _)| relevant(k))
            .map(|((id, _), error)| format!("{}: {error}", self.agent_name(id)))
            .collect();
        (loading, (!errors.is_empty()).then(|| errors.join("\n")))
    }

    pub fn project_icon(&self, folder: &Path) -> Option<&super::project_icons::ProjectIcon> {
        super::project_icons::for_folder(&self.project_icons, folder)
    }

    /// Kuana's agent first, then the registry's, installed ones first.
    pub fn choices(&self) -> Vec<AgentChoice> {
        let mut choices = vec![AgentChoice {
            id: KUANA_AGENT.into(),
            name: "Kuana Agent".into(),
            description: "Kuana's own agent, on the model you choose in Settings → AI".into(),
            installed: true,
            installing: false,
            update: false,
            error: None,
        }];
        let mut others: Vec<AgentChoice> = self
            .registry
            .iter()
            .filter(|e| e.install_kind().is_some())
            .map(|e| AgentChoice {
                id: e.id.clone(),
                name: e.name.clone(),
                description: e.description.clone(),
                installed: self.installed.contains_key(&e.id),
                installing: self.installing.contains_key(&e.id),
                update: self.installed.get(&e.id).is_some_and(|v| !e.version.is_empty() && *v != e.version),
                error: self.errors.get(&e.id).cloned(),
            })
            .collect();
        others.sort_by(|a, b| b.installed.cmp(&a.installed).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        choices.extend(others);
        choices
    }

    pub fn agent_name(&self, id: &str) -> String {
        if id == KUANA_AGENT {
            return "Kuana Agent".into();
        }
        self.registry.iter().find(|e| e.id == id).map_or_else(|| id.to_string(), |e| e.name.clone())
    }

    /// Removes an installed agent (to the Trash). Sessions already running
    /// keep their process.
    pub fn uninstall(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_string();
        let job = cx.background_executor().spawn({
            let id = id.clone();
            async move { install::uninstall(&id) }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |s, cx| {
                match result {
                    Ok(()) => s.errors.remove(&id),
                    Err(error) => s.errors.insert(id, format!("Couldn't uninstall: {error}")),
                };
                s.refresh_installed(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads what's installed again (in the background).
    /// The registry's agents and every folder in Kuana's agents folder, so
    /// what's installed is known before the registry is (offline too).
    fn refresh_installed(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<String> = self.registry.iter().map(|e| e.id.clone()).collect();
        let read = cx.background_executor().spawn(async move {
            let folders = install::agents_dir().and_then(|d| std::fs::read_dir(d).ok());
            ids.extend(folders.into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()));
            ids.sort();
            ids.dedup();
            ids.into_iter().filter_map(|id| install::installed(&id).map(|i| (id, i.version().to_string()))).collect()
        });
        cx.spawn(async move |this, cx| {
            let installed = read.await;
            this.update(cx, |s, cx| {
                s.installed = installed;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Installs (or updates) a registry agent in the background.
    pub fn install(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.registry.iter().find(|e| e.id == id).cloned() else { return };
        if self.installing.contains_key(id) {
            return;
        }
        self.errors.remove(id);
        let job = cx.background_executor().spawn(async move { install::install(&entry) });
        let key = id.to_string();
        let task = cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |s, cx| {
                s.installing.remove(&key);
                match result {
                    // Known at once: a session waiting for it starts now.
                    Ok(installed) => {
                        s.installed.insert(key, installed.version().to_string());
                    }
                    Err(error) => {
                        s.errors.insert(key, format!("Couldn't install: {error}"));
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.installing.insert(id.to_string(), task);
        cx.notify();
    }

    /// How a session with `agent` starts in `cwd`.
    pub fn launcher(&self, agent: &str, cwd: &Path, cx: &App) -> Result<Launcher, String> {
        if agent == KUANA_AGENT {
            let settings = Settings::get(cx).ai.clone().unwrap_or_default();
            return Ok(Launcher::Kuana(std::sync::Arc::new(move || settings.choice())));
        }
        let installed = install::installed(agent).ok_or_else(|| format!("{} isn't installed", self.agent_name(agent)))?;
        install::launch(&installed, cwd).map(Launcher::Process)
    }

    /// A new session (not started until its first prompt).
    pub fn new_session(&mut self, agent: &str, cwd: &Path, cx: &mut Context<Self>) -> Result<Entity<Session>, String> {
        let launcher = self.launcher(agent, cwd, cx)?;
        let name = self.agent_name(agent);
        let session = cx.new(|_| Session::new(agent.to_string(), name, cwd.to_path_buf(), launcher));
        self.adopt(&session, cx);
        Ok(session)
    }

    /// Has a session that hasn't sent anything work somewhere else (its own
    /// worktree, or back in the project folder): its agent starts over there.
    pub fn move_session(&mut self, session: &Entity<Session>, cwd: std::path::PathBuf, worktree: Option<super::worktree::Worktree>, cx: &mut Context<Self>) -> Result<(), String> {
        let agent = session.read(cx).agent_id.clone();
        let launcher = self.launcher(&agent, &cwd, cx)?;
        session.update(cx, |s, cx| s.move_to(cwd, worktree, launcher, cx));
        cx.notify();
        Ok(())
    }

    /// A session's summary, open or saved.
    pub fn summary_of(&self, id: &str, cx: &App) -> Option<history::Summary> {
        match self.sessions.iter().find(|s| s.read(cx).id == id) {
            Some(session) => Some(session.read(cx).summary()),
            None => self.saved.iter().chain(&self.discovered).find(|s| s.id == id).cloned(),
        }
    }

    pub fn can_rename(&self, id: &str, cx: &App) -> bool {
        self.summary_of(id, cx).is_some_and(|s| super::opencode::can_rename(&s))
    }

    /// Provider first: a failed request must not become a local-only rename.
    pub fn rename(&mut self, id: &str, title: String, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let summary = self.summary_of(id, cx).filter(super::opencode::can_rename);
        let title = title.trim().to_string();
        let Some(summary) = summary.filter(|_| !title.is_empty()) else {
            return Task::ready(Err("Only existing OpenCode sessions can be renamed, with a non-empty title".into()));
        };
        let remote = summary.acp_session.clone().unwrap();
        if !self.renaming.insert(remote.clone()) {
            return Task::ready(Err("This session is already being renamed".into()));
        }
        let request = {
            let cwd = summary.cwd.clone();
            let remote = remote.clone();
            let title = title.clone();
            cx.background_executor().spawn(async move { super::opencode::rename(&cwd, &remote, &title) })
        };
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let ids = this.update(cx, |store, cx| {
                store.renaming.remove(&remote);
                if result.is_err() {
                    return Vec::new();
                }
                let mut ids = Vec::new();
                for old in store.saved.iter_mut().chain(&mut store.discovered) {
                    if super::discovery::same_session(old, &summary) {
                        old.title = title.clone();
                        ids.push(old.id.clone());
                    }
                }
                for session in &store.sessions {
                    if super::discovery::same_session(&session.read(cx).summary(), &summary) {
                        ids.push(session.read(cx).id.clone());
                        session.update(cx, |s, cx| s.renamed(title.clone(), cx));
                    }
                }
                cx.notify();
                ids
            }).map_err(|e| e.to_string())?;
            result?;
            cx.background_executor().spawn(async move {
                for id in ids {
                    history::rename(&id, &title).map_err(|e| format!("Renamed in OpenCode, but couldn't save the title in Kuana: {e}"))?;
                }
                Ok(())
            }).await
        })
    }

    /// An open session by id, or a saved one opened.
    pub fn open(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Entity<Session>> {
        if let Some(session) = self.sessions.iter().find(|s| s.read(cx).id == id) {
            return Some(session.clone());
        }
        let local = history::load(id);
        let external = local.is_none();
        let saved = local.or_else(|| {
            let summary = self.discovered.iter().find(|s| s.id == id)?.clone();
            Some(history::Saved { summary, transcript: Default::default(), checkpoints: Default::default() })
        })?;
        // Discovery might have raced with a local session acquiring its ACP id.
        if let Some(session) = self.sessions.iter().find(|s| super::discovery::same_session(&s.read(cx).summary(), &saved.summary)) {
            return Some(session.clone());
        }
        let launcher = match self.launcher(&saved.summary.agent, &saved.summary.cwd, cx) {
            Ok(launcher) => launcher,
            // Its agent is gone: the transcript still opens, Kuana's agent
            // takes the next prompt.
            Err(_) if !external => self.launcher(KUANA_AGENT, &saved.summary.cwd, cx).ok()?,
            Err(_) => return None,
        };
        let session = cx.new(|_| Session::restored(saved, launcher));
        self.adopt(&session, cx);
        if external {
            session.update(cx, |s, cx| s.start(cx));
        }
        Some(session)
    }

    fn adopt(&mut self, session: &Entity<Session>, cx: &mut Context<Self>) {
        // Restored sessions need this too: after an upgrade, macOS may
        // not yet have been asked for newly added permissions (Dock badges).
        #[cfg(not(test))]
        if Settings::get(cx).agent_notifications() {
            static ASKED: std::sync::Once = std::sync::Once::new();
            ASKED.call_once(kuana_os::notify::prepare);
        }
        let id = session.read(cx).id.clone();
        let subscription = cx.subscribe(session, |store, session, event: &SessionEvent, cx| {
            if matches!(event, SessionEvent::Finished | SessionEvent::TitleChanged) {
                let summary = session.read(cx).summary();
                if !session.read(cx).transcript.entries.is_empty() {
                    store.saved.retain(|s| s.id != summary.id);
                    store.saved.insert(0, summary);
                }
                cx.notify();
            }
        });
        self.subscriptions.insert(id.clone(), subscription);
        // Session state also drives the app-wide Dock badge, including when
        // a workspace marks a completed session as read.
        let observed = cx.observe(session, |store, _, cx| {
            store.sync_awake(cx);
            store.sync_badge(cx);
        });
        self.subscriptions.insert(format!("{id}:awake"), observed);
        self.sessions.push(session.clone());
        cx.notify();
    }

    fn sync_badge(&mut self, cx: &App) {
        let count = self.sessions.iter().filter(|session| {
            let session = session.read(cx);
            session.unread_completion || (session.needs_you() && !session.attention_read)
        }).count();
        if count != self.badge_count {
            self.badge_count = count;
            kuana_os::notify::set_badge(count);
        }
    }

    /// Keeps the computer awake while any session works (not while it waits
    /// for the user's answer: nothing goes on then), if `agent_keep_awake`.
    fn sync_awake(&mut self, cx: &mut Context<Self>) {
        let wanted = Settings::get(cx).agent_keep_awake()
            && self.sessions.iter().any(|s| {
                let s = s.read(cx);
                s.working() && s.state != super::session::State::Waiting
            });
        if wanted == self.keep_awake {
            return;
        }
        self.keep_awake = wanted;
        if !wanted {
            // Letting go may be a D-Bus call (Linux): off the UI thread.
            if let Some(awake) = self.awake.take() {
                cx.background_executor().spawn(async move { drop(awake) }).detach();
            }
            return;
        }
        let taken = cx.background_executor().spawn(async { kuana_os::power::keep_awake(AWAKE_REASON) });
        cx.spawn(async move |this, cx| {
            let awake = taken.await;
            this.update(cx, |s, cx| {
                // Wanted no longer (the turn ended meanwhile): dropped at once.
                if s.keep_awake && s.awake.is_none() {
                    s.awake = awake;
                } else if let Some(awake) = awake {
                    cx.background_executor().spawn(async move { drop(awake) }).detach();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Kuana quits: every live session is saved as it stands and its agent
    /// stopped (GPUI doesn't drop globals at quit, and an agent's process
    /// would outlive Kuana).
    fn quit(&mut self, cx: &mut Context<Self>) {
        self.discovery_tasks.clear();
        for session in std::mem::take(&mut self.sessions) {
            session.update(cx, |s, _| s.shut_down(true));
            // Quitting: removed now, not in the background.
            if let Some(wt) = unused_worktree(session.read(cx)) {
                let _ = super::worktree::remove(&wt, true);
            }
        }
        self.subscriptions.clear();
        self.sync_badge(cx);
    }

    /// Closes a session: its agent stops (it stays saved).
    pub fn close(&mut self, id: &str, cx: &mut Context<Self>) {
        self.release(id, true, cx);
    }

    fn release(&mut self, id: &str, save: bool, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.iter().find(|s| s.read(cx).id == id).cloned() {
            session.update(cx, |s, cx| {
                s.shut_down(save);
                cx.notify();
            });
            if let Some(wt) = unused_worktree(session.read(cx)) {
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = super::worktree::remove(&wt, true) {
                            eprintln!("couldn't remove the unused worktree {}: {err}", wt.checkout.display());
                        }
                    })
                    .detach();
            }
        }
        self.sessions.retain(|s| s.read(cx).id != id);
        self.subscriptions.remove(id);
        self.subscriptions.remove(&format!("{id}:awake"));
        self.sync_awake(cx);
        self.sync_badge(cx);
        cx.notify();
    }

    /// Deletes a session for good (a save still on its way is dropped:
    /// `history` remembers it's deleted).
    pub fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(summary) = self.summary_of(id, cx) {
            for external in &self.discovered {
                if super::discovery::same_session(external, &summary) {
                    self.hidden.insert(external.id.clone());
                }
            }
        }
        self.discovered.retain(|s| !self.hidden.contains(&s.id));
        // Its agent's own id, which a session not saved yet knows only live.
        let acp = self.sessions.iter().find(|s| s.read(cx).id == id).and_then(|s| s.read(cx).acp_session().map(str::to_string));
        if let Some(acp) = acp {
            super::kuana_agent::forget(&acp);
        }
        self.release(id, false, cx);
        self.saved.retain(|s| s.id != id);
        let id = id.to_string();
        cx.background_executor()
            .spawn(async move {
                let _ = history::delete(&id);
            })
            .detach();
        cx.notify();
    }

    /// The sessions of a project (open ones and saved ones), newest first.
    pub fn sessions_in(&self, folders: &[std::path::PathBuf], cx: &App) -> Vec<Row> {
        let inside = |cwd: &Path| folders.iter().any(|f| cwd.starts_with(f));
        let mut rows: Vec<Row> = self
            .sessions
            .iter()
            .filter(|s| inside(s.read(cx).folder()))
            .map(|s| {
                let session = s.read(cx);
                Row { summary: session.summary(), live: Some(s.clone()), external: false }
            })
            .collect();
        for saved in &self.saved {
            if inside(saved.folder()) && !rows.iter().any(|r| super::discovery::same_session(&r.summary, saved)) {
                rows.push(Row { summary: saved.clone(), live: None, external: false });
            }
        }
        for summary in &self.discovered {
            if super::discovery::in_folders(summary, folders) && !rows.iter().any(|r| super::discovery::same_session(&r.summary, summary)) {
                rows.push(Row { summary: summary.clone(), live: None, external: true });
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.summary.updated));
        rows
    }

    pub fn live(&self) -> &[Entity<Session>] {
        &self.sessions
    }
}

/// The worktree of a session that never sent anything (it isn't saved, so
/// nothing would ever find its worktree again): it goes with the session.
fn unused_worktree(session: &Session) -> Option<super::worktree::Worktree> {
    session.worktree.clone().filter(|wt| !wt.removed && session.transcript.entries.is_empty())
}

/// A session in the Agents view.
pub struct Row {
    pub summary: history::Summary,
    pub live: Option<Entity<Session>>,
    pub external: bool,
}
