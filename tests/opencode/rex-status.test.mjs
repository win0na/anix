import test from "node:test";
import assert from "node:assert/strict";

import {
  assistantMessage,
  clean,
  createStatusReporter,
  encodeProgramStatus,
  recordID,
} from "../../nix/home/default/opencode/rex-status/core.js";

class FakeClock {
  constructor(start = 1_000_000) {
    this.time = start;
    this.next = 0;
    this.timers = new Map();
    this.now = () => this.time;
    this.setTimeout = (callback, ms) => {
      const id = ++this.next;
      this.timers.set(id, { at: this.time + ms, callback });
      return id;
    };
    this.clearTimeout = (id) => {
      this.timers.delete(id);
    };
  }

  advance(ms) {
    const end = this.time + ms;
    for (;;) {
      let due;
      for (const [id, timer] of this.timers) {
        if (timer.at <= end && (!due || timer.at < due.at)) due = { id, ...timer };
      }
      if (!due) break;
      this.timers.delete(due.id);
      this.time = due.at;
      due.callback();
    }
    this.time = end;
  }
}

function harness({
  statuses = new Map(),
  sessions = [],
  permissions = {},
  forms = {},
  messages = {},
  pending = {},
  visibleIDs,
  familyOf,
  maxWait,
} = {}) {
  const clock = new FakeClock();
  const events = [];
  const reporter = createStatusReporter({
    statusOf: (id) => statuses.get(id) ?? "idle",
    sessionOf: (id) => sessions.find((session) => session.id === id),
    visibleIDs: visibleIDs ?? (() => sessions.map((session) => session.id)),
    familyOf: familyOf ?? ((id) => [id]),
    permissionsOf: (id) => permissions[id] ?? [],
    formsOf: (id) => forms[id] ?? [],
    pendingOf: (id) => pending[id] ?? [],
    rootOf: (id) => {
      let current = sessions.find((session) => session.id === id);
      const seen = new Set();
      while (current?.parentID && !seen.has(current.parentID)) {
        seen.add(current.parentID);
        current = sessions.find((session) => session.id === current.parentID);
      }
      return current?.id ?? id;
    },
    messagesOf: (id) => messages[id] ?? [],
    emit: (status) => events.push(status),
    now: clock.now,
    schedule: clock.setTimeout,
    cancel: clock.clearTimeout,
    ...(maxWait === undefined ? {} : { maxWait }),
  });
  return { clock, events, reporter, statuses };
}

function rootFamily(sessions) {
  return (id) => {
    const found = [];
    const root = (() => {
      let current = sessions.find((session) => session.id === id);
      const seen = new Set();
      while (current?.parentID && !seen.has(current.parentID)) {
        seen.add(current.parentID);
        current = sessions.find((session) => session.id === current.parentID);
      }
      return current?.id ?? id;
    })();
    for (const session of sessions) {
      let current = session;
      const seen = new Set();
      while (current?.id && !seen.has(current.id)) {
        seen.add(current.id);
        if (current.id === root) {
          found.push(session.id);
          break;
        }
        current = sessions.find((item) => item.id === current.parentID);
      }
    }
    return found.includes(root) ? found : [root, ...found];
  };
}

test("done is emitted only after the native working set leaves running", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const statuses = new Map([["ses_abc", "running"]]);
  const messages = {
    ses_abc: [{ type: "assistant", content: [{ type: "text", text: "All green" }] }],
  };
  const { clock, events, reporter } = harness({ sessions, statuses, messages });

  reporter.handle({ type: "session.execution.started", data: { sessionID: "ses_abc" } });
  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });

  clock.advance(250);
  assert.equal(events.length, 0, "no done record while native still says running");

  statuses.set("ses_abc", "idle");
  clock.advance(300);

  const record = events.find((event) => event.id === "ses_abc");
  assert.ok(record, "per-session done record");
  assert.equal(record.state, "done");
  assert.equal(record.app, "opencode");
  assert.equal(record.title, "Fix tests");
  assert.equal(record.message, "All green");

  const root = events.find((event) => event.id === undefined && event.state === "done");
  assert.ok(root, "root done summary");
  assert.equal(root.message, "All green");
});

