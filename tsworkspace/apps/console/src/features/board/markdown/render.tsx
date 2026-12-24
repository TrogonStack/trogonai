import type { Definition, List, ListItem, Nodes, PhrasingContent, Root, RootContent, Table, TableRow } from 'mdast';
import { fromMarkdown } from 'mdast-util-from-markdown';
import { gfmStrikethroughFromMarkdown } from 'mdast-util-gfm-strikethrough';
import { gfmTableFromMarkdown } from 'mdast-util-gfm-table';
import { gfmTaskListItemFromMarkdown } from 'mdast-util-gfm-task-list-item';
import { gfmStrikethrough } from 'micromark-extension-gfm-strikethrough';
import { gfmTable } from 'micromark-extension-gfm-table';
import { gfmTaskListItem } from 'micromark-extension-gfm-task-list-item';
import { Fragment, type ReactNode } from 'react';

import { webLink } from './web-link';

// The one Markdown renderer for every Board slice. It parses CommonMark with the same GitHub extensions
// the Board server enables (tables, task lists and strikethrough, but no autolink literals or footnotes),
// then builds React elements only, so no source ever reaches the DOM as markup. The elements it can emit
// are the ones the Board page kept from the server's rendering: raw HTML in the source stays literal
// text, links are limited to credential-free http(s) URLs, and an image never becomes an img element.
// The caller's media renderer decides what a reference resolves to (the artifacts slice resolves only its
// own attachments), so a document never makes the browser request anything else.

export type MediaRenderer = (reference: string, label: string) => ReactNode;

// Without a media renderer an image shows as its text, never as a request.
export const textMedia: MediaRenderer = (_reference, label) => (label ? `[image: ${label}]` : '[image]');

type Context = { readonly media: MediaRenderer; readonly definitions: ReadonlyMap<string, Definition> };

type Align = 'left' | 'right' | 'center';

const parse = (source: string): Root =>
  fromMarkdown(source, {
    extensions: [gfmTable(), gfmStrikethrough(), gfmTaskListItem()],
    mdastExtensions: [gfmTableFromMarkdown(), gfmStrikethroughFromMarkdown(), gfmTaskListItemFromMarkdown()],
  });

function collectDefinitions(node: Nodes, into: Map<string, Definition>) {
  if (node.type === 'definition') {
    if (!into.has(node.identifier)) into.set(node.identifier, node);
    return;
  }
  if ('children' in node) for (const child of node.children) collectDefinitions(child, into);
}

const blocks = new Set(['paragraph', 'heading', 'blockquote', 'list', 'listItem', 'code', 'table', 'tableRow']);

// The text a node shows, as a browser's textContent would read the server's rendering of it.
function textOf(node: Nodes): string {
  switch (node.type) {
    case 'text':
    case 'inlineCode':
    case 'html':
      return node.value;
    case 'code':
      return node.value + '\n';
    case 'image':
    case 'imageReference':
      return node.alt ?? '';
    case 'break':
      return '\n';
    default:
      if (!('children' in node)) return '';
      return (node.children as Nodes[])
        .map((child) => (blocks.has(child.type) ? `\n${textOf(child)}\n` : textOf(child)))
        .join('');
  }
}

const collapse = (text: string) => text.replace(/\s+/g, ' ').trim();

// A list is loose when its items are separated by blank lines or an item holds blocks separated by one;
// the paragraphs of a tight list render without their own element.
const loose = (list: List) => Boolean(list.spread) || list.children.some((item) => Boolean(item.spread));

function link(url: string, title: string | null | undefined, children: ReactNode, key: number): ReactNode {
  const target = webLink(url);
  if (!target) return <Fragment key={key}>{children}</Fragment>;
  return (
    <a key={key} href={target.href} target="_blank" rel="noopener noreferrer" {...(title ? { title } : {})}>
      {children}
    </a>
  );
}

