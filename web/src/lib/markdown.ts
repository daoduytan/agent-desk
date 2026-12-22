import { parseSessionFileHref } from "./markdownFiles.ts";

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
    };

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
  const trimmed = line.trim().replace(/^\|/, "").replace(/\|$/, "");
  return trimmed.split("|").map((c) => c.trim());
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

export function parseMarkdownBlocks(input: string): MarkdownBlock[] {
  const normalized = input.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  return parseBlocks(normalized.split("\n"), 0);
}
