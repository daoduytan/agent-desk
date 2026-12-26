/**
 * `@` workspace-file mention query detection for composer textareas.
 *
 * TypeScript port of the file-only rules in
 * `crates/app/src/attachment_state.rs` (`extract_active_at_mention_query` /
 * `apply_at_mention_selection`). All offsets are JavaScript string indices
 * (UTF-16 code units), matching `HTMLTextAreaElement.selectionStart/End`.
 * Vietnamese (BMP) text keeps 1:1 index parity with the Rust UTF-8 byte port.
 */

export interface ActiveFileMentionQuery {
  /** String index of the `@` trigger character. */
  start: number;
  /** String index of the cursor (end of the query text). */
  end: number;
  /** Query text between `@` and the cursor. */
  query: string;
}

// -- char helpers ------------------------------------------------------------

const BASE_QUERY_CHAR_RE = /[\p{L}\p{N}_:\-]/u;
const WHITESPACE_RE = /\s/u;
const PRECEDING_PUNCT = new Set([
  "(",
  "[",
  "{",
  "\"",
  "'",
  "“",
  "‘",
  "—",
  "–",
  "-",
  ",",
  ";",
  ":",
]);

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}
function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}

/** Clamps `offset` down to a UTF-16 code point boundary. */
function clampBoundary(text: string, offset: number): number {
  let idx = Math.max(0, Math.min(text.length, Math.trunc(offset)));
  while (
    idx > 0 &&
    idx < text.length &&
    isHighSurrogate(text.charCodeAt(idx - 1)) &&
    isLowSurrogate(text.charCodeAt(idx))
  ) {
    idx -= 1;
  }
  return idx;
}

/** Returns the code point (1–2 UTF-16 units) starting at `idx`, or null. */
function charAt(text: string, idx: number): string | null {
  if (idx < 0 || idx >= text.length) return null;
  const first = text.charCodeAt(idx);
  if (isHighSurrogate(first) && idx + 1 < text.length) {
    const second = text.charCodeAt(idx + 1);
    if (isLowSurrogate(second)) {
      return text.slice(idx, idx + 2);
    }
  }
  return text[idx];
}

/** Returns the code point ending just before `idx` plus its start index. */
function prevCharBefore(
  text: string,
  idx: number
): { ch: string; start: number } | null {
  if (idx <= 0 || idx > text.length) return null;
  let start = idx - 1;
  if (
    start > 0 &&
    isLowSurrogate(text.charCodeAt(start)) &&
    isHighSurrogate(text.charCodeAt(start - 1))
  ) {
    start -= 1;
  }
  const ch = charAt(text, start);
  return ch === null ? null : { ch, start };
}

/** `BASE_QUERY_CHAR_RE`: letters, numbers, `_`, `:`, `-`. */
export function isBaseQueryChar(ch: string): boolean {
  return BASE_QUERY_CHAR_RE.test(ch);
}

/** `AT_QUERY_CHAR_RE`: base chars plus `.` and `/` for path-like queries. */
function isAtQueryChar(ch: string): boolean {
  return isBaseQueryChar(ch) || ch === "." || ch === "/";
}

function isWhitespaceChar(ch: string): boolean {
  return WHITESPACE_RE.test(ch);
}

function isPrecedingPunct(ch: string): boolean {
  return PRECEDING_PUNCT.has(ch);
}

/** `isValidPrecedingBoundary`: start of text, whitespace, or opening punctuation. */
export function isValidPrecedingBoundary(text: string, idx: number): boolean {
  if (idx <= 0) return true;
  const prev = prevCharBefore(text, idx);
  if (!prev) return false;
  return isWhitespaceChar(prev.ch) || isPrecedingPunct(prev.ch);
}

// -- Excluded code ranges (inline `...` and fenced ``` / ~~~ blocks) ----------

interface FenceOpening {
  ch: number; // '`' or '~'
  fenceLen: number;
  openNl: number | null; // index of '\n' ending the opening line
  info: string;
}

function isAtLineStart(text: string, idx: number): boolean {
  return idx === 0 || text.charCodeAt(idx - 1) === 0x0a; // '\n'
}

function isSpaceTab(code: number): boolean {
  return code === 0x20 || code === 0x09; // ' ' | '\t'
}

function matchFenceOpeningAt(text: string, lineStart: number): FenceOpening | null {
  const n = text.length;
  let prefix = lineStart;
  while (prefix < n && isSpaceTab(text.charCodeAt(prefix))) {
    prefix += 1;
  }
  if (prefix >= n) return null;
  const ch = text.charCodeAt(prefix);
  if (ch !== 0x60 /* ` */ && ch !== 0x7e /* ~ */) return null;
  let fenceEnd = prefix;
  while (fenceEnd < n && text.charCodeAt(fenceEnd) === ch) {
    fenceEnd += 1;
  }
  const fenceLen = fenceEnd - prefix;
  if (fenceLen < 3) return null;
  const nlIdx = text.indexOf("\n", fenceEnd);
  const openNl = nlIdx >= 0 ? nlIdx : null;
  const openLineEnd = openNl ?? n;
  const infoRaw = text.slice(fenceEnd, openLineEnd);
  if (ch === 0x60 && infoRaw.includes("`")) return null;
  return { ch, fenceLen, openNl, info: infoRaw.trim() };
}

