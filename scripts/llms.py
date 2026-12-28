"""Generate llms.txt and llms-full.txt from the English guides.

The order, the inclusion list and the status of every guide live in the
reviewed catalog `website/llms.json`. Every English guide must be either listed
or excluded with a reason, so a new guide cannot be published (or left out)
silently. Output depends only on the catalog, the guides and the commit: no
timestamps, no filesystem order.
"""

import json
import re
from urllib.parse import urljoin, urlsplit

import website

CATALOG = "website/llms.json"
INDEX_ROUTE = "/llms.txt"
FULL_ROUTE = "/llms-full.txt"
# llms-full.txt must fit comfortably in one model context: 400 KiB is roughly
# 100k tokens. Raise it deliberately, in docs/en/llms.md too, if guides grow.
FULL_BUDGET = 400 * 1024
INDEX_BUDGET = 16 * 1024
STATUSES = ("available", "experimental", "design", "planned", "reference")
# The "[Guide](index.md) | [Español](../es/x.md)" line under each title is
# site navigation, not content.
NAVIGATION = re.compile(r"\A(?:\[[^\]\n]+\]\([^)\s]+\)\s*[|·]\s*)+\[[^\]\n]+\]\([^)\s]+\)\s*\Z")


def one_line(value, what):
    if not isinstance(value, str) or not value.strip() or "\n" in value or value != value.strip():
        website.fail(f"llms catalog: {what} must be one non-empty line")
    return value


def load_catalog(root):
    """Read and validate the catalog against the English guides on disk."""
    catalog = json.loads((root / CATALOG).read_text(encoding="utf-8"))
    one_line(catalog.get("title"), "title")
    one_line(catalog.get("summary"), "summary")
    for note in catalog.get("notes", []):
        one_line(note, "note")
    base = catalog.get("base_url", "")
    if not re.fullmatch(r"https://[^\s/]+/(?:[^\s]+/)?", base):
        website.fail("llms catalog: base_url must be an https URL ending in /")
    for resource in catalog.get("resources", []):
        one_line(resource.get("title"), "resource title")
        one_line(resource.get("description"), "resource description")
        if not str(resource.get("route", "")).startswith("/"):
            website.fail("llms catalog: resource routes are absolute site routes")
    english = root / "docs" / "en"
    guides = {path.relative_to(english).as_posix() for path in english.rglob("*.md")}
    listed = []
    for section in catalog.get("sections", []):
        one_line(section.get("title"), "section title")
        if not section.get("guides"):
            website.fail(f"llms catalog: section {section['title']!r} is empty")
        for entry in section["guides"]:
            name = entry.get("guide")
            if entry.get("status") not in STATUSES:
                website.fail(f"llms catalog: {name}: status must be one of {STATUSES}")
            one_line(entry.get("description"), f"{name} description")
            if not isinstance(entry.get("full", True), bool):
                website.fail(f"llms catalog: {name}: full must be true or false")
            # "full": false means "a design this fox version does not
            # implement": fox mcp gives every hit and read of the guide its
            # strongest notice.
            if not in_full(entry) and entry["status"] != "design":
                website.fail(f"llms catalog: {name}: only a design guide may be \"full\": false")
            listed.append(name)
    excluded = catalog.get("excluded", {})
    for name, reason in excluded.items():
        one_line(reason, f"{name} exclusion reason")
    duplicates = sorted({name for name in listed if listed.count(name) > 1})
    overlap = sorted(set(listed) & set(excluded))
    unknown = sorted((set(listed) | set(excluded)) - guides)
    missing = sorted(guides - set(listed) - set(excluded))
    if duplicates or overlap or unknown or missing:
        website.fail(
            "llms catalog differs from docs/en: "
            f"duplicated={duplicates}, listed and excluded={overlap}, "
            f"unknown={unknown}, neither listed nor excluded={missing}"
        )
    return catalog


def entries(catalog):
    for section in catalog["sections"]:
        for entry in section["guides"]:
            yield section, entry


def in_full(entry):
    """Whether the guide's text goes into llms-full.txt. `"full": false` lists
    it in llms.txt only, as a link, for records an agent rarely needs."""
    return entry.get("full", True)


