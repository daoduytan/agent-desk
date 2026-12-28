import {
  countUnicodeChars,
  MAX_AUTOMATION_INTERVAL_MINUTES,
  MAX_AUTOMATION_NAME_CHARS,
  MAX_AUTOMATION_RUN_ATS,
  MAX_AUTOMATION_SKIP_DATE_RANGE_DAYS,
  MAX_AUTOMATION_SKIP_DATES,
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

/**
 * Expands a single YYYY-MM-DD date (when `toRaw` is omitted/empty) or an inclusive
 * range `fromRaw..=toRaw` (max 90 days per add, mirrors `agent-manager`).
 */
export function expandSkipDateRange(
  fromRaw?: string,
  toRaw?: string
): { dates?: string[]; error?: string } {
  const fromParsed = parseSkipDateString(fromRaw);
  if (!fromParsed) {
    return { error: "Please enter a valid start date (YYYY-MM-DD)." };
  }
  const toTrim = String(toRaw ?? "").trim();
  if (!toTrim || toTrim === fromParsed.formatted) {
    return { dates: [fromParsed.formatted] };
  }
  const toParsed = parseSkipDateString(toTrim);
  if (!toParsed) {
    return { error: "Please enter a valid end date (YYYY-MM-DD)." };
  }
  if (fromParsed.formatted > toParsed.formatted) {
    return { error: "End date must be on or after the start date." };
  }
  const out: string[] = [];
  const cursor = new Date(fromParsed.year, fromParsed.month - 1, fromParsed.day);
  while (true) {
    if (out.length >= MAX_AUTOMATION_SKIP_DATE_RANGE_DAYS) {
      return {
        error: `You can add at most ${MAX_AUTOMATION_SKIP_DATE_RANGE_DAYS} days per range.`,
      };
    }
    const formatted = formatLocalDateISO(cursor);
    out.push(formatted);
    if (formatted === toParsed.formatted) {
      break;
    }
    cursor.setDate(cursor.getDate() + 1);
  }
  return { dates: out };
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
  return count > 0 ? ` (skip ${count} day${count === 1 ? "" : "s"})` : "";
}

/**
 * Formats an automation schedule as a concise Vietnamese summary string,
 * e.g. "Hàng ngày · 09:00", "T2, T4, T6 · 08:30", "Mỗi 60 phút",
 * "Một lần · 18/12/2026 14:00" with "(+N khung giờ)" / "(bỏ qua N ngày)" hints.
 */
export function formatAutomationSchedule(
  schedule?: AutomationSchedule | null
): string {
  if (!schedule) return "Unscheduled";
  const skipSuffix = formatSkipSuffix(schedule);
  switch (schedule.kind) {
    case "daily": {
      const slots = getEffectiveTimesOfDay(schedule);
      const timeText = formatTimeList(slots, schedule.timeOfDay);
      return `Daily · ${timeText}${skipSuffix}`;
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
        labels.length > 0 ? `${labels.join(", ")} · ${timeText}` : `Weekly · ${timeText}`;
      return `${base}${skipSuffix}`;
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
          ? `Monthly (day ${daysLabel}) · ${timeText}`
          : `Monthly · ${timeText}`;
      return `${base}${skipSuffix}`;
    }
    case "interval": {
      const mins = Number(schedule.intervalMinutes ?? 0);
      if (!Number.isInteger(mins) || mins < 1) {
        return `Interval${skipSuffix}`;
      }
      const base =
        mins >= 60 && mins % 60 === 0
          ? `Every ${mins / 60}h`
          : `Every ${mins}m`;
      return `${base}${skipSuffix}`;
    }
    case "once": {
      const runAts = getEffectiveRunAts(schedule);
      if (runAts.length === 0) {
        return "Once";
      }
      const firstLabel = formatAutomationDateTime(runAts[0]);
      if (runAts.length === 1) {
        return `Once · ${firstLabel}`;
      }
      return `Once · ${firstLabel} (+${runAts.length - 1} more)`;
    }
    default:
      return "Unscheduled";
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
  onceDateTimeInputs?: readonly string[];
  timeOfDay?: string;
  timesOfDay?: readonly string[];
  weekdays?: readonly number[];
  daysOfMonth?: readonly number[];
  intervalMinutes?: number;
  skipWeekdays?: readonly number[];
  skipDates?: readonly string[];
}

function parseTimeSlotList(
  timesOfDay?: readonly string[],
  singleTime?: string
): { times?: string[]; error?: string } {
  const rawList =
    timesOfDay && timesOfDay.length > 0
      ? timesOfDay
      : singleTime !== undefined
        ? [singleTime]
        : [];
  if (rawList.length === 0) {
    return { error: "Please enter a valid time (HH:MM)." };
  }
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of rawList) {
    const parsed = parseAutomationTimeOfDay(raw);
    if (!parsed) {
      return { error: "Please enter a valid time (HH:MM)." };
    }
    if (!seen.has(parsed.formatted)) {
      seen.add(parsed.formatted);
      out.push(parsed.formatted);
    }
  }
  if (out.length > MAX_AUTOMATION_TIMES_OF_DAY) {
    return { error: `Maximum of ${MAX_AUTOMATION_TIMES_OF_DAY} times per day.` };
  }
  out.sort();
  return { times: out };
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
  const allowSkipWeekdays =
    params.kind === "daily" ||
    params.kind === "monthly" ||
    params.kind === "interval";
  const cleanSkipWeekdays = allowSkipWeekdays
    ? Array.from(
        new Set(
          (params.skipWeekdays ?? []).filter(
            (d) => Number.isInteger(d) && d >= 0 && d <= 6
          )
        )
      ).sort((a, b) => a - b)
    : [];
  if (cleanSkipWeekdays.length >= MAX_AUTOMATION_SKIP_WEEKDAYS) {
    return { error: "Cannot skip all 7 days of the week." };
  }
  const allowSkipDates = params.kind !== "once";
  const cleanSkipDates = allowSkipDates
    ? Array.from(
        new Set(
          (params.skipDates ?? [])
            .map((d) => parseSkipDateString(d)?.formatted ?? "")
            .filter(Boolean)
        )
      ).sort()
    : [];
  if (cleanSkipDates.length > MAX_AUTOMATION_SKIP_DATES) {
    return { error: `Maximum of ${MAX_AUTOMATION_SKIP_DATES} skip dates total.` };
  }
  const skipFields: Partial<AutomationSchedule> = {
    ...(cleanSkipWeekdays.length > 0 ? { skipWeekdays: cleanSkipWeekdays } : {}),
    ...(cleanSkipDates.length > 0 ? { skipDates: cleanSkipDates } : {}),
  };

  switch (params.kind) {
    case "daily": {
      const parsed = parseTimeSlotList(params.timesOfDay, params.timeOfDay);
      if (parsed.error || !parsed.times) {
        return { error: parsed.error };
      }
      return {
        schedule: {
          kind: "daily",
          timeOfDay: parsed.times[0],
          ...(parsed.times.length > 1 ? { timesOfDay: parsed.times } : {}),
          ...skipFields,
        },
      };
    }
    case "weekly": {
      const parsed = parseTimeSlotList(params.timesOfDay, params.timeOfDay);
      if (parsed.error || !parsed.times) {
        return { error: parsed.error };
      }
      if (cleanWeekdays.length === 0) {
        return { error: "Please select at least one day of the week." };
      }
      return {
        schedule: {
          kind: "weekly",
          timeOfDay: parsed.times[0],
          ...(parsed.times.length > 1 ? { timesOfDay: parsed.times } : {}),
          weekdays: cleanWeekdays,
          ...skipFields,
        },
      };
    }
    case "monthly": {
      const parsed = parseTimeSlotList(params.timesOfDay, params.timeOfDay);
      if (parsed.error || !parsed.times) {
        return { error: parsed.error };
      }
      if (cleanDays.length === 0) {
        return { error: "Please select at least one day of the month." };
      }
      return {
        schedule: {
          kind: "monthly",
          timeOfDay: parsed.times[0],
          ...(parsed.times.length > 1 ? { timesOfDay: parsed.times } : {}),
          daysOfMonth: cleanDays,
          ...skipFields,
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
          error: `Interval must be between 1 and ${MAX_AUTOMATION_INTERVAL_MINUTES.toLocaleString("en-US")} minutes.`,
        };
      }
      return {
        schedule: { kind: "interval", intervalMinutes: mins, ...skipFields },
      };
    }
    case "once": {
      const rawInputs =
        params.onceDateTimeInputs && params.onceDateTimeInputs.length > 0
          ? params.onceDateTimeInputs
          : params.onceDateTimeInput !== undefined
            ? [params.onceDateTimeInput]
            : [];
      if (rawInputs.length === 0) {
        return { error: "Please choose a valid date and time for the one-time schedule." };
      }
      const seenSec = new Set<number>();
      const runAts: number[] = [];
      for (const raw of rawInputs) {
        const ms = localDateTimeInputToMs(raw);
        if (ms === null) {
          return { error: "Please choose a valid date and time for the one-time schedule." };
        }
        const secMs = Math.floor(ms / 1000) * 1000;
        if (!seenSec.has(secMs)) {
          seenSec.add(secMs);
          runAts.push(secMs);
        }
      }
      if (runAts.length > MAX_AUTOMATION_RUN_ATS) {
        return {
          error: `Maximum of ${MAX_AUTOMATION_RUN_ATS} timestamps for a one-time schedule.`,
        };
      }
      runAts.sort((a, b) => a - b);
      return {
        schedule: { kind: "once", runAt: runAts[0], runAts },
      };
    }
    default:
      return { error: "Invalid schedule type." };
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
function buildAutomationJobPayloadInternal(
  params: BuildAutomationPayloadParams,
  preserveLegacyAdvanced: boolean
): BuildAutomationPayloadResult {
  const cleanName = params.name.trim();
  if (!cleanName) {
    return { error: "Please enter an automation name." };
  }
  if (cleanName.includes("\0")) {
    return { error: "Automation name must not contain NUL characters." };
  }
  if (countUnicodeChars(cleanName) > MAX_AUTOMATION_NAME_CHARS) {
    return {
      error: `Automation name must be at most ${MAX_AUTOMATION_NAME_CHARS} characters.`,
    };
  }

  const schedule = params.schedule;
  if (!schedule || !schedule.kind) {
    return { error: "Invalid schedule configuration." };
  }

  const action = params.action;
  if (!action || !action.kind) {
    return { error: "Invalid automation action." };
  }

  const cleanAction: AutomationAction = { ...action };
  if (action.kind === "session") {
    const prompt = String(action.prompt ?? "").trim();
    if (!prompt) {
      return { error: "Please enter a prompt for the session." };
    }
    cleanAction.prompt = prompt;
    const mode: AutomationSessionMode =
      action.sessionMode === "existing" ? "existing" : "new";
    cleanAction.sessionMode = mode;
    if (mode === "existing") {
      const sid = String(action.sessionId ?? "").trim();
      if (!sid) {
        return { error: "Please select a target session for this schedule." };
      }
      cleanAction.sessionId = sid;
    } else {
      const ws = String(action.workspacePath ?? "").trim();
      if (!ws) {
        return { error: "Please select a project for the new session." };
      }
      cleanAction.workspacePath = ws;
    }
  } else {
    const templateId = String(action.templateId ?? "").trim();
    if (!templateId) {
      return { error: "Please select a workflow template to run." };
    }
    cleanAction.templateId = templateId;
    const ws = String(action.workspacePath ?? "").trim();
    if (!ws) {
      return { error: "Please select a project for the workflow." };
    }
    cleanAction.workspacePath = ws;
  }

  // A `once` schedule that is already fully elapsed cannot be enabled.
  if (params.enabled && schedule.kind === "once") {
    const nowMs = params.nowMs ?? Date.now();
    const runAts = getEffectiveRunAts(schedule);
    if (runAts.length === 0 || runAts.every((ms) => ms <= nowMs)) {
      return {
        error: "One-time schedule must have at least one timestamp in the future.",
      };
    }
  }

  const finalSchedule = preserveLegacyAdvanced
    ? mergeAutomationScheduleAdvancedFields(schedule, params.job?.schedule ?? null)
    : { ...schedule };

  // Legacy 4D-1 path carried over unedited follow-up chains; 4D-2 sends exact edited fields.
  const prevAction = preserveLegacyAdvanced ? params.job?.action : undefined;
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
      schedule: finalSchedule,
      action: cleanAction,
    };
    return { patch };
  }

  const input: AutomationJobInput = {
    name: cleanName,
    enabled: params.enabled,
    autoApprove: params.autoApprove,
    triggerKind: "schedule",
    schedule: finalSchedule,
    action: cleanAction,
    ...titleTs,
  };
  return { input };
}

/**
 * Builds the create/update payload using the exact edited schedule and action
 * fields (allowing users to clear previously saved advanced fields in 4D-2).
 */
export function buildAutomationJobPayload(
  params: BuildAutomationPayloadParams
): BuildAutomationPayloadResult {
  return buildAutomationJobPayloadInternal(params, false);
}

/** Legacy 4D-1 helper retained for existing preservation tests. */
export function buildAutomationJobPayloadPreservingAdvanced(
  params: BuildAutomationPayloadParams
): BuildAutomationPayloadResult {
  return buildAutomationJobPayloadInternal(params, true);
}

/** Builds a concise Vietnamese execution-chain preview string when follow-ups exist. */
export function formatFollowUpChainPreview(
  primaryLabel: string,
  followUpTemplateIds: readonly string[],
  followUpTemplateNames: readonly string[],
  templates: readonly { id: string; name?: string }[],
  followUpStepsCount: number
): string {
  const cleanIds = followUpTemplateIds.map((id) => id.trim()).filter(Boolean);
  if (cleanIds.length === 0 && followUpStepsCount <= 0) {
    return "";
  }
  const byId = new Map<string, string>();
  for (const tpl of templates) {
    const label = String(tpl.name ?? "").trim();
    if (tpl.id && label) {
      byId.set(tpl.id, label);
    }
  }
  const parts = [primaryLabel.trim() || "Primary step"];
  for (let i = 0; i < followUpTemplateIds.length; i++) {
    const id = followUpTemplateIds[i].trim();
    if (!id) continue;
    const label = byId.get(id) || String(followUpTemplateNames[i] ?? "").trim() || id;
    parts.push(label);
  }
  if (followUpStepsCount > 0) {
    parts.push(`+${followUpStepsCount} custom step${followUpStepsCount === 1 ? "" : "s"}`);
  }
  return `Run chain: ${parts.join(" → ")}`;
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
      return "Dispatching";
    case "triggered":
      return "Triggered";
    case "skipped":
      return "Skipped";
    case "failed":
      return "Failed";
    default:
      return String(status ?? "");
  }
}

export function automationRunTriggerLabel(
  source: AutomationTriggerSource | string | null | undefined
): string {
  return source === "manual" ? "Manual" : "Scheduled";
}

export function automationSessionModeLabel(
  mode?: AutomationSessionMode | string | null
): string {
  return mode === "existing" ? "Existing session" : "New session";
}

export function automationActionKindLabel(
  kind?: AutomationActionKind | string | null
): string {
  return kind === "workflow" ? "Workflow" : "Session";
}

/** "Chạy tới DD/MM/YYYY HH:MM" style label for a job card. */
export function formatAutomationNextRunLabel(
  job: AutomationJob,
  now: Date = new Date()
): string {
  if (!job.enabled) {
    return "Disabled";
  }
  const nextMs = job.nextRunAt;
  if (typeof nextMs === "number" && Number.isFinite(nextMs) && nextMs > 0) {
    const formatted = formatAutomationDateTime(nextMs);
    if (formatted) {
      return `Next run ${formatted}`;
    }
  }
  const preview = computeNextAutomationPreview(job.schedule, now);
  if (preview) {
    return `Next run ${formatAutomationDateTime(preview.getTime())}`;
  }
  return "No upcoming run";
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

