import test from "node:test";
import assert from "node:assert/strict";
import {
  MAX_STREAMING_BLOCKS,
  MAX_STREAMING_TOOL_OUTPUT_CHARS,
  applyStreamingUpdateToTurn,
  resolveStreamingBlocks,
  streamingToolGroupBadges,
  streamingTurnWatchKey,
} from "../src/lib/streamingTurn.ts";
import type { ServerStreamingTurn } from "../src/types.ts";

function makeTurn(overrides: Partial<ServerStreamingTurn> = {}): ServerStreamingTurn {
  return {
    sessionId: overrides.sessionId ?? "s1",
    userPrompt: overrides.userPrompt ?? "hello",
    attachments: overrides.attachments ?? [],
    assistantText: overrides.assistantText ?? "",
    thoughtText: overrides.thoughtText ?? "",
    activity: overrides.activity,
    blocks: overrides.blocks,
    startedAt: overrides.startedAt ?? 1000,
  };
}

test("applyStreamingUpdateToTurn builds interleaved chronological blocks and auto-completes prior running tools", () => {
  let turn = makeTurn();
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "agentThoughtChunk",
    text: "Step 1",
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "run_command: cargo test",
    tool: {
      toolCallId: "tc-1",
      toolName: "run_command",
      title: "run_command: cargo test",
      status: "running",
      args: '{"command":"cargo test"}',
    },
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "ok",
    tool: {
      toolCallId: "tc-1",
      toolName: "run_command",
      title: "",
      status: "running",
      output: "ok\n",
      outputAppend: true,
    },
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "agentMessageChunk",
    text: "Summary ready.",
  });

  const blocks = resolveStreamingBlocks(turn);
  assert.equal(blocks.length, 3);
  assert.equal(blocks[0].kind, "thinking");
  assert.equal(blocks[1].kind, "toolGroup");
  assert.equal(blocks[2].kind, "assistantText");
  if (blocks[1].kind === "toolGroup") {
    assert.equal(blocks[1].calls.length, 1);
    assert.equal(blocks[1].calls[0].id, "tc-1");
    assert.equal(blocks[1].calls[0].status, "completed");
    assert.equal(blocks[1].calls[0].output, "ok\n");
  }

  // Late failed update still overrides auto-completed tool in place without duplicating blocks.
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "",
    tool: {
      toolCallId: "tc-1",
      status: "failed",
      output: "exit 1",
      outputAppend: false,
    },
  });
  const afterFail = resolveStreamingBlocks(turn);
  assert.equal(afterFail.length, 3);
  if (afterFail[1].kind === "toolGroup") {
    assert.equal(afterFail[1].calls[0].status, "failed");
    assert.equal(afterFail[1].calls[0].output, "exit 1");
  }
  assert.equal(turn.assistantText, "Summary ready.");
  assert.equal(turn.thoughtText, "Step 1");
});

test("applyStreamingUpdateToTurn preserves hydrated blocks from server Hello snapshot without ID collisions", () => {
  let turn = makeTurn({
    blocks: [
      {
        kind: "toolGroup",
        id: "tools-1",
        calls: [
          {
            id: "tc-1",
            hasUpstreamId: true,
            toolName: "run_command",
            title: "run_command: npm test",
            status: "running",
          },
        ],
      },
    ],
  });

  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "pass",
    tool: {
      toolCallId: "tc-1",
      status: "running",
      output: "pass\n",
      outputAppend: true,
    },
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "",
    tool: {
      toolCallId: "tc-1",
      status: "completed",
    },
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "agentMessageChunk",
    text: "Tests green.",
  });

  const blocks = resolveStreamingBlocks(turn);
  assert.equal(blocks.length, 2);
  assert.notEqual(blocks[0].id, blocks[1].id);
  if (blocks[0].kind === "toolGroup") {
    assert.equal(blocks[0].calls.length, 1);
    assert.equal(blocks[0].calls[0].status, "completed");
    assert.equal(blocks[0].calls[0].output, "pass\n");
  }
  assert.ok(streamingTurnWatchKey(turn).length > 0);
});

