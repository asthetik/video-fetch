import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { validateFilenameTemplate } from "./namingTemplate.ts";

// The settings draft used to debounce-save every keystroke of the custom
// filename template, so intermediate states (empty, unclosed `%(`, path
// escapes) reached save_settings and raised an error toast on each pause.
// The local validator mirrors naming.rs; NamingSection saves only valid
// templates and keeps invalid text local with an inline message.

test("templates accepted by the backend stay valid locally", () => {
  for (const template of [
    "%(title)s.%(ext)s",
    "%(uploader)s/%(title)s [%(id)s].%(ext)s",
    "%(playlist_index)03d_%(title)s.%(ext)s",
    "%(upload_date)s_%(title)s.%(ext)s",
    "%(timestamp>%Y-%m-%d)s/%(title)s.%(ext)s",
    "%(release_timestamp>%Y%m%d)s-%(title)s.%(ext)s",
    "%(playlist_index|0)03d_%(title)s.%(ext)s",
    "%(playlist_index|unknown)s-%(title)s.%(ext)s",
    "%(timestamp>%Y-%m-%d (%H-%M))s_%(title)s.%(ext)s",
  ]) {
    assert.equal(validateFilenameTemplate(template), null, template);
  }
});

test("empty and unclosed intermediate templates are invalid", () => {
  assert.equal(validateFilenameTemplate(""), "文件名模板不能为空");
  assert.equal(validateFilenameTemplate("   "), "文件名模板不能为空");
  for (const template of [
    "%(",
    "%(upload_date",
    "%(title)s %(id",
    "%(timestamp>%Y",
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      "文件名模板里有未闭合的 %(...) 字段",
      template,
    );
  }
});

test("path escapes are rejected with the backend copy", () => {
  assert.equal(
    validateFilenameTemplate("/virtual/%(title)s.%(ext)s"),
    "文件名模板不能使用绝对路径",
  );
  assert.equal(
    validateFilenameTemplate("C:/virtual/%(title)s.%(ext)s"),
    "文件名模板不能使用绝对路径",
  );
  assert.equal(
    validateFilenameTemplate("\\\\virtual\\share\\%(title)s.%(ext)s"),
    "文件名模板不能使用绝对路径",
  );
  for (const template of [
    "../../%(title)s.%(ext)s",
    "%(uploader)s/../%(title)s.%(ext)s",
    "%(uploader)s/./%(title)s.%(ext)s",
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      "文件名模板不能包含相对路径段（. 或 ..）",
      template,
    );
  }
});

// Mirrors naming.rs validate_output_template_rejects_a_trailing_separator:
// a trailing separator names a directory rather than a file.
test("a template ending with a path separator is rejected with the backend copy", () => {
  for (const template of [
    "demo/",
    "%(title)s/",
    "%(uploader)s\\",
    "dir/%(title)s/",
    "%(timestamp>%Y/)s",
    "%(upload_date>%Y\\)s",
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      "文件名模板不能以路径分隔符结尾",
      template,
    );
  }
  // The path-shape checks keep precedence over the trailing rule.
  assert.equal(validateFilenameTemplate("/"), "文件名模板不能使用绝对路径");
  assert.equal(
    validateFilenameTemplate("%(timestamp>/tmp/)s"),
    "文件名模板不能使用绝对路径",
  );
  assert.equal(
    validateFilenameTemplate("../"),
    "文件名模板不能包含相对路径段（. 或 ..）",
  );
  assert.equal(validateFilenameTemplate("dir/%(title)s"), null);
});

test("unsupported fields and escaping defaults are rejected", () => {
  assert.equal(
    validateFilenameTemplate("%(nonexist)s/x.%(ext)s"),
    "文件名模板不支持字段 %(nonexist)s",
  );
  for (const template of [
    "%(playlist_index|..)s/%(playlist_index|..)s/x.%(ext)s",
    "%(nonexist|..)s/x.%(ext)s",
    "%(id)s/%(title|..)s.%(ext)s",
    "%(title|.)s.%(ext)s",
    "%(title|)s.%(ext)s",
    "%(title|a/b)s.%(ext)s",
  ]) {
    assert.notEqual(validateFilenameTemplate(template), null, template);
  }
});

test("date formats reject parent traversal and are baked before path checks", () => {
  assert.equal(
    validateFilenameTemplate("%(timestamp>..)s/x.%(ext)s"),
    "文件名模板的日期格式不能包含 ..：%(timestamp>..)s",
  );
  for (const template of [
    "%(timestamp>/tmp/evil)s_%(title)s.%(ext)s",
    "%(upload_date>C:/evil)s_%(title)s.%(ext)s",
    "%(timestamp>\\\\server\\share\\x)s.%(ext)s",
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      "文件名模板不能使用绝对路径",
      template,
    );
  }
  for (const template of [
    "%(timestamp>%Y/%m)s/%(title)s.%(ext)s",
    "%(upload_date>%Y-%m-%d)s_%(title)s.%(ext)s",
  ]) {
    assert.equal(validateFilenameTemplate(template), null, template);
  }
  assert.equal(
    validateFilenameTemplate("x/%(timestamp>.)s"),
    "文件名模板不能包含相对路径段（. 或 ..）",
    "a baked dot segment must be caught after the format is substituted",
  );
});

