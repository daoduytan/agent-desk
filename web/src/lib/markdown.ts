import type { AgentType } from "../types.ts";
import { parseSessionFileHref } from "./markdownFiles.ts";

export type SkillPrefix = "/" | "$";

export interface SkillTextSpan {
  start: number;
  end: number;
  prefix: SkillPrefix;
  name: string;
  raw: string;
}

export interface AgentMentionTextSpan {
  start: number;
  end: number;
  agentType: AgentType;
  raw: string;
}

export interface MarkdownParseOptions {
  highlightSkills?: boolean;
  highlightAgentMentions?: boolean;
}

export type InlineNode =
  | { type: "text"; text: string }
  | { type: "bold"; children: InlineNode[] }
  | { type: "italic"; children: InlineNode[] }
  | { type: "strike"; children: InlineNode[] }
  | { type: "code"; text: string }
  | { type: "link"; label: InlineNode[]; url: string }
  | {
      type: "file_link";
      label: InlineNode[];
      path: string;
      line?: number;
      endLine?: number;
      kind: "markdown" | "code";
    }
  | { type: "skill_token"; prefix: SkillPrefix; name: string; raw: string }
  | { type: "agent_mention"; agentType: AgentType; raw: string };

export interface MarkdownListItem {
  task: boolean | null;
  inlines: InlineNode[];
}

export type MarkdownBlock =
  | { type: "heading"; level: number; inlines: InlineNode[] }
  | { type: "paragraph"; inlines: InlineNode[] }
  | { type: "bullet_list"; items: MarkdownListItem[] }
  | { type: "ordered_list"; start: number; items: MarkdownListItem[] }
  | { type: "blockquote"; blocks: MarkdownBlock[] }
  | { type: "code_block"; lang: string; code: string }
  | { type: "table"; headers: InlineNode[][]; rows: InlineNode[][][] }
  | { type: "hr" };

export function isSafeHttpUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || /\s/.test(trimmed)) return false;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

