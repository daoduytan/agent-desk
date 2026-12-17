import { useEffect } from "react";
import { createPortal } from "react-dom";

export interface ImageLightboxModalProps {
  image: { src: string; name: string } | null;
  onClose: () => void;
}

/**
 * Fullscreen dark lightbox for previewing attached images.
 * Portals to `document.body` so ancestor stacking contexts never trap it.
 * Closes on Escape, backdrop click, or the 44×44px close button.
 */
export function ImageLightboxModal({ image, onClose }: ImageLightboxModalProps) {
  useEffect(() => {
    if (!image) return;

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };

    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [image, onClose]);

  if (!image) return null;

  const displayName = image.name || "Hình ảnh";

  const modalNode = (
    <div
      className="image-lightbox-backdrop"
      data-testid="image-lightbox-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          onClose();
        }
      }}
    >
      <div
        className="image-lightbox-modal"
        role="dialog"
        aria-modal="true"
        aria-label={displayName}
      >
        <div className="image-lightbox-head">
          <span className="image-lightbox-title" title={displayName}>
            {displayName}
          </span>
          <div className="image-lightbox-actions">
            <a
              className="image-lightbox-download"
              href={image.src}
              download={displayName}
              title={`Tải xuống ${displayName}`}
              aria-label={`Tải xuống ${displayName}`}
            >
              ⬇
            </a>
            <button
              type="button"
              className="image-lightbox-close"
              data-action="close-image-lightbox"
              title="Đóng (Esc)"
              aria-label="Đóng xem trước ảnh"
              onClick={onClose}
            >
              ×
            </button>
          </div>
        </div>
        <div className="image-lightbox-body">
          <img className="image-lightbox-img" src={image.src} alt={displayName} />
        </div>
      </div>
    </div>
  );

  return typeof document !== "undefined" ? createPortal(modalNode, document.body) : modalNode;
}
