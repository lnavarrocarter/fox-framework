"""Freeze bilingual guides and public rustdoc JSON into a Fox Site project.

Python produces Markdown, typed JSON inputs and an explicit source inventory,
never public HTML. `fox site build` compiles every guide and API page.
"""

import argparse
from dataclasses import dataclass
import hashlib
from html.parser import HTMLParser
import html
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
from urllib.parse import quote, unquote, urlsplit, urlunsplit

import docs

ROOT = Path(__file__).resolve().parent.parent
NIGHTLY = "nightly-2026-11-30"
RUSTDOC_FORMAT = 61
REPOSITORY = "https://github.com/lnavarrocarter/fox-framework"
PROJECT = Path("target/fox-website-source")
INVENTORY = ".fox-website-files.json"
JOURNAL = ".fox-website-files.pending.json"
PAGE_FIELDS = (
    "title", "language", "description", "css_url", "home_url", "alternate_url",
    "alternate_language", "alternate_label", "skip_label", "nav_label", "status",
    "generator", "source_url", "logo_url", "favicon_url", "favicon_png_url",
    "main_class", "hero_title", "eyebrow", "lead", "actions_label",
    "llms_url", "llms_full_url",
)
TEMPLATES = ("page.fox", "landing.fox", "layout.fox", "link.fox", "action.fox", "feature.fox")
# Brand assets copied verbatim from website/assets: (source name, public route).
BRAND_ASSETS = (
    ("fox-mark.svg", "/fox-mark.svg"),
    ("favicon.svg", "/favicon.svg"),
    ("favicon-32.png", "/favicon-32.png"),
)
ROUTE_KINDS = {
    "struct": "struct", "enum": "enum", "union": "union", "trait": "trait",
    "trait_alias": "traitalias", "type_alias": "type", "function": "fn",
    "constant": "constant", "static": "static", "macro": "macro",
    "proc_attribute": "attr", "proc_derive": "derive", "extern_type": "foreigntype",
    "primitive": "primitive",
}


def fail(message):
    raise ValueError(message)


def variant(value, context):
    if not isinstance(value, dict) or len(value) != 1:
        fail(f"Unsupported {context}: {value!r}")
    return next(iter(value.items()))


def relative_url(route, destination):
    """Both arguments are absolute site routes, never deployment-root URLs."""
    path, separator, fragment = destination.partition("#")
    relative = os.path.relpath(path, str(PurePosixPath(route).parent))
    return PurePosixPath(relative).as_posix() + (separator + fragment if separator else "")


def confined(root, name):
    path = PurePosixPath(name)
    if (
        not name or path.is_absolute() or ".." in path.parts
        or "\\" in name or "\x00" in name
    ):
        fail(f"Unsafe generated project path: {name!r}")
    destination = root
    for part in path.parts:
        destination /= part
        if destination.is_symlink():
            fail(f"Symlink is not allowed in generated project: {destination}")
    return destination


def json_bytes(value):
    return (json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode()


def digest(content):
    return hashlib.sha256(content).hexdigest()


def write_atomic(destination, content):
    """Replace one file by rename, so readers never see a half-written file."""
    temporary = destination.with_name(f".{destination.name}.fox-tmp")
    temporary.write_bytes(content)
    os.replace(temporary, destination)


def read_inventory(path, description):
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict) or any(not isinstance(name, str) for name in value):
        fail(f"Invalid generated source {description}")
    return value


def recover_interrupted(project, journal):
    """Accept a half-applied publication: every file is old, new or absent."""
    pending = read_inventory(journal, "journal")
    recovered = {}
    for name, allowed in pending.items():
        if not isinstance(allowed, list) or not all(
            item is None or isinstance(item, str) for item in allowed
        ):
            fail("Invalid generated source journal")
        destination = confined(project, name)
        temporary = destination.with_name(f".{destination.name}.fox-tmp")
        if temporary.is_file() and not temporary.is_symlink():
            temporary.unlink()
        if destination.exists():
            if not destination.is_file():
                fail(f"Refusing to overwrite unknown generated project file: {destination}")
            current = digest(destination.read_bytes())
            if current not in allowed:
                fail(f"Generated source was modified; refusing to overwrite: {destination}")
            recovered[name] = current
        elif None not in allowed:
            fail(f"Inventoried source is missing: {destination}")
    return recovered


def publish_sources(project, files):
    """Replace only inventoried, unmodified files; leave the last dist alone.

    A journal listing each file's accepted old and new digests is written
    before any file changes and removed after the new inventory is in place,
    so an interrupted run (Ctrl-C, full disk) can be repeated safely.
    """
    if project.is_symlink():
        fail(f"Symlink project directory: {project}")
    inventory = confined(project, INVENTORY)
    journal = confined(project, JOURNAL)
    if journal.exists():
        old = recover_interrupted(project, journal)
    else:
        old = read_inventory(inventory, "inventory") if inventory.exists() else {}
        if any(not isinstance(value, str) for value in old.values()):
            fail("Invalid generated source inventory")
        for name in set(old) | set(files):
            destination = confined(project, name)
            if destination.exists():
                if name not in old or not destination.is_file():
                    fail(f"Refusing to overwrite unknown generated project file: {destination}")
                if digest(destination.read_bytes()) != old[name]:
                    fail(f"Generated source was modified; refusing to overwrite: {destination}")
            elif name in old:
                fail(f"Inventoried source is missing: {destination}")
    for name in files.keys() - old.keys():
        if confined(project, name).exists():
            fail(f"Refusing to overwrite unknown generated project file: {confined(project, name)}")
    new = {name: digest(value) for name, value in files.items()}
    project.mkdir(parents=True, exist_ok=True)
    write_atomic(journal, json_bytes({
        name: sorted({old.get(name), new.get(name)}, key=lambda item: item or "")
        for name in set(old) | set(new)
    }))
    for name, content in files.items():
        destination = confined(project, name)
        destination.parent.mkdir(parents=True, exist_ok=True)
        write_atomic(destination, content)
    for name in old.keys() - files.keys():
        confined(project, name).unlink()
    write_atomic(inventory, json_bytes(new))
    journal.unlink()


