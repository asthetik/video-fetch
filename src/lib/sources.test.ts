import test from "node:test";
import assert from "node:assert/strict";
import {
  SOURCE_CONFIGS,
  SOURCE_IDS,
  SOURCE_NAV,
  isSourcePage,
} from "./sources.ts";

test("enabled source registry is internally consistent", () => {
  for (const id of SOURCE_IDS) {
    const config = SOURCE_CONFIGS[id];
    assert.ok(config, `missing config for enabled source ${id}`);
    assert.equal(config.id, id);
    assert.ok(config.label.length > 0);
    assert.ok(config.placeholder.length > 0);
  }
  assert.equal(SOURCE_NAV.length, SOURCE_IDS.length);
  for (const entry of SOURCE_NAV) {
    assert.equal(SOURCE_CONFIGS[entry.id]?.label, entry.label);
    assert.equal(SOURCE_CONFIGS[entry.id]?.icon, entry.icon);
  }
});

test("isSourcePage accepts only enabled sources", () => {
  assert.equal(isSourcePage("bilibili"), true);
  assert.equal(isSourcePage("history"), false);
  assert.equal(isSourcePage("logs"), false);
  assert.equal(isSourcePage("youtube"), false);
});
