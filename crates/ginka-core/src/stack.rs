//! Stacked branches: a workspace whose branch is built on another's, so a
//! large change goes to review as several small pull requests.
//!
//! What a branch is stacked on is recorded, with the commit it was put on.
//! The commit is what makes a restack safe: once the parent has been amended,
//! or squashed into the trunk, no merge base says where the branch's own
//! commits begin.

use crate::git;
use anyhow::{Context as _, Result, bail, ensure};
use ginka_protocol::ProjectName;
use ginka_protocol::model::{RestackStop, Restacked, RestackedBranch, Worktree};
use rusqlite::{Connection, OptionalExtension as _, Row};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What one workspace's branch is stacked on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// The workspace's name in its project.
    pub workspace: String,
    /// Its branch when this was recorded.
    pub branch: String,
    /// The branch under it.
    pub parent: String,
    /// The commit of `parent` the branch was last put on.
    pub parent_commit: String,
}

const COLUMNS: &str = "workspace_name, branch, parent, parent_commit";

fn from_row(row: &Row) -> rusqlite::Result<Layer> {
    Ok(Layer {
        workspace: row.get(0)?,
        branch: row.get(1)?,
        parent: row.get(2)?,
        parent_commit: row.get(3)?,
    })
}

/// Remember that a workspace of `project` is stacked, in place of what was
/// known of it.
pub fn record(conn: &Connection, project: &ProjectName, layer: &Layer) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO workspace_stacks
             (project_name, workspace_name, branch, parent, parent_commit)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            project.0,
            layer.workspace,
            layer.branch,
            layer.parent,
            layer.parent_commit
        ],
    )?;
    Ok(())
}

/// Take a workspace out of its stack; its branch is left as it is.
pub fn forget(conn: &Connection, project: &ProjectName, workspace: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM workspace_stacks WHERE project_name = ?1 AND workspace_name = ?2",
        [&project.0, workspace],
    )?;
    Ok(())
}

/// What `worktree` is stacked on, unless it has since gone to another branch.
/// One on no branch is most likely part-way through a rebase.
pub fn of(conn: &Connection, worktree: &Worktree) -> Result<Option<Layer>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM workspace_stacks
                 WHERE project_name = ?1 AND workspace_name = ?2 AND ?3 IN (branch, 'HEAD')"
            ),
            [&worktree.project.0, &worktree.name, &worktree.branch],
            from_row,
        )
        .optional()?)
}

/// The stacked ones of a project's worktrees, each with its layer.
pub fn layers(conn: &Connection, worktrees: Vec<Worktree>) -> Result<Vec<(Worktree, Layer)>> {
    let mut found = Vec::new();
    for worktree in worktrees {
        if let Some(layer) = of(conn, &worktree)? {
            found.push((worktree, layer));
        }
    }
    Ok(found)
}

/// The part of a project's stacked worktrees that `branch` is in: what is
/// under it, itself, and everything on top of it, each after its parent.
/// Another branch on a shared parent is a stack of its own.
pub fn around(layers: &[(Worktree, Layer)], branch: &str) -> Vec<(Worktree, Layer)> {
    let of_branch = |branch: &str| layers.iter().find(|(_, layer)| layer.branch == branch);
    let mut found: Vec<(Worktree, Layer)> = Vec::new();
    let mut seen = HashSet::new();
    let mut at = branch;
    while let Some(known) = of_branch(at) {
        if !seen.insert(known.1.branch.clone()) {
            break;
        }
        found.insert(0, known.clone());
        at = &known.1.parent;
    }
    let mut above = vec![branch.to_string()];
    while !above.is_empty() {
        let mut next = Vec::new();
        for known in layers {
            if above.contains(&known.1.parent) && seen.insert(known.1.branch.clone()) {
                next.push(known.1.branch.clone());
                found.push(known.clone());
            }
        }
        above = next;
    }
    found
}

