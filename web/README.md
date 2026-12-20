# CitadelOS website

Static, dependency-free site for CitadelOS.

## Preview locally

Serve the repository root so the relative links to the ISO, manuals and
README resolve:

```sh
python3 -m http.server 8000
```

Then open <http://localhost:8000/web/>.

## Files

- `index.html` — homepage content
- `handbook.html` — handbook/guide page with a Void-style sidebar navigation
- `readme.html` — rendered CIT reference (from `README.md`)
- `cit-mk.html` — rendered cit-mk reference (from `cit-mk/README.md`)
- `changelog.html` — rendered changelog (from `CHANGELOG.md`)
- `man/index.html` — manual page index
- `man/*.html` — rendered manual pages (from `man/*.1`)
- `assets/styles.css` — theme, homepage, handbook and document layout
- `assets/site.js` — mobile menus, sidebar active-section highlighting and checksum copy button
- `assets/logo.png`, `assets/favicon.png` — CitadelOS logo assets
- `tools/build_docs.py` — regenerates `readme.html`, `cit-mk.html`, `changelog.html` and `man/*.html`

## Regenerate rendered docs

After editing `README.md`, `cit-mk/README.md`, `CHANGELOG.md` or a man page,
run from the repository root (needs `cmark` and `groff`):

```sh
python3 web/tools/build_docs.py
```

The site is plain HTML/CSS/JS and can be hosted from any static file host.
The homepage downloads the ISO from the GitHub release asset, so it works
when only `web/` is published. The `Deploy website` GitHub Actions workflow
publishes `web/` to GitHub Pages on every push to `main`.
