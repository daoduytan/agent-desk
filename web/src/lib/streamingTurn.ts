import type {
  AcpToolStatus,
  AcpToolUpdate,
  AcpUpdateKind,
  ServerStreamingTurn,
  StreamingBlock,
  StreamingToolCall,
} from "../types.ts";

export const MAX_STREAMING_TOOL_ARGS_CHARS = 16 * 1024;
export const MAX_STREAMING_TOOL_OUTPUT_CHARS = 32 * 1024;
export const MAX_STREAMING_BLOCKS = 128;

function truncateHeadSafe(input: string, maxChars: number): [string, boolean] {
  if (input.length <= maxChars) return [input, false];
  let end = maxChars;
  // Avoid splitting a UTF-16 surrogate pair at the end.
  if (end > 0) {
    const code = input.charCodeAt(end - 1);
    if (code >= 0xd800 && code <= 0xdbff) {
      end -= 1;
    }
  }
  return [input.slice(0, end), true];
}

function truncateTailSafe(input: string, maxChars: number): [string, boolean] {
  if (input.length <= maxChars) return [input, false];
  let start = input.length - maxChars;
  // Avoid landing on a trailing low surrogate (0xDC00..0xDFFF).
  while (start < input.length) {
    const code = input.charCodeAt(start);
    if (code >= 0xdc00 && code <= 0xdfff) {
      start += 1;
    } else {
      break;
    }
  }
  return [input.slice(start), true];
}

function nextSeqFromBlocks(blocks: readonly StreamingBlock[]): number {
  let maxSeq = 0;
  const scan = (id: string) => {
    const match = /-(\d+)$/.exec(id);
    if (match) {
      const parsed = Number.parseInt(match[1], 10);
      if (
        Number.isSafeInteger(parsed) &&
        parsed < Number.MAX_SAFE_INTEGER &&
        parsed > maxSeq
      ) {
        maxSeq = parsed;
      }
    }
  };
  for (const block of blocks) {
    scan(block.id);
    if (block.kind === "toolGroup") {
      for (const call of block.calls) {
        if (!call.hasUpstreamId) {
          scan(call.id);
        }
      }
    }
  }
  return maxSeq;
}

function cloneBlocks(blocks: readonly StreamingBlock[]): StreamingBlock[] {
  return blocks.map((block) => {
    if (block.kind === "toolGroup") {
      return {
        kind: "toolGroup",
        id: block.id,
        calls: block.calls.map((c) => ({ ...c })),
      };
    }
    return { ...block };
  });
}

function pushBoundedBlock(blocks: StreamingBlock[], block: StreamingBlock): void {
  if (blocks.length >= MAX_STREAMING_BLOCKS) {
    blocks.shift();
  }
  blocks.push(block);
}

function finalizePriorRunningTools(blocks: StreamingBlock[]): void {
  for (const block of blocks) {
    if (block.kind === "toolGroup") {
      for (const call of block.calls) {
        if (call.status === "running") {
          call.status = "completed";
        }
      }
    }
  }
}

function applyArgsToCall(call: StreamingToolCall, args?: string): void {
  if (!args) return;
  const [head] = truncateHeadSafe(args, MAX_STREAMING_TOOL_ARGS_CHARS);
  call.args = head;
}

function applyOutputToCall(
  call: StreamingToolCall,
  output?: string,
  append?: boolean
): void {
  if (!output) return;
  if (append) {
    const combined = (call.output ?? "") + output;
    if (combined.length > MAX_STREAMING_TOOL_OUTPUT_CHARS) {
      const [tail, truncated] = truncateTailSafe(
        combined,
        MAX_STREAMING_TOOL_OUTPUT_CHARS
      );
      call.output = tail;
      call.outputTruncated = Boolean(call.outputTruncated || truncated);
    } else {
      call.output = combined;
    }
  } else {
    const [tail, truncated] = truncateTailSafe(
      output,
      MAX_STREAMING_TOOL_OUTPUT_CHARS
    );
    call.output = tail;
    call.outputTruncated = truncated || undefined;
  }
}

function normalizeStatus(status?: AcpToolStatus): AcpToolStatus {
  if (status === "completed" || status === "failed" || status === "running") {
    return status;
  }
  return "running";
}

