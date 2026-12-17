import test from "node:test";
import assert from "node:assert/strict";
import {
  automationRunStatusLabel,
  automationRunTriggerLabel,
  automationSessionModeLabel,
  buildAutomationJobPayload,
  buildAutomationJobPayloadPreservingAdvanced,
  buildAutomationSchedule,
  computeNextAutomationPreview,
  expandSkipDateRange,
  formatAutomationDateTime,
  formatAutomationSchedule,
  formatFollowUpChainPreview,
  hasEnabledAutomation,
  hasPreservedAutomationAdvancedFields,
  mergeAutomationScheduleAdvancedFields,
  parseAutomationDaysOfMonthInput,
  parseWorkflowHashTab,
} from "../src/lib/automations.ts";
import type {
  AutomationAction,
  AutomationJob,
  AutomationSchedule,
} from "../src/types.ts";

function at(
  year: number,
  month: number,
  day: number,
  hour = 0,
  minute = 0,
  second = 0,
  ms = 0
): Date {
  return new Date(year, month - 1, day, hour, minute, second, ms);
}

function makeSchedule(
  overrides: Partial<AutomationSchedule> = {}
): AutomationSchedule {
  return { kind: "daily", timeOfDay: "08:00", ...overrides };
}

function makeAction(overrides: Partial<AutomationAction> = {}): AutomationAction {
  return {
    kind: "session",
    sessionMode: "new",
    workspacePath: "/tmp/repo",
    projectName: "repo",
    prompt: "Kiểm tra PR",
    ...overrides,
  };
}

function makeJob(overrides: Partial<AutomationJob> = {}): AutomationJob {
  return {
    id: "aut-1",
    name: "Morning Review",
    enabled: true,
    autoApprove: false,
    triggerKind: "schedule",
    schedule: makeSchedule(),
    action: makeAction(),
    createdAt: 1700000000000,
    updatedAt: 1700000001000,
    ...overrides,
  };
}

test("formatAutomationSchedule renders all 5 kinds in Vietnamese with advanced hints", () => {
  assert.equal(
    formatAutomationSchedule(makeSchedule({ timeOfDay: "09:00" })),
    "Hàng ngày · 09:00"
  );
  assert.equal(
    formatAutomationSchedule(
      makeSchedule({ kind: "weekly", timeOfDay: "08:30", weekdays: [5, 1, 3] })
    ),
    "T2, T4, T6 · 08:30"
  );
  assert.equal(
    formatAutomationSchedule(
      makeSchedule({
        kind: "monthly",
        timeOfDay: "07:00",
        daysOfMonth: [15, 1],
      })
    ),
    "Hàng tháng (ngày 1, 15) · 07:00"
  );
  assert.equal(
    formatAutomationSchedule({ kind: "interval", intervalMinutes: 60 }),
    "Mỗi 1 giờ"
  );
  assert.equal(
    formatAutomationSchedule({ kind: "interval", intervalMinutes: 90 }),
    "Mỗi 90 phút"
  );

  const onceMs = at(2026, 12, 18, 14, 0).getTime();
  assert.equal(
    formatAutomationSchedule({ kind: "once", runAt: onceMs }),
    "Một lần · 18/12/2026 14:00"
  );
  assert.equal(
    formatAutomationSchedule({ kind: "once" }),
    "Một lần"
  );

  // Advanced fields hints (no duplicate +N khung giờ when slots are already listed).
  assert.equal(
    formatAutomationSchedule(
      makeSchedule({
        timeOfDay: "08:00",
        timesOfDay: ["08:00", "18:00"],
      })
    ),
    "Hàng ngày · 08:00, 18:00"
  );
  assert.equal(
    formatAutomationSchedule(
      makeSchedule({
        timeOfDay: "08:00",
        timesOfDay: ["08:00", "09:00", "10:00", "11:00", "12:00"],
      })
    ),
    "Hàng ngày · 08:00, 09:00, 10:00 +2"
  );
  assert.equal(
    formatAutomationSchedule(
      makeSchedule({
        timeOfDay: "09:00",
        skipWeekdays: [0],
        skipDates: ["2026-12-25"],
      })
    ),
    "Hàng ngày · 09:00 (bỏ qua 2 ngày)"
  );
  assert.equal(
    formatAutomationSchedule(makeSchedule({ kind: "unknown" as never })),
    "Chưa lên lịch"
  );
});

