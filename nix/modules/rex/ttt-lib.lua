-- Helpers shared by the ttt actions in init.lua and the ttt daemon.
--
-- The build substitutes an absolute path and both scripts load the file with
-- dofile, because Lua's require only resolves next to the script that calls it.
-- Nothing here runs at load time; every function uses the rex API when called.

local M = {}

M.SHELL = "com.superlogical.terminal.shell"
M.TERMINAL = "com.superlogical.terminal"
M.TTT_PREFIX = "ttt · "
M.AGENT_PREFIX = "agent · "

local function basename(path)
  if type(path) ~= "string" or path == "" then
    return nil
  end
  local trimmed = path:gsub("/+$", "")
  if trimmed == "" then
    return "/"
  end
  return trimmed:match("([^/]+)$")
end

function M.repo_name(cwd)
  local name = basename(cwd)
  if not name or name == "" or name == "/" then
    return "root"
  end
  return name
end

local function clean(value)
  if type(value) ~= "string" then
    return ""
  end
  value = value:gsub("%c", " ")
  value = value:gsub("%s+", " ")
  return (value:gsub("^%s+", ""):gsub("%s+$", ""))
end

-- Cut at a UTF-8 boundary so the 128-byte label limit cannot corrupt a name.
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

function M.label(prefix, repo)
  local text = truncate_utf8(prefix .. clean(repo), 120)
  if text == "" then
    return nil
  end
  return text
end

-- A single-quoted shell word, so a directory with spaces or quotes survives
-- the `cd` written into an adopted shell.
function M.shell_quote(value)
  return "'" .. tostring(value):gsub("'", "'\\''") .. "'"
end

