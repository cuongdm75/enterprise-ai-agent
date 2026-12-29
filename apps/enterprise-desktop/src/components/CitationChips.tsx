import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, HybridCitationHit } from "../api";
import { reportNonFatalError } from "../utils/errorReport";

export interface CitationChipItem {
  id: string;
  fileName: string;
  filePath: string;
  structuralPath: string;
  appSource: string;
  heading?: string;
  content?: string;
  rrfScore?: number;
  sourceType?: string;
  sourceUrl?: string;
  domain?: string;
}

export function hybridHitToCitationChip(hit: HybridCitationHit): CitationChipItem {
  const isWeb = hit.source_type === "web_research" || Boolean(hit.source_url);
  return {
    id: hit.chunk_uid || `chunk-${hit.chunk_id}`,
    fileName: hit.file_name || hit.domain || hit.file_path.split(/[\\/]/).pop() || hit.doc_id,
    filePath: hit.source_url || hit.file_path,
    structuralPath: hit.structural_path || hit.heading || (isWeb && hit.domain ? hit.domain : ""),
    appSource: isWeb ? "web_research" : hit.app_source || "kb",
    heading: hit.heading || undefined,
    content: hit.content || undefined,
    rrfScore: hit.rrf_score,
    sourceType: hit.source_type,
    sourceUrl: hit.source_url ?? undefined,
    domain: hit.domain ?? undefined,
  };
}

export function formatAppSourceLabel(appSource: string): string {
  const norm = appSource.trim().toLowerCase();
  switch (norm) {
    case "web_research":
    case "web":
      return "Web";
    case "wordcraft-cli":
    case "word":
      return "WordCraft";
    case "gridcraft-cli":
    case "grid":
      return "GridCraft";
    case "pdfcraft-cli":
    case "pdf":
      return "PDFCraft";
    case "deckcraft-cli":
    case "deck":
      return "DeckCraft";
    case "markdown":
    case "md":
      return "Markdown";
    case "plaintext":
    case "txt":
      return "Text";
    default:
      return appSource || "KB";
  }
}

export function appSourceToneClass(appSource: string): string {
  const norm = appSource.trim().toLowerCase();
  if (norm === "web_research" || norm === "web") return "kb-app-web";
  if (norm.includes("word")) return "kb-app-word";
  if (norm.includes("grid")) return "kb-app-grid";
  if (norm.includes("pdf")) return "kb-app-pdf";
  if (norm.includes("deck")) return "kb-app-deck";
  return "kb-app-generic";
}

/**
 * Parse a legacy or formatted citation string from `detail.citations`
 * into a structured CitationChipItem so chat messages always display
 * interactive chips even for older sessions.
 */
