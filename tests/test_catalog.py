"""Source-catalog discovery and freshness, without Cargo or extension execution."""
import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("source_catalog", ROOT / "scripts/catalog.py")
catalog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(catalog)


class CatalogTests(unittest.TestCase):
    def fixture(self, root, identity="demo", *, version="version.workspace = true", surfaces=None):
        (root / "Cargo.toml").write_text('[workspace.package]\nversion = "2.3.4"\n')
        package = root / "packages" / identity
        package.mkdir(parents=True)
        manifest = {"id": identity, "title": "Проверка", "description": "Описание",
                    "command": [f"bin/{identity}"], "surfaces": surfaces or {"panel": {}}}
        (package / "extension.json").write_text(json.dumps(manifest))
        (package / "Cargo.toml").write_text(
            f'[package]\nname = "extension-{identity}"\n{version}\n'
            f'[[bin]]\nname = "{identity}"\npath = "src/main.rs"\n')
        (package / "src").mkdir()
        (package / "src/main.rs").write_text("fn main() {}\n")
        return package

    def test_committed_index_lists_every_production_package_as_workspace_sources(self):
        index = catalog.catalog(ROOT)
        shipped = {path.parent.name for path in (ROOT / "packages").glob("*/extension.json")}
        self.assertEqual({entry["id"] for entry in index["entries"]}, shipped)
        self.assertEqual(json.loads((ROOT / catalog.INDEX).read_text()), index)
        for entry in index["entries"]:
            with self.subTest(package=entry["id"]):
                self.assertEqual(entry["kind"], "client_extension")
                self.assertEqual(entry["source"]["path"], ".")
                self.assertEqual(entry["source"]["build"],
                                 ["python3", "package.py", "--package", entry["id"]])
                self.assertEqual(entry["path"], f'packages/{entry["id"]}')
                self.assertNotIn("artifacts", entry)
                self.assertEqual(entry["source"]["artifact"], f'dist/{entry["id"]}.zip')

    def test_manifest_updates_and_inherited_or_explicit_cargo_versions_reach_index(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = self.fixture(root, surfaces={"content": {}})
            entry = catalog.catalog(root)["entries"][0]
            self.assertEqual((entry["version"], entry["category"]), ("2.3.4", "content"))
            manifest = json.loads((package / "extension.json").read_text())
            manifest.update(title="Новое название", description="Новое описание", surfaces={"badge": {}})
            (package / "extension.json").write_text(json.dumps(manifest))
            cargo = package / "Cargo.toml"
            cargo.write_text(cargo.read_text().replace("version.workspace = true", 'version = "5.0.1"'))
            updated = catalog.catalog(root)["entries"][0]
            self.assertEqual((updated["title"], updated["description"], updated["version"], updated["category"]),
                             ("Новое название", "Новое описание", "5.0.1", "controls"))

    def test_mismatched_manifest_identity_or_cargo_selector_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = self.fixture(root)
            path = package / "extension.json"
            good = json.loads(path.read_text())
            for key, value in (("id", "other"), ("command", ["bin/other"])):
                with self.subTest(key=key):
                    invalid = dict(good, **{key: value})
                    path.write_text(json.dumps(invalid))
                    with self.assertRaises(ValueError):
                        catalog.catalog(root)
            path.write_text(json.dumps(good))
            cargo = package / "Cargo.toml"
            cargo.write_text(cargo.read_text().replace('name = "extension-demo"', 'name = "extension-other"'))
            with self.assertRaises(ValueError):
                catalog.catalog(root)

    def test_catalog_refuses_unbuildable_command_without_replacing_index(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = self.fixture(root)
            path = package / "extension.json"
            good = json.loads(path.read_text())
            index = root / catalog.INDEX
            index.write_bytes(b"previous complete index")
            stderr = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                for invalid in ([], None, dict(good, command=["bin/demo", 7]),
                                dict(good, command=["bin/demo", {"flag": True}])):
                    with self.subTest(invalid=invalid):
                        path.write_text(json.dumps(invalid))
                        self.assertEqual(catalog.main(["--write"], root=root), 1)
                        self.assertEqual(index.read_bytes(), b"previous complete index")
                good["command"].append("--normal-flag")
                path.write_text(json.dumps(good))
                self.assertEqual(catalog.main(["--write"], root=root), 0)
                self.assertEqual(catalog.main(["--check"], root=root), 0)
            self.assertIn("Catalog: demo:", stderr.getvalue())

    def test_catalog_can_check_and_write_under_ascii_locale(self):
        env = {**os.environ, "LC_ALL": "C", "PYTHONUTF8": "0", "PYTHONCOERCECLOCALE": "0"}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.fixture(root)
            manifest = root / "packages/demo/extension.json"
            decoded = json.loads(manifest.read_bytes())
            manifest.write_text(json.dumps(decoded, ensure_ascii=False), encoding="utf-8")
            driver = ("import runpy,sys; from pathlib import Path; "
                      "ns=runpy.run_path(sys.argv[1]); "
                      "raise SystemExit(ns['main'](sys.argv[3:], root=Path(sys.argv[2])))")
            command = [sys.executable, "-B", "-c", driver, str(ROOT / "scripts/catalog.py"), str(root)]
            for flag in ("--write", "--check"):
                result = subprocess.run([*command, flag], env=env, capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads((root / catalog.INDEX).read_bytes())["entries"][0]["title"], "Проверка")

    @unittest.skipUnless(sys.platform == "linux", "needs kernel file-size limit")
    def test_interrupted_catalog_rewrite_keeps_last_complete_index(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.fixture(root)
            index = root / catalog.INDEX
            previous = b'{"previous": true}\n'
            index.write_bytes(previous)
            index.chmod(0o640)
            limit = 64
            self.assertGreater(len(catalog.encoded(catalog.catalog(root)).encode("utf-8")), limit)
            receipt = subprocess.run(
                [sys.executable, "-X", "utf8", "-B", "-c", """
import locale, pathlib, resource, runpy, signal, sys
locale.setlocale(locale.LC_MESSAGES, "C")
signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
limit = int(sys.argv[3])
resource.setrlimit(resource.RLIMIT_FSIZE, (limit, resource.getrlimit(resource.RLIMIT_FSIZE)[1]))
module = runpy.run_path(sys.argv[1])
raise SystemExit(module["main"](["--write"], root=pathlib.Path(sys.argv[2])))
""", str(ROOT / "scripts/catalog.py"), str(root), str(limit)],
                text=True, capture_output=True, timeout=5,
            )
            self.assertEqual(receipt.returncode, 1, receipt)
            self.assertIn("File too large", receipt.stderr)
            self.assertEqual(index.read_bytes(), previous)
            self.assertEqual(index.stat().st_mode & 0o777, 0o640)
            self.assertFalse(list(root.glob(".catalog-*")))
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(catalog.main(["--write"], root=root), 0)
                self.assertEqual(catalog.main(["--check"], root=root), 0)
            self.assertEqual(index.stat().st_mode & 0o777, 0o640)

    def test_missing_or_directory_binary_source_is_not_advertised(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = self.fixture(root)
            source = package / "src/main.rs"
            source.unlink()
            for is_directory in (False, True):
                with self.subTest(is_directory=is_directory):
                    if is_directory:
                        source.mkdir()
                    with contextlib.redirect_stderr(io.StringIO()) as diagnostics:
                        self.assertEqual(catalog.main(["--write"], root=root), 1)
                    self.assertIn("Cargo binary source is not a file", diagnostics.getvalue())
                    self.assertFalse((root / catalog.INDEX).exists())

    def test_check_does_not_overwrite_stale_index_and_write_makes_it_current(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.fixture(root)
            index = root / catalog.INDEX
            index.write_text("previous index\n")
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(catalog.main(["--check"], root=root), 1)
                self.assertEqual(index.read_text(), "previous index\n")
                self.assertEqual(catalog.main(["--write"], root=root), 0)
                self.assertEqual(catalog.main(["--check"], root=root), 0)
            self.assertEqual(index.read_text(), catalog.encoded(catalog.catalog(root)))


if __name__ == "__main__":
    unittest.main()
