import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { Markdown, safeHref } from './markdown';

describe('Markdown', () => {
  it('renders structure without ever creating markup from raw html', () => {
    const { container } = render(
      <Markdown
        source={
          '# Title\n\n<script>alert(1)</script> and <img src=x onerror=alert(1)>\n\n- [x] done\n- [ ] todo\n\n`code` **bold** ~~gone~~'
        }
      />,
    );
    expect(screen.getByRole('heading', { name: 'Title' })).toBeTruthy();
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('<script>alert(1)</script>');
    expect(screen.getByLabelText('Completed task')).toHaveProperty('disabled', true);
    expect(screen.getByLabelText('Open task')).toHaveProperty('checked', false);
    expect(container.querySelector('code')?.textContent).toBe('code');
    expect(container.querySelector('del')?.textContent).toBe('gone');
  });

  it('links only safe http urls and opens them without an opener', () => {
    const { container } = render(
      <Markdown source="[ok](https://example.com/a) [js](javascript:alert(1)) [creds](https://u:p@example.com)" />,
    );
    const links = container.querySelectorAll('a');
    expect(links).toHaveLength(1);
    expect(links[0]?.getAttribute('rel')).toBe('noopener noreferrer');
    expect(links[0]?.getAttribute('target')).toBe('_blank');
    expect(safeHref('data:text/html,x')).toBeUndefined();
  });

  it('renders tables with alignment', () => {
    const { container } = render(<Markdown source={'| a | b |\n| :-- | --: |\n| 1 | 2 |'} />);
    const heads = container.querySelectorAll('th');
    expect(heads[0]?.style.textAlign).toBe('left');
    expect(heads[1]?.style.textAlign).toBe('right');
    expect(container.querySelectorAll('td')).toHaveLength(2);
  });
});