export function parseCitationString(raw: string, index: number): CitationChipItem {
  const trimmed = raw.trim();
  // Try JSON first in case runtime serializes structured citation strings
  if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
    try {
      const obj = JSON.parse(trimmed) as Record<string, unknown>;
      const sourceUrl = obj.source_url
        ? String(obj.source_url)
        : obj.sourceUrl
          ? String(obj.sourceUrl)
          : obj.url
            ? String(obj.url)
            : undefined;
      const domain = obj.domain ? String(obj.domain) : undefined;
      const sourceType = obj.source_type
        ? String(obj.source_type)
        : obj.sourceType
          ? String(obj.sourceType)
          : sourceUrl
            ? "web_research"
            : undefined;
      const filePath = String(obj.file_path ?? obj.filePath ?? sourceUrl ?? "");
      const fileName =
        String(obj.file_name ?? obj.fileName ?? obj.title ?? "") ||
        domain ||
        filePath.split(/[\\/]/).pop() ||
        `Source #${index + 1}`;
      return {
        id: String(obj.chunk_id ?? obj.id ?? `cit-${index}`),
        fileName,
        filePath,
        structuralPath: String(
          obj.structural_path ?? obj.structuralPath ?? obj.heading ?? domain ?? "",
        ),
        appSource: sourceUrl ? "web_research" : String(obj.app_source ?? obj.appSource ?? "kb"),
        heading: obj.heading ? String(obj.heading) : undefined,
        content: obj.content ? String(obj.content) : undefined,
        rrfScore:
          typeof obj.rrf_score === "number"
            ? obj.rrf_score
            : typeof obj.rrfScore === "number"
              ? obj.rrfScore
              : undefined,
        sourceType,
        sourceUrl,
        domain,
      };
    } catch (err) {
      reportNonFatalError("CitationChips.parseCitationJson", err);
      // fall through to text parsing
    }
  }

  // Format: "[app_source] file_path > structural_path" or "file_path > heading"
  let appSource = "kb";
  let rest = trimmed;
  const bracketMatch = rest.match(/^\[([^\]]+)\]\s*(.+)$/);
  if (bracketMatch) {
    appSource = bracketMatch[1].trim();
    rest = bracketMatch[2].trim();
  }

  const arrowIdx = rest.indexOf(" > ");
  let filePath = rest;
  let structuralPath = "";
  if (arrowIdx >= 0) {
    filePath = rest.slice(0, arrowIdx).trim();
    structuralPath = rest.slice(arrowIdx + 3).trim();
  } else {
    const hashIdx = rest.indexOf("#");
    if (hashIdx > 0) {
      filePath = rest.slice(0, hashIdx).trim();
      structuralPath = rest.slice(hashIdx + 1).trim();
    }
  }

  const isHttpUrl = /^https?:\/\//i.test(filePath);
  let domain: string | undefined;
  if (isHttpUrl) {
    try {
      domain = new URL(filePath).hostname;
    } catch {
      domain = undefined;
    }
    appSource = "web_research";
  }

  const fileName = isHttpUrl
    ? structuralPath || domain || filePath
    : filePath.split(/[\\/]/).pop() || filePath || `Source #${index + 1}`;
  if (appSource === "kb") {
    const lower = fileName.toLowerCase();
    if (lower.endsWith(".docx") || lower.endsWith(".doc")) appSource = "wordcraft-cli";
    else if (lower.endsWith(".xlsx") || lower.endsWith(".xls") || lower.endsWith(".csv"))
      appSource = "gridcraft-cli";
    else if (lower.endsWith(".pdf")) appSource = "pdfcraft-cli";
    else if (lower.endsWith(".pptx") || lower.endsWith(".ppt")) appSource = "deckcraft-cli";
    else if (lower.endsWith(".md")) appSource = "markdown";
  }

  return {
    id: `cit-str-${index}-${fileName}`,
    fileName,
    filePath,
    structuralPath: isHttpUrl ? domain || structuralPath : structuralPath,
    appSource,
    sourceType: isHttpUrl ? "web_research" : undefined,
    sourceUrl: isHttpUrl ? filePath : undefined,
    domain,
  };
}

export interface CitationChipsProps {
  citations: CitationChipItem[];
  title?: string;
  compact?: boolean;
}

