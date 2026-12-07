use app::data::git::{PREVIEW_LIMIT, render_preview};

#[test]
fn plain_readme_is_escaped_not_rendered_as_markdown() {
    let html = render_preview(b"# <script>", "paths", "main", "docs/ReadMe").unwrap();
    assert_eq!(html, "<pre># &lt;script&gt;</pre>");
}

#[test]
fn binary_and_oversized_markdown_have_no_html_preview() {
    for bytes in [
        b"text\0".as_slice(),
        &[0xff],
        &vec![b'x'; PREVIEW_LIMIT + 1],
    ] {
        assert!(render_preview(bytes, "paths", "main", "docs/中文.md").is_none());
    }
}
