import type { ExtractedMarkdownToolFile } from "../lib/markdownFiles";

export function MarkdownFileChips({
  files,
  onOpenFile,
}: {
  files: ExtractedMarkdownToolFile[];
  onOpenFile: (path: string) => void;
}) {
  if (!files || files.length === 0) return null;
  return (
    <div className="md-tool-chips" role="group" aria-label="Markdown files touched">
      {files.map((file) => {
        const label = file.action === "created" ? "Created" : "Updated";
        return (
          <button
            key={file.path}
            type="button"
            className="md-tool-chip"
            title={`Open ${file.path}`}
            onClick={() => onOpenFile(file.path)}
          >
            <span aria-hidden="true">📘</span>
            <span>
              {file.name} · {label}
            </span>
          </button>
        );
      })}
    </div>
  );
}
