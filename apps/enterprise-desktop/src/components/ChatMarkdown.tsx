import { Fragment, memo, ReactNode } from "react";

interface ChatMarkdownProps {
  content: string;
}

function isSafeHttpUrl(raw: string): boolean {
  try {
    const u = new URL(raw.trim());
    return u.protocol === "https:" || u.protocol === "http:";
  } catch {
    return false;
  }
}

function findMatchingCloseParen(text: string, openParenIdx: number): number {
  let depth = 1;
  let pos = openParenIdx + 1;
  while (pos < text.length) {
    const ch = text[pos];
    if (ch === "\\" && pos + 1 < text.length) {
      pos += 2;
      continue;
    }
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      depth -= 1;
      if (depth === 0) {
        return pos;
      }
    }
    pos += 1;
  }
  return -1;
}

/**
 * Strip common Markdown syntax for compact plain-text previews (e.g. sidebar snippets).
 */
export function stripMarkdown(raw: string): string {
  if (!raw) return "";
  let s = raw.replace(/\r\n/g, "\n");
  // Remove fenced code block markers while keeping code body readable
  s = s.replace(/```[^\n]*\n?/g, "");
  // Remove table separator rows
  s = s.replace(/^\s*\|?(?:\s*:?-{2,}:?\s*\|)+\s*:?-{2,}:?\s*\|?\s*$/gm, " ");
  // Convert images ![alt](url) -> alt and links [label](url) -> label (handling balanced parens)
  let out = "";
  let idx = 0;
  while (idx < s.length) {
    const isImg = s[idx] === "!" && s[idx + 1] === "[";
    const bracketStart = isImg ? idx + 1 : s[idx] === "[" ? idx : -1;
    if (bracketStart >= 0) {
      const closeBracket = s.indexOf("]", bracketStart + 1);
      if (closeBracket > bracketStart + 1 && s[closeBracket + 1] === "(") {
        const closeParen = findMatchingCloseParen(s, closeBracket + 1);
        if (closeParen > closeBracket + 1) {
          out += s.slice(bracketStart + 1, closeBracket);
          idx = closeParen + 1;
          continue;
        }
      }
    }
    out += s[idx];
    idx += 1;
  }
  s = out;
  // Inline code
  s = s.replace(/`([^`]+)`/g, "$1");
  // Headings, blockquotes, horizontal rules, list markers
  s = s.replace(/^\s*#{1,6}\s+/gm, "");
  s = s.replace(/^\s*>\s?/gm, "");
  s = s.replace(/^\s*(?:---+|\*\*\*+|___+)\s*$/gm, " ");
  s = s.replace(/^\s*[-*•]\s+/gm, "");
  // Bold / italic / strikethrough
  s = s.replace(/\*\*([^*]+)\*\*/g, "$1");
  s = s.replace(/__([^_]+)__/g, "$1");
  s = s.replace(/~~([^~]+)~~/g, "$1");
  s = s.replace(/(^|[\s([{"'—–-])\*([^*\n]+)\*(?=$|[\s.,:;!?)}\]'"—–-])/g, "$1$2");
  // Table pipes
  s = s.replace(/\|/g, " ");
  return s.replace(/\s+/g, " ").trim();
}

function renderInline(text: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let i = 0;
  let tokenIdx = 0;
  let plain = "";

  const flushPlain = () => {
    if (plain.length > 0) {
      nodes.push(<Fragment key={`${keyPrefix}-t-${tokenIdx++}`}>{plain}</Fragment>);
      plain = "";
    }
  };

  while (i < text.length) {
    // 1. Inline code: `...` (highest precedence so markers inside code are untouched)
    if (text[i] === "`") {
      const end = text.indexOf("`", i + 1);
      if (end > i + 1) {
        flushPlain();
        nodes.push(
          <code key={`${keyPrefix}-c-${tokenIdx++}`} className="chat-md-code">
            {text.slice(i + 1, end)}
          </code>,
        );
        i = end + 1;
        continue;
      }
    }

    // 2. Link: [label](http(s)://...) with balanced parentheses support
    if (text[i] === "[") {
      const closeBracket = text.indexOf("]", i + 1);
      if (closeBracket > i + 1 && text[closeBracket + 1] === "(") {
        const closeParen = findMatchingCloseParen(text, closeBracket + 1);
        if (closeParen > closeBracket + 2) {
          const label = text.slice(i + 1, closeBracket);
          const url = text.slice(closeBracket + 2, closeParen).trim();
          if (isSafeHttpUrl(url)) {
            flushPlain();
            nodes.push(
              <a
                key={`${keyPrefix}-a-${tokenIdx++}`}
                href={url}
                target="_blank"
                rel="noopener noreferrer"
              >
                {renderInline(label, `${keyPrefix}-al-${tokenIdx}`)}
              </a>,
            );
            i = closeParen + 1;
            continue;
          }
        }
      }
    }

    // 3. Bold: **...**
    if (text[i] === "*" && text[i + 1] === "*") {
      const nextChar = text[i + 2];
      if (nextChar !== undefined && !/\s/.test(nextChar)) {
        const end = text.indexOf("**", i + 2);
        if (end > i + 2 && !/\s/.test(text[end - 1])) {
          flushPlain();
          const inner = text.slice(i + 2, end);
          nodes.push(
            <strong key={`${keyPrefix}-b-${tokenIdx++}`}>
              {renderInline(inner, `${keyPrefix}-bl-${tokenIdx}`)}
            </strong>,
          );
          i = end + 2;
          continue;
        }
      }
    }

    // 4. Italic: *...* (avoid matching multiplication like "163 * 29")
    if (text[i] === "*" && text[i + 1] !== "*") {
      const prevChar = i > 0 ? text[i - 1] : undefined;
      const nextChar = text[i + 1];
      const validOpen =
        nextChar !== undefined &&
        !/\s/.test(nextChar) &&
        (prevChar === undefined || /[\s([{"'—–-]/.test(prevChar));
      if (validOpen) {
        let searchFrom = i + 1;
        let foundEnd = -1;
        while (searchFrom < text.length) {
          const idx = text.indexOf("*", searchFrom);
          if (idx < 0) break;
          if (text[idx + 1] === "*") {
            searchFrom = idx + 2;
            continue;
          }
          if (idx > i + 1 && !/\s/.test(text[idx - 1])) {
            const afterChar = text[idx + 1];
            if (afterChar === undefined || /[\s.,:;!?)}\]'"—–-]/.test(afterChar)) {
              foundEnd = idx;
              break;
            }
          }
          searchFrom = idx + 1;
        }
        if (foundEnd > i + 1) {
          flushPlain();
          const inner = text.slice(i + 1, foundEnd);
          nodes.push(
            <em key={`${keyPrefix}-i-${tokenIdx++}`}>
              {renderInline(inner, `${keyPrefix}-il-${tokenIdx}`)}
            </em>,
          );
          i = foundEnd + 1;
          continue;
        }
      }
    }

    plain += text[i];
    i += 1;
  }

  flushPlain();
  return nodes;
}

function isTableSeparatorRow(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes("|") || !trimmed.includes("-")) return false;
  const cells = splitTableRow(trimmed);
  return (
    cells.length > 0 &&
    cells.every((c) => /^:?-{2,}:?$/.test(c.trim()))
  );
}

function splitTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith("|")) trimmed = trimmed.slice(1);
  if (trimmed.endsWith("|")) trimmed = trimmed.slice(0, -1);
  return trimmed.split("|").map((cell) => cell.trim());
}

interface ParsedListLine {
  indent: number;
  ordered: boolean;
  text: string;
}

interface ListItemNode {
  text: string;
  children: ListBlockNode[];
}

interface ListBlockNode {
  ordered: boolean;
  items: ListItemNode[];
}

function measureIndent(leading: string): number {
  let cols = 0;
  for (let idx = 0; idx < leading.length; idx += 1) {
    cols += leading[idx] === "\t" ? 2 : 1;
  }
  return cols;
}

function parseListLine(line: string): ParsedListLine | null {
  const ulMatch = /^([ \t]*)[-*•]\s+(.+)$/.exec(line);
  if (ulMatch) {
    return {
      indent: measureIndent(ulMatch[1]),
      ordered: false,
      text: ulMatch[2].trim(),
    };
  }
  const olMatch = /^([ \t]*)\d+\.\s+(.+)$/.exec(line);
  if (olMatch) {
    return {
      indent: measureIndent(olMatch[1]),
      ordered: true,
      text: olMatch[2].trim(),
    };
  }
  return null;
}

function parseListBlock(
  lines: string[],
  startIdx: number,
): { block: ListBlockNode; nextIdx: number } {
  const first = parseListLine(lines[startIdx])!;
  const baseIndent = first.indent;
  const ordered = first.ordered;
  const items: ListItemNode[] = [];
  let idx = startIdx;

  while (idx < lines.length) {
    const parsed = parseListLine(lines[idx]);
    if (!parsed) break;
    if (parsed.indent < baseIndent) break;
    if (parsed.indent > baseIndent) {
      if (items.length === 0) break;
      const nested = parseListBlock(lines, idx);
      items[items.length - 1].children.push(nested.block);
      idx = nested.nextIdx;
      continue;
    }
    if (parsed.ordered !== ordered) break;
    items.push({ text: parsed.text, children: [] });
    idx += 1;
  }

  return { block: { ordered, items }, nextIdx: idx };
}

function renderListBlock(block: ListBlockNode, keyPrefix: string): ReactNode {
  const Tag = block.ordered ? "ol" : "ul";
  return (
    <Tag key={keyPrefix} className="chat-md-list">
      {block.items.map((item, ii) => (
        <li key={`${keyPrefix}-li-${ii}`}>
          {renderInline(item.text, `${keyPrefix}-li-${ii}`)}
          {item.children.map((child, ci) =>
            renderListBlock(child, `${keyPrefix}-li-${ii}-sub-${ci}`),
          )}
        </li>
      ))}
    </Tag>
  );
}

function isBlockStart(line: string, nextLine: string | undefined): boolean {
  const trimmed = line.trim();
  if (trimmed.length === 0) return true;
  if (/^```/.test(trimmed)) return true;
  if (/^#{1,4}\s+/.test(trimmed)) return true;
  if (/^(?:---+|\*\*\*+)\s*$/.test(trimmed)) return true;
  if (/^>\s?/.test(trimmed)) return true;
  if (/^[-*•]\s+/.test(trimmed)) return true;
  if (/^\d+\.\s+/.test(trimmed)) return true;
  if (trimmed.includes("|") && nextLine !== undefined && isTableSeparatorRow(nextLine)) {
    return true;
  }
  return false;
}

function ChatMarkdown({ content }: ChatMarkdownProps) {
  const normalized = content.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let blockIdx = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (trimmed.length === 0) {
      i += 1;
      continue;
    }

    // Fenced code block
    const fenceMatch = /^```(\S*)\s*$/.exec(trimmed);
    if (fenceMatch) {
      const lang = fenceMatch[1] || undefined;
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !/^```\s*$/.test(lines[i].trim())) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1; // skip closing fence
      blocks.push(
        <pre key={`blk-${blockIdx++}`} className="chat-md-pre">
          <code className={lang ? `language-${lang}` : undefined}>
            {codeLines.join("\n")}
          </code>
        </pre>,
      );
      continue;
    }

    // Horizontal rule
    if (/^(?:---+|\*\*\*+)\s*$/.test(trimmed)) {
      blocks.push(<hr key={`blk-${blockIdx++}`} className="chat-md-hr" />);
      i += 1;
      continue;
    }

    // Heading (# .. ####)
    const headingMatch = /^(#{1,4})\s+(.+)$/.exec(trimmed);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const key = `blk-${blockIdx++}`;
      blocks.push(
        <div key={key} className={`chat-md-h chat-md-h${level}`}>
          {renderInline(headingMatch[2], key)}
        </div>,
      );
      i += 1;
      continue;
    }

    // Markdown table
    if (
      trimmed.includes("|") &&
      i + 1 < lines.length &&
      isTableSeparatorRow(lines[i + 1])
    ) {
      const headers = splitTableRow(line);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i].trim().includes("|") && lines[i].trim().length > 0) {
        rows.push(splitTableRow(lines[i]));
        i += 1;
      }
      const key = `blk-${blockIdx++}`;
      blocks.push(
        <div key={key} className="chat-md-table-wrap">
          <table className="chat-md-table">
            <thead>
              <tr>
                {headers.map((h, ci) => (
                  <th key={`${key}-th-${ci}`}>
                    {renderInline(h, `${key}-th-${ci}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((row, ri) => (
                <tr key={`${key}-tr-${ri}`}>
                  {headers.map((_, ci) => (
                    <td key={`${key}-td-${ri}-${ci}`}>
                      {renderInline(row[ci] ?? "", `${key}-td-${ri}-${ci}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      continue;
    }

    // Blockquote
    if (/^>\s?/.test(trimmed)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^>\s?/.test(lines[i].trim())) {
        quoteLines.push(lines[i].trim().replace(/^>\s?/, ""));
        i += 1;
      }
      const key = `blk-${blockIdx++}`;
      blocks.push(
        <blockquote key={key} className="chat-md-quote">
          {quoteLines.map((ql, qi) => (
            <Fragment key={`${key}-ql-${qi}`}>
              {qi > 0 && <br />}
              {renderInline(ql, `${key}-ql-${qi}`)}
            </Fragment>
          ))}
        </blockquote>,
      );
      continue;
    }

    // Unordered or ordered list (with nested list support)
    if (parseListLine(line) !== null) {
      const { block, nextIdx } = parseListBlock(lines, i);
      const key = `blk-${blockIdx++}`;
      blocks.push(renderListBlock(block, key));
      i = nextIdx;
      continue;
    }

    // Paragraph (consecutive non-block lines)
    const paraLines: string[] = [line];
    i += 1;
    while (i < lines.length && !isBlockStart(lines[i], lines[i + 1])) {
      paraLines.push(lines[i]);
      i += 1;
    }
    const key = `blk-${blockIdx++}`;
    blocks.push(
      <p key={key} className="chat-md-p">
        {paraLines.map((pl, pi) => (
          <Fragment key={`${key}-pl-${pi}`}>
            {pi > 0 && <br />}
            {renderInline(pl, `${key}-pl-${pi}`)}
          </Fragment>
        ))}
      </p>,
    );
  }

  return <div className="chat-md">{blocks}</div>;
}

export default memo(ChatMarkdown);
