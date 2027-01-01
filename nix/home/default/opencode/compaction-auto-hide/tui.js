import { Plugin } from "@opencode/plugin/tui";
import {
  autoHideFromOptions,
  collectCompactionRows,
  effectiveExpanded,
  expandedFromState,
  hasTextSelection,
  matchCompactionRows,
  supportedVersion,
  supportsRenderer,
  toggleExpanded,
} from "./core.js";

const SCAN_MS = 100;
const SCAN_DEBOUNCE_MS = 32;

function messagesFor(context, sessionID) {
  try {
    const messages = context.data.session.message.list(sessionID);
    return Array.isArray(messages) ? messages : [];
  } catch {
    return [];
  }
}

export default Plugin.define({
  id: "compaction-auto-hide",
  setup(context) {
    const autoHide = autoHideFromOptions(context.options);
    if (!autoHide) return;
    if (!supportedVersion(context.app?.version)) return;
    if (!supportsRenderer(context.renderer)) return;

    // Store only explicit per-message overrides. An absent entry follows the
    // autoHide setting; a clicked message persists its expanded state.
    const [state, updateState] = context.storage.store("state", {
      initial: { expanded: {} },
    });

    let overrides = expandedFromState(state);
    const pending = new Map();
    const patchedHeaders = new Map();
    const touchedBodies = new Map();
    const matchedMessages = new Map();
    let disposed = false;

    function scan() {
      if (disposed) return;

      const persisted = expandedFromState(state);
      for (const [messageID, value] of Object.entries(persisted)) {
        if (!pending.has(messageID)) overrides[messageID] = value;
      }

      const route = context.ui.router.current();
      const sessionID =
        route?.type === "session" ? route.sessionID : undefined;
      if (!sessionID) return;

      const rows = collectCompactionRows(context.renderer.root);
      if (rows.length === 0) return;
      const matches = matchCompactionRows(
        messagesFor(context, sessionID),
        rows,
      );

      for (const { row, message } of matches) {
        matchedMessages.set(message.id, message);
        const expanded = effectiveExpanded({
          autoHide,
          override: overrides[message.id],
          message,
        });
        if (!touchedBodies.has(row.bodyBox)) {
          touchedBodies.set(row.bodyBox, row.bodyBox.visible !== false);
        }
        if (row.bodyBox.visible !== expanded) {
          row.bodyBox.visible = expanded;
        }
        patchHeader(row.headerBox, message.id);
      }
    }

    function scanSafe() {
      if (disposed) return;
      try {
        scan();
      } catch {
        // A route or renderable can change between ticks; keep the TUI alive.
      }
    }

    function persistOverride(messageID, value, sequence) {
      updateState((draft) => {
        if (!draft.expanded || typeof draft.expanded !== "object") {
          draft.expanded = {};
        }
        draft.expanded[messageID] = value;
      })
        .catch(() => {
          if (pending.get(messageID) === sequence) {
            pending.delete(messageID);
            const persisted = expandedFromState(state);
            if (typeof persisted[messageID] === "boolean") {
              overrides[messageID] = persisted[messageID];
            } else {
              delete overrides[messageID];
            }
            scanSafe();
          }
        })
        .finally(() => {
          if (pending.get(messageID) === sequence) {
            pending.delete(messageID);
          }
        });
    }

    function toggle(messageID) {
      if (disposed || hasTextSelection(context.renderer)) return;
      const message = matchedMessages.get(messageID);
      if (!message) return;
      const next = toggleExpanded({
        autoHide,
        override: overrides[messageID],
        message,
      });
      overrides[messageID] = next;
      const sequence = (pending.get(messageID) ?? 0) + 1;
      pending.set(messageID, sequence);
      persistOverride(messageID, next, sequence);
      scanSafe();
    }

    function patchHeader(headerBox, messageID) {
      const existing = patchedHeaders.get(headerBox);
      if (existing) {
        existing.messageID = messageID;
        return;
      }
      if (!headerBox || !("onMouseUp" in headerBox)) return;
      const previous = headerBox._mouseListeners?.up;
      if (typeof previous === "function") return;

      const handler = () => {
        const current = patchedHeaders.get(headerBox);
        if (current) toggle(current.messageID);
      };
      headerBox.onMouseUp = handler;
      try {
        if (
          headerBox._mouseListeners &&
          headerBox._mouseListeners.up !== handler
        ) {
          headerBox.onMouseUp = null;
          return;
        }
      } catch {
        // Keep the handler when the listener field is unavailable.
      }
      patchedHeaders.set(headerBox, { handler, messageID, previous });
    }

    let scanTimer;
    function scheduleScan() {
      if (disposed || scanTimer !== undefined) return;
      scanTimer = setTimeout(() => {
        scanTimer = undefined;
        scanSafe();
      }, SCAN_DEBOUNCE_MS);
    }

    let unsubscribe = () => {};
    try {
      if (typeof context.data?.listen === "function") {
        unsubscribe = context.data.listen(scheduleScan) ?? unsubscribe;
      }
    } catch {
      // Polling below still applies the feature.
    }

    scanSafe();
    const interval = setInterval(scanSafe, SCAN_MS);

    return () => {
      disposed = true;
      clearInterval(interval);
      if (scanTimer !== undefined) clearTimeout(scanTimer);
      try {
        unsubscribe();
      } catch {}
      for (const [node, entry] of patchedHeaders) {
        try {
          if (node?._mouseListeners?.up === entry.handler) {
            node.onMouseUp = entry.previous ?? null;
          }
        } catch {}
      }
      patchedHeaders.clear();
      for (const [body, original] of touchedBodies) {
        try {
          if (!body?.isDestroyed) body.visible = original;
        } catch {}
      }
      touchedBodies.clear();
      matchedMessages.clear();
    };
  },
});
