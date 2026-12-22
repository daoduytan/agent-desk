import type { ChatMessage } from "../types.ts";

export interface ExtractedMarkdownToolFile {
  path: string;
  name: string;
  action: "created" | "updated";
}

export interface ParsedSessionFileTarget {
  path: string;
  line?: number;
  endLine?: number;
  kind: "markdown" | "code";
}

const CONTROL_CHARS_RE = /[\x00-\x1f\x7f]/;
const URL_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*\s*:/;
const LINE_FRAGMENT_RE = /^L(\d+)(?:-L?(\d+))?$/i;
const MARKDOWN_EXT_RE = /\.(?:md|markdown)$/i;

const ALLOWED_ENV_EXAMPLES = new Set([".env.example", ".env.sample", ".env.template"]);
const SECRET_EXACT_NAMES = new Set([".npmrc", ".netrc", ".pypirc"]);
const SECRET_EXTENSIONS = new Set([
  ".pem",
  ".key",
  ".p12",
  ".pfx",
  ".jks",
  ".keystore",
  ".kdbx",
]);

const ALLOWED_EXTENSIONLESS_NAMES = new Set([
  "makefile",
  "gnumakefile",
  "dockerfile",
  "justfile",
  "procfile",
  "jenkinsfile",
  "gemfile",
  "rakefile",
  "vagrantfile",
  "license",
  "readme",
  "changelog",
  ".gitignore",
  ".gitattributes",
  ".editorconfig",
  ".dockerignore",
  ".prettierrc",
  ".eslintrc",
]);

const ALLOWED_CODE_EXTENSIONS = new Set([
  ".go", ".ts", ".mts", ".cts", ".tsx", ".js", ".mjs", ".cjs", ".jsx",
  ".py", ".pyi", ".rs", ".java", ".kt", ".kts", ".swift",
  ".c", ".h", ".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx", ".cs",
  ".rb", ".php", ".sh", ".bash", ".zsh", ".fish", ".sql",
  ".html", ".htm", ".css", ".scss", ".less",
  ".json", ".jsonc", ".yaml", ".yml", ".toml", ".xml", ".svg",
  ".proto", ".graphql", ".gql", ".dockerfile", ".mk",
  ".vue", ".svelte", ".astro", ".prisma", ".tf", ".tfvars",
  ".ini", ".cfg", ".conf", ".txt", ".log", ".csv", ".tsv",
  ".diff", ".patch", ".mod", ".sum", ".lock", ".gradle", ".properties",
  ".scala", ".clj", ".cljs", ".ex", ".exs", ".erl", ".hrl",
  ".hs", ".ml", ".mli", ".lua", ".r", ".pl", ".pm",
  ".dart", ".zig", ".nim", ".v", ".sol", ".groovy",
  ".mdx", ".rst", ".tex", ".ps1", ".bat", ".cmd", ".cmake", ".nix", ".hcl",
]);

const LANGUAGE_LABELS: Record<string, string> = {
  markdown: "Markdown", md: "Markdown", go: "Go",
  typescript: "TypeScript", ts: "TypeScript", tsx: "TSX",
  javascript: "JavaScript", js: "JavaScript", jsx: "JSX",
  python: "Python", py: "Python", rust: "Rust", rs: "Rust",
  java: "Java", kotlin: "Kotlin", kt: "Kotlin", swift: "Swift",
  c: "C", cpp: "C++", "c++": "C++", csharp: "C#", cs: "C#",
  ruby: "Ruby", rb: "Ruby", php: "PHP",
  shell: "Shell", sh: "Shell", bash: "Shell", zsh: "Shell", fish: "Shell",
  sql: "SQL", html: "HTML", css: "CSS", scss: "SCSS", less: "Less",
  json: "JSON", yaml: "YAML", yml: "YAML", toml: "TOML", xml: "XML",
  protobuf: "Protobuf", proto: "Protobuf", graphql: "GraphQL",
  dockerfile: "Dockerfile", makefile: "Makefile",
  vue: "Vue", svelte: "Svelte", astro: "Astro", prisma: "Prisma",
  terraform: "Terraform", ini: "INI", text: "Text",
};

