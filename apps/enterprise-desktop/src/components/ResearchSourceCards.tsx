import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  KbWorkspaceProgressDto,
  ResearchProgressEvent,
  ResearchSourceCardDto,
} from "../api";

export interface ResearchProgressBannerProps {
  progress: ResearchProgressEvent | null;
}

const STAGE_ORDER: Array<{ key: string; label: string }> = [
  { key: "searching", label: "đang tìm kiếm" },
  { key: "fetching", label: "đang đọc trang" },
  { key: "indexing", label: "đang lập chỉ mục" },
  { key: "synthesizing", label: "đang tổng hợp" },
];

function stageRank(stage: string): number {
  switch (stage) {
    case "decomposing_queries":
      return 0;
    case "searching":
      return 1;
    case "fetching":
      return 2;
    case "indexing":
      return 3;
    case "synthesizing":
      return 4;
    case "exporting":
      return 5;
    case "completed":
      return 6;
    default:
      return 1;
  }
}

export function formatResearchStageHeadline(progress: ResearchProgressEvent): string {
  switch (progress.stage) {
    case "decomposing_queries":
      return "Đang phân tách câu hỏi nghiên cứu…";
    case "searching":
      return `Đang tìm kiếm (${progress.queriesDone}/${Math.max(progress.queriesTotal, 1)} truy vấn)…`;
    case "fetching": {
      const total = progress.urlsTotal > 0 ? progress.urlsTotal : progress.urlsFetched;
      return `Đang đọc ${total} trang (${progress.urlsFetched}/${total})…`;
    }
    case "indexing":
      return `Đang lập chỉ mục (${progress.chunksIndexed} đoạn)…`;
    case "synthesizing":
      return "Đang tổng hợp & đối chiếu chéo…";
    case "exporting":
      return "Đang xuất báo cáo…";
    case "completed":
      return "Nghiên cứu hoàn tất";
    default:
      return progress.message || "Đang nghiên cứu trên web…";
  }
}

export function ResearchProgressBanner({ progress }: ResearchProgressBannerProps) {
  if (!progress || progress.stage === "completed") return null;

  const currentRank = stageRank(progress.stage);
  const fetchCountLabel =
    progress.urlsTotal > 0 ? `đang đọc ${progress.urlsTotal} trang` : "đang đọc N trang";

  return (
    <div className="research-progress-banner" role="status" aria-live="polite">
      <div className="research-progress-top">
        <div className="research-progress-title">
          <span className="research-progress-spinner" aria-hidden="true" />
          <span>{formatResearchStageHeadline(progress)}</span>
        </div>
        {progress.message && (
          <span className="research-progress-detail">{progress.message}</span>
        )}
      </div>

      <div className="research-progress-steps">
        {STAGE_ORDER.map((step) => {
          const r = stageRank(step.key);
          const isActive =
            progress.stage === step.key ||
            (progress.stage === "decomposing_queries" && step.key === "searching") ||
            (progress.stage === "exporting" && step.key === "synthesizing");
          const isDone = currentRank > r;
          const label = step.key === "fetching" ? fetchCountLabel : step.label;
          return (
            <span
              key={step.key}
              className={`research-stage-pill${isActive ? " active" : isDone ? " done" : ""}`}
            >
              {isDone ? "✓ " : ""}
              {label}
            </span>
          );
        })}
      </div>
    </div>
  );
}

function GlobeFallbackIcon() {
  return (
    <svg
      width="13"
      height="13"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="12" cy="12" r="10" />
      <path d="M2 12h20" />
      <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
    </svg>
  );
}

function SourceFavicon({ faviconUrl, domain }: { faviconUrl: string | null; domain: string }) {
  const [failed, setFailed] = useState(false);

  if (!faviconUrl || failed) {
    return (
      <span className="research-source-favicon-fallback" title={domain}>
        <GlobeFallbackIcon />
      </span>
    );
  }

  return (
    <img
      src={faviconUrl}
      alt=""
      className="research-source-favicon"
      loading="lazy"
      onError={() => setFailed(true)}
    />
  );
}

export interface ResearchSourceCardsProps {
  sources: ResearchSourceCardDto[];
  workspaces?: KbWorkspaceProgressDto[];
  defaultWorkspaceId?: string;
  onSourceSaved?: (docId: string, workspaceId: string) => void;
  title?: string;
}

