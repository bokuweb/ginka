//! `ginka://` links: to a conversation, or to a prompt ready to be sent.
//!
//! ```text
//! ginka://session/<id>
//! ginka://new?prompt=Fix%20the%20build&repo=owner/name&agent=codex&model=gpt-5.5
//! ginka://new?pr=owner/name/123&prompt=Fix%20the%20failing%20check
//! ```
//!
//! Anyone can write one, so a link only ever fills the composer for the reader
//! to look at: it sends nothing, and carries no access mode, branch or folder.
//! What the reader could not see in the composer is taken out.

use anyhow::{Context as _, Result, bail, ensure};
use url::Url;

/// How every link starts.
pub const SCHEME: &str = "ginka://";
/// The longest prompt one carries.
pub const LONGEST_PROMPT: usize = 8_000;
/// The longest link worth reading: each character of a prompt may take twelve
/// bytes once encoded.
const LONGEST: usize = 12 * LONGEST_PROMPT + 4_000;
/// The fewest characters of an id that name a conversation.
const SHORTEST_ID: usize = 8;

/// What a link says, before it is looked up on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    /// The conversation it goes to; a new one when absent.
    pub session: Option<String>,
    /// What to put in the composer.
    pub prompt: Option<String>,
    /// The repository to work in.
    pub repository: Option<Repository>,
    /// The pull request it is about, in `repository`.
    pub pull_request: Option<u32>,
    /// The agent to start.
    pub agent: Option<String>,
    /// The model to run it on.
    pub model: Option<String>,
    /// Something in the prompt could not be seen, and was taken out.
    pub cleaned: bool,
}

/// A repository on a host, however its address was written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Repository {
    host: String,
    path: String,
}

impl Repository {
    /// The repository a git remote, or a page of the host, is the address of.
    pub fn of_address(address: &str) -> Option<Self> {
        let address = address.trim();
        let (host, path) = match Url::parse(address) {
            Ok(url) if url.has_host() && url.scheme() != "file" => {
                (url.host_str()?.to_string(), url.path().to_string())
            }
            // `git@host:owner/name.git`, which is no URL.
            _ => {
                let (host, path) = address.split_once(':')?;
                let host = host.rsplit('@').next()?;
                if host.contains('/') || host.len() < 2 || path.starts_with("//") {
                    return None;
                }
                (host.to_string(), path.to_string())
            }
        };
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        Self::new(&host, path)
    }

    /// `owner/name`, which is on GitHub, or an address.
    fn named(text: &str) -> Option<Self> {
        match text.contains(':') {
            true => Self::of_address(text),
            false => Self::new("github.com", text.trim_matches('/')),
        }
    }

    fn new(host: &str, path: &str) -> Option<Self> {
        let host = host.to_ascii_lowercase();
        let host = match host.as_str() {
            "ssh.github.com" | "www.github.com" => "github.com",
            other => other,
        };
        let whole = path.split('/').count() >= 2 && path.split('/').all(|part| !part.is_empty());
        (whole && !host.is_empty()).then(|| Self {
            host: host.to_string(),
            path: path.to_string(),
        })
    }

    /// Whether both are one repository: hosts do not tell cases apart.
    pub fn is(&self, other: &Self) -> bool {
        self.host == other.host && self.path.eq_ignore_ascii_case(&other.path)
    }
}

impl std::fmt::Display for Repository {
    /// As a link names it: with its host, unless that is GitHub.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.host.as_str() {
            "github.com" => f.write_str(&self.path),
            host => write!(f, "https://{host}/{}", self.path),
        }
    }
}

/// The pull request `text` names: `owner/name/123` on GitHub, or its page.
pub fn pull_request(text: &str) -> Option<(Repository, u32)> {
    if !text.contains("://") {
        let (repository, number) = text.trim_matches('/').rsplit_once('/')?;
        return Some((Repository::named(repository)?, number.parse().ok()?));
    }
    let (repository, rest) = ["/pull/", "/-/merge_requests/", "/pull-requests/", "/pulls/"]
        .iter()
        .find_map(|between| text.split_once(between))?;
    let number = rest.split(['/', '?', '#']).next()?;
    Some((Repository::of_address(repository)?, number.parse().ok()?))
}

