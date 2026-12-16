import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The login-failure hint must point at a path that exists in the settings
// modal. The old page's 设置 → 高级 section was deleted when settings became a
// modal; cookie import now lives directly under the 设置 → B 站登录 section.
// Node tests cannot mount React, so the copy and its target are pinned in
// source.
const HOOK = join(import.meta.dirname, "..", "hooks", "useAuthActions.ts");
const LOGIN = join(
  import.meta.dirname,
  "..",
  "components",
  "settings",
  "LoginSection.tsx",
);
const hook = readFileSync(HOOK, "utf8");
const login = readFileSync(LOGIN, "utf8");

test("the login hint points at the B 站登录 settings section, not the removed 高级 section", () => {
  assert.doesNotMatch(hook, /高级/, "设置 → 高级 no longer exists");
  const hint = /const LOGIN_HINT =\s*"([^"]+)"/.exec(hook)?.[1] ?? "";
  assert.match(hint, /B 站登录/, "the hint must name the visible section");
  assert.match(hint, /cookies\.txt/, "the hint must still name the cookie file");
  assert.match(
    login,
    /<h2 className="m-section-title" id="settings-title-login">\s*B 站登录\s*<\/h2>/,
    "the named section must exist in the settings modal",
  );
  assert.match(
    login,
    /导入 cookies\.txt/,
    "the named section must still offer the cookie import the hint points at",
  );
});
