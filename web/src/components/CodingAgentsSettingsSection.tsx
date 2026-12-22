import { useState } from "react";
import { formatApiError, updateCodingAgentSettings } from "../api";
import {
  effectiveDefaultAgent,
  formatModelOptionLabel,
  isAgentEnabled,
  modelsForAgent,
  SUPPORTED_AGENT_OPTIONS,
} from "../lib/agents";
import {
  agentSupportsQuota,
  clampQuotaFraction,
  formatBucketLabel,
  formatCompactTokens,
  formatQuotaPercent,
  formatResetTimeRelative,
  getQuotaSeverity,
} from "../lib/quota";
import type {
  AgentDiscoveryStatus,
  AgentModelCatalog,
  CodingAgentQuota,
  CodingAgentSettings,
} from "../types";
import { CodingAgentIcon } from "./CodingAgentIcon";

interface CodingAgentsSettingsSectionProps {
  modelsCatalog: AgentModelCatalog;
  settings: CodingAgentSettings;
  statuses: AgentDiscoveryStatus[];
  quotas?: Record<string, CodingAgentQuota>;
  refreshingModels: boolean;
  refreshingQuotas?: boolean;
  onRefreshModels: (agentType?: string) => Promise<void> | void;
  onRefreshQuotas?: (agentType?: string) => Promise<void> | void;
  onSettingsUpdated: (
    next: CodingAgentSettings,
    statuses?: AgentDiscoveryStatus[]
  ) => void;
}

