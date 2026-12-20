import { useCallback, useEffect, useMemo, useState } from "react";
import {
  createCustomSubagent,
  createMcpServer,
  createSkill,
  deleteCustomSubagent,
  deleteMcpServer,
  deleteSkill,
  duplicateSkill,
  fetchExtensionsSnapshot,
  importExternalMcp,
  importExternalSubagent,
  importMcpJson,
  readSkillContent,
  rescanExtensions,
  syncCustomSubagent,
  syncMcpServer,
  testMcpDraft,
  testMcpServer,
  updateCustomSubagent,
  updateMcpServer,
  updateSkill,
  updateSkillOverlay,
} from "../api";
import {
  ALL_EXTENSION_AGENTS,
  extensionAgentLabel,
  formatModelBindingSummary,
  isLikelySecretKey,
  syncStateLabel,
} from "../lib/extensions";
import { CodingAgentIcon } from "./CodingAgentIcon";
import type {
  AgentType,
  CustomSubagent,
  ExtensionCLISyncEntry,
  ExtensionModelBinding,
  ExtensionModelMode,
  ExtensionScope,
  ExtensionSkillRecord,
  ExtensionSyncTargets,
  ExtensionsSnapshot,
  ExtensionsTab,
  ExternalMCPItem,
  ExternalSubagentItem,
  MCPServerPublic,
  MCPTestResult,
  MCPTransport,
  Project,
  SecretKVInput,
} from "../types";

interface ExtensionsViewProps {
  tab: ExtensionsTab;
  projects: Project[];
  refreshSignal: number;
  onChangeTab: (tab: ExtensionsTab) => void;
  onBackToInbox: () => void;
  onStateChanged: () => void;
}

const DEFAULT_SYNC_TARGETS: ExtensionSyncTargets = {
  antigravity: true,
  opencode: true,
  codex: true,
};

function defaultBinding(): ExtensionModelBinding {
  return { mode: "inherit", modelsByAgent: {} };
}

function errorMessage(err: unknown, fallback: string): string {
  return err instanceof Error && err.message ? err.message : fallback;
}

function SyncChip({
  label,
  entry,
  onForceAdopt,
}: {
  label: string;
  entry: ExtensionCLISyncEntry;
  onForceAdopt?: () => void;
}) {
  return (
    <span
      className={`ext-sync-chip ext-sync-chip--${entry.state}`}
      title={entry.message || entry.path || label}
    >
      <span>
        {label}: {syncStateLabel(entry.state)}
      </span>
      {entry.state === "conflict" && onForceAdopt && (
        <button
          type="button"
          className="ext-chip-action"
          onClick={(e) => {
            e.stopPropagation();
            onForceAdopt();
          }}
        >
          Ghi đè
        </button>
      )}
    </span>
  );
}

function ModelBindingFields({
  value,
  onChange,
  showAntigravityTier = false,
}: {
  value: ExtensionModelBinding;
  onChange: (next: ExtensionModelBinding) => void;
  showAntigravityTier?: boolean;
}) {
  const mode: ExtensionModelMode = value.mode || "inherit";
  const byAgent = value.modelsByAgent ?? {};

  return (
    <div className="ext-fieldset">
      <label className="field-label">Ràng buộc Model</label>
      <div className="ext-seg-row">
        {(
          [
            ["inherit", "Kế thừa"],
            ["per_agent", "Theo CLI"],
            ["pinned", "Cố định"],
          ] as const
        ).map(([m, label]) => (
          <button
            key={m}
            type="button"
            className={`ext-seg-btn ${mode === m ? "is-active" : ""}`}
            onClick={() => onChange({ ...value, mode: m })}
          >
            {label}
          </button>
        ))}
      </div>

      {mode === "pinned" && (
        <div className="ext-grid-2">
          <label className="ext-field">
            <span>Agent cố định</span>
            <select
              className="select-input"
              value={value.pinnedAgent ?? "antigravity"}
              onChange={(e) =>
                onChange({ ...value, pinnedAgent: e.target.value as AgentType })
              }
            >
              {ALL_EXTENSION_AGENTS.map((a) => (
                <option key={a} value={a}>
                  {extensionAgentLabel(a)}
                </option>
              ))}
            </select>
          </label>
          <label className="ext-field">
            <span>Model ID</span>
            <input
              type="text"
              className="text-input"
              placeholder="vd: gpt-5.3-codex"
              value={value.pinnedModel ?? ""}
              onChange={(e) =>
                onChange({ ...value, pinnedModel: e.target.value })
              }
            />
          </label>
        </div>
      )}

      {mode === "per_agent" && (
        <div className="ext-per-agent-grid">
          {ALL_EXTENSION_AGENTS.map((agent) => (
            <label key={agent} className="ext-field">
              <span className="agent-label-inline">
                <CodingAgentIcon agentType={agent} size={13} />
                <span>{extensionAgentLabel(agent)}</span>
              </span>
              <input
                type="text"
                className="text-input"
                placeholder="Để trống = kế thừa"
                value={byAgent[agent] ?? ""}
                onChange={(e) =>
                  onChange({
                    ...value,
                    modelsByAgent: { ...byAgent, [agent]: e.target.value },
                  })
                }
              />
            </label>
          ))}
        </div>
      )}

      {showAntigravityTier && (
        <label className="ext-field">
          <span>Antigravity Subagent Tier</span>
          <select
            className="select-input"
            value={value.antigravitySubagentTier ?? ""}
            onChange={(e) =>
              onChange({ ...value, antigravitySubagentTier: e.target.value })
            }
          >
            <option value="">Tự suy luận</option>
            <option value="inherit">inherit</option>
            <option value="flash_lite">flash_lite</option>
            <option value="flash">flash</option>
            <option value="pro">pro</option>
          </select>
        </label>
      )}
    </div>
  );
}

function SecretKvEditor({
  label,
  rows,
  onChange,
}: {
  label: string;
  rows: SecretKVInput[];
  onChange: (next: SecretKVInput[]) => void;
}) {
  return (
    <div className="ext-fieldset">
      <div className="ext-kv-head">
        <span className="field-label">{label}</span>
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          onClick={() =>
            onChange([
              ...rows,
              { key: "", value: "", isSecret: false, preserveExisting: false },
            ])
          }
        >
          + Thêm dòng
        </button>
      </div>
      {rows.length === 0 && (
        <p className="ext-hint">Chưa có mục nào.</p>
      )}
      {rows.map((row, idx) => (
        <div key={idx} className="ext-kv-row">
          <input
            type="text"
            className="text-input"
            placeholder="KEY"
            value={row.key}
            onChange={(e) => {
              const key = e.target.value;
              const next = [...rows];
              next[idx] = {
                ...row,
                key,
                isSecret: row.isSecret || isLikelySecretKey(key),
              };
              onChange(next);
            }}
          />
          <input
            type={row.isSecret ? "password" : "text"}
            className="text-input"
            placeholder={
              row.preserveExisting ? "•••• (giữ nguyên bí mật)" : "Giá trị"
            }
            value={row.value}
            onChange={(e) => {
              const next = [...rows];
              next[idx] = {
                ...row,
                value: e.target.value,
                preserveExisting: false,
              };
              onChange(next);
            }}
          />
          <button
            type="button"
            className={`ext-seg-btn ${row.isSecret ? "is-active" : ""}`}
            title="Ẩn như secret"
            onClick={() => {
              const next = [...rows];
              next[idx] = { ...row, isSecret: !row.isSecret };
              onChange(next);
            }}
          >
            {row.isSecret ? "Ẩn" : "Thường"}
          </button>
          <button
            type="button"
            className="btn btn--ghost btn--sm"
            aria-label="Xóa dòng"
            onClick={() => onChange(rows.filter((_, i) => i !== idx))}
          >
            ×
          </button>
        </div>
      ))}
    </div>
  );
}

