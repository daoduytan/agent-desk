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
  { value: "once", label: "Once" },
  { value: "daily", label: "Daily" },
  { value: "weekly", label: "Weekly" },
  { value: "monthly", label: "Monthly" },
  { value: "interval", label: "Interval" },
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
      setSkipDateError(expanded.error ?? "Invalid date.");
      return;
    }
    const merged = Array.from(new Set([...skipDates, ...expanded.dates])).sort();
    if (merged.length > MAX_AUTOMATION_SKIP_DATES) {
      setSkipDateError(
        `Maximum ${MAX_AUTOMATION_SKIP_DATES} excluded dates.`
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
        ? "Existing session"
        : "New session";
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
      setError(built.error ?? "Invalid schedule configuration.");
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
        setError("Please select a target session for this schedule.");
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
        setError("Please select a project for the new session.");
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
        setError("Please select a workflow template to run.");
        return;
      }
      if (!ws) {
        setError("Please select a project for the workflow.");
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
      setError(builtPayload.error ?? "Invalid schedule data.");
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
            ? "Failed to update automation schedule."
            : "Failed to create automation schedule."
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
          isEditing ? "Edit Automation" : "New Automation"
        }
      >
        <div className="sheet-handle" />
        <div className="sheet-header">
          <h3 className="sheet-title">
            {isEditing ? "Edit Automation" : "New Automation"}
          </h3>
          <button
            type="button"
            className="icon-btn"
            aria-label="Close"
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
                Name *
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
              placeholder="e.g. Check PRs every morning"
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
              <span className="option-name">Enabled</span>
              <span className="option-desc">
                Disabling pauses automatic runs until re-enabled.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={enabled}
              aria-label="Enable schedule"
              className={`toggle-switch ${enabled ? "toggle-switch--on" : ""}`}
              disabled={submitting}
              onClick={() => setEnabled((prev) => !prev)}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="field-group">
            <span className="field-label">Frequency</span>
            <div className="chip-row" role="group" aria-label="Schedule type">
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
                  Run times ({onceInputs.length}/{MAX_AUTOMATION_RUN_ATS}) *
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={submitting || onceInputs.length >= MAX_AUTOMATION_RUN_ATS}
                  onClick={() =>
                    setOnceInputs((prev) => [...prev, defaultOnceInputValue()])
                  }
                >
                  + Add time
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
                        aria-label={`Remove slot ${idx + 1}`}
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
                  Times of day ({timesOfDay.length}/{MAX_AUTOMATION_TIMES_OF_DAY}) *
                </span>
                <button
                  type="button"
                  className="btn btn--sm"
                  disabled={submitting || timesOfDay.length >= MAX_AUTOMATION_TIMES_OF_DAY}
                  onClick={() => setTimesOfDay((prev) => [...prev, "09:00"])}
                >
                  + Add time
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
                        aria-label={`Remove time slot ${idx + 1}`}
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
              <span className="field-label">Days of week *</span>
              <div className="chip-row" role="group" aria-label="Days of week">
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
                Days of month (comma-separated) *
              </label>
              <input
                id="auto-job-days"
                type="text"
                className="text-input mono"
                placeholder="e.g. 1, 15"
                value={daysOfMonthInput}
                disabled={submitting}
                onKeyDown={guardImeEnterKeyDown}
                onChange={(e) => {
                  setDaysOfMonthInput(e.target.value);
                  setError(null);
                }}
              />
              <p className="setting-hint">
                Months without the selected day are automatically skipped (e.g. the 31st).
              </p>
            </div>
          )}

          {scheduleKind === "interval" && (
            <div className="field-group">
              <label className="field-label" htmlFor="auto-job-interval">
                Repeat every (minutes) *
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
                  Interval must be between 1 and{" "}
                  {MAX_AUTOMATION_INTERVAL_MINUTES.toLocaleString("en-US")}{" "}
                  minutes.
                </p>
              )}
            </div>
          )}

          {scheduleKind !== "once" && (
            <div className="field-group">
              <span className="field-label">Excluded dates (optional)</span>
              {(scheduleKind === "daily" ||
                scheduleKind === "monthly" ||
                scheduleKind === "interval") && (
                <div className="chip-row" role="group" aria-label="Skip weekdays">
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
                <div className="chip-row" role="group" aria-label="Excluded date mode">
                  <button
                    type="button"
                    className={`chip ${skipDateMode === "single" ? "chip--active" : ""}`}
                    disabled={submitting}
                    onClick={() => {
                      setSkipDateMode("single");
                      setSkipDateError(null);
                    }}
                  >
                    Single date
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
                    Date range
                  </button>
                </div>
                {skipDates.length > 1 && (
                  <button
                    type="button"
                    className="btn btn--sm"
                    disabled={submitting}
                    onClick={() => setSkipDates([])}
                  >
                    Clear all ({skipDates.length})
                  </button>
                )}
              </div>
              <div className="auto-skip-range-row">
                <input
                  type="date"
                  className="text-input"
                  aria-label="Excluded start date"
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
                    aria-label="Excluded end date"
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
                  + Add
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
                      aria-label={`Remove excluded date ${d}`}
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
              <span className="option-name">Next run</span>
              <span className="option-desc">
                {previewText
                  ? scheduleKind === "once"
                    ? `Once · ${previewText}`
                    : previewText
                  : candidateSchedule
                    ? "No matching run time found for the current configuration."
                    : "Complete the schedule fields to preview."}
              </span>
            </div>
          </div>

          <div className="field-group">
            <span className="field-label">Action</span>
            <div className="chip-row" role="group" aria-label="Action type">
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
                Session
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
                <span className="field-label">Session mode</span>
                <div className="chip-row" role="group" aria-label="Session mode">
                  <button
                    type="button"
                    className={`chip ${
                      sessionMode === "new" ? "chip--active" : ""
                    }`}
                    disabled={submitting}
                    onClick={() => setSessionMode("new")}
                  >
                    New session
                  </button>
                  <button
                    type="button"
                    className={`chip ${
                      sessionMode === "existing" ? "chip--active" : ""
                    }`}
                    disabled={submitting}
                    onClick={() => setSessionMode("existing")}
                  >
                    Existing session
                  </button>
                </div>
              </div>

              {sessionMode === "existing" ? (
                <div className="field-group">
                  <label className="field-label" htmlFor="auto-job-session">
                    Target session *
                  </label>
                  <select
                    id="auto-job-session"
                    className="select-input"
                    value={sessionId}
                    disabled={submitting}
                    onChange={(e) => setSessionId(e.target.value)}
                  >
                    <option value="">-- Select session --</option>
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
                      Project *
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
                      <option value="">-- Select project --</option>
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
                        Group (optional)
                      </label>
                      <select
                        id="auto-job-group"
                        className="select-input"
                        value={effectiveGroupId}
                        disabled={submitting}
                        onChange={(e) => setGroupId(e.target.value)}
                      >
                        <option value="">-- No group --</option>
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
                  Prompt *
                </label>
                <textarea
                  id="auto-job-prompt"
                  className="text-area"
                  rows={4}
                  placeholder="e.g. Check open pull requests and summarize build status..."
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
                  <option value="">-- Select template --</option>
                  {workflowTemplates.map((tpl) => (
                    <option key={tpl.id} value={tpl.id}>
                      {tpl.name}
                    </option>
                  ))}
                  {templateId &&
                    !workflowTemplates.some((t) => t.id === templateId) && (
                      <option value={templateId}>
                        {job?.action?.templateName || templateId} (Unknown)
                      </option>
                    )}
                </select>
              </div>

              <div className="field-group">
                <label className="field-label" htmlFor="auto-job-wf-project">
                  Project *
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
                  <option value="">-- Select project --</option>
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
                    Group (optional)
                  </label>
                  <select
                    id="auto-job-wf-group"
                    className="select-input"
                    value={effectiveGroupId}
                    disabled={submitting}
                    onChange={(e) => setGroupId(e.target.value)}
                  >
                    <option value="">-- No group --</option>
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
                  Input title (optional)
                </label>
                <input
                  id="auto-job-input-title"
                  type="text"
                  className="text-input"
                  placeholder="Title shown on the workflow run"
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
                  Input description (optional)
                </label>
                <textarea
                  id="auto-job-input-desc"
                  className="text-area"
                  rows={3}
                  placeholder="Additional context for the workflow run..."
                  value={inputDescription}
                  disabled={submitting}
                  onChange={(e) => setInputDescription(e.target.value)}
                />
              </div>
            </>
          )}

          <div className="setting-card">
            <div className="option-main">
              <span className="option-name">Auto-Approve</span>
              <span className="option-desc">
                Automatically approve agent permission requests for runs started by this schedule.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={autoApprove}
              aria-label="Auto-Approve"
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
                Append timestamp to title
              </span>
              <span className="option-desc">
                Add the run time (MM/DD HH:MM) to the new session or workflow run title.
              </span>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={titleTimestamp}
              aria-label="Append timestamp to title"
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
              Follow-up chain — Templates ({followUpTemplateIds.length}/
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
                        aria-label="Move up"
                        disabled={submitting || idx === 0}
                        onClick={() => handleMoveFollowUpTemplate(idx, true)}
                      >
                        ↑
                      </button>
                      <button
                        type="button"
                        className="btn btn--sm"
                        aria-label="Move down"
                        disabled={submitting || idx + 1 >= followUpTemplateIds.length}
                        onClick={() => handleMoveFollowUpTemplate(idx, false)}
                      >
                        ↓
                      </button>
                      <button
                        type="button"
                        className="btn btn--sm btn--danger"
                        aria-label="Remove follow-up template"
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
                aria-label="Add follow-up workflow template"
                value=""
                disabled={submitting}
                onChange={(e) => {
                  if (e.target.value) handleAddFollowUpTemplate(e.target.value);
                }}
              >
                <option value="">+ Select follow-up template...</option>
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
            emptyHint="No custom follow-up steps yet. Use the buttons above to chain steps after the primary action."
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
              Cancel
            </button>
            <button
              type="submit"
              className="btn btn--primary"
              disabled={submitting || nameTooLong}
            >
              {submitting
                ? "Saving..."
                : isEditing
                  ? "Save Changes"
                  : "Create Schedule"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
