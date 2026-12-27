import { openPath } from "@tauri-apps/plugin-opener";
import { api, ArtifactDto, SnapshotRecord } from "../api";

export interface ArtCraftAppInfo {
  id: string;
  displayName: string;
  cliBinary: string;
  category: "office" | "engineering" | "creative" | "utility" | "communication";
  extensions: string[];
  subtitle?: string;
  mcpCapable?: boolean;
}

export const ARTCRAFT_APPS: ArtCraftAppInfo[] = [
  { id: "word", displayName: "WordCraft", cliBinary: "wordcraft-cli", category: "office", extensions: ["docx", "doc", "odt", "rtf", "md"] },
  { id: "grid", displayName: "GridCraft", cliBinary: "gridcraft-cli", category: "office", extensions: ["xlsx", "xls", "ods", "csv", "tsv"] },
  { id: "deck", displayName: "DeckCraft", cliBinary: "deckcraft-cli", category: "office", extensions: ["pptx", "ppt", "odp", "deckcraft"] },
  { id: "pdf", displayName: "PdfCraft", cliBinary: "pdfcraft-cli", category: "office", extensions: ["pdf", "pdf.txt"] },
  { id: "mail", displayName: "MailCraft", cliBinary: "mailcraft-cli", category: "office", extensions: ["eml", "msg"] },
  { id: "note", displayName: "NoteCraft", cliBinary: "notecraft-cli", category: "office", extensions: ["note", "notecraft"] },
  { id: "cad", displayName: "CADCraft", cliBinary: "cadcraft-cli", category: "engineering", extensions: ["dwg", "dxf", "dwg.txt"] },
  { id: "solid", displayName: "SolidCraft", cliBinary: "solidcraft-cli", category: "engineering", extensions: ["step", "stp", "stl", "model.txt"] },
  { id: "photo", displayName: "PhotoCraft", cliBinary: "photocraft-cli", category: "creative", extensions: ["png", "jpg", "jpeg", "webp", "gif"] },
  { id: "vector", displayName: "VectorCraft", cliBinary: "vectorcraft-cli", category: "creative", extensions: ["svg", "ai", "eps"] },
  { id: "fig", displayName: "FigCraft", cliBinary: "figcraft-cli", category: "creative", extensions: ["fig", "figcraft"] },
  { id: "film", displayName: "FilmCraft", cliBinary: "filmcraft-cli", category: "creative", extensions: ["fcproj", "srt", "vtt", "mp4", "mov", "mkv", "webm", "avi", "m4v"] },
  { id: "effect", displayName: "EffectCraft", cliBinary: "effectcraft-cli", category: "creative", extensions: ["ecproj", "ecprojx", "ectemplate", "aep", "aepx", "lottie"] },
  { id: "skylark", displayName: "Skylark", cliBinary: "Skylark.exe", category: "utility", extensions: [], subtitle: "GPUI File Explorer & Multi-Cloud Sync (Arke + DriveCraft)", mcpCapable: false },
  { id: "zalo", displayName: "Zalo Lite", cliBinary: "ctdozlite", category: "communication", extensions: [], subtitle: "Zalo PC Native Client • MCP (--mcp)", mcpCapable: true },
];