test("computeNextAutomationPreview mirrors scheduler semantics for all kinds", () => {
  // once: first future runAt wins.
  const past = at(2026, 1, 1, 9, 0).getTime();
  const future = at(2027, 1, 1, 9, 0).getTime();
  const now = at(2026, 12, 17, 10, 0);
  assert.equal(
    computeNextAutomationPreview(
      { kind: "once", runAt: past, runAts: [past, future] },
      now
    )?.getTime(),
    future
  );
  assert.equal(
    computeNextAutomationPreview({ kind: "once", runAt: past }, now),
    null
  );

  // daily: same-day slot when still ahead, otherwise next day.
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ timeOfDay: "09:00" }),
      now
    )?.getTime(),
    at(2026, 12, 18, 9, 0).getTime()
  );
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ timeOfDay: "11:00" }),
      now
    )?.getTime(),
    at(2026, 12, 17, 11, 0).getTime()
  );

  // weekly: only configured weekdays.
  // 2026-12-17 is a Thursday (getDay() === 4); Friday is 5.
  assert.equal(now.getDay(), 4);
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ kind: "weekly", timeOfDay: "08:00", weekdays: [5] }),
      now
    )?.getTime(),
    at(2026, 12, 18, 8, 0).getTime()
  );
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ kind: "weekly", timeOfDay: "23:00", weekdays: [4] }),
      now
    )?.getTime(),
    at(2026, 12, 17, 23, 0).getTime()
  );
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ kind: "weekly", timeOfDay: "08:00", weekdays: [] }),
      now
    ),
    null
  );

  // monthly: day 31 skips February entirely.
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({
        kind: "monthly",
        timeOfDay: "09:00",
        daysOfMonth: [31],
      }),
      at(2026, 2, 1, 0, 0)
    )?.getTime(),
    at(2026, 3, 31, 9, 0).getTime()
  );
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({
        kind: "monthly",
        timeOfDay: "09:00",
        daysOfMonth: [31],
      }),
      at(2026, 1, 15, 10, 0)
    )?.getTime(),
    at(2026, 1, 31, 9, 0).getTime()
  );

  // interval: truncate to second boundary then add interval.
  assert.equal(
    computeNextAutomationPreview(
      { kind: "interval", intervalMinutes: 60 },
      at(2026, 1, 1, 10, 30, 45, 500)
    )?.getTime(),
    at(2026, 1, 1, 11, 30, 45).getTime()
  );

  // skipWeekdays pushes daily to the next allowed day.
  // now = Thu 2026-12-17 10:00 → Thu 09:00 already past, Fri 12-18 skipped.
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ timeOfDay: "09:00", skipWeekdays: [5] }),
      at(2026, 12, 17, 10, 0)
    )?.getTime(),
    at(2026, 12, 19, 9, 0).getTime()
  );

  // skipDates skips the exact calendar day.
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({ timeOfDay: "09:00", skipDates: ["2026-12-18"] }),
      at(2026, 12, 17, 10, 0)
    )?.getTime(),
    at(2026, 12, 19, 9, 0).getTime()
  );

  // Multiple timesOfDay picks earliest future slot.
  assert.equal(
    computeNextAutomationPreview(
      makeSchedule({
        timeOfDay: "08:00",
        timesOfDay: ["08:00", "18:00"],
      }),
      now
    )?.getTime(),
    at(2026, 12, 17, 18, 0).getTime()
  );
});

