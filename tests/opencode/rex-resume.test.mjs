import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";

import {
  TOKEN_ENV,
  base64,
  clearReport,
  createLiveness,
  forgetToken,
  mac,
  recallToken,
  resumeReport,
  stripShellHook,
  stripToken,
} from "../../nix/home/default/opencode/rex-resume/osc.js";

const TEST_TOKEN = "test-token-not-a-secret";

test("the Rex token environment name is stable", () => {
  assert.equal(TOKEN_ENV, "OSC7577_TOKEN");
});

test("the server plugin registers the shell-create hook", async () => {
  const text = await readFile(
    new URL("../../nix/home/default/opencode/rex-resume/index.js", import.meta.url),
    "utf8",
  );
  assert.match(text, /Plugin\.define/);
  assert.match(text, /create\.before/);
  // The hook callback must return the mutated input; a bare call would let a
  // host that replaces rather than mutates keep the token.
  assert.match(text, /return stripShellHook\(input\)/);
});

test("the resume report is strictly newer than the previous one", async () => {
  const text = await readFile(
    new URL("../../nix/home/default/opencode/rex-resume/tui.js", import.meta.url),
    "utf8",
  );
  const publish = text.slice(text.indexOf("function publish"), text.indexOf("function poll"));
  assert.match(publish, /\(lastReported \+ 1\) \* 1000/);
  assert.doesNotMatch(publish, /lastReported \* 1000/);
  // A clear must advance the clock too, or a resume in the same second can
  // reuse the clear's timestamp.
  const clear = text.slice(text.indexOf("function clear"), text.indexOf("function publish"));
  assert.match(clear, /lastReported = Math\.floor\(now \/ 1000\)/);
});

test("the shell-create hook strips the token from the child environment", () => {
  const input = { command: "env", env: { [TOKEN_ENV]: TEST_TOKEN, HOME: "/home/x" } };
  assert.equal(stripShellHook(input), input);
  assert.equal(input.env[TOKEN_ENV], undefined);
  assert.equal(input.env.HOME, "/home/x");
});

test("clear is suppressed once terminal loss is signalled", () => {
  const liveness = createLiveness();
  assert.equal(liveness.allowClear(), true);
  liveness.signal();
  assert.equal(liveness.dying, true);
  assert.equal(liveness.allowClear(), false);
});

test("forgetToken removes the token from an environment but keeps it in memory", () => {
  const env = { [TOKEN_ENV]: TEST_TOKEN, PATH: "/bin" };
  const store = {};

  assert.equal(forgetToken(env, store), TEST_TOKEN);
  assert.equal(env[TOKEN_ENV], undefined);
  assert.equal(env.PATH, "/bin");
  assert.equal(store[Symbol.for("anix.rex.osc7577.token")], TEST_TOKEN);
  assert.equal(recallToken(env, store), TEST_TOKEN);
});

test("recallToken prefers a live environment value", () => {
  assert.equal(recallToken({ [TOKEN_ENV]: "live" }, {}), "live");
  assert.equal(recallToken({}, { [Symbol.for("anix.rex.osc7577.token")]: "stale" }), "stale");
});

test("stripToken removes the token from a shell hook input", () => {
  const input = { command: "env", env: { [TOKEN_ENV]: TEST_TOKEN, HOME: "/home/x" } };
  assert.equal(stripToken(input), input);
  assert.equal(input.env[TOKEN_ENV], undefined);
  assert.equal(input.env.HOME, "/home/x");
});

test("resumeReport encodes the OpenCode session and MAC", () => {
  const now = 1_795_543_200_000;
  const report = resumeReport({
    pid: 74_877,
    argv: ["opencode", "--session", "ses_abc"],
    cwd: "/home/user/project",
    token: TEST_TOKEN,
    now,
  });

  const argv = ["opencode", "--session", "ses_abc"];
  const body = `pid=74877:time=1795543200:argv=${argv.map(base64).join(",")}:cwd=${base64("/home/user/project")}`;
  // Literal vector: changing the body or MAC without updating the protocol
  // must fail here, not only at the computed form below.
  assert.equal(
    report,
    "\x1b]7577;pid=74877:time=1795543200:argv=b3BlbmNvZGU=,LS1zZXNzaW9u,c2VzX2FiYw==:cwd=L2hvbWUvdXNlci9wcm9qZWN0:mac=04c27aba6455ed2b5054d6511ed4a4685a14e5a7db1af9cc6de103372f375bf8\x1b\\",
  );
  const expected = `\x1b]7577;${body}:mac=${createHash("sha256").update(`${body}:${TEST_TOKEN}`).digest("hex")}\x1b\\`;

  assert.equal(report, expected);
  assert.equal(mac(body, TEST_TOKEN), createHash("sha256").update(`${body}:${TEST_TOKEN}`).digest("hex"));
});

test("resumeReport omits a cwd with control characters", () => {
  const report = resumeReport({
    pid: 1,
    argv: ["opencode"],
    cwd: "/home/user/bad\nname",
    token: TEST_TOKEN,
    now: 1_795_543_200_000,
  });
  assert.ok(!report.includes("cwd="));
});

test("resumeReport omits a relative working directory", () => {
  const report = resumeReport({
    pid: 1,
    argv: ["opencode"],
    cwd: "relative/dir",
    token: TEST_TOKEN,
    now: 1_795_543_200_000,
  });
  assert.match(report, /^\x1b\]7577;pid=1:time=1795543200:argv=.*:mac=[0-9a-f]{64}\x1b\\$/);
  assert.ok(!report.includes("cwd="));
});

test("clearReport emits the clear record for the same pid", () => {
  const now = 1_795_543_201_000;
  const report = clearReport({ pid: 74_877, token: TEST_TOKEN, now });
  const body = "pid=74877:time=1795543201:clear=1";
  assert.equal(
    report,
    `\x1b]7577;${body}:mac=${createHash("sha256").update(`${body}:${TEST_TOKEN}`).digest("hex")}\x1b\\`,
  );
});

test("resumeReport rejects missing inputs instead of writing a bad report", () => {
  assert.throws(() => resumeReport({ pid: 0, argv: ["x"], token: TEST_TOKEN }), /pid/);
  assert.throws(() => resumeReport({ pid: 1, argv: [], token: TEST_TOKEN }), /argv/);
  assert.throws(() => resumeReport({ pid: 1, argv: ["x"] }), /token/);
  assert.throws(() => clearReport({ pid: 1 }), /token/);
});

test("the TUI plugin is registered in cli.json", async () => {
  const cli = JSON.parse(
    await readFile(new URL("../../nix/home/default/opencode/cli.json", import.meta.url), "utf8"),
  );
  assert.ok(cli.plugins.includes("./rex-resume"));
});
