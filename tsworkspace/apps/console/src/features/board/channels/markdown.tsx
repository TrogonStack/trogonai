import type { ReactNode } from 'react';

// A small Markdown renderer that builds React elements only, so message text can never inject markup.
// Supported: paragraphs, headings, fenced code, block quotes, lists, bold, italic, inline code and http(s) or mailto links.

const safeLink = /^(https?:\/\/|mailto:)/i;

function inline(text: string, keyPrefix: string): ReactNode[] {
  const pattern = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*)|(\[[^\]]+\]\([^)\s]+\))/g;
  const nodes: ReactNode[] = [];
  let last = 0;
  let index = 0;
  for (const match of text.matchAll(pattern)) {
    const start = match.index ?? 0;
    if (start > last) nodes.push(text.slice(last, start));
    const token = match[0];
    const key = `${keyPrefix}-${index++}`;
    if (match[1]) {
      nodes.push(
        <code key={key} className="bg-muted rounded px-1 font-mono text-[12px]">
          {token.slice(1, -1)}
        </code>,
      );
    } else if (match[2]) {
      nodes.push(<strong key={key}>{inline(token.slice(2, -2), key)}</strong>);
    } else if (match[3]) {
      nodes.push(<em key={key}>{inline(token.slice(1, -1), key)}</em>);
    } else {
      const parts = /^\[([^\]]+)\]\(([^)\s]+)\)$/.exec(token)!;
      const href = parts[2]!;
      nodes.push(
        safeLink.test(href) ? (
          <a
            key={key}
            href={href}
            rel="noopener noreferrer nofollow"
            target="_blank"
            className="text-primary-ink underline"
          >
            {parts[1]}
          </a>
        ) : (
          token
        ),
      );
    }
    last = start + token.length;
  }
  if (last < text.length) nodes.push(text.slice(last));
  return nodes;
}

export function Markdown({ source }: { source: string }) {
  const lines = source.replaceAll('\r\n', '\n').split('\n');
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    if (!line.trim()) {
      i++;
      continue;
    }
    if (line.startsWith('```')) {
      const code: string[] = [];
      i++;
      while (i < lines.length && !lines[i]!.startsWith('```')) code.push(lines[i++]!);
      i++;
      blocks.push(
        <pre key={key++} className="bg-muted overflow-x-auto rounded-md p-2 font-mono text-[12px]">
          <code>{code.join('\n')}</code>
        </pre>,
      );
      continue;
    }
    const heading = /^(#{1,4})\s+(.*)$/.exec(line);
    if (heading) {
      blocks.push(
        <p key={key++} className="font-semibold">
          {inline(heading[2]!, `h${key}`)}
        </p>,
      );
      i++;
      continue;
    }
    if (/^>\s?/.test(line)) {
      const quote: string[] = [];
      while (i < lines.length && /^>\s?/.test(lines[i]!)) quote.push(lines[i++]!.replace(/^>\s?/, ''));
      blocks.push(
        <blockquote key={key++} className="border-border text-muted-foreground border-l-2 pl-3">
          {inline(quote.join(' '), `q${key}`)}
        </blockquote>,
      );
      continue;
    }
    const bullet = /^\s*([-*]|\d+\.)\s+/;
    if (bullet.test(line)) {
      const ordered = /^\s*\d+\./.test(line);
      const items: string[] = [];
      while (i < lines.length && bullet.test(lines[i]!)) items.push(lines[i++]!.replace(bullet, ''));
      const children = items.map((item, n) => <li key={n}>{inline(item, `l${key}-${n}`)}</li>);
      blocks.push(
        ordered ? (
          <ol key={key++} className="list-decimal pl-5">
            {children}
          </ol>
        ) : (
          <ul key={key++} className="list-disc pl-5">
            {children}
          </ul>
        ),
      );
      continue;
    }
    const paragraph: string[] = [];
    while (
      i < lines.length &&
      lines[i]!.trim() &&
      !lines[i]!.startsWith('```') &&
      !/^(#{1,4}\s|>\s?)/.test(lines[i]!) &&
      !bullet.test(lines[i]!)
    ) {
      paragraph.push(lines[i++]!);
    }
    blocks.push(<p key={key++}>{inline(paragraph.join(' '), `p${key}`)}</p>);
  }
  return <div className="flex flex-col gap-2 text-[13px] break-words">{blocks}</div>;
}
