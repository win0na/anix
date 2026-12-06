// Hide the OpenCode transcript scrollbar when the terminal is portrait.
// `session.scrollbar` is a boolean in cli.json, so this plugin toggles it with
// the built-in `session.toggle.scrollbar` command when the orientation changes.

export function isPortrait(columns, rows) {
  return (
    Number.isFinite(columns) &&
    Number.isFinite(rows) &&
    columns > 0 &&
    rows > 0 &&
    columns < rows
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

  const initial = isPortrait(...readSize());
  if (initial && toggle()) hidden = true;

  const unsubscribe = subscribe(() => {
    const portrait = isPortrait(...readSize());
    if (portrait !== hidden && toggle()) hidden = portrait;
  });

  return () => unsubscribe();
}
