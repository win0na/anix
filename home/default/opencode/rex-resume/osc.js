// OSC 7577 (Program Resume Protocol) report helpers.
//
// The protocol is Rex's, not OpenCode's: a program proves it knows the token
// Rex placed in the environment with a plain SHA-256 of the body plus token.
// See https://www.superlogical.com/rex/docs/build/program-resume
import { createHash } from "node:crypto";
import { isAbsolute } from "node:path";

export const TOKEN_ENV = "OSC7577_TOKEN";
// Kept in memory because both halves remove the token from the environment:
// shell children must not inherit it, but the TUI still needs it to report.
export const TOKEN_SLOT = Symbol.for("anix.rex.osc7577.token");

export function rememberToken(env = process.env, store = globalThis) {
  const value = env[TOKEN_ENV];
  if (typeof value === "string" && value.length > 0) {
    store[TOKEN_SLOT] = value;
    return value;
  }
  return undefined;
}

export function recallToken(env = process.env, store = globalThis) {
  const value = env[TOKEN_ENV];
  if (typeof value === "string" && value.length > 0) {
    store[TOKEN_SLOT] = value;
    return value;
  }
  const saved = store[TOKEN_SLOT];
  return typeof saved === "string" && saved.length > 0 ? saved : undefined;
}

// Remove the token from the environment children see, keeping it available to
// the TUI half for this process. Never put the token on a command line.
export function forgetToken(env = process.env, store = globalThis) {
  const value = rememberToken(env, store);
  delete env[TOKEN_ENV];
  return value;
}

/// The shell-create hook body, exported so its behavior is testable without
/// loading the OpenCode plugin runtime.
export function stripShellHook(input) {
  stripToken(input);
  return input;
}

export function stripToken(input) {
  if (input && input.env && Object.hasOwn(input.env, TOKEN_ENV)) {
    delete input.env[TOKEN_ENV];
  }
  return input;
}

// Terminal loss must not erase the resume record: during SIGHUP/SIGTERM the
// TUI may be disposed before the pty is gone, so skip the clear report.
export function createLiveness() {
  let dying = false;
  return {
    get dying() {
      return dying;
    },
    signal() {
      dying = true;
    },
    allowClear() {
      return !dying;
    },
  };
}

export function base64(value) {
  return Buffer.from(value, "utf8").toString("base64");
}

export function mac(body, token) {
  return createHash("sha256")
    .update(`${body}:${token}`, "utf8")
    .digest("hex");
}

function seconds(now) {
  return Math.floor(now / 1000);
}

export function resumeReport({ pid, argv, cwd, token, now = Date.now() }) {
  if (!Number.isInteger(pid) || pid <= 0) throw new Error("pid must be a positive integer");
  if (!Array.isArray(argv) || argv.length === 0) throw new Error("argv must not be empty");
  if (typeof token !== "string" || token.length === 0) throw new Error("token is required");

  const fields = [`pid=${pid}`, `time=${seconds(now)}`, `argv=${argv.map(base64).join(",")}`];
  // OSC 7577 forbids control characters in the decoded cwd. A newline in a
  // directory name would invalidate the whole report, so omit it instead.
  if (
    typeof cwd === "string" &&
    isAbsolute(cwd) &&
    !/[\u0000-\u001f\u007f-\u009f]/.test(cwd)
  ) {
    fields.push(`cwd=${base64(cwd)}`);
  }
  const body = fields.join(":");
  return `\x1b]7577;${body}:mac=${mac(body, token)}\x1b\\`;
}

export function clearReport({ pid, token, now = Date.now() }) {
  if (!Number.isInteger(pid) || pid <= 0) throw new Error("pid must be a positive integer");
  if (typeof token !== "string" || token.length === 0) throw new Error("token is required");

  const body = `pid=${pid}:time=${seconds(now)}:clear=1`;
  return `\x1b]7577;${body}:mac=${mac(body, token)}\x1b\\`;
}
