"""Check paired source guides and build them with rustdoc, without dependencies."""

import argparse
from html import escape
from html.parser import HTMLParser
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from urllib.parse import quote, unquote, urlsplit, urlunsplit

ROOT = Path(__file__).resolve().parent.parent
LINK = re.compile(r"\[[^\]\n]+\]\(([^)\s]+)\)")
SOURCE_URL = "https://github.com/lnavarrocarter/fox-framework/blob/main/"
FENCE = re.compile(r"^```([^\n]*)\n(.*?)^```", re.MULTILINE | re.DOTALL)


def shared_samples(source):
    return [
        (kind, content)
        for kind, content in FENCE.findall(source.read_text(encoding="utf-8"))
        if kind in ("sh", "rust", "no_run")
        or "Input::" in content
        or "helpers." in content
        or " @ version " in content
    ]


def guides(root):
    files = {}
    for language in ("en", "es"):
        directory = root / "docs" / language
        files[language] = {
            path.relative_to(directory)
            for path in directory.rglob("*.md")
        }
    if not files["en"] or Path("index.md") not in files["en"]:
        raise ValueError("English guide index is missing")
    if files["en"] != files["es"]:
        raise ValueError(
            "Translation counterparts differ: "
            f"missing ES={sorted(map(str, files['en'] - files['es']))}, "
            f"missing EN={sorted(map(str, files['es'] - files['en']))}"
        )
    return [
        root / "docs" / language / path
        for language in ("en", "es")
        for path in sorted(files[language])
    ]


def local_target(source, url):
    parts = urlsplit(url)
    if parts.scheme or parts.netloc or not parts.path:
        return None
    return (source.parent / unquote(parts.path)).resolve()


def check(root=ROOT):
    root = root.resolve()
    pages = guides(root)
    for source in pages:
        if source.relative_to(root / "docs").parts[0] == "en":
            counterpart = root / "docs" / "es" / source.relative_to(root / "docs" / "en")
            if shared_samples(source) != shared_samples(counterpart):
                raise ValueError(f"{source.relative_to(root)}: shared samples differ from ES")
    sources = [*root.joinpath("docs").rglob("*.md")]
    sources += [
        path for path in (root / "README.md", root / "CONTRIBUTING.md")
        if path.exists()
    ]
    for source in sources:
        for match in LINK.finditer(source.read_text(encoding="utf-8")):
            target = local_target(source, match.group(1))
            if target is not None and (
                not target.is_relative_to(root) or not target.is_file()
            ):
                raise ValueError(
                    f"{source.relative_to(root)}: invalid local link {match.group(1)}"
                )
    return pages


def render_links(root, source, output, text, source_url=SOURCE_URL):
    def replace(match):
        url = match.group(1)
        target = local_target(source, url)
        if target is None:
            return match.group(0)
        parts = urlsplit(url)
        relative = target.relative_to(root)
        if (
            len(relative.parts) >= 3
            and relative.parts[:2] in (("docs", "en"), ("docs", "es"))
            and target.suffix == ".md"
        ):
            destination = root / "target" / "doc" / Path(*relative.parts[1:])
            destination = destination.with_suffix(".html")
            path = Path(os.path.relpath(destination, output.parent)).as_posix()
            replacement = urlunsplit(("", "", path, parts.query, parts.fragment))
        else:
            replacement = source_url + quote(relative.as_posix(), safe="/")
            if parts.fragment:
                replacement += "#" + parts.fragment
        start = match.start(1) - match.start()
        end = match.end(1) - match.start()
        return match.group(0)[:start] + replacement + match.group(0)[end:]

    return LINK.sub(replace, text)


class ResourceLinks(HTMLParser):
    def __init__(self):
        super().__init__()
        self.links = []

    def handle_starttag(self, tag, attrs):
        for name, value in attrs:
            if name in ("href", "src") and value:
                self.links.append(value)


