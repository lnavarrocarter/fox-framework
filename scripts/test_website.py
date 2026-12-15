import copy
import json
from pathlib import Path
import shutil
import subprocess
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from uuid import uuid4

import docs
import verify_website
import website


LANDING_FIXTURE = (
    "# Welcome &amp; hello\n\n"
    '<p class="eyebrow">Fox / Beta</p>\n\n'
    "A typed lead\nin two lines.\n\n"
    '<div class="actions">\n'
    '<a class="button primary" href="getting-started.html">Start</a>\n'
    '<a class="button" href="examples.html">Examples</a>\n'
    "</div>\n\n"
    '<div class="feature-grid">\n'
    + "".join(f'<section class="feature-card">\n<h2>{title}</h2>\n<p>{body}</p>\n</section>\n'
              for title, body in (("One", "First."), ("Two", "Second."),
                                  ("Three", "Third &lt;card&gt;.")))
    + "</div>\n\n"
)


class WebsiteTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workspace = website.ROOT / "target" / ("website-tests-" + uuid4().hex)
        cls.workspace.mkdir(parents=True)
        try:
            subprocess.run(
                ["rustdoc", "+" + website.NIGHTLY, "--edition=2024",
                 "-Z", "unstable-options", "--output-format", "json",
                 "-o", str(cls.workspace / "metadata"),
                 "scripts/fixtures/public_api.rs"],
                cwd=website.ROOT, check=True, capture_output=True, text=True,
            )
            cls.metadata = json.loads(
                (cls.workspace / "metadata/website_fixture.json").read_text(encoding="utf-8")
            )
        except BaseException:
            shutil.rmtree(cls.workspace)
            raise

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.workspace)

    def setUp(self):
        self.root = self.workspace / uuid4().hex
        self.root.mkdir()
        self.api = website.PublicApi(copy.deepcopy(self.metadata))

    def api_page(self, suffix):
        return next(page for page in self.api.pages if page.route.endswith(suffix))

    def test_pinned_metadata_exposes_only_effectively_public_graph_and_reexports(self):
        self.assertEqual(self.metadata["format_version"], website.RUSTDOC_FORMAT)
        routes = [page.route for page in self.api.pages]
        self.assertIn("/website_fixture/struct.Exported.html", routes)
        self.assertIn("/website_fixture/nested/trait.Render.html", routes)
        self.assertFalse(any("hidden" in route.lower() for route in routes))
        document = self.api.render(self.api_page("struct.Exported.html"), "a" * 40)
        self.assertIn("A publicly reexported structure.", document)
        self.assertIn("{#method.new}", document)
        self.assertIn("{#structfield.code}", document)
        self.assertNotIn("secret", document)
        self.assertNotIn("private_method", document)
        root = self.api.render(self.api_page("/website_fixture/index.html"), "a" * 40)
        self.assertIn("external reexport", root)
        self.assertIn("https://doc.rust-lang.org/nightly/std/path/struct.PathBuf.html", root)
        self.assertNotIn("NeverPublished", root)

    def test_variants_trait_members_and_fields_keep_rustdoc_anchors(self):
        document = self.api.render(self.api_page("enum.Outcome.html"), "a" * 40)
        for anchor in ("variant.Ready", "variant.Error", "variant.Error.field.code"):
            self.assertIn("{#" + anchor + "}", document)
        self.assertIn("Ready(T)", document)
        self.assertIn("Error { code: u16 }", document)
        document = self.api.render(self.api_page("trait.Render.html"), "a" * 40)
        for anchor in ("associatedtype.Output", "associatedconstant.LIMIT", "tymethod.render"):
            self.assertIn("{#" + anchor + "}", document)
        self.assertIn("fn render(self: &Self, label: &str) -> Self::Output", document)
        self.assertIn("const LIMIT: usize = 4", document)

    def test_actual_type_signatures_and_external_type_references(self):
        document = self.api.render(self.api_page("fn.compute.html"), "a" * 40)
        self.assertIn("pub fn compute<T: Clone>(input: &T) -> Option<T>", document)
        self.assertIn("core/option/enum.Option.html", document)
        document = self.api.render(self.api_page("type.Borrowed.html"), "a" * 40)
        self.assertIn("pub type Borrowed<'a, T> = &'a [T];", document)
        document = self.api.render(self.api_page("fn.callback.html"), "a" * 40)
        self.assertIn("for<'a> fn(&'a str) -> &'a str", document)
        self.assertIn("-> [u8; 2]", document)
        document = self.api.render(self.api_page("union.Bits.html"), "a" * 40)
        self.assertIn("{#structfield.number}", document)
        self.assertIn("pub number: u32", document)
        document = self.api.render(self.api_page("fn.opaque.html"), "a" * 40)
        self.assertIn("pub fn opaque(value: impl AsRef<str>) -> impl Iterator<Item = usize>", document)
        self.assertNotIn("fn opaque<", document)
        document = self.api.render(self.api_page("macro.answer.html"), "a" * 40)
        self.assertIn("macro_rules! answer", document)

    def test_reachable_unknown_metadata_fails_instead_of_omitting_items(self):
        invalid = copy.deepcopy(self.metadata)
        invalid["format_version"] += 1
        with self.assertRaisesRegex(ValueError, "Unsupported rustdoc JSON format"):
            website.PublicApi(invalid)
        invalid = copy.deepcopy(self.metadata)
        root = invalid["index"][str(invalid["root"])]
        invalid["index"]["unknown"] = {
            "id": "unknown", "name": "Unsupported", "crate_id": 0,
            "visibility": "public", "attrs": [], "inner": {"future_kind": {}},
        }
        root["inner"]["module"]["items"].append("unknown")
        with self.assertRaisesRegex(ValueError, "Unsupported public rustdoc item kind"):
            website.PublicApi(invalid)
        with self.assertRaisesRegex(ValueError, "Unsupported Rust type kind"):
            self.api.type({"future_type": {}})

    def test_private_items_in_index_and_private_module_children_do_not_leak(self):
        invalid = copy.deepcopy(self.metadata)
        root = invalid["index"][str(invalid["root"])]
        invalid["index"]["private"] = {
            "id": "private", "name": "Private", "crate_id": 0,
            "visibility": "crate", "attrs": [], "inner": {"module": {
                "items": ["unreachable"], "is_crate": False, "is_stripped": False,
            }},
        }
        invalid["index"]["unreachable"] = {
            "id": "unreachable", "name": "PublicInsidePrivate", "crate_id": 0,
            "visibility": "public", "attrs": [], "inner": {"future_kind": {}},
        }
        root["inner"]["module"]["items"].append("private")
        exposed = next(item for item in invalid["index"].values() if item["name"] == "Renamed")
        implementation = invalid["index"][str(exposed["inner"]["struct"]["impls"][0])]
        invalid["index"]["private_member"] = {
            "id": "private_member", "name": "private_future_kind", "crate_id": 0,
            "visibility": "crate", "attrs": [], "inner": {"future_kind": {}},
        }
        implementation["inner"]["impl"]["items"].append("private_member")
        api = website.PublicApi(invalid)
        self.assertFalse(any("Private" in page.route for page in api.pages))
        page = next(page for page in api.pages if page.name == "Exported")
        self.assertNotIn("private_future_kind", api.render(page, "a" * 40))

    def test_public_glob_reexports_expand_module_without_exposing_private_neighbors(self):
        metadata = copy.deepcopy(self.metadata)
        root = metadata["index"][str(metadata["root"])]
        nested = next(
            item for item in metadata["index"].values()
            if item["name"] == "nested" and "module" in item["inner"]
        )
        nested["visibility"] = "crate"
        metadata["index"]["glob"] = {
            "id": "glob", "name": None, "crate_id": 0, "visibility": "public",
            "attrs": [], "inner": {"use": {
                "source": "nested", "name": "nested", "id": nested["id"], "is_glob": True,
            }},
        }
        root["inner"]["module"]["items"].append("glob")
        api = website.PublicApi(metadata)
        self.assertTrue(any(page.route == "/website_fixture/enum.Outcome.html" for page in api.pages))
        self.assertFalse(any("/nested/" in page.route for page in api.pages))

    def test_intra_doc_links_resolve_to_reexported_pages_and_member_anchors(self):
        page = self.api_page("struct.Exported.html")
        item = self.api.item(page.identifier)
        method = next(identifier for identifier, anchor in self.api._member_list(page)
                      if anchor == "method.new")
        item["docs"] = (
            "Read [`Exported`], [constructor][new], and [`Exported::new`].\n\n"
            "[Explicit](Exported::new)\n\n"
            "Literal `[Exported]` and fenced:\n\n```md\n[Exported]\n```\n"
        )
        item["links"] = {"Exported": page.identifier, "new": method, "Exported::new": method}
        document = self.api.render(page, "a" * 40)
        self.assertIn("[`Exported`](struct.Exported.html)", document)
        self.assertIn("[constructor](struct.Exported.html#method.new)", document)
        self.assertIn("[`Exported::new`](struct.Exported.html#method.new)", document)
        self.assertIn("[Explicit](struct.Exported.html#method.new)", document)
        self.assertIn("Literal `[Exported]`", document)
        self.assertIn("```md\n[Exported]\n```", document)

    def create_repository(self):
        for language in ("en", "es"):
            directory = self.root / "docs" / language
            directory.mkdir(parents=True)
            (directory / "index.md").write_text(
                "# Guides\n\n[Home](home.md) [Other](../"
                + ("es" if language == "en" else "en")
                + "/index.md) [Source](../../README.md#example)\n",
                encoding="utf-8",
            )
            (directory / "home.md").write_text(
                LANDING_FIXTURE + "[Examples](examples.md)\n\n"
                "```text\nInput::title: string;\n<p>$title</p>\n```\n",
                encoding="utf-8",
            )
            (directory / "examples.md").write_text("# Examples\n", encoding="utf-8")
        (self.root / "README.md").write_text("Source\n", encoding="utf-8")
        (self.root / "src").mkdir()
        (self.root / "src/lib.rs").write_text("// Source fixture\n", encoding="utf-8")
        (self.root / "docs/site.css").write_text("body { margin: 0; }\n", encoding="utf-8")
        shutil.copytree(website.ROOT / "website/templates", self.root / "website/templates")
        shutil.copytree(website.ROOT / "website/assets", self.root / "website/assets")
        (self.root / "website/llms.json").write_text(json.dumps({
            "title": "Fixture", "summary": "A fixture.",
            "base_url": "https://example.invalid/site/",
            "sections": [{"title": "Start", "guides": [
                {"guide": "examples.md", "status": "available", "description": "Examples"},
            ]}],
            "excluded": {"index.md": "contents", "home.md": "landing"},
        }), encoding="utf-8")

    def test_project_contains_typed_data_explicit_modules_and_reviewed_assets(self):
        self.create_repository()
        manifest_path = website.prepare(self.root, self.metadata, "b" * 40)
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        routes = {page["route"] for page in manifest["pages"]}
        self.assertIn("/en/index.html", routes)
        self.assertIn("/es/index.html", routes)
        self.assertIn("/index.html", routes)
        self.assertIn("/website_fixture/struct.Exported.html", routes)
        self.assertEqual(manifest["assets"], [
            {"source": "assets/site.css", "route": "/site.css"},
            {"source": "assets/fox-mark.svg", "route": "/fox-mark.svg"},
            {"source": "assets/favicon.svg", "route": "/favicon.svg"},
            {"source": "assets/favicon-32.png", "route": "/favicon-32.png"},
            {"source": "assets/llms.txt", "route": "/llms.txt"},
            {"source": "assets/llms-full.txt", "route": "/llms-full.txt"},
        ])
        for asset in manifest["assets"][1:]:
            self.assertTrue((manifest_path.parent / asset["source"]).is_file())
        self.assertEqual(manifest["records"]["Page"]["links"], {"type": "Link[]"})
        for page in manifest["pages"]:
            self.assertEqual(set(page["modules"]), {"content.fox"})
            landing_route = page["route"].endswith("/home.html") or page["route"] == "/index.html"
            self.assertEqual(page["template"], "landing.fox" if landing_route else "page.fox")
        page = next(page for page in manifest["pages"] if page["route"] == "/en/index.html")
        project = manifest_path.parent
        data = json.loads((project / page["data"]).read_text(encoding="utf-8"))
        self.assertEqual(data["css_url"], "../site.css")
        self.assertEqual(data["logo_url"], "../fox-mark.svg")
        self.assertEqual(data["favicon_url"], "../favicon.svg")
        self.assertEqual(data["favicon_png_url"], "../favicon-32.png")
        self.assertEqual(data["alternate_url"], "../es/index.html")
        self.assertEqual(data["llms_url"], "../llms.txt")
        self.assertEqual(data["llms_full_url"], "../llms-full.txt")
        self.assertIn({"label": "API", "url": "../fox_framework/index.html"}, data["links"])
        self.assertNotIn("/main/", data["source_url"])
        markdown = (project / page["modules"]["content.fox"]["markdown"]).read_text(encoding="utf-8")
        self.assertIn("[Home](home.html)", markdown)
        self.assertIn("[Other](../es/index.html)", markdown)
        self.assertIn("/blob/" + "b" * 40 + "/README.md#example", markdown)
        home = (project / "guides/en/home.md").read_text(encoding="utf-8")
        self.assertIn("[Examples](examples.html)", home)
        self.assertNotIn("eyebrow", home)
        self.assertNotIn("feature-card", home)
        self.assertIn("Input::title: string;\n<p>$title</p>", home)
        landing = next(page for page in manifest["pages"] if page["route"] == "/en/home.html")
        self.assertEqual(landing["template"], "landing.fox")
        data = json.loads((project / landing["data"]).read_text(encoding="utf-8"))
        self.assertEqual(data["main_class"], "site-content landing")
        self.assertEqual(data["hero_title"], "Welcome & hello")
        self.assertEqual(data["eyebrow"], "Fox / Beta")
        self.assertEqual(data["lead"], "A typed lead in two lines.")
        self.assertEqual(data["actions"], [
            {"label": "Start", "url": "getting-started.html", "variant": "button primary"},
            {"label": "Examples", "url": "examples.html", "variant": "button"},
        ])
        self.assertEqual([card["title"] for card in data["features"]], ["One", "Two", "Three"])
        # The site root renders the same English landing, with links resolved from the root.
        root_page = next(page for page in manifest["pages"] if page["route"] == "/index.html")
        self.assertEqual(root_page["template"], "landing.fox")
        root_data = json.loads((project / root_page["data"]).read_text(encoding="utf-8"))
        for field in ("hero_title", "eyebrow", "lead", "features", "main_class", "language"):
            self.assertEqual(root_data[field], data[field])
        self.assertEqual(root_data["actions"], [
            {"label": "Start", "url": "en/getting-started.html", "variant": "button primary"},
            {"label": "Examples", "url": "en/examples.html", "variant": "button"},
        ])
        self.assertEqual(root_data["alternate_url"], "es/home.html")
        self.assertEqual(root_data["alternate_label"], "Español")
        self.assertEqual(root_data["css_url"], "site.css")
        self.assertIn({"label": "API", "url": "fox_framework/index.html"}, root_data["links"])
        root_home = (project / root_page["modules"]["content.fox"]["markdown"]).read_text(
            encoding="utf-8")
        self.assertEqual(root_home, home.replace("](examples.html)", "](en/examples.html)"))
        self.assertIn("landing.fox", manifest["templates"])
        self.assertEqual(set(manifest["records"]["Feature"]), {"title", "body"})
        self.assertFalse(list(project.rglob("*.html")))

    def test_landing_hero_parsing_rejects_untyped_markup(self):
        hero, rest = website.landing_parts(LANDING_FIXTURE + "## Next\n")
        self.assertEqual(rest, "## Next\n")
        self.assertEqual(hero["features"][2]["body"], "Third <card>.")
        for broken in (
            LANDING_FIXTURE.replace('class="button"', 'class="button" onclick="x()"'),
            LANDING_FIXTURE.replace("<h2>Two</h2>", "<h2><em>Two</em></h2>"),
            LANDING_FIXTURE.replace("A typed lead", "A [linked](x.md) lead"),
            LANDING_FIXTURE.replace('href="examples.html"', 'href="https://example.test/"'),
            "# Plain\n\nNo hero here.\n",
        ):
            with self.subTest(broken=broken[:40]), self.assertRaises(ValueError):
                website.landing_parts(broken)

    def test_landing_verification_requires_hero_buttons_and_card_grid(self):
        cards = "".join(f'<section class="feature-card"><h2>{n}</h2><p>x</p></section>'
                        for n in ("A", "B", "C"))
        good = ('<html lang="en"><body><main class="site-content landing">'
                '<section class="hero"><p class="eyebrow">Fox</p><h1 class="title">T</h1>'
                '<p class="lead">L</p><nav class="actions">'
                '<a class="button primary" href="a.html">A</a><a class="button" href="b.html">B</a>'
                f'</nav></section><div class="feature-grid">{cards}</div></main></body></html>')
        verify_website.verify_landing("/en/home.html", verify_website.Document(good))
        flattened = ('<html lang="en"><body><main class="site-content guide"><h1>T</h1>'
                     '<p>Fox</p><p><a href="a.html">A</a></p><h2>A</h2><p>x</p></main></body></html>')
        for broken in (flattened, good.replace(' primary', ''),
                       good.replace(cards, cards[: cards.rindex("<section")])):
            with self.assertRaises(ValueError):
                verify_website.verify_landing("/en/home.html", verify_website.Document(broken))

    def test_root_verification_requires_landing_resolved_links_and_spanish_switch(self):
        cards = "".join(f'<section class="feature-card"><h2>{n}</h2><p>x</p></section>'
                        for n in ("A", "B", "C"))
        good = ('<html lang="en"><body><header><a href="en/home.html">Fox</a>'
                '<a class="language-switch" href="es/home.html">Español</a></header>'
                '<main class="site-content landing"><section class="hero">'
                '<p class="eyebrow">Fox</p><h1 class="title">T</h1><p class="lead">L</p>'
                '<nav class="actions"><a class="button primary" href="en/start.html">A</a>'
                '<a class="button" href="en/vision.html#why">B</a></nav></section>'
                f'<div class="feature-grid">{cards}</div>'
                '<p><a href="https://example.test/">external</a></p></main></body></html>')
        public = {route: "text/html" for route in (
            "/index.html", "/en/home.html", "/es/home.html", "/en/start.html", "/en/vision.html")}
        documents = {"/index.html": verify_website.Document(good),
                     "/en/vision.html": verify_website.Document('<p id="why">Why</p>')}
        self.assertEqual(verify_website.verify_root(public, documents), 4)
        for broken, message in (
            (good.replace("en/start.html", "start.html"), "missing local public resource"),
            (good.replace("#why", "#missing"), "missing local anchor"),
            (good.replace("es/home.html", "es/index.html"), "missing local public resource"),
            (good.replace(' primary', ''), "landing lacks"),
            (good.replace(cards, cards[: cards.rindex("<section")]), "landing lacks"),
        ):
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                verify_website.verify_root(
                    public, {**documents, "/index.html": verify_website.Document(broken)})
        public_es = {**public, "/es/index.html": "text/html"}
        with self.assertRaisesRegex(ValueError, "Spanish landing"):
            verify_website.verify_root(public_es, {
                **documents,
                "/index.html": verify_website.Document(good.replace("es/home.html", "es/index.html")),
            })
        with self.assertRaisesRegex(ValueError, "site root page is missing"):
            verify_website.verify_root(public, {})

    def test_published_brand_svgs_are_inert(self):
        for name in ("fox-mark.svg", "favicon.svg", "fox-logo.svg"):
            verify_website.verify_static_svg(
                name, (website.ROOT / "website/assets" / name).read_text(encoding="utf-8"))
        for active in ('<svg><script>alert(1)</script></svg>', '<svg onload="x()"></svg>',
                       '<svg><image href="https://example.test/a.png"/></svg>',
                       '<svg><rect style="fill:url(#a)"/></svg>'):
            with self.assertRaises(ValueError):
                verify_website.verify_static_svg("bad.svg", active)

    def test_subpath_navigation_at_nested_api_and_guide_routes(self):
        for route in ("/en/reference/types.html", "/fox_framework/template/struct.Engine.html"):
            data = website.page_data(route, "Title", "en", "c" * 40)
            self.assertEqual(data["css_url"], "../../site.css")
            for value in (data["css_url"], data["home_url"], data["alternate_url"]):
                self.assertFalse(value.startswith("/"))
        data = website.page_data("/es/deep/types.html", "Tipos", "es", "c" * 40)
        self.assertEqual(data["alternate_url"], "../../en/deep/types.html")
        self.assertEqual(data["alternate_language"], "en")

    def test_link_policy_does_not_interpret_examples_and_pins_repository_sources(self):
        self.create_repository()
        source = self.root / "docs/en/index.md"
        text = (
            "[Guide](../es/index.md#start)\n"
            "[Source](../../README.md?plain=1#example)\n"
            "[`Source`](../../README.md)\n"
            f"[Pinned]({website.REPOSITORY}/blob/main/src/lib.rs)\n"
            f"[Branch]({website.REPOSITORY}/blob/feat/example/src/lib.rs#L1)\n"
            f"[Remote guide]({website.REPOSITORY}/blob/feat/example/docs/es/index.md)\n"
            "`[example](missing.md)`\n"
            "```md\n[example](missing.md)\n```\n"
            "~~~md\n[example](missing.md)\n~~~~\n"
        )
        result = website.rewrite_guide_links(self.root, source, "/en/index.html", text, "d" * 40)
        self.assertIn("[Guide](../es/index.html#start)", result)
        self.assertIn("/blob/" + "d" * 40 + "/README.md?plain=1#example", result)
        self.assertIn("/blob/" + "d" * 40 + "/src/lib.rs", result)
        self.assertIn("[Branch](" + website.REPOSITORY + "/blob/" + "d" * 40 + "/src/lib.rs#L1)", result)
        self.assertIn("[Remote guide](../es/index.html)", result)
        self.assertIn("[`Source`](" + website.REPOSITORY + "/blob/" + "d" * 40 + "/README.md)", result)
        self.assertIn("`[example](missing.md)`", result)
        self.assertIn("```md\n[example](missing.md)\n```", result)
        self.assertIn("~~~md\n[example](missing.md)\n~~~~", result)
        with self.assertRaisesRegex(ValueError, "escapes repository"):
            website.rewrite_guide_links(
                self.root, source, "/en/index.html", "[outside](../../../secret)", "d" * 40)

    def test_source_inventory_preserves_dist_and_rejects_unknown_modified_or_symlink_files(self):
        project = self.root / "project"
        website.publish_sources(project, {"data/page.json": b"old"})
        dist = project / "dist"
        dist.mkdir()
        (dist / "index.html").write_text("successful old build", encoding="utf-8")
        website.publish_sources(project, {"data/new.json": b"new"})
        self.assertFalse((project / "data/page.json").exists())
        self.assertEqual((dist / "index.html").read_text(), "successful old build")
        (project / "unknown").write_text("not yours", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "unknown generated project file"):
            website.publish_sources(project, {"data/new.json": b"new", "unknown": b"replace"})
        (project / "data/new.json").write_text("modified", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "was modified"):
            website.publish_sources(project, {"data/new.json": b"replace"})
        (project / "linked").symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "Symlink"):
            website.confined(project, "linked/file")
        with self.assertRaisesRegex(ValueError, "Unsafe"):
            website.confined(project, "../outside")

    def test_interrupted_source_publication_can_be_repeated(self):
        project = self.root / "project"
        website.publish_sources(project, {"a.json": b"old a", "b.json": b"old b", "gone": b"x"})
        new = {"a.json": b"new a", "b.json": b"new b", "c.json": b"new c"}
        real = website.write_atomic
        for stop_after in range(5):
            calls = []

            def interrupted(destination, content):
                if len(calls) == stop_after:
                    raise KeyboardInterrupt
                calls.append(destination)
                real(destination, content)

            website.write_atomic = interrupted
            try:
                with self.assertRaises(KeyboardInterrupt):
                    website.publish_sources(project, new)
            finally:
                website.write_atomic = real
            website.publish_sources(project, new)
            for name, content in new.items():
                self.assertEqual((project / name).read_bytes(), content)
            self.assertFalse((project / "gone").exists())
            self.assertFalse((project / website.JOURNAL).exists())
            website.publish_sources(project, {"a.json": b"old a", "b.json": b"old b", "gone": b"x"})
        (project / website.JOURNAL).write_text(
            json.dumps({"a.json": [website.digest(b"old a")]}), encoding="utf-8")
        (project / "a.json").write_text("edited by hand", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "was modified"):
            website.publish_sources(project, new)

    def test_repository_source_symlinks_are_rejected_before_freezing_content(self):
        self.create_repository()
        source = self.root / "docs/en/index.md"
        source.unlink()
        source.symlink_to(self.root / "README.md")
        with self.assertRaisesRegex(ValueError, "Symlink"):
            website.prepare(self.root, self.metadata, "a" * 40)
        self.assertFalse((self.root / website.PROJECT).exists())

    def test_api_documentation_source_links_pin_slash_branches_and_localize_guides(self):
        self.create_repository()
        page = self.api_page("struct.Exported.html")
        item = self.api.item(page.identifier)
        item["docs"] = (
            f"[Source]({website.REPOSITORY}/blob/feat/branch/src/lib.rs#L1)\n\n"
            f"[Guide]({website.REPOSITORY}/blob/feat/branch/docs/es/index.md#start)\n"
        )
        self.api.root = self.root
        document = self.api.render(page, "e" * 40)
        self.assertIn("/blob/" + "e" * 40 + "/src/lib.rs#L1", document)
        self.assertIn("[Guide](../es/index.html#start)", document)
        self.assertNotIn("/feat/branch/", document)

    def test_publication_proof_checks_anchors_subpaths_and_source_file_exclusion(self):
        output = self.root / "dist"
        (output / "es").mkdir(parents=True)
        content = {
            "index.html": '<html lang="en"><title>Home</title><p id="hello">Hello</p>'
                          '<a href="es/index.html#hola">Español</a><link href="site.css"></html>',
            "es/index.html": '<html lang="es"><title>Inicio</title><p id="hola">Hola</p>'
                             '<a href="../index.html#hello">English</a></html>',
            "site.css": "body { color: black; }",
        }
        for name, text in content.items():
            (output / name).write_text(text, encoding="utf-8")
        (output / verify_website.OUTPUT_INVENTORY).write_bytes(website.json_bytes({
            "version": 1,
            "files": {name: website.digest(text.encode()) for name, text in content.items()},
        }))
        public = {"/" + name: "text/html" for name in content}
        documents = {
            "/" + name: verify_website.Document(text)
            for name, text in content.items() if name.endswith(".html")
        }
        inputs = {
            "/index.html": {"language": "en", "title": "Home",
                            "source_url": website.REPOSITORY + "/tree/" + "f" * 40 + "/"},
            "/es/index.html": {"language": "es", "title": "Inicio",
                               "source_url": website.REPOSITORY + "/tree/" + "f" * 40 + "/"},
        }
        verify_website.verify_files(output, public)
        self.assertEqual(verify_website.verify_links(public, documents, inputs), 3)
        documents["/index.html"].links.append("es/index.html#missing")
        with self.assertRaisesRegex(ValueError, "missing local anchor"):
            verify_website.verify_links(public, documents, inputs)
        documents["/index.html"].links[-1] = "/es/index.html"
        with self.assertRaisesRegex(ValueError, "escapes a Pages project subpath"):
            verify_website.verify_links(public, documents, inputs)
        (output / "fox.site.json").write_text("{}", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "unexpected=.*fox.site.json"):
            verify_website.verify_files(output, public)

    def test_publication_proof_rejects_an_extra_private_api_route(self):
        routes = {page.route: "text/html" for page in self.api.pages}
        routes["/website_fixture/hidden/struct.NeverPublished.html"] = "text/html"
        with self.assertRaisesRegex(ValueError, "Public API route graph differs"):
            verify_website.verify_metadata(self.metadata, routes, {})

    def test_publication_proof_rejects_an_extra_private_member_anchor(self):
        routes = {page.route: "text/html" for page in self.api.pages}
        documents = {
            page.route: SimpleNamespace(
                identifiers={anchor for _, anchor in self.api._member_list(page)}
            )
            for page in self.api.pages
        }
        documents["/website_fixture/struct.Exported.html"].identifiers.add("method.private_method")
        with self.assertRaisesRegex(ValueError, "public API member graph differs: unexpected"):
            verify_website.verify_metadata(self.metadata, routes, documents)

    def mobile_layout(self):
        style = {
            "display": "block", "visibility": "visible", "opacity": "1",
            "font_size": "16px", "overflow_x": "visible", "overflow_y": "visible",
        }
        return {
            "viewport_width": 390, "viewport_height": 844, "visual_width": 390,
            "visual_scale": 1, "content_width": 390, "content_height": 12000,
            "root": dict(style), "body": dict(style),
            "main": {**style, "left": 0, "right": 390, "content_width": 354},
            "paragraph": dict(style), "heading": {**style, "font_size": "32px"},
            "code": {**style, "font_size": "14.4px", "content_width": 1200},
            "pre": {**style, "overflow_x": "auto"},
        }

    def test_mobile_proof_accepts_readable_column_with_contained_code_scroller(self):
        verify_website.verify_mobile_layout(verify_website.LONG_API_ROUTE, self.mobile_layout())

    def test_browser_proof_rejects_missing_configured_executable_without_fallback(self):
        with patch.dict("os.environ", {"CHROME_BIN": "fox-missing-browser-" + uuid4().hex}):
            with self.assertRaisesRegex(ValueError, "Configured Chromium executable is unavailable"):
                verify_website.browser_read(self.root, {}, {}, {}, root=self.root)
        self.assertFalse((self.root / "target").exists())

    def test_mobile_proof_rejects_overflow_scaling_unreadable_or_clipped_content(self):
        for node, field, value, message in (
            (None, "content_width", 480, "overflows horizontally"),
            (None, "visual_width", 980, "viewport is scaled"),
            ("main", "left", -25, "reading column is clipped"),
            ("paragraph", "font_size", "11px", "font is unreadably small"),
            ("paragraph", "display", "none", "content is not visible"),
            ("body", "overflow_y", "hidden", "disables vertical reading"),
            ("pre", "overflow_x", "hidden", "lack a contained horizontal scroller"),
            (None, "content_height", 800, "unexpectedly clipped"),
        ):
            with self.subTest(node=node, field=field):
                layout = self.mobile_layout()
                target = layout[node] if node else layout
                target[field] = value
                with self.assertRaisesRegex(ValueError, message):
                    verify_website.verify_mobile_layout(verify_website.LONG_API_ROUTE, layout)

    def test_docs_build_delegates_to_real_fox_pipeline(self):
        with patch("website.build", return_value=self.root / "dist") as build:
            self.assertEqual(docs.build(self.root), self.root / "dist")
            build.assert_called_once_with(self.root)

    def test_failed_fox_build_does_not_remove_previous_successful_output(self):
        project = self.root / "project"
        project.mkdir()
        (project / "dist").mkdir()
        (project / "dist/index.html").write_text("successful", encoding="utf-8")
        with patch("website.prepare", return_value=project / "fox.site.json"), patch(
            "website.subprocess.run", side_effect=subprocess.CalledProcessError(1, ["cargo"])
        ):
            with self.assertRaises(subprocess.CalledProcessError):
                website.build(self.root)
        self.assertEqual((project / "dist/index.html").read_text(), "successful")


class RepositoryMetadataTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        subprocess.run(
            ["cargo", "+" + website.NIGHTLY, "rustdoc", "--lib", "--locked",
             "--all-features", "--target-dir", "target/api-metadata", "--",
             "-Z", "unstable-options", "--output-format", "json"],
            cwd=website.ROOT, check=True, capture_output=True, text=True,
        )
        cls.metadata = json.loads(
            (website.ROOT / "target/api-metadata/doc/fox_framework.json").read_text(encoding="utf-8")
        )

    def setUp(self):
        self.api = website.PublicApi(self.metadata)

    def test_full_framework_public_metadata_formats_every_reachable_page(self):
        for page in self.api.pages:
            with self.subTest(route=page.route):
                document = self.api.render(page, "a" * 40)
                self.assertIn("```rust\n", document)

    def test_json_api_handler_generics_and_engine_fields_are_not_lost(self):
        pages = {page.route: page for page in self.api.pages}
        api = self.api.render(pages["/fox_framework/api/struct.JsonApi.html"], "a" * 40)
        self.assertIn("{#method.route}", api)
        self.assertIn("fn route<F, Fut>", api)
        self.assertIn("F: Fn(Request, Value) -> Fut + Send + Sync + 'static", api)
        self.assertIn("Fut: Future<Output = Result<Value, HttpError>>", api)
        self.assertNotIn("{#structfield.operations}", api)
        self.assertNotIn("{#structfield.routes}", api)
        operation = self.api.render(pages["/fox_framework/api/struct.Operation.html"], "a" * 40)
        self.assertIn("{#structfield.request}", operation)
        self.assertRegex(operation, r"pub request: Option<(?:std::sync::)?Arc<(?:crate::template::)?Engine>>")
        self.assertIn("{#structfield.response}", operation)
        self.assertRegex(operation, r"pub response: (?:std::sync::)?Arc<(?:crate::template::)?Engine>")
        self.assertIn("../template/struct.Engine.html", operation)
        error = self.api.render(pages["/fox_framework/api/struct.ApiError.html"], "a" * 40)
        self.assertIn("core::fmt::Formatter", error)
        self.assertNotIn("$crate::fmt", error)
        for private in (
            "/fox_framework/api/struct.Documented.html",
            "/fox_framework/api/fn.rejection.html",
            "/fox_framework/api/fn.json_media.html",
            "/fox_framework/router/index.html",
        ):
            self.assertNotIn(private, pages)


if __name__ == "__main__":
    unittest.main()
