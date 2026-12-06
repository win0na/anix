import test from "node:test";
import assert from "node:assert/strict";

import {
  createScrollbarSync,
  isPortrait,
} from "../../home/default/opencode/scrollbar-orientation/core.js";

test("portrait means columns are fewer than rows", () => {
  assert.equal(isPortrait(40, 80), true);
  assert.equal(isPortrait(80, 40), false);
  assert.equal(isPortrait(80, 80), false);
  assert.equal(isPortrait(0, 80), false);
  assert.equal(isPortrait(undefined, 80), false);
});

test("hides the scrollbar once when starting portrait", () => {
  let calls = 0;
  const cleanup = createScrollbarSync({
    readSize: () => [40, 80],
    dispatch: () => calls++,
    subscribe: () => () => {},
  });
  assert.equal(calls, 1);
  cleanup();
});

test("does not toggle when starting landscape", () => {
  let calls = 0;
  createScrollbarSync({
    readSize: () => [120, 40],
    dispatch: () => calls++,
    subscribe: () => () => {},
  });
  assert.equal(calls, 0);
});

test("toggles only when the orientation changes", () => {
  let size = [120, 40];
  let calls = 0;
  let resize;
  const unsubscribe = () => {
    resize = undefined;
  };
  const cleanup = createScrollbarSync({
    readSize: () => size,
    dispatch: () => calls++,
    subscribe: (callback) => {
      resize = callback;
      return unsubscribe;
    },
  });
  assert.equal(calls, 0);

  size = [40, 80];
  resize();
  assert.equal(calls, 1);

  size = [40, 80];
  resize();
  assert.equal(calls, 1);

  size = [120, 40];
  resize();
  assert.equal(calls, 2);

  size = [120, 40];
  resize();
  assert.equal(calls, 2);

  cleanup();
  assert.equal(resize, undefined);
});

test("does not mark the scrollbar hidden when dispatch fails", () => {
  let calls = 0;
  let resize;
  let reads = 0;
  const sizes = [
    [40, 80],
    [80, 40],
    [40, 80],
  ];
  createScrollbarSync({
    readSize: () => sizes[Math.min(reads++, sizes.length - 1)],
    dispatch: () => {
      calls++;
      throw new Error("command unavailable");
    },
    subscribe: (callback) => {
      resize = callback;
      return () => {};
    },
  });
  assert.equal(calls, 1);
  resize();
  assert.equal(calls, 1);
  resize();
  assert.equal(calls, 2);
});