def map_prose(text, transform):
    """Keep authored examples byte-for-byte, including Markdown-looking code."""
    result = []
    prose = []
    fence = None
    for line in text.splitlines(keepends=True):
        if fence is not None:
            result.append(line)
            if re.fullmatch(r" {0,3}" + re.escape(fence[0])
                            + "{" + str(len(fence)) + r",}[ \t]*\n?", line):
                fence = None
            continue
        opening = re.match(r"^ {0,3}(`{3,}|~{3,})", line)
        if opening:
            result.append(transform("".join(prose)))
            prose.clear()
            fence = opening[1]
            result.append(line)
        else:
            prose.append(line)
    result.append(transform("".join(prose)))
    return "".join(result)


def substitute_outside_code(pattern, replace, text, flags=0):
    spans = [(match.start(), match.end()) for match in re.finditer(r"(`+).*?\1", text)]
    return re.sub(
        pattern,
        lambda match: match[0] if any(start <= match.start() < end for start, end in spans)
        else replace(match),
        text, flags=flags,
    )


class LandingMarkdown(HTMLParser):
    """Translate the two reviewed landing pages' presentation blocks to Markdown."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.output = []
        self.links = []
        self.heading = None

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag in ("div", "section", "p"):
            self.output.append("\n\n")
        elif tag in ("h2", "h3"):
            self.heading = tag
            self.output.append("\n\n" + "#" * int(tag[1]) + " ")
        elif tag == "a":
            self.links.append(attrs["href"])
            self.output.append("[")
        else:
            fail(f"Unsupported landing source HTML element: {tag}")

    def handle_endtag(self, tag):
        if tag == "a":
            self.output.append("](" + self.links.pop() + ")")
        elif tag in ("div", "section", "p", "h2", "h3"):
            self.output.append("\n\n")
        else:
            fail(f"Unsupported landing source HTML element: {tag}")

    def handle_data(self, data):
        self.output.append(data)


def landing_markdown(text):
    def convert(part):
        parser = LandingMarkdown()
        parser.feed(part)
        parser.close()
        if parser.links:
            fail("Unclosed landing source link")
        return "".join(parser.output)
    return map_prose(text, convert)


LANDING_HERO = re.compile(
    r'\A# (?P<title>[^\n<>]+)\n\n'
    r'<p class="eyebrow">(?P<eyebrow>[^<>\n]+)</p>\n\n'
    r'(?P<lead>(?:[^<>\n]+\n)+)\n'
    r'<div class="actions">\n(?P<actions>(?:<a [^\n]+</a>\n)+)</div>\n\n'
    r'<div class="feature-grid">\n(?P<features>(?:<section class="feature-card">\n'
    r'<h2>[^<>\n]+</h2>\n<p>[^<>\n]+</p>\n</section>\n)+)</div>\n'
)
LANDING_ACTION = re.compile(r'<a class="button( primary)?" href="([a-z0-9-]+\.html)">([^<>]+)</a>\n')
LANDING_FEATURE = re.compile(
    r'<section class="feature-card">\n<h2>([^<>\n]+)</h2>\n<p>([^<>\n]+)</p>\n</section>\n'
)


def landing_parts(text):
    """Split a reviewed landing source into typed hero data and ordinary Markdown.

    The hero is a fixed, reviewed shape (title, eyebrow, lead, actions, feature
    cards). Its values become typed string data rendered by landing.fox, never raw
    HTML; anything that does not match the shape fails the build.
    """
    match = LANDING_HERO.match(text)
    if not match:
        fail("Landing source does not match the reviewed hero structure")

    def exact(pattern, block, what):
        found = list(pattern.finditer(block))
        if "".join(item[0] for item in found) != block:
            fail(f"Unsupported landing {what} markup")
        return found

    lead = " ".join(match["lead"].split())
    if re.search(r"[`*_\[\]<>]", lead):
        fail("Landing lead must be plain text")
    actions = [{"label": html.unescape(item[3]), "url": item[2],
                "variant": "button primary" if item[1] else "button"}
               for item in exact(LANDING_ACTION, match["actions"], "action")]
    features = [{"title": html.unescape(item[1]), "body": html.unescape(item[2])}
                for item in exact(LANDING_FEATURE, match["features"], "feature card")]
    hero = {
        "hero_title": html.unescape(match["title"].strip()),
        "eyebrow": html.unescape(match["eyebrow"].strip()),
        "lead": html.unescape(lead),
        "actions": actions,
        "features": features,
    }
    return hero, text[match.end():].lstrip("\n")


def repository_link(root, route, url, commit):
    parts = urlsplit(url)
    prefix = "/lnavarrocarter/fox-framework/"
    if parts.netloc != "github.com" or not parts.path.startswith(prefix):
        return None
    kind, separator, tail = parts.path[len(prefix):].partition("/")
    if not separator or kind not in ("blob", "tree"):
        return None
    segments = unquote(tail).strip("/").split("/")
    target = None
    for offset in range(1, len(segments)):
        relative = PurePosixPath(*segments[offset:])
        if ".." in relative.parts:
            fail(f"Repository source URL escapes the reviewed tree: {url}")
        candidate = root / relative
        if candidate.exists():
            target = candidate
            break
    if target is None:
        if kind == "tree" and len(segments) == 1:
            target = root
        else:
            fail(f"Repository source URL has no reviewed file/directory suffix: {url}")
    relative = target.relative_to(root)
    if (
        len(relative.parts) >= 3 and relative.parts[0] == "docs"
        and relative.parts[1] in ("en", "es") and target.suffix == ".md"
    ):
        destination = "/" + relative.relative_to("docs").with_suffix(".html").as_posix()
        return urlunsplit(("", "", relative_url(route, destination), parts.query, parts.fragment))
    path = "" if relative == Path(".") else quote(relative.as_posix(), safe="/")
    return urlunsplit((
        "https", "github.com", prefix + kind + "/" + commit + "/" + path,
        parts.query, parts.fragment,
    ))


def rewrite_guide_links(root, source, route, text, commit):
    def rewrite(url):
        parts = urlsplit(url)
        if parts.scheme or parts.netloc:
            return repository_link(root, route, url, commit) or url
        if not parts.path:
            return url
        target = (source.parent / unquote(parts.path)).resolve()
        if not target.is_relative_to(root):
            fail(f"{source}: source link escapes repository: {url}")
        relative = target.relative_to(root)
        if (
            len(relative.parts) >= 3 and relative.parts[0] == "docs"
            and relative.parts[1] in ("en", "es")
            and target.suffix in (".md", ".html")
        ):
            markdown = target.with_suffix(".md")
            if not markdown.is_file():
                fail(f"{source}: missing translated guide link: {url}")
            destination = "/" + relative.relative_to("docs").with_suffix(".html").as_posix()
            return urlunsplit(("", "", relative_url(route, destination),
                               parts.query, parts.fragment))
        if not target.is_file():
            fail(f"{source}: missing repository source: {url}")
        return urlunsplit((
            "https", "github.com",
            f"/lnavarrocarter/fox-framework/blob/{commit}/" + quote(relative.as_posix(), safe="/"),
            parts.query, parts.fragment,
        ))

    def transform(part):
        part = substitute_outside_code(
            r"(!?\[[^\]\n]*\]\()([^\s)]+)([^)\n]*\))",
            lambda match: match[1] + rewrite(match[2]) + match[3], part,
        )
        return re.sub(
            r"(?m)^(\s*\[[^\]\n]+\]:\s*)(\S+)",
            lambda match: match[1] + rewrite(match[2]), part,
        )
    return map_prose(text, transform)


@dataclass(frozen=True)
class ApiPage:
    identifier: str
    name: str
    route: str


class PublicApi:
    """Traverse the effective public graph, not rustdoc's private/internal index."""

    def __init__(self, metadata, root=ROOT):
        if metadata.get("format_version") != RUSTDOC_FORMAT:
            fail(f"Unsupported rustdoc JSON format {metadata.get('format_version')}; "
                 f"expected {RUSTDOC_FORMAT} from {NIGHTLY}")
        self.metadata = metadata
        self.root = root
        self.index = metadata["index"]
        self.paths = metadata["paths"]
        self.root_id = str(metadata["root"])
        self.crate_id = self.item(self.root_id)["crate_id"]
        self.crate = self.item(self.root_id)["name"]
        self.pages = []
        self.routes = {}
        self.members = {}
        self.external_exports = {}
        self._references = set()
        self._route_names = set()
        self._walk(self.root_id, (), self.crate, ())
        for page in self.pages:
            self._member_list(page)

    def item(self, identifier):
        try:
            return self.index[str(identifier)]
        except KeyError:
            fail(f"Missing reachable public rustdoc item {identifier}")

    @staticmethod
    def inner(item):
        return variant(item["inner"], "rustdoc item kind")

    @staticmethod
    def hidden(item):
        return any(
            "doc(hidden)" in (attr if isinstance(attr, str) else attr.get("other", ""))
            for attr in item.get("attrs", [])
        )

    def _walk(self, identifier, directory, name, ancestors):
        identifier = str(identifier)
        if identifier in ancestors:
            fail(f"Public module/reexport cycle at {name}")
        item = self.item(identifier)
        if self.hidden(item):
            return
        kind, body = self.inner(item)
        if kind == "use":
            target = body["id"]
            if target is None:
                fail(f"Unresolved public reexport {body['source']}")
            target = str(target)
            if target not in self.index or self.item(target)["crate_id"] != self.crate_id:
                self.external_exports.setdefault(directory, []).append(body)
                self.link_for(target, "/index.html")
            elif body["is_glob"]:
                exported = self.item(target)
                export_kind, export_body = self.inner(exported)
                if export_kind != "module":
                    fail(f"Unsupported public glob reexport: {body['source']}")
                for child in export_body["items"]:
                    child_item = self.item(child)
                    if child_item["visibility"] == "public":
                        child_name = child_item["name"]
                        if self.inner(child_item)[0] == "use":
                            child_name = self.inner(child_item)[1]["name"]
                        self._walk(child, directory, child_name, ancestors + (identifier, target))
            else:
                self._walk(target, directory, body["name"], ancestors + (identifier,))
            return
        if kind == "module":
            components = directory + (name,)
            route = "/" + "/".join(components) + "/index.html"
        else:
            if kind == "proc_macro":
                kind = {"bang": "macro", "attr": "proc_attribute",
                        "derive": "proc_derive"}.get(body["kind"])
            if kind not in ROUTE_KINDS:
                fail(f"Unsupported public rustdoc item kind: {kind} ({name})")
            components = directory
            route = "/" + "/".join((*directory, f"{ROUTE_KINDS[kind]}.{name}.html"))
        if route in self._route_names:
            # A public glob may repeat an identical explicit reexport.
            if any(page.route == route and page.identifier == identifier for page in self.pages):
                return
            fail(f"Conflicting public API route: {route}")
        self._route_names.add(route)
        self.routes.setdefault(identifier, route)
        self.pages.append(ApiPage(identifier, name, route))
        if kind == "module":
            children = [self.item(child) for child in body["items"]]
            # Prefer direct public definitions over same-module reexport aliases.
            children.sort(key=lambda child: self.inner(child)[0] == "use")
            for child in children:
                if child["visibility"] != "public":
                    continue
                child_name = child["name"]
                if self.inner(child)[0] == "use":
                    child_name = self.inner(child)[1]["name"]
                self._walk(child["id"], components, child_name, ancestors + (identifier,))

    def _member_list(self, page):
        item = self.item(page.identifier)
        kind, body = self.inner(item)
        result = []

        def append(identifier, anchor, visible=False):
            if identifier is None:
                return
            child = self.item(identifier)
            if self.hidden(child) or (visible and child["visibility"] != "public"):
                return
            if any(previous[1] == anchor for previous in result):
                anchor += "-" + str(sum(value[1].startswith(anchor) for value in result))
            result.append((str(identifier), anchor))
            self.members.setdefault(str(identifier), page.route + "#" + anchor)

        if kind == "struct":
            shape = body["kind"]
            if shape == "unit":
                fields = []
            else:
                shape_kind, value = variant(shape, "struct shape")
                if shape_kind == "plain":
                    fields = value["fields"]
                elif shape_kind == "tuple":
                    fields = value
                else:
                    fail(f"Unsupported public struct shape: {shape_kind}")
            for number, field in enumerate(fields):
                if field is not None:
                    child = self.item(field)
                    append(field, "structfield." + (child["name"] or str(number)), True)
        elif kind == "union":
            for field in body["fields"]:
                append(field, "structfield." + self.item(field)["name"], True)
        elif kind == "enum":
            for value in body["variants"]:
                child = self.item(value)
                prefix = "variant." + child["name"]
                append(value, prefix)
                shape = self.inner(child)[1]["kind"]
                if shape == "plain":
                    continue
                shape_kind, shape_body = variant(shape, "enum variant shape")
                if shape_kind not in ("tuple", "struct"):
                    fail(f"Unsupported enum variant shape: {shape_kind}")
                fields = shape_body if shape_kind == "tuple" else shape_body["fields"]
                for number, field in enumerate(fields):
                    if field is not None:
                        field_name = self.item(field)["name"] or str(number)
                        append(field, prefix + ".field." + field_name)
        if kind == "trait":
            for child in body["items"]:
                append(child, self.member_anchor(self.item(child), trait=True))
        for implementation in body.get("impls", []) if isinstance(body, dict) else []:
            impl = self.item(implementation)
            impl_kind, impl_body = self.inner(impl)
            if impl_kind != "impl":
                fail(f"Unsupported implementation metadata: {impl_kind}")
            if impl_body["is_synthetic"] or impl_body["blanket_impl"] is not None:
                continue
            trait = impl_body["trait"]
            for child in impl_body["items"]:
                member = self.item(child)
                if self.hidden(member) or (trait is None and member["visibility"] != "public"):
                    continue
                # External trait implementations can contain generated/library
                # members. Link their trait instead of copying external docs.
                if trait and not self.local_span(member):
                    continue
                append(child, self.member_anchor(member), visible=trait is None)
        return result

    @staticmethod
    def local_span(item):
        span = item.get("span")
        return span and not span["filename"].startswith(("/", "<"))

    def member_anchor(self, item, trait=False):
        kind, body = self.inner(item)
        if kind == "function":
            prefix = "tymethod" if trait and not body["has_body"] else "method"
        elif kind == "assoc_const":
            prefix = "associatedconstant"
        elif kind == "assoc_type":
            prefix = "associatedtype"
        else:
            fail(f"Unsupported public API member: {kind}")
        return prefix + "." + item["name"]

    def link_for(self, identifier, route):
        identifier = str(identifier)
        if identifier in self.members:
            return relative_url(route, self.members[identifier])
        if identifier in self.routes:
            return relative_url(route, self.routes[identifier])
        summary = self.paths.get(identifier)
        if not summary:
            fail(f"No public route/type path for rustdoc item {identifier}")
        if summary["crate_id"] == self.crate_id:
            fail(f"Public API references unreachable/private item {identifier}")
        path = summary["path"]
        kind = summary["kind"]
        if kind == "module":
            destination = "/".join(path) + "/index.html"
        elif kind in ROUTE_KINDS:
            destination = "/".join((*path[:-1], f"{ROUTE_KINDS[kind]}.{path[-1]}.html"))
        else:
            fail(f"Unsupported external public type kind {kind} ({'::'.join(path)})")
        crate = self.metadata["external_crates"][str(summary["crate_id"])]
        base = crate.get("html_root_url")
        if base:
            if urlsplit(base).scheme not in ("http", "https"):
                fail(f"Invalid external documentation root: {base}")
        else:
            base = f"https://docs.rs/{crate['name']}/latest/"
        return base.rstrip("/") + "/" + destination

    def args(self, args):
        if args is None:
            return ""
        if args == "return_type_notation":
            return "(..)"
        kind, body = variant(args, "generic arguments")
        if kind == "angle_bracketed":
            values = []
            for arg in body["args"]:
                if arg == "infer":
                    values.append("_")
                    continue
                arg_kind, value = variant(arg, "generic argument")
                if arg_kind == "type":
                    values.append(self.type(value))
                elif arg_kind == "lifetime":
                    values.append(value)
                elif arg_kind == "const":
                    values.append(value["expr"])
                elif arg_kind == "infer":
                    values.append("_")
                else:
                    fail(f"Unsupported generic argument: {arg_kind}")
            for constraint in body["constraints"]:
                name = constraint["name"] + self.args(constraint["args"])
                binding_kind, binding = variant(constraint["binding"], "associated binding")
                if binding_kind == "equality":
                    term_kind, term = variant(binding, "associated equality")
                    if term_kind == "type":
                        values.append(name + " = " + self.type(term))
                    elif term_kind == "constant":
                        values.append(name + " = " + term["expr"])
                    else:
                        fail(f"Unsupported associated equality: {term_kind}")
                elif binding_kind == "constraint":
                    values.append(name + ": " + self.bounds(binding))
                else:
                    fail(f"Unsupported associated binding: {binding_kind}")
            return "<" + ", ".join(values) + ">" if values else ""
        if kind == "parenthesized":
            result = "(" + ", ".join(self.type(value) for value in body["inputs"]) + ")"
            return result + (" -> " + self.type(body["output"]) if body["output"] else "")
        if kind == "return_type_notation":
            return "(..)"
        fail(f"Unsupported generic arguments: {kind}")

    def path(self, body):
        identifier = str(body["id"])
        self._references.add(identifier)
        name = body["path"]
        if name.startswith("$crate::"):
            summary = self.paths.get(identifier)
            if summary is None:
                fail(f"No canonical path for macro-generated public type {identifier}")
            name = "::".join(summary["path"])
        return name + self.args(body.get("args"))

    def type(self, value):
        if value == "infer":
            return "_"
        kind, body = variant(value, "Rust type")
        if kind in ("primitive", "generic"):
            return body
        if kind == "resolved_path":
            return self.path(body)
        if kind == "borrowed_ref":
            return ("&" + (body["lifetime"] + " " if body["lifetime"] else "")
                    + ("mut " if body["is_mutable"] else "") + self.type(body["type"]))
        if kind == "raw_pointer":
            return ("*mut " if body["is_mutable"] else "*const ") + self.type(body["type"])
        if kind == "slice":
            return "[" + self.type(body) + "]"
        if kind == "array":
            return "[" + self.type(body["type"]) + "; " + body["len"] + "]"
        if kind == "tuple":
            return "(" + ", ".join(map(self.type, body)) + ("," if len(body) == 1 else "") + ")"
        if kind == "infer":
            return "_"
        if kind == "impl_trait":
            return "impl " + self.bounds(body)
        if kind == "dyn_trait":
            traits = []
            for trait in body["traits"]:
                traits.append(self.for_params(trait["generic_params"]) + self.path(trait["trait"]))
            if body["lifetime"]:
                traits.append(body["lifetime"])
            return "dyn " + " + ".join(traits)
        if kind == "qualified_path":
            own = self.type(body["self_type"])
            trait = body["trait"]
            prefix = own if trait is None or not trait["path"] else "<" + own + " as " + self.path(trait) + ">"
            return prefix + "::" + body["name"] + self.args(body["args"])
        if kind == "function_pointer":
            header = self.header(body["header"])
            return (self.for_params(body["generic_params"]) + header + "fn"
                    + self.function_sig(body["sig"], names=False))
        if kind == "pat":
            return self.type(body["type"]) + " is " + body["__pat_unstable_do_not_use"]
        fail(f"Unsupported Rust type kind: {kind}")

    def bounds(self, bounds):
        values = []
        for bound in bounds:
            kind, body = variant(bound, "generic bound")
            if kind == "outlives":
                values.append(body)
            elif kind == "trait_bound":
                modifier = {"none": "", "maybe": "?", "maybe_const": "~const "}.get(body["modifier"])
                if modifier is None:
                    fail(f"Unsupported trait bound modifier: {body['modifier']}")
                values.append(self.for_params(body["generic_params"]) + modifier + self.path(body["trait"]))
            elif kind == "use":
                captures = []
                for capture in body:
                    capture_kind, value = variant(capture, "precise capture")
                    if capture_kind not in ("lifetime", "param"):
                        fail(f"Unsupported precise capture kind: {capture_kind}")
                    captures.append(value)
                values.append("use<" + ", ".join(captures) + ">")
            else:
                fail(f"Unsupported generic bound kind: {kind}")
        return " + ".join(values)

    def params(self, params):
        values = []
        for param in params:
            kind, body = variant(param["kind"], "generic parameter")
            name = param["name"]
            if kind == "lifetime":
                if body["outlives"]:
                    name += ": " + " + ".join(body["outlives"])
            elif kind == "type":
                if body["is_synthetic"]:
                    self.bounds(body["bounds"])
                    continue
                if body["bounds"]:
                    name += ": " + self.bounds(body["bounds"])
                if body["default"] is not None:
                    name += " = " + self.type(body["default"])
            elif kind == "const":
                name = "const " + name + ": " + self.type(body["type"])
                if body["default"] is not None:
                    name += " = " + body["default"]
            else:
                fail(f"Unsupported generic parameter kind: {kind}")
            values.append(name)
        return "<" + ", ".join(values) + ">" if values else ""

    def for_params(self, params):
        result = self.params(params)
        return "for" + result + " " if result else ""

    def generics(self, value):
        if value is None:
            return "", ""
        predicates = []
        for predicate in value["where_predicates"]:
            kind, body = variant(predicate, "where predicate")
            if kind == "bound_predicate":
                predicates.append(self.for_params(body["generic_params"])
                                  + self.type(body["type"]) + ": " + self.bounds(body["bounds"]))
            elif kind == "lifetime_predicate":
                predicates.append(body["lifetime"] + ": " + " + ".join(body["outlives"]))
            elif kind == "eq_predicate":
                rhs_kind, rhs = variant(body["rhs"], "where equality")
                if rhs_kind == "type":
                    rhs = self.type(rhs)
                elif rhs_kind == "constant":
                    rhs = rhs["expr"]
                else:
                    fail(f"Unsupported where equality: {rhs_kind}")
                predicates.append(self.type(body["lhs"]) + " = " + rhs)
            else:
                fail(f"Unsupported where predicate: {kind}")
        return self.params(value["params"]), (" where " + ", ".join(predicates) if predicates else "")

    @staticmethod
    def header(header):
        result = ("const " if header["is_const"] else "")
        result += "async " if header["is_async"] else ""
        result += "unsafe " if header["is_unsafe"] else ""
        abi = header["abi"]
        if abi != "Rust":
            if isinstance(abi, str):
                abi = abi.replace("_", "-")
            elif isinstance(abi, dict) and len(abi) == 1:
                name, value = next(iter(abi.items()))
                abi = name + ("-unwind" if value.get("unwind") else "")
            else:
                fail(f"Unsupported function ABI: {abi}")
            result += f'extern "{abi}" '
        return result

    def function_sig(self, sig, names=True):
        inputs = [(name + ": " if names else "") + self.type(value)
                  for name, value in sig["inputs"]]
        if sig["is_c_variadic"]:
            inputs.append("...")
        return ("(" + ", ".join(inputs) + ")"
                + (" -> " + self.type(sig["output"]) if sig["output"] is not None else ""))

    def signature(self, item, name=None):
        kind, body = self.inner(item)
        name = name or item["name"]
        prefix = "pub " if item["visibility"] == "public" else ""
        generics, where = self.generics(body.get("generics") if isinstance(body, dict) else None)
        if kind == "module":
            return prefix + "mod " + name
        if kind == "function":
            return (prefix + self.header(body["header"]) + "fn " + name
                    + generics + self.function_sig(body["sig"]) + where)
        if kind in ("struct", "enum", "union"):
            signature = prefix + kind + " " + name + generics + where
            if kind == "struct" and isinstance(body["kind"], dict) and "tuple" in body["kind"]:
                fields = [self.type(self.inner(self.item(field))[1]) if field is not None else "_"
                          for field in body["kind"]["tuple"]]
                signature += "(" + ", ".join(fields) + ")"
            return signature
        if kind == "struct_field":
            return prefix + name + ": " + self.type(body)
        if kind == "variant":
            shape = body["kind"]
            result = name
            if shape != "plain":
                shape_kind, shape_body = variant(shape, "variant signature")
                if shape_kind == "tuple":
                    result += "(" + ", ".join(
                        self.type(self.inner(self.item(field))[1]) if field is not None else "_"
                        for field in shape_body) + ")"
                elif shape_kind == "struct":
                    result += " { " + ", ".join(
                        self.signature(self.item(field)) for field in shape_body["fields"]) + " }"
                else:
                    fail(f"Unsupported variant signature: {shape_kind}")
            if body["discriminant"]:
                result += " = " + body["discriminant"]["expr"]
            return result
        if kind == "trait":
            return (prefix + ("unsafe " if body["is_unsafe"] else "")
                    + ("auto " if body["is_auto"] else "") + "trait " + name + generics
                    + (": " + self.bounds(body["bounds"]) if body["bounds"] else "") + where)
        if kind == "trait_alias":
            return prefix + "trait " + name + generics + " = " + self.bounds(body["params"]) + where
        if kind == "type_alias":
            return prefix + "type " + name + generics + " = " + self.type(body["type"]) + where + ";"
        if kind == "assoc_type":
            return ("type " + name + generics
                    + (": " + self.bounds(body["bounds"]) if body["bounds"] else "")
                    + (" = " + self.type(body["type"]) if body["type"] else "") + where + ";")
        if kind in ("constant", "assoc_const"):
            value = body["const"]["expr"] if kind == "constant" else body["value"]
            return (prefix + "const " + name + ": " + self.type(body["type"])
                    + (" = " + value if value is not None else "") + ";")
        if kind == "static":
            return (prefix + "static " + ("mut " if body["is_mutable"] else "") + name
                    + ": " + self.type(body["type"]) + " = " + body["expr"] + ";")
        if kind == "macro":
            return body
        if kind == "proc_macro":
            token = "proc_macro::TokenStream"
            arguments = "input: " + token
            if body["kind"] == "bang":
                attribute = "proc_macro"
            elif body["kind"] == "attr":
                attribute = "proc_macro_attribute"
                arguments = "attribute: " + token + ", " + arguments
            elif body["kind"] == "derive":
                attribute = "proc_macro_derive(" + name
                if body["helpers"]:
                    attribute += ", attributes(" + ", ".join(body["helpers"]) + ")"
                attribute += ")"
            else:
                fail(f"Unsupported procedural macro kind: {body['kind']}")
            return f"#[{attribute}]\npub fn {name}({arguments}) -> {token}"
        if kind == "extern_type":
            return 'extern "C" { pub type ' + name + "; }"
        if kind == "impl":
            trait = body["trait"]
            return ("unsafe " if body["is_unsafe"] else "") + "impl" + generics + " " + (
                ("!" if body["is_negative"] else "") + self.path(trait) + " for "
                if trait else "") + self.type(body["for"]) + where
        fail(f"Unsupported public signature kind: {kind}")

    def linked_docs(self, item, route, commit):
        text = item.get("docs") or ""
        links = item.get("links", {})
        def transform(part):
            for label, identifier in sorted(links.items(), key=lambda pair: -len(pair[0])):
                destination = self.link_for(identifier, route)
                escaped = re.escape(label)
                part = substitute_outside_code(
                    r"(\[[^\]\n]+\]\()<?" + escaped + r">?(\))",
                    lambda match: match[1] + destination + match[2], part,
                )
                part = substitute_outside_code(
                    r"\[([^\]\n]+)\]\[" + escaped + r"\]",
                    lambda match: f"[{match[1]}]({destination})", part,
                )
                part = substitute_outside_code(
                    r"\[(`?" + escaped + r"`?)\](?![\[(])",
                    lambda match: f"[{match[1]}]({destination})", part,
                )
                part = re.sub(
                    r"(?m)^(\s*\[[^\]\n]+\]:\s*)<?" + escaped + r">?(?=\s|$)",
                    lambda match: match[1] + destination, part,
                )
            part = substitute_outside_code(
                r"(!?\[[^\]\n]*\]\()([^\s)]+)([^)\n]*\))",
                lambda match: match[1]
                + (repository_link(self.root, route, match[2], commit) or match[2])
                + match[3], part,
            )
            return re.sub(
                r"(?m)^(\s*\[[^\]\n]+\]:\s*)(\S+)",
                lambda match: match[1]
                + (repository_link(self.root, route, match[2], commit) or match[2]), part,
            )
        return map_prose(text, transform)

    def render(self, page, commit):
        item = self.item(page.identifier)
        kind, body = self.inner(item)
        self._references = set()
        sections = ["# " + page.name, "", "```rust", self.signature(item, page.name), "```", "",
                    self.linked_docs(item, page.route, commit), ""]
        span = item.get("span")
        if self.local_span(item):
            sections += [f"[Source]({REPOSITORY}/blob/{commit}/"
                         + quote(span["filename"], safe="/") + f"#L{span['begin'][0]})", ""]
        if item.get("deprecation"):
            deprecated = item["deprecation"]
            sections += ["**Deprecated" + (" since " + deprecated["since"] if deprecated["since"] else "")
                         + ".** " + (deprecated["note"] or ""), ""]
        if kind == "module":
            directory = tuple(PurePosixPath(page.route).parts[1:-1])
            children = sorted(
                (child for child in self.pages
                 if child != page and (
                     (PurePosixPath(child.route).parent == PurePosixPath(page.route).parent
                      and not child.route.endswith("/index.html"))
                     or (child.route.endswith("/index.html")
                         and PurePosixPath(child.route).parent.parent
                         == PurePosixPath(page.route).parent))),
                key=lambda child: child.name.lower(),
            )
            if children or self.external_exports.get(directory):
                sections += ["## Public items", ""]
            for child in children:
                child_item = self.item(child.identifier)
                summary = self.linked_docs(child_item, page.route, commit).split("\n\n")[0].replace("\n", " ")
                sections += [f"- [{child.name}]({relative_url(page.route, child.route)})"
                             + (": " + summary if summary else "")]
            for export in self.external_exports.get(directory, []):
                sections += [f"- [{export['name']}]({self.link_for(export['id'], page.route)})"
                             + f" — external reexport of `{export['source']}`."]
            sections.append("")
        else:
            for identifier, anchor in self._member_list(page):
                member = self.item(identifier)
                sections += [f"## {member['name']} {{#{anchor}}}", "", "```rust",
                             self.signature(member), "```", "",
                             self.linked_docs(member, page.route, commit), ""]
            implementations = []
            for identifier in body.get("impls", []) if isinstance(body, dict) else []:
                impl = self.item(identifier)
                impl_body = self.inner(impl)[1]
                if impl_body["is_synthetic"] or impl_body["blanket_impl"] is not None:
                    continue
                implementations.append(self.signature(impl))
            if implementations:
                sections += ["## Implementations", ""]
                for signature in implementations:
                    sections += ["```rust", signature, "```", ""]
        if self._references:
            sections += ["## Referenced types", ""]
            for identifier in sorted(self._references):
                summary = self.paths.get(identifier)
                label = "::".join(summary["path"]) if summary else self.item(identifier)["name"]
                sections += [f"- [{label}]({self.link_for(identifier, page.route)})"]
        return "\n".join(sections) + "\n"


