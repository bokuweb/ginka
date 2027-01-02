//! The files `@` offers in the composer, from every repository of a workspace.

use ginka_protocol::model::FileEntry;

/// A file that can be mentioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// The repository it is in, unless that is the workspace's own.
    pub repository: Option<String>,
    /// The file within it.
    pub file: FileEntry,
}

impl Mention {
    /// What goes in the prompt after the `@`. A file of another repository is
    /// `name:path`, which the daemon makes a path for the workspace the
    /// prompt is sent in.
    pub fn text(&self) -> String {
        let Some(repository) = &self.repository else {
            return self.file.path.clone();
        };
        let named = format!("{repository}:{}", self.file.path);
        match named.contains(char::is_whitespace) {
            true => format!("\"{named}\""),
            false => named,
        }
    }

    /// Where the file is, shown beside its name.
    pub fn place(&self) -> Option<String> {
        let folder = self.file.path.rsplit_once('/').map(|(folder, _)| folder);
        match (&self.repository, folder) {
            (Some(repository), Some(folder)) => Some(format!("{repository} · {folder}")),
            (Some(repository), None) => Some(repository.clone()),
            (None, folder) => folder.map(str::to_string),
        }
    }
}

/// What to look for in the repository `name` when `query` was typed, and
/// whether the query names that repository.
///
/// `api:src` looks for `src` in `api`, and `ap` offers what `api` has.
pub fn query_in<'a>(query: &'a str, name: &str) -> (&'a str, bool) {
    if let Some(rest) = query
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(':'))
    {
        return (rest, true);
    }
    match !query.is_empty() && name.starts_with(query) {
        true => ("", true),
        false => (query, false),
    }
}

/// Put what each repository answered in one list, best first. `found` is in
/// the order of the repositories, the workspace's own first, which settles a
/// tie; what the query named the repository of comes before the rest.
pub fn ranked(found: Vec<(Option<String>, bool, Vec<FileEntry>)>) -> Vec<Mention> {
    /// A picker is walked with the arrow keys, not read through.
    const MOST: usize = 30;
    let mut offered: Vec<(bool, Mention)> = found
        .into_iter()
        .flat_map(|(repository, named, files)| {
            files.into_iter().map(move |file| {
                let repository = repository.clone();
                (named, Mention { repository, file })
            })
        })
        .collect();
    offered.sort_by_key(|(named, mention)| std::cmp::Reverse((*named, mention.file.score)));
    offered.truncate(MOST);
    offered.into_iter().map(|(_, mention)| mention).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, score: u32) -> FileEntry {
        FileEntry {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            score,
        }
    }

    #[test]
    fn a_repository_is_named_by_its_start_or_before_a_colon() {
        assert_eq!(query_in("api:src/l", "api"), ("src/l", true));
        assert_eq!(query_in("ap", "api"), ("", true));
        assert_eq!(query_in("", "api"), ("", false));
        assert_eq!(query_in("lib", "api"), ("lib", false));
        assert_eq!(query_in("apis", "api"), ("apis", false));
    }

    #[test]
    fn files_are_ranked_across_repositories_and_the_workspaces_own_wins_a_tie() {
        let api = Some("api".to_string());
        let offered = ranked(vec![
            (None, false, vec![file("README.md", 9), file("read.rs", 2)]),
            (
                api.clone(),
                false,
                vec![file("README.md", 9), file("src/r.rs", 5)],
            ),
        ]);
        let texts: Vec<String> = offered.iter().map(Mention::text).collect();
        assert_eq!(
            texts,
            ["README.md", "api:README.md", "api:src/r.rs", "read.rs"]
        );
        assert_eq!(offered[1].place().as_deref(), Some("api"));
        assert_eq!(offered[2].place().as_deref(), Some("api · src"));
        assert_eq!(offered[3].place(), None);

        let offered = ranked(vec![
            (None, false, vec![file("apiary.rs", 90)]),
            (api, true, vec![file("my notes.md", 0)]),
        ]);
        assert_eq!(offered[0].text(), "\"api:my notes.md\"");
    }
}
