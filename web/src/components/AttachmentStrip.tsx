import { useState } from "react";
import { buildAttachmentContentUrl } from "../api";
import {
  formatAttachmentSize,
  type ComposerAttachmentItem,
} from "../lib/attachments";

export interface AttachmentStripProps {
  items: ComposerAttachmentItem[];
  workspacePath?: string;
  sessionId?: string;
  disabled?: boolean;
  onRemove: (clientId: string) => void;
  onRetry?: (clientId: string) => void;
  onPreviewImage?: (image: { src: string; name: string }) => void;
}

function UploadingSpinner({ displayName, inline = false }: { displayName: string; inline?: boolean }) {
  return (
    <span
      className={inline ? "composer-attachment-uploading-inline" : "composer-attachment-uploading"}
      role="status"
      aria-label={`Đang tải lên ${displayName}`}
      title="Đang tải lên..."
      data-testid="composer-attachment-spinner"
    >
      <span className="status-spinner status-spinner-run" aria-hidden="true" />
    </span>
  );
}

function RemoveAttachmentButton({
  displayName,
  disabled,
  onClick,
}: {
  displayName: string;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="composer-attachment-remove"
      data-action="remove-attachment"
      disabled={disabled}
      title={`Xóa ${displayName}`}
      aria-label={`Xóa ${displayName}`}
      onClick={onClick}
    >
      ×
    </button>
  );
}

function AttachmentThumb({ src, alt }: { src: string; alt: string }) {
  const [failed, setFailed] = useState(false);
  if (failed) {
    return (
      <span className="composer-attachment-thumb-fallback" aria-hidden="true">
        🖼
      </span>
    );
  }
  return (
    <img
      src={src}
      alt={alt}
      width={48}
      height={48}
      className="composer-attachment-thumb-img"
      onError={() => setFailed(true)}
    />
  );
}

/**
 * Compact horizontal strip of pending/uploaded composer attachments.
 * 48×48 thumbnails for images (tap opens the lightbox), metadata chips for
 * text/workspace files, spinner while uploading, retry on error.
 * All touch targets are ≥ 44×44px for mobile.
 */
export function AttachmentStrip({
  items,
  workspacePath,
  sessionId,
  disabled = false,
  onRemove,
  onRetry,
  onPreviewImage,
}: AttachmentStripProps) {
  if (items.length === 0) return null;

  return (
    <div
      className="composer-attachments"
      role="region"
      aria-label="Tệp đính kèm"
      data-testid="composer-attachment-strip"
    >
      <div className="composer-attachments-strip">
        {items.map((item) => {
          const displayName = item.attachment?.name || item.name;
          const relPath = item.attachment?.relPath;
          const titleText = relPath || displayName;
          const isWorkspace = item.attachment?.kind === "workspace";
          const isError = item.status === "error";
          const isUploading = item.status === "uploading";
          const sizeBytes = item.attachment?.sizeBytes ?? item.sizeBytes;
          const sizeLabel = formatAttachmentSize(sizeBytes);

          if (item.isImage && !isError) {
            const remoteUrl = item.attachment
              ? buildAttachmentContentUrl(item.attachment, { workspacePath, sessionId })
              : null;
            const imageSrc = item.localPreviewUrl || remoteUrl;
            const canPreview = Boolean(imageSrc && item.status === "ready" && onPreviewImage);

            return (
              <div
                key={item.clientId}
                className={`composer-attachment-card is-image${isUploading ? " is-uploading" : ""}`}
                data-testid="composer-attachment-item"
                data-attachment-kind={item.attachment?.kind || "upload"}
                data-attachment-status={item.status}
              >
                <button
                  type="button"
                  className="composer-attachment-thumb-btn"
                  data-action="preview-attachment-image"
                  title={titleText}
                  aria-label={canPreview ? `Xem trước ${displayName}` : displayName}
                  disabled={!canPreview}
                  onClick={() => {
                    if (canPreview && imageSrc) {
                      onPreviewImage?.({ src: imageSrc, name: displayName });
                    }
                  }}
                >
                  {imageSrc ? (
                    <AttachmentThumb src={imageSrc} alt={displayName} />
                  ) : (
                    <span className="composer-attachment-thumb-fallback" aria-hidden="true">
                      🖼
                    </span>
                  )}
                </button>
                {isUploading ? <UploadingSpinner displayName={displayName} /> : null}
                <RemoveAttachmentButton
                  displayName={displayName}
                  disabled={disabled}
                  onClick={() => onRemove(item.clientId)}
                />
              </div>
            );
          }

          const errorText = item.errorMessage || "Tải lên thất bại";

          return (
            <div
              key={item.clientId}
              className={`composer-attachment-chip${isError ? " is-error" : ""}${isUploading ? " is-uploading" : ""}${isWorkspace ? " is-workspace" : ""}`}
              data-testid="composer-attachment-item"
              data-attachment-kind={item.attachment?.kind || "upload"}
              data-attachment-status={item.status}
            >
              <span className="composer-attachment-chip-icon" aria-hidden="true">
                {isError ? "⚠" : isWorkspace ? "@" : "📄"}
              </span>
              <span className="composer-attachment-chip-name" title={titleText}>
                {displayName}
              </span>
              {isUploading ? (
                <UploadingSpinner displayName={displayName} inline />
              ) : isError ? (
                <>
                  <span className="composer-attachment-error" title={errorText}>
                    {errorText}
                  </span>
                  {onRetry ? (
                    <button
                      type="button"
                      className="composer-attachment-retry"
                      data-action="retry-attachment"
                      disabled={disabled}
                      title={`Thử lại tải lên ${displayName}`}
                      aria-label={`Thử lại ${displayName}`}
                      onClick={() => onRetry(item.clientId)}
                    >
                      ↻
                      <span>Thử lại</span>
                    </button>
                  ) : null}
                </>
              ) : (
                <>
                  {isWorkspace ? (
                    <span className="composer-attachment-badge" title={titleText}>
                      @
                    </span>
                  ) : null}
                  {sizeLabel ? (
                    <span className="composer-attachment-size">{sizeLabel}</span>
                  ) : null}
                </>
              )}
              <RemoveAttachmentButton
                displayName={displayName}
                disabled={disabled}
                onClick={() => onRemove(item.clientId)}
              />
            </div>
          );
        })}
      </div>
    </div>
  );
}