test("a store that is already idle waits the full 250 ms", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(249);
  assert.equal(events.length, 0);
  clock.advance(1);
  assert.equal(events.filter((event) => event.state === "done").length, 2);
});

test("pending work keeps the native working set busy until it clears", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const pending = { ses_abc: [{ type: "user" }] };
  const { clock, events, reporter } = harness({ sessions, pending });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(500);
  assert.equal(events.length, 0);

  pending.ses_abc = [{ type: "synthetic" }];
  clock.advance(300);
  assert.equal(events.filter((event) => event.state === "done").length, 2);
});

test("failed maps to error with the event message", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({
    type: "session.execution.failed",
    data: { sessionID: "ses_abc", error: { type: "x", message: "boom" } },
  });
  clock.advance(250);

  const record = events.find((event) => event.id === "ses_abc");
  assert.equal(record.state, "error");
  assert.equal(record.message, "boom");
});

test("execution.started clears the done record and the root summary", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(250);
  const before = events.length;

  reporter.handle({ type: "session.execution.started", data: { sessionID: "ses_abc" } });

  assert.deepEqual(events.slice(before), [
    { state: "clear", id: "ses_abc" },
    { state: "idle", app: "opencode" },
  ]);
});

test("execution.started does not clear a record native already made working", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const statuses = new Map();
  const { clock, events, reporter } = harness({ sessions, statuses });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(250);
  const before = events.length;

  statuses.set("ses_abc", "running");
  reporter.handle({ type: "session.execution.started", data: { sessionID: "ses_abc" } });

  const emitted = events.slice(before);
  assert.equal(emitted.filter((event) => event.state === "clear" && event.id === "ses_abc").length, 0);
  assert.deepEqual(emitted, []);
});

test("interruption clears the pending result instead of reporting done", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  reporter.handle({ type: "session.execution.interrupted", data: { sessionID: "ses_abc" } });
  clock.advance(1_000);

  assert.equal(events.filter((event) => event.state === "done").length, 0);
});

test("session.deleted drops the pending result", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  reporter.handle({ type: "session.deleted", data: { sessionID: "ses_abc" } });
  clock.advance(1_000);

  assert.equal(events.filter((event) => event.state === "done").length, 0);
});

test("deleting a session after it leaves the view clears its root record", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(250);
  const before = events.length;

  // The session is gone from the native view before the delete event.
  sessions.length = 0;
  reporter.handle({ type: "session.deleted", data: { sessionID: "ses_abc" } });

  assert.deepEqual(events.slice(before), [
    { state: "clear", id: "ses_abc" },
    { state: "idle", app: "opencode" },
  ]);
});

test("dispose clears done records but leaves a native working record", () => {
  const sessions = [
    { id: "ses_done", title: "Done" },
    { id: "ses_busy", title: "Busy" },
  ];
  const statuses = new Map([
    ["ses_done", "idle"],
    ["ses_busy", "idle"],
  ]);
  const { clock, events, reporter } = harness({ sessions, statuses });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_done" } });
  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_busy" } });
  clock.advance(250);
  const before = events.length;

  statuses.set("ses_busy", "running");
  reporter.dispose();

  const after = events.slice(before);
  assert.ok(after.some((event) => event.state === "clear" && event.id === "ses_done"));
  assert.ok(!after.some((event) => event.state === "clear" && event.id === "ses_busy"));
});

test("deleting a visible root clears after the view drops it", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  let visible = ["ses_abc"];
  const { clock, events, reporter } = harness({
    sessions,
    visibleIDs: () => visible,
  });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(250);
  const before = events.length;

  // The delete event still sees the root in the view; the next tick does not.
  reporter.handle({ type: "session.deleted", data: { sessionID: "ses_abc" } });
  visible = [];
  clock.advance(250);

  assert.deepEqual(events.slice(before), [
    { state: "clear", id: "ses_abc" },
    { state: "idle", app: "opencode" },
  ]);
});

