import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import {
  createAutomation,
  formatApiError,
  updateAutomation,
} from "../api";
import {
  AUTOMATION_WEEKDAY_OPTIONS,
  buildAutomationJobPayloadPreservingAdvanced,
  buildAutomationSchedule,
  computeNextAutomationPreview,
  formatAutomationDateTime,
  hasPreservedAutomationAdvancedFields,
  localDateTimeInputToMs,
  msToLocalDateTimeInput,
  parseAutomationDaysOfMonthInput,
} from "../lib/automations";
import { collectWorkflowProjectOptions } from "../lib/workflows";
import {
  countUnicodeChars,
  groupsForProjectName,
  MAX_AUTOMATION_INTERVAL_MINUTES,
  MAX_AUTOMATION_NAME_CHARS,
  normalizePathForCompare,
  normalizeProjectKey,
  sessionDisplayTitle,
  type AgentType,
  type AutomationAction,
  type AutomationActionKind,
  type AutomationJob,
  type AutomationScheduleKind,
  type AutomationSessionMode,
  type Project,
  type Session,
  type SessionGroup,
  type WorkflowTemplate,
} from "../types";

export interface AutomationJobSheetProps {
  open: boolean;
  job: AutomationJob | null;
  projects: Project[];
  sessions: Session[];
  groups: SessionGroup[];
  workflowTemplates: WorkflowTemplate[];
  onSaved: () => Promise<void> | void;
  onClose: () => void;
}

const SCHEDULE_KIND_OPTIONS: readonly {
  value: AutomationScheduleKind;
  label: string;
}[] = [
  { value: "once", label: "Một lần" },
  { value: "daily", label: "Hàng ngày" },
  { value: "weekly", label: "Hàng tuần" },
  { value: "monthly", label: "Hàng tháng" },
  { value: "interval", label: "Theo khoảng" },
] as const;

function guardImeEnterKeyDown(e: KeyboardEvent<HTMLInputElement>): void {
  if (e.key === "Enter" && (e.nativeEvent.isComposing || e.keyCode === 229)) {
    e.preventDefault();
  }
}

function baseNameOf(path: string): string {
  return path.split("/").filter(Boolean).pop() ?? path;
}

function defaultOnceInputValue(runAtMs?: number): string {
  if (typeof runAtMs === "number" && Number.isFinite(runAtMs) && runAtMs > 0) {
    const value = msToLocalDateTimeInput(runAtMs);
    if (value) return value;
  }
  const d = new Date(Date.now() + 60 * 60_000);
  d.setSeconds(0, 0);
  return msToLocalDateTimeInput(d.getTime());
}

