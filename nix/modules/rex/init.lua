-- Rex reads this file from REX_CONFIG on the Linux service and from
-- ~/.config/rex/init.lua on the Mac.
--
-- The ttt rules come first. ttt reports no session of its own, so a detect rule
-- trusts the process Rex finds. `env.TMPDIR = "keep"` carries the per-window
-- runtime directory over a server restart. `ttt_dir` is the same rule for
-- `ttt <absolute dir>`, which is how the editor opens a project; a rule name
-- cannot contain a dot.
--
-- Keep host endpoints out: the built-in tsnet name and the two-Mac case make
-- static addresses wrong.
rex.set("resume.trust.ttt", { command = { "ttt" }, detect = true })
rex.set("resume.trust.ttt.env.TMPDIR", "keep")
rex.set("resume.trust.ttt_dir", { command = { "ttt", rex.match.under("/") }, detect = true })
rex.set("resume.trust.ttt_dir.env.TMPDIR", "keep")

-- The external block plugin provides the tree, viewer, and opener flavors.
-- Older servers (the stable macOS app and 1.0.1 CLI) have no rex.plugin.
local HAS_BLOCK_PLUGINS = rex.plugin ~= nil and rex.plugin ~= false
if HAS_BLOCK_PLUGINS then
  rex.plugin{
    name = "anix.blocks",
    command = { "@rexBlocks@" },
    env = {
      REX_ANIX_REX = "@rexCli@",
      REX_ANIX_TTT = "@tttBin@/ttt",
      REX_ANIX_GIT = "@gitBin@",
      REX_ANIX_MAGICK = "@rexMagick@",
      REX_ANIX_RESVG = "@rexResvg@",
      REX_ANIX_HEIF_DEC = "@rexHeifDec@",
      REX_ANIX_AVIF_DEC = "@rexAvifDec@",
      REX_ANIX_SIPS = "@rexSips@",
    },
  }
end

-- Loaded by an absolute path substituted at build time: require only resolves
-- next to the script.
local lib = dofile("@rexTttLib@")

local TTT = "ttt" -- by name, so the detect rule sees the command it trusts
local TTT_BIN = "@tttBin@"
local OPENCODE = "@opencode@"
local MKDIR = "@mkdir@"
local CHMOD = "@chmod@"
local TEST = "@test@"
-- Custom block plugin creators and flavors.
local TREE_CREATOR = "com.winona.anix.tree"
local TREE_FLAVOR = "com.winona.anix.tree.default"
local VIEWER_CREATOR = "com.winona.anix.viewer"
local VIEWER_FLAVOR = "com.winona.anix.viewer.default"

-- Cancel a multi-line continuation, then clear the line, so a half-typed
-- command cannot run in front of `exec opencode`.
local CTRL_C = string.char(3)
local CTRL_U = string.char(21)

local function fail(message)
  error("ttt: " .. message, 0)
end

local function list_blocks(session_id)
  local result, err = rex.session.list_blocks{ session_id = session_id }
  if not result then
    fail("list blocks: " .. tostring(err))
  end
  return result.blocks or {}
end

local function view_of(session_id)
  local result, err = rex.session.view{ session_id = session_id }
  if not result then
    fail("session view: " .. tostring(err))
  end
  return result
end

local function block_of(blocks, block_id)
  local block = lib.find(blocks, function(candidate)
    return candidate.block_id == block_id
  end)
  if not block then
    fail("no focused block")
  end
  return block
end

local function window_of(block)
  if not block.window_id or block.placement ~= "placed" then
    fail("the focused block is not placed in a window")
  end
  return block.window_id
end

local function cwd_of(session_id, block_id)
  local cwd, err = lib.cwd_of(session_id, block_id)
  if not cwd then
    fail(tostring(err or "no working directory"))
  end
  if cwd:sub(1, 1) ~= "/" then
    fail("working directory is not absolute: " .. cwd)
  end
  return cwd
end

