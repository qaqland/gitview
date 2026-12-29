# ISSUE_AGENTS.md

Conventions for AI agents creating or updating GitHub issues in GitView.

## Workflow

- Check existing open and closed issues first.
- If an open issue already covers the same root cause or goal, add a concise
  comment with only new findings instead of opening a duplicate.
- Reference related issues (`#N`) when building on earlier work or splitting a
  follow-up.
- Verify file paths, symbols, and behavior against the current codebase before
  filing; do not copy external reports verbatim.
- When filing multiple issues (e.g. from a review), present the planned list
  (titles, labels, and related `#N`) for confirmation before creating them.

## Scope

- One root cause or independent change per issue.
- Skip pure stylistic preferences or unsupported platforms unless explicitly asked.

## Title & Labels

- Format: `<prefix>: <lowercase concise summary>` (no trailing period, no `[Bug]`
  or priority tags).
- Prefixes: `index`, `query`, `webui`, `utils`, `dogfooding`, `root`.
  For cross-component issues, use the primary owner and mention the rest in the body.
- Type label (pick one): `bug`, `feat`, `perf`, `chore`.
- Always add `agent` to issues created by an AI.
- Do not create new labels.

## Body

Write in concise technical English: 2–3 short paragraphs, no boilerplate headers
(`## Environment`, `## Expected`) and no filler checklists.

1. What and where: concrete symptom or cost, exact file path and symbol, and the
   version and commit where it was observed (e.g. v0.4.0 (3ae9f64), without
   backticks around commit hashes so GitHub links them).
2. Why or evidence: root cause, minimal repro, or measured numbers.
3. Direction (optional): brief fix idea, edge cases, trade-offs, and related `#N`.

## Example

Title: `webui: patch export corrupts files without trailing newline`
Labels: `bug`, `agent`

```markdown
In v0.4.0 (3ae9f64), `patch_text()` in `view-webui/src/data/git.rs` prepends
`line.origin()` for `=`, `>`, and `<`, even though libgit2 already includes
`\n\ No newline at end of file\n` in `line.content()`. Replaying exported
`.diff`/`.patch` files corrupts or rejects commits such as b42cd71 and 68aea91.

It also drops non-UTF-8 lines via `str::from_utf8(...).unwrap_or("")`, skips
non-UTF-8 paths in `collect_changed_paths()`, and omits binary patch payloads.

Only prepend `' '`, `'+'`, and `'-'`, keep raw bytes end-to-end, and add a
patch-replay test comparing Git tree IDs.
```