export function AutomationJobSheet({
  open,
  job,
  projects,
  sessions,
  groups,
  workflowTemplates,
  onSaved,
  onClose,
}: AutomationJobSheetProps) {
  const isEditing = Boolean(job?.id);
  const wasOpenRef = useRef(false);
  const composingRef = useRef(false);

  const [name, setName] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [autoApprove, setAutoApprove] = useState(false);
  const [titleTimestamp, setTitleTimestamp] = useState(true);

  const [scheduleKind, setScheduleKind] =
    useState<AutomationScheduleKind>("daily");
  const [onceInput, setOnceInput] = useState("");
  const [timeOfDay, setTimeOfDay] = useState("08:00");
  const [weekdays, setWeekdays] = useState<number[]>([1, 2, 3, 4, 5]);
  const [daysOfMonthInput, setDaysOfMonthInput] = useState("1");
  const [intervalText, setIntervalText] = useState("60");

  const [actionKind, setActionKind] = useState<AutomationActionKind>("session");
  const [sessionMode, setSessionMode] =
    useState<AutomationSessionMode>("new");
  const [workspacePath, setWorkspacePath] = useState("");
  const [groupId, setGroupId] = useState("");
  const [sessionId, setSessionId] = useState("");
  const [prompt, setPrompt] = useState("");
  const [templateId, setTemplateId] = useState("");
  const [inputTitle, setInputTitle] = useState("");
  const [inputDescription, setInputDescription] = useState("");

  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const projectOptions = useMemo(
    () => collectWorkflowProjectOptions(projects, sessions),
    [projects, sessions]
  );

  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (!open || wasOpen) return;

    setError(null);
    setSubmitting(false);
    composingRef.current = false;

    if (job) {
      const sched = job.schedule ?? {};
      setName(job.name ?? "");
      setEnabled(Boolean(job.enabled));
      setAutoApprove(Boolean(job.autoApprove));
      setTitleTimestamp(job.titleTimestamp ?? true);
      setScheduleKind(sched.kind ?? "daily");
      setOnceInput(defaultOnceInputValue(sched.runAt));
      setTimeOfDay(
        String(sched.timeOfDay ?? sched.timesOfDay?.[0] ?? "08:00")
      );
      setWeekdays(
        sched.weekdays && sched.weekdays.length > 0
          ? [...sched.weekdays]
          : [1, 2, 3, 4, 5]
      );
      setDaysOfMonthInput(
        sched.daysOfMonth && sched.daysOfMonth.length > 0
          ? sched.daysOfMonth.join(", ")
          : "1"
      );
      setIntervalText(String(sched.intervalMinutes ?? 60));
      setActionKind(job.action?.kind ?? "session");
      setSessionMode(job.action?.sessionMode ?? "new");
      setWorkspacePath(job.action?.workspacePath ?? "");
      setGroupId(job.action?.groupId ?? "");
      setSessionId(job.action?.sessionId ?? "");
      setPrompt(job.action?.prompt ?? "");
      setTemplateId(job.action?.templateId ?? "");
      setInputTitle(job.action?.inputTitle ?? "");
      setInputDescription(job.action?.inputDescription ?? "");
    } else {
      setName("");
      setEnabled(true);
      setAutoApprove(false);
      setTitleTimestamp(true);
      setScheduleKind("daily");
      setOnceInput(defaultOnceInputValue());
      setTimeOfDay("08:00");
      setWeekdays([1, 2, 3, 4, 5]);
      setDaysOfMonthInput("1");
      setIntervalText("60");
      setActionKind("session");
      setSessionMode("new");
      setWorkspacePath(projectOptions[0]?.workspacePath ?? "");
      setGroupId("");
      setSessionId(sessions[0]?.id ?? "");
      setPrompt("");
      setTemplateId(workflowTemplates[0]?.id ?? "");
      setInputTitle("");
      setInputDescription("");
    }
  }, [open, job, projectOptions, sessions, workflowTemplates]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape" && !submitting) {
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, submitting, onClose]);

  const trimmedWorkspace = workspacePath.trim();
  const matchedProjectOption = projectOptions.find(
    (opt) =>
      normalizePathForCompare(opt.workspacePath) ===
      normalizePathForCompare(trimmedWorkspace)
  );
  const matchedProject = projects.find(
    (p) =>
      normalizePathForCompare(p.path) ===
      normalizePathForCompare(trimmedWorkspace)
  );
  const effectiveProjectName =
    matchedProjectOption?.projectName ||
    matchedProject?.name ||
    (trimmedWorkspace ? baseNameOf(trimmedWorkspace) : "");
  const effectiveNodeId = matchedProject?.nodeId ?? "";

  // Ensure the sheet always offers the job's saved workspace even when it is
  // not present in the merged project/session list (e.g. legacy hub.db jobs).
  const allProjectOptions = useMemo(() => {
    const list = [...projectOptions];
    const savedWs = job?.action?.workspacePath?.trim() ?? "";
    if (
      savedWs &&
      !list.some(
        (opt) =>
          normalizePathForCompare(opt.workspacePath) ===
          normalizePathForCompare(savedWs)
      )
    ) {
      list.push({
        projectName:
          job?.action?.projectName?.trim() || baseNameOf(savedWs),
        workspacePath: savedWs,
      });
    }
    return list;
  }, [projectOptions, job?.action?.workspacePath, job?.action?.projectName]);

  const projectGroups = useMemo(() => {
    if (!effectiveProjectName) return [];
    return groupsForProjectName(groups, projects, effectiveProjectName);
  }, [groups, projects, effectiveProjectName]);

  const effectiveGroupId = projectGroups.some((g) => g.id === groupId)
    ? groupId
    : "";
  const matchedGroup = projectGroups.find((g) => g.id === effectiveGroupId);

  const selectableSessions = useMemo(() => {
    const list = sessions
      .filter((s) => s.agentType === "antigravity" && !s.isMultiAgent)
      .slice()
      .sort((a, b) => b.updatedAt - a.updatedAt);
    const savedId = job?.action?.sessionId?.trim() ?? "";
    if (
      savedId &&
      job?.action?.sessionMode === "existing" &&
      !list.some((s) => s.id === savedId)
    ) {
      const stub: Session = {
        id: savedId,
        nodeId: job.action?.nodeId ?? "",
        agentType: "antigravity",
        workspacePath: job.action?.workspacePath ?? "",
        projectName: job.action?.projectName ?? "",
        title: savedId,
        status: "idle",
        summary: "",
        activity: "",
        parentSessionId: "",
        labelIds: [],
        groupId: "",
        pinnedAt: null,
        lifecycleState: "active",
        model: "",
        isMultiAgent: false,
        lastCompletedAt: null,
        updatedAt: 0,
      };
      list.unshift(stub);
    }
    return list;
  }, [sessions, job?.action]);

  const candidateSchedule = useMemo(() => {
    const built = buildAutomationSchedule({
      kind: scheduleKind,
      onceDateTimeInput: onceInput,
      timeOfDay,
      weekdays,
      daysOfMonth: parseAutomationDaysOfMonthInput(daysOfMonthInput),
      intervalMinutes: Number(intervalText),
    });
    return built.schedule ?? null;
  }, [
    scheduleKind,
    onceInput,
    timeOfDay,
    weekdays,
    daysOfMonthInput,
    intervalText,
  ]);

  const nextPreview = useMemo(
    () => computeNextAutomationPreview(candidateSchedule, new Date()),
    [candidateSchedule]
  );

  const nameCharCount = countUnicodeChars(name.trim());
  const nameTooLong = nameCharCount > MAX_AUTOMATION_NAME_CHARS;
  const hasAdvancedFields = hasPreservedAutomationAdvancedFields(job);
  const intervalMinutesNum = Number(intervalText);
  const intervalInvalid =
    scheduleKind === "interval" &&
    (!Number.isInteger(intervalMinutesNum) ||
      intervalMinutesNum < 1 ||
      intervalMinutesNum > MAX_AUTOMATION_INTERVAL_MINUTES);

  const toggleWeekday = (day: number) => {
    setWeekdays((prev) =>
      prev.includes(day) ? prev.filter((d) => d !== day) : [...prev, day]
    );
    setError(null);
  };

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (submitting) return;

    const built = buildAutomationSchedule({
      kind: scheduleKind,
      onceDateTimeInput: onceInput,
      timeOfDay,
      weekdays,
      daysOfMonth: parseAutomationDaysOfMonthInput(daysOfMonthInput),
      intervalMinutes: Number(intervalText),
    });
    if (built.error || !built.schedule) {
      setError(built.error ?? "Cấu hình lịch không hợp lệ.");
      return;
    }

    const savedAgentType: AgentType | null | undefined =
      job?.action?.agentType ?? undefined;
    let action: AutomationAction;
    const ws = trimmedWorkspace;
    const projName = effectiveProjectName;
    const nodeId = effectiveNodeId || undefined;

    if (actionKind === "session" && sessionMode === "existing") {
      const sid = sessionId.trim();
      if (!sid) {
        setError("Vui lòng chọn phiên đích cho lịch chạy.");
        return;
      }
      const matchedSession = sessions.find((s) => s.id === sid);
      action = {
        kind: "session",
        sessionMode: "existing",
        sessionId: sid,
        prompt: prompt.trim(),
        projectName:
          matchedSession?.projectName ||
          job?.action?.projectName ||
          undefined,
        nodeId: matchedSession?.nodeId || job?.action?.nodeId || nodeId,
        agentType:
          (matchedSession?.agentType as AgentType | undefined) ??
          savedAgentType,
      };
    } else if (actionKind === "session") {
      if (!ws) {
        setError("Vui lòng chọn dự án cho phiên mới.");
        return;
      }
      action = {
        kind: "session",
        sessionMode: "new",
        workspacePath: ws,
        projectName: projName || undefined,
        nodeId,
        agentType: savedAgentType,
        prompt: prompt.trim(),
        ...(effectiveGroupId
          ? {
              groupId: effectiveGroupId,
              groupName:
                matchedGroup?.name || job?.action?.groupName || undefined,
            }
          : {}),
      };
    } else {
      const tid = templateId.trim();
      if (!tid) {
        setError("Vui lòng chọn workflow template để chạy.");
        return;
      }
      if (!ws) {
        setError("Vui lòng chọn dự án cho workflow.");
        return;
      }
      const tpl = workflowTemplates.find((t) => t.id === tid);
      action = {
        kind: "workflow",
        templateId: tid,
        templateName: tpl?.name || job?.action?.templateName || undefined,
        workspacePath: ws,
        projectName: projName || undefined,
        nodeId,
        agentType: savedAgentType,
        inputTitle: inputTitle.trim() || undefined,
        inputDescription: inputDescription.trim() || undefined,
        ...(effectiveGroupId
          ? {
              groupId: effectiveGroupId,
              groupName:
                matchedGroup?.name || job?.action?.groupName || undefined,
            }
          : {}),
      };
    }

    const builtPayload = buildAutomationJobPayloadPreservingAdvanced({
      job,
      name,
      enabled,
      autoApprove,
      titleTimestamp,
      schedule: built.schedule,
      action,
    });
    if (builtPayload.error || (!builtPayload.input && !builtPayload.patch)) {
      setError(builtPayload.error ?? "Dữ liệu lịch không hợp lệ.");
      return;
    }

    setSubmitting(true);
    setError(null);
    try {
      if (job && builtPayload.patch) {
        await updateAutomation(job.id, builtPayload.patch);
      } else if (builtPayload.input) {
        await createAutomation(builtPayload.input);
      }
      await onSaved();
      onClose();
    } catch (err) {
      setError(
        formatApiError(
          err,
          isEditing
            ? "Không thể cập nhật lịch tự động."
            : "Không thể tạo lịch tự động."
        )
      );
    } finally {
      setSubmitting(false);
    }
  };

  const previewText = (() => {
    if (scheduleKind === "once") {
      const ms = localDateTimeInputToMs(onceInput);
      if (ms === null) return null;
      return formatAutomationDateTime(ms);
    }
    if (!nextPreview) return null;
    return formatAutomationDateTime(nextPreview.getTime());
  })();

  if (!open) return null;

  return (
    <div
      className="sheet-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose();
      }}
    >
      <div
        className="sheet sheet--tall"
        role="dialog"
        aria-modal="true"
        aria-label={
          isEditing ? "Sửa lịch tự động" : "Tạo lịch tự động"
        }
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">
            {isEditing ? "Sửa lịch tự động" : "Tạo lịch tự động"}
          </h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Đóng"
            disabled={submitting}
            onClick={onClose}
          >
            ×
          </button>
        </div>

        <form className="sheet-body" onSubmit={(e) => void handleSubmit(e)}>
          {error && (
            <div className="banner banner--error" style={{ margin: 0 }} role="alert">
              <span>{error}</span>
            </div>
          )}

          <div className="field-group">
            <div className="action-section-head">
              <label className="field-label" htmlFor="auto-job-name">
                Tên lịch *
              </label>
              <span
                className={`char-counter ${
                  nameTooLong ? "char-counter--error" : ""
                }`}
              >
                {nameCharCount}/{MAX_AUTOMATION_NAME_CHARS}
              </span>
            </div>
            <input
              id="auto-job-name"
              type="text"
              className="text-input"
              placeholder="Ví dụ: Kiểm tra PR mỗi sáng"
              value={name}
              disabled={submitting}
              onCompositionStart={() => {
                composingRef.current = true;
              }}
              onCompositionEnd={() => {
                composingRef.current = false;
              }}
              onBlur={() => {
                composingRef.current = false;
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  if (
                    e.nativeEvent.isComposing ||
                    e.keyCode === 229 ||
                    composingRef.current
                  ) {
                    e.preventDefault();
                  }
                }
              }}
              onChange={(e) => setName(e.target.value)}
            />
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Bật lịch</span>
              <span className="option-desc">
                Tắt lịch sẽ tạm dừng việc tự động chạy cho đến khi bật lại.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={enabled}
              aria-label="Bật lịch"
              className={`toggle-switch ${enabled ? "toggle-switch--on" : ""}`}
              disabled={submitting}
              onClick={() => setEnabled((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="field-group">
            <span className="field-label">Tần suất chạy</span>
            <div className="chip-row" role="group" aria-label="Loại lịch">
              {SCHEDULE_KIND_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  className={`chip ${
                    scheduleKind === opt.value ? "chip--active" : ""
                  }`}
                  disabled={submitting}
                  onClick={() => {
                    setScheduleKind(opt.value);
                    setError(null);
                  }}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>

          {scheduleKind === "once" && (
            <div className="field-group">
              <label className="field-label" htmlFor="auto-job-once">
                Ngày giờ chạy *
              </label>
              <input
                id="auto-job-once"
                type="datetime-local"
                className="text-input"
                value={onceInput}
                disabled={submitting}
                onChange={(e) => setOnceInput(e.target.value)}
              />
            </div>
          )}

          {(scheduleKind === "daily" ||
            scheduleKind === "weekly" ||
            scheduleKind === "monthly") && (
            <div className="field-group">
              <label className="field-label" htmlFor="auto-job-time">
                Giờ chạy (HH:MM) *
              </label>
              <input
                id="auto-job-time"
                type="time"
                className="text-input"
                value={timeOfDay}
                disabled={submitting}
                onChange={(e) => setTimeOfDay(e.target.value)}
              />
            </div>
          )}

          {scheduleKind === "weekly" && (
            <div className="field-group">
              <span className="field-label">Chạy vào các thứ *</span>
              <div className="chip-row" role="group" aria-label="Các thứ trong tuần">
                {AUTOMATION_WEEKDAY_OPTIONS.map((opt) => {
                  const picked = weekdays.includes(opt.value);
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      className={`chip ${picked ? "chip--active" : ""}`}
                      disabled={submitting}
                      aria-pressed={picked}
                      onClick={() => toggleWeekday(opt.value)}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {scheduleKind === "monthly" && (
            <div className="field-group">
              <label className="field-label" htmlFor="auto-job-days">
                Ngày trong tháng (cách nhau bởi dấu phẩy) *
              </label>
              <input
                id="auto-job-days"
                type="text"
                className="text-input mono"
                placeholder="Ví dụ: 1, 15"
                value={daysOfMonthInput}
                disabled={submitting}
                onKeyDown={guardImeEnterKeyDown}
                onChange={(e) => {
                  setDaysOfMonthInput(e.target.value);
                  setError(null);
                }}
              />
              <p className="setting-hint">
                Các tháng không có ngày đã chọn sẽ tự bỏ qua (VD: ngày 31).
              </p>
            </div>
          )}

          {scheduleKind === "interval" && (
            <div className="field-group">
              <label className="field-label" htmlFor="auto-job-interval">
                Chạy lại sau mỗi (phút) *
              </label>
              <input
                id="auto-job-interval"
                type="number"
                className="text-input"
                min={1}
                max={MAX_AUTOMATION_INTERVAL_MINUTES}
                step={1}
                value={intervalText}
                disabled={submitting}
                onKeyDown={guardImeEnterKeyDown}
                onChange={(e) => {
                  setIntervalText(e.target.value);
                  setError(null);
                }}
              />
              {intervalInvalid && (
                <p className="setting-hint">
                  Khoảng cách phải từ 1 đến{" "}
                  {MAX_AUTOMATION_INTERVAL_MINUTES.toLocaleString("vi-VN")}{" "}
                  phút.
                </p>
              )}
            </div>
          )}

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Lần chạy kế tiếp</span>
              <span className="option-desc">
                {previewText
                  ? scheduleKind === "once"
                    ? `Một lần · ${previewText}`
                    : previewText
                  : candidateSchedule
                    ? "Không tìm thấy mốc chạy phù hợp với cấu hình hiện tại."
                    : "Nhập đủ thông tin lịch để xem trước."}
              </span>
            </div>
          </div>

          {hasAdvancedFields && (
            <div className="banner banner--info" style={{ margin: 0 }}>
              <span>
                Lịch này có cấu hình nâng cao (nhiều khung giờ, ngày bỏ qua
                hoặc chuỗi follow-up). Các thiết lập đó sẽ được giữ nguyên khi
                lưu — chỉnh sửa chi tiết sẽ có ở phiên bản sau.
              </span>
            </div>
          )}

          <div className="field-group">
            <span className="field-label">Hành động khi đến giờ</span>
            <div className="chip-row" role="group" aria-label="Loại hành động">
              <button
                type="button"
                className={`chip ${
                  actionKind === "session" ? "chip--active" : ""
                }`}
                disabled={submitting}
                onClick={() => {
                  setActionKind("session");
                  setError(null);
                }}
              >
                Phiên làm việc
              </button>
              <button
                type="button"
                className={`chip ${
                  actionKind === "workflow" ? "chip--active" : ""
                }`}
                disabled={submitting}
                onClick={() => {
                  setActionKind("workflow");
                  setError(null);
                }}
              >
                Workflow
              </button>
            </div>
          </div>

          {actionKind === "session" && (
            <>
              <div className="field-group">
                <span className="field-label">Chế độ phiên</span>
                <div className="chip-row" role="group" aria-label="Chế độ phiên">
                  <button
                    type="button"
                    className={`chip ${
                      sessionMode === "new" ? "chip--active" : ""
                    }`}
                    disabled={submitting}
                    onClick={() => setSessionMode("new")}
                  >
                    Phiên mới
                  </button>
                  <button
                    type="button"
                    className={`chip ${
                      sessionMode === "existing" ? "chip--active" : ""
                    }`}
                    disabled={submitting}
                    onClick={() => setSessionMode("existing")}
                  >
                    Phiên có sẵn
                  </button>
                </div>
              </div>

              {sessionMode === "existing" ? (
                <div className="field-group">
                  <label className="field-label" htmlFor="auto-job-session">
                    Phiên đích *
                  </label>
                  <select
                    id="auto-job-session"
                    className="select-input"
                    value={sessionId}
                    disabled={submitting}
                    onChange={(e) => setSessionId(e.target.value)}
                  >
                    <option value="">-- Chọn phiên --</option>
                    {selectableSessions.map((s) => (
                      <option key={s.id} value={s.id}>
                        {sessionDisplayTitle(s)}
                        {s.projectName ? ` — ${s.projectName}` : ""}
                      </option>
                    ))}
                  </select>
                </div>
              ) : (
                <>
                  <div className="field-group">
                    <label className="field-label" htmlFor="auto-job-project">
                      Dự án *
                    </label>
                    <select
                      id="auto-job-project"
                      className="select-input"
                      value={trimmedWorkspace}
                      disabled={submitting}
                      onChange={(e) => {
                        setWorkspacePath(e.target.value);
                        setGroupId("");
                        setError(null);
                      }}
                    >
                      <option value="">-- Chọn dự án --</option>
                      {allProjectOptions.map((opt) => (
                        <option
                          key={opt.workspacePath}
                          value={opt.workspacePath}
                        >
                          {opt.projectName}
                        </option>
                      ))}
                    </select>
                  </div>

                  {projectGroups.length > 0 && (
                    <div className="field-group">
                      <label className="field-label" htmlFor="auto-job-group">
                        Nhóm (tùy chọn)
                      </label>
                      <select
                        id="auto-job-group"
                        className="select-input"
                        value={effectiveGroupId}
                        disabled={submitting}
                        onChange={(e) => setGroupId(e.target.value)}
                      >
                        <option value="">-- Không nhóm --</option>
                        {projectGroups.map((g) => (
                          <option key={g.id} value={g.id}>
                            {g.name}
                          </option>
                        ))}
                      </select>
                    </div>
                  )}
                </>
              )}

              <div className="field-group">
                <label className="field-label" htmlFor="auto-job-prompt">
                  Prompt gửi cho agent *
                </label>
                <textarea
                  id="auto-job-prompt"
                  className="text-area"
                  rows={4}
                  placeholder="Ví dụ: Kiểm tra các pull request đang mở và tóm tắt trạng thái build..."
                  value={prompt}
                  disabled={submitting}
                  onChange={(e) => setPrompt(e.target.value)}
                />
              </div>
            </>
          )}

          {actionKind === "workflow" && (
            <>
              <div className="field-group">
                <label className="field-label" htmlFor="auto-job-template">
                  Workflow template *
                </label>
                <select
                  id="auto-job-template"
                  className="select-input"
                  value={templateId}
                  disabled={submitting}
                  onChange={(e) => {
                    const nextId = e.target.value;
                    setTemplateId(nextId);
                    const tpl = workflowTemplates.find(
                      (t) => t.id === nextId
                    );
                    if (tpl?.defaultProjectName) {
                      const matched = allProjectOptions.find(
                        (opt) =>
                          normalizeProjectKey(opt.projectName) ===
                          normalizeProjectKey(tpl.defaultProjectName ?? "")
                      );
                      if (matched) {
                        setWorkspacePath(matched.workspacePath);
                        setGroupId("");
                      }
                    }
                    setError(null);
                  }}
                >
                  <option value="">-- Chọn template --</option>
                  {workflowTemplates.map((tpl) => (
                    <option key={tpl.id} value={tpl.id}>
                      {tpl.name}
                    </option>
                  ))}
                  {templateId &&
                    !workflowTemplates.some((t) => t.id === templateId) && (
                      <option value={templateId}>
                        {job?.action?.templateName || templateId} (Không rõ)
                      </option>
                    )}
                </select>
              </div>

              <div className="field-group">
                <label className="field-label" htmlFor="auto-job-wf-project">
                  Dự án *
                </label>
                <select
                  id="auto-job-wf-project"
                  className="select-input"
                  value={trimmedWorkspace}
                  disabled={submitting}
                  onChange={(e) => {
                    setWorkspacePath(e.target.value);
                    setGroupId("");
                    setError(null);
                  }}
                >
                  <option value="">-- Chọn dự án --</option>
                  {allProjectOptions.map((opt) => (
                    <option
                      key={opt.workspacePath}
                      value={opt.workspacePath}
                    >
                      {opt.projectName}
                    </option>
                  ))}
                </select>
              </div>

              {projectGroups.length > 0 && (
                <div className="field-group">
                  <label className="field-label" htmlFor="auto-job-wf-group">
                    Nhóm (tùy chọn)
                  </label>
                  <select
                    id="auto-job-wf-group"
                    className="select-input"
                    value={effectiveGroupId}
                    disabled={submitting}
                    onChange={(e) => setGroupId(e.target.value)}
                  >
                    <option value="">-- Không nhóm --</option>
                    {projectGroups.map((g) => (
                      <option key={g.id} value={g.id}>
                        {g.name}
                      </option>
                    ))}
                  </select>
                </div>
              )}

              <div className="field-group">
                <label className="field-label" htmlFor="auto-job-input-title">
                  Tiêu đề đầu vào (tùy chọn)
                </label>
                <input
                  id="auto-job-input-title"
                  type="text"
                  className="text-input"
                  placeholder="Tiêu đề hiển thị trên workflow run"
                  value={inputTitle}
                  disabled={submitting}
                  onKeyDown={guardImeEnterKeyDown}
                  onChange={(e) => setInputTitle(e.target.value)}
                />
              </div>

              <div className="field-group">
                <label
                  className="field-label"
                  htmlFor="auto-job-input-desc"
                >
                  Mô tả đầu vào (tùy chọn)
                </label>
                <textarea
                  id="auto-job-input-desc"
                  className="text-area"
                  rows={3}
                  placeholder="Ngữ cảnh bổ sung cho lần chạy workflow..."
                  value={inputDescription}
                  disabled={submitting}
                  onChange={(e) => setInputDescription(e.target.value)}
                />
              </div>
            </>
          )}

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Tự duyệt (Auto-Approve)</span>
              <span className="option-desc">
                Tự động duyệt các yêu cầu quyền của agent trong lượt chạy do
                lịch này khởi tạo.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={autoApprove}
              aria-label="Tự duyệt"
              className={`toggle-switch ${
                autoApprove ? "toggle-switch--on" : ""
              }`}
              disabled={submitting}
              onClick={() => setAutoApprove((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">
                Gắn thời gian vào tiêu đề
              </span>
              <span className="option-desc">
                Thêm hậu tố thời gian chạy (MM/DD HH:MM) vào tiêu đề phiên
                hoặc workflow run mới.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={titleTimestamp}
              aria-label="Gắn thời gian vào tiêu đề"
              className={`toggle-switch ${
                titleTimestamp ? "toggle-switch--on" : ""
              }`}
              disabled={submitting}
              onClick={() => setTitleTimestamp((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="action-btn-row">
            <button
              type="button"
              className="btn"
              disabled={submitting}
              onClick={onClose}
            >
              Hủy
            </button>
            <button
              type="submit"
              className="btn btn--primary"
              disabled={submitting || nameTooLong}
            >
              {submitting
                ? "Đang lưu..."
                : isEditing
                  ? "Lưu thay đổi"
                  : "Tạo lịch"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
