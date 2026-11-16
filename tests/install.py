"""Local installer checks; no network or system installation is performed."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"
if not INSTALLER.exists():
    INSTALLER = Path(__file__).with_name("install.sh")


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="penguin-install-test-")
        self.root = Path(self.temp.name).resolve()
        self.source = self.root / "source checkout"
        self.source.mkdir()
        self.script = self.source / "install.sh"
        shutil.copyfile(INSTALLER, self.script)
        self.destination = self.root / "command directory"
        self.binary = self.source / "target/release/penguin"
        self.binary.parent.mkdir(parents=True)
        self.binary.write_text("#!/bin/sh\nprintf 'penguin test\\n'\n")
        self.binary.chmod(0o755)

    def tearDown(self):
        self.temp.cleanup()

    def install(self, *extra, env=None):
        return subprocess.run(["sh", str(self.script), "--bin-dir", str(self.destination), *extra], cwd="/", env=env, capture_output=True, text=True)

    def test_install_with_spaces_and_replace_stale_link(self):
        result = self.install("--skip-build")
        self.assertEqual(result.returncode, 0, result.stderr)
        link = self.destination / "penguin"
        self.assertEqual(link.resolve(), self.binary)
        self.assertEqual(subprocess.check_output([str(link), "--version"], text=True), "penguin test\n")
        link.unlink()
        link.symlink_to(self.root / "old-missing-penguin")
        self.assertEqual(self.install("--skip-build").returncode, 0)
        self.assertEqual(link.resolve(), self.binary)

    def test_preserves_regular_file(self):
        self.destination.mkdir()
        path = self.destination / "penguin"
        path.write_text("existing program")
        result = self.install("--skip-build")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(path.read_text(), "existing program")

    def test_build_failure_preserves_old_link(self):
        self.destination.mkdir()
        path = self.destination / "penguin"
        path.symlink_to(self.root / "old-penguin")
        (self.source / "Cargo.toml").touch()
        tools = self.root / "tools"
        tools.mkdir()
        cargo = tools / "cargo"
        cargo.write_text("#!/bin/sh\nexit 42\n")
        cargo.chmod(0o755)
        env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"])
        result = self.install(env=env)
        self.assertEqual(result.returncode, 42)
        self.assertEqual(os.readlink(path), str(self.root / "old-penguin"))

    def test_missing_binary_and_invalid_options(self):
        self.binary.unlink()
        self.assertNotEqual(self.install("--skip-build").returncode, 0)
        self.assertFalse(self.destination.exists())
        for args in [("--bin-dir",), ("--bin-dir", "relative"), ("--unknown",)]:
            result = subprocess.run(["sh", str(self.script), *args], capture_output=True)
            self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