// Mirrors naming.rs an_unparseable_datetime_format_is_rejected_instead_of_panicking
// and a_datetime_format_that_parses_but_fails_to_render_is_rejected: the
// backend renders a `>` format on a DateTime<Local>, and `to_string()` on a
// render chrono rejects panics inside the sync preview_name / save_settings
// command. `%#z` parses but has no formatting arm, so it is refused as well.
// The local validator must refuse the template before the draft autosaves or
// the preview fires.
test("date formats chrono cannot render are refused with the backend copy", () => {
  for (const format of [
    "%",
    "%N",
    "%E",
    "%O",
    "%J",
    "%.4f",
    "%.0f",
    "%.3d",
    "%.",
    "%.3",
    "%4f",
    "%3d",
    "%-",
    "%0",
    "%_",
    "%#",
    "%#Y",
    "%#z%",
    "%#z",
    "%Y %#z",
    "%:",
    "%::::z",
    "%-F",
    "%-v",
    "%-x",
    "%-c",
    "%-r",
    "%-X",
    "%-D",
    "%-T",
    "%-R",
    "%-a",
    "%-Z",
    "%-n",
    "%-t",
    "%-z",
    "%-+",
    "%-:",
    "%-%",
    "%-3f",
    "%-0d",
    "%0v",
    "%0c",
    "%_D",
    "%_3f",
    "%Y%(id",
    "%Y\t%\n",
    "%世",
    "%%%",
  ]) {
    assert.equal(
      validateFilenameTemplate(`%(timestamp>${format})s_%(title)s.%(ext)s`),
      `文件名模板的日期格式无效：%(timestamp>${format})s`,
      format,
    );
    // Every baked datetime field shares the chrono check; the outer loop
    // covers timestamp, this one the rest of DATETIME_TEMPLATE_FIELDS.
    for (const field of ["upload_date", "release_timestamp", "epoch"]) {
      assert.equal(
        validateFilenameTemplate(`%(${field}>${format})s`),
        `文件名模板的日期格式无效：%(${field}>${format})s`,
        `${field}: ${format}`,
      );
    }
  }
  // A nested token inside the format is a `%(` spec chrono rejects.
  assert.equal(
    validateFilenameTemplate("%(timestamp>%(x)s_%(title)s.%(ext)s"),
    "文件名模板的日期格式无效：%(timestamp>%(x)s",
  );
});

test("date formats chrono renders stay valid, with or without a default", () => {
  // Mirrors naming.rs a_parseable_datetime_format_is_kept and
  // a_gt_format_after_a_default_is_baked_like_the_plain_form: a `>` format is
  // baked on a date field whatever `|default` precedes it (the bake always
  // has a value, so the default is dropped).
  for (const template of [
    "%(timestamp>%Y-%m-%d)s_%(title)s.%(ext)s",
    "%(timestamp>%.3f)s_%(title)s.%(ext)s",
    "%(timestamp>%%)s_%(title)s.%(ext)s",
    "%(release_timestamp>%Y%m%d)s-%(title)s.%(ext)s",
    "%(timestamp|0>%Y-%m-%d)s_%(title)s.%(ext)s",
    "%(timestamp|0>%Y-%m-%d (%H))s_%(title)s.%(ext)s",
  ]) {
    assert.equal(validateFilenameTemplate(template), null, template);
  }
  for (const format of [
    "",
    "%Y-%m-%d",
    "%Y%m%dT%H-%M-%S",
    "%Y %% %d",
    "%Y年%m月",
    "%.f",
    "%.6f",
    "%.9f",
    "%3f",
    "%6f",
    "%9f",
    "%:z",
    "%::z",
    "%:::z",
    "%Z",
    "%z:",
    "%-d",
    "%0e",
    "%_k",
    "%+",
    "%s",
    "%q",
    "%C",
    "%G-%V",
    "%U%W%u%w",
    "%n%t",
    "%x%X%r%c%v",
  ]) {
    assert.equal(
      validateFilenameTemplate(`%(timestamp>${format})s`),
      null,
      format,
    );
  }
});