local function runtime_dir(session_id, window_id)
  local dir = lib.runtime_dir(session_id, window_id)
  if not dir then
    fail("no runtime directory")
  end
  local ok, err = lib.ensure_dir(dir, MKDIR, CHMOD)
  if not ok then
    fail("mkdir " .. dir .. ": " .. tostring(err))
  end
  return dir
end

local function ttt_layout(cwd, label, dir)
  return lib.terminal_layout({ TTT }, cwd, label, lib.ttt_env(dir), { TTT_BIN })
end

-- True when `below` shares `above`'s column and starts lower in it. The
-- rectangles come from `lib.rect`; a floating or detached block has none.
local function is_below(above, below)
  return above
    and below
    and math.abs(below[1] - above[1]) < 0.001
    and math.abs(below[3] - above[3]) < 0.001
    and below[2] > above[2]
end

-- A label outlives the program it named: Rex restores a pane whose program
-- could not resume as a shell and keeps the label, so a stale ttt pane still
-- occupies space. Close it instead of relabelling: re-read the process
-- immediately before the close, and only while the pane is provably dead. A
-- pane running another program, or one whose process cannot be read, keeps
-- its label and stays put. Returns the number closed so callers can refresh a
-- window whose split may have collapsed.
local function clear_stale(session_id, blocks, labelled, live)
  local remaining = #(blocks or {})
  local closed = 0
  for _, block in ipairs(blocks or {}) do
    if labelled(block) and not live(session_id, block) then
      local process = lib.process(session_id, block.block_id)
      if process and lib.dead_pane(process) then
        if remaining <= 1 then
          rex.log("ttt: would not close the last visible block " .. block.block_id)
        else
          local result, err = rex.call("block.close", {
            session_id = session_id,
            block_id = block.block_id,
            undoable = false,
            keep_last = true,
          })
          if result then
            remaining = remaining - 1
            closed = closed + 1
            rex.log("ttt: closed the stale " .. block.label .. " pane " .. block.block_id)
          else
            rex.log("ttt: could not close " .. block.block_id .. ": " .. tostring(err))
          end
        end
      end
    end
  end
  return closed
end

local function run_block_editor(ctx)
  local blocks = list_blocks(ctx.session_id)
  local focused = block_of(blocks, ctx.block_id)
  local window_id = window_of(focused)
  local view = view_of(ctx.session_id)
  local win = lib.window(view, window_id)
  local cwd
  if focused then
    local direct = lib.cwd_of(ctx.session_id, focused.block_id)
    if direct then
      if direct:sub(1, 1) ~= "/" then
        fail("working directory is not absolute: " .. direct)
      end
      cwd = direct
    end
  end
  if not cwd then
    cwd = lib.window_cwd(ctx.session_id, win, focused)
  end
  if not cwd then
    fail("no working directory in this window")
  end
  local dir = runtime_dir(ctx.session_id, window_id)
  local label = lib.label(lib.TTT_PREFIX, lib.repo_name(cwd))

  -- Reuse a live ttt before splitting another. `block_ide` does the same
  -- through `find_live_ttt`, so both entry points keep one editor per
  -- window instead of stacking copies.
  local existing = win and lib.find_live_ttt(ctx.session_id, lib.active(win))
  if existing then
    rex.session.focus_block{
      session_id = ctx.session_id,
      block_id = existing.block_id,
    }
    return {
      block_id = existing.block_id,
      window_id = window_id,
      cwd = lib.cwd_of(ctx.session_id, existing.block_id) or cwd,
    }
  end

  -- Rex keeps the label when a pane's program cannot resume, so a restored
  -- ttt comes back as a shell named `ttt · repo`. Start ttt in that pane
  -- instead of leaving it beside a second one. A shell the line does not
  -- drive (fish, nu) is left alone and the split below takes the label.
  if lib.is_ttt(focused) and not lib.live_ttt(ctx.session_id, focused) then
    local process = lib.process(ctx.session_id, focused.block_id)
    if process and lib.prompt_shell(process) then
      if lib.is_posix_shell(process) then
        local started, start_err = rex.call("block.method", {
          session_id = ctx.session_id,
          block_id = focused.block_id,
          method = "write",
          args = {
            data = CTRL_C .. CTRL_U
              .. "cd " .. lib.shell_quote(cwd) .. " && "
              .. "exec env TMPDIR=" .. lib.shell_quote(dir) .. " "
              .. lib.shell_quote(TTT_BIN .. "/ttt") .. "\n",
          },
        })
        if started then
          if focused.label ~= label then
            rex.session.set_block_label{
              session_id = ctx.session_id,
              block_id = focused.block_id,
              label = label,
            }
          end
          return {
            block_id = focused.block_id,
            window_id = window_id,
            cwd = cwd,
          }
        end
        rex.log("ttt_open: could not start ttt in " .. focused.block_id .. ": " .. tostring(start_err))
      else
        rex.session.set_block_label{
          session_id = ctx.session_id,
          block_id = focused.block_id,
          label = "shell",
        }
      end
    end
  end

  -- Rex's ratio is the before part's share: the focused pane keeps 65% on
  -- top and the new ttt block takes the lower 35%.
  local result, err = rex.session.new_split{
    session_id = ctx.session_id,
    anchor_id = focused.block_id,
    direction = "vertical",
    side = "after",
    ratio = 0.65,
    focus = true,
    layout = ttt_layout(cwd, label, dir),
  }
  if not result then
    fail("split: " .. tostring(err))
  end
  return {
    block_id = result.block_ids[1],
    window_id = window_id,
    cwd = cwd,
  }
