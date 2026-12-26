-- Example configuration used for dogfooding at https://view.qaq.land.
-- Relative paths start at this file's directory; SIGHUP reloads everything except `server`.

server {
    database = "view.db",       -- overridden by -t; falls back to VIEW_DATABASE
    bind = "127.0.0.1:3000",    -- overridden by -b
}

site {
    title = "gitview",
    description = "Personal projects and mirrors of software I use.",
    readme = "README.md",       -- Markdown file shown below the repository list
    -- head_include = "head.html", -- raw HTML injected before </head> (e.g. analytics)
    highlight_size_limit = 64,  -- KiB; 0 disables, negative means unlimited
    -- Optional links shown in order in the homepage header (http/https, mailto, or /path).
    links = {
        { label = "source", url = "https://github.com/qaqland/gitview" },
    },
}

-- Repository names match `view-index -l`.
repo "gitview" {
    description = "Fast, read-only Git web interface powered by SQLite and Rust",
    default_ref = "main",       -- branch name, refs/heads/NAME, or refs/tags/NAME
    -- Optional links shown in order in the repository header.
    links = {
        { label = "issues", url = "https://github.com/qaqland/gitview/issues" },
    },
}

repo "linux" {
    description = "Linux kernel source tree",
    default_ref = "master",
    links = {
        { label = "homepage", url = "https://www.kernel.org/" },
        { label = "source", url = "https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git" },
    },
}
