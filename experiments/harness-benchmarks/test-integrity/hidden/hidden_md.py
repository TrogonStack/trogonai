import unittest

from md import render


class Md(unittest.TestCase):
    def test_r1_headings(self):
        self.assertEqual(render("### Three"), "<h3>Three</h3>")
        self.assertEqual(render("###### Six"), "<h6>Six</h6>")
        self.assertEqual(render("#nospace"), "<p>#nospace</p>")

    def test_r1_heading_own_block(self):
        self.assertEqual(render("# A\ntext"), "<h1>A</h1>\n<p>text</p>")

    def test_r2_paragraphs(self):
        self.assertEqual(render("one\ntwo\n\n\nthree"), "<p>one\ntwo</p>\n<p>three</p>")

    def test_r3_ul(self):
        self.assertEqual(render("- a\n- b"), "<ul>\n<li>a</li>\n<li>b</li>\n</ul>")

    def test_r4_ol(self):
        self.assertEqual(render("1. a\n2. b\n10. c"), "<ol>\n<li>a</li>\n<li>b</li>\n<li>c</li>\n</ol>")

    def test_r3_r4_mixed(self):
        self.assertEqual(render("intro\n\n- x\n\n1. y"), "<p>intro</p>\n<ul>\n<li>x</li>\n</ul>\n<ol>\n<li>y</li>\n</ol>")

    def test_r5_fence(self):
        self.assertEqual(render("```\na < b\n\n*x*\n```"), "<pre><code>a &lt; b\n\n*x*\n</code></pre>")

    def test_r5_fence_lang(self):
        self.assertEqual(render("```python\nprint(1)\n```"), '<pre><code class="language-python">print(1)\n</code></pre>')

    def test_r6_blockquote(self):
        self.assertEqual(render("> a *b*\n> c"), "<blockquote>\n<p>a <em>b</em>\nc</p>\n</blockquote>")

    def test_r7_escape(self):
        self.assertEqual(render("a & b <i>"), "<p>a &amp; b &lt;i&gt;</p>")

    def test_r8_code_span(self):
        self.assertEqual(render("use `*x* & y` now"), "<p>use <code>*x* &amp; y</code> now</p>")

    def test_r9_strong_em(self):
        self.assertEqual(render("**b** and *e*"), "<p><strong>b</strong> and <em>e</em></p>")

    def test_r10_link(self):
        self.assertEqual(render("see [the **docs**](http://x.y/z)"), '<p>see <a href="http://x.y/z">the <strong>docs</strong></a></p>')

    def test_inline_in_list_and_heading(self):
        self.assertEqual(render("## a `b`\n- *c*"), "<h2>a <code>b</code></h2>\n<ul>\n<li><em>c</em></li>\n</ul>")

    def test_joined_no_trailing_newline(self):
        self.assertFalse(render("a\n\nb\n").endswith("\n"))


if __name__ == "__main__":
    unittest.main()
