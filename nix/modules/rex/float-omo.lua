-- Float OMO slim subagent panes in Rex, minimize them into the bottom strip,
-- and give them human labels.
--
-- OMO's Rex backend creates panes with an `omosc:<pid>:<session>` label.  The
-- label is OMO's sweep marker on multiplexers that support it; Rex does not
-- expose a title sweep and OMO closes panes by block id, so keeping the
-- original marker in `state` is enough for cleanup.  The visible label becomes
-- `<agent> | <session title>`, and title changes keep it current.
--
-- A pane keeps its marker until a real agent is known, so a failed session API
-- never leaves a permanent `agent | ...` label.  Retries are throttled to one
-- per pane per scan interval, and a scan resolves at most one pane per tick so
-- an OpenCode outage cannot stall the event loop.
--
-- Run with: rex do --all --autostart=false /etc/rex/float-omo.lua

local BOUNDS = { 0.6801245027141826, 0.051070549481129324, 0.30796722082409145, 0.9489294505188707 }
local LABEL_LIMIT = 120 -- bytes; Rex rejects labels over 128 characters
local AGENT_RETRY_SECONDS = 5
local state = {}
local agents = {}

-- Panes waiting for an agent lookup, resolved round-robin by scan ticks.
local pending = {}
local pending_set = {}
local scanning = false

local function log(message)
  print("rex-float-omo: " .. message)
end

local function pending_remove(block_id)
  if not pending_set[block_id] then
    return
  end
  pending_set[block_id] = nil
  for i = #pending, 1, -1 do
    if pending[i] == block_id then
      table.remove(pending, i)
    end
  end
end

local function pending_add(block_id)
  if pending_set[block_id] then
    return
  end
  pending_set[block_id] = true
  pending[#pending + 1] = block_id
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
    "2s",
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
    return nil
  end
  if not result then
    log("float " .. block_id .. ": " .. tostring(err))
    return nil
  end
  return result.layer_id
end

-- A minimized floating layer collapses into the window's bottom strip instead
-- of covering the layout. Minimize only when this daemon floats a pane: a
-- layer that is already floating came from the person or a previous run, and
-- they may have expanded it on purpose.
local function minimize_layer(session_id, layer_id)
  if not layer_id then
    return
  end
  local ok, result, err = pcall(rex.call, "session.set_layer_state", {
    session_id = session_id,
    layer_id = layer_id,
    state = "minimized",
  })
  if not ok then
    log("minimize " .. layer_id .. ": " .. tostring(result))
  elseif not result then
    log("minimize " .. layer_id .. ": " .. tostring(err))
  end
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
    tracked.title_provisional = nil
  end
  local label = make_label(tracked.agent, tracked.title)
  if not label then
    return false
  end
  return set_label(tracked.session_id, block_id, label)
end

-- One retry per pane per interval, whether the trigger was a title event or
-- the periodic scan, so a permanently failing API cannot spin.
local function lookup_agent(tracked)
  local agent, title = session_info(tracked.child)
  -- The terminal title is only a stand-in while the agent is unknown; once
  -- the session API answers, its title wins, as it did when adoption looked
  -- up immediately.
  if title and title ~= "" and (not tracked.title or tracked.title == "" or tracked.title_provisional) then
    tracked.title = title
    tracked.title_provisional = nil
  end
  if agent_missing(agent) then
    return nil
  end
  tracked.agent = agent
  return agent
end

local function ensure_agent(block_id, tracked)
  if not agent_missing(tracked.agent) then
    pending_remove(block_id)
    return tracked.agent
  end
  pending_add(block_id)
  if scanning then
    -- The scan pass only queues; lookup_one spends the tick's single lookup.
    return nil
  end

  local now = os.time()
  if tracked.agent_retry_at and now < tracked.agent_retry_at then
    return nil
  end
  tracked.agent_retry_at = now + AGENT_RETRY_SECONDS

  local agent = lookup_agent(tracked)
  if agent then
    pending_remove(block_id)
  end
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
      local layer = float_block(tracked.session_id, block_id)
      if layer then
        tracked.floating = true
        tracked.layer_id = layer
        minimize_layer(tracked.session_id, layer)
      end
    end
    -- Keep retrying at scan cadence; the marker stays until an agent is
    -- known, so this branch runs again on the next scan.
    if ensure_agent(block_id, tracked) then
      label_tracked(block_id, tracked)
    end
    return
  end

  tracked = {
    session_id = session_id,
    child = child,
    original = original,
    floating = floating,
  }
  state[block_id] = tracked

  if not floating then
    local layer = float_block(session_id, block_id)
    if layer then
      tracked.floating = true
      tracked.layer_id = layer
      minimize_layer(session_id, layer)
    end
  end

  -- A scan defers the lookup to lookup_one; an event resolves it now.
  local agent = ensure_agent(block_id, tracked)
  if not tracked.title or tracked.title == "" then
    local title = terminal_title(session_id, block_id)
    if title ~= "" then
      tracked.title = title
      tracked.title_provisional = true
    end
  end

  if not agent then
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
  if not ensure_agent(block_id, tracked) then
    return
  end
  label_tracked(block_id, tracked, title)
end

local function block_closed(ctx, ev)
  if ev.block_id then
    state[ev.block_id] = nil
    pending_remove(ev.block_id)
  end
end

-- Spend the tick's single agent lookup on the first due pane, rotating the
-- queue so a pane that never resolves cannot starve the rest.
local function lookup_one()
  local attempts = #pending
  local now = os.time()
  for _ = 1, attempts do
    local block_id = table.remove(pending, 1)
    pending_set[block_id] = nil
    local tracked = state[block_id]
    if not tracked or not agent_missing(tracked.agent) then
      -- Closed, or an event already resolved it.
    elseif tracked.agent_retry_at and now < tracked.agent_retry_at then
      pending_add(block_id)
    else
      tracked.agent_retry_at = now + AGENT_RETRY_SECONDS
      if lookup_agent(tracked) then
        label_tracked(block_id, tracked)
      else
        pending_add(block_id)
      end
      return
    end
  end
end

local function scan()
  scanning = true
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
  scanning = false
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
  scanning = false
  if not ok then
    log("scan: " .. tostring(err))
  end
  local lookup_ok, lookup_err = pcall(lookup_one)
  if not lookup_ok then
    log("lookup: " .. tostring(lookup_err))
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
