export interface WorkbenchStatus {
  foldersError: string | null;
  isWatch: boolean;
  loading: boolean;
  error: string | null;
  watchTotal: number | null;
  keyword: string;
  itemCount: number;
  hasActiveFolder: boolean;
  folderTotal: number;
  foldersLoading: boolean;
  foldersCount: number;
}

export function folderListErrorText(error: string): string {
  return `收藏夹列表加载失败：${error}`;
}

export function workbenchSubtitle({
  foldersError,
  isWatch,
  loading,
  error,
  watchTotal,
  keyword,
  itemCount,
  hasActiveFolder,
  folderTotal,
  foldersLoading,
  foldersCount,
}: WorkbenchStatus): string {
  if (isWatch) {
    if (loading) return "正在获取稍后再看…";
    if (error) return "加载失败";
    if (watchTotal !== null) {
      return keyword
        ? `已筛选 ${itemCount} 项 / 稍后再看共 ${watchTotal} 项（当前为关键词筛选结果）`
        : `共 ${watchTotal} 个视频`;
    }
    return "完整列表";
  }
  if (hasActiveFolder) {
    if (loading) return "正在获取收藏夹视频…";
    if (error && itemCount === 0) return "加载失败";
    return `已加载 ${itemCount} 项 / 收藏夹共 ${folderTotal} 项${
      keyword ? "（当前为关键词筛选结果）" : ""
    }`;
  }
  if (foldersError) return folderListErrorText(foldersError);
  if (foldersLoading) return "正在获取收藏夹…";
  return `共 ${foldersCount} 个收藏夹 · 从左侧选择一个收藏夹`;
}

export function railFolderLoadingRole(
  isWatch: boolean,
  hasActiveFolder: boolean,
): "status" | undefined {
  return isWatch || hasActiveFolder ? "status" : undefined;
}

export function railFolderErrorRole(
  isWatch: boolean,
  hasActiveFolder: boolean,
): "alert" | undefined {
  return isWatch || hasActiveFolder ? "alert" : undefined;
}
