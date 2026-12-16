/** YouTube source glyph: red rounded rectangle with a white play triangle. */
export function YtGlyph({ className }: { className?: string }) {
  return (
    <svg
      className={className}
      viewBox="0 0 24 24"
      aria-hidden="true"
      focusable="false"
    >
      <rect x="2.5" y="5" width="19" height="14" rx="4" fill="#ff0033" />
      <path d="M10 9v6l5-3z" fill="#fff" />
    </svg>
  );
}