function McpTestPanel({ result }: { result: MCPTestResult }) {
  return (
    <div
      className={`ext-probe-panel ${result.ok ? "ext-probe-panel--ok" : "ext-probe-panel--err"}`}
    >
      <div className="ext-probe-head">
        <strong>
          {result.ok ? "Kết nối thành công" : "Kiểm tra thất bại"}
        </strong>
        <span className="ext-muted">{result.durationMs} ms</span>
      </div>
      {result.serverName && (
        <div className="ext-muted">
          Server: {result.serverName}
          {result.serverVersion ? ` v${result.serverVersion}` : ""}
          {result.protocolVersion ? ` · MCP ${result.protocolVersion}` : ""}
        </div>
      )}
      {result.error && <div className="ext-probe-error">{result.error}</div>}
      {result.tools && result.tools.length > 0 && (
        <div className="ext-tools-list">
          <div className="ext-muted">Tools ({result.tools.length}):</div>
          {result.tools.map((tool) => (
            <div key={tool.name} className="ext-tool-item">
              <div className="mono">{tool.name}</div>
              {tool.summary && (
                <div className="ext-muted mono">({tool.summary})</div>
              )}
              {tool.description && (
                <div className="ext-tool-desc">{tool.description}</div>
              )}
            </div>
          ))}
        </div>
      )}
      {result.stderr && (
        <pre className="ext-probe-stderr">{result.stderr}</pre>
      )}
    </div>
  );
}

