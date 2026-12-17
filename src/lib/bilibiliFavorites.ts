import { toApiError } from "./asyncAction.ts";

/** Mirrors the backend favorites keyword limit (Unicode characters). */
export const MAX_FAVORITE_KEYWORD_CHARS = 100;

/** Minimum gap between consecutive favorites page requests (risk-control guard). */
export const FAVORITE_PAGE_REQUEST_GAP_MS = 300;

export type FavoriteOrder = "mtime" | "view";

export type FavoriteKeywordResult =
  | { ok: true; keyword: string }
  | { ok: false; message: string };

const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]/;

/** Trim and validate the keyword before sending it to the backend. */
export function validateFavoriteKeyword(raw: string): FavoriteKeywordResult {
  const keyword = raw.trim();
  if ([...keyword].length > MAX_FAVORITE_KEYWORD_CHARS) {
    return {
      ok: false,
      message: `搜索关键词不能超过 ${MAX_FAVORITE_KEYWORD_CHARS} 个字符`,
    };
  }
  if (CONTROL_CHARS.test(keyword)) {
    return { ok: false, message: "搜索关键词包含无效字符" };
  }
  return { ok: true, keyword };
}

/** Backend `-101` login-expired errors: structured kind first, copy fallback. */
export function isAuthExpiredError(err: unknown): boolean {
  const apiError = toApiError(err);
  return (
    apiError.kind === "auth_expired" ||
    apiError.message.includes("请先登录 B 站")
  );
}
