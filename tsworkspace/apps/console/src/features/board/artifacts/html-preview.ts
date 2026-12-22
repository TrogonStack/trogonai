// Rebuild the preview from inert markup, so navigation and script execution stay outside the frame.
const previewTags = new Set(
  'div span section article button output p br h1 h2 h3 h4 h5 h6 strong em b i s u sub sup ul ol li dl dt dd blockquote pre code hr table thead tbody tr th td caption details summary label select option textarea'.split(
    ' ',
  ),
);
const omitted = new Set(
  'script style template svg math iframe object embed link meta base img audio video source track'.split(' '),
);
const inputTypes = ['text', 'number', 'range', 'checkbox', 'radio', 'date', 'color'];

const safeId = (id: string) => /^[A-Za-z][A-Za-z0-9_.:-]{0,63}$/.test(id);

export interface HtmlPreview {
  markup: string;
  scripts: boolean;
}

export function previewDocument(source: string): HtmlPreview {
  const template = document.createElement('template');
  template.innerHTML = source;
  const clean = document.createElement('div');
  const scripts = template.content.querySelector('script,[onclick],[oninput],[onchange]') !== null;

  function copy(input: Node, target: HTMLElement, depth: number) {
    if (input.nodeType === Node.TEXT_NODE) {
      target.append(document.createTextNode(input.textContent ?? ''));
      return;
    }
    if (!(input instanceof Element)) return;
    const name = input.localName;
    if (omitted.has(name)) return;
    if (depth >= 64) {
      target.append(document.createTextNode(input.textContent ?? ''));
      return;
    }
    let parent = target;
    if (previewTags.has(name)) {
      parent = document.createElement(name);
      if (safeId(input.id)) parent.id = input.id;
      if (input instanceof HTMLLabelElement && input.htmlFor) (parent as HTMLLabelElement).htmlFor = input.htmlFor;
      if (input instanceof HTMLDetailsElement) (parent as HTMLDetailsElement).open = input.hasAttribute('open');
      if (input instanceof HTMLOptionElement) {
        const option = parent as HTMLOptionElement;
        option.defaultSelected = input.hasAttribute('selected');
        if (input.hasAttribute('value')) option.value = input.value;
      }
      if (input instanceof HTMLSelectElement) (parent as HTMLSelectElement).multiple = input.hasAttribute('multiple');
      target.append(parent);
    } else if (name === 'input') {
      const type = input.getAttribute('type') || 'text';
      if (inputTypes.includes(type)) {
        const control = document.createElement('input');
        if (safeId(input.id)) control.id = input.id;
        control.type = type;
        control.defaultValue = input.getAttribute('value') || '';
        control.defaultChecked = input.hasAttribute('checked');
        if (['number', 'range', 'date'].includes(type)) {
          for (const attribute of ['min', 'max', 'step']) {
            const value = input.getAttribute(attribute);
            if (value !== null) control.setAttribute(attribute, value);
          }
        }
        if (type === 'radio') control.name = input.getAttribute('name') || '';
        target.append(control);
      }
      return;
    }
    for (const child of input.childNodes) copy(child, parent, depth + 1);
  }

  for (const child of template.content.childNodes) copy(child, clean, 0);
  return { markup: clean.innerHTML, scripts };
}

const frameHead =
  '<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; base-uri \'none\'; form-action \'none\'">';

export const frameDocument = (markup: string) => frameHead + markup;
