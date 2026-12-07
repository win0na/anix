-- Float OMO slim subagent panes in Rex and give them human labels.
--
-- OMO's Rex backend creates panes with an `omosc:<pid>:<session>` label.  The
-- label is OMO's sweep marker on multiplexers that support it; Rex does not
-- expose a title sweep and OMO closes panes by block id, so keeping the
-- original marker in `state` is enough for cleanup.  The visible label becomes
-- `<agent> | <session title>`, and title changes keep it current.
--
-- Run with: rex do --all /etc/rex/float-omo.lua

local BOUNDS = { 0.6801245027141826, 0.051070549481129324, 0.30796722082409145, 0.9489294505188707 }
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

local function make_label(agent, title)
  if agent and agent ~= "" and title and title ~= "" then
    return agent .. " | " .. title
  elseif title and title ~= "" then
    return title
  elseif agent and agent ~= "" then
    return agent
  end
  return nil
end

local function set_label(session_id, block_id, label)
  if not label or label == "" then
    return
  end
  rex.call("session.set_block_label", {
    session_id = session_id,
    block_id = block_id,
    label = label,
  })
end

local function terminal_title(session_id, block_id)
  local result = rex.call("block.method", {
    session_id = session_id,
    block_id = block_id,
    method = "title",
  })
  return result and strip_oc(result.title) or ""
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
      local ok, err = pcall(rex.call, "session.float_block", {
        session_id = session_id,
        block_id = block_id,
        bounds = BOUNDS,
      })
      if ok then
        tracked.floating = true
      else
        log("float " .. block_id .. ": " .. tostring(err))
      end
    end
    return
  end

  local agent, title = session_info(child)
  if not title or title == "" then
    title = terminal_title(session_id, block_id)
  end
  if not agent then
    agent = "agent"
  end

  state[block_id] = {
    session_id = session_id,
    child = child,
    agent = agent,
    original = original,
    floating = floating,
  }

  if not floating then
    local ok, err = pcall(rex.call, "session.float_block", {
      session_id = session_id,
      block_id = block_id,
      bounds = BOUNDS,
    })
    if ok then
      state[block_id].floating = true
    else
      log("float " .. block_id .. ": " .. tostring(err))
    end
  end

  local label = make_label(agent, title)
  set_label(session_id, block_id, label)
  log("adopted " .. block_id .. " as " .. tostring(label))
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
  if title ~= "" then
    set_label(tracked.session_id, block_id, make_label(tracked.agent, title))
  end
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
