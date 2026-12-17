import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  FAVORITE_PAGE_REQUEST_GAP_MS,
  MAX_FAVORITE_KEYWORD_CHARS,
  isAuthExpiredError,
  validateFavoriteKeyword,
} from "./bilibiliFavorites.ts";

const SRC = join(import.meta.dirname, "..");

test("favorite keyword validation mirrors the backend 100-character and control-char guards", () => {
  assert.equal(MAX_FAVORITE_KEYWORD_CHARS, 100);
  assert.deepEqual(validateFavoriteKeyword("  猫  "), {
    ok: true,
    keyword: "猫",
  });
  assert.deepEqual(validateFavoriteKeyword(""), { ok: true, keyword: "" });
  const atCap = validateFavoriteKeyword("字".repeat(100));
  assert.equal(atCap.ok, true);
  const over = validateFavoriteKeyword("字".repeat(101));
  assert.equal(over.ok, false);
  if (!over.ok) assert.match(over.message, /100/);
  const control = validateFavoriteKeyword("bad\nkeyword");
  assert.equal(control.ok, false);
  if (!control.ok) assert.match(control.message, /无效字符/);
});

test("auth-expired detection uses the structured kind and falls back to -101 copy", () => {
  assert.equal(isAuthExpiredError("请先登录 B 站"), true);
  assert.equal(
    isAuthExpiredError({ kind: "auth_expired", message: "anything" }),
    true,
  );
  assert.equal(
    isAuthExpiredError({ kind: "db", message: "请先登录 B 站" }),
    true,
  );
  assert.equal(
    isAuthExpiredError({ kind: "db", message: "数据库错误" }),
    false,
  );
  assert.equal(isAuthExpiredError("请求被 B 站风控拦截，请稍后重试"), false);
});

test("frontend and backend Bilibili batch caps stay in sync at 500", () => {
  const commands = readFileSync(
    join(SRC, "..", "src-tauri", "src", "commands.rs"),
    "utf8",
  );
  const selection = readFileSync(join(SRC, "lib", "bilibiliSelection.ts"), "utf8");
  assert.match(commands, /const MAX_BILIBILI_BATCH_ITEMS: usize = 500;/);
  assert.match(selection, /MAX_BILIBILI_BATCH_SELECTION = 500;/);
  assert.equal(FAVORITE_PAGE_REQUEST_GAP_MS, 300);
});