end

rex.action{
  name = "ttt_open",
  title = "Open ttt",
  description = "Split the focused terminal and open ttt at its working directory",
  keywords = "ttt editor terminal split open",
  run = run_block_editor,
}

if HAS_BLOCK_PLUGINS then
  rex.action{
    name = "block_editor",
    title = "Open ttt Editor",
    description = "Split the focused terminal and open ttt at its working directory",
    keywords = "block editor ttt terminal split open",
    run = run_block_editor,
  }
end

-- Build the agent, ttt, and Tree block layout. block_ide uses the custom
-- Tree block from the block plugin and shares agent adoption, labels, ttt
-- reuse, and geometry.
local function run_block_ide(ctx, args)
  local action_name = "block_ide"
  local view = view_of(ctx.session_id)
  local blocks = list_blocks(ctx.session_id)
  local focused = ctx.block_id and lib.find(blocks, function(candidate)
    return candidate.block_id == ctx.block_id
  end) or nil

  -- Prefer the block the action was invoked on. `rex do -s` names no block,
  -- so fall back to the active window. A focused block in a floating layer
  -- still names its window; only the split anchor has to be tiled, so a
  -- floating block never becomes the anchor of a tiled split.
  local window_id = focused and focused.window_id
  if not window_id then
    window_id = view.active_window_id
  end
  if not window_id then
    fail("no window")
  end
  local win = lib.window(view, window_id)
  if not win then
    fail("no window " .. tostring(window_id))
  end
  local anchor = (win.focused and lib.find(win.tiled, function(block)
    return block.block_id == win.focused
  end)) or win.tiled[1]
  -- A window with only floating panes has nothing tiled to anchor on, but
  -- the focused floating pane is still the pane the person invoked the
  -- action on. Adopt a shell there so `block_ide` replaces it instead of
  -- failing for want of a tiled anchor. A minimized floating layer is put
  -- away, so it is never an adoption target or an agent source.
  local active = lib.active(win)
  local adoption = anchor
  if #win.tiled == 0 then
    adoption = (win.focused and lib.find(active, function(block)
      return block.block_id == win.focused
    end)) or lib.find(active, function(block)
      return block.layer ~= nil
    end)
  end
  -- A window with only floating panes has nothing tiled to anchor on. There
  -- the layout is what is active; a split named only by its window lets Rex
  -- use the focused floating block instead.
  local function layout_scope(current)
    if #current.tiled == 0 then
      return lib.active(current)
    end
    return current.tiled
  end

  local requested_cwd = args and args.cwd
  if requested_cwd == "" then
    requested_cwd = nil
  end
  if requested_cwd and requested_cwd:sub(1, 1) ~= "/" then
    fail("cwd must be absolute: " .. requested_cwd)
  end
  if requested_cwd and lib.dir_exists(requested_cwd, TEST) == false then
    fail("cwd is not a directory: " .. requested_cwd)
  end

  local request_dir = runtime_dir(ctx.session_id, window_id)

  -- Reuse an agent already running in the tab, or adopt the anchored block.
  -- A label alone is not enough: Rex restores a pane whose opencode could
  -- not resume as a plain shell under the agent label, and a hand-started
  -- opencode has no label at all. A POSIX shell at its prompt becomes the
  -- agent: `exec opencode` replaces it in place, so the tab keeps one pane
  -- instead of hiding a still-running shell behind the layout. A block
  -- running some other program stays visible and is not adopted.
  local agent = lib.find(layout_scope(win), function(block)
    return lib.live_agent(ctx.session_id, block)
  end)
  local adopted_cwd
  if not agent and adoption then
    local process = lib.process(ctx.session_id, adoption.block_id)
    if lib.program_is(process, "opencode") then
      agent = adoption
    elseif lib.prompt_shell(process) and lib.is_posix_shell(process) then
      local command = CTRL_C .. CTRL_U
      if requested_cwd then
        -- The shell may start somewhere else; move it before opencode
        -- takes the pane, or the agent and the layout disagree.
        command = command .. "cd " .. lib.shell_quote(requested_cwd) .. " && "
        adopted_cwd = requested_cwd
      end
      -- The agent pane gets no TMPDIR: that directory belongs to the
      -- editor's control sockets, and `ttt path` derives it from the server
      -- identity (rex whoami) instead of the environment.
      command = command .. "exec " .. OPENCODE .. "\n"
      local started, start_err = rex.call("block.method", {
        session_id = ctx.session_id,
        block_id = adoption.block_id,
        method = "write",
        args = { data = command },
      })
      if started then
        agent = adoption
      else
        rex.log(action_name .. ": could not start opencode in " .. adoption.block_id .. ": " .. tostring(start_err))
      end
    end
  end

  local agent_cwd
  if agent then
    agent_cwd = adopted_cwd or lib.window_cwd(ctx.session_id, win, agent) or requested_cwd
    if not agent_cwd then
      fail("agent has no working directory")
    end
    if requested_cwd and requested_cwd ~= agent_cwd then
      fail("cwd " .. requested_cwd .. " does not match the agent at " .. agent_cwd)
    end
  else
    local preferred = anchor
      or (focused and lib.find(active, function(block)
        return block.block_id == focused.block_id
      end))
      or lib.find(active, function(block)
        return block.layer ~= nil
      end)
    agent_cwd = requested_cwd or lib.window_cwd(ctx.session_id, win, preferred)
    if not agent_cwd then
      if not anchor then
        fail("no tiled pane to anchor; float a pane back or open a terminal here")
      end
      fail("focused block has no working directory")
    end
    local label = lib.label(lib.AGENT_PREFIX, lib.repo_name(agent_cwd))
    local split = {
      session_id = ctx.session_id,
      direction = "horizontal",
      side = "after",
      ratio = 0.5,
      focus = false,
      layout = lib.terminal_layout({ OPENCODE }, agent_cwd, label),
    }
    if anchor then
      split.anchor_id = anchor.block_id
    else
      split.window_id = window_id
    end
    local result, err = rex.session.new_split(split)
    if not result then
      if not anchor then
        fail("no tiled pane to anchor; float a pane back or open a terminal here")
      end
      fail("agent split: " .. tostring(err))
    end
    agent = { block_id = result.block_ids[1] }
  end

  local label = lib.label(lib.AGENT_PREFIX, lib.repo_name(agent_cwd))
  local current = lib.find(blocks, function(candidate)
    return candidate.block_id == agent.block_id
  end)
  if not current or current.label ~= label then
    rex.session.set_block_label{
      session_id = ctx.session_id,
      block_id = agent.block_id,
      label = label,
    }
  end

  view = view_of(ctx.session_id)
  win = lib.window(view, window_id)
  if not win then
    fail("agent left the window")
  end

  local dir = request_dir
  local ttt = lib.find_live_ttt(ctx.session_id, layout_scope(win))
  if not ttt then
    if clear_stale(ctx.session_id, lib.visible(win), lib.is_ttt, lib.live_ttt) > 0 then
      view = view_of(ctx.session_id)
      win = lib.window(view, window_id)
      if not win then
        fail("ttt left the window")
      end
    end
    local ttt_label = lib.label(lib.TTT_PREFIX, lib.repo_name(agent_cwd))
    local split = {
      session_id = ctx.session_id,
      direction = "vertical",
      side = "after",
      ratio = 0.65, -- the agent keeps 65% on top, ttt takes the lower 35%
      focus = false,
      layout = ttt_layout(agent_cwd, ttt_label, dir),
    }
    if #win.tiled == 0 then
      split.window_id = window_id
    else
      split.anchor_id = agent.block_id
    end
    local result, err = rex.session.new_split(split)
    if not result then
      if #win.tiled == 0 then
        fail("no tiled pane to anchor; float a pane back or open a terminal here")
      end
      fail("ttt split: " .. tostring(err))
    end
    ttt = { block_id = result.block_ids[1] }
    view = view_of(ctx.session_id)
    win = lib.window(view, window_id)
    if not win then
      fail("ttt left the window")
    end
  end

  -- An existing ttt may be to the right of the agent. Move it below so the
  -- IDE is tree | agent over ttt, not tree | agent | ttt.
  local agent_rect = lib.rect(view, agent.block_id)
  local ttt_rect = lib.rect(view, ttt.block_id)
  if ttt_rect and agent_rect and not is_below(agent_rect, ttt_rect) then
    local moved, move_err = rex.call("session.move_block", {
      session_id = ctx.session_id,
      block_id = ttt.block_id,
      anchor_block_id = agent.block_id,
      direction = "vertical",
      side = "after",
      ratio = 0.65,
    })
    if moved then
      view = view_of(ctx.session_id)
      win = lib.window(view, window_id)
      if not win then
        fail("ttt left the window")
      end
    else
      rex.log(action_name .. ": could not move ttt below the agent: " .. tostring(move_err))
    end
  end

  local tree_label = "Tree"
  -- Reuse the custom Tree block in this layout. Match by creator, not label,
  -- so a relabelled or restored Tree pane still counts.
  local tree = lib.find(layout_scope(win), function(block)
    return block.creator_name == TREE_CREATOR
  end)
  if not tree then
    local split = {
      session_id = ctx.session_id,
      direction = "horizontal",
      side = "before",
      ratio = 0.2,
      focus = false,
      layout = rex.layout.block{
        flavor = TREE_FLAVOR,
        label = "Tree",
        options = { root = agent_cwd, runtime_dir = dir },
      },
    }
    if #win.tiled == 0 then
      split.window_id = window_id
    else
      split.anchor_id = win.root or agent.block_id
    end
    local result, err = rex.session.new_split(split)
    if not result then
      if #win.tiled == 0 then
        fail("no tiled pane to anchor; float a pane back or open a terminal here")
      end
      fail("tree split: " .. tostring(err))
    end
    local created = result.block_ids[1]
    view = view_of(ctx.session_id)
    win = lib.window(view, window_id)
    if not win then
      fail("tree left the window")
    end
    tree = lib.find(layout_scope(win), function(block)
      return block.block_id == created
    end)
    if not tree then
      tree = lib.find(layout_scope(win), function(block)
        return block.creator_name == TREE_CREATOR
      end)
    end
    if not tree then
      fail("tree split: no Tree pane remains in this window")
    end
  end

  -- Reshape a layout the person already had: the tree left at 20%, agent above
  -- ttt with the agent keeping 65%. This is best-effort; a floating pane or
  -- a failed move leaves the existing geometry alone.
  local function resize(before_id, after_id, direction, ratio, label)
    local resized, resize_err = rex.call("session.resize_pane", {
      session_id = ctx.session_id,
      before_block_id = before_id,
      after_block_id = after_id,
      direction = direction,
      ratio = ratio,
    })
    if not resized then
      rex.log(action_name .. ": could not resize " .. label .. ": " .. tostring(resize_err))
    end
  end
  resize(tree.block_id, agent.block_id, "horizontal", 0.2, tree_label)
  resize(agent.block_id, ttt.block_id, "vertical", 0.65, "agent/ttt")

  rex.session.focus_block{
    session_id = ctx.session_id,
    block_id = agent.block_id,
  }

  return {
    window_id = window_id,
    agent = agent.block_id,
    ttt = ttt.block_id,
    files = tree.block_id,
    tree = tree.block_id,
    cwd = agent_cwd,
  }
