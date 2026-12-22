import type { CodingAgentQuotaBucket } from "../types";

export const QUOTA_CAPABLE_AGENT_TYPES = new Set([
  "antigravity",
  "opencode",
  "codex",
  "cline",
]);

export function agentSupportsQuota(agentType: string): boolean {
  return QUOTA_CAPABLE_AGENT_TYPES.has(agentType.trim().toLowerCase());
}

export function clampQuotaFraction(fraction: number): number {
  if (!Number.isFinite(fraction) || fraction < 0) return 0;
  if (fraction > 1) return 1;
  return fraction;
}

export function formatQuotaPercent(fraction: number): string {
  return `${Math.round(clampQuotaFraction(fraction) * 100)}%`;
}

export function getQuotaSeverity(
  fraction: number
): "good" | "warning" | "critical" {
  const f = clampQuotaFraction(fraction);
  if (f < 0.2) return "critical";
  if (f < 0.5) return "warning";
  return "good";
}

export function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens < 0) return "0";
  if (tokens >= 1_000_000_000) return `${(tokens / 1_000_000_000).toFixed(1)}B`;
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}K`;
  return String(Math.round(tokens));
}

export function formatBucketLabel(bucket: CodingAgentQuotaBucket): string {
  const win = (bucket.window || "").trim().toLowerCase();
  if (win === "5h") return "5 hours";
  if (win === "weekly") return "Weekly";
  if (win === "monthly") return "Monthly";
  return bucket.name;
}

export function formatResetTimeRelative(
  iso?: string | null,
  nowMs: number = Date.now()
): string {
  if (!iso) return "";
  const target = Date.parse(iso);
  if (Number.isNaN(target)) return "";
  const diffMs = target - nowMs;
  if (diffMs <= 0) return "refreshed";
  const totalMins = Math.floor(diffMs / 60_000);
  const days = Math.floor(totalMins / (60 * 24));
  const hours = Math.floor(totalMins / 60) % 24;
  const mins = totalMins % 60;
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  if (mins > 0) return `${mins}m`;
  return "<1m";
}