test("buildAutomationSchedule validates the 5 kinds and normalizes arrays", () => {
  assert.deepEqual(
    buildAutomationSchedule({
      kind: "daily",
      timeOfDay: " 09:30 ",
    }),
    {
      schedule: { kind: "daily", timeOfDay: "09:30" },
    }
  );
  assert.match(
    buildAutomationSchedule({ kind: "daily", timeOfDay: "25:00" }).error ?? "",
    /HH:MM|giờ/i
  );
  assert.match(
    buildAutomationSchedule({ kind: "weekly", timeOfDay: "08:00", weekdays: [] })
      .error ?? "",
    /thứ/i
  );
  assert.match(
    buildAutomationSchedule({
      kind: "monthly",
      timeOfDay: "08:00",
      daysOfMonth: [],
    }).error ?? "",
    /ngày/i
  );
  assert.match(
    buildAutomationSchedule({ kind: "interval", intervalMinutes: 0 }).error ?? "",
    /phút/i
  );
  assert.match(
    buildAutomationSchedule({ kind: "interval", intervalMinutes: 43201 })
      .error ?? "",
    /43\.200|43200|phút/i
  );
  assert.match(
    buildAutomationSchedule({ kind: "once", onceDateTimeInput: "not-a-date" })
      .error ?? "",
    /ngày giờ|thời gian/i
  );

  const onceRes = buildAutomationSchedule({
    kind: "once",
    onceDateTimeInput: "2026-12-18T14:30",
  });
  assert.equal(onceRes.error, undefined);
  assert.equal(onceRes.schedule?.kind, "once");
  assert.equal(
    onceRes.schedule?.runAt,
    at(2026, 12, 18, 14, 30).getTime()
  );

  const weeklyRes = buildAutomationSchedule({
    kind: "weekly",
    timeOfDay: "08:00",
    weekdays: [5, 1, 1, 3],
  });
  assert.deepEqual(weeklyRes.schedule?.weekdays, [1, 3, 5]);
});

test("parseAutomationDaysOfMonthInput parses comma lists and clamps invalid values", () => {
  assert.deepEqual(parseAutomationDaysOfMonthInput("1, 15, 31"), [1, 15, 31]);
  assert.deepEqual(parseAutomationDaysOfMonthInput("15,1,15"), [1, 15]);
  assert.deepEqual(parseAutomationDaysOfMonthInput("0, 32, abc, -3"), []);
  assert.deepEqual(parseAutomationDaysOfMonthInput(""), []);
});

test("mergeAutomationScheduleAdvancedFields preserves extras only when kind is unchanged", () => {
  const original = makeSchedule({
    timeOfDay: "08:00",
    timesOfDay: ["08:00", "18:00"],
    skipWeekdays: [0],
    skipDates: ["2026-12-25"],
  });

  const merged = mergeAutomationScheduleAdvancedFields(
    { kind: "daily", timeOfDay: "09:00" },
    original
  );
  assert.equal(merged.kind, "daily");
  assert.equal(merged.timeOfDay, "09:00");
  assert.deepEqual(merged.timesOfDay, ["09:00", "18:00"]);
  assert.deepEqual(merged.skipWeekdays, [0]);
  assert.deepEqual(merged.skipDates, ["2026-12-25"]);

  // Changing the primary slot drops the old primary but keeps extra slots.
  const merged2 = mergeAutomationScheduleAdvancedFields(
    { kind: "daily", timeOfDay: "07:00" },
    original
  );
  assert.deepEqual(merged2.timesOfDay, ["07:00", "18:00"]);

  // Kind change discards all advanced schedule fields.
  const kindChanged = mergeAutomationScheduleAdvancedFields(
    { kind: "weekly", timeOfDay: "09:00", weekdays: [1] },
    original
  );
  assert.equal(kindChanged.timesOfDay, undefined);
  assert.equal(kindChanged.skipWeekdays, undefined);
  assert.equal(kindChanged.skipDates, undefined);

  // No original → form schedule untouched.
  const fresh = mergeAutomationScheduleAdvancedFields(
    { kind: "daily", timeOfDay: "09:00" },
    null
  );
  assert.deepEqual(fresh, { kind: "daily", timeOfDay: "09:00" });
});