test("a > format is refused on a field the bake does not expand", () => {
  // Mirrors naming.rs a_gt_format_on_a_field_the_bake_does_not_expand_is_rejected:
  // yt-dlp reads the format of every `>` token, and the app bakes date fields
  // only, so any other field with a `>` format is refused like an unknown one.
  for (const [template, inner] of [
    ["%(title>%Y)s_%(title)s.%(ext)s", "title>%Y"],
    ["%(ext>s)s_%(title)s.%(ext)s", "ext>s"],
    ["%(playlist_index|0>%Y)s_%(title)s.%(ext)s", "playlist_index|0>%Y"],
    ["%(uploader|up>%Y-%m-%d)s/%(title)s.%(ext)s", "uploader|up>%Y-%m-%d"],
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      `文件名模板不支持字段 %(${inner})s`,
      template,
    );
  }
});

test("a default before a date format is checked and baked like the plain form", () => {
  // The `|default` is dropped by the bake, so its format must render and is
  // baked into the path-shape check exactly like `%(timestamp>…)s`.
  for (const [template, inner] of [
    ["%(timestamp|0>%)s_%(title)s.%(ext)s", "timestamp|0>%"],
    ["%(timestamp|0>%N)s_%(title)s.%(ext)s", "timestamp|0>%N"],
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      `文件名模板的日期格式无效：%(${inner})s`,
      template,
    );
  }
  for (const template of [
    "%(timestamp|0>/tmp/evil)s_%(title)s.%(ext)s",
    "%(upload_date|20000101>C:/evil)s_%(title)s.%(ext)s",
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      "文件名模板不能使用绝对路径",
      template,
    );
  }
  assert.equal(
    validateFilenameTemplate("%(timestamp|0>..)s_%(title)s.%(ext)s"),
    "文件名模板的日期格式不能包含 ..：%(timestamp|0>..)s",
  );
  assert.equal(
    validateFilenameTemplate("x/%(timestamp|0>.)s"),
    "文件名模板不能包含相对路径段（. 或 ..）",
  );
});

test("%%(…) is literal text, not a field, in validation and the shape bake", () => {
  // Mirrors naming.rs an_escaped_token_is_text_not_a_field: yt-dlp reads a
  // `%%` pair as one literal percent, so no token starts inside it.
  for (const template of [
    "%%(nonexist)s.%(ext)s",
    "%%(timestamp>%)s_%(title)s.%(ext)s",
    "%%(timestamp>%Y)s_%(title)s.%(ext)s",
    "%%(playlist_index|..)s_%(title)s.%(ext)s",
    "%%(timestamp>..)s_%(title)s.%(ext)s",
    "%%(timestamp>/tmp/evil)s_%(title)s.%(ext)s",
    "%%%%(title)s.%(ext)s",
    "%%%(title)s.%(ext)s",
  ]) {
    assert.equal(validateFilenameTemplate(template), null, template);
  }
  // An odd run of percents before `(` leaves the last pair escaped and opens
  // a token on the one before it, so that token is still validated and baked.
  assert.equal(
    validateFilenameTemplate("%%%(nonexist)s.%(title)s.%(ext)s"),
    "文件名模板不支持字段 %(nonexist)s",
  );
  assert.equal(
    validateFilenameTemplate("%%%(timestamp>%N)s_%(title)s.%(ext)s"),
    "文件名模板的日期格式无效：%(timestamp>%N)s",
  );
  assert.equal(
    validateFilenameTemplate("%%%(timestamp>..)s_%(title)s.%(ext)s"),
    "文件名模板的日期格式不能包含 ..：%(timestamp>..)s",
  );
});

// Exhaustive over the ASCII letters, verified against chrono 0.4.46's
// StrftimeItems (Item::Error) and its formatting arms: E J K L N O Q i o are
// no spec; a padding modifier is accepted by the single numeric specs only;
// `#` renders nothing (`%#z` is parse-only, every other `%#` is an error).
test("every chrono letter and padding combination matches chrono's parse", () => {
  const letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
  const plain = new Set("ABCDFGHIMPRSTUVWXYZabcdefghjklmnpqrstuvwxyz+");
  const padded = new Set("CGHIMSUVWYdefgjklmqsuwy");
  for (const letter of letters) {
    assert.equal(
      validateFilenameTemplate(`%(timestamp>%${letter})s`) === null,
      plain.has(letter),
      `%${letter}`,
    );
    for (const [modifier, quoted] of [
      ["-", "-"],
      ["0", "0"],
      ["_", "_"],
      ["#", "#"],
    ] as const) {
      const expected = modifier !== "#" && padded.has(letter);
      assert.equal(
        validateFilenameTemplate(`%(timestamp>%${modifier}${letter})s`) === null,
        expected,
        `%${quoted}${letter}`,
      );
    }
  }
  assert.equal(validateFilenameTemplate("%(timestamp>%+)s"), null);
  assert.notEqual(validateFilenameTemplate("%(timestamp>%-+)s"), null);
});

