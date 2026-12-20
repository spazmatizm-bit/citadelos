#!/usr/bin/env python3
"""Regenerate the static HTML documentation pages under web/.

Requires cmark (CommonMark -> HTML) and groff (-Thtml -mandoc).
Run from anywhere: python3 web/tools/build_docs.py
"""

from __future__ import annotations

import html
import re
import subprocess
from pathlib import Path
from urllib.parse import urlsplit

WEB = Path(__file__).resolve().parents[1]
ROOT = WEB.parent


def run(*args: str) -> str:
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def slugify(text: str) -> str:
    text = html.unescape(re.sub(r"<[^>]+>", "", text)).strip().lower()
    text = re.sub(r"[^a-z0-9]+", "-", text).strip("-")
    return text or "section"


def add_heading_ids(fragment: str) -> tuple[str, list[tuple[int, str, str]]]:
    used: set[str] = set()
    headings: list[tuple[int, str, str]] = []

    def replace(match: re.Match[str]) -> str:
        level = int(match.group(1))
        inner = match.group(2).strip()
        base = slugify(inner)
        slug = base
        n = 2
        while slug in used:
            slug = f"{base}-{n}"
            n += 1
        used.add(slug)
        headings.append((level, slug, inner))
        return f'<h{level} id="{slug}">{inner}<a class="heading-anchor" href="#{slug}" aria-label="Permalink">#</a></h{level}>'

    return re.sub(r"<h([1-3])>(.*?)</h\1>", replace, fragment, flags=re.S), headings


def wrap_tables(fragment: str) -> str:
    return fragment.replace("<table>", '<div class="table-wrap"><table>').replace(
        "</table>", "</table></div>"
    )


def render_markdown(path: Path, link_rewrites: dict[str, str] | None = None) -> tuple[str, list[tuple[int, str, str]]]:
    fragment = run("cmark", "--unsafe", str(path))
    if link_rewrites:
        for old, new in link_rewrites.items():
            fragment = fragment.replace(f'href="{old}"', f'href="{new}"')
    fragment, headings = add_heading_ids(fragment)
    return wrap_tables(fragment), headings


def toc_group(title: str, items: list[tuple[str, str]]) -> str:
    links = "\n".join(
        f'              <li><a href="#{slug}">{label}</a></li>' for slug, label in items
    )
    return f"""          <div class="handbook-group">
            <p class="handbook-group-title">{title}</p>
            <ul>
{links}
            </ul>
          </div>"""


def doc_page(
    *,
    prefix: str,
    output_rel: str,
    title: str,
    description: str,
    sidebar_title: str,
    sidebar_version: str,
    sidebar_nav: str,
    crumb_tail: str,
    article: str,
    article_class: str = "doc-article",
    sidebar_href: str | None = None,
) -> str:
    p = prefix
    sidebar_head_link = sidebar_href or f"{output_rel}"
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{html.escape(title)}</title>
  <meta name="description" content="{html.escape(description)}">
  <meta name="theme-color" content="#181a1d">
  <link rel="icon" type="image/png" href="{p}assets/favicon.png">
  <link rel="stylesheet" href="{p}assets/styles.css">
