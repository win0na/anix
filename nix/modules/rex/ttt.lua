-- Keep ttt panes labelled and their split share right across a Rex restart.
--
-- ttt resumes through the detect rules in init.lua. This script labels a ttt
-- block that still has Rex's default label, and puts the pane share back
-- beside an agent when a client shows a split at 50/50. Process state is read
-- every tick, so a ttt that starts or changes outside the view revision is
-- noticed.
--
-- Run with: rex do --all --autostart=false /etc/rex/ttt.lua on Linux, or the
-- generated store path on the Mac.

local lib = dofile("@rexTttLib@")

local INTERVAL = 3
local TTT_SHARE = 0.65 -- the pane above ttt keeps it; ttt takes the lower 35%
local EVEN_SPLIT = 0.5 -- what the Rex app draws for a split it did not make
local reported = {} -- error text -> true, so one line per distinct failure
local announced = {} -- ttt share message -> true, so one line per ttt pane

local function log(message)
  rex.log("rex-ttt: " .. message)
end

-- Log each distinct failure once, not every tick.
local function report_error(message)
  if not reported[message] then
    reported[message] = true
    log(message)
  end
end

local function key_of(session_id, window_id)
  return session_id .. "/" .. window_id
end

local function label_ttt(session_id, blocks)
  for _, block in ipairs(blocks or {}) do
    if block.creator_name == lib.TERMINAL and lib.default_label(block.label) then
      local process = lib.process(session_id, block.block_id)
      if process and lib.program_is(process, "ttt") then
        local cwd = lib.cwd_from_process(process)
        if cwd then
          local label = lib.label(lib.TTT_PREFIX, lib.repo_name(cwd))
          local result, err = rex.call("session.set_block_label", {
            session_id = session_id,
            block_id = block.block_id,
            label = label,
          })
          if result then
            log("labelled " .. block.block_id .. " as " .. label)
          else
            report_error("could not label " .. block.block_id .. ": " .. tostring(err))
          end
        end
      end
    end
  end
end

-- The Rex app draws a split it did not make itself at 50/50 the first time a
-- client shows it, whatever ratio the server was given. The action's own
-- resize runs before that draw, so watch the ttt pane under its agent and put
-- the 35% back when the app has replaced it. Only the app's even split is
-- corrected: any other ratio is the person's own resize and stays.
local function fix_ttt_share(session_id, view, window)
  local ttt = lib.find(window.tiled, function(block)
    return lib.live_ttt(session_id, block)
  end)
  if not ttt then
    return
  end
  local split, above_id = lib.split_above(view, window.id, ttt.block_id)
  if not split or not above_id then
    return
  end
  local ratio = split.ratio or EVEN_SPLIT
  if math.abs(ratio - TTT_SHARE) < 0.02 then
    return
  end
  if math.abs(ratio - EVEN_SPLIT) >= 0.03 then
    return
  end
  local resized, err = rex.call("session.resize_pane", {
    session_id = session_id,
    direction = "vertical",
    before_block_id = above_id,
    after_block_id = ttt.block_id,
    ratio = TTT_SHARE,
  })
  if not resized then
    report_error("could not set the ttt pane to 35% in " .. key_of(session_id, window.id) .. ": " .. tostring(err))
    return
  end
  local key = "ttt-share:" .. ttt.block_id
  if not announced[key] then
    announced[key] = true
    log("set the ttt pane to 35% in " .. key_of(session_id, window.id))
  end
end

local function scan_session(session_id)
  -- Block methods and session.view both use the attached stream, so attach
  -- before asking. The attach reply carries the same view, which saves a
  -- second call.
  local attached, attach_err = rex.session.attach({ session_id = session_id })
  if not attached then
    report_error("session.attach " .. session_id .. ": " .. tostring(attach_err))
    return
  end

  local view = attached.view
  if not view then
    local view_err
    view, view_err = rex.session.view{ session_id = session_id }
    if not view then
      report_error("session.view " .. session_id .. ": " .. tostring(view_err))
      return
    end
  end

  -- Labels follow process state, which does not change the view revision:
  -- ttt can start or exit between ticks. Poll them every time; the view is
  -- only the layout and window data.
  local listed, list_err = rex.call("session.list_blocks", { session_id = session_id })
  if not listed then
    report_error("session.list_blocks " .. session_id .. ": " .. tostring(list_err))
  else
    label_ttt(session_id, listed.blocks)
  end

  for _, win in ipairs(view.windows or {}) do
    local window = lib.window(view, win.window_id)
    if window then
      -- The action resizes the ttt pane before this tick, but the app can draw
      -- the split it was handed at 50/50 the first time a client shows it.
      -- Put the 35% back; any other ratio is the person's own resize.
      fix_ttt_share(session_id, view, window)
    end
  end
end

local function scan()
  local listed, err = rex.call("session.list", {})
  if not listed then
    report_error("session.list: " .. tostring(err))
    return
  end
  for _, session in ipairs(listed.sessions or {}) do
    local ok, session_err = pcall(scan_session, session.session_id)
    if not ok then
      report_error("scan " .. tostring(session.session_id) .. ": " .. tostring(session_err))
    end
  end
end

local function tick()
  local ok, err = pcall(scan)
  if not ok then
    report_error("scan: " .. tostring(err))
  end
end

-- Run inside the event loop: session calls at the top level can silently
-- return nothing before the script is connected.
rex.after(0.1, tick)
rex.every(INTERVAL, tick)
