import type { CustomSubagent, WorkspaceFileEntry } from "../types";

export interface FileMentionPickerProps {
  files: WorkspaceFileEntry[];
  subagents?: CustomSubagent[];
  loading: boolean;
  error: string | null;
  truncated: boolean;
  selectedIndex: number;
  query?: string;
  onSelect: (entry: WorkspaceFileEntry) => void;
  onSelectSubagent?: (subagent: CustomSubagent) => void;
}

/**
 * Popover listing `@` subagent and workspace-file mention matches, rendered
 * just above the composer textarea. Touch-friendly rows (≥ 44px) with
 * keyboard highlight driven by the parent composer.
 */
export function FileMentionPicker({
  files,
  subagents = [],
  loading,
  error,
  truncated,
  selectedIndex,
  query,
  onSelect,
  onSelectSubagent,
}: FileMentionPickerProps) {
  const hasSubagents = subagents.length > 0 && Boolean(onSelectSubagent);
  const showEmpty = !loading && !error && files.length === 0 && !hasSubagents;

  return (
    <div
      className="file-mention-picker"
      role="listbox"
      aria-label="Select subagent or workspace file"
      data-testid="file-mention-picker"
    >
      <div className="file-mention-picker-head">
        <span className="file-mention-picker-title">
          {hasSubagents ? "@ Subagents & Files" : "@ Workspace files"}
        </span>
        {query !== undefined && query.length > 0 && (
          <span className="file-mention-picker-query" title={query}>
            {query}
          </span>
        )}
      </div>
      <div className="file-mention-picker-list">
        {hasSubagents && (
          <>
            {subagents.map((sub, index) => {
              const selected = index === selectedIndex;
              return (
                <button
                  key={`subagent-${sub.id}`}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  className={`file-mention-item${selected ? " file-mention-item--selected" : ""}`}
                  data-testid="subagent-mention-item"
                  onMouseDown={(e) => {
                    e.preventDefault();
                  }}
                  onClick={() => onSelectSubagent?.(sub)}
                >
                  <span className="file-mention-item-icon subagent-mention-badge" aria-hidden="true">
                    @
                  </span>
                  <span className="file-mention-item-main">
                    <span className="file-mention-item-name">
                      @{sub.handle}{" "}
                      <span className="subagent-mention-display-name">· {sub.name}</span>
                      {sub.permissionMode === "read_only" && (
                        <span className="ext-badge ext-badge--ro">Read-only</span>
                      )}
                    </span>
                    {sub.description && (
                      <span className="file-mention-item-path">{sub.description}</span>
                    )}
                  </span>
                </button>
              );
            })}
          </>
        )}
        {loading && files.length === 0 && (
          <div className="file-mention-picker-status">Searching files…</div>
        )}
        {error && <div className="file-mention-picker-status file-mention-picker-error">{error}</div>}
        {showEmpty && (
          <div className="file-mention-picker-status">No matching files found.</div>
        )}
        {files.map((file, index) => {
          const relPath = file.relPath || file.name;
          const itemIndex = hasSubagents ? subagents.length + index : index;
          const selected = itemIndex === selectedIndex;
          return (
            <button
              key={relPath}
              type="button"
              role="option"
              aria-selected={selected}
              className={`file-mention-item${selected ? " file-mention-item--selected" : ""}`}
              data-testid="file-mention-item"
              onMouseDown={(e) => {
                // Prevent textarea blur before click registers.
                e.preventDefault();
              }}
              onClick={() => onSelect(file)}
            >
              <span className="file-mention-item-icon" aria-hidden="true">
                {file.isImage ? "🖼" : "📄"}
              </span>
              <span className="file-mention-item-main">
                <span className="file-mention-item-name">{file.name || relPath}</span>
                {relPath !== (file.name || relPath) && (
                  <span className="file-mention-item-path">{relPath}</span>
                )}
              </span>
            </button>
          );
        })}
        {truncated && (
          <div className="file-mention-picker-status">Results truncated — keep typing to narrow down.</div>
        )}
      </div>
    </div>
  );
}
