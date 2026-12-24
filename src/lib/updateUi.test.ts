import test from "node:test";
import assert from "node:assert/strict";
import {
  UPDATE_DISMISSED_KEY,
  UPDATE_STATUS_EVENT,
  describeUpdate,
  discardUpdateAction,
  discardUpdateLabel,
  installableUpdate,
  promptJobsWarning,
  promptVisible,
  readDismissedVersion,
  restorableFocusTarget,
  restartConfirmMessage,
  showUpdateNotes,
  sidebarBadge,
  unsupportedUpdateHint,
  writeDismissedVersion,
} from "./updateUi.ts";
import type { UpdateStatus } from "../types.ts";

function status(overrides: Partial<UpdateStatus>): UpdateStatus {
  return {
    revision: 0,
    phase: "idle",
    errorKind: null,
    currentVersion: "0.4.10",
    availableVersion: null,
    notes: null,
    progress: null,
    autoUpdateEnabled: false,
    supported: true,
    activeJobs: 0,
    ...overrides,
  };
}

const NEW = {
  availableVersion: "1.2.3",
  notes: "更新说明",
} as const;

test("event name and dismissal key are pinned to the backend and storage contract", () => {
  assert.equal(UPDATE_STATUS_EVENT, "update://status");
  assert.equal(UPDATE_DISMISSED_KEY, "videofetch.update.dismissedVersion");
});

test("sidebar badge maps every update phase to its pill text and title", () => {
  assert.equal(sidebarBadge(null), null);
  for (const phase of ["idle", "checking", "up_to_date", "installing"] as const) {
    assert.equal(sidebarBadge(status({ phase })), null, `${phase} shows no badge`);
  }
  assert.deepEqual(sidebarBadge(status({ phase: "available", ...NEW })), {
    text: "新版本",
    title: "发现新版本 v1.2.3，点击打开关于页",
  });
  assert.deepEqual(
    sidebarBadge(status({ phase: "downloading", progress: 42, ...NEW })),
    {
      text: "42%",
      title: "正在下载更新 v1.2.3（42%），点击打开关于页",
    },
  );
  assert.deepEqual(
    sidebarBadge(status({ phase: "downloading", progress: null, ...NEW })),
    {
      text: "更新中",
      title: "正在下载更新 v1.2.3（更新中），点击打开关于页",
    },
  );
  assert.deepEqual(sidebarBadge(status({ phase: "ready", ...NEW })), {
    text: "重启更新",
    title: "新版本 v1.2.3 已下载，点击打开关于页安装",
  });
  assert.equal(
    sidebarBadge(status({ phase: "error", errorKind: "download", ...NEW }))
      ?.text,
    "新版本",
  );
  assert.equal(
    sidebarBadge(status({ phase: "error", errorKind: "install", ...NEW }))?.text,
    "安装失败",
  );
  assert.equal(
    sidebarBadge(status({ phase: "error", errorKind: "check" })),
    null,
    "a failed check with no known version shows no badge",
  );
});

test("prompt visibility requires a ready version that was not dismissed", () => {
  const ready = status({ phase: "ready", ...NEW });
  assert.equal(promptVisible(ready, null), true);
  assert.equal(promptVisible(ready, "1.2.3"), false);
  assert.equal(promptVisible(ready, "0.4.9"), true, "another dismissed version does not hide it");
  assert.equal(promptVisible(status({ phase: "available", ...NEW }), null), false);
  assert.equal(promptVisible(status({ phase: "ready" }), null), false);
  assert.equal(promptVisible(null, null), false);
});

test("dismissed version persists in localStorage and tolerates unavailable storage", () => {
  const store = new Map<string, string>();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => {
        store.set(key, String(value));
      },
    },
  });
  try {
    assert.equal(readDismissedVersion(), null);
    writeDismissedVersion("1.2.3");
    assert.equal(store.get(UPDATE_DISMISSED_KEY), "1.2.3");
    assert.equal(readDismissedVersion(), "1.2.3");
  } finally {
    if (original) {
      Object.defineProperty(globalThis, "localStorage", original);
    } else {
      delete (globalThis as { localStorage?: unknown }).localStorage;
    }
  }
  assert.equal(readDismissedVersion(), null, "missing storage degrades to null");
  writeDismissedVersion("1.2.3");
});