/// Where the branch's own commits begin: the newest of the commits it can
/// have been put on. `onto` is where it is about to go, which it may already
/// be on in part.
pub fn start(worktree: &Path, layer: &Layer, onto: Option<&str>) -> Result<String> {
    let mut candidates = Vec::new();
    if git::is_ancestor(worktree, &layer.parent_commit, "HEAD") {
        candidates.push(layer.parent_commit.clone());
    }
    if let Some(parent) = git::resolve_branch(worktree, &layer.parent) {
        // The reflog remembers commits the parent was rewritten away from.
        for args in [
            vec!["merge-base", &parent, "HEAD"],
            vec!["merge-base", "--fork-point", &parent, "HEAD"],
        ] {
            candidates.extend(git::git(worktree, &args).ok());
        }
    }
    if let Some(onto) = onto {
        candidates.extend(git::git(worktree, &["merge-base", onto, "HEAD"]).ok());
    }
    let mut nearest: Option<(u64, String)> = None;
    for candidate in candidates {
        let candidate = candidate.trim().to_string();
        if candidate.is_empty() {
            continue;
        }
        let own = git::git(
            worktree,
            &["rev-list", "--count", &format!("{candidate}..HEAD")],
        )?
        .trim()
        .parse()
        .context("counting a branch's commits")?;
        if nearest.as_ref().is_none_or(|(fewest, _)| own < *fewest) {
            nearest = Some((own, candidate));
        }
    }
    nearest
        .map(|(_, commit)| commit)
        .with_context(|| format!("{} and {} share no history", layer.branch, layer.parent))
}

/// Whether the parent has commits the branch is not on. Not asked of HEAD,
/// which is on them as soon as a rebase begins.
pub fn is_behind(worktree: &Path, layer: &Layer) -> bool {
    let branch = format!("refs/heads/{}", layer.branch);
    git::resolve_branch(worktree, &layer.parent)
        .is_some_and(|parent| !git::is_ancestor(worktree, &parent, &branch))
}

/// A merged pull request, as far as what was stacked on it needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// Its number.
    pub number: u32,
    /// The branch it was merged into.
    pub into: String,
    /// The last commit of the branch it was opened from.
    pub head: String,
    /// The commit it became there.
    pub commit: String,
}

/// What a restack asks the code host, and tells it.
pub trait Host {
    /// The newest merged pull request opened from `branch`.
    fn merged(&self, branch: &str) -> Result<Option<Merged>>;
    /// Have the open pull request of `branch`, if there is one, be against
    /// `base`.
    fn retarget(&self, branch: &str, base: &str) -> Result<()>;
}

/// GitHub through `gh`, run in this folder.
pub struct GitHub(pub PathBuf);

