use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, hash_map};
use std::fmt;
use std::sync::OnceLock;

use comrak::adapters::{SyntaxHighlightMeta, SyntaxHighlighterAdapter};
use syntect::highlighting::{Theme, ThemeSet};
use syntect::html::{
    ClassStyle, ClassedHTMLGenerator, css_for_theme_with_class_style, line_tokens_to_classed_spans,
};
use syntect::parsing::{ParseState, Scope, ScopeStack, ScopeStackOp, SyntaxSet};
use syntect::util::LinesWithEndings;

const THEME_NAME: &str = "InspiredGitHub";

/// Class style shared by blob highlighting and Markdown code fences,
/// so both are covered by `theme_css()`.
pub const CLASS_STYLE: ClassStyle = ClassStyle::SpacedPrefixed { prefix: "syn-" };

pub const MAX_HIGHLIGHT_LINE_CHARS: usize = 2000;
const MAX_MARKDOWN_BLOCK_BYTES: usize = 64 * 1024;

pub fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(|| {
        let _timer = crate::debug_timing::start("highlight.syntax_init");
        SyntaxSet::load_defaults_newlines()
    })
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        let _timer = crate::debug_timing::start("highlight.theme_init");
        ThemeSet::load_defaults().themes[THEME_NAME].clone()
    })
}

/// CSS rules for all syntect classes used in rendered pages; appended to the served stylesheet.
pub fn theme_css() -> &'static str {
    static CSS: OnceLock<String> = OnceLock::new();
    CSS.get_or_init(|| {
        let _timer = crate::debug_timing::start("highlight.css_init");
        css_for_theme_with_class_style(theme(), CLASS_STYLE).expect("default theme is valid")
    })
}

/// Thin `comrak` adapter reusing the shared `SyntaxSet` and guarding against
/// oversized or minified code fences.
pub struct MarkdownHighlighter;

pub fn comrak_adapter() -> &'static MarkdownHighlighter {
    &MarkdownHighlighter
}

/// Initializes syntax/theme tables ahead of the first request.
pub fn warmup() {
    let _ = theme_css();
    let _ = syntax_set();
}

/// Whether a blob of `size` bytes should be highlighted under the configured
/// `limit`: 0 disables highlighting, negative values always highlight.
pub fn within_size_limit(size: usize, limit: i64) -> bool {
    limit < 0 || (limit > 0 && size <= limit as usize)
}

fn line_too_long(line: &str) -> bool {
    line.len() > MAX_HIGHLIGHT_LINE_CHARS && line.chars().count() > MAX_HIGHLIGHT_LINE_CHARS
}

fn scope_open_tag(scope: Scope, cache: &mut HashMap<Scope, String>) -> Option<&str> {
    match cache.entry(scope) {
        hash_map::Entry::Occupied(entry) => Some(entry.into_mut()),
        hash_map::Entry::Vacant(entry) => {
            // A single push on empty input emits only syntect's opening tag.
            let ops = [(0, ScopeStackOp::Push(scope))];
            let (tag, _) =
                line_tokens_to_classed_spans("", &ops, CLASS_STYLE, &mut ScopeStack::new()).ok()?;
            Some(entry.insert(tag))
        }
    }
}

/// Highlight source code as per-line HTML fragments using CSS classes.
/// Returns None for unknown, plain-text, or long-line (e.g. minified) files
/// so callers fall back to escaped text.
pub fn highlight_lines(path: &str, lines: &[String]) -> Option<Vec<String>> {
    if lines.iter().any(|line| line_too_long(line)) {
        return None;
    }
    let set = syntax_set();
    let name = path.rsplit('/').next().unwrap_or(path);
    let syntax = set.find_syntax_by_extension(name).or_else(|| {
        name.rsplit_once('.')
            .and_then(|(_, ext)| set.find_syntax_by_extension(ext))
    })?;
    if syntax.name == "Plain Text" {
        return None;
    }
    // Each line renders in its own `<td>`, so every line must be self-contained:
    // reopen active scopes from prior lines and close remaining open spans at line end.
    let mut parse_state = ParseState::new(syntax);
    let mut scope_stack = ScopeStack::new();
    let mut open_tags = HashMap::new();
    let mut text = String::new();
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        text.clear();
        text.push_str(line);
        text.push('\n');
        let ops = parse_state.parse_line(&text, set).ok()?;
        // Parse the newline, but render only the source text. On an empty line
        // all operations are trailing and only affect the next line's scopes.
        let (visible, trailing) = ops.split_at(ops.partition_point(|(i, _)| *i < line.len()));
        let (leading, inline) = visible.split_at(visible.partition_point(|(i, _)| *i == 0));
        // Apply changes at byte zero before reopening spans so scopes that end
        // here don't leave empty tags in the new cell.
        for (_, op) in leading {
            scope_stack.apply(op).ok()?;
        }
        let mut html = String::new();
        if !line.is_empty() {
            html.reserve(line.len() + scope_stack.len() * 32);
            for &scope in scope_stack.as_slice() {
                html.push_str(scope_open_tag(scope, &mut open_tags)?);
            }
            let (spans, _) =
                line_tokens_to_classed_spans(line, inline, CLASS_STYLE, &mut scope_stack).ok()?;
            html.push_str(&spans);
            for _ in 0..scope_stack.len() {
                html.push_str("</span>");
            }
        }
        for (_, op) in trailing {
            scope_stack.apply(op).ok()?;
        }
        out.push(html);
    }
    Some(out)
}

fn highlight_block(lang: &str, code: &str) -> Option<String> {
    if code.len() > MAX_MARKDOWN_BLOCK_BYTES || code.lines().any(line_too_long) {
        return None;
    }
    let set = syntax_set();
    let lang = lang.split_once(',').map_or(lang, |(left, _)| left).trim();
    if lang.is_empty() {
        return None;
    }
    let syntax = set
        .find_syntax_by_token(lang)
        .or_else(|| set.find_syntax_by_first_line(code))?;
    if syntax.name == "Plain Text" {
        return None;
    }
    let mut generator = ClassedHTMLGenerator::new_with_class_style(syntax, set, CLASS_STYLE);
    for line in LinesWithEndings::from(code) {
        generator
            .parse_html_for_line_which_includes_newline(line)
            .ok()?;
    }
    Some(generator.finalize())
}

impl SyntaxHighlighterAdapter for MarkdownHighlighter {
    fn write_highlighted(
        &self,
        output: &mut dyn fmt::Write,
        highlight: &SyntaxHighlightMeta<'_>,
    ) -> fmt::Result {
        if let Some(html) = highlight_block(highlight.lang, highlight.code) {
            output.write_str(&html)
        } else {
            comrak::html::escape(output, highlight.code)
        }
    }

    fn write_pre_tag(
        &self,
        output: &mut dyn fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        mut attributes: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        match attributes.entry("class") {
            Entry::Occupied(mut entry) => entry
                .get_mut()
                .to_mut()
                .insert_str(0, "syntax-highlighting "),
            Entry::Vacant(entry) => {
                entry.insert("syntax-highlighting".into());
            }
        }
        comrak::html::write_opening_tag(output, "pre", attributes)
    }

    fn write_code_tag(
        &self,
        output: &mut dyn fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        comrak::html::write_opening_tag(output, "code", attributes)
    }
}
