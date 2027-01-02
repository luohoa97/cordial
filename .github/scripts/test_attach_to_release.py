"""attach_to_release.sh and sign_checksums.sh, against a fake `gh` and `cosign`.

The real ones run only on a tag, where a mistake is already a published release.
"""

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
TAG = "v1.2.3"
IDENTITY = f"https://example.invalid/attach-to-release.yml@refs/tags/{TAG}"

# The release is a directory: assets/ and notes.md. Every call is logged.
GH = r'''
import hashlib, os, shutil, sys
from pathlib import Path

state, args = Path(os.environ["STUB"]), sys.argv[1:]
with open(state / "calls", "a") as log:
    log.write("gh " + " ".join(args) + "\n")
release, assets = state / "release", state / "release" / "assets"
if args[:2] == ["workflow", "run"]:
    sys.exit(int(os.environ.get("DISPATCH_EXIT", "0")))
verb = args[1]
if verb == "create":
    if release.exists():
        sys.exit("release already exists")
    assets.mkdir(parents=True)
    shutil.copy(args[args.index("--notes-file") + 1], release / "notes.md")
elif not release.exists():
    sys.exit("release not found")
elif verb == "view" and "--jq" in args:
    digests = "digest" in args[-1]
    for p in sorted(assets.iterdir()):
        sha = hashlib.sha256(p.read_bytes()).hexdigest()
        print(f"{p.name} sha256:{sha}" if digests else p.name)
elif verb == "upload":
    for name in args[3:]:
        if name != "--clobber":
            shutil.copy(name, assets)
elif verb == "download":
    for name in [args[i + 1] for i, a in enumerate(args) if a == "-p"]:
        shutil.copy(assets / name, name)
'''

# A bundle records who signed which bytes, which is all verification needs.
COSIGN = r'''
import hashlib, os, sys
from pathlib import Path

args = sys.argv[1:]
with open(Path(os.environ["STUB"]) / "calls", "a") as log:
    log.write("cosign " + " ".join(args) + "\n")
bundle = Path(args[args.index("--bundle") + 1])
digest = hashlib.sha256(Path(args[-1]).read_bytes()).hexdigest()
if args[0] == "sign-blob":
    bundle.write_text(f"{os.environ['IDENTITY']} {os.environ['GH_REPO']} {digest}")
else:
    wanted = args[args.index("--certificate-identity") + 1]
    repo = args[args.index("--certificate-github-workflow-repository") + 1]
    sys.exit(0 if bundle.read_text() == f"{wanted} {repo} {digest}" else 1)
'''

STEPS = (".github/scripts/attach_to_release.sh", ".github/scripts/sign_checksums.sh")


class Fake:
    """One release page, and any number of jobs that attach to it."""

    def __init__(self, root):
        self.root = Path(root)
        self.runs = 0
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for name, body in (("gh", GH), ("cosign", COSIGN)):
            stub = bin_dir / name
            stub.write_text(f"#!{sys.executable}\n{body}")
            stub.chmod(0o755)

    def job(self, files, expected, notes=True, steps=STEPS, **env):
        """Run the two steps the way the workflow does, on a fresh runner."""
        self.runs += 1
        work = self.root / f"run{self.runs}"
        shutil.copytree(SCRIPTS, work / ".github/scripts", ignore=shutil.ignore_patterns("test_*", "__pycache__"))
        (work / "runner-temp").mkdir()
        (work / "docs/releases").mkdir(parents=True)
        if notes:
            (work / f"docs/releases/{TAG}.md").write_text("# Notes\n\nOne sentence\nwrapped in two.\n")
        for name, content in files.items():
            path = work / "dist" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        env = {
            "PATH": f"{self.root / 'bin'}:{os.environ['PATH']}",
            "STUB": str(self.root),
            "TMPDIR": str(self.root),
            "RUNNER_TEMP": str(work / "runner-temp"),
            "GITHUB_REF_NAME": TAG,
            "IDENTITY": IDENTITY,
            "GH_REPO": "us/cordial",
            "FILE_GLOBS": "*.deb *.rpm *.flatpak",
            "EXPECTED_COUNT": str(expected),
            **env,
        }
        output = ""
        for number, step in enumerate(steps):
            script = work / f"step{number}.sh"
            script.write_text(step)
            done = subprocess.run(
                ["bash", "-e", str(script)], cwd=work, env=env, text=True, capture_output=True
            )
            output += done.stdout + done.stderr
            if done.returncode:
                return done.returncode, output
        return 0, output

    def calls(self):
        log = self.root / "calls"
        return log.read_text().splitlines() if log.exists() else []

    def assets(self):
        folder = self.root / "release/assets"
        return {p.name: p.read_text() for p in folder.iterdir()} if folder.exists() else {}

    def summed(self):
        return [line.split("  ")[1] for line in self.assets()["SHA256SUMS"].splitlines()]


FLATPAKS = {"cordial-flatpak-bundle-x86_64/a.flatpak": "flatpak"}
NATIVE = {"cordial-deb-x86_64/b.deb": "deb", "cordial-rpm/c.rpm": "rpm"}


