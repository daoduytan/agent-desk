import test from "node:test";
import assert from "node:assert/strict";
import {
  buildCreateSessionAgentFields,
  canBranchOrCreateSubSession,
  CLINE_IMAGE_UNSUPPORTED_MESSAGE,
  fileAcceptForAgent,
  hasImageAttachment,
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
  assert.equal(canBranchOrCreateSubSession("codex"), false);
});

test("isPromptCapableAgent allows Antigravity and Cline only", () => {
  assert.equal(isPromptCapableAgent("antigravity"), true);
  assert.equal(isPromptCapableAgent("cline"), true);
  assert.equal(isPromptCapableAgent("codex"), false);
  assert.equal(isPromptCapableAgent("opencode"), false);
});

test("supportsImagesForAgent is true for Antigravity and false for Cline", () => {
  assert.equal(supportsImagesForAgent("antigravity"), true);
  assert.equal(supportsImagesForAgent("cline"), false);
  assert.equal(supportsImagesForAgent("codex"), false);
});

test("fileAcceptForAgent excludes image types for Cline but keeps text types", () => {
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
});

test("partitionDeviceFilesForAgent rejects images for Cline and allows all for Antigravity", () => {
  const png = makeFile("shot.png", 128, "image/png");
  const txt = makeFile("notes.md", 64, "text/markdown");

  const cline = partitionDeviceFilesForAgent("cline", [png, txt]);
  assert.equal(cline.rejectedImageCount, 1);
  assert.deepEqual(
    cline.allowed.map((f) => f.name),
    ["notes.md"]
  );

  const ag = partitionDeviceFilesForAgent("antigravity", [png, txt]);
  assert.equal(ag.rejectedImageCount, 0);
  assert.deepEqual(
    ag.allowed.map((f) => f.name),
    ["shot.png", "notes.md"]
  );
});

test("hasImageAttachment detects ready image chips", () => {
  assert.equal(hasImageAttachment([]), false);
  assert.equal(hasImageAttachment([{ isImage: false }]), false);
  assert.equal(hasImageAttachment([{ isImage: false }, { isImage: true }]), true);
});

test("buildCreateSessionAgentFields sends agentType and omits model for Cline", () => {
  assert.deepEqual(buildCreateSessionAgentFields("antigravity", "model-a"), {
    agentType: "antigravity",
    model: "model-a",
  });
  assert.deepEqual(buildCreateSessionAgentFields("antigravity", "  "), {
    agentType: "antigravity",
  });
  assert.deepEqual(buildCreateSessionAgentFields("cline", "model-a"), {
    agentType: "cline",
  });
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