function isBlankLineAt(text: string, lineStart: number): boolean {
  const n = text.length;
  let idx = lineStart;
  while (idx < n) {
    const code = text.charCodeAt(idx);
    if (code === 0x20 || code === 0x09 || code === 0x0d) {
      // ' ' | '\t' | '\r'
      idx += 1;
      continue;
    }
    break;
  }
  return idx >= n || text.charCodeAt(idx) === 0x0a; // '\n'
}

function findClosingFenceLineEnd(text: string, fence: FenceOpening): number | null {
  const n = text.length;
  let pos = fence.openNl !== null ? fence.openNl + 1 : n;
  while (pos < n) {
    const nlIdx = text.indexOf("\n", pos);
    const lineEnd = nlIdx >= 0 ? nlIdx : n;
    let cursor = pos;
    while (cursor < lineEnd && isSpaceTab(text.charCodeAt(cursor))) {
      cursor += 1;
    }
    let closeCount = 0;
    while (cursor < lineEnd && text.charCodeAt(cursor) === fence.ch) {
      closeCount += 1;
      cursor += 1;
    }
    if (closeCount >= fence.fenceLen) {
      while (
        cursor < lineEnd &&
        (isSpaceTab(text.charCodeAt(cursor)) || text.charCodeAt(cursor) === 0x0d)
      ) {
        cursor += 1;
      }
      if (cursor === lineEnd) {
        return lineEnd;
      }
    }
    pos = nlIdx >= 0 ? nlIdx + 1 : n;
  }
  return null;
}

function isFenceOpeningInterruptingInlineCode(
  text: string,
  lineStart: number,
  tickLen: number
): boolean {
  const fence = matchFenceOpeningAt(text, lineStart);
  if (!fence) return false;
  if (tickLen < 3 || fence.ch !== 0x60 || fence.fenceLen !== tickLen) {
    return true;
  }
  if (fence.info.length > 0) {
    return true;
  }
  return fence.openNl !== null && findClosingFenceLineEnd(text, fence) !== null;
}

/** Returns `[closedEnd, openEnd]` for the backtick span opened at `openIndex`. */
function findInlineCodeSpanEnd(
  text: string,
  openIndex: number
): [number | null, number] {
  const n = text.length;
  let openEnd = openIndex;
  while (openEnd < n && text.charCodeAt(openEnd) === 0x60) {
    openEnd += 1;
  }
  const tickLen = openEnd - openIndex;
  let search = openEnd;
  while (search < n) {
    const code = text.charCodeAt(search);
    if (code === 0x0a) {
      // '\n'
      const nextLineStart = search + 1;
      if (
        isBlankLineAt(text, nextLineStart) ||
        isFenceOpeningInterruptingInlineCode(text, nextLineStart, tickLen)
      ) {
        break;
      }
      search += 1;
      continue;
    }
    if (code !== 0x60) {
      search += 1;
      continue;
    }
    let runEnd = search;
    while (runEnd < n && text.charCodeAt(runEnd) === 0x60) {
      runEnd += 1;
    }
    if (runEnd - search === tickLen) {
      return [runEnd, openEnd];
    }
    search = runEnd;
  }
  return [null, openEnd];
}

/**
 * String-index ranges covered by fenced code blocks and inline backtick spans.
 * Unclosed fences extend to end of text (mirrors the Rust port).
 */
function findExcludedCodeRanges(text: string): Array<[number, number]> {
  const ranges: Array<[number, number]> = [];
  const n = text.length;
  let i = 0;
  while (i < n) {
    if (isAtLineStart(text, i)) {
      const fence = matchFenceOpeningAt(text, i);
      if (fence) {
        const rangeEnd = findClosingFenceLineEnd(text, fence) ?? n;
        ranges.push([i, rangeEnd]);
        i = rangeEnd;
        continue;
      }
    }
    if (text.charCodeAt(i) === 0x60) {
      const [closedEnd, openEnd] = findInlineCodeSpanEnd(text, i);
      if (closedEnd !== null) {
        ranges.push([i, closedEnd]);
        i = closedEnd;
      } else {
        i = openEnd;
      }
      continue;
    }
    i += 1;
  }
  return ranges;
}

function isIndexInRanges(index: number, ranges: ReadonlyArray<readonly [number, number]>): boolean {
  for (const [start, end] of ranges) {
    if (index >= start && index < end) return true;
  }
  return false;
}

/**
 * Extracts the active `@` workspace-file mention query ending at `cursorPos`.
 *
 * Returns `null` when the cursor is mid-token, inside an email address, right
 * after a trailing sentence `.`, or inside inline/fenced code.
 */
