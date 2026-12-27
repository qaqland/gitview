//! Extracts clickable links from commit message text without generating HTML.

use std::cmp::Reverse;

use ::linkify::{LinkFinder, LinkKind};

use crate::tracker::{Rule, Tracker};

const MAX_SCAN_BYTES: usize = 64 * 1024;
const MAX_LINKS: usize = 128;
const MAX_URL_LEN: usize = 2048;
const MAX_CANDIDATE_SCANS: usize = 1024;
const MAX_CROSS_REPO_LOOKBACK: usize = 256;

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

struct TrackerCandidate {
    start: usize,
    end: usize,
    rule_idx: usize,
    href: String,
}

/// Splits `text` into plain text and clickable link fragments while preserving
/// every byte of the original text. Bare URLs take precedence over tracker rules.
pub fn linkify<'a>(
    text: &'a str,
    tracker: Option<&Tracker>,
    budget: &mut Budget,
) -> Vec<Fragment<'a>> {
    if text.is_empty() {
        return Vec::new();
    }
    let scan_limit = budget.take_scan_limit(text);
    if scan_limit == 0 || !budget.has_capacity() {
        return vec![Fragment::Text(text)];
    }

    let mut spans = find_bare_urls(text, scan_limit, budget);
    if let Some(tracker) = tracker
        && !tracker.rules().is_empty()
        && budget.has_capacity()
    {
        let tracker_spans = TrackerScanner::new(text, scan_limit, &spans, budget).run(tracker);
        if !tracker_spans.is_empty() {
            spans.extend(tracker_spans);
            spans.sort_by_key(|s| s.start);
        }
    }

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

struct TrackerScanner<'a> {
    text: &'a str,
    scan_limit: usize,
    claimed: &'a [Span],
    budget: &'a mut Budget,
    max_per_rule: usize,
    candidates: Vec<TrackerCandidate>,
}

impl<'a> TrackerScanner<'a> {
    fn new(text: &'a str, scan_limit: usize, claimed: &'a [Span], budget: &'a mut Budget) -> Self {
        let max_per_rule = budget.remaining_links;
        Self {
            text,
            scan_limit,
            claimed,
            budget,
            max_per_rule,
            candidates: Vec::new(),
        }
    }

    fn run(mut self, tracker: &Tracker) -> Vec<Span> {
        let prefix = &self.text[..self.scan_limit];
        'rules: for (rule_idx, rule) in tracker.rules().iter().enumerate() {
            let mut rule_candidates = 0usize;
            if let Some(span_re) = &rule.span {
                for span_match in span_re.find_iter(prefix) {
                    if !self.budget.consume_scan() {
                        break 'rules;
                    }
                    if span_match.is_empty()
                        || !has_left_ascii_boundary(self.text, span_match.start())
                    {
                        continue;
                    }
                    if !self.scan_tokens(
                        span_match.start(),
                        span_match.end(),
                        rule_idx,
                        rule,
                        &mut rule_candidates,
                    ) {
                        break 'rules;
                    }
                    if rule_candidates >= self.max_per_rule {
                        break;
                    }
                }
            } else if !self.scan_tokens(0, self.scan_limit, rule_idx, rule, &mut rule_candidates) {
                break 'rules;
            }
        }

        if self.candidates.is_empty() {
            return Vec::new();
        }

        // Earliest start wins; ties prefer the longest match, then rule declaration order.
        self.candidates
            .sort_by_key(|c| (c.start, Reverse(c.end), c.rule_idx));
        let mut accepted = Vec::new();
        let mut last_end = 0;
        for cand in self.candidates {
            if cand.start < last_end {
                continue;
            }
            if !self.budget.take_link() {
                break;
            }
            last_end = cand.end;
            accepted.push(Span {
                start: cand.start,
                end: cand.end,
                href: cand.href,
            });
        }
        accepted
    }

    /// Returns `false` when the global scan budget is exhausted.
    fn scan_tokens(
        &mut self,
        range_start: usize,
        range_end: usize,
        rule_idx: usize,
        rule: &Rule,
        rule_candidates: &mut usize,
    ) -> bool {
        let slice = &self.text[range_start..range_end];
        for caps in rule.token.captures_iter(slice) {
            if !self.budget.consume_scan() {
                return false;
            }
            let Some(whole) = caps.get(0) else {
                continue;
            };
            let start = range_start + whole.start();
            let end = range_start + whole.end();
            if start == end {
                continue;
            }
            // Drop any match touching a truncated scan boundary to avoid emitting half a link.
            if end == self.scan_limit && self.scan_limit < self.text.len() {
                continue;
            }
            if overlaps_sorted(self.claimed, start, end) {
                continue;
            }
            if !has_left_ascii_boundary(self.text, start)
                || !has_right_ascii_boundary(self.text, end)
            {
                continue;
            }
            if is_cross_repo_prefix(self.text, start, &self.text[start..end]) {
                continue;
            }
            let Some(href) = rule.render_url(&caps) else {
                continue;
            };
            self.candidates.push(TrackerCandidate {
                start,
                end,
                rule_idx,
                href,
            });
            *rule_candidates += 1;
            if *rule_candidates >= self.max_per_rule {
                break;
            }
        }
        true
    }
}

fn overlaps_sorted(spans: &[Span], start: usize, end: usize) -> bool {
    let idx = spans.partition_point(|s| s.end <= start);
    spans.get(idx).is_some_and(|s| s.start < end)
}