end

if HAS_BLOCK_PLUGINS then
  rex.action{
    name = "block_ide",
    title = "Open Block IDE",
    description = "Build the agent, ttt, and Tree block layout in this tab",
    keywords = "block ide ttt agent opencode tree layout",
    args = { cwd = "string?" },
    run = function(ctx, args)
      return run_block_ide(ctx, args)
    end,
  }

  rex.action{
    name = "block_tree",
    title = "Reset Block Tree Width",
  description = "Show the Tree at 20% beside this terminal or reset its pane width to 20%",
  keywords = "block tree files sidebar toggle reset width",
  run = function(ctx)
    local view = view_of(ctx.session_id)
    local blocks = list_blocks(ctx.session_id)
    local focused = ctx.block_id and lib.find(blocks, function(candidate)
      return candidate.block_id == ctx.block_id
    end) or nil
    local window_id = (focused and focused.window_id) or view.active_window_id
    if not window_id then
      fail("no window")
    end
    local win = lib.window(view, window_id)
    if not win then
      fail("no window " .. tostring(window_id))
    end

    local function layout_scope()
      if #win.tiled == 0 then
        return lib.active(win)
      end
      return win.tiled
    end
    local tree = lib.find(layout_scope(), function(block)
      return block.creator_name == TREE_CREATOR
    end)
    if tree then
      local fresh = view_of(ctx.session_id)
      local fresh_win = lib.window(fresh, window_id)
      if fresh_win then
        local right = lib.find(fresh_win.tiled, function(block)
          return block.block_id ~= tree.block_id and lib.live_agent(ctx.session_id, block)
        end) or lib.find(fresh_win.tiled, function(block)
          return block.block_id ~= tree.block_id
        end)
        if right then
          local resized, resize_err = rex.call("session.resize_pane", {
            session_id = ctx.session_id,
            direction = "horizontal",
            before_block_id = tree.block_id,
            after_block_id = right.block_id,
            ratio = 0.2,
          })
          if not resized then
            fail("resize Tree: " .. tostring(resize_err))
          end
        end
      end
      if ctx.block_id ~= tree.block_id then
        rex.session.focus_block{
          session_id = ctx.session_id,
          block_id = tree.block_id,
        }
      end
      return { resized = tree.block_id }
    end

    -- The new tree spans the window's tiled layout beside every pane. A
    -- floating-only window names the window so Rex splits its focused
    -- floating block.
    local anchor = lib.find(win.tiled, function(block)
      return lib.live_agent(ctx.session_id, block)
    end) or (focused and lib.find(win.tiled, function(block)
      return block.block_id == focused.block_id
    end)) or win.tiled[1]
    local preferred
    do
      local active = lib.active(win)
      preferred = anchor
        or (focused and lib.find(active, function(block)
          return block.block_id == focused.block_id
        end))
        or lib.find(active, function(block)
          return block.layer ~= nil
        end)
    end
    local cwd = lib.window_cwd(ctx.session_id, win, preferred)
    if not cwd then
      if not anchor then
        fail("no tiled pane to anchor; float a pane back or open a terminal here")
      end
      fail("no working directory in this window")
    end
    local dir = runtime_dir(ctx.session_id, window_id)
    local split = {
      session_id = ctx.session_id,
      direction = "horizontal",
      side = "before",
      ratio = 0.2,
      focus = true,
      layout = rex.layout.block{
        flavor = TREE_FLAVOR,
        label = "Tree",
        options = { root = cwd, runtime_dir = dir },
      },
    }
    if anchor then
      split.anchor_id = win.root or anchor.block_id
    else
      split.window_id = window_id
    end
    local result, err = rex.session.new_split(split)
    if not result then
      if not anchor then
        fail("no tiled pane to anchor; float a pane back or open a terminal here")
      end
      fail("tree split: " .. tostring(err))
    end
    return {
      block_id = result.block_ids[1],
      window_id = window_id,
      cwd = cwd,
    }
  end,
}