</head>
<body class="handbook-page doc-page">
  <a class="skip-link" href="#doc-content">Skip to content</a>

  <header class="site-header">
    <div class="container header-inner">
      <a class="brand" href="{p}index.html" aria-label="CitadelOS home">
        <img class="brand-mark" src="{p}assets/logo.png" alt="" width="32" height="32">
        <span>CitadelOS</span>
      </a>

      <button class="nav-toggle" type="button" aria-expanded="false" aria-controls="primary-nav">
        <span class="nav-toggle-bars" aria-hidden="true"></span>
        Menu
      </button>

      <nav class="primary-nav" id="primary-nav" aria-label="Primary">
        <a href="{p}index.html">Home</a>
        <a href="{p}index.html#news">News</a>
        <a href="{p}index.html#downloads">Downloads</a>
        <a href="{p}index.html#packages">Packages</a>
        <a href="{p}handbook.html">Handbook</a>
        <a href="{p}index.html#docs">Documentation</a>
        <a href="{p}index.html#community">Community</a>
        <a class="nav-github" href="https://github.com/spazmatizm-bit/citadelos" rel="noreferrer">
          <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" fill="currentColor"><path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.6 7.6 0 0 1 2-.27c.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"/></svg>
          GitHub
        </a>
      </nav>
    </div>
  </header>

  <div class="handbook-shell">
    <div class="container handbook-layout">
      <aside class="handbook-sidebar" id="handbook-sidebar" aria-label="Documentation contents">
        <div class="handbook-sidebar-head">
          <a href="{sidebar_head_link}" class="handbook-title-link">{html.escape(sidebar_title)}</a>
          <span class="handbook-version">{html.escape(sidebar_version)}</span>
        </div>

        <nav class="handbook-nav" aria-label="Documentation sections">
{sidebar_nav}
        </nav>
      </aside>

      <main class="handbook-main" id="doc-content">
        <div class="handbook-topbar">
          <button class="handbook-toc-toggle" type="button" aria-expanded="false" aria-controls="handbook-sidebar">
            <span class="nav-toggle-bars" aria-hidden="true"></span>
            Contents
          </button>
          <div class="handbook-crumb" aria-label="Breadcrumb">
            <a href="{p}index.html">CitadelOS</a>
            <span aria-hidden="true">/</span>
            <span>{crumb_tail}</span>
          </div>
        </div>

        <article class="{article_class}">
{article}
        </article>
      </main>
    </div>
  </div>

  <footer class="site-footer">
    <div class="container footer-inner">
      <div class="footer-brand">
        <img src="{p}assets/logo.png" alt="" width="28" height="28">
        <span>CitadelOS</span>
        <p>A modern, general-purpose Linux distribution.</p>
      </div>
      <div class="footer-links">
        <a href="{p}index.html#downloads">Downloads</a>
        <a href="{p}index.html#packages">Packages</a>
        <a href="{p}handbook.html">Handbook</a>
        <a href="{p}readme.html">CIT Reference</a>
        <a href="https://github.com/spazmatizm-bit/citadelos" rel="noreferrer">GitHub</a>
      </div>
    </div>
    <div class="container footer-bottom">
      <p>CitadelOS 0.1 · Built on Arch Linux with systemd, CachyOS and CIT.</p>
      <p><a href="#doc-content">Back to top ↑</a></p>
    </div>
  </footer>

  <script src="{p}assets/site.js"></script>
