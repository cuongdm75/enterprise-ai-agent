import { memo, useState } from "react";
import { ExecutionPlan } from "../api";

export interface LiveToolCallItem {
  id: string;
  stepNo: number;
  toolName: string;
  phase: string;
  status: string;
  latencyMs: number;
  resultSummary?: string | null;
  timestamp?: string;
}

interface Props {
  plan: ExecutionPlan | null;
  stepIndex: number;
  jobStatus?: string;
  activeTools: string[];
  toolCalls: LiveToolCallItem[];
  runningToolCalls?: LiveToolCallItem[];
  hasHandoff?: boolean;
  tempFiles?: string[];
}

function ExecutionPlanTracker({
  plan,
  stepIndex,
  jobStatus,
  activeTools,
  toolCalls,
  runningToolCalls = [],
  hasHandoff = false,
  tempFiles = [],
}: Props) {
  const [logExpanded, setLogExpanded] = useState(false);

  const hasPlan = Boolean(plan && (plan.steps.length > 0 || plan.task_summary));
  const hasAny =
    hasPlan || activeTools.length > 0 || toolCalls.length > 0 || runningToolCalls.length > 0;
  if (!hasAny) return null;

  const isCompleted = jobStatus === "completed";
  const isRunning =
    jobStatus === "queued" ||
    jobStatus === "planning" ||
    jobStatus === "executing" ||
    jobStatus === "verifying";
  const steps = plan?.steps ?? [];
  const completedCount = isCompleted
    ? steps.length
    : Math.max(0, Math.min(stepIndex, steps.length));

  const orderedCalls = [...toolCalls].reverse();
  const totalLogItems = steps.length + toolCalls.length;
  const primaryRunningTool = runningToolCalls[0]?.toolName ?? null;
  const extraRunningCount = Math.max(0, runningToolCalls.length - 1);

  return (
    <div className={`plan-tracker-card compact${logExpanded ? " expanded" : ""}`}>
      <div className="plan-tracker-header">
        <div className="plan-tracker-title-row">
          {isRunning || primaryRunningTool ? (
            <span className="swarm-pulse-dot plan-tracker-pulse" aria-hidden="true" />
          ) : (
            <span className="plan-tracker-icon" aria-hidden="true">
              ◈
            </span>
          )}
          <div className="plan-tracker-compact-main">
            <span
              className="plan-tracker-title"
              title={plan?.task_summary || primaryRunningTool || "Nhật ký thực thi"}
            >
              {primaryRunningTool
                ? `Đang chạy: ${primaryRunningTool}${extraRunningCount > 0 ? ` (+${extraRunningCount})` : ""}`
                : plan?.task_summary || (isCompleted ? "Hoàn tất thực thi" : "Tiến trình thực thi")}
            </span>
            <div className="plan-tracker-meta">
              {steps.length > 0 && (
                <span className="badge">
                  {completedCount}/{steps.length} bước
                </span>
              )}
              {toolCalls.length > 0 && (
                <span className="badge">
                  {toolCalls.length} tool call{toolCalls.length > 1 ? "s" : ""}
                </span>
              )}
              {hasHandoff && (
                <span className="badge primary" title="Context handoff checkpoint saved">
                  Handoff
                </span>
              )}
              {tempFiles.length > 0 && (
                <span className="badge" title={tempFiles.join("\n")}>
                  {tempFiles.length} temp
                </span>
              )}
            </div>
          </div>
        </div>
        <button
          type="button"
          className="plan-collapse-btn"
          onClick={() => setLogExpanded((v) => !v)}
          title={logExpanded ? "Ẩn nhật ký bước & tool call" : "Xem nhật ký các bước & tool call"}
        >
          {logExpanded
            ? "Ẩn nhật ký ▴"
            : `Nhật ký${totalLogItems > 0 ? ` (${totalLogItems})` : ""} ▾`}
        </button>
      </div>

      {logExpanded && (
        <div className="plan-tracker-body">
          {steps.length > 0 && (
            <ol className="plan-steps-list">
              {steps.map((stepText, idx) => {
                const state =
                  isCompleted || idx < stepIndex
                    ? "completed"
                    : idx === stepIndex
                      ? "active"
                      : "pending";
                return (
                  <li key={`${idx}-${stepText.slice(0, 24)}`} className={`plan-step-row ${state}`}>
                    <span className={`plan-step-num ${state}`}>
                      {state === "completed" ? "✓" : idx + 1}
                    </span>
                    <span className="plan-step-text">{stepText}</span>
                    <span
                      className={`badge ${state === "completed" ? "ok" : state === "active" ? "primary" : ""}`}
                    >
                      {state === "completed" ? "Done" : state === "active" ? "Active" : "Pending"}
                    </span>
                  </li>
                );
              })}
            </ol>
          )}

          {activeTools.length > 0 && (
            <div className="plan-tools-row">
              <span className="plan-sub-label">Công cụ đã dùng ({activeTools.length}):</span>
              <div className="plan-pills-wrap">
                {activeTools.map((tool) => (
                  <span key={tool} className="plan-tool-pill">
                    {tool}
                  </span>
                ))}
              </div>
            </div>
          )}

          {orderedCalls.length > 0 && (
            <div className="plan-ticker">
              <div className="plan-sub-label">Nhật ký tool calls ({orderedCalls.length}):</div>
              <div className="plan-ticker-list">
                {orderedCalls.map((call) => {
                  const statusLower = call.status.toLowerCase();
                  const isOk =
                    statusLower === "ok" ||
                    statusLower === "completed" ||
                    statusLower === "success";
                  const isErr =
                    statusLower === "failed" ||
                    statusLower === "error" ||
                    statusLower === "rejected";
                  return (
                    <div key={call.id} className="plan-ticker-item">
                      <div style={{ display: "flex", alignItems: "center", gap: 6, minWidth: 0 }}>
                        <span className="plan-ticker-step">#{call.stepNo}</span>
                        <code className="plan-ticker-tool">{call.toolName}</code>
                        <span
                          className={`badge ${isOk ? "ok" : isErr ? "danger" : "warn"}`}
                        >
                          {call.status}
                        </span>
                      </div>
                      <div style={{ display: "flex", alignItems: "center", gap: 8, flexShrink: 0 }}>
                        {call.resultSummary && (
                          <span className="plan-ticker-summary" title={call.resultSummary}>
                            {call.resultSummary}
                          </span>
                        )}
                        <span className="plan-ticker-latency">
                          {call.latencyMs > 0 ? `${call.latencyMs}ms` : call.phase}
                        </span>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

export default memo(ExecutionPlanTracker);
