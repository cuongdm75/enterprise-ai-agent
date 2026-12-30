import { Fragment, memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  ArtifactDto,
  ArtifactPreviewDto,
  DesignProjectRecord,
  DesignRevisionDiff,
  DesignRevisionRecord,
} from "../api";
import { useDialogA11y } from "../hooks/useDialogA11y";
import { badgeClassForKind, openArtifactExternal } from "../utils/artifacts";

export interface ArtifactPreviewPanelProps {
  artifacts: ArtifactDto[];
  selectedPath: string | null;
  onSelectPath: (filePath: string) => void;
  onClose: () => void;
  mode: "bubble" | "drawer";
  isEditing?: boolean;
  refreshToken?: string | number;
  onRequestEdit?: (artifact: ArtifactDto, instruction: string) => Promise<void>;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatShortTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString("vi-VN", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function kindMeta(kind: string): { icon: string; badgeClass: string } {
  const badgeClass = badgeClassForKind(kind);
  switch (kind) {
    case "document":
    case "markdown":
      return { icon: "📄", badgeClass };
    case "spreadsheet":
      return { icon: "📊", badgeClass };
    case "presentation":
      return { icon: "📽️", badgeClass };
    case "pdf":
      return { icon: "📕", badgeClass };
    case "cad":
      return { icon: "📐", badgeClass };
    case "vector":
    case "image":
    case "design":
      return { icon: "🎨", badgeClass };
    case "vfx":
      return { icon: "✨", badgeClass };
    case "subtitle":
    case "video":
      return { icon: "🎬", badgeClass };
    default:
      return { icon: "📁", badgeClass };
  }
}

function editSuggestionsForKind(kind: string): string[] {
  switch (kind) {
    case "spreadsheet":
      return [
        "Thêm cột VAT 10% và dòng Tổng cộng cuối bảng",
        "Định dạng lại tiêu đề cột rõ ràng hơn",
      ];
    case "document":
    case "markdown":
      return [
        "Bổ sung mục Tóm tắt điều hành ở đầu tài liệu",
        "Chuẩn hóa bảng số liệu và rà soát chính tả",
      ];
    case "presentation":
      return [
        "Rút gọn nội dung mỗi slide tối đa 4 gạch đầu dòng",
        "Thêm slide tổng kết và kế hoạch hành động",
      ];
    case "cad":
      return [
        "Kiểm tra lại layer và tổng hợp khối lượng chi tiết",
        "Bổ sung ghi chú kiểm tra bản vẽ theo tiêu chuẩn",
      ];
    case "vector":
    case "design":
      return [
        "Điều chỉnh bố cục để tránh tràn chữ ra ngoài khung",
        "Đồng bộ bảng màu thương hiệu chuẩn",
      ];
    default:
      return [
        "Rà soát và hoàn thiện nội dung chi tiết hơn",
        "Tóm tắt các điểm chính ở phần đầu",
      ];
  }
}

function renderInlineMarkdown(line: string): React.ReactNode[] {
  const parts = line.split(/(\*\*[^*]+\*\*|`[^`]+`)/g);
  return parts.map((part, i) => {
    if (part.startsWith("**") && part.endsWith("**") && part.length > 4) {
      return <strong key={i}>{part.slice(2, -2)}</strong>;
    }
    if (part.startsWith("`") && part.endsWith("`") && part.length > 2) {
      return <code key={i}>{part.slice(1, -1)}</code>;
    }
    return <Fragment key={i}>{part}</Fragment>;
  });
}

function SafeMarkdownView({ content }: { content: string }) {
  const lines = content.replace(/\r\n/g, "\n").split("\n");
  const blocks: React.ReactNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block
    if (line.trim().startsWith("```")) {
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trim().startsWith("```")) {
        codeLines.push(lines[i]);
        i += 1;
      }
      i += 1;
      blocks.push(
        <pre key={`code-${i}`} className="artifact-code-block">
          {codeLines.join("\n")}
        </pre>,
      );
      continue;
    }

    // Markdown pipe table
    if (
      line.trim().startsWith("|") &&
      i + 1 < lines.length &&
      /^\s*\|?[\s:-]+\|/.test(lines[i + 1])
    ) {
      const parseRow = (r: string) =>
        r
          .trim()
          .replace(/^\|/, "")
          .replace(/\|$/, "")
          .split("|")
          .map((c) => c.trim());
      const headers = parseRow(line);
      i += 2;
      const bodyRows: string[][] = [];
      while (i < lines.length && lines[i].trim().startsWith("|")) {
        bodyRows.push(parseRow(lines[i]));
        i += 1;
      }
      blocks.push(
        <div key={`tbl-${i}`} className="artifact-table-wrap">
          <table className="artifact-table">
            <thead>
              <tr>
                {headers.map((h, ci) => (
                  <th key={ci}>{renderInlineMarkdown(h)}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {bodyRows.map((row, ri) => (
                <tr key={ri}>
                  {headers.map((_, ci) => (
                    <td key={ci}>{renderInlineMarkdown(row[ci] ?? "")}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      continue;
    }

    // Headings
    const headingMatch = line.match(/^(#{1,4})\s+(.+)$/);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const text = headingMatch[2];
      if (level === 1) {
        blocks.push(<h2 key={`h-${i}`}>{renderInlineMarkdown(text)}</h2>);
      } else if (level === 2) {
        blocks.push(<h3 key={`h-${i}`}>{renderInlineMarkdown(text)}</h3>);
      } else {
        blocks.push(<h4 key={`h-${i}`}>{renderInlineMarkdown(text)}</h4>);
      }
      i += 1;
      continue;
    }

    // Bullet / numbered lists
    if (/^\s*([-*]|\d+\.)\s+/.test(line)) {
      const isOrdered = /^\s*\d+\./.test(line);
      const items: string[] = [];
      while (i < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*([-*]|\d+\.)\s+/, ""));
        i += 1;
      }
      blocks.push(
        isOrdered ? (
          <ol key={`ol-${i}`}>
            {items.map((it, idx) => (
              <li key={idx}>{renderInlineMarkdown(it)}</li>
            ))}
          </ol>
        ) : (
          <ul key={`ul-${i}`}>
            {items.map((it, idx) => (
              <li key={idx}>{renderInlineMarkdown(it)}</li>
            ))}
          </ul>
        ),
      );
      continue;
    }

    if (line.trim() === "") {
      i += 1;
      continue;
    }

    blocks.push(<p key={`p-${i}`}>{renderInlineMarkdown(line)}</p>);
    i += 1;
  }

  return <div className="artifact-md">{blocks}</div>;
}

function ArtifactPreviewPanel({
  artifacts,
  selectedPath,
  onSelectPath,
  onClose,
  mode,
  isEditing = false,
  refreshToken,
  onRequestEdit,
}: ArtifactPreviewPanelProps) {
  const [preview, setPreview] = useState<ArtifactPreviewDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [infoMsg, setInfoMsg] = useState<string | null>(null);
  const [showRawSource, setShowRawSource] = useState(false);
  const [editInstruction, setEditInstruction] = useState("");
  const [submittingEdit, setSubmittingEdit] = useState(false);
  const [exportingDocx, setExportingDocx] = useState(false);
  const [zoomImageUrl, setZoomImageUrl] = useState<string | null>(null);
  const [matchedProject, setMatchedProject] = useState<DesignProjectRecord | null>(null);
  const [revisions, setRevisions] = useState<DesignRevisionRecord[]>([]);
  const [selectedRevNo, setSelectedRevNo] = useState<number | null>(null);
  const [revisionDiff, setRevisionDiff] = useState<DesignRevisionDiff | null>(null);
  const [rollingBackRev, setRollingBackRev] = useState(false);
  const closeZoom = useCallback(() => setZoomImageUrl(null), []);
  const zoomDialogRef = useDialogA11y<HTMLDivElement>({
    open: Boolean(zoomImageUrl),
    onClose: closeZoom,
  });
  const drawerDialogRef = useDialogA11y<HTMLDivElement>({
    open: mode === "drawer" && !zoomImageUrl,
    onClose,
  });

  const reqIdRef = useRef(0);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const selectedArtifact = useMemo(() => {
    if (artifacts.length === 0) return null;
    if (selectedPath) {
      const found = artifacts.find((a) => a.filePath === selectedPath);
      if (found) return found;
    }
    return artifacts[0];
  }, [artifacts, selectedPath]);

  useEffect(() => {
    const filePath = selectedArtifact?.filePath;
    if (!filePath) {
      setMatchedProject(null);
      setRevisions([]);
      setSelectedRevNo(null);
      setRevisionDiff(null);
      return;
    }
    const normFile = filePath.replace(/\//g, "\\").toLowerCase();
    let cancelled = false;
    api
      .listDesignProjects()
      .then(async (projects) => {
        if (cancelled) return;
        const hit =
          projects.find((p) => {
            const normRoot = p.root_dir.replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
            return (
              normRoot.length > 0 &&
              (normFile === normRoot || normFile.startsWith(`${normRoot}\\`))
            );
          }) ?? null;
        setMatchedProject(hit);
        if (!hit) {
          setRevisions([]);
          setSelectedRevNo(null);
          setRevisionDiff(null);
          return;
        }
        const revs = await api.listProjectRevisions(hit.id);
        if (cancelled) return;
        setRevisions(revs);
        const activeRev =
          revs.find((r) => r.id === hit.active_revision_id)?.rev_no ??
          (revs.length > 0 ? revs[revs.length - 1].rev_no : null);
        setSelectedRevNo(activeRev);
      })
      .catch(() => {
        if (!cancelled) {
          setMatchedProject(null);
          setRevisions([]);
          setSelectedRevNo(null);
          setRevisionDiff(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [selectedArtifact?.filePath, refreshToken]);

  useEffect(() => {
    if (!matchedProject || selectedRevNo === null || revisions.length < 2) {
      setRevisionDiff(null);
      return;
    }
    const idx = revisions.findIndex((r) => r.rev_no === selectedRevNo);
    const prevRev = idx > 0 ? revisions[idx - 1] : null;
    if (!prevRev) {
      setRevisionDiff(null);
      return;
    }
    let cancelled = false;
    api
      .diffProjectRevisions(matchedProject.id, prevRev.rev_no, selectedRevNo)
      .then((diff) => {
        if (!cancelled) setRevisionDiff(diff);
      })
      .catch(() => {
        if (!cancelled) setRevisionDiff(null);
      });
    return () => {
      cancelled = true;
    };
  }, [matchedProject, revisions, selectedRevNo]);

  const loadPreview = useCallback(async (filePath: string) => {
    const reqId = ++reqIdRef.current;
    setLoading(true);
    setError(null);
    try {
      const res = await api.readArtifactPreview(filePath);
      if (!mountedRef.current || reqId !== reqIdRef.current) return;
      setPreview(res);
    } catch (e) {
      if (!mountedRef.current || reqId !== reqIdRef.current) return;
      setError(String(e));
      setPreview(null);
    } finally {
      if (mountedRef.current && reqId === reqIdRef.current) {
        setLoading(false);
      }
    }
  }, []);

  const handleRollbackRevision = useCallback(async () => {
    if (!matchedProject || selectedRevNo === null || rollingBackRev) return;
    setRollingBackRev(true);
    setError(null);
    setInfoMsg(null);
    try {
      const created = await api.rollbackProjectRevision(
        matchedProject.id,
        selectedRevNo,
      );
      const updatedRevs = await api.listProjectRevisions(matchedProject.id);
      if (!mountedRef.current) return;
      setRevisions(updatedRevs);
      setMatchedProject((prev) =>
        prev ? { ...prev, active_revision_id: created.id } : prev,
      );
      setSelectedRevNo(created.rev_no);
      setInfoMsg(
        `Đã khôi phục phiên bản v${selectedRevNo} thành bản mới v${created.rev_no} (không mất lịch sử).`,
      );
      if (selectedArtifact?.filePath) {
        void loadPreview(selectedArtifact.filePath);
      }
    } catch (e) {
      if (mountedRef.current) setError(String(e));
    } finally {
      if (mountedRef.current) setRollingBackRev(false);
    }
  }, [matchedProject, selectedRevNo, rollingBackRev, selectedArtifact?.filePath, loadPreview]);

  useEffect(() => {
    setZoomImageUrl(null);
    setPreview(null);
    if (selectedArtifact?.filePath) {
      setShowRawSource(false);
      void loadPreview(selectedArtifact.filePath);
    }
  }, [
    selectedArtifact?.filePath,
    selectedArtifact?.modifiedAt,
    refreshToken,
    loadPreview,
  ]);

  if (!selectedArtifact) {
    return null;
  }

  const meta = kindMeta(selectedArtifact.kind);
  const suggestions = editSuggestionsForKind(selectedArtifact.kind);

  const handleOpenExternal = async () => {
    setError(null);
    setInfoMsg(null);
    if (!selectedArtifact.exists) {
      setError(`Tệp "${selectedArtifact.name}" không còn tồn tại tại: ${selectedArtifact.filePath}`);
      return;
    }
    try {
      const appUsed = await openArtifactExternal(selectedArtifact.filePath);
      setInfoMsg(`Đang mở "${selectedArtifact.name}" bằng ${appUsed}.`);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleRevealFolder = async () => {
    setError(null);
    try {
      await api.revealArtifactInFolder(selectedArtifact.filePath);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleExportMarkdownToDocx = async () => {
    if (exportingDocx) return;
    setExportingDocx(true);
    setError(null);
    setInfoMsg(null);
    try {
      const exported = await api.exportMarkdownToDocx(selectedArtifact.filePath);
      setInfoMsg(
        `Đã xuất đầy đủ nội dung sang Word (.docx): ${exported.name} (${formatBytes(exported.sizeBytes)}).`
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setExportingDocx(false);
    }
  };

  const handleCopyContent = async () => {
    if (!preview?.textContent) return;
    try {
      await navigator.clipboard.writeText(preview.textContent);
      setInfoMsg("Đã sao chép nội dung artifact vào clipboard.");
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
      copyTimerRef.current = setTimeout(() => {
        if (mountedRef.current) setInfoMsg(null);
      }, 2000);
    } catch {
      setError("Không thể truy cập clipboard.");
    }
  };

  const handleSubmitEdit = async () => {
    const instr = editInstruction.trim();
    if (!instr || !onRequestEdit || submittingEdit) return;
    setSubmittingEdit(true);
    setError(null);
    setInfoMsg(null);
    try {
      await onRequestEdit(selectedArtifact, instr);
      setEditInstruction("");
      setInfoMsg("Đã gửi yêu cầu chỉnh sửa cho EAA...");
    } catch (e) {
      setError(String(e));
    } finally {
      setSubmittingEdit(false);
    }
  };

  const panelContent = (
    <div className={mode === "bubble" ? "artifact-bubble card" : "artifact-drawer"}>
      {/* Top Switcher when multiple artifacts exist */}
      {artifacts.length > 1 && (
        <div className="artifact-switcher">
          {artifacts.map((art) => {
            const active = art.filePath === selectedArtifact.filePath;
            const m = kindMeta(art.kind);
            return (
              <button
                key={art.filePath}
                type="button"
                className={`artifact-pill ${active ? "active" : ""}`}
                onClick={() => onSelectPath(art.filePath)}
                title={art.filePath}
              >
                <span className={`artifact-ext-badge ${m.badgeClass}`}>
                  {(art.extension || "FILE").toUpperCase()}
                </span>
                <span className="artifact-pill-name">{art.name}</span>
              </button>
            );
          })}
        </div>
      )}

      {/* Header */}
      <div className="artifact-header">
        <div className="artifact-header-top">
          <span className="artifact-header-icon" aria-hidden="true">
            {meta.icon}
          </span>
          <strong className="artifact-header-title" title={selectedArtifact.name}>
            {selectedArtifact.name}
          </strong>
          <div className="artifact-header-icon-actions">
            <button
              type="button"
              className="artifact-icon-btn"
              onClick={() => void loadPreview(selectedArtifact.filePath)}
              title="Tải lại bản xem trước"
              aria-label="Tải lại bản xem trước"
            >
              ↻
            </button>
            <button
              type="button"
              className="artifact-icon-btn"
              onClick={onClose}
              title="Đóng xem nhanh"
              aria-label="Đóng xem nhanh"
            >
              ✕
            </button>
          </div>
        </div>

        <div className="artifact-header-bottom">
          <div className="artifact-header-meta">
            <div className="artifact-header-badges">
              <span className={`artifact-ext-badge ${meta.badgeClass}`}>
                {(selectedArtifact.extension || "FILE").toUpperCase()}
              </span>
              <span className="badge primary">{selectedArtifact.appLabel}</span>
              {!selectedArtifact.exists && (
                <span className="badge danger">Tệp đã bị xóa</span>
              )}
            </div>
            <div className="artifact-submeta">
              <span>{formatBytes(selectedArtifact.sizeBytes)}</span>
              {selectedArtifact.modifiedAt && (
                <span>• Cập nhật {formatShortTime(selectedArtifact.modifiedAt)}</span>
              )}
              {selectedArtifact.producer && (
                <span>• Agent: @{selectedArtifact.producer}</span>
              )}
            </div>
          </div>

          <div className="artifact-header-actions">
            {selectedArtifact.kind === "markdown" && (
              <button
                type="button"
                className="artifact-action-btn"
                disabled={exportingDocx}
                onClick={() => void handleExportMarkdownToDocx()}
                title="Xuất toàn bộ nội dung Markdown (tiêu đề, danh sách, bảng, in đậm/nghiêng) sang tệp Word .docx"
              >
                {exportingDocx ? "Đang xuất..." : "Xuất Word (.docx)"}
              </button>
            )}
            <button
              type="button"
              className="primary artifact-action-btn"
              onClick={handleOpenExternal}
            >
              Mở bằng {selectedArtifact.appLabel}
            </button>
            <button
              type="button"
              className="artifact-action-btn"
              onClick={handleRevealFolder}
              title={selectedArtifact.filePath}
            >
              Thư mục
            </button>
          </div>
        </div>
      </div>

      {matchedProject && revisions.length > 0 && (
        <div
          className="artifact-revision-bar"
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 8,
            flexWrap: "wrap",
            padding: "7px 10px",
            borderBottom: "1px solid var(--border)",
            background: "var(--surface-alt)",
            fontSize: 12,
            flexShrink: 0,
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <span className="badge primary" style={{ fontSize: 11 }}>
              {matchedProject.title}
            </span>
            <label htmlFor="design-rev-select" style={{ color: "var(--muted)" }}>
              Phiên bản:
            </label>
            <select
              id="design-rev-select"
              value={selectedRevNo ?? ""}
              disabled={rollingBackRev}
              onChange={(e) => setSelectedRevNo(Number(e.target.value))}
              style={{
                padding: "3px 8px",
                borderRadius: "var(--radius-sm)",
                border: "1px solid var(--border-strong)",
                background: "var(--surface)",
                color: "var(--text)",
                fontSize: 12,
              }}
            >
              {revisions.map((rev) => (
                <option key={rev.id} value={rev.rev_no}>
                  v{rev.rev_no} — {rev.summary || rev.slug}
                  {rev.id === matchedProject.active_revision_id ? " (hiện tại)" : ""}
                </option>
              ))}
            </select>
            {revisionDiff?.summary && (
              <span
                className="badge"
                title={revisionDiff.summary}
                style={{
                  maxWidth: 260,
                  overflow: "hidden",
                  textOverflow: "ellipsis",
                  whiteSpace: "nowrap",
                  fontSize: 11,
                  background: "var(--primary-soft)",
                  color: "var(--primary)",
                }}
              >
                Δ v{revisionDiff.rev_a}→v{revisionDiff.rev_b}: {revisionDiff.summary}
              </span>
            )}
          </div>
          {selectedRevNo !== null &&
            revisions.find((r) => r.rev_no === selectedRevNo)?.id !==
              matchedProject.active_revision_id && (
              <button
                type="button"
                className="artifact-action-btn"
                disabled={rollingBackRev}
                onClick={() => void handleRollbackRevision()}
                title="Tạo phiên bản mới từ bản cũ này mà không xóa lịch sử"
                style={{ fontSize: 11.5, padding: "4px 10px" }}
              >
                {rollingBackRev ? "Đang khôi phục..." : "Khôi phục phiên bản này"}
              </button>
            )}
        </div>
      )}

      {infoMsg && (
        <div className="warn-box" style={{ fontSize: 12, padding: "7px 10px", flexShrink: 0 }}>
          {infoMsg}
        </div>
      )}
      {error && (
        <div className="alert-box" style={{ fontSize: 12, padding: "7px 10px", flexShrink: 0 }}>
          {error}
        </div>
      )}

      {/* Preview Body */}
      <div className="artifact-preview-body">
        {loading && !preview ? (
          <div style={{ color: "var(--muted)", fontSize: 13, padding: 16 }}>
            Đang đọc nội dung artifact...
          </div>
        ) : !preview ? (
          <div style={{ color: "var(--muted)", fontSize: 13, padding: 16 }}>
            Chưa có dữ liệu xem trước cho tệp này.
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            {preview.summaryNote && (
              <div className="artifact-summary-banner">{preview.summaryNote}</div>
            )}

            {/* Toggle raw source for markdown or SVG */}
            {(preview.previewKind === "markdown" ||
              preview.previewKind === "svg" ||
              preview.previewKind === "ooxml_text" ||
              preview.previewKind === "text") &&
              preview.textContent && (
                <div style={{ display: "flex", justifyContent: "flex-end", gap: 6 }}>
                  {(preview.previewKind === "markdown" || preview.previewKind === "svg") && (
                    <button
                      type="button"
                      style={{ padding: "3px 9px", fontSize: 11 }}
                      onClick={() => setShowRawSource((v) => !v)}
                    >
                      {showRawSource ? "Xem trực quan" : "Xem mã nguồn"}
                    </button>
                  )}
                  <button
                    type="button"
                    style={{ padding: "3px 9px", fontSize: 11 }}
                    onClick={handleCopyContent}
                  >
                    Sao chép nội dung
                  </button>
                </div>
              )}

            {/* Visual Verifier / SVG / Image Preview */}
            {preview.imageDataUrl && !showRawSource && (
              <div className="artifact-visual-box">
                <img
                  src={preview.imageDataUrl}
                  alt={selectedArtifact.name}
                  onClick={() => setZoomImageUrl(preview.imageDataUrl)}
                />
              </div>
            )}

            {/* Table Preview (CSV / TSV / XLSX) */}
            {preview.previewKind === "table" && preview.tableRows && preview.tableRows.length > 0 && (
              <div className="artifact-table-wrap">
                <table className="artifact-table">
                  <thead>
                    <tr>
                      <th style={{ width: 38 }}>#</th>
                      {preview.tableRows[0].map((cell, ci) => (
                        <th key={ci}>{cell || `Cột ${ci + 1}`}</th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {preview.tableRows.slice(1).map((row, ri) => (
                      <tr key={ri}>
                        <td style={{ color: "var(--muted)", fontSize: 11 }}>{ri + 1}</td>
                        {preview.tableRows![0].map((_, ci) => {
                          const val = row[ci] ?? "";
                          const isNumeric = /^-?[\d.,]+%?$/.test(val.trim());
                          return (
                            <td
                              key={ci}
                              style={isNumeric ? { textAlign: "right", fontVariantNumeric: "tabular-nums" } : undefined}
                            >
                              {val}
                            </td>
                          );
                        })}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}

            {/* Markdown Rendered */}
            {preview.previewKind === "markdown" && preview.textContent && !showRawSource && (
              <SafeMarkdownView content={preview.textContent} />
            )}

            {/* Raw / OOXML / CAD / PDF / Text fallback */}
            {preview.textContent &&
              (showRawSource ||
                preview.previewKind === "ooxml_text" ||
                preview.previewKind === "cad_summary" ||
                preview.previewKind === "pdf_info" ||
                preview.previewKind === "text") && (
                <pre className="artifact-text-pre">{preview.textContent}</pre>
              )}

            {preview.truncated && (
              <div style={{ fontSize: 11, color: "var(--muted)", fontStyle: "italic" }}>
                Nội dung dài đã được rút gọn ở mức 64 KB. Nhấn "Mở bằng {selectedArtifact.appLabel}" để xem đầy đủ.
              </div>
            )}
          </div>
        )}
      </div>

      {/* Bottom Edit-with-EAA Bar */}
      {onRequestEdit && (
        <div className="artifact-edit-bar">
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 6 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              Chỉnh sửa tiếp artifact này với EAA
            </span>
            {isEditing && (
              <span className="badge primary">EAA đang cập nhật...</span>
            )}
          </div>

          <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginBottom: 8 }}>
            {suggestions.map((sg) => (
              <button
                key={sg}
                type="button"
                className="artifact-suggest-chip"
                onClick={() => setEditInstruction(sg)}
              >
                + {sg}
              </button>
            ))}
          </div>

          <div style={{ display: "flex", gap: 8 }}>
            <input
              type="text"
              placeholder={`VD: Sửa ${selectedArtifact.name} — thêm bảng tổng hợp...`}
              value={editInstruction}
              disabled={isEditing || submittingEdit}
              onChange={(e) => setEditInstruction(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  void handleSubmitEdit();
                }
              }}
            />
            <button
              type="button"
              className="primary"
              disabled={!editInstruction.trim() || isEditing || submittingEdit}
              onClick={() => void handleSubmitEdit()}
              style={{ whiteSpace: "nowrap" }}
            >
              {submittingEdit || isEditing ? "Đang sửa..." : "Sửa với EAA"}
            </button>
          </div>
        </div>
      )}

      {zoomImageUrl && (
        <div
          className="palette-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="artifact-zoom-title"
          onClick={closeZoom}
        >
          <div
            ref={zoomDialogRef}
            className="palette-box"
            style={{ width: "min(860px, 95vw)" }}
            onClick={(e) => e.stopPropagation()}
          >
            <div style={{ display: "flex", justifyContent: "space-between", marginBottom: 8 }}>
              <strong id="artifact-zoom-title">{selectedArtifact.name}</strong>
              <button onClick={closeZoom}>Đóng</button>
            </div>
            <img
              src={zoomImageUrl}
              alt={selectedArtifact.name}
              style={{ width: "100%", borderRadius: 8 }}
            />
          </div>
        </div>
      )}
    </div>
  );

  if (mode === "drawer") {
    return (
      <div
        className="artifact-drawer-backdrop"
        role="dialog"
        aria-modal="true"
        aria-label={`Xem nhanh tài liệu ${selectedArtifact.name}`}
        onClick={onClose}
      >
        <div
          ref={drawerDialogRef}
          className="artifact-drawer-shell"
          onClick={(e) => e.stopPropagation()}
        >
          {panelContent}
        </div>
      </div>
    );
  }

  return panelContent;
}

export default memo(ArtifactPreviewPanel);