test("deleting a child keeps its finished visible root record", () => {
  const sessions = [
    { id: "ses_root", title: "Root" },
    { id: "ses_child", parentID: "ses_root", title: "Child" },
  ];
  const { clock, events, reporter } = harness({
    sessions,
    visibleIDs: () => ["ses_root"],
    familyOf: rootFamily(sessions),
  });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_child" } });
  clock.advance(250);
  const before = events.length;

  sessions.splice(1, 1);
  reporter.handle({ type: "session.deleted", data: { sessionID: "ses_child" } });
  clock.advance(1_000);

  assert.equal(events.slice(before).filter((event) => event.state === "idle").length, 0);
});

test("deleting an unrelated session keeps another root's done record", () => {
  const sessions = [
    { id: "ses_done", title: "Finished" },
    { id: "ses_other", title: "Other" },
  ];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_done" } });
  clock.advance(250);
  const before = events.length;

  sessions.splice(1, 1);
  reporter.handle({ type: "session.deleted", data: { sessionID: "ses_other" } });

  assert.deepEqual(events.slice(before), []);
});

test("focus clears the per-session record and restores root idle", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(250);
  const before = events.length;

  reporter.focus("ses_abc");

  assert.deepEqual(events.slice(before), [
    { state: "clear", id: "ses_abc" },
    { state: "idle", app: "opencode" },
  ]);
});

test("visible root completion is suppressed while another visible session runs or is blocked", () => {
  const sessions = [
    { id: "ses_abc", title: "Fix tests" },
    { id: "ses_other", title: "Other" },
  ];
  const statuses = new Map([["ses_other", "running"]]);
  const running = harness({ sessions, statuses });
  running.reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  running.clock.advance(250);
  assert.equal(running.events.find((event) => event.id === "ses_abc").state, "done");
  assert.equal(running.events.filter((event) => event.id === undefined).length, 0);

  const blocked = harness({ sessions, permissions: { ses_other: [{ id: "p1" }] } });
  blocked.reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  blocked.clock.advance(250);
  assert.equal(blocked.events.find((event) => event.id === "ses_abc").state, "done");
  assert.equal(blocked.events.filter((event) => event.id === undefined).length, 0);
});

test("events outside the native view are ignored", () => {
  const sessions = [
    { id: "ses_seen", title: "Seen" },
    { id: "ses_hidden", title: "Hidden" },
  ];
  const { clock, events, reporter } = harness({ sessions, visibleIDs: () => ["ses_seen"] });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_hidden" } });
  clock.advance(1_000);

  assert.deepEqual(events, []);
});

test("deleting a session after it leaves the view cancels its pending result", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  let visible = ["ses_abc"];
  const { clock, events, reporter } = harness({
    sessions,
    visibleIDs: () => visible,
  });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  visible = [];
  reporter.handle({ type: "session.deleted", data: { sessionID: "ses_abc" } });
  clock.advance(1_000);

  assert.deepEqual(events, []);
});

test("child completion still produces a root summary when the family is idle", () => {
  const sessions = [
    { id: "ses_root", title: "Root" },
    { id: "ses_child", parentID: "ses_root", title: "Child" },
  ];
  const { clock, events, reporter } = harness({
    sessions,
    visibleIDs: () => ["ses_root"],
    familyOf: rootFamily(sessions),
  });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_child" } });
  clock.advance(250);

  assert.equal(events.find((event) => event.id === "ses_child").state, "done");
  const root = events.find((event) => event.id === undefined);
  assert.equal(root.state, "done");
  assert.equal(root.title, "Root");
});

test("child completion does not claim root done while the root is running", () => {
  const sessions = [
    { id: "ses_root", title: "Root" },
    { id: "ses_child", parentID: "ses_root", title: "Child" },
  ];
  const statuses = new Map([["ses_root", "running"]]);
  const { clock, events, reporter } = harness({
    sessions,
    statuses,
    visibleIDs: () => ["ses_root"],
    familyOf: rootFamily(sessions),
  });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_child" } });
  clock.advance(250);

  assert.equal(events.find((event) => event.id === "ses_child").state, "done");
  assert.equal(events.filter((event) => event.id === undefined).length, 0);
});

