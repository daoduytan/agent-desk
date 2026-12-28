import type { GitProvider, PullRequestSummary } from "../types";

export interface ParsedPrRoute {
  open: boolean;
  repoId: string | null;
  number: number | null;
}

export function parsePrRouteFromHash(hash: string): ParsedPrRoute {
  const clean = hash.replace(/^#\/?/, "");
  if (clean === "prs" || clean.startsWith("prs?")) {
    return { open: true, repoId: null, number: null };
  }
  if (!clean.startsWith("prs/")) {
    return { open: false, repoId: null, number: null };
  }
  const rest = clean.slice("prs/".length).split("?")[0] ?? "";
  const parts = rest.split("/").filter(Boolean);
  if (parts.length >= 2) {
    const repoId = decodeURIComponent(parts[0]);
    const num = Number.parseInt(parts[1], 10);
    if (repoId && Number.isFinite(num) && num > 0) {
      return { open: true, repoId, number: num };
    }
  }
  return { open: true, repoId: null, number: null };
}

export function hashForPrList(): string {
  return "#/prs";
}

export function hashForPrDetail(repoId: string, number: number): string {
  return `#/prs/${encodeURIComponent(repoId)}/${number}`;
}

export function prNumberPrefix(provider: GitProvider): string {
  return provider === "gitlab" ? "!" : "#";
}

export function providerDisplayName(provider: GitProvider): string {
  return provider === "gitlab" ? "GitLab" : "GitHub";
}

export function isSafeExternalHttpUrl(raw?: string | null): boolean {
  if (!raw) return false;
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "https:" || parsed.protocol === "http:";
  } catch {
    return false;
  }
}

export function ciStatusLabel(status?: string): string {
  switch ((status ?? "").toLowerCase()) {
    case "success":
      return "CI passed";
    case "failed":
      return "CI failed";
    case "pending":
      return "CI running";
    case "neutral":
      return "CI skipped";
    default:
      return "";
  }
}

export function mergeableLabel(mergeable?: string): string {
  switch ((mergeable ?? "").toLowerCase()) {
    case "conflicting":
      return "Conflict";
    case "blocked":
      return "Blocked";
    case "mergeable":
      return "Ready to merge";
    default:
      return "";
  }
}

export function defaultMergeMethodsForProvider(provider: GitProvider): string[] {
  return provider === "gitlab"
    ? ["merge", "squash"]
    : ["merge", "squash", "rebase"];
}

export function canQuickMerge(pr: PullRequestSummary): {
  allowed: boolean;
  reason?: string;
} {
  if (pr.state.toLowerCase() !== "open") {
    return { allowed: false, reason: "PR/MR is no longer open" };
  }
  if (pr.draft) {
    return { allowed: false, reason: "Cannot merge a draft" };
  }
  if (pr.mergeable?.toLowerCase() === "conflicting") {
    return { allowed: false, reason: "Has merge conflicts" };
  }
  return { allowed: true };
}

export function formatShortTimestamp(ms?: number | null): string {
  if (!ms || ms <= 0) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 60) return "just now";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}d ago`;
  return new Date(ms).toLocaleDateString("vi-VN");
}
