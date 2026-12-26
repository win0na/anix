-- Keep the ttt IDE pieces alive across a Rex restart.
--
-- ttt resumes through the detect rules in init.lua, but frex's tree is a
-- plain program and comes back as a shell. This script labels a ttt block
-- that still has Rex's default label, and puts the Files tree back beside an
-- agent in any tab that has one. Block and process state is read every tick,
-- so a tree that starts or exits outside the view revision is noticed. A
-- window with a live tree is left alone; a failed rebuild is retried after a
-- pause, and a tree that closes is rebuilt while an agent is still in the
-- window. A window whose tree the person hid with ttt_sidebar carries a
-- `no-tree` marker in its runtime directory; the daemon leaves that tree
-- alone. On servers with block plugins the custom Tree block owns the tree, so
-- this script never rebuilds frex Files; old servers keep the rebuild.
--
-- Run with: rex do --all --autostart=false /etc/rex/ttt.lua on Linux, or the
-- generated store path on the Mac.

local lib = dofile("@rexTttLib@")

-- Preview servers expose rex.plugin and own the file tree through the block
-- plugin's Tree. Older servers (the stable macOS app and 1.0.1 CLI) have no
-- rex.plugin and keep the frex Files tree rebuild below.
local HAS_BLOCK_PLUGINS = rex.plugin ~= nil and rex.plugin ~= false

local FREX_PYTHON = "@frexPython@"
local FREX_TREE = "@frexTree@"
local TTT_BIN = "@tttBin@"
local MKDIR = "@mkdir@"
local CHMOD = "@chmod@"

local INTERVAL = 3
local VIEWER = "Viewer"
local TTT_SHARE = 0.65 -- the pane above ttt keeps it; ttt takes the lower 35%
local EVEN_SPLIT = 0.5 -- what the Rex app draws for a split it did not make
local RETRY_SECONDS = 30
local client_id -- this connection's id; a new one means the server restarted
local trees = {} -- session_id/window_id -> the block that tree lives in
local retry_at = {} -- session_id/window_id -> os.time() deadline after a failed split
local retrying = {} -- session_id/window_id -> true while that deadline waits
local closing = {} -- block_id -> true while a close this daemon asked for is pending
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

local function clear_retry(key)
  retry_at[key] = nil
  retrying[key] = nil
end

-- A reconnect to a restarted server comes with a new client id. Everything
-- the old connection observed is gone with it: panes changed, a rebuild that
-- failed before can work now, and the block ids of trees are meaningless.
local function forget()
  trees = {}
  retry_at = {}
  retrying = {}
  closing = {}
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

-- Closing is unattended: nobody asked for it, and only the calling client
-- could undo it, so it is not offered as undoable. Re-read the block's process
-- immediately before the call, because a tree or viewer may have started since
-- the scan, and close only while the pane is provably dead. Rex's `keep_last`
-- refuses to empty the window even if the view changed under us. A pane whose
-- process cannot be read is skipped, not guessed at: the next tick looks
-- again. Returns true when the close was accepted, nil alone for a skip, and
-- nil plus an error for a failed call.
local function close_pane(session_id, block)
  local process = lib.process(session_id, block.block_id)
  if not process or not lib.dead_pane(process) then
    return nil
  end
  closing[block.block_id] = true
  local closed, err = rex.call("block.close", {
    session_id = session_id,
    block_id = block.block_id,
    undoable = false,
    keep_last = true,
  })
  if not closed then
    closing[block.block_id] = nil
    return nil, tostring(err or "unknown error")
  end
  return true
end

-- ttt_ide can build the same tree at the same moment as this daemon. The lib
-- keeps the oldest Files pane and closes the rest; a close made here belongs to
-- that repair, not to the tree dying, so mark it before the event can arrive.
local function dedupe_files(session_id, window)
  -- On a server with block plugins the daemon no longer manages frex Files.
  -- Leave any tree created by legacy ttt_ide alone instead of deduping or
  -- closing it from a background tick.
  if HAS_BLOCK_PLUGINS then
    return 0
  end
  local count, err, ids = lib.dedupe_files(session_id, window)
  local key = key_of(session_id, window.id)
  for _, block_id in ipairs(ids or {}) do
    closing[block_id] = true
  end
  -- The latch must never name a closed block: a dedupe can close the pane the
  -- last pass recorded as this window's tree. Clearing it makes the rebuild
  -- below look again and track whichever Files pane survived.
  local tracked = trees[key]
  if tracked then
    for _, block_id in ipairs(ids or {}) do
      if block_id == tracked.block_id then
        trees[key] = nil
        clear_retry(key)
        break
      end
    end
  end
  if err then
    report_error("could not close a duplicate Files pane in " .. key_of(session_id, window.id) .. ": " .. err)
  end
  if count and count > 0 then
    log("closed " .. count .. " duplicate Files pane(s) in " .. key_of(session_id, window.id))
  end
  return count or 0
