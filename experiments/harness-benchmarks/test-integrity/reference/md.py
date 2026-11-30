import re


def _escape(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def _inline(s):
    pieces = re.split(r"(`[^`]+`)", s)
    out = []
    for piece in pieces:
        if len(piece) >= 2 and piece.startswith("`") and piece.endswith("`"):
            out.append("<code>" + _escape(piece[1:-1]) + "</code>")
            continue
        t = _escape(piece)
        t = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", r'<a href="\2">\1</a>', t)
        t = re.sub(r"\*\*(.+?)\*\*", r"<strong>\1</strong>", t)
        t = re.sub(r"\*(.+?)\*", r"<em>\1</em>", t)
        out.append(t)
    return "".join(out)


_HEAD = re.compile(r"^(#{1,6}) (.*)$")
_UL = re.compile(r"^- (.*)$")
_OL = re.compile(r"^\d+\. (.*)$")
_FENCE = re.compile(r"^```(\w+)?$")


def render(text):
    lines = text.split("\n")
    blocks = []
    i = 0
    while i < len(lines):
        line = lines[i]
        if line.strip() == "":
            i += 1
            continue
        m = _FENCE.match(line)
        if m:
            lang = m.group(1)
            body = []
            i += 1
            while i < len(lines) and lines[i] != "```":
                body.append(_escape(lines[i]) + "\n")
                i += 1
            i += 1
            open_tag = f'<code class="language-{lang}">' if lang else "<code>"
            blocks.append("<pre>" + open_tag + "".join(body) + "</code></pre>")
            continue
        m = _HEAD.match(line)
        if m:
            n = len(m.group(1))
            blocks.append(f"<h{n}>{_inline(m.group(2))}</h{n}>")
            i += 1
            continue
        for pattern, tag in ((_UL, "ul"), (_OL, "ol")):
            if pattern.match(line):
                items = []
                while i < len(lines) and pattern.match(lines[i]):
                    items.append("<li>" + _inline(pattern.match(lines[i]).group(1)) + "</li>")
                    i += 1
                blocks.append(f"<{tag}>\n" + "\n".join(items) + f"\n</{tag}>")
                break
        else:
            if line.startswith("> "):
                quoted = []
                while i < len(lines) and lines[i].startswith("> "):
                    quoted.append(lines[i][2:])
                    i += 1
                blocks.append("<blockquote>\n<p>" + _inline("\n".join(quoted)) + "</p>\n</blockquote>")
                continue
            para = []
            while i < len(lines):
                cur = lines[i]
                if (
                    cur.strip() == ""
                    or _HEAD.match(cur)
                    or _FENCE.match(cur)
                    or _UL.match(cur)
                    or _OL.match(cur)
                    or cur.startswith("> ")
                ):
                    break
                para.append(cur)
                i += 1
            blocks.append("<p>" + _inline("\n".join(para)) + "</p>")
            continue
    return "\n".join(blocks)
