import type { PromptAttachment } from "../types.ts";

export const MAX_PROMPT_ATTACHMENTS = 10;
export const MAX_IMAGE_ATTACHMENT_BYTES = 10 * 1024 * 1024; // 10 MiB
export const MAX_TEXT_ATTACHMENT_BYTES = 2 * 1024 * 1024; // 2 MiB

export const SUPPORTED_RASTER_IMAGE_MIME_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);

const RASTER_IMAGE_MIME_BY_EXT: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
};

const RASTER_IMAGE_EXT_BY_MIME: Record<string, string> = {
  "image/png": ".png",
  "image/jpeg": ".jpg",
  "image/webp": ".webp",
  "image/gif": ".gif",
};

export const SUPPORTED_RASTER_IMAGE_EXTENSIONS = new Set(
  Object.keys(RASTER_IMAGE_MIME_BY_EXT)
);

const DISALLOWED_BINARY_EXTENSIONS = new Set([
  ".ico",
  ".bmp",
  ".tiff",
  ".tif",
  ".avif",
  ".heic",
  ".pdf",
  ".zip",
  ".tar",
  ".gz",
  ".tgz",
  ".bz2",
  ".xz",
  ".7z",
  ".rar",
  ".doc",
  ".docx",
  ".xls",
  ".xlsx",
  ".ppt",
  ".pptx",
  ".wasm",
  ".exe",
  ".dll",
  ".so",
  ".dylib",
  ".bin",
  ".o",
  ".a",
  ".class",
  ".jar",
  ".pyc",
  ".pyo",
  ".db",
  ".sqlite",
  ".sqlite3",
  ".woff",
  ".woff2",
  ".ttf",
  ".otf",
  ".eot",
  ".mp3",
  ".mp4",
  ".mov",
  ".avi",
  ".mkv",
  ".wav",
  ".flac",
  ".ogg",
  ".webm",
]);

const DISALLOWED_BINARY_MIME_TYPES = new Set([
  "application/pdf",
  "application/zip",
  "application/x-zip-compressed",
  "application/x-gzip",
  "application/gzip",
  "application/x-tar",
  "application/x-7z-compressed",
  "application/x-rar-compressed",
  "application/vnd.rar",
  "application/wasm",
  "application/postscript",
  "application/msword",
  "application/vnd.ms-excel",
  "application/vnd.ms-powerpoint",
  "application/vnd.ms-fontobject",
  "application/font-sfnt",
  "application/font-woff",
  "application/x-msdownload",
  "application/x-executable",
  "application/x-mach-binary",
]);

const KNOWN_TEXT_EXTENSIONS = new Set([
  ".txt",
  ".log",
  ".md",
  ".markdown",
  ".json",
  ".jsonl",
  ".yaml",
  ".yml",
  ".toml",
  ".ini",
  ".conf",
  ".cfg",
  ".env",
  ".csv",
  ".tsv",
  ".xml",
  ".html",
  ".htm",
  ".css",
  ".scss",
  ".less",
  ".svg",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".ts",
  ".tsx",
  ".mts",
  ".cts",
  ".go",
  ".py",
  ".rb",
  ".rs",
  ".java",
  ".kt",
  ".swift",
  ".c",
  ".h",
  ".cc",
  ".cpp",
  ".hpp",
  ".cs",
  ".php",
  ".sh",
  ".bash",
  ".zsh",
  ".fish",
  ".ps1",
  ".sql",
  ".graphql",
  ".gql",
  ".proto",
  ".diff",
  ".patch",
  ".lock",
  ".mod",
  ".sum",
]);

const TYPESCRIPT_VIDEO_QUIRK_EXTENSIONS = new Set([".ts", ".mts", ".cts"]);