</body>
</html>
"""


def docs_links(prefix: str) -> str:
    return f"""          <div class="handbook-group">
            <p class="handbook-group-title">Documentation</p>
            <ul>
              <li><a href="{prefix}handbook.html">Handbook</a></li>
              <li><a href="{prefix}readme.html">CIT Reference</a></li>
              <li><a href="{prefix}cit-mk.html">cit-mk Reference</a></li>
              <li><a href="{prefix}changelog.html">Changelog</a></li>
              <li><a href="{prefix}man/index.html">Manual pages</a></li>
            </ul>
          </div>"""


def build_markdown_page(
    *,
    source: Path,
    output_rel: str,
    title: str,
    description: str,
    sidebar_title: str,
    sidebar_version: str,
    crumb_tail: str,
    link_rewrites: dict[str, str] | None = None,
    include_docs_links: bool = True,
) -> None:
    fragment, headings = render_markdown(source, link_rewrites)
    h2 = [(slug, label) for level, slug, label in headings if level == 2]
    nav_parts = [toc_group("On this page", h2)] if h2 else []
    if include_docs_links:
        nav_parts.append(docs_links(""))
    page = doc_page(
        prefix="",
        output_rel=output_rel,
        title=title,
        description=description,
        sidebar_title=sidebar_title,
        sidebar_version=sidebar_version,
        sidebar_nav="\n\n".join(nav_parts),
        crumb_tail=f'<a href="index.html#docs">Documentation</a> <span aria-hidden="true">/</span> {crumb_tail}',
        article=fragment,
    )
    (WEB / output_rel).write_text(page)


MANUAL_PAGES = [
    ("cit", "cit(1)", "Universal package manager: repositories, host installs, source builds and compatibility."),
    ("cit-installer", "cit-installer(1)", "Numbered-menu interactive installer wizard for CitadelOS, including dual-boot."),
    ("setup-desktop", "setup-desktop(1)", "Install LXQt, XFCE4 or Openbox on an existing CitadelOS system with cit."),
    ("cit-bootstrap", "cit-bootstrap(1)", "First installer stage: storage plan, downloads, extraction, fstab and state."),
    ("cit-chroot", "cit-chroot(1)", "Second installer stage: users, initramfs, bootloader, Secure Boot and systemd services."),
    ("cit-mk", "cit-mk(1)", "Repository maintenance, package manifests, rootfs composition and live ISOs."),
]


def build_manual_index() -> None:
    cards = "\n".join(
        f"""            <a class="manual-card" href="{name}.html">
              <span class="manual-card-title">{label}</span>
              <span class="manual-card-desc">{html.escape(description)}</span>
            </a>"""
        for name, label, description in MANUAL_PAGES
    )
    article = f"""          <header class="handbook-intro">
            <p class="section-kicker">Manual pages</p>
            <h1>Manual pages</h1>
            <p class="handbook-lede">The same reference pages installed under <code>/usr/share/man/man1/</code> in CitadelOS, rendered for the browser.</p>
          </header>

          <div class="manual-grid">
{cards}
          </div>

          <div class="callout">
            <p>From a running CitadelOS system you can read the roff originals with
            <code>man cit</code>, <code>man cit-installer</code>, <code>man setup-desktop</code>,
            <code>man cit-bootstrap</code>, <code>man cit-chroot</code> or <code>man cit-mk</code>.</p>
          </div>
"""
    nav = f"""          <div class="handbook-group">
            <p class="handbook-group-title">Manual pages</p>
            <ul>
{chr(10).join(f'              <li><a href="{name}.html">{label}</a></li>' for name, label, _ in MANUAL_PAGES)}
            </ul>
          </div>

{docs_links("../")}"""
    page = doc_page(
        prefix="../",
        output_rel="man/index.html",
        title="Manual pages — CitadelOS",
        description="Manual pages for CIT, the CitadelOS installer stages and cit-mk.",
        sidebar_title="Manual pages",
        sidebar_version="CIT 0.2.0",
        sidebar_nav=nav,
        crumb_tail=f'<a href="../index.html#docs">Documentation</a> <span aria-hidden="true">/</span> Manuals',
        article=article,
        article_class="doc-article manual-index",
        sidebar_href="../handbook.html#manuals",
    )
    (WEB / "man" / "index.html").write_text(page)


def build_man_page(name: str, title_text: str, descriptions: dict[str, str]) -> None:
    raw = run("groff", "-Thtml", "-mandoc", str(ROOT / "man" / f"{name}.1"))
    body = re.search(r"<body>(.*)</body>", raw, flags=re.S)
    assert body, name
    fragment = body.group(1)
    # Drop groff's own title / top navigation list up to the first horizontal rule.
    fragment = re.sub(r"^.*?<hr>\s*", "", fragment, flags=re.S)
    # Give anchors slugified ids that work in CSS selectors and the table of contents.
    def replace_anchor(match: re.Match[str]) -> str:
        return f'<span id="{slugify(match.group(1))}"></span>'

    fragment = re.sub(r'<a name="([^"]+)"></a>', replace_anchor, fragment)

    sections = re.findall(r'<h2>\s*(.*?)\s*<span id="([^"]+)"></span>\s*</h2>', fragment, flags=re.S)
    toc_items = [(anchor, re.sub(r"<[^>]+>", "", label).strip()) for label, anchor in sections]

    manual_names = ["cit", "cit-installer", "setup-desktop", "cit-bootstrap", "cit-chroot", "cit-mk"]
    manual_links = "\n".join(
        f'              <li><a href="{m}.html">{m}(1)</a></li>' for m in manual_names
    )
    nav_parts = [
        toc_group("On this page", toc_items),
        f"""          <div class="handbook-group">
            <p class="handbook-group-title">Manual pages</p>
            <ul>
{manual_links}
            </ul>
          </div>""",
        docs_links("../"),
    ]

    article = f"""          <header class="handbook-intro">
            <p class="section-kicker">Manual page</p>
            <h1>{html.escape(title_text)}</h1>
            <p class="handbook-lede">{html.escape(descriptions[name])}</p>
          </header>

