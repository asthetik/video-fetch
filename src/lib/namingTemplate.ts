const ALLOWED_TEMPLATE_FIELDS = new Set([
  "title",
  "id",
  "uploader",
  "ext",
  "playlist_index",
  "upload_date",
  "timestamp",
  "release_timestamp",
  "epoch",
]);

const DATETIME_TEMPLATE_FIELDS = new Set([
  "timestamp",
  "release_timestamp",
  "epoch",
  "upload_date",
]);

/** Path escapes the backend refuses in a naming template (naming.rs). */
function invalidTemplatePath(path: string): string | null {
  if (
    path.startsWith("/") ||
    path.startsWith("\\") ||
    /^[A-Za-z]:/.test(path)
  ) {
    return "文件名模板不能使用绝对路径";
  }
  for (const segment of path.split(/[/\\]/)) {
    if (segment === "." || segment === "..") {
      return "文件名模板不能包含相对路径段（. 或 ..）";
    }
  }
  return null;
}

/** Replace date tokens with a representative literal before the path-shape
 * check: the backend bakes them before validating, so a `>` format such as
 * `/tmp/foo` could otherwise smuggle an absolute path past the raw template. */
function bakeDatetimeTokensForShape(template: string): string {
  let out = "";
  let cursor = 0;
  while (cursor < template.length) {
    const start = template.indexOf("%(", cursor);
    if (start === -1) {
      out += template.slice(cursor);
      break;
    }
    out += template.slice(cursor, start);
    const close = template.indexOf(")s", start + 2);
    if (close === -1) {
      out += template.slice(start);
      break;
    }
    const tokenEnd = close + 2;
    const inner = template.slice(start + 2, close);
    const gt = inner.indexOf(">");
    if (gt === -1) {
      out +=
        inner === "upload_date" || inner === "timestamp"
          ? "2000-01-01T00-00-00"
          : template.slice(start, tokenEnd);
    } else {
      const field = inner.slice(0, gt);
      const format = inner.slice(gt + 1);
      out += DATETIME_TEMPLATE_FIELDS.has(field)
        ? format.replace(/%[%+A-Za-z]/g, (directive) =>
            directive === "%%" ? "%" : "0",
          )
        : template.slice(start, tokenEnd);
    }
    cursor = tokenEnd;
  }
  return out;
}

/**
 * Local mirror of the backend's output-template validation (naming.rs) so
 * typing an intermediate template (empty, unclosed `%(`, unsupported field,
 * path escape) never reaches save_settings and its error toast. Returns the
 * user-facing reason, or null when the template can be saved.
 */
export function validateFilenameTemplate(template: string): string | null {
  const trimmed = template.trim();
  if (!trimmed) {
    return "文件名模板不能为空";
  }
  const rawPathError = invalidTemplatePath(trimmed);
  if (rawPathError) {
    return rawPathError;
  }
  let rest = trimmed;
  while (true) {
    const start = rest.indexOf("%(");
    if (start === -1) {
      break;
    }
    const after = rest.slice(start + 2);
    const close = after.indexOf(")");
    if (close === -1) {
      return "文件名模板里有未闭合的 %(...) 字段";
    }
    const inner = after.slice(0, close);
    const gt = inner.indexOf(">");
    const fieldPart = gt === -1 ? inner : inner.slice(0, gt);
    const format = gt === -1 ? null : inner.slice(gt + 1);
    const pipe = fieldPart.indexOf("|");
    const field = pipe === -1 ? fieldPart : fieldPart.slice(0, pipe);
    const fallback = pipe === -1 ? null : fieldPart.slice(pipe + 1);
    if (!ALLOWED_TEMPLATE_FIELDS.has(field)) {
      return `文件名模板不支持字段 %(${inner})s`;
    }
    if (
      fallback !== null &&
      (fallback.includes("/") ||
        fallback.includes("\\") ||
        fallback.includes(":") ||
        fallback === "." ||
        fallback === ".." ||
        fallback === "")
    ) {
      return `文件名模板的默认值不能是路径：%(${inner})s`;
    }
    if (format !== null && format.includes("..")) {
      return `文件名模板的日期格式不能包含 ..：%(${inner})s`;
    }
    rest = after.slice(close + 1);
  }
  const baked = bakeDatetimeTokensForShape(trimmed);
  if (baked !== trimmed) {
    return invalidTemplatePath(baked);
  }
  return null;
}
