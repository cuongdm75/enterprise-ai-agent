import { FormEvent, useEffect, useMemo, useState } from "react";
import { api, KbDocumentDto, KbWorkspaceProgressDto } from "../api";

export type ManualSourceKind = "manual_note" | "markdown" | "qa";

export interface KbManualNoteModalProps {
  open: boolean;
  workspaces: KbWorkspaceProgressDto[];
  defaultWorkspaceId: string | null;
  onClose: () => void;
  onCreated: (doc: KbDocumentDto) => void | Promise<void>;
}

const SOURCE_KIND_OPTIONS: { value: ManualSourceKind; label: string; hint: string }[] = [
  {
    value: "manual_note",
    label: "Ghi chú thủ công (NOTE)",
    hint: "Quy trình nội bộ, quyết định cuộc họp, kinh nghiệm vận hành.",
  },
  {
    value: "markdown",
    label: "Tài liệu Markdown (MD)",
    hint: "Hỗ trợ cấu trúc đề mục (#, ##), danh sách và bảng Markdown.",
  },
  {
    value: "qa",
    label: "Cặp Hỏi & Đáp (Q&A)",
    hint: "FAQ doanh nghiệp, hướng dẫn xử lý tình huống cụ thể.",
  },
];

export default function KbManualNoteModal({
  open,
  workspaces,
  defaultWorkspaceId,
  onClose,
  onCreated,
}: KbManualNoteModalProps) {
  const [title, setTitle] = useState("");
  const [workspaceId, setWorkspaceId] = useState("default");
  const [tag, setTag] = useState("");
  const [sourceKind, setSourceKind] = useState<ManualSourceKind>("manual_note");
  const [content, setContent] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const hasDefaultWorkspaceOption = useMemo(
    () => workspaces.some((ws) => ws.id === "default"),
    [workspaces],
  );

  useEffect(() => {
    if (!open) return;
    setTitle("");
    setTag("");
    setSourceKind("manual_note");
    setContent("");
    setError(null);
    const initialWs =
      defaultWorkspaceId && workspaces.some((w) => w.id === defaultWorkspaceId)
        ? defaultWorkspaceId
        : defaultWorkspaceId || workspaces[0]?.id || "default";
    setWorkspaceId(initialWs);
  }, [open, defaultWorkspaceId, workspaces]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !saving) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, saving, onClose]);

  if (!open) return null;

  const estTokens = Math.max(0, Math.round(content.trim().length / 4));
  const selectedKindMeta = SOURCE_KIND_OPTIONS.find((o) => o.value === sourceKind);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (saving) return;

    const cleanTitle = title.trim();
    const cleanContent = content.trim();
    const cleanWs = workspaceId.trim() || "default";

    if (!cleanTitle) {
      setError("Vui lòng nhập tiêu đề cho tri thức.");
      return;
    }
    if (!cleanContent) {
      setError("Vui lòng nhập nội dung tri thức.");
      return;
    }

    setSaving(true);
    setError(null);
    try {
      const doc = await api.kbAddManualNote({
        workspaceId: cleanWs,
        title: cleanTitle,
        content: cleanContent,
        tag: tag.trim() || null,
        sourceKind,
      });
      await onCreated(doc);
      onClose();
    } catch (err) {
      setError(`Không thể lưu tri thức thủ công: ${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="hitl-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="kb-manual-modal-title"
      onClick={() => {
        if (!saving) onClose();
      }}
    >
      <form
        className="hitl-modal kb-manual-modal"
        onSubmit={(e) => void handleSubmit(e)}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="hitl-modal-header">
          <div>
            <h2 id="kb-manual-modal-title" style={{ margin: 0, fontSize: 16 }}>
              + Thêm tri thức thủ công
            </h2>
            <div style={{ fontSize: 12, color: "var(--muted)" }}>
              Nội dung sẽ được tự động tách chunk, tạo embedding vector và lập chỉ mục FTS5 ngay lập tức.
            </div>
          </div>
          <button
            type="button"
            className="citation-close-btn"
            disabled={saving}
            onClick={onClose}
            aria-label="Đóng hộp thoại"
          >
            ×
          </button>
        </div>

        <div className="kb-form-grid">
          <label className="kb-field kb-field-full">
            <span>
              Tiêu đề <strong className="kb-required">*</strong>
            </span>
            <input
              type="text"
              placeholder="Ví dụ: Quy trình duyệt hoàn phí công tác nội địa..."
              value={title}
              disabled={saving}
              onChange={(e) => setTitle(e.target.value)}
              autoFocus
            />
          </label>

          <label className="kb-field">
            <span>Workspace</span>
            <select
              value={workspaceId}
              disabled={saving}
              onChange={(e) => setWorkspaceId(e.target.value)}
            >
              {!hasDefaultWorkspaceOption && (
                <option value="default">default (Mặc định)</option>
              )}
              {workspaces.map((ws) => (
                <option key={ws.id} value={ws.id}>
                  {ws.name}
                </option>
              ))}
            </select>
          </label>

          <label className="kb-field">
            <span>Phân loại (Tag)</span>
            <input
              type="text"
              placeholder="Ví dụ: hr, policy, sop, faq..."
              value={tag}
              disabled={saving}
              onChange={(e) => setTag(e.target.value)}
            />
          </label>

          <label className="kb-field kb-field-full">
            <span>Loại nội dung</span>
            <select
              value={sourceKind}
              disabled={saving}
              onChange={(e) => setSourceKind(e.target.value as ManualSourceKind)}
            >
              {SOURCE_KIND_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
            {selectedKindMeta && (
              <span className="kb-field-hint">{selectedKindMeta.hint}</span>
            )}
          </label>

          <label className="kb-field kb-field-full">
            <span style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
              <span>
                Nội dung <strong className="kb-required">*</strong>
              </span>
              <span className="kb-field-counter">
                {content.length.toLocaleString()} ký tự • ~{estTokens.toLocaleString()} tokens
              </span>
            </span>
            <textarea
              className="kb-textarea-lg"
              rows={10}
              placeholder={
                sourceKind === "qa"
                  ? "Câu hỏi: ...\nTrả lời: ..."
                  : sourceKind === "markdown"
                    ? "# Tiêu đề mục\n\nNội dung chi tiết..."
                    : "Nhập nội dung tri thức cần lưu vào Knowledge Base..."
              }
              value={content}
              disabled={saving}
              onChange={(e) => setContent(e.target.value)}
            />
          </label>
        </div>

        {error && <div className="alert-box">{error}</div>}

        <div className="hitl-modal-footer">
          <button type="button" disabled={saving} onClick={onClose}>
            Hủy bỏ
          </button>
          <button type="submit" className="primary" disabled={saving}>
            {saving ? "Đang lưu & lập chỉ mục..." : "Lưu tri thức"}
          </button>
        </div>
      </form>
    </div>
  );
}
