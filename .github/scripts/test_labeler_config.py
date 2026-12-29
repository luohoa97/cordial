"""A renamed file silently stops a label being applied, so every glob in
.github/labeler.yml has to match something."""

import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]


class LabelerConfig(unittest.TestCase):
    def test_every_glob_matches(self):
        text = (ROOT / ".github/labeler.yml").read_text()
        globs = re.findall(r"^\s+- '(.+)'$", text, re.M)
        self.assertTrue(globs)
        self.assertEqual([g for g in globs if not any(ROOT.glob(g))], [])


if __name__ == "__main__":
    unittest.main()
