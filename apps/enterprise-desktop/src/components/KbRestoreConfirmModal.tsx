import { useEffect, useState } from "react";

export interface KbRestoreConfirmModalProps {
  open: boolean;
  bundlePath: string | null;
  busy: boolean;
  error: string | null;
  onConfirm: () => void;
  onCancel: () => void;
}

export default function KbRestoreConfirmModal({
  open,
  bundlePath,
  busy,
  error,
  onConfirm,
  onCancel,
}: KbRestoreConfirmModalProps) {
  const [acknowledged, setAcknowledged] = useState(false);

  useEffect(() => {
    if (open) {
      setAcknowledged(false);
    }
  }, [open, bundlePath]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy) {
        onCancel();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, busy, onCancel]);

  if (!open || !bundlePath) return null;

  const fileName = bundlePath.split(/[\\/]/).pop() ?? bundlePath;

  return (
    <div
      className="hitl-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="kb-restore-modal-title"
      onClick={() => {
        if (!busy) onCancel();
      }}
    >
      <div className="hitl-modal kb-restore-modal" onClick={(e) => e.stopPropagation()}>
        <div className="hitl-modal-header">
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <span className="hitl-shield-icon" aria-hidden="true">
              🛡
            </span>
            <div>
              <h2 id="kb-restore-modal-title" style={{ margin: 0, fontSize: 16 }}>
                Xác nhận Khôi phục Knowledge DB (.eaa-kb)
              </h2>
              <div style={{ fontSize: 12, color: "var(--muted)" }}>
                Human-in-the-Loop Restore Confirmation
              </div>
            </div>
          </div>
          <span className="badge danger">OVERWRITE WARNING</span>
        </div>

        <div className="hitl-tool-banner kb-restore-warning-banner">
          <div style={{ fontSize: 13, fontWeight: 600, color: "var(--danger)" }}>
            ⚠ Khôi phục sẽ ghi đè toàn bộ cơ sở dữ liệu tri thức hiện tại (eaa_knowledge.db)
          </div>
          <div style={{ fontSize: 12.5, color: "var(--text-secondary)", marginTop: 6, lineHeight: 1.5 }}>
            Mọi workspace, tài liệu đã lập chỉ mục và vector tìm kiếm hiện tại sẽ được thay thế bằng
            nội dung trong gói <code>.eaa-kb</code> đã chọn.
          </div>
        </div>

        <div className="hitl-section">
          <div className="section-title" style={{ marginTop: 0 }}>
            Tệp gói tri thức (.eaa-kb) được chọn
          </div>
          <div className="kb-restore-path-box" title={bundlePath}>
            <span className="badge primary" style={{ flexShrink: 0 }}>
              .EAA-KB
            </span>
            <div style={{ minWidth: 0, flex: 1 }}>
              <div style={{ fontWeight: 600, fontSize: 13 }}>{fileName}</div>
              <code className="kb-restore-full-path">{bundlePath}</code>
            </div>
          </div>
        </div>

        <div className="kb-restore-safety-box">
          <div style={{ fontSize: 12.5, fontWeight: 600, color: "var(--ok)" }}>
            ✓ Bản sao lưu tự động trước khi khôi phục (Pre-Restore Snapshot)
          </div>
          <div style={{ fontSize: 12, color: "var(--text-secondary)", marginTop: 4, lineHeight: 1.45 }}>
            Hệ thống sẽ tự động tạo một bản snapshot dự phòng của <code>eaa_knowledge.db</code> hiện
            tại trước khi tiến hành ghi đè, giúp bạn có thể phục hồi nếu cần.
          </div>
        </div>

        <label className="kb-restore-confirm-check">
          <input
            type="checkbox"
            checked={acknowledged}
            disabled={busy}
            onChange={(e) => setAcknowledged(e.target.checked)}
          />
          <span>
            Tôi hiểu rằng thao tác này sẽ ghi đè cơ sở dữ liệu tri thức hiện tại và xác nhận thực
            hiện khôi phục từ tệp trên.
          </span>
        </label>

        {error && <div className="alert-box">{error}</div>}

        <div className="hitl-modal-footer">
          <button type="button" disabled={busy} onClick={onCancel}>
            Hủy bỏ
          </button>
          <button
            type="button"
            className="danger"
            disabled={!acknowledged || busy}
            onClick={onConfirm}
          >
            {busy ? "Đang khôi phục..." : "Xác nhận Khôi phục DB"}
          </button>
        </div>
      </div>
    </div>
  );
}
