import test from "node:test";
import assert from "node:assert/strict";
import {
  buildAttachmentContentUrl,
  deleteAttachment,
  listWorkspaceFiles,
  uploadAttachment,
} from "../src/api.ts";
import {
  COMPOSER_FILE_ACCEPT,
  extractClipboardFiles,
  formatAttachmentSize,
  getAttachmentDisplayName,
  MAX_IMAGE_ATTACHMENT_BYTES,
  MAX_PROMPT_ATTACHMENTS,
  MAX_TEXT_ATTACHMENT_BYTES,
  validateDeviceFile,
  type ComposerAttachmentItem,
} from "../src/lib/attachments.ts";
import {
  applyFileMentionSelection,
  extractActiveFileMentionQuery,
} from "../src/lib/promptMentions.ts";
import { canSubmitComposer } from "../src/lib/workflows.ts";
import type { PromptAttachment, WorkflowAttachDraft } from "../src/types.ts";

function makeFile(name: string, sizeBytes: number, type: string): File {
  const file = new File(["x"], name, { type });
  Object.defineProperty(file, "size", { value: sizeBytes, configurable: true });
  return file;
}

function readyItem(overrides: Partial<ComposerAttachmentItem> = {}): ComposerAttachmentItem {
  const attachment: PromptAttachment = {
    id: "att-1",
    kind: "upload",
    name: "shot.png",
    relPath: "",
    mimeType: "image/png",
    sizeBytes: 128,
    isImage: true,
  };
  return {
    clientId: "c1",
    status: "ready",
    attachment,
    name: "shot.png",
    isImage: true,
    sizeBytes: 128,
    ...overrides,
  };
}

test("validateDeviceFile accepts raster images up to 10 MiB", () => {
  const png = makeFile("shot.png", MAX_IMAGE_ATTACHMENT_BYTES, "image/png");
  assert.deepEqual(validateDeviceFile(png), {
    valid: true,
    isImage: true,
    mimeType: "image/png",
    sizeBytes: MAX_IMAGE_ATTACHMENT_BYTES,
  });

  const webp = makeFile("mock.webp", 2048, "image/webp");
  const res = validateDeviceFile(webp);
  assert.equal(res.valid, true);
  if (res.valid) {
    assert.equal(res.isImage, true);
    assert.equal(res.mimeType, "image/webp");
  }
});

test("validateDeviceFile treats .svg as text (2 MiB, isImage false)", () => {
  const svg = makeFile("icon.svg", 4096, "image/svg+xml");
  const res = validateDeviceFile(svg);
  assert.deepEqual(res, {
    valid: true,
    isImage: false,
    mimeType: "text/plain; charset=utf-8",
    sizeBytes: 4096,
  });

  const bigSvg = makeFile("big.svg", MAX_TEXT_ATTACHMENT_BYTES + 1, "image/svg+xml");
  const bigRes = validateDeviceFile(bigSvg);
  assert.equal(bigRes.valid, false);
  if (!bigRes.valid) {
    assert.equal(bigRes.isImage, false);
    assert.match(bigRes.error, /2 MiB/);
  }
});

test("validateDeviceFile allows .ts with browser video/mp2t quirk", () => {
  const ts = makeFile("server.ts", MAX_TEXT_ATTACHMENT_BYTES, "video/mp2t");
  const res = validateDeviceFile(ts);
  assert.deepEqual(res, {
    valid: true,
    isImage: false,
    mimeType: "text/plain; charset=utf-8",
    sizeBytes: MAX_TEXT_ATTACHMENT_BYTES,
  });
});

