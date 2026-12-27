//! Compiled issue/PR/MR tracker rules loaded from Lua configuration.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::{Captures, Regex, RegexBuilder};
use serde::Deserialize;

const MAX_RULES_PER_REPO: usize = 8;
const MAX_REGEX_SOURCE_LEN: usize = 1024;
const MAX_REGEX_SIZE_LIMIT: usize = 64 * 1024;
const MAX_REGEX_DFA_SIZE_LIMIT: usize = 64 * 1024;
const MAX_URL_TEMPLATE_LEN: usize = 1024;
const MAX_RENDERED_URL_LEN: usize = 2048;

/// RFC 3986 unreserved characters remain literal; everything else (including `/`, `?`, `#`, `%`, `@`) is encoded.
const CAPTURE_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Clone, Debug, Default)]
pub struct Tracker {
    rules: Vec<Rule>,
}

impl Tracker {
    pub(crate) fn rules(&self) -> &[Rule] {
        &self.rules
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.rules.len()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Rule {
    pub(crate) span: Option<Regex>,
    pub(crate) token: Regex,
    url: Vec<UrlPart>,
    origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl Origin {
    fn from_url(url: &url::Url) -> Option<Self> {
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let host = url.host_str()?;
        if matches!(host, "" | "." | "..") {
            return None;
        }
        Some(Self {
            scheme: url.scheme().to_owned(),
            host: host.to_owned(),
            port: url.port_or_known_default(),
        })
    }
}

#[derive(Clone, Debug)]
enum UrlPart {
    Literal(String),
    Capture(usize),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    span: Option<String>,
    token: String,
    url: String,
}

impl<'de> Deserialize<'de> for Tracker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct TrackerVisitor;

        impl<'de> serde::de::Visitor<'de> for TrackerVisitor {
            type Value = Tracker;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list of tracker rules")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Tracker, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut rules = Vec::new();
                while let Some(raw) = seq.next_element::<RawRule>().map_err(|err| {
                    serde::de::Error::custom(format!("tracker[{}]: {err}", rules.len() + 1))
                })? {
                    let index = rules.len() + 1;
                    if index > MAX_RULES_PER_REPO {
                        return Err(serde::de::Error::custom(format!(
                            "tracker: too many rules (limit {MAX_RULES_PER_REPO})"
                        )));
                    }
                    let rule = Rule::compile(raw, index).map_err(serde::de::Error::custom)?;
                    rules.push(rule);
                }
                Ok(Tracker { rules })
            }
        }

        deserializer.deserialize_seq(TrackerVisitor)
    }
}

impl Rule {
    fn compile(raw: RawRule, index: usize) -> Result<Self, String> {
        let span = match raw.span {
            Some(pattern) => Some(
                compile_regex(&pattern).map_err(|err| format!("tracker[{index}].span: {err}"))?,
            ),
            None => None,
        };
        let token =
            compile_regex(&raw.token).map_err(|err| format!("tracker[{index}].token: {err}"))?;
        let (url, origin) = compile_url_template(&raw.url, &token)
            .map_err(|err| format!("tracker[{index}].url: {err}"))?;
        Ok(Self {
            span,
            token,
            url,
            origin,
        })
    }

    pub(crate) fn render_url(&self, captures: &Captures<'_>) -> Option<String> {
        let mut built = String::new();
        for part in &self.url {
            match part {
                UrlPart::Literal(lit) => {
                    if built.len() + lit.len() > MAX_RENDERED_URL_LEN {
                        return None;
                    }
                    built.push_str(lit);
                }
                UrlPart::Capture(idx) => {
                    let value = captures.get(*idx)?.as_str();
                    for chunk in utf8_percent_encode(value, CAPTURE_ENCODE) {
                        if built.len() + chunk.len() > MAX_RENDERED_URL_LEN {
                            return None;
                        }
                        built.push_str(chunk);
                    }
                }
            }
        }

        if built.contains(char::is_control) || has_dot_path_segment(&built) {
            return None;
        }
        let parsed = url::Url::parse(&built).ok()?;
        if Origin::from_url(&parsed).as_ref() != Some(&self.origin) {
            return None;
        }
        let href = parsed.as_str();
        if href.len() > MAX_RENDERED_URL_LEN {
            return None;
        }
        Some(href.to_owned())
    }
}

