import { useCallback, useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  api,
  HybridCitationHit,
  KbIndexingProgressDto,
  KbIndexingUpdatedEvent,
  KbWorkspaceProgressDto,
} from "../api";
import CitationChips, {
  appSourceToneClass,
  formatAppSourceLabel,
  hybridHitToCitationChip,
} from "../components/CitationChips";
import KbRestoreConfirmModal from "../components/KbRestoreConfirmModal";
import { confirmAction } from "../utils/dialog";

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function shortHash(hash: string): string {
  if (!hash) return "—";
  if (hash.length <= 16) return hash;
  return `${hash.slice(0, 10)}…${hash.slice(-6)}`;
}

function formatMissingAppName(app: string): string {
  const norm = app.trim().toLowerCase();
  switch (norm) {
    case "wordcraft-cli":
    case "word":
      return "WordCraft (wordcraft-cli)";
    case "gridcraft-cli":
    case "grid":
      return "GridCraft (gridcraft-cli)";
    case "pdfcraft-cli":
    case "pdf":
      return "PDFCraft (pdfcraft-cli)";
    case "deckcraft-cli":
    case "deck":
      return "DeckCraft (deckcraft-cli)";
    default:
      return app;
  }
}

export default function KnowledgePage() {
  const [workspaces, setWorkspaces] = useState<KbWorkspaceProgressDto[]>([]);
  const [selectedWorkspaceId, setSelectedWorkspaceId] = useState<string | null>(null);
  const [progress, setProgress] = useState<KbIndexingProgressDto | null>(null);
  const [loading, setLoading] = useState(true);

  // Add Watch Folder form
  const [folderPath, setFolderPath] = useState("");
  const [workspaceName, setWorkspaceName] = useState("");
  const [addingFolder, setAddingFolder] = useState(false);
  const [removingWsId, setRemovingWsId] = useState<string | null>(null);

  // Lifecycle DB Actions
  const [actionBusy, setActionBusy] = useState<
    "backup" | "export" | "merge" | "restore" | "purge" | null
  >(null);
  const [compactedBackup, setCompactedBackup] = useState(false);

  // Human-in-the-loop Restore Confirmation Modal state
  const [restoreModalOpen, setRestoreModalOpen] = useState(false);
  const [pendingRestorePath, setPendingRestorePath] = useState<string | null>(null);
  const [restoreError, setRestoreError] = useState<string | null>(null);

  // Hybrid Search
  const [query, setQuery] = useState("");
  const [searchTopK, setSearchTopK] = useState(8);
  const [searching, setSearching] = useState(false);
  const [hits, setHits] = useState<HybridCitationHit[]>([]);

  // Feedback banners
  const [statusBanner, setStatusBanner] = useState<{
    kind: "ok" | "warn" | "error";
    text: string;
  } | null>(null);

  const refreshAll = useCallback(async (wsId: string | null) => {
    try {
      const [wsList, prog] = await Promise.all([
        api.kbListWorkspaces(),
        api.kbGetIndexingProgress(wsId),
      ]);
      setWorkspaces(wsList);
      setProgress(prog);
      if (wsId && !wsList.some((w) => w.id === wsId)) {
        setSelectedWorkspaceId(null);
      }
    } catch (e) {
      setStatusBanner({ kind: "error", text: String(e) });
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshAll(selectedWorkspaceId);
  }, [refreshAll, selectedWorkspaceId]);

  // Listen for live backend indexing updates
  useEffect(() => {
    const unlistenPromise = listen<KbIndexingUpdatedEvent>("kb-indexing-updated", () => {
      void refreshAll(selectedWorkspaceId);
    });
    return () => {
      void unlistenPromise.then((u) => u());
    };
  }, [refreshAll, selectedWorkspaceId]);

  // Gentle fallback polling while indexing is actively running
  useEffect(() => {
    const isIndexingNow =
      (progress?.indexing ?? 0) > 0 || workspaces.some((w) => w.indexing > 0);
    if (!isIndexingNow) return;
    const timer = window.setInterval(() => {
      void refreshAll(selectedWorkspaceId);
    }, 2500);
    return () => window.clearInterval(timer);
  }, [progress?.indexing, workspaces, refreshAll, selectedWorkspaceId]);

  const selectedWorkspace = useMemo(
    () => workspaces.find((w) => w.id === selectedWorkspaceId) ?? null,
    [workspaces, selectedWorkspaceId],
  );

  const missingAppsUnion = useMemo(() => {
    const set = new Set<string>(progress?.missingCliApps ?? []);
    if (!selectedWorkspaceId) {
      for (const ws of workspaces) {
        for (const app of ws.missingCliApps) {
          set.add(app);
        }
      }
    }
    return Array.from(set);
  }, [progress?.missingCliApps, workspaces, selectedWorkspaceId]);

  const citationChips = useMemo(
    () => hits.map(hybridHitToCitationChip),
    [hits],
  );

  const handleBrowseFolder = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      setFolderPath(selected);
      if (!workspaceName.trim()) {
        const base = selected.split(/[\\/]/).filter(Boolean).pop() ?? "";
        setWorkspaceName(base);
      }
    }
  };

  const handleAddWatchFolder = async () => {
    const trimmedPath = folderPath.trim();
    if (!trimmedPath || addingFolder) return;
    setAddingFolder(true);
    setStatusBanner(null);
    try {
      const res = await api.kbAddWatchFolder(
        trimmedPath,
        workspaceName.trim() || null,
      );
      setFolderPath("");
      setWorkspaceName("");
      setSelectedWorkspaceId(res.workspace.id);
      setStatusBanner({
        kind: "ok",
        text: `Đã thêm Watch Folder "${res.workspace.name}" — phát hiện ${res.filesDiscovered} tệp${
          res.queuedBackground ? " (đang lập chỉ mục nền bằng Craft CLI...)" : "."
        }`,
      });
      await refreshAll(res.workspace.id);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Không thể thêm Watch Folder: ${String(e)}` });
    } finally {
      setAddingFolder(false);
    }
  };

  const handleRemoveWorkspace = async (ws: KbWorkspaceProgressDto) => {
    if (removingWsId) return;
    const confirmed = await confirmAction(
      `Xóa Watch Folder "${ws.name}" khỏi Knowledge Base? (Tệp gốc trên ổ đĩa sẽ không bị xóa, chỉ xóa dữ liệu chỉ mục trong eaa_knowledge.db.)`,
    );
    if (!confirmed) return;

    setRemovingWsId(ws.id);
    setStatusBanner(null);
    try {
      await api.kbRemoveWatchFolder(ws.id);
      const nextWsId = selectedWorkspaceId === ws.id ? null : selectedWorkspaceId;
      setSelectedWorkspaceId(nextWsId);
      setStatusBanner({
        kind: "ok",
        text: `Đã xóa workspace "${ws.name}" khỏi Knowledge Base.`,
      });
      await refreshAll(nextWsId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Không thể xóa workspace: ${String(e)}` });
    } finally {
      setRemovingWsId(null);
    }
  };

  const handleBackupDb = async () => {
    if (actionBusy) return;
    setActionBusy("backup");
    setStatusBanner(null);
    try {
      const res = await api.kbBackupDb(null, compactedBackup);
      setStatusBanner({
        kind: "ok",
        text: `Đã sao lưu Knowledge DB (${res.mode}) tại ${res.path} (${formatBytes(
          res.sizeBytes,
        )}, blake3: ${shortHash(res.blake3Hash)}).`,
      });
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Sao lưu DB thất bại: ${String(e)}` });
    } finally {
      setActionBusy(null);
    }
  };

  const handleExportWorkspace = async (workspaceId?: string | null, workspaceLabel?: string) => {
    if (actionBusy) return;
    const defaultFileName = workspaceLabel
      ? `${workspaceLabel.replace(/[^a-zA-Z0-9_-]+/g, "-").toLowerCase()}.eaa-kb`
      : "enterprise-knowledge.eaa-kb";
    try {
      const destPath = await save({
        defaultPath: defaultFileName,
        filters: [{ name: "EAA Knowledge Bundle", extensions: ["eaa-kb"] }],
      });
      if (!destPath) return;

      setActionBusy("export");
      setStatusBanner(null);
      const res = await api.kbExportWorkspace(destPath, workspaceId ?? null);
      setStatusBanner({
        kind: "ok",
        text: `Đã xuất gói tri thức (${res.scope}): ${res.docCount} tài liệu, ${
          res.chunkCount
        } chunks (${formatBytes(res.bundleSizeBytes)}) → ${res.bundlePath}`,
      });
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Xuất .eaa-kb thất bại: ${String(e)}` });
    } finally {
      setActionBusy(null);
    }
  };

  const handleMergeBundle = async () => {
    if (actionBusy) return;
    try {
      const selected = await open({
        multiple: false,
        filters: [{ name: "EAA Knowledge Bundle", extensions: ["eaa-kb"] }],
      });
      if (!selected || Array.isArray(selected)) return;

      setActionBusy("merge");
      setStatusBanner(null);
      const res = await api.kbMergeBundle(selected, selectedWorkspaceId);
      setStatusBanner({
        kind: "ok",
        text: `Merge .eaa-kb hoàn tất: +${res.docsInserted} tài liệu mới, ${res.docsUpdated} cập nhật, bỏ qua ${res.docsSkippedDedup} trùng lặp (blake3), +${res.chunksInserted} chunks. Pre-merge snapshot: ${res.preMergeSnapshotPath}`,
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Merge .eaa-kb thất bại: ${String(e)}` });
    } finally {
      setActionBusy(null);
    }
  };

  const handleStartRestoreDb = async () => {
    if (actionBusy) return;
    try {
      const selected = await open({
        multiple: false,
        filters: [{ name: "EAA Knowledge Bundle", extensions: ["eaa-kb"] }],
      });
      if (!selected || Array.isArray(selected)) return;

      setPendingRestorePath(selected);
      setRestoreError(null);
      setRestoreModalOpen(true);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Không thể chọn tệp .eaa-kb: ${String(e)}` });
    }
  };

  const handleConfirmRestoreDb = async () => {
    if (!pendingRestorePath || actionBusy) return;
    setActionBusy("restore");
    setRestoreError(null);
    try {
      const res = await api.kbRestoreDb(pendingRestorePath, true);
      setRestoreModalOpen(false);
      setPendingRestorePath(null);
      const warnSuffix = res.embedderMismatchWarning
        ? ` ⚠ Lưu ý: ${res.embedderMismatchWarning}`
        : "";
      setStatusBanner({
        kind: res.embedderMismatchWarning ? "warn" : "ok",
        text: `Đã khôi phục Knowledge DB: ${res.workspacesRestored} workspaces, ${res.docsRestored} tài liệu, ${res.chunksRestored} chunks. Pre-restore snapshot: ${res.preRestoreSnapshotPath}.${warnSuffix}`,
      });
      await refreshAll(null);
      setSelectedWorkspaceId(null);
    } catch (e) {
      setRestoreError(String(e));
    } finally {
      setActionBusy(null);
    }
  };

  const handlePurgeExpiredResearch = async () => {
    if (actionBusy) return;
    setActionBusy("purge");
    setStatusBanner(null);
    try {
      const removed = await api.kbPurgeExpiredResearch();
      setStatusBanner({
        kind: "ok",
        text:
          removed > 0
            ? `Đã dọn ${removed} nguồn nghiên cứu web hết hạn (TTL) khỏi eaa_knowledge.db.`
            : "Không có nguồn nghiên cứu web tạm thời nào hết hạn cần dọn.",
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Dọn nguồn web hết hạn thất bại: ${String(e)}` });
    } finally {
      setActionBusy(null);
    }
  };

  const handleHybridSearch = async () => {
    const q = query.trim();
    if (!q || searching) return;
    setSearching(true);
    setStatusBanner(null);
    try {
      const res = await api.kbHybridSearch(q, selectedWorkspaceId, searchTopK);
      setHits(res);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Tìm kiếm Hybrid RAG thất bại: ${String(e)}` });
    } finally {
      setSearching(false);
    }
  };

  return (
    <div className="kb-page">
      <div className="page-header" style={{ flexWrap: "wrap", gap: 10 }}>
        <div>
          <h1>Knowledge Base (Dual-DB Hybrid RAG)</h1>
          <div style={{ fontSize: 12.5, color: "var(--muted)" }}>
            Quản lý Watch Folders, lập chỉ mục bằng Craft CLI (Zero-dependency), sao lưu/khôi phục{" "}
            <code>.eaa-kb</code> và kiểm chứng trích dẫn Hybrid FTS5 + sqlite-vec.
          </div>
        </div>
        <div className="toolbar" style={{ flexWrap: "wrap" }}>
          <button
            type="button"
            disabled={loading}
            onClick={() => void refreshAll(selectedWorkspaceId)}
          >
            ↻ Làm mới
          </button>
          <label
            className="kb-compact-toggle"
            title="Chạy VACUUM INTO (gọn dung lượng) thay vì Live Online Backup"
          >
            <input
              type="checkbox"
              checked={compactedBackup}
              onChange={(e) => setCompactedBackup(e.target.checked)}
            />
            <span>Compacted</span>
          </label>
          <button
            type="button"
            disabled={actionBusy !== null}
            onClick={() => void handleBackupDb()}
            title="Sao lưu online cơ sở dữ liệu eaa_knowledge.db"
          >
            {actionBusy === "backup" ? "Đang sao lưu..." : "Backup DB"}
          </button>
          <button
            type="button"
            disabled={actionBusy !== null}
            onClick={() =>
              void handleExportWorkspace(selectedWorkspaceId, selectedWorkspace?.name)
            }
            title={
              selectedWorkspace
                ? `Xuất workspace "${selectedWorkspace.name}" ra tệp .eaa-kb`
                : "Xuất toàn bộ Knowledge Base ra tệp .eaa-kb"
            }
          >
            {actionBusy === "export"
              ? "Đang xuất..."
              : selectedWorkspace
                ? `Export Workspace (.eaa-kb)`
                : "Export All (.eaa-kb)"}
          </button>
          <button
            type="button"
            disabled={actionBusy !== null}
            onClick={() => void handleMergeBundle()}
            title="Gộp gói .eaa-kb từ đồng nghiệp (chống trùng lặp theo blake3_hash)"
          >
            {actionBusy === "merge" ? "Đang merge..." : "Merge .eaa-kb"}
          </button>
          <button
            type="button"
            disabled={actionBusy !== null}
            onClick={() => void handlePurgeExpiredResearch()}
            title="Xóa các nguồn nghiên cứu web tạm thời đã hết hạn TTL (giữ nguyên nguồn đã lưu)"
          >
            {actionBusy === "purge" ? "Đang dọn..." : "Dọn nguồn web hết hạn"}
          </button>
          <button
            type="button"
            className="danger"
            disabled={actionBusy !== null}
            onClick={() => void handleStartRestoreDb()}
            title="Khôi phục toàn bộ Knowledge DB từ gói .eaa-kb (yêu cầu xác nhận HITL)"
          >
            {actionBusy === "restore" ? "Đang khôi phục..." : "Restore DB"}
          </button>
        </div>
      </div>

      {statusBanner && (
        <div
          className={
            statusBanner.kind === "error"
              ? "alert-box"
              : statusBanner.kind === "warn"
                ? "warn-box"
                : "kb-ok-box"
          }
          style={{
            marginBottom: 14,
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 10,
          }}
        >
          <span style={{ wordBreak: "break-word" }}>{statusBanner.text}</span>
          <button
            type="button"
            style={{ padding: "2px 8px", fontSize: 12, flexShrink: 0 }}
            onClick={() => setStatusBanner(null)}
          >
            ×
          </button>
        </div>
      )}

      {/* Live Indexing Progress Overview */}
      <div className="card" style={{ marginBottom: 14 }}>
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 8,
            flexWrap: "wrap",
            marginBottom: 10,
          }}
        >
          <div className="section-title" style={{ margin: 0 }}>
            Tiến độ Lập chỉ mục Trực tiếp{" "}
            {selectedWorkspace ? `— Workspace: ${selectedWorkspace.name}` : "— Toàn bộ Knowledge Base"}
          </div>
          {selectedWorkspace && (
            <button
              type="button"
              style={{ padding: "3px 9px", fontSize: 12 }}
              onClick={() => setSelectedWorkspaceId(null)}
            >
              Xem tất cả Workspaces
            </button>
          )}
        </div>

        <div className="kb-stats-grid">
          <div className="kb-stat-card ok">
            <div className="kb-stat-value">{progress?.indexed ?? 0}</div>
            <div className="kb-stat-label">Indexed (Đã xong)</div>
          </div>
          <div className="kb-stat-card primary">
            <div className="kb-stat-value">{progress?.indexing ?? 0}</div>
            <div className="kb-stat-label">Indexing (Đang chạy)</div>
          </div>
          <div className="kb-stat-card warn">
            <div className="kb-stat-value">{progress?.pendingCli ?? 0}</div>
            <div className="kb-stat-label">Pending CLI (Chờ cài App)</div>
          </div>
          <div className="kb-stat-card danger">
            <div className="kb-stat-value">{progress?.failed ?? 0}</div>
            <div className="kb-stat-label">Failed (Lỗi)</div>
          </div>
          <div className="kb-stat-card">
            <div className="kb-stat-value">{progress?.totalDocs ?? 0}</div>
            <div className="kb-stat-label">
              Tổng tài liệu ({progress?.totalChunks ?? 0} chunks)
            </div>
          </div>
        </div>

        {missingAppsUnion.length > 0 && (
          <div className="warn-box" style={{ marginTop: 12 }}>
            <div style={{ fontWeight: 600, marginBottom: 4 }}>
              ⚠ Có tài liệu đang chờ cài đặt Craft CLI (<code>pending_cli</code>):
            </div>
            <div style={{ fontSize: 12.5, marginBottom: 6 }}>
              Vui lòng cài đặt các ứng dụng Craft sau trong mục <strong>Cài đặt → Ứng dụng EAA</strong>.
              Ngay khi cài xong, hệ thống sẽ tự động tiếp tục lập chỉ mục:
            </div>
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              {missingAppsUnion.map((app) => (
                <span key={app} className="badge warn">
                  {formatMissingAppName(app)}
                </span>
              ))}
            </div>
          </div>
        )}

        {(progress?.pendingQueue.length ?? 0) > 0 && (
          <details style={{ marginTop: 10 }}>
            <summary style={{ cursor: "pointer", fontSize: 12.5, fontWeight: 600, color: "var(--muted)" }}>
              Xem hàng đợi chờ xử lý ({progress?.pendingQueue.length ?? 0} mục)
            </summary>
            <div className="kb-queue-list">
              {progress?.pendingQueue.map((item) => (
                <div key={item.id} className="kb-queue-row">
                  <div style={{ minWidth: 0, flex: 1 }}>
                    <div className="kb-queue-path" title={item.filePath}>
                      <code>{item.filePath}</code>
                    </div>
                    <div style={{ fontSize: 11.5, color: "var(--muted)" }}>
                      Lý do: {item.reason}
                      {item.lastError ? ` • Lỗi: ${item.lastError}` : ""}
                    </div>
                  </div>
                  <div style={{ display: "flex", gap: 6, alignItems: "center", flexShrink: 0 }}>
                    <span className="badge warn">{formatMissingAppName(item.requiredApp)}</span>
                    <span className="badge">{item.status}</span>
                  </div>
                </div>
              ))}
            </div>
          </details>
        )}
      </div>

      {/* Add Watch Folder & Workspaces List */}
      <div className="card" style={{ marginBottom: 14 }}>
        <div className="section-title" style={{ marginTop: 0 }}>
          Watch Folders &amp; Workspaces ({workspaces.length})
        </div>

        <div className="kb-add-folder-row">
          <input
            type="text"
            style={{ flex: 2, minWidth: 220 }}
            placeholder="Đường dẫn thư mục tài liệu (Word, Excel, PDF, PowerPoint, Markdown)..."
            value={folderPath}
            onChange={(e) => setFolderPath(e.target.value)}
          />
          <input
            type="text"
            style={{ flex: 1, minWidth: 150 }}
            placeholder="Tên Workspace (tùy chọn)..."
            value={workspaceName}
            onChange={(e) => setWorkspaceName(e.target.value)}
          />
          <button type="button" onClick={() => void handleBrowseFolder()}>
            Chọn thư mục...
          </button>
          <button
            type="button"
            className="primary"
            disabled={addingFolder || !folderPath.trim()}
            onClick={() => void handleAddWatchFolder()}
          >
            {addingFolder ? "Đang thêm..." : "+ Thêm Watch Folder"}
          </button>
        </div>

        {workspaces.length === 0 ? (
          <div className="kb-empty-state">
            Chưa có Watch Folder nào. Hãy thêm thư mục tài liệu doanh nghiệp (.docx, .xlsx, .pdf,
            .pptx, .md) để AI Agent tự động lập chỉ mục và trích dẫn chính xác.
          </div>
        ) : (
          <div className="kb-workspace-list">
            {workspaces.map((ws) => {
              const isSelected = selectedWorkspaceId === ws.id;
              return (
                <div
                  key={ws.id}
                  className={`kb-workspace-card${isSelected ? " active" : ""}`}
                  onClick={() =>
                    setSelectedWorkspaceId((prev) => (prev === ws.id ? null : ws.id))
                  }
                >
                  <div className="kb-workspace-head">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                        <strong style={{ fontSize: 14 }}>{ws.name}</strong>
                        {ws.id === "ephemeral_research" && (
                          <span className="badge warn">Web Research tạm thời (TTL)</span>
                        )}
                        <span className="badge">
                          {ws.totalDocs} docs • {ws.totalChunks} chunks
                        </span>
                      </div>
                      {ws.rootPath && (
                        <div className="kb-workspace-path" title={ws.rootPath}>
                          <code>{ws.rootPath}</code>
                        </div>
                      )}
                    </div>

                    <div
                      style={{ display: "flex", gap: 6, alignItems: "center", flexShrink: 0 }}
                      onClick={(e) => e.stopPropagation()}
                    >
                      <button
                        type="button"
                        style={{ padding: "4px 9px", fontSize: 12 }}
                        disabled={actionBusy !== null}
                        onClick={() => void handleExportWorkspace(ws.id, ws.name)}
                      >
                        Export .eaa-kb
                      </button>
                      <button
                        type="button"
                        className="danger"
                        style={{ padding: "4px 9px", fontSize: 12 }}
                        disabled={removingWsId === ws.id}
                        onClick={() => void handleRemoveWorkspace(ws)}
                      >
                        {removingWsId === ws.id ? "Đang xóa..." : "Xóa"}
                      </button>
                    </div>
                  </div>

                  <div className="kb-workspace-badges">
                    <span className="badge ok">indexed: {ws.indexed}</span>
                    {ws.indexing > 0 && (
                      <span className="badge primary">indexing: {ws.indexing}</span>
                    )}
                    {ws.pendingCli > 0 && (
                      <span className="badge warn">pending_cli: {ws.pendingCli}</span>
                    )}
                    {ws.failed > 0 && <span className="badge danger">failed: {ws.failed}</span>}
                    {ws.stale > 0 && <span className="badge">stale: {ws.stale}</span>}
                    {ws.missingCliApps.map((app) => (
                      <span key={app} className="badge warn">
                        Thiếu {formatMissingAppName(app)}
                      </span>
                    ))}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Hybrid Search & Interactive Citation Chips */}
      <div className="card">
        <div className="section-title" style={{ marginTop: 0 }}>
          Tìm kiếm Kiểm chứng Hybrid RAG (FTS5 BM25 + sqlite-vec RRF)
        </div>
        <div style={{ display: "flex", gap: 8, marginBottom: 14, flexWrap: "wrap" }}>
          <input
            type="text"
            style={{ flex: 1, minWidth: 220 }}
            placeholder="Nhập truy vấn tiếng Việt, mã hợp đồng, điều khoản, số liệu bảng..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void handleHybridSearch();
            }}
          />
          <select
            style={{ width: 190 }}
            value={selectedWorkspaceId ?? ""}
            onChange={(e) => setSelectedWorkspaceId(e.target.value || null)}
          >
            <option value="">Tất cả Workspaces</option>
            {workspaces.map((ws) => (
              <option key={ws.id} value={ws.id}>
                {ws.name}
              </option>
            ))}
          </select>
          <select
            style={{ width: 96 }}
            value={searchTopK}
            onChange={(e) => setSearchTopK(Number(e.target.value))}
          >
            <option value={5}>Top 5</option>
            <option value={8}>Top 8</option>
            <option value={12}>Top 12</option>
            <option value={20}>Top 20</option>
          </select>
          <button
            type="button"
            className="primary"
            disabled={searching || !query.trim()}
            onClick={() => void handleHybridSearch()}
          >
            {searching ? "Đang tìm..." : "Tìm kiếm"}
          </button>
        </div>

        {citationChips.length > 0 && (
          <div style={{ marginBottom: 14 }}>
            <CitationChips
              citations={citationChips}
              title={`Citation Chips (${citationChips.length} kết quả) — bấm chip để xem đoạn trích & đường dẫn:`}
            />
          </div>
        )}

        {hits.map((h) => (
          <div key={h.chunk_uid || h.chunk_id} className="kb-hit-card">
            <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap", marginBottom: 4 }}>
              <span className={`citation-app-badge ${appSourceToneClass(h.app_source)}`}>
                {formatAppSourceLabel(h.app_source)}
              </span>
              <strong>{h.file_name}</strong>
              {h.structural_path && <span className="badge primary">{h.structural_path}</span>}
              {h.tag && <span className="badge">{h.tag}</span>}
              <span className="badge">RRF {h.rrf_score.toFixed(4)}</span>
              {h.fts_rank !== null && <span className="badge">FTS #{h.fts_rank}</span>}
              {h.vec_rank !== null && <span className="badge">VEC #{h.vec_rank}</span>}
            </div>
            <div style={{ fontSize: 11.5, color: "var(--muted)", marginBottom: 6 }}>
              <code>{h.file_path}</code>
            </div>
            <div style={{ fontSize: 13, color: "var(--text-secondary)", whiteSpace: "pre-wrap" }}>
              {h.content}
            </div>
          </div>
        ))}
      </div>

      <KbRestoreConfirmModal
        open={restoreModalOpen}
        bundlePath={pendingRestorePath}
        busy={actionBusy === "restore"}
        error={restoreError}
        onConfirm={() => void handleConfirmRestoreDb()}
        onCancel={() => {
          if (actionBusy === "restore") return;
          setRestoreModalOpen(false);
          setPendingRestorePath(null);
          setRestoreError(null);
        }}
      />
    </div>
  );
}