export function extractActiveFileMentionQuery(
  text: string,
  cursorPos: number
): ActiveFileMentionQuery | null {
  if (!text || !Number.isFinite(cursorPos)) return null;
  const pos = clampBoundary(text, cursorPos);
  if (pos <= 0) return null;

  // Editing in the middle of an existing token must not reopen the popup.
  const next = charAt(text, pos);
  if (next !== null) {
    if (isBaseQueryChar(next)) {
      return null;
    }
    const afterNext = charAt(text, pos + next.length);
    // `@path.` / `@path/` continuations: a `.` or `/` right after the cursor
    // followed by query characters means the user is editing mid-path.
    if (next === "." && afterNext !== null && isBaseQueryChar(afterNext)) {
      return null;
    }
    if (
      next === "/" &&
      afterNext !== null &&
      (isBaseQueryChar(afterNext) || afterNext === ".")
    ) {
      return null;
    }
  }

  // Trailing sentence dot guard: "@file." must not keep the popup open.
  const prev = prevCharBefore(text, pos);
  if (prev !== null && prev.ch === ".") {
    return null;
  }

  // Scan backwards over `@`-query characters (letters/numbers/`_`/`:`/`.`/`/`/`-`).
  let runStart = pos;
  while (runStart > 0) {
    const p = prevCharBefore(text, runStart);
    if (!p || !isAtQueryChar(p.ch)) {
      break;
    }
    runStart = p.start;
  }

  // The trigger `@` sits immediately before the scanned run.
  if (runStart <= 0) {
    return null;
  }
  const atIdx = runStart - 1;
  if (text.charCodeAt(atIdx) !== 0x40) {
    // '@'
    return null;
  }

  // Boundary before `@`: start, whitespace, or opening punctuation (blocks emails).
  if (!isValidPrecedingBoundary(text, atIdx)) {
    return null;
  }

  // Ignore mentions inside inline code or fenced code blocks.
  const excluded = findExcludedCodeRanges(text);
  if (isIndexInRanges(atIdx, excluded) || isIndexInRanges(pos - 1, excluded)) {
    return null;
  }

  return {
    start: atIdx,
    end: pos,
    query: text.slice(atIdx + 1, pos),
  };
}

/**
 * Applies a selected `@` mention: replaces `query.start..query.end`
 * with `@<rel_path>` plus a trailing space when needed, returning the new text
 * and the cursor position right after the inserted token.
 */
export function applyFileMentionSelection(
  text: string,
  query: ActiveFileMentionQuery,
  relPath: string
): { text: string; cursor: number } {
  const start = clampBoundary(text, Math.min(query.start, text.length));
  const end = clampBoundary(text, Math.max(query.end, start));
  const token = `@${relPath}`;
  const after = text.slice(end);
  const hasHSpace = after.startsWith(" ") || after.startsWith("\t");
  let insertion: string;
  let cursor: number;
  if (hasHSpace) {
    // Keep the existing single space; cursor lands just past it.
    insertion = token;
    cursor = start + token.length + 1;
  } else {
    insertion = `${token} `;
    cursor = start + insertion.length;
  }
  return {
    text: text.slice(0, start) + insertion + after,
    cursor,
  };
}

/**
 * Detects an active `/skill` autocomplete query ending at `cursorPos`.
 * Only triggers when `/` is at start of text or preceded by whitespace/opening
 * punctuation (so paths like `src/app` never trigger it), and outside code blocks.
 */
export function extractActiveSlashCommandQuery(
  text: string,
  cursorPos: number
): ActiveFileMentionQuery | null {
  const pos = clampBoundary(text, cursorPos);
  if (pos === 0 || text.length === 0) return null;

  let runStart = pos;
  while (runStart > 0) {
    const p = prevCharBefore(text, runStart);
    if (!p) break;
    if (!isBaseQueryChar(p.ch)) break;
    runStart = p.start;
  }

  if (runStart <= 0) return null;
  const slashIdx = runStart - 1;
  if (text.charCodeAt(slashIdx) !== 0x2f /* '/' */) {
    return null;
  }
  if (!isValidPrecedingBoundary(text, slashIdx)) {
    return null;
  }

  const excluded = findExcludedCodeRanges(text);
  if (isIndexInRanges(slashIdx, excluded) || isIndexInRanges(pos - 1, excluded)) {
    return null;
  }

  return {
    start: slashIdx,
    end: pos,
    query: text.slice(slashIdx + 1, pos),
  };
}

/** Replaces `query.start..query.end` with `/<skillName> `. */
export function applySlashSkillSelection(
  text: string,
  query: ActiveFileMentionQuery,
  skillName: string
): { text: string; cursor: number } {
  const start = clampBoundary(text, Math.min(query.start, text.length));
  const end = clampBoundary(text, Math.max(query.end, start));
  const token = `/${skillName}`;
  const after = text.slice(end);
  const hasHSpace = after.startsWith(" ") || after.startsWith("\t");
  const insertion = hasHSpace ? token : `${token} `;
  const cursor = hasHSpace ? start + token.length + 1 : start + insertion.length;
  return {
    text: text.slice(0, start) + insertion + after,
    cursor,
  };
}

/** Replaces `query.start..query.end` with `@<handle> `. */
export function applySubagentMentionSelection(
  text: string,
  query: ActiveFileMentionQuery,
  handle: string
): { text: string; cursor: number } {
  return applyFileMentionSelection(text, query, handle);
}
