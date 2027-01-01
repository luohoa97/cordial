"""flatpak_bundle.sh and flatpak_pages.sh, against stub flatpak, ostree, gpg and git."""

import base64
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
APP_ID = "io.github.luohoa97.Cordial"
STUB = """#!/bin/bash
name=${0##*/}
echo "$name $*" >> "$STUB_LOG"
case "$name $*" in
  gpg*--export*) echo "public key" ;;
  "git log"*) echo 2026-01-02T03:04:05+00:00 ;;
  "flatpak build-bundle"*) : > "$3" ;;
esac
"""
BASE = [
    ".nojekyll",
    "cordial.flatpakref",
    "cordial.flatpakrepo",
    "cordial.repo",
    "cordial.svg",
    "favicon.svg",
    "repo/summary",
]
SITE = ["css/a.css", "index.html"]
REPOS = ["apt/Release", "arch/cordial.db", "rpm/repodata/repomd.xml"]


class Scripts(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for name in ("flatpak", "ostree", "gpg", "git"):
            self.write(f"bin/{name}", STUB).chmod(0o755)
        for path in (
            "merged/summary",
            "site/index.html",
            "site/css/a.css",
            "apt-repo/Release",
            "rpm-repo/repodata/repomd.xml",
            "pacman-repo/cordial.db",
            f"packaging/icons/hicolor/scalable/apps/{APP_ID}.svg",
            "packaging/banner.svg",
            "packaging/cordial.repo",
        ):
            self.write(path, path)
        self.write("packaging/cordial.flatpakrepo", "[Flatpak Repo]\n")
        self.write("packaging/cordial.flatpakref", "[Flatpak Ref]\n")

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
        return file

    def run_script(self, name, signed=True, **env):
        env = {
            "PATH": f"{self.root / 'bin'}:{os.environ['PATH']}",
            "STUB_LOG": str(self.root / "calls"),
            "APP_ID": APP_ID,
            "ARCH": "x86_64",
            "PAGES_REPO_URL": "https://example.invalid/repo/",
            "SIGNING": "true" if signed else "false",
            "GPG_HOME": "/gpghome" if signed else "",
            "GPG_KEY_ID": "KEYID" if signed else "",
            "RUNNER_TEMP": str(self.root),
            "GITHUB_ENV": str(self.root / "github_env"),
            **env,
        }
        done = subprocess.run([str(HERE / name)], cwd=self.root, env=env, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        calls = self.root / "calls"
        return done.stdout, calls.read_text().splitlines() if calls.exists() else []

    def tree(self):
        pages = self.root / "pages"
        return sorted(str(f.relative_to(pages)) for f in pages.rglob("*") if f.is_file())

    def definitions(self):
        return [(self.root / f"pages/cordial.{kind}").read_text() for kind in ("flatpakrepo", "flatpakref")]

    def test_signed_pages(self):
        _, calls = self.run_script("flatpak_pages.sh")
        self.assertEqual(self.tree(), sorted(BASE + SITE + REPOS + ["cordial.gpg"]))
        key = base64.b64encode(b"public key\n").decode()
        self.assertEqual(
            self.definitions(), [f"[Flatpak Repo]\nGPGKey={key}\n", f"[Flatpak Ref]\nGPGKey={key}\n"]
        )
        self.assertEqual(calls, ["gpg --homedir /gpghome --export KEYID"])

    def test_unsigned_pages_have_no_gpgkey_line_at_all(self):
        _, calls = self.run_script("flatpak_pages.sh", signed=False)
        self.assertEqual(self.tree(), sorted(BASE + SITE + REPOS))
        self.assertEqual(self.definitions(), ["[Flatpak Repo]\n", "[Flatpak Ref]\n"])
        self.assertEqual(calls, [])

    def test_missing_and_empty_folders_are_left_out(self):
        for path in ("apt-repo/Release", "rpm-repo/repodata/repomd.xml", "site/index.html", "site/css/a.css"):
            (self.root / path).unlink()
        (self.root / "apt-repo").rmdir()
        (self.root / "rpm-repo/repodata").rmdir()
        (self.root / "pacman-repo/cordial.db").unlink()
        (self.root / "pacman-repo").rmdir()
        (self.root / "site/css").rmdir()
        out, _ = self.run_script("flatpak_pages.sh", signed=False)
        self.assertEqual(self.tree(), BASE)
        for line in ("site/ is absent or empty", "without /apt/", "without /rpm/", "without /arch/"):
            self.assertIn(line, out)

    def test_pacman_repository_with_a_file_over_the_limit_is_left_out(self):
        os.truncate(self.write("pacman-repo/big.pkg.tar.zst", ""), 100 * 1024 * 1024)
        out, _ = self.run_script("flatpak_pages.sh", signed=False)
        self.assertEqual(self.tree(), sorted(BASE + SITE + [r for r in REPOS if not r.startswith("arch/")]))
        self.assertIn("::warning::pacman repository has files over 100 MB", out)

    def bundle(self, ref, ref_type, signed=True):
        _, calls = self.run_script(
            "flatpak_bundle.sh", signed=signed, GITHUB_REF_NAME=ref, GITHUB_REF_TYPE=ref_type
        )
        name = f"Cordial-{ref.replace('/', '-')}-x86_64.flatpak"
        self.assertEqual((self.root / "github_env").read_text(), f"BUNDLE={name}\n")
        self.assertTrue((self.root / name).is_file())
        return calls

    def test_bundle_of_a_signed_tag_is_stable_and_names_the_remote(self):
        calls = self.bundle("v1.2.3", "tag")
        self.assertEqual(
            [c.split()[:2] for c in calls],
            [["git", "log"], ["flatpak", "build-commit-from"], ["gpg", "--homedir"],
             ["flatpak", "build-bundle"], ["ostree", "--repo=repo"]],
        )
        self.assertIn(f"Cordial-v1.2.3-x86_64.flatpak {APP_ID} stable ", calls[3])
        self.assertIn("--repo-url=https://example.invalid/repo/", calls[3])
        self.assertIn(f"refs --delete app/{APP_ID}/x86_64/stable", calls[4])

    def test_other_bundles_are_master_and_name_no_remote(self):
        for ref, ref_type, signed in (("v1.2.3", "tag", False), ("main", "branch", True), ("49/merge", "branch", False)):
            (self.root / "calls").unlink(missing_ok=True)
            (self.root / "github_env").unlink(missing_ok=True)
            (call,) = self.bundle(ref, ref_type, signed)
            self.assertIn(f"{APP_ID} master ", call)
            self.assertNotIn("--repo-url", call)


if __name__ == "__main__":
    unittest.main()