test("buildAutomationJobPayloadPreservingAdvanced pins Review Focus #3 for edits", () => {
  const followUpSteps = [
    {
      kind: "checkpoint" as const,
      title: "Duyệt",
    },
  ];
  const original = makeJob({
    schedule: makeSchedule({
      timeOfDay: "08:00",
      timesOfDay: ["08:00", "18:00"],
      skipWeekdays: [6],
      skipDates: ["2026-12-31"],
    }),
    action: makeAction({
      followUpTemplateIds: ["wft-1", "wft-2"],
      followUpTemplateNames: ["Flow A", "Flow B"],
      followUpSteps,
    }),
  });

  const res = buildAutomationJobPayloadPreservingAdvanced({
    job: original,
    name: "  Morning Review  ",
    enabled: false,
    autoApprove: true,
    titleTimestamp: false,
    schedule: { kind: "daily", timeOfDay: "09:00" },
    action: makeAction({ prompt: "Prompt mới" }),
    nowMs: at(2026, 12, 17, 10, 0).getTime(),
  });

  assert.equal(res.error, undefined);
  assert.equal(res.input, undefined);
  const patch = res.patch;
  assert.ok(patch);
  assert.equal(patch.name, "Morning Review");
  assert.equal(patch.enabled, false);
  assert.equal(patch.autoApprove, true);
  assert.equal(patch.titleTimestamp, false);

  // Advanced schedule fields preserved (primary slot updated, extras kept).
  assert.equal(patch.schedule?.kind, "daily");
  assert.equal(patch.schedule?.timeOfDay, "09:00");
  assert.deepEqual(patch.schedule?.timesOfDay, ["09:00", "18:00"]);
  assert.deepEqual(patch.schedule?.skipWeekdays, [6]);
  assert.deepEqual(patch.schedule?.skipDates, ["2026-12-31"]);

  // Follow-up chains always preserved verbatim on the action.
  assert.deepEqual(patch.action?.followUpTemplateIds, ["wft-1", "wft-2"]);
  assert.deepEqual(patch.action?.followUpTemplateNames, ["Flow A", "Flow B"]);
  assert.deepEqual(patch.action?.followUpSteps, followUpSteps);
  assert.equal(patch.action?.prompt, "Prompt mới");
});

test("buildAutomationJobPayloadPreservingAdvanced drops schedule extras on kind change but keeps follow-ups", () => {
  const original = makeJob({
    schedule: makeSchedule({
      timeOfDay: "08:00",
      timesOfDay: ["08:00", "18:00"],
      skipDates: ["2026-12-25"],
    }),
    action: makeAction({
      followUpTemplateIds: ["wft-9"],
      followUpTemplateNames: ["Flow Z"],
    }),
  });

  const res = buildAutomationJobPayloadPreservingAdvanced({
    job: original,
    name: "Job",
    enabled: true,
    autoApprove: false,
    schedule: { kind: "interval", intervalMinutes: 30 },
    action: makeAction(),
    nowMs: at(2026, 12, 17, 10, 0).getTime(),
  });

  assert.equal(res.error, undefined);
  assert.equal(res.patch?.schedule?.kind, "interval");
  assert.equal(res.patch?.schedule?.timesOfDay, undefined);
  assert.equal(res.patch?.schedule?.skipDates, undefined);
  assert.deepEqual(res.patch?.action?.followUpTemplateIds, ["wft-9"]);
});

test("buildAutomationJobPayloadPreservingAdvanced validates name and action", () => {
  const missingName = buildAutomationJobPayloadPreservingAdvanced({
    name: "   ",
    enabled: true,
    autoApprove: false,
    schedule: makeSchedule(),
    action: makeAction(),
  });
  assert.match(missingName.error ?? "", /tên/i);

  const missingPrompt = buildAutomationJobPayloadPreservingAdvanced({
    name: "Job",
    enabled: true,
    autoApprove: false,
    schedule: makeSchedule(),
    action: makeAction({ prompt: "  " }),
  });
  assert.match(missingPrompt.error ?? "", /prompt/i);

  const existingNoSession = buildAutomationJobPayloadPreservingAdvanced({
    name: "Job",
    enabled: true,
    autoApprove: false,
    schedule: makeSchedule(),
    action: makeAction({ sessionMode: "existing", sessionId: " " }),
  });
  assert.match(existingNoSession.error ?? "", /phiên/i);

  const workflowNoTemplate = buildAutomationJobPayloadPreservingAdvanced({
    name: "Job",
    enabled: true,
    autoApprove: false,
    schedule: makeSchedule(),
    action: makeAction({ kind: "workflow", templateId: "" }),
  });
  assert.match(workflowNoTemplate.error ?? "", /template/i);

  // Create path returns AutomationJobInput with triggerKind "schedule".
  const created = buildAutomationJobPayloadPreservingAdvanced({
    name: "Job",
    enabled: true,
    autoApprove: true,
    titleTimestamp: false,
    schedule: makeSchedule(),
    action: makeAction(),
  });
  assert.equal(created.error, undefined);
  assert.equal(created.patch, undefined);
  assert.equal(created.input?.triggerKind, "schedule");
  assert.equal(created.input?.autoApprove, true);
  assert.equal(created.input?.titleTimestamp, false);
  assert.equal(created.input?.schedule.kind, "daily");
});

