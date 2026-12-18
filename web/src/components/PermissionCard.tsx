import { useMemo } from "react";
import { permissionToolLabel } from "../lib/agents";
import { formatJsonPretty } from "../lib/format";
import {
  permissionSubagentBadgeLabel,
  permissionViewSubagentTarget,
} from "../lib/subagents";
import type { PendingPermissionInfo } from "../types";
import { CollapsibleBlock } from "./CollapsibleBlock";

export interface PermissionCardProps {
  perm: PendingPermissionInfo;
  busy: boolean;
  onDecide: (permId: string, allow: boolean) => void;
  onOpenSubagent?: (parentSessionId: string, subagentId: string) => void;
  currentSubagentId?: string | null;
}

export function PermissionCard({
  perm,
  busy,
  onDecide,
  onOpenSubagent,
  currentSubagentId,
}: PermissionCardProps) {
  const prettyArgs = useMemo(
    () => formatJsonPretty(perm.argsJson),
    [perm.argsJson]
  );
  const subagentBadge = useMemo(
    () => permissionSubagentBadgeLabel(perm),
    [perm]
  );
  const subagentTarget = useMemo(
    () => permissionViewSubagentTarget(perm, currentSubagentId),
    [perm, currentSubagentId]
  );

  return (
    <div
      className="permission-card"
      role="region"
      aria-label="Yêu cầu phê duyệt"
      data-perm-id={perm.id}
    >
      <div className="permission-header">
        <div className="permission-header-left">
          <span className="permission-title">⚠ Cần phê duyệt</span>
          {subagentBadge && (
            <span className="permission-subagent-pill">{subagentBadge}</span>
          )}
        </div>
        <span className="permission-tool">{permissionToolLabel(perm.toolName)}</span>
      </div>

      <div className="permission-summary">{perm.summary}</div>

      {prettyArgs && (
        <CollapsibleBlock label="Tham số chi tiết" content={prettyArgs} />
      )}

      <div className="permission-actions">
        <button
          type="button"
          className="btn btn--allow"
          disabled={busy}
          onClick={() => onDecide(perm.id, true)}
        >
          {busy ? "Đang gửi..." : "✓ Cho phép"}
        </button>
        <button
          type="button"
          className="btn btn--deny"
          disabled={busy}
          onClick={() => onDecide(perm.id, false)}
        >
          {busy ? "Đang gửi..." : "✕ Từ chối"}
        </button>
        {onOpenSubagent && subagentTarget && (
          <button
            type="button"
            className="btn btn--subagent permission-view-subagent-btn"
            disabled={busy}
            onClick={() =>
              onOpenSubagent(
                subagentTarget.parentSessionId,
                subagentTarget.subagentId
              )
            }
          >
            Xem subagent
          </button>
        )}
      </div>
    </div>
  );
}
