#!/usr/bin/env python3
"""Write the documentation site on GitHub Pages: one copy per release.

    packaging/docs-site.py OUT [OWNER/REPO]

The documentation is read on docs.drsprojects.app/quickrest; this site is its archive.
Each published release (vX.Y.Z) of the repository gets its own copy of the documentation as
it was in that release, in OUT/vX.Y.Z/; the working tree (main, in CI) gets OUT/dev/; every
page of them names the same page on docs.drsprojects.app as canonical. The top of OUT holds,
for each page of the newest release, a page that leads to it there. OUT/versions.html lists them all, and every page
says which version it describes and links to the others.

Which releases there are is asked of GitHub, not read from the tags: a tag is pushed before
its release is built and published, and a build that fails leaves a tag with no release. A
tag alone, a draft and a pre-release get no copy, and are never the top of the site.

What a version holds is read from its own tree (git show TAG:path, never a checkout):
docs/site.json, when it has one, lists the pages in their sections (Getting started, Guide,
Administration, Reference…); an older release without it gets its README, docs/*.md, the
security policy, the contribution guide and the changes, in one list.

The Markdown is rendered by GitHub's own API (the same HTML GitHub shows, already
sanitized; with GH_TOKEN when it is set, else anonymously), then put in one template: the
sections at the side, the headings of the page at the other, a style sheet of the site's
own and a Content Security Policy that allows no script at all. Links between the pages of a
version lead to their pages; links to any other file of the repository lead to it on
GitHub, as it was in that version. A picture of the repository that a page shows (the
README's screenshots) is copied into the version's pictures/ folder, so each copy of the
documentation shows the pictures of its own release, from the site itself. Runs with the
Python standard library and git only.
"""

import hashlib
import html
import json
import os
import posixpath
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

# ---------------------------
#   Constants
# ---------------------------
# The site's files copied as they are, from the working tree: (from the repository, to the site).
ASSETS = [("web/logo.svg", "logo.svg"), ("web/favicon.svg", "favicon.svg"), ("packaging/docs.css", "docs.css")]

# The name the site shows: in its titles, beside its logo and at the foot of each page.
NAME = "QuickRest"

# Where the documentation is read now: the site of the author's projects, which renders the
# same files of the repository. This site keeps the copy of each release as an archive, and
# its top only leads there; every page names that one as the canonical copy.
HOME = "https://docs.drsprojects.app/quickrest/"

# The pictures of the repository a page may show, by their ending; anything else is not copied.
PICTURES = (".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg")

# The folder of a version that holds its pictures, each under its path in the repository:
# beside the pages, and no name the repository uses can meet a page or another version.
PICTURE_FOLDER = "pictures"

# No script, no frame, nothing sent anywhere: the pages and the badges' pictures only.
CSP = (
    "default-src 'none'; style-src 'self'; img-src 'self' data: https://img.shields.io https://github.com; "
    "base-uri 'none'; form-action 'none'"
)

# The manifest of a version's pages, in its tree.
MANIFEST = "docs/site.json"

# A release's tag: final releases only.
RELEASE_TAG = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")

# GitHub's Markdown API.
MARKDOWN_API = "https://api.github.com/markdown"

# GitHub's list of a repository's releases, a page of RELEASES_PAGE at a time.
RELEASES_API = "https://api.github.com/repos/{repo}/releases?per_page={size}&page={page}"
RELEASES_PAGE = 100

# The most pages of releases read: more means an answer that never ends, not a repository.
RELEASES_PAGES_MAX = 50

# A page's name in the site: lowercase letters, digits and dashes.
PAGE_NAME = re.compile(r"^[a-z0-9][a-z0-9-]*$")

# The fewest headings for a page to get its own list of them.
TOC_MIN = 3