export function CodingAgentsSettingsSection({
  modelsCatalog,
  settings,
  statuses,
  quotas = {},
  refreshingModels,
  refreshingQuotas = false,
  onRefreshModels,
  onRefreshQuotas,
  onSettingsUpdated,
}: CodingAgentsSettingsSectionProps) {
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const effectiveDefault = effectiveDefaultAgent(settings);

  const runUpdate = async (
    key: string,
    patch: Parameters<typeof updateCodingAgentSettings>[0]
  ) => {
    setBusyKey(key);
    setError(null);
    try {
      const res = await updateCodingAgentSettings(patch);
      onSettingsUpdated(res.settings, res.statuses);
    } catch (err) {
      setError(formatApiError(err, "Không thể cập nhật cài đặt agent."));
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <div className="field-group">
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: "8px",
        }}
      >
        <span className="field-label">Coding Agents</span>
        <div style={{ display: "flex", alignItems: "center", gap: "6px" }}>
          {onRefreshQuotas && (
            <button
              type="button"
              className="btn btn--sm"
              disabled={refreshingQuotas}
              onClick={() => void onRefreshQuotas()}
            >
              {refreshingQuotas ? "Đang tải quota..." : "Làm mới quota"}
            </button>
          )}
          <button
            type="button"
            className="btn btn--sm"
            disabled={refreshingModels}
            onClick={() => void onRefreshModels()}
          >
            {refreshingModels ? "Đang quét..." : "Làm mới tất cả"}
          </button>
        </div>
      </div>

      {error && <p className="inline-error">{error}</p>}

      <div className="option-list">
        {SUPPORTED_AGENT_OPTIONS.map((opt) => {
          const agent = opt.value;
          const enabled = isAgentEnabled(settings, agent);
          const isDefault = agent === effectiveDefault;
          const status = statuses.find((s) => s.agentType === agent);
          const models = modelsForAgent(modelsCatalog, agent, []);
          const savedDefault = settings.defaultModels?.[agent]?.trim() ?? "";
          const hasSavedMissing =
            savedDefault.length > 0 && !models.some((m) => m.id === savedDefault);
          const installed = Boolean(status?.installed);

          return (
            <div
              key={agent}
              className="setting-card"
              style={{ flexDirection: "column", alignItems: "stretch", gap: "8px" }}
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: "8px",
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: "8px", minWidth: 0 }}>
                  <CodingAgentIcon agentType={agent} size={18} />
                  <div style={{ minWidth: 0 }}>
                    <div style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                      <span className="option-name">{opt.label}</span>
                      {isDefault && (
                        <span className="option-desc" style={{ fontWeight: 600 }}>
                          Mặc định
                        </span>
                      )}
                    </div>
                    <div className="option-desc">
                      {installed ? "Đã cài" : "Chưa tìm thấy CLI"} ·{" "}
                      {models.length > 0 ? `${models.length} model` : "Chưa có model"}
                    </div>
                  </div>
                </div>

                <div style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                  {!isDefault && enabled && (
                    <button
                      type="button"
                      className="btn btn--sm"
                      disabled={busyKey !== null}
                      onClick={() =>
                        void runUpdate(`default:${agent}`, { defaultAgent: agent })
                      }
                    >
                      Đặt mặc định
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={refreshingModels}
                    onClick={() => void onRefreshModels(agent)}
                  >
                    Làm mới
                  </button>
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={busyKey !== null || (enabled && isDefault)}
                    onClick={() =>
                      void runUpdate(`toggle:${agent}`, {
                        agentEnabled: { agentType: agent, enabled: !enabled },
                      })
                    }
                  >
                    {enabled ? "Bật" : "Tắt"}
                  </button>
                </div>
              </div>

              {status?.lastError && (
                <p className="inline-error" style={{ margin: 0 }}>
                  {status.lastError}
                </p>
              )}

              <label
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: "8px",
                  fontSize: "12px",
                }}
              >
                <span className="option-desc">Model mặc định</span>
                <select
                  className="field-input"
                  style={{ maxWidth: "220px" }}
                  disabled={busyKey !== null}
                  value={savedDefault}
                  onChange={(e) =>
                    void runUpdate(`model:${agent}`, {
                      defaultModel: {
                        agentType: agent,
                        modelId: e.target.value.trim() || null,
                      },
                    })
                  }
                >
                  <option value="">Tự động (mặc định của agent)</option>
                  {hasSavedMissing && (
                    <option value={savedDefault}>{savedDefault} (đã lưu)</option>
                  )}
                  {models.map((m) => (
                    <option key={m.id} value={m.id}>
                      {formatModelOptionLabel(m)}
                    </option>
                  ))}
                </select>
              </label>

              {agentSupportsQuota(agent) && (() => {
                const quota = quotas[agent];
                const barColor = (severity: "good" | "warning" | "critical") =>
                  severity === "critical"
                    ? "var(--danger, #e5534b)"
                    : severity === "warning"
                      ? "var(--accent, #d29922)"
                      : "var(--success, #3fb950)";
                return (
                  <div
                    style={{
                      padding: "8px 10px",
                      borderRadius: "8px",
                      border: "1px solid var(--border, rgba(128,128,128,0.2))",
                      background: "var(--surface-raised, rgba(128,128,128,0.06))",
                      display: "flex",
                      flexDirection: "column",
                      gap: "6px",
                      fontSize: "12px",
                    }}
                  >
                    {quota?.kind === "quota" && quota.groups && quota.groups.length > 0 ? (
                      quota.groups.map((group, gIdx) => (
                        <div key={group.name} style={{ display: "flex", flexDirection: "column", gap: "5px" }}>
                          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
                            <span style={{ fontWeight: 600 }}>{group.name}</span>
                            {gIdx === 0 && onRefreshQuotas && (
                              <button
                                type="button"
                                className="btn btn--sm"
                                disabled={!installed || refreshingQuotas}
                                onClick={() => void onRefreshQuotas(agent)}
                              >
                                Quota
                              </button>
                            )}
                          </div>
                          {group.buckets.map((bucket) => {
                            const pct = Math.round(clampQuotaFraction(bucket.remainingFraction) * 100);
                            const severity = getQuotaSeverity(bucket.remainingFraction);
                            const rel = formatResetTimeRelative(bucket.resetTime);
                            const meta = rel
                              ? rel === "refreshed"
                                ? "Refreshed"
                                : `Resets in ${rel}`
                              : bucket.description || "";
                            return (
                              <div key={bucket.id || bucket.name} style={{ display: "flex", flexDirection: "column", gap: "3px" }}>
                                <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
                                  <span className="option-desc">{formatBucketLabel(bucket)}</span>
                                  <span style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                                    <span style={{ fontWeight: 600, color: barColor(severity) }}>
                                      {formatQuotaPercent(bucket.remainingFraction)}
                                    </span>
                                    {meta && <span className="option-desc">{meta}</span>}
                                  </span>
                                </div>
                                <div
                                  style={{
                                    width: "100%",
                                    height: "6px",
                                    borderRadius: "999px",
                                    background: "rgba(128,128,128,0.18)",
                                    overflow: "hidden",
                                  }}
                                >
                                  <div
                                    style={{
                                      width: `${pct}%`,
                                      height: "100%",
                                      borderRadius: "999px",
                                      background: barColor(severity),
                                    }}
                                  />
                                </div>
                              </div>
                            );
                          })}
                        </div>
                      ))
                    ) : quota?.kind === "usage_stats" && quota.usageStats ? (
                      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
                        <span>
                          {quota.usageStats.periodDays || 30} days:{" "}
                          {[
                            `${quota.usageStats.sessions} ${quota.usageStats.sessions === 1 ? "session" : "sessions"}`,
                            ...(agent !== "cline"
                              ? [`${quota.usageStats.prompts} ${quota.usageStats.prompts === 1 ? "prompt" : "prompts"}`]
                              : []),
                            `${formatCompactTokens(
                              (quota.usageStats.inputTokens || 0) +
                                (quota.usageStats.outputTokens || 0) +
                                (quota.usageStats.reasoningTokens || 0)
                            )} tokens`,
                            ...(quota.usageStats.costUsd > 0
                              ? [`$${quota.usageStats.costUsd.toFixed(2)}`]
                              : []),
                          ].join(" · ")}
                        </span>
                        {onRefreshQuotas && (
                          <button
                            type="button"
                            className="btn btn--sm"
                            disabled={!installed || refreshingQuotas}
                            onClick={() => void onRefreshQuotas(agent)}
                          >
                            Quota
                          </button>
                        )}
                      </div>
                    ) : (
                      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
                        <span className="option-desc">
                          {quota?.summary ||
                            quota?.error ||
                            (installed ? "Chưa có dữ liệu quota" : "CLI chưa được cài đặt")}
                        </span>
                        {onRefreshQuotas && (
                          <button
                            type="button"
                            className="btn btn--sm"
                            disabled={!installed || refreshingQuotas}
                            onClick={() => void onRefreshQuotas(agent)}
                          >
                            Quota
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                );
              })()}
            </div>
          );
        })}
      </div>
    </div>
  );
}
