import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// Both source pages stay mounted behind PageTransition (the inactive panel
// is only hidden and inert), so static DOM ids in their cards and inputs
// collide across instances and a label's htmlFor points at the hidden first
// page. React's useId gives each mounted instance its own ids.
const COMPONENTS = join(import.meta.dirname, "..", "components");
const urlBar = readFileSync(join(COMPONENTS, "UrlBar.tsx"), "utf8");
const videoCard = readFileSync(join(COMPONENTS, "VideoCard.tsx"), "utf8");

test("UrlBar generates a per-instance input id", () => {
  assert.match(urlBar, /import \{[^}]*\buseId\b[^}]*\} from "react";/);
  assert.match(urlBar, /const urlInputId = `video-url-\$\{useId\(\)\}`;/);
  assert.match(urlBar, /id=\{urlInputId\}/);
  assert.doesNotMatch(urlBar, /id="video-url"/);
});

test("VideoCard derives every select id and label target from one useId", () => {
  assert.match(videoCard, /import \{[^}]*\buseId\b[^}]*\} from "react";/);
  assert.match(videoCard, /const idPrefix = useId\(\);/);
  for (const [varName, suffix, label] of [
    ["formatSelectId", "format-select", "清晰度"],
    ["audioFormatSelectId", "audio-format-select", "音质"],
    ["audioContainerSelectId", "audio-container-select", "格式"],
  ] as const) {
    assert.match(
      videoCard,
      new RegExp(`const ${varName} = \`\\$\\{idPrefix\\}-${suffix}\`;`),
      `${label} id must include the per-instance prefix`,
    );
    const labelAt = videoCard.indexOf(`htmlFor={${varName}}`);
    assert.ok(labelAt >= 0, `${label} label must target ${varName}`);
    assert.ok(
      videoCard.indexOf(`id={${varName}}`, labelAt) > labelAt,
      `${label} select must carry the matching id`,
    );
  }
  for (const staticId of [
    "format-select",
    "audio-format-select",
    "audio-container-select",
  ]) {
    assert.doesNotMatch(videoCard, new RegExp(`id="${staticId}"`));
    assert.doesNotMatch(videoCard, new RegExp(`htmlFor="${staticId}"`));
  }
});
