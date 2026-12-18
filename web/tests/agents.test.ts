import test from "node:test";
import assert from "node:assert/strict";
import {
  agentDisplayName,
  buildCreateSessionAgentFields,
  canBranchOrCreateSubSession,
  CLINE_IMAGE_UNSUPPORTED_MESSAGE,
  fileAcceptForAgent,
  hasImageAttachment,
  isModelReadOnlyAgent,
  isPromptCapableAgent,
  partitionDeviceFilesForAgent,
  permissionToolLabel,
  supportsImagesForAgent,
} from "../src/lib/agents.ts";

function makeFile(name: string, sizeBytes: number, type: string): File {
  const file = new File(["x"], name, { type });
  Object.defineProperty(file, "size", { value: sizeBytes, configurable: true });
  return file;
}

test("canBranchOrCreateSubSession allows only Antigravity", () => {
  assert.equal(canBranchOrCreateSubSession("antigravity"), true);
  assert.equal(canBranchOrCreateSubSession("cline"), false);
  assert.equal(canBranchOrCreateSubSession("cursor"), false);
  assert.equal(canBranchOrCreateSubSession("devin"), false);
  assert.equal(canBranchOrCreateSubSession("opencode"), false);
  assert.equal(canBranchOrCreateSubSession("codex"), false);
});

test("isPromptCapableAgent allows the five ACP agents", () => {
  assert.equal(isPromptCapableAgent("antigravity"), true);
  assert.equal(isPromptCapableAgent("cline"), true);
  assert.equal(isPromptCapableAgent("cursor"), true);
  assert.equal(isPromptCapableAgent("devin"), true);
  assert.equal(isPromptCapableAgent("opencode"), true);
  assert.equal(isPromptCapableAgent("codex"), false);
});

test("supportsImagesForAgent is true for all ACP agents except Cline", () => {
  assert.equal(supportsImagesForAgent("antigravity"), true);
  assert.equal(supportsImagesForAgent("cursor"), true);
  assert.equal(supportsImagesForAgent("devin"), true);
  assert.equal(supportsImagesForAgent("opencode"), true);
  assert.equal(supportsImagesForAgent("cline"), false);
  assert.equal(supportsImagesForAgent("codex"), false);
});

test("fileAcceptForAgent excludes images only for Cline and keeps them for Cursor/Devin/OpenCode", () => {
  const ag = fileAcceptForAgent("antigravity");
  assert.ok(ag.includes("image/png"));
  assert.ok(ag.includes(".png"));
  assert.ok(ag.includes("text/*"));

  const cline = fileAcceptForAgent("cline");
  assert.ok(!cline.includes("image/"));
  assert.ok(!cline.includes(".png"));
  assert.ok(!cline.includes(".jpg"));
  assert.ok(cline.includes("text/*"));
  assert.ok(cline.includes(".md"));

  assert.equal(fileAcceptForAgent("cursor"), ag);
  assert.equal(fileAcceptForAgent("devin"), ag);
  assert.equal(fileAcceptForAgent("opencode"), ag);
});

test("partitionDeviceFilesForAgent rejects images for Cline but allows Cursor/Devin/OpenCode", () => {
  const png = makeFile("shot.png", 128, "image/png");
  const txt = makeFile("notes.md", 64, "text/markdown");

  const cline = partitionDeviceFilesForAgent("cline", [png, txt]);
  assert.equal(cline.rejectedImageCount, 1);
  assert.deepEqual(
    cline.allowed.map((f) => f.name),
    ["notes.md"]
  );

  for (const agent of ["antigravity", "cursor", "devin", "opencode"]) {
    const result = partitionDeviceFilesForAgent(agent, [png, txt]);
    assert.equal(result.rejectedImageCount, 0);
    assert.deepEqual(
      result.allowed.map((f) => f.name),
      ["shot.png", "notes.md"]
    );
  }
});

test("hasImageAttachment detects ready image chips", () => {
  assert.equal(hasImageAttachment([]), false);
  assert.equal(hasImageAttachment([{ isImage: false }]), false);
  assert.equal(
    hasImageAttachment([{ isImage: false }, { isImage: true }]),
    true
  );
});

test("buildCreateSessionAgentFields sends agentType and omits model for app-managed agents", () => {
  assert.deepEqual(buildCreateSessionAgentFields("antigravity", "model-a"), {
    agentType: "antigravity",
    model: "model-a",
  });
  assert.deepEqual(buildCreateSessionAgentFields("antigravity", "  "), {
    agentType: "antigravity",
  });
  for (const agent of ["cline", "cursor", "devin", "opencode"] as const) {
    assert.deepEqual(buildCreateSessionAgentFields(agent, "model-a"), {
      agentType: agent,
    });
  }
});

test("isModelReadOnlyAgent is true for Cline, Cursor, Devin and OpenCode only", () => {
  assert.equal(isModelReadOnlyAgent("cline"), true);
  assert.equal(isModelReadOnlyAgent("cursor"), true);
  assert.equal(isModelReadOnlyAgent("devin"), true);
  assert.equal(isModelReadOnlyAgent("opencode"), true);
  assert.equal(isModelReadOnlyAgent("antigravity"), false);
  assert.equal(isModelReadOnlyAgent("codex"), false);
});

test("agentDisplayName shows Grok Build for cursor and OpenCode for opencode", () => {
  assert.equal(agentDisplayName("cursor"), "Grok Build");
  assert.equal(agentDisplayName("devin"), "Devin");
  assert.equal(agentDisplayName("cline"), "Cline");
  assert.equal(agentDisplayName("antigravity"), "Antigravity");
  assert.equal(agentDisplayName("opencode"), "OpenCode");
});

test("permissionToolLabel maps common Cline tool names to Vietnamese", () => {
  assert.equal(permissionToolLabel("execute_command"), "Chạy lệnh");
  assert.equal(permissionToolLabel("read_file"), "Đọc tệp");
  assert.equal(permissionToolLabel("write_to_file"), "Ghi tệp");
  assert.equal(permissionToolLabel("replace_in_file"), "Sửa tệp");
  assert.equal(permissionToolLabel("search_files"), "Tìm kiếm tệp");
  assert.equal(permissionToolLabel("web_fetch"), "Truy cập web");
  assert.equal(permissionToolLabel("custom_tool"), "custom_tool");
  assert.equal(permissionToolLabel("  "), "Công cụ Cline");
  assert.equal(
    CLINE_IMAGE_UNSUPPORTED_MESSAGE,
    "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh."
  );
});