export default function ResearchSourceCards({
  sources,
  workspaces = [],
  defaultWorkspaceId = "default",
  onSourceSaved,
  title,
}: ResearchSourceCardsProps) {
  const [selectedWorkspaceId, setSelectedWorkspaceId] = useState<string>(defaultWorkspaceId);
  const [savingDocIds, setSavingDocIds] = useState<Record<string, boolean>>({});
  const [savedDocIds, setSavedDocIds] = useState<Record<string, boolean>>({});
  const [actionError, setActionError] = useState<string | null>(null);

  if (sources.length === 0) return null;

  const permanentWorkspaces = workspaces.filter((ws) => ws.id !== "ephemeral_research");
  const effectiveWorkspaceId =
    permanentWorkspaces.length > 0 &&
    !permanentWorkspaces.some((ws) => ws.id === selectedWorkspaceId) &&
    selectedWorkspaceId !== "default"
      ? permanentWorkspaces[0].id
      : selectedWorkspaceId;

  const handleOpenSourceUrl = async (url: string) => {
    setActionError(null);
    try {
      await openUrl(url);
    } catch (e) {
      setActionError(`Không thể mở liên kết: ${String(e)}`);
    }
  };

  const handleSaveToWorkspace = async (source: ResearchSourceCardDto) => {
    if (!source.docId || savingDocIds[source.docId]) return;
    setActionError(null);
    setSavingDocIds((prev) => ({ ...prev, [source.docId]: true }));
    try {
      const isUnfetchedSearchHit =
        source.url && (source.docId === source.url || /^https?:\/\//i.test(source.docId));
      if (isUnfetchedSearchHit) {
        const res = await api.researchWebReadUrls([source.url], true, effectiveWorkspaceId);
        if (res.documents.length > 0) {
          setSavedDocIds((prev) => ({ ...prev, [source.docId]: true }));
          onSourceSaved?.(source.docId, effectiveWorkspaceId);
        } else {
          const msg = res.errors[0]?.error ?? "Không thể đọc và lưu URL vào Workspace.";
          setActionError(`Lưu nguồn thất bại: ${msg}`);
        }
      } else {
        const ok = await api.kbSaveResearchSource(source.docId, effectiveWorkspaceId);
        if (ok) {
          setSavedDocIds((prev) => ({ ...prev, [source.docId]: true }));
          onSourceSaved?.(source.docId, effectiveWorkspaceId);
        } else {
          setActionError(`Không tìm thấy tài liệu ${source.docId} để lưu vào Workspace.`);
        }
      }
    } catch (e) {
      setActionError(`Lưu nguồn thất bại: ${String(e)}`);
    } finally {
      setSavingDocIds((prev) => ({ ...prev, [source.docId]: false }));
    }
  };

  return (
    <div className="research-sources-section">
      <div className="research-sources-header">
        <div className="research-sources-heading">
          <span>🌐 {title ?? `Nguồn nghiên cứu Web (${sources.length})`}</span>
        </div>

        {permanentWorkspaces.length > 0 && (
          <label className="research-workspace-picker">
            <span>Workspace đích:</span>
            <select
              className="research-workspace-select"
              value={effectiveWorkspaceId}
              onChange={(e) => setSelectedWorkspaceId(e.target.value)}
            >
              {!permanentWorkspaces.some((ws) => ws.id === "default") && (
                <option value="default">Mặc định (default)</option>
              )}
              {permanentWorkspaces.map((ws) => (
                <option key={ws.id} value={ws.id}>
                  {ws.name}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>

      <div className="research-sources-grid">
        {sources.map((src, idx) => {
          const isSaved = src.savedToWorkspace || Boolean(savedDocIds[src.docId]);
          const isSaving = Boolean(savingDocIds[src.docId]);
          const citationNo = src.citationIndex > 0 ? src.citationIndex : idx + 1;
          return (
            <article key={src.docId || src.url || idx} className="research-source-card">
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                <div className="research-source-head">
                  <div className="research-source-favicon-wrap">
                    <SourceFavicon faviconUrl={src.faviconUrl} domain={src.domain} />
                  </div>
                  <div className="research-source-title-col">
                    <div className="research-source-title-row">
                      <span className="research-source-index">{citationNo}</span>
                      <span className="research-source-domain">{src.domain || "web"}</span>
                    </div>
                    <div className="research-source-title" title={src.title}>
                      {src.title || src.domain || src.url}
                    </div>
                  </div>
                </div>

                {src.url && (
                  <a
                    href={src.url}
                    className="research-source-url"
                    title={src.url}
                    onClick={(e) => {
                      e.preventDefault();
                      void handleOpenSourceUrl(src.url);
                    }}
                  >
                    {src.url}
                  </a>
                )}

                {src.snippet && (
                  <div className="research-source-snippet" title={src.snippet}>
                    {src.snippet}
                  </div>
                )}
              </div>

              <div className="research-source-footer">
                <button
                  type="button"
                  className="research-open-btn"
                  onClick={() => void handleOpenSourceUrl(src.url)}
                  disabled={!src.url}
                >
                  Mở trang ↗
                </button>
                <button
                  type="button"
                  className={`research-save-btn${isSaved ? " saved" : " primary"}`}
                  disabled={isSaved || isSaving || !src.docId}
                  onClick={() => void handleSaveToWorkspace(src)}
                  title={
                    isSaved
                      ? "Nguồn đã được lưu vĩnh viễn vào Knowledge Workspace"
                      : "Lưu nguồn web này vĩnh viễn vào Knowledge Workspace"
                  }
                >
                  {isSaving
                    ? "Đang lưu…"
                    : isSaved
                      ? "✓ Đã lưu vào Workspace"
                      : "Lưu vào Workspace"}
                </button>
              </div>
            </article>
          );
        })}
      </div>

      {actionError && (
        <div className="alert-box" style={{ padding: "6px 10px", fontSize: 12 }}>
          {actionError}
        </div>
      )}
    </div>
  );
}
