use crate::url::{decode, path_route};

pub const PREVIEW_LIMIT: usize = 256 * 1024;

struct HeadingIds(std::sync::Mutex<comrak::Anchorizer>);

impl comrak::adapters::HeadingAdapter for HeadingIds {
    fn enter(
        &self,
        output: &mut dyn std::fmt::Write,
        heading: &comrak::adapters::HeadingMeta,
        _sourcepos: Option<comrak::nodes::Sourcepos>,
    ) -> std::fmt::Result {
        let mut id = self.0.lock().unwrap().anchorize(&heading.content);
        if id.is_empty() {
            id = "section".to_string();
        }
        write!(output, "<h{} id=\"{}\">", heading.level, id)
    }

    fn exit(
        &self,
        output: &mut dyn std::fmt::Write,
        heading: &comrak::adapters::HeadingMeta,
    ) -> std::fmt::Result {
        write!(output, "</h{}>", heading.level)
    }
}

pub fn is_markdown(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
    })
}

pub fn is_preview_path(path: &str) -> bool {
    is_markdown(path)
        || path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("README"))
}

pub fn can_preview(bytes: &[u8], path: &str) -> bool {
    is_preview_path(path)
        && bytes.len() <= PREVIEW_LIMIT
        && !bytes.contains(&0)
        && std::str::from_utf8(bytes).is_ok()
}

pub fn render_preview(bytes: &[u8], repo: &str, rev: &str, path: &str) -> Option<String> {
    if !can_preview(bytes, path) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some(if is_markdown(path) {
        render_markdown(text, repo, rev, path)
    } else {
        format!("<pre>{}</pre>", html_escape::encode_text(text))
    })
}

pub fn render_markdown(markdown: &str, repo: &str, rev: &str, path: &str) -> String {
    let rendered = format_markdown(markdown);
    let repo = repo.to_string();
    let rev = rev.to_string();
    let mut base = url::Url::parse("https://repository.invalid/").unwrap();
    base.path_segments_mut().unwrap().extend(path.split('/'));
    let mut cleaner = ammonia::Builder::default();
    cleaner.add_generic_attributes(&["id", "class"]);
    cleaner.id_prefix(Some("readme-"));
    cleaner.attribute_filter(move |element, attribute, value| {
        if !matches!((element, attribute), ("a", "href") | ("img", "src")) {
            return Some(value.into());
        }
        if let Some(fragment) = value.strip_prefix('#') {
            return Some(format!("#readme-{fragment}").into());
        }
        if value.starts_with("//") || url::Url::parse(value).is_ok() {
            return Some(value.into());
        }
        let resolved = base.join(value).ok()?;
        let path = decode(resolved.path())?;
        let target_path = path.trim_matches('/');
        let line_fragment = resolved.fragment().is_some_and(|fragment| {
            fragment
                .strip_prefix('L')
                .is_some_and(|line| !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()))
        });
        let op = if element == "img" {
            "raw"
        } else if is_preview_path(target_path) && !line_fragment {
            "preview"
        } else {
            "blob"
        };
        // Directory links use the blob route; the blob handler redirects them to tree.
        let mut href = path_route(&repo, op, &rev, target_path);
        if resolved.path() == base.path()
            && element == "a"
            && resolved.fragment().is_some()
            && !line_fragment
        {
            href = String::new();
            href.push_str("#readme-");
            href.push_str(resolved.fragment().unwrap());
        } else if let Some(fragment) = resolved.fragment() {
            href.push('#');
            if element == "a" && is_markdown(&path) && !line_fragment {
                href.push_str("readme-");
            }
            href.push_str(fragment);
        }
        Some(href.into())
    });
    add_external_link_targets(&cleaner.clean(&rendered).to_string())
}

