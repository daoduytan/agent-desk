import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { PromptAttachment, WorkspaceFileEntry } from "../types.ts";
import {
  getAttachmentDisplayName,
  MAX_PROMPT_ATTACHMENTS,
  validateDeviceFile,
  workspaceEntryToAttachment,
  type ComposerAttachmentItem,
} from "./attachments.ts";

export interface UseComposerAttachmentsOptions {
  items: ComposerAttachmentItem[];
  onChange: (nextItems: ComposerAttachmentItem[]) => void;
  scopeKey?: unknown;
  onUpdateScopedItems?: (
    scopeKey: unknown,
    updater: (prev: ComposerAttachmentItem[]) => ComposerAttachmentItem[]
  ) => void;
  uploadAttachment: (file: File) => Promise<PromptAttachment>;
  deleteAttachment: (id: string) => Promise<unknown>;
  maxAttachments?: number;
  onError?: (message: string) => void;
}

export interface UseComposerAttachmentsResult {
  addDeviceFiles: (
    files: FileList | readonly File[] | Iterable<File> | null | undefined
  ) => Promise<void>;
  addWorkspaceFile: (entry: WorkspaceFileEntry) => boolean;
  removeAttachment: (clientId: string) => void;
  retryAttachment: (clientId: string) => Promise<void>;
  clearAttachments: (opts?: { deleteDrafts?: boolean }) => void;
  readyAttachments: PromptAttachment[];
  isUploading: boolean;
  hasError: boolean;
  error: string | null;
  clearError: () => void;
}

let globalAttachmentClientSeq = 0;

function nextClientId(prefix: string): string {
  return `${prefix}-${++globalAttachmentClientSeq}`;
}

function createObjectUrlSafe(file: File): string | undefined {
  if (typeof URL === "undefined" || typeof URL.createObjectURL !== "function") {
    return undefined;
  }
  try {
    return URL.createObjectURL(file);
  } catch {
    return undefined;
  }
}

function revokeObjectUrlSafe(url?: string): void {
  if (!url || typeof URL === "undefined" || typeof URL.revokeObjectURL !== "function") {
    return;
  }
  try {
    URL.revokeObjectURL(url);
  } catch {
    // Ignore revoke failures in restricted test/browser contexts.
  }
}

function extractErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message.trim()) {
    return err.message.trim();
  }
  if (typeof err === "string" && err.trim()) {
    return err.trim();
  }
  return fallback;
}

function applyAttachmentUploadResult(
  prev: readonly ComposerAttachmentItem[],
  clientId: string,
  outcome:
    | { ok: true; uploaded: PromptAttachment }
    | { ok: false; errorMessage: string }
): { matched: boolean; next: ComposerAttachmentItem[] } {
  if (!prev.some((item) => item.clientId === clientId)) {
    return { matched: false, next: prev as ComposerAttachmentItem[] };
  }
  return {
    matched: true,
    next: prev.map((item) => {
      if (item.clientId !== clientId) return item;
      if (outcome.ok) {
        const { uploaded } = outcome;
        return {
          ...item,
          status: "ready",
          attachment: uploaded,
          name: uploaded.name || item.name,
          isImage: Boolean(uploaded.isImage),
          sizeBytes: uploaded.sizeBytes ?? item.sizeBytes,
          errorMessage: undefined,
        };
      }
      return {
        ...item,
        status: "error",
        errorMessage: outcome.errorMessage,
      };
    }),
  };
}

/**
 * Manages draft prompt attachments for a composer:
 * - Client-side format/size validation and max-10 attachment cap
 * - Immediate upload for device files with object URL previews and retry support
 * - Workspace file deduplication by `relPath`
 * - Draft cleanup (`DELETE /api/attachments/{id}`) and object URL revocation on removal
 */
