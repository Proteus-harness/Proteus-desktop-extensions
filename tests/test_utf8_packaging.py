"""Packaging inputs are UTF-8 even in a legacy C-locale Python worker."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[1]


@unittest.skipUnless(os.name == "posix", "requires POSIX fixture binaries")
class Utf8PackagingTests(unittest.TestCase):
    def setUp(self):
        self.env = dict(os.environ, LC_ALL="C", PYTHONCOERCECLOCALE="0", PYTHONUTF8="0")
        code = "import codecs, locale; print(codecs.lookup(locale.getpreferredencoding(False)).name)"
        locale = self.run_python("-c", code)
        self.assert_success(locale)
        if locale.stdout != b"ascii\n":
            self.skipTest("this Python cannot start in an ASCII C locale")

    def run_python(self, *args, env=None):
        return subprocess.run(
            [sys.executable, *args], cwd=ROOT, env=self.env if env is None else env,
            capture_output=True, timeout=10,
        )

    def assert_success(self, result):
        self.assertEqual(result.returncode, 0, result.stderr.decode("ascii", "backslashreplace"))

    def test_shipped_catalog_can_be_checked_in_legacy_c_locale(self):
        self.assert_success(self.run_python(ROOT / "scripts/catalog.py", "--check"))

    def test_no_build_bundle_preserves_shipped_utf8_manifests_in_legacy_c_locale(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            release = root / "target" / "release"
            release.mkdir(parents=True)
            bundled = root / "bundle"
            manifests = list((ROOT / "packages").glob("*/extension.json"))
            self.assertTrue(any(not path.read_bytes().isascii() for path in manifests))
            for path in manifests:
                command = json.loads(path.read_text(encoding="utf-8"))["command"][0]
                binary = release / Path(command).name
                binary.write_bytes(b"Fixture only; not executed")
                binary.chmod(0o755)
            result = self.run_python(ROOT / "package.py", "--no-build", "--bundle", bundled,
                                     env=dict(self.env, CARGO_TARGET_DIR=str(release.parent), PATH=""))
            self.assert_success(result)
            for path in manifests:
                self.assertEqual((bundled / path.parent.name / path.name).read_bytes(), path.read_bytes())

    def test_selected_build_reads_utf8_cargo_receipts_in_legacy_c_locale(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            packager = root / "package.py"
            shutil.copyfile(ROOT / "package.py", packager)
            package = root / "packages" / "demo"
            package.mkdir(parents=True)
            manifest = package / "Cargo.toml"
            manifest.write_text('[package]\nname = "extension-demo"\n', encoding="utf-8")
            (package / "extension.json").write_text(
                json.dumps({"id": "demo", "command": ["bin/demo"]}), encoding="utf-8")
            (package / "LICENSE-GPL").write_text("Fixture license", encoding="utf-8")
            binary = root / "demo-artifact"
            binary.write_bytes(b"Receipt artifact; not executed")
            binary.chmod(0o755)
            records = [
                {"reason": "compiler-message", "message": {
                    "message": "Проверка компилятора", "rendered": "cargo fixture diagnostic · проверка\n",
                }},
                {"reason": "compiler-artifact", "manifest_path": str(manifest), "executable": str(binary),
                 "target": {"kind": ["bin"], "name": "demo"}, "profile": {"test": False}},
                {"reason": "build-finished", "success": True},
            ]
            receipt = root / "receipt"
            receipt.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in records),
                               encoding="utf-8")
            cargo = root / "cargo"
            cargo.write_text(
                f"#!{sys.executable}\nimport sys\n"
                f"sys.stdout.buffer.write(open({str(receipt)!r}, 'rb').read())\n", encoding="utf-8")
            cargo.chmod(0o755)
            result = self.run_python(packager, "--package", "demo", "--output", root / "dist",
                                     env=dict(self.env, PATH=str(root)))
            self.assert_success(result)
            self.assertIn(b"cargo fixture diagnostic", result.stderr)
            with zipfile.ZipFile(root / "dist" / "demo.zip") as archive:
                self.assertEqual(archive.read("bin/demo"), binary.read_bytes())


if __name__ == "__main__":
    unittest.main()
