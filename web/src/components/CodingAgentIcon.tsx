import type { AgentType } from "../types";

interface AgentLogoMeta {
  src: string;
  monochrome?: boolean;
}

const AGENT_LOGOS: Partial<Record<AgentType, AgentLogoMeta>> = {
  antigravity: { src: "/agent-logo/antigravity-color.webp" },
  opencode: { src: "/agent-logo/opencode.svg", monochrome: true },
  codex: { src: "/agent-logo/codex-color.webp" },
  cline: { src: "/agent-logo/cline.svg", monochrome: true },
  cursor: { src: "/agent-logo/grok.svg", monochrome: true },
  devin: { src: "/agent-logo/devin.svg", monochrome: true },
};

export function CodingAgentIcon({
  agentType,
  size = 14,
  className = "",
}: {
  agentType: AgentType;
  size?: number;
  className?: string;
}) {
  const meta = AGENT_LOGOS[agentType];
  if (!meta) return null;
  return (
    <img
      src={meta.src}
      alt=""
      aria-hidden="true"
      width={size}
      height={size}
      draggable={false}
      decoding="async"
      className={`ca-agent-logo-img${meta.monochrome ? " is-monochrome" : ""}${
        className ? ` ${className}` : ""
      }`}
    />
  );
}
