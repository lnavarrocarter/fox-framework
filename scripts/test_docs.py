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


if __name__ == "__main__":
    unittest.main()