const EXT_TO_LANGUAGE: Record<string, string> = {
  ".md": "markdown", ".markdown": "markdown", ".go": "go",
  ".ts": "typescript", ".mts": "typescript", ".cts": "typescript", ".tsx": "tsx",
  ".js": "javascript", ".mjs": "javascript", ".cjs": "javascript", ".jsx": "jsx",
  ".py": "python", ".pyi": "python", ".rs": "rust",
  ".java": "java", ".kt": "kotlin", ".kts": "kotlin", ".swift": "swift",
  ".c": "c", ".h": "c", ".cpp": "cpp", ".cc": "cpp", ".cxx": "cpp",
  ".hpp": "cpp", ".hh": "cpp", ".hxx": "cpp", ".cs": "csharp",
  ".rb": "ruby", ".php": "php", ".sh": "shell", ".bash": "shell",
  ".zsh": "shell", ".fish": "shell", ".sql": "sql",
  ".html": "html", ".htm": "html", ".css": "css", ".scss": "scss", ".less": "less",
  ".json": "json", ".jsonc": "json", ".yaml": "yaml", ".yml": "yaml",
  ".toml": "toml", ".xml": "xml", ".svg": "xml", ".proto": "protobuf",
  ".graphql": "graphql", ".gql": "graphql", ".dockerfile": "dockerfile",
  ".mk": "makefile", ".vue": "vue", ".svelte": "svelte", ".astro": "astro",
  ".prisma": "prisma", ".tf": "terraform", ".tfvars": "terraform",
  ".ini": "ini", ".cfg": "ini", ".conf": "ini", ".txt": "text",
};

const CREATED_TOOLS = new Set(["write_to_file", "write_file", "create_file", "write"]);
const UPDATED_TOOLS = new Set([
  "replace_file_content",
  "multi_replace_file_content",
  "edit",
  "edit_file",
  "patch",
  "apply_patch",
  "file_change",
]);
const PATH_ARG_KEYS = [
  "TargetFile",
  "targetFile",
  "target_file",
  "Path",
  "path",
  "filePath",
  "file_path",
  "AbsolutePath",
  "absolutePath",
  "file",
  "filename",
];
const PATCH_FILE_HEADER_RE = /^\*{3}\s+(Add|Update)\s+File:\s*(.+)$/gm;

function baseFileName(filePath: string): string {
  const parts = filePath.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? filePath;
}

function fileExtensionLower(fileName: string): string {
  const dot = fileName.lastIndexOf(".");
  if (dot <= 0 || dot >= fileName.length - 1) return "";
  return fileName.slice(dot).toLowerCase();
}

export function isSecretOrGitPath(rawPath: string): boolean {
  const normalized = rawPath.replace(/\\/g, "/");
  for (const seg of normalized.split("/")) {
    if (seg.toLowerCase() === ".git") return true;
  }
  const base = baseFileName(normalized).toLowerCase();
  if (!base || base === "." || base === "..") return false;
  if (base === ".env" || base.startsWith(".env.")) {
    return !ALLOWED_ENV_EXAMPLES.has(base);
  }
  if (SECRET_EXACT_NAMES.has(base)) return true;
  if (
    base.startsWith("id_rsa") ||
    base.startsWith("id_dsa") ||
    base.startsWith("id_ecdsa") ||
    base.startsWith("id_ed25519")
  ) {
    return true;
  }
  const ext = fileExtensionLower(base);
  return Boolean(ext && SECRET_EXTENSIONS.has(ext));
}

export function isMarkdownPath(rawPath: string): boolean {
  if (typeof rawPath !== "string") return false;
  const trimmed = rawPath.trim();
  if (
    !trimmed ||
    CONTROL_CHARS_RE.test(trimmed) ||
    trimmed.endsWith("/") ||
    trimmed.endsWith("\\")
  ) {
    return false;
  }
  return MARKDOWN_EXT_RE.test(trimmed);
}

export function isSupportedCodeOrTextPath(rawPath: string): boolean {
  if (typeof rawPath !== "string") return false;
  const trimmed = rawPath.trim();
  if (
    !trimmed ||
    CONTROL_CHARS_RE.test(trimmed) ||
    trimmed.endsWith("/") ||
    trimmed.endsWith("\\")
  ) {
    return false;
  }
  if (isMarkdownPath(trimmed) || isSecretOrGitPath(trimmed)) return false;
  const base = baseFileName(trimmed).toLowerCase();
  if (!base || base === "." || base === "..") return false;
  if (
    ALLOWED_EXTENSIONLESS_NAMES.has(base) ||
    ALLOWED_ENV_EXAMPLES.has(base) ||
    base.startsWith("dockerfile.")
  ) {
    return true;
  }
  const ext = fileExtensionLower(base);
  return Boolean(ext && ALLOWED_CODE_EXTENSIONS.has(ext));
}