export const COMPOSER_FILE_ACCEPT = [
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".gif",
  "text/*",
  "application/json",
  "application/xml",
  "application/javascript",
  "application/typescript",
  "application/x-yaml",
  ".txt",
  ".log",
  ".md",
  ".markdown",
  ".json",
  ".jsonl",
  ".yaml",
  ".yml",
  ".toml",
  ".ini",
  ".conf",
  ".cfg",
  ".env",
  ".csv",
  ".tsv",
  ".xml",
  ".html",
  ".htm",
  ".css",
  ".scss",
  ".less",
  ".svg",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".ts",
  ".tsx",
  ".mts",
  ".cts",
  ".go",
  ".py",
  ".rb",
  ".rs",
  ".java",
  ".kt",
  ".swift",
  ".c",
  ".h",
  ".cc",
  ".cpp",
  ".hpp",
  ".cs",
  ".php",
  ".sh",
  ".bash",
  ".zsh",
  ".fish",
  ".ps1",
  ".sql",
  ".graphql",
  ".gql",
  ".proto",
  ".diff",
  ".patch",
].join(",");

export type ComposerAttachmentStatus = "uploading" | "ready" | "error";

export interface ComposerAttachmentItem {
  clientId: string;
  status: ComposerAttachmentStatus;
  attachment?: PromptAttachment;
  file?: File;
  localPreviewUrl?: string;
  errorMessage?: string;
  name: string;
  isImage: boolean;
  sizeBytes?: number;
}

export type DeviceFileValidationResult =
  | {
      valid: true;
      isImage: boolean;
      mimeType: string;
      sizeBytes: number;
    }
  | {
      valid: false;
      isImage: boolean;
      mimeType?: string;
      sizeBytes?: number;
      error: string;
    };

/** Returns the lowercased base media type without optional MIME parameters. */
export function normalizeAttachmentMimeBase(mimeType?: string): string {
  const trimmed = String(mimeType || "").trim().toLowerCase();
  const semiIdx = trimmed.indexOf(";");
  return semiIdx >= 0 ? trimmed.slice(0, semiIdx).trim() : trimmed;
}

/** Reports whether the given MIME type is one of the four supported raster image types. */
export function isSupportedRasterImageMime(mimeType?: string): boolean {
  return SUPPORTED_RASTER_IMAGE_MIME_TYPES.has(normalizeAttachmentMimeBase(mimeType));
}

function getFileExtension(filename: string): string {
  const clean = String(filename || "").trim().replace(/\\/g, "/");
  const base = clean.split("/").pop() || "";
  const dotIdx = base.lastIndexOf(".");
  if (dotIdx <= 0) return "";
  return base.slice(dotIdx).toLowerCase();
}

/** Returns a safe display name for a selected or pasted File. */
export function getAttachmentDisplayName(file: Pick<File, "name" | "type">): string {
  const trimmed = String(file?.name || "").trim();
  if (trimmed) return trimmed;
  const mimeBase = normalizeAttachmentMimeBase(file?.type);
  const imgExt = RASTER_IMAGE_EXT_BY_MIME[mimeBase];
  if (imgExt) return `clipboard-image${imgExt}`;
  return "attachment.txt";
}

function isDisallowedMimeType(mimeBase: string, ext: string): boolean {
  if (!mimeBase) return false;
  if (mimeBase === "image/svg+xml") return false;
  if (mimeBase.startsWith("image/")) {
    return !SUPPORTED_RASTER_IMAGE_MIME_TYPES.has(mimeBase);
  }
  if (mimeBase.startsWith("audio/") || mimeBase.startsWith("font/")) {
    return true;
  }
  if (mimeBase.startsWith("video/")) {
    // Browsers commonly map TypeScript `.ts` files to `video/mp2t` via IANA extension lookup.
    return !TYPESCRIPT_VIDEO_QUIRK_EXTENSIONS.has(ext);
  }
  if (mimeBase === "application/octet-stream") {
    return !KNOWN_TEXT_EXTENSIONS.has(ext);
  }
  if (mimeBase.startsWith("application/vnd.openxmlformats-officedocument.")) {
    return true;
  }
  return DISALLOWED_BINARY_MIME_TYPES.has(mimeBase);
}

/**
 * Validates a device file before upload against supported formats and size limits:
 * - Raster images (PNG/JPEG/WebP/GIF): max 10 MiB
 * - UTF-8 text/code/log files (including `.svg`): max 2 MiB
 */
