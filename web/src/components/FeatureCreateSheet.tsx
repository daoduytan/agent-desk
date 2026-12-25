import { useEffect, useMemo, useRef, useState } from "react";
import {
  createFeature,
  formatApiError,
  listWorkflowTemplates,
} from "../api";
import {
  SUPPORTED_AGENT_OPTIONS,
  defaultModelIdForAgent,
  effectiveDefaultAgent,
  formatModelOptionLabel,
  isAgentEnabled,
  modelsForAgent,
  type SelectableAgentType,
} from "../lib/agents";
import {
  AUTONOMY_LEVEL_OPTIONS,
  MAX_FEATURE_TITLE_CHARS,
  autonomyLevelDescription,
  isDefaultExecutionPolicy,
  normalizeExecutionPolicy,
  updateFeaturePolicy,
  validateNewFeatureDraft,
  type AutonomyLevel,
  type WorkflowTemplateWithPolicy,
} from "../lib/features";
import {
  countUnicodeChars,
  normalizePathForCompare,
  type AgentModelCatalog,
  type AgentModelInfo,
  type CodingAgentSettings,
  type FeatureAdvanceMode,
  type FeatureView,
  type Project,
} from "../types";

export interface FeatureCreateSheetProps {
  open: boolean;
  projects: Project[];
  defaultWorkspacePath?: string;
  availableModels?: AgentModelInfo[];
  defaultModelId?: string | null;
  modelsCatalog?: AgentModelCatalog | null;
  codingAgentSettings?: CodingAgentSettings | null;
  workflowTemplates?: WorkflowTemplateWithPolicy[];
  onClose: () => void;
  onCreated: (feature: FeatureView) => void;
  onWarning?: (message: string) => void;
}

