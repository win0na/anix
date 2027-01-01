import test from "node:test";
import assert from "node:assert/strict";

import {
  resolveRexSession,
  rexBinary,
} from "../../nix/home/default/opencode/rex-session-env/core.js";

test("resolves REX_SESSION from rex whoami when only REX_BLOCK is set", () => {
  const env = { REX_BLOCK: "block:test" };
  let call;
  const ok = resolveRexSession(
    env,
    (binary, args, options) => {
      call = { binary, args, options };
      return JSON.stringify({ session_id: "session:test" });
    },
    () => false,
  );
  assert.equal(ok, true);
  assert.equal(env.REX_SESSION, "session:test");
  assert.deepEqual(call.args, ["whoami", "--json"]);
  assert.equal(call.binary, "rex");
  assert.equal(call.options.encoding, "utf8");
});

test("prefers a rex binary from REX_BIN_DIR when it exists", () => {
  const env = { REX_BLOCK: "block:test", REX_BIN_DIR: "/opt/rex/bin" };
  let binary;
  resolveRexSession(
    env,
    (found) => {
      binary = found;
      return JSON.stringify({ session_id: "session:test" });
    },
    () => true,
  );
  assert.equal(binary, "/opt/rex/bin/rex");
});

test("does nothing when REX_SESSION is already set", () => {
  let called = false;
  const env = { REX_BLOCK: "block:test", REX_SESSION: "session:existing" };
  const ok = resolveRexSession(env, () => {
    called = true;
    return "{}";
  });
  assert.equal(ok, false);
  assert.equal(called, false);
  assert.equal(env.REX_SESSION, "session:existing");
});

test("does nothing outside a Rex block", () => {
  let called = false;
  const ok = resolveRexSession({}, () => {
    called = true;
    return "{}";
  });
  assert.equal(ok, false);
  assert.equal(called, false);
});

test("leaves the environment alone when rex fails or returns no session", () => {
  const env = { REX_BLOCK: "block:test" };
  assert.equal(
    resolveRexSession(env, () => {
      throw new Error("not running");
    }),
    false,
  );
  assert.equal(env.REX_SESSION, undefined);
  assert.equal(resolveRexSession(env, () => "{}"), false);
  assert.equal(env.REX_SESSION, undefined);
});

test("rexBinary falls back to PATH", () => {
  assert.equal(rexBinary({}, () => false), "rex");
});
