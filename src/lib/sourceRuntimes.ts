import { api } from "./tauri.ts";
import type { SourceId, SourceRuntime } from "./sources.ts";

function tauriRuntime(id: SourceId, hasAuth: boolean): SourceRuntime {
  return {
    id,
    hasAuth,
    detectUrl: (url) => api.detectUrl(url),
    nextResolveId: () => api.nextResolveId(),
    resolveUrl: (url, force, requestId) =>
      api.resolveUrl(url, force, requestId),
    checkDownloadConflict: (args) =>
      api.checkDownloadConflict({ ...args, platform: args.platform ?? id }),
    enqueue: (args) => api.enqueue(args),
  };
}

export const SOURCE_RUNTIMES: Record<SourceId, SourceRuntime> = {
  bilibili: tauriRuntime("bilibili", true),
  youtube: tauriRuntime("youtube", false),
};
