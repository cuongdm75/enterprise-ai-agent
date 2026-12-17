import { useEffect, useState } from "react";
import { SkillImprovementProposal } from "../api";

export interface SkillImproverChatCardProps {
  proposal: SkillImprovementProposal;
  busy?: boolean;
  onApprove: (proposalId: string) => Promise<void>;
  onReject: (proposalId: string) => Promise<void>;
  onSaveEdit: (
    proposalId: string,
    proposedContent: string,
    title?: string,
    andApprove?: boolean,
  ) => Promise<void>;
}

export default function SkillImproverChatCard({
  proposal,
  busy = false,
  onApprove,
  onReject,
  onSaveEdit,
}: SkillImproverChatCardProps) {
  const [viewing, setViewing] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draftTitle, setDraftTitle] = useState(proposal.title);
  const [draftContent, setDraftContent] = useState(proposal.proposedContent);
  const [localError, setLocalError] = useState<string | null>(null);

  useEffect(() => {
    if (!editing) {
      setDraftTitle(proposal.title);
      setDraftContent(proposal.proposedContent);
    }
  }, [proposal.title, proposal.proposedContent, editing]);

  const isPending = proposal.status === "pending";
  const isApplied = proposal.status === "applied";
  const isDismissed = proposal.status === "dismissed";

  const statusBadgeClass = isApplied ? "ok" : isPending ? "warn" : "";
  const statusLabel = isApplied
    ? "Đã đồng ý & áp dụng"
    : isDismissed
      ? "Đã từ chối"
      : "Chờ phản hồi";

  const handleToggleView = () => {
    setLocalError(null);
    if (editing) setEditing(false);
    setViewing((v) => !v);
  };

  const handleToggleEdit = () => {
    setLocalError(null);
    if (viewing) setViewing(false);
    if (!editing) {
      setDraftTitle(proposal.title);
      setDraftContent(proposal.proposedContent);
    }
    setEditing((v) => !v);
  };

  const handleSave = async (andApprove: boolean) => {
    const trimmed = draftContent.trim();
    if (!trimmed) {
      setLocalError("Nội dung Skill không được để trống.");
      return;
    }
    setLocalError(null);
    try {
      await onSaveEdit(proposal.id, draftContent, draftTitle.trim() || undefined, andApprove);
      setEditing(false);
      if (!andApprove) {
        setViewing(true);
      }
    } catch (e) {
      setLocalError(String(e));
    }
  };

  return (
    <div
      className={`skill-improver-chat-card ${
        isApplied ? "is-applied" : isDismissed ? "is-dismissed" : ""
      }`}
    >
      <div className="skill-improver-card-head">
        <div className="skill-improver-card-title-group">
          <span className="skill-improver-badge-icon">✨ Đề xuất cải tiến Skill</span>
          <span className="badge" style={{ background: "#ede9fe", color: "#5b21b6" }}>
            ✦ {proposal.skillName}
          </span>
          <span className="badge primary">
            {proposal.isNewSkill ? "Skill mới" : "Cập nhật Skill"}
          </span>
        </div>
        <span className={`badge ${statusBadgeClass}`}>{statusLabel}</span>
      </div>

      <div className="skill-improver-card-title">{proposal.title}</div>

      {proposal.rationale && (
        <div className="skill-improver-card-meta">
          <strong>Lý do:</strong> {proposal.rationale}
        </div>
      )}

      {proposal.diffSummary && (
        <div className="skill-improver-card-diff">
          <strong>Thay đổi đề xuất:</strong> {proposal.diffSummary}
        </div>
      )}

      {localError && <div className="alert-box" style={{ marginTop: 6 }}>{localError}</div>}

      {/* View Mode: Full Markdown Preview */}
      {viewing && !editing && (
        <div className="skill-improver-preview">
          <div className="skill-improver-preview-head">
            <span>Nội dung đề xuất ({proposal.skillName}/SKILL.md)</span>
            <button
              type="button"
              style={{ padding: "2px 8px", fontSize: 11 }}
              onClick={() => setViewing(false)}
            >
              Đóng xem trước
            </button>
          </div>
          <pre className="skill-improver-preview-pre">{proposal.proposedContent}</pre>
        </div>
      )}

      {/* Edit Mode: Inline Markdown Editor */}
      {editing && (
        <div className="skill-improver-editor">
          <label className="skill-improver-editor-label">
            Tiêu đề đề xuất
            <input
              type="text"
              value={draftTitle}
              disabled={busy}
              onChange={(e) => setDraftTitle(e.target.value)}
            />
          </label>
          <label className="skill-improver-editor-label">
            Nội dung Skill Markdown (<code>SKILL.md</code>)
            <textarea
              rows={10}
              value={draftContent}
              disabled={busy}
              onChange={(e) => setDraftContent(e.target.value)}
              spellCheck={false}
            />
          </label>
          <div className="skill-improver-editor-actions">
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() => void handleSave(true)}
            >
              {busy ? "Đang lưu & áp dụng..." : "Lưu & Đồng ý"}
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleSave(false)}
            >
              {busy ? "Đang lưu..." : "Lưu chỉnh sửa"}
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setEditing(false);
                setLocalError(null);
              }}
            >
              Hủy
            </button>
          </div>
        </div>
      )}

      {/* Action Buttons: Xem, Chỉnh sửa, Từ chối, Đồng ý */}
      <div className="skill-improver-actions">
        <button
          type="button"
          className={viewing ? "active" : ""}
          disabled={busy}
          onClick={handleToggleView}
        >
          {viewing ? "Ẩn nội dung" : "Xem"}
        </button>

        {isPending && (
          <>
            <button
              type="button"
              className={editing ? "active" : ""}
              disabled={busy}
              onClick={handleToggleEdit}
            >
              Chỉnh sửa
            </button>
            <button
              type="button"
              className="danger"
              disabled={busy}
              onClick={() => void onReject(proposal.id)}
            >
              Từ chối
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() => void onApprove(proposal.id)}
            >
              {busy ? "Đang áp dụng..." : "Đồng ý"}
            </button>
          </>
        )}
      </div>
    </div>
  );
}
