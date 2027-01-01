// TUI half of Rex's terminal status support.
//
// OpenCode 2.4.3 is the native OSC 7501 emitter: it owns idle, working and
// blocked. This plugin adds only done/error, writing through the renderer so
// its frame accounting stays intact. Register it in cli.json, not tui.jsonc.
import { Plugin } from "@opencode/plugin/tui";
import { createStatusReporter, encodeProgramStatus } from "./core.js";

const ROUTE_POLL_MS = 100;

function report(renderer, status) {
  if (renderer && typeof renderer.setProgramStatus === "function") {
    try {
      // The renderer's contract is authoritative; do not write a second raw
      // frame when it exists and accepts (or rejects) the report.
      renderer.setProgramStatus(status);
      return true;
    } catch {}
  }
  // A report rejected because the renderer is closing must not be written
  // around it; the raw fallback can race frame accounting otherwise.
  if (renderer?.isDestroyed) return false;
  try {
    process.stdout.write(encodeProgramStatus(status));
    return true;
  } catch {
    return false;
  }
}

export default Plugin.define({
  id: "rex-status",
  setup(context) {
    const rootID = (id) => {
      try {
        return context.data.session.root(id);
      } catch {
        return id;
      }
    };
    const reporter = createStatusReporter({
      statusOf: (id) => context.data.session.status(id),
      sessionOf: (id) => context.data.session.get(id),
      // The native emitter watches open tabs plus the viewed session, each
      // with its whole family. Mirror that so a background session cannot
      // suppress or admit the root summary.
      visibleIDs: () => {
        const route = context.ui.router.current();
        const viewed = route?.type === "session" ? rootID(route.sessionID) : undefined;
        const tabs = context.ui.tabs.enabled()
          ? context.ui.tabs.list().map((tab) => tab.sessionID)
          : [];
        return [...new Set([...(viewed ? [viewed] : []), ...tabs])];
      },
      familyOf: (id) => {
        const members = context.data.session.family(id) ?? [];
        return members.includes(id) ? members : [id, ...members];
      },
      permissionsOf: (id) => context.data.session.permission.list(id),
      formsOf: (id) => context.data.session.form.list(id),
      pendingOf: (id) => context.data.session.pending.list(id),
      rootOf: rootID,
      messagesOf: (id) => context.data.session.message.list(id),
      emit: (status) => report(context.renderer, status),
    });

    const unsubscribe = context.data.listen(({ details }) => reporter.handle(details));

    let current;
    function focus() {
      try {
        const route = context.ui.router.current();
        const id = route?.type === "session" ? route.sessionID : undefined;
        if (!id || id === current) return;
        current = id;
        reporter.focus(id);
      } catch {
        // A route can change between the timer and the lookup; keep the TUI
        // alive and retry on the next tick.
      }
    }

    focus();
    const timer = setInterval(focus, ROUTE_POLL_MS);
    return () => {
      clearInterval(timer);
      unsubscribe();
      reporter.dispose();
    };
  },
});
