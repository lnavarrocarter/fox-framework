from pathlib import Path
import tempfile
import unittest

import docs


class DocumentationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="fox-docs-test-")
        self.root = Path(self.directory.name)
        for language in ("en", "es"):
            path = self.root / "docs" / language / "index.md"
            path.parent.mkdir(parents=True)
            path.write_text("# Guide\n", encoding="utf-8")

    def tearDown(self):
        self.directory.cleanup()

    def test_missing_translation_and_broken_link_are_rejected(self):
        self.assertEqual(len(docs.check(self.root)), 2)
        spanish = self.root / "docs" / "es" / "index.md"
        spanish.unlink()
        with self.assertRaisesRegex(ValueError, "Translation counterparts"):
            docs.check(self.root)
        spanish.write_text("[Broken](missing.md)", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid local link"):
            docs.check(self.root)

    def test_outside_repository_link_is_rejected(self):
        source = self.root / "docs" / "en" / "index.md"
        source.write_text("[Outside](../../../outside.md)", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid local link"):
            docs.check(self.root)

    def test_translated_commands_must_stay_identical(self):
        source = self.root / "docs" / "en" / "index.md"
        source.write_text("```sh\ncargo run\n```\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "shared samples differ"):
            docs.check(self.root)

    def test_helper_calls_and_signatures_must_stay_identical(self):
        source = self.root / "docs" / "en" / "index.md"
        for sample in ("helpers.text.echo(inputs.title)", "text.echo @ version 1: (string) -> string"):
            with self.subTest(sample=sample):
                source.write_text(f"```text\n{sample}\n```\n", encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "shared samples differ"):
                    docs.check(self.root)

    def test_build_links_preserve_language_navigation_and_source_references(self):
        source = self.root / "docs" / "en" / "index.md"
        output = self.root / "target" / "doc" / "en" / "index.html"
        rendered = docs.render_links(
            self.root, source, output,
            "[../es/index.md](../es/index.md) [Source](../../README.md) [Web](https://example.org)",
        )
        self.assertIn("[../es/index.md](../es/index.html)", rendered)
        self.assertIn(docs.SOURCE_URL + "README.md", rendered)
        self.assertIn("[Web](https://example.org)", rendered)

    def test_source_links_can_pin_the_built_commit(self):
        source = self.root / "docs" / "en" / "index.md"
        output = self.root / "target" / "doc" / "en" / "index.html"
        commit_url = "https://github.com/lnavarrocarter/fox-framework/blob/test-commit/"
        rendered = docs.render_links(
            self.root, source, output, "[Source](../../README.md#run)", commit_url,
        )
        self.assertIn(commit_url + "README.md#run", rendered)
        self.assertNotIn("/main/", rendered)

    def test_page_navigation_preserves_language_and_nested_counterparts(self):
        for language, other in (("en", "es"), ("es", "en")):
            for path, prefix in (("engine.md", ""), ("reference/types.md", "../")):
                with self.subTest(language=language, path=path):
                    source = self.root / "docs" / language / path
                    head, before, after = docs.page_chrome(source, self.root)
                    parser = docs.ResourceLinks()
                    parser.feed(head + before + after)
                    self.assertIn(prefix + "home.html", parser.links)
                    self.assertIn(prefix + "index.html", parser.links)
                    self.assertIn(prefix + "examples.html", parser.links)
                    self.assertIn(prefix + "../site.css", parser.links)
                    self.assertIn(prefix + "../fox-mark.svg", parser.links)
                    self.assertIn(prefix + "../fox_framework/index.html", parser.links)
                    self.assertIn(prefix + f"../{other}/" + path.replace(".md", ".html"), parser.links)
                    self.assertIn('href="#main-content"', before)
                    self.assertIn('id="main-content"', before)
                    self.assertIn(f'hreflang="{other}"', before)

    def test_spanish_document_language_is_not_left_as_rustdoc_english(self):
        document = '<html lang="en"><p lang="en">English example</p></html>'
        localized = docs.localize_html(document, "es")
        self.assertTrue(localized.startswith('<html lang="es">'))
        self.assertIn('<p lang="en">English example</p>', localized)
        self.assertEqual(docs.localize_html(document, "en"), document)
        with self.assertRaisesRegex(ValueError, "language marker changed"):
            docs.localize_html("<html><p>Changed generator</p></html>", "es")


if __name__ == "__main__":
    unittest.main()
