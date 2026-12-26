//! Git worktrees, one for each agent. Legatus makes them itself, so it knows where the work
//! is: a later part starts with the changes of the parts it needs, the tribune sees what was
//! really changed, and in the end everything is on one branch.

use crate::error::{LegatusError, Result};
use crate::models::{Mission, MissionStatus, TaskNode, TaskStatus, Topology};
use parking_lot::Mutex;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Git locks a repository while it adds a worktree, and does not wait for its turn.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Where one agent works.
#[derive(Debug, Clone)]
pub struct Tree {
    root: PathBuf,
    /// The same folder within the worktree as the order names in the repository.
    pub folder: PathBuf,
    branch: String,
    /// What it started from, with the changes of others already in it.
    base: String,
    /// Branches it needs, but which are in conflict with each other.
    pub conflicts: Vec<String>,
    /// Where parts it needs were done in another repository.
    pub elsewhere: Vec<PathBuf>,
}

/// Worktrees are kept next to the records, outside of your repository.
pub fn home(database: &str) -> PathBuf {
    if database == ":memory:" {
        return std::env::temp_dir().join("legatus-worktrees");
    }
    let database = std::path::absolute(database).unwrap_or_else(|_| database.into());
    database.with_file_name("worktrees")
}

/// The branch that has the work of a whole mission.
pub fn mission_branch(mission: &str) -> String {
    format!("legatus/{}", short(mission))
}

pub fn task_branch(mission: &str, key: &str) -> String {
    format!("{}-{}", mission_branch(mission), slug(key))
}

fn short(id: &str) -> String {
    id.chars().filter(char::is_ascii_alphanumeric).take(8).collect()
}

/// A key as part of a branch and of a path. Two keys never become the same.
fn slug(key: &str) -> String {
    let clean: String =
        key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).take(48).collect();
    if clean == key {
        return clean;
    }
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    format!("{clean}-{:08x}", hasher.finish() as u32)
}

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(folder).args(args).stdin(Stdio::null());
    // Set when Legatus itself was started by a git hook. They would point somewhere else.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        command.env_remove(name);
    }
    let output = command.output().map_err(|e| LegatusError::Validation(format!("git could not be started: {e}")))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_string());
    }
    let said = if output.stderr.is_empty() { &output.stdout } else { &output.stderr };
    let what = args.iter().find(|a| **a != "-c" && !a.contains('=')).unwrap_or(&args[0]);
    Err(LegatusError::Validation(format!("git {what}: {}", String::from_utf8_lossy(said).trim())))
}

/// Commit or merge without asking anybody anything, and without the hooks meant for people.
fn record(folder: &Path, args: &[&str]) -> Result<String> {
    let mut all = vec!["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"];
    if git(folder, &["config", "user.email"]).is_err() {
        all.extend(["-c", "user.name=Legatus", "-c", "user.email=legatus@localhost"]);
    }
    all.extend(args);
    git(folder, &all)
}

/// The repository a folder belongs to, whichever of its worktrees that is.
fn repository_of(folder: &Path) -> Option<PathBuf> {
    git(folder, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).ok().map(PathBuf::from)
}

