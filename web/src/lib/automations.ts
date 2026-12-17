import {
  countUnicodeChars,
  MAX_AUTOMATION_INTERVAL_MINUTES,
  MAX_AUTOMATION_NAME_CHARS,
  MAX_AUTOMATION_RUN_ATS,
  MAX_AUTOMATION_TIMES_OF_DAY,
  type AutomationAction,
  type AutomationActionKind,
  type AutomationJob,
  type AutomationJobInput,
  type AutomationJobPatch,
  type AutomationRunStatus,
  type AutomationSchedule,
  type AutomationScheduleKind,
  type AutomationSessionMode,
  type AutomationTriggerSource,
} from "../types.ts";
import type { WorkflowTab } from "./workflows.ts";

const MAX_SEARCH_DAYS = 731;
const MAX_AUTOMATION_SKIP_WEEKDAYS = 7;

export interface ParsedTimeSlot {
  hour: number;
  minute: number;
  formatted: string;
}

export const AUTOMATION_WEEKDAY_OPTIONS: readonly {
  value: number;
  label: string;
}[] = [
  { value: 0, label: "CN" },
  { value: 1, label: "T2" },
  { value: 2, label: "T3" },
  { value: 3, label: "T4" },
  { value: 4, label: "T5" },
  { value: 5, label: "T6" },
  { value: 6, label: "T7" },
] as const;

const WEEKDAY_LABEL_BY_VALUE: Record<number, string> = Object.fromEntries(
  AUTOMATION_WEEKDAY_OPTIONS.map((opt) => [opt.value, opt.label])
);

export function parseAutomationTimeOfDay(raw?: string): ParsedTimeSlot | null {
  const trimmed = String(raw ?? "").trim();
  if (!/^\d{2}:\d{2}$/.test(trimmed)) {
    return null;
  }
  const hour = Number(trimmed.slice(0, 2));
  const minute = Number(trimmed.slice(3, 5));
  if (hour < 0 || hour > 23 || minute < 0 || minute > 59) {
    return null;
  }
  return {
    hour,
    minute,
    formatted: `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`,
  };
}

export function isValidAutomationTimeOfDay(raw: string): boolean {
  return parseAutomationTimeOfDay(raw) !== null;
}

function parseSkipDateString(
  raw?: string
): { year: number; month: number; day: number; formatted: string } | null {
  const trimmed = String(raw ?? "").trim();
  if (!/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) {
    return null;
  }
  const year = Number(trimmed.slice(0, 4));
  const month = Number(trimmed.slice(5, 7));
  const day = Number(trimmed.slice(8, 10));
  if (month < 1 || month > 12 || day < 1 || day > 31) {
    return null;
  }
  const check = new Date(year, month - 1, day);
  if (
    check.getFullYear() !== year ||
    check.getMonth() !== month - 1 ||
    check.getDate() !== day
  ) {
    return null;
  }
  return { year, month, day, formatted: trimmed };
}

export function formatLocalDateISO(date: Date): string {
  const yyyy = date.getFullYear();
  const mo = String(date.getMonth() + 1).padStart(2, "0");
  const dd = String(date.getDate()).padStart(2, "0");
  return `${yyyy}-${mo}-${dd}`;
}

/** "YYYY-MM-DDTHH:MM" local datetime-local input value. */
export function msToLocalDateTimeInput(epochMs: number): string {
  const d = new Date(epochMs);
  if (Number.isNaN(d.getTime())) return "";
  const yyyy = d.getFullYear();
  const mo = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${yyyy}-${mo}-${dd}T${hh}:${mm}`;
}

/** Parses "YYYY-MM-DDTHH:MM" in local time into epoch ms, or null. */
export function localDateTimeInputToMs(raw?: string): number | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(
    String(raw ?? "").trim()
  );
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const date = new Date(year, month - 1, day, hour, minute, 0, 0);
  if (
    Number.isNaN(date.getTime()) ||
    date.getFullYear() !== year ||
    date.getMonth() !== month - 1 ||
    date.getDate() !== day ||
    date.getHours() !== hour ||
    date.getMinutes() !== minute
  ) {
    return null;
  }
  return date.getTime();
}

/** "DD/MM/YYYY HH:MM" in local time; empty string for invalid input. */
export function formatAutomationDateTime(epochMs?: number | null): string {
  if (epochMs === undefined || epochMs === null || epochMs <= 0) return "";
  const d = new Date(epochMs);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getDate())}/${pad(d.getMonth() + 1)}/${d.getFullYear()} ${pad(
    d.getHours()
  )}:${pad(d.getMinutes())}`;
}

