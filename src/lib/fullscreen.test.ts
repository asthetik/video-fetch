import test from "node:test";
import assert from "node:assert/strict";
import { watchFullscreen } from "./fullscreen.ts";

function fakeRoot() {
  const classes = new Set<string>();
  return {
    classes,
    classList: {
      add: (name: string) => void classes.add(name),
      remove: (name: string) => void classes.delete(name),
    },
  };
}

test("watchFullscreen mirrors the initial state and every resize", async () => {
  const root = fakeRoot();
  let full = true;
  let trigger = () => {};
  const win = {
    isFullscreen: async () => full,
    onResized: async (handler: () => void) => {
      trigger = handler;
      return () => {};
    },
  };
  const unlisten = await watchFullscreen(win, { root });
  assert.equal(root.classes.has("is-fullscreen"), true);
  full = false;
  trigger();
  await Promise.resolve();
  assert.equal(root.classes.has("is-fullscreen"), false);
  full = true;
  trigger();
  await Promise.resolve();
  assert.equal(root.classes.has("is-fullscreen"), true);
  unlisten();
});

test("watchFullscreen drops a stale isFullscreen result", async () => {
  const root = fakeRoot();
  const resolvers: Array<(value: boolean) => void> = [];
  let trigger = () => {};
  const win = {
    isFullscreen: () =>
      new Promise<boolean>((resolve) => {
        resolvers.push(resolve);
      }),
    onResized: async (handler: () => void) => {
      trigger = handler;
      return () => {};
    },
  };
  const ready = watchFullscreen(win, { root });
  resolvers[0](false);
  await ready;
  trigger();
  trigger();
  resolvers[2](true);
  await Promise.resolve();
  assert.equal(root.classes.has("is-fullscreen"), true);
  resolvers[1](false);
  await Promise.resolve();
  assert.equal(
    root.classes.has("is-fullscreen"),
    true,
    "an older read that resolves late must not clobber the newer state",
  );
});

test("watchFullscreen reports a failed resize sync instead of rejecting unhandled", async () => {
  const root = fakeRoot();
  let fail = false;
  let trigger = () => {};
  const errors: unknown[] = [];
  const win = {
    isFullscreen: async () => {
      if (fail) throw new Error("ipc failed");
      return false;
    },
    onResized: async (handler: () => void) => {
      trigger = handler;
      return () => {};
    },
  };
  await watchFullscreen(win, { root, onError: (error) => errors.push(error) });
  fail = true;
  trigger();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(errors.length, 1);
  assert.equal(root.classes.has("is-fullscreen"), false);
});

test("watchFullscreen still subscribes when the initial read fails", async () => {
  const root = fakeRoot();
  let fail = true;
  let trigger = () => {};
  const errors: unknown[] = [];
  const win = {
    isFullscreen: async () => {
      if (fail) throw new Error("ipc failed");
      return true;
    },
    onResized: async (handler: () => void) => {
      trigger = handler;
      return () => {};
    },
  };
  const unlisten = await watchFullscreen(win, {
    root,
    onError: (error) => errors.push(error),
  });
  assert.equal(errors.length, 1);
  assert.equal(root.classes.has("is-fullscreen"), false);
  fail = false;
  trigger();
  await Promise.resolve();
  assert.equal(
    root.classes.has("is-fullscreen"),
    true,
    "a later resize must still sync after the initial read failed",
  );
  unlisten();
});
