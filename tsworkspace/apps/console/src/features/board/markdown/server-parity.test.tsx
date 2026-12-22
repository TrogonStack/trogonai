import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { renderMarkdown } from './render';
import fixtureSource from './server-parity.json?raw';
import { webLink } from './web-link';

// Each fixture holds a source and the exact HTML the Board server's Markdown renderer produced for it;
// the server's own tests assert that HTML. The Board page sanitized that HTML into a fixed set of
// elements (web/markdown.js copyContent), so parity means the Console renders the same sanitized tree.
const fixtures = JSON.parse(fixtureSource) as { name: string; source: string; html: string }[];

const elements = new Set(
  'p h1 h2 h3 h4 h5 h6 blockquote pre code em strong del ol ul li table thead tbody tr th td hr br'.split(' '),
);
const voids = new Set(['hr', 'br']);
const alignments = ['left', 'right', 'center'];
const blockTags = /\s*(<\/?(?:p|h[1-6]|blockquote|pre|ol|ul|li|table|thead|tbody|tr|th|td|hr|br|input)\b[^>]*>)\s*/g;
const preserved: Record<string, string> = { '\n': '\uE001', ' ': '\uE002', '\t': '\uE003' };

const escape = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const attribute = (text: string) => escape(text).replace(/"/g, '&quot;');
const collapse = (text: string) => text.replace(/\s+/g, ' ').trim();

class Canonical {
  private readonly parts: string[] = [];

  text(value: string, inPre: boolean) {
    const escaped = escape(value);
    this.parts.push(inPre ? escaped.replace(/[\n \t]/g, (c) => preserved[c]!) : escaped);
  }

  media(reference: string, label: string) {
    this.parts.push(escape(`[media:${reference}|${label}]`));
  }

  checkbox(checked: boolean, label: string) {
    this.parts.push(`<input${checked ? ' checked' : ''} label="${attribute(collapse(label))}">`);
  }

  open(tag: string, attributes = '') {
    this.parts.push(`<${tag}${attributes}>`);
  }

  close(tag: string) {
    if (!voids.has(tag)) this.parts.push(`</${tag}>`);
  }

  toString() {
    return this.parts
      .join('')
      .replace(/\s+/g, ' ')
      .replace(blockTags, '$1')
      .trim()
      .replace(/[\uE001-\uE003]/g, (c) => Object.keys(preserved).find((k) => preserved[k] === c)!);
  }
}

const cellAlign = (tag: string, align: string) =>
  ['th', 'td'].includes(tag) && alignments.includes(align) ? ` align="${align}"` : '';

// A port of the Board page's copyContent: what the page kept of the server's HTML.
function fromServer(nodes: NodeListOf<ChildNode>, out: Canonical, inPre = false) {
  for (const child of nodes) {
    if (child.nodeType === Node.TEXT_NODE) {
      out.text(child.textContent ?? '', inPre);
      continue;
    }
    if (!(child instanceof HTMLElement)) continue;
    const tag = child.localName;
    if (tag === 'span' && child.hasAttribute('data-media-ref')) {
      out.media(child.dataset.mediaRef ?? '', child.textContent ?? '');
      continue;
    }
    if (child instanceof HTMLInputElement && child.type === 'checkbox') {
      out.checkbox(child.checked, child.parentElement?.textContent?.trim() || 'Task');
      continue;
    }
    if (tag === 'a') {
      const url = webLink(child.getAttribute('href') ?? '');
      if (url) {
        out.open('a', ` href="${attribute(url.href)}"${child.title ? ` title="${attribute(child.title)}"` : ''}`);
        fromServer(child.childNodes, out, inPre);
        out.close('a');
      } else {
        fromServer(child.childNodes, out, inPre);
      }
      continue;
    }
    if (!elements.has(tag)) continue;
    const start = tag === 'ol' && child.hasAttribute('start') ? ` start="${(child as HTMLOListElement).start}"` : '';
    const align = cellAlign(tag, child.getAttribute('align') || child.style.textAlign);
    out.open(tag, start + align);
    fromServer(child.childNodes, out, inPre || tag === 'pre');
    out.close(tag);
  }
}

const allowedAttributes: Record<string, readonly string[]> = {
  a: ['href', 'target', 'rel', 'title'],
  input: ['type', 'checked', 'disabled', 'readonly', 'aria-label'],
  ol: ['start'],
  th: ['style'],
  td: ['style'],
  span: ['data-parity-media'],
};

// What the Console rendered, in the same form. Any element or attribute outside the Board page's
// allowlist fails the test, so the parity check also guards the renderer's output surface.
function fromConsole(nodes: NodeListOf<ChildNode>, out: Canonical, inPre = false) {
  for (const child of nodes) {
    if (child.nodeType === Node.TEXT_NODE) {
      out.text(child.textContent ?? '', inPre);
      continue;
    }
    if (!(child instanceof HTMLElement)) throw new Error(`unexpected node ${child.nodeName}`);
    const tag = child.localName;
    for (const name of child.getAttributeNames()) {
      if (!allowedAttributes[tag]?.includes(name)) throw new Error(`unexpected attribute ${name} on ${tag}`);
    }
    if (tag === 'span' && child.hasAttribute('data-parity-media')) {
      out.media(child.dataset.parityMedia ?? '', child.textContent ?? '');
      continue;
    }
    if (child instanceof HTMLInputElement) {
      expect(child.type).toBe('checkbox');
      expect(child.disabled).toBe(true);
      out.checkbox(child.checked, child.getAttribute('aria-label') ?? '');
      continue;
    }
    if (tag === 'a') {
      const href = child.getAttribute('href') ?? '';
      expect(webLink(href)?.href).toBe(href);
      expect(child.getAttribute('target')).toBe('_blank');
      expect(child.getAttribute('rel')).toBe('noopener noreferrer');
      out.open('a', ` href="${attribute(href)}"${child.title ? ` title="${attribute(child.title)}"` : ''}`);
      fromConsole(child.childNodes, out, inPre);
      out.close('a');
      continue;
    }
    if (!elements.has(tag)) throw new Error(`unexpected element ${tag}`);
    const start = tag === 'ol' && child.hasAttribute('start') ? ` start="${child.getAttribute('start')}"` : '';
    out.open(tag, start + cellAlign(tag, child.style.textAlign));
    fromConsole(child.childNodes, out, inPre || tag === 'pre');
    out.close(tag);
  }
}

function serverTree(html: string) {
  const template = document.createElement('template');
  template.innerHTML = html;
  const out = new Canonical();
  fromServer(template.content.childNodes, out);
  return out.toString();
}

function consoleTree(source: string) {
  const { container } = render(
    <>
      {renderMarkdown(source, (reference, label) => (
        <span data-parity-media={reference}>{label}</span>
      ))}
    </>,
  );
  const out = new Canonical();
  fromConsole(container.childNodes, out);
  return out.toString();
}

describe('Markdown parity with the Board server renderer', () => {
  it('covers every fixture', () => {
    expect(fixtures.length).toBeGreaterThan(10);
  });

  it.each(fixtures)('renders $name like the Board page', ({ source, html }) => {
    expect(consoleTree(source)).toBe(serverTree(html));
  });
});
