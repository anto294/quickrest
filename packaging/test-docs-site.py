#!/usr/bin/env python3
"""Test how packaging/docs-site.py asks GitHub, without a network: a server here answers in its place.
And that its list of pages has them all.

    packaging/test-docs-site.py

GitHub now and then refuses a page it has rendered many times (HTTP 400): that must not end a
run that writes some hundreds of them.
"""

import http.server
import importlib.util
import json
import threading
from pathlib import Path

# ---------------------------
#   The script and its GitHub
# ---------------------------
spec = importlib.util.spec_from_file_location("docs_site", Path(__file__).with_name("docs-site.py"))
docs_site = importlib.util.module_from_spec(spec)
spec.loader.exec_module(docs_site)

# How many times the script waited, and the answers still to give.
WAITS: list[int] = []
ANSWERS: list[int] = []


class GitHub(http.server.BaseHTTPRequestHandler):
    """Answers each request with the next of ANSWERS; the last one stays."""

    def do_POST(self) -> None:  # noqa: N802 (the name http.server looks for)
        """A page to render."""
        self.rfile.read(int(self.headers["Content-Length"]))
        code = ANSWERS.pop(0) if len(ANSWERS) > 1 else ANSWERS[0]
        self.send_response(code)
        self.end_headers()
        self.wfile.write(b"<p>rendered</p>" if code == 200 else b"{}")

    def log_message(self, *_: object) -> None:
        """Say nothing."""


# ---------------------------
#   Tests
# ---------------------------
def ask(*answers: int) -> tuple[str, int]:
    """What the script gives, or says at its end, when GitHub answers so; and how many times it waited."""
    ANSWERS[:], WAITS[:] = list(answers), []
    try:
        got = docs_site.github(f"http://127.0.0.1:{server.server_port}/", "", b"{}", "render the Markdown").decode()
    except SystemExit as end:
        got = str(end)
    return got, len(WAITS)


docs_site.time.sleep = WAITS.append
server = http.server.HTTPServer(("127.0.0.1", 0), GitHub)
threading.Thread(target=server.serve_forever, daemon=True).start()
failed = 0
for answers, expected in [
    ((200,), ("<p>rendered</p>", 0)),
    ((400, 200), ("<p>rendered</p>", 1)),
    ((502, 400, 200), ("<p>rendered</p>", 2)),
    ((400,), ("docs-site: GitHub could not render the Markdown: HTTP 400 Bad Request", 2)),
    ((401,), ("docs-site: GitHub could not render the Markdown: HTTP 401 Unauthorized", 0)),
]:
    told = ask(*answers)
    good = told == expected
    failed += not good
    print(f"{'ok    ' if good else 'FAILED'} GitHub answers {answers}: {told[0]}, {told[1]} waits")
server.shutdown()

# docs.drsprojects.app reads the same list: a page that is not in it is on no site.
root = Path(__file__).resolve().parents[1]
sections = json.loads((root / docs_site.MANIFEST).read_text(encoding="utf-8"))["sections"]
listed = {page["file"] for section in sections for page in section["pages"]}
left_out = sorted({path.relative_to(root).as_posix() for path in (root / "docs").rglob("*.md")} - listed)
failed += bool(left_out)
print(f"{'FAILED' if left_out else 'ok    '} every page of docs/ is in {docs_site.MANIFEST}: {', '.join(left_out) or 'none is left out'}")

# Where every version is read. The README and the map of the documentation named the archive on GitHub Pages
# alone, when docs.drsprojects.app had the latest release and no other.
EVERY_VERSION = "https://docs.drsprojects.app/quickrest/versions/"
silent = [name for name in ("README.md", "docs/README.md") if EVERY_VERSION not in (root / name).read_text(encoding="utf-8")]
failed += bool(silent)
print(f"{'FAILED' if silent else 'ok    '} who looks for another version is sent to {EVERY_VERSION}: {', '.join(silent) or 'by both pages'}")
raise SystemExit(1 if failed else 0)
