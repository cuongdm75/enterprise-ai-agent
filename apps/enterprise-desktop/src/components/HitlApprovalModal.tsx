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

interface ParsedZaloArgs {
  raw: string;
  parseError: boolean;
  actionLabel: string;
  ctaLabel: string | null;
  ctaBusyLabel: string | null;
  isGroup: boolean | null;
  threadName: string | null;
  recipientId: string | null;
  recipientKey: "to_id" | "thread_id" | null;
  text: string | null;
  filePath: string | null;
  caption: string | null;
  when: string | null;
  action: string | null;
  keyword: string | null;
  matchMode: string | null;
  replyText: string | null;
  scheduledId: string | null;
  msgId: string | null;
}

const ZALO_ACTION_META: Record<
  string,
  { title: string; actionLabel: string; ctaLabel: string | null; ctaBusyLabel: string | null }
> = {
  zalo__zalo_send_message: {
    title: "Xác nhận gửi tin nhắn Zalo",
    actionLabel: "Gửi tin nhắn Zalo",
    ctaLabel: "Xác nhận gửi Zalo",
    ctaBusyLabel: "Đang gửi Zalo...",
  },
  zalo__zalo_send_file: {
    title: "Xác nhận gửi tệp qua Zalo",
    actionLabel: "Gửi tệp qua Zalo",
    ctaLabel: "Xác nhận gửi Zalo",
    ctaBusyLabel: "Đang gửi Zalo...",
  },
  zalo__zalo_schedule_message: {
    title: "Xác nhận hẹn giờ gửi Zalo",
    actionLabel: "Hẹn giờ gửi tin Zalo",
    ctaLabel: "Xác nhận hẹn giờ Zalo",
    ctaBusyLabel: "Đang hẹn giờ...",
  },
  zalo__zalo_mark_read: {
    title: "Xác nhận đánh dấu đã đọc (Zalo)",
    actionLabel: "Đánh dấu đã đọc trên Zalo",
    ctaLabel: null,
    ctaBusyLabel: null,
  },
  zalo__zalo_cancel_scheduled: {
    title: "Xác nhận hủy tin hẹn giờ (Zalo)",
    actionLabel: "Hủy tin nhắn hẹn giờ",
    ctaLabel: null,
    ctaBusyLabel: null,
  },
  zalo__zalo_privacy: {
    title: "Xác nhận quyền riêng tư tệp (Zalo)",
    actionLabel: "Thay đổi quyền riêng tư đọc tệp",
    ctaLabel: null,
    ctaBusyLabel: null,
  },
  zalo__zalo_configure_autoreply: {
    title: "Xác nhận cấu hình trả lời tự động (Zalo)",
    actionLabel: "Cấu hình trả lời tự động",
    ctaLabel: null,
    ctaBusyLabel: null,
  },
};

function asNonEmptyString(val: unknown): string | null {
  if (typeof val === "string") {
    const trimmed = val.trim();
    return trimmed.length > 0 ? trimmed : null;
  }
  if (typeof val === "number" && Number.isFinite(val)) {
    return String(val);
  }
  return null;
}

