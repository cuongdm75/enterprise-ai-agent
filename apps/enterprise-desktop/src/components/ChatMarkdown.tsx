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

    // 2. Link: [label](http(s)://...)
    if (text[i] === "[") {
      const closeBracket = text.indexOf("]", i + 1);
      if (closeBracket > i + 1 && text[closeBracket + 1] === "(") {
        const closeParen = text.indexOf(")", closeBracket + 2);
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

    // Unordered list
    if (/^[-*•]\s+/.test(trimmed)) {
      const items: string[] = [];
      while (i < lines.length && /^[-*•]\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^[-*•]\s+/, ""));
        i += 1;
      }
      const key = `blk-${blockIdx++}`;
      blocks.push(
        <ul key={key} className="chat-md-list">
          {items.map((item, ii) => (
            <li key={`${key}-li-${ii}`}>
              {renderInline(item, `${key}-li-${ii}`)}
            </li>
          ))}
        </ul>,
      );
      continue;
    }

    // Ordered list
    if (/^\d+\.\s+/.test(trimmed)) {
      const items: string[] = [];
      while (i < lines.length && /^\d+\.\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^\d+\.\s+/, ""));
        i += 1;
      }
      const key = `blk-${blockIdx++}`;
      blocks.push(
        <ol key={key} className="chat-md-list">
          {items.map((item, ii) => (
            <li key={`${key}-li-${ii}`}>
              {renderInline(item, `${key}-li-${ii}`)}
            </li>
          ))}
        </ol>,
      );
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