/// Catches cross-repository references whose repo prefix ends in a non-identifier
/// separator before `#`/`!`, such as `other/repo-#123`, `other/repo.#123`, or
/// `other/repo-!45` (`other/repo#123` is already rejected by `has_left_ascii_boundary`).
fn is_cross_repo_prefix(text: &str, start: usize, token: &str) -> bool {
    if !token.starts_with(['#', '!']) || start == 0 {
        return false;
    }
    let bytes = text.as_bytes();
    let lower = start.saturating_sub(MAX_CROSS_REPO_LOOKBACK);
    let mut pos = start;
    while pos > lower && is_repo_prefix_byte(bytes[pos - 1]) {
        pos -= 1;
    }
    let run = &bytes[pos..start];
    let Some(slash) = run.iter().position(|&b| b == b'/') else {
        return false;
    };
    slash > 0 && is_ascii_ident_byte(run[slash - 1])
}

fn is_repo_prefix_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-')
}

fn is_ascii_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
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

fn has_right_ascii_boundary(text: &str, end: usize) -> bool {
    text[end..]
        .chars()
        .next()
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

    fn extract<'a>(text: &'a str, tracker: Option<&Tracker>) -> Vec<Fragment<'a>> {
        let mut budget = Budget::new();
        linkify(text, tracker, &mut budget)
    }

    fn links<'a>(text: &'a str, tracker: Option<&Tracker>) -> Vec<(&'a str, String)> {
        extract(text, tracker)
            .into_iter()
            .filter_map(|frag| match frag {
                Fragment::Link { text, href } => Some((text, href)),
                Fragment::Text(_) => None,
            })
            .collect()
    }

    fn tracker_from_lua(lua_rules: &str) -> Tracker {
        let src = format!(r#"repo "r" {{ tracker = {lua_rules} }}"#);
        let cfg =
            crate::config::SiteConfig::parse(&src, "test.lua", std::path::Path::new("")).unwrap();
        cfg.tracker("r").unwrap().clone()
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
            assert_eq!(links(input, None), vec![(text, href.to_owned())], "{input}");
            let rebuilt: String = extract(input, None)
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
            assert!(links(input, None).is_empty(), "{input}");
            assert_eq!(extract(input, None), vec![Fragment::Text(input)]);
        }
    }

    #[test]
    fn bare_url_budget_enforces_byte_cutoff_and_link_cap() {
        let pad = "a".repeat(MAX_SCAN_BYTES - 12);
        let text = format!("{pad} https://example.org/long/path");
        assert_eq!(extract(&text, None), vec![Fragment::Text(&text)]);

        let subject = "https://example.org/0";
        let body = (1..=MAX_LINKS + 10)
            .map(|i| format!("https://example.org/{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut budget = Budget::new();
        let subj_links = linkify(subject, None, &mut budget)
            .into_iter()
            .filter(|f| matches!(f, Fragment::Link { .. }))
            .count();
        let body_links = linkify(&body, None, &mut budget)
            .into_iter()
            .filter(|f| matches!(f, Fragment::Link { .. }))
            .count();
        assert_eq!(subj_links, 1);
        assert_eq!(subj_links + body_links, MAX_LINKS);
    }

    #[test]
    fn tracker_boundaries_cjk_cross_repo_and_url_priority() {
        let tracker = tracker_from_lua(
            r#"{
                { token = [[#([0-9]+)]], url = "https://example.org/issues/$1" },
                { token = [[!([0-9]+)]], url = "https://example.org/mr/$1" },
            }"#,
        );
        let text = [
            "Fix #123, see https://other.org/a#456",
            "修改了 src/main.rs，修复#78, #90解决了问题",
            "path/file.c(#11), ignore #12abc",
            "other/repo#34, other/repo-#56, other/repo.#57, other/repo!77, other/repo-!88",
        ]
        .join("\n");
        assert_eq!(
            links(&text, Some(&tracker)),
            vec![
                ("#123", "https://example.org/issues/123".to_owned()),
                (
                    "https://other.org/a#456",
                    "https://other.org/a#456".to_owned(),
                ),
                ("#78", "https://example.org/issues/78".to_owned()),
                ("#90", "https://example.org/issues/90".to_owned()),
                ("#11", "https://example.org/issues/11".to_owned()),
            ]
        );
    }

    #[test]
    fn tracker_span_left_boundary_and_overlap_tie_breaking() {
        let span_tracker = tracker_from_lua(
            r#"{
                {
                    span = [[(?i)closes:[ \t]*#[0-9]+(?:[ \t]*(?:,|and)[ \t]*#[0-9]+)*]],
                    token = [[#([0-9]+)]],
                    url = "https://bugs.example.org/$1",
                },
            }"#,
        );
        assert_eq!(
            links(
                "Closes: #1, #2 and #3; Discloses: #4; stray #5",
                Some(&span_tracker)
            ),
            vec![
                ("#1", "https://bugs.example.org/1".to_owned()),
                ("#2", "https://bugs.example.org/2".to_owned()),
                ("#3", "https://bugs.example.org/3".to_owned()),
            ]
        );

        // Same start: longer match wins over shorter earlier rule; identical span: earlier rule wins.
        let tie_tracker = tracker_from_lua(
            r#"{
                { token = [[FOO-([0-9]+)]], url = "https://example.org/short/$1" },
                { token = [[FOO-([0-9]+-[0-9]+)]], url = "https://example.org/long/$1" },
                { token = [[BAR-([0-9]+)]], url = "https://example.org/first/$1" },
                { token = [[BAR-([0-9]+)]], url = "https://example.org/second/$1" },
            }"#,
        );
        assert_eq!(
            links("FOO-1-2 and BAR-9", Some(&tie_tracker)),
            vec![
                ("FOO-1-2", "https://example.org/long/1-2".to_owned()),
                ("BAR-9", "https://example.org/first/9".to_owned()),
            ]
        );
    }
}
