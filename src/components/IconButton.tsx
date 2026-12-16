import type { LucideIcon } from "lucide-react";

interface IconButtonProps {
  icon: LucideIcon;
  label: string;
  onClick: () => void;
  danger?: boolean;
  disabled?: boolean;
  action?: string;
  /** Spins the icon and marks the control busy while work is in flight. */
  busy?: boolean;
}

export function IconButton({
  icon: Icon,
  label,
  onClick,
  danger = false,
  disabled = false,
  action,
  busy = false,
}: IconButtonProps) {
  return (
    <button
      type="button"
      className={`icon-btn${danger ? " danger" : ""}${busy ? " busy" : ""}`}
      aria-label={label}
      aria-busy={busy || undefined}
      title={label}
      data-action={action}
      disabled={disabled}
      onClick={onClick}
    >
      <Icon size={14} strokeWidth={2} />
    </button>
  );
}
