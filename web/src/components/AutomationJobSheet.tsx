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
  buildAutomationJobPayload,
  buildAutomationSchedule,
  computeNextAutomationPreview,
  expandSkipDateRange,
  formatAutomationDateTime,
  formatFollowUpChainPreview,
  msToLocalDateTimeInput,
  parseAutomationDaysOfMonthInput,
} from "../lib/automations";
import {
  collectWorkflowProjectOptions,
  validateWorkflowSteps,
  type WorkflowTargetSession,
} from "../lib/workflows";
import { WorkflowStepEditor } from "./WorkflowTemplateSheet";
import {
  countUnicodeChars,
  groupsForProjectName,
  MAX_AUTOMATION_FOLLOW_UP_STEPS,
  MAX_AUTOMATION_FOLLOW_UP_TEMPLATES,
  MAX_AUTOMATION_INTERVAL_MINUTES,
  MAX_AUTOMATION_NAME_CHARS,
  MAX_AUTOMATION_RUN_ATS,
  MAX_AUTOMATION_SKIP_DATES,
  MAX_AUTOMATION_TIMES_OF_DAY,
  normalizePathForCompare,
  normalizeProjectKey,
  sessionDisplayTitle,
  type AgentModelInfo,
  type AgentType,
  type AutomationAction,
  type AutomationActionKind,
  type AutomationJob,
  type AutomationScheduleKind,
  type AutomationSessionMode,
  type Project,
  type Session,
  type SessionGroup,
  type WorkflowStepSpec,
  type WorkflowTemplate,
} from "../types";

export interface AutomationJobSheetProps {
  open: boolean;
  job: AutomationJob | null;
  initialTemplate?: WorkflowTemplate | null;
  projects: Project[];
  sessions: Session[];
  groups: SessionGroup[];
  workflowTemplates: WorkflowTemplate[];
  availableModels?: AgentModelInfo[];
  defaultModelId?: string | null;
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
  initialTemplate = null,
  projects,
  sessions,
  groups,
  workflowTemplates,
  availableModels = [],
  defaultModelId = null,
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
  const [onceInputs, setOnceInputs] = useState<string[]>([""]);
  const [timesOfDay, setTimesOfDay] = useState<string[]>(["08:00"]);
  const [weekdays, setWeekdays] = useState<number[]>([1, 2, 3, 4, 5]);
  const [daysOfMonthInput, setDaysOfMonthInput] = useState("1");
  const [intervalText, setIntervalText] = useState("60");
  const [skipWeekdays, setSkipWeekdays] = useState<number[]>([]);
  const [skipDates, setSkipDates] = useState<string[]>([]);
  const [skipDateMode, setSkipDateMode] = useState<"single" | "range">("single");
  const [skipDateFrom, setSkipDateFrom] = useState("");
  const [skipDateTo, setSkipDateTo] = useState("");
  const [skipDateError, setSkipDateError] = useState<string | null>(null);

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

  const [followUpTemplateIds, setFollowUpTemplateIds] = useState<string[]>([]);
  const [followUpTemplateNames, setFollowUpTemplateNames] = useState<string[]>([]);
  const [followUpSteps, setFollowUpSteps] = useState<WorkflowStepSpec[]>([]);
  const [activeFollowUpStepIdx, setActiveFollowUpStepIdx] = useState(0);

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
    setSkipDateError(null);
    setSkipDateFrom("");
    setSkipDateTo("");
    setSkipDateMode("single");
    setSubmitting(false);
    composingRef.current = false;

