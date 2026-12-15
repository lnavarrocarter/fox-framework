"""Verify Fox's published files, subpath links and optional no-JavaScript browser read."""

import argparse
from functools import partial
from html.parser import HTMLParser
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from threading import Thread
from urllib.error import HTTPError
from urllib.parse import unquote, urljoin, urlsplit
from urllib.request import urlopen
from uuid import uuid4

import llms
import website

MOUNT = "/fox-framework/"
ORIGIN = "https://website-proof.invalid"
OUTPUT_INVENTORY = ".fox-output.json"
MOBILE_WIDTH = 390
MOBILE_HEIGHT = 844
LONG_API_ROUTE = "/fox_framework/template/struct.Engine.html"


VOID_ELEMENTS = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link",
                 "meta", "source", "track", "wbr"}
ROOT_ROUTE = website.ROOT_ROUTE
LANDING_ROUTES = ("/en/home.html", "/es/home.html")  # The root is checked by verify_root.
ROOT_ALTERNATE = "/es/home.html"


def local_target(route, link):
    """The public route a local link reaches from `route`, or None for external links."""
    parts = urlsplit(link)
    if parts.scheme or parts.netloc:
        return None
    destination = urlsplit(urljoin(ORIGIN + MOUNT.rstrip("/") + route, link))
    if not destination.path.startswith(MOUNT):
        website.fail(f"{route}: link escapes a Pages project subpath: {link}")
    target = "/" + unquote(destination.path[len(MOUNT):])
    if target.endswith("/"):
        target += "index.html"
    return target, unquote(destination.fragment)


def verify_root(public, documents):
    """The site root is a full landing whose local links resolve and reach Spanish."""
    document = documents.get(ROOT_ROUTE)
    if document is None:
        website.fail(f"{ROOT_ROUTE}: site root page is missing")
    verify_landing(ROOT_ROUTE, document)
    targets = set()
    for link in document.links:
        resolved = local_target(ROOT_ROUTE, link)
        if resolved is None:
            continue
        target, anchor = resolved
        if target not in public:
            website.fail(f"{ROOT_ROUTE}: missing local public resource: {link} ({target})")
        if anchor and target in documents and anchor not in documents[target].identifiers:
            website.fail(f"{ROOT_ROUTE}: missing local anchor: {link} ({target}#{anchor})")
        targets.add(target)
    if ROOT_ALTERNATE not in targets:
        website.fail(f"{ROOT_ROUTE}: site root does not link to the Spanish landing")
    return len(targets)


def verify_landing(route, document):
    """The landing must keep its hero, call-to-action buttons and feature-card grid."""
    def matching(tag, cls, inside=None):
        return [(element, ancestors) for element, ancestors in document.elements
                if element[0] == tag and (cls is None or cls in element[1])
                and (inside is None or any(a[0] == inside[0] and inside[1] in a[1]
                                           for a in ancestors))]
    hero = ("section", "hero")
    problems = []
    if not matching("main", "landing"):
        problems.append("main.landing")
    if len(matching("section", "hero")) != 1:
        problems.append("one section.hero")
    if len(matching("h1", "title", hero)) != 1:
        problems.append("hero h1.title")
    if not matching("p", "eyebrow", hero) or not matching("p", "lead", hero):
        problems.append("hero eyebrow and lead")
    if len(matching("a", "primary", ("nav", "actions"))) != 1 \
            or len(matching("a", "button", ("nav", "actions"))) < 2:
        problems.append("one primary and secondary buttons in nav.actions")
    cards = matching("section", "feature-card", ("div", "feature-grid"))
    if len(cards) != 3 or len(matching("h2", None, ("section", "feature-card"))) != 3:
        problems.append("three headed feature cards in div.feature-grid")
    if problems:
        website.fail(f"{route}: landing lacks " + ", ".join(problems))


