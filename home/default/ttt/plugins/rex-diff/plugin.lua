local ttt = require("ttt")
local fs = require("ttt.fs")
local json = require("ttt.json")
local sys = require("ttt.system")

-- The tree hands each git diff to this window's request file. Handing the
-- patch text to ttt's own diff view keeps real hunk line numbers and the
-- user's split, context, wrapping, and highlight preferences; rebuilding two
-- buffers here would re-diff the hunks and could hide a moved line.
local last
local last_text
local warned

local MAX_PATCH = 2 * 1024 * 1024
local FALLBACK_TTL = 60
local RPC_ENDPOINT = "unix:~/.cache/anix/ttt/rex-diff/rpc.sock"
local RPC_RETRY_MS = 1000

local function warn(message)
  if warned == message then
    return
  end
  warned = message
  ttt.log("warn", "rex-diff: " .. message)
end

local function open_diff(title, path, patch)
  if type(ttt.open_diff) ~= "function" then
    return false, "ttt.open_diff is missing"
  end
  local opened, err = pcall(ttt.open_diff, title, {}, {}, path, false, patch)
  if not opened then
    return false, "open_diff: " .. tostring(err)
  end
  return true
end

-- One-shot: a request is consumed the first time it decodes, whether or not it
-- can be rendered, so a bad or unapproved request cannot spin this timer.
local function consume(file, text)
  if fs.read(file) ~= text then
    return
  end
  local ok, err = fs.write(file, "")
  if not ok then
    warn("could not clear the request: " .. tostring(err))
  end
end

-- Legacy frex fallback: $TMPDIR/ttt-diff-request.json, also used for rollback.
local function poll_legacy()
  local dir = sys.env("TMPDIR")
  if not dir or dir == "" then
    return
  end
  local file = dir .. "/ttt-diff-request.json"
  if not fs.exists(file) then
    return
  end
  local text = fs.read(file)
  if not text or text == "" then
    return
  end
  -- Skip before decoding when the file did not change: a failed clear must
  -- not re-read and re-parse the same patch five times a second.
  if text == last_text then
    return
  end
  local ok, request = pcall(json.decode, text)
  if not ok or type(request) ~= "table" or not request.id then
    return
  end
  last_text = text
  if request.id == last then
    return
  end
  last = request.id
  consume(file, text)
  if type(request.patch) ~= "string" or request.patch == "" then
    return
  end
  if #request.patch > MAX_PATCH then
    warn("diff is too large for the diff view")
    return
  end
  if type(request.id) == "number" and request.id / 1e9 < os.time() - 600 then
    return
  end
  local path = type(request.path) == "string" and request.path or ""
  local title = type(request.title) == "string" and request.title or "diff"
  local opened, err = open_diff(title, path, request.patch)
  if not opened then
    warn(err)
  end
end

local function safe_id(id)
  return type(id) == "string" and #id > 0 and #id <= 80 and id:match("^[%w_%-]+$") ~= nil
end

local function runtime_dir()
  local dir = sys.env("TMPDIR")
  if type(dir) ~= "string" or dir == "" then
    return nil
  end
  return dir
end

----------------------------------------------------------------------------
-- RPC client: ttt dials the Rust listener and handles open_diff requests.
----------------------------------------------------------------------------

local rpc_connect
local rpc_conn
local rpc_connecting = false
local rpc_reconnect_scheduled = false
local rpc_enabled = false
local connect_rpc

local function schedule_reconnect()
  if not rpc_enabled or rpc_reconnect_scheduled then
    return
  end
  if type(ttt.set_timeout) ~= "function" then
    return
  end
  rpc_reconnect_scheduled = true
  local ok = pcall(ttt.set_timeout, RPC_RETRY_MS, function()
    rpc_reconnect_scheduled = false
    if connect_rpc then
      connect_rpc()
    end
  end)
  if not ok then
    rpc_reconnect_scheduled = false
  end
end

local function handle_open_diff(params)
  if type(params) ~= "table" then
    error("open_diff params must be a table")
  end
  if not safe_id(params.id) then
    error("invalid open_diff id")
  end
  if type(params.patch) ~= "string" or params.patch == "" then
    error("invalid open_diff patch")
  end
  if #params.patch > MAX_PATCH then
    error("diff is too large for the diff view")
  end
  local path = type(params.path) == "string" and params.path or ""
  local title = type(params.title) == "string" and params.title ~= "" and params.title or "diff"
  local opened, err = open_diff(title, path, params.patch)
  if not opened then
    error(err)
  end
  return { ok = true }