function updateExistingCall(call: StreamingToolCall, tool: AcpToolUpdate): void {
  const incomingName = (tool.toolName ?? "").trim();
  if (incomingName) {
    call.toolName = incomingName;
  }
  const incomingTitle = (tool.title ?? "").trim();
  const existingTitle = call.title.trim();
  const effectiveName = incomingName || (call.toolName ?? "").trim();
  const isBareNameDowngrade =
    Boolean(existingTitle) &&
    Boolean(effectiveName) &&
    incomingTitle === effectiveName &&
    existingTitle !== effectiveName;
  if (
    incomingTitle &&
    (!tool.outputAppend || !existingTitle) &&
    !isBareNameDowngrade
  ) {
    call.title = incomingTitle;
  }
  const nextStatus = normalizeStatus(tool.status);
  if (nextStatus === "completed" || nextStatus === "failed") {
    call.status = nextStatus;
  }
  applyArgsToCall(call, tool.args);
  applyOutputToCall(call, tool.output, tool.outputAppend);
}

function findUpstreamCall(
  blocks: StreamingBlock[],
  toolCallId: string
): StreamingToolCall | null {
  for (let i = blocks.length - 1; i >= 0; i -= 1) {
    const block = blocks[i];
    if (block.kind === "toolGroup") {
      for (let j = block.calls.length - 1; j >= 0; j -= 1) {
        const call = block.calls[j];
        if (call.hasUpstreamId && call.id === toolCallId) {
          return call;
        }
      }
    }
  }
  return null;
}

function buildNewCall(
  id: string,
  hasUpstreamId: boolean,
  text: string,
  tool?: AcpToolUpdate
): StreamingToolCall {
  const toolName = (tool?.toolName ?? "").trim();
  const title =
    (tool?.title ?? "").trim() ||
    text.trim() ||
    toolName ||
    "Tool step";
  const call: StreamingToolCall = {
    id,
    hasUpstreamId: hasUpstreamId || undefined,
    toolName: toolName || undefined,
    title,
    status: normalizeStatus(tool?.status),
  };
  if (tool) {
    applyArgsToCall(call, tool.args);
    applyOutputToCall(call, tool.output, tool.outputAppend);
  }
  return call;
}

/**
 * Resolves chronological streaming blocks for rendering, synthesizing a clean
 * fallback from legacy `thoughtText` / `assistantText` when `blocks` is absent.
 */
export function resolveStreamingBlocks(
  turn: ServerStreamingTurn
): StreamingBlock[] {
  if (turn.blocks && turn.blocks.length > 0) {
    return turn.blocks;
  }
  const fallback: StreamingBlock[] = [];
  if (turn.thoughtText.trim().length > 0) {
    fallback.push({
      kind: "thinking",
      id: "legacy-thinking",
      text: turn.thoughtText,
    });
  }
  if (turn.assistantText.trim().length > 0) {
    fallback.push({
      kind: "assistantText",
      id: "legacy-text",
      text: turn.assistantText,
    });
  }
  return fallback;
}

/**
 * Pure reducer mirroring `crates/core/src/streaming.rs::apply_streaming_update`
 * and `crates/server/src/live.rs` for live `/ws` `AcpEvent::Update` events.
 */