test("hasPreservedAutomationAdvancedFields detects 4D-2-only configuration", () => {
  assert.equal(hasPreservedAutomationAdvancedFields(makeJob()), false);
  assert.equal(
    hasPreservedAutomationAdvancedFields(
      makeJob({
        schedule: makeSchedule({
          timesOfDay: ["08:00", "18:00"],
        }),
      })
    ),
    true
  );
  assert.equal(
    hasPreservedAutomationAdvancedFields(
      makeJob({
        schedule: makeSchedule({ skipWeekdays: [0], skipDates: ["2026-01-01"] }),
      })
    ),
    true
  );
  assert.equal(
    hasPreservedAutomationAdvancedFields(
      makeJob({
        action: makeAction({ followUpTemplateIds: ["wft-1"] }),
      })
    ),
    true
  );
  assert.equal(
    hasPreservedAutomationAdvancedFields(
      makeJob({
        action: makeAction({
          followUpSteps: [{ kind: "checkpoint", title: "Duyệt" }],
        }),
      })
    ),
    true
  );
});

test("hasEnabledAutomation and label helpers cover UI states", () => {
  assert.equal(hasEnabledAutomation([]), false);
  assert.equal(hasEnabledAutomation(undefined), false);
  assert.equal(hasEnabledAutomation([makeJob({ enabled: false })]), false);
  assert.equal(hasEnabledAutomation([makeJob({ enabled: true })]), true);

  assert.equal(automationRunStatusLabel("dispatching"), "Đang xử lý");
  assert.equal(automationRunStatusLabel("triggered"), "Đã chạy");
  assert.equal(automationRunStatusLabel("skipped"), "Đã bỏ qua");
  assert.equal(automationRunStatusLabel("failed"), "Thất bại");
  assert.equal(automationRunTriggerLabel("manual"), "Thủ công");
  assert.equal(automationRunTriggerLabel("schedule"), "Định kỳ");
  assert.equal(automationSessionModeLabel("existing"), "Phiên có sẵn");
  assert.equal(automationSessionModeLabel("new"), "Phiên mới");
});

test("formatAutomationDateTime renders DD/MM/YYYY HH:MM in local time", () => {
  assert.equal(
    formatAutomationDateTime(at(2026, 12, 18, 14, 5).getTime()),
    "18/12/2026 14:05"
  );
  assert.equal(formatAutomationDateTime(0), "");
  assert.equal(formatAutomationDateTime(undefined), "");
});

test("parseWorkflowHashTab extracts schedules tab from push deep links", () => {
  assert.equal(parseWorkflowHashTab("#/workflows?tab=schedules"), "schedules");
  assert.equal(parseWorkflowHashTab("#/workflows?tab=templates"), "templates");
  assert.equal(parseWorkflowHashTab("#/workflows?tab=runs"), "runs");
  assert.equal(parseWorkflowHashTab("#/workflows"), null);
  assert.equal(parseWorkflowHashTab("#/workflows/"), null);
  assert.equal(parseWorkflowHashTab("#/workflows?tab=unknown"), null);
  assert.equal(parseWorkflowHashTab("#/session/sess-1"), null);
  assert.equal(parseWorkflowHashTab(""), null);
});

test("expandSkipDateRange handles single date, year/leap boundaries, and rejects invalid ranges", () => {
  assert.deepEqual(expandSkipDateRange("2026-12-25"), { dates: ["2026-12-25"] });
  assert.deepEqual(expandSkipDateRange("2026-12-30", "2027-01-02"), {
    dates: ["2026-12-30", "2026-12-31", "2027-01-01", "2027-01-02"],
  });
  assert.deepEqual(expandSkipDateRange("2028-02-28", "2028-03-01"), {
    dates: ["2028-02-28", "2028-02-29", "2028-03-01"],
  });
  assert.equal(expandSkipDateRange("2026-01-01", "2026-03-31").dates?.length, 90);
  assert.ok(expandSkipDateRange("2026-01-01", "2026-04-01").error);
  assert.ok(expandSkipDateRange("2026-12-10", "2026-12-05").error);
  assert.ok(expandSkipDateRange("2026-02-30").error);
  assert.ok(expandSkipDateRange("").error);
});

