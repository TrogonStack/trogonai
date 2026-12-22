import { Fragment, type ReactNode } from 'react';

import { webLink } from './web-link';

// The one Markdown renderer for every Board slice. It builds React elements only, so no source ever
// reaches the DOM as markup. Raw HTML in the source stays literal text, links are limited to
// credential-free http(s) URLs, and an image never becomes an img element: the caller's media renderer
// decides what a reference resolves to (the artifacts slice resolves only its own attachments), so a
// document never makes the browser request anything else.

export type MediaRenderer = (reference: string, label: string) => ReactNode;

// Without a media renderer an image shows as its text, never as a request.
export const textMedia: MediaRenderer = (_reference, label) => (label ? `[image: ${label}]` : '[image]');

const fence = /^\s{0,3}(`{3,}|~{3,})\s*(\S*)/;
const heading = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
const rule = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/;
const bullet = /^(\s*)([-*+])\s+(.*)$/;
const ordered = /^(\s*)(\d{1,9})[.)]\s+(.*)$/;
const tableDivider = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/;

type Align = 'left' | 'right' | 'center' | undefined;

const splitRow = (line: string): string[] => {
  const cells: string[] = [];
  let current = '';
  const trimmed = line.trim().replace(/^\|/, '').replace(/\|$/, '');
  for (let index = 0; index < trimmed.length; index += 1) {
    const char = trimmed[index]!;
    if (char === '\\' && trimmed[index + 1] === '|') {
      current += '|';
      index += 1;
    } else if (char === '|') {
      cells.push(current.trim());
      current = '';
    } else {
      current += char;
    }
  }
  cells.push(current.trim());
  return cells;
};

const startsBlock = (line: string) =>
  fence.test(line) ||
  heading.test(line) ||
  rule.test(line) ||
  /^\s{0,3}>/.test(line) ||
  bullet.test(line) ||
  ordered.test(line);

const inlinePattern =
  /(\\[\\`*_{}[\]()#+\-.!~|>])|(`+)|(!?)\[([^\]]*)\]\(\s*([^)\s]*)(?:\s+"([^"]*)")?\s*\)|<(https?:\/\/[^>\s]+)>|\*\*(?=\S)([\s\S]*?\S)\*\*|~~(?=\S)([\s\S]*?\S)~~|\*(?=\S)([\s\S]*?\S)\*|(?<![\p{L}\p{N}_])__(?=\S)([\s\S]*?\S)__(?![\p{L}\p{N}_])|(?<![\p{L}\p{N}_])_(?!_)(?=\S)([\s\S]*?\S)_(?![\p{L}\p{N}_])/u;

// Index whole runs once so an unmatched opener never retries shorter delimiters.
function codeClosers(source: string) {
  const previous = new Map<number, number>();
  const closers = new Map<number, number>();
  for (const run of source.matchAll(/`+/g)) {
    const length = run[0].length;
    const start = previous.get(length);
    if (start !== undefined) closers.set(start, run.index);
    previous.set(length, run.index);
  }
  return closers;
}

function inline(source: string, media: MediaRenderer, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let closers: Map<number, number> | undefined;
  let rest = source;
  let index = 0;
  while (rest) {
    const match = inlinePattern.exec(rest);
    if (!match) {
      nodes.push(rest);
      break;
    }
    if (match.index > 0) nodes.push(rest.slice(0, match.index));
    const key = `${keyPrefix}-${index++}`;
    const [
      whole,
      escape,
      ticks,
      bang,
      label,
      target,
      title,
      autolink,
      bold,
      del,
      italic,
      strongUnderscore,
      emUnderscore,
    ] = match;
    const strong = bold ?? strongUnderscore;
    const em = italic ?? emUnderscore;
    if (escape) {
      nodes.push(escape.slice(1));
    } else if (ticks) {
      closers ??= codeClosers(source);
      const start = source.length - rest.length + match.index;
      const end = closers.get(start);
      if (end !== undefined) {
        nodes.push(<code key={key}>{source.slice(start + ticks.length, end).trim()}</code>);
        rest = source.slice(end + ticks.length);
        continue;
      }
      nodes.push(ticks);
    } else if (target !== undefined) {
      if (bang) {
        nodes.push(<Fragment key={key}>{media(target, label ?? '')}</Fragment>);
      } else {
        const url = webLink(target);
        const children = inline(label ?? '', media, key);
        nodes.push(
          url ? (
            <a key={key} href={url.href} title={title || undefined} target="_blank" rel="noopener noreferrer">
              {children}
            </a>
          ) : (
            <Fragment key={key}>{children}</Fragment>
          ),
        );
      }
    } else if (autolink) {
      const url = webLink(autolink);
      nodes.push(
        url ? (
          <a key={key} href={url.href} target="_blank" rel="noopener noreferrer">
            {autolink}
          </a>
        ) : (
          autolink
        ),
      );
    } else if (strong !== undefined) {
      nodes.push(<strong key={key}>{inline(strong, media, key)}</strong>);
    } else if (del !== undefined) {
      nodes.push(<del key={key}>{inline(del, media, key)}</del>);
    } else if (em !== undefined) {
      nodes.push(<em key={key}>{inline(em, media, key)}</em>);
    }
    rest = rest.slice(match.index + whole.length);
  }
  return nodes;
}

interface ListItem {
  lines: string[];
}

function blocks(lines: string[], media: MediaRenderer, keyPrefix: string): ReactNode[] {
  const out: ReactNode[] = [];
  let line = 0;
  let key = 0;
  const next = () => `${keyPrefix}-${key++}`;
  while (line < lines.length) {
    const current = lines[line]!;
    if (current.trim() === '') {
      line += 1;
      continue;
    }
    const open = fence.exec(current);
    if (open) {
      const marker = open[1]!;
      const body: string[] = [];
      line += 1;
      while (line < lines.length && !new RegExp(`^\\s{0,3}${marker[0]}{${marker.length},}\\s*$`).test(lines[line]!)) {
        body.push(lines[line]!);
        line += 1;
      }
      line += 1;
      out.push(
        <pre key={next()}>
          <code>{body.length ? `${body.join('\n')}\n` : ''}</code>
        </pre>,
      );
      continue;
    }
    const head = heading.exec(current);
    if (head) {
      const Tag = `h${head[1]!.length}` as 'h1';
      out.push(<Tag key={next()}>{inline(head[2]!, media, `${keyPrefix}-h${key}`)}</Tag>);
      line += 1;
      continue;
    }
    if (rule.test(current)) {
      out.push(<hr key={next()} />);
      line += 1;
      continue;
    }
    if (/^\s{0,3}>/.test(current)) {
      const quoted: string[] = [];
      while (line < lines.length && /^\s{0,3}>/.test(lines[line]!)) {
        quoted.push(lines[line]!.replace(/^\s{0,3}>\s?/, ''));
        line += 1;
      }
      const id = next();
      out.push(<blockquote key={id}>{blocks(quoted, media, id)}</blockquote>);
      continue;
    }
    const item = bullet.exec(current) ?? ordered.exec(current);
    if (item) {
      const isOrdered = ordered.test(current) && !bullet.test(current);
      const indent = item[1]!.length;
      const start = isOrdered ? Number(item[2]) : undefined;
      const items: ListItem[] = [];
      while (line < lines.length) {
        const entry = (isOrdered ? ordered : bullet).exec(lines[line]!);
        if (entry && entry[1]!.length === indent) {
          items.push({ lines: [entry[3]!] });
          line += 1;
          continue;
        }
        const text = lines[line]!;
        if (items.length && text.trim() !== '' && text.length - text.trimStart().length > indent) {
          items.at(-1)!.lines.push(text.slice(Math.min(text.length - text.trimStart().length, indent + 2)));
          line += 1;
          continue;
        }
        break;
      }
      const id = next();
      const Tag = isOrdered ? 'ol' : 'ul';
      out.push(
        <Tag key={id} start={start !== undefined && start !== 1 ? start : undefined}>
          {items.map((entry, position) => {
            const [first, ...more] = entry.lines;
            const task = /^\[([ xX])\]\s+(.*)$/.exec(first!);
            const content = blocks(task ? [task[2]!, ...more] : entry.lines, media, `${id}-${position}`);
            const unwrapped = content.length === 1 && isParagraph(content[0]) ? paragraphChildren(content[0]) : content;
            return (
              <li key={position} className={task ? 'list-none' : undefined}>
                {task ? (
                  <input
                    type="checkbox"
                    checked={task[1] !== ' '}
                    disabled
                    readOnly
                    aria-label={task[2]!.trim() || 'Task'}
                  />
                ) : null}
                {task ? ' ' : null}
                {unwrapped}
              </li>
            );
          })}
        </Tag>,
      );
      continue;
    }
    if (current.includes('|') && line + 1 < lines.length && tableDivider.test(lines[line + 1]!)) {
      const header = splitRow(current);
      const aligns: Align[] = splitRow(lines[line + 1]!).map((cell) =>
        cell.startsWith(':') ? (cell.endsWith(':') ? 'center' : 'left') : cell.endsWith(':') ? 'right' : undefined,
      );
      line += 2;
      const rows: string[][] = [];
      while (line < lines.length && lines[line]!.trim() !== '' && lines[line]!.includes('|')) {
        rows.push(splitRow(lines[line]!));
        line += 1;
      }
      const id = next();
      out.push(
        <table key={id}>
          <thead>
            <tr>
              {header.map((cell, column) => (
                <th key={column} style={aligns[column] ? { textAlign: aligns[column] } : undefined}>
                  {inline(cell, media, `${id}-h${column}`)}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, position) => (
              <tr key={position}>
                {header.map((_, column) => (
                  <td key={column} style={aligns[column] ? { textAlign: aligns[column] } : undefined}>
                    {inline(row[column] ?? '', media, `${id}-${position}-${column}`)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>,
      );
      continue;
    }
    const paragraph: string[] = [];
    while (
      line < lines.length &&
      lines[line]!.trim() !== '' &&
      (paragraph.length === 0 || !startsBlock(lines[line]!))
    ) {
      paragraph.push(lines[line]!.trim());
      line += 1;
    }
    const id = next();
    out.push(<p key={id}>{inline(paragraph.join(' '), media, id)}</p>);
  }
  return out;
}

const isParagraph = (node: ReactNode): node is React.ReactElement<{ children: ReactNode }> =>
  typeof node === 'object' && node !== null && 'type' in node && node.type === 'p';
const paragraphChildren = (node: React.ReactElement<{ children: ReactNode }>) => node.props.children;

export function renderMarkdown(source: string, media: MediaRenderer = textMedia): ReactNode[] {
  return blocks(source.replace(/\r\n?/g, '\n').split('\n'), media, 'md');
}