    if (job) {
      const sched = job.schedule ?? {};
      setName(job.name ?? "");
      setEnabled(Boolean(job.enabled));
      setAutoApprove(Boolean(job.autoApprove));
      setTitleTimestamp(job.titleTimestamp ?? true);
      setScheduleKind(sched.kind ?? "daily");
      const rawRunAts =
        Array.isArray(sched.runAts) && sched.runAts.length > 0
          ? sched.runAts
          : sched.runAt
            ? [sched.runAt]
            : [];
      setOnceInputs(
        rawRunAts.length > 0
          ? rawRunAts.map((ms) => defaultOnceInputValue(ms))
          : [defaultOnceInputValue()]
      );
      const rawTimes =
        Array.isArray(sched.timesOfDay) && sched.timesOfDay.length > 0
          ? sched.timesOfDay.map((t) => String(t ?? "").trim()).filter(Boolean)
          : sched.timeOfDay
            ? [String(sched.timeOfDay).trim()]
            : [];
      setTimesOfDay(rawTimes.length > 0 ? rawTimes : ["08:00"]);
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
      setSkipWeekdays(
        Array.isArray(sched.skipWeekdays) ? [...sched.skipWeekdays] : []
      );
      setSkipDates(Array.isArray(sched.skipDates) ? [...sched.skipDates] : []);
      setActionKind(job.action?.kind ?? "session");
      setSessionMode(job.action?.sessionMode ?? "new");
      setWorkspacePath(job.action?.workspacePath ?? "");
      setGroupId(job.action?.groupId ?? "");
      setSessionId(job.action?.sessionId ?? "");
      setPrompt(job.action?.prompt ?? "");
      setTemplateId(job.action?.templateId ?? "");
      setInputTitle(job.action?.inputTitle ?? "");
      setInputDescription(job.action?.inputDescription ?? "");
      const fuIds = (job.action?.followUpTemplateIds ?? [])
        .map((id) => String(id ?? "").trim())
        .filter(Boolean);
      setFollowUpTemplateIds(fuIds);
      setFollowUpTemplateNames(
        fuIds.map((_, idx) =>
          String(job.action?.followUpTemplateNames?.[idx] ?? "").trim()
        )
      );
      setFollowUpSteps(
        (job.action?.followUpSteps ?? [])
          .filter(
            (s) => s.kind === "agent_prompt" || s.kind === "checkpoint"
          )
          .map((s) => ({ ...s }))
      );
      setActiveFollowUpStepIdx(0);
    } else if (initialTemplate) {
      const targetProj = initialTemplate.defaultProjectName?.trim().toLowerCase();
      const matchedWs = targetProj
        ? projectOptions.find(
            (o) => o.projectName.trim().toLowerCase() === targetProj
          )?.workspacePath
        : undefined;
      setName(initialTemplate.name ?? "");
      setEnabled(true);
      setAutoApprove(Boolean(initialTemplate.autoApprove));
      setTitleTimestamp(true);
      setScheduleKind("daily");
      setOnceInputs([defaultOnceInputValue()]);
      setTimesOfDay(["09:00"]);
      setWeekdays([1, 2, 3, 4, 5]);
      setDaysOfMonthInput("1");
      setIntervalText("60");
      setSkipWeekdays([]);
      setSkipDates([]);
      setActionKind("workflow");
      setSessionMode("new");
      setWorkspacePath(matchedWs ?? projectOptions[0]?.workspacePath ?? "");
      setGroupId("");
      setSessionId(sessions[0]?.id ?? "");
      setPrompt("");
      setTemplateId(initialTemplate.id ?? "");
      setInputTitle("");
      setInputDescription("");
      setFollowUpTemplateIds([]);
      setFollowUpTemplateNames([]);
      setFollowUpSteps([]);
      setActiveFollowUpStepIdx(0);
    } else {
      setName("");
      setEnabled(true);
      setAutoApprove(false);
      setTitleTimestamp(true);
      setScheduleKind("daily");
      setOnceInputs([defaultOnceInputValue()]);
      setTimesOfDay(["08:00"]);
      setWeekdays([1, 2, 3, 4, 5]);
      setDaysOfMonthInput("1");
      setIntervalText("60");
      setSkipWeekdays([]);
      setSkipDates([]);
      setActionKind("session");
      setSessionMode("new");
      setWorkspacePath(projectOptions[0]?.workspacePath ?? "");
      setGroupId("");
      setSessionId(sessions[0]?.id ?? "");
      setPrompt("");
      setTemplateId(workflowTemplates[0]?.id ?? "");
      setInputTitle("");
      setInputDescription("");
      setFollowUpTemplateIds([]);
      setFollowUpTemplateNames([]);
      setFollowUpSteps([]);
      setActiveFollowUpStepIdx(0);
    }
  }, [open, job, initialTemplate, projectOptions, sessions, workflowTemplates]);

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

  const followUpTargetSessions = useMemo<WorkflowTargetSession[]>(
    () =>
      selectableSessions.map((s) => ({
        session: s,
        inWorkflow: false,
        externalRunning: false,
        localRunning: false,
        statusHint: s.projectName || "",
        disabledReason: null,
      })),
    [selectableSessions]
  );

  const candidateSchedule = useMemo(() => {
    const built = buildAutomationSchedule({
      kind: scheduleKind,
      onceDateTimeInputs: onceInputs,
      timesOfDay,
      weekdays,
      daysOfMonth: parseAutomationDaysOfMonthInput(daysOfMonthInput),
      intervalMinutes: Number(intervalText),
      skipWeekdays,
      skipDates,
    });
    return built.schedule ?? null;
  }, [
    scheduleKind,
    onceInputs,
    timesOfDay,
    weekdays,
    daysOfMonthInput,
    intervalText,
    skipWeekdays,
    skipDates,
  ]);

  const nextPreview = useMemo(
    () => computeNextAutomationPreview(candidateSchedule, new Date()),
    [candidateSchedule]
  );

  const nameCharCount = countUnicodeChars(name.trim());
  const nameTooLong = nameCharCount > MAX_AUTOMATION_NAME_CHARS;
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

  const toggleSkipWeekday = (day: number) => {
    setSkipWeekdays((prev) =>
      prev.includes(day) ? prev.filter((d) => d !== day) : [...prev, day]
    );
    setError(null);
  };

  const handleAddSkipDates = () => {
    const expanded =
      skipDateMode === "single"
        ? expandSkipDateRange(skipDateFrom)
        : expandSkipDateRange(skipDateFrom, skipDateTo);
    if (expanded.error || !expanded.dates) {
      setSkipDateError(expanded.error ?? "Ngày không hợp lệ.");
      return;
    }
    const merged = Array.from(new Set([...skipDates, ...expanded.dates])).sort();
    if (merged.length > MAX_AUTOMATION_SKIP_DATES) {
      setSkipDateError(
        `Tổng số ngày loại trừ tối đa ${MAX_AUTOMATION_SKIP_DATES} ngày.`
      );
      return;
    }
    setSkipDates(merged);
    setSkipDateFrom("");
    setSkipDateTo("");
    setSkipDateError(null);
    setError(null);
  };

  const resolveFollowUpTemplateLabel = (idx: number): string => {
    const id = followUpTemplateIds[idx] ?? "";
    const live = workflowTemplates.find((t) => t.id === id);
    if (live?.name?.trim()) return live.name.trim();
    if (followUpTemplateNames[idx]?.trim()) return followUpTemplateNames[idx].trim();
    return id;
  };

  const handleAddFollowUpTemplate = (tid: string) => {
    const clean = tid.trim();
    if (!clean || followUpTemplateIds.includes(clean)) return;
    if (followUpTemplateIds.length >= MAX_AUTOMATION_FOLLOW_UP_TEMPLATES) return;
    const live = workflowTemplates.find((t) => t.id === clean);
    setFollowUpTemplateIds((prev) => [...prev, clean]);
    setFollowUpTemplateNames((prev) => [...prev, live?.name?.trim() ?? ""]);
  };

  const handleRemoveFollowUpTemplate = (idx: number) => {
    setFollowUpTemplateIds((prev) => prev.filter((_, i) => i !== idx));
    setFollowUpTemplateNames((prev) => prev.filter((_, i) => i !== idx));
  };

  const handleMoveFollowUpTemplate = (idx: number, up: boolean) => {
    const target = up ? idx - 1 : idx + 1;
    if (target < 0 || target >= followUpTemplateIds.length) return;
    setFollowUpTemplateIds((prev) => {
      const next = [...prev];
      [next[idx], next[target]] = [next[target], next[idx]];
      return next;
    });
    setFollowUpTemplateNames((prev) => {
      const next = [...prev];
      [next[idx], next[target]] = [next[target], next[idx]];
      return next;
    });
  };

  const primaryChainLabel =
    actionKind === "workflow"
      ? workflowTemplates.find((t) => t.id === templateId)?.name ||
        job?.action?.templateName ||
        "Workflow"
      : sessionMode === "existing"
        ? "Phiên có sẵn"
        : "Phiên mới";
  const chainPreview = formatFollowUpChainPreview(
    primaryChainLabel,
    followUpTemplateIds,
    followUpTemplateNames,
    workflowTemplates,
    followUpSteps.length
  );

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (submitting) return;

    const built = buildAutomationSchedule({
      kind: scheduleKind,
      onceDateTimeInputs: onceInputs,
      timesOfDay,
      weekdays,
      daysOfMonth: parseAutomationDaysOfMonthInput(daysOfMonthInput),
      intervalMinutes: Number(intervalText),
      skipWeekdays,
      skipDates,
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

    if (followUpSteps.length > 0) {
      const stepErr = validateWorkflowSteps(followUpSteps, false, true);
      if (stepErr) {
        setError(stepErr);
        return;
      }
    }
    action.followUpTemplateIds = [...followUpTemplateIds];
    action.followUpTemplateNames = followUpTemplateIds.map((_, idx) =>
      resolveFollowUpTemplateLabel(idx)
    );
    action.followUpSteps = followUpSteps.map((s) => ({ ...s }));

    const builtPayload = buildAutomationJobPayload({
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

  const previewText = nextPreview
    ? formatAutomationDateTime(nextPreview.getTime())
    : null;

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
              <div className="action-section-head">
                <span className="field-label">
                  Ngày giờ chạy ({onceInputs.length}/{MAX_AUTOMATION_RUN_ATS}) *
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={submitting || onceInputs.length >= MAX_AUTOMATION_RUN_ATS}
                  onClick={() =>
                    setOnceInputs((prev) => [...prev, defaultOnceInputValue()])
                  }
                >
                  + Thêm mốc
                </button>
              </div>
              <div className="auto-slot-list">
                {onceInputs.map((val, idx) => (
                  <div key={idx} className="auto-slot-row">
                    <input
                      id={idx === 0 ? "auto-job-once" : `auto-job-once-${idx}`}
                      type="datetime-local"
                      className="text-input"
                      value={val}
                      disabled={submitting}
                      onChange={(e) => {
                        const next = e.target.value;
                        setOnceInputs((prev) =>
                          prev.map((item, i) => (i === idx ? next : item))
                        );
                        setError(null);
                      }}
                    />
                    {onceInputs.length > 1 && (
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label={`Xóa mốc ${idx + 1}`}
                        disabled={submitting}
                        onClick={() =>
                          setOnceInputs((prev) => prev.filter((_, i) => i !== idx))
                        }
                      >
                        ×
                      </button>
                    )}
                  </div>
                ))}
              </div>
            </div>
          )}

          {(scheduleKind === "daily" ||
            scheduleKind === "weekly" ||
            scheduleKind === "monthly") && (
            <div className="field-group">
              <div className="action-section-head">
                <span className="field-label">
                  Khung giờ chạy ({timesOfDay.length}/{MAX_AUTOMATION_TIMES_OF_DAY}) *
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={submitting || timesOfDay.length >= MAX_AUTOMATION_TIMES_OF_DAY}
                  onClick={() => setTimesOfDay((prev) => [...prev, "09:00"])}
                >
                  + Thêm giờ
                </button>
              </div>
              <div className="auto-slot-list">
                {timesOfDay.map((val, idx) => (
                  <div key={idx} className="auto-slot-row">
                    <input
                      id={idx === 0 ? "auto-job-time" : `auto-job-time-${idx}`}
                      type="time"
                      className="text-input"
                      value={val}
                      disabled={submitting}
                      onChange={(e) => {
                        const next = e.target.value;
                        setTimesOfDay((prev) =>
                          prev.map((item, i) => (i === idx ? next : item))
                        );
                        setError(null);
                      }}
                    />
                    {timesOfDay.length > 1 && (
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label={`Xóa khung giờ ${idx + 1}`}
                        disabled={submitting}
                        onClick={() =>
                          setTimesOfDay((prev) => prev.filter((_, i) => i !== idx))
                        }
                      >
                        ×
                      </button>
                    )}
                  </div>
                ))}
              </div>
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

          {scheduleKind !== "once" && (
            <div className="field-group">
              <span className="field-label">Ngày loại trừ (tùy chọn)</span>
              {(scheduleKind === "daily" ||
                scheduleKind === "monthly" ||
                scheduleKind === "interval") && (
                <div className="chip-row" role="group" aria-label="Bỏ qua các thứ">
                  {AUTOMATION_WEEKDAY_OPTIONS.map((opt) => {
                    const picked = skipWeekdays.includes(opt.value);
                    return (
                      <button
                        key={opt.value}
                        type="button"
                        className={`chip ${picked ? "chip--active" : ""}`}
                        disabled={submitting}
                        aria-pressed={picked}
                        onClick={() => toggleSkipWeekday(opt.value)}
                      >
                        {opt.label}
                      </button>
                    );
                  })}
                </div>
              )}
              <div className="action-section-head">
                <div className="chip-row" role="group" aria-label="Chế độ ngày loại trừ">
                  <button
                    type="button"
                    className={`chip ${skipDateMode === "single" ? "chip--active" : ""}`}
                    disabled={submitting}
                    onClick={() => {
                      setSkipDateMode("single");
                      setSkipDateError(null);
                    }}
                  >
                    1 ngày
                  </button>
                  <button
                    type="button"
                    className={`chip ${skipDateMode === "range" ? "chip--active" : ""}`}
                    disabled={submitting}
                    onClick={() => {
                      setSkipDateMode("range");
                      setSkipDateError(null);
                    }}
                  >
                    Khoảng ngày
                  </button>
                </div>
                {skipDates.length > 1 && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={submitting}
                    onClick={() => setSkipDates([])}
                  >
                    Xóa tất cả ({skipDates.length})
                  </button>
                )}
              </div>
              <div className="auto-skip-range-row">
                <input
                  type="date"
                  className="text-input"
                  aria-label="Ngày bắt đầu loại trừ"
                  value={skipDateFrom}
                  disabled={submitting}
                  onChange={(e) => {
                    setSkipDateFrom(e.target.value);
                    setSkipDateError(null);
                  }}
                />
                {skipDateMode === "range" && (
                  <input
                    type="date"
                    className="text-input"
                    aria-label="Ngày kết thúc loại trừ"
                    value={skipDateTo}
                    disabled={submitting}
                    onChange={(e) => {
                      setSkipDateTo(e.target.value);
                      setSkipDateError(null);
                    }}
                  />
                )}
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={submitting || skipDates.length >= MAX_AUTOMATION_SKIP_DATES}
                  onClick={handleAddSkipDates}
                >
                  + Thêm
                </button>
              </div>
              {skipDateError && <p className="auto-run-note">{skipDateError}</p>}
              {skipDates.length > 0 && (
                <div className="chip-row">
                  {skipDates.map((d) => (
                    <button
                      key={d}
                      type="button"
                      className="chip"
                      disabled={submitting}
                      aria-label={`Bỏ ngày loại trừ ${d}`}
                      onClick={() =>
                        setSkipDates((prev) => prev.filter((item) => item !== d))
                      }
                    >
                      {d} ×
                    </button>
                  ))}
                </div>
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

          <div className="field-group">
            <span className="field-label">
              Chuỗi tiếp nối — Templates ({followUpTemplateIds.length}/
              {MAX_AUTOMATION_FOLLOW_UP_TEMPLATES})
            </span>
            {followUpTemplateIds.length > 0 && (
              <div className="auto-followup-list">
                {followUpTemplateIds.map((tid, idx) => (
                  <div key={`${tid}-${idx}`} className="auto-followup-row">
                    <span className="auto-followup-label">
                      {idx + 1}. {resolveFollowUpTemplateLabel(idx)}
                    </span>
                    <div className="auto-followup-actions">
                      <button
                        type="button"
                        className="btn btn--sm"
                        aria-label="Di chuyển lên"
                        disabled={submitting || idx === 0}
                        onClick={() => handleMoveFollowUpTemplate(idx, true)}
                      >
                        ↑
                      </button>
                      <button
                        type="button"
                        className="btn btn--sm"
                        aria-label="Di chuyển xuống"
                        disabled={submitting || idx + 1 >= followUpTemplateIds.length}
                        onClick={() => handleMoveFollowUpTemplate(idx, false)}
                      >
                        ↓
                      </button>
                      <button
                        type="button"
                        className="btn btn--sm btn--danger"
                        aria-label="Xóa template tiếp nối"
                        disabled={submitting}
                        onClick={() => handleRemoveFollowUpTemplate(idx)}
                      >
                        ×
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}
            {followUpTemplateIds.length < MAX_AUTOMATION_FOLLOW_UP_TEMPLATES && (
              <select
                className="select-input"
                aria-label="Thêm workflow template tiếp nối"
                value=""
                disabled={submitting}
                onChange={(e) => {
                  if (e.target.value) handleAddFollowUpTemplate(e.target.value);
                }}
              >
                <option value="">+ Chọn template tiếp nối...</option>
                {workflowTemplates
                  .filter((t) => !followUpTemplateIds.includes(t.id))
                  .map((t) => (
                    <option key={t.id} value={t.id}>
                      {t.name || t.id}
                    </option>
                  ))}
              </select>
            )}
          </div>

          <WorkflowStepEditor
            steps={followUpSteps}
            activeStepIndex={activeFollowUpStepIdx}
            onSelectStep={setActiveFollowUpStepIdx}
            onChangeSteps={(next, nextIdx) => {
              setFollowUpSteps(next);
              if (nextIdx !== undefined) setActiveFollowUpStepIdx(nextIdx);
              setError(null);
            }}
            availableModels={availableModels}
            defaultModelId={defaultModelId}
            disabled={submitting}
            idPrefix="auto-fu-step"
            allowExistingSession
            targetSessions={followUpTargetSessions}
            minSteps={0}
            maxSteps={MAX_AUTOMATION_FOLLOW_UP_STEPS}
            emptyHint="Chưa có bước tùy chỉnh tiếp nối. Nhấn nút ở trên nếu muốn nối thêm bước sau bước chính."
            attachmentMode="none"
          />

          {chainPreview && (
            <div className="auto-chain-preview">{chainPreview}</div>
          )}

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
