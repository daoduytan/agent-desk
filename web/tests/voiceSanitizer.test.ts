import test from "node:test";
import assert from "node:assert/strict";
import {
  buildCommandConfirmation,
  buildCompletionAnnouncement,
  buildCompletionCountAnnouncement,
  buildErrorAnnouncement,
  buildPermissionAnnouncement,
  sanitizeForSpeech,
  splitSpeechChunks,
} from "../src/lib/voiceSanitizer.ts";
import type { PendingPermissionInfo } from "../src/types.ts";

test("sanitizeForSpeech strips code blocks with localized fallback and preserves snake_case", () => {
  const codeOnly = "```ts\nconst x = 1;\n```";
  assert.equal(
    sanitizeForSpeech(codeOnly, { lang: "vi-VN" }),
    "Agent đã gửi đoạn mã trên màn hình."
  );
  assert.equal(
    sanitizeForSpeech(codeOnly, { lang: "en-US" }),
    "The agent sent code on screen."
  );

  const rich =
    "## Xong\n- Sửa `src/lib/voice_engine.ts` giữ `snake_case_id`.\nXem [doc](https://example.com) https://foo.bar\n|a|b|\n|---|---|\n<div>ok</div>";
  const out = sanitizeForSpeech(rich, { lang: "vi-VN" });
  assert.ok(!out.includes("https://"));
  assert.ok(!out.includes("src/lib/"));
  assert.ok(out.includes("voice_engine.ts"));
  assert.ok(out.includes("snake_case_id"));
  assert.ok(out.includes("doc"));
  assert.ok(!out.includes("<div>"));
  assert.ok(!out.includes("|"));
});

test("sanitizeForSpeech truncates at sentence boundary and splitSpeechChunks respects limit", () => {
  const text = "Câu một ngắn. Câu hai dài hơn rất nhiều để kiểm tra cắt đoạn.";
  assert.equal(
    sanitizeForSpeech(text, { maxChars: 20, lang: "vi-VN", appendMoreCue: true }),
    "Câu một ngắn. Chi tiết xem thêm trên màn hình."
  );
  assert.equal(
    sanitizeForSpeech(text, { maxChars: 20, lang: "vi-VN", appendMoreCue: false }),
    "Câu một ngắn."
  );

  const chunks = splitSpeechChunks(
    "Đoạn một có nội dung khá dài để kiểm tra chia nhỏ. Đoạn hai cũng có nhiều chữ hơn mức tối đa.",
    55
  );
  assert.ok(chunks.length >= 2);
  assert.ok(chunks.every((c) => c.length <= 55));
});

test("completion, count, permission, error, and confirmation announcements", () => {
  assert.equal(
    buildCompletionAnnouncement(
      { projectName: "agent-desk", summary: "ok" },
      { content: "Đã sửa 5 file." },
      "vi-VN",
      "short"
    ),
    "Dự án agent desk đã xong."
  );

  const brief = buildCompletionAnnouncement(
    { projectName: "agent-desk", summary: "ok" },
    { content: "Đã sửa 5 file và kiểm tra xong." },
    "vi-VN",
    "brief"
  );
  assert.equal(brief, "Dự án agent desk đã xong. Đã sửa 5 file và kiểm tra xong.");

  assert.equal(
    buildCompletionCountAnnouncement(1, "vi-VN", ["Project"]),
    "Có 1 phiên đã xong."
  );
  assert.equal(
    buildCompletionCountAnnouncement(2, "vi-VN", ["api-core", "web-app"]),
    "Dự án api core và web app đã xong."
  );
  assert.equal(
    buildCompletionCountAnnouncement(3, "en-US", ["a", "b", "c"]),
    "3 sessions have finished in a, b, and other projects."
  );

  const qPerm: PendingPermissionInfo = {
    id: "p1",
    sessionId: "s1",
    toolName: "ask_question",
    summary: "Question",
    argsJson: "{}",
    createdAt: 0,
    questions: [
      {
        question: "Chọn cách?",
        options: [
          "(Recommended) Cách A",
          "Cách B",
          "Cách C",
          "Cách D",
          "Cách E",
        ],
        isMultiSelect: false,
      },
    ],
  };
  const qText = buildPermissionAnnouncement(qPerm, 0, "vi-VN", "agent-desk");
  assert.ok(qText.includes("Dự án agent desk có câu hỏi:"));
  assert.ok(qText.includes("Phương án 1: Cách A."));
  assert.ok(!qText.includes("Cách E"));
  assert.ok(qText.includes("và các lựa chọn khác trên màn hình."));

  const toolPerm: PendingPermissionInfo = {
    id: "p2",
    sessionId: "s1",
    toolName: "run_command",
    summary: "cargo test",
    argsJson: "{}",
    createdAt: 0,
  };
  assert.equal(
    buildPermissionAnnouncement(toolPerm, 0, "en-US", "agent-desk"),
    "Project agent desk requires approval."
  );
  assert.equal(
    buildErrorAnnouncement({ summary: "timeout", projectName: "agent-desk" }, "vi-VN"),
    "Dự án agent desk đang gặp lỗi: timeout."
  );
  assert.equal(
    buildCommandConfirmation("selected_option", "vi-VN", {
      optionNumber: 2,
      waitForConfirm: true,
    }),
    "Đã chọn phương án 2. Nói gửi để xác nhận."
  );
});
