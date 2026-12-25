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

/** Chrono spec letters after `%` that render an item (`StrftimeItems` match
 * arms); every other letter yields `Item::Error`. */
const CHRONO_SINGLE_SPECS = new Set(
  "ABCDFGHIMPRSTUVWXYZabcdefghjklmnpqrstuvwxyz+".split(""),
);

/** The specs a padding modifier (`%-`, `%0`, `%_`) may precede: chrono accepts
 * the override on a single numeric item only. */
const CHRONO_NUMERIC_SPECS = new Set("CGHIMSUVWYdefgjklmqsuwy".split(""));

/**
 * Mirror of the backend's rendering check (naming.rs
 * `datetime_format_renders`): true when chrono can render `fmt` on a
 * `DateTime<Local>`. The backend validates by rendering the format, so
 * parsing alone is not enough: `%#z` parses into an item chrono cannot
 * format, and `to_string()` on the failed render panics inside save_settings
 * and preview_name. Literal and whitespace runs never fail, so only `%` specs
 * are examined.
 */
function chronoFormatParses(fmt: string): boolean {
  let start = fmt.indexOf("%");
  while (start !== -1) {
    const end = chronoSpecEnd(fmt, start + 1);
    if (end === null) {
      return false;
    }
    start = fmt.indexOf("%", end);
  }
  return true;
}

/** End index (exclusive) of the chrono spec starting at `from` (right after
 * its `%`), or null when the backend cannot render it. */
function chronoSpecEnd(fmt: string, from: number): number | null {
  const first = fmt[from];
  if (first === undefined) {
    return null;
  }
  // `%#z` is the one alternate chrono parses, into an item with no formatting
  // arm; `%#` before anything else is a parse error. Neither renders on a
  // `DateTime<Local>`.
  if (first === "#") {
    return null;
  }
  const padded = first === "-" || first === "0" || first === "_";
  let i = from;
  let spec = first;
  if (padded) {
    spec = fmt[++i];
    if (spec === undefined || !CHRONO_NUMERIC_SPECS.has(spec)) {
      return null;
    }
  }
  if (CHRONO_SINGLE_SPECS.has(spec)) {
    return i + 1;
  }
  switch (spec) {
    case ":":
      for (const suffix of ["::z", ":z", "z"]) {
        if (fmt.startsWith(suffix, i + 1)) {
          return i + 1 + suffix.length;
        }
      }
      return null;
    case ".":
      return fmt[i + 1] === "f" ? i + 2 : chronoSubsecondEnd(fmt, i + 1);
    case "%":
      return i + 1;
    default:
      return chronoSubsecondEnd(fmt, i);
  }
}

/** `%3f`, `%6f`, `%9f` (and the dotted `%.3f` family): chrono rejects every
 * other digit count. */
function chronoSubsecondEnd(fmt: string, i: number): number | null {
  const digit = fmt[i];
  if (digit !== "3" && digit !== "6" && digit !== "9") {
    return null;
  }
  return fmt[i + 1] === "f" ? i + 2 : null;
}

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

/**
 * Index of the next `%(` that opens a token in `text`, or -1. Mirrors naming.rs
 * `next_token_start`: a `%%` pair is a literal percent for yt-dlp, so
 * `%%(title)s` is text, not a field, and `%%%(title)s` is a token.
 */
function nextTokenStart(text: string): number {
  let i = 0;
  while (i < text.length) {
    if (text[i] !== "%") {
      i += 1;
    } else if (text[i + 1] === "%") {
      i += 2;
    } else if (text[i + 1] === "(") {
      return i;
    } else {
      i += 1;
    }
  }
  return -1;
}

/**
 * Index of the `)` closing the token that starts at `after` (the text
 * following `%(`), or null when the token is unclosed. Mirrors naming.rs
 * `token_close`: a `>` token (a `>` before the first `)`) ends at the first
 * `)s`, so its chrono format may contain parentheses; every other token ends
 * at the first `)`, as in yt-dlp. Validation and the shape bake share this
 * boundary, so the format checked is the format baked.
 */
