import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { saveDirRowHint, workspaceSaveDirLabel } from "./saveDirNotice.ts";

// Review #161 minor 3: the "保存目录不可用" startup notice was a 4-second
// toast in App.tsx. Miss it once and the whole session has no trace of why
// downloads land in the app-data fallback, while Settings' 打开 still opens
// the configured directory and errors with no context. These pins keep the
// condition discoverable for the whole session in the save-dir row.

test("saveDirRowHint is set iff the backend notice is set", () => {
  assert.equal(saveDirRowHint(null), null);
  assert.equal(saveDirRowHint(undefined), null);
  assert.equal(saveDirRowHint(""), null);
  const hint = saveDirRowHint("保存目录不可用");
  assert.ok(hint);
  // The hint must keep naming the condition and say where downloads actually
  // go this session and that the configured setting is untouched.
  assert.ok(hint.includes("保存目录不可用"));
  assert.match(hint, /应用数据目录/);
  assert.match(hint, /未更改/);
});

test("workspaceSaveDirLabel reports the session fallback instead of the unusable path", () => {
  assert.equal(
    workspaceSaveDirLabel("/Volumes/Ext/Downloads", null),
    "保存到 /Volumes/Ext/Downloads",
  );
  assert.equal(workspaceSaveDirLabel("", null), "使用默认下载目录");
  assert.equal(workspaceSaveDirLabel("  ", undefined), "使用默认下载目录");
  const fallback = workspaceSaveDirLabel(
    "/Volumes/Ext/Downloads",
    "保存目录不可用",
  );
  assert.match(fallback, /应用数据目录/);
  assert.doesNotMatch(fallback, /Volumes\/Ext/);
});

test("the home workspace chip reads the save-dir notice alongside settings", () => {
  const home = readFileSync(
    join(import.meta.dirname, "..", "pages", "HomePage.tsx"),
    "utf8",
  );
  assert.match(home, /workspaceSaveDirLabel\(saveDir, saveDirNotice\)/);
  assert.match(
    home,
    /const \[settings, notice\] = await Promise\.all\(\[\s*api\.getSettings\(\),\s*api\.getSaveDirNotice\(\)/,
    "the chip must read the fallback notice with settings, not assert the configured path blindly",
  );
  assert.match(
    home,
    /\}, \[active, settingsVersion\]\);/,
    "the notice refresh must ride the same trigger as the settings re-read",
  );
});

test("settings save-dir row renders the hint whenever the notice is set", () => {
  // A pure-helper test cannot see the row: deleting the hint rendering while
  // leaving saveDirRowHint() on disk would stay green. Read the draft hook and
  // the download section so removing the hint turns this red.
  const hook = readFileSync(
    join(
      import.meta.dirname,
      "..",
      "components",
      "settings",
      "useSettingsDraft.ts",
    ),
    "utf8",
  );
  // The hook must read the session notice...
  assert.match(hook, /getSaveDirNotice\(/);
  // ...and re-derive it whenever the save dir changes, so the backend's
  // live gate (override dropped => None) actually clears the hint.
  assert.match(
    hook,
    /\}, \[settings\?\.save_dir\]\);/,
    "the notice effect must re-run when save_dir changes",
  );
  const download = readFileSync(
    join(
      import.meta.dirname,
      "..",
      "components",
      "settings",
      "DownloadSection.tsx",
    ),
    "utf8",
  );
  // The section must decide the hint through the helper...
  assert.match(download, /saveDirRowHint\(/);
  // ...and render the hint inside the save-dir row, not elsewhere. The
  // hint must sit directly inside the conditional — substring pins
  // satisfiable by dead remnants are the failure mode this guards against.
  const saveDirSection = download.slice(download.indexOf("保存目录"));
  assert.match(
    saveDirSection,
    /\{saveDirHint \? <p className="settings-hint warn">/,
    "the hint element must render inside the saveDirHint conditional",
  );
});

test("the startup toast is kept alongside the persistent hint", () => {
  // The hint supplements the toast; it does not replace it.
  const app = readFileSync(
    join(import.meta.dirname, "..", "App.tsx"),
    "utf8",
  );
  assert.match(app, /getSaveDirNotice\(/);
  assert.match(app, /toast\.warning\(/);
});
