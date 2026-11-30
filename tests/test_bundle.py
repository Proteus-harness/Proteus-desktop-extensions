"""Standalone delivery: every bundled package runs without the checkout."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[1]


class BundleTests(unittest.TestCase):
    def test_renderer_build_is_separate_and_failure_does_not_stage_any_packages(self):
        spec = importlib.util.spec_from_file_location("extensions_packager", ROOT / "package.py")
        packager = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(packager)
        calls = []

        def build(packages, command):
            names = [package.name for package in packages]
            calls.append(names)
            selected = [command[i + 1] for i, arg in enumerate(command) if arg == "-p"]
            self.assertEqual(selected, [f"extension-{name}" for name in names])
            if len(calls) == 2:
                raise subprocess.CalledProcessError(1, command)
            return {package: package for package in packages}

        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory)
            with patch.object(packager, "built_binaries", side_effect=build):
                with self.assertRaises(subprocess.CalledProcessError):
                    packager.assemble(destination)
            self.assertFalse(list(destination.iterdir()))
        self.assertEqual(len(calls), 2)
        self.assertIn("usage", calls[0])
        self.assertEqual(calls[1], ["json-render", "mermaid-render"])
        self.assertFalse(set(calls[0]) & set(calls[1]))

    def test_selected_zip_runs_without_checkout_or_other_packages(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archives = root / "archives"
            subprocess.run([sys.executable, str(ROOT / "package.py"),
                            "--package", "quota", "--output", str(archives)], check=True)
            self.assertEqual([path.name for path in archives.iterdir()], ["quota.zip"])
            package = root / "installed/quota"
            with zipfile.ZipFile(archives / "quota.zip") as archive:
                self.assertIsNone(archive.testzip())
                archive.extractall(package)
                for info in archive.infolist():
                    (package / info.filename).chmod(info.external_attr >> 16 & 0o777)
            self.assertFalse(list(package.rglob("Cargo.toml")))
            result = subprocess.run([sys.executable, str(ROOT / "tests/wire.py"),
                                     "--packages", str(package.parent)],
                                    capture_output=True, text=True, timeout=45)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("1 packages:", result.stdout)

    def test_every_standalone_package_runs_without_checkout_imports(self):
        with tempfile.TemporaryDirectory() as directory:
            subprocess.run([sys.executable, str(ROOT / "package.py"), "--bundle", directory], check=True)
            result = subprocess.run([sys.executable, str(ROOT / "tests/wire.py"), "--packages", directory],
                                    capture_output=True, text=True, timeout=45)
            self.assertEqual(result.returncode, 0, result.stderr)
            expected = {path.parent.name for path in (ROOT / "packages").glob("*/extension.json")}
            self.assertEqual({path.name for path in Path(directory).iterdir()}, expected)
            self.assertIn(f"{len(expected)} packages:", result.stdout)
            for package in Path(directory).iterdir():
                self.assertEqual(json.loads((package / "extension.json").read_text())["author"], "Proteus Project")
                self.assertFalse(list(package.rglob("*.py")), package.name)
            visualization = Path(directory) / "json-render"
            self.assertTrue((visualization / "README.md").is_file())
            self.assertTrue((visualization / "skills/visualize/SKILL.md").is_file())
            self.assertTrue((visualization / "examples/rich-content.md").is_file())


if __name__ == "__main__":
    unittest.main()
