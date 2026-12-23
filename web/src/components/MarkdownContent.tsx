import { Fragment, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  parseMarkdownBlocks,
  serializeBlockquoteText,
  serializeTableMarkdown,
  type InlineNode,
  type MarkdownBlock,
} from "../lib/markdown";
import { agentDisplayName } from "../lib/agents";
import { CodingAgentIcon } from "./CodingAgentIcon";

export type FileLinkOpenHandler = (path: string, line?: number, endLine?: number) => void;

function copyText(text: string): Promise<boolean> {
  if (!text) return Promise.resolve(false);
  if (navigator.clipboard?.writeText) {
    return navigator.clipboard
      .writeText(text)
      .then(() => true)
      .catch(() => false);
  }
  try {
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.top = "-9999px";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(textarea);
    return Promise.resolve(ok);
  } catch {
    return Promise.resolve(false);
  }
}

function BlockCopyButton({
  blockKind,
  label,
  compact = false,
  getText,
}: {
  blockKind: "code" | "table" | "blockquote";
  label: string;
  compact?: boolean;
  getText: () => string;
}) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  const handleCopy = async () => {
    const text = getText();
    if (!text.trim()) return;
    const ok = await copyText(text);
    if (!ok) return;
    setCopied(true);
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
    }
    timerRef.current = window.setTimeout(() => {
      setCopied(false);
      timerRef.current = null;
    }, 1800);
  };

  return (
    <button
      type="button"
      data-action="copy-md-block"
      data-block-kind={blockKind}
      className={`md-code-copy md-block-copy-btn${compact ? " is-floating" : ""}${
        copied ? " is-copied" : ""
      }`}
      title={copied ? "Copied" : label}
      aria-label={copied ? "Copied" : label}
      onClick={(e) => {
        e.stopPropagation();
        void handleCopy();
      }}
    >
      {copied ? "✓ Copied" : "Copy"}
    </button>
  );
}

