export const MARKDOWN_REVIEWS_STORAGE_KEY = "agent_manager_markdown_reviews_v1";

const MAX_BLOCK_EXCERPT_CHARS = 180;
const MAX_REVIEW_QUOTE_CHARS = 240;

export interface MarkdownReviewComment {
  id: string;
  filePath: string;
  startLine: number;
  endLine: number;
  heading?: string;
  quote: string;
  body: string;
  createdAt: number;
}

export interface MarkdownReviewBlock {
  id: string;
  startLine: number;
  endLine: number;
  heading?: string;
  rawMarkdown: string;
  plainExcerpt: string;
}

const FENCE_OPEN_RE = /^[ ]{0,3}(`{3,}|~{3,})(.*)$/;
const FENCE_CLOSE_RE = /^[ ]{0,3}(`+|~+)\s*$/;
const ATX_HEADING_RE = /^[ ]{0,3}(#{1,6})\s+(.+?)\s*$/;
const BLOCKQUOTE_RE = /^[ ]{0,3}>/;
const LIST_ITEM_RE = /^[ ]{0,3}(?:[-*+]|\d{1,9}[.)])\s+/;
const INDENTED_CONTINUATION_RE = /^(?:[ ]{2,}|\t)/;
const THEMATIC_BREAK_RE = /^[ ]{0,3}(?:(?:\*\s*){3,}|(?:-\s*){3,}|(?:_\s*){3,})$/;
const TABLE_SEP_RE = /^[ ]{0,3}\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)+\|?\s*$/;
const SINGLE_COL_TABLE_SEP_RE = /^[ ]{0,3}\|\s*:?-{3,}:?\s*\|\s*$/;
const FRONTMATTER_OPEN_RE = /^---\s*$/;
const FRONTMATTER_CLOSE_RE = /^(?:---|\.\.\.)\s*$/;

function truncateWithEllipsis(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  if (maxChars <= 1) return text.slice(0, maxChars);
  return `${text.slice(0, maxChars - 1).trimEnd()}…`;
}