# ---------------------------
#   git
# ---------------------------
def git(root: Path, *args: str) -> str:
    """The output of git in root, or "" when it fails."""
    done = subprocess.run(["git", "-C", str(root), *args], capture_output=True, text=True, check=False)
    return done.stdout if done.returncode == 0 else ""


# ---------------------------
#   Tree
# ---------------------------
class Tree:
    """The files of one version: the working tree (ref None), or a release tag read through git."""

    def __init__(self, root: Path, ref: str | None):
        """The tree of root at ref."""
        self.root = root
        self.ref = ref
        self.files: set[str] = set()
        self.dirs: set[str] = set()
        if ref is not None:
            for name in git(root, "ls-tree", "-r", "--name-only", ref).splitlines():
                self.files.add(name)
                parts = name.split("/")[:-1]
                for depth in range(1, len(parts) + 1):
                    self.dirs.add("/".join(parts[:depth]))

    def read(self, name: str) -> str | None:
        """The text of the file name, or None when this version has none."""
        if self.ref is None:
            path = self.root / name
            return path.read_text() if path.is_file() else None
        if name not in self.files:
            return None
        return git(self.root, "show", f"{self.ref}:{name}")

    def data(self, name: str) -> bytes | None:
        """The bytes of the file name, or None when this version has none."""
        if self.ref is None:
            path = self.root / name
            return path.read_bytes() if path.is_file() else None
        if name not in self.files:
            return None
        done = subprocess.run(["git", "-C", str(self.root), "show", f"{self.ref}:{name}"], capture_output=True, check=False)
        return done.stdout if done.returncode == 0 else None

    def kind(self, name: str) -> str:
        """How GitHub names name's page: tree for a folder, blob for anything else."""
        if self.ref is None:
            return "tree" if (self.root / name).is_dir() else "blob"
        return "tree" if name in self.dirs else "blob"

    def listing(self, folder: str) -> list[str]:
        """The Markdown files right inside folder, sorted."""
        if self.ref is None:
            return sorted(f"{folder}/{p.name}" for p in (self.root / folder).glob("*.md"))
        return sorted(n for n in self.files if posixpath.dirname(n) == folder and n.endswith(".md"))

    def changed(self, name: str) -> str:
        """The date of the last commit that changed name in this version, as YYYY-MM-DD; "" when unknown."""
        return git(self.root, "log", "-1", "--format=%cs", self.ref or "HEAD", "--", name).strip()


# ---------------------------
#   Version
# ---------------------------
class Version:
    """One copy of the documentation: its tree, its label, its folder in the site, its pages, the pictures they show."""

    def __init__(self, tree: Tree, label: str, folder: str, released: str):
        """A version read from tree, shown as label, written into folder ("" for the top)."""
        self.tree = tree
        self.label = label
        self.folder = folder
        self.released = released
        self.sections = sections_of(tree)
        self.pages = {page["file"]: page for _, pages in self.sections for page in pages}
        # Filled by pictures() as the pages are written: path in the repository -> bytes.
        self.pictures: dict[str, bytes] = {}

    @property
    def github_ref(self) -> str:
        """The ref links to other files of the repository point at."""
        return self.tree.ref or "main"