ROOT_ROUTE = "/index.html"


def page_data(route, title, language, commit):
    spanish = language == "es"
    other = "en" if spanish else "es"
    if route.startswith(("/en/", "/es/")):
        alternate = "/" + other + route[3:]
    elif route == ROOT_ROUTE:
        # The site root is the English landing; its counterpart is the Spanish landing.
        alternate = f"/{other}/home.html"
    else:
        alternate = f"/{other}/index.html"
    nav = (
        (f"/{language}/home.html", "Inicio" if spanish else "Home"),
        (f"/{language}/index.html", "Guías" if spanish else "Guides"),
        (f"/{language}/examples.html", "Ejemplos" if spanish else "Examples"),
        ("/fox_framework/index.html", "API"),
    )
    return {
        "title": title + " · Fox",
        "language": language,
        "description": ("Documentación y referencia pública de Fox Framework."
                        if spanish else "Fox Framework documentation and public API reference."),
        "css_url": relative_url(route, "/site.css"),
        "logo_url": relative_url(route, "/fox-mark.svg"),
        "favicon_url": relative_url(route, "/favicon.svg"),
        "favicon_png_url": relative_url(route, "/favicon-32.png"),
        "home_url": relative_url(route, f"/{language}/home.html"),
        "alternate_url": relative_url(route, alternate),
        "alternate_language": other,
        "alternate_label": "English" if spanish else "Español",
        "skip_label": "Saltar al contenido" if spanish else "Skip to content",
        "nav_label": "Navegación principal" if spanish else "Main navigation",
        "status": ("Beta 2.0.0-beta.1: fuera de crates.io y sin garantía de producción." if spanish
                   else "Beta 2.0.0-beta.1: not on crates.io, no production guarantee."),
        "generator": ("Guías y API compiladas con Fox. Sin JavaScript obligatorio." if spanish
                      else "Guides and API compiled with Fox. No JavaScript required."),
        "source_url": f"{REPOSITORY}/tree/{commit}/",
        "llms_url": relative_url(route, "/llms.txt"),
        "llms_full_url": relative_url(route, "/llms-full.txt"),
        "main_class": "site-content guide",
        "hero_title": "",
        "eyebrow": "",
        "lead": "",
        "actions_label": "Acciones principales" if spanish else "Primary actions",
        "actions": [],
        "features": [],
        "links": [{"label": label, "url": relative_url(route, destination)}
                  for destination, label in nav],
    }


