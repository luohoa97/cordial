#!/usr/bin/env python3
"""Tests for the docs site builder. Run: python3 tools/test_docs_site_build.py"""

import importlib.util
import json
from pathlib import Path
import unittest

SCRIPT = Path(__file__).with_name("docs-site") / "build.py"
spec = importlib.util.spec_from_file_location("docs_site_build", SCRIPT)
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


def frontmatter(text):
    """The keys and values of a page's frontmatter.

    Each value is a double-quoted YAML scalar, which reads a JSON string the
    same way, so json stands in for the YAML parser the standard library lacks.
    """
    _, front, _ = text.split("---\n", 2)
    pairs = (line.split(": ", 1) for line in front.splitlines())
    return {key: json.loads(value) for key, value in pairs}


class Frontmatter(unittest.TestCase):
    def test_quotes_and_ampersands_reach_the_reader_as_written(self):
        page = [
            '# Roblox\'s "launch on login" & Cordial',
            '<!-- description: What "launch on login" does — and does not. -->',
            "",
            "Text.",
        ]
        self.assertEqual(frontmatter(build.components(page, True)), {
            "title": 'Roblox\'s "launch on login" & Cordial',
            "description": 'What "launch on login" does — and does not.',
        })

    def test_a_component_title_still_uses_entities(self):
        page = ["<details><summary>The \"other\" way</summary>", "", "Text.", "", "</details>"]
        self.assertIn('<Accordion title="The &quot;other&quot; way">', build.components(page, True))


if __name__ == "__main__":
    unittest.main()