# ---------------------------
#   sections_of
# ---------------------------
def sections_of(tree: Tree) -> list[tuple[str, list[dict]]]:
    """The sections of a version and their pages ({file, page, title}), from its manifest or, for an older release, its files."""
    text = tree.read(MANIFEST)
    if text is not None:
        manifest = json.loads(text)
        sections = []
        seen = set()
        for section in manifest["sections"]:
            pages = []
            for item in section["pages"]:
                if not PAGE_NAME.match(item["page"]) or item["page"] in seen:
                    sys.exit(f"docs-site: {MANIFEST}: page name {item['page']!r} is not valid or used twice")
                if tree.read(item["file"]) is None:
                    sys.exit(f"docs-site: {MANIFEST}: {item['file']} does not exist")
                seen.add(item["page"])
                pages.append({"file": item["file"], "page": item["page"], "title": item["title"]})
            sections.append((section["title"], pages))
        if "index" not in seen:
            sys.exit(f"docs-site: {MANIFEST}: no page is the index")
        return sections
    # An older release: the files it has, in one list, each titled by its first heading.
    names = ["README.md", *tree.listing("docs"), "SECURITY.md", "CONTRIBUTING.md", "CHANGELOG.md"]
    pages = []
    for name in names:
        body = tree.read(name)
        if body is None:
            continue
        stem = posixpath.splitext(posixpath.basename(name))[0].lower()
        page = "index" if name == "README.md" else stem
        heading = re.search(r"^# (.+)$", body, re.MULTILINE)
        title = "Overview" if page == "index" else (heading.group(1).strip() if heading else stem)
        pages.append({"file": name, "page": page, "title": title})
    return [("Documentation", pages)]


# ---------------------------
#   github
# ---------------------------
def github(url: str, token: str, body: bytes | None, what: str) -> bytes:
    """GitHub's answer to a request of its API: a POST of body when given, else a GET; with token when not empty.

    Tried three times: a secondary rate limit says to wait, and some refusals pass by
    themselves. When the answer cannot be had the run ends, and the message says what GitHub
    could not do (what).
    """
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "quickrest-docs-site",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if body is not None:
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    for attempt in range(3):
        request = urllib.request.Request(url, data=body, headers=headers, method="GET" if body is None else "POST")
        try:
            with urllib.request.urlopen(request, timeout=60) as answer:
                return answer.read()
        except urllib.error.HTTPError as err:
            # A secondary rate limit says to wait, and now and then a page that was rendered many
            # times is refused, or fails on GitHub's side; anything else is final.
            if err.code not in (400, 403, 429, 500, 502, 503, 504) or attempt == 2:
                sys.exit(f"docs-site: GitHub could not {what}: HTTP {err.code} {err.reason}")
        except urllib.error.URLError as err:
            if attempt == 2:
                sys.exit(f"docs-site: GitHub could not be reached: {err.reason}")
        time.sleep(20 * (attempt + 1))
    sys.exit(f"docs-site: GitHub could not {what}")


# ---------------------------
#   Renderer
# ---------------------------
class Renderer:
    """GitHub's HTML of Markdown text, each distinct text asked once."""

    def __init__(self, repo: str, token: str, cache: Path | None):
        """A renderer for the repository repo, with token when not empty, keeping what it got in cache when given."""
        self.repo = repo
        self.token = token
        self.cache = cache
        self.done: dict[str, str] = {}
        self.asked = 0

    def render(self, text: str) -> str:
        """The HTML GitHub makes of text, as a file of the repository."""
        key = hashlib.sha256(f"{self.repo}\n{text}".encode()).hexdigest()
        if key in self.done:
            return self.done[key]
        kept = self.cache / f"{key}.html" if self.cache else None
        if kept is not None and kept.is_file():
            self.done[key] = kept.read_text()
            return self.done[key]
        body = json.dumps({"text": text, "mode": "markdown", "context": self.repo}).encode()
        self.done[key] = github(MARKDOWN_API, self.token, body, "render the Markdown").decode()
        self.asked += 1
        if kept is not None:
            kept.write_text(self.done[key])
        return self.done[key]