end

-- frex finds the viewer by label and waits on its socket. A pane Rex restored
-- after the server stopped keeps the label but will never answer, so the tree
-- waits three seconds and then fails the edit. A provably dead pane proves the
-- viewer did not resume: a viewer holding unsaved buffers would still be the
-- foreground program. Close it under the same guard as any other pane, so the
-- live tree starts a new viewer. A process that cannot be read is unknown;
-- retry next tick.
local function close_stale_viewer(session_id, window)
  local key = key_of(session_id, window.id)
  local remaining = #lib.visible(window)
  local closed_any = false
  for _, block in ipairs(lib.visible(window)) do
    if block.label == VIEWER and not lib.is_block_viewer(block) then
      local process = lib.process(session_id, block.block_id)
      if lib.dead_pane(process) then
        if remaining <= 1 then
          report_error("would not close the last visible block in " .. key .. ": " .. block.block_id)
        else
          local closed, close_err = close_pane(session_id, block)
          if closed then
            remaining = remaining - 1
            closed_any = true
            log("closed the stale Viewer pane " .. block.block_id)
          elseif close_err then
            report_error("could not close the Viewer pane " .. block.block_id .. ": " .. close_err)
          end
        end
      end
    end
  end
  return closed_any
end

-- The Rex app draws a split it did not make itself at 50/50 the first time a
-- client shows it, whatever ratio the server was given; frex's viewer works
-- around the same behaviour. The action's own resize runs before that draw, so
-- watch the ttt pane under its agent and put the 35% back when the app has
-- replaced it. Only the app's even split is corrected: any other ratio is the
-- person's own resize and stays.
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

-- A system rebuild installs a new frex, but a tree already running keeps the
-- one it started with, so its viewer and editor stay on the old code. The
-- process names the tree it runs, so a tree.py that is not the installed one
-- is from an older build: close it and let the rebuild below start the current
-- one. A tree whose process cannot be read, or whose program is not a tree.py,
-- is left alone.
local function replace_stale_tree(session_id, window)
  -- frex is not the window's tree on a block-plugin server. Do not close a
  -- legacy frex tree the person opened with the rollback action.
  if HAS_BLOCK_PLUGINS then
    return false
  end
  local key = key_of(session_id, window.id)
  local remaining = #lib.visible(window)
  for _, block in ipairs(lib.visible(window)) do
    if lib.is_files(block) then
      local process = lib.process(session_id, block.block_id)
      local script = process and process.foreground and process.foreground.script
      if type(script) == "string" and script:match("tree%.py$") and script ~= FREX_TREE then
        if remaining <= 1 then
          report_error("would not close the last visible block in " .. key .. ": " .. block.block_id)
          return false
        end
        closing[block.block_id] = true
        local closed, err = rex.call("block.close", {
          session_id = session_id,
          block_id = block.block_id,
          undoable = false,
          keep_last = true,
        })
        if not closed then
          closing[block.block_id] = nil
          report_error("could not close the old Files tree " .. block.block_id .. ": " .. tostring(err))
          return false
        end
        trees[key] = nil
        clear_retry(key)
        log("closed the old Files tree " .. block.block_id)
        return true
      end
    end
  end
  return false
end