test("applyStreamingUpdateToTurn truncates long emoji/Vietnamese output tail cleanly and caps block count", () => {
  let turn = makeTurn();
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "run_command: test",
    tool: {
      toolCallId: "cmd-utf",
      toolName: "run_command",
      title: "run_command: test",
      status: "running",
    },
  });

  const bigOutput = "Tiếng Việt 🚀\n".repeat(3000);
  assert.ok(bigOutput.length > MAX_STREAMING_TOOL_OUTPUT_CHARS);
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "Tiếng Việt 🚀",
    tool: {
      toolCallId: "cmd-utf",
      status: "running",
      output: bigOutput,
      outputAppend: true,
    },
  });

  const blocks = resolveStreamingBlocks(turn);
  assert.equal(blocks[0].kind, "toolGroup");
  if (blocks[0].kind === "toolGroup") {
    const call = blocks[0].calls[0];
    assert.equal(call.title, "run_command: test");
    assert.equal(call.outputTruncated, true);
    assert.ok((call.output ?? "").length <= MAX_STREAMING_TOOL_OUTPUT_CHARS);
    assert.ok((call.output ?? "").endsWith("Tiếng Việt 🚀\n"));
    // No lone leading low surrogate (0xDC00..0xDFFF).
    const firstCode = (call.output ?? "").charCodeAt(0);
    assert.ok(firstCode < 0xdc00 || firstCode > 0xdfff);
  }

  for (let i = 0; i < MAX_STREAMING_BLOCKS + 10; i++) {
    turn = applyStreamingUpdateToTurn(turn, {
      kind: i % 2 === 0 ? "agentThoughtChunk" : "agentMessageChunk",
      text: `b${i}`,
    });
  }
  assert.ok(resolveStreamingBlocks(turn).length <= MAX_STREAMING_BLOCKS);
});

test("applyStreamingUpdateToTurn handles anonymous tool fallback and empty-text status completion", () => {
  let turn = makeTurn();
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "Read a.rs",
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "Read a.rs",
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "Read b.rs",
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "",
    tool: { toolCallId: "t-done", status: "completed", title: "Done step" },
  });

  assert.equal(turn.activity, "Read b.rs");
  const blocks = resolveStreamingBlocks(turn);
  assert.equal(blocks.length, 1);
  if (blocks[0].kind === "toolGroup") {
    assert.equal(blocks[0].calls.length, 3);
    assert.equal(blocks[0].calls[0].title, "Read a.rs");
    assert.equal(blocks[0].calls[0].status, "completed");
    assert.equal(blocks[0].calls[1].title, "Read b.rs");
    assert.equal(blocks[0].calls[1].status, "running");
    assert.deepEqual(streamingToolGroupBadges(blocks[0].calls), [["tool", 3]]);
  }
});

test("resolveStreamingBlocks synthesizes fallback blocks for legacy turns missing blocks", () => {
  const legacy = makeTurn({
    thoughtText: "hmm",
    assistantText: "hi",
    blocks: undefined,
  });
  const blocks = resolveStreamingBlocks(legacy);
  assert.equal(blocks.length, 2);
  assert.deepEqual(blocks[0], { kind: "thinking", id: "legacy-thinking", text: "hmm" });
  assert.deepEqual(blocks[1], { kind: "assistantText", id: "legacy-text", text: "hi" });
});

test("applyStreamingUpdateToTurn ignores huge numeric upstream toolCallIds for seq and preserves rich title on bare completion", () => {
  let turn = makeTurn({
    blocks: [
      {
        kind: "toolGroup",
        id: "tools-1",
        calls: [
          {
            id: "call-1734855600123456789",
            hasUpstreamId: true,
            toolName: "read",
            title: "Read Cargo.toml",
            status: "running",
          },
        ],
      },
    ],
  });

  // Bare tool_name completion must not clobber the richer existing title.
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "toolActivity",
    text: "",
    tool: {
      toolCallId: "call-1734855600123456789",
      toolName: "read",
      title: "read",
      status: "completed",
      output: "[workspace]",
    },
  });
  // Subsequent synthetic blocks must keep strictly unique safe IDs despite 19-digit upstream call ID.
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "agentMessageChunk",
    text: "First paragraph",
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "agentThoughtChunk",
    text: "Second thought",
  });
  turn = applyStreamingUpdateToTurn(turn, {
    kind: "agentMessageChunk",
    text: "Final answer",
  });

  const blocks = resolveStreamingBlocks(turn);
  assert.equal(blocks.length, 4);
  if (blocks[0].kind === "toolGroup") {
    assert.equal(blocks[0].calls[0].title, "Read Cargo.toml");
    assert.equal(blocks[0].calls[0].status, "completed");
  }
  const uniqueIds = new Set(blocks.map((b) => b.id));
  assert.equal(uniqueIds.size, 4);
});