# ---------------------------
#   pictures
# ---------------------------
def pictures(page_html: str, source: str, version: Version) -> str:
    """page_html with each picture of the repository led to the version's own copy of it, which version.pictures then holds.

    A picture from elsewhere (a badge) is left as it is. One the working tree does not have,
    or that is no picture, ends the run: it can still be mended. A release keeps its page as
    it was, with a line on the standard error.
    """

    def mend(match: re.Match) -> str:
        target = html.unescape(match.group(1))
        if re.match(r"^([a-z][a-z0-9+.-]*:|#|//)", target, re.IGNORECASE):
            return match.group(0)
        path = re.split(r"[?#]", target, maxsplit=1)[0]
        name = posixpath.normpath(posixpath.join(posixpath.dirname(source), path))
        inside = not name.startswith(("/", "../")) and name != ".."
        if name not in version.pictures:
            data = version.tree.data(name) if inside and name.lower().endswith(PICTURES) else None
            if data is None:
                problem = f"docs-site: {source} of {version.label} shows {target}: not a picture of the repository"
                if version.tree.ref is None:
                    sys.exit(problem)
                print(problem, file=sys.stderr)
                return match.group(0)
            version.pictures[name] = data
        return f'src="{html.escape(f"{PICTURE_FOLDER}/{name}", quote=True)}"'

    return re.sub(r'\bsrc="([^"]*)"', mend, page_html)


# ---------------------------
#   relink
# ---------------------------
def relink(page_html: str, source: str, repo: str, version: Version) -> str:
    """page_html with its links mended: to the pages of the version and its pictures, else to the file on GitHub as it was in the version."""

    def mend(match: re.Match) -> str:
        target = html.unescape(match.group(2))
        if re.match(r"^([a-z][a-z0-9+.-]*:|#|//)", target, re.IGNORECASE):
            return match.group(0)
        path, _, anchor = target.partition("#")
        name = posixpath.normpath(posixpath.join(posixpath.dirname(source), path))
        if name in version.pages:
            new = f"{version.pages[name]['page']}.html"
        elif name in version.pictures:
            new = f"{PICTURE_FOLDER}/{name}"
        else:
            new = f"https://github.com/{repo}/{version.tree.kind(name)}/{version.github_ref}/{name}"
        new += f"#{anchor}" if anchor else ""
        return f'{match.group(1)}="{html.escape(new, quote=True)}"'

    return re.sub(r'(href)="([^"]*)"', mend, page_html)


# ---------------------------
#   anchor_headings
# ---------------------------
def anchor_headings(page_html: str) -> tuple[str, list[tuple[int, str, str]]]:
    """page_html with an id on each heading, made as GitHub makes it (#usb-disks and the like), and the h2 and h3: (level, id, text)."""
    seen: dict[str, int] = {}
    found: list[tuple[int, str, str]] = []

    def anchor(match: re.Match) -> str:
        text = html.unescape(re.sub(r"<[^>]+>", "", match.group(3))).strip()
        slug = re.sub(r"[^\w\- ]", "", text.lower()).replace(" ", "-")
        count = seen.get(slug, 0)
        seen[slug] = count + 1
        slug = f"{slug}-{count}" if count else slug
        level = int(match.group(1)[1])
        if level in (2, 3):
            found.append((level, slug, text))
        return f'<{match.group(1)} id="{html.escape(slug, quote=True)}"{match.group(2)}>{match.group(3)}</{match.group(1)}>'

    page_html = re.sub(r"<(h[1-6])([^>]*)>(.*?)</\1>", anchor, page_html, flags=re.DOTALL)
    return page_html, found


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
#   sidebar
# ---------------------------
def sidebar(version: Version, current: str) -> str:
    """The sections of the version and their pages, the current one marked."""
    parts = []
    for title, pages in version.sections:
        here = ' aria-current="page"'
        links = "".join(
            f'<li><a href="{p["page"]}.html"{here if p["page"] == current else ""}>{html.escape(p["title"])}</a></li>'
            for p in pages
        )
        parts.append(f'<p class="section">{html.escape(title)}</p><ul>{links}</ul>')
    return f'<nav class="sections" aria-label="Documentation">{"".join(parts)}</nav>'


# ---------------------------
#   contents
# ---------------------------
def contents(headings: list[tuple[int, str, str]]) -> str:
    """The list of the page's headings, or "" for a short page."""
    if len(headings) < TOC_MIN:
        return ""
    items = "".join(
        f'<li class="level-{level}"><a href="#{html.escape(slug, quote=True)}">{html.escape(text)}</a></li>'
        for level, slug, text in headings
    )
    return f'<nav class="contents" aria-label="On this page"><p class="section">On this page</p><ul>{items}</ul></nav>'


