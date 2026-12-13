#!/usr/bin/env python3
"""Write the documentation pages of the site on GitHub Pages, next to the APT repository.

    packaging/docs-site.py OUT [OWNER/REPO]

README.md becomes OUT/index.html; docs/*.md, SECURITY.md, CONTRIBUTING.md and CHANGELOG.md a page each.
The Markdown is rendered by GitHub's own API (gh api markdown, the same HTML GitHub
shows, already sanitized), then put in one template: a bar of the pages, a style sheet of
the site's own and a Content Security Policy that allows no script at all. Links between
these files lead to their pages; links to any other file of the repository lead to it on
GitHub. Runs with the Python standard library and gh only.
"""

import html
import json
import posixpath
import re
import shutil
import subprocess
import sys
from pathlib import Path

# ---------------------------
#   Pages
# ---------------------------
# Each page: the Markdown file (from the root of the repository), the page written, its
# title in the bar.
PAGES = [
    ("README.md", "index.html", "Overview"),
    ("docs/storages.md", "storages.html", "Storages"),
    ("docs/config-as-code.md", "config-as-code.html", "Configuration as code"),
    ("docs/architecture.md", "architecture.html", "Architecture"),
    ("docs/decisions.md", "decisions.html", "Decisions"),
    ("SECURITY.md", "security.html", "Security"),
    ("CONTRIBUTING.md", "contributing.html", "Contributing"),
    ("docs/roadmap.md", "roadmap.html", "Roadmap"),
    ("CHANGELOG.md", "changelog.html", "Changes"),
]

# The site's files copied as they are: (from the repository, to the site).
ASSETS = [("web/logo.svg", "logo.svg"), ("web/favicon.svg", "favicon.svg"), ("packaging/docs.css", "docs.css")]

# No script, no frame, nothing sent anywhere: the pages and the badges' pictures only.
CSP = (
    "default-src 'none'; style-src 'self'; img-src 'self' data: https://img.shields.io https://github.com; "
    "base-uri 'none'; form-action 'none'"
)

# ---------------------------
#   render
# ---------------------------
def render(text: str, repo: str) -> str:
    """The HTML GitHub makes of text, as in the repository repo."""
    body = json.dumps({"text": text, "mode": "markdown", "context": repo})
    done = subprocess.run(
        ["gh", "api", "markdown", "--input", "-"], input=body, capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        sys.exit(f"docs-site: GitHub could not render the Markdown: {done.stderr.strip()}")
    return done.stdout


# ---------------------------
#   relink
# ---------------------------
def relink(page_html: str, source: str, repo: str, root: Path) -> str:
    """page_html with its links mended: to the pages of the site, else to the file on GitHub."""
    pages = {markdown: page for markdown, page, _ in PAGES}

    def mend(match: re.Match) -> str:
        target = html.unescape(match.group(2))
        if re.match(r"^([a-z][a-z0-9+.-]*:|#|//)", target, re.IGNORECASE):
            return match.group(0)
        path, _, anchor = target.partition("#")
        name = posixpath.normpath(posixpath.join(posixpath.dirname(source), path))
        if name in pages:
            new = pages[name]
        else:
            kind = "tree" if (root / name).is_dir() else "blob"
            new = f"https://github.com/{repo}/{kind}/main/{name}"
        new += f"#{anchor}" if anchor else ""
        return f'{match.group(1)}="{html.escape(new, quote=True)}"'

    return re.sub(r'(href)="([^"]*)"', mend, page_html)


# ---------------------------
#   anchor_headings
# ---------------------------
def anchor_headings(page_html: str) -> str:
    """page_html with an id on each heading, made as GitHub makes it: #usb-disks and the like."""
    seen: dict[str, int] = {}

    def anchor(match: re.Match) -> str:
        text = html.unescape(re.sub(r"<[^>]+>", "", match.group(3)))
        slug = re.sub(r"[^\w\- ]", "", text.strip().lower()).replace(" ", "-")
        count = seen.get(slug, 0)
        seen[slug] = count + 1
        slug = f"{slug}-{count}" if count else slug
        return f'<{match.group(1)} id="{html.escape(slug, quote=True)}"{match.group(2)}>{match.group(3)}</{match.group(1)}>'

    return re.sub(r"<(h[1-6])([^>]*)>(.*?)</\1>", anchor, page_html, flags=re.DOTALL)


# ---------------------------
#   alerts
# ---------------------------
def alerts(page_html: str) -> str:
    """page_html with each > [!NOTE], [!WARNING] and the like as GitHub shows it in a file: a box of its kind, titled."""

    def box(match: re.Match) -> str:
        kind = match.group(1).lower()
        # The mark alone in its paragraph, or the first words of the text after it.
        rest = match.group(2).strip()
        rest = rest.removeprefix("</p>") if rest.startswith("</p>") else f"<p>{rest}"
        return f'<div class="markdown-alert markdown-alert-{kind}"><p class="markdown-alert-title">{kind.title()}</p>{rest}</div>'

    return re.sub(
        r"<blockquote>\s*<p>\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](.*?)</blockquote>", box, page_html, flags=re.DOTALL
    )


# ---------------------------
#   uncamo
# ---------------------------
def uncamo(page_html: str) -> str:
    """page_html with each picture from its own address, not through GitHub's proxy, and no inline style (the policy refuses it)."""
    page_html = re.sub(
        r'src="https://camo\.githubusercontent\.com/[^"]*"([^>]*?) data-canonical-src="([^"]*)"', r'src="\2"\1', page_html
    )
    return re.sub(r' style="[^"]*"', "", page_html)


# ---------------------------
#   page
# ---------------------------
def page(title: str, current: str, content: str, version: str, repo: str) -> str:
    """A whole page: the bar of the pages, then content."""
    here = ' aria-current="page"'
    links = "".join(
        f'<a href="{name}"{here if name == current else ""}>{html.escape(label)}</a>' for _, name, label in PAGES
    )
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="{CSP}">
<meta name="referrer" content="no-referrer">
<title>{html.escape(title)} · quickrest</title>
<link rel="icon" href="favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="docs.css">
</head>
<body>
<header>
<a class="brand" href="index.html"><img src="logo.svg" alt="" width="28" height="28"><span>quickrest</span></a>
<nav aria-label="Documentation">{links}</nav>
</header>
<main class="markdown-body">
{content}
</main>
<footer>quickrest {html.escape(version)} · <a href="https://github.com/{repo}">Source on GitHub</a> · GPL-3.0-or-later</footer>
</body>
</html>
"""


# ---------------------------
#   main
# ---------------------------
def main() -> None:
    """Write every page and copy the site's files into the folder named first."""
    if len(sys.argv) not in (2, 3):
        sys.exit("usage: docs-site.py OUT [OWNER/REPO]")
    out = Path(sys.argv[1])
    repo = sys.argv[2] if len(sys.argv) == 3 else "anto294/quickrest"
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        sys.exit(f"docs-site: not a repository: {repo}")
    root = Path(__file__).resolve().parent.parent
    version = re.search(r'^version = "([^"]+)"', (root / "Cargo.toml").read_text(), re.MULTILINE).group(1)
    out.mkdir(parents=True, exist_ok=True)
    for source, target in ASSETS:
        shutil.copyfile(root / source, out / target)
    for source, name, label in PAGES:
        content = alerts(uncamo(anchor_headings(relink(render((root / source).read_text(), repo), source, repo, root))))
        title = "quickrest" if name == "index.html" else label
        (out / name).write_text(page(title, name, content, version, repo))
        print(f"{source} -> {name}")

if __name__ == "__main__":
    main()
