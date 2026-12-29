import { useCallback, useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  api,
  HybridCitationHit,
  KbDocumentDto,
  KbHealthDto,
  KbIndexingProgressDto,
  KbIndexingUpdatedEvent,
  KbWorkspaceProgressDto,
} from "../api";
import CitationChips, {
  appSourceToneClass,
  formatAppSourceLabel,
  hybridHitToCitationChip,
} from "../components/CitationChips";
import KbDocumentDrawer, {
  formatDocFormatBadge,
  formatDocStatusBadge,
} from "../components/KbDocumentDrawer";
import KbManualNoteModal from "../components/KbManualNoteModal";
import KbRestoreConfirmModal from "../components/KbRestoreConfirmModal";
import { confirmAction } from "../utils/dialog";

const DOCS_PAGE_SIZE = 20;
const MANUAL_SOURCE_TYPES = new Set(["manual_note", "markdown", "qa"]);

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
  const [health, setHealth] = useState<KbHealthDto | null>(null);
  const [healthError, setHealthError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  // Add Watch Folder form
  const [folderPath, setFolderPath] = useState("");
  const [workspaceName, setWorkspaceName] = useState("");
  const [addingFolder, setAddingFolder] = useState(false);
  const [removingWsId, setRemovingWsId] = useState<string | null>(null);

  // Workspace inline rename
  const [renamingWsId, setRenamingWsId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [savingRename, setSavingRename] = useState(false);

  // Add Knowledge toolbar / modals
  const [addingFiles, setAddingFiles] = useState(false);
  const [manualModalOpen, setManualModalOpen] = useState(false);

  // Document Explorer state
  const [docs, setDocs] = useState<KbDocumentDto[]>([]);
  const [docsTotal, setDocsTotal] = useState(0);
  const [docsLoading, setDocsLoading] = useState(false);
  const [docSearchInput, setDocSearchInput] = useState("");
  const [docQuery, setDocQuery] = useState("");
  const [docStatusFilter, setDocStatusFilter] = useState<string>("all");
  const [docTagFilter, setDocTagFilter] = useState("");
  const [docSourceTypeFilter, setDocSourceTypeFilter] = useState<string>("all");
  const [docPage, setDocPage] = useState(0);
  const [activeDoc, setActiveDoc] = useState<KbDocumentDto | null>(null);
  const [reindexingDocId, setReindexingDocId] = useState<string | null>(null);
  const [deletingDocId, setDeletingDocId] = useState<string | null>(null);

  // Lifecycle DB & Maintenance Actions
  const [actionBusy, setActionBusy] = useState<
    "backup" | "export" | "merge" | "restore" | "purge" | "retry" | "repair" | null
  >(null);
  const [compactedBackup, setCompactedBackup] = useState(false);

  // Human-in-the-loop Restore Confirmation Modal state
  const [restoreModalOpen, setRestoreModalOpen] = useState(false);
  const [pendingRestorePath, setPendingRestorePath] = useState<string | null>(null);
  const [restoreError, setRestoreError] = useState<string | null>(null);

  // Hybrid Search
  const [query, setQuery] = useState("");
  const [searchTopK, setSearchTopK] = useState(8);
  const [searchTagFilter, setSearchTagFilter] = useState("");
  const [searchSourceTypeFilter, setSearchSourceTypeFilter] = useState("all");
  const [searching, setSearching] = useState(false);
  const [hits, setHits] = useState<HybridCitationHit[]>([]);

  // Feedback banners
  const [statusBanner, setStatusBanner] = useState<{
    kind: "ok" | "warn" | "error";
    text: string;
  } | null>(null);

  const refreshOverview = useCallback(async (wsId: string | null) => {
    try {
      let nextHealthError: string | null = null;
      const [wsList, prog, hlth] = await Promise.all([
        api.kbListWorkspaces(),
        api.kbGetIndexingProgress(wsId),
        api.kbGetHealth().catch((err) => {
          nextHealthError = String(err);
          return null;
        }),
      ]);
      setWorkspaces(wsList);
      setProgress(prog);
      setHealth(hlth);
      setHealthError(nextHealthError);
      if (wsId && !wsList.some((w) => w.id === wsId)) {
        setSelectedWorkspaceId(null);
      }
    } catch (e) {
      setStatusBanner({ kind: "error", text: String(e) });
    } finally {
      setLoading(false);
    }
  }, []);

  const refreshDocuments = useCallback(
    async (opts?: {
      wsId?: string | null;
      status?: string;
      tag?: string;
      sourceType?: string;
      q?: string;
      page?: number;
    }) => {
      const wsId = opts?.wsId !== undefined ? opts.wsId : selectedWorkspaceId;
      const status = opts?.status !== undefined ? opts.status : docStatusFilter;
      const tag = opts?.tag !== undefined ? opts.tag : docTagFilter;
      const sourceType =
        opts?.sourceType !== undefined ? opts.sourceType : docSourceTypeFilter;
      const q = opts?.q !== undefined ? opts.q : docQuery;
      const page = opts?.page !== undefined ? opts.page : docPage;

      setDocsLoading(true);
      try {
        const res = await api.kbListDocuments({
          workspaceId: wsId ?? null,
          status: status && status !== "all" ? status : null,
          tag: tag.trim() || null,
          sourceType: sourceType && sourceType !== "all" ? sourceType : null,
          query: q.trim() || null,
          limit: DOCS_PAGE_SIZE,
          offset: Math.max(0, page) * DOCS_PAGE_SIZE,
        });
        setDocs(res.items);
        setDocsTotal(res.total);
        setActiveDoc((prev) => {
          if (!prev) return null;
          const updated = res.items.find((d) => d.id === prev.id);
          return updated ?? prev;
        });
      } catch (e) {
        setStatusBanner({
          kind: "error",
          text: `Không thể tải danh sách tài liệu: ${String(e)}`,
        });
      } finally {
        setDocsLoading(false);
      }
    },
    [
      selectedWorkspaceId,
      docStatusFilter,
      docTagFilter,
      docSourceTypeFilter,
      docQuery,
      docPage,
    ],
  );

  const refreshAll = useCallback(
    async (wsId: string | null) => {
      await Promise.all([refreshOverview(wsId), refreshDocuments({ wsId })]);
    },
    [refreshOverview, refreshDocuments],
  );

  useEffect(() => {
    void refreshOverview(selectedWorkspaceId);
  }, [refreshOverview, selectedWorkspaceId]);

  useEffect(() => {
    void refreshDocuments();
  }, [refreshDocuments]);

  // Reset pagination when workspace or filter changes
  useEffect(() => {
    setDocPage(0);
  }, [selectedWorkspaceId, docStatusFilter, docTagFilter, docSourceTypeFilter, docQuery]);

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

  const totalPages = Math.max(1, Math.ceil(docsTotal / DOCS_PAGE_SIZE));

  const parityIssue = useMemo(() => {
    if (!health) return false;
    return (
      !health.healthy ||
      health.orphanVecRows > 0 ||
      health.totalChunks !== health.totalVecRows ||
      health.totalChunks !== health.totalFtsRows
    );
  }, [health]);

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

  const handleAddFiles = async () => {
    if (addingFiles) return;
    try {
      const selected = await open({
        multiple: true,
        filters: [
          {
            name: "Tài liệu tri thức",
            extensions: [
              "pdf",
              "docx",
              "doc",
              "odt",
              "rtf",
              "pptx",
              "xlsx",
              "csv",
              "tsv",
              "md",
              "markdown",
              "txt",
            ],
          },
        ],
      });
      if (!selected) return;
      const paths = Array.isArray(selected) ? selected : [selected];
      if (paths.length === 0) return;

      const targetWs = selectedWorkspaceId ?? "default";
      const targetTag = docTagFilter.trim() || null;

      setAddingFiles(true);
      setStatusBanner(null);

      let indexedCount = 0;
      let pendingCliCount = 0;
      let unsupportedCount = 0;
      let failedCount = 0;
      const errors: string[] = [];

      for (const filePath of paths) {
        try {
          const res = await api.kbAddFile(filePath, targetWs, targetTag);
          if (res.status === "indexed") indexedCount += 1;
          else if (res.status === "pending_cli") pendingCliCount += 1;
          else if (res.status === "unsupported") unsupportedCount += 1;
          else if (res.status === "failed") failedCount += 1;
        } catch (err) {
          failedCount += 1;
          const fileName = filePath.split(/[\\/]/).pop() ?? filePath;
          errors.push(`${fileName}: ${String(err)}`);
        }
      }

      const parts = [`Đã xử lý ${paths.length} tệp vào workspace "${targetWs}"`];
      parts.push(`indexed: ${indexedCount}`);
      if (pendingCliCount > 0) parts.push(`pending_cli: ${pendingCliCount}`);
      if (unsupportedCount > 0) parts.push(`unsupported: ${unsupportedCount}`);
      if (failedCount > 0) parts.push(`failed: ${failedCount}`);

      setStatusBanner({
        kind: failedCount > 0 || unsupportedCount > 0 ? "warn" : "ok",
        text: `${parts.join(" • ")}${errors.length > 0 ? ` (${errors[0]})` : ""}`,
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Không thể thêm tài liệu: ${String(e)}` });
    } finally {
      setAddingFiles(false);
    }
  };

  const handleStartRenameWs = (ws: KbWorkspaceProgressDto) => {
    setRenamingWsId(ws.id);
    setRenameDraft(ws.name);
  };

  const handleCancelRenameWs = () => {
    setRenamingWsId(null);
    setRenameDraft("");
  };

  const handleConfirmRenameWs = async (ws: KbWorkspaceProgressDto) => {
    const cleanName = renameDraft.trim();
    if (!cleanName || savingRename) return;
    setSavingRename(true);
    setStatusBanner(null);
    try {
      await api.kbRenameWorkspace({
        workspaceId: ws.id,
        name: cleanName,
        description: ws.description || null,
      });
      setRenamingWsId(null);
      setRenameDraft("");
      setStatusBanner({
        kind: "ok",
        text: `Đã đổi tên workspace "${ws.name}" → "${cleanName}".`,
      });
      await refreshOverview(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Đổi tên workspace thất bại: ${String(e)}` });
    } finally {
      setSavingRename(false);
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

  const handleReindexDoc = async (doc: KbDocumentDto) => {
    if (reindexingDocId) return;
    setReindexingDocId(doc.id);
    setStatusBanner(null);
    try {
      const res = await api.kbReindexDocument(doc.id);
      setStatusBanner({
        kind: res.status === "failed" ? "warn" : "ok",
        text: `Re-index "${doc.fileName}" (${res.status}): ${res.totalChunks} chunks (nhúng mới ${res.embeddedChunks}, tái sử dụng ${res.reusedChunks}).`,
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({
        kind: "error",
        text: `Re-index "${doc.fileName}" thất bại: ${String(e)}`,
      });
    } finally {
      setReindexingDocId(null);
    }
  };

  const handleDeleteDoc = async (doc: KbDocumentDto) => {
    if (deletingDocId) return;
    const confirmed = await confirmAction(
      `Xóa tài liệu "${doc.fileName}" (${doc.chunkCount} chunks) khỏi Knowledge Base? (Tệp gốc trên ổ đĩa sẽ không bị xóa.)`,
    );
    if (!confirmed) return;

    setDeletingDocId(doc.id);
    setStatusBanner(null);
    try {
      await api.kbDeleteDocument(doc.id);
      if (activeDoc?.id === doc.id) {
        setActiveDoc(null);
      }
      setStatusBanner({
        kind: "ok",
        text: `Đã xóa tài liệu "${doc.fileName}" khỏi Knowledge Base.`,
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({
        kind: "error",
        text: `Xóa tài liệu thất bại: ${String(e)}`,
      });
    } finally {
      setDeletingDocId(null);
    }
  };

  const handleRetryFailed = async () => {
    if (actionBusy) return;
    setActionBusy("retry");
    setStatusBanner(null);
    try {
      const count = await api.kbRetryFailed(selectedWorkspaceId);
      setStatusBanner({
        kind: "ok",
        text:
          count > 0
            ? `Đã xếp hàng thử lại ${count} tài liệu lỗi${
                selectedWorkspace ? ` trong workspace "${selectedWorkspace.name}"` : ""
              }.`
            : "Không có tài liệu lỗi nào cần thử lại.",
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Thử lại file lỗi thất bại: ${String(e)}` });
    } finally {
      setActionBusy(null);
    }
  };

  const handleRepairIndex = async () => {
    if (actionBusy) return;
    setActionBusy("repair");
    setStatusBanner(null);
    try {
      const res = await api.kbRepairIndex();
      setStatusBanner({
        kind: "ok",
        text: `Sửa chỉ mục hoàn tất: xóa ${res.orphanVecsRemoved} vector mồ côi, FTS5 ${
          res.ftsRebuilt ? "đã rebuild" : "ổn định"
        }, đối soát lại ${res.docCountsReconciled} tài liệu.`,
      });
      await refreshAll(selectedWorkspaceId);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Sửa chỉ mục thất bại: ${String(e)}` });
    } finally {
      setActionBusy(null);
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
      setSelectedWorkspaceId(null);
      setActiveDoc(null);
      await refreshAll(null);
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
      const res = await api.kbHybridSearch(
        q,
        selectedWorkspaceId,
        searchTopK,
        searchTagFilter.trim() || null,
        searchSourceTypeFilter !== "all" ? searchSourceTypeFilter : null,
      );
      setHits(res);
    } catch (e) {
      setStatusBanner({ kind: "error", text: `Tìm kiếm Hybrid RAG thất bại: ${String(e)}` });
    } finally {
      setSearching(false);
    }
  };

  const handleApplyDocSearch = () => {
    setDocPage(0);
    setDocQuery(docSearchInput);
  };

  return (
    <div className="kb-page">
      <div className="page-header" style={{ flexWrap: "wrap", gap: 10 }}>
        <div>
          <h1>Knowledge Base (Dual-DB Hybrid RAG)</h1>
          <div style={{ fontSize: 12.5, color: "var(--muted)" }}>
            Quản lý tài liệu, ghi chú thủ công, Watch Folders, sao lưu <code>.eaa-kb</code> và
            kiểm chứng trích dẫn Hybrid FTS5 + sqlite-vec.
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
            htmlFor="kb-compacted-backup-toggle"
            className="kb-compact-toggle"
            title="Chạy VACUUM INTO (gọn dung lượng) thay vì Live Online Backup"
          >
            <input
              id="kb-compacted-backup-toggle"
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

      {/* KB Health & Maintenance Strip */}
      {healthError && (
        <div
          className="warn-box"
          style={{
            marginBottom: 14,
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 10,
          }}
        >
          <span style={{ wordBreak: "break-word" }}>
            ⚠ Không thể kiểm tra sức khỏe chỉ mục Knowledge Base: {healthError}
          </span>
          <button
            type="button"
            style={{ padding: "2px 8px", fontSize: 12, flexShrink: 0 }}
            onClick={() => void refreshOverview(selectedWorkspaceId)}
          >
            Thử lại
          </button>
        </div>
      )}
      {health && (
        <div className={`kb-health-strip${parityIssue ? " warn" : " ok"}`}>
          <div className="kb-health-left">
            <span className={`badge ${parityIssue ? "warn" : "ok"}`}>
              {parityIssue ? "⚠ Cần kiểm tra chỉ mục" : "✓ Chỉ mục khỏe mạnh"}
            </span>
            <div className="kb-health-metrics">
              <span>
                chunks: <strong>{health.totalChunks}</strong>
              </span>
              <span>
                vec: <strong>{health.totalVecRows}</strong>
              </span>
              <span>
                fts: <strong>{health.totalFtsRows}</strong>
              </span>
              <span className={health.orphanVecRows > 0 ? "kb-health-warn-text" : undefined}>
                orphan vec: <strong>{health.orphanVecRows}</strong>
              </span>
              <span className="kb-health-sep">|</span>
              <span title="Mô hình embedding đang dùng và số chiều vector">
                Embedder: <code>{health.embedderId || "unknown"}</code> ({health.embedderDim}d)
              </span>
            </div>
          </div>
          <div className="kb-health-actions">
            <button
              type="button"
              disabled={actionBusy !== null}
              onClick={() => void handleRetryFailed()}
              title="Thử lập chỉ mục lại các tệp bị lỗi (failed)"
            >
              {actionBusy === "retry"
                ? "Đang xếp hàng..."
                : `Thử lại file lỗi${health.failedDocuments > 0 ? ` (${health.failedDocuments})` : ""}`}
            </button>
            <button
              type="button"
              disabled={actionBusy !== null}
              onClick={() => void handleRepairIndex()}
              title="Xóa vector mồ côi, rebuild FTS5 và đối soát lại chunk_count"
            >
              {actionBusy === "repair" ? "Đang sửa..." : "Sửa chỉ mục"}
            </button>
          </div>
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
            .pptx, .md) hoặc bấm <strong>+ Thêm tài liệu</strong> /{" "}
            <strong>+ Thêm tri thức thủ công</strong> bên dưới.
          </div>
        ) : (
          <div className="kb-workspace-list">
            {workspaces.map((ws) => {
              const isSelected = selectedWorkspaceId === ws.id;
              const isRenaming = renamingWsId === ws.id;
              return (
                <div
                  key={ws.id}
                  className={`kb-workspace-card${isSelected ? " active" : ""}`}
                  onClick={() => {
                    if (isRenaming) return;
                    setSelectedWorkspaceId((prev) => (prev === ws.id ? null : ws.id));
                  }}
                >
                  <div className="kb-workspace-head">
                    <div style={{ minWidth: 0, flex: 1 }}>
                      {isRenaming ? (
                        <div
                          className="kb-ws-rename-row"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <input
                            type="text"
                            value={renameDraft}
                            disabled={savingRename}
                            onChange={(e) => setRenameDraft(e.target.value)}
                            onKeyDown={(e) => {
                              if (e.key === "Enter") void handleConfirmRenameWs(ws);
                              if (e.key === "Escape") handleCancelRenameWs();
                            }}
                            autoFocus
                          />
                          <button
                            type="button"
                            className="primary"
                            style={{ padding: "4px 10px", fontSize: 12 }}
                            disabled={savingRename || !renameDraft.trim()}
                            onClick={() => void handleConfirmRenameWs(ws)}
                          >
                            {savingRename ? "..." : "Lưu"}
                          </button>
                          <button
                            type="button"
                            style={{ padding: "4px 9px", fontSize: 12 }}
                            disabled={savingRename}
                            onClick={handleCancelRenameWs}
                          >
                            Hủy
                          </button>
                        </div>
                      ) : (
                        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                          <strong style={{ fontSize: 14 }}>{ws.name}</strong>
                          {ws.id === "ephemeral_research" && (
                            <span className="badge warn">Web Research tạm thời (TTL)</span>
                          )}
                          <span className="badge">
                            {ws.totalDocs} docs • {ws.totalChunks} chunks
                          </span>
                        </div>
                      )}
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
                      {!isRenaming && (
                        <button
                          type="button"
                          style={{ padding: "4px 9px", fontSize: 12 }}
                          onClick={() => handleStartRenameWs(ws)}
                        >
                          Đổi tên
                        </button>
                      )}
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

      {/* Document Explorer (Add / View / Edit / Delete / Re-index) */}
      <div className="card" style={{ marginBottom: 14 }}>
        <div className="kb-explorer-header">
          <div>
            <div className="section-title" style={{ margin: 0 }}>
              Quản lý Tài liệu &amp; Tri thức ({docsTotal})
              {selectedWorkspace ? ` — ${selectedWorkspace.name}` : " — Tất cả Workspaces"}
            </div>
            <div style={{ fontSize: 12, color: "var(--muted)" }}>
              Thêm tệp lẻ, tạo ghi chú thủ công, xem/sửa metadata, nội dung và từng chunk.
            </div>
          </div>
          <div className="kb-add-toolbar">
            <button
              type="button"
              className="primary"
              disabled={addingFiles}
              onClick={() => void handleAddFiles()}
            >
              {addingFiles
                ? "Đang lập chỉ mục..."
                : "+ Thêm tài liệu (PDF/DOCX/PPTX/XLSX/MD/TXT)"}
            </button>
            <button
              type="button"
              onClick={() => setManualModalOpen(true)}
            >
              + Thêm tri thức thủ công
            </button>
          </div>
        </div>

        {/* Filters */}
        <div className="kb-filter-bar">
          <input
            type="text"
            style={{ flex: 2, minWidth: 180 }}
            placeholder="Tìm theo tên tài liệu, đường dẫn..."
            value={docSearchInput}
            onChange={(e) => setDocSearchInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") handleApplyDocSearch();
            }}
          />
          <select
            style={{ width: 140 }}
            value={docStatusFilter}
            onChange={(e) => setDocStatusFilter(e.target.value)}
          >
            <option value="all">Tất cả trạng thái</option>
            <option value="indexed">indexed</option>
            <option value="failed">failed</option>
            <option value="pending_cli">pending_cli</option>
            <option value="indexing">indexing</option>
          </select>
          <input
            type="text"
            style={{ width: 130 }}
            placeholder="Lọc Tag..."
            value={docTagFilter}
            onChange={(e) => setDocTagFilter(e.target.value)}
          />
          <select
            style={{ width: 155 }}
            value={docSourceTypeFilter}
            onChange={(e) => setDocSourceTypeFilter(e.target.value)}
          >
            <option value="all">Tất cả nguồn</option>
            <option value="local_file">Tệp (local_file)</option>
            <option value="manual_note">Ghi chú (manual_note)</option>
            <option value="markdown">Markdown (markdown)</option>
            <option value="qa">Hỏi &amp; Đáp (qa)</option>
            <option value="web_research">Web (web_research)</option>
          </select>
          <button type="button" onClick={handleApplyDocSearch}>
            Lọc
          </button>
          {(docQuery || docSearchInput || docStatusFilter !== "all" || docTagFilter || docSourceTypeFilter !== "all") && (
            <button
              type="button"
              onClick={() => {
                setDocSearchInput("");
                setDocQuery("");
                setDocStatusFilter("all");
                setDocTagFilter("");
                setDocSourceTypeFilter("all");
                setDocPage(0);
              }}
            >
              Xóa lọc
            </button>
          )}
        </div>

        {/* Document List */}
        {docsLoading && docs.length === 0 ? (
          <div className="kb-empty-state">Đang tải danh sách tài liệu...</div>
        ) : docs.length === 0 ? (
          <div className="kb-empty-state">
            Không tìm thấy tài liệu nào phù hợp bộ lọc hiện tại.
          </div>
        ) : (
          <div className="kb-doc-table-wrap">
            <table className="table kb-doc-table">
              <thead>
                <tr>
                  <th>Tài liệu / Tiêu đề</th>
                  <th style={{ width: 82 }}>Loại</th>
                  <th style={{ width: 110 }}>Tag</th>
                  <th style={{ width: 82, textAlign: "right" }}>Chunks</th>
                  <th style={{ width: 115 }}>Trạng thái</th>
                  <th style={{ width: 225, textAlign: "right" }}>Thao tác</th>
                </tr>
              </thead>
              <tbody>
                {docs.map((doc) => {
                  const fmt = formatDocFormatBadge(doc);
                  const st = formatDocStatusBadge(doc.indexStatus);
                  const isManual = MANUAL_SOURCE_TYPES.has((doc.sourceType || "").toLowerCase());
                  return (
                    <tr key={doc.id}>
                      <td>
                        <div className="kb-doc-name-cell">
                          <button
                            type="button"
                            className="kb-doc-link"
                            onClick={() => setActiveDoc(doc)}
                            title={doc.filePath}
                          >
                            {doc.fileName}
                          </button>
                          <div className="kb-doc-submeta">
                            {doc.domain || doc.relPath || doc.filePath}
                          </div>
                        </div>
                      </td>
                      <td>
                        <span className={`kb-fmt-badge ${fmt.tone}`}>{fmt.label}</span>
                      </td>
                      <td>
                        {doc.tag ? (
                          <span className="badge primary">#{doc.tag}</span>
                        ) : (
                          <span style={{ color: "var(--muted-light)", fontSize: 12 }}>—</span>
                        )}
                      </td>
                      <td style={{ textAlign: "right", fontVariantNumeric: "tabular-nums" }}>
                        {doc.chunkCount}
                      </td>
                      <td>
                        <span
                          className={st.badgeClass}
                          title={
                            doc.indexStatus === "failed" && doc.errorMessage
                              ? doc.errorMessage
                              : doc.requiredApp
                                ? `Cần cài: ${formatMissingAppName(doc.requiredApp)}`
                                : undefined
                          }
                        >
                          {st.label}
                          {doc.indexStatus === "failed" && doc.errorMessage ? " ⓘ" : ""}
                        </span>
                      </td>
                      <td>
                        <div className="kb-doc-actions">
                          <button
                            type="button"
                            style={{ padding: "3px 9px", fontSize: 12 }}
                            onClick={() => setActiveDoc(doc)}
                          >
                            Xem &amp; Sửa
                          </button>
                          {!isManual && (
                            <button
                              type="button"
                              style={{ padding: "3px 8px", fontSize: 12 }}
                              disabled={reindexingDocId === doc.id}
                              onClick={() => void handleReindexDoc(doc)}
                              title="Đọc lại tệp nguồn và lập chỉ mục lại"
                            >
                              {reindexingDocId === doc.id ? "..." : "Re-index"}
                            </button>
                          )}
                          <button
                            type="button"
                            className="danger"
                            style={{ padding: "3px 8px", fontSize: 12 }}
                            disabled={deletingDocId === doc.id}
                            onClick={() => void handleDeleteDoc(doc)}
                          >
                            {deletingDocId === doc.id ? "..." : "Xóa"}
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}

        {/* Pagination */}
        {docsTotal > 0 && (
          <div className="kb-pagination">
            <span style={{ fontSize: 12.5, color: "var(--muted)" }}>
              Trang <strong>{docPage + 1}</strong> / {totalPages} ({docsTotal} tài liệu)
            </span>
            <div style={{ display: "flex", gap: 6 }}>
              <button
                type="button"
                style={{ padding: "4px 10px", fontSize: 12 }}
                disabled={docPage <= 0 || docsLoading}
                onClick={() => setDocPage((p) => Math.max(0, p - 1))}
              >
                ← Trước
              </button>
              <button
                type="button"
                style={{ padding: "4px 10px", fontSize: 12 }}
                disabled={docPage + 1 >= totalPages || docsLoading}
                onClick={() => setDocPage((p) => p + 1)}
              >
                Sau →
              </button>
            </div>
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
            style={{ flex: 2, minWidth: 220 }}
            placeholder="Nhập truy vấn tiếng Việt, mã hợp đồng, điều khoản, số liệu bảng..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void handleHybridSearch();
            }}
          />
          <select
            style={{ width: 170 }}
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
          <input
            type="text"
            style={{ width: 120 }}
            placeholder="Tag lọc..."
            value={searchTagFilter}
            onChange={(e) => setSearchTagFilter(e.target.value)}
          />
          <select
            style={{ width: 145 }}
            value={searchSourceTypeFilter}
            onChange={(e) => setSearchSourceTypeFilter(e.target.value)}
          >
            <option value="all">Mọi nguồn</option>
            <option value="local_file">local_file</option>
            <option value="manual_note">manual_note</option>
            <option value="markdown">markdown</option>
            <option value="qa">qa</option>
            <option value="web_research">web_research</option>
          </select>
          <select
            style={{ width: 92 }}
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

      <KbManualNoteModal
        open={manualModalOpen}
        workspaces={workspaces}
        defaultWorkspaceId={selectedWorkspaceId}
        onClose={() => setManualModalOpen(false)}
        onCreated={async (doc) => {
          setStatusBanner({
            kind: "ok",
            text: `Đã tạo tri thức thủ công "${doc.fileName}" (${doc.chunkCount} chunks).`,
          });
          await refreshAll(selectedWorkspaceId);
        }}
      />

      <KbDocumentDrawer
        doc={activeDoc}
        workspaces={workspaces}
        onClose={() => setActiveDoc(null)}
        onDocUpdated={(updated) => {
          setActiveDoc(updated);
          setDocs((prev) => prev.map((d) => (d.id === updated.id ? updated : d)));
        }}
        onDocDeleted={async (docId) => {
          setDocs((prev) => prev.filter((d) => d.id !== docId));
          setActiveDoc(null);
          setStatusBanner({ kind: "ok", text: "Đã xóa tài liệu khỏi Knowledge Base." });
          await refreshAll(selectedWorkspaceId);
        }}
        onChanged={async () => {
          await refreshAll(selectedWorkspaceId);
        }}
      />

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
