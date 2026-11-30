"""Check paired source guides and build them with rustdoc, without dependencies."""

import argparse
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


def render_links(root, source, output, text):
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
            replacement = SOURCE_URL + quote(relative.as_posix(), safe="/")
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


def build(root=ROOT):
    root = root.resolve()
    pages = check(root)
    subprocess.run(
        ["cargo", "doc", "--no-deps", "--lib", "--locked"],
        cwd=root,
        check=True,
    )
    site = root / "target" / "doc"
    generated = []
    with tempfile.TemporaryDirectory(prefix="fox-guides-") as directory:
        for source in pages:
            relative = source.relative_to(root / "docs")
            output = (site / relative).with_suffix(".html")
            markdown = Path(directory) / relative
            markdown.parent.mkdir(parents=True, exist_ok=True)
            markdown.write_text(
                render_links(root, source, output, source.read_text(encoding="utf-8")),
                encoding="utf-8",
            )
            output.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run(
                [
                    "rustdoc", "--edition=2024", "-D", "warnings",
                    "--output", str(output.parent), str(markdown),
                ],
                cwd=root,
                check=True,
            )
            generated.append(output)
    shutil.copyfile(root / "docs" / "index.html", site / "index.html")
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
