import test from "node:test";
import assert from "node:assert/strict";
import {
  findAgentMentionsInText,
  findSkillTokensInText,
  isSafeHttpUrl,
  parseInlineNodes,
  parseMarkdownBlocks,
  serializeBlockquoteText,
  serializeTableMarkdown,
} from "../src/lib/markdown.ts";
import { extractQuestionsFromMessage } from "../src/lib/questions.ts";
import type { ChatMessage } from "../src/types.ts";

test("isSafeHttpUrl allows http/https and rejects unsafe or relative urls", () => {
  assert.equal(isSafeHttpUrl("https://example.com/docs"), true);
  assert.equal(isSafeHttpUrl("http://localhost:8080/a"), true);
  assert.equal(isSafeHttpUrl("javascript:alert(1)"), false);
  assert.equal(isSafeHttpUrl("data:text/html,hi"), false);
  assert.equal(isSafeHttpUrl("/relative/path"), false);
  assert.equal(isSafeHttpUrl(""), false);
});

test("parseMarkdownBlocks handles headings, paragraphs, code fences, lists, quotes, tables, hr", () => {
  const src = [
    "# Title",
    "",
    "Hello **world** and `code` [link](https://example.com).",
    "",
    "- item 1",
    "- [x] done",
    "",
    "1. first",
    "2. second",
    "",
    "> quoted line",
    "",
    "---",
    "",
    "| A | B |",
    "| --- | --- |",
    "| 1 | 2 |",
    "",
    "```rust",
    "fn main() {}",
  ].join("\n");

  const blocks = parseMarkdownBlocks(src);
  assert.equal(blocks[0]?.type, "heading");
  assert.equal(blocks[1]?.type, "paragraph");
  assert.equal(blocks[2]?.type, "bullet_list");
  assert.equal(blocks[3]?.type, "ordered_list");
  assert.equal(blocks[4]?.type, "blockquote");
  assert.equal(blocks[5]?.type, "hr");
  assert.equal(blocks[6]?.type, "table");
  assert.equal(blocks[7]?.type, "code_block");
  if (blocks[7]?.type === "code_block") {
    assert.equal(blocks[7].lang, "rust");
    assert.equal(blocks[7].code, "fn main() {}");
  }
});

test("parseInlineNodes handles bold, italic, strike, code, and links", () => {
  const nodes = parseInlineNodes("**b** *i* ~~s~~ `c` [ok](https://a.com)");
  assert.ok(nodes.some((n) => n.type === "bold"));
  assert.ok(nodes.some((n) => n.type === "italic"));
  assert.ok(nodes.some((n) => n.type === "strike"));
  assert.ok(nodes.some((n) => n.type === "code"));
  assert.ok(nodes.some((n) => n.type === "link" && n.url === "https://a.com"));
});

test("findSkillTokensInText and findAgentMentionsInText match Go boundaries", () => {
  const skills = findSkillTokensInText(
    "/brainstorming rồi dùng $plan và $tdd.\n  /verify\nIgnore /Users/a/b.rs",
    true
  );
  assert.deepEqual(
    skills.map((s) => `${s.prefix}${s.name}`),
    ["/brainstorming", "$plan", "$tdd", "/verify"]
  );

  const mentions = findAgentMentionsInText(
    "Nhờ @agy, @codex và @grok-build; bỏ qua user@codex.dev và @codex123"
  );
  assert.deepEqual(
    mentions.map((m) => [m.agentType, m.raw]),
    [
      ["antigravity", "@agy"],
      ["codex", "@codex"],
      ["cursor", "@grok-build"],
    ]
  );
});

test("parseMarkdownBlocks highlights skills and mentions outside code spans and links", () => {
  const blocks = parseMarkdownBlocks(
    "/plan nhờ @codex và $tdd, bỏ qua `@agy` `/nope` [x @codex](https://example.com)",
    { highlightSkills: true, highlightAgentMentions: true }
  );
  assert.equal(blocks[0]?.type, "paragraph");
  if (blocks[0]?.type === "paragraph") {
    assert.ok(
      blocks[0].inlines.some(
        (n) => n.type === "skill_token" && n.prefix === "/" && n.name === "plan"
      )
    );
    assert.ok(
      blocks[0].inlines.some(
        (n) => n.type === "agent_mention" && n.agentType === "codex"
      )
    );
    assert.ok(
      blocks[0].inlines.some(
        (n) => n.type === "skill_token" && n.prefix === "$" && n.name === "tdd"
      )
    );
    assert.ok(
      blocks[0].inlines.some((n) => n.type === "code" && n.text === "@agy")
    );
    assert.ok(
      blocks[0].inlines.some((n) => n.type === "code" && n.text === "/nope")
    );
  }
});

test("serializeTableMarkdown and serializeBlockquoteText serialize cleanly", () => {
  const blocks = parseMarkdownBlocks(
    "| A | B |\n| --- | --- |\n| `x|y` | **bold** |\n\n> First line\n> **Second**\n>\n> - item 1"
  );
  assert.equal(blocks[0]?.type, "table");
  if (blocks[0]?.type === "table") {
    assert.equal(
      serializeTableMarkdown(blocks[0].headers, blocks[0].rows),
      "| A | B |\n| --- | --- |\n| x\\|y | bold |"
    );
  }
  assert.equal(blocks[1]?.type, "blockquote");
  if (blocks[1]?.type === "blockquote") {
    assert.equal(
      serializeBlockquoteText(blocks[1].blocks),
      "First line\nSecond\n\n- item 1"
    );
  }
});

test("extractQuestionsFromMessage parses assistant tool args and JSON array content", () => {
  const base: ChatMessage = {
    id: "m1",
    sessionId: "s1",
    stepIndex: 1,
    role: "assistant",
    content: "",
    attachments: [],
    thinking: "",
    toolName: "ask_question",
    toolArgs: JSON.stringify({
      questions: [
        {
          question: "Choose DB?",
          options: ["(Recommended) SQLite", "Postgres"],
          isMultiSelect: false,
        },
      ],
    }),
    model: "",
    isBranchContext: false,
    createdAt: 0,
  };
  const fromTool = extractQuestionsFromMessage(base);
  assert.equal(fromTool?.length, 1);
  assert.equal(fromTool?.[0]?.question, "Choose DB?");

  const fromContent = extractQuestionsFromMessage({
    ...base,
    toolName: "",
    toolArgs: "",
    content: JSON.stringify([
      { question: "Multi?", options: ["A", "B"], is_multi_select: true },
    ]),
  });
  assert.equal(fromContent?.length, 1);
  assert.equal(fromContent?.[0]?.isMultiSelect, true);

  assert.equal(
    extractQuestionsFromMessage({ ...base, role: "user" }),
    null
  );
});