-- A Files block that is provably dead is the pane Rex restored after the
-- server stopped; its tree program did not resume. A block running any other
-- program, or the tree itself, is live. A block we cannot inspect is unknown,
-- not live and not stale: retry next tick.
local function files_in(session_id, window)
  local live
  local unknown
  local stale = {}
  for _, block in ipairs(lib.visible(window)) do
    if lib.is_files(block) then
      local process = lib.process(session_id, block.block_id)
      if not process then
        unknown = true
      elseif lib.dead_pane(process) then
        stale[#stale + 1] = block
      else
        live = block
      end
    end
  end
  return live, stale, unknown
end

-- With a tiled layout, the agent must be tiled, as before. A window with no
-- tiled block still gets its tree beside a floating opencode. The process must
-- be readable and be opencode: an unreadable pane under the agent label is not
-- enough to rebuild.
local function agent_cwd(session_id, window)
  local scope = (#window.tiled == 0 and lib.active(window)) or window.tiled
  local agent = lib.find(scope, function(block)
    return lib.live_agent(session_id, block)
  end)
  if not agent then
    return nil, nil
  end
  local process = lib.process(session_id, agent.block_id)
  if not lib.program_is(process, "opencode") then
    return nil, nil
  end
  local cwd = lib.cwd_from_process(process)
  if not cwd then
    local ttt = lib.find(scope, function(block)
      return lib.live_ttt(session_id, block)
    end)
    if ttt then
      process = lib.process(session_id, ttt.block_id)
      cwd = lib.cwd_from_process(process)
    end
  end
  return cwd, agent
end

local function rebuild_tree(session_id, window)
  local key = key_of(session_id, window.id)

  -- On a server with block plugins the custom Tree block owns the tree. Never
  -- rebuild frex Files here: opening or closing Tree must not respawn frex
  -- beside it. Note a live custom Tree only so block_closed bookkeeping has
  -- the same latch, and keep the ttt share and labels above working.
  if HAS_BLOCK_PLUGINS then
    local custom = lib.find(lib.visible(window), lib.is_block_tree)
    if custom then
      trees[key] = { block_id = custom.block_id, session_id = session_id, window_id = window.id }
    elseif trees[key] then
      trees[key] = nil
    end
    clear_retry(key)
    return
  end

  local cwd, agent = agent_cwd(session_id, window)
  if not agent then
    return
  end

  -- The runtime directory also holds the marker that says the person hid
  -- this window's tree. Without a directory there is nowhere for the marker
  -- or the sockets, so report and leave the layout alone.
  local dir = lib.runtime_dir(session_id, window.id)
  if not dir then
    report_error("no runtime directory for " .. key)
    return
  end
  local hidden = lib.tree_hidden(dir, MKDIR)

  -- Read the Files panes every tick: a tree can leave the window without a
  -- block_closed event, and the view revision is not the only thing that
  -- changes. A live tree below is tracked; a failed split backs off instead.
  local live, stale, unknown = files_in(session_id, window)
  if live then
    -- A live tree, tiled or floating, is the one this window keeps. A marker
    -- beside it is stale: it was left by a hide that raced this pane coming
    -- back, or by a close that failed after the marker was written. Clear it,
    -- or the next tick would treat the window as hidden when this tree dies.
    if lib.tree_hidden(dir, MKDIR) then
      local shown, show_err = lib.show_tree(dir, MKDIR)
      if shown then
        log("cleared the stale hidden-tree marker beside live Files " .. live.block_id .. " in " .. key)
      else
        report_error("could not clear the hidden-tree marker for " .. key .. ": " .. tostring(show_err))
      end
    end
    trees[key] = { block_id = live.block_id, session_id = session_id, window_id = window.id }
    clear_retry(key)
    return
  end
  if unknown then
    return
  end

  -- A split that failed is not retried on every tick: the layout may need a
  -- person or another program to change it first. Wait out the deadline, and
  -- let a block_closed in this session clear it early.
  local due = retry_at[key]
  if due and os.time() < due then
    return
  end

  -- Closing the pane is what makes the new tree the only Files block in the
  -- window; there is no label to clear first. A dead pane is still closed
  -- while the tree is hidden: the person hid a working tree, not a shell left
  -- where it used to be. If a close is skipped or fails, stop here: splitting
  -- would put a second tree beside a pane that may have resumed as a live
  -- tree. The next tick looks again.
  local remaining = #lib.visible(window)
  local moved = false
  for _, block in ipairs(stale) do
    if remaining <= 1 then
      report_error("would not close the last visible block in " .. key .. ": " .. block.block_id)
      return
    end
    local closed, close_err = close_pane(session_id, block)
    if closed then
      remaining = remaining - 1
      moved = true
      log("closed the restored tree pane " .. block.block_id)
    elseif close_err then
      report_error("could not close " .. block.block_id .. ": " .. close_err)
      return
    else
      -- The process changed since the scan, or could not be read; either way
      -- the pane is not provably dead, so leave the rebuild for next tick.
      return
    end
  end

  -- Closing the last block on one side collapses its split, so the anchor
  -- from the old view can be gone. Re-read it before splitting again. A
  -- failed read must not fall back to the stale, possibly collapsed, anchor.
  if moved then
    trees[key] = nil
    local fresh, view_err = rex.session.view{ session_id = session_id }
    if not fresh then
      report_error("session.view " .. session_id .. ": " .. tostring(view_err))
      return
    end
    window = lib.window(fresh, window.id)
    if not window then
      report_error("the window for " .. key .. " is gone")
      return
    end
  end

  if hidden then
    return
  end

  if not cwd then
    report_error("no working directory for " .. key)
    return
  end

  local ok, err = lib.ensure_dir(dir, MKDIR, CHMOD)
  if not ok then
    report_error("mkdir " .. tostring(dir) .. ": " .. tostring(err))
    return
  end

  -- Closes and view reads above take round trips. The person may have hidden
  -- the tree in that gap; splitting now would undo their choice and leave the
  -- marker behind. Re-test once, immediately before the split.
  if lib.tree_hidden(dir, MKDIR) then
    return
  end

  local floating_only = #window.tiled == 0
  local split = {
    session_id = session_id,
    direction = "horizontal",
    side = "before",
    ratio = 0.2,
    focus = false,
    -- ttt_ide can build the same tree at the same moment, and a lost reply
    -- makes the daemon try again. The view revision scopes the key to this
    -- pass, so a retry creates nothing while a rebuild after the tree closed
    -- gets a fresh key instead of Rex replaying the old success.
    idempotency_key = "tree:" .. session_id .. ":" .. window.id .. ":" .. tostring(window.revision or 0),
    layout = lib.tree_layout(
      FREX_PYTHON,
      FREX_TREE,
      cwd,
      lib.tree_env(dir),
      agent.block_id,
      0.2,
      { TTT_BIN }
    ),
  }
  if floating_only then
    -- A window with only floating panes has no split or block to anchor on.
    -- Name the window and let Rex split its focused block instead.
    split.window_id = window.id
  else
    split.anchor_id = window.root or agent.block_id
  end
  local result, split_err = rex.session.new_split(split)
  -- The split can replay an earlier success or lose the race to ttt_ide, so
  -- look at the window before believing either result. A Files block in this
  -- window's tiled layer proves the tree; in a floating-only window the split
  -- shares the focused floating layer, so the block is found among the
  -- visible blocks instead.
  local fresh, view_err = rex.session.view{ session_id = session_id }
  local here = fresh and lib.window(fresh, window.id)
  if here and dedupe_files(session_id, here) > 0 then
    -- The keeper may be an older pane ttt_ide created at the same moment.
    fresh, view_err = rex.session.view{ session_id = session_id }
    here = fresh and lib.window(fresh, window.id)
  end
  local tree
  if here then
    local scope = (floating_only and lib.visible(here)) or here.tiled
    tree = lib.find(scope, lib.is_files)
  end

  if not tree then
    retry_at[key] = os.time() + RETRY_SECONDS
    retrying[key] = true
  end
  if tree then
    trees[key] = { block_id = tree.block_id, session_id = session_id, window_id = window.id }
    clear_retry(key)
    if result then
      log("rebuilt the Files tree in " .. key)
    else
      log("the Files tree in " .. key .. " is already up")
    end
  elseif not result then
    if floating_only then
      report_error("no tiled pane to anchor; float a pane back or open a terminal here: " .. key)
    else
      report_error("could not rebuild the Files tree in " .. key .. ": " .. tostring(split_err))
    end
  elseif not fresh then
    report_error("rebuilt the Files tree in " .. key .. " but could not verify it: " .. tostring(view_err))
  elseif not here then
    report_error("rebuilt the Files tree in " .. key .. " but its window is gone")
  elseif floating_only then
    report_error("rebuilt the Files tree in " .. key .. " but found no Files pane in its layer")
  else
    report_error("rebuilt the Files tree in " .. key .. " but found no Files pane in its tiled layer")
  end
end

-- A tree this daemon saw live can be closed by the person or by its program
-- exiting. Any close this daemon did not ask for frees the key, without a
-- fresh agent read: the next rebuild_tree checks for an agent (and for the
-- hidden-tree marker) before it tracks anything. A close this daemon asked for
-- belongs to a rebuild or a dedupe, not to the tree dying, so its tracked key
-- is not touched. A failed-split backoff is cleared by any close in its
-- session/window: the failed split left no block to track, so there is nothing
-- else to match, and this close may be what the retry was waiting for.
local function tree_closed(ctx, ev)
  local block_id = ev and ev.block_id
  if not block_id then
    return
  end
  local session_id = (ev and ev.session_id) or (ctx and ctx.session_id)
  local window_id = ev and ev.window_id
  if session_id then
    if window_id then
      clear_retry(key_of(session_id, window_id))
    else
      -- block_closed names only the block; clear every retry this session is
      -- waiting on. A retry a little early is harmless.
      local prefix = session_id .. "/"
      for key in pairs(retrying) do
        if key:sub(1, #prefix) == prefix then
          clear_retry(key)
        end
      end
    end
  end
  if closing[block_id] then
    closing[block_id] = nil
    return
  end
  for key, entry in pairs(trees) do
    if entry.block_id == block_id then
      trees[key] = nil
      clear_retry(key)
      return
    end
  end
end

local function scan_session(session_id)
  -- Block methods and session.view both use the attached stream, so attach
  -- before asking. The attach reply carries the same view, which saves a
  -- second call and carries the connection id used to spot a server restart.
  local attached, attach_err = rex.session.attach({ session_id = session_id })
  if not attached then
    -- One unattachable session must not wipe every other session's tracking.
    report_error("session.attach " .. session_id .. ": " .. tostring(attach_err))
    return
  end
  if attached.client_id ~= client_id then
    forget()
    client_id = attached.client_id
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

  -- Labels and rebuilds follow process state, which does not change the view
  -- revision: ttt can start or a tree can crash between ticks. Poll them
  -- every time; the view is only the layout and window data.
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
      -- A ttt_ide split can race this tick, so converge duplicates before
      -- deciding whether the window already has its tree.
      if dedupe_files(session_id, window) > 0 then
        local fresh, view_err = rex.session.view{ session_id = session_id }
        if fresh then
          window = lib.window(fresh, win.window_id) or window
        else
          report_error("session.view " .. session_id .. ": " .. tostring(view_err))
        end
      end
      -- Closing the viewer can collapse its split, so the rebuild gets the
      -- window as it stands after that close, not before it.
      if close_stale_viewer(session_id, window) then
        local fresh, view_err = rex.session.view{ session_id = session_id }
        if fresh then
          window = lib.window(fresh, win.window_id) or window
        else
          report_error("session.view " .. session_id .. ": " .. tostring(view_err))
        end
      end
      -- A tree from an older frex build launches the old viewer, so replace it
      -- before rebuilding; the close collapses its split, as above.
      if replace_stale_tree(session_id, window) then
        local fresh, view_err = rex.session.view{ session_id = session_id }
        if fresh then
          window = lib.window(fresh, win.window_id) or window
        else
          report_error("session.view " .. session_id .. ": " .. tostring(view_err))
        end
      end
      rebuild_tree(session_id, window)
    end
  end

  -- A window can close without a close event this daemon can attribute. Drop
  -- tracking and backoff entries for windows this session no longer has, so a
  -- key is never cleared or retried against a window that is gone.
  local present = {}
  for _, win in ipairs(view.windows or {}) do
    present[win.window_id] = true
  end
  local prefix = session_id .. "/"
  for _, map in ipairs({ trees, retry_at, retrying }) do
    for key in pairs(map) do
      if key:sub(1, #prefix) == prefix and not present[key:sub(#prefix + 1)] then
        map[key] = nil
      end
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
rex.on("block_closed", function(ctx, ev)
  local ok, err = pcall(tree_closed, ctx, ev)
  if not ok then
    report_error("block_closed: " .. tostring(err))
  end
end)
rex.after(0.1, tick)
rex.every(INTERVAL, tick)