export default function CitationChips({
  citations,
  title,
  compact = false,
}: CitationChipsProps) {
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  if (citations.length === 0) return null;

  const selected = citations.find((c) => c.id === selectedId) ?? null;

  const handleOpenUrl = async (url: string) => {
    setActionError(null);
    try {
      await openUrl(url);
    } catch (e) {
      setActionError(String(e));
    }
  };

  const handleOpenFile = async (filePath: string) => {
    setActionError(null);
    try {
      await api.openFileInCraft(filePath);
    } catch (e) {
      setActionError(String(e));
    }
  };

  const handleRevealFile = async (filePath: string) => {
    setActionError(null);
    try {
      await api.revealArtifactInFolder(filePath);
    } catch (e) {
      setActionError(String(e));
    }
  };

  return (
    <div className={`citation-strip${compact ? " compact" : ""}`}>
      {title && <div className="citation-strip-title">{title}</div>}
      <div className="citation-chips-row">
        {citations.map((cit, idx) => {
          const isActive = selectedId === cit.id;
          const appLabel = formatAppSourceLabel(cit.appSource);
          return (
            <button
              key={cit.id}
              type="button"
              className={`citation-chip${isActive ? " active" : ""}`}
              onClick={() => setSelectedId((prev) => (prev === cit.id ? null : cit.id))}
              title={`${cit.filePath}${cit.structuralPath ? ` • ${cit.structuralPath}` : ""}`}
            >
              <span className="citation-chip-index">{idx + 1}</span>
              <span className={`citation-app-badge ${appSourceToneClass(cit.appSource)}`}>
                {appLabel}
              </span>
              <span className="citation-chip-file">{cit.fileName}</span>
              {cit.structuralPath && (
                <span className="citation-chip-path">• {cit.structuralPath}</span>
              )}
            </button>
          );
        })}
      </div>

      {selected && (
        <div className="citation-inspector-card">
          <div className="citation-inspector-head">
            <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap", minWidth: 0 }}>
              <span className={`citation-app-badge ${appSourceToneClass(selected.appSource)}`}>
                {formatAppSourceLabel(selected.appSource)}
              </span>
              <strong style={{ fontSize: 13 }}>{selected.fileName}</strong>
              {selected.structuralPath && (
                <span className="badge primary">{selected.structuralPath}</span>
              )}
              {typeof selected.rrfScore === "number" && (
                <span className="badge" title="Reciprocal Rank Fusion score">
                  RRF {selected.rrfScore.toFixed(4)}
                </span>
              )}
            </div>
            <button
              type="button"
              className="citation-close-btn"
              onClick={() => setSelectedId(null)}
              aria-label="Đóng chi tiết trích dẫn"
            >
              ×
            </button>
          </div>

          {(selected.sourceUrl || selected.filePath) && (
            <div className="citation-inspector-filepath">
              {selected.sourceUrl ? (
                <>
                  <a
                    href={selected.sourceUrl}
                    onClick={(e) => {
                      e.preventDefault();
                      void handleOpenUrl(selected.sourceUrl!);
                    }}
                    style={{ color: "var(--primary)", textDecoration: "underline", wordBreak: "break-all" }}
                  >
                    {selected.sourceUrl}
                  </a>
                  <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
                    <button
                      type="button"
                      style={{ padding: "3px 8px", fontSize: 11.5 }}
                      onClick={() => void handleOpenUrl(selected.sourceUrl!)}
                    >
                      Mở liên kết ↗
                    </button>
                  </div>
                </>
              ) : (
                <>
                  <code>{selected.filePath}</code>
                  <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
                    <button
                      type="button"
                      style={{ padding: "3px 8px", fontSize: 11.5 }}
                      onClick={() => void handleOpenFile(selected.filePath)}
                    >
                      Mở tệp ↗
                    </button>
                    <button
                      type="button"
                      style={{ padding: "3px 8px", fontSize: 11.5 }}
                      onClick={() => void handleRevealFile(selected.filePath)}
                    >
                      Mở thư mục
                    </button>
                  </div>
                </>
              )}
            </div>
          )}

          {selected.heading && selected.heading !== selected.structuralPath && (
            <div style={{ fontSize: 12, color: "var(--muted)", marginBottom: 4 }}>
              Mục: <strong>{selected.heading}</strong>
            </div>
          )}

          {selected.content ? (
            <div className="citation-inspector-snippet">{selected.content}</div>
          ) : (
            <div style={{ fontSize: 12, color: "var(--muted)", fontStyle: "italic" }}>
              Không có đoạn trích nội dung chi tiết cho trích dẫn này.
            </div>
          )}

          {actionError && (
            <div className="alert-box" style={{ marginTop: 8, padding: "6px 10px", fontSize: 12 }}>
              {actionError}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