rex.action{
  name = "block_viewer",
  title = "Open Block Viewer",
  description = "Open a file or the Viewer block beside this terminal",
  keywords = "block viewer preview file open",
  run = function(ctx)
    local view = view_of(ctx.session_id)
    local blocks = list_blocks(ctx.session_id)
    local focused = ctx.block_id and lib.find(blocks, function(candidate)
      return candidate.block_id == ctx.block_id
    end) or nil
    local window_id = (focused and focused.window_id) or view.active_window_id
    if not window_id then
      fail("no window")
    end
    local win = lib.window(view, window_id)
    if not win then
      fail("no window " .. tostring(window_id))
    end
    if focused and focused.window_id ~= window_id then
      focused = nil
    end

    if focused and focused.creator_name == TREE_CREATOR then
      -- The Tree block owns the selection. Ask it to open the selected file
      -- asynchronously; its job creates or reuses the Viewer. An older Tree
      -- has no open_selected method, so fall back to the synchronous
      -- selected + open_items path below.
      local queued, queued_err = rex.call("block.method", {
        session_id = ctx.session_id,
        block_id = focused.block_id,
        method = "open_selected",
        args = { focus = true },
      })
      -- A deleted selection is not a failed call to fall back from: the Tree
      -- has no file to open. Report it without warning or opening anything.
      if type(queued) == "table" and queued.deleted == true then
        return {
          deleted = true,
          queued = false,
          window_id = window_id,
          tree = focused.block_id,
        }
      end
      local queued_ok = queued ~= nil and queued ~= false
      if queued_ok and type(queued) == "table"
        and (queued.queued == false or queued.ok == false) then
        queued_ok = false
        queued_err = queued.error or queued.reason or queued_err
      end
      if queued_ok then
        local reply = {}
        if type(queued) == "table" then
          for key, value in pairs(queued) do
            reply[key] = value
          end
        end
        reply.window_id = reply.window_id or window_id
        reply.tree = reply.tree or focused.block_id
        if reply.queued == nil then
          reply.queued = true
        end
        return reply
      end
      rex.log("warn", "block_viewer: Tree open_selected failed, falling back to selected: "
        .. tostring(queued_err or "no result"))

      local selected, selected_err = rex.call("block.method", {
        session_id = ctx.session_id,
        block_id = focused.block_id,
        method = "selected",
        args = {},
      })
      if not selected then
        rex.log("warn", "block_viewer: could not read Tree selection: " .. tostring(selected_err))
      else
        local sel = selected
        if type(sel) == "table" and sel.kind == nil and sel.path == nil and sel.name == nil
          and sel.deleted ~= true then
          for _, key in ipairs({ "selected", "result", "value" }) do
            if type(sel[key]) == "table" then
              sel = sel[key]
              break
            end
          end
        end
        if type(sel) == "table" and sel.deleted == true then
          rex.log("warn", "block_viewer: Tree selected file was deleted")
          return {
            deleted = true,
            window_id = window_id,
            tree = focused.block_id,
          }
        end
        if type(sel) ~= "table" then
          rex.log("warn", "block_viewer: Tree selected returned " .. type(sel))
        elseif sel.kind == "file" and type(sel.path) == "string" and sel.path ~= "" then
          local item = { kind = "file", path = sel.path }
          if type(sel.name) == "string" and sel.name ~= "" then
            item.name = sel.name
          end
          local opened, open_err = rex.call("session.open_items", {
            session_id = ctx.session_id,
            opener = focused.block_id,
            with = VIEWER_FLAVOR,
            items = { item },
          })
          if not opened then
            fail("open viewer: " .. tostring(open_err))
          end
          local block_id = opened.block_id
            or (opened.block_ids and opened.block_ids[1])
          if not block_id then
            fail("open viewer: reply has no block id")
          end
          local labelled, label_err = rex.session.set_block_label{
            session_id = ctx.session_id,
            block_id = block_id,
            label = "Viewer",
          }
          if not labelled then
            rex.log("warn", "block_viewer: could not label Viewer: " .. tostring(label_err))
          end
          return {
            block_id = block_id,
            window_id = window_id,
            path = sel.path,
          }
        elseif sel.kind ~= "directory" and next(sel) ~= nil then
          rex.log("warn", "block_viewer: unexpected Tree selection (kind=" .. tostring(sel.kind) .. ")")
        end
      end
    end

    -- Reuse an existing custom Viewer in this window instead of stacking a
    -- second one. Check tiled panes first, then active floating layers.
    local viewer = lib.find(win.tiled, function(block)
      return block.creator_name == VIEWER_CREATOR
    end)
    if not viewer then
      viewer = lib.find(lib.active(win), function(block)
        return block.creator_name == VIEWER_CREATOR
      end)
    end
    if viewer then
      rex.session.focus_block{
        session_id = ctx.session_id,
        block_id = viewer.block_id,
      }
      return {
        focused = viewer.block_id,
        block_id = viewer.block_id,
        window_id = window_id,
      }
    end

    local cwd
    if focused then
      local direct = lib.cwd_of(ctx.session_id, focused.block_id)
      if direct then
        if direct:sub(1, 1) ~= "/" then
          fail("working directory is not absolute: " .. direct)
        end
        cwd = direct
      end
    end
    if not cwd then
      cwd = lib.window_cwd(ctx.session_id, win, focused)
    end
    if not cwd then
      fail("no working directory in this window")
    end
    local anchor_id = focused and focused.block_id or win.root
    local split = {
      session_id = ctx.session_id,
      direction = "vertical",
      side = "after",
      ratio = 0.65,
      focus = true,
      layout = rex.layout.block{
        flavor = VIEWER_FLAVOR,
        label = "Viewer",
        options = { root = cwd },
      },
    }
    if anchor_id then
      split.anchor_id = anchor_id
    else
      split.window_id = window_id
    end
    local result, err = rex.session.new_split(split)
    if not result then
      fail("viewer split: " .. tostring(err))
    end
    return {
      block_id = result.block_ids[1],
      window_id = window_id,
      cwd = cwd,
    }
  end,
}