function M.has_prefix(label, prefix)
  return type(label) == "string" and label:sub(1, #prefix) == prefix
end

-- Rex names a terminal after its flavor, or Block <id> after a reset label.
function M.default_label(label)
  if type(label) ~= "string" or label == "" then
    return true
  end
  if label == "shell" or label == "ttt" then
    return true
  end
  return label:match("^Block %x+$") ~= nil
end

function M.is_agent(block)
  return block ~= nil and M.has_prefix(block.label, M.AGENT_PREFIX)
end

function M.is_ttt(block)
  return block ~= nil and M.has_prefix(block.label, M.TTT_PREFIX)
end

-- A label survives a restart; the process does not. Rex restores a pane whose
-- program could not resume as a plain shell and keeps the old label, so the
-- label alone proves nothing. The process is the authority, and an opencode
-- started by hand carries no agent label; the label is the fallback only while
-- the process cannot be read.
function M.live_agent(session_id, block)
  if not block or not block.block_id then
    return false
  end
  local process = M.process(session_id, block.block_id)
  if process then
    return M.program_is(process, "opencode")
  end
  return M.is_agent(block)
end

-- The process is the authority for ttt, and the label is the fallback only
-- while the process cannot be read.
function M.live_ttt(session_id, block)
  if not block or not block.block_id then
    return false
  end
  local process = M.process(session_id, block.block_id)
  if process then
    return M.program_is(process, "ttt")
  end
  return M.is_ttt(block)
end

function M.find(blocks, predicate)
  for _, block in ipairs(blocks or {}) do
    if predicate(block) then
      return block
    end
  end
  return nil
end

-- The first pane in `blocks` that is actually running ttt. `ttt_open` and
-- `block_ide` share this so a second ttt never hides behind the first.
function M.find_live_ttt(session_id, blocks)
  return M.find(blocks, function(block)
    return M.live_ttt(session_id, block)
  end)
end

-- The tiled layer's root is a split, or the only block, and spans the whole
-- window. Splitting it puts a sidebar beside every pane, not inside one pane.
-- Floating layers are not part of that layout, but their blocks are visible
-- and running, so return them too, each with the layer it sits in. `tiled`
-- stays the layout anchor; liveness and what a close would leave behind need
-- every block on screen.
function M.window(view, window_id)
  for _, win in ipairs(view and view.windows or {}) do
    if win.window_id == window_id then
      local tiled, floating, root = {}, {}, nil
      for _, layer in ipairs(win.layers or {}) do
        if layer.kind == "tiled" then
          for _, block in ipairs(layer.blocks or {}) do
            tiled[#tiled + 1] = block
          end
          if layer.layout then
            local layout = layer.layout
            root = (layout.split and layout.split.split_id) or layout.block_id or root
          end
        elseif layer.kind == "floating" then
          for _, block in ipairs(layer.blocks or {}) do
            local copy = {}
            for field, value in pairs(block) do
              copy[field] = value
            end
            copy.layer = layer
            floating[#floating + 1] = copy
          end
        end
      end
      return {
        id = win.window_id,
        root = root,
        tiled = tiled,
        floating = floating,
        focused = win.focused_block_id,
        revision = view.revision,
      }
    end
  end
  return nil
end

-- The `{ x, y, width, height }` rectangle a tiled block occupies, or nil for a
-- floating or detached block. Callers use it to tell whether two panes already
-- share a column before they ask Rex to move one.
function M.rect(view, block_id)
  local function walk(node)
    if not node then
      return nil
    end
    if node.block_id == block_id then
      return node.rect
    end
    if node.split then
      return walk(node.split.before) or walk(node.split.after)
    end
    return nil
  end
  for _, win in ipairs(view and view.windows or {}) do
    for _, layer in ipairs(win.layers or {}) do
      local rect = walk(layer.layout)
      if rect then
        return rect
      end
    end
  end
  return nil
end

-- The vertical split that has `block_id` below it, and the first block above
-- it. This is the split the 35% rule names: ttt takes the after side and the
-- pane above it keeps the rest. Nil when the block is not below another one.
function M.split_above(view, window_id, block_id)
  local function first(node)
    if not node then
      return nil
    end
    if node.block_id then
      return node.block_id
    end
    return first(node.split and node.split.before)
  end
  local function walk(node)
    if not node or not node.split then
      return nil
    end
    local split = node.split
    if split.direction == "vertical" and split.after and split.after.block_id == block_id then
      return split, first(split.before)
    end
    -- Both results matter, so `or` must not collapse the recursion.
    local found, above = walk(split.before)
    if found then
      return found, above
    end
    return walk(split.after)
  end
  for _, win in ipairs(view and view.windows or {}) do
    if not window_id or win.window_id == window_id then
      for _, layer in ipairs(win.layers or {}) do
        local split, above = walk(layer.layout)
        if split then
          return split, above
        end
      end
    end
  end
  return nil
end

-- Tiled blocks first, then floating ones, in the order a close should see
-- them. Callers that only reason about the layout use `window.tiled`.
function M.visible(window)
  local blocks = {}
  for _, block in ipairs(window and window.tiled or {}) do
    blocks[#blocks + 1] = block
  end
  for _, block in ipairs(window and window.floating or {}) do
    blocks[#blocks + 1] = block
  end
  return blocks
end

-- The blocks the person can see and act on: tiled blocks plus floating ones
-- whose layer is not minimized. A minimized layer still exists and still runs
-- its program, so close accounting uses `visible`, but nothing may adopt it or
-- treat it as the window's working directory while it is put away.
function M.active(window)
  local blocks = {}
  for _, block in ipairs(window and window.tiled or {}) do
    blocks[#blocks + 1] = block
  end
  for _, block in ipairs(window and window.floating or {}) do
    local state = block.layer and block.layer.state
    if state ~= "minimized" then
      blocks[#blocks + 1] = block
    end
  end
  return blocks
end

function M.process(session_id, block_id)
  local ok, result, err = pcall(rex.call, "block.method", {
    session_id = session_id,
    block_id = block_id,
    method = "process",
  })
  if not ok then
    return nil, result
  end
  return result, err
end

-- ttt prints no OSC 7, so process.foreground.cwd is the only dependable
-- directory. The first ancestor is a fallback for a wrapper process.
function M.cwd_from_process(process)
  if type(process) ~= "table" then
    return nil
  end
  local foreground = process.foreground
  if foreground and type(foreground.cwd) == "string" and foreground.cwd:sub(1, 1) == "/" then
    return foreground.cwd
  end
  local ancestor = process.ancestors and process.ancestors[1]
  if ancestor and type(ancestor.cwd) == "string" and ancestor.cwd:sub(1, 1) == "/" then
    return ancestor.cwd
  end
  return nil
end

function M.cwd_of(session_id, block_id)
  local process, err = M.process(session_id, block_id)
  if not process then
    return nil, err
  end
  local cwd = M.cwd_from_process(process)
  if not cwd then
    return nil, "no working directory"
  end
  return cwd, nil, process
end

-- A tab can hold a dead agent pane and a live ttt pane. Prefer the block the
-- caller names, then a live ttt, then any other terminal in the tab.
function M.window_cwd(session_id, window, preferred)
  local seen = {}
  local function try(block)
    if not block or not block.block_id or seen[block.block_id] then
      return nil
    end
    seen[block.block_id] = true
    local found = M.cwd_of(session_id, block.block_id)
    return found
  end

  local cwd = try(preferred)
  if cwd then
    return cwd
  end
  -- A minimized floating ttt is put away: prefer a ttt the person can see,
  -- then any other active terminal, so a hidden pane is not the fallback.
  local active = M.active(window)
  cwd = try(M.find(active, function(block)
    return M.live_ttt(session_id, block)
  end))
  if cwd then
    return cwd
  end
  for _, block in ipairs(active) do
    cwd = try(block)
    if cwd then
      return cwd
    end
  end
  return nil
end

local function program_name(value)
  if type(value) ~= "string" or value == "" then
    return nil
  end
  local name = value:match("([^/\\]+)$") or value
  return (name:gsub("^%-", ""))
end

function M.program_is(process, wanted)
  local foreground = process and process.foreground
  if not foreground then
    return false
  end
  return program_name(foreground.script) == wanted
    or program_name(foreground.argv0) == wanted
    or program_name(foreground.name) == wanted
end

local SHELLS = {
  ash = true,
  bash = true,
  dash = true,
  fish = true,
  ksh = true,
  mksh = true,
  nu = true,
  oksh = true,
  pdksh = true,
  sh = true,
  yash = true,
  zsh = true,
}

-- fish and nu are shells but not POSIX, so the `cd … && exec env …` line the
-- actions write into a pane is not safe there.
local POSIX_SHELLS = {
  ash = true,
  bash = true,
  dash = true,
  ksh = true,
  mksh = true,
  oksh = true,
  pdksh = true,
  sh = true,
  yash = true,
  zsh = true,
}

-- A shell at its prompt has no script of its own. `bash /path/script.sh`
-- reports the shell as the foreground program and the script beside it, so a
-- shell with a `script` is running something and is not a prompt.
function M.prompt_shell(process)
  local foreground = process and process.foreground
  if not foreground then
    return false
  end
  if type(foreground.script) == "string" and foreground.script ~= "" then
    return false
  end
  return SHELLS[program_name(foreground.argv0) or ""]
    or SHELLS[program_name(foreground.name) or ""]
    or false
end

-- A pane is provably dead only when Rex recorded an exit or a shell sits at
-- its prompt. A missing foreground is unknown, not dead: a live detached or
-- background program reports no foreground, and closing it would kill it.
-- A shell running a script is unknown for the same reason: the foreground is
-- readable, but the pane is busy. An unreadable process is unknown too.
function M.dead_pane(process)
  if not process then
    return false
  end
  return process.last_exit ~= nil or M.prompt_shell(process)
end

function M.is_posix_shell(process)
  local foreground = process and process.foreground
  if not foreground then
    return false
  end
  return POSIX_SHELLS[program_name(foreground.argv0) or ""]
    or POSIX_SHELLS[program_name(foreground.name) or ""]
    or false
end

-- Unix sockets cap the whole path at about 107 bytes, and ttt puts sockets
-- under TMPDIR. Keep the directory short but stable: the daemon derives it
-- again after a restart, so it must not depend on time or pid.
local function path_token(value)
  local text = tostring(value)
  -- Take the random tail of a UUID: the leading groups are a timestamp, and a
  -- session and its first window share it.
  local tail = text:match("(%x+)$")
  if tail and #tail >= 8 then
    return tail:sub(-8)
  end
  -- Not a UUID this scheme knows. Keep both ends so two values cannot collapse
  -- to the same token just because they share a prefix.
  local clean = text:gsub("%W", "")
  if clean == "" then
    return "anonanon"
  end
  return clean:sub(1, 4) .. clean:sub(-4)
end

-- One runtime directory per session and window. It lives under the user's
-- cache, not /tmp: the sockets inside it take commands from anyone who can
-- reach them, and a world-writable /tmp entry can be replaced by another
-- account. The path is pinned to $HOME/.cache and ignores XDG_CACHE_HOME:
-- the Rex ttt plugin's fs.read grant is the literal ~/.cache/anix/ttt, so any
-- other root would name a directory the plugin cannot read.
function M.runtime_dir(session_id, window_id)
  local home = os.getenv("HOME")
  if not home or home == "" then
    return nil
  end
  return home .. "/.cache/anix/ttt/" .. path_token(session_id) .. "-" .. path_token(window_id)
end

function M.ensure_dir(dir, mkdir, chmod)
  local result, err = rex.exec({ mkdir, "-p", "-m", "700", dir })
  if not result then
    return nil, err
  end
  if not result.ok then
    return nil, (result.stderr ~= "" and result.stderr or ("exit " .. tostring(result.code)))
  end
  -- -m only applies to a directory mkdir creates; fix a pre-existing one too.
  if chmod then
    local fixed, chmod_err = rex.exec({ chmod, "700", dir })
    if not fixed then
      return nil, chmod_err
    end
    if not fixed.ok then
      return nil, (fixed.stderr ~= "" and fixed.stderr or ("chmod exit " .. tostring(fixed.code)))
    end
  end
  return true
end

-- A missing directory silently sends Rex back to $HOME, so check before it
-- becomes a pane's working directory.
function M.dir_exists(dir, test)
  if not test then
    return nil
  end
  local result = rex.exec({ test, "-d", dir })
  return result ~= nil and result.ok == true
end

function M.ttt_env(dir)
  return { TMPDIR = dir }
end

function M.terminal_layout(command, cwd, label, env, path_prepend)
  local options = { command = command, cwd = cwd }
  if env then
    options.env = env
  end
  if path_prepend then
    options.path_prepend = path_prepend
  end
  return rex.layout.block{
    flavor = M.SHELL,
    label = label,
    options = options,
  }
end

return M