end

local function on_rpc_request(method, params)
  if method == "open_diff" then
    return handle_open_diff(params)
  end
  error("unknown method: " .. tostring(method))
end

local function on_rpc_connect(conn, err)
  rpc_connecting = false
  if conn then
    rpc_conn = conn
    local dir = runtime_dir()
    if dir then
      local ok, notify_err = conn:notify("hello", { tmpdir = dir })
      if not ok then
        warn("rpc hello: " .. tostring(notify_err))
      end
    end
  else
    rpc_conn = nil
    if err then
      warn("rpc connect: " .. tostring(err))
    end
    schedule_reconnect()
  end
end

connect_rpc = function()
  if not rpc_enabled or rpc_conn or rpc_connecting then
    return
  end
  if not runtime_dir() then
    return
  end
  rpc_connecting = true
  local ok, err = pcall(rpc_connect, RPC_ENDPOINT, {
    on_request = on_rpc_request,
    on_close = function(reason)
      rpc_conn = nil
      rpc_connecting = false
      if reason then
        warn("rpc closed: " .. tostring(reason))
      end
      schedule_reconnect()
    end,
  }, on_rpc_connect)
  if not ok then
    rpc_connecting = false
    rpc_enabled = false
    warn("rpc unavailable: " .. tostring(err))
  end
end

do
  local ok, module = pcall(require, "ttt.rpc")
  if ok and type(module) == "table" and type(module.connect) == "function" then
    rpc_connect = module.connect
    rpc_enabled = true
  end
end

if rpc_enabled then
  connect_rpc()
end

----------------------------------------------------------------------------
-- Atomic request-file fallback: runtime_dir/rex-diff/<id>.req and <id>.ack.
----------------------------------------------------------------------------

local seen_fallback = {}

local function handle_fallback(id, request_path, dir)
  if seen_fallback[id] then
    return
  end
  local ack_path = dir .. "/" .. id .. ".ack"
  if fs.exists(ack_path) then
    seen_fallback[id] = true
    return
  end
  local text = fs.read(request_path)
  if type(text) ~= "string" or text == "" then
    return
  end
  seen_fallback[id] = true
  local ok, request = pcall(json.decode, text)
  if not ok or type(request) ~= "table" then
    return
  end
  if type(request.id) ~= "string" or request.id ~= id or not safe_id(request.id) then
    return
  end
  if type(request.ts) ~= "number" then
    return
  end
  local now = os.time()
  if request.ts > now + 5 or now - request.ts > FALLBACK_TTL then
    return
  end
  if type(request.patch) ~= "string" or request.patch == "" or #request.patch > MAX_PATCH then
    return
  end
  local path = type(request.path) == "string" and request.path or ""
  local title = type(request.title) == "string" and request.title ~= "" and request.title or "diff"
  local opened, err = open_diff(title, path, request.patch)
  if not opened then
    warn(err)
    return
  end
  local wrote, write_err = fs.write(ack_path, "")
  if not wrote then
    warn("could not write diff ack: " .. tostring(write_err))
  end
end

local function poll_fallback()
  local dir = runtime_dir()
  if not dir then
    return
  end
  local rexdir = dir .. "/rex-diff"
  local ok, entries = pcall(fs.list, rexdir)
  if not ok or type(entries) ~= "table" then
    return
  end
  local names = {}
  for _, entry in ipairs(entries) do
    if type(entry) == "table" and entry.is_dir ~= true and type(entry.name) == "string" then
      local id = entry.name:match("^([%w_%-]+)%.req$")
      if id and #id <= 80 then
        names[#names + 1] = id
      end
    end
  end
  table.sort(names)
  local present = {}
  for _, id in ipairs(names) do
    present[id] = true
    handle_fallback(id, rexdir .. "/" .. id .. ".req", rexdir)
  end
  for id in pairs(seen_fallback) do
    if not present[id] then
      seen_fallback[id] = nil
    end
  end
end

local function poll()
  poll_legacy()
  poll_fallback()
end

ttt.set_interval(200, poll)
