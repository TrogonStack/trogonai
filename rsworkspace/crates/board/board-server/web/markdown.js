async function render(source) {
  const response = await fetch("/board/markdown", {
    method: "POST",
    credentials: "omit",
    redirect: "error",
    headers: {"content-type": "text/plain; charset=utf-8"},
    body: source,
  });
  if (!response.ok) throw new Error("Could not render Markdown");
  return response.text();
}

export function webLink(value) {
  if (!URL.canParse(value)) return null;
  const url = new URL(value);
  return ["http:", "https:"].includes(url.protocol) && !url.username && !url.password ? url : null;
}

const elements = new Set("p h1 h2 h3 h4 h5 h6 blockquote pre code em strong del ol ul li table thead tbody tr th td hr br".split(" "));

function copyContent(parent, children, attachment) {
  for (const child of children) {
    if (child.nodeType === Node.TEXT_NODE) {
      parent.append(child.textContent);
      continue;
    }
    if (child.nodeType !== Node.ELEMENT_NODE) continue;
    const tag = child.localName;
    if (tag === "span" && child.hasAttribute("data-media-ref")) {
      attachment(parent, child.dataset.mediaRef, child.textContent);
      continue;
    }
    if (tag === "input" && child.type === "checkbox") {
      const box = document.createElement("input");
      box.type = "checkbox";
      box.checked = child.checked;
      box.disabled = true;
      box.setAttribute("aria-label", child.parentElement.textContent.trim() || "Task");
      parent.append(box);
      continue;
    }
    if (tag === "a") {
      const url = webLink(child.getAttribute("href"));
      if (url) {
        const link = document.createElement("a");
        link.href = url.href;
        link.rel = "noopener noreferrer";
        link.target = "_blank";
        if (child.title) link.title = child.title;
        copyContent(link, child.childNodes, attachment);
        parent.append(link);
      } else {
        copyContent(parent, child.childNodes, attachment);
      }
      continue;
    }
    if (!elements.has(tag)) continue;
    const element = document.createElement(tag);
    if (tag === "ol" && child.hasAttribute("start")) element.start = child.start;
    const alignment = child.align || child.style.textAlign;
    if (["th", "td"].includes(tag) && ["left", "right", "center"].includes(alignment)) {
      element.style.textAlign = alignment;
    }
    copyContent(element, child.childNodes, attachment);
    parent.append(element);
  }
}

export function renderMarkdown(source, files = [], loadFile) {
  const article = document.createElement("article");
  article.className = "artifact-markdown";
  const template = document.createElement("template");
  render(source).then(markup => {
    template.innerHTML = markup;
    const loaded = new Map();
    function renderFile(parent, file, label) {
      if (!file || !loadFile || !["image/png","image/jpeg","image/gif","image/webp","video/mp4","video/webm"].includes(file.contentType)) {
        parent.append(label);
        return;
      }
      const video = file.contentType.startsWith("video/");
      const element = document.createElement(video ? "video" : "img");
      if (video) {
        element.controls = true;
        element.setAttribute("aria-label", label || file.name);
      } else {
        element.alt = label || file.name;
      }
      parent.append(element);
      if (!loaded.has(file.id)) loaded.set(file.id, loadFile(file.id));
      loaded.get(file.id).then(upload => {
        element.src = "data:" + file.contentType + ";base64," + upload.content;
      }).catch(() => element.replaceWith("Could not load " + file.name));
    }
    copyContent(article, template.content.childNodes, (parent, ref, label) => {
      let file;
      if (ref.startsWith("board-media:")) {
        file = files.find(f => f.id === ref.slice("board-media:".length));
      } else if (!/^[a-z][a-z\d+.\-]*:/i.test(ref) && !ref.startsWith("/") && !ref.includes("\\")) {
        try {
          const name = decodeURIComponent(ref.split("/").at(-1));
          file = files.find(f => f.name === name);
        } catch {}
      }
      renderFile(parent, file, label);
    });
    for (const file of files) {
      if (!loaded.has(file.id)) renderFile(article, file, file.name);
    }
  }).catch(() => {
    const original = document.createElement("pre");
    original.textContent = source;
    article.replaceChildren(original);
  });
  return article;
}
