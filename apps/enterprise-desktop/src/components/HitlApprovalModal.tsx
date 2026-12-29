import { memo, useCallback, useEffect, useState } from "react";
import {
  api,
  ApprovalKind,
  Job,
  PendingApprovalDto,
  RollbackSnapshotResponse,
  SnapshotRecord,
} from "../api";
import { useDialogA11y } from "../hooks/useDialogA11y";

interface Props {
  approval: PendingApprovalDto | null;
  open: boolean;
  onApproved: (job: Job) => void;
  onRolledBack: (res: RollbackSnapshotResponse) => void;
  onDismiss: () => void;
}

function formatArgsJson(raw: string): string {
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function shortHash(hash: string | null): string {
  if (!hash) return "—";
  if (hash.length <= 16) return hash;
  return `${hash.slice(0, 10)}…${hash.slice(-6)}`;
}

interface ParsedCheckpointArgs {
  summary: string;
  intermediateResults: string[];
  question: string | null;
  nextStep: string | null;
}

function parseCheckpointArgs(raw: string, fallbackSummary: string): ParsedCheckpointArgs {
  try {
    const obj = JSON.parse(raw) as Record<string, unknown>;
    const summary =
      typeof obj.summary === "string" && obj.summary.trim().length > 0
        ? obj.summary.trim()
        : fallbackSummary;
    const intermediateResults = Array.isArray(obj.intermediate_results)
      ? obj.intermediate_results
          .map((item) => (typeof item === "string" ? item.trim() : String(item ?? "").trim()))
          .filter((item) => item.length > 0)
      : [];
    const question =
      typeof obj.question === "string" && obj.question.trim().length > 0
        ? obj.question.trim()
        : null;
    const nextStep =
      typeof obj.next_step === "string" && obj.next_step.trim().length > 0
        ? obj.next_step.trim()
        : null;
    return { summary, intermediateResults, question, nextStep };
  } catch {
    return {
      summary: fallbackSummary,
      intermediateResults: [],
      question: null,
      nextStep: null,
    };
  }
}

function HitlApprovalModal({
  approval,
  open,
  onApproved,
  onRolledBack,
  onDismiss,
}: Props) {
  const [note, setNote] = useState("");
  const [busyAction, setBusyAction] = useState<"approve" | "rollback" | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setError(null);
    setBusyAction(null);
  }, [approval?.approval.id, open]);

  const handleDismiss = useCallback(() => {
    if (busyAction === null) onDismiss();
  }, [busyAction, onDismiss]);

  const dialogRef = useDialogA11y<HTMLDivElement>({
    open: Boolean(open && approval),
    onClose: handleDismiss,
    canClose: busyAction === null,
  });

  if (!open || !approval) return null;

  const ap = approval.approval;
  const approvalKind: ApprovalKind =
    approval.approvalKind ??
    (ap.tool_name === "request_user_checkpoint"
      ? "intermediate_checkpoint"
      : approval.isDestructive
        ? "destructive_tool"
        : "external_action");
  const isCheckpoint = approvalKind === "intermediate_checkpoint";
  const isSystemCommand = approvalKind === "system_command";
  const isExternalAction = approvalKind === "external_action";
  const isInjectionRisk = ap.summary.toLowerCase().includes("prompt injection");
  const snapshots: SnapshotRecord[] = approval.snapshots ?? [];
  const prettyArgs = formatArgsJson(ap.args_json || "{}");
  const checkpointData = isCheckpoint ? parseCheckpointArgs(ap.args_json || "{}", ap.summary) : null;

  const modalTitle = isCheckpoint
    ? "Xác nhận kết quả trung gian"
    : isSystemCommand
      ? "Cảnh báo lệnh ảnh hưởng hệ thống Local"
      : isExternalAction
        ? "Xác nhận thao tác gửi ra bên ngoài"
        : "Human-in-the-Loop Approval Gate";

  const shieldIcon = isCheckpoint ? "📋" : "🛡";

  const noteLabel = isCheckpoint
    ? "Phản hồi / Chỉ dẫn tiếp theo (Tùy chọn)"
    : "Reviewer Note (Optional)";
  const notePlaceholder = isCheckpoint
    ? "Nhập điều chỉnh, lựa chọn hoặc yêu cầu bổ sung để Agent tiếp tục..."
    : "Nhập ghi chú phê duyệt hoặc lý do từ chối / hoàn tác...";

  const approveBtnLabel =
    busyAction === "approve"
      ? isCheckpoint || isExternalAction
        ? "Đang tiếp tục..."
        : isSystemCommand
          ? "Đang thực thi..."
          : "Resuming..."
      : isCheckpoint
        ? "Xác nhận & Tiếp tục"
        : isSystemCommand
          ? "Phê duyệt chạy lệnh"
          : isExternalAction
            ? "Phê duyệt & Tiếp tục"
            : "Approve & Resume";

  const handleApprove = async () => {
    if (busyAction !== null) return;
    setBusyAction("approve");
    setError(null);
    try {
      const trimmed = note.trim();
      const job = await api.approveDestructiveAction(
        ap.job_id,
        trimmed ? trimmed : undefined,
      );
      setNote("");
      onApproved(job);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyAction(null);
    }
  };

  const handleRollback = async () => {
    if (busyAction !== null) return;
    setBusyAction("rollback");
    setError(null);
    try {
      const trimmed = note.trim();
      const res = await api.rollbackSnapshot(
        ap.job_id,
        true,
        trimmed ? trimmed : undefined,
      );
      setNote("");
      onRolledBack(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <div
      className="hitl-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="hitl-modal-title"
      onClick={() => {
        if (busyAction === null) onDismiss();
      }}
    >
      <div ref={dialogRef} className="hitl-modal" onClick={(e) => e.stopPropagation()}>
        <div className="hitl-modal-header">
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <span className="hitl-shield-icon" aria-hidden="true">
              {shieldIcon}
            </span>
            <div>
              <h2 id="hitl-modal-title" style={{ margin: 0, fontSize: 16 }}>
                {modalTitle}
              </h2>
              <div style={{ fontSize: 12, color: "var(--muted)" }}>
                Job <code>{ap.job_id.slice(0, 8)}</code> • Step{" "}
                <code>{ap.step_id}</code>
              </div>
            </div>
          </div>

          <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
            {isCheckpoint ? (
              <span className="badge primary">KẾT QUẢ TRUNG GIAN</span>
            ) : isSystemCommand ? (
              <span className="badge danger">SYSTEM / LOCAL IMPACT</span>
            ) : isExternalAction ? (
              <span className="badge warn">EXTERNAL SIDE EFFECT</span>
            ) : approval.isDestructive ? (
              <span className="badge danger">DESTRUCTIVE ACTION</span>
            ) : (
              <span className="badge warn">TIER 3 APPROVAL</span>
            )}
            {isInjectionRisk && (
              <span className="badge danger">PROMPT INJECTION RISK</span>
            )}
          </div>
        </div>

        {isCheckpoint && checkpointData ? (
          <>
            <div
              className="hitl-tool-banner"
              style={{
                borderColor: "var(--primary, #2563eb)",
                background: "var(--surface-alt)",
              }}
            >
              <div style={{ fontSize: 13, fontWeight: 600, color: "var(--text)" }}>
                {checkpointData.summary}
              </div>

              {checkpointData.intermediateResults.length > 0 && (
                <div style={{ marginTop: 10 }}>
                  <div style={{ fontSize: 12, fontWeight: 600, color: "var(--muted)", marginBottom: 4 }}>
                    Kết quả trung gian đã hoàn thành:
                  </div>
                  <ul style={{ margin: 0, paddingLeft: 18, fontSize: 13, lineHeight: 1.5 }}>
                    {checkpointData.intermediateResults.map((item, idx) => (
                      <li key={idx}>{item}</li>
                    ))}
                  </ul>
                </div>
              )}

              {checkpointData.question && (
                <div
                  style={{
                    marginTop: 10,
                    padding: "8px 10px",
                    borderRadius: 6,
                    border: "1px solid var(--border)",
                    background: "var(--surface)",
                    fontSize: 13,
                  }}
                >
                  <strong>Cần bạn xác nhận / lựa chọn:</strong> {checkpointData.question}
                </div>
              )}

              {checkpointData.nextStep && (
                <div style={{ marginTop: 8, fontSize: 12, color: "var(--muted)" }}>
                  <strong>Bước tiếp theo dự kiến:</strong> {checkpointData.nextStep}
                </div>
              )}
            </div>

            <div className="hitl-section">
              <details>
                <summary
                  className="section-title"
                  style={{ marginTop: 0, cursor: "pointer", userSelect: "none" }}
                >
                  Chi tiết kỹ thuật / Tool Arguments (JSON) — <code>{ap.tool_name}</code>
                </summary>
                <pre className="hitl-args-pre" style={{ marginTop: 8 }}>
                  {prettyArgs}
                </pre>
              </details>
            </div>
          </>
        ) : (
          <>
            <div className="hitl-tool-banner">
              <div className="hitl-tool-row">
                <span className="hitl-label">Tool</span>
                <code className="hitl-tool-name">{ap.tool_name}</code>
              </div>
              <div style={{ fontSize: 13, color: "var(--text)", marginTop: 4 }}>
                {ap.summary}
              </div>
            </div>

            <div className="hitl-section">
              <div className="section-title" style={{ marginTop: 0 }}>
                Tool Arguments (JSON)
              </div>
              <pre className="hitl-args-pre">{prettyArgs}</pre>
            </div>
          </>
        )}

        <div className="hitl-section">
          <div className="section-title" style={{ marginTop: 0 }}>
            Pre-Execution Snapshots ({snapshots.length})
          </div>
          {snapshots.length === 0 ? (
            <div className="hitl-empty-snapshots">
              Chưa có file snapshot nào được ghi nhận trước bước này.
            </div>
          ) : (
            <div className="hitl-snapshot-list">
              {snapshots.map((snap) => (
                <div key={snap.id} className="hitl-snapshot-row">
                  <div className="hitl-snapshot-path" title={snap.file_path}>
                    <span
                      className={`badge ${snap.existed ? "primary" : "ok"}`}
                      style={{ flexShrink: 0 }}
                    >
                      {snap.existed ? "EXISTED" : "NEW"}
                    </span>
                    <code className="hitl-snapshot-file">{snap.file_path}</code>
                  </div>
                  <div className="hitl-snapshot-meta">
                    <span title={snap.blake3_hash ?? "No hash"}>
                      blake3: <code>{shortHash(snap.blake3_hash)}</code>
                    </span>
                    <span>•</span>
                    <span>{formatBytes(snap.compressed_size)}</span>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="hitl-section">
          <label
            htmlFor="hitl-reviewer-note"
            className="section-title"
            style={{ display: "block", marginTop: 0 }}
          >
            {noteLabel}
          </label>
          <textarea
            id="hitl-reviewer-note"
            rows={2}
            placeholder={notePlaceholder}
            value={note}
            disabled={busyAction !== null}
            onChange={(e) => setNote(e.target.value)}
          />
        </div>

        {error && <div className="alert-box">{error}</div>}

        <div className="hitl-modal-footer">
          <button
            type="button"
            disabled={busyAction !== null}
            onClick={onDismiss}
          >
            Dismiss (Review Later)
          </button>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <button
              type="button"
              className="danger"
              disabled={busyAction !== null}
              onClick={() => void handleRollback()}
            >
              {busyAction === "rollback"
                ? "Rolling back..."
                : "Reject & Rollback Snapshot"}
            </button>
            <button
              type="button"
              className="primary"
              disabled={busyAction !== null}
              onClick={() => void handleApprove()}
            >
              {approveBtnLabel}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

export default memo(HitlApprovalModal);
