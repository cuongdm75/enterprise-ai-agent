import { SkillFrontmatter } from "../api";

export const QUICK_TOOLS = [
  "read_file",
  "write_file",
  "edit_file",
  "knowledge_search",
  "file__inspect",
  "file__read_chunk",
  "doc__*",
  "word__*",
  "grid__*",
  "deck__*",
  "pdf__*",
  "mail__*",
  "note__*",
  "cad__*",
  "solid__*",
  "photo__*",
  "vector__*",
  "fig__*",
  "film__*",
];

export const DEFAULT_BODY_TEMPLATE = `## Mục tiêu
Mô tả ngắn gọn mục tiêu và phạm vi áp dụng của Skill này.

## Quy trình thực hiện
1. Đọc và phân tích yêu cầu đầu vào.
2. Tra cứu ngữ cảnh / tài liệu liên quan nếu cần.
3. Thực thi công cụ phù hợp và kiểm tra chất lượng đầu ra.

## Ràng buộc & Đầu ra
- Đảm bảo chính xác dữ liệu, định dạng rõ ràng và trích dẫn nguồn đầy đủ.
`;

export function createEmptyFrontmatter(): SkillFrontmatter {
  return {
    name: "new-enterprise-skill",
    description: "Mô tả ngắn gọn khi nào Agent nên kích hoạt và sử dụng Skill này.",
    allowedTools: ["read_file", "knowledge_search"],
    tags: ["enterprise"],
    model: null,
    argumentHint: null,
    userInvocable: true,
    disableModelInvocation: false,
    version: "1.0.0",
    enabled: true,
  };
}

export function cloneFrontmatter(fm: SkillFrontmatter): SkillFrontmatter {
  return {
    ...fm,
    allowedTools: [...(fm.allowedTools ?? [])],
    tags: [...(fm.tags ?? [])],
    extra: fm.extra ? { ...fm.extra } : undefined,
  };
}

export function toKebabSlug(value: string): string {
  return value
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/đ/g, "d")
    .replace(/Đ/g, "d")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

export function isValidKebabCase(value: string): boolean {
  return /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(value.trim());
}

export function parseCsvList(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter((s, idx, arr) => s.length > 0 && arr.indexOf(s) === idx);
}

function stripInlineYamlComment(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.startsWith('"') || trimmed.startsWith("'")) {
    return trimmed;
  }
  const hashIdx = trimmed.indexOf(" #");
  if (hashIdx >= 0) {
    return trimmed.slice(0, hashIdx).trim();
  }
  return trimmed;
}

