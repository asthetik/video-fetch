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