end

-- A binding to a named action is only a name in the keymap: the client has to
-- run that action itself. Some clients, the iOS app among them, drop a
-- configuration action they do not own, so the key falls through to the
-- terminal and nothing happens. A binding to a function instead comes back as
-- `client.key.forward`, which every client sends to `client.key`, and the
-- server runs. Invoking the named action from here keeps it in the palette
-- while making the key work everywhere. Every host and remote client uses the
-- Ctrl+Shift single chords: clients cannot rely on multi-key sequences, the
-- iOS app takes `cmd+e` for Find and `cmd+shift+i` for its composer, and both
-- hosts use the same config. The block shortcuts open the tree, viewer, ttt
-- editor, and IDE layout; ttt_open stays callable by name and is the
-- ctrl+shift+e binding on servers without block plugins.
local function bind_action(key, name)
  rex.bind(key, function(ctx, ev)
    local _, err = rex.invoke(name)
    if err then
      rex.log("warn", "ttt: " .. key .. " could not run " .. name .. ": " .. tostring(err))
    end
    return true
  end)
end

if HAS_BLOCK_PLUGINS then
  bind_action("ctrl+shift+t", "block_tree")
  bind_action("ctrl+shift+o", "block_viewer")
  bind_action("ctrl+shift+e", "block_editor")
  bind_action("ctrl+shift+w", "block_ide")
else
  bind_action("ctrl+shift+e", "ttt_open")
end
