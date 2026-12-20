import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { renderMarkdown } from './markdown';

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