function parseFenceOpen(line: string): { char: string; len: number; lang: string } | null {
  const m = /^(```+|~~~+)\s*(.*)$/.exec(line);
  if (!m) return null;
  const fence = m[1];
  const info = (m[2] ?? "").trim();
  if (fence[0] === "`" && info.includes("`")) return null;
  return { char: fence[0], len: fence.length, lang: info.split(/\s+/)[0] ?? "" };
}

function isFenceClose(line: string, char: string, minLen: number): boolean {
  let count = 0;
  while (count < line.length && line[count] === char) count += 1;
  return count >= minLen && line.slice(count).trim().length === 0;
}

function isHorizontalRule(trimmed: string): boolean {
  const compact = trimmed.replace(/\s+/g, "");
  return (
    compact.length >= 3 &&
    (/^-{3,}$/.test(compact) || /^\*{3,}$/.test(compact) || /^_{3,}$/.test(compact))
  );
}

function parseHeading(trimmed: string): { level: number; text: string } | null {
  const m = /^(#{1,6})\s+(.+)$/.exec(trimmed);
  if (!m) return null;
  return { level: m[1].length, text: m[2].trim() };
}

function parseBulletItem(trimmed: string): { task: boolean | null; text: string } | null {
  const m = /^[-*+]\s+(.*)$/.exec(trimmed);
  if (!m) return null;
  const body = m[1];
  if (body.startsWith("[ ] ")) return { task: false, text: body.slice(4) };
  if (body.startsWith("[x] ") || body.startsWith("[X] ")) return { task: true, text: body.slice(4) };
  return { task: null, text: body };
}

function parseOrderedItem(trimmed: string): { num: number; text: string } | null {
  const m = /^(\d+)[.)]\s+(.*)$/.exec(trimmed);
  if (!m) return null;
  return { num: Number(m[1]), text: m[2] };
}

function splitTableRow(line: string): string[] {
  const trimmed = line.trim();
  const strippedStart = trimmed.startsWith("|") ? trimmed.slice(1) : trimmed;
  const stripped =
    strippedStart.endsWith("|") && !strippedStart.endsWith("\\|")
      ? strippedStart.slice(0, -1)
      : strippedStart;
  const cells: string[] = [];
  let cur = "";
  let inCode = false;
  for (let i = 0; i < stripped.length; i += 1) {
    const ch = stripped[i];
    if (ch === "\\" && !inCode && stripped[i + 1] === "|") {
      cur += "|";
      i += 1;
      continue;
    }
    if (ch === "`") {
      inCode = !inCode;
      cur += ch;
      continue;
    }
    if (ch === "|" && !inCode) {
      cells.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  cells.push(cur.trim());
  return cells;
}

function isTableSeparator(line: string): boolean {
  const cells = splitTableRow(line);
  return cells.length > 0 && cells.every((c) => /^:?-{3,}:?$/.test(c));
}

export function parseInlineNodes(input: string): InlineNode[] {
  const out: InlineNode[] = [];
  let buf = "";
  let i = 0;

  const flushText = () => {
    if (buf) {
      out.push({ type: "text", text: buf });
      buf = "";
    }
  };

  while (i < input.length) {
    // Inline code
    if (input[i] === "`") {
      const close = input.indexOf("`", i + 1);
      if (close > i + 1) {
        flushText();
        out.push({ type: "code", text: input.slice(i + 1, close) });
        i = close + 1;
        continue;
      }
    }
    // Link [label](url)
    if (input[i] === "[") {
      const mid = input.indexOf("](", i + 1);
      if (mid > i + 1) {
        const end = input.indexOf(")", mid + 2);
        if (end > mid + 2) {
          const url = input.slice(mid + 2, end).trim();
          const label = input.slice(i + 1, mid);
          if (isSafeHttpUrl(url)) {
            flushText();
            out.push({ type: "link", label: parseInlineNodes(label), url });
            i = end + 1;
            continue;
          }
          const fileTarget = parseSessionFileHref(url);
          if (fileTarget) {
            flushText();
            out.push({
              type: "file_link",
              label: parseInlineNodes(label),
              path: fileTarget.path,
              ...(fileTarget.line !== undefined ? { line: fileTarget.line } : {}),
              ...(fileTarget.endLine !== undefined ? { endLine: fileTarget.endLine } : {}),
              kind: fileTarget.kind,
            });
            i = end + 1;
            continue;
          }
        }
      }
    }
    // Bold **...**
    if (input.startsWith("**", i)) {
      const close = input.indexOf("**", i + 2);
      if (close > i + 2) {
        flushText();
        out.push({ type: "bold", children: parseInlineNodes(input.slice(i + 2, close)) });
        i = close + 2;
        continue;
      }
    }
    // Strike ~~...~~
    if (input.startsWith("~~", i)) {
      const close = input.indexOf("~~", i + 2);
      if (close > i + 2) {
        flushText();
        out.push({ type: "strike", children: parseInlineNodes(input.slice(i + 2, close)) });
        i = close + 2;
        continue;
      }
    }
    // Italic *...*
    if (input[i] === "*" && input[i + 1] !== "*") {
      const close = input.indexOf("*", i + 1);
      if (close > i + 1) {
        flushText();
        out.push({ type: "italic", children: parseInlineNodes(input.slice(i + 1, close)) });
        i = close + 1;
        continue;
      }
    }

    buf += input[i];
    i += 1;
  }

  flushText();
  return out;
}

function parseBlocks(lines: string[], depth: number): MarkdownBlock[] {
  if (depth > 6) {
    const text = lines.join("\n").trim();
    return text ? [{ type: "paragraph", inlines: parseInlineNodes(text) }] : [];
  }

  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i += 1;
      continue;
    }

    const fence = parseFenceOpen(trimmed);
    if (fence) {
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length) {
        if (isFenceClose(lines[i].trim(), fence.char, fence.len)) {
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({ type: "code_block", lang: fence.lang, code: codeLines.join("\n") });
      continue;
    }

    const heading = parseHeading(trimmed);
    if (heading) {
      blocks.push({ type: "heading", level: heading.level, inlines: parseInlineNodes(heading.text) });
      i += 1;
      continue;
    }

    if (isHorizontalRule(trimmed)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    if (trimmed.includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
      const headers = splitTableRow(trimmed).map(parseInlineNodes);
      i += 2;
      const rows: InlineNode[][][] = [];
      while (i < lines.length && lines[i].trim().includes("|")) {
        rows.push(splitTableRow(lines[i]).map(parseInlineNodes));
        i += 1;
      }
      blocks.push({ type: "table", headers, rows });
      continue;
    }

    if (trimmed.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith(">")) {
        quoteLines.push(lines[i].trim().replace(/^>\s?/, ""));
        i += 1;
      }
      blocks.push({ type: "blockquote", blocks: parseBlocks(quoteLines, depth + 1) });
      continue;
    }

    const firstBullet = parseBulletItem(trimmed);
    if (firstBullet) {
      const items: MarkdownListItem[] = [];
      while (i < lines.length) {
        const b = parseBulletItem(lines[i].trim());
        if (!b) break;
        items.push({ task: b.task, inlines: parseInlineNodes(b.text) });
        i += 1;
      }
      blocks.push({ type: "bullet_list", items });
      continue;
    }

    const firstOrdered = parseOrderedItem(trimmed);
    if (firstOrdered) {
      const items: MarkdownListItem[] = [];
      while (i < lines.length) {
        const o = parseOrderedItem(lines[i].trim());
        if (!o) break;
        items.push({ task: null, inlines: parseInlineNodes(o.text) });
        i += 1;
      }
      blocks.push({ type: "ordered_list", start: firstOrdered.num, items });
      continue;
    }

    const paraLines: string[] = [];
    while (i < lines.length) {
      const t = lines[i].trim();
      if (
        !t ||
        parseFenceOpen(t) ||
        parseHeading(t) ||
        isHorizontalRule(t) ||
        t.startsWith(">") ||
        parseBulletItem(t) ||
        parseOrderedItem(t) ||
        (t.includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1]))
      ) {
        break;
      }
      paraLines.push(lines[i]);
      i += 1;
    }
    blocks.push({ type: "paragraph", inlines: parseInlineNodes(paraLines.join("\n")) });
  }

  return blocks;
}

