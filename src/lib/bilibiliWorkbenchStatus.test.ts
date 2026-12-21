import test from "node:test";
import assert from "node:assert/strict";
import {
  railFolderLoadingRole,
  workbenchSubtitle,
  type WorkbenchStatus,
} from "./bilibiliWorkbenchStatus.ts";

const base: WorkbenchStatus = {
  foldersError: null,
  isWatch: false,
  loading: false,
  error: null,
  watchTotal: null,
  keyword: "",
  itemCount: 0,
  hasActiveFolder: false,
  folderTotal: 0,
  foldersLoading: false,
  foldersCount: 0,
};

test("workbench subtitle reports folder-list loading, counts, and failures", () => {
  assert.equal(
    workbenchSubtitle({ ...base, foldersLoading: true }),
    "正在获取收藏夹…",
  );
  assert.equal(
    workbenchSubtitle({ ...base, foldersCount: 3 }),
    "共 3 个收藏夹 · 从左侧选择一个收藏夹",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      foldersError: "请求被 B 站风控拦截",
      foldersCount: 3,
    }),
    "收藏夹列表加载失败：请求被 B 站风控拦截",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      foldersError: "rejected",
      hasActiveFolder: true,
      folderTotal: 2,
      itemCount: 1,
    }),
    "收藏夹列表加载失败：rejected",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      foldersError: "rejected",
      isWatch: true,
      watchTotal: 5,
    }),
    "收藏夹列表加载失败：rejected",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      foldersError: "rejected",
      isWatch: true,
      loading: true,
    }),
    "收藏夹列表加载失败：rejected",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      foldersError: "rejected",
      hasActiveFolder: true,
      loading: true,
    }),
    "收藏夹列表加载失败：rejected",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      foldersError: "rejected",
      hasActiveFolder: true,
      error: "boom",
    }),
    "收藏夹列表加载失败：rejected",
  );
});

test("workbench subtitle covers favorites loading, errors, filters, and append failures", () => {
  assert.equal(
    workbenchSubtitle({ ...base, hasActiveFolder: true, loading: true }),
    "正在获取收藏夹视频…",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      hasActiveFolder: true,
      error: "network down",
    }),
    "加载失败",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      hasActiveFolder: true,
      folderTotal: 12,
      itemCount: 4,
      keyword: "猫",
    }),
    "已加载 4 项 / 收藏夹共 12 项（当前为关键词筛选结果）",
  );
  // Append load-more failure keeps items: preserve the loaded count summary.
  assert.equal(
    workbenchSubtitle({
      ...base,
      hasActiveFolder: true,
      folderTotal: 12,
      itemCount: 4,
      error: "page 2 failed",
    }),
    "已加载 4 项 / 收藏夹共 12 项",
  );
});

test("workbench subtitle covers watch later loading, errors, and filtered counts", () => {
  assert.equal(
    workbenchSubtitle({ ...base, isWatch: true, loading: true }),
    "正在获取稍后再看…",
  );
  assert.equal(
    workbenchSubtitle({ ...base, isWatch: true, error: "boom" }),
    "加载失败",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      isWatch: true,
      error: "boom",
      watchTotal: 8,
    }),
    "加载失败",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      isWatch: true,
      error: "boom",
      watchTotal: 8,
      keyword: "猫",
      itemCount: 2,
    }),
    "加载失败",
  );
  assert.equal(workbenchSubtitle({ ...base, isWatch: true }), "完整列表");
  assert.equal(
    workbenchSubtitle({ ...base, isWatch: true, watchTotal: 8 }),
    "共 8 个视频",
  );
  assert.equal(
    workbenchSubtitle({
      ...base,
      isWatch: true,
      watchTotal: 8,
      itemCount: 2,
      keyword: "猫",
    }),
    "已筛选 2 项 / 稍后再看共 8 项（当前为关键词筛选结果）",
  );
});

test("rail folder loading is live only when the header subtitle does not report it", () => {
  assert.equal(railFolderLoadingRole(false, false), undefined);
  assert.equal(railFolderLoadingRole(false, true), "status");
  assert.equal(railFolderLoadingRole(true, false), "status");
  assert.equal(railFolderLoadingRole(true, true), "status");
});
