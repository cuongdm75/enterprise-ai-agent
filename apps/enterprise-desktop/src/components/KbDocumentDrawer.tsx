import { useCallback, useEffect, useMemo, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, KbChunkDto, KbDocumentDto, KbWorkspaceProgressDto } from "../api";
import { confirmAction } from "../utils/dialog";

export interface KbDocumentDrawerProps {
  doc: KbDocumentDto | null;
  workspaces: KbWorkspaceProgressDto[];
  onClose: () => void;
  onDocUpdated: (doc: KbDocumentDto) => void | Promise<void>;
  onDocDeleted: (docId: string) => void | Promise<void>;
  onChanged: () => void | Promise<void>;
}

const EDITABLE_SOURCE_TYPES = new Set(["manual_note", "markdown", "qa"]);

export function formatDocFormatBadge(doc: KbDocumentDto): { label: string; tone: string } {
  const st = (doc.sourceType || "").toLowerCase();
  const ext = (doc.ext || "").toLowerCase().replace(/^\./, "");
  if (st === "web_research" || doc.sourceUrl) return { label: "WEB", tone: "kb-fmt-web" };
  if (st === "manual_note") return { label: "NOTE", tone: "kb-fmt-note" };
  if (st === "qa") return { label: "QA", tone: "kb-fmt-qa" };
  if (st === "markdown" || ext === "md" || ext === "markdown") return { label: "MD", tone: "kb-fmt-md" };
  if (ext === "pdf") return { label: "PDF", tone: "kb-fmt-pdf" };
  if (ext === "docx" || ext === "doc") return { label: "DOCX", tone: "kb-fmt-docx" };
  if (ext === "pptx" || ext === "ppt") return { label: "PPTX", tone: "kb-fmt-pptx" };
  if (ext === "xlsx" || ext === "xls" || ext === "csv") return { label: "XLSX", tone: "kb-fmt-xlsx" };
  return { label: ext ? ext.toUpperCase() : "FILE", tone: "kb-fmt-generic" };
}