fn compile_regex(source: &str) -> Result<Regex, String> {
    if source.is_empty() {
        return Err("regex must not be empty".to_owned());
    }
    if source.len() > MAX_REGEX_SOURCE_LEN {
        return Err(format!("regex exceeds {MAX_REGEX_SOURCE_LEN} bytes"));
    }
    let hir = regex_syntax::parse(source).map_err(|err| flatten_regex_error(&err))?;
    if hir.properties().minimum_len() == Some(0) {
        return Err("regex must not match empty strings".to_owned());
    }
    RegexBuilder::new(source)
        .size_limit(MAX_REGEX_SIZE_LIMIT)
        .dfa_size_limit(MAX_REGEX_DFA_SIZE_LIMIT)
        .build()
        .map_err(|err| flatten_regex_error(&err))
}

fn flatten_regex_error(err: &impl std::fmt::Display) -> String {
    let text = err.to_string();
    text.lines()
        .find_map(|line| line.trim().strip_prefix("error: "))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("; ")
        })
}

fn compile_url_template(template: &str, token: &Regex) -> Result<(Vec<UrlPart>, Origin), String> {
    if template.is_empty() {
        return Err("URL template must not be empty".to_owned());
    }
    if template.len() > MAX_URL_TEMPLATE_LEN {
        return Err(format!("URL template exceeds {MAX_URL_TEMPLATE_LEN} bytes"));
    }
    if template.contains(char::is_control) {
        return Err("URL template must not contain control characters".to_owned());
    }

    let parts = parse_url_parts(template, token)?;
    let static_prefix = match parts.first() {
        Some(UrlPart::Literal(lit)) => lit.as_str(),
        _ => {
            return Err(
                "URL template must start with a fixed http:// or https:// origin".to_owned(),
            );
        }
    };

    let origin = validate_static_origin(static_prefix)?;

    let mut probe = String::new();
    for part in &parts {
        match part {
            UrlPart::Literal(lit) => probe.push_str(lit),
            UrlPart::Capture(_) => probe.push('x'),
        }
    }
    if has_dot_path_segment(&probe) {
        return Err("URL template path must not contain '.' or '..' segments".to_owned());
    }
    let parsed = url::Url::parse(&probe)
        .map_err(|err| format!("invalid URL template {template:?}: {err}"))?;
    if Origin::from_url(&parsed).as_ref() != Some(&origin) {
        return Err(format!(
            "URL template {template:?} must keep a fixed http:// or https:// origin without credentials"
        ));
    }

    Ok((parts, origin))
}

fn parse_url_parts(template: &str, token: &Regex) -> Result<Vec<UrlPart>, String> {
    let bytes = template.as_bytes();
    let mut parts = Vec::new();
    let mut literal_start = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        if i > literal_start {
            parts.push(UrlPart::Literal(template[literal_start..i].to_owned()));
        }
        let Some(&next) = bytes.get(i + 1) else {
            return Err("dangling '$' in URL template; expected $0-$9 or ${name}".to_owned());
        };
        if next.is_ascii_digit() {
            if bytes.get(i + 2).is_some_and(u8::is_ascii_digit) {
                return Err(
                    "multi-digit capture placeholders are not supported; use $0-$9 or ${name}"
                        .to_owned(),
                );
            }
            let index = (next - b'0') as usize;
            if index >= token.captures_len() {
                return Err(format!("capture group ${index} does not exist in token"));
            }
            parts.push(UrlPart::Capture(index));
            i += 2;
            literal_start = i;
        } else if next == b'{' {
            let rest = &template[i + 2..];
            let Some(close) = rest.find('}') else {
                return Err("unclosed '${' placeholder in URL template".to_owned());
            };
            let name = &rest[..close];
            if !is_valid_capture_name(name) {
                return Err(format!("invalid capture group name ${{{name}}}"));
            }
            let Some(index) = token
                .capture_names()
                .enumerate()
                .find_map(|(idx, cap)| (cap == Some(name)).then_some(idx))
            else {
                return Err(format!("capture group ${{{name}}} does not exist in token"));
            };
            parts.push(UrlPart::Capture(index));
            i += 2 + close + 1;
            literal_start = i;
        } else {
            return Err(format!(
                "invalid placeholder '${}' in URL template; expected $0-$9 or ${{name}}",
                template[i + 1..].chars().next().unwrap_or_default()
            ));
        }
    }

    if literal_start < template.len() {
        parts.push(UrlPart::Literal(template[literal_start..].to_owned()));
    }
    Ok(parts)
}

