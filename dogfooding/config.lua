-- Example configuration used for dogfooding at https://view.qaq.land.
-- Relative paths start at this file's directory; SIGHUP reloads everything except `server`.

server {
  -- overridden by -t; falls back to VIEW_DATABASE
  database = "view.db",
  -- overridden by -b
  bind = "127.0.0.1:3000",
  -- optional on-disk cache directory (omit to disable; dedicated writable dir per instance)
  -- cache_dir = "/var/cache/gitview",
  -- cache size limit in MiB (default 512)
  -- cache_max_mb = 512,
}

site {
  title = "gitview",
  description = "Personal projects and mirrors of software I use.",
  -- Markdown file shown below the repository list
  readme = "README.md",
  -- head_include = "head.html", -- raw HTML injected before </head> (e.g. analytics)
  -- Optional links shown in order in the homepage header (http/https, mailto, or /path).
  links = {
    { label = "source", url = "https://github.com/qaqland/gitview" },
  },
}

-- Repository names match `view-index -l`.
repo "gitview" {
  description = "Fast, read-only Git web interface powered by SQLite and Rust",
  -- branch name, refs/heads/NAME, or refs/tags/NAME
  default_ref = "main",
  tracker = github("qaqland/gitview"),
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
