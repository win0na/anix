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

local function warn(message)
  if warned == message then
    return
  end
  warned = message
  ttt.log("warn", "rex-diff: " .. message)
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

local function poll()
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
  if #request.patch > 2 * 1024 * 1024 then
    warn("diff is too large for the diff view")
    return
  end
  if type(request.id) == "number" and request.id / 1e9 < os.time() - 600 then
    return
  end
  if type(ttt.open_diff) ~= "function" then
    warn("ttt.open_diff is missing")
    return
  end
  local path = type(request.path) == "string" and request.path or ""
  local title = type(request.title) == "string" and request.title or "diff"
  local opened, err = pcall(ttt.open_diff, title, {}, {}, path, false, request.patch)
  if not opened then
    warn("open_diff: " .. tostring(err))
  end
end

ttt.set_interval(200, poll)