# ---------------------------
#   switcher
# ---------------------------
def switcher(version: Version, versions: list[Version], up: str, page_name: str) -> str:
    """The version picker: a list of links, opened without script; each leads to the same page there, else to its first page."""
    links = []
    for other in versions:
        # The top of the site is the latest release again: listed once, by its own folder.
        if other.folder == "":
            continue
        has = any(p["page"] == page_name for p in other.pages.values())
        target = f"{up}{other.folder + '/' if other.folder else ''}{page_name if has else 'index'}.html"
        mark = ' aria-current="true"' if other.tree.ref == version.tree.ref else ""
        links.append(f'<li><a href="{html.escape(target, quote=True)}"{mark}>{html.escape(other.label)}</a></li>')
    links.append(f'<li class="all"><a href="{up}versions.html">Every version</a></li>')
    return (
        f'<details class="versions"><summary>{html.escape(version.label)}</summary>'
        f'<ul>{"".join(links)}</ul></details>'
    )


# ---------------------------
#   home
# ---------------------------
def home(page_name: str) -> str:
    """The address of a page on docs.drsprojects.app, where the documentation is read now."""
    return HOME if page_name == "index" else f"{HOME}{page_name}/"


# ---------------------------
#   redirect
# ---------------------------
def redirect(page_name: str) -> str:
    """A page at the top of the site: it leads to the same page on docs.drsprojects.app, with no script."""
    target = html.escape(home(page_name), quote=True)
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="{CSP}">
<meta name="referrer" content="no-referrer">
<meta http-equiv="refresh" content="0; url={target}">
<title>{NAME} documentation</title>
<link rel="canonical" href="{target}">
</head>
<body>
<p>The documentation of {NAME} is on <a href="{target}">docs.drsprojects.app</a>.
The copy of each release stays here: <a href="versions.html">every version</a>.</p>
</body>
</html>
"""


# ---------------------------
#   notice
# ---------------------------
def notice(version: Version, latest: Version | None, up: str, page_name: str) -> str:
    """What the version is, above the page, for the development and the older releases."""
    if version.tree.ref is not None and (latest is None or version.tree.ref == latest.tree.ref):
        text = (
            f"This is the documentation of {NAME} {html.escape(version.label)}, kept here as it was published. "
            f'It is read now on <a href="{home(page_name)}">docs.drsprojects.app</a>.'
        )
        return f'<div class="markdown-alert markdown-alert-note version-note"><p>{text}</p></div>'
    if latest is None:
        return ""
    has = any(p["page"] == page_name for p in latest.pages.values())
    target = f"{up}{page_name if has else 'index'}.html"
    if version.tree.ref is None:
        text = (
            "This is the documentation of the development version (the main branch): it may describe what is not "
            f'released yet. For {html.escape(latest.label)}, the latest release, see <a href="{target}">its documentation</a>.'
        )
    else:
        text = (
            f"This is the documentation of {NAME} {html.escape(version.label)}, an older release. "
            f'The latest is {html.escape(latest.label)}: <a href="{target}">see this page there</a>, '
            f'or on <a href="{home(page_name)}">docs.drsprojects.app</a>.'
        )
    return f'<div class="markdown-alert markdown-alert-note version-note"><p>{text}</p></div>'


# ---------------------------
#   page
# ---------------------------
def page(
    title: str, version: Version, versions: list[Version], latest: Version | None, item: dict, content: str, repo: str
) -> str:
    """A whole page: the bar, the sections, the content and its headings."""
    up = "../" if version.folder else ""
    body, headings = anchor_headings(content)
    changed = version.tree.changed(item["file"])
    source = f"https://github.com/{repo}/blob/{version.github_ref}/{item['file']}"
    stamp = f" · page changed {html.escape(changed)}" if changed else ""
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="{CSP}">
<meta name="referrer" content="no-referrer">
<title>{html.escape(title)} · {NAME} {html.escape(version.label)}</title>
<link rel="icon" href="{up}favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="{up}docs.css">
<link rel="canonical" href="{home(item["page"])}">
</head>
<body>
<header>
<a class="brand" href="index.html"><img src="{up}logo.svg" alt="" width="28" height="28"><span>{NAME}</span></a>
{switcher(version, versions, up, item["page"])}
<a class="github" href="https://github.com/{repo}">GitHub</a>
</header>
<details class="mobile-sections"><summary>Sections</summary>{sidebar(version, item["page"])}</details>
<div class="layout">
{sidebar(version, item["page"])}
<main class="markdown-body">
{notice(version, latest, up, item["page"])}
{body}
</main>
{contents(headings)}
</div>
<footer>{NAME} {html.escape(version.label)}{stamp} · <a href="{html.escape(source, quote=True)}">Source of this page</a> · GPL-3.0-or-later</footer>
</body>
</html>
"""