const BUILTIN_MENTION_ALIASES: ReadonlyArray<{ alias: string; agentType: AgentType }> = [
  { alias: "antigravity", agentType: "antigravity" },
  { alias: "grok-build", agentType: "cursor" },
  { alias: "cursor-cli", agentType: "cursor" },
  { alias: "devin-cli", agentType: "devin" },
  { alias: "opencode", agentType: "opencode" },
  { alias: "cursor", agentType: "cursor" },
  { alias: "codex", agentType: "codex" },
  { alias: "cline", agentType: "cline" },
  { alias: "devin", agentType: "devin" },
  { alias: "grok", agentType: "cursor" },
  { alias: "agy", agentType: "antigravity" },
  { alias: "oc", agentType: "opencode" },
];

const INLINE_DOLLAR_SKILL_RE = /(?:^|[\s([{"'])(\$[a-zA-Z][a-zA-Z0-9_:-]*)(?=$|[\s.,!?;:)\]}"'])/g;
const LINE_START_SLASH_SKILL_RE = /(?:^|\n)([ \t]*)(\/[a-zA-Z][a-zA-Z0-9_:-]*)(?=$|\s)/g;
const IDENT_CHAR_RE = /[\p{L}\p{N}_]/u;

export function findSkillTokensInText(
  text: string,
  allowLeadingSlash = true
): SkillTextSpan[] {
  if (!text || (!text.includes("/") && !text.includes("$"))) {
    return [];
  }
  const spans: SkillTextSpan[] = [];

  if (text.includes("/")) {
    LINE_START_SLASH_SKILL_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = LINE_START_SLASH_SKILL_RE.exec(text)) !== null) {
      const token = m[2];
      const tokenStart = m.index + (m[0].length - token.length);
      if (!allowLeadingSlash && m.index === 0 && !m[0].startsWith("\n")) {
        continue;
      }
      spans.push({
        start: tokenStart,
        end: tokenStart + token.length,
        prefix: "/",
        name: token.slice(1),
        raw: token,
      });
    }
  }

  if (text.includes("$")) {
    INLINE_DOLLAR_SKILL_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = INLINE_DOLLAR_SKILL_RE.exec(text)) !== null) {
      const token = m[1];
      const tokenStart = m.index + (m[0].length - token.length);
      spans.push({
        start: tokenStart,
        end: tokenStart + token.length,
        prefix: "$",
        name: token.slice(1),
        raw: token,
      });
    }
  }

  if (spans.length <= 1) return spans;
  spans.sort((a, b) => a.start - b.start || b.end - a.end);
  const merged: SkillTextSpan[] = [];
  for (const span of spans) {
    const prev = merged[merged.length - 1];
    if (!prev || span.start >= prev.end) {
      merged.push(span);
    }
  }
  return merged;
}

export function findAgentMentionsInText(text: string): AgentMentionTextSpan[] {
  if (!text || !text.includes("@")) return [];
  const spans: AgentMentionTextSpan[] = [];
  let cursor = 0;
  while (cursor < text.length) {
    const atIdx = text.indexOf("@", cursor);
    if (atIdx === -1) break;
    const prevCh = atIdx > 0 ? text[atIdx - 1] : "";
    const precedingOk =
      atIdx === 0 || (!IDENT_CHAR_RE.test(prevCh) && prevCh !== ".");
    if (precedingOk) {
      const tailLower = text.slice(atIdx + 1).toLowerCase();
      let matched: { end: number; agentType: AgentType } | null = null;
      for (const spec of BUILTIN_MENTION_ALIASES) {
        if (tailLower.startsWith(spec.alias)) {
          const end = atIdx + 1 + spec.alias.length;
          const nextCh = end < text.length ? text[end] : "";
          if (!nextCh || !IDENT_CHAR_RE.test(nextCh)) {
            matched = { end, agentType: spec.agentType };
            break;
          }
        }
      }
      if (matched) {
        spans.push({
          start: atIdx,
          end: matched.end,
          agentType: matched.agentType,
          raw: text.slice(atIdx, matched.end),
        });
        cursor = matched.end;
        continue;
      }
    }
    cursor = atIdx + 1;
  }
  return spans;
}

function splitInlinesForAgentMentions(nodes: InlineNode[]): InlineNode[] {
  const out: InlineNode[] = [];
  for (const node of nodes) {
    if (node.type === "text" && node.text.includes("@")) {
      const spans = findAgentMentionsInText(node.text);
      if (spans.length === 0) {
        out.push(node);
        continue;
      }
      let cursor = 0;
      for (const span of spans) {
        if (span.start > cursor) {
          out.push({ type: "text", text: node.text.slice(cursor, span.start) });
        }
        out.push({
          type: "agent_mention",
          agentType: span.agentType,
          raw: span.raw,
        });
        cursor = span.end;
      }
      if (cursor < node.text.length) {
        out.push({ type: "text", text: node.text.slice(cursor) });
      }
      continue;
    }
    if (node.type === "bold" || node.type === "italic" || node.type === "strike") {
      out.push({ ...node, children: splitInlinesForAgentMentions(node.children) });
      continue;
    }
    out.push(node);
  }
  return out;
}

function splitInlinesForSkills(
  nodes: InlineNode[],
  atBlockStart: boolean
): InlineNode[] {
  const out: InlineNode[] = [];
  for (let idx = 0; idx < nodes.length; idx += 1) {
    const node = nodes[idx];
    const isLeading = atBlockStart && idx === 0;
    if (node.type === "text" && (node.text.includes("$") || node.text.includes("/"))) {
      const spans = findSkillTokensInText(node.text, isLeading);
      if (spans.length === 0) {
        out.push(node);
        continue;
      }
      let cursor = 0;
      for (const span of spans) {
        if (span.start > cursor) {
          out.push({ type: "text", text: node.text.slice(cursor, span.start) });
        }
        out.push({
          type: "skill_token",
          prefix: span.prefix,
          name: span.name,
          raw: span.raw,
        });
        cursor = span.end;
      }
      if (cursor < node.text.length) {
        out.push({ type: "text", text: node.text.slice(cursor) });
      }
      continue;
    }
    if (node.type === "bold" || node.type === "italic" || node.type === "strike") {
      out.push({
        ...node,
        children: splitInlinesForSkills(node.children, isLeading),
      });
      continue;
    }
    out.push(node);
  }
  return out;
}

function applyOptionsToInlines(
  nodes: InlineNode[],
  options: MarkdownParseOptions,
  atBlockStart: boolean
): InlineNode[] {
  let next = nodes;
  if (options.highlightAgentMentions) {
    next = splitInlinesForAgentMentions(next);
  }
  if (options.highlightSkills) {
    next = splitInlinesForSkills(next, atBlockStart);
  }
  return next;
}

function applyOptionsToBlocks(
  blocks: MarkdownBlock[],
  options: MarkdownParseOptions
): MarkdownBlock[] {
  return blocks.map((block) => {
    switch (block.type) {
      case "heading":
      case "paragraph":
        return {
          ...block,
          inlines: applyOptionsToInlines(block.inlines, options, true),
        };
      case "bullet_list":
      case "ordered_list":
        return {
          ...block,
          items: block.items.map((item) => ({
            ...item,
            inlines: applyOptionsToInlines(item.inlines, options, true),
          })),
        };
      case "blockquote":
        return {
          ...block,
          blocks: applyOptionsToBlocks(block.blocks, options),
        };
      case "table":
        return {
          ...block,
          headers: block.headers.map((c) => applyOptionsToInlines(c, options, true)),
          rows: block.rows.map((r) =>
            r.map((c) => applyOptionsToInlines(c, options, true))
          ),
        };
      case "code_block":
      case "hr":
        return block;
    }
  });
}

function plainInlineText(nodes: InlineNode[]): string {
  let out = "";
  for (const node of nodes) {
    switch (node.type) {
      case "text":
      case "code":
        out += node.text;
        break;
      case "skill_token":
      case "agent_mention":
        out += node.raw;
        break;
      case "bold":
      case "italic":
      case "strike":
        out += plainInlineText(node.children);
        break;
      case "link":
      case "file_link":
        out += plainInlineText(node.label);
        break;
    }
  }
  return out;
}

function escapeMarkdownTableCell(raw: string): string {
  return raw
    .replace(/\r\n?/g, "\n")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/\|/g, "\\|");
}