test("root completion does not claim root done while a child is running", () => {
  const sessions = [
    { id: "ses_root", title: "Root" },
    { id: "ses_child", parentID: "ses_root", title: "Child" },
  ];
  const statuses = new Map([["ses_child", "running"]]);
  const { clock, events, reporter } = harness({
    sessions,
    statuses,
    visibleIDs: () => ["ses_root"],
    familyOf: rootFamily(sessions),
  });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_root" } });
  clock.advance(250);

  assert.equal(events.find((event) => event.id === "ses_root"), undefined);
  assert.equal(events.filter((event) => event.id === undefined).length, 0);
});

test("a permission during the delay suppresses done", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const permissions = {};
  const { clock, events, reporter } = harness({ sessions, permissions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  permissions.ses_abc = [{ id: "p1" }];
  clock.advance(250);

  assert.equal(events.filter((event) => event.state === "done").length, 0);
});

test("root removal uses idle and leaves unrelated records alone", () => {
  const sessions = [
    { id: "ses_abc", title: "Fix tests" },
    { id: "ses_xyz", title: "Other" },
  ];
  const { clock, events, reporter } = harness({ sessions });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_xyz" } });
  clock.advance(250);
  const before = events.length;

  reporter.handle({ type: "session.execution.started", data: { sessionID: "ses_abc" } });

  const emitted = events.slice(before);
  assert.deepEqual(emitted, [
    { state: "clear", id: "ses_abc" },
    { state: "idle", app: "opencode" },
  ]);
  assert.ok(!events.some((event) => event.state === "clear" && event.id === undefined));
  assert.ok(!events.some((event) => event.state === "clear" && event.id === "ses_xyz"));
});

test("a stuck native working set drops the notification at the max wait", () => {
  const sessions = [{ id: "ses_abc", title: "Fix tests" }];
  const statuses = new Map([["ses_abc", "running"]]);
  const { clock, events, reporter } = harness({ sessions, statuses, maxWait: 500 });

  reporter.handle({ type: "session.execution.succeeded", data: { sessionID: "ses_abc" } });
  clock.advance(2_000);

  assert.equal(events.filter((event) => event.state === "done").length, 0);
});

test("recordID uses the session id when valid and a stable hash otherwise", () => {
  assert.equal(recordID("ses_abc"), "ses_abc");
  assert.equal(recordID("a.b+c-d_e"), "a.b+c-d_e");
  assert.match(recordID("x".repeat(40)), /^ses_[0-9a-f]{16}$/);
  assert.equal(recordID("x".repeat(40)), recordID("x".repeat(40)));
  assert.match(recordID("bad/id"), /^ses_[0-9a-f]{16}$/);
});

test("clean strips control characters and enforces the byte limits", () => {
  assert.equal(clean("a\nb\tc\u0000d\u0085e"), "a b c d e");
  assert.equal(clean(undefined), "");
  assert.equal(Buffer.byteLength(clean("x".repeat(3_000))), 2048);
  const multibyte = clean("é".repeat(2_000));
  assert.equal(Buffer.byteLength(multibyte), 2048);
  assert.ok(!multibyte.includes("\ufffd"));
  assert.equal(Buffer.byteLength(clean("é".repeat(200), 192)), 192);
});

test("assistantMessage takes the last assistant text or error", () => {
  assert.equal(assistantMessage(undefined), "");
  assert.equal(
    assistantMessage([
      { type: "user" },
      { type: "assistant", content: [{ type: "text", text: "first" }] },
      { type: "assistant", content: [{ type: "text", text: "last" }] },
    ]),
    "last",
  );
  assert.equal(
    assistantMessage([{ type: "assistant", content: [], error: { message: "nope" } }]),
    "nope",
  );
});

test("encodeProgramStatus writes the raw OSC 7501 fallback", () => {
  assert.equal(encodeProgramStatus({ state: "clear" }), "\x1b]7501;state=clear\x1b\\");
  assert.equal(
    encodeProgramStatus({ state: "clear", id: "ses_abc" }),
    "\x1b]7501;state=clear:id=ses_abc\x1b\\",
  );
  assert.equal(
    encodeProgramStatus({
      state: "done",
      id: "ses_abc",
      app: "opencode",
      title: "Fix tests",
      message: "All green",
    }),
    `\x1b]7501;state=done:id=ses_abc:app=opencode:title=${Buffer.from("Fix tests").toString("base64")}:msg=${Buffer.from("All green").toString("base64")}\x1b\\`,
  );
});
