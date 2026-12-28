import { COMPOSER_FILE_ACCEPT, validateDeviceFile } from "./attachments.ts";
import type {
  AgentModelCatalog,
  AgentModelInfo,
  AgentType,
  CodingAgentSettings,
} from "../types.ts";

export type SelectableAgentType =
  | "antigravity"
  | "cline"
  | "cursor"
  | "devin"
  | "opencode"
  | "codex";

export const CLINE_IMAGE_UNSUPPORTED_MESSAGE =
  "Cline only supports text files, not images.";

const IMAGE_ACCEPT_TOKENS = new Set([
  "image/*",
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".gif",
]);

/** Reports whether branching / sub-session creation is allowed from the agent's sessions. */
export function canBranchOrCreateSubSession(agentType: AgentType): boolean {
  return agentType === "antigravity";
}

/** Returns true for agents the composer can send prompts to. */
export function isPromptCapableAgent(agentType: AgentType): boolean {
  return (
    agentType === "antigravity" ||
    agentType === "cline" ||
    agentType === "cursor" ||
    agentType === "devin" ||
    agentType === "opencode" ||
    agentType === "codex"
  );
}

/** Reports whether the agent's model is shown read-only (all 6 supported agents are unlocked). */
export function isModelReadOnlyAgent(agentType: AgentType): boolean {
  return !isPromptCapableAgent(agentType);
}

/** Infers the owning agent from an app-managed session id prefix. */
export function inferAgentTypeFromSessionId(
  sessionId: string | null | undefined
): AgentType {
  const id = String(sessionId ?? "").trim();
  if (id.startsWith("cline-")) return "cline";
  if (id.startsWith("cursor-")) return "cursor";
  if (id.startsWith("devin-")) return "devin";
  if (id.startsWith("opencode-")) return "opencode";
  if (id.startsWith("codex-")) return "codex";
  return "antigravity";
}

function catalogKeyForAgent(
  agentType: AgentType
): keyof Omit<AgentModelCatalog, "updatedAtMs"> | null {
  switch (agentType) {
    case "antigravity":
      return "antigravity";
    case "opencode":
      return "opencode";
    case "codex":
      return "codex";
    case "cline":
      return "cline";
    case "cursor":
      return "cursor";
    case "devin":
      return "devin";
    default:
      return null;
  }
}

/** Returns discovered models for `agentType`, falling back to legacy `availableModels` for Antigravity only. */
export function modelsForAgent(
  catalog: AgentModelCatalog | null | undefined,
  agentType: AgentType,
  fallbackAvailableModels: AgentModelInfo[] = []
): AgentModelInfo[] {
  const key = catalogKeyForAgent(agentType);
  if (!key) return [];
  const slice = catalog?.[key];
  if (Array.isArray(slice) && slice.length > 0) {
    return slice;
  }
  return agentType === "antigravity" ? fallbackAvailableModels : [];
}

/** Returns whether `agentType` is enabled under `settings` (defaults to true for integrated agents). */
export function isAgentEnabled(
  settings: CodingAgentSettings | null | undefined,
  agentType: AgentType
): boolean {
  if (!isPromptCapableAgent(agentType)) return false;
  const disabled = settings?.disabledAgents ?? [];
  return !disabled.includes(agentType);
}

/** Returns the effective default coding agent (falling back to the first enabled integrated agent). */
export function effectiveDefaultAgent(
  settings: CodingAgentSettings | null | undefined
): SelectableAgentType {
  const configured = settings?.defaultAgent;
  if (
    configured &&
    isPromptCapableAgent(configured) &&
    isAgentEnabled(settings, configured)
  ) {
    return configured as SelectableAgentType;
  }
  const firstEnabled = SUPPORTED_AGENT_OPTIONS.find((opt) =>
    isAgentEnabled(settings, opt.value)
  );
  return firstEnabled ? firstEnabled.value : "antigravity";
}

