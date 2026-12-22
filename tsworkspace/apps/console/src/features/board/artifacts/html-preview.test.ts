import { describe, expect, it } from 'vitest';

import { frameDocument, previewDocument } from './html-preview';

const parse = (markup: string) => {
  const host = document.createElement('div');
  host.innerHTML = markup;
  return host;
};

describe('previewDocument', () => {
  it('keeps structure and form controls but drops loaders, links and forms', () => {
    const { markup, scripts } = previewDocument(
      '<h2>Build finished</h2><details><summary>Verification</summary><label><input type="checkbox" checked>Reviewed</label></details>' +
        '<img src="https://x.invalid/logo"><a href="https://x.invalid/d">Details</a><form action="/x"><input type="password"></form><iframe src="x"></iframe>',
    );
    const host = parse(markup);
    expect(scripts).toBe(false);
    expect(host.querySelector('h2')?.textContent).toBe('Build finished');
    expect(host.querySelector('input[type=checkbox]')).toHaveProperty('defaultChecked', true);
    expect(host.querySelector('img,a,script,form,iframe,input[type=password]')).toBeNull();
  });

  it('strips scripts and inline handlers and reports that it did', () => {
    const { markup, scripts } = previewDocument(
      '<button id="add" onclick="alert(1)">Add one</button><output id="count">0</output><script>fetch("/x")</script>' +
        '<input id="name" oninput="x()"><span style="background:url(x)" class="c">styled</span>',
    );
    const host = parse(markup);
    expect(scripts).toBe(true);
    expect(host.querySelector('script,[onclick],[oninput],[style],[class]')).toBeNull();
    expect(host.querySelector('button')?.id).toBe('add');
    expect(host.querySelector('button')?.textContent).toBe('Add one');
  });

  it('drops ids that are not plain identifiers', () => {
    const host = parse(previewDocument('<div id="x y"></div><div id="ok-1"></div>').markup);
    expect(host.querySelectorAll('[id]')).toHaveLength(1);
    expect(host.querySelector('#ok-1')).not.toBeNull();
  });

  it('wraps the markup in a document that blocks every fetch', () => {
    expect(frameDocument('<p>x</p>')).toContain("default-src 'none'");
  });
});
