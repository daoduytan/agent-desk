import test from "node:test";
import assert from "node:assert/strict";
import {
  formatMarkdownReviewPrompt,
  splitMarkdownBlocksWithLines,
} from "../src/lib/markdownReview.ts";

test("splitMarkdownBlocksWithLines produces accurate 1-based line ranges and headings", () => {
  const md = "# Intro\n\nParagraph line 1\nParagraph line 2\n\n```ts\nconst x = 1;\n```\n";
  const blocks = splitMarkdownBlocksWithLines(md);
  assert.equal(blocks.length, 3);
  assert.equal(blocks[0].startLine, 1);
  assert.equal(blocks[0].endLine, 1);
  assert.equal(blocks[0].heading, "# Intro");
  assert.equal(blocks[1].startLine, 3);
  assert.equal(blocks[1].endLine, 4);
  assert.equal(blocks[2].startLine, 6);
  assert.equal(blocks[2].endLine, 8);
});

test("formatMarkdownReviewPrompt matches Go review prompt structure", () => {
  const prompt = formatMarkdownReviewPrompt(
    "src/app.ts",
    [
      {
        id: "c1",
        filePath: "src/app.ts",
        startLine: 10,
        endLine: 12,
        quote: "const a = 1;",
        body: "Use descriptive name",
        createdAt: 1,
      },
    ],
    "LGTM after this fix."
  );
  assert.ok(prompt.includes("Please address the following review comments on `src/app.ts`:"));
  assert.ok(prompt.includes("1. **Lines 10–12**"));
  assert.ok(prompt.includes("> const a = 1;"));
  assert.ok(prompt.includes("Use descriptive name"));
  assert.ok(prompt.includes("Overall note: LGTM after this fix."));
});