{fragment}"""
    page = doc_page(
        prefix="../",
        output_rel=f"man/{name}.html",
        title=f"{title_text} — CitadelOS",
        description=descriptions[name],
        sidebar_title="Manual pages",
        sidebar_version="CIT 0.2.0",
        sidebar_nav="\n\n".join(nav_parts),
        crumb_tail=f'<a href="../index.html#docs">Documentation</a> <span aria-hidden="true">/</span> <a href="cit.html">Manuals</a> <span aria-hidden="true">/</span> {html.escape(name)}(1)',
        article=article,
        article_class="doc-article man-article",
        sidebar_href="../handbook.html#manuals",
    )
    (WEB / "man" / f"{name}.html").write_text(page)


def main() -> None:
    (WEB / "man").mkdir(parents=True, exist_ok=True)

    build_markdown_page(
        source=ROOT / "README.md",
        output_rel="readme.html",
        title="CIT Reference — CitadelOS",
        description="CIT reference manual: features, installation, commands, host installs, source builds, configuration, hooks, compatibility and troubleshooting.",
        sidebar_title="CIT Reference",
        sidebar_version="CIT 0.2.0",
        crumb_tail="CIT Reference",
        link_rewrites={"cit-mk/README.md": "cit-mk.html"},
    )

    build_markdown_page(
        source=ROOT / "CHANGELOG.md",
        output_rel="changelog.html",
        title="Changelog — CitadelOS",
        description="Notable changes to CIT and CitadelOS.",
        sidebar_title="Changelog",
        sidebar_version="CIT 0.2.0",
        crumb_tail="Changelog",
    )

    build_markdown_page(
        source=ROOT / "cit-mk" / "README.md",
        output_rel="cit-mk.html",
        title="cit-mk Reference — CitadelOS",
        description="cit-mk reference: repository maintenance, image specs, rootfs and ISO builds.",
        sidebar_title="cit-mk Reference",
        sidebar_version="cit-mk 0.2.0",
        crumb_tail="cit-mk Reference",
    )

    descriptions = {
        "cit": "The universal Linux package manager: multi-format repos, host-merged installs, source builds and compatibility shims.",
        "cit-installer": "Numbered-menu interactive installer wizard for CitadelOS, including erase-disk and dual-boot modes.",
        "setup-desktop": "Install LXQt, XFCE4 or Openbox on an existing CitadelOS system with cit and enable the display manager with systemd.",
        "cit-bootstrap": "First installer stage: storage plan, package download and verification, extraction, fstab and install state.",
        "cit-chroot": "Second installer stage: system configuration, users, initramfs, bootloader, Secure Boot and systemd services.",
        "cit-mk": "Repository maintenance, package manifest tools, rootfs composition and live ISO image builder.",
    }
    build_manual_index()
    for name, label, _description in MANUAL_PAGES:
        build_man_page(name, label, descriptions)

    print("Generated web docs: readme.html, changelog.html, cit-mk.html, man/*.html")


if __name__ == "__main__":
    main()
