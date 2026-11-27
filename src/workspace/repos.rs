//! Git across the project's folders and their nested working trees: each
//! folder/repository has a `GitStore` of its own.
//! One of them is shown (`Workspace::git`): the Commit view, the branch, the
//! log and Git operations are its. It follows the active file's repository,
//! and the Commit view's repository picker switches it by hand. What covers
//! files anywhere (the tree's colors, editors' changed lines, status read
//! after changes on disk, background fetches) goes to each file's own
//! repository. Two folders in one repository share its status: the first
//! folder's store stands for it.

use super::*;

/// A project folder's or discovered working tree's Git store.
pub(super) struct FolderRepo {
    pub(super) folder: PathBuf,
    pub(super) store: Entity<GitStore>,
    /// The primary folder's store is subscribed to for as long as the
    /// window lives (`primary_git`); the others for as long as their folder
    /// is in the project.
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    /// Gives every project folder a store (the primary's is `primary_git`),
    /// drops removed folders' and has the new ones find their repository.
    /// The shown store stays shown while its folder is in the project.
    pub(super) fn sync_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self.folders.as_ref().map(|p| p.folders().to_vec()).unwrap_or_default();
        let Some(primary) = folders.first().cloned() else {
            self.repos.clear();
            let primary = self.primary_git.clone();
            self.show_repo(primary, cx);
            return;
        };
        let before: Vec<PathBuf> = self.repos.iter().map(|r| r.folder.clone()).collect();
        self.repos.retain(|r| folders.iter().any(|f| r.folder.starts_with(f)) && r.folder != primary);
        let mut repos = Vec::new();
        for (ix, folder) in folders.iter().enumerate() {
            let existing = self.repos.iter().position(|r| &r.folder == folder);
            let repo = match (ix, existing) {
                (0, _) => FolderRepo { folder: folder.clone(), store: self.primary_git.clone(), _subscriptions: Vec::new() },
                (_, Some(at)) => self.repos.remove(at),
                (_, None) => {
                    let store = cx.new(|_| GitStore::new());
                    let subscriptions = vec![cx.subscribe_in(&store, window, Self::on_git_event), cx.observe(&store, |_, _, cx| cx.notify())];
                    FolderRepo { folder: folder.clone(), store, _subscriptions: subscriptions }
                }
            };
            // The primary's is found by `detect_repo` (it also looks again when its folder comes back).
            if ix > 0 && !before.contains(folder) {
                let (dir, root) = (folder.clone(), Some(folder.clone()));
                repo.store.update(cx, |g, cx| g.detect(dir, root, cx));
            }
            repos.push(repo);
        }
        // Keep discovered stores (and their subscriptions/status) while scanning again.
        repos.append(&mut self.repos);
        self.repos = repos;
        // The shown store's folder went: the primary's is shown.
        if !self.repos.iter().any(|r| r.store == self.git) {
            let primary = self.primary_git.clone();
            self.show_repo(primary, cx);
        }
        self.scan_repos(window, cx);
    }

    /// Finds nested working trees off the UI thread. Replacing the task cancels
    /// stale results when folders are opened, removed or rescanned meanwhile.
    pub(super) fn scan_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.folders.clone() else { return };
        let folders = project.folders().to_vec();
        self.repo_scan = Some(cx.spawn_in(window, async move |this, cx| {
            let scan_folders = folders.clone();
            let found = cx.background_executor().spawn(async move { nested_repositories(&scan_folders) }).await;
            this.update_in(cx, |ws, window, cx| {
                if ws.folders.as_ref().is_none_or(|p| p.folders() != folders.as_slice()) {
                    return;
                }
                ws.repos.retain(|r| folders.contains(&r.folder) || found.contains(&r.folder));
                for repo in &ws.repos {
                    if repo.store.read(cx).repo() == Some(&repo.folder) && !found.contains(&repo.folder) {
                        repo.store.update(cx, |g, cx| g.detect(repo.folder.clone(), Some(repo.folder.clone()), cx));
                    }
                }
                for folder in found {
                    if let Some(repo) = ws.repos.iter().find(|r| r.folder == folder) {
                        if repo.store.read(cx).repo() != Some(&folder) {
                            repo.store.update(cx, |g, cx| g.detect(folder.clone(), Some(folder.clone()), cx));
                        }
                        continue;
                    }
                    let store = cx.new(|_| GitStore::new());
                    let subscriptions = vec![cx.subscribe_in(&store, window, Self::on_git_event), cx.observe(&store, |_, _, cx| cx.notify())];
                    store.update(cx, |g, cx| g.detect(folder.clone(), Some(folder.clone()), cx));
                    ws.repos.push(FolderRepo { folder, store, _subscriptions: subscriptions });
                }
                if !ws.repos.iter().any(|r| r.store == ws.git) {
                    ws.show_repo(ws.primary_git.clone(), cx);
                }
                ws.select_available_repo(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// An opened container has no repository of its own: show the first one
    /// found below it rather than leaving the Commit view on "Initialize".
    pub(super) fn select_available_repo(&mut self, cx: &mut Context<Self>) {
        if !self.has_repo(cx)
            && let Some((store, _)) = self.repositories(cx).into_iter().next()
        {
            self.show_repo(store, cx);
        }
    }

    /// The stores standing for the project's distinct repositories, in
    /// folder order, with each one's repository (folders outside any
    /// repository left out).
    pub(super) fn repositories(&self, cx: &App) -> Vec<(Entity<GitStore>, PathBuf)> {
        let mut out: Vec<(Entity<GitStore>, PathBuf)> = Vec::new();
        for repo in &self.repos {
            let Some(root) = repo.store.read(cx).repo().cloned() else { continue };
            if !out.iter().any(|(_, r)| *r == root) {
                out.push((repo.store.clone(), root));
            }
        }
        out
    }

    pub(super) fn total_git_changes(&self, cx: &App) -> usize {
        let repos = self.repositories(cx);
        if repos.is_empty() {
            return self.git_status(cx).files.len();
        }
        repos.iter().map(|(store, _)| store.read(cx).status().files.len()).sum()
    }

    /// The store of the repository holding `path` (the innermost one: a
    /// folder's repository can sit inside another folder's).
    pub(super) fn store_for(&self, path: &Path, cx: &App) -> Option<Entity<GitStore>> {
        innermost(path, &self.repositories(cx)).cloned()
    }

    /// Shows another repository: the Commit view, branch and log are its.
    pub(super) fn show_repo(&mut self, store: Entity<GitStore>, cx: &mut Context<Self>) {
        if store == self.git {
            return;
        }
        self.git_repo_collapsed = false;
        self.git = store;
        self.repo_changed(cx);
        let status = self.git_status(cx);
        self.git_panel.update(cx, |p, cx| p.set_status(status, cx));
        // Its stashes come with a whole read.
        self.git.update(cx, |g, cx| g.refresh(cx));
        cx.notify();
    }

    pub(super) fn toggle_repository(&mut self, store: Entity<GitStore>, cx: &mut Context<Self>) {
        if store == self.git {
            self.git_repo_collapsed = !self.git_repo_collapsed;
            cx.notify();
        } else {
            self.show_repo(store, cx);
        }
    }

    /// The active file moved: the repository it's in is shown, when it has one.
    pub(super) fn follow_active_repo(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.active_item(cx).and_then(|t| t.path(cx)) else { return };
        if let Some(store) = self.store_for(&path, cx) {
            self.show_repo(store, cx);
        }
    }

    /// The Commit view's repository picker: each repository, by its folder's
    /// name and branch, the shown one checked.
    pub(super) fn open_repository_menu(&mut self, position: gpui::Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let mut entries = Vec::new();
        let mut actions = Vec::new();
        for (store, root) in self.repositories(cx) {
            let branch = store.read(cx).status().branch.clone().unwrap_or_default();
            let name = crate::project_folders::folder_name(&root);
            let label = if branch.is_empty() { name } else { format!("{name}  ·  {branch}") };
            let icon = if store == self.git { Icon::Check } else { Icon::GitBranch };
            entries.push(MenuEntry::item(label, icon));
            actions.push(Some(MenuAction::ShowRepository(store)));
        }
        self.show_context_menu(entries, actions, position, None, window, cx);
    }

    /// Every store's tree data together: changed and ignored paths of all
    /// the project's repositories. Merged once per change of any of them
    /// (`merged_git`): it's asked for on every frame, and the tree redraws
    /// only for new maps.
    pub(super) fn all_git_paths(&self, cx: &App) -> (Arc<HashMap<PathBuf, git::Change>>, Arc<HashSet<PathBuf>>) {
        let repos = self.repositories(cx);
        if let [(store, _)] = repos.as_slice() {
            let git = store.read(cx);
            return (git.paths().clone(), git.ignored().clone());
        }
        let parts: Vec<(Arc<HashMap<PathBuf, git::Change>>, Arc<HashSet<PathBuf>>)> =
            repos.iter().map(|(store, _)| (store.read(cx).paths().clone(), store.read(cx).ignored().clone())).collect();
        let key: Vec<(usize, usize)> = parts.iter().map(|(p, i)| (Arc::as_ptr(p) as *const () as usize, Arc::as_ptr(i) as *const () as usize)).collect();
        if let Some((cached, paths, ignored)) = self.merged_git.borrow().as_ref()
            && *cached == key
        {
            return (paths.clone(), ignored.clone());
        }
        let mut paths = HashMap::new();
        let mut ignored = HashSet::new();
        for (p, i) in &parts {
            paths.extend(p.iter().map(|(path, change)| (path.clone(), *change)));
            ignored.extend(i.iter().cloned());
        }
        let merged = (Arc::new(paths), Arc::new(ignored));
        *self.merged_git.borrow_mut() = Some((key, merged.0.clone(), merged.1.clone()));
        merged
    }
}

/// Look for `.git` directories AND files (worktrees/submodules), without
/// following directory symlinks or walking Git internals/dependency caches.
/// Use the project filesystem so remote folders work too.
fn nested_repositories(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = folders.to_vec();
    while let Some(dir) = pending.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = crate::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == ".git" {
                found.push(dir.clone());
                continue;
            }
            let name = name.to_string_lossy();
            if name.starts_with('.') || matches!(name.as_ref(), "node_modules" | "target" | "vendor" | "venv" | "__pycache__") {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
                pending.push(entry.path());
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Of `repos` (each with its working tree's root), the one holding `path`
/// deepest: a repository nested in another (a submodule, a folder's own
/// repository inside another folder's) owns its files.
fn innermost<'a, T>(path: &Path, repos: &'a [(T, PathBuf)]) -> Option<&'a T> {
    repos.iter().filter(|(_, root)| path.starts_with(root)).max_by_key(|(_, root)| root.components().count()).map(|(repo, _)| repo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn container_repositories_are_shown_routed_and_rediscovered(cx: &mut gpui::TestAppContext) {
        use super::super::harness::*;

        init(cx);
        if !git::is_available() {
            return;
        }
        crate::git_store::NO_GIT.with(|off| off.set(false));
        let project = TempProject::new(&[("frontend/app.txt", "web\n"), ("services/backend/app.txt", "api\n")]);
        let frontend = project.path("frontend");
        let backend = project.path("services/backend");
        git::init(&frontend).unwrap();
        git::init(&backend).unwrap();
        let ws = workspace(cx);
        ws.open_project(cx, &project.dir);
        ws.read(cx, |ws, cx| {
            assert!(ws.has_repo(cx), "a child repository should be selected automatically");
            assert_eq!(ws.repositories(cx).len(), 2);
            assert_eq!(ws.total_git_changes(cx), 2);
            assert_eq!(ws.store_for(&frontend.join("app.txt"), cx).unwrap().read(cx).repo(), Some(&frontend));
            assert_eq!(ws.store_for(&backend.join("app.txt"), cx).unwrap().read(cx).repo(), Some(&backend));
        });
        ws.open(cx, &backend.join("app.txt"));
        ws.read(cx, |ws, cx| assert_eq!(ws.repo(cx), Some(backend.clone())));
        ws.update(cx, |ws, _, cx| {
            let store = ws.git.clone();
            ws.toggle_repository(store.clone(), cx);
            assert!(ws.git_repo_collapsed);
            assert_eq!(ws.repo(cx), Some(backend.clone()));
            ws.follow_active_repo(cx);
            assert!(ws.git_repo_collapsed, "following the same file must not reopen a folded repository");
            ws.toggle_repository(store, cx);
            assert!(!ws.git_repo_collapsed);
            ws.toggle_repository(ws.git.clone(), cx);
            let other = ws.store_for(&frontend.join("app.txt"), cx).unwrap();
            ws.toggle_repository(other, cx);
            assert!(!ws.git_repo_collapsed, "selecting another repository unfolds it");
            let backend_store = ws.store_for(&backend.join("app.txt"), cx).unwrap();
            ws.show_repo(backend_store, cx);
        });

        // Repeated scans retain stores/status instead of making duplicate repositories.
        ws.update(cx, |ws, window, cx| ws.scan_repos(window, cx));
        settle(cx);
        ws.read(cx, |ws, cx| {
            assert_eq!(ws.repositories(cx).len(), 2);
            assert_eq!(ws.repo(cx), Some(backend.clone()));
        });

        // A repository removed while selected falls back to a surviving one.
        std::fs::rename(backend.join(".git"), backend.join(".disabled-git")).unwrap();
        ws.update(cx, |ws, window, cx| ws.scan_repos(window, cx));
        settle(cx);
        ws.read(cx, |ws, cx| {
            assert_eq!(ws.repositories(cx).len(), 1);
            assert_eq!(ws.repo(cx), Some(frontend.clone()));
        });
        crate::git_store::NO_GIT.with(|off| off.set(true));
    }

    #[test]
    fn discovers_nested_repositories_in_a_container_without_git() {
        let project = super::super::harness::TempProject::new(&[
            ("frontend/.git/HEAD", "ref: refs/heads/main\n"),
            ("services/backend/.git/HEAD", "ref: refs/heads/main\n"),
            ("docs/readme.md", "Not a repository"),
        ]);
        assert_eq!(nested_repositories(&[project.dir.clone()]), vec![project.path("frontend"), project.path("services/backend")]);
    }

    #[test]
    fn discovers_worktree_files_nested_repositories_and_overlapping_roots_once() {
        let project = super::super::harness::TempProject::new(&[
            (".git/HEAD", "ref: refs/heads/main\n"),
            (".git/internal/.git/HEAD", "Must not be scanned"),
            ("api/.git", "gitdir: ../.git/worktrees/api\n"),
            ("api/module/.git", "gitdir: ../../.git/modules/module\n"),
            ("node_modules/dependency/.git/HEAD", "Must not be scanned"),
            ("target/build/.git/HEAD", "Must not be scanned"),
        ]);
        assert_eq!(
            nested_repositories(&[project.dir.clone(), project.path("api")]),
            vec![project.dir.clone(), project.path("api"), project.path("api/module")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn discovery_does_not_follow_symlink_cycles() {
        let project = super::super::harness::TempProject::new(&[("api/.git/HEAD", "ref: refs/heads/main\n")]);
        std::os::unix::fs::symlink(&project.dir, project.path("api/loop")).unwrap();
        assert_eq!(nested_repositories(&[project.dir.clone()]), vec![project.path("api")]);
    }

    #[test]
    fn a_file_belongs_to_the_innermost_repository() {
        let repos = [("outer", PathBuf::from("/w")), ("api", PathBuf::from("/w/api")), ("web", PathBuf::from("/x/web"))];
        assert_eq!(innermost(Path::new("/w/api/src/main.rs"), &repos), Some(&"api"));
        assert_eq!(innermost(Path::new("/w/docs/a.md"), &repos), Some(&"outer"));
        assert_eq!(innermost(Path::new("/x/web/app.ts"), &repos), Some(&"web"));
        // Whole components: /w/apis is the outer repository's.
        assert_eq!(innermost(Path::new("/w/apis/a.rs"), &repos), Some(&"outer"));
        assert_eq!(innermost(Path::new("/elsewhere/a.rs"), &repos), None);
    }
}
