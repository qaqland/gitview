-- Built-in commit message tracker presets. Each function returns a list of
-- `{ span?, token, url }` rules validated and compiled by Rust.

local function reject_extra_args(name, expected, ...)
  if select("#", ...) > 0 then
    if expected == 0 then
      error(string.format("%s() takes no arguments", name), 3)
    elseif expected == 1 then
      error(string.format("%s() takes 1 argument", name), 3)
    else
      error(string.format("%s() takes %d arguments", name, expected), 3)
    end
  end
end

local function normalize_base_url(base, preset, require_path)
  if type(base) ~= "string" or base == "" then
    error(string.format("%s: expected a non-empty http(s) URL", preset), 3)
  end
  if base:find("[%c%s]") then
    error(string.format("%s: URL must not contain whitespace or control characters", preset), 3)
  end
  if base:find("[?#%$]") then
    error(string.format("%s: base URL must not contain a query, fragment or '$'", preset), 3)
  end
  local scheme, rest = base:match("^(https?)://(.+)$")
  if not scheme then
    error(string.format("%s: expected an http:// or https:// URL", preset), 3)
  end
  local authority, path = rest:match("^([^/]+)(.*)$")
  if not authority or authority:find("@", 1, true) or authority:find("\\", 1, true) then
    error(string.format("%s: invalid URL host or credentials not allowed", preset), 3)
  end
  path = path:gsub("/+$", "")
  if require_path and path == "" then
    error(string.format("%s: expected a project URL with a path", preset), 3)
  end
  return scheme .. "://" .. authority .. path
end

local presets = {}

function presets.github(repo, ...)
  reject_extra_args("github", 1, ...)
  if type(repo) ~= "string" then
    error('github: expected "OWNER/REPO"', 2)
  end
  local owner, name = repo:match("^([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)$")
  if not owner or owner == "." or owner == ".." or name == "." or name == ".." then
    error('github: expected "OWNER/REPO" with two valid path segments', 2)
  end
  local base = "https://github.com/" .. owner .. "/" .. name
  return {
    { token = [[#([0-9]+)]], url = base .. "/issues/$1" },
    { token = [[GH-([0-9]+)]], url = base .. "/issues/$1" },
  }
end

function presets.gitlab(base, ...)
  reject_extra_args("gitlab", 1, ...)
  base = normalize_base_url(base, "gitlab", true)
  return {
    { token = [[#([0-9]+)]], url = base .. "/-/issues/$1" },
    { token = [[!([0-9]+)]], url = base .. "/-/merge_requests/$1" },
  }
end

function presets.gitea(base, ...)
  reject_extra_args("gitea", 1, ...)
  base = normalize_base_url(base, "gitea", true)
  return {
    { token = [[#([0-9]+)]], url = base .. "/issues/$1" },
  }
end

function presets.sourcehut(base, ...)
  reject_extra_args("sourcehut", 1, ...)
  base = normalize_base_url(base, "sourcehut", true)
  return {
    { token = [[#([0-9]+)]], url = base .. "/$1" },
  }
end

function presets.bugzilla(base, ...)
  reject_extra_args("bugzilla", 1, ...)
  base = normalize_base_url(base, "bugzilla", false)
  return {
    { token = [[(?i)bug[ \t]+#?([0-9]+)]], url = base .. "/show_bug.cgi?id=$1" },
  }
end

function presets.debian(...)
  reject_extra_args("debian", 0, ...)
  return {
    {
      span = [[(?i)closes:[ \t]*#[0-9]+(?:[ \t]*(?:,|and)[ \t]*#[0-9]+)*]],
      token = [[#([0-9]+)]],
      url = "https://bugs.debian.org/$1",
    },
  }
end

function presets.launchpad(...)
  reject_extra_args("launchpad", 0, ...)
  return {
    {
      span = [[(?i)lp:[ \t]*#[0-9]+(?:[ \t]*(?:,|and)[ \t]*#[0-9]+)*]],
      token = [[#([0-9]+)]],
      url = "https://bugs.launchpad.net/bugs/$1",
    },
  }
end

function presets.jira(base, key, ...)
  reject_extra_args("jira", 2, ...)
  base = normalize_base_url(base, "jira", false)
  if type(key) ~= "string" or #key > 32 or not key:match("^[A-Z][A-Z0-9_]*$") then
    error('jira: expected an uppercase project key like "FOO"', 2)
  end
  return {
    { token = key .. "-([0-9]+)", url = base .. "/browse/" .. key .. "-$1" },
  }
end

function presets.redmine(base, ...)
  reject_extra_args("redmine", 1, ...)
  base = normalize_base_url(base, "redmine", false)
  return {
    { token = [[#([0-9]+)]], url = base .. "/issues/$1" },
  }
end

function presets.trac(base, ...)
  reject_extra_args("trac", 1, ...)
  base = normalize_base_url(base, "trac", false)
  return {
    { token = [[#([0-9]+)]], url = base .. "/ticket/$1" },
    { token = [[(?i)ticket:([0-9]+)]], url = base .. "/ticket/$1" },
  }
end

function presets.gerrit(base, ...)
  reject_extra_args("gerrit", 1, ...)
  base = normalize_base_url(base, "gerrit", false)
  return {
    {
      span = [[(?i:change-id:)[ \t]*I[0-9a-f]{40}]],
      token = [[I[0-9a-f]{40}]],
      url = base .. "/q/$0",
    },
  }
end

return presets
