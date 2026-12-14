import { useEffect, useState } from "react";
import { api } from "../lib/tauri";

const SAMPLE = {
  title: "示例视频标题",
  id: "BV1xx411c7mD",
  uploader: "示例UP主",
  ext: "mp4",
  index: 1,
};

interface NamingPreviewProps {
  template: string;
}

export function NamingPreview({ template }: NamingPreviewProps) {
  const [preview, setPreview] = useState("");
  const usesMetadataTime =
    template.includes("%(upload_date)") || template.includes("%(timestamp");

  useEffect(() => {
    let cancelled = false;
    // Settings state updates per keystroke; only the persist is debounced
    // upstream. Wait out a 300ms quiet window here so a template edit fires
    // one backend preview instead of one per character, and keep the last
    // preview visible while waiting.
    const timer = setTimeout(() => {
      if (cancelled) {
        return;
      }
      void api
        .previewName(
          template,
          SAMPLE.title,
          SAMPLE.id,
          SAMPLE.uploader,
          SAMPLE.ext,
          SAMPLE.index,
        )
        .then((name) => {
          if (!cancelled) {
            setPreview(name);
          }
        })
        .catch(() => {
          if (!cancelled) {
            setPreview("—");
          }
        });
    }, 300);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [template]);

  return (
    <div className="naming-preview">
      <div className="set-label">
        <div className="set-name">文件名预览</div>
        <div className="set-desc">按当前模板保存时的文件名</div>
      </div>
      <code className="preview-box">{preview || "…"}</code>
      {usesMetadataTime && (
        <p className="naming-preview-note">
          日期为下载开始时的本地时间；预览随当前时间变化。
        </p>
      )}
    </div>
  );
}
