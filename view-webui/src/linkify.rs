//! Extracts clickable links from commit message text without generating HTML.

use ::linkify::{LinkFinder, LinkKind};

const MAX_SCAN_BYTES: usize = 64 * 1024;
const MAX_LINKS: usize = 128;
const MAX_URL_LEN: usize = 2048;
const MAX_CANDIDATE_SCANS: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fragment<'a> {
    Text(&'a str),
    Link { text: &'a str, href: String },
}

/// Shared scanning and output budget across a commit's subject and body.
#[derive(Clone, Debug)]
pub struct Budget {
    remaining_bytes: usize,
    remaining_links: usize,
    remaining_scans: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self::new()
    }
}

impl Budget {
    pub fn new() -> Self {
        Self {
            remaining_bytes: MAX_SCAN_BYTES,
            remaining_links: MAX_LINKS,
            remaining_scans: MAX_CANDIDATE_SCANS,
        }
    }

    fn take_scan_limit(&mut self, text: &str) -> usize {
        let limit = floor_char_boundary(text, text.len().min(self.remaining_bytes));
        self.remaining_bytes -= limit;
        limit
    }

    fn consume_scan(&mut self) -> bool {
        if self.remaining_scans == 0 {
            return false;
        }
        self.remaining_scans -= 1;
        true
    }

    fn has_capacity(&self) -> bool {
        self.remaining_links > 0 && self.remaining_scans > 0
    }

    fn take_link(&mut self) -> bool {
        if self.remaining_links == 0 {
            return false;
        }
        self.remaining_links -= 1;
        true
    }
}

struct Span {
    start: usize,
    end: usize,
    href: String,
}

/// Splits `text` into plain text and clickable link fragments while preserving
/// every byte of the original text.
pub fn linkify<'a>(text: &'a str, budget: &mut Budget) -> Vec<Fragment<'a>> {
    if text.is_empty() {
        return Vec::new();
    }
    let scan_limit = budget.take_scan_limit(text);
    if scan_limit == 0 || !budget.has_capacity() {
        return vec![Fragment::Text(text)];
    }

    let spans = find_bare_urls(text, scan_limit, budget);
    if spans.is_empty() {
        return vec![Fragment::Text(text)];
    }

    let mut fragments = Vec::with_capacity(spans.len() * 2 + 1);
    let mut cursor = 0;
    for span in spans {
        if span.start > cursor {
            fragments.push(Fragment::Text(&text[cursor..span.start]));
        }
        fragments.push(Fragment::Link {
            text: &text[span.start..span.end],
            href: span.href,
        });
        cursor = span.end;
    }
    if cursor < text.len() {
        fragments.push(Fragment::Text(&text[cursor..]));
    }
    fragments
}

fn find_bare_urls(text: &str, scan_limit: usize, budget: &mut Budget) -> Vec<Span> {
    let prefix = &text[..scan_limit];
    let mut finder = LinkFinder::new();
    finder.kinds(&[LinkKind::Url]);

    let mut spans = Vec::new();
    for link in finder.links(prefix) {
        if !budget.has_capacity() || !budget.consume_scan() {
            break;
        }
        let start = link.start();
        let end = link.end();
        // Drop any link touching a truncated scan boundary to avoid emitting half a link.
        if end == scan_limit && scan_limit < text.len() {
            continue;
        }
        if !has_left_ascii_boundary(text, start) {
            continue;
        }
        if end - start > MAX_URL_LEN {
            continue;
        }
        let Some(href) = validate_bare_url(link.as_str()) else {
            continue;
        };
        if !budget.take_link() {
            break;
        }
        spans.push(Span { start, end, href });
    }

    spans
}

fn validate_bare_url(candidate: &str) -> Option<String> {
    if candidate.contains(char::is_control) {
        return None;
    }
    let parsed = url::Url::parse(candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if matches!(parsed.host_str(), None | Some("" | "." | "..")) {
        return None;
    }
    let href = parsed.as_str();
    if href.len() > MAX_URL_LEN {
        return None;
    }
    Some(href.to_owned())
}

fn is_ascii_ident(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn has_left_ascii_boundary(text: &str, start: usize) -> bool {
    text[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_ascii_ident(ch))
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(text: &str) -> Vec<Fragment<'_>> {
        let mut budget = Budget::new();
        linkify(text, &mut budget)
    }

    fn links(text: &str) -> Vec<(&str, String)> {
        extract(text)
            .into_iter()
            .filter_map(|frag| match frag {
                Fragment::Link { text, href } => Some((text, href)),
                Fragment::Text(_) => None,
            })
            .collect()
    }

    #[test]
    fn bare_urls_strip_surrounding_delimiters_and_keep_balanced_brackets() {
        let cases = [
            (
                "See (https://en.wikipedia.org/wiki/Foo_(bar)).",
                "https://en.wikipedia.org/wiki/Foo_(bar)",
                "https://en.wikipedia.org/wiki/Foo_(bar)",
            ),
            (
                "`https://example.org/a`",
                "https://example.org/a",
                "https://example.org/a",
            ),
            (
                "{https://example.org/b}",
                "https://example.org/b",
                "https://example.org/b",
            ),
            (
                "<https://example.org/c>",
                "https://example.org/c",
                "https://example.org/c",
            ),
            (
                r#""https://example.org/d","#,
                "https://example.org/d",
                "https://example.org/d",
            ),
            (
                "HTTPS://EXAMPLE.ORG/Up",
                "HTTPS://EXAMPLE.ORG/Up",
                "https://example.org/Up",
            ),
        ];
        for (input, text, href) in cases {
            assert_eq!(links(input), vec![(text, href.to_owned())], "{input}");
            // Concatenating all fragment texts must reproduce the input byte-for-byte.
            let rebuilt: String = extract(input)
                .into_iter()
                .map(|f| match f {
                    Fragment::Text(t) | Fragment::Link { text: t, .. } => t,
                })
                .collect();
            assert_eq!(rebuilt, input);
        }
    }

    #[test]
    fn bare_urls_reject_non_http_schemes_and_invalid_hosts() {
        for input in [
            "ftp://example.org/f",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "foohttps://example.org/x",
            "https://.",
            "https://..",
        ] {
            assert!(links(input).is_empty(), "{input}");
            assert_eq!(extract(input), vec![Fragment::Text(input)]);
        }
    }

    #[test]
    fn bare_url_budget_enforces_byte_cutoff_and_link_cap() {
        // A URL crossing the 64 KiB boundary must be dropped instead of half-linked,
        // while the full trailing text stays intact.
        let pad = "a".repeat(MAX_SCAN_BYTES - 12);
        let text = format!("{pad} https://example.org/long/path");
        let frags = extract(&text);
        assert_eq!(frags, vec![Fragment::Text(&text)]);

        // Shared budget across subject and body stops after MAX_LINKS total.
        let subject = "https://example.org/0";
        let body = (1..=MAX_LINKS + 10)
            .map(|i| format!("https://example.org/{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut budget = Budget::new();
        let subj_links = linkify(subject, &mut budget)
            .into_iter()
            .filter(|f| matches!(f, Fragment::Link { .. }))
            .count();
        let body_links = linkify(&body, &mut budget)
            .into_iter()
            .filter(|f| matches!(f, Fragment::Link { .. }))
            .count();
        assert_eq!(subj_links, 1);
        assert_eq!(subj_links + body_links, MAX_LINKS);
    }
}