/** Returns only the integrated agent options enabled in Settings. */
export function enabledAgentOptions(
  settings: CodingAgentSettings | null | undefined
): ReadonlyArray<{ value: SelectableAgentType; label: string }> {
  return SUPPORTED_AGENT_OPTIONS.filter((opt) =>
    isAgentEnabled(settings, opt.value)
  );
}

/** Returns the default model id for `agentType`, preferring saved Settings override over catalog `isDefault`. */
export function defaultModelIdForAgent(
  catalog: AgentModelCatalog | null | undefined,
  agentType: AgentType,
  fallbackDefaultModelId: string | null = null,
  settings?: CodingAgentSettings | null
): string | null {
  const userOverride = settings?.defaultModels?.[agentType]?.trim();
  if (userOverride) return userOverride;
  const models = modelsForAgent(catalog, agentType, []);
  const marked = models.find((m) => m.isDefault);
  if (marked) return marked.id;
  return agentType === "antigravity" ? fallbackDefaultModelId : null;
}

/** Merges a non-empty `modelsDiscovered` slice into `catalog` for `agentType` without clobbering other agents. */
export function mergeDiscoveredModelsIntoCatalog(
  catalog: AgentModelCatalog,
  agentType: AgentType,
  models: AgentModelInfo[],
  currentModelId: string | null
): AgentModelCatalog {
  const key = catalogKeyForAgent(agentType);
  if (!key || !Array.isArray(models) || models.length === 0) {
    return catalog;
  }
  const normalizedCurrent = String(currentModelId ?? "").trim();
  const hasCurrent =
    normalizedCurrent.length > 0 &&
    models.some((m) => m.id === normalizedCurrent);
  const nextSlice = models.map((m) =>
    hasCurrent ? { ...m, isDefault: m.id === normalizedCurrent } : { ...m }
  );
  return {
    ...catalog,
    [key]: nextSlice,
  };
}

export const SUPPORTED_AGENT_OPTIONS: ReadonlyArray<{
  value: SelectableAgentType;
  label: string;
}> = [
  { value: "antigravity", label: "Antigravity" },
  { value: "cline", label: "Cline" },
  { value: "cursor", label: "Grok Build" },
  { value: "devin", label: "Devin" },
  { value: "opencode", label: "OpenCode" },
  { value: "codex", label: "Codex" },
];

/** Resolves the effective model id for a target agent mid-session without leaking the old agent's model id. */
export function resolveSessionModelForTargetAgent(
  catalog: AgentModelCatalog | null | undefined,
  session: { agentType: AgentType; model: string },
  targetAgent: AgentType,
  selectedModel: string,
  fallbackDefaultModelId: string | null = null
): string {
  const explicit = selectedModel.trim();
  if (explicit) return explicit;
  if (targetAgent === session.agentType && session.model.trim()) {
    return session.model.trim();
  }
  return defaultModelIdForAgent(catalog, targetAgent, fallbackDefaultModelId) ?? "";
}

/** Formats a readable `<select>` option label including provider when present. */
export function formatModelOptionLabel(model: AgentModelInfo): string {
  const base = (model.name || "").trim() || model.id;
  const provider = (model.provider || "").trim();
  return provider ? `${base} (${provider})` : base;
}

/** Returns the Vietnamese display name for an agent id. */
export function agentDisplayName(agentType: AgentType): string {
  switch (agentType) {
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
    default:
      return String(agentType);
  }
}

/** Reports whether the agent accepts raster image attachments in prompts. */
export function supportsImagesForAgent(agentType: AgentType): boolean {
  return (
    agentType === "antigravity" ||
    agentType === "cursor" ||
    agentType === "devin" ||
    agentType === "opencode" ||
    agentType === "codex"
  );
}