function SkillCommandIcon() {
  return (
    <svg
      className="md-skill-badge-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M18 3a3 3 0 0 0-3 3v12a3 3 0 0 0 3 3 3 3 0 0 0 3-3 3 3 0 0 0-3-3H6a3 3 0 0 0-3 3 3 3 0 0 0 3 3 3 3 0 0 0 3-3V6a3 3 0 0 0-3-3 3 3 0 0 0-3 3 3 3 0 0 0 3 3h12a3 3 0 0 0 3-3 3 3 0 0 0-3-3z" />
    </svg>
  );
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  return (
    <div className="md-code-block" data-block-kind="code">
      <div className="md-code-head">
        <span className="md-code-lang">{lang || "code"}</span>
        <BlockCopyButton blockKind="code" label="Copy code" getText={() => code} />
      </div>
      <pre className="md-code-pre">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function TableBlock({
  headers,
  rows,
  keyPrefix,
  preserveLineBreaks,
  onOpenFileLink,
}: {
  headers: InlineNode[][];
  rows: InlineNode[][][];
  keyPrefix: string;
  preserveLineBreaks: boolean;
  onOpenFileLink?: FileLinkOpenHandler;
}) {
  return (
    <div className="md-table-block" data-block-kind="table">
      <div className="md-table-toolbar">
        <BlockCopyButton
          blockKind="table"
          label="Copy table"
          compact
          getText={() => serializeTableMarkdown(headers, rows)}
        />
      </div>
      <div className="md-table-wrap">
        <table className="md-table">
          <thead>
            <tr>
              {headers.map((h, ci) => (
                <th key={`${keyPrefix}-h-${ci}`}>
                  {renderInlines(h, `${keyPrefix}-h-${ci}`, preserveLineBreaks, onOpenFileLink)}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, ri) => (
              <tr key={`${keyPrefix}-r-${ri}`}>
                {row.map((cell, ci) => (
                  <td key={`${keyPrefix}-r-${ri}-${ci}`}>
                    {renderInlines(
                      cell,
                      `${keyPrefix}-r-${ri}-${ci}`,
                      preserveLineBreaks,
                      onOpenFileLink
                    )}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function BlockquoteBlock({
  blocks,
  keyPrefix,
  preserveLineBreaks,
  onOpenFileLink,
}: {
  blocks: MarkdownBlock[];
  keyPrefix: string;
  preserveLineBreaks: boolean;
  onOpenFileLink?: FileLinkOpenHandler;
}) {
  return (
    <div className="md-blockquote-block" data-block-kind="blockquote">
      <blockquote className="md-blockquote">
        {renderBlocks(blocks, keyPrefix, preserveLineBreaks, onOpenFileLink)}
      </blockquote>
      <BlockCopyButton
        blockKind="blockquote"
        label="Copy quote"
        compact
        getText={() => serializeBlockquoteText(blocks)}
      />
    </div>
  );
}

function renderTextWithLineBreaks(
  text: string,
  keyPrefix: string,
  preserveLineBreaks: boolean
): ReactNode {
  if (!preserveLineBreaks || !text.includes("\n")) {
    return text;
  }
  const parts = text.split("\n");
  return parts.map((part, idx) => (
    <Fragment key={`${keyPrefix}-br-${idx}`}>
      {part}
      {idx < parts.length - 1 ? <br /> : null}
    </Fragment>
  ));
}

function renderInlines(
  nodes: InlineNode[],
  keyPrefix: string,
  preserveLineBreaks: boolean,
  onOpenFileLink?: FileLinkOpenHandler
): ReactNode[] {
  return nodes.map((node, idx) => {
    const key = `${keyPrefix}-${idx}`;
    switch (node.type) {
      case "text":
        return (
          <span key={key}>
            {renderTextWithLineBreaks(node.text, key, preserveLineBreaks)}
          </span>
        );
      case "bold":
        return (
          <strong key={key}>
            {renderInlines(node.children, key, preserveLineBreaks, onOpenFileLink)}
          </strong>
        );
      case "italic":
        return (
          <em key={key}>
            {renderInlines(node.children, key, preserveLineBreaks, onOpenFileLink)}
          </em>
        );
      case "strike":
        return (
          <del key={key}>
            {renderInlines(node.children, key, preserveLineBreaks, onOpenFileLink)}
          </del>
        );
      case "code":
        return (
          <code key={key} className="md-inline-code">
            {node.text}
          </code>
        );
      case "skill_token":
        return (
          <span
            key={key}
            className="md-skill-badge"
            data-skill-token={`${node.prefix}${node.name}`}
            title={`Skill: ${node.prefix}${node.name}`}
          >
            <SkillCommandIcon />
            <span>{node.raw}</span>
          </span>
        );
      case "agent_mention":
        return (
          <span
            key={key}
            className="md-agent-mention"
            data-agent-mention={node.agentType}
            title={agentDisplayName(node.agentType)}
          >
            <CodingAgentIcon agentType={node.agentType} size={12} />
            <span>{node.raw}</span>
          </span>
        );
      case "link":
        return (
          <a
            key={key}
            href={node.url}
            target="_blank"
            rel="noopener noreferrer"
            className="md-link"
          >
            {renderInlines(node.label, key, preserveLineBreaks, onOpenFileLink)}
          </a>
        );
      case "file_link": {
        const lineSuffix = node.line
          ? node.endLine
            ? `:${node.line}-${node.endLine}`
            : `:${node.line}`
          : "";
        if (!onOpenFileLink) {
          return (
            <span key={key} className="md-file-link md-file-link--inert">
              {renderInlines(node.label, key, preserveLineBreaks)}
            </span>
          );
        }
        return (
          <button
            key={key}
            type="button"
            className="md-file-link"
            title={`${node.path}${lineSuffix}`}
            onClick={() => onOpenFileLink(node.path, node.line, node.endLine)}
          >
            <span aria-hidden="true">{node.kind === "code" ? "📄" : "📘"}</span>
            <span>{renderInlines(node.label, key, preserveLineBreaks)}</span>
          </button>
        );
      }
    }
  });
}

function renderBlocks(
  blocks: MarkdownBlock[],
  keyPrefix: string,
  preserveLineBreaks: boolean,
  onOpenFileLink?: FileLinkOpenHandler
): ReactNode[] {
  return blocks.map((block, idx) => {
    const key = `${keyPrefix}-${idx}`;
    switch (block.type) {
      case "heading": {
        const children = renderInlines(block.inlines, key, preserveLineBreaks, onOpenFileLink);
        if (block.level === 1) return <h1 key={key}>{children}</h1>;
        if (block.level === 2) return <h2 key={key}>{children}</h2>;
        if (block.level === 3) return <h3 key={key}>{children}</h3>;
        return <h4 key={key}>{children}</h4>;
      }
      case "paragraph":
        return (
          <p key={key}>
            {renderInlines(block.inlines, key, preserveLineBreaks, onOpenFileLink)}
          </p>
        );
      case "hr":
        return <hr key={key} />;
      case "code_block":
        return <CodeBlock key={key} lang={block.lang} code={block.code} />;
      case "blockquote":
        return (
          <BlockquoteBlock
            key={key}
            blocks={block.blocks}
            keyPrefix={key}
            preserveLineBreaks={preserveLineBreaks}
            onOpenFileLink={onOpenFileLink}
          />
        );
      case "bullet_list":
        return (
          <ul key={key} className="md-list">
            {block.items.map((item, itemIdx) => (
              <li key={`${key}-li-${itemIdx}`}>
                {item.task !== null && (
                  <span className="md-task-box" aria-hidden="true">
                    {item.task ? "☑" : "☐"}
                  </span>
                )}
                {renderInlines(
                  item.inlines,
                  `${key}-li-${itemIdx}`,
                  preserveLineBreaks,
                  onOpenFileLink
                )}
              </li>
            ))}
          </ul>
        );
      case "ordered_list":
        return (
          <ol key={key} start={block.start} className="md-list">
            {block.items.map((item, itemIdx) => (
              <li key={`${key}-li-${itemIdx}`}>
                {renderInlines(
                  item.inlines,
                  `${key}-li-${itemIdx}`,
                  preserveLineBreaks,
                  onOpenFileLink
                )}
              </li>
            ))}
          </ol>
        );
      case "table":
        return (
          <TableBlock
            key={key}
            headers={block.headers}
            rows={block.rows}
            keyPrefix={key}
            preserveLineBreaks={preserveLineBreaks}
            onOpenFileLink={onOpenFileLink}
          />
        );
    }
  });
}

export function MarkdownContent({
  content,
  className = "",
  preserveLineBreaks = false,
  highlightSkills = false,
  highlightAgentMentions = false,
  onOpenFileLink,
}: {
  content: string;
  className?: string;
  preserveLineBreaks?: boolean;
  highlightSkills?: boolean;
  highlightAgentMentions?: boolean;
  onOpenFileLink?: FileLinkOpenHandler;
}) {
  const blocks = useMemo(
    () =>
      parseMarkdownBlocks(content, {
        highlightSkills,
        highlightAgentMentions,
      }),
    [content, highlightSkills, highlightAgentMentions]
  );
  return (
    <div className={`md-content${className ? ` ${className}` : ""}`}>
      {renderBlocks(blocks, "md", preserveLineBreaks, onOpenFileLink)}
    </div>
  );
}