// Mirrors naming.rs token_close: a `>` token ends at the first `)s`, so its
// chrono format may contain parentheses, and validation reads the same
// boundary as the bake. A `>` token closed only by a nested token, or one
// whose text between the inner `)` and the `)s` is not a chrono spec, reads
// as the invalid format it is.
test("a > token ends at the first )s, like the backend token_close", () => {
  for (const [template, inner] of [
    ["%(timestamp>%Y)%(id)s)s_%(title)s.%(ext)s", "timestamp>%Y)%(id"],
    ["%(timestamp>%Y (%s)%N)s_%(title)s.%(ext)s", "timestamp>%Y (%s)%N"],
  ]) {
    assert.equal(
      validateFilenameTemplate(template),
      `文件名模板的日期格式无效：%(${inner})s`,
      template,
    );
  }
  assert.equal(
    validateFilenameTemplate("%(timestamp>%Y (%H-%M))x"),
    "文件名模板里有未闭合的 %(...) 字段",
    "a > token is closed by )s only",
  );
  // Only the token the `s` closes is baked; a `%(title)y` token is skipped
  // and the scan continues, so the baked dot segment is still caught.
  assert.equal(
    validateFilenameTemplate("%(title)y/%(timestamp>.)s"),
    "文件名模板不能包含相对路径段（. 或 ..）",
  );
  assert.equal(
    validateFilenameTemplate("%(title)y/%(upload_date)z/%(timestamp>.)s"),
    "文件名模板不能包含相对路径段（. 或 ..）",
  );
});

const NAMING_SECTION = readFileSync(
  join(import.meta.dirname, "..", "components", "settings", "NamingSection.tsx"),
  "utf8",
);
const DRAFT_HOOK = readFileSync(
  join(import.meta.dirname, "..", "components", "settings", "useSettingsDraft.ts"),
  "utf8",
);

test("NamingSection keeps invalid intermediate text local and only queues valid saves", () => {
  assert.match(
    NAMING_SECTION,
    /const \[editingTemplate, setEditingTemplate\] = useState<string \| null>\(null\);/,
  );
  assert.match(
    NAMING_SECTION,
    /const template = editingTemplate \?\? settings\.filename_template;/,
  );
  assert.match(
    NAMING_SECTION,
    /onChange=\{\(e\) => \{[\s\S]*?setEditingTemplate\(next\);[\s\S]*?if \(validateFilenameTemplate\(next\) === null\) \{\s*patch\(\s*\{ filename_template: next \},\s*\{ debounce: true \},\s*\);\s*\}\s*\}\}/,
    "valid edits debounce-save, invalid ones stay local",
  );
  assert.match(
    NAMING_SECTION,
    /aria-invalid=\{validationError \? true : undefined\}/,
  );
  assert.match(
    NAMING_SECTION,
    /role="alert"[\s\S]{0,80}?\{validationError\}/,
    "the inline error must be announced",
  );
  assert.match(
    NAMING_SECTION,
    /onClick=\{\(\) => \{\s*setEditingTemplate\(null\);\s*patch\(\{ filename_template: preset\.template \}\);\s*\}\}/,
    "choosing a preset clears the local intermediate text",
  );
  assert.match(
    NAMING_SECTION,
    /template=\{\s*validationError \? settings\.filename_template : template\s*\}/,
    "the preview shows the last valid template while the input is invalid",
  );
});

test("useSettingsDraft refuses invalid filename templates before queueing a write", () => {
  assert.match(
    DRAFT_HOOK,
    /import \{ validateFilenameTemplate \} from "\.\.\/\.\.\/lib\/namingTemplate"/,
  );
  assert.match(
    DRAFT_HOOK,
    /partial\.filename_template !== undefined &&\s*validateFilenameTemplate\(partial\.filename_template\) !== null/,
    "the shared draft must not queue an invalid template even if a caller skips its own validation",
  );
});

// The validator judges template.trim(), but the backend stores the template as
// sent and hands it to yt-dlp verbatim: a trailing space or newline typed into
// the two-row textarea landed in every file name.
test("useSettingsDraft persists the trimmed template it validated", () => {
  const patch = /function patch\([\s\S]*?\n  \}/.exec(DRAFT_HOOK)?.[0] ?? "";
  assert.match(
    patch,
    /validateFilenameTemplate\(partial\.filename_template\) !== null[\s\S]*?partial = \{\s*\.\.\.partial,\s*filename_template: partial\.filename_template\.trim\(\),\s*\};\s*\}\s*const current = draftRef\.current;[\s\S]*?const next = mergeSettingsPatch\(current, partial\);/,
    "the trimmed template must replace the raw text before it is merged into the draft",
  );
});
