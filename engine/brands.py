#!/usr/bin/env python3
# ---------------------------
#   brands.py
# ---------------------------
"""Write web/brands.json: the logos of the storage providers, for their tiles.

    engine/brands.py > web/brands.json

The logos come from Simple Icons (CC0-1.0): one SVG path per brand, in the brand's own
colour, drawn from the brand's official material. The release is pinned by version and
checksum (VERSION, INTEGRITY); the script downloads it, refuses any other bytes and keeps
only the brands below. A provider without a logo there keeps its monogram: no logo is drawn
by hand or taken from elsewhere.

The result is checked into the repository; the CI rebuilds it and fails on any difference.
"""

import base64
import hashlib
import io
import json
import re
import sys
import tarfile
import urllib.request

# ---------------------------
#   Pinned release
# ---------------------------
VERSION = "16.40.0"
URL = f"https://registry.npmjs.org/simple-icons/-/simple-icons-{VERSION}.tgz"
INTEGRITY = "sha512-mR75mzXiX1woDbERaCYfDOn9/AuneWb0c4N+fLjqi5foLEz7HT4nYJfXZD1p8qwbFRVYvMAGHkc7ME4TnDCQyA=="
MAX_BYTES = 64 * 1024 * 1024

# ---------------------------
#   Brands
# ---------------------------
# rclone backend → Simple Icons slug. Only the brand of the service itself: a parent
# company's logo stands in only where it is the service's own mark (Citrix ShareFile,
# Akamai NetStorage, Infomaniak kDrive).
BACKENDS = {
    "b2": "backblaze",
    "box": "box",
    "drive": "googledrive",
    "dropbox": "dropbox",
    "filen": "filen",
    "gcs": "googlecloud",
    "hdfs": "apachehadoop",
    "huaweidrive": "huawei",
    "iclouddrive": "icloud",
    "kdrive": "infomaniak",
    "mailru": "maildotru",
    "mega": "mega",
    "netstorage": "akamai",
    "protondrive": "protondrive",
    "seafile": "seafile",
    "sharefile": "citrix",
    "swift": "openstack",
    "zoho": "zoho",
}

# The "provider" option of an S3 storage → slug, so an S3 storage shows its own service.
S3_PROVIDERS = {
    "Alibaba": "alibabacloud",
    "Ceph": "ceph",
    "Cellar": "clevercloud",
    "Cloudflare": "cloudflare",
    "DigitalOcean": "digitalocean",
    "Fastly": "fastly",
    "GCS": "googlecloud",
    "HCP": "hitachi",
    "Hetzner": "hetzner",
    "HuaweiOBS": "huawei",
    "IONOS": "ionos",
    "Infomaniak": "infomaniak",
    "Linode": "akamai",
    "LyveCloud": "seagate",
    "Mega": "mega",
    "Minio": "minio",
    "OVHcloud": "ovh",
    "Rclone": "rclone",
    "Scaleway": "scaleway",
    "Synology": "synology",
    "Wasabi": "wasabi",
}

# An SVG path: commands, numbers and separators only.
PATH = re.compile(r"^[MmLlHhVvCcSsQqTtAaZz0-9.,eE\- ]+$")
HEX = re.compile(r"^[0-9A-F]{6}$")


# ---------------------------
#   Download
# ---------------------------
def package():
    """The pinned release's files, as {name: bytes}, after checking its checksum."""
    with urllib.request.urlopen(URL, timeout=60) as response:  # noqa: S310 (fixed https URL)
        data = response.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES:
        sys.exit("the Simple Icons release is too large")
    got = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    if got != INTEGRITY:
        sys.exit(f"the Simple Icons release does not match its checksum: {got}")
    files = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for member in archive.getmembers():
            if member.isfile() and (member.name == "package/data/simple-icons.json" or member.name.startswith("package/icons/")):
                files[member.name.removeprefix("package/")] = archive.extractfile(member).read()
    return files


# ---------------------------
#   Logos
# ---------------------------
def luminance(hex_colour):
    """The relative luminance (0 dark to 1 light) of an RRGGBB colour."""
    def channel(value):
        c = value / 255
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    r, g, b = (int(hex_colour[i : i + 2], 16) for i in (0, 2, 4))
    return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)


def logo(files, data, slug):
    """A brand's tile: its title, colour, the path of its logo and the shade the logo is drawn in."""
    entry = data[slug]
    svg = files[f"icons/{slug}.svg"].decode()
    paths = re.findall(r'<path d="([^"]+)"', svg)
    if len(paths) != 1 or not PATH.match(paths[0]) or not HEX.match(entry["hex"]):
        sys.exit(f"unexpected logo for {slug}")
    return {
        "title": entry["title"],
        "hex": entry["hex"],
        "path": paths[0],
        # White on the colour when it keeps the 3:1 contrast WCAG asks of graphics.
        "ink": "light" if 1.05 / (luminance(entry["hex"]) + 0.05) >= 3 else "dark",
    }


# ---------------------------
#   main
# ---------------------------
def main():
    """Print the brands' document."""
    if len(sys.argv) != 1:
        sys.exit("usage: brands.py")
    files = package()
    data = {i["slug"]: i for i in json.loads(files["data/simple-icons.json"])}
    out = {
        "source": f"Simple Icons {VERSION} (CC0-1.0)",
        "backends": {kind: logo(files, data, slug) for kind, slug in BACKENDS.items()},
        "s3": {name: logo(files, data, slug) for name, slug in S3_PROVIDERS.items()},
    }
    print(json.dumps(out, ensure_ascii=False, separators=(",", ":"), sort_keys=True))


main()
