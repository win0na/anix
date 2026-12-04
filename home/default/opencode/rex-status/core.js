// OSC 7501 (Program Status Protocol) fill-in for OpenCode.
//
// OpenCode 2.4.3 already reports idle, working and blocked (permission /
// question) itself. This module only adds the terminal states it does not:
// done and error. Nothing here reports working or blocked.
import { createHash } from "node:crypto";

export const DELAY_MS = 250;
export const POLL_MS = 50;
export const MAX_WAIT_MS = 10_000;
export const MAX_TEXT_BYTES = 2048;
export const MAX_TITLE_BYTES = 192;
export const SEGMENT = /^[A-Za-z0-9_.+-]{1,32}$/;

export function recordID(sessionID) {
  const id = String(sessionID);
  if (SEGMENT.test(id)) return id;
  return `ses_${createHash("sha256").update(id, "utf8").digest("hex").slice(0, 16)}`;
}

export function truncateBytes(value, max = MAX_TEXT_BYTES) {
  const bytes = Buffer.from(value, "utf8");
  if (bytes.length <= max) return value;
  // Back off whole code points so the result is always valid UTF-8.
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let end = max;
  while (end > 0) {
    try {
      return decoder.decode(bytes.subarray(0, end));
    } catch {
      end -= 1;
    }
  }
  return "";
}

// OSC 7501 free text is base64 of single-line UTF-8. Strip the control
// characters the protocol rejects and keep the message within its byte limit.
export function clean(value, max = MAX_TEXT_BYTES) {
  if (typeof value !== "string") return "";
  const text = value
    .replace(/[\u0000-\u001f\u007f-\u009f]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  return truncateBytes(text, max);
}

export function assistantMessage(messages) {
  if (!Array.isArray(messages)) return "";
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index];
    if (message?.type !== "assistant") continue;
    const text = Array.isArray(message.content)
      ? message.content
          .filter((part) => part?.type === "text" && typeof part.text === "string")
          .map((part) => part.text)
          .join(" ")
      : "";
    if (text.trim()) return text;
    if (typeof message.error?.message === "string") return message.error.message;
    return "";
  }
  return "";
}

function base64(value) {
  return Buffer.from(value, "utf8").toString("base64");
}

// Raw wire form, used only when the installed renderer has no
// setProgramStatus. Prefer the renderer so native frame accounting holds.
export function encodeProgramStatus(status) {
  if (status.state === "clear") {
    return `\x1b]7501;state=clear${status.id ? `:id=${status.id}` : ""}\x1b\\`;
  }
  const pairs = [`state=${status.state}`];
  if (status.id) pairs.push(`id=${status.id}`);
  if (status.app) pairs.push(`app=${status.app}`);
  if (status.kind) pairs.push(`kind=${status.kind}`);
  if (typeof status.progress === "number") pairs.push(`progress=${status.progress}`);
  if (status.title) pairs.push(`title=${base64(status.title)}`);
  if (status.message) pairs.push(`msg=${base64(status.message)}`);
  return `\x1b]7501;${pairs.join(":")}\x1b\\`;
}

