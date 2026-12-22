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

pub fn path_route(repo: &str, op: &str, rev: &str, path: &str) -> String {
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

/// URL rev to view-query's form: hashes stay, branch names use `:` for `/`,
/// tags carry a `tag/` prefix.
pub fn query_rev(rev: &str) -> String {
    if rev.len() >= 8 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return rev.to_owned();
    }
    let name = rev.replace(':', "/");
    match name.strip_prefix("tag/") {
        Some(tag) => format!("refs/tags/{tag}"),
        None => format!("refs/heads/{name}"),
    }
}

/// Inverse of [`query_rev`] for a full ref name.
pub fn url_rev(full_name: &str) -> String {
    if let Some(tag) = full_name.strip_prefix("refs/tags/") {
        format!("tag/{}", tag.replace('/', ":"))
    } else {
        full_name
            .strip_prefix("refs/heads/")
            .unwrap_or(full_name)
            .replace('/', ":")
    }
}

pub fn display_rev(rev: &str) -> String {
    rev.strip_prefix("tag/").unwrap_or(rev).replace(':', "/")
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
        assert_eq!(display_rev("feature:login"), "feature/login");
        assert!(!valid_path("../file"));
        assert!(!valid_path("a//b"));
        assert!(valid_path("a/#?%.txt"));
    }

    #[test]
    fn revs_convert_between_url_and_full_names() {
        for (url, full) in [
            ("main", "refs/heads/main"),
            ("fix:issue-1", "refs/heads/fix/issue-1"),
            ("tag/v1:rc", "refs/tags/v1/rc"),
        ] {
            assert_eq!(query_rev(url), full);
            assert_eq!(url_rev(full), url);
        }
        assert_eq!(query_rev("DEADBEEF"), "DEADBEEF");
    }
}
