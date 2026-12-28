import type {
  AgentType,
  CustomSubagent,
  ExtensionModelBinding,
  ExtensionSyncState,
  ExtensionsTab,
  ManagedSkillOverlay,
  SkillInfo,
} from "../types";

export const ALL_EXTENSION_AGENTS: readonly AgentType[] = [
  "antigravity",
  "opencode",
  "codex",
  "cline",
  "cursor",
  "devin",
];

const RESERVED_SUBAGENT_HANDLES = new Set([
  "agy",
  "antigravity",
  "opencode",
  "oc",
  "codex",
  "cline",
  "cursor",
  "devin",
  "all",
]);

const SECRET_KEY_SUBSTRINGS = [
  "KEY",
  "TOKEN",
  "SECRET",
  "PASSWORD",
  "PASS",
  "AUTH",
  "CREDENTIAL",
  "PRIVATE",
  "COOKIE",
];

export const SUBAGENT_READ_ONLY_CONSTRAINT =
  "Constraint: Operate in read-only mode. Do not edit files or run destructive/mutating shell commands.";

export interface ParsedExtensionsRoute {
  open: boolean;
  tab: ExtensionsTab;
}

export function hashForExtensions(tab: ExtensionsTab = "subagents"): string {
  return `#/extensions/${tab}`;
}

