import test from "node:test";
import assert from "node:assert/strict";
import {
  isSafeHttpUrl,
  parseInlineNodes,
  parseMarkdownBlocks,
} from "../src/lib/markdown.ts";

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