test("describeUpdate covers every phase with its status line, hint and action", () => {
  assert.deepEqual(describeUpdate(null), {
    desc: "正在读取更新状态…",
    hint: null,
    action: null,
  });
  assert.deepEqual(describeUpdate(status({ phase: "idle" })), {
    desc: "当前版本 v0.4.10",
    hint: null,
    action: "check",
  });
  assert.equal(
    describeUpdate(status({ phase: "idle", supported: false })).action,
    null,
    "unsupported installs offer no check action",
  );
  assert.equal(describeUpdate(status({ phase: "checking" })).action, null);
  assert.deepEqual(describeUpdate(status({ phase: "up_to_date" })), {
    desc: "当前版本 v0.4.10，已是最新版本",
    hint: null,
    action: "check",
  });
  assert.deepEqual(describeUpdate(status({ phase: "available", ...NEW })), {
    desc: "发现新版本 v1.2.3（当前 v0.4.10）",
    hint: null,
    action: "download",
  });
  assert.deepEqual(
    describeUpdate(status({ phase: "downloading", progress: 42, ...NEW })),
    {
      desc: "正在下载更新 v1.2.3 · 42%",
      hint: null,
      action: null,
    },
  );
  assert.equal(
    describeUpdate(status({ phase: "downloading", progress: null, ...NEW })).desc,
    "正在下载更新 v1.2.3",
  );
  assert.deepEqual(describeUpdate(status({ phase: "ready", ...NEW })), {
    desc: "v1.2.3 已下载，重启后生效",
    hint: null,
    action: "install",
  });
  assert.deepEqual(
    describeUpdate(status({ phase: "error", errorKind: "download", ...NEW })),
    {
      desc: "下载更新失败",
      hint: "请检查网络连接后重试",
      action: "retry",
    },
  );
  assert.equal(
    describeUpdate(
      status({
        phase: "error",
        errorKind: "download",
        autoUpdateEnabled: true,
        ...NEW,
      }),
    ).hint,
    "请检查网络连接后重试；自动更新会在下一轮检查时重试",
  );
  assert.deepEqual(
    describeUpdate(status({ phase: "error", errorKind: "check" })),
    {
      desc: "检查更新失败",
      hint: "请检查网络连接后重试",
      action: "retry",
    },
  );
  assert.deepEqual(
    describeUpdate(status({ phase: "error", errorKind: "install", ...NEW })),
    {
      desc: "安装更新失败",
      hint: "请关闭占用安装目录的程序，或检查写入权限后重试",
      action: "retry",
    },
  );
  assert.deepEqual(describeUpdate(status({ phase: "installing" })), {
    desc: "正在安装更新…",
    hint: null,
    action: null,
  });
});

test("release notes render only while an update version is known", () => {
  assert.equal(showUpdateNotes(null), false);
  assert.equal(showUpdateNotes(status({ phase: "up_to_date" })), false);
  for (const phase of ["available", "downloading", "ready", "error"] as const) {
    assert.equal(
      showUpdateNotes(status({ phase, ...NEW })),
      true,
      `${phase} with a known version shows notes`,
    );
    assert.equal(
      showUpdateNotes(status({ phase })),
      false,
      `${phase} without a known version hides notes`,
    );
  }
  assert.equal(showUpdateNotes(status({ phase: "installing", ...NEW })), false);
});

test("installable covers ready and a failed install retry only", () => {
  assert.equal(installableUpdate(null), false);
  assert.equal(installableUpdate(undefined), false);
  assert.equal(installableUpdate(status({ phase: "ready" })), true);
  assert.equal(
    installableUpdate(status({ phase: "error", errorKind: "install" })),
    true,
  );
  for (const errorKind of ["check", "download", null] as const) {
    assert.equal(installableUpdate(status({ phase: "error", errorKind })), false);
  }
  for (const phase of [
    "idle",
    "checking",
    "up_to_date",
    "available",
    "downloading",
    "installing",
  ] as const) {
    assert.equal(installableUpdate(status({ phase })), false);
  }
});

test("overlay focus restore rejects body, detached and unrendered openers", () => {
  type Candidate = {
    isConnected: boolean;
    getClientRects(): ArrayLike<unknown>;
  };
  const rendered = (): Candidate => ({
    isConnected: true,
    getClientRects: () => [{}],
  });
  const body = rendered();
  const documentElement = rendered();
  const about = rendered();
  const pick = (previous: Candidate | null) =>
    restorableFocusTarget(previous, { body, documentElement }, () => about);
  const opener = rendered();
  assert.equal(pick(opener), opener);
  assert.equal(pick(body), about);
  assert.equal(pick(documentElement), about);
  assert.equal(pick({ isConnected: false, getClientRects: () => [{}] }), about);
  assert.equal(pick({ isConnected: true, getClientRects: () => [] }), about);
  assert.equal(pick(null), about);
});