function tokenClose(after: string): number | null {
  const first = after.indexOf(")");
  if (first === -1) {
    return null;
  }
  if (after.slice(0, first).includes(">")) {
    const gtClose = after.indexOf(")s");
    return gtClose === -1 ? null : gtClose;
  }
  return first;
}

/** The literal a token closed by `)s` bakes to for the path-shape check, or
 * null when the backend leaves it verbatim (a field it does not bake). A
 * `|default` before the `>` is dropped, as the bake drops it: the bake always
 * has a value. Chrono directives become `0`, so the separators in a `>` format
 * keep their place, and a `%%` pair stays a literal pair.
 */
function bakedDatetimeLiteral(inner: string): string | null {
  const gt = inner.indexOf(">");
  if (gt === -1) {
    return inner === "upload_date" || inner === "timestamp"
      ? "2000-01-01T00-00-00"
      : null;
  }
  const field = inner.slice(0, gt).split("|")[0];
  const format = inner.slice(gt + 1);
  return DATETIME_TEMPLATE_FIELDS.has(field)
    ? format.replace(/%[%+A-Za-z]/g, (directive) =>
        directive === "%%" ? "%%" : "0",
      )
    : null;
}

/** Replace date tokens with a representative literal before the path-shape
 * check: the backend bakes them before validating, so a `>` format such as
 * `/tmp/foo` could otherwise smuggle an absolute path past the raw template.
 * Mirrors `expand_datetime_tokens`: only a token closed by `)s` is baked, a
 * `%%` pair is text with no token inside it, and the scan continues past any
 * other `%(` or `%%(`. */
function bakeDatetimeTokensForShape(template: string): string {
  let out = "";
  let cursor = 0;
  let start = nextTokenStart(template);
  while (start !== -1) {
    const close = tokenClose(template.slice(start + 2));
    const baked =
      close !== null && template[start + close + 3] === "s"
        ? bakedDatetimeLiteral(template.slice(start + 2, start + 2 + close))
        : null;
    if (close === null || baked === null) {
      const next = nextTokenStart(template.slice(start + 1));
      start = next === -1 ? -1 : start + 1 + next;
      continue;
    }
    out += template.slice(cursor, start) + baked;
    cursor = start + close + 4;
    const next = nextTokenStart(template.slice(cursor));
    start = next === -1 ? -1 : cursor + next;
  }
  return out + template.slice(cursor);
}

/**
 * Local mirror of the backend's output-template validation (naming.rs) so
 * typing an intermediate template (empty, unclosed `%(`, unsupported field,
 * path escape, date format chrono cannot render) never reaches save_settings,
 * preview_name and their error toast. Returns the user-facing reason, or null
 * when the template can be saved.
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
  // A trailing separator names a directory, not a file: yt-dlp cannot
  // deliver it, and the preview's empty last segment would diverge from the
  // copy numbering that appends to the template's end.
  if (trimmed.endsWith("/") || trimmed.endsWith("\\")) {
    return "文件名模板不能以路径分隔符结尾";
  }
  let rest = trimmed;
  while (true) {
    const start = nextTokenStart(rest);
    if (start === -1) {
      break;
    }
    const after = rest.slice(start + 2);
    const close = tokenClose(after);
    if (close === null) {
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
    // A `>` format is baked with chrono, which panics on a spec it rejects.
    // Only date fields are baked: yt-dlp reads a `>` format on any other
    // field wrongly, and a `|default` never applies because the bake always
    // has a value, so such a token is refused like an unsupported field.
    if (format !== null) {
      if (!DATETIME_TEMPLATE_FIELDS.has(field)) {
        return `文件名模板不支持字段 %(${inner})s`;
      }
      if (!chronoFormatParses(format)) {
        return `文件名模板的日期格式无效：%(${inner})s`;
      }
    }
    rest = after.slice(close + 1);
  }
  const baked = bakeDatetimeTokensForShape(trimmed);
  if (baked !== trimmed) {
    const bakedPathError = invalidTemplatePath(baked);
    if (bakedPathError) {
      return bakedPathError;
    }
    if (baked.endsWith("/") || baked.endsWith("\\")) {
      return "文件名模板不能以路径分隔符结尾";
    }
  }
  return null;
}