export function serializeTableMarkdown(
  headers: InlineNode[][],
  rows: InlineNode[][][]
): string {
  const maxRowCols = rows.reduce((max, r) => Math.max(max, r.length), 0);
  const colCount = Math.max(headers.length, maxRowCols);
  if (colCount === 0) return "";
  const formatRow = (cells: InlineNode[][]) => {
    const padded = Array.from({ length: colCount }, (_, idx) =>
      cells[idx] ? escapeMarkdownTableCell(plainInlineText(cells[idx])) : ""
    );
    return `| ${padded.join(" | ")} |`;
  };
  const sep = `| ${Array.from({ length: colCount }, () => "---").join(" | ")} |`;
  return [formatRow(headers), sep, ...rows.map(formatRow)].join("\n");
}

export function serializeBlockquoteText(blocks: MarkdownBlock[]): string {
  const sections: string[] = [];
  for (const block of blocks) {
    switch (block.type) {
      case "heading":
      case "paragraph": {
        const text = plainInlineText(block.inlines).trim();
        if (text) sections.push(text);
        break;
      }
      case "bullet_list": {
        const lines = block.items.map((item) => {
          const prefix =
            item.task === true ? "- [x] " : item.task === false ? "- [ ] " : "- ";
          return `${prefix}${plainInlineText(item.inlines).trim()}`;
        });
        if (lines.length > 0) sections.push(lines.join("\n"));
        break;
      }
      case "ordered_list": {
        const lines = block.items.map(
          (item, idx) =>
            `${block.start + idx}. ${plainInlineText(item.inlines).trim()}`
        );
        if (lines.length > 0) sections.push(lines.join("\n"));
        break;
      }
      case "blockquote": {
        const inner = serializeBlockquoteText(block.blocks);
        if (inner) sections.push(inner);
        break;
      }
      case "code_block": {
        const trimmed = block.code.replace(/\n+$/, "");
        if (trimmed) sections.push(trimmed);
        break;
      }
      case "table": {
        const tableMd = serializeTableMarkdown(block.headers, block.rows);
        if (tableMd) sections.push(tableMd);
        break;
      }
      case "hr":
        sections.push("---");
        break;
    }
  }
  return sections.join("\n\n");
}

export function parseMarkdownBlocks(
  input: string,
  options?: MarkdownParseOptions
): MarkdownBlock[] {
  const normalized = input.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const blocks = parseBlocks(normalized.split("\n"), 0);
  if (options?.highlightAgentMentions || options?.highlightSkills) {
    return applyOptionsToBlocks(blocks, options);
  }
  return blocks;
}