/// Read a link.
pub fn parse(text: &str) -> Result<Link> {
    let text = text.trim();
    ensure!(text.len() <= LONGEST, "the link is too long");
    let url = Url::parse(text).context("not a link")?;
    ensure!(url.scheme() == "ginka", "not a ginka:// link");
    let mut link = Link::default();
    match url.host_str() {
        Some("new") => {}
        Some("session") => {
            let id = url.path().trim_matches('/');
            let is_id =
                id.len() >= SHORTEST_ID && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            ensure!(is_id, "the link names no conversation");
            link.session = Some(id.to_ascii_lowercase());
        }
        _ => bail!("this version of Ginka does not know that kind of link"),
    }
    for (name, value) in url.query_pairs() {
        if value.trim().is_empty() {
            continue;
        }
        match name.as_ref() {
            "prompt" => {
                let seen = visible(&value);
                ensure!(
                    seen.chars().count() <= LONGEST_PROMPT,
                    "the link's prompt is longer than {LONGEST_PROMPT} characters"
                );
                link.cleaned = seen != value.replace("\r\n", "\n");
                link.prompt = Some(seen).filter(|prompt| !prompt.trim().is_empty());
            }
            "repo" => {
                link.repository =
                    Some(Repository::named(&value).context("the link's `repo` names none")?);
            }
            "pr" => {
                let (repository, number) =
                    pull_request(&value).context("the link's `pr` names no pull request")?;
                link.repository = Some(repository);
                link.pull_request = Some(number);
            }
            "agent" => link.agent = Some(visible(&value)),
            "model" => link.model = Some(visible(&value)),
            // One a later version may write; what is known still opens.
            _ => {}
        }
    }
    ensure!(
        link.session.is_some() || link.prompt.is_some() || link.pull_request.is_some(),
        "the link has no prompt"
    );
    Ok(link)
}

/// `link` written out.
pub fn write(link: &Link) -> Result<String> {
    let mut url = Url::parse("ginka://new")?;
    if let Some(id) = &link.session {
        url = Url::parse(&format!("ginka://session/{id}"))?;
    }
    let pull_request = link.pull_request.zip(link.repository.as_ref()).map(
        |(number, repository)| match repository.host.as_str() {
            "github.com" => format!("{repository}/{number}"),
            _ => format!("{repository}/pull/{number}"),
        },
    );
    let repository = link.repository.as_ref().map(Repository::to_string);
    let parts = [
        ("prompt", link.prompt.as_ref()),
        (
            "repo",
            repository.as_ref().filter(|_| pull_request.is_none()),
        ),
        ("pr", pull_request.as_ref()),
        ("agent", link.agent.as_ref()),
        ("model", link.model.as_ref()),
    ];
    for (name, value) in parts {
        if let Some(value) = value {
            url.query_pairs_mut().append_pair(name, value);
        }
    }
    // The same reader as everyone else's, so nothing is handed out that does
    // not open.
    parse(url.as_str())?;
    Ok(url.into())
}

/// `text` without what does not show: control characters, direction marks, and
/// the blanks and tags instructions can be hidden in. The joiners stay where a
/// script or an emoji needs them.
fn visible(text: &str) -> String {
    let mut seen = String::with_capacity(text.len());
    for c in text.chars() {
        let keep = match c {
            '\n' | '\t' => true,
            '\u{200C}' | '\u{200D}' => seen.chars().next_back().is_some_and(|before| {
                !before.is_ascii() && !matches!(before, '\u{200C}' | '\u{200D}')
            }),
            '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}' => false,
            c => !c.is_control(),
        };
        if keep {
            seen.push(c);
        }
    }
    seen
}

