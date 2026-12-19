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
      return "CI đạt";
    case "failed":
      return "CI lỗi";
    case "pending":
      return "CI đang chạy";
    case "neutral":
      return "CI bỏ qua";
    default:
      return "";
  }
}

export function mergeableLabel(mergeable?: string): string {
  switch ((mergeable ?? "").toLowerCase()) {
    case "conflicting":
      return "Xung đột";
    case "blocked":
      return "Bị chặn";
    case "mergeable":
      return "Sẵn sàng merge";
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
    return { allowed: false, reason: "PR/MR không còn mở" };
  }
  if (pr.draft) {
    return { allowed: false, reason: "Không thể merge bản nháp (Draft)" };
  }
  if (pr.mergeable?.toLowerCase() === "conflicting") {
    return { allowed: false, reason: "Đang có xung đột (Conflict)" };
  }
  return { allowed: true };
}

export function formatShortTimestamp(ms?: number | null): string {
  if (!ms || ms <= 0) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 60) return "vừa xong";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}p trước`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}g trước`;
  if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}ng trước`;
  return new Date(ms).toLocaleDateString("vi-VN");
}