export function createStatusReporter(options) {
  const {
    statusOf = () => "idle",
    sessionOf = () => undefined,
    visibleIDs = () => [],
    familyOf = (id) => [id],
    permissionsOf = () => [],
    formsOf = () => [],
    pendingOf = () => [],
    rootOf = (id) => id,
    messagesOf = () => [],
    emit = () => {},
    now = Date.now,
    schedule = setTimeout,
    cancel = clearTimeout,
    delay = DELAY_MS,
    poll = POLL_MS,
    maxWait = MAX_WAIT_MS,
  } = options;

  const pending = new Map();
  const emitted = new Map();
  const timers = new Set();
  let rootState;
  let rootRecord;
  let disposed = false;

  function setTimer(callback, ms) {
    const timer = schedule(() => {
      timers.delete(timer);
      callback();
    }, ms);
    timers.add(timer);
    return timer;
  }

  function cancelTimer(timer) {
    if (timer === undefined) return;
    timers.delete(timer);
    cancel(timer);
  }

  function isWorking(id) {
    try {
      if (statusOf(id) === "running") return true;
      // Match the native busy definition: parked synthetic entries do not count.
      return (pendingOf(id) ?? []).some((item) => item?.type !== "synthetic");
    } catch {
      return false;
    }
  }

  function isBlocked(id) {
    try {
      return (permissionsOf(id)?.length ?? 0) > 0 || (formsOf(id)?.length ?? 0) > 0;
    } catch {
      return false;
    }
  }

  function clearRecord(id) {
    if (!emitted.has(id)) return;
    // Native may already own this record as working/blocked; do not erase it.
    // Keep the marker so a later idle/deleted event can clear our record.
    if (isWorking(id) || isBlocked(id)) return;
    emitted.delete(id);
    emit({ state: "clear", id: recordID(id) });
  }

  function clearRoot(id, reason = "focus") {
    if (rootState === undefined || rootState === "idle") return;
    // An event from another family must not erase the summary this record
    // owns. Deletion is narrower still: a child can be deleted while its
    // finished root is still visible, and the terminal should keep showing
    // that result until the whole root goes away.
    if (reason !== "focus" && rootRecord !== undefined) {
      const current = rootOf(id) ?? id;
      if (current !== rootRecord) return;
      if (reason === "deleted" && isVisibleRoot(rootRecord)) {
        // The view can still list the root during the delete event. Re-check
        // on later ticks so closing the last tab does not leave a stale frame.
        const root = rootRecord;
        setTimer(() => clearDeletedRoot(root, 4), delay);
        return;
      }
    }
    // Native writes a root working record even for a single busy session
    // (program-status.ts root()). Do not overwrite it with our idle; the
    // native idle transition will replace it when the run ends.
    if (isWorking(id) || isBlocked(id)) return;
    // A done/error root is replaced by idle, never by a no-id clear (which
    // would erase every terminal record). If another visible family member is
    // still working or blocked, leave the root to the native emitter.
    if (busyOther(id)) return;
    rootState = "idle";
    emit({ state: "idle", app: "opencode" });
  }

  function clearDeletedRoot(root, attempts) {
    if (disposed || rootRecord !== root || rootState === undefined || rootState === "idle") return;
    if (isVisibleRoot(root)) {
      if (attempts > 0) setTimer(() => clearDeletedRoot(root, attempts - 1), delay);
      return;
    }
    if (isWorking(root) || isBlocked(root)) return;
    if (busyOther(root)) return;
    rootState = "idle";
    emit({ state: "idle", app: "opencode" });
  }

  function cancelPending(id) {
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    cancelTimer(entry.timer);
  }

  function visibleRoots() {
    const roots = new Set();
    for (const visible of visibleIDs() ?? []) {
      const root = rootOf(visible);
      if (typeof root === "string") roots.add(root);
    }
    return roots;
  }

  function isVisibleRoot(id) {
    try {
      return visibleRoots().has(id);
    } catch {
      // Fail closed: an unknown view must not let us overwrite a native record.
      return true;
    }
  }

  // Busy members of this id's own family. A visible root gets its aggregate
  // working record from native; an unrelated tab must not suppress its done.
  function familyBusy(id) {
    try {
      const root = rootOf(id);
      return (familyOf(root) ?? [root]).some(
        (member) => member !== id && (isWorking(member) || isBlocked(member)),
      );
    } catch {
      return true;
    }
  }

  function busyOther(id) {
    try {
      // Native view: open tabs plus the viewed session, each with its family.
      // Exclude only the session that just finished; its root and siblings
      // still count, so a child finishing while the root runs cannot claim
      // root done.
      const excluded = new Set([id]);
      for (const root of visibleRoots()) {
        for (const member of familyOf(root) ?? [root]) {
          if (excluded.has(member)) continue;
          if (isWorking(member) || isBlocked(member)) return true;
        }
      }
      return false;
    } catch {
      // A throwing view API must not escape an event/timer callback. Fail
      // closed so root writes are suppressed rather than guessed.
      return true;
    }
  }

  function commit(id, entry) {
    const busy = busyOther(id);
    const ownFamilyBusy = familyBusy(id);
    const visibleRoot = isVisibleRoot(id);
    const session = sessionOf(id);
    const title = clean(session?.title, MAX_TITLE_BYTES);
    const message = clean(entry.errorMessage || assistantMessage(messagesOf(id)));

    // A native visible root already aggregated working/blocked for its own
    // family. Do not overwrite that same id with done while it is busy. A
    // child record is still ours because native has none; an unrelated busy
    // tab suppresses only the root summary.
    if (!(ownFamilyBusy && visibleRoot)) {
      const record = { state: entry.state, id: recordID(id), app: "opencode" };
      if (title) record.title = title;
      if (message) record.message = message;
      emitted.set(id, entry.state);
      emit(record);
    }

    if (busy) return;
    const root = rootOf(id) ?? id;
    const summary = { state: entry.state, app: "opencode" };
    const rootTitle = clean(sessionOf(root)?.title, MAX_TITLE_BYTES) || title;
    if (rootTitle) summary.title = rootTitle;
    if (message) summary.message = message;
    rootState = entry.state;
    rootRecord = root;
    emit(summary);
  }

  function wait(id, entry) {
    if (disposed || pending.get(id) !== entry) return;
    let working = false;
    try {
      working = isWorking(id);
    } catch {
      pending.delete(id);
      entry.timer = undefined;
      return;
    }
    if (working) {
      if (now() - entry.startedAt >= maxWait) {
        // Native never left working. Drop the notification rather than claim
        // a terminal state the store does not support.
        pending.delete(id);
        entry.timer = undefined;
        return;
      }
      entry.timer = setTimer(() => wait(id, entry), poll);
      return;
    }
    // The native emitter writes idle/working itself. Wait until it has left
    // working, then give its clear a moment so our done/error is written last.
    entry.timer = setTimer(() => flush(id, entry), delay);
  }

  function flush(id, entry) {
    if (disposed || pending.get(id) !== entry) return;
    pending.delete(id);
    entry.timer = undefined;
    try {
      // Re-check at emit time: a status or permission flip during the delay wins.
      if (isWorking(id) || isBlocked(id)) return;
      commit(id, entry);
    } catch {
      // A session can disappear between the timer and the view lookup. Fail
      // closed instead of letting the exception escape the timer callback.
    }
  }

  function queue(id, state, errorMessage) {
    cancelPending(id);
    const entry = { state, errorMessage, startedAt: now(), timer: undefined };
    pending.set(id, entry);
    wait(id, entry);
  }

  function handle(event) {
    if (disposed || !event) return;
    const type = event.type;
    if (
      type !== "session.execution.started" &&
      type !== "session.execution.succeeded" &&
      type !== "session.execution.failed" &&
      type !== "session.execution.interrupted" &&
      type !== "session.deleted"
    ) {
      return;
    }
    const data = event.data ?? {};
    const id = data.sessionID;
    if (typeof id !== "string" || id.length === 0) return;
    let visible = false;
    try {
      const root = rootOf(id);
      visible = typeof root === "string" && visibleRoots().has(root);
    } catch {
      visible = false;
    }

    switch (event.type) {
      case "session.execution.started":
        cancelPending(id);
        clearRecord(id);
        // A new run makes the previous root summary stale regardless of which
        // tab it came from; native owns the working state now.
        if (visible) clearRoot(id);
        return;
      case "session.execution.succeeded":
        if (visible) queue(id, "done");
        return;
      case "session.execution.failed":
        if (visible) queue(id, "error", data.error?.message);
        return;
      case "session.execution.interrupted":
        // Interruption is not a terminal result; clear and let native idle win.
        cancelPending(id);
        clearRecord(id);
        if (visible) clearRoot(id, "interrupted");
        return;
      case "session.deleted":
        // Cleanup must still run after the last tab closes. clearRoot re-checks
        // other busy families and native working/blocked records, so a deleted
        // session must not leave its root done/error record behind.
        cancelPending(id);
        clearRecord(id);
        clearRoot(id, "deleted");
        return;
      default:
        return;
    }
  }

  function focus(id) {
    if (disposed || typeof id !== "string") return;
    cancelPending(id);
    clearRecord(id);
    clearRoot(id);
  }

  function dispose() {
    if (disposed) return;
    disposed = true;
    for (const entry of pending.values()) cancelTimer(entry.timer);
    pending.clear();
    for (const timer of timers) cancel(timer);
    timers.clear();
    // A plugin reload must not leave this module's done/error frame behind.
    // Native may own the same id as working/blocked now; do not erase that.
    for (const id of [...emitted.keys()]) {
      if (isWorking(id) || isBlocked(id)) continue;
      emitted.delete(id);
      try {
        emit({ state: "clear", id: recordID(id) });
      } catch {}
    }
    emitted.clear();
    const rootBusy =
      rootRecord !== undefined && (isWorking(rootRecord) || isBlocked(rootRecord));
    if (rootState !== undefined && rootState !== "idle" && !rootBusy) {
      try {
        emit({ state: "idle", app: "opencode" });
      } catch {}
      rootState = "idle";
    }
  }

  return { handle, focus, dispose };
}