class Document(HTMLParser):
    def __init__(self, source):
        super().__init__(convert_charrefs=True)
        self.identifiers = set()
        self.links = []
        self.language = None
        self.scripts = 0
        self.title = ""
        self.text = []
        self.elements = []
        self._stack = []
        self._title = False
        self.feed(source)
        self.close()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        element = (tag, frozenset((attrs.get("class") or "").split()))
        # Each element with its ancestors, so the landing check can test nesting.
        self.elements.append((element, tuple(self._stack)))
        if tag not in VOID_ELEMENTS:
            self._stack.append(element)
        if "id" in attrs:
            if attrs["id"] in self.identifiers:
                website.fail(f"Duplicate HTML identifier: {attrs['id']}")
            self.identifiers.add(attrs["id"])
        if tag == "html":
            self.language = attrs.get("lang")
        if tag == "script":
            self.scripts += 1
        if tag == "title":
            self._title = True
        for attribute in ("href", "src"):
            if attrs.get(attribute):
                self.links.append(attrs[attribute])

    def handle_endtag(self, tag):
        for index in range(len(self._stack) - 1, -1, -1):
            if self._stack[index][0] == tag:
                del self._stack[index:]
                break
        if tag == "title":
            self._title = False

    def handle_data(self, data):
        self.text.append(data)
        if self._title:
            self.title += data


def project_inputs(manifest_path):
    project = manifest_path.parent
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    output = website.confined(project, manifest["output"])
    public = {page["route"]: "text/html" for page in manifest["pages"]}
    public.update({asset["route"]: "asset" for asset in manifest["assets"]})
    documents = {}
    data = {}
    for page in manifest["pages"]:
        route = page["route"]
        source = website.confined(output, route.lstrip("/"))
        documents[route] = Document(source.read_text(encoding="utf-8"))
        data[route] = json.loads(
            website.confined(project, page["data"]).read_text(encoding="utf-8")
        )
    return manifest, output, public, documents, data


def verify_static_svg(path, text):
    """Published brand SVGs must stay inert: no scripts, handlers or references."""
    if re.search(r"<\s*(script|foreignObject|iframe|use|image)\b|\son\w+\s*=|href\s*=|url\(",
                 text, re.IGNORECASE):
        website.fail(f"Published SVG contains active or external content: {path}")


def verify_files(output, public):
    expected = {route.lstrip("/") for route in public}
    actual = set()
    for path in output.rglob("*"):
        if path.is_symlink():
            website.fail(f"Published output contains a symlink: {path}")
        if path.is_file():
            actual.add(path.relative_to(output).as_posix())
    unexpected = actual - expected - {OUTPUT_INVENTORY}
    missing = expected - actual
    if unexpected or missing:
        website.fail(f"Public file inventory differs: unexpected={sorted(unexpected)}, "
                     f"missing={sorted(missing)}")
    for path in expected:
        suffix = Path(path).suffix
        if suffix not in (".html", ".css", ".svg", ".png") and \
                "/" + path not in (llms.INDEX_ROUTE, llms.FULL_ROUTE):
            website.fail(f"Website unexpectedly publishes a source/non-static file: {path}")
        if suffix == ".svg":
            verify_static_svg(path, (output / path).read_text(encoding="utf-8"))
    inventory = output / OUTPUT_INVENTORY
    if inventory.exists():
        value = json.loads(inventory.read_text(encoding="utf-8"))
        if value.get("version") != 1 or set(value.get("files", {})) != expected:
            website.fail("Internal output ownership inventory differs from public files")
        for name, fingerprint in value["files"].items():
            if website.digest(website.confined(output, name).read_bytes()) != fingerprint:
                website.fail(f"Published file differs from its owned fingerprint: {name}")


def verify_links(public, documents, data):
    checked = 0
    for route, document in documents.items():
        inputs = data[route]
        if document.language != inputs["language"] or document.title != inputs["title"]:
            website.fail(f"{route}: document language/title differs from typed page inputs")
        if document.scripts:
            website.fail(f"{route}: reference website unexpectedly requires a script element")
        commit = urlsplit(inputs["source_url"]).path.rstrip("/").rsplit("/", 1)[-1]
        if not re.fullmatch(r"[a-fA-F0-9]{40,64}", commit):
            website.fail(f"{route}: source revision is not a full Git SHA")
        for link in document.links:
            parts = urlsplit(link)
            if link.startswith(website.REPOSITORY + "/blob/") or link.startswith(
                website.REPOSITORY + "/tree/"
            ):
                if not any(
                    link.startswith(f"{website.REPOSITORY}/{kind}/{commit}/")
                    for kind in ("blob", "tree")
                ):
                    website.fail(f"{route}: repository source link is not build-pinned: {link}")
            resolved = local_target(route, link)
            if resolved is None:
                continue
            target, anchor = resolved
            if target not in public:
                website.fail(f"{route}: missing local public resource: {link} ({target})")
            if anchor and target in documents:
                if anchor not in documents[target].identifiers:
                    website.fail(f"{route}: missing local anchor: {link} ({target}#{anchor})")
            checked += 1
    return checked


