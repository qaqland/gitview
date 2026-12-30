use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

/// Absolute web links open in a new tab; repository routes and mail links do not.
pub fn is_external(url: &str) -> bool {
    url.starts_with("//")
        || url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

pub fn segment(value: &str) -> String {
    const ENCODE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~')
        .remove(b':');
    utf8_percent_encode(value, ENCODE).to_string()
}

pub fn repo_route(repo: &str) -> String {
    format!("/{}", segment(repo))
}

pub fn op_route(repo: &str, op: &str) -> String {
    format!("{}/-/{op}", repo_route(repo))
}

pub fn path_route(repo: &str, op: &str, rev: impl std::fmt::Display, path: &str) -> String {
    let rev = rev.to_string();
    let rev = rev.split('/').map(segment).collect::<Vec<_>>().join("/");
    let base = format!("{}/{rev}", op_route(repo, op));
    if path.is_empty() {
        base
    } else {
        format!(
            "{base}/{}",
            path.split('/').map(segment).collect::<Vec<_>>().join("/")
        )
    }
}

pub fn query(route: &str, pairs: &[(&str, &str)]) -> String {
    format!(
        "{route}?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().copied())
            .finish()
    )
}

/// A revision as represented in WebUI URLs.
///
/// Variants store the real Git name (with `/` rather than URL `:` encoding);
/// encoding and decoding happen only at the URL boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UrlRev {
    Branch(String),
    Tag(String),
    Commit(String),
}

fn is_hash_like(value: &str) -> bool {
    value.len() >= 8 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl UrlRev {
    /// Parse a single URL segment (branch name or commit hash prefix).
    pub fn parse_segment(segment: &str) -> Self {
        if is_hash_like(segment) {
            Self::Commit(segment.to_owned())
        } else {
            Self::Branch(segment.replace(':', "/"))
        }
    }

    /// Parse the tag segment that follows `tag/`.
    pub fn parse_tag(segment: &str) -> Self {
        Self::Tag(segment.replace(':', "/"))
    }

    /// Parse either `tag/<segment>` or a single branch/commit segment.
    pub fn parse(rev: &str) -> Self {
        if let Some(tag) = rev.strip_prefix("tag/") {
            Self::parse_tag(tag)
        } else {
            Self::parse_segment(rev)
        }
    }

    /// Convert a full Git ref name (`refs/heads/...` or `refs/tags/...`).
    pub fn from_full_ref(full_name: &str) -> Option<Self> {
        if let Some(tag) = full_name.strip_prefix("refs/tags/") {
            Some(Self::Tag(tag.to_owned()))
        } else {
            full_name
                .strip_prefix("refs/heads/")
                .map(|branch| Self::Branch(branch.to_owned()))
        }
    }

    /// Full Git ref name (`refs/heads/...` or `refs/tags/...`), or `None` for commits.
    pub fn full_ref(&self) -> Option<String> {
        match self {
            Self::Branch(name) => Some(format!("refs/heads/{name}")),
            Self::Tag(name) => Some(format!("refs/tags/{name}")),
            Self::Commit(_) => None,
        }
    }

    /// Unencoded branch/tag name or commit hash for lists and error pages.
    pub fn display_name(&self) -> &str {
        match self {
            Self::Branch(name) | Self::Tag(name) | Self::Commit(name) => name,
        }
    }

    /// Header badge label (`short_hash`, `tag <name>`, or branch name).
    pub fn label(&self, commit_hash: &str) -> String {
        match self {
            Self::Commit(_) => crate::data::short_hash(commit_hash),
            Self::Tag(name) => format!("tag {name}"),
            Self::Branch(name) => name.clone(),
        }
    }
}

impl std::fmt::Display for UrlRev {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Branch(name) => write!(f, "{}", name.replace('/', ":")),
            Self::Tag(name) => write!(f, "tag/{}", name.replace('/', ":")),
            Self::Commit(hash) => f.write_str(hash),
        }
    }
}

pub fn valid_path(path: &str) -> bool {
    path.is_empty()
        || path
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
}

pub(crate) fn repo_from_path(path: &str) -> Option<String> {
    path.trim_start_matches('/')
        .split('/')
        .next()
        .filter(|name| !name.is_empty())
        .and_then(decode)
}

pub fn decode(value: &str) -> Option<String> {
    percent_decode_str(value)
        .decode_utf8()
        .ok()
        .map(|s| s.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_encode_segments_and_queries_once() {
        assert_eq!(
            path_route("my repo", "blob", "tag/release:1", "src/文 #?%.txt"),
            "/my%20repo/-/blob/tag/release:1/src/%E6%96%87%20%23%3F%25.txt"
        );
        assert_eq!(
            query("/repo/-/tags", &[("path", "a#?&%.txt"), ("rev", "tag/v1")]),
            "/repo/-/tags?path=a%23%3F%26%25.txt&rev=tag%2Fv1"
        );
        assert_eq!(
            UrlRev::parse("feature:login").display_name(),
            "feature/login"
        );
        assert!(!valid_path("../file"));
        assert!(!valid_path("a//b"));
        assert!(valid_path("a/#?%.txt"));
    }

    #[test]
    fn revs_convert_between_url_and_full_names() {
        for (url, full) in [
            ("main", "refs/heads/main"),
            ("fix:issue-1", "refs/heads/fix/issue-1"),
            ("tag:example", "refs/heads/tag/example"),
            ("tag/v1:rc", "refs/tags/v1/rc"),
        ] {
            let parsed = UrlRev::parse(url);
            assert_eq!(parsed.full_ref().as_deref(), Some(full));
            assert_eq!(UrlRev::from_full_ref(full).unwrap().to_string(), url);
        }
        assert_eq!(UrlRev::parse("DEADBEEF"), UrlRev::Commit("DEADBEEF".into()));
    }
}