impl GitHub {
    fn gh(&self, args: &[&str]) -> Result<String> {
        let mut command = Command::new("gh");
        crate::tool_path::apply(&mut command);
        let output = command
            .current_dir(&self.0)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .context("running gh: the GitHub CLI is what reads pull requests")?;
        ensure!(
            output.status.success(),
            "gh {} {} failed: {}",
            args[0],
            args[1],
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl Host for GitHub {
    fn merged(&self, branch: &str) -> Result<Option<Merged>> {
        parse_merged(&self.gh(&[
            "pr",
            "list",
            "--state",
            "merged",
            "--head",
            branch,
            "--json",
            "number,baseRefName,headRefOid,mergeCommit,isCrossRepository",
        ])?)
    }

    fn retarget(&self, branch: &str, base: &str) -> Result<()> {
        let listed = self.gh(&[
            "pr",
            "list",
            "--state",
            "open",
            "--head",
            branch,
            "--json",
            "number,baseRefName,isCrossRepository",
        ])?;
        for number in to_retarget(&listed, base)? {
            self.gh(&["pr", "edit", &number.to_string(), "--base", base])?;
        }
        Ok(())
    }
}

/// The newest merged pull request in what `gh pr list` printed. One from a
/// fork is someone else's branch of the same name.
fn parse_merged(json: &str) -> Result<Option<Merged>> {
    #[derive(serde::Deserialize)]
    struct Commit {
        oid: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Listed {
        number: u32,
        base_ref_name: String,
        head_ref_oid: String,
        merge_commit: Option<Commit>,
        #[serde(default)]
        is_cross_repository: bool,
    }
    let listed: Vec<Listed> = serde_json::from_str(json).context("reading gh's pull requests")?;
    Ok(listed
        .into_iter()
        .filter(|listed| !listed.is_cross_repository)
        .max_by_key(|listed| listed.number)
        .and_then(|listed| {
            Some(Merged {
                number: listed.number,
                into: listed.base_ref_name,
                head: listed.head_ref_oid,
                commit: listed.merge_commit?.oid,
            })
        }))
}

/// Which of the open pull requests `gh` listed are against something other
/// than `base`.
fn to_retarget(json: &str, base: &str) -> Result<Vec<u32>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Listed {
        number: u32,
        base_ref_name: String,
        #[serde(default)]
        is_cross_repository: bool,
    }
    let listed: Vec<Listed> = serde_json::from_str(json).context("reading gh's pull requests")?;
    Ok(listed
        .into_iter()
        .filter(|listed| !listed.is_cross_repository && listed.base_ref_name != base)
        .map(|listed| listed.number)
        .collect())
}

/// What became of a stack, for the client and for the records.
#[derive(Debug)]
pub struct Outcome {
    /// What the client is told.
    pub restacked: Restacked,
    /// Each workspace's new record; `None` takes it out of the stack.
    pub records: Vec<(String, Option<Layer>)>,
}

/// What is to happen to one branch.
struct Step<'a> {
    worktree: &'a Worktree,
    layer: &'a Layer,
    /// The branch it goes on, and whether that is the trunk.
    parent: String,
    trunk: bool,
    /// Where its own commits begin.
    start: String,
    /// The commit it goes on, unless the parent is moved first.
    onto: String,
    moves: bool,
}

/// Put each branch of a stack back on the one under it, bottom first, and
/// those whose parent was merged on what it was merged into.
///
/// Nothing is changed unless every branch that has to move can be: its
/// worktree clean, with no operation open. A conflict stops there, with the
/// rebase left open for the user or an agent to finish; restacking again
/// goes on from it.
///
/// With `push`, branches that are on the remote already are pushed, replacing
/// only commits this clone has had, and their pull requests are pointed at
/// the branch they are on now.
pub fn restack(
    root: &Path,
    default_branch: &str,
    stack: &[(Worktree, Layer)],
    host: Option<&dyn Host>,
    push: bool,
) -> Result<Outcome> {
    let fetched = match host {
        Some(_) => git::git(root, &["fetch", "origin", default_branch]).map(|_| ()),
        None => Ok(()),
    };
    let trunk = format!("refs/remotes/origin/{default_branch}");
    let trunk = if git::git(root, &["rev-parse", "--verify", "--quiet", &trunk]).is_ok() {
        trunk
    } else {
        format!("refs/heads/{default_branch}")
    };
    let mut merges = Merges {
        root,
        host,
        known: HashMap::new(),
        failed: None,
    };

    let mut steps: Vec<Step> = Vec::new();
    let mut moved: HashSet<String> = HashSet::new();
    for (worktree, layer) in stack {
        // Its work is in already; what was on top of it goes past it.
        if merges.of(&layer.branch).is_some() {
            continue;
        }
        let mut parent = layer.parent.clone();
        let mut through = None;
        // Each merged into the next: no chain is longer than the stack and
        // the branch under it, unless two were merged into each other.
        for _ in 0..=stack.len() {
            let Some(merged) = merges.of(&parent) else {
                break;
            };
            parent = merged.into.clone();
            through = Some(merged);
        }
        let on_trunk = parent == default_branch;
        let onto = if on_trunk {
            Some(git::git(root, &["rev-parse", &trunk])?)
        } else {
            git::resolve_branch(root, &parent)
        };
        let Some(onto) = onto else {
            bail!(
                "{parent}, which {} is on, is gone{}; take {} out of the stack, or put it on \
                 another branch",
                layer.branch,
                match &merges.failed {
                    Some(error) => format!(", and whether it was merged is not known ({error})"),
                    None => String::new(),
                },
                layer.branch
            );
        };
        if let Some(merged) = through
            && !git::is_ancestor(root, &merged.commit, &onto)
        {
            // Put there, the branch would lose what it was built on.
            let why = match &fetched {
                Err(error) if on_trunk => format!("{error:#}"),
                _ => format!("pull {parent} first"),
            };
            bail!(
                "#{} was merged into {parent}, but {parent} here does not have it yet: {why}",
                merged.number
            );
        }
        let path = &worktree.path;
        let name = worktree.workspace_id();
        // Asked of every one: part-way through a rebase, HEAD is on the new
        // parent and the branch still on the old one.
        if path.is_dir() {
            if let Some(doing) = git::operation_in_progress(path)? {
                bail!("a {doing} is still open in {name}; finish it first");
            }
            ensure!(
                git::current_branch(path).as_ref() == Some(&layer.branch),
                "{name} is not on {} any more; check it out again first",
                layer.branch
            );
        }
        let moves = moved.contains(&parent) || !git::is_ancestor(path, &onto, "HEAD");
        if moves {
            ensure!(
                worktree.cleaned_at.is_none() && path.is_dir(),
                "{name} has no folder to rebase in; restore it first"
            );
            ensure!(
                !git::branch_status(path)?.dirty,
                "{name} has uncommitted work; commit or stash it first"
            );
            moved.insert(layer.branch.clone());
        }
        steps.push(Step {
            worktree,
            layer,
            start: if moves {
                start(path, layer, Some(&onto))?
            } else {
                String::new()
            },
            parent,
            trunk: on_trunk,
            onto,
            moves,
        });
    }

    let mut restacked = Restacked::default();
    let mut level = Vec::new();
    for step in &steps {
        let path = &step.worktree.path;
        let id = step.worktree.workspace_id();
        let onto = if moved.contains(&step.parent) {
            git::resolve_branch(root, &step.parent)
                .with_context(|| format!("{} is gone", step.parent))?
        } else {
            step.onto.clone()
        };
        if step.moves {
            match rebase(path, &onto, &step.start) {
                Ok(None) => restacked.moved.push(RestackedBranch {
                    workspace: id,
                    onto: step.parent.clone(),
                }),
                Ok(Some(paths)) => {
                    restacked.stopped = Some(RestackStop {
                        workspace: id,
                        paths,
                    });
                    break;
                }
                // What was moved before is kept, and recorded.
                Err(error) => {
                    restacked.problem = Some(format!("rebasing {}: {error:#}", step.layer.branch));
                    break;
                }
            }
        }
        level.push((step, onto));
    }

    let mut records = Vec::new();
    for (step, onto) in level {
        let published = git::is_published(&step.worktree.path, &step.layer.branch);
        let mut told = true;
        if push && published && restacked.problem.is_none() {
            match publish(step, host) {
                Ok(true) => restacked.pushed.push(step.worktree.workspace_id()),
                Ok(false) => {}
                Err(error) => {
                    told = false;
                    restacked.problem = Some(format!("{}: {error:#}", step.layer.branch));
                }
            }
        } else if published {
            told = false;
        }
        let parent_changed = step.parent != step.layer.parent;
        // Until the remote has the branch where it is now, its pull request
        // is against a branch that was merged: the next restack still has
        // that to put right.
        if parent_changed && !told {
            continue;
        }
        records.push((
            step.layer.workspace.clone(),
            (!step.trunk).then(|| Layer {
                parent: step.parent.clone(),
                parent_commit: onto,
                ..step.layer.clone()
            }),
        ));
    }
    Ok(Outcome { restacked, records })
}

/// Push a branch the remote has, and point its pull request at its parent.
/// Whether there was anything to push.
fn publish(step: &Step, host: Option<&dyn Host>) -> Result<bool> {
    let path = &step.worktree.path;
    let branch = &step.layer.branch;
    let behind = git::git(path, &["rev-parse", "HEAD"])?
        != git::git(
            path,
            &["rev-parse", &format!("refs/remotes/origin/{branch}")],
        )?;
    if behind {
        // A lease alone is on what was last fetched, and something may have
        // fetched a colleague's commits since this branch last had them.
        git::git(
            path,
            &[
                "push",
                "--force-with-lease",
                "--force-if-includes",
                "origin",
                &format!("refs/heads/{branch}:refs/heads/{branch}"),
            ],
        )?;
    }
    if let Some(host) = host {
        host.retarget(branch, &step.parent)?;
    }
    Ok(behind)
}

/// Rebase what came after `start` onto `onto`: the conflicted paths when it
/// stopped on them. Any other failure is taken back.
fn rebase(worktree: &Path, onto: &str, start: &str) -> Result<Option<Vec<String>>> {
    let failed = match git::git(
        worktree,
        &[
            // The user's own habits are for rebases they watch. Moving other
            // branches along is done here, where their worktrees are checked.
            "-c",
            "rebase.autoSquash=false",
            "-c",
            "rebase.autoStash=false",
            "-c",
            "rebase.updateRefs=false",
            "-c",
            "core.editor=true",
            "rebase",
            "--onto",
            onto,
            start,
        ],
    ) {
        Ok(_) => return Ok(None),
        Err(error) => error,
    };
    let conflicted =
        git::git(worktree, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
    if conflicted.trim().is_empty() {
        if git::operation_in_progress(worktree)?.is_some() {
            git::git(worktree, &["rebase", "--abort"])?;
        }
        return Err(failed);
    }
    Ok(Some(conflicted.lines().map(str::to_string).collect()))
}

/// Which branches were merged, each asked about once.
struct Merges<'a> {
    root: &'a Path,
    host: Option<&'a dyn Host>,
    known: HashMap<String, Option<Merged>>,
    /// Why the host could not say, the last time it could not.
    failed: Option<String>,
}

impl Merges<'_> {
    fn of(&mut self, branch: &str) -> Option<Merged> {
        if let Some(known) = self.known.get(branch) {
            return known.clone();
        }
        let merged = match self.host.map(|host| host.merged(branch)) {
            None => None,
            Some(Ok(merged)) => merged.filter(|merged| self.all_of(branch, merged)),
            // A machine without `gh` still has stacks to keep in order.
            Some(Err(error)) => {
                tracing::warn!(%error, branch, "could not ask whether a branch was merged");
                self.failed = Some(format!("{error:#}"));
                None
            }
        };
        self.known.insert(branch.to_string(), merged.clone());
        merged
    }

    /// Whether `merged` took everything `branch` has here. Commits made since
    /// are still what the next branch is built on.
    fn all_of(&self, branch: &str, merged: &Merged) -> bool {
        let local = format!("refs/heads/{branch}");
        let Ok(tip) = git::git(self.root, &["rev-parse", "--verify", "--quiet", &local]) else {
            return true;
        };
        let tip = tip.trim();
        if tip == merged.head {
            return true;
        }
        // The pull request may have been added to on the host.
        let reference = format!("refs/pull/{}/head", merged.number);
        let _ = git::git(self.root, &["fetch", "origin", &reference]);
        git::is_ancestor(self.root, tip, &merged.head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git;
    use std::cell::RefCell;

    /// A host that merged what it is told it merged.
    #[derive(Default)]
    struct Told {
        merged: HashMap<String, Merged>,
        retargeted: RefCell<Vec<(String, String)>>,
        down: bool,
    }

    impl Host for Told {
        fn merged(&self, branch: &str) -> Result<Option<Merged>> {
            ensure!(!self.down, "gh is not signed in");
            Ok(self.merged.get(branch).cloned())
        }

        fn retarget(&self, branch: &str, base: &str) -> Result<()> {
            self.retargeted
                .borrow_mut()
                .push((branch.into(), base.into()));
            Ok(())
        }
    }

    /// A clone of a bare origin, and a worktree for each branch of a stack.
    struct Fixture {
        home: tempfile::TempDir,
        stack: Vec<(Worktree, Layer)>,
    }

    impl Fixture {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().join("repo");
            crate::git::tests::repository(&root);
            git(
                home.path(),
                &["init", "-q", "--bare", "-b", "main", "origin"],
            )
            .unwrap();
            git(&root, &["remote", "add", "origin", "../origin"]).unwrap();
            git(&root, &["push", "-q", "-u", "origin", "main"]).unwrap();
            Self {
                home,
                stack: Vec::new(),
            }
        }

        fn root(&self) -> PathBuf {
            self.home.path().join("repo")
        }

        fn at(&self, branch: &str) -> PathBuf {
            self.home.path().join(branch)
        }

        /// A branch with one commit, adding a file of its name.
        fn branch(&mut self, branch: &str, on: &str) {
            let path = self.at(branch);
            git(
                &self.root(),
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    path.to_str().unwrap(),
                    on,
                ],
            )
            .unwrap();
            self.commit(branch, branch, branch);
            if on == "main" {
                return;
            }
            let layer = Layer {
                workspace: branch.into(),
                branch: branch.into(),
                parent: on.into(),
                parent_commit: crate::git::fork_point(&path, on).unwrap(),
            };
            self.stack.push((
                Worktree {
                    project: ProjectName("repo".into()),
                    name: branch.into(),
                    branch: branch.into(),
                    path,
                    head: None,
                    pinned: false,
                    archived: false,
                    folder: None,
                    snoozed_until: None,
                    cleaned_at: None,
                },
                layer,
            ));
        }

        fn commit(&self, branch: &str, file: &str, text: &str) {
            let path = self.at(branch);
            std::fs::write(path.join(file), format!("{text}\n")).unwrap();
            git(&path, &["add", "-A"]).unwrap();
            git(&path, &["commit", "-q", "-m", &format!("{branch}: {text}")]).unwrap();
        }

        fn amend(&self, branch: &str, file: &str, text: &str) {
            let path = self.at(branch);
            std::fs::write(path.join(file), format!("{text}\n")).unwrap();
            git(&path, &["commit", "-q", "-a", "--amend", "--no-edit"]).unwrap();
        }

        fn push(&self, branch: &str) {
            git(&self.at(branch), &["push", "-q", "-u", "origin", branch]).unwrap();
        }

        /// Squash `branch` into the trunk on the origin, as its pull request.
        fn squash(&self, branch: &str) -> Merged {
            let other = self.home.path().join("elsewhere");
            git(self.home.path(), &["clone", "-q", "origin", "elsewhere"]).unwrap();
            for (key, value) in [("user.name", "T"), ("user.email", "t@ginka.invalid")] {
                git(&other, &["config", key, value]).unwrap();
            }
            git(
                &other,
                &["merge", "-q", "--squash", &format!("origin/{branch}")],
            )
            .unwrap();
            git(&other, &["commit", "-q", "-m", "squashed"]).unwrap();
            git(&other, &["push", "-q", "origin", "main"]).unwrap();
            Merged {
                number: 7,
                into: "main".into(),
                head: git(&other, &["rev-parse", &format!("origin/{branch}")]).unwrap(),
                commit: git(&other, &["rev-parse", "HEAD"]).unwrap(),
            }
        }

        fn restack(&mut self, host: &Told, push: bool) -> Result<Outcome> {
            let outcome = restack(&self.root(), "main", &self.stack, Some(host), push)?;
            for (workspace, record) in &outcome.records {
                let at = self
                    .stack
                    .iter()
                    .position(|(_, layer)| layer.workspace == *workspace)
                    .unwrap();
                match record {
                    Some(layer) => self.stack[at].1 = layer.clone(),
                    None => {
                        self.stack.remove(at);
                    }
                }
            }
            Ok(outcome)
        }

        fn is_behind(&self, branch: &str) -> bool {
            let (worktree, layer) = self
                .stack
                .iter()
                .find(|(_, layer)| layer.branch == branch)
                .unwrap();
            is_behind(&worktree.path, layer)
        }

        /// The subjects of a branch's commits since the trunk's, newest first.
        fn log(&self, branch: &str) -> Vec<String> {
            git(
                &self.at(branch),
                &["log", "--format=%s", "origin/main..HEAD"],
            )
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
        }
    }

    fn moved(outcome: &Outcome) -> Vec<(&str, &str)> {
        outcome
            .restacked
            .moved
            .iter()
            .map(|moved| (moved.workspace.0.as_str(), moved.onto.as_str()))
            .collect()
    }

    fn three() -> Fixture {
        let mut fixture = Fixture::new();
        fixture.branch("a", "main");
        fixture.branch("b", "a");
        fixture.branch("c", "b");
        fixture
    }

    #[test]
    fn a_branch_amended_below_takes_everything_above_along_once() {
        let mut fixture = three();
        fixture.amend("a", "a", "better");
        assert!(fixture.is_behind("b"));
        // Its own work is still told from the version it was cut from.
        let layer = fixture.stack[0].1.clone();
        assert_eq!(
            start(&fixture.at("b"), &layer, None).unwrap(),
            layer.parent_commit
        );

        let outcome = fixture.restack(&Told::default(), false).unwrap();
        assert_eq!(moved(&outcome), [("repo/b", "a"), ("repo/c", "b")]);
        assert_eq!(fixture.log("c"), ["c: c", "b: b", "a: a"]);
        assert_eq!(
            std::fs::read_to_string(fixture.at("c").join("a")).unwrap(),
            "better\n"
        );
        assert!(!fixture.is_behind("c"));

        let again = fixture.restack(&Told::default(), false).unwrap();
        assert_eq!(again.restacked, Restacked::default());
    }

    #[test]
    fn a_squashed_parent_leaves_only_what_was_on_top_of_it() {
        let mut fixture = three();
        for branch in ["a", "b", "c"] {
            fixture.push(branch);
        }
        let mut host = Told::default();
        host.merged.insert("a".into(), fixture.squash("a"));

        // Kept to this machine, the pull request is still against the merged
        // branch, and so the next restack has to know.
        let outcome = fixture.restack(&host, false).unwrap();
        assert_eq!(moved(&outcome), [("repo/b", "main"), ("repo/c", "b")]);
        assert_eq!(fixture.log("b"), ["b: b"]);
        assert_eq!(fixture.log("c"), ["c: c", "b: b"]);
        assert_eq!(fixture.stack[0].1.parent, "a");

        let outcome = fixture.restack(&host, true).unwrap();
        assert!(outcome.restacked.moved.is_empty());
        assert_eq!(outcome.restacked.problem, None);
        assert_eq!(outcome.restacked.pushed.len(), 2);
        assert_eq!(
            *host.retargeted.borrow(),
            [("b".into(), "main".into()), ("c".into(), "b".into())]
        );
        // `b` is the bottom now, and in no stack by itself.
        assert_eq!(fixture.stack.len(), 1);
        assert_eq!(fixture.stack[0].1.parent, "b");
    }

    #[test]
    fn a_parent_with_commits_its_pull_request_never_had_was_not_merged() {
        let mut fixture = three();
        fixture.push("a");
        let mut host = Told::default();
        host.merged.insert("a".into(), fixture.squash("a"));
        fixture.commit("a", "more", "more");

        let outcome = fixture.restack(&host, false).unwrap();
        assert_eq!(moved(&outcome), [("repo/b", "a"), ("repo/c", "b")]);
        assert_eq!(fixture.log("b"), ["b: b", "a: more", "a: a"]);
    }

    #[test]
    fn a_merge_that_has_not_arrived_here_loses_nothing() {
        let mut fixture = three();
        fixture.push("a");
        let mut host = Told::default();
        host.merged.insert("a".into(), fixture.squash("a"));
        git(
            &fixture.root(),
            &["remote", "set-url", "origin", "../nowhere"],
        )
        .unwrap();

        let error = fixture.restack(&host, false).unwrap_err().to_string();
        assert!(error.contains("#7 was merged into main"), "{error}");
        assert_eq!(fixture.log("b"), ["b: b", "a: a"]);
    }

    #[test]
    fn a_conflict_stops_there_and_restacking_again_goes_on_from_it() {
        let mut fixture = three();
        fixture.commit("b", "a", "b's");
        fixture.amend("a", "a", "a's");

        let outcome = fixture.restack(&Told::default(), false).unwrap();
        let stopped = outcome.restacked.stopped.unwrap();
        assert_eq!(stopped.workspace.0, "repo/b");
        assert_eq!(stopped.paths, ["a"]);
        assert!(fixture.is_behind("b"), "until it is finished");
        assert!(outcome.restacked.moved.is_empty());
        let error = fixture.restack(&Told::default(), false).unwrap_err();
        assert!(error.to_string().contains("a rebase is still open"));

        let at = fixture.at("b");
        std::fs::write(at.join("a"), "both\n").unwrap();
        git(&at, &["add", "a"]).unwrap();
        git(&at, &["-c", "core.editor=true", "rebase", "--continue"]).unwrap();
        let outcome = fixture.restack(&Told::default(), false).unwrap();
        assert_eq!(moved(&outcome), [("repo/c", "b")]);
        assert_eq!(fixture.log("c"), ["c: c", "b: b's", "b: b", "a: a"]);
    }

    #[test]
    fn nothing_moves_when_one_of_them_cannot() {
        let mut fixture = three();
        fixture.amend("a", "a", "better");
        std::fs::write(fixture.at("c").join("loose"), "").unwrap();
        let error = fixture.restack(&Told::default(), false).unwrap_err();
        assert!(error.to_string().contains("repo/c has uncommitted work"));
        assert!(fixture.is_behind("b"));
    }

    #[test]
    fn a_push_does_not_replace_commits_this_clone_never_had() {
        let mut fixture = three();
        fixture.push("b");
        let other = fixture.home.path().join("colleague");
        git(
            fixture.home.path(),
            &["clone", "-q", "-b", "b", "origin", "colleague"],
        )
        .unwrap();
        for (key, value) in [("user.name", "T"), ("user.email", "t@ginka.invalid")] {
            git(&other, &["config", key, value]).unwrap();
        }
        git(&other, &["commit", "-q", "--allow-empty", "-m", "theirs"]).unwrap();
        git(&other, &["push", "-q"]).unwrap();
        // Something fetched meanwhile, which is what defeats a plain lease.
        git(&fixture.root(), &["fetch", "-q", "origin"]).unwrap();

        fixture.amend("a", "a", "better");
        let outcome = fixture.restack(&Told::default(), true).unwrap();
        assert!(outcome.restacked.pushed.is_empty());
        assert!(outcome.restacked.problem.is_some());
        let remote = git(&fixture.root(), &["ls-remote", "origin", "refs/heads/b"]).unwrap();
        assert!(remote.starts_with(&git(&other, &["rev-parse", "HEAD"]).unwrap()));
    }

    #[test]
    fn a_host_that_cannot_answer_does_not_stop_a_restack() {
        let mut fixture = three();
        fixture.amend("a", "a", "better");
        let down = Told {
            down: true,
            ..Told::default()
        };
        assert_eq!(moved(&fixture.restack(&down, false).unwrap()).len(), 2);

        git(
            &fixture.root(),
            &["worktree", "remove", fixture.at("a").to_str().unwrap()],
        )
        .unwrap();
        git(&fixture.root(), &["branch", "-D", "a"]).unwrap();
        let error = fixture.restack(&down, false).unwrap_err().to_string();
        assert!(error.contains("is gone"), "{error}");
        assert!(error.contains("not signed in"), "{error}");
    }

    #[test]
    fn a_stack_is_what_is_under_a_branch_and_on_it_but_not_beside_it() {
        let mut fixture = three();
        fixture.branch("beside", "a");
        let names = |branch: &str| -> Vec<String> {
            around(&fixture.stack, branch)
                .into_iter()
                .map(|(_, layer)| layer.branch)
                .collect()
        };
        assert_eq!(names("c"), ["b", "c"]);
        assert_eq!(names("b"), ["b", "c"]);
        assert_eq!(names("a"), ["b", "beside", "c"]);
        assert!(names("main").is_empty());
    }

    #[test]
    fn the_hosts_answers_leave_forks_out() {
        let merged = parse_merged(
            r#"[{"number":9,"baseRefName":"main","headRefOid":"f0","mergeCommit":{"oid":"f1"},"isCrossRepository":true},
                {"number":3,"baseRefName":"a","headRefOid":"b0","mergeCommit":{"oid":"b1"},"isCrossRepository":false}]"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!((merged.number, merged.into.as_str()), (3, "a"));
        assert_eq!(parse_merged("[]").unwrap(), None);
        let open = r#"[{"number":4,"baseRefName":"a","isCrossRepository":false},
                       {"number":5,"baseRefName":"a","isCrossRepository":true},
                       {"number":6,"baseRefName":"main"}]"#;
        assert_eq!(to_retarget(open, "main").unwrap(), [4]);
    }
}
