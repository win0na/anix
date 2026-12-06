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

  const sync = () => {
    if (disposed) return;
    const vertical = isVerticalTerminal(...readSize());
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
