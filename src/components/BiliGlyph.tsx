/** Bilibili source glyph: pink rounded TV with a white play triangle. */
export function BiliGlyph({ className }: { className?: string }) {
  return (
    <svg
      className={className}
      viewBox="0 0 24 24"
      aria-hidden="true"
      focusable="false"
    >
      <path
        d="M8 3.2l2.6 3M16 3.2l-2.6 3"
        stroke="#fb7299"
        strokeWidth="1.9"
        fill="none"
        strokeLinecap="round"
      />
      <rect x="2.6" y="6.2" width="18.8" height="14" rx="4.2" fill="#fb7299" />
      <path d="M10 10.6v5.2l4.8-2.6z" fill="#fff" />
    </svg>
  );
}
