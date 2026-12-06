import test from "node:test";
import assert from "node:assert/strict";

import {
  createScrollbarSync,
  isVerticalTerminal,
  scrollbarVisibleFromConfig,
} from "../../home/default/opencode/scrollbar-orientation/core.js";

test("vertical means narrow or portrait", () => {
  assert.equal(isVerticalTerminal(54, 51), true);
  assert.equal(isVerticalTerminal(40, 80), true);
  assert.equal(isVerticalTerminal(79, 50), true);
  assert.equal(isVerticalTerminal(80, 50), false);
  assert.equal(isVerticalTerminal(120, 40), false);
  assert.equal(isVerticalTerminal(0, 80), false);
  assert.equal(isVerticalTerminal(undefined, 80), false);
});

test("reads the persisted scrollbar setting", () => {
  assert.equal(
    scrollbarVisibleFromConfig('{"session":{"scrollbar":true}}'),
    true,
  );
  assert.equal(
    scrollbarVisibleFromConfig('{"session":{"scrollbar":false}}'),
    false,
  );
  assert.equal(scrollbarVisibleFromConfig("{}"), true);
  assert.equal(scrollbarVisibleFromConfig("not json"), true);
});

test("hides the scrollbar once when starting vertical", () => {
  let calls = 0;
  const cleanup = createScrollbarSync({
    readSize: () => [54, 51],
    dispatch: () => calls++,
    subscribe: () => () => {},
  });
  assert.equal(calls, 1);
  cleanup();
});

test("leaves a hidden scrollbar hidden when starting vertical", () => {
  let calls = 0;
  createScrollbarSync({
    readSize: () => [54, 51],
    dispatch: () => calls++,
    initialHidden: true,
    subscribe: () => () => {},
  });
  assert.equal(calls, 0);
});

test("shows a hidden scrollbar when starting wide", () => {
  let calls = 0;
  createScrollbarSync({
    readSize: () => [120, 40],
    dispatch: () => calls++,
    initialHidden: true,
    subscribe: () => () => {},
  });
  assert.equal(calls, 1);
});

test("does not toggle when starting wide and visible", () => {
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

  size = [54, 51];
  resize();
  assert.equal(calls, 1);

  size = [54, 51];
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
  let retry;
  let reads = 0;
  const sizes = [
    [54, 51],
    [120, 40],
    [54, 51],
  ];
  createScrollbarSync({
    readSize: () => sizes[Math.min(reads++, sizes.length - 1)],
    dispatch: () => {
      calls++;
      throw new Error("command unavailable");
    },
    schedule: (callback) => {
      retry = () => {
        retry = undefined;
        callback();
      };
      return 1;
    },
    cancel: () => {
      retry = undefined;
    },
    subscribe: (callback) => {
      resize = callback;
      return () => {};
    },
  });
  assert.equal(calls, 1);
  assert.equal(typeof retry, "function");
  resize();
  assert.equal(calls, 1);
  resize();
  assert.equal(calls, 2);
});

test("waits for the scrollbar command before dispatching", () => {
  let ready = false;
  let calls = 0;
  let retry;
  const cleanup = createScrollbarSync({
    readSize: () => [54, 51],
    dispatch: () => calls++,
    canDispatch: () => ready,
    schedule: (callback) => {
      retry = () => {
        retry = undefined;
        callback();
      };
      return 1;
    },
    cancel: () => {
      retry = undefined;
    },
    subscribe: () => () => {},
  });
  assert.equal(calls, 0);
  assert.equal(typeof retry, "function");

  ready = true;
  retry();
  assert.equal(calls, 1);
  assert.equal(retry, undefined);
  cleanup();
});

test("keeps retrying when the command is still unavailable", () => {
  let calls = 0;
  let retry;
  createScrollbarSync({
    readSize: () => [54, 51],
    dispatch: () => calls++,
    canDispatch: () => false,
    schedule: (callback) => {
      retry = () => {
        retry = undefined;
        callback();
      };
      return 1;
    },
    cancel: () => {
      retry = undefined;
    },
    subscribe: () => () => {},
  });
  assert.equal(calls, 0);
  const first = retry;
  first();
  assert.equal(calls, 0);
  assert.equal(typeof retry, "function");
});
