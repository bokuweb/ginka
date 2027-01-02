//! The rule that removes the folders of archived workspaces, and the way back.

mod support;

use ginka_core::service::{NullSink, Service, clean_up_shared, handle_shared};
use ginka_core::{Paths, db};
use ginka_protocol::model::{CleanupCandidate, Worktree};
use ginka_protocol::rpc::{Request, Response};
use ginka_protocol::{ProjectName, WorkspaceId};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const DAY: i64 = 24 * 60 * 60;

/// A service with one project, `comet`, and the rule set to 30 days.
struct Fixture {
    service: Mutex<Service>,
    home: tempfile::TempDir,
    repo: PathBuf,
}

fn service(home: &Path) -> Mutex<Service> {
    let paths = Paths::with_root(home.join("state"));
    paths.ensure().unwrap();
    let conn = db::open(&paths.database()).unwrap();
    Mutex::new(Service::new(paths, conn, Arc::new(NullSink)))
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("comet");
        support::repository(&repo);
        let fixture = Self {
            service: service(home.path()),
            home,
            repo,
        };
        fixture.ask(Request::AddProject {
            path: fixture.repo.clone(),
            label: None,
        });
        fixture.rule("30");
        fixture
    }

    fn try_ask(&self, request: Request) -> Result<Response, String> {
        handle_shared(&self.service, request).map_err(|error| error.message)
    }

    fn ask(&self, request: Request) -> Response {
        self.try_ask(request).expect("the request is answered")
    }

    fn rule(&self, days: &str) {
        self.ask(Request::UpdateDaemonSettings {
            key: "cleanup_archived_days".into(),
            value: days.into(),
        });
    }

    fn create(&self, branch: &str) -> Result<Worktree, String> {
        match self.try_ask(Request::CreateWorkspace {
            project: ProjectName("comet".into()),
            branch: branch.into(),
            base: None,
        })? {
            Response::Workspace { workspace } => Ok(workspace.worktree),
            other => panic!("expected a workspace, got {other:?}"),
        }
    }

    fn archive(&self, workspace: &WorkspaceId, archived: bool) -> Result<Response, String> {
        self.try_ask(Request::ArchiveWorkspace {
            workspace: workspace.clone(),
            archived,
        })
    }

    /// An archived workspace, and when it was archived at the latest.
    fn archived(&self, branch: &str) -> (Worktree, i64) {
        let worktree = self.create(branch).unwrap();
        self.archive(&worktree.workspace_id(), true).unwrap();
        (worktree, chrono::Utc::now().timestamp())
    }

    fn row(&self, workspace: &WorkspaceId) -> Option<Worktree> {
        let Response::Workspaces { workspaces } =
            self.ask(Request::ListWorkspaces { project: None })
        else {
            panic!("expected workspaces")
        };
        workspaces
            .into_iter()
            .map(|summary| summary.worktree)
            .find(|worktree| worktree.workspace_id() == *workspace)
    }

    fn preview(&self) -> (u32, Vec<CleanupCandidate>) {
        match self.ask(Request::PreviewCleanup { project: None }) {
            Response::Cleanup { days, workspaces } => (days, workspaces),
            other => panic!("expected a preview, got {other:?}"),
        }
    }
}