/** Returns the file input `accept` string for the given agent. */
export function fileAcceptForAgent(agentType: AgentType): string {
  if (supportsImagesForAgent(agentType)) return COMPOSER_FILE_ACCEPT;
  return COMPOSER_FILE_ACCEPT.split(",")
    .map((token) => token.trim())
    .filter(
      (token) =>
        token.length > 0 &&
        !token.startsWith("image/") &&
        !IMAGE_ACCEPT_TOKENS.has(token.toLowerCase())
    )
    .join(",");
}

/**
 * Splits picked/pasted/dropped files into those allowed for the agent and the
 * number of image files rejected because the agent cannot read images.
 */
export function partitionDeviceFilesForAgent(
  agentType: AgentType,
  files: File[]
): { allowed: File[]; rejectedImageCount: number } {
  if (supportsImagesForAgent(agentType)) {
    return { allowed: files, rejectedImageCount: 0 };
  }
  const allowed: File[] = [];
  let rejectedImageCount = 0;
  for (const file of files) {
    if (validateDeviceFile(file).isImage) {
      rejectedImageCount += 1;
    } else {
      allowed.push(file);
    }
  }
  return { allowed, rejectedImageCount };
}

/** Reports whether any attachment chip is an image. */
export function hasImageAttachment(
  items: Array<{ isImage?: boolean }>
): boolean {
  return items.some((item) => Boolean(item.isImage));
}

/** Builds the agent-related fields for `POST /api/sessions`. */
export function buildCreateSessionAgentFields(
  agentType: SelectableAgentType,
  model: string
): { agentType: SelectableAgentType; model?: string } {
  if (isModelReadOnlyAgent(agentType)) {
    return { agentType };
  }
  const trimmed = model.trim();
  return trimmed ? { agentType, model: trimmed } : { agentType };
}

const CLINE_PERMISSION_TOOL_LABELS: Record<string, string> = {
  execute_command: "Run command",
  run_command: "Run command",
  read_file: "Read file",
  write_to_file: "Write file",
  write_file: "Write file",
  replace_in_file: "Edit file",
  edit_file: "Edit file",
  apply_patch: "Edit file",
  search_files: "Search files",
  find_files: "Search files",
  list_files: "Search files",
  list_dir: "Search files",
  web_fetch: "Web fetch",
  web_search: "Web search",
  browser_action: "Browser action",
  file_change: "File change",
  request_permissions: "Request permissions",
};

/** Returns a short Vietnamese label for common Cline permission tool names. */
export function permissionToolLabel(toolName: string): string {
  const trimmed = String(toolName ?? "").trim();
  if (!trimmed) return "Cline tool";
  const normalized = trimmed.toLowerCase().replace(/[\s-]+/g, "_");
  return CLINE_PERMISSION_TOOL_LABELS[normalized] ?? trimmed;
}

/** Formats a compact model label using catalog display name (stripping redundant provider/) or provider-stripped ID. */
export function formatModelShortLabel(
  modelId: string | null | undefined,
  models: readonly AgentModelInfo[] = []
): string {
  const cleanId = String(modelId ?? "").trim();
  if (!cleanId) return "";
  const found = models.find((m) => m.id === cleanId);
  if (found) {
    const name = String(found.name ?? "").trim();
    if (name) {
      const provider = String(found.provider ?? "").trim();
      if (provider && name.startsWith(`${provider}/`)) {
        const rest = name.slice(provider.length + 1).trim();
        if (rest) return rest;
      }
      return name;
    }
  }
  const slashIdx = cleanId.indexOf("/");
  if (slashIdx > 0 && slashIdx < cleanId.length - 1) {
    return cleanId.slice(slashIdx + 1);
  }
  return cleanId;
}

/** Returns true when `permId` belongs to an external permission source (Hook bridge or Antigravity LS). */
export function isExternalPermissionId(permId: string): boolean {
  return (
    permId.startsWith("hook-perm-") ||
    /-ls-[0-9a-fA-F]{8}-\d+-.+$/.test(permId)
  );
}
