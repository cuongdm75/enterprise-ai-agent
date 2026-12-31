import { memo, useMemo, useState } from "react";
import {
  formatTokens,
  SwarmAgentNode,
  SwarmAgentStatus,
  SwarmDetailDto,
  SwarmMessage,
  SwarmMessageKind,
  SwarmStatus,
} from "../api";

export interface SwarmChatInlinePanelProps {
  detail: SwarmDetailDto;
  hasFinalMessageInChat: boolean;
  onOpenSwarmDashboard?: (swarmId: string) => void;
  onCancelSwarm?: (swarmId: string) => void;
  cancelling?: boolean;
}

const ACTIVE_SWARM_STATUSES = new Set<SwarmStatus>([
  "analyzing",
  "planning",
  "executing",
  "reviewing",
  "evaluating",
  "reworking",
  "improving_skills",
]);

const ACTIVE_AGENT_STATUSES = new Set<SwarmAgentStatus>([
  "thinking",
  "running",
  "reviewing",
  "reworking",
]);

function swarmStatusInfo(status: SwarmStatus): {
  label: string;
  badgeClass: string;
} {
  switch (status) {
    case "analyzing":
      return { label: "Đang phân tích", badgeClass: "primary" };
    case "planning":
      return { label: "Đang lập kế hoạch", badgeClass: "primary" };
    case "executing":
      return { label: "Đang thực thi song song", badgeClass: "primary" };
    case "reviewing":
      return { label: "Đang rà soát", badgeClass: "primary" };
    case "evaluating":
      return { label: "Đang đánh giá", badgeClass: "warn" };
    case "reworking":
      return { label: "Đang làm lại (Rework)", badgeClass: "warn" };
    case "improving_skills":
      return { label: "Đang hoàn tất", badgeClass: "primary" };
    case "completed":
      return { label: "Hoàn tất", badgeClass: "ok" };
    case "failed":
      return { label: "Thất bại", badgeClass: "danger" };
    case "cancelled":
      return { label: "Đã hủy", badgeClass: "" };
  }
}

function agentStatusLabel(status: SwarmAgentStatus): {
  label: string;
  badgeClass: string;
} {
  switch (status) {
    case "queued":
      return { label: "Chờ", badgeClass: "" };
    case "thinking":
      return { label: "Suy nghĩ", badgeClass: "primary" };
    case "running":
      return { label: "Đang chạy", badgeClass: "primary" };
    case "reviewing":
      return { label: "Rà soát", badgeClass: "primary" };
    case "reworking":
      return { label: "Làm lại", badgeClass: "warn" };
    case "completed":
      return { label: "Hoàn tất", badgeClass: "ok" };
    case "failed":
      return { label: "Lỗi", badgeClass: "danger" };
    case "skipped":
      return { label: "Bỏ qua", badgeClass: "" };
  }
}

function roleIconAndLabel(role: SwarmAgentNode["role"]): { icon: string; label: string } {
  switch (role) {
    case "orchestrator":
      return { icon: "🧠", label: "Orchestrator" };
    case "subagent":
      return { icon: "🤖", label: "Subagent" };
    case "evaluator":
      return { icon: "⚖️", label: "Evaluator" };
    case "skill_improver":
      return { icon: "✨", label: "Skill Improver" };
  }
}

function messageKindBadge(kind: SwarmMessageKind): { label: string; bg: string; color: string } {
  switch (kind) {
    case "plan":
      return { label: "Kế hoạch", bg: "#eef2ff", color: "#4338ca" };
    case "skill_selected":
      return { label: "Skill", bg: "#f3e8ff", color: "#6d28d9" };
    case "dispatch":
      return { label: "Phân công", bg: "#e0f2fe", color: "#0369a1" };
    case "progress":
      return { label: "Tiến độ", bg: "#f1f5f9", color: "#475569" };
    case "tool_call":
      return { label: "Tool", bg: "#ecfeff", color: "#0e7490" };
    case "result":
      return { label: "Kết quả", bg: "#dcfce7", color: "#15803d" };
    case "review":
      return { label: "Rà soát", bg: "#fef9c3", color: "#a16207" };
    case "evaluation":
      return { label: "Đánh giá", bg: "#fef3c7", color: "#b45309" };
    case "rework":
      return { label: "Làm lại", bg: "#ffedd5", color: "#c2410c" };
    case "done":
      return { label: "Tổng hợp", bg: "#dcfce7", color: "#166534" };
    case "error":
      return { label: "Lỗi", bg: "#fee2e2", color: "#b91c1c" };
    case "skill_proposal":
      return { label: "Đề xuất", bg: "#f5f3ff", color: "#7c3aed" };
    case "handoff":
      return { label: "Bàn giao", bg: "#eef2ff", color: "#4338ca" };
    case "compact":
      return { label: "Nén ngữ cảnh", bg: "#ccfbf1", color: "#0f766e" };
    case "checkpoint":
      return { label: "Điểm lưu", bg: "#d1fae5", color: "#047857" };
  }
}

function formatStepTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString("vi-VN", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function SwarmChatInlinePanel({
  detail,
  hasFinalMessageInChat,
  onOpenSwarmDashboard,
  onCancelSwarm,
  cancelling = false,
}: SwarmChatInlinePanelProps) {
  const { run, agents, messages } = detail;
  const isActive = ACTIVE_SWARM_STATUSES.has(run.status);
  const statusInfo = swarmStatusInfo(run.status);

  const [subagentsExpanded, setSubagentsExpanded] = useState(true);
  const [stepsExpanded, setStepsExpanded] = useState(isActive);
  const [expandedAgentOutputs, setExpandedAgentOutputs] = useState<Record<string, boolean>>({});

  // Exclude background skill_improver from visible swarm execution agents & steps
  const visibleAgents = useMemo(() => {
    const filtered = agents.filter((a) => a.role !== "skill_improver");
    const subagents = filtered.filter((a) => a.role === "subagent");
    const evaluators = filtered.filter((a) => a.role === "evaluator");
    const orchestrators = filtered.filter((a) => a.role === "orchestrator");
    return [...subagents, ...evaluators, ...orchestrators];
  }, [agents]);

  const subagentCount = useMemo(
    () => agents.filter((a) => a.role === "subagent").length,
    [agents],
  );
  const completedSubagents = useMemo(
    () => agents.filter((a) => a.role === "subagent" && a.status === "completed").length,
    [agents],
  );

  const visibleSteps = useMemo<SwarmMessage[]>(() => {
    return messages.filter(
      (m) =>
        m.fromAgent !== "skill-improver" &&
        m.toAgent !== "skill-improver" &&
        m.kind !== "skill_proposal",
    );
  }, [messages]);

  const totalTokens = run.tokenIn + run.tokenOut;

  return (
    <div className="swarm-inline-panel">
      {/* Header */}
      <div className="swarm-inline-header">
        <div className="swarm-inline-header-left">
          <span className="swarm-inline-title">
            {isActive && <span className="swarm-pulse-dot" />}
            🐝 Kết quả thực thi Swarm
          </span>
          <span className={`badge ${statusInfo.badgeClass}`}>{statusInfo.label}</span>
          {subagentCount > 0 && (
            <span className="badge">
              Subagents: {completedSubagents}/{subagentCount}
            </span>
          )}
          {run.evaluationScore !== null && (
            <span className="badge ok">★ {run.evaluationScore}/100</span>
          )}
          {run.reworkRound > 0 && (
            <span className="badge warn">Rework vòng {run.reworkRound}</span>
          )}
          {totalTokens > 0 && (
            <span className="badge" title={`In: ${run.tokenIn} • Out: ${run.tokenOut}`}>
              {formatTokens(totalTokens)} tokens
            </span>
          )}
        </div>
        <div className="swarm-inline-header-actions">
          {isActive && onCancelSwarm && (
            <button
              type="button"
              className="danger"
              style={{ padding: "3px 9px", fontSize: 11 }}
              disabled={cancelling}
              onClick={() => onCancelSwarm(run.id)}
            >
              {cancelling ? "Đang hủy..." : "Dừng Swarm"}
            </button>
          )}
          {onOpenSwarmDashboard && (
            <button
              type="button"
              style={{ padding: "3px 9px", fontSize: 11 }}
              onClick={() => onOpenSwarmDashboard(run.id)}
            >
              Mở Sơ đồ Swarm ↗
            </button>
          )}
        </div>
      </div>

      {/* Plan Summary (if available) */}
      {run.plan && run.plan.analysis && (
        <div className="swarm-inline-plan-note">
          <strong>Phân tích điều phối:</strong> {run.plan.analysis}
        </div>
      )}

      {/* Section 1: Per-Subagent Outputs */}
      <div className="swarm-inline-section">
        <button
          type="button"
          className="swarm-inline-section-toggle"
          onClick={() => setSubagentsExpanded((v) => !v)}
        >
          <span>
            {subagentsExpanded ? "▾" : "▸"} Kết quả từng Agent ({visibleAgents.length})
          </span>
          <span className="swarm-inline-section-hint">
            {subagentsExpanded ? "Thu gọn" : "Mở rộng"}
          </span>
        </button>

        {subagentsExpanded && (
          <div className="swarm-inline-agent-list">
            {visibleAgents.length === 0 ? (
              <div className="swarm-inline-empty">
                Orchestrator đang phân tích yêu cầu và khởi tạo các Subagent...
              </div>
            ) : (
              visibleAgents.map((agent) => {
                const rMeta = roleIconAndLabel(agent.role);
                const sMeta = agentStatusLabel(agent.status);
                const agentActive = ACTIVE_AGENT_STATUSES.has(agent.status);
                const outputText =
                  agent.role === "evaluator"
                    ? agent.outputSummary || run.evaluationSummary || ""
                    : agent.outputSummary || "";
                const isLong = outputText.length > 360;
                const isExpanded = Boolean(expandedAgentOutputs[agent.agentKey]);
                const displayedOutput =
                  isLong && !isExpanded ? `${outputText.slice(0, 360)}…` : outputText;

                return (
                  <div
                    key={agent.agentKey}
                    className={`swarm-inline-agent-card ${agentActive ? "is-active" : ""}`}
                  >
                    <div className="swarm-inline-agent-head">
                      <div className="swarm-inline-agent-name">
                        <span>{rMeta.icon}</span>
                        <strong>{agent.name || agent.agentKey}</strong>
                        <span className="badge" style={{ fontSize: 10 }}>
                          {rMeta.label}
                        </span>
                        <span className={`badge ${sMeta.badgeClass}`} style={{ fontSize: 10 }}>
                          {sMeta.label}
                        </span>
                        {agent.attempt > 1 && (
                          <span className="badge warn" style={{ fontSize: 10 }}>
                            Lần {agent.attempt}
                          </span>
                        )}
                      </div>
                      <div className="swarm-inline-agent-meta">
                        {agent.model && (
                          <span className="swarm-inline-model-chip">{agent.model}</span>
                        )}
                        {agent.tokenIn + agent.tokenOut > 0 && (
                          <span>{formatTokens(agent.tokenIn + agent.tokenOut)} tok</span>
                        )}
                      </div>
                    </div>

                    {agent.objective && (
                      <div className="swarm-inline-agent-objective">
                        <strong>Nhiệm vụ:</strong> {agent.objective}
                      </div>
                    )}

                    {agent.assignedSkills.length > 0 && (
                      <div className="swarm-inline-skill-chips">
                        {agent.assignedSkills.map((sk) => (
                          <span key={sk} className="swarm-inline-skill-chip">
                            ✦ {sk}
                          </span>
                        ))}
                      </div>
                    )}

                    {outputText ? (
                      <div className="swarm-inline-agent-output">
                        <div className="swarm-inline-output-text">{displayedOutput}</div>
                        {isLong && (
                          <button
                            type="button"
                            className="swarm-inline-link-btn"
                            onClick={() =>
                              setExpandedAgentOutputs((prev) => ({
                                ...prev,
                                [agent.agentKey]: !prev[agent.agentKey],
                              }))
                            }
                          >
                            {isExpanded ? "Thu gọn kết quả" : "Xem đầy đủ kết quả"}
                          </button>
                        )}
                      </div>
                    ) : agentActive ? (
                      <div className="swarm-inline-agent-pending">
                        Đang thực thi và tổng hợp kết quả...
                      </div>
                    ) : null}

                    {agent.artifacts.length > 0 && (
                      <div className="swarm-inline-agent-artifacts">
                        📎 Tệp tạo ra:{" "}
                        {agent.artifacts.map((fp) => (
                          <code key={fp} className="swarm-inline-artifact-code" title={fp}>
                            {fp.split(/[\\/]/).pop()}
                          </code>
                        ))}
                      </div>
                    )}

                    {agent.error && (
                      <div className="swarm-inline-agent-error">⚠ Lỗi: {agent.error}</div>
                    )}
                  </div>
                );
              })
            )}
          </div>
        )}
      </div>

      {/* Section 2: Execution Steps Timeline */}
      <div className="swarm-inline-section">
        <button
          type="button"
          className="swarm-inline-section-toggle"
          onClick={() => setStepsExpanded((v) => !v)}
        >
          <span>
            {stepsExpanded ? "▾" : "▸"} Các bước thực thi ({visibleSteps.length})
          </span>
          <span className="swarm-inline-section-hint">
            {stepsExpanded ? "Thu gọn" : "Xem chi tiết từng bước"}
          </span>
        </button>

        {stepsExpanded && (
          <div className="swarm-inline-steps-list">
            {visibleSteps.length === 0 ? (
              <div className="swarm-inline-empty">Chưa có bước thực thi nào được ghi nhận.</div>
            ) : (
              visibleSteps.map((step, idx) => {
                const kMeta = messageKindBadge(step.kind);
                return (
                  <div key={step.id} className="swarm-inline-step-row">
                    <div className="swarm-inline-step-meta">
                      <span className="swarm-inline-step-num">#{idx + 1}</span>
                      <span
                        className="badge"
                        style={{
                          background: kMeta.bg,
                          color: kMeta.color,
                          fontSize: 10,
                        }}
                      >
                        {kMeta.label}
                      </span>
                      <span className="swarm-inline-step-route">
                        <strong>{step.fromAgent}</strong> → <strong>{step.toAgent}</strong>
                      </span>
                      <span className="swarm-inline-step-time">
                        {formatStepTime(step.createdAt)}
                      </span>
                    </div>
                    <div className="swarm-inline-step-content">{step.content}</div>
                  </div>
                );
              })
            )}
          </div>
        )}
      </div>

      {/* Section 3: Final Synthesized Result (if not already rendered as an assistant chat bubble) */}
      {run.finalOutput && !hasFinalMessageInChat && (
        <div className="swarm-inline-final-output">
          <div className="swarm-inline-final-head">✅ Kết quả tổng hợp cuối cùng</div>
          <div className="swarm-inline-final-body">{run.finalOutput}</div>
        </div>
      )}
    </div>
  );
}

export default memo(SwarmChatInlinePanel);
