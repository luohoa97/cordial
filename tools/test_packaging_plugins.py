"""Every packaging recipe installs every file a first-party plugin ships.

Each recipe's install loop is cut out and run against a temporary root, so a file
added under plugins/ that any of them leaves behind fails here, not on a user.
The recipes keep their own loop rather than sharing a script because some build
a tagged release, which would not have a script added after it.
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

RECIPES = [
    "flake.nix",
    "packaging/appimage/build-appimage.sh",
    "packaging/aur/cordial-git/PKGBUILD",
    "packaging/aur/cordial/PKGBUILD",
    "packaging/deb/build-deb.sh",
    "packaging/io.github.luohoa97.Cordial.yml",
    "packaging/nix/package.nix",
    "packaging/rpm/cordial.spec",
]

LOOP = re.compile(r"^([ \t]*)for \w+ in plugins/\*.*?^\1done$", re.M | re.S)


def shipped():
    return {
        str(path.relative_to(ROOT / "plugins"))
        for manifest in ROOT.glob("plugins/*/plugin.json")
        for path in manifest.parent.rglob("*")
        if path.is_file()
    }


class PackagingPlugins(unittest.TestCase):
    def test_every_recipe_installs_every_plugin_file(self):
        for recipe in RECIPES:
            with self.subTest(recipe), tempfile.TemporaryDirectory() as out:
                loop = LOOP.search((ROOT / recipe).read_text())
                self.assertIsNotNone(loop, "no plugin install loop")
                script = loop[0].replace("%{buildroot}%{_datadir}", out + "/share").replace("/app/share", out + "/share")
                env = dict(os.environ, out=out, appdir=out, root=out, pkgdir=out)
                subprocess.run(["bash", "-euc", script], cwd=ROOT, env=env, check=True)
                installed = {
                    str(path).split("/cordial/plugins/", 1)[1]
                    for path in Path(out).rglob("*")
                    if path.is_file()
                }
                self.assertEqual(installed, shipped())


if __name__ == "__main__":
    unittest.main()