test("unsupported install hint gives manual update paths without inventing a version", () => {
  assert.equal(
    unsupportedUpdateHint({ availableVersion: null }, true),
    "当前为开发模式，不支持应用内自动更新。",
  );
  assert.equal(
    unsupportedUpdateHint({ availableVersion: "1.2.3" }, true),
    "当前为开发模式，不支持应用内自动更新。",
  );
  assert.equal(
    unsupportedUpdateHint({ availableVersion: null }, false),
    "当前安装方式不支持应用内自动更新，请前往 GitHub Releases 手动下载安装包，或使用系统包管理器更新。",
  );
  assert.doesNotMatch(
    unsupportedUpdateHint({ availableVersion: null }, false),
    /新版本/,
    "an unsupported check never knows a version, so the copy must not claim one",
  );
  assert.equal(
    unsupportedUpdateHint({ availableVersion: "1.2.3" }, false),
    "当前安装方式不支持应用内自动更新，请前往 GitHub Releases 下载新版本，或使用系统包管理器更新。",
  );
  // Node has no Vite DEV flag, matching a packaged release build.
  assert.equal(
    unsupportedUpdateHint({ availableVersion: null }),
    "当前安装方式不支持应用内自动更新，请前往 GitHub Releases 手动下载安装包，或使用系统包管理器更新。",
  );
});

test("manual discard is offered only for an auto-off in-flight or ready update", () => {
  const downloadingOff = status({
    phase: "downloading",
    autoUpdateEnabled: false,
    ...NEW,
  });
  const readyOff = status({ phase: "ready", autoUpdateEnabled: false, ...NEW });
  assert.equal(discardUpdateAction(downloadingOff, false), "cancel");
  assert.equal(discardUpdateAction(readyOff, false), "discard");
  // Auto-update on: turning the switch off already cancels and discards.
  assert.equal(
    discardUpdateAction(
      status({ phase: "downloading", autoUpdateEnabled: true, ...NEW }),
      true,
    ),
    null,
  );
  assert.equal(
    discardUpdateAction(
      status({ phase: "ready", autoUpdateEnabled: true, ...NEW }),
      true,
    ),
    null,
  );
  // Both the rendered settings draft and the backend snapshot must say off.
  assert.equal(discardUpdateAction(downloadingOff, null), null);
  assert.equal(discardUpdateAction(downloadingOff, true), null);
  assert.equal(
    discardUpdateAction(
      status({ phase: "ready", autoUpdateEnabled: true, ...NEW }),
      false,
    ),
    null,
  );
  assert.equal(
    discardUpdateAction(status({ phase: "ready", supported: false, ...NEW }), false),
    null,
  );
  assert.equal(discardUpdateAction(null, false), null);
  for (const phase of [
    "idle",
    "checking",
    "up_to_date",
    "available",
    "installing",
  ] as const) {
    assert.equal(
      discardUpdateAction(status({ phase, autoUpdateEnabled: false, ...NEW }), false),
      null,
      `${phase} offers no discard action`,
    );
  }
  for (const errorKind of ["check", "download", null] as const) {
    assert.equal(
      discardUpdateAction(
        status({ phase: "error", errorKind, autoUpdateEnabled: false, ...NEW }),
        false,
      ),
      null,
    );
  }
  // A failed install still holds its downloaded package: the manual path can
  // discard it just like a ready package.
  assert.equal(
    discardUpdateAction(
      status({ phase: "error", errorKind: "install", autoUpdateEnabled: false, ...NEW }),
      false,
    ),
    "discard",
  );
});

test("manual discard labels distinguish an in-flight cancel from a ready discard", () => {
  assert.equal(discardUpdateLabel("cancel"), "取消下载");
  assert.equal(discardUpdateLabel("discard"), "丢弃更新包");
});

test("prompt warning and restart confirmation copy handle singular and plural", () => {
  assert.equal(promptJobsWarning(0), null);
  assert.equal(promptJobsWarning(1), "有 1 个下载任务进行中，重启后会暂停。");
  assert.equal(promptJobsWarning(3), "有 3 个下载任务进行中，重启后会暂停。");
  assert.equal(
    restartConfirmMessage("1.2.3", 1),
    "更新到 v1.2.3 需要重启应用。还有 1 个下载任务进行中，重启会中断它；下次启动后任务会显示为已暂停，可手动继续。",
  );
  assert.equal(
    restartConfirmMessage("1.2.3", 2),
    "更新到 v1.2.3 需要重启应用。还有 2 个下载任务进行中，重启会中断它们；下次启动后任务会显示为已暂停，可手动继续。",
  );
});