export function isSupportedSessionFilePath(rawPath: string): boolean {
  if (typeof rawPath !== "string") return false;
  const trimmed = rawPath.trim();
  if (
    !trimmed ||
    CONTROL_CHARS_RE.test(trimmed) ||
    trimmed.endsWith("/") ||
    trimmed.endsWith("\\")
  ) {
    return false;
  }
  if (isSecretOrGitPath(trimmed)) return false;
  return isMarkdownPath(trimmed) || isSupportedCodeOrTextPath(trimmed);
}

function normalizeLineRange(
  rawLine?: number,
  rawEndLine?: number
): { line?: number; endLine?: number } {
  if (typeof rawLine !== "number" || !Number.isFinite(rawLine) || rawLine < 1) {
    return {};
  }
  let start = Math.floor(rawLine);
  if (typeof rawEndLine === "number" && Number.isFinite(rawEndLine) && rawEndLine >= 1) {
    let end = Math.floor(rawEndLine);
    if (end < start) {
      const tmp = start;
      start = end;
      end = tmp;
    }
    return end > start ? { line: start, endLine: end } : { line: start };
  }
  return { line: start };
}

function parseLineRangeFragment(rawFragment: string): { line?: number; endLine?: number } {
  if (!rawFragment) return {};
  const match = LINE_FRAGMENT_RE.exec(rawFragment.trim());
  if (!match) return {};
  const start = Number.parseInt(match[1], 10);
  const end = match[2] !== undefined ? Number.parseInt(match[2], 10) : undefined;
  return normalizeLineRange(start, end);
}

