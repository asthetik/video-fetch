import type { SourceConfig } from "../lib/sources";
import { BiliGlyph } from "./BiliGlyph";
import { YtGlyph } from "./YtGlyph";

/** Renders the source's brand glyph for the sidebar and composer. */
export function SourceGlyph({
  icon,
  className,
}: {
  icon: SourceConfig["icon"];
  className?: string;
}) {
  return icon === "youtube" ? (
    <YtGlyph className={className} />
  ) : (
    <BiliGlyph className={className} />
  );
}