export function ExtensionsView({
  tab,
  projects,
  refreshSignal,
  onChangeTab,
  onBackToInbox,
  onStateChanged,
}: ExtensionsViewProps) {
  const [snapshot, setSnapshot] = useState<ExtensionsSnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [scopeFilter, setScopeFilter] = useState<string>("all");
  const [search, setSearch] = useState("");

  // Subagent editor state
  const [subModalOpen, setSubModalOpen] = useState(false);
  const [editingSubId, setEditingSubId] = useState<string | null>(null);
  const [subHandle, setSubHandle] = useState("");
  const [subName, setSubName] = useState("");
  const [subDesc, setSubDesc] = useState("");
  const [subInstr, setSubInstr] = useState("");
  const [subPerm, setSubPerm] = useState("default");
  const [subSkills, setSubSkills] = useState("");
  const [subBinding, setSubBinding] = useState<ExtensionModelBinding>(defaultBinding());
  const [subScope, setSubScope] = useState<ExtensionScope>("global");
  const [subWs, setSubWs] = useState("");
  const [subTargets, setSubTargets] = useState<ExtensionSyncTargets>(DEFAULT_SYNC_TARGETS);

  // Skill editor / overlay / duplicate state
  const [skillModalOpen, setSkillModalOpen] = useState(false);
  const [editingSkillPath, setEditingSkillPath] = useState<string | null>(null);
  const [skillSlug, setSkillSlug] = useState("");
  const [skillDesc, setSkillDesc] = useState("");
  const [skillBody, setSkillBody] = useState("");
  const [skillScope, setSkillScope] = useState<ExtensionScope>("global");
  const [skillWs, setSkillWs] = useState("");
  const [skillBinding, setSkillBinding] = useState<ExtensionModelBinding>(defaultBinding());
  const [skillTargets, setSkillTargets] = useState<ExtensionSyncTargets>(DEFAULT_SYNC_TARGETS);

  const [overlaySkill, setOverlaySkill] = useState<ExtensionSkillRecord | null>(null);
  const [overlayBinding, setOverlayBinding] = useState<ExtensionModelBinding>(defaultBinding());

  const [dupSkill, setDupSkill] = useState<ExtensionSkillRecord | null>(null);
  const [dupSlug, setDupSlug] = useState("");
  const [dupScope, setDupScope] = useState<ExtensionScope>("global");
  const [dupWs, setDupWs] = useState("");

  // MCP editor / import JSON / test state
  const [mcpModalOpen, setMcpModalOpen] = useState(false);
  const [editingMcpId, setEditingMcpId] = useState<string | null>(null);
  const [mcpName, setMcpName] = useState("");
  const [mcpDesc, setMcpDesc] = useState("");
  const [mcpTransport, setMcpTransport] = useState<MCPTransport>("stdio");
  const [mcpCmd, setMcpCmd] = useState("");
  const [mcpArgs, setMcpArgs] = useState("");
  const [mcpUrl, setMcpUrl] = useState("");
  const [mcpEnv, setMcpEnv] = useState<SecretKVInput[]>([]);
  const [mcpHeaders, setMcpHeaders] = useState<SecretKVInput[]>([]);
  const [mcpScope, setMcpScope] = useState<ExtensionScope>("global");
  const [mcpWs, setMcpWs] = useState("");
  const [mcpTargets, setMcpTargets] = useState<ExtensionSyncTargets>(DEFAULT_SYNC_TARGETS);
  const [draftTestResult, setDraftTestResult] = useState<MCPTestResult | null>(null);
  const [draftTesting, setDraftTesting] = useState(false);

  const [importJsonOpen, setImportJsonOpen] = useState(false);
  const [importRaw, setImportRaw] = useState("");
  const [importScope, setImportScope] = useState<ExtensionScope>("global");
  const [importWs, setImportWs] = useState("");
  const [importPreview, setImportPreview] = useState<MCPServerPublic[]>([]);

  const [probeResults, setProbeResults] = useState<Record<string, MCPTestResult>>({});
  const [probingIds, setProbingIds] = useState<Record<string, boolean>>({});
  const [expandedProbeId, setExpandedProbeId] = useState<string | null>(null);

  const loadSnapshot = useCallback(async (doRescan = false) => {
    setLoading(true);
    setError(null);
    try {
      const snap = doRescan
        ? await rescanExtensions()
        : await fetchExtensionsSnapshot();
      setSnapshot(snap);
      if (doRescan) {
        setNotice("Đã quét lại Extensions & Skills.");
        onStateChanged();
      }
    } catch (err) {
      setError(errorMessage(err, "Không thể tải danh sách Extensions."));
    } finally {
      setLoading(false);
    }
  }, [onStateChanged]);

  useEffect(() => {
    void loadSnapshot(false);
  }, [loadSnapshot, refreshSignal]);

  const matchesScope = useCallback(
    (item: { scope: ExtensionScope; workspacePath?: string }) => {
      if (scopeFilter === "all") return true;
      if (scopeFilter === "global") return item.scope === "global";
      return item.scope === "project" && (item.workspacePath ?? "") === scopeFilter;
    },
    [scopeFilter]
  );

  const matchesQuery = useCallback(
    (fields: Array<string | undefined>) => {
      const q = search.trim().toLowerCase();
      if (!q) return true;
      return fields.some((f) => (f ?? "").toLowerCase().includes(q));
    },
    [search]
  );

  const subagents = useMemo(
    () =>
      (snapshot?.subagents ?? []).filter(
        (s) =>
          matchesScope(s) &&
          matchesQuery([s.handle, s.name, s.description, s.instructions, ...(s.skillNames ?? [])])
      ),
    [snapshot, matchesScope, matchesQuery]
  );

  const externalSubagents = useMemo(
    () =>
      (snapshot?.externalSubagents ?? []).filter(
        (s) =>
          matchesScope(s) &&
          matchesQuery([s.handle, s.name, s.description, s.sourceCli, s.sourcePath])
      ),
    [snapshot, matchesScope, matchesQuery]
  );

  const skills = useMemo(
    () =>
      (snapshot?.skills ?? []).filter(
        (sk) =>
          matchesScope(sk) &&
          matchesQuery([sk.slug, sk.name, sk.description, sk.origin, sk.path])
      ),
    [snapshot, matchesScope, matchesQuery]
  );

  const mcpServers = useMemo(
    () =>
      (snapshot?.mcpServers ?? []).filter(
        (srv) =>
          matchesScope(srv) &&
          matchesQuery([srv.name, srv.description, srv.transport, srv.command, srv.url])
      ),
    [snapshot, matchesScope, matchesQuery]
  );

  const externalMcp = useMemo(
    () =>
      (snapshot?.externalMcpServers ?? []).filter(
        (srv) =>
          matchesScope(srv) &&
          matchesQuery([srv.name, srv.sourceCli, srv.transport, srv.command, srv.url])
      ),
    [snapshot, matchesScope, matchesQuery]
  );

  const openCreateSubagent = () => {
    setEditingSubId(null);
    setSubHandle("");
    setSubName("");
    setSubDesc("");
    setSubInstr("");
    setSubPerm("default");
    setSubSkills("");
    setSubBinding(defaultBinding());
    setSubScope(scopeFilter !== "all" && scopeFilter !== "global" ? "project" : "global");
    setSubWs(scopeFilter !== "all" && scopeFilter !== "global" ? scopeFilter : projects[0]?.path ?? "");
    setSubTargets(DEFAULT_SYNC_TARGETS);
    setSubModalOpen(true);
  };

  const openEditSubagent = (sub: CustomSubagent) => {
    setEditingSubId(sub.id);
    setSubHandle(sub.handle);
    setSubName(sub.name);
    setSubDesc(sub.description ?? "");
    setSubInstr(sub.instructions);
    setSubPerm(sub.permissionMode || "default");
    setSubSkills((sub.skillNames ?? []).join(", "));
    setSubBinding(sub.modelBinding ?? defaultBinding());
    setSubScope(sub.scope);
    setSubWs(sub.workspacePath ?? projects[0]?.path ?? "");
    setSubTargets(sub.syncTargets ?? DEFAULT_SYNC_TARGETS);
    setSubModalOpen(true);
  };

  const saveSubagent = async () => {
    setBusy(true);
    setError(null);
    try {
      const payload = {
        handle: subHandle.trim(),
        name: subName.trim(),
        description: subDesc.trim(),
        instructions: subInstr.trim(),
        permissionMode: subPerm,
        skillNames: subSkills
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        modelBinding: subBinding,
        scope: subScope,
        workspacePath: subScope === "project" ? subWs.trim() : "",
        syncTargets: subTargets,
      };
      if (editingSubId) {
        await updateCustomSubagent(editingSubId, payload);
        setNotice("Đã cập nhật custom subagent.");
      } else {
        await createCustomSubagent(payload);
        setNotice("Đã tạo custom subagent.");
      }
      setSubModalOpen(false);
      await loadSnapshot(false);
      onStateChanged();
    } catch (err) {
      setError(errorMessage(err, "Không thể lưu custom subagent."));
    } finally {
      setBusy(false);
    }
  };

  const openCreateSkill = () => {
    setEditingSkillPath(null);
    setSkillSlug("");
    setSkillDesc("");
    setSkillBody("");
    setSkillScope(scopeFilter !== "all" && scopeFilter !== "global" ? "project" : "global");
    setSkillWs(scopeFilter !== "all" && scopeFilter !== "global" ? scopeFilter : projects[0]?.path ?? "");
    setSkillBinding(defaultBinding());
    setSkillTargets(DEFAULT_SYNC_TARGETS);
    setSkillModalOpen(true);
  };

  const openEditSkill = async (sk: ExtensionSkillRecord) => {
    if (!sk.path) return;
    setBusy(true);
    setError(null);
    try {
      const content = await readSkillContent(sk.path);
      setEditingSkillPath(sk.path);
      setSkillSlug(sk.slug);
      setSkillDesc(content.description || sk.description);
      setSkillBody(content.body);
      setSkillScope(sk.scope);
      setSkillWs(sk.workspacePath ?? "");
      setSkillBinding(sk.modelBinding ?? defaultBinding());
      setSkillTargets(sk.syncTargets ?? DEFAULT_SYNC_TARGETS);
      setSkillModalOpen(true);
    } catch (err) {
      setError(errorMessage(err, "Không thể đọc nội dung SKILL.md."));
    } finally {
      setBusy(false);
    }
  };

  const saveSkill = async () => {
    setBusy(true);
    setError(null);
    try {
      if (editingSkillPath) {
        await updateSkill({
          path: editingSkillPath,
          description: skillDesc,
          body: skillBody,
          modelBinding: skillBinding,
          syncTargets: skillTargets,
        });
        setNotice("Đã cập nhật skill.");
      } else {
        await createSkill({
          slug: skillSlug.trim(),
          description: skillDesc,
          body: skillBody,
          scope: skillScope,
          workspacePath: skillScope === "project" ? skillWs.trim() : "",
          modelBinding: skillBinding,
          syncTargets: skillTargets,
        });
        setNotice("Đã tạo skill mới.");
      }
      setSkillModalOpen(false);
      await loadSnapshot(false);
      onStateChanged();
    } catch (err) {
      setError(errorMessage(err, "Không thể lưu skill."));
    } finally {
      setBusy(false);
    }
  };

  const openCreateMcp = () => {
    setEditingMcpId(null);
    setMcpName("");
    setMcpDesc("");
    setMcpTransport("stdio");
    setMcpCmd("");
    setMcpArgs("");
    setMcpUrl("");
    setMcpEnv([]);
    setMcpHeaders([]);
    setMcpScope(scopeFilter !== "all" && scopeFilter !== "global" ? "project" : "global");
    setMcpWs(scopeFilter !== "all" && scopeFilter !== "global" ? scopeFilter : projects[0]?.path ?? "");
    setMcpTargets(DEFAULT_SYNC_TARGETS);
    setDraftTestResult(null);
    setMcpModalOpen(true);
  };

  const openEditMcp = (srv: MCPServerPublic) => {
    setEditingMcpId(srv.id);
    setMcpName(srv.name);
    setMcpDesc(srv.description ?? "");
    setMcpTransport(srv.transport);
    setMcpCmd(srv.command ?? "");
    setMcpArgs((srv.args ?? []).join(" "));
    setMcpUrl(srv.url ?? "");
    setMcpEnv(
      (srv.envEntries ?? []).map((e) => ({
        key: e.key,
        value: e.isSecret ? "" : e.value,
        isSecret: e.isSecret,
        preserveExisting: e.isSecret && e.hasValue,
      }))
    );
    setMcpHeaders(
      (srv.headerEntries ?? []).map((e) => ({
        key: e.key,
        value: e.isSecret ? "" : e.value,
        isSecret: e.isSecret,
        preserveExisting: e.isSecret && e.hasValue,
      }))
    );
    setMcpScope(srv.scope);
    setMcpWs(srv.workspacePath ?? projects[0]?.path ?? "");
    setMcpTargets(srv.syncTargets ?? DEFAULT_SYNC_TARGETS);
    setDraftTestResult(null);
    setMcpModalOpen(true);
  };

  const parseArgsInput = () =>
    mcpArgs
      .split(/\s+/)
      .map((s) => s.trim())
      .filter(Boolean);

  const saveMcp = async () => {
    setBusy(true);
    setError(null);
    try {
      const payload = {
        name: mcpName.trim(),
        description: mcpDesc.trim(),
        transport: mcpTransport,
        command: mcpTransport === "stdio" ? mcpCmd.trim() : "",
        args: mcpTransport === "stdio" ? parseArgsInput() : [],
        url: mcpTransport === "http" ? mcpUrl.trim() : "",
        envEntries: mcpTransport === "stdio" ? mcpEnv : [],
        headerEntries: mcpTransport === "http" ? mcpHeaders : [],
        scope: mcpScope,
        workspacePath: mcpScope === "project" ? mcpWs.trim() : "",
        syncTargets: mcpTargets,
      };
      if (editingMcpId) {
        await updateMcpServer(editingMcpId, payload);
        setNotice("Đã cập nhật MCP server.");
      } else {
        await createMcpServer(payload);
        setNotice("Đã thêm MCP server.");
      }
      setMcpModalOpen(false);
      await loadSnapshot(false);
      onStateChanged();
    } catch (err) {
      setError(errorMessage(err, "Không thể lưu MCP server."));
    } finally {
      setBusy(false);
    }
  };

  const handleTestDraft = async () => {
    setDraftTesting(true);
    setDraftTestResult(null);
    setError(null);
    try {
      const { result } = await testMcpDraft({
        sourceServerId: editingMcpId ?? undefined,
        name: mcpName.trim() || "draft",
        transport: mcpTransport,
        command: mcpCmd.trim(),
        args: parseArgsInput(),
        envEntries: mcpEnv,
        url: mcpUrl.trim(),
        headerEntries: mcpHeaders,
      });
      setDraftTestResult(result);
    } catch (err) {
      setError(errorMessage(err, "Không thể kiểm tra kết nối nháp."));
    } finally {
      setDraftTesting(false);
    }
  };

  const handleTestMcp = async (id: string) => {
    setProbingIds((prev) => ({ ...prev, [id]: true }));
    setError(null);
    try {
      const { result } = await testMcpServer(id);
      setProbeResults((prev) => ({ ...prev, [id]: result }));
      setExpandedProbeId(id);
      await loadSnapshot(false);
    } catch (err) {
      setError(errorMessage(err, "Không thể kiểm tra MCP server."));
    } finally {
      setProbingIds((prev) => ({ ...prev, [id]: false }));
    }
  };

  const handleImportExternalSub = async (item: ExternalSubagentItem) => {
    setBusy(true);
    setError(null);
    try {
      await importExternalSubagent({
        id: item.id,
        sourcePath: item.sourcePath,
        handle: item.handle,
        name: item.name,
      });
      setNotice(`Đã nhập @${item.handle}.`);
      await loadSnapshot(false);
      onStateChanged();
    } catch (err) {
      setError(errorMessage(err, "Không thể nhập subagent."));
    } finally {
      setBusy(false);
    }
  };

  const handleImportExternalMcp = async (item: ExternalMCPItem) => {
    setBusy(true);
    setError(null);
    try {
      await importExternalMcp({
        id: item.id,
        sourcePath: item.sourcePath,
        name: item.name,
      });
      setNotice(`Đã nhập MCP ${item.name}.`);
      await loadSnapshot(false);
      onStateChanged();
    } catch (err) {
      setError(errorMessage(err, "Không thể nhập MCP server."));
    } finally {
      setBusy(false);
    }
  };

  const handleToggleSkillTarget = async (
    sk: ExtensionSkillRecord,
    cli: "antigravity" | "opencode",
    enabled: boolean
  ) => {
    setBusy(true);
    setError(null);
    try {
      await updateSkillOverlay({
        overlayKey: sk.overlayKey,
        scope: sk.scope,
        projectId: sk.projectId,
        workspacePath: sk.workspacePath,
        slug: sk.slug,
        modelBinding: sk.modelBinding,
        syncTargets: { ...sk.syncTargets, [cli]: enabled },
      });
      await loadSnapshot(false);
      onStateChanged();
    } catch (err) {
      setError(errorMessage(err, "Không thể cập nhật symlink skill."));
    } finally {
      setBusy(false);
    }
  };

  const totalSub = snapshot?.subagents.length ?? 0;
  const totalSkill = snapshot?.skills.length ?? 0;
  const totalMcp = snapshot?.mcpServers.length ?? 0;

  return (
    <div className="pr-view ext-view">
      <header className="top-header">
        <div className="pr-header-left">
          <button
            type="button"
            className="icon-btn"
            aria-label="Quay lại"
            onClick={onBackToInbox}
          >
            ←
          </button>
          <div>
            <div className="brand-title">Extensions</div>
            <div className="ext-muted">
              Subagents, Skills, Model Bindings &amp; MCP
            </div>
          </div>
        </div>
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          disabled={loading || busy}
          onClick={() => void loadSnapshot(true)}
        >
          {loading ? "Đang quét..." : "Quét lại"}
        </button>
      </header>

      <div className="ext-tabs-bar">
        {(
          [
            ["subagents", `Subagents (${totalSub})`],
            ["skills", `Skills (${totalSkill})`],
            ["mcp", `MCP (${totalMcp})`],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            className={`ext-tab-btn ${tab === id ? "is-active" : ""}`}
            onClick={() => onChangeTab(id)}
          >
            {label}
          </button>
        ))}
      </div>

      <div className="ext-toolbar">
        <select
          className="select-input ext-scope-select"
          value={scopeFilter}
          onChange={(e) => setScopeFilter(e.target.value)}
        >
          <option value="all">Tất cả phạm vi</option>
          <option value="global">Global</option>
          {projects.map((p) => (
            <option key={p.id} value={p.path}>
              {p.name}
            </option>
          ))}
        </select>
        <input
          type="search"
          className="text-input ext-search-input"
          placeholder="Tìm kiếm..."
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        {tab === "subagents" && (
          <button
            type="button"
            className="btn btn--primary btn--sm"
            onClick={openCreateSubagent}
          >
            + Tạo Subagent
          </button>
        )}
        {tab === "skills" && (
          <button
            type="button"
            className="btn btn--primary btn--sm"
            onClick={openCreateSkill}
          >
            + Tạo Skill
          </button>
        )}
        {tab === "mcp" && (
          <div className="ext-toolbar-actions">
            <button
              type="button"
              className="btn btn--ghost btn--sm"
              onClick={() => {
                setImportRaw("");
                setImportPreview([]);
                setImportScope("global");
                setImportWs(projects[0]?.path ?? "");
                setImportJsonOpen(true);
              }}
            >
              Nhập JSON
            </button>
            <button
              type="button"
              className="btn btn--primary btn--sm"
              onClick={openCreateMcp}
            >
              + Thêm MCP
            </button>
          </div>
        )}
      </div>

      {error && (
        <div className="banner banner--error">
          <span>{error}</span>
          <button
            type="button"
            className="btn btn--ghost btn--sm"
            onClick={() => setError(null)}
          >
            Đóng
          </button>
        </div>
      )}
      {notice && (
        <div className="ext-notice">
          <span>{notice}</span>
          <button
            type="button"
            className="btn btn--ghost btn--sm"
            onClick={() => setNotice(null)}
          >
            ×
          </button>
        </div>
      )}

      <div className="ext-list-body">
        {tab === "subagents" && (
          <>
            {subagents.length === 0 && (
              <p className="empty-state-desc">Chưa có custom subagent nào.</p>
            )}
            {subagents.map((sub) => (
              <div key={sub.id} className="ext-card">
                <div className="ext-card-top">
                  <div>
                    <strong className="mono">@{sub.handle}</strong>{" "}
                    <span>{sub.name}</span>
                    {sub.permissionMode === "read_only" && (
                      <span className="ext-badge ext-badge--ro">Read-only</span>
                    )}
                    <span className="ext-badge">{sub.scope}</span>
                  </div>
                  <div className="ext-card-actions">
                    <button
                      type="button"
                      className="btn btn--ghost btn--sm"
                      onClick={() => openEditSubagent(sub)}
                    >
                      Sửa
                    </button>
                    <button
                      type="button"
                      className="btn btn--ghost btn--sm"
                      disabled={busy}
                      onClick={() => {
                        setBusy(true);
                        void deleteCustomSubagent(sub.id)
                          .then(() => loadSnapshot(false))
                          .then(() => onStateChanged())
                          .catch((err) => setError(errorMessage(err, "Xóa thất bại.")))
                          .finally(() => setBusy(false));
                      }}
                    >
                      Xóa
                    </button>
                  </div>
                </div>
                {sub.description && <p className="ext-card-desc">{sub.description}</p>}
                <div className="ext-muted">
                  Model: {formatModelBindingSummary(sub.modelBinding)}
                </div>
                <div className="ext-sync-row">
                  <SyncChip
                    label="AG"
                    entry={sub.syncStatus.antigravity}
                    onForceAdopt={() =>
                      void syncCustomSubagent(sub.id, true)
                        .then(() => loadSnapshot(false))
                        .catch((err) => setError(errorMessage(err, "Ghi đè thất bại.")))
                    }
                  />
                  <SyncChip
                    label="OC"
                    entry={sub.syncStatus.opencode}
                    onForceAdopt={() =>
                      void syncCustomSubagent(sub.id, true)
                        .then(() => loadSnapshot(false))
                        .catch((err) => setError(errorMessage(err, "Ghi đè thất bại.")))
                    }
                  />
                  <SyncChip
                    label="CX"
                    entry={sub.syncStatus.codex}
                    onForceAdopt={() =>
                      void syncCustomSubagent(sub.id, true)
                        .then(() => loadSnapshot(false))
                        .catch((err) => setError(errorMessage(err, "Ghi đè thất bại.")))
                    }
                  />
                </div>
              </div>
            ))}

            {externalSubagents.length > 0 && (
              <div className="ext-section">
                <h4 className="ext-section-title">
                  Subagents phát hiện bên ngoài ({externalSubagents.length})
                </h4>
                {externalSubagents.map((ext) => (
                  <div key={ext.id} className="ext-card ext-card--external">
                    <div className="ext-card-top">
                      <div>
                        <strong className="mono">@{ext.handle}</strong>{" "}
                        <span className="ext-badge">
                          {extensionAgentLabel(ext.sourceCli)}
                        </span>
                      </div>
                      <button
                        type="button"
                        className="btn btn--primary btn--sm"
                        disabled={busy}
                        onClick={() => void handleImportExternalSub(ext)}
                      >
                        Nhập
                      </button>
                    </div>
                    {ext.description && <p className="ext-card-desc">{ext.description}</p>}
                    <div className="ext-muted mono">{ext.sourcePath}</div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}

        {tab === "skills" && (
          <>
            {skills.length === 0 && (
              <p className="empty-state-desc">Không tìm thấy skill phù hợp.</p>
            )}
            {skills.map((sk) => (
              <div key={`${sk.scope}:${sk.workspacePath}:${sk.slug}:${sk.path}`} className="ext-card">
                <div className="ext-card-top">
                  <div>
                    <strong className="mono">/{sk.slug}</strong>{" "}
                    <span className="ext-badge">{sk.origin}</span>
                    <span className="ext-badge">{sk.scope}</span>
                  </div>
                  <div className="ext-card-actions">
                    {sk.editable && sk.path && (
                      <button
                        type="button"
                        className="btn btn--ghost btn--sm"
                        onClick={() => void openEditSkill(sk)}
                      >
                        Sửa
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn btn--ghost btn--sm"
                      onClick={() => {
                        setOverlaySkill(sk);
                        setOverlayBinding(sk.modelBinding ?? defaultBinding());
                      }}
                    >
                      Model
                    </button>
                    {sk.path && (
                      <button
                        type="button"
                        className="btn btn--ghost btn--sm"
                        onClick={() => {
                          setDupSkill(sk);
                          setDupSlug(`${sk.slug}-copy`);
                          setDupScope("global");
                          setDupWs(projects[0]?.path ?? "");
                        }}
                      >
                        Nhân bản
                      </button>
                    )}
                    {sk.editable && sk.path && (
                      <button
                        type="button"
                        className="btn btn--ghost btn--sm"
                        disabled={busy}
                        onClick={() => {
                          setBusy(true);
                          void deleteSkill(sk.path!)
                            .then(() => loadSnapshot(false))
                            .then(() => onStateChanged())
                            .catch((err) => setError(errorMessage(err, "Xóa skill thất bại.")))
                            .finally(() => setBusy(false));
                        }}
                      >
                        Xóa
                      </button>
                    )}
                  </div>
                </div>
                {sk.description && <p className="ext-card-desc">{sk.description}</p>}
                <div className="ext-muted">
                  Model: {formatModelBindingSummary(sk.modelBinding)}
                </div>
                {sk.scope === "global" && sk.editable && (
                  <div className="ext-sync-row">
                    <button
                      type="button"
                      className={`ext-seg-btn ${sk.syncTargets.antigravity ? "is-active" : ""}`}
                      disabled={busy}
                      onClick={() =>
                        void handleToggleSkillTarget(
                          sk,
                          "antigravity",
                          !sk.syncTargets.antigravity
                        )
                      }
                    >
                      AG symlink: {sk.syncTargets.antigravity ? "Bật" : "Tắt"}
                    </button>
                    <button
                      type="button"
                      className={`ext-seg-btn ${sk.syncTargets.opencode ? "is-active" : ""}`}
                      disabled={busy}
                      onClick={() =>
                        void handleToggleSkillTarget(
                          sk,
                          "opencode",
                          !sk.syncTargets.opencode
                        )
                      }
                    >
                      OC symlink: {sk.syncTargets.opencode ? "Bật" : "Tắt"}
                    </button>
                    <SyncChip label="Codex" entry={sk.syncStatus.codex} />
                  </div>
                )}
              </div>
            ))}
          </>
        )}

        {tab === "mcp" && (
          <>
            {mcpServers.length === 0 && (
              <p className="empty-state-desc">Chưa có MCP server nào.</p>
            )}
            {mcpServers.map((srv) => {
              const liveResult = probeResults[srv.id];
              const isProbing = Boolean(probingIds[srv.id]);
              return (
                <div key={srv.id} className="ext-card">
                  <div className="ext-card-top">
                    <div>
                      <strong>{srv.name}</strong>{" "}
                      <span className="ext-badge">{srv.transport}</span>
                      <span className="ext-badge">{srv.scope}</span>
                      {srv.lastTest && (
                        <span
                          className={`ext-badge ${
                            srv.lastTest.ok ? "ext-badge--ok" : "ext-badge--err"
                          }`}
                        >
                          {srv.lastTest.ok
                            ? `OK · ${srv.lastTest.toolCount} tools`
                            : "Lỗi"}
                        </span>
                      )}
                    </div>
                    <div className="ext-card-actions">
                      <button
                        type="button"
                        className="btn btn--ghost btn--sm"
                        disabled={isProbing}
                        onClick={() => void handleTestMcp(srv.id)}
                      >
                        {isProbing ? "Đang thử..." : "Kiểm tra"}
                      </button>
                      <button
                        type="button"
                        className="btn btn--ghost btn--sm"
                        onClick={() => openEditMcp(srv)}
                      >
                        Sửa
                      </button>
                      <button
                        type="button"
                        className="btn btn--ghost btn--sm"
                        disabled={busy}
                        onClick={() => {
                          setBusy(true);
                          void deleteMcpServer(srv.id)
                            .then(() => loadSnapshot(false))
                            .then(() => onStateChanged())
                            .catch((err) => setError(errorMessage(err, "Xóa thất bại.")))
                            .finally(() => setBusy(false));
                        }}
                      >
                        Xóa
                      </button>
                    </div>
                  </div>
                  <div className="ext-muted mono">
                    {srv.transport === "stdio"
                      ? `${srv.command ?? ""} ${(srv.args ?? []).join(" ")}`.trim()
                      : srv.url}
                  </div>
                  <div className="ext-sync-row">
                    <SyncChip
                      label="AG"
                      entry={srv.syncStatus.antigravity}
                      onForceAdopt={() =>
                        void syncMcpServer(srv.id, {
                          forceAdopt: true,
                          forceAdoptCli: "antigravity",
                        })
                          .then(() => loadSnapshot(false))
                          .catch((err) => setError(errorMessage(err, "Ghi đè thất bại.")))
                      }
                    />
                    <SyncChip
                      label="OC"
                      entry={srv.syncStatus.opencode}
                      onForceAdopt={() =>
                        void syncMcpServer(srv.id, {
                          forceAdopt: true,
                          forceAdoptCli: "opencode",
                        })
                          .then(() => loadSnapshot(false))
                          .catch((err) => setError(errorMessage(err, "Ghi đè thất bại.")))
                      }
                    />
                    <SyncChip
                      label="CX"
                      entry={srv.syncStatus.codex}
                      onForceAdopt={() =>
                        void syncMcpServer(srv.id, {
                          forceAdopt: true,
                          forceAdoptCli: "codex",
                        })
                          .then(() => loadSnapshot(false))
                          .catch((err) => setError(errorMessage(err, "Ghi đè thất bại.")))
                      }
                    />
                  </div>
                  {liveResult && expandedProbeId === srv.id && (
                    <McpTestPanel result={liveResult} />
                  )}
                </div>
              );
            })}

            {externalMcp.length > 0 && (
              <div className="ext-section">
                <h4 className="ext-section-title">
                  MCP phát hiện bên ngoài ({externalMcp.length})
                </h4>
                {externalMcp.map((ext) => (
                  <div key={ext.id} className="ext-card ext-card--external">
                    <div className="ext-card-top">
                      <div>
                        <strong>{ext.name}</strong>{" "}
                        <span className="ext-badge">
                          {extensionAgentLabel(ext.sourceCli)}
                        </span>
                        <span className="ext-badge">{ext.transport}</span>
                      </div>
                      <button
                        type="button"
                        className="btn btn--primary btn--sm"
                        disabled={busy}
                        onClick={() => void handleImportExternalMcp(ext)}
                      >
                        Nhập
                      </button>
                    </div>
                    <div className="ext-muted mono">{ext.sourcePath}</div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </div>

      {/* Subagent Editor Modal */}
      {subModalOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setSubModalOpen(false);
          }}
        >
          <div className="sheet-panel">
            <div className="sheet-header">
              <h3>{editingSubId ? "Sửa Subagent" : "Tạo Custom Subagent"}</h3>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setSubModalOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body ext-form">
              <div className="ext-grid-2">
                <label className="ext-field">
                  <span>Handle (@...)</span>
                  <input
                    type="text"
                    className="text-input mono"
                    placeholder="reviewer"
                    value={subHandle}
                    onChange={(e) => setSubHandle(e.target.value)}
                  />
                </label>
                <label className="ext-field">
                  <span>Tên hiển thị</span>
                  <input
                    type="text"
                    className="text-input"
                    placeholder="Code Reviewer"
                    value={subName}
                    onChange={(e) => setSubName(e.target.value)}
                  />
                </label>
              </div>
              <label className="ext-field">
                <span>Mô tả</span>
                <input
                  type="text"
                  className="text-input"
                  value={subDesc}
                  onChange={(e) => setSubDesc(e.target.value)}
                />
              </label>
              <label className="ext-field">
                <span>Hướng dẫn hệ thống (Instructions)</span>
                <textarea
                  className="text-area"
                  rows={4}
                  value={subInstr}
                  onChange={(e) => setSubInstr(e.target.value)}
                />
              </label>
              <div className="ext-grid-2">
                <label className="ext-field">
                  <span>Quyền hạn</span>
                  <select
                    className="select-input"
                    value={subPerm}
                    onChange={(e) => setSubPerm(e.target.value)}
                  >
                    <option value="default">Mặc định</option>
                    <option value="read_only">Chỉ đọc (Read-only)</option>
                  </select>
                </label>
                <label className="ext-field">
                  <span>Skills ưu tiên (cách nhau dấu phẩy)</span>
                  <input
                    type="text"
                    className="text-input"
                    placeholder="tdd, debug"
                    value={subSkills}
                    onChange={(e) => setSubSkills(e.target.value)}
                  />
                </label>
              </div>
              <div className="ext-grid-2">
                <label className="ext-field">
                  <span>Phạm vi</span>
                  <select
                    className="select-input"
                    value={subScope}
                    onChange={(e) => setSubScope(e.target.value as ExtensionScope)}
                  >
                    <option value="global">Global</option>
                    <option value="project">Project</option>
                  </select>
                </label>
                {subScope === "project" && (
                  <label className="ext-field">
                    <span>Project</span>
                    <select
                      className="select-input"
                      value={subWs}
                      onChange={(e) => setSubWs(e.target.value)}
                    >
                      {projects.map((p) => (
                        <option key={p.id} value={p.path}>
                          {p.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
              </div>
              <div className="ext-sync-row">
                {(["antigravity", "opencode", "codex"] as const).map((cli) => (
                  <button
                    key={cli}
                    type="button"
                    className={`ext-seg-btn ${subTargets[cli] ? "is-active" : ""}`}
                    onClick={() =>
                      setSubTargets({ ...subTargets, [cli]: !subTargets[cli] })
                    }
                  >
                    {extensionAgentLabel(cli)}
                  </button>
                ))}
              </div>
              <ModelBindingFields
                value={subBinding}
                onChange={setSubBinding}
                showAntigravityTier
              />
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy}
                onClick={() => void saveSubagent()}
              >
                {busy ? "Đang lưu..." : "Lưu Subagent"}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Skill Create/Edit Modal */}
      {skillModalOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setSkillModalOpen(false);
          }}
        >
          <div className="sheet-panel">
            <div className="sheet-header">
              <h3>{editingSkillPath ? `Sửa /${skillSlug}` : "Tạo Skill mới"}</h3>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setSkillModalOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body ext-form">
              {!editingSkillPath && (
                <div className="ext-grid-2">
                  <label className="ext-field">
                    <span>Slug</span>
                    <input
                      type="text"
                      className="text-input mono"
                      placeholder="my-skill"
                      value={skillSlug}
                      onChange={(e) => setSkillSlug(e.target.value)}
                    />
                  </label>
                  <label className="ext-field">
                    <span>Phạm vi</span>
                    <select
                      className="select-input"
                      value={skillScope}
                      onChange={(e) =>
                        setSkillScope(e.target.value as ExtensionScope)
                      }
                    >
                      <option value="global">Global</option>
                      <option value="project">Project</option>
                    </select>
                  </label>
                </div>
              )}
              {!editingSkillPath && skillScope === "project" && (
                <label className="ext-field">
                  <span>Project</span>
                  <select
                    className="select-input"
                    value={skillWs}
                    onChange={(e) => setSkillWs(e.target.value)}
                  >
                    {projects.map((p) => (
                      <option key={p.id} value={p.path}>
                        {p.name}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <label className="ext-field">
                <span>Mô tả</span>
                <input
                  type="text"
                  className="text-input"
                  value={skillDesc}
                  onChange={(e) => setSkillDesc(e.target.value)}
                />
              </label>
              <label className="ext-field">
                <span>Nội dung SKILL.md</span>
                <textarea
                  className="text-area mono"
                  rows={8}
                  value={skillBody}
                  onChange={(e) => setSkillBody(e.target.value)}
                />
              </label>
              <ModelBindingFields
                value={skillBinding}
                onChange={setSkillBinding}
              />
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy}
                onClick={() => void saveSkill()}
              >
                {busy ? "Đang lưu..." : "Lưu Skill"}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Skill Model Overlay Modal */}
      {overlaySkill && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setOverlaySkill(null);
          }}
        >
          <div className="sheet-panel">
            <div className="sheet-header">
              <h3>Model Binding · /{overlaySkill.slug}</h3>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setOverlaySkill(null)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body ext-form">
              <ModelBindingFields
                value={overlayBinding}
                onChange={setOverlayBinding}
              />
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy}
                onClick={() => {
                  setBusy(true);
                  void updateSkillOverlay({
                    overlayKey: overlaySkill.overlayKey,
                    scope: overlaySkill.scope,
                    projectId: overlaySkill.projectId,
                    workspacePath: overlaySkill.workspacePath,
                    slug: overlaySkill.slug,
                    modelBinding: overlayBinding,
                  })
                    .then(() => {
                      setOverlaySkill(null);
                      setNotice("Đã lưu model binding cho skill.");
                      return loadSnapshot(false);
                    })
                    .then(() => onStateChanged())
                    .catch((err) => setError(errorMessage(err, "Lưu overlay thất bại.")))
                    .finally(() => setBusy(false));
                }}
              >
                Lưu Model Binding
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Duplicate Skill Modal */}
      {dupSkill && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setDupSkill(null);
          }}
        >
          <div className="sheet-panel">
            <div className="sheet-header">
              <h3>Nhân bản /{dupSkill.slug}</h3>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setDupSkill(null)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body ext-form">
              <label className="ext-field">
                <span>Slug mới</span>
                <input
                  type="text"
                  className="text-input mono"
                  value={dupSlug}
                  onChange={(e) => setDupSlug(e.target.value)}
                />
              </label>
              <label className="ext-field">
                <span>Phạm vi đích</span>
                <select
                  className="select-input"
                  value={dupScope}
                  onChange={(e) => setDupScope(e.target.value as ExtensionScope)}
                >
                  <option value="global">Global</option>
                  <option value="project">Project</option>
                </select>
              </label>
              {dupScope === "project" && (
                <label className="ext-field">
                  <span>Project</span>
                  <select
                    className="select-input"
                    value={dupWs}
                    onChange={(e) => setDupWs(e.target.value)}
                  >
                    {projects.map((p) => (
                      <option key={p.id} value={p.path}>
                        {p.name}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <button
                type="button"
                className="btn btn--primary"
                disabled={busy}
                onClick={() => {
                  setBusy(true);
                  void duplicateSkill({
                    sourcePath: dupSkill.path!,
                    targetSlug: dupSlug.trim(),
                    targetScope: dupScope,
                    targetWorkspacePath: dupScope === "project" ? dupWs : "",
                  })
                    .then(() => {
                      setDupSkill(null);
                      setNotice("Đã nhân bản skill.");
                      return loadSnapshot(false);
                    })
                    .then(() => onStateChanged())
                    .catch((err) => setError(errorMessage(err, "Nhân bản thất bại.")))
                    .finally(() => setBusy(false));
                }}
              >
                Nhân bản
              </button>
            </div>
          </div>
        </div>
      )}

      {/* MCP Create/Edit Modal */}
      {mcpModalOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setMcpModalOpen(false);
          }}
        >
          <div className="sheet-panel">
            <div className="sheet-header">
              <h3>{editingMcpId ? `Sửa MCP · ${mcpName}` : "Thêm MCP Server"}</h3>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setMcpModalOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body ext-form">
              <div className="ext-grid-2">
                <label className="ext-field">
                  <span>Tên server</span>
                  <input
                    type="text"
                    className="text-input mono"
                    placeholder="docs-mcp"
                    value={mcpName}
                    onChange={(e) => setMcpName(e.target.value)}
                  />
                </label>
                <label className="ext-field">
                  <span>Giao thức</span>
                  <select
                    className="select-input"
                    value={mcpTransport}
                    onChange={(e) =>
                      setMcpTransport(e.target.value as MCPTransport)
                    }
                  >
                    <option value="stdio">stdio</option>
                    <option value="http">http</option>
                  </select>
                </label>
              </div>
              <label className="ext-field">
                <span>Mô tả</span>
                <input
                  type="text"
                  className="text-input"
                  value={mcpDesc}
                  onChange={(e) => setMcpDesc(e.target.value)}
                />
              </label>

              {mcpTransport === "stdio" ? (
                <>
                  <label className="ext-field">
                    <span>Command</span>
                    <input
                      type="text"
                      className="text-input mono"
                      placeholder="npx"
                      value={mcpCmd}
                      onChange={(e) => setMcpCmd(e.target.value)}
                    />
                  </label>
                  <label className="ext-field">
                    <span>Args (cách nhau khoảng trắng)</span>
                    <input
                      type="text"
                      className="text-input mono"
                      placeholder="-y @modelcontextprotocol/server-filesystem /tmp"
                      value={mcpArgs}
                      onChange={(e) => setMcpArgs(e.target.value)}
                    />
                  </label>
                  <SecretKvEditor
                    label="Biến môi trường (Env)"
                    rows={mcpEnv}
                    onChange={setMcpEnv}
                  />
                </>
              ) : (
                <>
                  <label className="ext-field">
                    <span>URL</span>
                    <input
                      type="url"
                      className="text-input mono"
                      placeholder="https://example.com/mcp"
                      value={mcpUrl}
                      onChange={(e) => setMcpUrl(e.target.value)}
                    />
                  </label>
                  <SecretKvEditor
                    label="HTTP Headers"
                    rows={mcpHeaders}
                    onChange={setMcpHeaders}
                  />
                </>
              )}

              <div className="ext-grid-2">
                <label className="ext-field">
                  <span>Phạm vi</span>
                  <select
                    className="select-input"
                    value={mcpScope}
                    onChange={(e) => setMcpScope(e.target.value as ExtensionScope)}
                  >
                    <option value="global">Global</option>
                    <option value="project">Project</option>
                  </select>
                </label>
                {mcpScope === "project" && (
                  <label className="ext-field">
                    <span>Project</span>
                    <select
                      className="select-input"
                      value={mcpWs}
                      onChange={(e) => setMcpWs(e.target.value)}
                    >
                      {projects.map((p) => (
                        <option key={p.id} value={p.path}>
                          {p.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
              </div>

              <div className="ext-sync-row">
                {(["antigravity", "opencode", "codex"] as const).map((cli) => (
                  <button
                    key={cli}
                    type="button"
                    className={`ext-seg-btn ${mcpTargets[cli] ? "is-active" : ""}`}
                    onClick={() =>
                      setMcpTargets({ ...mcpTargets, [cli]: !mcpTargets[cli] })
                    }
                  >
                    {extensionAgentLabel(cli)}
                  </button>
                ))}
              </div>

              <div className="ext-modal-actions">
                <button
                  type="button"
                  className="btn btn--ghost"
                  disabled={draftTesting}
                  onClick={() => void handleTestDraft()}
                >
                  {draftTesting ? "Đang kiểm tra..." : "Thử kết nối nháp"}
                </button>
                <button
                  type="button"
                  className="btn btn--primary"
                  disabled={busy}
                  onClick={() => void saveMcp()}
                >
                  {busy ? "Đang lưu..." : "Lưu MCP"}
                </button>
              </div>
              {draftTestResult && <McpTestPanel result={draftTestResult} />}
            </div>
          </div>
        </div>
      )}

      {/* Import MCP JSON Modal */}
      {importJsonOpen && (
        <div
          className="sheet-backdrop"
          onClick={(e) => {
            if (e.target === e.currentTarget) setImportJsonOpen(false);
          }}
        >
          <div className="sheet-panel">
            <div className="sheet-header">
              <h3>Nhập MCP từ JSON / JSONC</h3>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setImportJsonOpen(false)}
              >
                ×
              </button>
            </div>
            <div className="sheet-body ext-form">
              <textarea
                className="text-area mono"
                rows={7}
                placeholder='{"mcpServers": {"docs": {"command": "npx", "args": ["-y", "docs-mcp"]}}}'
                value={importRaw}
                onChange={(e) => setImportRaw(e.target.value)}
              />
              <div className="ext-grid-2">
                <label className="ext-field">
                  <span>Phạm vi</span>
                  <select
                    className="select-input"
                    value={importScope}
                    onChange={(e) =>
                      setImportScope(e.target.value as ExtensionScope)
                    }
                  >
                    <option value="global">Global</option>
                    <option value="project">Project</option>
                  </select>
                </label>
                {importScope === "project" && (
                  <label className="ext-field">
                    <span>Project</span>
                    <select
                      className="select-input"
                      value={importWs}
                      onChange={(e) => setImportWs(e.target.value)}
                    >
                      {projects.map((p) => (
                        <option key={p.id} value={p.path}>
                          {p.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
              </div>
              <div className="ext-modal-actions">
                <button
                  type="button"
                  className="btn btn--ghost"
                  disabled={busy}
                  onClick={() => {
                    setBusy(true);
                    setError(null);
                    void importMcpJson({
                      raw: importRaw,
                      scope: importScope,
                      workspacePath: importScope === "project" ? importWs : "",
                      dryRun: true,
                    })
                      .then((res) => setImportPreview(res.preview))
                      .catch((err) => setError(errorMessage(err, "JSON không hợp lệ.")))
                      .finally(() => setBusy(false));
                  }}
                >
                  Xem trước
                </button>
                <button
                  type="button"
                  className="btn btn--primary"
                  disabled={busy}
                  onClick={() => {
                    setBusy(true);
                    setError(null);
                    void importMcpJson({
                      raw: importRaw,
                      scope: importScope,
                      workspacePath: importScope === "project" ? importWs : "",
                      dryRun: false,
                    })
                      .then((res) => {
                        setImportJsonOpen(false);
                        setNotice(
                          `Đã nhập ${(res.created ?? res.preview).length} MCP server.`
                        );
                        return loadSnapshot(false);
                      })
                      .then(() => onStateChanged())
                      .catch((err) => setError(errorMessage(err, "Nhập JSON thất bại.")))
                      .finally(() => setBusy(false));
                  }}
                >
                  Nhập vào hệ thống
                </button>
              </div>
              {importPreview.length > 0 && (
                <div className="ext-tools-list">
                  <div className="ext-muted">
                    Xem trước ({importPreview.length}):
                  </div>
                  {importPreview.map((p) => (
                    <div key={p.name} className="ext-tool-item">
                      <strong>{p.name}</strong> ·{" "}
                      <span className="ext-badge">{p.transport}</span>{" "}
                      <span className="ext-muted mono">
                        {p.transport === "stdio" ? p.command : p.url}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