function parseZaloArgs(toolName: string, raw: string): ParsedZaloArgs {
  const meta = ZALO_ACTION_META[toolName] ?? {
    title: "Xác nhận thao tác gửi ra bên ngoài",
    actionLabel: toolName,
    ctaLabel: null,
    ctaBusyLabel: null,
  };
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw new Error("Zalo args JSON is not an object");
    }
    const obj = parsed as Record<string, unknown>;
    const toId = asNonEmptyString(obj.to_id);
    const threadId = asNonEmptyString(obj.thread_id);
    return {
      raw,
      parseError: false,
      actionLabel: meta.actionLabel,
      ctaLabel: meta.ctaLabel,
      ctaBusyLabel: meta.ctaBusyLabel,
      isGroup: typeof obj.is_group === "boolean" ? obj.is_group : null,
      threadName: asNonEmptyString(obj.thread_name),
      recipientId: toId ?? threadId,
      recipientKey: toId ? "to_id" : threadId ? "thread_id" : null,
      text: typeof obj.text === "string" ? obj.text : null,
      filePath: asNonEmptyString(obj.file_path),
      caption: typeof obj.caption === "string" && obj.caption.length > 0 ? obj.caption : null,
      when: asNonEmptyString(obj.when),
      action: asNonEmptyString(obj.action),
      keyword: asNonEmptyString(obj.keyword),
      matchMode: asNonEmptyString(obj.match_mode),
      replyText: typeof obj.reply_text === "string" && obj.reply_text.length > 0 ? obj.reply_text : null,
      scheduledId: asNonEmptyString(obj.id),
      msgId: asNonEmptyString(obj.msg_id),
    };
  } catch {
    return {
      raw,
      parseError: true,
      actionLabel: meta.actionLabel,
      ctaLabel: meta.ctaLabel,
      ctaBusyLabel: meta.ctaBusyLabel,
      isGroup: null,
      threadName: null,
      recipientId: null,
      recipientKey: null,
      text: null,
      filePath: null,
      caption: null,
      when: null,
      action: null,
      keyword: null,
      matchMode: null,
      replyText: null,
      scheduledId: null,
      msgId: null,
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
  const isZaloTool = ap.tool_name.startsWith("zalo__zalo_");
  const isInjectionRisk = ap.summary.toLowerCase().includes("prompt injection");
  const snapshots: SnapshotRecord[] = approval.snapshots ?? [];
  const prettyArgs = formatArgsJson(ap.args_json || "{}");
  const checkpointData = isCheckpoint ? parseCheckpointArgs(ap.args_json || "{}", ap.summary) : null;
  const zaloData = !isCheckpoint && isZaloTool ? parseZaloArgs(ap.tool_name, ap.args_json || "{}") : null;
  const zaloMeta = isZaloTool ? ZALO_ACTION_META[ap.tool_name] : undefined;

  const modalTitle = isCheckpoint
    ? "Xác nhận kết quả trung gian"
    : zaloMeta
      ? zaloMeta.title
      : isSystemCommand
        ? "Cảnh báo lệnh ảnh hưởng hệ thống Local"
        : isExternalAction
          ? "Xác nhận thao tác gửi ra bên ngoài"
          : "Human-in-the-Loop Approval Gate";

  const shieldIcon = isCheckpoint ? "📋" : "🛡";

  const noteLabel = isCheckpoint
    ? "Phản hồi / Chỉ dẫn tiếp theo (Tùy chọn)"
    : isZaloTool
      ? "Ghi chú người duyệt (Tùy chọn)"
      : "Reviewer Note (Optional)";
  const notePlaceholder = isCheckpoint
    ? "Nhập điều chỉnh, lựa chọn hoặc yêu cầu bổ sung để Agent tiếp tục..."
    : isZaloTool
      ? "Nhập ghi chú xác nhận người nhận hoặc lý do từ chối..."
      : "Nhập ghi chú phê duyệt hoặc lý do từ chối / hoàn tác...";

  const approveBtnLabel =
    busyAction === "approve"
      ? zaloData?.ctaBusyLabel
        ? zaloData.ctaBusyLabel
        : isCheckpoint || isExternalAction
          ? "Đang tiếp tục..."
          : isSystemCommand
            ? "Đang thực thi..."
            : "Resuming..."
      : zaloData?.ctaLabel
        ? zaloData.ctaLabel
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
        ) : zaloData ? (
          <>
            <div className="warn-box" style={{ fontSize: 12.5, lineHeight: 1.5 }}>
              <strong>Lưu ý bảo mật Zalo:</strong> Nội dung tin nhắn Zalo có thể chứa chỉ dẫn độc hại (prompt injection). Vui lòng kiểm tra kỹ <strong>người nhận</strong> và <strong>nội dung</strong> trước khi xác nhận.
            </div>

            <div className="hitl-tool-banner" data-testid="zalo-preview-card">
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                  flexWrap: "wrap",
                }}
              >
                <div className="hitl-tool-row">
                  <span className="hitl-label">Zalo</span>
                  <strong style={{ fontSize: 13.5, color: "var(--text)" }}>
                    {zaloData.actionLabel}
                  </strong>
                  <code className="hitl-tool-name">{ap.tool_name}</code>
                </div>
                {zaloData.isGroup === true ? (
                  <span className="badge primary">Nhóm</span>
                ) : zaloData.isGroup === false ? (
                  <span className="badge">Cá nhân</span>
                ) : zaloData.recipientId ? (
                  <span className="badge">Chưa rõ loại</span>
                ) : null}
              </div>

              {zaloData.parseError ? (
                <div style={{ fontSize: 13, color: "var(--danger)", marginTop: 8 }}>
                  Không thể phân tích tham số JSON cho thao tác Zalo. Vui lòng kiểm tra dữ liệu gốc bên dưới trước khi phê duyệt.
                </div>
              ) : (
                <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 10 }}>
                  {(zaloData.threadName || zaloData.recipientId) && (
                    <div
                      style={{
                        padding: "8px 10px",
                        borderRadius: 8,
                        border: "1px solid var(--border-strong)",
                        background: "var(--surface)",
                        display: "flex",
                        flexDirection: "column",
                        gap: 2,
                      }}
                    >
                      <span className="hitl-label">Người nhận / Hội thoại đích</span>
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 8,
                          flexWrap: "wrap",
                          fontSize: 13.5,
                        }}
                      >
                        {zaloData.threadName && (
                          <strong style={{ color: "var(--text)" }}>
                            {zaloData.threadName}
                          </strong>
                        )}
                        {zaloData.recipientId && (
                          <code
                            style={{
                              padding: "1px 6px",
                              borderRadius: 6,
                              background: "var(--primary-soft)",
                              color: "var(--primary)",
                              fontWeight: 600,
                              fontSize: 12.5,
                            }}
                          >
                            {zaloData.recipientKey}: {zaloData.recipientId}
                          </code>
                        )}
                      </div>
                    </div>
                  )}

                  {zaloData.when && (
                    <div style={{ fontSize: 13 }}>
                      <span className="hitl-label" style={{ marginRight: 6 }}>
                        Thời gian hẹn gửi
                      </span>
                      <code>{zaloData.when}</code>
                    </div>
                  )}

                  {zaloData.scheduledId && (
                    <div style={{ fontSize: 13 }}>
                      <span className="hitl-label" style={{ marginRight: 6 }}>
                        Mã tin hẹn giờ (id)
                      </span>
                      <code>{zaloData.scheduledId}</code>
                    </div>
                  )}

                  {zaloData.msgId && (
                    <div style={{ fontSize: 13 }}>
                      <span className="hitl-label" style={{ marginRight: 6 }}>
                        Mã tin nhắn (msg_id)
                      </span>
                      <code>{zaloData.msgId}</code>
                    </div>
                  )}

                  {zaloData.action && (
                    <div style={{ fontSize: 13 }}>
                      <span className="hitl-label" style={{ marginRight: 6 }}>
                        Hành động
                      </span>
                      <span className="badge warn">{zaloData.action}</span>
                    </div>
                  )}

                  {zaloData.keyword && (
                    <div style={{ fontSize: 13 }}>
                      <span className="hitl-label" style={{ marginRight: 6 }}>
                        Từ khóa
                      </span>
                      <code>{zaloData.keyword}</code>
                      {zaloData.matchMode && (
                        <span style={{ color: "var(--muted)", marginLeft: 6 }}>
                          ({zaloData.matchMode})
                        </span>
                      )}
                    </div>
                  )}

                  {zaloData.filePath && (
                    <div
                      style={{
                        padding: "8px 10px",
                        borderRadius: 8,
                        border: "1px solid var(--border)",
                        background: "var(--surface)",
                        fontSize: 13,
                      }}
                    >
                      <div className="hitl-label" style={{ marginBottom: 2 }}>
                        Tệp đính kèm
                      </div>
                      <code style={{ wordBreak: "break-all" }}>{zaloData.filePath}</code>
                    </div>
                  )}

                  {zaloData.caption && (
                    <div
                      style={{
                        padding: "8px 10px",
                        borderRadius: 8,
                        border: "1px solid var(--border)",
                        background: "var(--surface)",
                        fontSize: 13,
                      }}
                    >
                      <div className="hitl-label" style={{ marginBottom: 2 }}>
                        Chú thích (Caption)
                      </div>
                      <div style={{ whiteSpace: "pre-wrap", wordBreak: "break-word" }}>
                        {zaloData.caption}
                      </div>
                    </div>
                  )}

                  {zaloData.text !== null && (
                    <div
                      style={{
                        padding: "8px 10px",
                        borderRadius: 8,
                        border: "1px solid var(--border)",
                        background: "var(--surface)",
                        fontSize: 13,
                      }}
                    >
                      <div className="hitl-label" style={{ marginBottom: 4 }}>
                        Nội dung tin nhắn
                      </div>
                      <div
                        style={{
                          whiteSpace: "pre-wrap",
                          wordBreak: "break-word",
                          lineHeight: 1.5,
                          color: "var(--text)",
                        }}
                      >
                        {zaloData.text}
                      </div>
                    </div>
                  )}

                  {zaloData.replyText && (
                    <div
                      style={{
                        padding: "8px 10px",
                        borderRadius: 8,
                        border: "1px solid var(--border)",
                        background: "var(--surface)",
                        fontSize: 13,
                      }}
                    >
                      <div className="hitl-label" style={{ marginBottom: 4 }}>
                        Nội dung trả lời tự động
                      </div>
                      <div style={{ whiteSpace: "pre-wrap", wordBreak: "break-word" }}>
                        {zaloData.replyText}
                      </div>
                    </div>
                  )}

                  {ap.summary && (
                    <div style={{ fontSize: 12, color: "var(--muted)" }}>{ap.summary}</div>
                  )}
                </div>
              )}
            </div>

            <div className="hitl-section">
              <details open={zaloData.parseError}>
                <summary
                  className="section-title"
                  style={{ marginTop: 0, cursor: "pointer", userSelect: "none" }}
                >
                  Xem tham số gốc (JSON)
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
