import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { findNamingPreset, NAMING_PRESETS } from "./namingPresets.ts";

const MODELS = readFileSync(
  join(import.meta.dirname, "..", "..", "src-tauri", "src", "models.rs"),
  "utf8",
);
const NAMING_SECTION = readFileSync(
  join(
    import.meta.dirname,
    "..",
    "components",
    "settings",
    "NamingSection.tsx",
  ),
  "utf8",
);

function rustDefaultTemplate(): string {
  const start = MODELS.indexOf("impl Default for AppSettings");
  assert.ok(start >= 0, "models.rs must define AppSettings::default");
  const end = MODELS.indexOf("\n}\n", start);
  assert.ok(end > start, "AppSettings Default impl must be closed");
  const block = MODELS.slice(start, end);
  const match = block.match(/filename_template:\s*"([^"]+)"\.into\(\)/);
  assert.ok(match, "AppSettings::default must set filename_template");
  return match[1];
}

test("标题 is the first naming preset and existing presets stay available", () => {
  assert.deepEqual(NAMING_PRESETS[0], {
    label: "标题",
    template: "%(title)s.%(ext)s",
  });
  assert.deepEqual(
    NAMING_PRESETS.map((preset) => preset.label),
    ["标题", "标题 + ID", "UP主 / 标题", "日期_标题", "日期_标题+ID"],
  );
  for (const preset of NAMING_PRESETS) {
    assert.ok(
      preset.template.endsWith(".%(ext)s"),
      `${preset.label} must keep an extension suffix`,
    );
  }
  assert.equal(
    new Set(NAMING_PRESETS.map((preset) => preset.template)).size,
    NAMING_PRESETS.length,
    "preset labels and active matching assume unique templates",
  );
});

test("fresh-install Rust default matches the first preset (标题)", () => {
  assert.equal(
    rustDefaultTemplate(),
    NAMING_PRESETS[0].template,
    "the fresh-install default must match the first preset so 标题 starts selected",
  );
  assert.equal(NAMING_PRESETS[0].template, "%(title)s.%(ext)s");
});

test("active preset matching covers fresh default, legacy presets, and custom templates", () => {
  assert.equal(findNamingPreset("%(title)s.%(ext)s")?.label, "标题");
  assert.equal(
    findNamingPreset("%(title)s [%(id)s].%(ext)s")?.label,
    "标题 + ID",
    "upgraded users with the old default must keep the 标题 + ID chip selected",
  );
  for (const preset of NAMING_PRESETS) {
    assert.equal(findNamingPreset(preset.template)?.label, preset.label);
  }
  assert.equal(
    findNamingPreset("%(title)s - custom.%(ext)s"),
    undefined,
    "a custom template must leave every chip unselected",
  );
});

test("NamingSection renders the shared presets list", () => {
  assert.match(
    NAMING_SECTION,
    /import \{ findNamingPreset, NAMING_PRESETS \} from "\.\.\/\.\.\/lib\/namingPresets";/,
    "the section must use the tested preset list",
  );
  assert.match(
    NAMING_SECTION,
    /const activePreset = findNamingPreset\(template\);/,
    "preset selection must use the tested matcher on the live edited template",
  );
  assert.match(NAMING_SECTION, /\{NAMING_PRESETS\.map\(\(preset\) => \{/);
  assert.doesNotMatch(
    NAMING_SECTION,
    /const NAMING_PRESETS/,
    "a local copy could drift from the shared presets",
  );
});
