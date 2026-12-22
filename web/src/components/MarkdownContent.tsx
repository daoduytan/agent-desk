import { useState, type ReactNode } from "react";
import {
  parseMarkdownBlocks,
  type InlineNode,
  type MarkdownBlock,
} from "../lib/markdown";

export type FileLinkOpenHandler = (path: string, line?: number, endLine?: number) => void;

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(code).catch(() => {});
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1600);
  };

  return (
    <div className="md-code-block">
      <div className="md-code-head">
        <span className="md-code-lang">{lang || "code"}</span>
        <button type="button" className="md-code-copy" onClick={handleCopy}>
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre className="md-code-pre">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function renderInlines(
  nodes: InlineNode[],
  keyPrefix: string,
  onOpenFileLink?: FileLinkOpenHandler
): ReactNode[] {
  return nodes.map((node, idx) => {
    const key = `${keyPrefix}-${idx}`;
    switch (node.type) {
      case "text":
        return <span key={key}>{node.text}</span>;
      case "bold":
        return <strong key={key}>{renderInlines(node.children, key, onOpenFileLink)}</strong>;
      case "italic":
        return <em key={key}>{renderInlines(node.children, key, onOpenFileLink)}</em>;
      case "strike":
        return <del key={key}>{renderInlines(node.children, key, onOpenFileLink)}</del>;
      case "code":
        return (
          <code key={key} className="md-inline-code">
            {node.text}
          </code>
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
            {renderInlines(node.label, key, onOpenFileLink)}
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
              {renderInlines(node.label, key)}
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
            <span>{renderInlines(node.label, key)}</span>
          </button>
        );
      }
    }
  });
}

function renderBlocks(
  blocks: MarkdownBlock[],
  keyPrefix: string,
  onOpenFileLink?: FileLinkOpenHandler
): ReactNode[] {
  return blocks.map((block, idx) => {
    const key = `${keyPrefix}-${idx}`;
    switch (block.type) {
      case "heading": {
        const children = renderInlines(block.inlines, key, onOpenFileLink);
        if (block.level === 1) return <h1 key={key}>{children}</h1>;
        if (block.level === 2) return <h2 key={key}>{children}</h2>;
        if (block.level === 3) return <h3 key={key}>{children}</h3>;
        return <h4 key={key}>{children}</h4>;
      }
      case "paragraph":
        return <p key={key}>{renderInlines(block.inlines, key, onOpenFileLink)}</p>;
      case "hr":
        return <hr key={key} />;
      case "code_block":
        return <CodeBlock key={key} lang={block.lang} code={block.code} />;
      case "blockquote":
        return (
          <blockquote key={key} className="md-blockquote">
            {renderBlocks(block.blocks, key, onOpenFileLink)}
          </blockquote>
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
                {renderInlines(item.inlines, `${key}-li-${itemIdx}`, onOpenFileLink)}
              </li>
            ))}
          </ul>
        );
      case "ordered_list":
        return (
          <ol key={key} start={block.start} className="md-list">
            {block.items.map((item, itemIdx) => (
              <li key={`${key}-li-${itemIdx}`}>
                {renderInlines(item.inlines, `${key}-li-${itemIdx}`, onOpenFileLink)}
              </li>
            ))}
          </ol>
        );
      case "table":
        return (
          <div key={key} className="md-table-wrap">
            <table className="md-table">
              <thead>
                <tr>
                  {block.headers.map((h, ci) => (
                    <th key={`${key}-h-${ci}`}>{renderInlines(h, `${key}-h-${ci}`, onOpenFileLink)}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, ri) => (
                  <tr key={`${key}-r-${ri}`}>
                    {row.map((cell, ci) => (
                      <td key={`${key}-r-${ri}-${ci}`}>
                        {renderInlines(cell, `${key}-r-${ri}-${ci}`, onOpenFileLink)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
    }
  });
}

export function MarkdownContent({
  content,
  onOpenFileLink,
}: {
  content: string;
  onOpenFileLink?: FileLinkOpenHandler;
}) {
  if (!content.trim()) return null;
  const blocks = parseMarkdownBlocks(content);
  return <div className="md-content">{renderBlocks(blocks, "md", onOpenFileLink)}</div>;
}