function safeDecodeURIComponent(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

function hasDisallowedTargetPrefix(target: string): boolean {
  return target.startsWith("//") || URL_SCHEME_RE.test(target);
}

export function parseSessionFileHref(href: string): ParsedSessionFileTarget | null {
  if (typeof href !== "string") return null;
  const trimmed = href.trim();
  if (!trimmed || trimmed.startsWith("#") || CONTROL_CHARS_RE.test(trimmed)) {
    return null;
  }

  const hashIdx = trimmed.indexOf("#");
  const rawTarget = (hashIdx >= 0 ? trimmed.slice(0, hashIdx) : trimmed).trim();
  const rawFragment = hashIdx >= 0 ? trimmed.slice(hashIdx + 1) : "";
  if (!rawTarget) return null;

  const { line, endLine } = parseLineRangeFragment(rawFragment);

  if (/^file:\/\//i.test(rawTarget)) {
    try {
      const parsed = new URL(rawTarget);
      if (parsed.protocol !== "file:" || parsed.search) return null;
      const host = parsed.hostname.toLowerCase();
      if (host !== "" && host !== "localhost") return null;
      const decodedPath = decodeURIComponent(parsed.pathname);
      if (
        CONTROL_CHARS_RE.test(decodedPath) ||
        hasDisallowedTargetPrefix(decodedPath) ||
        !isSupportedSessionFilePath(decodedPath)
      ) {
        return null;
      }
      return {
        path: decodedPath,
        ...(line !== undefined ? { line } : {}),
        ...(endLine !== undefined ? { endLine } : {}),
        kind: isMarkdownPath(decodedPath) ? "markdown" : "code",
      };
    } catch {
      return null;
    }
  }

  if (hasDisallowedTargetPrefix(rawTarget) || rawTarget.includes("?")) {
    return null;
  }

  const decoded = safeDecodeURIComponent(rawTarget).trim();
  if (
    !decoded ||
    CONTROL_CHARS_RE.test(decoded) ||
    hasDisallowedTargetPrefix(decoded) ||
    decoded.includes("?") ||
    !isSupportedSessionFilePath(decoded)
  ) {
    return null;
  }

  return {
    path: decoded,
    ...(line !== undefined ? { line } : {}),
    ...(endLine !== undefined ? { endLine } : {}),
    kind: isMarkdownPath(decoded) ? "markdown" : "code",
  };
}

function inferLanguageFromPath(rawPath?: string): string {
  if (!rawPath) return "";
  const base = baseFileName(rawPath.trim()).toLowerCase();
  if (!base) return "";
  if (base === "makefile" || base === "gnumakefile") return "makefile";
  if (base === "dockerfile" || base.startsWith("dockerfile.")) return "dockerfile";
  if (base === "gemfile" || base === "rakefile" || base === "vagrantfile") return "ruby";
  if (base === "jenkinsfile") return "groovy";
  const ext = fileExtensionLower(base);
  return ext ? EXT_TO_LANGUAGE[ext] || "" : "";
}

export function formatLanguageLabel(language?: string, path?: string): string {
  const normalized = typeof language === "string" ? language.trim().toLowerCase() : "";
  if (normalized && LANGUAGE_LABELS[normalized]) return LANGUAGE_LABELS[normalized];
  const inferred = inferLanguageFromPath(path);
  if (inferred && LANGUAGE_LABELS[inferred]) return LANGUAGE_LABELS[inferred];
  return "Code";
}

function cleanExtractedPath(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const cleaned = raw.trim().replace(/^"+|"+$/g, "").trim();
  return cleaned.length > 0 ? cleaned : null;
}

function extractMutatingToolPaths(
  step: ChatMessage
): Array<{ path: string; action: "created" | "updated" }> {
  const toolName = (step.toolName ?? "").trim().toLowerCase();
  const isCreate = CREATED_TOOLS.has(toolName);
  const isUpdate = UPDATED_TOOLS.has(toolName);
  if ((!isCreate && !isUpdate) || !step.toolArgs) return [];

  let parsed: unknown;
  try {
    parsed = JSON.parse(step.toolArgs);
  } catch {
    return [];
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return [];
  const args = parsed as Record<string, unknown>;
  const results: Array<{ path: string; action: "created" | "updated" }> = [];

  if (Array.isArray(args.changes)) {
    for (const ch of args.changes) {
      if (ch && typeof ch === "object") {
        const rec = ch as Record<string, unknown>;
        const p = cleanExtractedPath(rec.path ?? rec.filePath ?? rec.targetFile);
        if (p) {
          const kind = String(rec.kind ?? rec.type ?? "").toLowerCase();
          results.push({
            path: p,
            action: kind.includes("add") || kind.includes("create") ? "created" : "updated",
          });
        }
      }
    }
  }

  const overwrite = Boolean(args.Overwrite ?? args.overwrite);
  const action: "created" | "updated" = isCreate && !overwrite ? "created" : "updated";
  for (const key of PATH_ARG_KEYS) {
    const cleaned = cleanExtractedPath(args[key]);
    if (cleaned) {
      results.push({ path: cleaned, action });
      break;
    }
  }

  const patchText =
    typeof args.patchText === "string"
      ? args.patchText
      : typeof args.patch === "string"
        ? args.patch
        : "";
  if (patchText) {
    PATCH_FILE_HEADER_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = PATCH_FILE_HEADER_RE.exec(patchText)) !== null) {
      const patchPath = cleanExtractedPath(match[2]);
      if (patchPath) {
        results.push({
          path: patchPath,
          action: match[1] === "Add" ? "created" : "updated",
        });
      }
    }
  }

  return results;
}

export function extractMarkdownToolFiles(steps: ChatMessage[]): ExtractedMarkdownToolFile[] {
  if (!Array.isArray(steps) || steps.length === 0) return [];
  const byPath = new Map<string, ExtractedMarkdownToolFile>();
  for (const step of steps) {
    for (const entry of extractMutatingToolPaths(step)) {
      if (!isMarkdownPath(entry.path)) continue;
      const existing = byPath.get(entry.path);
      if (existing) {
        if (entry.action === "created") existing.action = "created";
      } else {
        byPath.set(entry.path, {
          path: entry.path,
          name: baseFileName(entry.path),
          action: entry.action,
        });
      }
    }
  }
  return Array.from(byPath.values());
}

export function hasAnyMutatingToolFile(steps: ChatMessage[]): boolean {
  if (!Array.isArray(steps) || steps.length === 0) return false;
  return steps.some((step) => extractMutatingToolPaths(step).length > 0);
}