function buildPlainExcerpt(rawMarkdown: string): string {
  const cleaned = rawMarkdown
    .replace(/^[ ]{0,3}(?:`{3,}|~{3,})[^\n]*\n?/gm, "")
    .replace(/^[ ]{0,3}#{1,6}\s+/gm, "")
    .replace(/^[ ]{0,3}>\s?/gm, "")
    .replace(/^[ ]{0,3}(?:[-*+]|\d{1,9}[.)])\s+/gm, "")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/[`*]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  return truncateWithEllipsis(cleaned, MAX_BLOCK_EXCERPT_CHARS);
}

function parseFenceOpen(line: string): { char: "`" | "~"; len: number } | null {
  const match = FENCE_OPEN_RE.exec(line);
  if (!match) return null;
  const marker = match[1];
  const info = match[2] ?? "";
  const char = marker[0] as "`" | "~";
  if (char === "`" && info.includes("`")) return null;
  return { char, len: marker.length };
}

function isFenceClose(line: string, fence: { char: "`" | "~"; len: number }): boolean {
  const match = FENCE_CLOSE_RE.exec(line);
  if (!match) return false;
  return match[1][0] === fence.char && match[1].length >= fence.len;
}

function isTableSeparatorLine(line: string): boolean {
  return TABLE_SEP_RE.test(line) || SINGLE_COL_TABLE_SEP_RE.test(line);
}

function isTableStart(lines: string[], idx: number): boolean {
  const line = lines[idx];
  if (!line.includes("|")) return false;
  if (/^[ ]{0,3}\|/.test(line)) return true;
  const next = lines[idx + 1];
  return typeof next === "string" && isTableSeparatorLine(next);
}

function isBlockBoundary(lines: string[], idx: number): boolean {
  const line = lines[idx];
  if (!line.trim()) return true;
  if (parseFenceOpen(line)) return true;
  if (ATX_HEADING_RE.test(line)) return true;
  if (BLOCKQUOTE_RE.test(line)) return true;
  if (LIST_ITEM_RE.test(line)) return true;
  if (THEMATIC_BREAK_RE.test(line)) return true;
  if (isTableStart(lines, idx)) return true;
  return false;
}

function normalizeHeadingText(line: string): string {
  return line.trim().replace(/\s+#+\s*$/, "").trim();
}

export function splitMarkdownBlocksWithLines(content: string): MarkdownReviewBlock[] {
  if (!content || !content.trim()) return [];
  const lines = content.replace(/\r\n/g, "\n").replace(/\r/g, "\n").split("\n");
  const blocks: MarkdownReviewBlock[] = [];
  let currentHeading: string | undefined;
  let i = 0;

  const pushBlock = (startIdx: number, endIdx: number, heading?: string) => {
    const startLine = startIdx + 1;
    const endLine = endIdx + 1;
    const rawMarkdown = lines.slice(startIdx, endIdx + 1).join("\n");
    blocks.push({
      id: `block-${startLine}-${endLine}`,
      startLine,
      endLine,
      ...(heading ? { heading } : {}),
      rawMarkdown,
      plainExcerpt: buildPlainExcerpt(rawMarkdown),
    });
  };

  if (FRONTMATTER_OPEN_RE.test(lines[0])) {
    let closeIdx = -1;
    for (let j = 1; j < lines.length; j += 1) {
      if (FRONTMATTER_CLOSE_RE.test(lines[j])) {
        closeIdx = j;
        break;
      }
    }
    if (closeIdx !== -1) {
      pushBlock(0, closeIdx, undefined);
      i = closeIdx + 1;
    }
  }

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i += 1;
      continue;
    }
    const fence = parseFenceOpen(line);
    if (fence) {
      let endIdx = i;
      while (endIdx + 1 < lines.length) {
        endIdx += 1;
        if (isFenceClose(lines[endIdx], fence)) break;
      }
      pushBlock(i, endIdx, currentHeading);
      i = endIdx + 1;
      continue;
    }
    if (ATX_HEADING_RE.test(line)) {
      currentHeading = normalizeHeadingText(line);
      pushBlock(i, i, currentHeading);
      i += 1;
      continue;
    }
    if (THEMATIC_BREAK_RE.test(line)) {
      pushBlock(i, i, currentHeading);
      i += 1;
      continue;
    }
    if (isTableStart(lines, i)) {
      let endIdx = i;
      while (endIdx + 1 < lines.length) {
        const next = lines[endIdx + 1];
        if (!next.trim() || parseFenceOpen(next) || ATX_HEADING_RE.test(next) || !next.includes("|")) {
          break;
        }
        endIdx += 1;
      }
      pushBlock(i, endIdx, currentHeading);
      i = endIdx + 1;
      continue;
    }
    if (BLOCKQUOTE_RE.test(line)) {
      let endIdx = i;
      while (endIdx + 1 < lines.length) {
        const next = lines[endIdx + 1];
        if (!next.trim()) break;
        if (!BLOCKQUOTE_RE.test(next) && isBlockBoundary(lines, endIdx + 1)) break;
        endIdx += 1;
      }
      pushBlock(i, endIdx, currentHeading);
      i = endIdx + 1;
      continue;
    }
    if (LIST_ITEM_RE.test(line)) {
      let endIdx = i;
      while (endIdx + 1 < lines.length) {
        const next = lines[endIdx + 1];
        if (!next.trim()) break;
        if (
          !LIST_ITEM_RE.test(next) &&
          !INDENTED_CONTINUATION_RE.test(next) &&
          isBlockBoundary(lines, endIdx + 1)
        ) {
          break;
        }
        endIdx += 1;
      }
      pushBlock(i, endIdx, currentHeading);
      i = endIdx + 1;
      continue;
    }
    let endIdx = i;
    while (endIdx + 1 < lines.length && !isBlockBoundary(lines, endIdx + 1)) {
      endIdx += 1;
    }
    pushBlock(i, endIdx, currentHeading);
    i = endIdx + 1;
  }

  return blocks;
}

function formatLineLabel(startLine: number, endLine: number): string {
  return endLine > startLine ? `Lines ${startLine}–${endLine}` : `Line ${startLine}`;
}

