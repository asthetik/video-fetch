import assert from "node:assert/strict";
import { test } from "node:test";

import { offlinePackageEligible, offlinePackageSummary } from "./offlinePackageUi.ts";
import type { DownloadJob, OfflinePackage } from "../types.ts";

function baseJob(overrides: Partial<DownloadJob> = {}): DownloadJob {
  return {
    id: "job-1",
    url: "https://www.bilibili.com/video/BV1xx411c7mD",
    video_id: "BV1xx411c7mD",
    page_index: 1,
    format_id: "80",
    audio_format: null,
    title: "示例视频",
    uploader: "UP主",
    output_template: "%(title)s.%(ext)s",
    status: "done",
    progress: 1,
    error: null,
    output_path: "/save/示例视频.mp4",
    batch_id: null,
    platform: "bilibili",
    ...overrides,
  };
}

function packageOf(artifacts: OfflinePackage["artifacts"]): OfflinePackage {
  return { artifacts, generated_at: "2026-12-30 00:00:00" };
}

test("offlinePackageSummary is null for rows that cannot carry a package", () => {
  assert.equal(offlinePackageSummary(baseJob({ platform: "youtube" })), null);
  assert.equal(offlinePackageSummary(baseJob({ audio_format: "m4a" })), null);
  assert.equal(offlinePackageSummary(baseJob({ status: "failed" })), null);
  assert.equal(offlinePackageSummary(baseJob({ output_path: null })), null);
  assert.equal(offlinePackageEligible(baseJob()), true);
});

test("offlinePackageSummary reports a missing package as 0 of 4", () => {
  const summary = offlinePackageSummary(baseJob());
  assert.ok(summary);
  assert.equal(summary.complete, false);
  assert.equal(summary.done, 0);
  assert.equal(summary.total, 4);
  assert.equal(summary.label, "离线包未生成");
  assert.match(summary.detail, /字幕、弹幕、封面、NFO/);
});

test("offlinePackageSummary counts done artifacts and keeps skip/failure messages", () => {
  const summary = offlinePackageSummary(
    baseJob({
      package: packageOf([
        { kind: "subtitle", status: "skipped", files: [], message: "未登录，未下载字幕" },
        { kind: "danmaku", status: "done", files: ["示例视频.danmaku.ass"], message: null },
        { kind: "cover", status: "done", files: ["示例视频-poster.jpg"], message: null },
        { kind: "nfo", status: "failed", files: [], message: "磁盘已满" },
      ]),
    }),
  );
  assert.ok(summary);
  assert.equal(summary.done, 2);
  assert.equal(summary.total, 4);
  assert.equal(summary.complete, false);
  assert.equal(summary.label, "离线包 2/4");
  assert.match(summary.detail, /字幕：未登录，未下载字幕/);
  assert.match(summary.detail, /弹幕：已保存 示例视频\.danmaku\.ass/);
  assert.match(summary.detail, /NFO：磁盘已满/);
});

test("offlinePackageSummary reports a complete package", () => {
  const summary = offlinePackageSummary(
    baseJob({
      package: packageOf([
        { kind: "subtitle", status: "done", files: ["示例视频.zh-Hans.srt"], message: null },
        { kind: "danmaku", status: "done", files: ["示例视频.danmaku.ass"], message: null },
        { kind: "cover", status: "done", files: ["示例视频-poster.jpg"], message: null },
        { kind: "nfo", status: "done", files: ["示例视频.nfo"], message: null },
      ]),
    }),
  );
  assert.ok(summary);
  assert.equal(summary.complete, true);
  assert.equal(summary.done, 4);
  assert.equal(summary.label, "离线包 4/4");
});
