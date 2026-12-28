#!/usr/bin/env python3
"""Tests for unwrap_notes.py. Run: python3 .github/scripts/test_unwrap_notes.py"""

import re
import unittest
from pathlib import Path

from unwrap_notes import absolute, unwrap

RELEASES = Path(__file__).resolve().parents[2] / "docs" / "releases"


class Unwrap(unittest.TestCase):
    def test_joins_running_text(self):
        for wrapped, joined in [
            ("one\ntwo\n\nthree\n", "one two\n\nthree\n"),
            ("- one\n  two\n- three\n  - four\n    five", "- one two\n- three\n  - four five"),
            ("1. one\n   two\n2. three", "1. one two\n2. three"),
            ("> one\n> two\n>\n> three", "> one two\n>\n> three"),
            ("> [!NOTE]\n> one\n> two", "> [!NOTE]\n> one two"),
            ("see\n[a](b) and\n<https://c.d/>", "see [a](b) and <https://c.d/>"),
        ]:
            with self.subTest(wrapped):
                self.assertEqual(unwrap(wrapped), joined)

    def test_leaves_the_rest_alone(self):
        for text in [
            "# Title\ntext",
            "text\n```sh\na \\\n  b\n\nc\n```\ntext",
            "- item\n  ```\n  a\n  b\n  ```",
            "| a | b |\n|---|---|\n| 1 | 2 |",
            "text\n\n    a\n    b",
            "one  \ntwo\\\nthree",
            "one\n\n---\n\ntwo",
            "text\n> quote",
            "[a]: https://b.c\n[d]: https://e.f",
        ]:
            with self.subTest(text):
                self.assertEqual(unwrap(text), text)

    def test_relative_links_point_at_the_tag(self):
        top = "https://github.com/luohoa97/cordial/blob/v1/docs/"
        self.assertEqual(
            absolute("[a](../vr.md#x) [b](v0.md) [c](#d) [e](https://f/)", "v1"),
            f"[a]({top}vr.md#x) [b]({top}releases/v0.md) [c](#d) [e](https://f/)",
        )

    def test_every_release_keeps_its_words(self):
        def words(text):
            return re.sub(r"(?m)^ *> ?", "", text).split()

        notes = sorted(RELEASES.glob("v*.md"))
        self.assertTrue(notes)
        for path in notes:
            with self.subTest(path.name):
                text = path.read_text(encoding="utf-8")
                self.assertEqual(words(unwrap(text)), words(text))
                self.assertEqual(unwrap(unwrap(text)), unwrap(text))


if __name__ == "__main__":
    unittest.main()