test("validateDeviceFile rejects binary/PDF/TIFF/HEIC/.ds_store", () => {
  const cases: Array<[string, number, string]> = [
    ["doc.pdf", 1024, "application/pdf"],
    ["scan.tiff", 1024, "image/tiff"],
    ["photo.heic", 1024, "image/heic"],
    [".DS_Store", 256, ""],
    ["archive.zip", 1024, "application/zip"],
    ["clip.mp4", 1024, "video/mp4"],
  ];
  for (const [name, size, type] of cases) {
    const res = validateDeviceFile(makeFile(name, size, type));
    assert.equal(res.valid, false, `${name} should be rejected`);
    if (!res.valid) {
      assert.ok(res.error.length > 0);
    }
  }
});

test("validateDeviceFile rejects oversize image and text files", () => {
  const bigPng = makeFile("huge.png", MAX_IMAGE_ATTACHMENT_BYTES + 1, "image/png");
  const pngRes = validateDeviceFile(bigPng);
  assert.equal(pngRes.valid, false);
  if (!pngRes.valid) assert.match(pngRes.error, /10 MiB/);

  const bigLog = makeFile("huge.log", MAX_TEXT_ATTACHMENT_BYTES + 1, "text/plain");
  const logRes = validateDeviceFile(bigLog);
  assert.equal(logRes.valid, false);
  if (!logRes.valid) assert.match(logRes.error, /2 MiB/);
});

test("extractClipboardFiles does not duplicate items and files", () => {
  const shot = makeFile("image.png", 512, "image/png");
  const clipboardData = {
    items: [
      { kind: "string", type: "text/plain", getAsFile: () => null },
      { kind: "file", type: "image/png", getAsFile: () => shot },
    ],
    files: [shot],
  } as unknown as Pick<DataTransfer, "items" | "files">;
  assert.deepEqual(extractClipboardFiles(clipboardData), [shot]);

  const fallback = extractClipboardFiles({
    items: [] as unknown as DataTransferItemList,
    files: [shot] as unknown as FileList,
  });
  assert.deepEqual(fallback, [shot]);

  const textOnly = extractClipboardFiles({
    items: [
      { kind: "string", type: "text/plain", getAsFile: () => null },
    ] as unknown as DataTransferItemList,
    files: [] as unknown as FileList,
  });
  assert.deepEqual(textOnly, []);
  assert.deepEqual(extractClipboardFiles(null), []);
});

test("formatAttachmentSize and getAttachmentDisplayName", () => {
  assert.equal(formatAttachmentSize(512), "512 B");
  assert.equal(formatAttachmentSize(2048), "2.0 KB");
  assert.equal(formatAttachmentSize(15 * 1024), "15 KB");
  assert.equal(formatAttachmentSize(3 * 1024 * 1024), "3.0 MB");
  assert.equal(formatAttachmentSize(undefined), "");

  assert.equal(getAttachmentDisplayName(makeFile("a.png", 1, "image/png")), "a.png");
  assert.equal(getAttachmentDisplayName({ name: "", type: "image/png" }), "clipboard-image.png");
});

test("extractActiveFileMentionQuery handles Vietnamese, email, code blocks, trailing dot", () => {
  const basic = extractActiveFileMentionQuery("xem @src/mai", "xem @src/mai".length);
  assert.ok(basic);
  assert.equal(basic.query, "src/mai");
  assert.equal(basic.start, "xem ".length);
  assert.equal(basic.end, "xem @src/mai".length);

  const vn = extractActiveFileMentionQuery("Hãy đọc @tài_liệu", "Hãy đọc @tài_liệu".length);
  assert.ok(vn);
  assert.equal(vn.query, "tài_liệu");

  const mid = extractActiveFileMentionQuery("Đọc @src/x.rs rồi xem", "Đọc @src/x.rs".length);
  assert.ok(mid);
  assert.equal(mid.query, "src/x.rs");

  // Email exclusion.
  assert.equal(
    extractActiveFileMentionQuery("Liên hệ dev@company.com", "Liên hệ dev@company.com".length),
    null
  );

  // Inline code exclusion.
  const code = "dùng `@foo` ở đây";
  const inner = code.indexOf("@foo") + "@foo".length;
  assert.equal(extractActiveFileMentionQuery(code, inner), null);
  assert.equal(extractActiveFileMentionQuery(code, code.length), null);

  // Fenced code block exclusion.
  const fenced = "trước\n```rust\n@foo\n```\nsau";
  const fInner = fenced.indexOf("@foo") + "@foo".length;
  assert.equal(extractActiveFileMentionQuery(fenced, fInner), null);

  // Trailing dot guard vs dotted path.
  assert.equal(extractActiveFileMentionQuery("xem @file.", "xem @file.".length), null);
  const dotted = extractActiveFileMentionQuery("xem @file.rs", "xem @file.rs".length);
  assert.ok(dotted);
  assert.equal(dotted.query, "file.rs");

  // Mid-token edit.
  const midToken = "abc @file xyz";
  const pos = midToken.indexOf("@file") + 1 + "fi".length;
  assert.equal(extractActiveFileMentionQuery(midToken, pos), null);
});