class AttachToRelease(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.fake = Fake(tmp.name)

    def test_first_caller_creates_uploads_then_signs(self):
        code, output = self.fake.job(FLATPAKS, 1)
        self.assertEqual(code, 0, output)
        notes = (self.fake.root / "release/notes.md").read_text()
        self.assertIn("One sentence wrapped in two.", notes)
        self.assertIn("## Which file do I want?", notes)
        self.assertIn(f"blob/{TAG}/docs/install.md", notes)
        self.assertIn("| `.flatpak` |", notes)
        self.assertEqual(
            sorted(self.fake.assets()), ["SHA256SUMS", "SHA256SUMS.cosign.bundle", "a.flatpak"]
        )
        self.assertEqual(self.fake.summed(), ["a.flatpak"])
        writes = [
            " ".join(c.split()[:3])
            for c in self.fake.calls()
            if c.split()[2] in ("create", "run", "upload") or c.startswith("cosign")
        ]
        self.assertEqual(
            writes,
            [
                "gh release create",
                "gh workflow run",
                "gh release upload",
                "cosign sign-blob --yes",
                "gh release upload",
            ],
        )

    def test_second_caller_adds_and_does_not_announce_again(self):
        self.fake.job(FLATPAKS, 1)
        code, output = self.fake.job(NATIVE, 2)
        self.assertEqual(code, 0, output)
        self.assertEqual(self.fake.summed(), ["a.flatpak", "b.deb", "c.rpm"])
        self.assertEqual(sum(c.startswith("gh workflow run") for c in self.fake.calls()), 1)
        self.assertTrue(any(c.startswith("cosign verify-blob") for c in self.fake.calls()))

    def test_same_bytes_can_be_attached_again(self):
        self.fake.job(NATIVE, 2)
        code, output = self.fake.job(NATIVE, 2)
        self.assertEqual(code, 0, output)
        self.assertEqual(self.fake.summed(), ["b.deb", "c.rpm"])

    def test_other_bytes_under_a_published_name_are_refused(self):
        self.fake.job(NATIVE, 2)
        before = self.fake.assets()
        code, output = self.fake.job({**NATIVE, "cordial-rpm/c.rpm": "rebuilt"}, 2)
        self.assertEqual(code, 1, output)
        self.assertIn("c.rpm is already published with other contents", output)
        self.assertEqual(self.fake.assets(), before)

    def test_wrong_count_touches_nothing(self):
        code, output = self.fake.job(NATIVE, 3)
        self.assertEqual(code, 1, output)
        self.assertIn("expected exactly 3 file(s), found 2", output)
        self.assertEqual(self.fake.calls(), [])

    def test_debug_packages_are_left_out(self):
        debug = {
            "d/cordial-debuginfo-1.rpm": "x",
            "d/cordial-debugsource-1.rpm": "x",
            "d/cordial-debug-1.rpm": "x",
        }
        code, output = self.fake.job({**NATIVE, **debug}, 2)
        self.assertEqual(code, 0, output)
        self.assertEqual(self.fake.summed(), ["b.deb", "c.rpm"])

    def test_no_notes_means_no_new_release(self):
        code, output = self.fake.job(NATIVE, 2, notes=False)
        self.assertEqual(code, 1, output)
        self.assertIn(f"no release notes at docs/releases/{TAG}.md", output)
        self.assertEqual(self.fake.assets(), {})

    def test_no_notes_is_fine_once_the_release_exists(self):
        self.fake.job(FLATPAKS, 1)
        code, output = self.fake.job(NATIVE, 2, notes=False)
        self.assertEqual(code, 0, output)

    def test_a_list_signed_by_somebody_else_is_not_extended(self):
        self.fake.job(FLATPAKS, 1)
        (self.fake.root / "release/assets/SHA256SUMS.cosign.bundle").write_text("somebody else")
        before = self.fake.assets()["SHA256SUMS"]
        code, output = self.fake.job(NATIVE, 2)
        self.assertEqual(code, 1, output)
        self.assertIn("was not signed by this workflow", output)
        self.assertEqual(self.fake.assets()["SHA256SUMS"], before)

    def test_this_workflow_run_from_another_repository_is_not_extended(self):
        # A reusable workflow's certificate has the same identity whoever calls it.
        self.fake.job(FLATPAKS, 1, GH_REPO="them/fork")
        code, output = self.fake.job(NATIVE, 2)
        self.assertEqual(code, 1, output)
        self.assertIn("was not signed by this workflow", output)

    def test_failing_to_announce_does_not_fail_the_release(self):
        code, output = self.fake.job(NATIVE, 2, DISPATCH_EXIT="1")
        self.assertEqual(code, 0, output)
        self.assertIn("could not dispatch the Discord announcement", output)

    def test_the_workflow_fetches_what_it_runs(self):
        # The job's checkout is sparse, so a script left off its list is absent.
        workflow = (SCRIPTS.parent / "workflows/attach-to-release.yml").read_text()
        for script in (*STEPS, ".github/scripts/unwrap_notes.py"):
            self.assertIn(f"\n            {script}\n", workflow)
        for script in STEPS:
            self.assertIn(f"run: {script}\n", workflow)


if __name__ == "__main__":
    unittest.main()
