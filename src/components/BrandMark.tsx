import { useId } from "react";

/**
 * The ink-card brand mark (white-ground app icon, drawn in currentColor so it
 * follows the sidebar ink in both themes): a rounded card rotated -8° with a
 * negative-space play triangle centered on the card face. Geometry is the
 * app icon's 1024-unit canvas scaled to a 24-unit viewBox:
 *   card 520×520 rx120 at (252, 252), triangle stroke 44 round join.
 * The mask cuts the triangle out so the sidebar surface shows through.
 */
export function BrandMark({ className }: { className?: string }) {
  const maskId = `brand-mark-cutout-${useId().replace(/:/g, "")}`;
  return (
    <svg
      className={className}
      viewBox="0 0 24 24"
      aria-hidden="true"
      focusable="false"
    >
      <mask
        id={maskId}
        maskUnits="userSpaceOnUse"
        x="0"
        y="0"
        width="24"
        height="24"
      >
        <rect width="24" height="24" fill="#fff" />
        <path
          d="M 12 9.7265625 L 14.71875 14.2734375 L 9.28125 14.2734375 Z"
          fill="#000"
          stroke="#000"
          strokeWidth="1.03125"
          strokeLinejoin="round"
          transform="rotate(-8 12 12)"
        />
      </mask>
      <rect
        x="5.90625"
        y="5.90625"
        width="12.1875"
        height="12.1875"
        rx="2.8125"
        fill="currentColor"
        mask={`url(#${maskId})`}
        transform="rotate(-8 12 12)"
      />
    </svg>
  );
}