export function applyStreamingUpdateToTurn(
  turn: ServerStreamingTurn,
  update: { kind: AcpUpdateKind; text: string; tool?: AcpToolUpdate }
): ServerStreamingTurn {
  const { kind, text, tool } = update;
  const blocks = cloneBlocks(resolveStreamingBlocks(turn));
  let seq = nextSeqFromBlocks(blocks);
  const nextId = (prefix: string) => {
    seq += 1;
    return `${prefix}-${seq}`;
  };

  let assistantText = turn.assistantText;
  let thoughtText = turn.thoughtText;
  let activity = turn.activity ?? "";
  const prevLastKind = blocks.length > 0 ? blocks[blocks.length - 1].kind : null;

  if (kind === "agentThoughtChunk") {
    if (text.length > 0) {
      if (
        prevLastKind === "toolGroup" &&
        thoughtText.length > 0 &&
        !thoughtText.endsWith("\n") &&
        !text.startsWith("\n")
      ) {
        thoughtText += "\n\n";
      }
      thoughtText += text;

      const last = blocks[blocks.length - 1];
      if (last && last.kind === "thinking") {
        last.text += text;
      } else {
        finalizePriorRunningTools(blocks);
        pushBoundedBlock(blocks, {
          kind: "thinking",
          id: nextId("think"),
          text,
        });
      }
    }
  } else if (kind === "agentMessageChunk") {
    if (text.length > 0) {
      if (
        prevLastKind === "toolGroup" &&
        assistantText.length > 0 &&
        !assistantText.endsWith("\n") &&
        !text.startsWith("\n")
      ) {
        assistantText += "\n\n";
      }
      assistantText += text;

      const last = blocks[blocks.length - 1];
      if (last && last.kind === "assistantText") {
        last.text += text;
      } else {
        finalizePriorRunningTools(blocks);
        pushBoundedBlock(blocks, {
          kind: "assistantText",
          id: nextId("text"),
          text,
        });
      }
    }
  } else if (kind === "toolActivity") {
    const cleanedText = text.trim();
    if (cleanedText) {
      activity = cleanedText;
    }
    const upstreamId = (tool?.toolCallId ?? "").trim();
    if (tool && upstreamId) {
      const existing = findUpstreamCall(blocks, upstreamId);
      if (existing) {
        updateExistingCall(existing, tool);
      } else {
        const call = buildNewCall(upstreamId, true, text, tool);
        const last = blocks[blocks.length - 1];
        if (last && last.kind === "toolGroup") {
          last.calls.push(call);
        } else {
          pushBoundedBlock(blocks, {
            kind: "toolGroup",
            id: nextId("tools"),
            calls: [call],
          });
        }
      }
    } else {
      const label = (tool?.title ?? "").trim() || cleanedText;
      if (label) {
        const last = blocks[blocks.length - 1];
        if (last && last.kind === "toolGroup") {
          const prevCall = last.calls[last.calls.length - 1];
          if (prevCall && !prevCall.hasUpstreamId) {
            if (prevCall.title === label) {
              if (tool) updateExistingCall(prevCall, tool);
            } else {
              if (prevCall.status === "running") {
                prevCall.status = "completed";
              }
              last.calls.push(buildNewCall(nextId("anon"), false, label, tool));
            }
          } else {
            last.calls.push(buildNewCall(nextId("anon"), false, label, tool));
          }
        } else {
          const callId = nextId("anon");
          const groupId = nextId("tools");
          pushBoundedBlock(blocks, {
            kind: "toolGroup",
            id: groupId,
            calls: [buildNewCall(callId, false, label, tool)],
          });
        }
      }
    }
  } else if (kind === "otherSummary") {
    const cleaned = text.trim();
    if (cleaned) {
      activity = cleaned;
    }
  }

  return {
    ...turn,
    assistantText,
    thoughtText,
    activity: activity || undefined,
    blocks,
  };
}

/**
 * Returns up to 4 `[toolName, count]` badges for a streaming tool group.
 */
export function streamingToolGroupBadges(
  calls: readonly StreamingToolCall[]
): Array<[string, number]> {
  const counts = new Map<string, number>();
  for (const call of calls) {
    const name = (call.toolName ?? "").trim() || "tool";
    counts.set(name, (counts.get(name) ?? 0) + 1);
  }
  return Array.from(counts.entries()).slice(0, 4);
}

/**
 * Stable change key for auto-scroll / ScrollToBottomButton tracking across
 * text, thinking, tool calls, status transitions, and streamed tool outputs.
 */
export function streamingTurnWatchKey(turn: ServerStreamingTurn | null): string {
  if (!turn) return "0";
  const blocks = resolveStreamingBlocks(turn);
  let toolSteps = 0;
  let toolOutputLen = 0;
  let statusHash = 0;
  for (const block of blocks) {
    if (block.kind === "toolGroup") {
      toolSteps += block.calls.length;
      for (const call of block.calls) {
        toolOutputLen += (call.output ?? "").length;
        statusHash += call.status === "running" ? 1 : call.status === "completed" ? 2 : 3;
      }
    }
  }
  return `${blocks.length}:${turn.assistantText.length}:${turn.thoughtText.length}:${toolSteps}:${toolOutputLen}:${statusHash}:${turn.activity ?? ""}`;
}
