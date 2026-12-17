import type { WorkspaceFileEntry } from "../types";

export interface FileMentionPickerProps {
  files: WorkspaceFileEntry[];
  loading: boolean;
  error: string | null;
  truncated: boolean;
  selectedIndex: number;
  query?: string;
  onSelect: (entry: WorkspaceFileEntry) => void;
}

/**
 * Popover listing `@` workspace-file mention matches, rendered just above the
 * composer textarea. Touch-friendly rows (≥ 44px) with keyboard highlight
 * driven by the parent composer.
 */
export function FileMentionPicker({
  files,
  loading,
  error,
  truncated,
  selectedIndex,
  query,
  onSelect,
}: FileMentionPickerProps) {
  const showEmpty = !loading && !error && files.length === 0;

  return (
    <div
      className="file-mention-picker"
      role="listbox"
      aria-label="Chọn tệp workspace"
      data-testid="file-mention-picker"
    >
      <div className="file-mention-picker-head">
        <span className="file-mention-picker-title">@ Tệp workspace</span>
        {query !== undefined && query.length > 0 && (
          <span className="file-mention-picker-query" title={query}>
            {query}
          </span>
        )}
      </div>
      <div className="file-mention-picker-list">
        {loading && files.length === 0 && (
          <div className="file-mention-picker-status">Đang tìm tệp…</div>
        )}
        {error && <div className="file-mention-picker-status file-mention-picker-error">{error}</div>}
        {showEmpty && (
          <div className="file-mention-picker-status">Không tìm thấy tệp phù hợp.</div>
        )}
        {files.map((file, index) => {
          const relPath = file.relPath || file.name;
          const selected = index === selectedIndex;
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
          <div className="file-mention-picker-status">Kết quả bị cắt bớt — hãy gõ thêm để thu hẹp.</div>
        )}
      </div>
    </div>
  );
}
