//! Git worktrees, one for each agent. Legatus makes them itself, so it knows where the work
//! is: a later part starts with the changes of the parts it needs, the tribune sees what was
//! really changed, and in the end everything is on one branch.

use crate::error::{LegatusError, Result};
use crate::models::{Mission, TaskNode, TaskStatus, Topology};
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
    Err(LegatusError::Validation(format!("git {}: {}", args[0], String::from_utf8_lossy(said).trim())))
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
    git(&top, &["worktree", "add", "--quiet", "-b", &branch, &root.display().to_string(), &head])?;

    let mut tree = Tree { folder: root.join(prefix).components().collect(), root, branch, base: head, conflicts: Vec::new() };
    // What was done without a worktree has no branch.
    for other in builds_on.iter().filter(|b| commit_of(&top, b).is_some()) {
        if !tree.bring_in(other) {
            tree.conflicts.push(other.clone());
        }
    }
    std::fs::create_dir_all(&tree.folder)?;
    tree.base = git(&tree.root, &["rev-parse", "HEAD"])?;
    Ok(tree)
}

impl Tree {
    /// Whether it went in. If not, everything is as it was.
    fn bring_in(&self, branch: &str) -> bool {
        let message = format!("Bring in {branch}");
        let merged = record(&self.root, &["merge", "--quiet", "--no-edit", "-m", &message, branch]).is_ok();
        if !merged {
            let _ = git(&self.root, &["merge", "--abort"]);
        }
        merged
    }

    /// Record what was changed so far, so that others can build on it.
    pub fn commit(&self, title: &str) -> Result<()> {
        git(&self.root, &["add", "--all"])?;
        if !git(&self.root, &["status", "--porcelain"])?.is_empty() {
            record(&self.root, &["commit", "--quiet", "--no-verify", "-m", title])?;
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
        let _ = git(&self.root, &["worktree", "remove", "--force", &self.root.display().to_string()]);
    }
}

/// The work of a mission, brought together.
#[derive(Debug, Default)]
pub struct Gathered {
    /// A worktree with all of it, for whoever writes the report.
    pub tree: Option<Tree>,
    /// Where you find it, in Markdown. Empty when nobody changed anything.
    pub note: String,
}

/// Bring the work of all agents together on one branch, and say where it is. Agents of a
/// wedge and of a circle all did the same work, so theirs is not mixed: you choose.
pub fn gather(home: &Path, mission: &Mission, tasks: &[TaskNode]) -> Result<Gathered> {
    let apart = |t: &&TaskNode| t.working_dir.as_deref().is_some_and(|f| Path::new(f).starts_with(home));
    if !tasks.iter().any(|t| apart(&t)) {
        return Ok(Gathered::default());
    }
    let folder = folder_of(mission, None)?;
    let has_new = |branch: &str| {
        git(&folder, &["rev-list", "--count", &format!("HEAD..{branch}")]).is_ok_and(|n| n != "0")
    };
    let mut branches: Vec<String> = tasks
        .iter()
        .filter(apart)
        .filter(|t| t.status == TaskStatus::Completed)
        .map(|t| task_branch(&mission.id, &t.key))
        .filter(|b| has_new(b))
        .collect();

    let mut said = Vec::new();
    let mut tree = None;
    if !branches.is_empty() && matches!(mission.topology, Topology::Legion | Topology::Dag) {
        let all = open(home, mission_branch(&mission.id), &folder, &branches)?;
        branches.retain(|b| all.conflicts.contains(b));
        said.push(format!(
            "Everything that was changed is on the branch `{0}`. Your own files are as they were. \
             `git merge {0}` takes it over.",
            all.branch
        ));
        if !branches.is_empty() {
            said.push(format!("Not in it, because of conflicts with the rest: {}.", listed(&branches)));
        }
        tree = Some(all);
    } else if !branches.is_empty() {
        said.push(format!(
            "Each agent's changes are on a branch of its own, and your own files are as they were. \
             `git merge` takes one over: {}.",
            listed(&branches)
        ));
    }
    for task in tasks.iter().filter(apart).filter(|t| t.status == TaskStatus::Failed) {
        let left = task.working_dir.as_deref().unwrap_or_default();
        let unsaved = git(Path::new(left), &["status", "--porcelain"]).is_ok_and(|s| !s.is_empty());
        if unsaved || has_new(&task_branch(&mission.id, &task.key)) {
            said.push(format!("What `{}` did before it failed is in `{left}`.", task.key));
        }
    }
    let note = if said.is_empty() { String::new() } else { format!("## Where the changes are\n\n{}", said.join("\n\n")) };
    Ok(Gathered { tree, note })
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

    #[test]
    fn it_says_why_a_folder_cannot_have_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let error = open(&dir.path().join("trees"), "legatus/x".into(), dir.path(), &[]).unwrap_err().to_string();
        assert!(error.contains("need a git repository"), "{error}");
        assert_ne!(slug("a b"), slug("a-b"));
        assert_eq!(slug("login_form"), "login_form");
    }
}
