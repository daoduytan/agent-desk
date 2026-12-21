import { useState } from "react";
import { formatApiError, updateCodingAgentSettings } from "../api";
import {
  effectiveDefaultAgent,
  formatModelOptionLabel,
  isAgentEnabled,
  modelsForAgent,
  SUPPORTED_AGENT_OPTIONS,
} from "../lib/agents";
import type {
  AgentDiscoveryStatus,
  AgentModelCatalog,
  CodingAgentSettings,
} from "../types";
import { CodingAgentIcon } from "./CodingAgentIcon";

interface CodingAgentsSettingsSectionProps {
  modelsCatalog: AgentModelCatalog;
  settings: CodingAgentSettings;
  statuses: AgentDiscoveryStatus[];
  refreshingModels: boolean;
  onRefreshModels: (agentType?: string) => Promise<void> | void;
  onSettingsUpdated: (
    next: CodingAgentSettings,
    statuses?: AgentDiscoveryStatus[]
  ) => void;
}

export function CodingAgentsSettingsSection({
  modelsCatalog,
  settings,
  statuses,
  refreshingModels,
  onRefreshModels,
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
        <button
          type="button"
          className="btn btn--sm"
          disabled={refreshingModels}
          onClick={() => void onRefreshModels()}
        >
          {refreshingModels ? "Đang quét..." : "Làm mới tất cả"}
        </button>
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
            </div>
          );
        })}
      </div>
    </div>
  );
}