test("applyFileMentionSelection replaces query and positions cursor after '@relPath '", () => {
  const text = "Xin chào @ma";
  const q = extractActiveFileMentionQuery(text, text.length);
  assert.ok(q);
  const applied = applyFileMentionSelection(text, q, "src/main.rs");
  assert.equal(applied.text, "Xin chào @src/main.rs ");
  assert.equal(applied.cursor, applied.text.length);

  // Existing trailing space preserved (no double space).
  const text2 = "xem @fo bar";
  const q2 = extractActiveFileMentionQuery(text2, "xem @fo".length);
  assert.ok(q2);
  const applied2 = applyFileMentionSelection(text2, q2, "a/b.rs");
  assert.equal(applied2.text, "xem @a/b.rs bar");
  assert.equal(applied2.cursor, "xem @a/b.rs ".length);

  // Vietnamese prefix keeps cursor accurate.
  const text3 = "Đọc @tài";
  const q3 = extractActiveFileMentionQuery(text3, text3.length);
  assert.ok(q3);
  const applied3 = applyFileMentionSelection(text3, q3, "docs/cấu-hình.md");
  assert.equal(applied3.text, "Đọc @docs/cấu-hình.md ");
  assert.equal(applied3.cursor, applied3.text.length);
});

test("buildAttachmentContentUrl builds upload and workspace URLs without token", () => {
  const uploadImg: PromptAttachment = {
    id: "att-123",
    kind: "upload",
    name: "shot.png",
    relPath: "",
    mimeType: "image/png",
    sizeBytes: 100,
    isImage: true,
  };
  assert.equal(
    buildAttachmentContentUrl(uploadImg, {}),
    "/api/attachments/att-123/content"
  );

  const wsImg: PromptAttachment = {
    id: "",
    kind: "workspace",
    name: "logo.png",
    relPath: "assets/logo.png",
    mimeType: "image/png",
    sizeBytes: 50,
    isImage: true,
  };
  const url = buildAttachmentContentUrl(wsImg, { workspacePath: "/work/my repo" });
  assert.ok(url);
  assert.ok(url.startsWith("/api/workspace-files/content?"));
  assert.ok(url.includes("workspacePath=%2Fwork%2Fmy+repo"));
  assert.ok(url.includes("relPath=assets%2Flogo.png"));
  assert.ok(!url.includes("token"));

  const bySession = buildAttachmentContentUrl(wsImg, { sessionId: "s-1" });
  assert.ok(bySession?.includes("sessionId=s-1"));

  const wsCode: PromptAttachment = { ...wsImg, isImage: false, relPath: "a/b.go", name: "b.go" };
  assert.equal(buildAttachmentContentUrl(wsCode, { workspacePath: "/w" }), null);
  assert.equal(
    buildAttachmentContentUrl({ ...uploadImg, id: "" }, {}),
    null
  );
});

