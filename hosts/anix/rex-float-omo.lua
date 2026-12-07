-- Float OMO slim subagent panes in Rex and give them human labels.
--
-- OMO's Rex backend creates panes with an `omosc:<pid>:<session>` label.  The
-- label is OMO's sweep marker on multiplexers that support it; Rex does not
-- expose a title sweep and OMO closes panes by block id, so keeping the
-- original marker in `state` is enough for cleanup.  The visible label becomes
-- `<agent> | <session title>`, and title changes keep it current.
--
-- A pane keeps its marker until a real agent is known, so a failed session API
-- never leaves a permanent `agent | ...` label.  Retries are throttled to one
-- per scan interval.
--
-- Run with: rex do --all /etc/rex/float-omo.lua

local BOUNDS = { 0.6801245027141826, 0.051070549481129324, 0.30796722082409145, 0.9489294505188707 }
local LABEL_LIMIT = 120 -- bytes; Rex rejects labels over 128 characters
local AGENT_RETRY_SECONDS = 5
local state = {}
local agents = {}

local function log(message)
  print("rex-float-omo: " .. message)
end

local function strip_oc(title)
  if type(title) ~= "string" then
    return ""
  end
  title = title:gsub("^OC%s*|%s*", "")
  return (title:gsub("%s+$", ""))
end

local function session_info(child)
  local cached = agents[child]

  local result = rex.exec {
    "@timeout@",
    "5s",
    "@opencode@",
    "api",
    "get",
    "/api/session/" .. child,
  }
  if not result or not result.ok or result.code ~= 0 or not result.stdout or result.stdout == "" then
    return cached, nil
  end

  local decoded = rex.json.decode(result.stdout)
  local data = decoded and decoded.data
  if not data then
    return cached, nil
  end

  local agent = data.agent
  local title = strip_oc(data.title)
  if type(agent) == "string" and agent ~= "" then
    agents[child] = agent
    return agent, title
  end
  return cached, title
end

-- Rex rejects labels with control characters, so replace them with spaces and
-- collapse the result before building one.
local function clean_part(value)
  if type(value) ~= "string" then
    return ""
  end
  value = value:gsub("%c", " ")
  value = value:gsub("%s+", " ")
  return (value:gsub("^%s+", ""):gsub("%s+$", ""))
end

-- Cut at a UTF-8 boundary so a byte cap cannot corrupt a multi-byte title.
local function truncate_utf8(value, limit)
  if #value <= limit then
    return value
  end
  local cut = limit
  while cut > 0 do
    local next_byte = value:byte(cut + 1)
    if not next_byte or next_byte < 0x80 or next_byte > 0xBF then
      break
    end
    cut = cut - 1
  end
  return (value:sub(1, cut):gsub("%s+$", ""))
end

local function make_label(agent, title)
  agent = clean_part(agent)
  title = clean_part(title)
  local label
  if agent ~= "" and title ~= "" then
    label = agent .. " | " .. title
  elseif title ~= "" then
    label = title
  elseif agent ~= "" then
    label = agent
  else
    return nil
  end
  label = truncate_utf8(label, LABEL_LIMIT)
  if label == "" then
    return nil
  end
  return label
end

local function set_label(session_id, block_id, label)
  if not label or label == "" then
    return false
  end
  local ok, result, err = pcall(rex.call, "session.set_block_label", {
    session_id = session_id,
    block_id = block_id,
    label = label,
  })
  if not ok then
    log("label " .. block_id .. ": " .. tostring(result))
    return false
  end
  if not result then
    log("label " .. block_id .. ": " .. tostring(err))
    return false
  end
  return true
end

local function terminal_title(session_id, block_id)
  local result = rex.call("block.method", {
    session_id = session_id,
    block_id = block_id,
    method = "title",
  })
  return result and strip_oc(result.title) or ""
end

local function float_block(session_id, block_id)
  local ok, result, err = pcall(rex.call, "session.float_block", {
    session_id = session_id,
    block_id = block_id,
    bounds = BOUNDS,
  })
  if not ok then
    log("float " .. block_id .. ": " .. tostring(result))
    return false
  end
  if not result then
    log("float " .. block_id .. ": " .. tostring(err))
    return false
  end
  return true
end

local function agent_missing(agent)
  -- Never store a placeholder: nil means the real agent is still unknown.
  return agent == nil or agent == ""
end

local function label_tracked(block_id, tracked, title)
  if agent_missing(tracked.agent) then
    return false
  end
  if title and title ~= "" then
    tracked.title = title
  end
  local label = make_label(tracked.agent, tracked.title)
  if not label then
    return false
  end
  return set_label(tracked.session_id, block_id, label)
