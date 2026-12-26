-- Runs the user's file once. Rust decodes each block when it is declared, so
-- errors carry the caller's line and later changes to the table do not leak in.
local DSL = { server = true, site = true, repo = true }

return function(decode, load)
    local config = { repos = {} }
    local pending, order = {}, {}
    local loaded, loading = {}, {}

    -- `error` called through `pcall` yields the "file:line: " prefix of `level`.
    local function where(level)
        local _, prefix = pcall(error, "", level + 3)
        return prefix
    end

    local function check_list(list, what)
        if type(list) ~= "table" then
            return
        end
        local count = 0
        for key in next, list do
            if math.type(key) ~= "integer" or key < 1 then
                error(string.format("%s: expected a list, got key %s", what, tostring(key)), 0)
            end
            count = count + 1
        end
        for index = 1, count do
            if rawget(list, index) == nil then
                error(string.format("%s: sparse list, missing index %d", what, index), 0)
            end
        end
    end

    local function decoded(kind, value, what)
        if type(value) == "table" then
            check_list(rawget(value, "links"), what .. ".links")
        end
        local block, err = decode[kind](value)
        if block == nil then
            error(what .. ": " .. err, 0)
        end
        return block
    end

    local function block(kind)
        return function(value)
            if config[kind] ~= nil then
                error("duplicate " .. kind .. " block", 2)
            end
            local ok, result = pcall(decoded, kind, value, kind)
            if not ok then
                error(where(1) .. result, 0)
            end
            config[kind] = result
        end
    end

    local api = { server = block("server"), site = block("site") }

    function api.repo(name)
        if type(name) ~= "string" or name == "" then
            error("repository name must be a non-empty string", 2)
        end
        if config.repos[name] ~= nil or pending[name] ~= nil then
            error(string.format("duplicate repository %q", name), 2)
        end
        pending[name] = where(1)
        order[#order + 1] = name
        return function(value)
            if not pending[name] then
                error(string.format("duplicate repository %q", name), 2)
            end
            local ok, result = pcall(decoded, "repo", value, string.format("repo %q", name))
            if not ok then
                error(where(1) .. result, 0)
            end
            pending[name] = false
            config.repos[name] = result
        end
    end

    local env
    function api.require(name)
        if type(name) ~= "string" then
            error("module name must be a string", 2)
        end
        if loaded[name] ~= nil then
            return loaded[name]
        end
        if loading[name] then
            error(string.format("circular require %q", name), 2)
        end
        loading[name] = true
        local ok, value = pcall(load, env, name)
        if ok then
            ok, value = pcall(value)
        end
        loading[name] = nil
        if not ok then
            error(value, 0)
        end
        if value == nil then
            value = true
        end
        loaded[name] = value
        return value
    end

    local lookup = setmetatable(api, { __index = _G })
    env = setmetatable({}, {
        __index = lookup,
        __newindex = function(_, key)
            local hint = DSL[key] and string.format("call %s { ... } instead", key) or "declare it local"
            error(string.format("cannot assign global %s; %s", tostring(key), hint), 2)
        end,
        __metatable = false,
    })
    api._G = env

    load(env)()
    for _, name in ipairs(order) do
        if pending[name] then
            error(pending[name] .. string.format("repo %q is missing its configuration table", name), 0)
        end
    end
    return config
end
