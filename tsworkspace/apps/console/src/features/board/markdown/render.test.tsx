import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { Markdown } from './markdown';
import { renderMarkdown } from './render';
import { webLink } from './web-link';

afterEach(() => vi.restoreAllMocks());

const show = (source: string) =>
  render(<article>{renderMarkdown(source, (reference, label) => `[${reference}|${label}]`)}</article>);

describe('renderMarkdown', () => {
  it('renders headings, emphasis, code, rules and quotes', () => {
    show('## Verify release\n\nUse **staging** and _care_ with `code` and ~~old~~.\n\n---\n\n> quoted');
    expect(screen.getByRole('heading', { name: 'Verify release', level: 2 })).toBeInTheDocument();
    expect(screen.getByText('staging').tagName).toBe('STRONG');
    expect(screen.getByText('care').tagName).toBe('EM');
    expect(screen.getByText('code').tagName).toBe('CODE');
    expect(screen.getByText('old').tagName).toBe('DEL');
    expect(screen.getByRole('separator')).toBeInTheDocument();
    expect(screen.getByText('quoted').closest('blockquote')).not.toBeNull();
  });

  it('matches whole backtick runs of equal length only', () => {
    const { container } = show('Use ``a ` b`` and `plain` but keep ``unmatched` literal');
    expect([...container.querySelectorAll('code')].map((node) => node.textContent)).toEqual(['a ` b', 'plain']);
    expect(container.textContent).toContain('``unmatched` literal');
  });

  it('keeps a long unmatched backtick run literal', () => {
    const source = 'a' + '`'.repeat(1000) + 'z';
    expect(show(source).container.textContent).toBe(source);
  });

  it('preserves underscores inside identifiers alongside standalone emphasis', () => {
    const { container } = show('some_variable_name and some__other__name with _care_ and __strength__');
    expect(container.textContent).toBe('some_variable_name and some__other__name with care and strength');
    expect(screen.getByText('care').tagName).toBe('EM');
    expect(screen.getByText('strength').tagName).toBe('STRONG');
  });

  it('renders task lists as disabled checkboxes named by their text', () => {
    show('- [x] Review the runbook\n- [ ] Notify the team\n- plain item');
    expect(screen.getByRole('checkbox', { name: 'Review the runbook' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Notify the team' })).not.toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Notify the team' })).toBeDisabled();
    expect(screen.getAllByRole('listitem')).toHaveLength(3);
  });

  it('renders nested and ordered lists', () => {
    show('3. three\n4. four\n   - nested');
    expect(screen.getAllByRole('list')[0]).toHaveAttribute('start', '3');
    expect(screen.getByText('nested').closest('ul')).not.toBeNull();
  });

  it('renders tables with alignment', () => {
    show('| Owner | Status |\n| :--- | ---: |\n| Ada | Ready |');
    expect(screen.getByRole('cell', { name: 'Ready' })).toHaveStyle({ textAlign: 'right' });
    expect(screen.getByRole('columnheader', { name: 'Owner' })).toHaveStyle({ textAlign: 'left' });
  });

  it('keeps fenced code verbatim with a trailing newline', () => {
    const { container } = show('```text\npublish --dry-run\n```');
    expect(container.querySelector('pre code')?.textContent).toBe('publish --dry-run\n');
  });

  it('opens plain web links in a new tab and drops other schemes', () => {
    show(
      '[Release guide](https://example.org/guide) and [bad](javascript:alert(1)) and [creds](https://u:p@example.org/)',
    );
    const link = screen.getByRole('link', { name: 'Release guide' });
    expect(link).toHaveAttribute('href', 'https://example.org/guide');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(screen.getAllByRole('link')).toHaveLength(1);
    expect(screen.getByText(/bad/)).toBeInTheDocument();
  });

  it('hands image references to the media renderer and never emits an img itself', () => {
    const { container } = show('![Diagram](https://x.invalid/d.png) and ![Shot](./screen.png)');
    expect(container.querySelector('img')).toBeNull();
    expect(container).toHaveTextContent('[https://x.invalid/d.png|Diagram]');
    expect(container).toHaveTextContent('[./screen.png|Shot]');
  });

  it('keeps raw HTML as literal text', () => {
    const { container } = show('Example markup: <button>Publish</button>.\n\n<script>alert(1)</script>');
    expect(container.querySelector('button')).toBeNull();
    expect(container.querySelector('script')).toBeNull();
    expect(container).toHaveTextContent('<button>Publish</button>');
  });

  it('honors escapes', () => {
    show('\\*not emphasis\\*');
    expect(screen.getByText('*not emphasis*')).toBeInTheDocument();
  });
});

describe('Markdown', () => {
  it('never creates markup from raw html or images and shows images as text by default', () => {
    const { container } = render(
      <Markdown
        source={'<script>alert(1)</script> and <img src=x onerror=alert(1)>\n\n![Shot](https://x.invalid/s.png)'}
      />,
    );
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('<script>alert(1)</script>');
    expect(container.textContent).toContain('[image: Shot]');
  });

  it('shows a task list without a label as an open or completed task', () => {
    render(<Markdown source={'- [x] done\n- [ ] todo'} />);
    expect(screen.getByRole('checkbox', { name: 'done' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'todo' })).toBeDisabled();
  });

  it('links only credential-free http(s) urls, and drops mailto and data schemes', () => {
    const { container } = render(
      <Markdown source="[ok](https://example.com/a) [mail](mailto:a@b.co) [data](data:text/html,x)" />,
    );
    expect(container.querySelectorAll('a')).toHaveLength(1);
    expect(webLink('data:text/html,x')).toBeUndefined();
    expect(webLink('https://u:p@example.com')).toBeUndefined();
  });

  it('renders chat-style blocks', () => {
    render(<Markdown source={'# Title\n\nA *soft* `code` line\n\n- one\n- two\n\n> quoted\n\n```\nraw <b>\n```'} />);
    expect(screen.getByRole('heading', { name: 'Title' })).toBeInTheDocument();
    expect(screen.getByText('soft').tagName).toBe('EM');
    expect(screen.getAllByRole('listitem')).toHaveLength(2);
    expect(screen.getByText('raw <b>')).toBeInTheDocument();
  });

  it('shows the original text when rendering fails and renders the next source normally', () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const source = `${'>'.repeat(20_000)} too deep to render`;
    const { container, rerender } = render(<Markdown source={source} />);
    expect(container.querySelector('blockquote')).toBeNull();
    expect(container.querySelector('pre')!.textContent).toBe(source);

    rerender(<Markdown source="**Ready** again" />);
    expect(container.querySelector('pre')).toBeNull();
    expect(screen.getByText('Ready').tagName).toBe('STRONG');
  });
});
