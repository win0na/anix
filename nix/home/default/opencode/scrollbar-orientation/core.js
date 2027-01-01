// Hide the OpenCode transcript scrollbar in a narrow or portrait terminal.
// `session.scrollbar` is persisted in cli.json, so read it before deciding
// whether the built-in `session.toggle.scrollbar` command needs to run.

const NARROW_COLUMNS = 80;

export function isVerticalTerminal(columns, rows) {
  return (
    Number.isFinite(columns) &&
    Number.isFinite(rows) &&
    columns > 0 &&
    rows > 0 &&
    (columns < NARROW_COLUMNS || columns < rows)
  );
}

export function scrollbarVisibleFromConfig(text) {
  try {
    const config = JSON.parse(text);
    return config?.session?.scrollbar !== false;
  } catch {
    return true;
  }
}

function validSize(columns, rows) {
  return (
    Number.isFinite(columns) &&
    Number.isFinite(rows) &&
    columns > 0 &&
    rows > 0
  );
}

// The renderer's width and height describe the region the TUI actually draws
// in, which can be a pane narrower than the process stream's terminal. Prefer
// them when they are usable and fall back to the stream. On an event, use the
// source that fired: the renderer debounces updates by 100ms, so during a
// stdout resize its dimensions are still stale.
export function terminalSize(renderer, stdout, event) {
  if (event?.source === "stdout" && validSize(stdout?.columns, stdout?.rows)) {
    return [stdout.columns, stdout.rows];
  }
  if (event?.source === "renderer" && validSize(event.columns, event.rows)) {
    return [event.columns, event.rows];
  }
  if (validSize(renderer?.width, renderer?.height)) {
    return [renderer.width, renderer.height];
  }
  return [stdout?.columns, stdout?.rows];
}

// A pane resize can reach the renderer without emitting `resize` on
// process.stdout, so listen to both. Either may be missing or already closed.
// Pass the source event so callers can read the fresh size for that source.
export function subscribeResize({ renderer, stdout, callback }) {
  const targets = [];
  const wire = (target, listener) => {
    if (
      !target ||
      typeof target.on !== "function" ||
      typeof target.off !== "function" ||
      targets.some((entry) => entry.target === target)
    ) {
      return;
    }
    try {
      target.on("resize", listener);
      targets.push({ target, listener });
    } catch {
      // Ignore emitters that refuse listeners; the other source may work.
    }
  };
  wire(renderer, (columns, rows) =>
    callback({ source: "renderer", columns, rows }),
  );
  wire(stdout, () =>
    callback({
      source: "stdout",
      columns: stdout.columns,
      rows: stdout.rows,
    }),
  );
  return () => {
    for (const { target, listener } of targets.splice(0)) {
      try {
        target.off("resize", listener);
      } catch {
        // Disposal must not throw.
      }
    }
  };
}

export function createScrollbarSync({
  readSize,
  dispatch,
  subscribe = () => () => {},
  initialHidden = false,
  canDispatch = () => true,
  retryMs = 100,
  schedule = setTimeout,
  cancel = clearTimeout,
}) {
  let hidden = initialHidden;
  let retry;
  let disposed = false;

  const clearRetry = () => {
    if (retry !== undefined) {
      cancel(retry);
      retry = undefined;
    }
  };

  const retryLater = () => {
    if (retry !== undefined) return;
    retry = schedule(() => {
      retry = undefined;
      sync();
    }, retryMs);
  };

  const sync = (event) => {
    if (disposed) return;
    const vertical = isVerticalTerminal(...readSize(event));
    if (vertical === hidden) {
      clearRetry();
      return;
    }
    let ready = false;
    try {
      ready = canDispatch();
    } catch {
      ready = false;
    }
    if (!ready) {
      retryLater();
      return;
    }
    clearRetry();
    try {
      dispatch();
      hidden = vertical;
    } catch {
      // The command may not be registered yet; try again.
      retryLater();
    }
  };

  sync();
  const unsubscribe = subscribe(sync);
  return () => {
    disposed = true;
    clearRetry();
    unsubscribe();
  };
}
