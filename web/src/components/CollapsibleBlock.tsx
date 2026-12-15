import { useState } from "react";

export function CollapsibleBlock({
  label,
  content,
  defaultOpen = false,
}: {
  label: string;
  content: string;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  if (!content.trim()) return null;

  return (
    <div className="collapsible-card">
      <button
        type="button"
        className="collapsible-toggle"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
      >
        <span>{label}</span>
        <span>{open ? "▴" : "▾"}</span>
      </button>
      {open && <div className="collapsible-body">{content}</div>}
    </div>
  );
}