function formatBlockquoteSnippet(quote: string): string {
  const trimmed = quote.replace(/\r\n/g, "\n").replace(/\r/g, "\n").trim();
  if (!trimmed) return "";
  const capped = truncateWithEllipsis(trimmed, MAX_REVIEW_QUOTE_CHARS);
  return capped
    .split("\n")
    .map((line) => `> ${line}`)
    .join("\n");
}

export function formatMarkdownReviewPrompt(
  agentPath: string,
  comments: MarkdownReviewComment[],
  overallNote?: string
): string {
  const cleanNote = overallNote?.trim() ?? "";
  if (comments.length === 0 && !cleanNote) return "";
  const target = agentPath.trim() || "document.md";
  const sections: string[] = [`Please address the following review comments on \`${target}\`:`];
  comments.forEach((comment, idx) => {
    const lineLabel = formatLineLabel(comment.startLine, comment.endLine);
    const headingSuffix = comment.heading?.trim() ? ` (${comment.heading.trim()})` : "";
    const itemLines = [`${idx + 1}. **${lineLabel}**${headingSuffix}`];
    const quoteBlock = formatBlockquoteSnippet(comment.quote);
    if (quoteBlock) itemLines.push(quoteBlock);
    const body = comment.body.trim();
    if (body) itemLines.push(body);
    sections.push(itemLines.join("\n"));
  });
  if (cleanNote) {
    sections.push(`Overall note: ${cleanNote}`);
  }
  return sections.join("\n\n");
}

function getSessionStorage(): Storage | null {
  try {
    if (typeof window !== "undefined" && window.sessionStorage) {
      return window.sessionStorage;
    }
    if (typeof sessionStorage !== "undefined") {
      return sessionStorage;
    }
  } catch {
    return null;
  }
  return null;
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isValidReviewComment(value: unknown): value is MarkdownReviewComment {
  if (!isPlainRecord(value)) return false;
  return (
    typeof value.id === "string" &&
    typeof value.filePath === "string" &&
    typeof value.startLine === "number" &&
    Number.isFinite(value.startLine) &&
    typeof value.endLine === "number" &&
    Number.isFinite(value.endLine) &&
    typeof value.quote === "string" &&
    typeof value.body === "string" &&
    typeof value.createdAt === "number" &&
    Number.isFinite(value.createdAt) &&
    (value.heading === undefined || typeof value.heading === "string")
  );
}

function sanitizeStoredReviews(
  raw: unknown
): Record<string, Record<string, MarkdownReviewComment[]>> {
  if (!isPlainRecord(raw)) return {};
  const result: Record<string, Record<string, MarkdownReviewComment[]>> = {};
  for (const [sessionId, filesMap] of Object.entries(raw)) {
    if (!isPlainRecord(filesMap)) continue;
    const validFiles: Record<string, MarkdownReviewComment[]> = {};
    for (const [filePath, comments] of Object.entries(filesMap)) {
      if (!Array.isArray(comments)) continue;
      const validComments = comments.filter(isValidReviewComment);
      if (validComments.length > 0) {
        validFiles[filePath] = validComments;
      }
    }
    if (Object.keys(validFiles).length > 0) {
      result[sessionId] = validFiles;
    }
  }
  return result;
}

export function loadStoredMarkdownReviews(): Record<
  string,
  Record<string, MarkdownReviewComment[]>
> {
  const storage = getSessionStorage();
  if (!storage) return {};
  try {
    const raw = storage.getItem(MARKDOWN_REVIEWS_STORAGE_KEY);
    if (!raw) return {};
    return sanitizeStoredReviews(JSON.parse(raw));
  } catch {
    return {};
  }
}

export function saveStoredMarkdownReviews(
  data: Record<string, Record<string, MarkdownReviewComment[]>>
): void {
  const storage = getSessionStorage();
  if (!storage) return;
  try {
    const cleaned = sanitizeStoredReviews(data);
    if (Object.keys(cleaned).length === 0) {
      storage.removeItem(MARKDOWN_REVIEWS_STORAGE_KEY);
      return;
    }
    storage.setItem(MARKDOWN_REVIEWS_STORAGE_KEY, JSON.stringify(cleaned));
  } catch {
    // Ignore storage failures.
  }
}
