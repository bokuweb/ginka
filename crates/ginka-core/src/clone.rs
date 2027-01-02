//! Bringing a repository here, and putting one that is only here on GitHub.

use crate::git;
use anyhow::{Context as _, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Whether `text` is `owner/name`, the way GitHub repositories are spoken of.
fn is_github_name(text: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    text.split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

/// The folder a clone of `url` goes into: the last part of it, without
/// `.git`, as git itself names one.
pub fn folder_for(url: &str) -> Result<String> {
    let name = url
        .trim()
        .trim_end_matches('/')
        .rsplit(['/', ':', '\\'])
        .next()
        .unwrap_or_default();
    let name = name.strip_suffix(".git").unwrap_or(name);
    anyhow::ensure!(
        !name.is_empty() && !name.starts_with(['.', '-']),
        "{url} does not say what the repository is called"
    );
    Ok(name.to_string())
}

/// What to clone and the directory to make for it.
///
/// A clone never goes over what the user has: a directory that exists is
/// refused, and so is one whose project would be called like one in `taken`,
/// since registering it would put it in that project's place. Left to choose,
/// Ginka takes a name that is free.
pub fn plan(
    url: &str,
    into: Option<PathBuf>,
    home: &Path,
    taken: &[String],
) -> Result<(String, PathBuf)> {
    let url = url.trim();
    anyhow::ensure!(!url.is_empty(), "there is no address to clone");
    let is_taken = |path: &Path| taken.contains(&crate::registry::project_name_for(path));
    let into = match into {
        Some(into) => into,
        None => {
            let name = folder_for(url)?;
            std::iter::once(home.join(&name))
                .chain((2..).map(|n| home.join(format!("{name}-{n}"))))
                .find(|path| !path.exists() && !is_taken(path))
                .context("no name is free")?
        }
    };
    anyhow::ensure!(
        into.is_absolute(),
        "{} is not an absolute path",
        into.display()
    );
    anyhow::ensure!(!into.exists(), "{} already exists", into.display());
    anyhow::ensure!(
        !is_taken(&into),
        "there is a project called {} already; clone into a folder of another name",
        crate::registry::project_name_for(&into)
    );
    let url = if is_github_name(url) {
        format!("https://github.com/{url}.git")
    } else {
        url.to_string()
    };
    Ok((url, into))
}

/// Clone `url` into `into`, which git makes and, on a failure, removes.
///
/// Nobody is there to answer a password prompt, so none is asked: the
/// credentials are the ones git already has, as for a push.
pub fn clone(url: &str, into: &Path) -> Result<()> {
    if let Some(parent) = into.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut command = Command::new("git");
    crate::tool_path::apply(&mut command);
    let output = command
        .args(["clone", "--quiet", "--"])
        .arg(url)
        .arg(into)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .context("running git clone")?;
    anyhow::ensure!(
        output.status.success(),
        "git clone failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Make a GitHub repository for `repo`, as its `origin`, and push the current
/// branch to it. Answers with its address.
pub fn publish(repo: &Path, repository: Option<&str>, public: bool) -> Result<String> {
    anyhow::ensure!(
        git::is_repository(repo),
        "{} is not a git repository",
        repo.display()
    );
    anyhow::ensure!(
        !git::has_origin(repo),
        "{} already has an origin; push to it instead",
        repo.display()
    );
    anyhow::ensure!(
        git::head_commit(repo).is_some(),
        "there is no commit to publish yet"
    );
    let name = match repository.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .context("the project's folder has no name; give the repository one")?,
    };
    anyhow::ensure!(
        is_github_name(&name) || is_github_name(&format!("me/{name}")),
        "{name} is not a repository name"
    );
    let mut command = Command::new("gh");
    crate::tool_path::apply(&mut command);
    let output = command
        .current_dir(repo)
        .args(publish_args(&name, public))
        .stdin(Stdio::null())
        .output()
        .context("running gh: the GitHub CLI is what makes a repository")?;
    let said = String::from_utf8_lossy(&output.stdout);
    let complaint = String::from_utf8_lossy(&output.stderr);
    let made = git::has_origin(repo);
    anyhow::ensure!(
        output.status.success(),
        "{}: {}",
        if made {
            "the repository was made, but the push failed; push again"
        } else {
            "gh repo create failed"
        },
        complaint.trim()
    );
    Ok(said
        .split_whitespace()
        .find(|word| word.starts_with("https://"))
        .map(str::to_string)
        .unwrap_or(name))
}

/// The arguments `gh` makes the repository with.
fn publish_args(name: &str, public: bool) -> Vec<String> {
    [
        "repo",
        "create",
        name,
        if public { "--public" } else { "--private" },
        "--source=.",
        "--remote=origin",
        "--push",
    ]
    .map(str::to_string)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clone_is_named_after_its_repository() {
        for (url, name) in [
            ("https://github.com/o/comet.git", "comet"),
            ("git@github.com:o/comet.git", "comet"),
            ("host:comet", "comet"),
            ("ssh://git@example.com/o/comet/", "comet"),
            ("o/comet", "comet"),
        ] {
            assert_eq!(folder_for(url).unwrap(), name, "{url}");
        }
        for url in ["", "https://example.com/..", "/"] {
            assert!(folder_for(url).is_err(), "{url}");
        }
    }

    #[test]
    fn a_short_name_is_one_on_github_and_nothing_is_cloned_over() {
        let home = tempfile::tempdir().unwrap();
        let (url, into) = plan(" o/comet ", None, home.path(), &[]).unwrap();
        assert_eq!(url, "https://github.com/o/comet.git");
        assert_eq!(into, home.path().join("comet"));
        let (url, _) = plan("git@host:o/comet", None, home.path(), &[]).unwrap();
        assert_eq!(url, "git@host:o/comet");

        std::fs::create_dir(home.path().join("comet")).unwrap();
        let taken = ["comet-2".to_string()];
        let (_, into) = plan("o/comet", None, home.path(), &taken).unwrap();
        assert_eq!(into, home.path().join("comet-3"));
        for refused in ["relative", "/", "/nowhere/Comet-2"] {
            assert!(
                plan("o/comet", Some(refused.into()), home.path(), &taken).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_repository_is_private_unless_asked() {
        assert!(publish_args("comet", false).contains(&"--private".to_string()));
        let public = publish_args("comet", true);
        assert!(public.contains(&"--public".to_string()));
        assert!(!public.contains(&"--private".to_string()));
    }

    #[test]
    fn what_cannot_be_published_is_refused_before_gh_is_asked() {
        let folder = tempfile::tempdir().unwrap();
        let error = publish(folder.path(), None, false).unwrap_err();
        assert!(error.to_string().contains("not a git repository"));
    }
}
