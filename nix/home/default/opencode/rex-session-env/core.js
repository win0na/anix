import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";

// Rex 1.0.1 does not export REX_SESSION, but oh-my-opencode-slim's Rex
// multiplexer requires both REX_SESSION and REX_BLOCK. Derive the session from
// `rex whoami` before OMO checks its admission. A missing binary, a failed
// command, or unparsable output leaves the environment alone; OMO then fails
// closed instead of splitting into the wrong session.

export function rexBinary(env = process.env, exists = existsSync) {
  const binDir = env.REX_BIN_DIR;
  if (binDir) {
    const candidate = join(binDir, "rex");
    if (exists(candidate)) return candidate;
  }
  return "rex";
}

export function resolveRexSession(
  env = process.env,
  run = execFileSync,
  exists = existsSync,
) {
  if (env.REX_SESSION?.trim() || !env.REX_BLOCK?.trim()) return false;
  try {
    const output = run(rexBinary(env, exists), ["whoami", "--json"], {
      encoding: "utf8",
      timeout: 2000,
      stdio: ["ignore", "pipe", "ignore"],
    });
    const session = JSON.parse(output)?.session_id;
    if (typeof session !== "string" || !session.trim()) return false;
    env.REX_SESSION = session.trim();
    return true;
  } catch {
    return false;
  }
}