end

local function ensure_agent(tracked)
  if not agent_missing(tracked.agent) then
    return tracked.agent
  end

  -- One lookup per scan interval, whether the trigger was a title event or
  -- the periodic scan, so a permanently failing API cannot spin.
  local now = os.time()
  if tracked.agent_retry_at and now < tracked.agent_retry_at then
    return nil
  end
  tracked.agent_retry_at = now + AGENT_RETRY_SECONDS

  local agent, title = session_info(tracked.child)
  if title and title ~= "" and (not tracked.title or tracked.title == "") then
    tracked.title = title
  end
  if agent_missing(agent) then
    return nil
  end
  tracked.agent = agent
  return agent
end

local function adopt(session_id, block_id, original, floating)
  if type(original) ~= "string" or not original:match("^omosc:") then
    return
  end
  local child = original:match("^omosc:%d+:(%S+)$")
  if not child then
    return
  end

  local tracked = state[block_id]
  if tracked then
    if not floating and not tracked.floating then
      if float_block(tracked.session_id, block_id) then
        tracked.floating = true
      end
    end
    -- Keep retrying at scan cadence; the marker stays until an agent is
    -- known, so this branch runs again on the next scan.
    if ensure_agent(tracked) then
      label_tracked(block_id, tracked)
    end
    return
  end

  local agent, title = session_info(child)
  if not title or title == "" then
    title = terminal_title(session_id, block_id)
  end

  tracked = {
    session_id = session_id,
    child = child,
    original = original,
    floating = floating,
    agent = agent ~= nil and agent ~= "" and agent or nil,
    title = title ~= "" and title or nil,
  }
  if agent_missing(tracked.agent) then
    -- The first lookup already failed; wait one interval before retrying.
    tracked.agent_retry_at = os.time() + AGENT_RETRY_SECONDS
  end
  state[block_id] = tracked

  if not floating then
    if float_block(session_id, block_id) then
      tracked.floating = true
    end
  end

  if agent_missing(tracked.agent) then
    log("adopted " .. block_id .. " waiting for agent")
    return
  end

  local label = make_label(tracked.agent, tracked.title)
  if set_label(session_id, block_id, label) then
    log("adopted " .. block_id .. " as " .. label)
  else
    log("adopted " .. block_id .. " label pending")
  end
end

local function block_created(ctx, ev)
  local session_id = ev.session_id or ctx.session_id
  local block_id = ev.block_id
  if not session_id or not block_id then
    return
  end
  local described = rex.call("session.describe_block", {
    session_id = session_id,
    block_id = block_id,
  })
  local block = described and described.block
  if not block then
    return
  end
  adopt(session_id, block_id, block.label, false)
end

local function title_changed(ctx, ev)
  local block_id = ev.block_id
  local tracked = block_id and state[block_id]
  if not tracked then
    return
  end
  local title = strip_oc(ev.title)
  if title == "" then
    return
  end
  tracked.title = title
  if not ensure_agent(tracked) then
    return
  end
  label_tracked(block_id, tracked, title)
end

local function block_closed(ctx, ev)
  if ev.block_id then
    state[ev.block_id] = nil
  end
end

local function scan()
  local listed = rex.call("session.list", {})
  for _, session in ipairs(listed and listed.sessions or {}) do
    local view = rex.call("session.view", { session_id = session.session_id })
    for _, window in ipairs(view and view.windows or {}) do
      for _, layer in ipairs(window.layers or {}) do
        for _, block in ipairs(layer.blocks or {}) do
          if block.label and block.label:match("^omosc:") then
            adopt(session.session_id, block.block_id, block.label, layer.kind == "floating")
          end
        end
      end
    end
  end
end

local function guarded(name, fn)
  return function(ctx, ev)
    local ok, err = pcall(fn, ctx, ev)
    if not ok then
      log(name .. ": " .. tostring(err))
    end
  end
end

local function scan_again()
  local ok, err = pcall(scan)
  if not ok then
    log("scan: " .. tostring(err))
  end
end

rex.on("block_created", guarded("block_created", block_created))
rex.on("terminal.title_changed", guarded("title_changed", title_changed))
rex.on("block_closed", guarded("block_closed", block_closed))

-- The first scan must run inside the event loop; calling session APIs at the
-- top level can silently return nothing before the script is connected.  The
-- periodic scan also adopts panes whose label arrives after block_created.
rex.after(0.1, scan_again)
rex.every(5, scan_again)
