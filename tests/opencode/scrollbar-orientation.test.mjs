import test from "node:test";
import assert from "node:assert/strict";

import {
  createScrollbarSync,
  isVerticalTerminal,
  scrollbarVisibleFromConfig,
  subscribeResize,
  terminalSize,
} from "../../nix/home/default/opencode/scrollbar-orientation/core.js";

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

function resizeEmitter() {
  const listeners = new Set();
  return {
    on(event, listener) {
      assert.equal(event, "resize");
      listeners.add(listener);
    },
    off(event, listener) {
      assert.equal(event, "resize");
      listeners.delete(listener);
    },
    emit(...args) {
      for (const listener of listeners) listener(...args);
    },
    get count() {
      return listeners.size;
    },
  };
}

test("prefers the renderer region over the process stream", () => {
  assert.deepEqual(
    terminalSize({ width: 51, height: 54 }, { columns: 120, rows: 40 }),
    [51, 54],
  );
  assert.deepEqual(
    terminalSize({ width: 0, height: 0 }, { columns: 120, rows: 40 }),
    [120, 40],
  );
  assert.deepEqual(terminalSize(undefined, { columns: 120, rows: 40 }), [
    120,
    40,
  ]);
  assert.deepEqual(terminalSize(undefined, undefined), [undefined, undefined]);
});

test("uses the fresh size from the resize source event", () => {
  const renderer = { width: 120, height: 40 };
  const stdout = { columns: 51, rows: 54 };
  assert.deepEqual(
    terminalSize(renderer, stdout, {
      source: "stdout",
      columns: 51,
      rows: 54,
    }),
    [51, 54],
  );
  assert.deepEqual(
    terminalSize(
      { width: 120, height: 40 },
      { columns: 120, rows: 40 },
      { source: "renderer", columns: 51, rows: 54 },
    ),
    [51, 54],
  );
  assert.deepEqual(
    terminalSize(
      { width: 120, height: 40 },
      { columns: undefined, rows: undefined },
      { source: "stdout", columns: undefined, rows: undefined },
    ),
    [120, 40],
  );
});

test("subscribes to renderer and stdout resize events", () => {
  const renderer = resizeEmitter();
  const stdout = resizeEmitter();
  let calls = 0;
  const unsubscribe = subscribeResize({
    renderer,
    stdout,
    callback: () => calls++,
  });
  assert.equal(renderer.count, 1);
  assert.equal(stdout.count, 1);
  renderer.emit();
  stdout.emit();
  assert.equal(calls, 2);

  unsubscribe();
  assert.equal(renderer.count, 0);
  assert.equal(stdout.count, 0);
});

test("passes the resize source and dimensions to the callback", () => {
  const renderer = resizeEmitter();
  const stdout = resizeEmitter();
  stdout.columns = 51;
  stdout.rows = 54;
  const events = [];
  const unsubscribe = subscribeResize({
    renderer,
    stdout,
    callback: (event) => events.push(event),
  });
  renderer.emit(72, 30);
  stdout.emit();
  assert.deepEqual(events, [
    { source: "renderer", columns: 72, rows: 30 },
    { source: "stdout", columns: 51, rows: 54 },
  ]);
  unsubscribe();
});

test("follows a stdout resize before the renderer debounce updates", () => {
  const renderer = resizeEmitter();
  const stdout = resizeEmitter();
  renderer.width = 120;
  renderer.height = 40;
  stdout.columns = 120;
  stdout.rows = 40;
  let calls = 0;
  const cleanup = createScrollbarSync({
    readSize: (event) => terminalSize(renderer, stdout, event),
    dispatch: () => calls++,
    subscribe: (callback) =>
      subscribeResize({ renderer, stdout, callback }),
  });
  assert.equal(calls, 0);

  stdout.columns = 51;
  stdout.rows = 54;
  stdout.emit();
  assert.equal(calls, 1);

  renderer.width = 51;
  renderer.height = 54;
  renderer.emit(51, 54);
  assert.equal(calls, 1);

  cleanup();
});

test("follows a renderer resize when stdout does not fire", () => {
  const renderer = resizeEmitter();
  const stdout = resizeEmitter();
  renderer.width = 120;
  renderer.height = 40;
  stdout.columns = 120;
  stdout.rows = 40;
  let calls = 0;
  const cleanup = createScrollbarSync({
    readSize: (event) => terminalSize(renderer, stdout, event),
    dispatch: () => calls++,
    subscribe: (callback) =>
      subscribeResize({ renderer, stdout, callback }),
  });
  assert.equal(calls, 0);

  renderer.width = 51;
  renderer.height = 54;
  renderer.emit(51, 54);
  assert.equal(calls, 1);

  cleanup();
});

test("toggles once when both sources report one resize", () => {
  const renderer = resizeEmitter();
  const stdout = resizeEmitter();
  let size = [120, 40];
  let calls = 0;
  const cleanup = createScrollbarSync({
    readSize: () => size,
    dispatch: () => calls++,
    subscribe: (callback) => subscribeResize({ renderer, stdout, callback }),
  });
  assert.equal(calls, 0);

  size = [51, 54];
  renderer.emit(51, 54);
  stdout.emit();
  assert.equal(calls, 1);

  size = [120, 40];
  renderer.emit(120, 40);
  stdout.emit();
  assert.equal(calls, 2);

  cleanup();
  assert.equal(renderer.count, 0);
  assert.equal(stdout.count, 0);
});

test("works without a renderer or stdout", () => {
  const stdout = resizeEmitter();
  let calls = 0;
  const stop = subscribeResize({
    stdout,
    callback: () => calls++,
  });
  stdout.emit();
  assert.equal(calls, 1);
  stop();
  assert.equal(stdout.count, 0);
  assert.doesNotThrow(() =>
    subscribeResize({
      renderer: { width: 51, height: 54 },
      stdout: null,
      callback: () => calls++,
    })(),
  );
});

test("keeps the other listener when one emitter throws", () => {
  const stdout = resizeEmitter();
  let calls = 0;
  const unsubscribe = subscribeResize({
    renderer: {
      on() {
        throw new Error("closed");
      },
      off() {},
    },
    stdout,
    callback: () => calls++,
  });
  stdout.emit();
  assert.equal(calls, 1);
  assert.doesNotThrow(unsubscribe);
  assert.equal(stdout.count, 0);
});

test("cleanup still releases the other listener when off throws", () => {
  const stdout = resizeEmitter();
  const unsubscribe = subscribeResize({
    renderer: {
      on() {},
      off() {
        throw new Error("closed");
      },
    },
    stdout,
    callback: () => {},
  });
  assert.doesNotThrow(unsubscribe);
  assert.equal(stdout.count, 0);
});
