export function BranchDivider({
  sourceTitle,
  onOpenSource,
}: {
  sourceTitle?: string;
  onOpenSource?: () => void;
}) {
  const title = (sourceTitle ?? "").trim() || "Original session";
  return (
    <div className="branch-divider" role="separator" aria-label={`Branched from ${title}`}>
      <span className="branch-divider-line" aria-hidden="true" />
      <div className="branch-divider-pill">
        <span>⑂ Branched from</span>
        {onOpenSource ? (
          <button type="button" className="branch-divider-link" onClick={onOpenSource}>
            {title}
          </button>
        ) : (
          <span className="branch-divider-source-text">{title}</span>
        )}
      </div>
      <span className="branch-divider-line" aria-hidden="true" />
    </div>
  );
}