#[test]
fn an_archived_folder_goes_after_its_days_and_comes_back_on_restore() {
    let fixture = Fixture::new();
    let (worktree, now) = fixture.archived("topic");
    let id = worktree.workspace_id();

    fixture.rule("0");
    assert!(clean_up_shared(&fixture.service, now + 999 * DAY).is_empty());
    fixture.rule("30");
    assert!(clean_up_shared(&fixture.service, now + 29 * DAY).is_empty());
    assert!(worktree.path.exists());
    assert_eq!(
        clean_up_shared(&fixture.service, now + 30 * DAY),
        std::slice::from_ref(&id)
    );
    assert!(!worktree.path.exists());
    assert!(clean_up_shared(&fixture.service, now + 60 * DAY).is_empty());

    // Reconciling with git keeps the row, and the branch is still there.
    let row = fixture.row(&id).expect("the workspace is not forgotten");
    assert!(row.archived);
    assert_eq!(row.cleaned_at, Some(now + 30 * DAY));
    assert!(support::git(&fixture.repo, &["branch", "--list", "topic"]).contains("topic"));
    let refused = fixture
        .try_ask(Request::ListBranches {
            workspace: id.clone(),
        })
        .unwrap_err();
    assert!(refused.contains("restore the workspace"), "{refused}");

    fixture.archive(&id, false).unwrap();
    assert!(worktree.path.join("README.md").exists());
    let row = fixture.row(&id).unwrap();
    assert!(!row.archived && row.cleaned_at.is_none());
    assert_eq!((row.path, row.branch), (worktree.path, worktree.branch));
}

#[test]
fn only_an_archived_one_that_ginka_made_and_nobody_holds_is_taken() {
    let fixture = Fixture::new();
    let active = fixture.create("active").unwrap();
    let (pinned, now) = fixture.archived("pinned");
    fixture.ask(Request::PinWorkspace {
        workspace: pinned.workspace_id(),
        pinned: true,
    });
    let (snoozed, _) = fixture.archived("snoozed");
    fixture.ask(Request::SnoozeWorkspace {
        workspace: snoozed.workspace_id(),
        until: Some(ginka_protocol::model::SNOOZED_INDEFINITELY),
    });
    let (loose, _) = fixture.archived("loose");
    std::fs::write(loose.path.join("notes.md"), "mine").unwrap();
    // One the user made with git, somewhere of their own.
    let own = fixture.home.path().join("own");
    support::git(
        &fixture.repo,
        &["worktree", "add", "-b", "own", own.to_str().unwrap()],
    );
    fixture.row(&active.workspace_id());
    fixture
        .archive(&WorkspaceId("comet/own".into()), true)
        .unwrap();
    // And the project's own checkout, put away from the sidebar.
    fixture
        .archive(&WorkspaceId("comet/main".into()), true)
        .unwrap();

    let (days, mut previewed) = fixture.preview();
    previewed.sort_by(|a, b| a.workspace.0.cmp(&b.workspace.0));
    let reasons: Vec<_> = previewed
        .iter()
        .map(|found| (found.workspace.0.as_str(), found.kept.as_deref()))
        .collect();
    assert_eq!(days, 30);
    assert_eq!(
        reasons,
        [
            ("comet/loose", Some("uncommitted changes: notes.md")),
            ("comet/own", Some("Ginka did not make this worktree")),
            ("comet/pinned", Some("it is pinned")),
            ("comet/snoozed", Some("it is snoozed")),
        ]
    );
    assert!(clean_up_shared(&fixture.service, now + 99 * DAY).is_empty());
    for path in [
        &active.path,
        &pinned.path,
        &snoozed.path,
        &loose.path,
        &own,
        &fixture.repo,
    ] {
        assert!(path.exists(), "{}", path.display());
    }

    std::fs::remove_file(loose.path.join("notes.md")).unwrap();
    assert_eq!(
        clean_up_shared(&fixture.service, now + 99 * DAY),
        [loose.workspace_id()]
    );
}