def verify_llms(output, public, documents, base, budget=llms.FULL_BUDGET):
    """llms.txt and llms-full.txt are published, linked and resolvable.

    Every HTML page links to both files; every link in llms.txt, and every
    website link in llms-full.txt, reaches a published route and anchor; and
    llms-full.txt stays within its documented size budget.
    """
    texts = {}
    for route in (llms.INDEX_ROUTE, llms.FULL_ROUTE):
        if route not in public:
            website.fail(f"{route} is not published")
        texts[route] = website.confined(output, route.lstrip("/")).read_text(encoding="utf-8")
    index, full = texts[llms.INDEX_ROUTE], texts[llms.FULL_ROUTE]
    if not re.match(r"# [^\n]+\n\n> [^\n]+\n", index) or "\n## " not in index:
        website.fail(f"{llms.INDEX_ROUTE}: missing H1, blockquote summary or link sections")
    size = len(full.encode())
    if size > budget:
        website.fail(f"{llms.FULL_ROUTE} is {size} bytes, over its {budget}-byte budget")
    for route, document in documents.items():
        targets = {resolved[0] for resolved in map(partial(local_target, route), document.links)
                   if resolved}
        if not {llms.INDEX_ROUTE, llms.FULL_ROUTE} <= targets:
            website.fail(f"{route}: page does not link to {llms.INDEX_ROUTE} "
                         f"and {llms.FULL_ROUTE}")
    prefix = urlsplit(base).path
    checked = 0
    index_targets = set()
    for name, text in texts.items():
        for link in llms.links(text):
            if not link.startswith(base):
                if name == llms.INDEX_ROUTE:
                    website.fail(f"{name}: link outside the website: {link}")
                continue
            parts = urlsplit(link)
            target = "/" + unquote(parts.path[len(prefix):])
            if target not in public:
                website.fail(f"{name}: link to an unpublished page: {link}")
            if parts.fragment and target in documents \
                    and unquote(parts.fragment) not in documents[target].identifiers:
                website.fail(f"{name}: link to a missing anchor: {link}")
            if name == llms.INDEX_ROUTE:
                index_targets.add(target)
            checked += 1
    if llms.FULL_ROUTE not in index_targets:
        website.fail(f"{llms.INDEX_ROUTE} does not link to {llms.FULL_ROUTE}")
    return checked, size, len(index.encode())


def verify_metadata(metadata, public, documents):
    api = website.PublicApi(metadata)
    prefix = "/" + api.crate + "/"
    expected = {page.route for page in api.pages}
    actual = {route for route in public if route.startswith(prefix)}
    if actual != expected:
        website.fail(f"Public API route graph differs: unexpected={sorted(actual - expected)}, "
                     f"missing={sorted(expected - actual)}")
    for page in api.pages:
        document = documents[page.route]
        expected_anchors = {anchor for _, anchor in api._member_list(page)}
        actual_anchors = {
            anchor for anchor in document.identifiers if anchor.startswith((
                "method.", "tymethod.", "structfield.", "variant.",
                "associatedtype.", "associatedconstant.",
            ))
        }
        if actual_anchors != expected_anchors:
            website.fail(f"{page.route}: public API member graph differs: "
                         f"unexpected={sorted(actual_anchors - expected_anchors)}, "
                         f"missing={sorted(expected_anchors - actual_anchors)}")
    included = set(api.routes) | set(api.members)
    excluded = {
        str(item["id"]) for item in api.index.values()
        if item["crate_id"] == api.crate_id and item.get("name")
        and str(item["id"]) not in included
    }
    return len(expected), len(excluded)