export function formatDocStatusBadge(status: string): { label: string; badgeClass: string } {
  switch (status) {
    case "indexed":
      return { label: "indexed", badgeClass: "badge ok" };
    case "indexing":
      return { label: "indexing", badgeClass: "badge primary" };
    case "pending_cli":
      return { label: "pending_cli", badgeClass: "badge warn" };
    case "failed":
      return { label: "failed", badgeClass: "badge danger" };
    case "stale":
      return { label: "stale", badgeClass: "badge" };
    default:
      return { label: status || "unknown", badgeClass: "badge" };
  }
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

const VN_LEGAL_ANCHOR_RE = /^(Chương|Mục|Điều|Khoản)\s+/i;

function reconstructEditableContent(
  chunks: KbChunkDto[],
  docTitle: string,
  sourceType: string,
): string {
  if (chunks.length === 0) return "";
  const ordered = [...chunks].sort((a, b) => a.chunkIndex - b.chunkIndex);
  if (sourceType.toLowerCase() === "qa") {
    return ordered.map((c) => c.content).join("\n\n");
  }

  const normalizedTitle = docTitle.trim();
  const blocks: string[] = [];
  let prevPath: string[] = [];

  for (const chunk of ordered) {
    const rawPath = (chunk.structuralPath || "").trim();
    let body = chunk.content || "";
    if (rawPath) {
      const prefix = `[${rawPath}]\n`;
      if (body.startsWith(prefix)) {
        body = body.slice(prefix.length);
      }
    }
    body = body.trim();

    const pathParts = rawPath
      ? rawPath
          .split(" > ")
          .map((p) => p.trim())
          .filter((p) => p.length > 0)
      : [];

    const meaningfulPath =
      pathParts.length === 1 &&
      (pathParts[0].toLowerCase() === "overview" || pathParts[0] === normalizedTitle)
        ? []
        : pathParts;

    let diffIdx = 0;
    while (
      diffIdx < meaningfulPath.length &&
      diffIdx < prevPath.length &&
      meaningfulPath[diffIdx] === prevPath[diffIdx]
    ) {
      diffIdx += 1;
    }

    for (let i = diffIdx; i < meaningfulPath.length; i += 1) {
      const part = meaningfulPath[i];
      if (part.toLowerCase() === "overview") continue;
      const isAlreadyAtBodyStart =
        body.startsWith(part) &&
        (part.startsWith("#") || VN_LEGAL_ANCHOR_RE.test(part));
      if (isAlreadyAtBodyStart) continue;
      if (part.startsWith("#") || VN_LEGAL_ANCHOR_RE.test(part)) {
        blocks.push(part);
      } else {
        const level = Math.min(i + 1, 6);
        blocks.push(`${"#".repeat(level)} ${part}`);
      }
    }

    if (body.length > 0) {
      blocks.push(body);
    }
    prevPath = meaningfulPath;
  }

  return blocks.join("\n\n");
}

export default function KbDocumentDrawer({
  doc,
  workspaces,
  onClose,
  onDocUpdated,
  onDocDeleted,
  onChanged,
}: KbDocumentDrawerProps) {
  const [chunks, setChunks] = useState<KbChunkDto[]>([]);
  const [loadingChunks, setLoadingChunks] = useState(false);

  // Metadata form state
  const [title, setTitle] = useState("");
  const [tag, setTag] = useState("");
  const [workspaceId, setWorkspaceId] = useState("");
  const [savingMeta, setSavingMeta] = useState(false);

  // Full content editor for editable manual documents
  const [fullContent, setFullContent] = useState("");
  const [contentDirty, setContentDirty] = useState(false);
  const [savingContent, setSavingContent] = useState(false);

  // Document-level actions
  const [reindexing, setReindexing] = useState(false);
  const [deletingDoc, setDeletingDoc] = useState(false);

  // Chunk inline editing
  const [editingChunkId, setEditingChunkId] = useState<number | null>(null);
  const [chunkHeadingDraft, setChunkHeadingDraft] = useState("");
  const [chunkContentDraft, setChunkContentDraft] = useState("");
  const [savingChunkId, setSavingChunkId] = useState<number | null>(null);
  const [deletingChunkId, setDeletingChunkId] = useState<number | null>(null);

  // Feedback
  const [banner, setBanner] = useState<{ kind: "ok" | "error"; text: string } | null>(null);

  const isManualEditable = useMemo(
    () => Boolean(doc && EDITABLE_SOURCE_TYPES.has((doc.sourceType || "").toLowerCase())),
    [doc],
  );

  const anyBusy =
    savingMeta ||
    savingContent ||
    reindexing ||
    deletingDoc ||
    savingChunkId !== null ||
    deletingChunkId !== null;

  const loadChunks = useCallback(
    async (
      docId: string,
      syncContentDraft: boolean,
      docTitle = "",
      docSourceType = "",
    ) => {
      setLoadingChunks(true);
      try {
        const list = await api.kbGetDocumentChunks(docId);
        setChunks(list);
        if (syncContentDraft) {
          setFullContent(reconstructEditableContent(list, docTitle, docSourceType));
          setContentDirty(false);
        }
      } catch (err) {
        setBanner({ kind: "error", text: `Không thể tải danh sách chunks: ${String(err)}` });
      } finally {
        setLoadingChunks(false);
      }
    },
    [],
  );

  useEffect(() => {
    if (!doc) {
      setChunks([]);
      setEditingChunkId(null);
      setBanner(null);
      return;
    }
    setTitle(doc.fileName || "");
    setTag(doc.tag || "");
    setWorkspaceId(doc.workspaceId || "default");
    setEditingChunkId(null);
    setBanner(null);
    setContentDirty(false);
    void loadChunks(doc.id, true, doc.fileName || "", doc.sourceType || "");
  }, [doc?.id, loadChunks]);

  // Keep metadata fields synced if doc updates externally
  useEffect(() => {
    if (!doc) return;
    setTitle(doc.fileName || "");
    setTag(doc.tag || "");
    setWorkspaceId(doc.workspaceId || "default");
  }, [doc?.fileName, doc?.tag, doc?.workspaceId]);

  useEffect(() => {
    if (!doc) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !anyBusy) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [doc, anyBusy, onClose]);

  if (!doc) return null;

  const fmt = formatDocFormatBadge(doc);
  const st = formatDocStatusBadge(doc.indexStatus);
  const workspaceOptions = workspaces.some((w) => w.id === doc.workspaceId)
    ? workspaces
    : [
        {
          id: doc.workspaceId,
          name: doc.workspaceId,
        } as KbWorkspaceProgressDto,
        ...workspaces,
      ];

  const handleSaveMetadata = async () => {
    if (savingMeta) return;
    const cleanTitle = title.trim();
    if (!cleanTitle) {
      setBanner({ kind: "error", text: "Tiêu đề tài liệu không được để trống." });
      return;
    }
    setSavingMeta(true);
    setBanner(null);
    try {
      const updated = await api.kbUpdateDocumentMetadata({
        docId: doc.id,
        title: cleanTitle,
        tag: tag.trim(),
        workspaceId: workspaceId || doc.workspaceId,
      });
      await onDocUpdated(updated);
      await onChanged();
      setBanner({ kind: "ok", text: "Đã cập nhật metadata tài liệu." });
    } catch (err) {
      setBanner({ kind: "error", text: `Cập nhật metadata thất bại: ${String(err)}` });
    } finally {
      setSavingMeta(false);
    }
  };

  const handleSaveContent = async () => {
    if (savingContent) return;
    const cleanContent = fullContent.trim();
    if (!cleanContent) {
      setBanner({ kind: "error", text: "Nội dung tài liệu không được để trống." });
      return;
    }
    setSavingContent(true);
    setBanner(null);
    try {
      const updated = await api.kbUpdateDocumentContent({
        docId: doc.id,
        content: cleanContent,
        title: title.trim() || doc.fileName,
        tag: tag.trim(),
      });
      setContentDirty(false);
      await onDocUpdated(updated);
      await loadChunks(doc.id, true, updated.fileName || "", updated.sourceType || "");
      await onChanged();
      setBanner({
        kind: "ok",
        text: `Đã lưu nội dung và tái lập chỉ mục (${updated.chunkCount} chunks).`,
      });
    } catch (err) {
      setBanner({ kind: "error", text: `Cập nhật nội dung thất bại: ${String(err)}` });
    } finally {
      setSavingContent(false);
    }
  };

  const handleReindex = async () => {
    if (reindexing) return;
    setReindexing(true);
    setBanner(null);
    try {
      const res = await api.kbReindexDocument(doc.id);
      await loadChunks(
        doc.id,
        isManualEditable && !contentDirty,
        doc.fileName || "",
        doc.sourceType || "",
      );
      await onChanged();
      setBanner({
        kind: "ok",
        text: `Re-index hoàn tất (${res.status}): ${res.totalChunks} chunks (nhúng mới ${res.embeddedChunks}, tái sử dụng ${res.reusedChunks}).`,
      });
    } catch (err) {
      setBanner({ kind: "error", text: `Re-index thất bại: ${String(err)}` });
    } finally {
      setReindexing(false);
    }
  };

  const handleDeleteDoc = async () => {
    if (deletingDoc) return;
    const ok = await confirmAction(
      `Xóa tài liệu "${doc.fileName}" và toàn bộ ${doc.chunkCount} chunks khỏi Knowledge Base? (Tệp gốc trên ổ đĩa không bị xóa.)`,
    );
    if (!ok) return;
    setDeletingDoc(true);
    setBanner(null);
    try {
      await api.kbDeleteDocument(doc.id);
      await onDocDeleted(doc.id);
      onClose();
    } catch (err) {
      setBanner({ kind: "error", text: `Xóa tài liệu thất bại: ${String(err)}` });
    } finally {
      setDeletingDoc(false);
    }
  };

  const startEditChunk = (chunk: KbChunkDto) => {
    setEditingChunkId(chunk.id);
    setChunkHeadingDraft(chunk.heading || "");
    setChunkContentDraft(chunk.content || "");
    setBanner(null);
  };

  const cancelEditChunk = () => {
    setEditingChunkId(null);
    setChunkHeadingDraft("");
    setChunkContentDraft("");
  };

  const handleSaveChunk = async (chunk: KbChunkDto) => {
    if (savingChunkId !== null) return;
    const cleanContent = chunkContentDraft.trim();
    if (!cleanContent) {
      setBanner({ kind: "error", text: "Nội dung chunk không được để trống." });
      return;
    }
    setSavingChunkId(chunk.id);
    setBanner(null);
    try {
      const updated = await api.kbUpdateChunk({
        chunkId: chunk.id,
        heading: chunkHeadingDraft.trim(),
        content: cleanContent,
      });
      setChunks((prev) => prev.map((c) => (c.id === updated.id ? updated : c)));
      setEditingChunkId(null);
      await onChanged();
      setBanner({ kind: "ok", text: `Đã cập nhật chunk #${updated.chunkIndex} và đồng bộ vector/FTS5.` });
    } catch (err) {
      setBanner({ kind: "error", text: `Cập nhật chunk thất bại: ${String(err)}` });
    } finally {
      setSavingChunkId(null);
    }
  };

  const handleDeleteChunk = async (chunk: KbChunkDto) => {
    if (deletingChunkId !== null) return;
    const ok = await confirmAction(
      `Xóa chunk #${chunk.chunkIndex}${chunk.heading ? ` (${chunk.heading})` : ""} khỏi tài liệu "${doc.fileName}"?`,
    );
    if (!ok) return;
    setDeletingChunkId(chunk.id);
    setBanner(null);
    try {
      await api.kbDeleteChunk(chunk.id);
      setChunks((prev) => prev.filter((c) => c.id !== chunk.id));
      await onChanged();
      setBanner({ kind: "ok", text: `Đã xóa chunk #${chunk.chunkIndex}.` });
    } catch (err) {
      setBanner({ kind: "error", text: `Xóa chunk thất bại: ${String(err)}` });
    } finally {
      setDeletingChunkId(null);
    }
  };

  return (
    <div
      className="drawer-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="kb-doc-drawer-title"
      onClick={() => {
        if (!anyBusy) onClose();
      }}
    >
      <div className="drawer kb-doc-drawer" onClick={(e) => e.stopPropagation()}>
        {/* Header */}
        <div className="kb-drawer-header">
          <div style={{ minWidth: 0, flex: 1 }}>
            <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap", marginBottom: 4 }}>
              <span className={`kb-fmt-badge ${fmt.tone}`}>{fmt.label}</span>
              <span className={st.badgeClass} title={doc.errorMessage ?? undefined}>
                {st.label}
              </span>
              <span className="badge">{chunks.length || doc.chunkCount} chunks</span>
              {doc.sizeBytes > 0 && <span className="badge">{formatBytes(doc.sizeBytes)}</span>}
              {doc.tag && <span className="badge primary">#{doc.tag}</span>}
            </div>
            <h2 id="kb-doc-drawer-title" className="kb-drawer-title">
              {doc.fileName}
            </h2>
            <div className="kb-drawer-subpath">
              {doc.sourceUrl ? (
                <a
                  href={doc.sourceUrl}
                  onClick={(e) => {
                    e.preventDefault();
                    void openUrl(doc.sourceUrl!);
                  }}
                >
                  {doc.sourceUrl}
                </a>
              ) : (
                <code title={doc.filePath}>{doc.filePath}</code>
              )}
            </div>
          </div>
          <div className="kb-drawer-head-actions">
            {!isManualEditable && (
              <button
                type="button"
                disabled={anyBusy}
                onClick={() => void handleReindex()}
                title="Đọc lại tệp nguồn và lập chỉ mục lại"
              >
                {reindexing ? "Đang chạy..." : "↻ Re-index"}
              </button>
            )}
            <button
              type="button"
              className="danger"
              disabled={anyBusy}
              onClick={() => void handleDeleteDoc()}
            >
              {deletingDoc ? "Đang xóa..." : "Xóa"}
            </button>
            <button type="button" disabled={anyBusy} onClick={onClose}>
              Đóng
            </button>
          </div>
        </div>

        {doc.indexStatus === "failed" && doc.errorMessage && (
          <div className="alert-box" style={{ fontSize: 12.5 }}>
            <strong>Lỗi lập chỉ mục:</strong> {doc.errorMessage}
          </div>
        )}

        {banner && (
          <div className={banner.kind === "error" ? "alert-box" : "kb-ok-box"} style={{ fontSize: 12.5 }}>
            {banner.text}
          </div>
        )}

        {/* Metadata Editor */}
        <section className="kb-drawer-section">
          <div className="section-title" style={{ marginTop: 0 }}>
            Metadata tài liệu
          </div>
          <div className="kb-form-grid">
            <label className="kb-field kb-field-full">
              <span>Tiêu đề / Tên hiển thị</span>
              <input
                type="text"
                value={title}
                disabled={anyBusy}
                onChange={(e) => setTitle(e.target.value)}
              />
            </label>
            <label className="kb-field">
              <span>Tag</span>
              <input
                type="text"
                placeholder="Ví dụ: sop, contract, hr..."
                value={tag}
                disabled={anyBusy}
                onChange={(e) => setTag(e.target.value)}
              />
            </label>
            <label className="kb-field">
              <span>Workspace</span>
              <select
                value={workspaceId}
                disabled={anyBusy}
                onChange={(e) => setWorkspaceId(e.target.value)}
              >
                {workspaceOptions.map((ws) => (
                  <option key={ws.id} value={ws.id}>
                    {ws.name}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, marginTop: 10 }}>
            <span style={{ fontSize: 11.5, color: "var(--muted)" }}>
              Cập nhật: {doc.updatedAt || "—"} • ID: <code>{doc.id}</code>
            </span>
            <button
              type="button"
              className="primary"
              disabled={anyBusy}
              onClick={() => void handleSaveMetadata()}
            >
              {savingMeta ? "Đang lưu..." : "Lưu metadata"}
            </button>
          </div>
        </section>

        {/* Full Content Editor for Manual Notes */}
        {isManualEditable && (
          <section className="kb-drawer-section">
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, marginBottom: 6 }}>
              <div className="section-title" style={{ margin: 0 }}>
                Chỉnh sửa toàn bộ nội dung ({fmt.label})
              </div>
              <span className="kb-field-counter">
                {fullContent.length.toLocaleString()} ký tự • ~
                {Math.max(0, Math.round(fullContent.trim().length / 4)).toLocaleString()} tokens
              </span>
            </div>
            <div className="kb-field-hint" style={{ marginBottom: 8 }}>
              Khi lưu, hệ thống sẽ tự động chia chunk lại, tạo embedding vector mới và đồng bộ FTS5.
            </div>
            <textarea
              className="kb-textarea-lg"
              rows={9}
              value={fullContent}
              disabled={anyBusy || loadingChunks}
              onChange={(e) => {
                setFullContent(e.target.value);
                setContentDirty(true);
              }}
            />
            <div style={{ display: "flex", justifyContent: "flex-end", gap: 8, marginTop: 8 }}>
              {contentDirty && (
                <button
                  type="button"
                  disabled={anyBusy}
                  onClick={() => {
                    setFullContent(chunks.map((c) => c.content).join("\n\n"));
                    setContentDirty(false);
                  }}
                >
                  Hoàn tác thay đổi
                </button>
              )}
              <button
                type="button"
                className="primary"
                disabled={anyBusy || loadingChunks}
                onClick={() => void handleSaveContent()}
              >
                {savingContent ? "Đang tái lập chỉ mục..." : "Lưu nội dung & Re-index"}
              </button>
            </div>
          </section>
        )}

        {/* Chunks Explorer */}
        <section className="kb-drawer-section">
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, marginBottom: 10 }}>
            <div className="section-title" style={{ margin: 0 }}>
              Danh sách Chunks ({chunks.length})
            </div>
            <button
              type="button"
              style={{ padding: "3px 9px", fontSize: 12 }}
              disabled={loadingChunks || anyBusy}
              onClick={() => void loadChunks(doc.id, false)}
            >
              {loadingChunks ? "Đang tải..." : "↻ Tải lại chunks"}
            </button>
          </div>

          {loadingChunks && chunks.length === 0 ? (
            <div className="kb-empty-state">Đang tải danh sách chunks...</div>
          ) : chunks.length === 0 ? (
            <div className="kb-empty-state">
              Tài liệu này chưa có chunk nào được lập chỉ mục.
            </div>
          ) : (
            <div className="kb-chunk-list">
              {chunks.map((chunk) => {
                const isEditing = editingChunkId === chunk.id;
                return (
                  <div key={chunk.id} className={`kb-chunk-card${isEditing ? " editing" : ""}`}>
                    <div className="kb-chunk-head">
                      <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap", minWidth: 0 }}>
                        <span className="badge primary">#{chunk.chunkIndex}</span>
                        {chunk.structuralPath && (
                          <span className="kb-chunk-path" title={chunk.structuralPath}>
                            {chunk.structuralPath}
                          </span>
                        )}
                        {chunk.heading && chunk.heading !== chunk.structuralPath && (
                          <strong style={{ fontSize: 12.5 }}>{chunk.heading}</strong>
                        )}
                        <span className="badge">{chunk.tokenEstimate} tok</span>
                        <span className="badge">{chunk.charCount} ký tự</span>
                      </div>
                      {!isEditing && (
                        <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
                          <button
                            type="button"
                            style={{ padding: "3px 8px", fontSize: 12 }}
                            disabled={anyBusy}
                            onClick={() => startEditChunk(chunk)}
                          >
                            Sửa
                          </button>
                          <button
                            type="button"
                            className="danger"
                            style={{ padding: "3px 8px", fontSize: 12 }}
                            disabled={anyBusy}
                            onClick={() => void handleDeleteChunk(chunk)}
                          >
                            {deletingChunkId === chunk.id ? "..." : "Xóa"}
                          </button>
                        </div>
                      )}
                    </div>

                    {isEditing ? (
                      <div className="kb-chunk-editor">
                        <label className="kb-field">
                          <span>Heading</span>
                          <input
                            type="text"
                            value={chunkHeadingDraft}
                            disabled={savingChunkId === chunk.id}
                            onChange={(e) => setChunkHeadingDraft(e.target.value)}
                          />
                        </label>
                        <label className="kb-field">
                          <span>Nội dung chunk</span>
                          <textarea
                            className="kb-textarea-md"
                            rows={6}
                            value={chunkContentDraft}
                            disabled={savingChunkId === chunk.id}
                            onChange={(e) => setChunkContentDraft(e.target.value)}
                          />
                        </label>
                        <div style={{ display: "flex", justifyContent: "flex-end", gap: 6 }}>
                          <button
                            type="button"
                            disabled={savingChunkId === chunk.id}
                            onClick={cancelEditChunk}
                          >
                            Hủy
                          </button>
                          <button
                            type="button"
                            className="primary"
                            disabled={savingChunkId === chunk.id}
                            onClick={() => void handleSaveChunk(chunk)}
                          >
                            {savingChunkId === chunk.id ? "Đang lưu..." : "Lưu chunk"}
                          </button>
                        </div>
                      </div>
                    ) : (
                      <div className="kb-chunk-content">{chunk.content}</div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