export function classifyArtifactPath(filePath: string): {
  extension: string;
  kind: ArtifactDto["kind"];
  appLabel: string;
} {
  const name = filePath.split(/[\\/]/).pop() ?? filePath;
  const lower = name.toLowerCase();

  if (lower.endsWith(".dwg.txt")) return { extension: "dwg.txt", kind: "cad", appLabel: "CADCraft" };
  if (lower.endsWith(".model.txt")) return { extension: "model.txt", kind: "cad", appLabel: "SolidCraft" };
  if (lower.endsWith(".pdf.txt")) return { extension: "pdf.txt", kind: "pdf", appLabel: "PdfCraft" };

  const ext = name.includes(".") ? name.split(".").pop()!.toLowerCase() : "";
  switch (ext) {
    case "docx":
    case "doc":
    case "odt":
    case "rtf":
      return { extension: ext, kind: "document", appLabel: "WordCraft" };
    case "xlsx":
    case "xlsm":
    case "xlsb":
    case "xls":
    case "ods":
    case "csv":
    case "tsv":
      return { extension: ext, kind: "spreadsheet", appLabel: "GridCraft" };
    case "pptx":
    case "ppt":
    case "odp":
    case "deckcraft":
      return { extension: ext, kind: "presentation", appLabel: "DeckCraft" };
    case "pdf":
      return { extension: ext, kind: "pdf", appLabel: "PdfCraft" };
    case "dwg":
    case "dxf":
      return { extension: ext, kind: "cad", appLabel: "CADCraft" };
    case "step":
    case "stp":
    case "stl":
      return { extension: ext, kind: "cad", appLabel: "SolidCraft" };
    case "svg":
      return { extension: ext, kind: "vector", appLabel: "VectorCraft" };
    case "png":
    case "jpg":
    case "jpeg":
    case "webp":
    case "gif":
      return { extension: ext, kind: "image", appLabel: "PhotoCraft" };
    case "srt":
    case "vtt":
      return { extension: ext, kind: "subtitle", appLabel: "FilmCraft" };
    case "mp4":
    case "mov":
    case "mkv":
    case "webm":
    case "avi":
    case "m4v":
    case "fcproj":
      return { extension: ext, kind: "video", appLabel: "FilmCraft" };
    case "ecproj":
    case "ecprojx":
    case "ectemplate":
    case "aep":
    case "aepx":
    case "lottie":
      return { extension: ext, kind: "vfx", appLabel: "EffectCraft" };
    case "fig":
    case "figcraft":
      return { extension: ext, kind: "design", appLabel: "FigCraft" };
    case "eml":
    case "msg":
      return { extension: ext, kind: "file", appLabel: "MailCraft" };
    case "note":
    case "notecraft":
      return { extension: ext, kind: "markdown", appLabel: "NoteCraft" };
    case "md":
    case "markdown":
      return { extension: ext, kind: "markdown", appLabel: "WordCraft" };
    case "txt":
    case "json":
    case "toml":
    case "yaml":
    case "yml":
    case "xml":
    case "html":
    case "css":
    case "js":
    case "ts":
      return { extension: ext, kind: "text", appLabel: "Tài liệu" };
    default:
      return { extension: ext, kind: "file", appLabel: "Tệp kết quả" };
  }
}

export function badgeClassForKind(kind: string): string {
  switch (kind) {
    case "document":
    case "markdown":
      return "kind-doc";
    case "spreadsheet":
      return "kind-sheet";
    case "presentation":
      return "kind-deck";
    case "pdf":
      return "kind-pdf";
    case "cad":
      return "kind-cad";
    case "vector":
    case "image":
    case "design":
    case "vfx":
      return "kind-art";
    case "subtitle":
    case "video":
      return "kind-film";
    default:
      return "kind-file";
  }
}

export function fallbackArtifactsFromSnapshots(
  snapshots: SnapshotRecord[] | undefined,
  jobId: string | null,
): ArtifactDto[] {
  const seen = new Set<string>();
  const out: ArtifactDto[] = [];
  for (const s of snapshots ?? []) {
    if (/[\\/]\.previews(?:[\\/]|$)/.test(s.file_path) || seen.has(s.file_path)) continue;
    seen.add(s.file_path);
    const name = s.file_path.split(/[\\/]/).pop() ?? s.file_path;
    const meta = classifyArtifactPath(s.file_path);
    out.push({
      id: s.id,
      name,
      filePath: s.file_path,
      extension: meta.extension,
      kind: meta.kind,
      appLabel: meta.appLabel,
      sizeBytes: 0,
      modifiedAt: s.created_at,
      exists: true,
      previewImageUrl: null,
      jobId,
      producer: null,
    });
  }
  return out;
}

export function fallbackArtifactsFromPaths(
  entries: Array<{ filePath: string; id: string; producer: string | null }>,
  jobId: string | null,
  modifiedAt: string,
): ArtifactDto[] {
  const seen = new Set<string>();
  const out: ArtifactDto[] = [];
  for (const item of entries) {
    if (seen.has(item.filePath)) continue;
    seen.add(item.filePath);
    const name = item.filePath.split(/[\\/]/).pop() ?? item.filePath;
    const meta = classifyArtifactPath(item.filePath);
    out.push({
      id: item.id,
      name,
      filePath: item.filePath,
      extension: meta.extension,
      kind: meta.kind,
      appLabel: meta.appLabel,
      sizeBytes: 0,
      modifiedAt,
      exists: true,
      previewImageUrl: null,
      jobId,
      producer: item.producer,
    });
  }
  return out;
}

export async function openArtifactExternal(filePath: string): Promise<string> {
  try {
    return await api.openFileInCraft(filePath);
  } catch (craftErr) {
    try {
      await openPath(filePath);
      return "Hệ thống mặc định";
    } catch (osErr) {
      throw new Error(
        `Không thể mở tệp "${filePath}": ${String(craftErr)} / ${String(osErr)}`,
      );
    }
  }
}
