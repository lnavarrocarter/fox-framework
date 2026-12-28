import json
import shutil
import unittest
from unittest.mock import patch
from uuid import uuid4

import llms
import verify_website
import website

BASE = "https://example.invalid/site/"
COMMIT = "c" * 40
GUIDE = (
    "# Guide one\n\n"
    "[Guide](index.md) | [Español](../es/one.md)\n\n"
    "Read [two](two.md#setup), the [source](../../README.md) and [top](#top).\n\n"
    "```sh\n# [not a link](two.md)\n```\n"
)


class LlmsTests(unittest.TestCase):
    def setUp(self):
        self.root = website.ROOT / "target" / ("llms-tests-" + uuid4().hex)
        for language in ("en", "es"):
            directory = self.root / "docs" / language
            directory.mkdir(parents=True)
            (directory / "index.md").write_text("# Guides\n", encoding="utf-8")
            (directory / "one.md").write_text(GUIDE, encoding="utf-8")
            (directory / "two.md").write_text("# Guide two\n\n## Setup\n", encoding="utf-8")
            (directory / "internal.md").write_text("# Press kit\n", encoding="utf-8")
        (self.root / "README.md").write_text("Readme\n", encoding="utf-8")
        (self.root / "website").mkdir()
        self.catalog = {
            "title": "Fixture",
            "summary": "A fixture framework.",
            "notes": ["Statuses are explicit."],
            "base_url": BASE,
            "resources": [{"title": "llms-full.txt", "route": "/llms-full.txt",
                           "description": "Everything"}],
            "sections": [
                {"title": "Start", "guides": [
                    {"guide": "two.md", "status": "available", "description": "Second first"},
                ]},
                {"title": "Optional", "guides": [
                    {"guide": "one.md", "status": "planned", "description": "Not built yet"},
                ]},
            ],
            "excluded": {"index.md": "contents", "internal.md": "internal"},
        }
        self.write_catalog()

    def tearDown(self):
        shutil.rmtree(self.root)

    def write_catalog(self):
        (self.root / llms.CATALOG).write_text(json.dumps(self.catalog), encoding="utf-8")

    def generate(self):
        return {route: content.decode() for route, content in
                llms.generate(self.root, COMMIT).items()}

    def test_index_follows_the_convention_catalog_order_and_statuses(self):
        index = self.generate()[llms.INDEX_ROUTE]
        self.assertTrue(index.startswith("# Fixture\n\n> A fixture framework.\n\n"
                                         "Statuses are explicit.\n\n## Resources\n"))
        self.assertIn(f"- [llms-full.txt]({BASE}llms-full.txt): Everything\n", index)
        self.assertIn(f"- [Guide two]({BASE}en/two.html): Second first (available)\n", index)
        self.assertIn(f"- [Guide one]({BASE}en/one.html): Not built yet (planned)\n", index)
        self.assertLess(index.index("## Start"), index.index("## Optional"))
        self.assertNotIn("Press kit", index)
        self.assertNotIn("internal", index)

    def test_full_text_is_ordered_absolute_labelled_and_deterministic(self):
        first = self.generate()
        self.assertEqual(first, self.generate())
        full = first[llms.FULL_ROUTE]
        self.assertLess(full.index("# Guide two"), full.index("# Guide one"))
        self.assertIn(f"Source: {BASE}en/one.html\nSection: Optional\nStatus: planned\n\n"
                      "# Guide one\n\nRead", full)
        self.assertNotIn("Español", full)
        self.assertIn(f"[two]({BASE}en/two.html#setup)", full)
        self.assertIn(f"[top]({BASE}en/one.html#top)", full)
        self.assertIn(f"/blob/{COMMIT}/README.md", full)
        self.assertIn("# [not a link](two.md)", full)
        self.assertNotIn("Press kit", full)
        self.assertIn(COMMIT, full)

    def test_every_english_guide_is_listed_or_excluded_exactly_once(self):
        (self.root / "docs/en/new.md").write_text("# New\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, r"neither listed nor excluded=\['new.md'\]"):
            self.generate()
        (self.root / "docs/en/new.md").unlink()
        self.catalog["excluded"]["two.md"] = "duplicate"
        self.write_catalog()
        with self.assertRaisesRegex(ValueError, r"listed and excluded=\['two.md'\]"):
            self.generate()
        del self.catalog["excluded"]["two.md"]
        self.catalog["excluded"]["gone.md"] = "deleted"
        self.write_catalog()
        with self.assertRaisesRegex(ValueError, r"unknown=\['gone.md'\]"):
            self.generate()

    def test_catalog_rejects_unknown_statuses_and_multiline_text(self):
        self.catalog["sections"][0]["guides"][0]["status"] = "done"
        self.write_catalog()
        with self.assertRaisesRegex(ValueError, "status must be one of"):
            self.generate()
        self.catalog["sections"][0]["guides"][0]["status"] = "available"
        self.catalog["sections"][0]["guides"][0]["description"] = "two\nlines"
        self.write_catalog()
        with self.assertRaisesRegex(ValueError, "one non-empty line"):
            self.generate()

    def test_link_only_guides_are_indexed_but_left_out_of_the_full_text(self):
        self.catalog["sections"][1]["guides"][0]["full"] = False
        self.write_catalog()
        # Only a design guide may be link-only: the flag means "not
        # implemented in this fox version".
        with self.assertRaisesRegex(ValueError, "only a design guide"):
            self.generate()
        self.catalog["sections"][1]["guides"][0]["status"] = "design"
        self.write_catalog()
        files = self.generate()
        self.assertIn(f"- [Guide one]({BASE}en/one.html): Not built yet "
                      "(design; not in llms-full.txt)\n", files[llms.INDEX_ROUTE])
        self.assertNotIn("# Guide one", files[llms.FULL_ROUTE])
        self.assertIn("# Guide two", files[llms.FULL_ROUTE])
        self.catalog["sections"][1]["guides"][0]["full"] = "no"
        self.write_catalog()
        with self.assertRaisesRegex(ValueError, "full must be true or false"):
            self.generate()

    def test_full_text_over_budget_fails_the_build(self):
        with patch.object(llms, "FULL_BUDGET", 100):
            with self.assertRaisesRegex(ValueError, "over its 100-byte budget"):
                self.generate()

    def test_repository_catalog_classifies_every_guide_within_budget(self):
        catalog = llms.load_catalog(website.ROOT)
        listed = {entry["guide"] for _, entry in llms.entries(catalog)}
        for internal in ("press-kit.md", "release-readiness.md"):
            self.assertIn(internal, catalog["excluded"])
            self.assertNotIn(internal, listed)
        statuses = {entry["guide"]: entry["status"] for _, entry in llms.entries(catalog)}
        self.assertEqual(statuses["plugins.md"], "design")
        self.assertEqual(statuses["plugin-api.md"], "experimental")
        self.assertEqual(statuses["inspect.md"], "experimental")
        self.assertEqual(statuses["diagnostics.md"], "experimental")
        self.assertEqual(statuses["mcp.md"], "experimental")
        self.assertEqual(statuses["islands.md"], "design")
        link_only = {entry["guide"] for _, entry in llms.entries(catalog) if not llms.in_full(entry)}
        self.assertEqual(link_only, {"islands.md"})
        files = llms.generate(website.ROOT, COMMIT)
        self.assertLessEqual(len(files[llms.FULL_ROUTE]), llms.FULL_BUDGET)
        self.assertNotIn(b"# Press kit", files[llms.FULL_ROUTE])


class VerifyLlmsTests(unittest.TestCase):
    def setUp(self):
        self.output = website.ROOT / "target" / ("llms-verify-" + uuid4().hex)
        (self.output / "en").mkdir(parents=True)
        footer = '<a href="../llms.txt">llms</a><a href="../llms-full.txt">full</a>'
        self.html = {"/en/one.html": '<html lang="en"><h2 id="setup">S</h2>' + footer}
        self.texts = {
            "/llms.txt": f"# Fox\n\n> Summary.\n\n## Docs\n\n- [One]({BASE}en/one.html): one\n"
                         f"- [Full]({BASE}llms-full.txt): all\n",
            "/llms-full.txt": f"# Fox\n\nSee [one]({BASE}en/one.html#setup) and "
                              "[GitHub](https://github.com/x).\n",
        }

    def tearDown(self):
        shutil.rmtree(self.output)

    def verify(self, budget=llms.FULL_BUDGET):
        for route, text in {**self.html, **self.texts}.items():
            (self.output / route.lstrip("/")).write_text(text, encoding="utf-8")
        public = {route: "asset" for route in [*self.html, *self.texts]}
        documents = {route: verify_website.Document(text) for route, text in self.html.items()}
        return verify_website.verify_llms(self.output, public, documents, BASE, budget)

    def test_accepts_resolving_links_and_reports_sizes(self):
        links, full, index = self.verify()
        self.assertEqual(links, 3)
        self.assertEqual(full, len(self.texts["/llms-full.txt"].encode()))
        self.assertEqual(index, len(self.texts["/llms.txt"].encode()))

    def test_rejects_unpublished_pages_and_missing_anchors(self):
        self.texts["/llms.txt"] += f"- [Gone]({BASE}en/gone.html): gone\n"
        with self.assertRaisesRegex(ValueError, "unpublished page"):
            self.verify()
        self.texts["/llms.txt"] = self.texts["/llms.txt"].replace("en/gone.html", "en/one.html")
        self.texts["/llms-full.txt"] += f"[x]({BASE}en/one.html#missing)\n"
        with self.assertRaisesRegex(ValueError, "missing anchor"):
            self.verify()

    def test_index_links_stay_on_the_site_and_reach_the_full_text(self):
        self.texts["/llms.txt"] += "- [Elsewhere](https://example.com/): x\n"
        with self.assertRaisesRegex(ValueError, "outside the website"):
            self.verify()
        self.texts["/llms.txt"] = self.texts["/llms.txt"].replace(
            "- [Elsewhere](https://example.com/): x\n", "").replace(
            f"- [Full]({BASE}llms-full.txt): all\n", "")
        with self.assertRaisesRegex(ValueError, "does not link to /llms-full.txt"):
            self.verify()

    def test_requires_structure_page_links_and_budget(self):
        with self.assertRaisesRegex(ValueError, "over its 10-byte budget"):
            self.verify(budget=10)
        self.html["/en/one.html"] = '<html lang="en"><h2 id="setup">S</h2>'
        with self.assertRaisesRegex(ValueError, "page does not link to /llms.txt"):
            self.verify()
        self.texts["/llms.txt"] = "Fox\n"
        with self.assertRaisesRegex(ValueError, "missing H1, blockquote"):
            self.verify()

    def test_publishes_only_the_two_llms_text_files(self):
        (self.output / "llms.txt").write_text("x", encoding="utf-8")
        verify_website.verify_files(self.output, {"/llms.txt": "asset"})
        (self.output / "notes.txt").write_text("x", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "source/non-static file: notes.txt"):
            verify_website.verify_files(self.output, {"/llms.txt": "asset", "/notes.txt": "asset"})


if __name__ == "__main__":
    unittest.main()
