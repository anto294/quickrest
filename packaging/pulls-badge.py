#!/usr/bin/env python3
"""Write the count of pulls of the container image, for the README's badge.

    packaging/pulls-badge.py OUT OWNER/REPO [PACKAGE]

GitHub has no API for the downloads of a package in its container registry: the only place
the number appears is the package's own page (github.com/OWNER/REPO/pkgs/container/PACKAGE,
"Total downloads"). This reads it there and writes OUT, a JSON file in the form shields.io's
endpoint badge reads (https://shields.io/badges/endpoint-badge), served by GitHub Pages next
to the documentation; the README's badge points shields.io at it, so no other service is
involved. When the page cannot be read or no longer shows the number, the badge says "n/a"
and the site is published anyway: a badge is never worth a failed APT repository.
Runs with the Python standard library only.
"""

import json
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path

# ---------------------------
#   Constants
# ---------------------------
# The package's page on GitHub, where "Total downloads" is shown.
PAGE = "https://github.com/{repo}/pkgs/container/{package}"

# The number under "Total downloads": GitHub writes it whole in the title of the heading.
TOTAL = re.compile(r">\s*Total downloads\s*</span>\s*<h3[^>]*\btitle=\"([0-9,]+)\"")

# The most the page may weigh: GitHub's pages are well under it.
MAX_BYTES = 8 * 1024 * 1024

# How long to wait for GitHub, in seconds.
TIMEOUT = 30


# ---------------------------
#   Reading the count
# ---------------------------
def read_total(repo: str, package: str) -> int | None:
    """The total downloads of the package, or None when the page cannot be read or does not show it."""
    request = urllib.request.Request(
        PAGE.format(repo=repo, package=package), headers={"User-Agent": "quickrest-pulls-badge"}
    )
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT) as answer:
            page = answer.read(MAX_BYTES).decode("utf-8", "replace")
    except (urllib.error.URLError, TimeoutError) as err:
        print(f"::warning::the package page could not be read: {err}", file=sys.stderr)
        return None
    found = TOTAL.search(page)
    if found is None:
        print("::warning::the package page no longer shows Total downloads where expected", file=sys.stderr)
        return None
    return int(found.group(1).replace(",", ""))


# ---------------------------
#   Writing the badge
# ---------------------------
def short(count: int) -> str:
    """count as a badge shows it: 950, 1.2k, 34k, 5.6M."""
    for limit, suffix in ((1_000_000, "M"), (1_000, "k")):
        if count >= limit:
            value = count / limit
            return f"{value:.1f}{suffix}".replace(".0", "") if value < 10 else f"{int(value)}{suffix}"
    return str(count)


def badge(count: int | None) -> dict:
    """The endpoint badge for count: its number beside Docker's logo, or n/a in grey when it is not known."""
    look = {"schemaVersion": 1, "label": "pulls", "namedLogo": "docker", "logoColor": "white"}
    if count is None:
        return {**look, "message": "n/a", "color": "lightgrey"}
    return {**look, "message": short(count), "color": "2f8cff"}


def main() -> int:
    """Write the badge of the package's pulls to the file named on the command line."""
    if len(sys.argv) not in (3, 4):
        print(__doc__.strip().splitlines()[2].strip(), file=sys.stderr)
        return 2
    out, repo = Path(sys.argv[1]), sys.argv[2]
    package = sys.argv[3] if len(sys.argv) == 4 else repo.split("/")[1]
    count = read_total(repo, package)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(badge(count)) + "\n", encoding="utf-8")
    print(f"pulls of {package}: {'n/a' if count is None else count}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