# ---------------------------
#   versions_page
# ---------------------------
def versions_page(versions: list[Version], latest: Version | None, repo: str) -> str:
    """OUT/versions.html: every version of the documentation, newest first."""
    rows = []
    for version in versions:
        if version.folder == "":
            continue
        what = "development, the main branch" if version.tree.ref is None else f"released {version.released}"
        if latest is not None and version.tree.ref == latest.tree.ref:
            what += ", the latest release"
        rows.append(
            f'<tr><td><a href="{version.folder}/index.html">{html.escape(version.label)}</a></td><td>{html.escape(what)}</td></tr>'
        )
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="{CSP}">
<meta name="referrer" content="no-referrer">
<title>Every version · {NAME}</title>
<link rel="icon" href="favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="docs.css">
<link rel="canonical" href="{HOME}">
</head>
<body>
<header>
<a class="brand" href="index.html"><img src="logo.svg" alt="" width="28" height="28"><span>{NAME}</span></a>
<a class="github" href="https://github.com/{repo}">GitHub</a>
</header>
<div class="layout single">
<main class="markdown-body">
<h1>Every version of the documentation</h1>
<p>Each release keeps the documentation it was published with; the development version follows the main branch.
The documentation is read now on <a href="{HOME}">docs.drsprojects.app</a>; this site keeps the copy of each release.</p>
<table><thead><tr><th>Version</th><th>What it is</th></tr></thead><tbody>{"".join(rows)}</tbody></table>
</main>
</div>
<footer><a href="https://github.com/{repo}">Source on GitHub</a> · GPL-3.0-or-later</footer>
</body>
</html>
"""


# ---------------------------
#   write_version
# ---------------------------
def write_version(
    out: Path, version: Version, versions: list[Version], latest: Version | None, renderer: Renderer, repo: str
) -> None:
    """Every page of version and the pictures they show, in its folder of out."""
    folder = out / version.folder if version.folder else out
    folder.mkdir(parents=True, exist_ok=True)
    if not version.folder:
        # The top of the site: every page leads to docs.drsprojects.app, so an address
        # given out before keeps working and the documentation is read in one place.
        for item in version.pages.values():
            (folder / f"{item['page']}.html").write_text(redirect(item["page"]))
        print(f"{version.label}: {len(version.pages)} pages lead to {HOME}")
        return
    for item in version.pages.values():
        text = version.tree.read(item["file"]) or ""
        content = alerts(uncamo(relink(pictures(renderer.render(text), item["file"], version), item["file"], repo, version)))
        title = NAME if item["page"] == "index" else item["title"]
        (folder / f"{item['page']}.html").write_text(page(title, version, versions, latest, item, content, repo))
    for name, data in version.pictures.items():
        target = folder / PICTURE_FOLDER / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    print(f"{version.label}: {len(version.pages)} pages, {len(version.pictures)} pictures -> {version.folder or '.'}/")


# ---------------------------
#   releases
# ---------------------------
def releases(root: Path, days: dict[str, str]) -> list[str]:
    """The tags of the releases that are out (published's answer) and that the repository here has, newest first."""
    tags = [t for t in git(root, "tag", "--list", "v*").split() if RELEASE_TAG.match(t) and t in days]
    return sorted(tags, key=lambda t: tuple(int(n) for n in RELEASE_TAG.match(t).groups()), reverse=True)


# ---------------------------
#   published
# ---------------------------
def published(repo: str, token: str) -> dict[str, str]:
    """The final releases of repo that GitHub shows as published: {tag: the day it was published}.

    A draft (the release workflow opens one, for a person to publish) and a pre-release are
    left out.
    """
    days: dict[str, str] = {}
    for page in range(1, RELEASES_PAGES_MAX + 1):
        url = RELEASES_API.format(repo=repo, size=RELEASES_PAGE, page=page)
        try:
            listed = json.loads(github(url, token, None, "list the releases"))
        except ValueError:
            sys.exit("docs-site: GitHub's list of the releases cannot be read")
        if not isinstance(listed, list):
            sys.exit("docs-site: GitHub's list of the releases cannot be read")
        for release in listed:
            if not isinstance(release, dict):
                continue
            tag, day = release.get("tag_name"), release.get("published_at")
            final = not release.get("draft") and not release.get("prerelease")
            if final and isinstance(tag, str) and isinstance(day, str) and RELEASE_TAG.match(tag):
                days[tag] = day[:10]
        if len(listed) < RELEASES_PAGE:
            return days
    sys.exit("docs-site: GitHub's list of the releases does not end")


# ---------------------------
#   main
# ---------------------------
def main() -> None:
    """Write every version of the documentation, and the site's files, into the folder named first."""
    if len(sys.argv) not in (2, 3):
        sys.exit("usage: docs-site.py OUT [OWNER/REPO]")
    out = Path(sys.argv[1])
    repo = sys.argv[2] if len(sys.argv) == 3 else "anto294/quickrest"
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        sys.exit(f"docs-site: not a repository: {repo}")
    root = Path(__file__).resolve().parent.parent
    # DOCS_SITE_CACHE: a folder that keeps GitHub's HTML between runs (a local build, within
    # the anonymous rate limit); CI renders afresh.
    cache = Path(os.environ["DOCS_SITE_CACHE"]) if os.environ.get("DOCS_SITE_CACHE") else None
    if cache is not None:
        cache.mkdir(parents=True, exist_ok=True)
    renderer = Renderer(repo, os.environ.get("GH_TOKEN", ""), cache)
    dev_version = re.search(r'^version = "([^"]+)"', (root / "Cargo.toml").read_text(), re.MULTILINE).group(1)
    versions = [Version(Tree(root, None), f"dev ({dev_version}+)", "dev", "")]
    days = published(repo, renderer.token)
    for tag in releases(root, days):
        versions.append(Version(Tree(root, tag), tag.removeprefix("v"), tag, days[tag]))
    latest = versions[1] if len(versions) > 1 else None
    # The top of the site: the latest release, else the development version.
    top_source = latest or versions[0]
    top = Version(top_source.tree, top_source.label, "", top_source.released)
    everything = [top, *versions]
    out.mkdir(parents=True, exist_ok=True)
    for source, target in ASSETS:
        shutil.copyfile(root / source, out / target)
    for version in everything:
        write_version(out, version, everything, latest, renderer, repo)
    (out / "versions.html").write_text(versions_page(everything, latest, repo))
    print(f"{renderer.asked} pages rendered by GitHub, {len(everything)} copies of the documentation")


if __name__ == "__main__":
    main()
