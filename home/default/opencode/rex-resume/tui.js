// TUI half of the Rex resume integration.
//
// The TUI is the process that owns the terminal inside a Rex block, so it
// reports how to bring itself back: `opencode --session <root>`. The record is
// replaced by a new report and cleared when the TUI disposes. Register it in
// cli.json, not tui.jsonc: the server half in opencode.json cannot see the
// token in the TUI process environment.
import { Plugin } from "@opencode/plugin/tui";
import { clearReport, createLiveness, forgetToken, recallToken, resumeReport } from "./osc.js";

const STATE = Symbol.for("anix.rex.resume.tui");
const ROUTE_POLL_MS = 100;

function sessionID(context) {
  const route = context.ui.router.current();
  const id = route?.type === "session" ? route.sessionID : undefined;
  return typeof id === "string" && id && id !== "dummy" ? id : undefined;
}

function rootOf(context, id) {
  try {
    const root = context.data.session.root(id);
    return typeof root === "string" && root ? root : id;
  } catch {
    return id;
  }
}

function directoryOf(context, id) {
  const directory = context.data.session.get(id)?.location?.directory;
  if (typeof directory === "string" && directory) return directory;
  return typeof context.location?.directory === "string" ? context.location.directory : process.cwd();
}

export default Plugin.define({
  id: "rex-resume.tui",
  setup(context) {
    const token = recallToken();
    if (!token) return;
    // The symbol keeps the token for this report; removing it from the
    // environment stops TUI-spawned children from inheriting it.
    forgetToken();
    const liveness = createLiveness();

    const previous = globalThis[STATE];
    previous?.dispose?.();

    let disposed = false;
    let lastRoot;
    let deletedRoot;
    let lastReported = 0;

    function sessionExists(id) {
      try {
        return Boolean(context.data.session.get(id));
      } catch {
        // A throwing lookup must not suppress a live session's report.
        return true;
      }
    }

    function write(report) {
      try {
        process.stdout.write(report);
      } catch {}
    }

    function clear() {
      if (lastRoot === undefined || !liveness.allowClear()) return;
      // The clear must be strictly newer than the report's seconds.
      const now = Math.max(Date.now(), (lastReported + 1) * 1000);
      write(clearReport({ pid: process.pid, token, now }));
      lastReported = Math.floor(now / 1000);
      lastRoot = undefined;
    }

    function publish(id) {
      try {
        if (typeof id !== "string" || !id || id === "dummy") return;
        const root = rootOf(context, id);
        if (!root || root === lastRoot) return;
        // The router can still report a deleted session on the next poll. Do
        // not undo the clear by writing a resume record for a session that no
        // longer exists; a real reused id resolves, so it publishes again.
        if (root === deletedRoot && !sessionExists(root)) return;
        if (root !== deletedRoot) deletedRoot = undefined;
        // Strictly newer than the previous report, as clear() already is.
        const now = Math.max(Date.now(), (lastReported + 1) * 1000);
        write(resumeReport({
          pid: process.pid,
          argv: ["opencode", "--session", root],
          cwd: directoryOf(context, root),
          token,
          now,
        }));
        lastRoot = root;
        lastReported = Math.floor(now / 1000);
      } catch {
        // The session/route can disappear between the timer and the lookup.
        // Keep the TUI alive and retry on the next tick.
      }
    }

    function poll() {
      if (disposed) return;
      try {
        const id = sessionID(context);
        if (id) publish(id);
      } catch {
        // A throwing view API must not escape the interval callback.
      }
    }

    const unsubscribe = context.data.listen(({ details }) => {
      if (disposed) return;
      const data = details?.data;
      if (details?.type === "session.deleted" && data?.sessionID === lastRoot) {
        deletedRoot = lastRoot;
        clear();
      }
    });

    const handlers = new Map();
    for (const signal of ["SIGHUP", "SIGTERM"]) {
      const handler = () => {
        // SIGHUP means the terminal is gone; never send a clear after it.
        // SIGTERM may be a normal shutdown, so only treat it as terminal loss
        // when this plugin is the only listener. A listener suppresses Node's
        // default termination, so re-raise when we own the signal.
        if (signal === "SIGHUP" || process.listenerCount(signal) === 1) {
          liveness.signal();
        }
        if (process.listenerCount(signal) === 1) {
          process.off(signal, handler);
          process.kill(process.pid, signal);
        }
      };
      handlers.set(signal, handler);
      process.on(signal, handler);
    }

    const timer = setInterval(poll, ROUTE_POLL_MS);
    poll();

    function dispose() {
      if (disposed) return;
      disposed = true;
      clearInterval(timer);
      unsubscribe();
      for (const [signal, handler] of handlers) process.off(signal, handler);
      clear();
      if (globalThis[STATE] === handle) delete globalThis[STATE];
    }

    const handle = { dispose };
    globalThis[STATE] = handle;
    return dispose;
  },
});