/// The conversations `prompt` links to, by id.
pub fn conversations(prompt: &str) -> impl Iterator<Item = &str> {
    const TO_ONE: &str = "ginka://session/";
    prompt.match_indices(TO_ONE).filter_map(|(at, _)| {
        let rest = &prompt[at + TO_ONE.len()..];
        let end = rest
            .find(|c: char| !c.is_ascii_hexdigit() && c != '-')
            .unwrap_or(rest.len());
        (end >= SHORTEST_ID).then(|| &rest[..end])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_comes_back_from_its_link_as_it_was_written() {
        let link = Link {
            prompt: Some("直して & \"test\" #12\n+1 100%".into()),
            repository: Repository::named("o/r"),
            agent: Some("codex".into()),
            model: Some("gpt-5.5".into()),
            ..Link::default()
        };
        let text = write(&link).unwrap();
        assert!(text.starts_with("ginka://new?prompt="), "{text}");
        assert!(!text.contains([' ', '\n', '"']), "{text}");
        assert_eq!(parse(&text).unwrap(), link);

        // As a page would encode it.
        let read = parse("ginka://new?prompt=Fix%20the%20build&repo=o/r&theme=dark").unwrap();
        assert_eq!(read.prompt.as_deref(), Some("Fix the build"));
        assert_eq!(read.repository.unwrap().to_string(), "o/r");

        let elsewhere = Link {
            repository: Repository::named("https://git.example.com/team/sub/app"),
            pull_request: Some(7),
            ..Link::default()
        };
        assert_eq!(parse(&write(&elsewhere).unwrap()).unwrap(), elsewhere);
    }

    #[test]
    fn a_link_to_a_conversation_names_it_by_id() {
        let id = "3f2a1b9c-0000-4000-8000-000000000000";
        let link = parse(&format!("ginka://session/{id}?prompt=go")).unwrap();
        assert_eq!(link.session.as_deref(), Some(id));
        assert_eq!(link.prompt.as_deref(), Some("go"));
        let cited = format!("as in ginka://session/{id}, and ginka://session/abc");
        assert_eq!(conversations(&cited).collect::<Vec<_>>(), [id]);
    }

    #[test]
    fn what_names_nothing_is_refused() {
        for wrong in [
            "https://example.com/new?prompt=a",
            "ginka://new",
            "ginka://new?prompt=%20",
            "ginka://new?prompt=%E2%80%8B",
            "ginka://new?prompt=a&repo=nothing",
            "ginka://new?pr=o/r",
            "ginka://session/",
            "ginka://session/%25%25%25%25%25%25%25%25",
            "ginka://settings?prompt=a",
            "nonsense",
        ] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
        let long = format!("ginka://new?prompt={}", "a".repeat(LONGEST_PROMPT + 1));
        assert!(parse(&long).is_err());
    }

    #[test]
    fn what_the_reader_could_not_see_is_taken_out_and_said() {
        let hidden = "ok\u{200B}\u{202E}\u{E0041}\u{7}a\u{200D}b";
        let encoded: String = url::form_urlencoded::byte_serialize(hidden.as_bytes()).collect();
        let link = parse(&format!("ginka://new?prompt={encoded}")).unwrap();
        assert_eq!(link.prompt.as_deref(), Some("okab"));
        assert!(link.cleaned);

        let plain = parse("ginka://new?prompt=a%0D%0A%09b%20%F0%9F%91%A9%E2%80%8D%F0%9F%92%BB");
        let plain = plain.unwrap();
        assert_eq!(plain.prompt.as_deref(), Some("a\n\tb 👩\u{200D}💻"));
        assert!(!plain.cleaned);
    }

    #[test]
    fn one_repository_has_many_addresses() {
        let wanted = Repository::named("Owner/Name").unwrap();
        for address in [
            "git@github.com:owner/name.git",
            "https://github.com/owner/name",
            "https://token@github.com/owner/name.git/",
            "ssh://git@ssh.github.com:443/owner/name.git",
            "org-1@github.com:Owner/Name",
        ] {
            let found = Repository::of_address(address).expect(address);
            assert!(found.is(&wanted), "{address}");
        }
        for other in [
            "/srv/git/name.git",
            "../name",
            "file:///srv/a/b",
            "C:\\a\\b",
        ] {
            assert!(Repository::of_address(other).is_none(), "{other}");
        }
        let elsewhere = Repository::named("https://gitlab.com/owner/name").unwrap();
        assert!(!elsewhere.is(&wanted));
        assert_eq!(elsewhere.to_string(), "https://gitlab.com/owner/name");
    }

    #[test]
    fn a_pull_request_is_named_short_or_by_its_page() {
        let named = |text| pull_request(text).map(|(at, number)| (at.to_string(), number));
        assert_eq!(named("o/r/12"), Some(("o/r".into(), 12)));
        assert_eq!(
            named("https://github.com/o/r/pull/12/files#diff"),
            Some(("o/r".into(), 12))
        );
        assert_eq!(
            named("https://gitlab.com/g/s/r/-/merge_requests/3"),
            Some(("https://gitlab.com/g/s/r".into(), 3))
        );
        assert_eq!(named("https://github.com/o/r/issues/12"), None);
        assert_eq!(named("o/r"), None);
    }
}