export function parseExtensionsRouteFromHash(hash: string): ParsedExtensionsRoute {
  const clean = hash.replace(/^#\/?/, "").split("?")[0] ?? "";
  if (clean === "extensions") {
    return { open: true, tab: "subagents" };
  }
  if (!clean.startsWith("extensions/")) {
    return { open: false, tab: "subagents" };
  }
  const seg = clean.slice("extensions/".length).split("/")[0]?.toLowerCase();
  if (seg === "skills" || seg === "mcp" || seg === "subagents") {
    return { open: true, tab: seg };
  }
  return { open: true, tab: "subagents" };
}

export function isLikelySecretKey(key: string): boolean {
  const upper = key.trim().toUpperCase();
  if (!upper) return false;
  return SECRET_KEY_SUBSTRINGS.some((sub) => upper.includes(sub));
}

export function syncStateLabel(state: ExtensionSyncState): string {
  switch (state) {
    case "synced":
      return "Synced";
    case "disabled":
      return "Disabled";
    case "unsupported":
      return "Unsupported";
    case "conflict":
      return "Conflict";
    case "error":
      return "Error";
    case "auto_loaded":
      return "Auto-loaded";
    default:
      return String(state);
  }
}

export function extensionAgentLabel(agent: AgentType | string): string {
  switch (String(agent).toLowerCase()) {
    case "antigravity":
      return "Antigravity";
    case "opencode":
      return "OpenCode";
    case "codex":
      return "Codex";
    case "cline":
      return "Cline";
    case "cursor":
      return "Grok Build";
    case "devin":
      return "Devin";
    case "claude":
      return "Claude";
    default:
      return String(agent);
  }
}

export function formatModelBindingSummary(binding?: ExtensionModelBinding): string {
  if (!binding || !binding.mode || binding.mode === "inherit") {
    return "Inherited";
  }
  if (binding.mode === "pinned") {
    const agent = binding.pinnedAgent
      ? extensionAgentLabel(binding.pinnedAgent)
      : "Pinned";
    const model = (binding.pinnedModel ?? "").trim();
    return model ? `Pinned: ${agent} (${model})` : `Pinned: ${agent}`;
  }
  const configured = ALL_EXTENSION_AGENTS.filter((a) =>
    Boolean((binding.modelsByAgent?.[a] ?? "").trim())
  );
  if (configured.length === 0) {
    return "By CLI (Inherited)";
  }
  return `By CLI (${configured.map(extensionAgentLabel).join(", ")})`;
}

export function getScopedSubagents(
  subagents: readonly CustomSubagent[],
  workspacePath?: string,
  projectId?: string
): CustomSubagent[] {
  const normWs = (workspacePath ?? "").trim().replace(/\/+$/, "");
  const cleanPid = (projectId ?? "").trim();
  const byHandle = new Map<string, CustomSubagent>();

  for (const sub of subagents) {
    if (sub.scope !== "global") continue;
    byHandle.set(sub.handle.trim().toLowerCase() || `id:${sub.id}`, sub);
  }

  if (normWs || cleanPid) {
    for (const sub of subagents) {
      if (sub.scope !== "project") continue;
      const subPid = (sub.projectId ?? "").trim();
      const subWs = (sub.workspacePath ?? "").trim().replace(/\/+$/, "");
      const matched =
        (Boolean(cleanPid) && Boolean(subPid) && subPid === cleanPid) ||
        (Boolean(normWs) && Boolean(subWs) && subWs === normWs);
      if (!matched) continue;
      byHandle.set(sub.handle.trim().toLowerCase() || `id:${sub.id}`, sub);
    }
  }

  return Array.from(byHandle.values());
}

export function findSkillModelOverlay(
  overlays: readonly ManagedSkillOverlay[],
  skill: SkillInfo
): ManagedSkillOverlay | undefined {
  const nameSlug = skill.name.trim().toLowerCase();
  const normPath = (skill.path ?? "").trim().replace(/\/+$/, "");
  const dirSlug = normPath
    ? normPath
        .replace(/\/SKILL\.md$/i, "")
        .split("/")
        .pop()
        ?.trim()
        .toLowerCase() ?? ""
    : "";

  if (normPath) {
    for (const ov of overlays) {
      if (ov.scope !== "project" || !(ov.workspacePath ?? "").trim()) continue;
      const ovSlug = ov.slug.trim().toLowerCase();
      const ovWs = (ov.workspacePath ?? "").trim().replace(/\/+$/, "");
      const slugMatch = (dirSlug && ovSlug === dirSlug) || (nameSlug && ovSlug === nameSlug);
      const inWs = normPath === ovWs || normPath.startsWith(`${ovWs}/`);
      if (slugMatch && inWs) {
        return ov;
      }
    }
  }

  for (const slug of [dirSlug, nameSlug]) {
    if (!slug) continue;
    const hit = overlays.find(
      (o) => o.scope === "global" && o.slug.trim().toLowerCase() === slug
    );
    if (hit) return hit;
  }
  return undefined;
}

export function resolveExtensionModelBinding(
  binding: ExtensionModelBinding | undefined,
  currentAgent: AgentType
): { agentType: AgentType; model?: string } {
  if (!binding || !binding.mode || binding.mode === "inherit") {
    return { agentType: currentAgent, model: undefined };
  }
  if (binding.mode === "per_agent") {
    const raw = binding.modelsByAgent?.[currentAgent];
    return {
      agentType: currentAgent,
      model: raw && raw.trim() ? raw.trim() : undefined,
    };
  }
  const agentType = binding.pinnedAgent ?? currentAgent;
  const model =
    binding.pinnedModel && binding.pinnedModel.trim()
      ? binding.pinnedModel.trim()
      : undefined;
  return { agentType, model };
}

export interface SkillModelHint {
  skillName: string;
  prevAgent: AgentType;
  prevModel: string;
  appliedAgent: AgentType;
  appliedModel: string;
}

export function resolveSkillModelAutoApply(params: {
  skill: SkillInfo;
  overlays?: readonly ManagedSkillOverlay[];
  currentAgent: AgentType;
  currentModel: string;
  existingHint?: SkillModelHint | null;
}): SkillModelHint | null {
  const overlay = findSkillModelOverlay(params.overlays ?? [], params.skill);
  const binding =
    overlay?.modelBinding && overlay.modelBinding.mode !== "inherit"
      ? overlay.modelBinding
      : params.skill.modelBinding && params.skill.modelBinding.mode !== "inherit"
        ? params.skill.modelBinding
        : undefined;
  if (!binding) return null;

  const resolved = resolveExtensionModelBinding(binding, params.currentAgent);
  const appliedModel = resolved.model ?? "";
  if (!appliedModel && resolved.agentType === params.currentAgent) {
    return null;
  }

  return {
    skillName: params.skill.name,
    prevAgent: params.existingHint ? params.existingHint.prevAgent : params.currentAgent,
    prevModel: params.existingHint ? params.existingHint.prevModel : params.currentModel,
    appliedAgent: resolved.agentType,
    appliedModel,
  };
}

export function buildSubagentHiddenContext(sub: CustomSubagent): string {
  const handle = sub.handle.trim().replace(/^@+/, "").toLowerCase() || sub.id || "subagent";
  const displayName = sub.name.trim() || handle;
  const lines = [`[Custom Subagent Role: ${displayName} (@${handle})]`];
  const instructions = sub.instructions.trim();
  if (instructions) {
    lines.push(instructions);
  }
  if (sub.permissionMode.trim().toLowerCase() === "read_only") {
    lines.push(SUBAGENT_READ_ONLY_CONSTRAINT);
  }
  const skills = (sub.skillNames ?? [])
    .map((s) => s.trim().replace(/^[/\$]+/, "").trim())
    .filter(Boolean)
    .map((s) => `/${s}`);
  if (skills.length > 0) {
    lines.push(`Preferred skills to apply when relevant: ${skills.join(", ")}`);
  }
  return lines.join("\n");
}

export function parseLeadingSubagentMention(
  prompt: string,
  scopedSubagents: readonly CustomSubagent[]
): { subagent: CustomSubagent; body: string } | null {
  const trimmed = prompt.trimStart();
  if (!trimmed.startsWith("@")) return null;
  const rest = trimmed.slice(1);
  const match = rest.match(/^([a-zA-Z0-9][a-zA-Z0-9_-]*)(?:\s+([\s\S]*)|$)/);
  if (!match) return null;
  const handle = match[1].toLowerCase();
  if (RESERVED_SUBAGENT_HANDLES.has(handle)) return null;
  const found = scopedSubagents.find(
    (s) => s.handle.trim().toLowerCase() === handle
  );
  if (!found) return null;
  return { subagent: found, body: (match[2] ?? "").trim() };
}