fn is_valid_capture_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Ensures the authority (scheme, host, optional port) is completely fixed
/// before the first capture placeholder.
fn validate_static_origin(static_prefix: &str) -> Result<Origin, String> {
    let Some(scheme_sep) = static_prefix.find("://") else {
        return Err("URL template must start with http:// or https://".to_owned());
    };
    let after_scheme = &static_prefix[scheme_sep + 3..];
    let Some(authority_end) = after_scheme.find(['/', '?', '#']) else {
        return Err(
            "URL template must fix the host and start the path (with '/') before any placeholder"
                .to_owned(),
        );
    };
    if after_scheme[..authority_end].contains('\\') {
        return Err("URL template authority must not contain '\\'".to_owned());
    }
    let parsed = url::Url::parse(static_prefix)
        .map_err(|err| format!("invalid URL template origin: {err}"))?;
    Origin::from_url(&parsed).ok_or_else(|| {
        "URL template must use an absolute http:// or https:// origin without credentials"
            .to_owned()
    })
}

/// Rejects `.` and `..` path segments before URL normalization can rewrite the path.
fn has_dot_path_segment(url: &str) -> bool {
    let Some(scheme_sep) = url.find("://") else {
        return true;
    };
    let after_scheme = &url[scheme_sep + 3..];
    let Some(path_start) = after_scheme.find('/') else {
        return false;
    };
    let rest = &after_scheme[path_start + 1..];
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    path.split('/').any(|seg| matches!(seg, "." | ".."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(span: Option<&str>, token: &str, url: &str) -> Result<Rule, String> {
        Rule::compile(
            RawRule {
                span: span.map(str::to_owned),
                token: token.to_owned(),
                url: url.to_owned(),
            },
            1,
        )
    }

    #[test]
    fn compiles_numbered_and_named_captures_and_encodes_values() {
        let rule = compile(
            None,
            r"BUG-(?P<id>[A-Za-z0-9/ ]+)",
            "https://bugs.example.org/items/${id}?raw=$0",
        )
        .unwrap();
        let caps = rule.token.captures("BUG-a/b c").unwrap();
        assert_eq!(
            rule.render_url(&caps).as_deref(),
            Some("https://bugs.example.org/items/a%2Fb%20c?raw=BUG-a%2Fb%20c")
        );
    }

    #[test]
    fn missing_optional_capture_and_dot_segments_fall_back_to_none() {
        let opt = compile(None, r"OPT-(?:([0-9]+)|only)", "https://example.org/o/$1").unwrap();
        assert_eq!(
            opt.render_url(&opt.token.captures("OPT-42").unwrap())
                .as_deref(),
            Some("https://example.org/o/42")
        );
        assert_eq!(
            opt.render_url(&opt.token.captures("OPT-only").unwrap()),
            None
        );

        let dot = compile(None, r"BAD-(\.\.?)", "https://example.org/items/$1/view").unwrap();
        assert_eq!(dot.render_url(&dot.token.captures("BAD-..").unwrap()), None);
        assert_eq!(dot.render_url(&dot.token.captures("BAD-.").unwrap()), None);
    }

    #[test]
    fn rejects_empty_matching_regexes_and_unsafe_templates() {
        for pat in ["", "a*", "^", r"\b", r"(?m)^", r"\B(?-u:\b)"] {
            let err = compile(None, pat, "https://example.org/$0").unwrap_err();
            assert!(
                err.contains("must not match empty") || err.contains("must not be empty"),
                "{pat:?} -> {err}"
            );
        }

        for url in [
            "",
            "$0",
            "/local/$0",
            "mailto:a@b/$0",
            "javascript:alert($0)",
            "https://$0.example.org/",
            "https://example.org$0",
            "https://example.org:$0/x",
            "https://user:pass@example.org/$0",
            "https://example.org/a/../$0",
            "https://example.org/$1",
            "https://example.org/$10",
            "https://example.org/${missing}",
            "https://example.org/$",
        ] {
            assert!(
                compile(None, r"x", url).is_err(),
                "expected error for URL template {url:?}"
            );
        }
    }
}
