import test from "node:test";
import assert from "node:assert/strict";
import {
  extractMarkdownToolFiles,
  formatLanguageLabel,
  isMarkdownPath,
  isSupportedSessionFilePath,
  parseSessionFileHref,
} from "../src/lib/markdownFiles.ts";
import type { ChatMessage } from "../src/types.ts";

test("parseSessionFileHref parses markdown, code, line ranges, file URLs, and rejects secrets/unsafe schemes", () => {
  assert.deepEqual(parseSessionFileHref("src/main.rs#L12-L20"), {
    path: "src/main.rs",
    line: 12,
    endLine: 20,
    kind: "code",
  });
  assert.deepEqual(parseSessionFileHref("docs/plan.md#L20-L10"), {
    path: "docs/plan.md",
    line: 10,
    endLine: 20,
    kind: "markdown",
  });
  assert.deepEqual(parseSessionFileHref("file:///Users/dev/docs/a%20b.md#L5"), {
    path: "/Users/dev/docs/a b.md",
    line: 5,
    kind: "markdown",
  });
  assert.equal(parseSessionFileHref("https://example.com/a.md"), null);
  assert.equal(parseSessionFileHref("javascript:alert(1)"), null);
  assert.equal(parseSessionFileHref(".env"), null);
  assert.equal(parseSessionFileHref(".git/config"), null);
  assert.equal(parseSessionFileHref("file://evil.com/a.ts"), null);
});

test("path classification and tool file extraction", () => {
  assert.equal(isMarkdownPath("README.md"), true);
  assert.equal(isMarkdownPath("src/app.ts"), false);
  assert.equal(isSupportedSessionFilePath("Makefile"), true);
  assert.equal(isSupportedSessionFilePath(".env.example"), true);
  assert.equal(isSupportedSessionFilePath(".env.local"), false);
  assert.equal(formatLanguageLabel("rust"), "Rust");
  assert.equal(formatLanguageLabel(undefined, "src/App.tsx"), "TSX");

  const steps: ChatMessage[] = [
    {
      id: "1",
      role: "tool",
      content: "",
      thinking: "",
      toolName: "write_file",
      toolArgs: JSON.stringify({ Path: "docs/spec.md", Overwrite: false }),
      toolResult: "",
      model: "",
      attachments: [],
      createdAt: 1,
    },
    {
      id: "2",
      role: "tool",
      content: "",
      thinking: "",
      toolName: "edit_file",
      toolArgs: JSON.stringify({ Path: "src/app.ts" }),
      toolResult: "",
      model: "",
      attachments: [],
      createdAt: 2,
    },
  ];
  assert.deepEqual(extractMarkdownToolFiles(steps), [
    { path: "docs/spec.md", name: "spec.md", action: "created" },
  ]);
});