function effectiveTimeStrings(schedule: AutomationSchedule): string[] {
  const rawList =
    Array.isArray(schedule.timesOfDay) && schedule.timesOfDay.length > 0
      ? schedule.timesOfDay
      : schedule.timeOfDay
        ? [schedule.timeOfDay]
        : [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of rawList) {
    const trimmed = String(item ?? "").trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  out.sort();
  return out.slice(0, MAX_AUTOMATION_TIMES_OF_DAY);
}

function getEffectiveTimesOfDay(schedule?: AutomationSchedule | null): ParsedTimeSlot[] {
  if (!schedule) return [];
  const seen = new Set<string>();
  const out: ParsedTimeSlot[] = [];
  for (const item of effectiveTimeStrings(schedule)) {
    const parsed = parseAutomationTimeOfDay(item);
    if (!parsed || seen.has(parsed.formatted)) continue;
    seen.add(parsed.formatted);
    out.push(parsed);
  }
  out.sort((a, b) => a.formatted.localeCompare(b.formatted));
  return out;
}

function getEffectiveRunAts(schedule?: AutomationSchedule | null): number[] {
  if (!schedule) return [];
  const rawList =
    Array.isArray(schedule.runAts) && schedule.runAts.length > 0
      ? schedule.runAts
      : typeof schedule.runAt === "number" && Number.isFinite(schedule.runAt)
        ? [schedule.runAt]
        : [];
  const seenSec = new Set<number>();
  const out: number[] = [];
  for (const item of rawList) {
    const ms = Number(item);
    if (!Number.isFinite(ms)) continue;
    const secMs = Math.floor(ms / 1000) * 1000;
    if (seenSec.has(secMs)) continue;
    seenSec.add(secMs);
    out.push(secMs);
  }
  out.sort((a, b) => a - b);
  return out.slice(0, MAX_AUTOMATION_RUN_ATS);
}

function getSkipSets(schedule: AutomationSchedule): {
  skipWeekdays: Set<number>;
  skipDates: Set<string>;
} {
  const allowSkipWeekdays =
    schedule.kind === "daily" ||
    schedule.kind === "monthly" ||
    schedule.kind === "interval";
  const skipWeekdays = new Set<number>(
    allowSkipWeekdays
      ? (schedule.skipWeekdays ?? []).filter(
          (d) => Number.isInteger(d) && d >= 0 && d <= 6
        )
      : []
  );
  const allowSkipDates = schedule.kind !== "once";
  const skipDates = new Set<string>();
  if (allowSkipDates) {
    for (const raw of schedule.skipDates ?? []) {
      const parsed = parseSkipDateString(raw);
      if (parsed) {
        skipDates.add(parsed.formatted);
      }
    }
  }
  return { skipWeekdays, skipDates };
}

function isLocalDaySkipped(
  date: Date,
  skipWeekdays: Set<number>,
  skipDates: Set<string>
): boolean {
  if (skipWeekdays.has(date.getDay())) {
    return true;
  }
  if (skipDates.size > 0 && skipDates.has(formatLocalDateISO(date))) {
    return true;
  }
  return false;
}

function formatTimeList(slots: ParsedTimeSlot[], fallbackRaw?: string): string {
  if (slots.length === 0) {
    return String(fallbackRaw ?? "").trim() || "00:00";
  }
  if (slots.length <= 4) {
    return slots.map((s) => s.formatted).join(", ");
  }
  return `${slots
    .slice(0, 3)
    .map((s) => s.formatted)
    .join(", ")} +${slots.length - 3}`;
}

function formatSkipSuffix(schedule: AutomationSchedule): string {
  if (!schedule || schedule.kind === "once") {
    return "";
  }
  const { skipWeekdays, skipDates } = getSkipSets(schedule);
  const count = skipWeekdays.size + skipDates.size;
  return count > 0 ? ` (bỏ qua ${count} ngày)` : "";
}

function formatExtraTimesSuffix(schedule: AutomationSchedule): string {
  const extra = effectiveTimeStrings(schedule).length - 1;
  return extra > 0 ? ` (+${extra} khung giờ)` : "";
}

/**
 * Formats an automation schedule as a concise Vietnamese summary string,
 * e.g. "Hàng ngày · 09:00", "T2, T4, T6 · 08:30", "Mỗi 60 phút",
 * "Một lần · 18/12/2026 14:00" with "(+N khung giờ)" / "(bỏ qua N ngày)" hints.
 */
export function formatAutomationSchedule(
  schedule?: AutomationSchedule | null
): string {
  if (!schedule) return "Chưa lên lịch";
  const skipSuffix = formatSkipSuffix(schedule);
  const extraTimesSuffix = formatExtraTimesSuffix(schedule);
  switch (schedule.kind) {
    case "daily": {
      const slots = getEffectiveTimesOfDay(schedule);
      const timeText = formatTimeList(slots, schedule.timeOfDay);
      return `Hàng ngày · ${timeText}${extraTimesSuffix}${skipSuffix}`;
    }
    case "weekly": {
      const slots = getEffectiveTimesOfDay(schedule);
      const timeText = formatTimeList(slots, schedule.timeOfDay);
      const selected = new Set(
        (schedule.weekdays ?? []).filter(
          (d) => Number.isInteger(d) && d >= 0 && d <= 6
        )
      );
      const labels = Array.from(selected)
        .sort((a, b) => a - b)
        .map((d) => WEEKDAY_LABEL_BY_VALUE[d] ?? "?");
      const base =
        labels.length > 0 ? `${labels.join(", ")} · ${timeText}` : `Hàng tuần · ${timeText}`;
      return `${base}${extraTimesSuffix}${skipSuffix}`;
    }
    case "monthly": {
      const slots = getEffectiveTimesOfDay(schedule);
      const timeText = formatTimeList(slots, schedule.timeOfDay);
      const days = Array.from(
        new Set(
          (schedule.daysOfMonth ?? []).filter(
            (d) => Number.isInteger(d) && d >= 1 && d <= 31
          )
        )
      ).sort((a, b) => a - b);
      const daysLabel =
        days.length <= 4
          ? days.join(", ")
          : `${days.slice(0, 3).join(", ")} +${days.length - 3}`;
      const base =
        days.length > 0
          ? `Hàng tháng (ngày ${daysLabel}) · ${timeText}`
          : `Hàng tháng · ${timeText}`;
      return `${base}${extraTimesSuffix}${skipSuffix}`;
    }
    case "interval": {
      const mins = Number(schedule.intervalMinutes ?? 0);
      if (!Number.isInteger(mins) || mins < 1) {
        return `Theo khoảng${skipSuffix}`;
      }
      const base =
        mins >= 60 && mins % 60 === 0
          ? `Mỗi ${mins / 60} giờ`
          : `Mỗi ${mins} phút`;
      return `${base}${skipSuffix}`;
    }
    case "once": {
      const runAts = getEffectiveRunAts(schedule);
      if (runAts.length === 0) {
        return "Một lần";
      }
      const firstLabel = formatAutomationDateTime(runAts[0]);
      if (runAts.length === 1) {
        return `Một lần · ${firstLabel}`;
      }
      return `Một lần · ${firstLabel} (+${runAts.length - 1} mốc)`;
    }
    default:
      return "Chưa lên lịch";
  }
}

/**
 * Computes the next scheduled execution time strictly after `now` in local
 * browser time, mirroring the Rust `next_occurrence` semantics.
 * Returns null for elapsed, skipped-out, or invalid schedules.
 */
export function computeNextAutomationPreview(
  schedule: AutomationSchedule | null | undefined,
  now: Date = new Date()
): Date | null {
  const afterMs = now.getTime();
  if (Number.isNaN(afterMs) || !schedule) {
    return null;
  }

  switch (schedule.kind) {
    case "once": {
      const runAts = getEffectiveRunAts(schedule);
      for (const ms of runAts) {
        if (ms > afterMs) {
          return new Date(ms);
        }
      }
      return null;
    }
    case "daily": {
      const slots = getEffectiveTimesOfDay(schedule);
      if (slots.length === 0) {
        return null;
      }
      const { skipWeekdays, skipDates } = getSkipSets(schedule);
      if (skipWeekdays.size >= MAX_AUTOMATION_SKIP_WEEKDAYS) {
        return null;
      }
      for (let offset = 0; offset <= MAX_SEARCH_DAYS; offset++) {
        const dayStart = new Date(
          now.getFullYear(),
          now.getMonth(),
          now.getDate() + offset,
          0,
          0,
          0,
          0
        );
        if (isLocalDaySkipped(dayStart, skipWeekdays, skipDates)) {
          continue;
        }
        for (const slot of slots) {
          const candidate = new Date(
            dayStart.getFullYear(),
            dayStart.getMonth(),
            dayStart.getDate(),
            slot.hour,
            slot.minute,
            0,
            0
          );
          if (candidate.getTime() > afterMs) {
            return candidate;
          }
        }
      }
      return null;
    }
    case "weekly": {
      const slots = getEffectiveTimesOfDay(schedule);
      if (slots.length === 0) {
        return null;
      }
      const allowed = new Set(
        (schedule.weekdays ?? []).filter(
          (d) => Number.isInteger(d) && d >= 0 && d <= 6
        )
      );
      if (allowed.size === 0) {
        return null;
      }
      const { skipDates } = getSkipSets(schedule);
      const emptySkipWD = new Set<number>();
      for (let offset = 0; offset <= MAX_SEARCH_DAYS; offset++) {
        const dayStart = new Date(
          now.getFullYear(),
          now.getMonth(),
          now.getDate() + offset,
          0,
          0,
          0,
          0
        );
        if (
          !allowed.has(dayStart.getDay()) ||
          isLocalDaySkipped(dayStart, emptySkipWD, skipDates)
        ) {
          continue;
        }
        for (const slot of slots) {
          const candidate = new Date(
            dayStart.getFullYear(),
            dayStart.getMonth(),
            dayStart.getDate(),
            slot.hour,
            slot.minute,
            0,
            0
          );
          if (candidate.getTime() > afterMs) {
            return candidate;
          }
        }
      }
      return null;
    }
    case "monthly": {
      const slots = getEffectiveTimesOfDay(schedule);
      if (slots.length === 0) {
        return null;
      }
      const allowedDays = new Set(
        (schedule.daysOfMonth ?? []).filter(
          (d) => Number.isInteger(d) && d >= 1 && d <= 31
        )
      );
      if (allowedDays.size === 0) {
        return null;
      }
      const { skipWeekdays, skipDates } = getSkipSets(schedule);
      if (skipWeekdays.size >= MAX_AUTOMATION_SKIP_WEEKDAYS) {
        return null;
      }
      for (let offset = 0; offset <= MAX_SEARCH_DAYS; offset++) {
        const dayStart = new Date(
          now.getFullYear(),
          now.getMonth(),
          now.getDate() + offset,
          0,
          0,
          0,
          0
        );
        if (
          !allowedDays.has(dayStart.getDate()) ||
          isLocalDaySkipped(dayStart, skipWeekdays, skipDates)
        ) {
          continue;
        }
        for (const slot of slots) {
          const candidate = new Date(
            dayStart.getFullYear(),
            dayStart.getMonth(),
            dayStart.getDate(),
            slot.hour,
            slot.minute,
            0,
            0
          );
          if (candidate.getTime() > afterMs) {
            return candidate;
          }
        }
      }
      return null;
    }
    case "interval": {
      const mins = schedule.intervalMinutes;
      if (
        typeof mins !== "number" ||
        !Number.isInteger(mins) ||
        mins < 1 ||
        mins > MAX_AUTOMATION_INTERVAL_MINUTES
      ) {
        return null;
      }
      const { skipWeekdays, skipDates } = getSkipSets(schedule);
      if (skipWeekdays.size >= MAX_AUTOMATION_SKIP_WEEKDAYS) {
        return null;
      }
      const truncatedSecMs = Math.floor(afterMs / 1000) * 1000;
      let nextMs = truncatedSecMs + mins * 60_000;
      if (nextMs <= afterMs) {
        nextMs += 1000;
      }
      const nextDate = new Date(nextMs);
      if (!isLocalDaySkipped(nextDate, skipWeekdays, skipDates)) {
        return nextDate;
      }
      for (let offset = 1; offset <= MAX_SEARCH_DAYS; offset++) {
        const dayStart = new Date(
          nextDate.getFullYear(),
          nextDate.getMonth(),
          nextDate.getDate() + offset,
          0,
          0,
          0,
          0
        );
        if (
          !isLocalDaySkipped(dayStart, skipWeekdays, skipDates) &&
          dayStart.getTime() > afterMs
        ) {
          return dayStart;
        }
      }
      return null;
    }
    default:
      return null;
  }
}

export function parseAutomationDaysOfMonthInput(raw?: string): number[] {
  const seen = new Set<number>();
  const out: number[] = [];
  for (const part of String(raw ?? "").split(",")) {
    const trimmed = part.trim();
    if (!/^\d+$/.test(trimmed)) continue;
    const value = Number(trimmed);
    if (!Number.isInteger(value) || value < 1 || value > 31) continue;
    if (seen.has(value)) continue;
    seen.add(value);
    out.push(value);
  }
  out.sort((a, b) => a - b);
  return out;
}

export interface BuildAutomationScheduleParams {
  kind: AutomationScheduleKind;
  onceDateTimeInput?: string;
  timeOfDay?: string;
  weekdays?: readonly number[];
  daysOfMonth?: readonly number[];
  intervalMinutes?: number;
}

export function buildAutomationSchedule(
  params: BuildAutomationScheduleParams
): { schedule?: AutomationSchedule; error?: string } {
  const cleanWeekdays = Array.from(
    new Set(
      (params.weekdays ?? []).filter(
        (d) => Number.isInteger(d) && d >= 0 && d <= 6
      )
    )
  ).sort((a, b) => a - b);
  const cleanDays = Array.from(
    new Set(
      (params.daysOfMonth ?? []).filter(
        (d) => Number.isInteger(d) && d >= 1 && d <= 31
      )
    )
  ).sort((a, b) => a - b);

  switch (params.kind) {
    case "daily": {
      const parsed = parseAutomationTimeOfDay(params.timeOfDay);
      if (!parsed) {
        return { error: "Vui lòng nhập giờ hợp lệ (HH:MM)." };
      }
      return { schedule: { kind: "daily", timeOfDay: parsed.formatted } };
    }
    case "weekly": {
      const parsed = parseAutomationTimeOfDay(params.timeOfDay);
      if (!parsed) {
        return { error: "Vui lòng nhập giờ hợp lệ (HH:MM)." };
      }
      if (cleanWeekdays.length === 0) {
        return { error: "Vui lòng chọn ít nhất một thứ trong tuần." };
      }
      return {
        schedule: {
          kind: "weekly",
          timeOfDay: parsed.formatted,
          weekdays: cleanWeekdays,
        },
      };
    }
    case "monthly": {
      const parsed = parseAutomationTimeOfDay(params.timeOfDay);
      if (!parsed) {
        return { error: "Vui lòng nhập giờ hợp lệ (HH:MM)." };
      }
      if (cleanDays.length === 0) {
        return { error: "Vui lòng chọn ít nhất một ngày trong tháng." };
      }
      return {
        schedule: {
          kind: "monthly",
          timeOfDay: parsed.formatted,
          daysOfMonth: cleanDays,
        },
      };
    }
    case "interval": {
      const mins = Number(params.intervalMinutes);
      if (
        !Number.isInteger(mins) ||
        mins < 1 ||
        mins > MAX_AUTOMATION_INTERVAL_MINUTES
      ) {
        return {
          error: `Khoảng cách phải từ 1 đến ${MAX_AUTOMATION_INTERVAL_MINUTES.toLocaleString("vi-VN")} phút.`,
        };
      }
      return { schedule: { kind: "interval", intervalMinutes: mins } };
    }
    case "once": {
      const ms = localDateTimeInputToMs(params.onceDateTimeInput);
      if (ms === null) {
        return { error: "Vui lòng chọn ngày giờ hợp lệ cho lịch chạy một lần." };
      }
      return {
        schedule: { kind: "once", runAt: ms, runAts: [ms] },
      };
    }
    default:
      return { error: "Loại lịch không hợp lệ." };
  }
}

/**
 * Merges a freshly built form schedule with the advanced fields of an
 * existing schedule (extra `timesOfDay`/`runAts` slots, `skipWeekdays`,
 * `skipDates`) — but ONLY when the schedule kind is unchanged, so editing a
 * job never silently drops 4D-2 configuration.
 */
export function mergeAutomationScheduleAdvancedFields(
  formSchedule: AutomationSchedule,
  original?: AutomationSchedule | null
): AutomationSchedule {
  if (!original || original.kind !== formSchedule.kind) {
    return { ...formSchedule };
  }

  const merged: AutomationSchedule = { ...formSchedule };

  // Extra times-of-day: keep every original slot except the old primary
  // `timeOfDay` (which the form just replaced) and anything already present.
  const origPrimaryTime = String(original.timeOfDay ?? "").trim();
  const origTimes = effectiveTimeStrings(original);
  const formTimeSet = new Set(
    effectiveTimeStrings(formSchedule).map((t) => t.trim())
  );
  const extraTimes = origTimes.filter(
    (t) => t !== origPrimaryTime && !formTimeSet.has(t)
  );
  if (extraTimes.length > 0) {
    const allTimes = Array.from(
      new Set([...effectiveTimeStrings(formSchedule), ...extraTimes])
    ).sort();
    merged.timeOfDay = allTimes[0];
    merged.timesOfDay = allTimes.length > 1 ? allTimes : undefined;
  }

  // Extra one-shot timestamps: keep every original `runAts` entry except the
  // old primary `runAt` and anything already present in the form schedule.
  const origRunAts = getEffectiveRunAts(original);
  const formRunAts = getEffectiveRunAts(formSchedule);
  const formRunSet = new Set(formRunAts);
  const extraRunAts = origRunAts.filter(
    (ms) => ms !== original.runAt && !formRunSet.has(ms)
  );
  if (extraRunAts.length > 0) {
    const allRunAts = Array.from(new Set([...formRunAts, ...extraRunAts])).sort(
      (a, b) => a - b
    );
    merged.runAt = allRunAts[0];
    merged.runAts = allRunAts.length > 1 ? allRunAts : undefined;
  }

  if (original.skipWeekdays && original.skipWeekdays.length > 0) {
    merged.skipWeekdays = Array.from(new Set(original.skipWeekdays))
      .filter((d) => Number.isInteger(d) && d >= 0 && d <= 6)
      .sort((a, b) => a - b);
  }
  if (original.skipDates && original.skipDates.length > 0) {
    merged.skipDates = Array.from(new Set(original.skipDates))
      .map((d) => String(d ?? "").trim())
      .filter((d) => parseSkipDateString(d) !== null)
      .sort();
  }

  return merged;
}

export interface BuildAutomationPayloadParams {
  job?: AutomationJob | null;
  name: string;
  enabled: boolean;
  autoApprove: boolean;
  titleTimestamp?: boolean;
  schedule: AutomationSchedule;
  action: AutomationAction;
  nowMs?: number;
}

export interface BuildAutomationPayloadResult {
  input?: AutomationJobInput;
  patch?: AutomationJobPatch;
  error?: string;
}

/**
 * Builds the create (`AutomationJobInput`) or update (`AutomationJobPatch`)
 * payload for an automation job. When editing, advanced schedule fields
 * (extra times/runAts, skip rules) and the follow-up chain are preserved
 * from the existing job — see Review Focus #3.
 */
export function buildAutomationJobPayloadPreservingAdvanced(
  params: BuildAutomationPayloadParams
): BuildAutomationPayloadResult {
  const cleanName = params.name.trim();
  if (!cleanName) {
    return { error: "Vui lòng nhập tên lịch tự động." };
  }
  if (cleanName.includes("\0")) {
    return { error: "Tên lịch không được chứa ký tự rỗng (NUL)." };
  }
  if (countUnicodeChars(cleanName) > MAX_AUTOMATION_NAME_CHARS) {
    return {
      error: `Tên lịch tối đa ${MAX_AUTOMATION_NAME_CHARS} ký tự.`,
    };
  }

  const schedule = params.schedule;
  if (!schedule || !schedule.kind) {
    return { error: "Cấu hình lịch không hợp lệ." };
  }

  const action = params.action;
  if (!action || !action.kind) {
    return { error: "Hành động của lịch không hợp lệ." };
  }

  const cleanAction: AutomationAction = { ...action };
  if (action.kind === "session") {
    const prompt = String(action.prompt ?? "").trim();
    if (!prompt) {
      return { error: "Vui lòng nhập prompt cho phiên làm việc." };
    }
    cleanAction.prompt = prompt;
    const mode: AutomationSessionMode =
      action.sessionMode === "existing" ? "existing" : "new";
    cleanAction.sessionMode = mode;
    if (mode === "existing") {
      const sid = String(action.sessionId ?? "").trim();
      if (!sid) {
        return { error: "Vui lòng chọn phiên đích cho lịch chạy." };
      }
      cleanAction.sessionId = sid;
    } else {
      const ws = String(action.workspacePath ?? "").trim();
      if (!ws) {
        return { error: "Vui lòng chọn dự án cho phiên mới." };
      }
      cleanAction.workspacePath = ws;
    }
  } else {
    const templateId = String(action.templateId ?? "").trim();
    if (!templateId) {
      return { error: "Vui lòng chọn workflow template để chạy." };
    }
    cleanAction.templateId = templateId;
    const ws = String(action.workspacePath ?? "").trim();
    if (!ws) {
      return { error: "Vui lòng chọn dự án cho workflow." };
    }
    cleanAction.workspacePath = ws;
  }

  // A `once` schedule that is already fully elapsed cannot be enabled.
  if (params.enabled && schedule.kind === "once") {
    const nowMs = params.nowMs ?? Date.now();
    const runAts = getEffectiveRunAts(schedule);
    if (runAts.length === 0 || runAts.every((ms) => ms <= nowMs)) {
      return {
        error: "Lịch chạy một lần phải có ít nhất một mốc thời gian trong tương lai.",
      };
    }
  }

  const mergedSchedule = mergeAutomationScheduleAdvancedFields(
    schedule,
    params.job?.schedule ?? null
  );

  // The 4D-1 form cannot edit follow-up chains — always carry them over.
  const prevAction = params.job?.action;
  if (prevAction) {
    if (
      (!cleanAction.followUpTemplateIds ||
        cleanAction.followUpTemplateIds.length === 0) &&
      prevAction.followUpTemplateIds &&
      prevAction.followUpTemplateIds.length > 0
    ) {
      cleanAction.followUpTemplateIds = [...prevAction.followUpTemplateIds];
      cleanAction.followUpTemplateNames = prevAction.followUpTemplateNames
        ? [...prevAction.followUpTemplateNames]
        : undefined;
    }
    if (
      (!cleanAction.followUpSteps || cleanAction.followUpSteps.length === 0) &&
      prevAction.followUpSteps &&
      prevAction.followUpSteps.length > 0
    ) {
      cleanAction.followUpSteps = prevAction.followUpSteps.map((step) => ({
        ...step,
      }));
    }
  }

  const titleTs =
    params.titleTimestamp !== undefined
      ? { titleTimestamp: params.titleTimestamp }
      : {};

  if (params.job) {
    const patch: AutomationJobPatch = {
      name: cleanName,
      enabled: params.enabled,
      autoApprove: params.autoApprove,
      ...titleTs,
      schedule: mergedSchedule,
      action: cleanAction,
    };
    return { patch };
  }

  const input: AutomationJobInput = {
    name: cleanName,
    enabled: params.enabled,
    autoApprove: params.autoApprove,
    triggerKind: "schedule",
    schedule: mergedSchedule,
    action: cleanAction,
    ...titleTs,
  };
  return { input };
}

/** True when the job carries 4D-2-only configuration the core form cannot edit. */
export function hasPreservedAutomationAdvancedFields(
  job?: AutomationJob | null
): boolean {
  if (!job) return false;
  const schedule = job.schedule;
  if (schedule) {
    if ((schedule.timesOfDay?.length ?? 0) > 1) return true;
    if ((schedule.runAts?.length ?? 0) > 1) return true;
    if ((schedule.skipWeekdays?.length ?? 0) > 0) return true;
    if ((schedule.skipDates?.length ?? 0) > 0) return true;
  }
  const action = job.action;
  if (action) {
    if ((action.followUpTemplateIds?.length ?? 0) > 0) return true;
    if ((action.followUpSteps?.length ?? 0) > 0) return true;
  }
  return false;
}

export function hasEnabledAutomation(
  jobs?: readonly AutomationJob[] | null
): boolean {
  if (!Array.isArray(jobs) || jobs.length === 0) return false;
  return jobs.some((job) => Boolean(job?.enabled));
}

export function countEnabledAutomations(
  jobs?: readonly AutomationJob[] | null
): number {
  if (!Array.isArray(jobs) || jobs.length === 0) return 0;
  return jobs.reduce((acc, job) => acc + (job?.enabled ? 1 : 0), 0);
}

export function automationRunStatusLabel(status: AutomationRunStatus): string {
  switch (status) {
    case "dispatching":
      return "Đang xử lý";
    case "triggered":
      return "Đã chạy";
    case "skipped":
      return "Đã bỏ qua";
    case "failed":
      return "Thất bại";
    default:
      return String(status ?? "");
  }
}

export function automationRunTriggerLabel(
  source: AutomationTriggerSource | string | null | undefined
): string {
  return source === "manual" ? "Thủ công" : "Định kỳ";
}

export function automationSessionModeLabel(
  mode?: AutomationSessionMode | string | null
): string {
  return mode === "existing" ? "Phiên có sẵn" : "Phiên mới";
}

export function automationActionKindLabel(
  kind?: AutomationActionKind | string | null
): string {
  return kind === "workflow" ? "Workflow" : "Phiên";
}

/** "Chạy tới DD/MM/YYYY HH:MM" style label for a job card. */
export function formatAutomationNextRunLabel(
  job: AutomationJob,
  now: Date = new Date()
): string {
  if (!job.enabled) {
    return "Đã tắt";
  }
  const nextMs = job.nextRunAt;
  if (typeof nextMs === "number" && Number.isFinite(nextMs) && nextMs > 0) {
    const formatted = formatAutomationDateTime(nextMs);
    if (formatted) {
      return `Chạy tới ${formatted}`;
    }
  }
  const preview = computeNextAutomationPreview(job.schedule, now);
  if (preview) {
    return `Chạy tới ${formatAutomationDateTime(preview.getTime())}`;
  }
  return "Không có lịch chạy";
}

/**
 * Parses `#/workflows?tab=...` deep links (e.g. Web Push notifications).
 * Returns the explicit tab when present and valid, otherwise null.
 */
export function parseWorkflowHashTab(hash: string): WorkflowTab | null {
  const cleaned = hash.replace(/^#/, "");
  const qIndex = cleaned.indexOf("?");
  const rawPath = qIndex >= 0 ? cleaned.slice(0, qIndex) : cleaned;
  if (rawPath !== "/workflows" && rawPath !== "/workflows/") {
    return null;
  }
  const rawQuery = qIndex >= 0 ? cleaned.slice(qIndex + 1) : "";
  const params = new URLSearchParams(rawQuery);
  const rawTab = (params.get("tab") ?? "").trim().toLowerCase();
  if (rawTab === "templates" || rawTab === "schedules" || rawTab === "runs") {
    return rawTab;
  }
  return null;
}