test("buildAutomationSchedule supports multi-times, multi-once, skipWeekdays, and skipDates", () => {
  const daily = buildAutomationSchedule({
    kind: "daily",
    timesOfDay: ["18:00", "08:30", "18:00"],
    skipWeekdays: [6, 0, 6],
    skipDates: ["2026-12-25", "2026-12-24", "2026-12-25"],
  });
  assert.equal(daily.error, undefined);
  assert.deepEqual(daily.schedule, {
    kind: "daily",
    timeOfDay: "08:30",
    timesOfDay: ["08:30", "18:00"],
    skipWeekdays: [0, 6],
    skipDates: ["2026-12-24", "2026-12-25"],
  });

  // All 7 skipWeekdays rejected.
  assert.ok(
    buildAutomationSchedule({
      kind: "daily",
      timesOfDay: ["08:00"],
      skipWeekdays: [0, 1, 2, 3, 4, 5, 6],
    }).error
  );

  // Weekly omits skipWeekdays but keeps skipDates.
  const weekly = buildAutomationSchedule({
    kind: "weekly",
    timesOfDay: ["09:00"],
    weekdays: [1, 3],
    skipWeekdays: [0],
    skipDates: ["2026-12-25"],
  });
  assert.equal(weekly.schedule?.skipWeekdays, undefined);
  assert.deepEqual(weekly.schedule?.skipDates, ["2026-12-25"]);

  // Once supports multiple timestamps sorted & deduped.
  const once = buildAutomationSchedule({
    kind: "once",
    onceDateTimeInputs: ["2026-12-25T14:00", "2026-12-20T09:00", "2026-12-20T09:00"],
    skipDates: ["2026-12-25"],
  });
  assert.equal(once.error, undefined);
  assert.equal(once.schedule?.runAts?.length, 2);
  assert.equal(once.schedule?.runAt, once.schedule?.runAts?.[0]);
  assert.equal(once.schedule?.skipDates, undefined);
});

test("buildAutomationJobPayload allows clearing advanced fields when editing", () => {
  const existing = makeJob({
    schedule: {
      kind: "daily",
      timeOfDay: "08:00",
      timesOfDay: ["08:00", "18:00"],
      skipWeekdays: [0, 6],
      skipDates: ["2026-12-25"],
    },
    action: makeAction({
      followUpTemplateIds: ["wft-1"],
      followUpTemplateNames: ["Old"],
      followUpSteps: [{ id: "", title: "Check", kind: "checkpoint" }],
    }),
  });
  const res = buildAutomationJobPayload({
    job: existing,
    name: "Cleaned",
    enabled: true,
    autoApprove: false,
    titleTimestamp: true,
    schedule: { kind: "daily", timeOfDay: "09:00" },
    action: makeAction({ followUpTemplateIds: [], followUpSteps: [] }),
  });
  assert.equal(res.error, undefined);
  assert.deepEqual(res.patch?.schedule?.skipWeekdays ?? [], []);
  assert.deepEqual(res.patch?.schedule?.skipDates ?? [], []);
  assert.deepEqual(res.patch?.schedule?.timesOfDay ?? [], []);
  assert.deepEqual(res.patch?.action?.followUpTemplateIds ?? [], []);
  assert.deepEqual(res.patch?.action?.followUpSteps ?? [], []);
});

test("formatFollowUpChainPreview builds concise Vietnamese chain summary", () => {
  assert.equal(formatFollowUpChainPreview("Phiên mới", [], [], [], 0), "");
  assert.equal(
    formatFollowUpChainPreview(
      "Review",
      ["wft-1", "wft-deleted"],
      ["Old", "Deleted Name"],
      [{ id: "wft-1", name: "Live Name" }],
      2
    ),
    "Chuỗi chạy: Review → Live Name → Deleted Name → +2 bước tùy chỉnh"
  );
});