export function validateDeviceFile(
  file: Pick<File, "name" | "size" | "type">
): DeviceFileValidationResult {
  const displayName = getAttachmentDisplayName(file);
  const ext = getFileExtension(displayName);
  const mimeBase = normalizeAttachmentMimeBase(file?.type);
  const sizeBytes =
    typeof file?.size === "number" && Number.isFinite(file.size) ? file.size : -1;

  if (sizeBytes < 0) {
    return {
      valid: false,
      isImage: false,
      error: `Could not read size of "${displayName}".`,
    };
  }

  const baseNameLower =
    displayName.replace(/\\/g, "/").split("/").pop()?.toLowerCase() || "";
  if (baseNameLower === ".ds_store") {
    return {
      valid: false,
      isImage: false,
      sizeBytes,
      error: `Unsupported file type for "${displayName}". Attach PNG, JPEG, WebP, GIF images or UTF-8 text/code/log files.`,
    };
  }

  // SVG must always be handled as text/code (never raster image) to prevent XSS.
  if (ext === ".svg" || mimeBase === "image/svg+xml") {
    if (sizeBytes > MAX_TEXT_ATTACHMENT_BYTES) {
      return {
        valid: false,
        isImage: false,
        mimeType: "text/plain; charset=utf-8",
        sizeBytes,
        error: `File "${displayName}" exceeds the 2 MiB limit.`,
      };
    }
    return {
      valid: true,
      isImage: false,
      mimeType: "text/plain; charset=utf-8",
      sizeBytes,
    };
  }

  if (DISALLOWED_BINARY_EXTENSIONS.has(ext) || isDisallowedMimeType(mimeBase, ext)) {
    return {
      valid: false,
      isImage: false,
      ...(mimeBase ? { mimeType: mimeBase } : {}),
      sizeBytes,
      error: `Unsupported file type for "${displayName}". Attach PNG, JPEG, WebP, GIF images or UTF-8 text/code/log files.`,
    };
  }

  const inferredImageMime =
    (SUPPORTED_RASTER_IMAGE_MIME_TYPES.has(mimeBase) ? mimeBase : "") ||
    RASTER_IMAGE_MIME_BY_EXT[ext] ||
    "";
  if (inferredImageMime) {
    if (sizeBytes > MAX_IMAGE_ATTACHMENT_BYTES) {
      return {
        valid: false,
        isImage: true,
        mimeType: inferredImageMime,
        sizeBytes,
        error: `Image "${displayName}" exceeds the 10 MiB limit.`,
      };
    }
    return {
      valid: true,
      isImage: true,
      mimeType: inferredImageMime,
      sizeBytes,
    };
  }

  if (sizeBytes > MAX_TEXT_ATTACHMENT_BYTES) {
    return {
      valid: false,
      isImage: false,
      mimeType: "text/plain; charset=utf-8",
      sizeBytes,
      error: `File "${displayName}" exceeds the 2 MiB limit.`,
    };
  }

  const normalizedTextMime =
    mimeBase && !mimeBase.startsWith("video/") && mimeBase !== "application/octet-stream"
      ? mimeBase
      : "text/plain; charset=utf-8";

  return {
    valid: true,
    isImage: false,
    mimeType: normalizedTextMime,
    sizeBytes,
  };
}

/**
 * Extracts pasted File instances from `ClipboardEvent.clipboardData` without duplicating
 * entries across `items` and `files`. Returns `[]` for plain-text pastes.
 */
export function extractClipboardFiles(
  clipboardData: Pick<DataTransfer, "items" | "files"> | null | undefined
): File[] {
  if (!clipboardData) return [];

  const extracted: File[] = [];
  const items = clipboardData.items;
  if (items && typeof items.length === "number") {
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      if (!item || item.kind !== "file" || typeof item.getAsFile !== "function") {
        continue;
      }
      const file = item.getAsFile();
      if (file) {
        extracted.push(file);
      }
    }
  }
  if (extracted.length > 0) {
    return extracted;
  }

  const files = clipboardData.files;
  if (files && typeof files.length === "number") {
    for (let i = 0; i < files.length; i++) {
      const file = files[i];
      if (file) {
        extracted.push(file);
      }
    }
  }
  return extracted;
}

