import type { ReactNode } from 'react';

// A small GFM subset rendered straight to React elements. Raw HTML is shown as text and never parsed, and links
// are limited to credential-free http(s) URLs, so no content can reach the DOM as markup.

export function safeHref(raw: string): string | undefined {
  try {
    const url = new URL(raw);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return undefined;
    if (url.username || url.password) return undefined;
    return url.href;
  } catch {
    return undefined;
  }
}

const INLINE =
  /(`+)([\s\S]*?[^`])\1(?!`)|\*\*([^*]+)\*\*|__([^_]+)__|~~([^~]+)~~|\*([^*\s][^*]*)\*|\b_([^_\s][^_]*)_\b|!?\[([^\]]*)\]\(([^)\s]*)\)/g;

function inline(text: string, keyPrefix: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let index = 0;
  for (const match of text.matchAll(INLINE)) {
    const at = match.index ?? 0;
    if (at > last) out.push(text.slice(last, at));
    const key = `${keyPrefix}-${index++}`;
    const [whole, , code, strong, strong2, strike, em, em2, label, target] = match;
    if (code !== undefined) out.push(<code key={key}>{code}</code>);
    else if (strong !== undefined || strong2 !== undefined)
      out.push(<strong key={key}>{inline(strong ?? strong2!, key)}</strong>);
    else if (strike !== undefined) out.push(<del key={key}>{inline(strike, key)}</del>);
    else if (em !== undefined || em2 !== undefined) out.push(<em key={key}>{inline(em ?? em2!, key)}</em>);
    else if (whole.startsWith('!')) out.push(label ? `[image: ${label}]` : '[image]');
    else {
      const href = safeHref(target ?? '');
      out.push(
        href ? (
          <a key={key} href={href} target="_blank" rel="noopener noreferrer" className="text-primary-ink underline">
            {inline(label ?? '', key)}
          </a>
        ) : (
          whole
        ),
      );
    }
    last = at + whole.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

type Align = 'left' | 'right' | 'center' | undefined;

function cells(line: string): string[] {
  return line
    .trim()
    .replace(/^\|/, '')
    .replace(/\|$/, '')
    .split('|')
    .map((cell) => cell.trim());
}

const isRule = (line: string) => /^\s{0,3}([-*_])(\s*\1){2,}\s*$/.test(line);
const isDelimiter = (line: string) => /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(line) && line.includes('-');
const LIST_ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;

function blocks(source: string): ReactNode[] {
  const lines = source.replace(/\r\n?/g, '\n').split('\n');
  const out: ReactNode[] = [];
  let i = 0;
  let key = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    const k = `b${key++}`;
    if (!line.trim()) {
      i++;
      continue;
    }
    const fence = /^\s*(```+|~~~+)\s*(\S*)/.exec(line);
    if (fence) {
      const body: string[] = [];
      i++;
      while (i < lines.length && !lines[i]!.trim().startsWith(fence[1]!)) body.push(lines[i++]!);
      i++;
      out.push(
        <pre key={k} className="bg-muted overflow-x-auto rounded-md p-3 text-xs">
          <code>{body.join('\n')}</code>
        </pre>,
      );
      continue;
    }
    const heading = /^(#{1,6})\s+(.*?)\s*#*\s*$/.exec(line);
    if (heading) {
      const Tag = `h${heading[1]!.length}` as 'h1';
      out.push(
        <Tag key={k} className="font-semibold">
          {inline(heading[2]!, k)}
        </Tag>,
      );
      i++;
      continue;
    }
    if (isRule(line)) {
      out.push(<hr key={k} />);
      i++;
      continue;
    }
    if (line.trimStart().startsWith('>')) {
      const body: string[] = [];
      while (i < lines.length && lines[i]!.trimStart().startsWith('>')) body.push(lines[i++]!.replace(/^\s*>\s?/, ''));
      out.push(
        <blockquote key={k} className="border-border border-l-2 pl-3">
          {blocks(body.join('\n'))}
        </blockquote>,
      );
      continue;
    }
    if (line.includes('|') && i + 1 < lines.length && isDelimiter(lines[i + 1]!)) {
      const head = cells(line);
      const aligns: Align[] = cells(lines[i + 1]!).map((cell) =>
        cell.startsWith(':') && cell.endsWith(':')
          ? 'center'
          : cell.endsWith(':')
            ? 'right'
            : cell.startsWith(':')
              ? 'left'
              : undefined,
      );
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i]!.trim() && lines[i]!.includes('|')) rows.push(cells(lines[i++]!));
      out.push(
        <table key={k} className="text-[13px]">
          <thead>
            <tr>
              {head.map((cell, column) => (
                <th key={column} style={{ textAlign: aligns[column] }} className="px-2 py-1">
                  {inline(cell, `${k}h${column}`)}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, r) => (
              <tr key={r}>
                {head.map((_, column) => (
                  <td key={column} style={{ textAlign: aligns[column] }} className="px-2 py-1">
                    {inline(row[column] ?? '', `${k}r${r}c${column}`)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>,
      );
      continue;
    }
    const item = LIST_ITEM.exec(line);
    if (item) {
      const ordered = /\d/.test(item[2]!);
      const entries: string[] = [];
      while (i < lines.length) {
        const next = LIST_ITEM.exec(lines[i]!);
        if (!next || /\d/.test(next[2]!) !== ordered) break;
        entries.push(next[3]!);
        i++;
      }
      const List = ordered ? 'ol' : 'ul';
      out.push(
        <List key={k} className={ordered ? 'list-decimal pl-5' : 'list-disc pl-5'}>
          {entries.map((entry, n) => {
            const task = /^\[([ xX])\]\s+(.*)$/.exec(entry);
            return (
              <li key={n} className={task ? 'list-none' : undefined}>
                {task ? (
                  <input
                    type="checkbox"
                    disabled
                    checked={task[1] !== ' '}
                    readOnly
                    aria-label={task[1] !== ' ' ? 'Completed task' : 'Open task'}
                    className="mr-1.5"
                  />
                ) : null}
                {inline(task ? task[2]! : entry, `${k}i${n}`)}
              </li>
            );
          })}
        </List>,
      );
      continue;
    }
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i]!.trim() &&
      !/^\s*(```|~~~|#{1,6}\s|>)/.test(lines[i]!) &&
      !isRule(lines[i]!) &&
      !LIST_ITEM.test(lines[i]!)
    ) {
      para.push(lines[i++]!);
    }
    if (para.length === 0) para.push(lines[i++]!);
    out.push(<p key={k}>{inline(para.join(' '), k)}</p>);
  }
  return out;
}

export function Markdown({ source, className }: { source: string; className?: string }) {
  return (
    <div className={`flex flex-col gap-2 text-[13px] break-words ${className ?? ''}`.trim()} data-testid="markdown">
      {blocks(source)}
    </div>
  );
}