/// Markdown for a configured local file: relative links are left untouched.
pub fn render_markdown_document(markdown: &str) -> String {
    let rendered = format_markdown(markdown);
    let mut cleaner = ammonia::Builder::default();
    cleaner.add_generic_attributes(&["id", "class"]);
    cleaner.id_prefix(Some("readme-"));
    cleaner.attribute_filter(|_element, attribute, value| {
        if attribute == "href"
            && let Some(fragment) = value.strip_prefix('#')
        {
            return Some(format!("#readme-{fragment}").into());
        }
        Some(value.into())
    });
    add_external_link_targets(&cleaner.clean(&rendered).to_string())
}

fn format_markdown(markdown: &str) -> String {
    let mut options = comrak::Options::default();
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.autolink = true;
    options.extension.tasklist = true;
    options.extension.footnotes = true;
    options.parse.smart = true;
    // Raw HTML passes through and is sanitized by ammonia below.
    options.render.r#unsafe = true;
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, markdown, &options);
    // Render soft line breaks as spaces so wrapped lines join in the HTML output.
    for node in root.descendants() {
        let mut data = node.data.borrow_mut();
        if matches!(data.value, comrak::nodes::NodeValue::SoftBreak) {
            data.value = comrak::nodes::NodeValue::Text(" ".into());
        }
    }
    let headings = HeadingIds(std::sync::Mutex::new(comrak::Anchorizer::new()));
    let mut plugins = comrak::options::Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(crate::highlight::comrak_adapter());
    plugins.render.heading_adapter = Some(&headings);
    let mut rendered = String::new();
    comrak::format_html_with_plugins(root, &options, &mut rendered, &plugins)
        .expect("rendering to a String cannot fail");
    rendered
}

fn add_external_link_targets(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest.find("<a ") {
        out.push_str(&rest[..pos]);
        let tag_start = &rest[pos..];
        let Some(end) = find_tag_end(tag_start) else {
            out.push_str(tag_start);
            return out;
        };
        let tag = &tag_start[..end];
        out.push_str(tag);
        if is_external_anchor_tag(tag) {
            out.push_str(" target=\"_blank\"");
        }
        out.push('>');
        rest = &tag_start[end + 1..];
    }
    out.push_str(rest);
    out
}

fn find_tag_end(tag_start: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (idx, b) in tag_start.bytes().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b'>' if !in_quotes => return Some(idx),
            _ => {}
        }
    }
    None
}

fn is_external_anchor_tag(tag: &str) -> bool {
    let Some(pos) = tag.find(" href=\"") else {
        return false;
    };
    let href = &tag[pos + " href=\"".len()..];
    let Some(end) = href.find('"') else {
        return false;
    };
    let url = &href[..end];
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("//")
}

#[cfg(test)]
mod tests {
    use super::render_markdown;

    #[test]
    fn readme_links_anchors_and_html_stay_in_their_context() {
        let html = render_markdown(
            "# Usage\n\n[Self](README.md#usage) [Doc](guide.md) [Root](/LICENSE) [Directory](../src/)\n\n![Image](../image.png)\n\nText[^note].\n\n[^note]: A note.\n\n## Usage\n\n<span id=\"content\">Safe anchor</span><a href=\"javascript:alert(1)\">Unsafe link</a><script>alert(1)</script>",
            "repo space",
            "feature:login",
            "docs/README.md",
        );
        assert!(html.contains("href=\"#readme-usage\""));
        assert!(html.contains("id=\"readme-usage-1\""));
        assert!(html.contains("href=\"/repo%20space/-/preview/feature:login/docs/guide.md\""));
        assert!(html.contains("href=\"/repo%20space/-/blob/feature:login/LICENSE\""));
        assert!(html.contains("href=\"/repo%20space/-/blob/feature:login/src\""));
        assert!(html.contains("src=\"/repo%20space/-/raw/feature:login/image.png\""));
        assert!(html.contains("href=\"#readme-fn-note\""));
        assert!(html.contains("id=\"readme-fn-note\""));
        assert!(html.contains("id=\"readme-content\""));
        assert!(!html.contains("id=\"content\""));
        assert!(!html.contains("javascript:"));
        assert!(!html.contains("<script>"));
    }
}
