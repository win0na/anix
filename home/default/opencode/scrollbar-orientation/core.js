// Hide the OpenCode transcript scrollbar in a narrow or portrait terminal.
// `session.scrollbar` is a boolean in cli.json, so this plugin toggles it with
// the built-in `session.toggle.scrollbar` command when the orientation changes.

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

export function createScrollbarSync({
  readSize,
  dispatch,
  subscribe = () => () => {},
}) {
  let hidden = false;
  const toggle = () => {
    try {
      dispatch();
      return true;
    } catch {
      return false;
    }
  };

  const initial = isVerticalTerminal(...readSize());
  if (initial && toggle()) hidden = true;

  const unsubscribe = subscribe(() => {
    const vertical = isVerticalTerminal(...readSize());
    if (vertical !== hidden && toggle()) hidden = vertical;
  });

  return () => unsubscribe();
}