export function FeatureCreateSheet({
  open,
  projects,
  defaultWorkspacePath,
  availableModels = [],
  defaultModelId = null,
  modelsCatalog = null,
  codingAgentSettings = null,
  workflowTemplates,
  onClose,
  onCreated,
  onWarning,
}: FeatureCreateSheetProps) {
  const [workspacePath, setWorkspacePath] = useState("");
  const [title, setTitle] = useState("");
  const [requirement, setRequirement] = useState("");
  const [agentType, setAgentType] = useState<SelectableAgentType>("antigravity");
  const [model, setModel] = useState("");
  const [advanceMode, setAdvanceMode] = useState<FeatureAdvanceMode>("confirm");
  const [autoApprove, setAutoApprove] = useState(false);
  const [autonomyLevel, setAutonomyLevel] = useState<AutonomyLevel>("bounded");
  const [templateId, setTemplateId] = useState("");
  const [loadedTemplates, setLoadedTemplates] = useState<
    WorkflowTemplateWithPolicy[]
  >([]);
  const [submitMode, setSubmitMode] = useState<"plan" | "draft" | null>(null);
  const [error, setError] = useState<string | null>(null);

  const wasOpenRef = useRef(false);
  const busy = submitMode !== null;

  const effectiveTemplates = workflowTemplates ?? loadedTemplates;

  const enabledAgents = useMemo(
    () =>
      SUPPORTED_AGENT_OPTIONS.filter((opt) =>
        isAgentEnabled(codingAgentSettings, opt.value)
      ),
    [codingAgentSettings]
  );

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (!open || wasOpen) return;

    const preferredNorm = normalizePathForCompare(defaultWorkspacePath ?? "");
    const matchedProject = preferredNorm
      ? projects.find(
          (proj) => normalizePathForCompare(proj.path) === preferredNorm
        )
      : undefined;
    const initialProject = matchedProject ?? projects[0];

    setWorkspacePath(initialProject?.path ?? "");
    setTitle("");
    setRequirement("");
    setAgentType(effectiveDefaultAgent(codingAgentSettings));
    setModel("");
    setAdvanceMode("confirm");
    setAutoApprove(false);
    setAutonomyLevel("bounded");
    setTemplateId("");
    setSubmitMode(null);
    setError(null);
  }, [open, projects, defaultWorkspacePath, codingAgentSettings]);

  useEffect(() => {
    if (!open || workflowTemplates !== undefined) return;
    let cancelled = false;
    void listWorkflowTemplates()
      .then((res) => {
        if (!cancelled) {
          setLoadedTemplates(
            (res.templates ?? []) as WorkflowTemplateWithPolicy[]
          );
        }
      })
      .catch(() => {
        if (!cancelled) {
          setLoadedTemplates([]);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [open, workflowTemplates]);

  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) {
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, busy, onClose]);

  const selectedProject = useMemo(() => {
    const target = normalizePathForCompare(workspacePath);
    if (!target) return null;
    return (
      projects.find((proj) => normalizePathForCompare(proj.path) === target) ??
      null
    );
  }, [projects, workspacePath]);

  const agentModels = useMemo(
    () => modelsForAgent(modelsCatalog, agentType, availableModels),
    [modelsCatalog, agentType, availableModels]
  );

  const resolvedDefaultModelId = useMemo(
    () =>
      defaultModelIdForAgent(
        modelsCatalog,
        agentType,
        defaultModelId,
        codingAgentSettings
      ),
    [modelsCatalog, agentType, defaultModelId, codingAgentSettings]
  );

  const selectedTemplate = useMemo(
    () => effectiveTemplates.find((tpl) => tpl.id === templateId) ?? null,
    [effectiveTemplates, templateId]
  );

  if (!open) return null;

  const titleCharCount = countUnicodeChars(title.trim());
  const titleTooLong = titleCharCount > MAX_FEATURE_TITLE_CHARS;

  const handleSubmit = async (autoPlan: boolean) => {
    if (busy) return;

    const resolvedProjectName = selectedProject?.name?.trim() || undefined;
    const validationErr = validateNewFeatureDraft({
      workspacePath,
      projectName: resolvedProjectName,
      title,
      requirement,
      defaultModel: model,
    });
    if (validationErr) {
      setError(validationErr);
      return;
    }

    setSubmitMode(autoPlan ? "plan" : "draft");
    setError(null);
    try {
      const trimmedTitle = title.trim();
      const trimmedModel = model.trim();
      const created = await createFeature({
        workspacePath: workspacePath.trim(),
        projectName: resolvedProjectName,
        title: trimmedTitle || undefined,
        requirement: requirement.trim(),
        defaultAgent: agentType,
        defaultModel: trimmedModel || undefined,
        advanceMode,
        autoApprove,
        autoPlan,
      });
      const desiredPolicy = normalizeExecutionPolicy({
        ...(selectedTemplate?.executionPolicy ?? {}),
        autonomyLevel,
      });
      let finalFeature: FeatureView = created;
      if (!isDefaultExecutionPolicy(desiredPolicy)) {
        try {
          finalFeature = await updateFeaturePolicy(created.id, desiredPolicy);
        } catch (policyErr) {
          onWarning?.(
            `Feature đã được tạo nhưng chưa lưu được policy: ${formatApiError(policyErr, "Lỗi cập nhật policy.")}`
          );
        }
      }
      onCreated(finalFeature);
      onClose();
    } catch (err) {
      setError(formatApiError(err, "Không thể tạo Feature mới."));
    } finally {
      setSubmitMode(null);
    }
  };

  return (
    <div
      className="sheet-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !busy) {
          onClose();
        }
      }}
    >
      <div
        className="sheet sheet--tall"
        role="dialog"
        aria-modal="true"
        aria-label="Tạo Feature mới"
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">Tạo Feature mới</h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Đóng"
            disabled={busy}
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <form
          className="sheet-body"
          onSubmit={(e) => {
            e.preventDefault();
            void handleSubmit(true);
          }}
        >
          {error && (
            <div
              className="banner banner--error"
              style={{ margin: 0 }}
              role="alert"
            >
              <span>{error}</span>
            </div>
          )}

          <div className="field-group">
            <label className="field-label" htmlFor="feat-create-project">
              Dự án *
            </label>
            {projects.length === 0 ? (
              <p className="feat-muted-hint">
                Chưa có dự án nào được đăng ký. Vui lòng thêm dự án trước khi
                tạo Feature.
              </p>
            ) : (
              <select
                id="feat-create-project"
                className="select-input"
                value={workspacePath}
                disabled={busy}
                onChange={(e) => {
                  setWorkspacePath(e.target.value);
                  setError(null);
                }}
              >
                {projects.map((proj) => (
                  <option key={proj.id || proj.path} value={proj.path}>
                    {proj.name || proj.path}
                  </option>
                ))}
              </select>
            )}
          </div>

          <div className="field-group">
            <div className="feat-field-head">
              <label className="field-label" htmlFor="feat-create-title">
                Tiêu đề (tùy chọn)
              </label>
              <span
                className={`feat-char-counter ${
                  titleTooLong ? "feat-char-counter--error" : ""
                }`}
              >
                {titleCharCount}/{MAX_FEATURE_TITLE_CHARS}
              </span>
            </div>
            <input
              id="feat-create-title"
              type="text"
              className="text-input"
              placeholder="Để trống sẽ tự đặt từ yêu cầu..."
              value={title}
              disabled={busy}
              onChange={(e) => {
                setTitle(e.target.value);
                setError(null);
              }}
            />
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="feat-create-req">
              Yêu cầu Feature *
            </label>
            <textarea
              id="feat-create-req"
              className="text-area feat-req-textarea"
              rows={4}
              placeholder="Mô tả mục tiêu, phạm vi thay đổi, ràng buộc kỹ thuật hoặc tiêu chí nghiệm thu..."
              value={requirement}
              disabled={busy}
              onChange={(e) => {
                setRequirement(e.target.value);
                setError(null);
              }}
            />
          </div>

          <div className="feat-form-grid">
            <div className="field-group">
              <label className="field-label" htmlFor="feat-create-agent">
                Agent mặc định
              </label>
              <select
                id="feat-create-agent"
                className="select-input"
                value={agentType}
                disabled={busy || enabledAgents.length === 0}
                onChange={(e) => {
                  setAgentType(e.target.value as SelectableAgentType);
                  setModel("");
                }}
              >
                {enabledAgents.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="feat-create-model">
                Model (tùy chọn)
              </label>
              <select
                id="feat-create-model"
                className="select-input"
                value={model}
                disabled={busy}
                onChange={(e) => setModel(e.target.value)}
              >
                <option value="">
                  {resolvedDefaultModelId
                    ? `Mặc định (${resolvedDefaultModelId})`
                    : "Mặc định (theo hệ thống)"}
                </option>
                {agentModels.map((m) => (
                  <option key={m.id} value={m.id}>
                    {formatModelOptionLabel(m)}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="field-group">
            <span className="field-label">Mức độ tự chủ (Autonomy)</span>
            <div
              className="feat-segmented"
              style={{ gridTemplateColumns: "repeat(3, minmax(0, 1fr))" }}
              role="radiogroup"
              aria-label="Mức độ tự chủ"
            >
              {AUTONOMY_LEVEL_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  role="radio"
                  aria-checked={autonomyLevel === opt.value}
                  className={`feat-segmented-btn ${
                    autonomyLevel === opt.value
                      ? "feat-segmented-btn--active"
                      : ""
                  }`}
                  disabled={busy}
                  onClick={() => setAutonomyLevel(opt.value)}
                >
                  {opt.shortLabel}
                </button>
              ))}
            </div>
            <p className="feat-muted-hint" style={{ fontSize: 12 }}>
              {autonomyLevelDescription(autonomyLevel)}
            </p>
          </div>

          {effectiveTemplates.length > 0 && (
            <div className="field-group">
              <label className="field-label" htmlFor="feat-create-template">
                Template workflow (tùy chọn)
              </label>
              <select
                id="feat-create-template"
                className="select-input"
                value={templateId}
                disabled={busy}
                onChange={(e) => {
                  const nextId = e.target.value;
                  setTemplateId(nextId);
                  const tpl = effectiveTemplates.find(
                    (item) => item.id === nextId
                  );
                  if (!tpl) return;
                  if (tpl.executionPolicy?.autonomyLevel) {
                    setAutonomyLevel(tpl.executionPolicy.autonomyLevel);
                  }
                  if (
                    tpl.defaultAgent &&
                    enabledAgents.some((opt) => opt.value === tpl.defaultAgent)
                  ) {
                    setAgentType(tpl.defaultAgent as SelectableAgentType);
                    setModel("");
                  }
                  setAutoApprove(Boolean(tpl.autoApprove));
                }}
              >
                <option value="">Không dùng template (AI tự lập kế hoạch)</option>
                {effectiveTemplates.map((tpl) => (
                  <option key={tpl.id} value={tpl.id}>
                    {tpl.name} ({tpl.steps.length} bước)
                  </option>
                ))}
              </select>
              {selectedTemplate && (
                <p className="feat-muted-hint" style={{ fontSize: 12 }}>
                  Áp dụng thiết lập từ template &ldquo;{selectedTemplate.name}&rdquo;
                  ({selectedTemplate.steps.length} bước).
                </p>
              )}
            </div>
          )}

          <div className="field-group">
            <span className="field-label">Chế độ chuyển task</span>
            <div
              className="feat-segmented"
              role="radiogroup"
              aria-label="Chế độ chuyển task"
            >
              <button
                type="button"
                role="radio"
                aria-checked={advanceMode === "auto"}
                className={`feat-segmented-btn ${
                  advanceMode === "auto" ? "feat-segmented-btn--active" : ""
                }`}
                disabled={busy}
                onClick={() => setAdvanceMode("auto")}
              >
                Tự động
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={advanceMode === "confirm"}
                className={`feat-segmented-btn ${
                  advanceMode === "confirm" ? "feat-segmented-btn--active" : ""
                }`}
                disabled={busy}
                onClick={() => setAdvanceMode("confirm")}
              >
                Xác nhận từng task
              </button>
            </div>
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Tự duyệt (Auto-Approve)</span>
              <span className="option-desc">
                Tự động duyệt quyền khi agent thực thi các task của Feature này.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={autoApprove}
              aria-label="Tự duyệt cho Feature"
              className={`toggle-switch ${
                autoApprove ? "toggle-switch--on" : ""
              }`}
              disabled={busy}
              onClick={() => setAutoApprove((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="feat-create-actions">
            <button
              type="button"
              className="btn"
              disabled={busy || projects.length === 0 || titleTooLong}
              onClick={() => void handleSubmit(false)}
            >
              {submitMode === "draft" ? "Đang tạo nháp..." : "Tạo nháp"}
            </button>
            <button
              type="submit"
              className="btn btn--primary"
              disabled={busy || projects.length === 0 || titleTooLong}
            >
              {submitMode === "plan"
                ? "Đang phân tích..."
                : "Tạo & Phân tích AI"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
