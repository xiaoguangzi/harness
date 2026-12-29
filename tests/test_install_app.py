"""Exercise the macOS installer with small signed bundles outside /Applications."""
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import install_app as installer


@unittest.skipUnless(sys.platform == "darwin", "requires macOS")
class InstallAppTest(unittest.TestCase):
    def setUp(self):
        home = tempfile.TemporaryDirectory(prefix="harness install ")
        self.addCleanup(home.cleanup)
        self.root = Path(home.name)
        self.apps = self.root / "Applications"
        self.apps.mkdir()
        self.dest = self.apps / installer.APP
        self.backups = self.root / "backups"

    def build(self, content):
        bundle = self.root / content / installer.APP
        contents = bundle / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        shutil.copy("/usr/bin/true", contents / "MacOS/Harness")
        (contents / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "com.example.harness",
            "CFBundleExecutable": "Harness",
            "CFBundleVersion": "0.1.0",
            "CFBundlePackageType": "APPL",
        }))
        (contents / "Resources").mkdir()
        (contents / "Resources/ui").write_text(content)
        subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", bundle], check=True)
        return bundle

    def install(self, source):
        installer.install(source, self.apps, self.backups)

    def assert_versions(self, current, previous=None):
        self.assertEqual((self.dest / "Contents/Resources/ui").read_text(), current)
        copies = list(self.backups.glob("*/Harness.app/Contents/Resources/ui"))
        self.assertEqual([p.read_text() for p in copies], [previous] if previous else [])

    def test_first_install_upgrades_and_identical_rebuild(self):
        self.install(self.build("one"))
        self.assert_versions("one")
        self.install(self.build("two"))
        self.assert_versions("two", "one")
        latest = self.build("three")
        self.install(latest)
        self.install(latest)
        self.assert_versions("three", "two")

    def test_legacy_cleanup_preserves_unrelated_files_and_links(self):
        self.install(self.build("one"))
        legacy = self.backups / "20261229-111325"
        legacy.mkdir()
        self.build("legacy").rename(legacy / installer.APP)
        (legacy / "notes").write_text("keep")
        outside = self.build("outside")
        (self.backups / "20261229-111326").symlink_to(outside.parent)
        self.install(self.build("two"))
        self.assertFalse((legacy / installer.APP).exists())
        self.assertTrue((legacy / "notes").exists())
        self.assertTrue(outside.exists())

    def test_failed_verification_restores_install_and_retains_backup(self):
        self.install(self.build("one"))
        self.install(self.build("two"))
        latest = self.build("three")
        verify = installer.verify

        def reject_replacement(path):
            if path == self.dest and (path / "Contents/Resources/ui").read_text() == "three":
                raise RuntimeError("verification failed")
            return verify(path)

        with patch.object(installer, "verify", reject_replacement):
            with self.assertRaisesRegex(RuntimeError, "verification failed"):
                self.install(latest)
        self.assert_versions("two", "one")
