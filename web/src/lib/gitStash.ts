import type { GitPushStashInput, StashEntry } from "../types.ts";
import { formatShortSha } from "./gitPanel.ts";

export function normalizeStashMessage(message: string | null | undefined): string | undefined {
  const trimmed = (message ?? "").trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

export function buildStashPushInput(
  message: string | null | undefined,
  includeUntracked: boolean
): GitPushStashInput {
  const normalized = normalizeStashMessage(message);
  if (normalized) {
    return { message: normalized, includeUntracked };
  }
  return { includeUntracked };
}

export function stashEntryShortOid(oid: string, length = 7): string {
  return formatShortSha(oid, length);
}

export function stashEntrySummary(entry: StashEntry): string {
  const parts: string[] = [entry.reference];
  const branch = entry.branch?.trim();
  if (branch) parts.push(branch);
  const message = entry.message.trim();
  if (message) parts.push(message);
  return parts.join(" · ");
}

export function stashDropPrompt(entry: StashEntry): string {
  const message = entry.message.trim();
  if (!message) {
    return `Drop ${entry.reference}? This cannot be undone.`;
  }
  return `Drop ${entry.reference} (${message})? This cannot be undone.`;
}

export function canConfirmStashDrop(
  confirmChecked: boolean,
  submitting: boolean
): boolean {
  return confirmChecked && !submitting;
}

export function stashPushOutcomeMessage(
  saved: boolean,
  reference: string | null | undefined
): { ok: boolean; message: string } {
  if (!saved) {
    return { ok: false, message: "No local changes to save." };
  }
  const clean = reference?.trim();
  return {
    ok: true,
    message: clean ? `Saved ${clean}.` : "Saved changes to stash.",
  };
}