export function useComposerAttachments({
  items,
  onChange,
  scopeKey,
  onUpdateScopedItems,
  uploadAttachment,
  deleteAttachment,
  maxAttachments = MAX_PROMPT_ATTACHMENTS,
  onError,
}: UseComposerAttachmentsOptions): UseComposerAttachmentsResult {
  const [error, setError] = useState<string | null>(null);

  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const onUpdateScopedItemsRef = useRef(onUpdateScopedItems);
  onUpdateScopedItemsRef.current = onUpdateScopedItems;
  const activeScopeKeyRef = useRef<unknown>(scopeKey);
  activeScopeKeyRef.current = scopeKey;
  const uploadRef = useRef(uploadAttachment);
  uploadRef.current = uploadAttachment;
  const deleteRef = useRef(deleteAttachment);
  deleteRef.current = deleteAttachment;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  const cancelledClientIdsRef = useRef(new Set<string>());
  const prevItemsPropRef = useRef(items);
  const latestItemsRef = useRef<ComposerAttachmentItem[]>(items);
  if (prevItemsPropRef.current !== items) {
    prevItemsPropRef.current = items;
    latestItemsRef.current = items;
  }

  const commitItems = useCallback(
    (updater: (prev: ComposerAttachmentItem[]) => ComposerAttachmentItem[]) => {
      const next = updater(latestItemsRef.current);
      latestItemsRef.current = next;
      onChangeRef.current(next);
      return next;
    },
    []
  );

  const reportError = useCallback((message: string) => {
    setError(message);
    onErrorRef.current?.(message);
  }, []);

  const clearError = useCallback(() => {
    setError(null);
  }, []);

  const settleUploadForClientId = useCallback(
    (
      clientId: string,
      originScopeKey: unknown,
      outcome:
        | { ok: true; uploaded: PromptAttachment }
        | { ok: false; errorMessage: string }
    ) => {
      if (cancelledClientIdsRef.current.has(clientId)) {
        cancelledClientIdsRef.current.delete(clientId);
        if (outcome.ok && outcome.uploaded?.id) {
          void Promise.resolve(deleteRef.current(outcome.uploaded.id)).catch(() => {});
        }
        return;
      }

      if (isMountedRef.current && originScopeKey === activeScopeKeyRef.current) {
        let matched = false;
        commitItems((prev) => {
          const res = applyAttachmentUploadResult(prev, clientId, outcome);
          matched = res.matched;
          return res.next;
        });
        if (!matched && outcome.ok && outcome.uploaded?.id) {
          void Promise.resolve(deleteRef.current(outcome.uploaded.id)).catch(() => {});
        }
        return;
      }

      if (onUpdateScopedItemsRef.current) {
        let matched = false;
        onUpdateScopedItemsRef.current(originScopeKey, (prev) => {
          const res = applyAttachmentUploadResult(prev, clientId, outcome);
          matched = res.matched;
          return res.next;
        });
        if (!matched && outcome.ok && outcome.uploaded?.id) {
          void Promise.resolve(deleteRef.current(outcome.uploaded.id)).catch(() => {});
        }
        return;
      }

      if (outcome.ok && outcome.uploaded?.id) {
        void Promise.resolve(deleteRef.current(outcome.uploaded.id)).catch(() => {});
      }
    },
    [commitItems]
  );

  const runUploadForClientId = useCallback(
    async (clientId: string, file: File, originScopeKey: unknown): Promise<void> => {
      try {
        const uploaded = await uploadRef.current(file);
        settleUploadForClientId(clientId, originScopeKey, { ok: true, uploaded });
      } catch (err) {
        const message = extractErrorMessage(err, "Upload failed.");
        settleUploadForClientId(clientId, originScopeKey, { ok: false, errorMessage: message });
      }
    },
    [settleUploadForClientId]
  );

  const addDeviceFiles = useCallback(
    async (files: FileList | readonly File[] | Iterable<File> | null | undefined) => {
      if (!files) return;
      const incoming = Array.from(files).filter(Boolean);
      if (incoming.length === 0) return;

      const originScopeKey = activeScopeKeyRef.current;
      setError(null);
      const pendingUploads: Array<{ clientId: string; file: File }> = [];
      let hitLimit = false;

      commitItems((prev) => {
        const availableSlots = Math.max(0, maxAttachments - prev.length);
        if (availableSlots === 0) {
          hitLimit = true;
          return prev;
        }

        const accepted = incoming.slice(0, availableSlots);
        if (incoming.length > availableSlots) {
          hitLimit = true;
        }

        const addedItems: ComposerAttachmentItem[] = accepted.map((file) => {
          const clientId = nextClientId("att");
          const displayName = getAttachmentDisplayName(file);
          const validation = validateDeviceFile(file);
          if (!validation.valid) {
            return {
              clientId,
              status: "error",
              file,
              name: displayName,
              isImage: validation.isImage,
              sizeBytes: validation.sizeBytes,
              errorMessage: validation.error,
            };
          }

          const localPreviewUrl = validation.isImage ? createObjectUrlSafe(file) : undefined;
          pendingUploads.push({ clientId, file });
          return {
            clientId,
            status: "uploading",
            file,
            localPreviewUrl,
            name: displayName,
            isImage: validation.isImage,
            sizeBytes: validation.sizeBytes,
          };
        });

        return [...prev, ...addedItems];
      });

      if (hitLimit) {
        reportError(`Maximum ${maxAttachments} attachments allowed per message.`);
      }

      if (pendingUploads.length > 0) {
        await Promise.all(
          pendingUploads.map(({ clientId, file }) =>
            runUploadForClientId(clientId, file, originScopeKey)
          )
        );
      }
    },
    [commitItems, maxAttachments, reportError, runUploadForClientId]
  );

  const addWorkspaceFile = useCallback(
    (entry: WorkspaceFileEntry): boolean => {
      const relPath = String(entry?.relPath || "").trim();
      if (!relPath) return false;

      setError(null);
      let added = false;
      let hitLimit = false;

      commitItems((prev) => {
        const duplicate = prev.some(
          (item) =>
            item.attachment?.kind === "workspace" && item.attachment.relPath === relPath
        );
        if (duplicate) {
          return prev;
        }
        if (prev.length >= maxAttachments) {
          hitLimit = true;
          return prev;
        }

        const name = entry.name || relPath.split("/").pop() || relPath;
        const isImage = Boolean(entry.isImage);
        const attachment = workspaceEntryToAttachment(entry);
        added = true;
        return [
          ...prev,
          {
            clientId: nextClientId("ws"),
            status: "ready",
            attachment,
            name,
            isImage,
            sizeBytes: entry.sizeBytes,
          },
        ];
      });

      if (hitLimit) {
        reportError(`Maximum ${maxAttachments} attachments allowed per message.`);
      }
      return added;
    },
    [commitItems, maxAttachments, reportError]
  );

  const removeAttachment = useCallback(
    (clientId: string) => {
      const target = latestItemsRef.current.find((item) => item.clientId === clientId);
      if (!target) return;

      setError(null);
      if (target.status === "uploading") {
        cancelledClientIdsRef.current.add(clientId);
      }
      revokeObjectUrlSafe(target.localPreviewUrl);
      commitItems((prev) => prev.filter((item) => item.clientId !== clientId));

      if (
        target.status === "ready" &&
        target.attachment?.kind === "upload" &&
        target.attachment.id
      ) {
        void Promise.resolve(deleteRef.current(target.attachment.id)).catch(() => {});
      }
    },
    [commitItems]
  );

  const retryAttachment = useCallback(
    async (clientId: string) => {
      const target = latestItemsRef.current.find((item) => item.clientId === clientId);
      if (!target || target.status !== "error" || !target.file) {
        return;
      }

      const file = target.file;
      const validation = validateDeviceFile(file);
      if (!validation.valid) {
        commitItems((prev) =>
          prev.map((item) =>
            item.clientId === clientId
              ? {
                  ...item,
                  status: "error",
                  errorMessage: validation.error,
                }
              : item
          )
        );
        return;
      }

      const originScopeKey = activeScopeKeyRef.current;
      setError(null);
      const nextPreviewUrl =
        target.localPreviewUrl || (validation.isImage ? createObjectUrlSafe(file) : undefined);

      commitItems((prev) =>
        prev.map((item) =>
          item.clientId === clientId
            ? {
                ...item,
                status: "uploading",
                localPreviewUrl: nextPreviewUrl,
                errorMessage: undefined,
              }
            : item
        )
      );

      await runUploadForClientId(clientId, file, originScopeKey);
    },
    [commitItems, runUploadForClientId]
  );

  const clearAttachments = useCallback(
    (opts?: { deleteDrafts?: boolean }) => {
      const current = latestItemsRef.current;
      for (const item of current) {
        if (item.status === "uploading") {
          cancelledClientIdsRef.current.add(item.clientId);
        }
        revokeObjectUrlSafe(item.localPreviewUrl);
        if (
          opts?.deleteDrafts &&
          item.status === "ready" &&
          item.attachment?.kind === "upload" &&
          item.attachment.id
        ) {
          void Promise.resolve(deleteRef.current(item.attachment.id)).catch(() => {});
        }
      }
      setError(null);
      if (current.length > 0) {
        commitItems(() => []);
      }
    },
    [commitItems]
  );

  const readyAttachments = useMemo<PromptAttachment[]>(
    () =>
      items
        .filter(
          (item): item is ComposerAttachmentItem & { attachment: PromptAttachment } =>
            item.status === "ready" && Boolean(item.attachment)
        )
        .map((item) => item.attachment),
    [items]
  );

  const isUploading = useMemo(
    () => items.some((item) => item.status === "uploading"),
    [items]
  );

  const hasError = useMemo(
    () => items.some((item) => item.status === "error"),
    [items]
  );

  return {
    addDeviceFiles,
    addWorkspaceFile,
    removeAttachment,
    retryAttachment,
    clearAttachments,
    readyAttachments,
    isUploading,
    hasError,
    error,
    clearError,
  };
}