def verify_mobile_layout(route, layout):
    if (
        abs(layout["viewport_width"] - MOBILE_WIDTH) > 1
        or abs(layout["visual_width"] - MOBILE_WIDTH) > 1
        or abs(layout["visual_scale"] - 1) > 0.01
    ):
        website.fail(f"{route}: mobile viewport is scaled or not {MOBILE_WIDTH}px: {layout}")
    if layout["content_width"] > layout["viewport_width"] + 1:
        website.fail(f"{route}: mobile document overflows horizontally: "
                     f"{layout['content_width']} > {layout['viewport_width']}")
    for name, minimum in (
        ("root", 0), ("body", 0), ("main", 16), ("paragraph", 16),
        ("heading", 16), ("code", 12), ("pre", 12),
    ):
        sample = layout.get(name)
        if (
            sample is None or sample["display"] == "none"
            or sample["visibility"] != "visible" or float(sample["opacity"]) <= 0
        ):
            website.fail(f"{route}: mobile {name} content is not visible")
        font = re.fullmatch(r"([0-9.]+)px", sample["font_size"])
        if font is None or float(font[1]) < minimum:
            website.fail(f"{route}: mobile {name} font is unreadably small: {sample['font_size']}")
    main = layout["main"]
    if main["left"] < -1 or main["right"] > MOBILE_WIDTH + 1 or main["content_width"] < 200:
        website.fail(f"{route}: mobile reading column is clipped or too narrow: {main}")
    if route == LONG_API_ROUTE and layout["content_height"] <= layout["viewport_height"]:
        website.fail(f"{route}: long mobile API document is unexpectedly clipped")
    if any(layout[name]["overflow_y"] in ("hidden", "clip") for name in ("root", "body")):
        website.fail(f"{route}: mobile document disables vertical reading/scrolling")
    pre = layout.get("pre")
    if pre is None or pre["overflow_x"] not in ("auto", "scroll"):
        website.fail(f"{route}: mobile source examples lack a contained horizontal scroller")