def guide_title(root, name):
    text = (root / "docs" / "en" / name).read_text(encoding="utf-8")
    heading = re.search(r"^# (.+)$", text, re.MULTILINE)
    if not heading:
        website.fail(f"docs/en/{name}: guide has no title")
    return heading[1].strip()


def guide_route(name):
    return "/en/" + name.removesuffix(".md") + ".html"


def absolute(base, route):
    return urljoin(base, route.lstrip("/"))


def header(catalog):
    lines = [f"# {catalog['title']}", "", f"> {catalog['summary']}", ""]
    for note in catalog.get("notes", []):
        lines += [note, ""]
    return lines


def render_index(root, catalog):
    base = catalog["base_url"]
    lines = header(catalog)
    if catalog.get("resources"):
        lines += ["## Resources", ""]
        for resource in catalog["resources"]:
            lines.append(f"- [{resource['title']}]({absolute(base, resource['route'])}): "
                         f"{resource['description']}")
        lines.append("")
    for section in catalog["sections"]:
        lines += [f"## {section['title']}", ""]
        for entry in section["guides"]:
            url = absolute(base, guide_route(entry["guide"]))
            label = entry["status"] if in_full(entry) else f"{entry['status']}; not in llms-full.txt"
            lines.append(f"- [{guide_title(root, entry['guide'])}]({url}): "
                         f"{entry['description']} ({label})")
        lines.append("")
    text = "\n".join(lines).rstrip("\n") + "\n"
    if len(text.encode()) > INDEX_BUDGET:
        website.fail(f"llms.txt exceeds its {INDEX_BUDGET}-byte budget")
    return text


def absolute_links(base, route, text):
    """Make the site-relative links website.rewrite_guide_links produced absolute."""
    def resolve(url):
        if urlsplit(url).scheme:
            return url
        return urljoin(urljoin(base, route.lstrip("/")), url)

    def transform(part):
        part = website.substitute_outside_code(
            r"(!?\[[^\]\n]*\]\()([^\s)]+)([^)\n]*\))",
            lambda match: match[1] + resolve(match[2]) + match[3], part,
        )
        return re.sub(r"(?m)^(\s*\[[^\]\n]+\]:\s*)(\S+)",
                      lambda match: match[1] + resolve(match[2]), part)
    return website.map_prose(text, transform)


def guide_body(root, name, commit, base):
    source = root / "docs" / "en" / name
    route = guide_route(name)
    text = website.rewrite_guide_links(
        root, source, route, source.read_text(encoding="utf-8"), commit)
    lines = text.split("\n")
    # Drop the navigation line that follows the title, and the blank after it.
    if len(lines) > 2 and lines[0].startswith("# ") and NAVIGATION.match(lines[2]):
        del lines[1:3]
    return absolute_links(base, route, "\n".join(lines)).strip("\n")


def render_full(root, catalog, commit):
    base = catalog["base_url"]
    lines = header(catalog)
    lines += [f"Generated from the English guides at commit {commit}. "
              f"Index: {absolute(base, INDEX_ROUTE)}", ""]
    parts = ["\n".join(lines).rstrip("\n")]
    for section, entry in entries(catalog):
        if not in_full(entry):
            continue
        url = absolute(base, guide_route(entry["guide"]))
        parts.append(
            f"---\n\nSource: {url}\nSection: {section['title']}\nStatus: {entry['status']}\n\n"
            + guide_body(root, entry["guide"], commit, base)
        )
    text = "\n\n".join(parts) + "\n"
    size = len(text.encode())
    if size > FULL_BUDGET:
        website.fail(f"llms-full.txt is {size} bytes, over its {FULL_BUDGET}-byte budget")
    return text


def generate(root, commit):
    """Both files as {route: bytes}, ready to publish as site assets."""
    catalog = load_catalog(root)
    return {
        INDEX_ROUTE: render_index(root, catalog).encode(),
        FULL_ROUTE: render_full(root, catalog, commit).encode(),
    }


def links(text):
    """Every Markdown inline link and autolink target, outside code."""
    found = []

    def collect(part):
        website.substitute_outside_code(
            r"\[[^\]\n]*\]\(([^\s)]+)[^)\n]*\)|<(https?://[^\s<>]+)>",
            lambda match: found.append(match[1] or match[2]) or match[0], part,
        )
        return part
    website.map_prose(text, collect)
    return found