#[test]
fn a_branch_deleted_since_is_made_again_and_one_in_use_says_so() {
    let fixture = Fixture::new();
    let (worktree, now) = fixture.archived("topic");
    let id = worktree.workspace_id();
    clean_up_shared(&fixture.service, now + 30 * DAY);

    // The branch is checked out somewhere else by now.
    let other = fixture.home.path().join("other");
    support::git(
        &fixture.repo,
        &["worktree", "add", other.to_str().unwrap(), "topic"],
    );
    let refused = fixture.archive(&id, false).unwrap_err();
    assert!(refused.contains("comet/topic"), "{refused}");
    let row = fixture.row(&id).unwrap();
    assert!(
        row.archived && row.cleaned_at.is_some(),
        "as it was: {row:?}"
    );

    support::git(
        &fixture.repo,
        &["worktree", "remove", other.to_str().unwrap()],
    );
    support::git(&fixture.repo, &["branch", "-D", "topic"]);
    fixture.ask(Request::ArchiveWorkspaces {
        project: ProjectName("comet".into()),
        workspaces: vec![id.clone()],
        archived: false,
    });
    let row = fixture.row(&id).unwrap();
    assert_eq!(row.head, worktree.head);
    assert!(worktree.path.exists() && !row.archived);
}

#[test]
fn a_new_workspace_on_the_branch_is_the_old_one_and_no_other_takes_its_place() {
    let fixture = Fixture::new();
    let (worktree, now) = fixture.archived("fix/a");
    let id = worktree.workspace_id();
    clean_up_shared(&fixture.service, now + 30 * DAY);

    // The same folder name for another branch.
    let refused = fixture.create("fix-a").unwrap_err();
    assert!(refused.contains("whose folder was cleaned up"), "{refused}");
    let back = fixture.create("fix/a").unwrap();
    assert_eq!(back.workspace_id(), id);
    assert!(!back.archived && back.cleaned_at.is_none());

    // Removed for good, it is forgotten and the name is free.
    fixture.archive(&id, true).unwrap();
    clean_up_shared(&fixture.service, now + 31 * DAY);
    fixture.ask(Request::RemoveWorkspace {
        workspace: id.clone(),
        force: false,
    });
    assert!(fixture.row(&id).is_none());
    fixture.create("fix-a").unwrap();
}

#[test]
fn a_cleanup_a_stopped_daemon_did_not_finish_is_taken_back() {
    let mut fixture = Fixture::new();
    let (worktree, now) = fixture.archived("topic");
    let id = worktree.workspace_id();
    let database = Paths::with_root(fixture.home.path().join("state")).database();
    let conn = db::open(&database).unwrap();
    ginka_core::project::set_cleaned(&conn, &id, Some(now)).unwrap();
    drop(conn);

    fixture.service = service(fixture.home.path());
    assert_eq!(fixture.row(&id).unwrap().cleaned_at, None);
}

#[test]
fn the_worktrees_of_other_repositories_go_and_come_back_with_the_workspace() {
    let fixture = Fixture::new();
    let api = fixture.home.path().canonicalize().unwrap().join("api");
    support::repository(&api);
    fixture.ask(Request::EditProjectFolders {
        project: ProjectName("comet".into()),
        add: vec![api.clone()],
        remove: Vec::new(),
    });
    let (worktree, now) = fixture.archived("topic");
    let id = worktree.workspace_id();
    let there = worktree.path.with_extension("folders").join("api");

    std::fs::write(there.join("draft.txt"), "draft\n").unwrap();
    assert!(clean_up_shared(&fixture.service, now + 30 * DAY).is_empty());
    let (_, listed) = fixture.preview();
    assert!(
        listed[0]
            .kept
            .as_ref()
            .unwrap()
            .contains("api: uncommitted changes: draft.txt"),
        "{listed:?}"
    );

    // Its agent left it on another branch, which is the one to come back to.
    std::fs::remove_file(there.join("draft.txt")).unwrap();
    support::git(&there, &["switch", "-q", "-c", "renamed"]);
    assert_eq!(
        clean_up_shared(&fixture.service, now + 30 * DAY),
        std::slice::from_ref(&id)
    );
    assert!(!worktree.path.exists() && !there.exists());

    fixture.archive(&id, false).unwrap();
    assert!(worktree.path.join("README.md").exists());
    assert_eq!(
        support::git(&there, &["branch", "--show-current"]),
        "renamed"
    );
}
