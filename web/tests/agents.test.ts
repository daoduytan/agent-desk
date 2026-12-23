import test from "node:test";
import assert from "node:assert/strict";
import {
  agentDisplayName,
  buildCreateSessionAgentFields,
  canBranchOrCreateSubSession,
  CLINE_IMAGE_UNSUPPORTED_MESSAGE,
  defaultModelIdForAgent,
  effectiveDefaultAgent,
  enabledAgentOptions,
  fileAcceptForAgent,
  formatModelOptionLabel,
  formatModelShortLabel,
  hasImageAttachment,
  inferAgentTypeFromSessionId,
  isAgentEnabled,
  isExternalPermissionId,
  isModelReadOnlyAgent,
  isPromptCapableAgent,
  mergeDiscoveredModelsIntoCatalog,
  modelsForAgent,
  partitionDeviceFilesForAgent,
  permissionToolLabel,
  resolveSessionModelForTargetAgent,
  SUPPORTED_AGENT_OPTIONS,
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

test("isPromptCapableAgent allows the six agents", () => {
  assert.equal(isPromptCapableAgent("antigravity"), true);
  assert.equal(isPromptCapableAgent("cline"), true);
  assert.equal(isPromptCapableAgent("cursor"), true);
  assert.equal(isPromptCapableAgent("devin"), true);
  assert.equal(isPromptCapableAgent("opencode"), true);
  assert.equal(isPromptCapableAgent("codex"), true);
});

test("supportsImagesForAgent is true for all agents except Cline", () => {
  assert.equal(supportsImagesForAgent("antigravity"), true);
  assert.equal(supportsImagesForAgent("cursor"), true);
  assert.equal(supportsImagesForAgent("devin"), true);
  assert.equal(supportsImagesForAgent("opencode"), true);
  assert.equal(supportsImagesForAgent("codex"), true);
  assert.equal(supportsImagesForAgent("cline"), false);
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
  assert.equal(fileAcceptForAgent("codex"), ag);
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

  for (const agent of ["antigravity", "cursor", "devin", "opencode", "codex"]) {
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

test("buildCreateSessionAgentFields forwards model for all six unlocked agents", () => {
  for (const agent of [
    "antigravity",
    "cline",
    "cursor",
    "devin",
    "opencode",
    "codex",
  ] as const) {
    assert.deepEqual(buildCreateSessionAgentFields(agent, "model-a"), {
      agentType: agent,
      model: "model-a",
    });
    assert.deepEqual(buildCreateSessionAgentFields(agent, "  "), {
      agentType: agent,
    });
  }
});

test("isModelReadOnlyAgent unlocks all six supported agents and locks unknown agents", () => {
  for (const agent of [
    "antigravity",
    "cline",
    "cursor",
    "devin",
    "opencode",
    "codex",
  ] as const) {
    assert.equal(isModelReadOnlyAgent(agent), false);
  }
  assert.equal(isModelReadOnlyAgent("future-agent"), true);
});

test("multi-agent catalog helpers isolate agents and format option labels", () => {
  assert.equal(inferAgentTypeFromSessionId("cline-1"), "cline");
  assert.equal(inferAgentTypeFromSessionId("cursor-1"), "cursor");
  assert.equal(inferAgentTypeFromSessionId("devin-1"), "devin");
  assert.equal(inferAgentTypeFromSessionId("opencode-1"), "opencode");
  assert.equal(inferAgentTypeFromSessionId("codex-1"), "codex");
  assert.equal(inferAgentTypeFromSessionId("agy-1"), "antigravity");

  const fallbackAgy = [{ id: "agy-legacy", name: "AGY Legacy", isDefault: true }];
  let catalog = mergeDiscoveredModelsIntoCatalog(
    {},
    "codex",
    [
      { id: "gpt-5-codex", name: "GPT-5 Codex", provider: "openai", isDefault: true },
      { id: "gpt-5-mini", name: "GPT-5 Mini", provider: "openai", isDefault: false },
    ],
    "gpt-5-mini"
  );
  assert.deepEqual(modelsForAgent(catalog, "antigravity", fallbackAgy), fallbackAgy);
  assert.equal(
    defaultModelIdForAgent(catalog, "antigravity", "agy-legacy"),
    "agy-legacy"
  );
  assert.equal(defaultModelIdForAgent(catalog, "codex", "agy-legacy"), "gpt-5-mini");
  assert.equal(modelsForAgent(catalog, "cline", fallbackAgy).length, 0);

  // Empty discovered slice is a no-op and never wipes cached models.
  const unchanged = mergeDiscoveredModelsIntoCatalog(catalog, "codex", [], "gpt-5-codex");
  assert.equal(unchanged, catalog);

  catalog = mergeDiscoveredModelsIntoCatalog(
    catalog,
    "opencode",
    [{ id: "anthropic/claude-opus-4", name: "claude-opus-4", provider: "anthropic", isDefault: true }],
    null
  );
  assert.equal(modelsForAgent(catalog, "codex").length, 2);
  assert.equal(modelsForAgent(catalog, "opencode").length, 1);
  assert.equal(
    formatModelOptionLabel(modelsForAgent(catalog, "opencode")[0]),
    "claude-opus-4 (anthropic)"
  );
  assert.equal(
    formatModelOptionLabel({ id: "plain", name: "Plain", isDefault: false }),
    "Plain"
  );
});

test("agentDisplayName shows Grok Build for cursor and OpenCode for opencode", () => {
  assert.equal(agentDisplayName("cursor"), "Grok Build");
  assert.equal(agentDisplayName("devin"), "Devin");
  assert.equal(agentDisplayName("cline"), "Cline");
  assert.equal(agentDisplayName("antigravity"), "Antigravity");
  assert.equal(agentDisplayName("opencode"), "OpenCode");
  assert.equal(agentDisplayName("codex"), "Codex");
});

test("permissionToolLabel maps common Cline tool names to Vietnamese", () => {
  assert.equal(permissionToolLabel("execute_command"), "Chạy lệnh");
  assert.equal(permissionToolLabel("read_file"), "Đọc tệp");
  assert.equal(permissionToolLabel("write_to_file"), "Ghi tệp");
  assert.equal(permissionToolLabel("replace_in_file"), "Sửa tệp");
  assert.equal(permissionToolLabel("search_files"), "Tìm kiếm tệp");
  assert.equal(permissionToolLabel("web_fetch"), "Truy cập web");
  assert.equal(permissionToolLabel("file_change"), "Chỉnh sửa tệp");
  assert.equal(permissionToolLabel("request_permissions"), "Cấp quyền bổ sung");
  assert.equal(permissionToolLabel("custom_tool"), "custom_tool");
  assert.equal(permissionToolLabel("  "), "Công cụ Cline");
  assert.equal(
    CLINE_IMAGE_UNSUPPORTED_MESSAGE,
    "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh."
  );
});

test("resolveSessionModelForTargetAgent never leaks old agent model across agent switch", () => {
  assert.equal(SUPPORTED_AGENT_OPTIONS.length, 6);
  const catalog = {
    antigravity: [
      { id: "gemini-2.5-pro", name: "Gemini 2.5 Pro", isDefault: true },
    ],
    codex: [{ id: "gpt-5-codex", name: "GPT-5 Codex", isDefault: true }],
    opencode: [],
    cline: [],
    cursor: [],
    devin: [],
    updatedAtMs: 1,
  };
  const session = { agentType: "antigravity" as const, model: "gemini-2.5-pro" };

  assert.equal(
    resolveSessionModelForTargetAgent(catalog, session, "antigravity", ""),
    "gemini-2.5-pro"
  );
  assert.equal(
    resolveSessionModelForTargetAgent(catalog, session, "codex", ""),
    "gpt-5-codex"
  );
  assert.equal(
    resolveSessionModelForTargetAgent(catalog, session, "codex", "gpt-5-mini"),
    "gpt-5-mini"
  );
  assert.equal(
    resolveSessionModelForTargetAgent(catalog, session, "opencode", ""),
    ""
  );
});

test("coding agent settings helpers enforce enabled checks and default model override", () => {
  const settings = {
    defaultAgent: "codex" as const,
    disabledAgents: ["codex" as const, "cline" as const],
    defaultModels: { antigravity: "gemini-4-neon-high" },
  };
  assert.equal(isAgentEnabled(settings, "antigravity"), true);
  assert.equal(isAgentEnabled(settings, "cline"), false);
  // Disabled configured default falls back to first enabled integrated agent.
  assert.equal(effectiveDefaultAgent(settings), "antigravity");
  assert.deepEqual(
    enabledAgentOptions(settings).map((o) => o.value),
    ["antigravity", "cursor", "devin", "opencode"]
  );
  assert.equal(
    defaultModelIdForAgent(
      {
        antigravity: [{ id: "cli-def", name: "CLI Def", isDefault: true }],
      },
      "antigravity",
      "legacy",
      settings
    ),
    "gemini-4-neon-high"
  );
});

test("isExternalPermissionId matches hook and Antigravity LS permission ids only", () => {
  assert.equal(isExternalPermissionId("hook-perm-1"), true);
  assert.equal(
    isExternalPermissionId("perm-conv-1-ls-a1b2c3d4-4-runCommand"),
    true
  );
  assert.equal(
    isExternalPermissionId("perm-conv-1-ls-A1B2C3D4-12-askQuestion"),
    true
  );
  assert.equal(isExternalPermissionId("acp-perm-1"), false);
  assert.equal(isExternalPermissionId("perm-conv-1-ls-short-4-run"), false);
  assert.equal(isExternalPermissionId("perm-conv-1-ls-a1b2c3d4-abc-run"), false);
  assert.equal(isExternalPermissionId("perm-conv-1-ls-a1b2c3d4-4-"), false);
  assert.equal(isExternalPermissionId(""), false);
});

test("formatModelShortLabel resolves catalog display name and strips provider prefix", () => {
  const models = [
    { id: "openai/gpt-5.2", name: "openai/GPT 5.2", provider: "openai", isDefault: true },
    { id: "anthropic/claude-opus-4", name: "Claude Opus 4", provider: "anthropic" },
  ];
  assert.equal(formatModelShortLabel("openai/gpt-5.2", models), "GPT 5.2");
  assert.equal(formatModelShortLabel("anthropic/claude-opus-4", models), "Claude Opus 4");
  assert.equal(formatModelShortLabel("openrouter/deepseek-r1", models), "deepseek-r1");
  assert.equal(formatModelShortLabel("codex-mini", models), "codex-mini");
  assert.equal(formatModelShortLabel("  ", models), "");
});