function inline(node: PhrasingContent, key: number, context: Context): ReactNode {
  switch (node.type) {
    case 'text':
    case 'html':
      return <Fragment key={key}>{node.value}</Fragment>;
    case 'inlineCode':
      return <code key={key}>{node.value}</code>;
    case 'emphasis':
      return <em key={key}>{phrasing(node.children, context)}</em>;
    case 'strong':
      return <strong key={key}>{phrasing(node.children, context)}</strong>;
    case 'delete':
      return <del key={key}>{phrasing(node.children, context)}</del>;
    case 'break':
      return <br key={key} />;
    case 'link':
      return link(node.url, node.title, phrasing(node.children, context), key);
    case 'linkReference': {
      const definition = context.definitions.get(node.identifier);
      const children = phrasing(node.children, context);
      return definition ? (
        link(definition.url, definition.title, children, key)
      ) : (
        <Fragment key={key}>{children}</Fragment>
      );
    }
    case 'image':
      return <Fragment key={key}>{context.media(node.url, node.alt ?? '')}</Fragment>;
    case 'imageReference': {
      const definition = context.definitions.get(node.identifier);
      return <Fragment key={key}>{definition ? context.media(definition.url, node.alt ?? '') : node.alt}</Fragment>;
    }
    default:
      return null;
  }
}

const phrasing = (nodes: readonly PhrasingContent[], context: Context): ReactNode[] =>
  nodes.map((node, index) => inline(node, index, context));

function table(node: Table, key: number, context: Context): ReactNode {
  const [head, ...body] = node.children;
  const width = head?.children.length ?? 0;
  const row = (tableRow: TableRow, cell: 'th' | 'td', index: number) => (
    <tr key={index}>
      {Array.from({ length: width }, (_, column) => {
        const Cell = cell;
        const align = node.align?.[column] as Align | null | undefined;
        const content = tableRow.children[column];
        return (
          <Cell key={column} {...(align ? { style: { textAlign: align } } : {})}>
            {content ? phrasing(content.children, context) : null}
          </Cell>
        );
      })}
    </tr>
  );
  return (
    <table key={key}>
      {head ? <thead>{row(head, 'th', 0)}</thead> : null}
      <tbody>{body.map((tableRow, index) => row(tableRow, 'td', index))}</tbody>
    </table>
  );
}

// A task item's checkbox opens its first paragraph in a loose list and the item itself in a tight one,
// and takes its accessible name from the text of what it opens, as the Board page did.
function listItem(item: ListItem, key: number, tight: boolean, context: Context): ReactNode {
  const [first] = item.children;
  const inParagraph = !tight && first?.type === 'paragraph';
  const box =
    typeof item.checked === 'boolean' ? (
      <>
        <input
          type="checkbox"
          checked={item.checked}
          disabled
          readOnly
          aria-label={collapse(textOf(inParagraph ? first : item)) || 'Task'}
        />{' '}
      </>
    ) : null;
  const children = item.children.map((child, index) => {
    if (child.type !== 'paragraph') return block(child, index, context);
    const content = phrasing(child.children, context);
    if (tight) return <Fragment key={index}>{content}</Fragment>;
    return (
      <p key={index}>
        {index === 0 ? box : null}
        {content}
      </p>
    );
  });
  return (
    <li key={key}>
      {inParagraph ? null : box}
      {children}
    </li>
  );
}

function block(node: RootContent, key: number, context: Context): ReactNode {
  switch (node.type) {
    case 'paragraph':
      return <p key={key}>{phrasing(node.children, context)}</p>;
    case 'heading': {
      const Heading = `h${node.depth}` as const;
      return <Heading key={key}>{phrasing(node.children, context)}</Heading>;
    }
    case 'thematicBreak':
      return <hr key={key} />;
    case 'blockquote':
      return <blockquote key={key}>{node.children.map((child, index) => block(child, index, context))}</blockquote>;
    case 'list': {
      const tight = !loose(node);
      const items = node.children.map((item, index) => listItem(item, index, tight, context));
      if (!node.ordered) return <ul key={key}>{items}</ul>;
      const start = node.start ?? 1;
      return (
        <ol key={key} {...(start !== 1 ? { start } : {})}>
          {items}
        </ol>
      );
    }
    case 'code':
      return (
        <pre key={key}>
          <code>{node.value ? `${node.value}\n` : ''}</code>
        </pre>
      );
    case 'html':
      // A raw HTML block stays literal text, ending its line like the server's rendering does.
      return <Fragment key={key}>{`${node.value}\n`}</Fragment>;
    case 'table':
      return table(node, key, context);
    case 'definition':
      return null;
    default:
      return 'children' in node ? (
        <Fragment key={key}>{phrasing(node.children as PhrasingContent[], context)}</Fragment>
      ) : null;
  }
}

export function renderMarkdown(source: string, media: MediaRenderer = textMedia): ReactNode[] {
  const tree = parse(source);
  const definitions = new Map<string, Definition>();
  collectDefinitions(tree, definitions);
  const context = { media, definitions };
  return tree.children.map((node, index) => block(node, index, context));
}