def browser_read(output, public, documents, data, root=website.ROOT, executable=None):
    requested = executable or os.environ.get("CHROME_BIN")
    if requested:
        executable = shutil.which(str(requested))
        if not executable:
            website.fail(f"Configured Chromium executable is unavailable: {requested}")
        executable = str(Path(executable).resolve())
    else:
        executable = next(
            (path for name in ("chromium", "chromium-browser", "google-chrome")
             if (path := shutil.which(name))),
            None,
        )
    if not executable:
        website.fail("Browser verification requested, but no installed Chromium was found")
    node = shutil.which("node")
    if not node:
        website.fail("Browser verification needs an installed Node with built-in WebSocket support")
    workspace = root / "target" / ("website-browser-" + uuid4().hex)
    workspace.mkdir(parents=True)
    requests = []

    class Handler(SimpleHTTPRequestHandler):
        def do_GET(self):
            if not self.path.startswith(MOUNT):
                self.send_error(404)
                return
            self.path = "/" + self.path[len(MOUNT):]
            super().do_GET()

        def log_request(self, code="-", size="-"):
            requests.append((urlsplit(self.path).path, int(code)))

        def log_message(self, format, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), partial(Handler, directory=str(output)))
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_port}" + MOUNT.rstrip("/")
    routes = [
        "/index.html", "/en/home.html", "/es/home.html", "/en/engine.html",
        "/fox_framework/index.html", "/fox_framework/template/struct.Engine.html",
        "/fox_framework/api/struct.JsonApi.html", "/fox_framework/api/struct.Operation.html",
        "/fox_framework/render/struct.HttpRenderer.html",
        "/fox_framework/observe/struct.Observability.html",
    ]
    routes = [route for route in routes if route in documents]
    mobile_routes = [
        ROOT_ROUTE, "/en/home.html", "/es/home.html", "/en/engine.html", "/es/engine.html", LONG_API_ROUTE,
    ]
    mobile_routes = [route for route in mobile_routes if route in documents]
    try:
        with urlopen(base + "/index.html", timeout=5) as response:
            if response.status != 200:
                website.fail("Browser proof server did not become ready")
        for source in (
            "fox.site.json", "data/en/home.json", "guides/en/home.md", "templates/layout.fox",
            "metadata/fox_framework.json",
        ):
            try:
                with urlopen(base + "/" + source, timeout=5):
                    website.fail(f"Source input is HTTP-accessible from the public directory: {source}")
            except HTTPError as error:
                if error.code != 404:
                    raise
        profile = workspace / "profile"
        scratch = workspace / "scratch"
        scratch.mkdir()
        # A relative scratch path avoids Unix socket limits in long checkouts.
        environment = dict(os.environ, TMPDIR=".",
                           XDG_CACHE_HOME=str(workspace / "cache"),
                           XDG_CONFIG_HOME=str(workspace / "config"))
        try:
            process = subprocess.run(
                [node, str(website.ROOT / "scripts/verify_website_browser.mjs")],
                input=json.dumps({"executable": str(executable), "profile": str(profile),
                                  "origin": base, "routes": routes,
                                  "mobile": {"width": MOBILE_WIDTH, "height": MOBILE_HEIGHT,
                                             "routes": mobile_routes}}),
                check=True, capture_output=True, text=True, encoding="utf-8",
                timeout=180, env=environment, cwd=scratch,
            )
        except subprocess.CalledProcessError as error:
            website.fail(f"Chromium proof failed ({error.returncode}): {error.stderr[-6000:]}")
        result = json.loads(process.stdout)
        if [entry["route"] for entry in result["documents"]] != routes:
            website.fail("Chromium did not return every requested representative document")
        if [entry["route"] for entry in result["mobileDocuments"]] != mobile_routes:
            website.fail("Chromium did not return every requested mobile-emulated document")
        for entry in result["documents"] + result["mobileDocuments"]:
            route = entry["route"]
            actual = Document(entry["html"])
            expected = documents[route]
            if actual.language != data[route]["language"] or actual.title != expected.title:
                website.fail(f"{route}: no-JavaScript Chromium document language/title differs: "
                             f"actual={(actual.language, actual.title)!r}, "
                             f"expected={(data[route]['language'], expected.title)!r}; "
                             f"requests={requests[-5:]!r}; stderr={process.stderr[-1000:]}")
            if not expected.identifiers.issubset(actual.identifiers):
                website.fail(f"{route}: Chromium lost public document/member identifiers")
            if "".join(expected.text).split() != "".join(actual.text).split():
                website.fail(f"{route}: Chromium no-JavaScript content differs from published HTML")
            if "layout" in entry:
                verify_mobile_layout(route, entry["layout"])
        if not any(path == "/site.css" and code == 200 for path, code in requests):
            website.fail("Chromium did not successfully load the subpath-relative stylesheet")
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
        shutil.rmtree(workspace)
    return len(routes), len(mobile_routes)


def verify(manifest_path, metadata, browser=False, root=website.ROOT):
    _, output, public, documents, data = project_inputs(manifest_path)
    verify_files(output, public)
    links = verify_links(public, documents, data)
    root_targets = verify_root(public, documents)
    for route in LANDING_ROUTES:
        verify_landing(route, documents[route])
    api_pages, excluded = verify_metadata(metadata, public, documents)
    catalog = json.loads((root / llms.CATALOG).read_text(encoding="utf-8"))
    llms_links, llms_full, llms_index = verify_llms(
        output, public, documents, catalog["base_url"])
    browsers, mobiles = browser_read(output, public, documents, data, root) if browser else (0, 0)
    return {
        "public_files": len(public), "html_pages": len(documents), "local_links": links,
        "root_local_targets": root_targets,
        "llms_links": llms_links, "llms_txt_bytes": llms_index,
        "llms_full_txt_bytes": llms_full, "llms_full_txt_budget": llms.FULL_BUDGET,
        "api_pages": api_pages, "excluded_metadata_items": excluded,
        "no_javascript_browser_pages": browsers,
        "no_javascript_mobile_pages": mobiles,
        "mobile_emulation_width": MOBILE_WIDTH if mobiles else None,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, nargs="?",
                        default=website.ROOT / website.PROJECT / "fox.site.json")
    parser.add_argument("--metadata", type=Path,
                        default=website.ROOT / "target/api-metadata/doc/fox_framework.json")
    parser.add_argument("--browser", action="store_true")
    args = parser.parse_args()
    metadata = json.loads(args.metadata.read_text(encoding="utf-8"))
    print(json.dumps(verify(args.manifest.resolve(), metadata, args.browser), sort_keys=True))


if __name__ == "__main__":
    main()
