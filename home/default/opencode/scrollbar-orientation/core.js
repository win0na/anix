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
}) {
  let hidden = initialHidden;
  const toggle = () => {
    try {
      dispatch();
      return true;
    } catch {
      return false;
    }
  };

  const initial = isVerticalTerminal(...readSize());
  if (initial !== hidden && toggle()) hidden = initial;

  const unsubscribe = subscribe(() => {
    const vertical = isVerticalTerminal(...readSize());
    if (vertical !== hidden && toggle()) hidden = vertical;
  });

  return () => unsubscribe();
}
