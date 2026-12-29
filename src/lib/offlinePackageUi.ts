import type {
  DownloadJob,
  OfflinePackage,
  PackageArtifact,
  PackageArtifactKind,
} from "../types";

const ARTIFACT_LABELS: Record<PackageArtifactKind, string> = {
  subtitle: "字幕",
  danmaku: "弹幕",
  cover: "封面",
  nfo: "NFO",
};

export interface OfflinePackageSummary {
  /** Artifacts that ended done. */
  done: number;
  /** Artifacts in the manifest (4 once generated). */
  total: number;
  /** Every artifact is done. */
  complete: boolean;
  /** Short row text: `离线包 3/4` or `离线包未生成`. */
  label: string;
  /** Per-artifact lines for the row tooltip. */
  detail: string;
}

/** The four artifacts a generated package always records. */
const PACKAGE_ARTIFACT_COUNT = 4;

/** Whether the row can (re)build a package: a done Bilibili video download. */
export function offlinePackageEligible(job: DownloadJob): boolean {
  return (
    job.platform === "bilibili" &&
    !job.audio_format &&
    job.status === "done" &&
    !!job.output_path
  );
}

function artifactDetail(artifact: PackageArtifact): string {
  const name = ARTIFACT_LABELS[artifact.kind] ?? artifact.kind;
  if (artifact.message) {
    return `${name}：${artifact.message}`;
  }
  if (artifact.status === "done") {
    return artifact.files.length > 0
      ? `${name}：已保存 ${artifact.files.join("、")}`
      : `${name}：已保存`;
  }
  return `${name}：${artifact.status === "skipped" ? "已跳过" : "失败"}`;
}

function detailLines(pkg: OfflinePackage | null | undefined): string {
  const artifacts = pkg?.artifacts ?? [];
  return artifacts.length > 0
    ? artifacts.map(artifactDetail).join("\n")
    : "尚未生成离线包（字幕、弹幕、封面、NFO）";
}

/**
 * Package presentation for a history row; null when the row is not eligible
 * (YouTube jobs, audio-only downloads, unfinished rows).
 */
export function offlinePackageSummary(
  job: DownloadJob,
): OfflinePackageSummary | null {
  if (!offlinePackageEligible(job)) {
    return null;
  }
  const artifacts = job.package?.artifacts ?? [];
  if (artifacts.length === 0) {
    return {
      done: 0,
      total: PACKAGE_ARTIFACT_COUNT,
      complete: false,
      label: "离线包未生成",
      detail: detailLines(job.package),
    };
  }
  const done = artifacts.filter((artifact) => artifact.status === "done").length;
  return {
    done,
    total: artifacts.length,
    complete: done === artifacts.length,
    label: `离线包 ${done}/${artifacts.length}`,
    detail: detailLines(job.package),
  };
}