test("uploadAttachment posts FormData, deleteAttachment and listWorkspaceFiles hit endpoints", async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const uploaded: PromptAttachment = {
    id: "att-01",
    kind: "upload",
    name: "shot.png",
    relPath: "",
    mimeType: "image/png",
    sizeBytes: 128,
    isImage: true,
  };
  const realFetch = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, init });
    const body =
      url === "/api/attachments"
        ? uploaded
        : url === "/api/attachments/att-01"
          ? { ok: true }
          : {
              files: [
                {
                  relPath: "internal/hub/server.go",
                  name: "server.go",
                  mimeType: "text/plain; charset=utf-8",
                  sizeBytes: 1200,
                  isImage: false,
                },
              ],
              truncated: false,
            };
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  try {
    const file = makeFile("shot.png", 128, "image/png");
    const res = await uploadAttachment(file);
    assert.deepEqual(res, uploaded);
    assert.equal(calls[0].url, "/api/attachments");
    assert.equal(calls[0].init?.method, "POST");
    assert.ok(calls[0].init?.body instanceof FormData);
    assert.equal((calls[0].init?.body as FormData).get("file"), file);
    const headers = new Headers(calls[0].init?.headers);
    assert.equal(headers.get("Content-Type"), null);

    await deleteAttachment("att-01");
    assert.equal(calls[1].url, "/api/attachments/att-01");
    assert.equal(calls[1].init?.method, "DELETE");

    const ws = await listWorkspaceFiles({
      workspacePath: "/work/demo",
      q: "server",
      limit: 20,
    });
    assert.equal(
      calls[2].url,
      "/api/workspace-files?workspacePath=%2Fwork%2Fdemo&q=server&limit=20"
    );
    assert.equal(ws.files.length, 1);
    assert.equal(ws.files[0].relPath, "internal/hub/server.go");
    assert.equal(ws.truncated, false);
  } finally {
    globalThis.fetch = realFetch;
  }
});

test("canSubmitComposer allows attachments-only submit and blocks conflicts", () => {
  const attachDraft = { steps: [] } as unknown as WorkflowAttachDraft;

  // Empty prompt + ready attachment -> allowed.
  assert.equal(
    canSubmitComposer({ prompt: "", attachDraft: null, sending: false, attachments: [readyItem()] }),
    true
  );
  // Empty prompt + no attachments -> blocked.
  assert.equal(
    canSubmitComposer({ prompt: "  ", attachDraft: null, sending: false, attachments: [] }),
    false
  );
  // Uploading / error items block submit.
  assert.equal(
    canSubmitComposer({
      prompt: "hi",
      attachDraft: null,
      sending: false,
      attachments: [readyItem({ status: "uploading", attachment: undefined })],
    }),
    false
  );
  assert.equal(
    canSubmitComposer({
      prompt: "hi",
      attachDraft: null,
      sending: false,
      attachments: [readyItem({ status: "error", errorMessage: "boom" })],
    }),
    false
  );
  // Stage 2E-2: attachDraft + composer attachments is allowed — composer
  // attachments merge into the workflow run per combine mode.
  assert.equal(
    canSubmitComposer({
      prompt: "run",
      attachDraft,
      sending: false,
      attachments: [readyItem()],
    }),
    true
  );
  // Existing callers without attachments param still work.
  assert.equal(canSubmitComposer({ prompt: "hi", attachDraft: null, sending: false }), true);
  assert.equal(canSubmitComposer({ prompt: "", attachDraft, sending: false }), true);
  assert.equal(canSubmitComposer({ prompt: "hi", attachDraft: null, sending: true }), false);
});

test("constants sanity", () => {
  assert.equal(MAX_PROMPT_ATTACHMENTS, 10);
  assert.equal(MAX_IMAGE_ATTACHMENT_BYTES, 10 * 1024 * 1024);
  assert.equal(MAX_TEXT_ATTACHMENT_BYTES, 2 * 1024 * 1024);
  assert.ok(COMPOSER_FILE_ACCEPT.includes("image/png"));
  assert.ok(COMPOSER_FILE_ACCEPT.includes(".svg"));
});