def page_chrome(source, root):
    relative = source.relative_to(root / "docs")
    language = relative.parts[0]
    spanish = language == "es"
    other = "en" if spanish else "es"
    page = relative.with_suffix(".html")
    prefix = "../" * (len(relative.parts) - 2)
    alternate = Path(os.path.relpath(Path(other, *page.parts[1:]), page.parent)).as_posix()
    labels = (
        ("Inicio", "Guías", "Ejemplos", "Saltar al contenido", "Navegación principal",
         "Experimental: sin release ni garantía de producción.",
         "Website estática con Python y rustdoc. Migración a Fox planificada.")
        if spanish else
        ("Home", "Guides", "Examples", "Skip to content", "Main navigation",
         "Experimental: not released or production-ready.",
         "Static website built with Python and rustdoc. Migration to Fox is planned.")
    )
    home, guides_label, examples, skip, navigation, status, generator = labels
    active = source.stem if source.stem in ("home", "examples") else "index"
    links = []
    for name, label in (("home", home), ("index", guides_label), ("examples", examples)):
        current = ""
        if name == active:
            current = f' aria-current="{"page" if name == source.stem else "location"}"'
        links.append(f'<a href="{prefix}{name}.html"{current}>{escape(label)}</a>')
    description = (
        "Fox: documentos web tipados, motor experimental Rust y contratos de contenido para IA."
        if spanish else
        "Fox: typed web documents, an experimental Rust engine and content contracts for AI."
    )
    head = (
        f'<link rel="stylesheet" href="{prefix}../site.css">\n'
        '<meta name="color-scheme" content="light">\n'
        f'<meta name="description" content="{escape(description)}">\n'
        f'<link rel="alternate" hreflang="{other}" href="{alternate}">\n'
    )
    before = (
        f'<a class="skip-link" href="#main-content">{escape(skip)}</a>\n'
        '<header class="site-header"><div class="header-inner">'
        f'<a class="brand" href="{prefix}home.html"><span class="brand-mark" aria-hidden="true">F</span>'
        'Fox<span class="brand-tag">Rust / alpha</span></a>'
        f'<nav aria-label="{escape(navigation)}">{"".join(links)}'
        f'<a href="{prefix}../fox_framework/index.html">API</a>'
        f'<a class="language-switch" href="{alternate}" lang="{other}" hreflang="{other}">'
        f'{"English" if spanish else "Español"}</a></nav></div></header>\n'
        f'<main id="main-content" class="site-content {"landing" if active == "home" else "guide"}" tabindex="-1">\n'
    )
    after = (
        '</main>\n<footer class="site-footer"><div>'
        f'<strong>Fox Framework</strong><p>{escape(status)}</p>'
        f'<p>{escape(generator)}</p></div>'
        '<a href="https://github.com/lnavarrocarter/fox-framework">GitHub</a>'
        '</footer>\n'
    )
    return head, before, after


def localize_html(document, language):
    marker = '<html lang="en">'
    if marker not in document:
        raise ValueError("rustdoc HTML language marker changed")
    return document.replace(marker, f'<html lang="{language}">', 1)


def build(root=ROOT):
    root = root.resolve()
    pages = check(root)
    subprocess.run(
        ["cargo", "doc", "--no-deps", "--lib", "--locked"],
        cwd=root,
        check=True,
    )
    site = root / "target" / "doc"
    commit = subprocess.run(
        ["git", "rev-parse", "--verify", "HEAD"], cwd=root,
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    source_url = SOURCE_URL.replace("/main/", f"/{commit}/")
    generated = []
    with tempfile.TemporaryDirectory(prefix="fox-guides-") as directory:
        for source in pages:
            relative = source.relative_to(root / "docs")
            output = (site / relative).with_suffix(".html")
            markdown = Path(directory) / relative
            markdown.parent.mkdir(parents=True, exist_ok=True)
            markdown.write_text(
                render_links(root, source, output, source.read_text(encoding="utf-8"), source_url),
                encoding="utf-8",
            )
            chrome = []
            for name, content in zip(("head", "before", "after"), page_chrome(source, root)):
                fragment = Path(directory) / f"{name}.html"
                fragment.write_text(content, encoding="utf-8")
                chrome.append(str(fragment))
            output.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run(
                [
                    "rustdoc", "--edition=2024", "-D", "warnings",
                    "--markdown-no-toc",
                    "--html-in-header", chrome[0],
                    "--html-before-content", chrome[1],
                    "--html-after-content", chrome[2],
                    "--output", str(output.parent), str(markdown),
                ],
                cwd=root,
                check=True,
            )
            output.write_text(
                localize_html(output.read_text(encoding="utf-8"), relative.parts[0]),
                encoding="utf-8",
            )
            generated.append(output)
    shutil.copyfile(root / "docs" / "index.html", site / "index.html")
    shutil.copyfile(root / "docs" / "site.css", site / "site.css")
    (site / ".nojekyll").write_text("", encoding="utf-8")
    for output in [*generated, site / "index.html", site / "fox_framework" / "index.html"]:
        parser = ResourceLinks()
        parser.feed(output.read_text(encoding="utf-8"))
        for link in parser.links:
            target = local_target(output, link)
            if target is not None and not target.is_file():
                raise ValueError(f"{output.relative_to(site)}: missing resource {link}")
    print(f"Built {len(generated)} bilingual guide pages and Rust API docs")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("check", "build"))
    args = parser.parse_args()
    if args.command == "check":
        print(f"Checked {len(check())} paired guide pages and local source links")
    else:
        build()


if __name__ == "__main__":
    main()