fn commit_of(folder: &Path, name: &str) -> Option<String> {
    git(folder, &["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]).ok()
}

/// Make a worktree on a branch of its own, and bring in the branches it builds on.
pub fn open(home: &Path, branch: String, folder: &Path, builds_on: &[String]) -> Result<Tree> {
    let _turn = ONE_AT_A_TIME.lock();
    let top = git(folder, &["rev-parse", "--show-toplevel"]).map_err(|_| {
        LegatusError::Validation(format!(
            "worktrees need a git repository, and {} is not in one. Turn worktrees off, or run `git init`",
            folder.display()
        ))
    })?;
    let top = PathBuf::from(top);
    let prefix = git(folder, &["rev-parse", "--show-prefix"])?;
    let head = commit_of(&top, "HEAD").ok_or_else(|| {
        LegatusError::Validation("worktrees start from the last commit, and there is none yet".into())
    })?;
    std::fs::create_dir_all(home)?;
    // In case somebody keeps the records inside of a repository.
    let ignore = home.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n")?;
    }
    let root = home.join(branch.trim_start_matches("legatus/"));
    record(&top, &["worktree", "add", "--quiet", "-b", &branch, &root.display().to_string(), &head])?;

    let mut tree = Tree {
        folder: root.join(prefix).components().collect(),
        root,
        branch,
        base: head,
        conflicts: Vec::new(),
        elsewhere: Vec::new(),
    };
    if let Err(error) = tree.build_on(home, builds_on) {
        tree.take_away();
        let _ = git(&top, &["branch", "-D", &tree.branch]);
        return Err(error);
    }
    Ok(tree)
}

/// The branches with what the earlier orders of a campaign have changed. One that was
/// recalled or failed never got to bring its work together, so there it is those of the
/// parts that were done.
pub fn earlier_work(folder: &Path, earlier: &[(Mission, Vec<TaskNode>)]) -> Vec<String> {
    let mut branches = Vec::new();
    for (mission, tasks) in earlier {
        let all = mission_branch(&mission.id);
        let cut_short = matches!(mission.status, MissionStatus::Cancelled | MissionStatus::Failed);
        if commit_of(folder, &all).is_some() {
            branches.push(all);
        } else if cut_short && is_shared(mission) {
            let done = tasks.iter().filter(|t| t.status == TaskStatus::Completed);
            branches.extend(done.map(|t| task_branch(&mission.id, &t.key)));
        }
    }
    branches
}

/// Whether everybody did a part of the same work, rather than all of it.
fn is_shared(mission: &Mission) -> bool {
    matches!(mission.topology, Topology::Legion | Topology::Dag)
}

impl Tree {
    fn build_on(&mut self, home: &Path, branches: &[String]) -> Result<()> {
        for other in branches {
            if commit_of(&self.root, other).is_some() {
                if !self.bring_in(other)? {
                    self.conflicts.push(other.clone());
                }
                continue;
            }
            // What was done without a worktree has no branch, and no folder here either.
            let place = home.join(other.trim_start_matches("legatus/"));
            if place.is_dir() {
                self.elsewhere.push(place);
            }
        }
        std::fs::create_dir_all(&self.folder)?;
        self.base = git(&self.root, &["rev-parse", "HEAD"])?;
        Ok(())
    }

    /// Whether it went in. If it is in conflict, everything is as it was.
    fn bring_in(&self, branch: &str) -> Result<bool> {
        let message = format!("Bring in {branch}");
        // Your own settings may only allow merges of another kind.
        let merged = record(&self.root, &["merge", "--quiet", "--ff", "--no-edit", "-m", &message, branch]);
        let Err(error) = merged else { return Ok(true) };
        let in_conflict = !git(&self.root, &["ls-files", "--unmerged"])?.is_empty();
        let _ = git(&self.root, &["merge", "--abort"]);
        if in_conflict { Ok(false) } else { Err(error) }
    }

    /// Repositories that an agent made or cloned in here. Git would only record that they
    /// exist, and not what is in them.
    fn repositories_within(&self) -> Result<Vec<String>> {
        let links = |list: String| -> Vec<String> {
            let entries = list.split('\0').filter(|e| e.starts_with("160000 "));
            entries.filter_map(|e| e.split_once('\t')).map(|(_, path)| path.to_string()).collect()
        };
        let before = links(git(&self.root, &["ls-tree", "-r", "-z", &self.base])?);
        let modules = std::fs::read_to_string(self.root.join(".gitmodules")).unwrap_or_default();
        let is_module = |path: &String| {
            modules.lines().filter_map(|l| l.trim().strip_prefix("path")).any(|l| l.trim_start_matches([' ', '=']) == path)
        };
        let mut found = links(git(&self.root, &["ls-files", "--stage", "-z"])?);
        found.retain(|path| !before.contains(path) && !is_module(path));
        let unknown = git(&self.root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        found.extend(unknown.split('\0').filter_map(|path| path.strip_suffix('/')).map(String::from));
        Ok(found)
    }

    /// Make plain folders of the repositories in here. Their history is kept next to the
    /// worktree.
    fn take_in_repositories(&self) -> Result<()> {
        // Taking one in can bring to light another one within.
        for _ in 0..16 {
            let found = self.repositories_within()?;
            if found.is_empty() {
                break;
            }
            for path in found {
                let _ = git(&self.root, &["rm", "--cached", "--quiet", "-r", "--ignore-unmatch", "--", &path]);
                let history = self.root.join(&path).join(".git");
                if history.symlink_metadata().is_ok() {
                    let name = self.root.file_name().unwrap_or_default().to_string_lossy();
                    let mut kept = self.root.with_file_name(format!("{name}.{}.git", slug(&path)));
                    if kept.exists() {
                        kept.set_extension(format!("{}.git", uuid::Uuid::new_v4().simple()));
                    }
                    std::fs::rename(&history, kept)?;
                }
            }
        }
        Ok(())
    }

    /// Record what was changed so far, so that others can build on it.
    pub fn commit(&self, title: &str) -> Result<()> {
        self.take_in_repositories()?;
        git(&self.root, &["add", "--all"])?;
        if !git(&self.root, &["status", "--porcelain"])?.is_empty() {
            let title = if title.trim().is_empty() { &self.branch } else { title };
            record(&self.root, &["commit", "--quiet", "--no-verify", "--cleanup=whitespace", "-m", title])?;
        }
        // An agent may have gone on to a branch of its own making.
        if commit_of(&self.root, "HEAD") != commit_of(&self.root, &format!("refs/heads/{}", self.branch)) {
            git(&self.root, &["branch", "--force", &self.branch, "HEAD"])?;
        }
        Ok(())
    }

    /// Everything the agent changed, for whoever has to judge it.
    pub fn diff(&self) -> Result<String> {
        let range = format!("{}..HEAD", self.base);
        let files = git(&self.root, &["diff", "--stat", &range])?;
        if files.is_empty() {
            return Ok(String::new());
        }
        Ok(format!("{files}\n\n{}", git(&self.root, &["diff", "--no-ext-diff", &range])?))
    }

    /// Take the folder away. The branch and what is on it stay.
    pub fn close(self) {
        let _turn = ONE_AT_A_TIME.lock();
        self.take_away();
    }

    fn take_away(&self) {
        let _ = git(&self.root, &["worktree", "remove", "--force", &self.root.display().to_string()]);
    }
}

/// Bring the work of all agents together on one branch, and say in Markdown where it is.
/// Empty when nobody changed anything. Agents of a wedge and of a circle all did the same
/// work, so theirs is not mixed: you choose. Nor is that of an order that was recalled.
pub fn gather(home: &Path, mission: &Mission, tasks: &[TaskNode]) -> String {
    let said = where_it_is(home, mission, tasks);
    if said.is_empty() { said } else { format!("## Where the changes are\n\n{said}") }
}

pub fn where_it_is(home: &Path, mission: &Mission, tasks: &[TaskNode]) -> String {
    let apart: Vec<(&TaskNode, &Path)> = tasks
        .iter()
        .filter_map(|t| Some((t, Path::new(t.working_dir.as_deref()?))))
        .filter(|(_, folder)| folder.starts_with(home))
        .collect();
    let has_new = |repository: &Path, branch: &str| {
        git(repository, &["rev-list", "--count", &format!("HEAD..{branch}")]).is_ok_and(|n| n != "0")
    };
    let ours = folder_of(mission, None).ok();
    let our_repository = ours.as_deref().and_then(repository_of);

    let mut branches: Vec<String> = Vec::new();
    let mut others: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for (task, folder) in apart.iter().filter(|(t, _)| t.status == TaskStatus::Completed) {
        let Some(repository) = repository_of(folder) else { continue };
        let branch = task_branch(&mission.id, &task.key);
        if Some(&repository) == our_repository.as_ref() {
            if ours.as_deref().is_some_and(|f| has_new(f, &branch)) {
                branches.push(branch);
            }
        } else if has_new(&repository, &branch) {
            match others.iter_mut().find(|(r, _)| *r == repository) {
                Some((_, known)) => known.push(branch),
                None => others.push((repository, vec![branch])),
            }
        }
    }

    let mut said = Vec::new();
    if let Some(folder) = ours.as_deref().filter(|_| !branches.is_empty()) {
        let together = is_shared(mission) && mission.status != MissionStatus::Cancelled;
        let all = together.then(|| open(home, mission_branch(&mission.id), folder, &branches));
        match all {
            Some(Ok(all)) => {
                said.push(format!(
                    "Everything that was changed is on the branch `{0}`. Your own files are as they were. \
                     `git merge {0}` takes it over.",
                    all.branch
                ));
                if !all.conflicts.is_empty() {
                    said.push(format!("Not in it, because of conflicts with the rest: {}.", listed(&all.conflicts)));
                }
                all.close();
            }
            other => {
                if let Some(Err(error)) = other {
                    said.push(format!("The changes could not be brought together: {error}"));
                }
                said.push(format!(
                    "Each agent's changes are on a branch of its own, and your own files are as they were. \
                     `git merge` takes one over: {}.",
                    listed(&latest(folder, branches))
                ));
            }
        }
    }
    for (repository, branches) in others {
        let name = if repository.ends_with(".git") { repository.parent().unwrap_or(&repository) } else { &repository };
        let last = latest(&repository, branches);
        said.push(format!("In the repository `{}`, changes are on: {}.", name.display(), listed(&last)));
    }
    for (task, folder) in apart.iter().filter(|(t, _)| t.status == TaskStatus::Failed) {
        let unsaved = git(folder, &["status", "--porcelain"]).is_ok_and(|s| !s.is_empty());
        let branch = task_branch(&mission.id, &task.key);
        if unsaved || repository_of(folder).is_some_and(|r| has_new(&r, &branch)) {
            said.push(format!("What `{}` did before it failed is in `{}`.", task.key, folder.display()));
        }
    }
    said.join("\n\n")
}

/// Leave out branches that others in the list go on from.
fn latest(repository: &Path, branches: Vec<String>) -> Vec<String> {
    let is_in = |a: &str, b: &str| git(repository, &["merge-base", "--is-ancestor", a, b]).is_ok();
    let gone_on = |i: usize| {
        let one = &branches[i];
        branches.iter().enumerate().any(|(j, other)| i != j && is_in(one, other) && (j > i || !is_in(other, one)))
    };
    (0..branches.len()).filter(|&i| !gone_on(i)).map(|i| branches[i].clone()).collect()
}

fn listed(branches: &[String]) -> String {
    branches.iter().map(|b| format!("`{b}`")).collect::<Vec<_>>().join(", ")
}

/// Where a task would be carried out without a worktree.
pub fn folder_of(mission: &Mission, task: Option<&TaskNode>) -> Result<PathBuf> {
    let named = task.and_then(|t| t.working_dir.clone()).or_else(|| mission.working_dir.clone());
    Ok(match named {
        Some(folder) => folder.into(),
        None => std::env::current_dir()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (repo, home) = (dir.path().join("repo"), dir.path().join("trees"));
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::write(repo.join("sub/a.txt"), "one\n").unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        record(&repo, &["commit", "--quiet", "-m", "first"]).unwrap();
        (dir, repo, home)
    }

    #[test]
    fn a_later_part_starts_with_the_changes_it_needs() {
        let (_dir, repo, home) = repository();
        let first = open(&home, "legatus/x-a".into(), &repo.join("sub"), &[]).unwrap();
        assert!(first.folder.ends_with("sub") && first.folder.join("a.txt").exists());
        std::fs::write(first.folder.join("new.txt"), "new\n").unwrap();
        first.commit("Add a file").unwrap();
        assert!(first.diff().unwrap().contains("+new"));

        let next = open(&home, "legatus/x-b".into(), &repo.join("sub"), &["legatus/x-a".into()]).unwrap();
        assert!(next.folder.join("new.txt").exists());
        assert_eq!(next.diff().unwrap(), "", "what others did is not its own work");
        assert!(!repo.join("sub/new.txt").exists(), "your own files are left alone");
        assert_eq!(git(&repo, &["status", "--porcelain"]).unwrap(), "");
    }

    #[test]
    fn a_conflict_is_named_and_leaves_nothing_half_done() {
        let (_dir, repo, home) = repository();
        for (branch, text) in [("legatus/x-a", "two\n"), ("legatus/x-b", "three\n")] {
            let tree = open(&home, branch.into(), &repo, &[]).unwrap();
            std::fs::write(tree.folder.join("sub/a.txt"), text).unwrap();
            tree.commit("Change it").unwrap();
        }
        let both = ["legatus/x-a".to_string(), "legatus/x-b".to_string()];
        let tree = open(&home, "legatus/x".into(), &repo, &both).unwrap();
        assert_eq!(tree.conflicts, ["legatus/x-b"]);
        assert_eq!(std::fs::read_to_string(tree.folder.join("sub/a.txt")).unwrap(), "two\n");
        assert_eq!(git(&tree.root, &["status", "--porcelain"]).unwrap(), "");
    }

    fn order(id: &str, topology: &str, status: &str, folder: &Path) -> Mission {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": "", "objective": "", "topology": topology, "status": status,
            "working_dir": folder, "commander_route": "", "worker_route": "", "critic_route": null,
            "max_concurrency": 1, "enable_critic": false, "max_revisions": 0, "final_output": null,
            "error": null, "usage": crate::models::UsageStats::default(), "config_json": null,
            "created_at": chrono::Utc::now(), "started_at": null, "completed_at": null,
        }))
        .unwrap()
    }

    /// Somebody writes a file in a worktree of their own, and is done.
    fn work(home: &Path, mission: &Mission, folder: &Path, key: &str, builds_on: &[String]) -> TaskNode {
        let tree = open(home, task_branch(&mission.id, key), folder, builds_on).unwrap();
        std::fs::write(tree.folder.join(format!("{key}.txt")), key).unwrap();
        tree.commit("").unwrap();
        let spec = serde_json::json!({"key": key, "title": "", "description": ""});
        let mut task = crate::orchestrator::dag::node(mission, serde_json::from_value(spec).unwrap());
        task.status = TaskStatus::Completed;
        task.working_dir = Some(tree.folder.display().to_string());
        task
    }

    #[test]
    fn your_own_git_settings_and_hooks_do_not_get_in_the_way() {
        let (_dir, repo, home) = repository();
        for (name, value) in [("merge.ff", "only"), ("commit.cleanup", "strip"), ("core.hooksPath", "hooks")] {
            git(&repo, &["config", name, value]).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let hook = repo.join("hooks/post-checkout");
            std::fs::create_dir(repo.join("hooks")).unwrap();
            std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mission = order("aaaaaaaa", "legion", "running", &repo);
        let tasks = ["one", "two", "three"].map(|key| work(&home, &mission, &repo, key, &[]));
        let note = gather(&home, &mission, &tasks);
        assert!(note.contains("`git merge legatus/aaaaaaaa`") && !note.contains("Not in it"), "{note}");
        let files = git(&repo, &["ls-tree", "--name-only", "legatus/aaaaaaaa"]).unwrap();
        for key in ["one", "two", "three"] {
            assert!(files.contains(&format!("{key}.txt")), "{files}");
        }
        assert!(!home.join("aaaaaaaa").exists(), "only the branch stays");
    }

    #[test]
    fn files_in_a_repository_that_an_agent_made_are_not_lost() {
        let (_dir, repo, home) = repository();
        for (key, commits) in [("fresh", false), ("filled", true)] {
            let tree = open(&home, format!("legatus/x-{key}"), &repo, &[]).unwrap();
            let service = tree.folder.join("my service");
            std::fs::create_dir_all(service.join("deep")).unwrap();
            for folder in [&service, &service.join("deep")] {
                std::fs::write(folder.join("main.txt"), "main\n").unwrap();
                git(folder, &["init", "--quiet"]).unwrap();
                if commits {
                    git(folder, &["add", "main.txt"]).unwrap();
                    record(folder, &["commit", "--quiet", "-m", "own"]).unwrap();
                }
            }
            tree.commit("Make a service").unwrap();
            std::fs::write(service.join("later.txt"), "later\n").unwrap();
            tree.commit("Go on").unwrap();
            let files = git(&repo, &["ls-tree", "-r", "--name-only", &tree.branch]).unwrap();
            for file in ["my service/main.txt", "my service/deep/main.txt", "my service/later.txt"] {
                assert!(files.contains(file), "{key}: {files}");
            }
            let kept = std::fs::read_dir(&home).unwrap().flatten().map(|e| e.file_name().into_string().unwrap());
            assert_eq!(kept.filter(|n| n.starts_with(&format!("x-{key}.")) && n.ends_with(".git")).count(), 2);
        }
    }

    #[test]
    fn work_in_another_repository_is_named() {
        let (_dir, repo, home) = repository();
        let (_other_dir, other, _) = repository();
        let mission = order("bbbbbbbb", "legion", "running", &repo);
        let there = work(&home, &mission, &other, "there", &[]);
        let next = open(&home, "legatus/bbbbbbbb-next".into(), &repo, &["legatus/bbbbbbbb-there".into()]).unwrap();
        assert_eq!(next.elsewhere, [home.join("bbbbbbbb-there")]);
        let note = gather(&home, &mission, &[there]);
        assert!(note.contains(&other.canonicalize().unwrap().display().to_string()), "{note}");
        assert!(note.contains("`legatus/bbbbbbbb-there`"), "{note}");
    }

    #[test]
    fn what_was_done_before_a_recall_is_named_and_carried_on() {
        let (_dir, repo, home) = repository();
        let mission = order("cccccccc", "legion", "cancelled", &repo);
        let first = work(&home, &mission, &repo, "first", &[]);
        let second = work(&home, &mission, &repo, "second", &["legatus/cccccccc-first".into()]);
        let tasks = vec![first, second];
        let left = where_it_is(&home, &mission, &tasks);
        assert!(left.contains("`legatus/cccccccc-second`"), "{left}");
        assert!(!left.contains("-first"), "the second has it: {left}");
        let before = earlier_work(&repo, &[(mission, tasks)]);
        let next = open(&home, "legatus/dddddddd-go".into(), &repo, &before).unwrap();
        assert!(next.folder.join("first.txt").exists() && next.folder.join("second.txt").exists());
        // Everybody in a circle did all of the work, so nobody can choose for you.
        let circle = order("eeeeeeee", "council", "cancelled", &repo);
        let task = work(&home, &circle, &repo, "seat", &[]);
        assert!(earlier_work(&repo, &[(circle, vec![task])]).is_empty());
    }

    #[test]
    fn it_says_why_a_folder_cannot_have_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let error = open(&dir.path().join("trees"), "legatus/x".into(), dir.path(), &[]).unwrap_err().to_string();
        assert!(error.contains("need a git repository"), "{error}");
        assert_ne!(slug("a b"), slug("a-b"));
        assert_eq!(slug("login_form"), "login_form");
    }
}