function unquoteYamlScalar(raw: string): string {
  const trimmed = stripInlineYamlComment(raw);
  if (trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"')) {
    try {
      return JSON.parse(trimmed);
    } catch {
      return trimmed.slice(1, -1).replace(/\\"/g, '"').replace(/\\\\/g, "\\");
    }
  }
  if (trimmed.length >= 2 && trimmed.startsWith("'") && trimmed.endsWith("'")) {
    return trimmed.slice(1, -1).replace(/''/g, "'");
  }
  return trimmed;
}

function formatYamlScalar(value: string): string {
  if (value === "") return '""';
  const needsQuotes =
    /^[\s\-?:,\[\]{}#&*!|>'"%@`]/.test(value) ||
    /\s$/.test(value) ||
    /:\s|#|[\r\n]/.test(value) ||
    /^(true|false|null|~)$/i.test(value);
  if (needsQuotes) {
    return JSON.stringify(value);
  }
  return value;
}

function parseYamlArrayOrCsv(raw: string): string[] {
  const trimmed = stripInlineYamlComment(raw);
  if (!trimmed || trimmed === "[]") return [];
  if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
    const inner = trimmed.slice(1, -1).trim();
    if (!inner) return [];
    const items: string[] = [];
    let current = "";
    let quote: '"' | "'" | null = null;
    for (let i = 0; i < inner.length; i++) {
      const ch = inner[i];
      if (quote) {
        if (ch === "\\" && quote === '"' && i + 1 < inner.length) {
          current += ch + inner[i + 1];
          i++;
          continue;
        }
        if (ch === quote) {
          quote = null;
        }
        current += ch;
      } else if (ch === '"' || ch === "'") {
        quote = ch;
        current += ch;
      } else if (ch === ",") {
        const cleaned = unquoteYamlScalar(current);
        if (cleaned) items.push(cleaned);
        current = "";
      } else {
        current += ch;
      }
    }
    const last = unquoteYamlScalar(current);
    if (last) items.push(last);
    return items;
  }
  return trimmed
    .split(",")
    .map((s) => unquoteYamlScalar(s))
    .filter((s) => s.length > 0);
}

function parseBoolean(raw: string, fallback: boolean): boolean {
  const normalized = unquoteYamlScalar(raw).toLowerCase();
  if (normalized === "true" || normalized === "yes" || normalized === "1") return true;
  if (normalized === "false" || normalized === "no" || normalized === "0") return false;
  return fallback;
}

export function serializeSkillMarkdown(fm: SkillFrontmatter, body: string): string {
  const lines: string[] = ["---"];
  lines.push(`name: ${formatYamlScalar(fm.name.trim())}`);
  lines.push(`description: ${formatYamlScalar(fm.description.trim())}`);
  if (fm.allowedTools && fm.allowedTools.length > 0) {
    lines.push(
      `allowed-tools: [${fm.allowedTools.map((t) => formatYamlScalar(t.trim())).filter(Boolean).join(", ")}]`,
    );
  }
  if (fm.tags && fm.tags.length > 0) {
    lines.push(
      `tags: [${fm.tags.map((t) => formatYamlScalar(t.trim())).filter(Boolean).join(", ")}]`,
    );
  }
  if (fm.model && fm.model.trim()) {
    lines.push(`model: ${formatYamlScalar(fm.model.trim())}`);
  }
  if (fm.argumentHint && fm.argumentHint.trim()) {
    lines.push(`argument-hint: ${formatYamlScalar(fm.argumentHint.trim())}`);
  }
  lines.push(`user-invocable: ${fm.userInvocable ? "true" : "false"}`);
  lines.push(`disable-model-invocation: ${fm.disableModelInvocation ? "true" : "false"}`);
  lines.push(`version: ${formatYamlScalar((fm.version || "1.0.0").trim())}`);
  lines.push(`enabled: ${fm.enabled ? "true" : "false"}`);

  if (fm.extra) {
    for (const [k, v] of Object.entries(fm.extra)) {
      if (v === undefined) continue;
      if (Array.isArray(v)) {
        lines.push(`${k}: [${v.map((item) => formatYamlScalar(String(item))).join(", ")}]`);
      } else if (typeof v === "boolean" || typeof v === "number") {
        lines.push(`${k}: ${String(v)}`);
      } else if (v === null) {
        lines.push(`${k}: null`);
      } else {
        lines.push(`${k}: ${formatYamlScalar(String(v))}`);
      }
    }
  }

  lines.push("---");
  const cleanBody = body.replace(/\r\n/g, "\n").replace(/^\n+/, "");
  return cleanBody ? `${lines.join("\n")}\n\n${cleanBody}` : `${lines.join("\n")}\n`;
}

export interface ParsedValidationResult {
  valid: boolean;
  errors: string[];
  warnings: string[];
  parsed?: {
    frontmatter: SkillFrontmatter;
    body: string;
  };
}

export function parseAndValidateSkillMarkdown(rawInput: string): ParsedValidationResult {
  const normalized = rawInput.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  const errors: string[] = [];
  const warnings: string[] = [];

  if (lines.length === 0 || lines[0].trim() !== "---") {
    errors.push("Thiếu dấu mở đầu YAML frontmatter `---` ở dòng đầu tiên.");
    return { valid: false, errors, warnings };
  }

  let closingIdx = -1;
  for (let i = 1; i < lines.length; i++) {
    if (lines[i].trim() === "---") {
      closingIdx = i;
      break;
    }
  }

  if (closingIdx === -1) {
    errors.push("Thiếu dấu đóng YAML frontmatter `---`.");
    return { valid: false, errors, warnings };
  }

  const fmLines = lines.slice(1, closingIdx);
  const body = lines
    .slice(closingIdx + 1)
    .join("\n")
    .replace(/^\n+/, "");

  const fm: SkillFrontmatter = {
    name: "",
    description: "",
    allowedTools: [],
    tags: [],
    model: null,
    argumentHint: null,
    userInvocable: true,
    disableModelInvocation: false,
    version: "1.0.0",
    enabled: true,
  };
  const extra: Record<string, unknown> = {};

  let i = 0;
  while (i < fmLines.length) {
    const line = fmLines[i];
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) {
      i++;
      continue;
    }

    const colonIdx = line.indexOf(":");
    if (colonIdx <= 0) {
      errors.push(`Dòng frontmatter không hợp lệ (thiếu dấu ':'): "${trimmed}"`);
      i++;
      continue;
    }

    const rawKey = line.slice(0, colonIdx).trim();
    const rawVal = line.slice(colonIdx + 1).trim();
    let val = rawVal;
    let listItems: string[] | null = null;

    if (rawVal === "" || rawVal === "|" || rawVal === ">") {
      if (rawVal === "|" || rawVal === ">") {
        const blockLines: string[] = [];
        let j = i + 1;
        while (j < fmLines.length && (/^\s+/.test(fmLines[j]) || fmLines[j].trim() === "")) {
          blockLines.push(fmLines[j].replace(/^\s{2}/, ""));
          j++;
        }
        val = blockLines.join(rawVal === "|" ? "\n" : " ").trim();
        i = j;
      } else {
        const collected: string[] = [];
        let j = i + 1;
        while (j < fmLines.length) {
          const nextTrimmed = fmLines[j].trim();
          if (nextTrimmed.startsWith("- ")) {
            collected.push(unquoteYamlScalar(nextTrimmed.slice(2)));
            j++;
          } else if (!nextTrimmed || nextTrimmed.startsWith("#")) {
            j++;
          } else {
            break;
          }
        }
        if (collected.length > 0) {
          listItems = collected;
          i = j;
        } else {
          i++;
        }
      }
    } else {
      i++;
    }

    const canonical = rawKey.toLowerCase().replace(/[_-]/g, "");
    switch (canonical) {
      case "name":
        fm.name = unquoteYamlScalar(val);
        break;
      case "description":
        fm.description = unquoteYamlScalar(val);
        break;
      case "allowedtools":
        fm.allowedTools = listItems ?? parseYamlArrayOrCsv(val);
        break;
      case "tags":
        fm.tags = listItems ?? parseYamlArrayOrCsv(val);
        break;
      case "model": {
        const s = unquoteYamlScalar(val);
        fm.model = !s || s === "null" || s === "~" ? null : s;
        break;
      }
      case "argumenthint": {
        const s = unquoteYamlScalar(val);
        fm.argumentHint = !s || s === "null" || s === "~" ? null : s;
        break;
      }
      case "userinvocable":
        fm.userInvocable = parseBoolean(val, true);
        break;
      case "disablemodelinvocation":
        fm.disableModelInvocation = parseBoolean(val, false);
        break;
      case "version":
        fm.version = unquoteYamlScalar(val) || "1.0.0";
        break;
      case "enabled":
        fm.enabled = parseBoolean(val, true);
        break;
      default:
        extra[rawKey] = listItems ?? unquoteYamlScalar(val);
        break;
    }
  }

  if (Object.keys(extra).length > 0) {
    fm.extra = extra;
  }

  if (!fm.name.trim()) {
    errors.push("Trường bắt buộc `name` trong frontmatter đang trống.");
  } else if (!isValidKebabCase(fm.name)) {
    warnings.push("`name` nên dùng định dạng kebab-case chữ thường (vd: `bao-cao-tai-chinh`).");
  }

  if (!fm.description.trim()) {
    errors.push("Trường bắt buộc `description` trong frontmatter đang trống.");
  }

  if (!body.trim()) {
    warnings.push("Phần nội dung hướng dẫn Markdown bên dưới frontmatter đang trống.");
  }

  return {
    valid: errors.length === 0,
    errors,
    warnings,
    parsed: { frontmatter: fm, body },
  };
}