/** Reports whether a drag/drop DataTransfer payload appears to carry files. */
export function hasTransferFiles(
  dataTransfer: Pick<DataTransfer, "types" | "files"> | null | undefined
): boolean {
  if (!dataTransfer) return false;
  if (dataTransfer.files && dataTransfer.files.length > 0) return true;
  if (dataTransfer.types) {
    for (let i = 0; i < dataTransfer.types.length; i++) {
      if (dataTransfer.types[i] === "Files") return true;
    }
  }
  return false;
}

/** Formats byte counts into compact size labels for attachment chips. */
export function formatAttachmentSize(sizeBytes?: number): string {
  if (typeof sizeBytes !== "number" || !Number.isFinite(sizeBytes) || sizeBytes < 0) {
    return "";
  }
  if (sizeBytes < 1024) {
    return `${Math.round(sizeBytes)} B`;
  }
  if (sizeBytes < 1024 * 1024) {
    const kb = sizeBytes / 1024;
    return `${kb >= 10 ? Math.round(kb) : kb.toFixed(1)} KB`;
  }
  const mb = sizeBytes / (1024 * 1024);
  return `${mb >= 10 ? Math.round(mb) : mb.toFixed(1)} MB`;
}

/** Compares two attachment lists by value in order, treating undefined and empty as equal. */
export function promptAttachmentsEqual(
  a?: readonly PromptAttachment[],
  b?: readonly PromptAttachment[]
): boolean {
  const lenA = a?.length || 0;
  const lenB = b?.length || 0;
  if (lenA !== lenB) return false;
  for (let i = 0; i < lenA; i++) {
    const x = a![i];
    const y = b![i];
    if (
      (x.id || "") !== (y.id || "") ||
      x.kind !== y.kind ||
      x.name !== y.name ||
      (x.relPath || "") !== (y.relPath || "") ||
      (x.mimeType || "") !== (y.mimeType || "") ||
      (x.sizeBytes || 0) !== (y.sizeBytes || 0) ||
      Boolean(x.isImage) !== Boolean(y.isImage)
    ) {
      return false;
    }
  }
  return true;
}

let stepAttachmentClientSeq = 0;

function nextStepAttachmentClientId(): string {
  return `step-att-${++stepAttachmentClientSeq}`;
}

/**
 * Converts persisted step `PromptAttachment`s into composer-style items so the
 * shared `AttachmentStrip`/`useComposerAttachments` stack can edit them.
 * `workspaceOnly` drops `upload` entries (used by template editors).
 */
export function promptAttachmentsToComposerItems(
  attachments: readonly PromptAttachment[] | null | undefined,
  opts?: { workspaceOnly?: boolean }
): ComposerAttachmentItem[] {
  if (!Array.isArray(attachments) || attachments.length === 0) return [];
  const items: ComposerAttachmentItem[] = [];
  for (const att of attachments) {
    if (!att) continue;
    const kind = String(att.kind || "").trim().toLowerCase();
    if (opts?.workspaceOnly && kind === "upload") continue;
    items.push({
      clientId: nextStepAttachmentClientId(),
      status: "ready",
      attachment: { ...att },
      name: att.name || att.relPath || "attachment",
      isImage: Boolean(att.isImage),
      sizeBytes: att.sizeBytes,
    });
  }
  return items;
}

/** Returns the ready `PromptAttachment`s carried by composer items, in order. */
export function readyComposerAttachments(
  items: readonly ComposerAttachmentItem[] | null | undefined
): PromptAttachment[] {
  if (!Array.isArray(items) || items.length === 0) return [];
  const out: PromptAttachment[] = [];
  for (const item of items) {
    if (item.status === "ready" && item.attachment) {
      out.push(item.attachment);
    }
  }
  return out;
}

/** Builds a `Ready` workspace-kind PromptAttachment for an `@` mention entry. */
export function workspaceEntryToAttachment(
  entry: { relPath: string; name: string; mimeType: string; sizeBytes: number; isImage: boolean }
): PromptAttachment {
  return {
    id: "",
    kind: "workspace",
    name: entry.name || entry.relPath.split("/").pop() || entry.relPath,
    relPath: entry.relPath,
    mimeType: entry.mimeType,
    sizeBytes: entry.sizeBytes,
    isImage: entry.isImage,
  };
}