def prepare(root=ROOT, metadata=None, commit=None, project=None):
    root = root.resolve()
    pages = docs.guides(root)
    for source in [*pages, root / "docs/site.css", *(
        root / "website/templates" / name for name in TEMPLATES
    ), *(root / "website/assets" / name for name, _ in BRAND_ASSETS), root / "website/llms.json"]:
        confined(root, source.relative_to(root).as_posix())
    docs.check(root)
    if commit is None:
        commit = subprocess.run(
            ["git", "rev-parse", "--verify", "HEAD"], cwd=root, check=True,
            capture_output=True, text=True,
        ).stdout.strip()
    if not re.fullmatch(r"[a-fA-F0-9]{40,64}", commit):
        fail("Website source links require a full built Git commit SHA")
    if metadata is None:
        subprocess.run(
            ["cargo", "+" + NIGHTLY, "rustdoc", "--lib", "--locked", "--all-features",
             "--target-dir", "target/api-metadata", "--",
             "-Z", "unstable-options", "--output-format", "json"],
            cwd=root, check=True,
        )
        metadata = root / "target/api-metadata/doc/fox_framework.json"
    if isinstance(metadata, Path):
        if not metadata.is_absolute():
            metadata = root / metadata
        if not metadata.is_relative_to(root):
            fail("API metadata must remain beneath repository root")
        metadata = json.loads(
            confined(root, metadata.relative_to(root).as_posix()).read_text(encoding="utf-8")
        )
    api = PublicApi(metadata, root)
    files = {}
    manifest = {
        "format_version": 1, "data_type": "Page",
        "records": {
            "Page": {**{field: {"type": "string"} for field in PAGE_FIELDS},
                     "links": {"type": "Link[]"}, "actions": {"type": "Action[]"},
                     "features": {"type": "Feature[]"}},
            "Link": {"label": {"type": "string"}, "url": {"type": "string"}},
            "Action": {"label": {"type": "string"}, "url": {"type": "string"},
                       "variant": {"type": "string"}},
            "Feature": {"title": {"type": "string"}, "body": {"type": "string"}},
        },
        "templates": {name: "templates/" + name for name in TEMPLATES},
        "pages": [],
        "assets": [{"source": "assets/site.css", "route": "/site.css"},
                   *({"source": "assets/" + name, "route": route} for name, route in BRAND_ASSETS)],
        "output": "dist",
    }
    for name in manifest["templates"]:
        files["templates/" + name] = (root / "website/templates" / name).read_bytes()
    files["assets/site.css"] = (root / "docs/site.css").read_bytes()
    for name, _ in BRAND_ASSETS:
        files["assets/" + name] = (root / "website/assets" / name).read_bytes()

    def add_page(route, title, language, markdown, template="page.fox", extra=None):
        stem = route.lstrip("/").removesuffix(".html")
        data_file = "data/" + stem + ".json"
        markdown_file = "guides/" + stem + ".md"
        files[data_file] = json_bytes({**page_data(route, title, language, commit),
                                       **(extra or {})})
        files[markdown_file] = markdown.encode()
        manifest["pages"].append({
            "route": route, "template": template, "data": data_file,
            "modules": {"content.fox": {"markdown": markdown_file}},
        })

    def add_landing(source, route, language):
        hero, rest = landing_parts(source.read_text(encoding="utf-8"))
        # Hero actions name sibling guides of the landing source, in its language.
        hero["actions"] = [
            {**action, "url": relative_url(route, f"/{language}/{action['url']}")}
            for action in hero["actions"]
        ]
        rest = rewrite_guide_links(root, source, route, landing_markdown(rest), commit)
        add_page(route, hero["hero_title"], language, rest, "landing.fox",
                 {**hero, "main_class": "site-content landing"})

    for source in pages:
        relative = source.relative_to(root / "docs")
        language = relative.parts[0]
        route = "/" + relative.with_suffix(".html").as_posix()
        text = source.read_text(encoding="utf-8")
        if source.name == "home.md":
            add_landing(source, route, language)
            continue
        text = rewrite_guide_links(root, source, route, text, commit)
        heading = re.search(r"^# (.+)$", text, re.MULTILINE)
        add_page(route, heading[1] if heading else source.stem, language, text)
    # The repository homepage URL is the site root: it shows the English landing,
    # with every link resolved from the root route, and switches to the Spanish one.
    add_landing(root / "docs/en/home.md", ROOT_ROUTE, "en")
    for page in api.pages:
        add_page(page.route, page.name, "en", api.render(page, commit))
    # Machine-readable guides for models, generated from the English guides
    # in the order the reviewed catalog gives (docs/en/llms.md). Imported here
    # because llms imports this module.
    import llms

    for route, content in llms.generate(root, commit).items():
        files["assets" + route] = content
        manifest["assets"].append({"source": "assets" + route, "route": route})
    files["fox.site.json"] = json_bytes(manifest)
    project = project or root / PROJECT
    if not project.is_absolute():
        project = root / project
    if not project.is_relative_to(root):
        fail("Generated website project must remain beneath repository root")
    # Verify ancestor symlinks before creating or replacing any source.
    confined(root, project.relative_to(root).as_posix())
    publish_sources(project, files)
    print(f"Prepared {len(pages)} bilingual guides and {len(api.pages)} Fox API pages "
          f"in {project.relative_to(root)}")
    return project / "fox.site.json"


def build(root=ROOT):
    root = root.resolve()
    manifest = prepare(root)
    subprocess.run(
        ["cargo", "run", "--locked", "--features", "site", "--bin", "fox",
         "--", "site", "build", str(manifest.relative_to(root))],
        cwd=root, check=True,
    )
    return manifest.parent / "dist"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "build"))
    parser.add_argument("--metadata", type=Path,
                        help="Previously acquired pinned-toolchain rustdoc JSON (prepare only)")
    args = parser.parse_args()
    if args.command == "build":
        if args.metadata:
            parser.error("--metadata is only valid with prepare")
        build()
    else:
        prepare(metadata=args.metadata)


if __name__ == "__main__":
    main()
