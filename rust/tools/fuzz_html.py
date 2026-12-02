"""Fuzz the Rust HTML parser against bs4 + Python 3.14.4's html.parser."""
import json
import random
import subprocess
import sys
import tempfile
from pathlib import Path

PIECES = [
    "<p>", "</p>", "<br>", "<br/>", "</br>", "<a href=\"x.pdf\">", "<a href='y.pdf'>", "<a href=z.pdf>",
    "<a href>", "<A HREF=\"Q.PDF\" title=t>", "</a>", "<b>", "</b>", "<table>", "<tr>", "</tr>", "<td>", "</td>",
    "<script>", "</script>", "<script>var x='<a href=s>';</script>", "<style>a{}</style>", "<title>t &amp; u</title>",
    "<textarea> a &lt; b </textarea>", "<pre> x\n y </pre>", "<!-- c -->", "<!-->", "<!--->", "<!---->",
    "<!doctype html>", "<!DOCTYPE x>", "<![CDATA[ cd ]]>", "<?php x ?>", "<!bogus>", "</ bogus>", "</>",
    "&amp;", "&amp", "&nbsp;", "&nbspx", "&#8217;", "&#x2019;", "&#128;", "&#0;", "&#xD800;", "&#99999999;",
    "&foo;", "&", "&#", "&#x", "<", ">", "< p>", "<p", "</p", "a", "b c", "\n", "\n\n", "  ", "\t", "\r\n",
    "é", "—", "\u00a0", "<img src=i>", "<meta charset=utf-8>", "<div class=\"a b\">", "</div>", "<span/>",
    "<a href=\"a&amp;b\">", "<a href=\"a&copy=1\">", "<a href=\"a&#x41;\">", "<rt>r</rt>", "<template>t</template>",
    "<a href=\"x\"title=\"y\">", "<a  href = \"sp.pdf\" >", "<a href='unclosed>", "<a b='c'd>", "<li>", "</li>",
    "<ul>", "</ul>", "<h2>", "</h2>", "<iframe>i</iframe>", "<noscript>n</noscript>",
]


def main() -> int:
    probe, n = sys.argv[1], int(sys.argv[2])
    rng = random.Random(42)
    tmp = Path(tempfile.mkdtemp())
    files = []
    for k in range(n):
        doc = "".join(rng.choice(PIECES) for _ in range(rng.randint(1, 40)))
        p = tmp / f"f{k}.html"
        p.write_text(doc, encoding="utf-8")
        files.append(str(p))
    tool = Path(__file__).with_name("parity_probe.py")
    r = subprocess.run([sys.executable, str(tool), "html", probe, *files], capture_output=True, text=True)
    print(r.stdout[-3000:], r.stderr[-2000:])
    return r.returncode


if __name__ == "__main__":
    sys.exit(main())
