"""Independent synthetic-IO regression tests; never starts Cargo or an extension.

The default target is ../package.py; CANDIDATE_PACKAGE can override it.
Every subprocess entrypoint is replaced with a bounded fake and socket network
connections are denied; all writable content is a tiny temporary fixture.
"""
from contextlib import ExitStack, redirect_stderr, redirect_stdout
import copy
from functools import cache
import importlib.util
import io
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile


CANDIDATE = Path(os.environ.get(
    "CANDIDATE_PACKAGE",
    Path(__file__).resolve().parents[1] / "package.py",
))


CANDIDATE_MODULE = "candidate_package_review"


@cache
def candidate_code(path):
    # Reuse compiled instructions, not the module's mutable test fixture state.
    spec = importlib.util.spec_from_file_location(CANDIDATE_MODULE, path)
    return spec.loader.get_code(spec.name)


class SelectedPackageReview(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="proteus-selection-review-")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.packages = self.root / "packages"
        self.dist = self.root / "dist"
        self.dist.mkdir()
        for name in ("plan", "files"):
            package = self.packages / name
            (package / "src").mkdir(parents=True)
            (package / "bin").mkdir()
            (package / "extension.json").write_text(json.dumps({
                "protocol": 4, "id": name, "command": [f"bin/{name}"],
            }))
            (package / "Cargo.toml").write_text(
                f'[package]\nname = "extension-{name}"\nversion = "0.1.0"\n'
                f'[[bin]]\nname = "{name}"\npath = "src/main.rs"\n')
            (package / "src/main.rs").write_text("// fixture data; never compiled\n")
            (package / "LICENSE-GPL").write_text("license fixture\n")
            (package / "asset.txt").write_text(f"{name} asset\n")
            (package / "bin" / name).write_bytes(f"old-{name}".encode())
            (package / "bin" / name).chmod(0o755)
            (self.dist / f"{name}.zip").write_bytes(f"old-{name}-zip".encode())
        self.package = self.packages / "plan"
        self.binary = self.root / "custom-target/aarch64-unknown-linux-gnu/release/plan"
        self.binary.parent.mkdir(parents=True)
        self.binary.write_bytes(b"selected binary fixture; NOT EXECUTABLE")
        self.binary.chmod(0o755)
        self.event = {
            "reason": "compiler-artifact",
            "package_id": f"path+file://{self.package}#extension-plan@0.1.0",
            "manifest_path": str(self.package / "Cargo.toml"),
            "target": {"kind": ["bin"], "name": "plan", "crate_types": ["bin"]},
            "profile": {"test": False, "opt_level": "3"},
            "executable": str(self.binary),
            "fresh": False,
        }
        self.finished = {"reason": "build-finished", "success": True}
        self.calls = []
        self.sdk_features = {}
        spec = importlib.util.spec_from_file_location(CANDIDATE_MODULE, CANDIDATE)
        self.module = importlib.util.module_from_spec(spec)
        exec(candidate_code(CANDIDATE), vars(self.module))
        self.module.ROOT = self.root
        self.module.PACKAGES = self.packages
        self.sibling_before = self.snapshot(self.packages / "files")

    def snapshot(self, root):
        return {str(path.relative_to(root)): path.read_bytes()
                for path in root.rglob("*") if path.is_file()}

    def invoke(self, *args, events=None, status=0, raw=None):
        events = [self.event, self.finished] if events is None else events
        output = raw if raw is not None else "".join(json.dumps(e) + "\n" for e in events)
        owner = self

        def record(command, **kwargs):
            owner.assertIsInstance(command, (list, tuple))
            owner.assertEqual(list(command[:2]), ["cargo", "build"],
                              "Only a fake Cargo build is permitted")
            owner.calls.append((list(command), kwargs))

        def fake_run(command, **kwargs):
            record(command, **kwargs)
            if status and kwargs.get("check"):
                raise subprocess.CalledProcessError(status, command, output=output)
            return subprocess.CompletedProcess(command, status, stdout=output, stderr="")

        class FakePopen:
            def __init__(self, command, **kwargs):
                record(command, **kwargs)
                self.stdout = io.StringIO(output)
                self.stderr = io.StringIO("")
                self.returncode = status

            def wait(self, *args, **kwargs):
                return self.returncode

            def communicate(self, *args, **kwargs):
                return output, ""

            def poll(self):
                return self.returncode

            def kill(self):
                pass

            def terminate(self):
                pass

            def __enter__(self):
                return self

            def __exit__(self, *args):
                self.stdout.close()
                self.stderr.close()

        def metadata(command, *, cwd):
            self.assertEqual(command, ["cargo", "metadata", "--no-deps", "--format-version=1",
                                       "--locked", "--offline"])
            self.assertEqual(cwd, self.root)
            self.assertNotIn("--no-build", args)
            if "--package" in args:
                self.assertIn("--install-for", args)
                self.assertGreater(args.count("--package"), 1)
            return json.dumps({"packages": [
                {"manifest_path": str(path), "dependencies": self.sdk_features.get(path.parent.name, []),
                 "edition": "2024", "rust_version": None, "features": {}, "targets": []}
                for path in self.module.PACKAGES.glob("*/Cargo.toml")]})

        def forbidden(*args, **kwargs):
            raise AssertionError("Unexpected real-process API attempted")

        self.stdout = io.StringIO()
        self.stderr = io.StringIO()
        with ExitStack() as stack:
            stack.enter_context(patch.object(sys, "argv", [str(CANDIDATE), *args]))
            stack.enter_context(patch.object(subprocess, "run", fake_run))
            stack.enter_context(patch.object(subprocess, "Popen", FakePopen))
            stack.enter_context(patch.object(subprocess, "check_output", metadata))
            for name in ("call", "check_call"):
                stack.enter_context(patch.object(subprocess, name, forbidden))
            stack.enter_context(patch.object(os, "system", forbidden))
            stack.enter_context(patch.object(socket, "create_connection", forbidden))
            stack.enter_context(patch.object(socket.socket, "connect", forbidden))
            stack.enter_context(patch.object(socket.socket, "connect_ex", forbidden))
            stack.enter_context(redirect_stdout(self.stdout))
            stack.enter_context(redirect_stderr(self.stderr))
            return self.module.main()

    def assert_untouched(self, *, selected_archive=True):
        self.assertEqual(self.snapshot(self.packages / "files"), self.sibling_before)
        self.assertEqual((self.dist / "files.zip").read_bytes(), b"old-files-zip")
        if selected_archive:
            self.assertEqual((self.dist / "plan.zip").read_bytes(), b"old-plan-zip")

    def assert_selection_failure(self, *, events=None, status=0, raw=None, dev=False):
        args = ["--package", "plan"]
        args += ["--dev"] if dev else ["--output", str(self.dist)]
        with self.assertRaises((SystemExit, RuntimeError, ValueError, subprocess.CalledProcessError)):
            self.invoke(*args, events=events, status=status, raw=raw)
        self.assert_untouched()
        self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")

    def test_selected_zip_keeps_previous_archive_if_command_changes_during_build(self):
        build = self.module.selected_binary

        def finish(package):
            binary = build(package)
            manifest = package / "extension.json"
            updated = json.loads(manifest.read_text())
            updated["command"] = ["bin/renamed"]
            manifest.write_text(json.dumps(updated))
            return binary

        with patch.object(self.module, "selected_binary", finish):
            with self.assertRaisesRegex(SystemExit, "plan: expected command bin/plan"):
                self.invoke("--package", "plan", "--output", str(self.dist))
        self.assert_untouched()

    def test_selected_zip_keeps_previous_archive_if_id_changes_during_build(self):
        build = self.module.selected_binary
        manifest = self.package / "extension.json"
        original = manifest.read_text(encoding="utf-8")

        def update_after_build(**fields):
            def finish(package):
                artifact = build(package)
                manifest.write_text(json.dumps(dict(json.loads(original), **fields)), encoding="utf-8")
                return artifact
            return finish

        with (patch.object(self.module, "selected_binary", update_after_build(id="renamed-plan")),
              self.assertRaisesRegex(SystemExit, "manifest id must equal the package folder")):
            self.invoke("--package", "plan", "--output", str(self.dist))
        self.assert_untouched()
        self.assertFalse(self.stdout.getvalue())

        manifest.write_text(original, encoding="utf-8")
        with patch.object(self.module, "selected_binary", update_after_build(title="Updated title")):
            self.invoke("--package", "plan", "--output", str(self.dist))
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            self.assertIsNone(archive.testzip())
            copied = json.loads(archive.read("extension.json"))
            self.assertEqual((copied["id"], copied["title"]), ("plan", "Updated title"))
        self.assert_untouched(selected_archive=False)

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_id_drift_in_last_package_does_not_update_first_user_install(self):
        base, _, config, root = self.install_fixture()
        files_package = self.packages / "files"
        files_binary = files_package / "bin/files"
        files_binary.chmod(0o755)
        files_event = dict(self.event, manifest_path=str(files_package / "Cargo.toml"),
                           target={"kind": ["bin"], "name": "files"}, executable=str(files_binary))
        select = self.module.selected_set

        def update_after_build(packages):
            artifacts = select(packages)
            manifest = self.package / "extension.json"
            altered = dict(json.loads(manifest.read_text(encoding="utf-8")), id="renamed-plan")
            manifest.write_text(json.dumps(altered), encoding="utf-8")
            return artifacts

        earlier = root / "files"
        (earlier / "bin").mkdir(parents=True)
        (earlier / "extension.json").write_text('{"id":"files"}')
        (earlier / "bin/files").write_bytes(b"earlier installed files")
        previous = self.snapshot(root)
        with (patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}),
              patch.object(self.module, "selected_set", update_after_build),
              self.assertRaisesRegex(SystemExit, "plan: invalid extension.json: manifest id")):
            self.invoke("--package", "files", "--package", "plan", "--install-for", str(base),
                        events=[files_event, self.event, self.finished])
        self.assertEqual(self.snapshot(root), previous)
        self.assertEqual(list(root.iterdir()), [earlier])
        self.assertNotIn("Installed", self.stdout.getvalue())
        self.assertEqual(len(self.calls), 1)

    def test_selected_zip_uses_one_exact_build_and_actual_artifact(self):
        self.invoke("--package", "plan", "--output", str(self.dist))
        self.assertEqual(len(self.calls), 1)
        command, options = self.calls[0]
        self.assertEqual(command, ["cargo", "build", "--release", "--locked", "--quiet",
                                   "-p", "extension-plan", "--bin", "plan",
                                   "--message-format=json-render-diagnostics"])
        self.assertEqual(options["cwd"], self.root)
        self.assertFalse(options.get("shell", False))
        self.assertNotIn("env", options, "Do not inject optimization/profile overrides")
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            self.assertEqual(set(archive.namelist()),
                             {"extension.json", "LICENSE-GPL", "asset.txt", "bin/plan"})
            self.assertEqual(archive.read("bin/plan"), self.binary.read_bytes())
        self.assert_untouched(selected_archive=False)
        self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")

    def install_fixture(self):
        base = self.root / "portable"
        (base / "bin").mkdir(parents=True)
        (base / "bin/proteus-native").touch(mode=0o755)
        (base / "share").mkdir()
        record = base / "share/release-sources.json"
        record.write_text(json.dumps({"desktop_protocol": 4, "desktop_features": ["feature.one"]}))
        config = self.root / "xdg-config"
        return base, record, config, config / "dev.proteus.native/extensions"

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_only_publishes_the_selected_user_package(self):
        base, _, config, root = self.install_fixture()
        portable_before = self.snapshot(base)
        sibling = root / "files"
        sibling.mkdir(parents=True)
        (sibling / "keep").write_text("untouched")
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            self.invoke("--package", "plan", "--install-for", str(base))
            installed = root / "plan"
            self.assertEqual((installed / "bin/plan").read_bytes(), self.binary.read_bytes())
            self.assertTrue(os.access(installed / "bin/plan", os.X_OK))
            self.assertEqual((installed / "asset.txt").read_text(), "plan asset\n")
            self.assertFalse((installed / "src").exists())
            (installed / "stale-asset").touch()
            self.binary.write_bytes(b"updated binary")
            self.invoke("--package", "plan", "--install-for", str(base))
        self.assertEqual(len(self.calls), 2)
        self.assertEqual((installed / "bin/plan").read_bytes(), b"updated binary")
        self.assertFalse((installed / "stale-asset").exists())
        self.assertEqual(self.snapshot(sibling), {"keep": b"untouched"})
        self.assertEqual(self.snapshot(base), portable_before)
        self.assertEqual(sorted(path.name for path in root.iterdir()), ["files", "plan"])
        self.assert_untouched()

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_rejects_incompatible_desktop_before_building(self):
        base, record, config, _ = self.install_fixture()
        manifest_path = self.package / "extension.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["required_features"] = ["feature.two"]
        manifest_path.write_text(json.dumps(manifest))
        args = ("--package", "plan", "--install-for", str(base))
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            with self.assertRaisesRegex(SystemExit, "ready Desktop lacks features: feature.two"):
                self.invoke(*args)
            record.write_text(json.dumps({"desktop_protocol": 5, "desktop_features": []}))
            with self.assertRaisesRegex(SystemExit, "does not match ready Desktop protocol 5"):
                self.invoke(*args)
            record.write_text(json.dumps({"desktop_protocol": 4}))
            with self.assertRaisesRegex(SystemExit, "invalid Desktop compatibility metadata"):
                self.invoke(*args)
        self.assertFalse(self.calls)
        self.assertFalse(config.exists())

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_keeps_previous_if_feature_is_duplicated_before_or_after_build(self):
        base, _, config, root = self.install_fixture()
        (base / "share/extensions/plan").mkdir(parents=True)
        args = ("--package", "plan", "--install-for", str(base))
        source = self.package / "extension.json"
        original = source.read_text()
        duplicate = json.dumps(dict(json.loads(original), required_features=["feature.one"] * 2))

        def changed_source(package):
            source.write_text(duplicate)
            return self.binary

        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            self.invoke(*args)
            self.assertIn("Bundled IDs take precedence", self.stdout.getvalue())
            previous = self.snapshot(root)
            source.write_text(duplicate)
            with self.assertRaisesRegex(SystemExit, "must not contain duplicate"):
                self.invoke(*args)
            self.assertEqual(len(self.calls), 1)
            self.assertEqual(self.snapshot(root), previous)
            source.write_text(original)
            with (patch.object(self.module, "selected_binary", changed_source),
                  self.assertRaisesRegex(SystemExit, "must not contain duplicate")):
                self.invoke(*args)
            self.assertEqual(self.snapshot(root), previous)

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_rejects_matching_but_out_of_range_protocol(self):
        base, record, config, _ = self.install_fixture()
        source = self.package / "extension.json"
        source.write_text(json.dumps(dict(json.loads(source.read_text()), protocol=1 << 32)))
        record.write_text(json.dumps({"desktop_protocol": 1 << 32, "desktop_features": []}))
        with (patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}),
              self.assertRaisesRegex(SystemExit, "invalid Desktop compatibility metadata")):
            self.invoke("--package", "plan", "--install-for", str(base))
        self.assertFalse(self.calls)
        self.assertFalse(config.exists())

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_failed_install_update_keeps_previous_package(self):
        base, _, config, root = self.install_fixture()
        args = ("--package", "plan", "--install-for", str(base))
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            self.invoke(*args)
            previous = self.snapshot(root)
            self.binary.write_bytes(b"updated binary")
            with patch.object(self.module, "exchange_directories", side_effect=OSError("test failure")):
                with self.assertRaisesRegex(SystemExit, "test failure"):
                    self.invoke(*args)
            self.assertEqual(self.snapshot(root), previous)
            self.assertEqual([path.name for path in root.iterdir()], ["plan"])

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_multiple_only_builds_and_publishes_selected_packages(self):
        base, _, config, root = self.install_fixture()
        artifacts = {"plan": self.binary, "files": self.packages / "files/bin/files"}
        artifacts["files"].chmod(0o755)
        untouched = root / "other"
        untouched.mkdir(parents=True)
        (untouched / "asset").write_text("keep")
        files = dict(self.event, manifest_path=str(self.packages / "files/Cargo.toml"),
                     target={"kind": ["bin"], "name": "files"}, executable=str(artifacts["files"]))
        # The Cargo event order is not the requested install order.
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            self.invoke("--package", "plan", "--package", "files", "--install-for", str(base),
                        events=[files, self.event, self.finished])
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.calls[0][0][5:-1],
                         ["-p", "extension-plan", "--bin", "plan",
                          "-p", "extension-files", "--bin", "files"])
        for name, artifact in artifacts.items():
            self.assertEqual((root / name / "bin" / name).read_bytes(), artifact.read_bytes())
        self.assertEqual(self.snapshot(untouched), {"asset": b"keep"})

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_rechecks_portable_contract_after_build(self):
        base, record, config, root = self.install_fixture()
        files_package = self.packages / "files"
        files_manifest = files_package / "extension.json"
        manifest = json.loads(files_manifest.read_text())
        manifest["required_features"] = ["feature.one"]
        files_manifest.write_text(json.dumps(manifest))
        files_binary = files_package / "bin/files"
        files_binary.chmod(0o755)
        files_event = dict(self.event, manifest_path=str(files_package / "Cargo.toml"),
                           target={"kind": ["bin"], "name": "files"}, executable=str(files_binary))
        events = [files_event, self.event, self.finished]
        installed = root / "plan"
        installed.mkdir(parents=True)
        (installed / "extension.json").write_text('{"id":"plan"}')
        (installed / "note").write_text("do not replace this package")
        before = self.snapshot(root)
        select = self.module.selected_set
        args = ("--package", "plan", "--package", "files", "--install-for", str(base))

        def replace_contract(packages):
            artifacts = select(packages)
            replacement = record.with_suffix(".replacement")
            replacement.write_text(json.dumps(new))
            replacement.replace(record)
            return artifacts

        for new, message in [
            ({"desktop_protocol": 5, "desktop_features": ["feature.one"]}, "protocol 5"),
            ({"desktop_protocol": 4, "desktop_features": []}, "files: ready Desktop lacks features: feature.one"),
        ]:
            with self.subTest(new=new):
                record.write_text(json.dumps({"desktop_protocol": 4, "desktop_features": ["feature.one"]}))
                with (patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}),
                      patch.object(self.module, "selected_set", replace_contract),
                      self.assertRaisesRegex(SystemExit, message)):
                    self.invoke(*args, events=events)
                self.assertEqual(self.snapshot(root), before)
                self.assertNotIn("Installed", self.stdout.getvalue())

        record.write_text(json.dumps({"desktop_protocol": 4, "desktop_features": ["feature.one"]}))
        new = {"desktop_protocol": 4, "desktop_features": ["feature.one", "feature.extra"]}
        with (patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}),
              patch.object(self.module, "selected_set", replace_contract)):
            self.invoke(*args, events=events)
        self.assertEqual((root / "plan" / "bin/plan").read_bytes(), self.binary.read_bytes())
        self.assertEqual((root / "files" / "bin/files").read_bytes(), files_binary.read_bytes())
        self.assertIn("Installed ", self.stdout.getvalue())
        self.assertEqual(len(self.calls), 3)

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_multi_install_keeps_distinct_dependency_feature_profiles(self):
        base, _, config, root = self.install_fixture()
        binary = self.packages / "files/bin/files"
        binary.chmod(0o755)
        files = dict(self.event, manifest_path=str(self.packages / "files/Cargo.toml"),
                     target={"kind": ["bin"], "name": "files"}, executable=str(binary))
        self.sdk_features = {
            name: [{"kind": None, "name": "proteus-extension", "features": [],
                    "uses_default_features": False},
                   {"kind": "build", "name": "a-dependency", "features": features,
                    "uses_default_features": False}]
            for name, features in [("plan", ["a"]), ("files", ["b"])]
        }
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            self.invoke("--package", "plan", "--package", "files", "--install-for", str(base),
                        events=[files, self.event, self.finished])
        self.assertEqual([call[0][5:-1] for call in self.calls],
                         [["-p", "extension-plan", "--bin", "plan"],
                          ["-p", "extension-files", "--bin", "files"]])
        self.assertEqual(sorted(path.name for path in root.iterdir()), ["files", "plan"])

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_multiple_validates_selection_before_building(self):
        base, _, config, _ = self.install_fixture()
        manifest_path = self.packages / "files/extension.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["required_features"] = ["feature.two"]
        manifest_path.write_text(json.dumps(manifest))
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            with self.assertRaisesRegex(SystemExit, "ready Desktop lacks features: feature.two"):
                self.invoke("--package", "plan", "--package", "files", "--install-for", str(base))
            with self.assertRaises(SystemExit):
                self.invoke("--package", "plan", "--package", "plan", "--install-for", str(base))
        self.assertEqual(self.calls, [])
        self.assertFalse(config.exists())

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_multiple_does_not_publish_before_all_packages_are_ready(self):
        base, _, config, root = self.install_fixture()
        bad_artifact = self.root / "not-executable"
        bad_artifact.write_text("bad artifact")
        installed = root / "plan"
        installed.mkdir(parents=True)
        (installed / "extension.json").write_text('{"id":"plan"}')
        (installed / "keep").write_text("old plan")
        before = self.snapshot(root)
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}), patch.object(
                self.module, "selected_set", return_value={
                    self.packages / "plan": (self.binary, "bin/plan"),
                    self.packages / "files": (bad_artifact, "bin/files"),
                }):
            with self.assertRaisesRegex(SystemExit, "files: expected executable"):
                self.invoke("--package", "plan", "--package", "files", "--install-for", str(base))
        self.assertEqual(self.snapshot(root), before)
        self.assertEqual([path.name for path in root.iterdir()], ["plan"])

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_retries_after_desktop_releases_the_directory(self):
        import fcntl

        base, _, config, root = self.install_fixture()
        args = ("--package", "plan", "--install-for", str(base))
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}):
            self.invoke(*args)
            previous = self.snapshot(root)
            self.binary.write_bytes(b"replacement")
            owner = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
            try:
                fcntl.flock(owner, fcntl.LOCK_EX)
                syscall = fcntl.flock

                def nonblocking(fd, flags):
                    self.assertTrue(flags & fcntl.LOCK_NB)
                    syscall(fd, flags)

                with patch.object(fcntl, "flock", nonblocking), self.assertRaisesRegex(
                        SystemExit, "extension directory is busy; retry installation"):
                    self.invoke(*args)
                self.assertEqual(self.snapshot(root), previous)
                self.assertEqual(list(root.iterdir()), [root / "plan"])
                self.assertNotIn("Installed", self.stdout.getvalue())
            finally:
                os.close(owner)
            self.invoke(*args)
            self.assertEqual((root / "plan/bin/plan").read_bytes(), b"replacement")

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_install_checks_the_whole_set_after_another_publisher_finishes(self):
        import fcntl

        base, _, config, root = self.install_fixture()
        files = self.packages / "files/bin/files"
        files.chmod(0o755)
        syscall = fcntl.flock

        def finish_other_install(fd, flags):
            (root / "files").symlink_to(self.packages / "files")
            syscall(fd, flags)

        with (patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}),
              patch.object(self.module, "selected_set", return_value={
                  self.packages / "plan": (self.binary, "bin/plan"),
                  self.packages / "files": (files, "bin/files"),
              }),
              patch.object(fcntl, "flock", finish_other_install),
              self.assertRaisesRegex(SystemExit, "destination is a symlink")):
            self.invoke("--package", "plan", "--package", "files", "--install-for", str(base))
        self.assertEqual(list(root.iterdir()), [root / "files"])
        self.assertTrue((root / "files").is_symlink())
        self.assertEqual(self.snapshot(self.packages / "files"), self.sibling_before)

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_sigint_after_exchange_preserves_installed_batch(self):
        import signal

        root = self.root / "user"
        artifacts = {self.packages / name: (self.binary, f"bin/{name}") for name in ("plan", "files")}
        with redirect_stdout(io.StringIO()):
            self.module.selected_install(artifacts, root, (4, set()))
        old = self.snapshot(root)
        self.binary.write_bytes(b"replacement")
        exchange = self.module.exchange_directories
        calls = []

        def interrupt_after_exchange(staged, destination):
            exchange(staged, destination)
            calls.append(destination.name)
            if len(calls) == 1:
                signal.raise_signal(signal.SIGINT)

        previous_handler = signal.signal(signal.SIGINT, signal.default_int_handler)
        self.addCleanup(signal.signal, signal.SIGINT, previous_handler)
        with (redirect_stdout(io.StringIO()),
              patch.object(self.module, "exchange_directories", interrupt_after_exchange),
              self.assertRaises(KeyboardInterrupt)):
            self.module.selected_install(artifacts, root, (4, set()))
        self.assertEqual(calls, ["plan", "plan"])
        self.assertEqual(self.snapshot(root), old)
        self.assertEqual(sorted(path.name for path in root.iterdir()), ["files", "plan"])
        self.assertIs(signal.getsignal(signal.SIGINT), signal.default_int_handler)

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_late_publication_failure_rolls_back_already_installed_packages(self):
        base, _, config, root = self.install_fixture()
        args = ("--package", "plan", "--package", "files", "--install-for", str(base))
        files = self.packages / "files/bin/files"
        files.chmod(0o755)
        with (patch.dict(os.environ, {"XDG_CONFIG_HOME": str(config)}),
              patch.object(self.module, "selected_set", return_value={
                  self.packages / "plan": (self.binary, "bin/plan"),
                  self.packages / "files": (files, "bin/files"),
              })):
            self.invoke(*args)
            old = self.snapshot(root)
            self.binary.write_bytes(b"replacement")
            exchange = self.module.exchange_directories

            def fail_second(staged, destination):
                if destination.name == "files":
                    raise OSError("late publication failure")
                exchange(staged, destination)

            with (patch.object(self.module, "exchange_directories", fail_second),
                  self.assertRaisesRegex(SystemExit, "late publication failure")):
                self.invoke(*args)
            self.assertEqual(self.snapshot(root), old)
            self.assertEqual(sorted(path.name for path in root.iterdir()), ["files", "plan"])
            self.invoke(*args)
            self.assertEqual((root / "plan/bin/plan").read_bytes(), b"replacement")

    @unittest.skipUnless(sys.platform == "linux", "Linux installer")
    def test_failed_rollback_retains_the_previous_install_and_both_errors(self):
        root = self.root / "user"
        artifacts = {self.packages / name: (self.binary, f"bin/{name}") for name in ("plan", "files")}
        with redirect_stdout(io.StringIO()):
            self.module.selected_install(artifacts, root, (4, set()))
        old = self.snapshot(root / "plan")
        self.binary.write_bytes(b"replacement")
        exchange = self.module.exchange_directories
        calls = []

        def publish_then_fail(staged, destination):
            calls.append(destination.name)
            if len(calls) == 1:
                return exchange(staged, destination)
            raise OSError("publish refused" if len(calls) == 2 else "restore refused")

        with (redirect_stdout(io.StringIO()) as log,
              patch.object(self.module, "exchange_directories", publish_then_fail),
              self.assertRaisesRegex(SystemExit, "publish refused.*restore refused") as error):
            self.module.selected_install(artifacts, root, (4, set()))
        self.assertNotIn("Installed", log.getvalue())
        self.assertEqual(calls, ["plan", "files", "plan"])
        backup, = root.glob(".extension-install-*")
        self.assertIn(str(backup), str(error.exception))
        self.assertEqual(self.snapshot(backup / "plan"), old)

    @unittest.skipUnless(os.name == "posix", "POSIX launch bits")
    def test_selected_zip_rejects_nonexecutable_artifact_before_publication(self):
        self.binary.chmod(0o644)
        with self.assertRaisesRegex(SystemExit, "plan: expected executable bin/plan"):
            self.invoke("--package", "plan", "--output", str(self.dist))
        self.assert_untouched()
        self.binary.chmod(0o751)
        self.invoke("--package", "plan", "--output", str(self.dist))
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            self.assertEqual(archive.getinfo("bin/plan").external_attr >> 16 & 0o777, 0o751)

    @unittest.skipUnless(os.name == "posix" and getattr(os, "geteuid", lambda: 0)() != 0,
                         "read-only source requires POSIX permissions as non-root")
    def test_read_only_source_is_valid_for_zip_and_bundle(self):
        source = self.package
        self.binary.write_text("#!/bin/sh\nprintf 'packaged worker\\n'\n")
        self.binary.chmod(0o751)
        assets = source / "public"
        assets.mkdir()
        (assets / "data.txt").write_text("fixture asset")
        def restore_mode(path):
            if path.is_dir():
                path.chmod(0o755)
        for directory in (assets, source):
            self.addCleanup(restore_mode, directory)
            directory.chmod(0o555)
        self.invoke("--package", "plan", "--output", str(self.dist))
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            self.assertIsNone(archive.testzip())
            self.assertEqual(archive.read("bin/plan"), self.binary.read_bytes())
            self.assertEqual(archive.read("public/data.txt"), b"fixture asset")
            self.assertEqual(archive.getinfo("bin/plan").external_attr >> 16 & 0o777, 0o751)

        artifact = {source: (self.binary, "bin/plan")}
        bundle = self.root / "bundle"
        with patch.object(self.module, "complete_set", return_value=artifact):
            self.module.assemble(bundle, build=False)
        destination = bundle / "plan"
        self.addCleanup(restore_mode, destination / "public")
        self.addCleanup(restore_mode, destination)
        self.assertEqual(destination.stat().st_mode & 0o777, 0o555)
        self.assertEqual((destination / "public").stat().st_mode & 0o777, 0o555)
        self.assertEqual(subprocess.check_output([destination / "bin/plan"], timeout=5), b"packaged worker\n")
        self.assertEqual(source.stat().st_mode & 0o777, 0o555)
        self.assertEqual((assets / "data.txt").read_text(), "fixture asset")
        self.assertEqual((source / "bin/plan").read_bytes(), b"old-plan")

    @unittest.skipUnless(os.name == "posix" and getattr(os, "geteuid", lambda: 0)() != 0,
                         "read-only source requires POSIX permissions as non-root")
    def test_read_only_source_keeps_compound_generated_bin_path(self):
        program = "bin/tooling/nested/plan"
        source = self.package
        manifest = source / "extension.json"
        spec = json.loads(manifest.read_text())
        spec["command"] = [program]
        manifest.write_text(json.dumps(spec))
        self.binary.write_bytes(b"#!/bin/sh\nprintf 'nested-ready\\n'\n")
        self.binary.chmod(0o701)
        self.addCleanup(source.chmod, 0o755)
        source.chmod(0o555)
        package, = self.module.stage_packages(self.root / "staging", {source: (self.binary, program)})
        self.addCleanup(package.chmod, 0o755)
        staged = package / program
        self.assertEqual(subprocess.check_output([staged], timeout=5), b"nested-ready\n")
        self.assertEqual(staged.stat().st_mode & 0o777, 0o701)
        self.assertEqual(package.stat().st_mode & 0o777, 0o555)
        self.assertFalse((package / "bin/plan").exists())
        self.assertEqual((source / "bin/plan").read_bytes(), b"old-plan")
        self.assertEqual(source.stat().st_mode & 0o777, 0o555)

    def test_complete_bundle_checks_static_manifest_before_publication(self):
        source = self.packages / "static-demo"
        source.mkdir()
        manifest = source / "extension.json"
        (source / "LICENSE-APACHE").write_text("stand-in license")
        destination = self.root / "static-bundle"
        destination.mkdir()
        with patch.object(self.module, "complete_set", return_value={source: None}):
            for invalid in ("{", '{"id":"renamed"}', "[]"):
                manifest.write_text(invalid)
                with self.assertRaisesRegex(SystemExit, "static-demo: invalid extension.json"):
                    self.module.assemble(destination, build=False)
                self.assertEqual(list(destination.iterdir()), [])
            manifest.write_text('{"id":"static-demo"}')
            self.module.assemble(destination, build=False)
        self.assertEqual((destination / "static-demo/extension.json").read_bytes(), manifest.read_bytes())

    def test_rust_distribution_omits_only_root_development_tests(self):
        for path, data in [("tests/process.rs", "test fixture"),
                           ("vendor/tests/examples.json", "runtime asset")]:
            asset = self.package / path
            asset.parent.mkdir(parents=True, exist_ok=True)
            asset.write_text(data, encoding="utf-8")
        installed = self.module.stage_package(
            self.root / "staged", self.package, (self.binary, "bin/plan"))
        self.assertFalse((installed / "tests").exists())
        self.assertEqual((installed / "vendor/tests/examples.json").read_text(), "runtime asset")
        self.assertTrue((self.package / "tests/process.rs").is_file())
        self.assertEqual((installed / "bin/plan").read_bytes(), self.binary.read_bytes())

        # Non-Cargo packages may use a root tests directory as an asset path.
        static = self.packages / "static"
        (static / "tests").mkdir(parents=True)
        (static / "tests/runtime.txt").write_text("asset")
        (static / "LICENSE").write_text("fixture")
        packaged = self.module.stage_package(self.root / "staged", static, None)
        self.assertEqual((packaged / "tests/runtime.txt").read_text(), "asset")

    def test_bundle_preserves_the_shipped_launcher_of_a_non_cargo_extension(self):
        script = self.packages / "script"
        (script / "bin").mkdir(parents=True)
        launcher = script / "bin" / "launch"
        launcher.write_bytes(b"#!/bin/sh\nexit 0\n")
        launcher.chmod(0o755)
        (script / "LICENSE").write_text("fixture")
        (script / "extension.json").write_text(json.dumps({
            "protocol": 4, "id": "script", "command": ["bin/launch"],
        }))
        plan_artifact = (self.binary, "bin/plan")
        destination = self.root / "bundle"
        with patch.object(self.module, "binaries", return_value={self.package: plan_artifact}):
            self.module.assemble(destination, build=False)
        bundled = destination / "script/bin/launch"
        self.assertTrue(bundled.is_file())
        self.assertEqual(bundled.read_bytes(), launcher.read_bytes())
        self.assertEqual((destination / "plan/bin/plan").read_bytes(), self.binary.read_bytes())
        self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")

    def test_bundle_and_selected_zip_share_the_installed_layout(self):
        import shutil

        release = self.root / "no-build" / "release"
        release.mkdir(parents=True)
        shutil.copy2(self.binary, release / "plan")
        shutil.copy2(self.packages / "files/bin/files", release / "files")
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}):
            self.invoke("--bundle", str(self.root / "bundle"), "--no-build")
        self.assertFalse(self.calls)
        self.invoke("--package", "plan", "--output", str(self.dist))
        installed = self.root / "bundle" / "plan"
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            self.assertEqual(set(archive.namelist()), set(self.snapshot(installed)))
            for info in archive.infolist():
                path = installed / info.filename
                self.assertEqual(archive.read(info), path.read_bytes(), info.filename)
                self.assertEqual(info.external_attr >> 16 & 0o777, path.stat().st_mode & 0o777)

    @unittest.skipUnless(sys.platform == "linux" and os.geteuid() != 0,
                         "needs ordinary POSIX permission checks")
    def test_bundle_replaces_an_empty_read_only_destination_without_changing_mode(self):
        release = self.root / "cached" / "release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            binary = release / name
            binary.write_bytes(b"#!/bin/sh\nprintf 'bundle-ready\\n'\n")
            binary.chmod(0o751)
        destination = self.root / "existing-bundle"
        destination.mkdir()
        destination.chmod(0o555)
        previous = destination.stat()
        children = set(self.root.iterdir())
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}):
            with (patch.object(os, "replace", side_effect=OSError("test publication refused")),
                  self.assertRaisesRegex(OSError, "test publication refused")):
                self.invoke("--bundle", str(destination), "--no-build")
            self.assertTrue(os.path.samestat(previous, destination.stat()))
            self.assertEqual(destination.stat().st_mode & 0o777, 0o555)
            self.assertEqual(list(destination.iterdir()), [])
            self.assertEqual(set(self.root.iterdir()), children)
            self.invoke("--bundle", str(destination), "--no-build")
        self.assertEqual(destination.stat().st_mode & 0o777, 0o555)
        self.assertEqual(sorted(path.name for path in destination.iterdir()), ["files", "plan"])
        for name in ("files", "plan"):
            executable = destination / name / "bin" / name
            self.assertEqual(executable.read_bytes(), (release / name).read_bytes())
            self.assertEqual(executable.stat().st_mode & 0o777, 0o751)
            self.assertEqual(subprocess.check_output([executable], timeout=5), b"bundle-ready\n")
        self.assertEqual(set(self.root.iterdir()), children)
        self.assertEqual(self.calls, [])

    def full_archive(self, *, failing=False, invalid=False):
        import shutil
        source = self.root / "archive-input" / "plan"
        shutil.copytree(self.package, source)
        event = dict(self.event, manifest_path=str(source / "Cargo.toml"))
        original = zipfile.ZipFile.write
        written = []

        def write(archive, *args, **kwargs):
            result = original(archive, *args, **kwargs)
            written.append(args[0])
            if failing:
                raise OSError("synthetic disk failure after ZIP write")
            return result

        with ExitStack() as stack:
            stack.enter_context(patch.object(self.module, "PACKAGES", source.parent))
            stack.enter_context(patch.object(zipfile.ZipFile, "write", write))
            if invalid:
                stack.enter_context(patch.object(zipfile.ZipFile, "testzip", return_value="corrupt"))
            self.invoke("--output", str(self.dist), events=[event, self.finished])
        return written

    def test_full_zip_stages_all_packages_before_replacing_the_first_archive(self):
        (self.package / "LICENSE-GPL").unlink()
        with patch.object(self.module, "binaries", return_value={}):
            with self.assertRaisesRegex(SystemExit, "plan: no LICENSE"):
                self.invoke("--output", str(self.dist))
        self.assert_untouched()

    def test_late_zip_validation_failure_does_not_publish_the_first_archive(self):
        with (patch.object(self.module, "binaries", return_value={}),
              patch.object(zipfile.ZipFile, "testzip", side_effect=[None, "bad member"]),
              self.assertRaisesRegex(SystemExit, "plan: failed ZIP validation")):
            self.invoke("--output", str(self.dist))
        self.assert_untouched()
        self.assertFalse(self.stdout.getvalue())
        self.assertEqual(sorted(p.name for p in self.dist.iterdir()), ["files.zip", "plan.zip"])

    def test_late_file_failure_restores_the_previous_set_without_hardlinks(self):
        release = self.root / "cache/release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            (release / name).write_bytes(b"new")
            (release / name).chmod(0o755)
        replace = os.replace
        for flags in (("--dev",), ("--output", str(self.dist))):
            calls = []

            def fail_second(staged, destination):
                calls.append(destination)
                if len(calls) == 2:
                    raise OSError("second publication")
                replace(staged, destination)

            with (self.subTest(flags=flags),
                  patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}),
                  patch.object(os, "link", side_effect=OSError("no links")),
                  patch.object(os, "replace", fail_second),
                  self.assertRaisesRegex(OSError, "second publication")):
                self.invoke("--no-build", *flags)
            self.assert_untouched()
            self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
            self.assertFalse(self.stdout.getvalue())
            self.assertEqual(list(self.root.rglob(".package-*")), [])

    def test_sigint_after_rename_rolls_back_the_whole_batch(self):
        import signal

        release = self.root / "cache/release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            binary = release / name
            binary.write_bytes(f"new-{name}".encode())
            binary.chmod(0o755)
        replace = os.replace
        previous_handler = signal.signal(signal.SIGINT, signal.default_int_handler)
        self.addCleanup(signal.signal, signal.SIGINT, previous_handler)
        for flags, first in [
            (("--output", str(self.dist)), self.dist / "files.zip"),
            (("--dev",), self.packages / "files/bin/files"),
        ]:
            receipts = []

            def interrupt_first(staged, destination):
                replace(staged, destination)
                receipts.append((staged.name, destination))
                if len(receipts) == 1:
                    signal.raise_signal(signal.SIGINT)

            with (self.subTest(flags=flags),
                  patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}),
                  patch.object(os, "replace", interrupt_first),
                  self.assertRaises(KeyboardInterrupt)):
                self.invoke("--no-build", *flags)
            self.assertEqual(receipts, [("new", first), ("old", first)])
            self.assert_untouched()
            self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
            self.assertFalse(self.stdout.getvalue())
            self.assertFalse(list(self.root.rglob(".package-*")))
            self.assertIs(signal.getsignal(signal.SIGINT), signal.default_int_handler)

    def test_zip_failed_restore_reports_both_errors_and_keeps_the_old_file(self):
        replace = os.replace
        calls = []

        def fail_after_first(staged, destination):
            calls.append(destination.name)
            if len(calls) == 1:
                return replace(staged, destination)
            raise OSError("publish refused" if len(calls) == 2 else "restore refused")

        with (patch.object(self.module, "binaries", return_value={}),
              patch.object(os, "replace", fail_after_first),
              self.assertRaisesRegex(ValueError, "publish refused.*restore refused") as caught):
            self.invoke("--output", str(self.dist))
        self.assertFalse(self.stdout.getvalue())
        self.assertEqual(calls, ["files.zip", "plan.zip", "files.zip"])
        self.assertEqual((self.dist / "plan.zip").read_bytes(), b"old-plan-zip")
        saved, = (p for p in self.dist.glob(".package-*/old") if p.read_bytes() == b"old-files-zip")
        self.assertIn(str(saved.parent), str(caught.exception))

    def test_full_zip_write_failure_preserves_previous_archive_and_removes_temporary(self):
        with self.assertRaisesRegex(OSError, "synthetic disk failure"):
            self.full_archive(failing=True)
        self.assert_untouched()
        self.assertEqual(sorted(path.name for path in self.dist.iterdir()), ["files.zip", "plan.zip"])

    def test_full_zip_validation_failure_preserves_previous_archive(self):
        with self.assertRaisesRegex(SystemExit, "failed ZIP validation"):
            self.full_archive(invalid=True)
        self.assert_untouched()
        self.assertEqual(sorted(path.name for path in self.dist.iterdir()), ["files.zip", "plan.zip"])

    def test_full_zip_success_publishes_complete_archive(self):
        self.assertTrue(self.full_archive())
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            self.assertIsNone(archive.testzip())
            self.assertEqual(archive.read("asset.txt"), b"plan asset\n")
        self.assert_untouched(selected_archive=False)

    def test_fresh_true_is_a_valid_selected_artifact(self):
        self.event["fresh"] = True
        self.invoke("--package", "plan", "--dev")
        self.assertEqual((self.package / "bin/plan").read_bytes(), self.binary.read_bytes())
        self.assert_untouched()

    def test_unrelated_artifacts_do_not_override_selected(self):
        other = copy.deepcopy(self.event)
        other["manifest_path"] = str(self.packages / "files/Cargo.toml")
        other["package_id"] = "path+file:///different#extension-files@0.1.0"
        other["executable"] = str(self.packages / "files/bin/files")
        self.invoke("--package", "plan", "--dev", events=[other, self.event, other, self.finished])
        self.assertEqual((self.package / "bin/plan").read_bytes(), self.binary.read_bytes())
        self.assert_untouched()

    def test_wrong_manifest_cannot_impersonate_same_named_bin(self):
        self.event["manifest_path"] = str(self.packages / "files/Cargo.toml")
        self.assert_selection_failure()

    def test_wrong_name_is_rejected(self):
        self.event["target"]["name"] = "files"
        self.assert_selection_failure()

    def test_wrong_target_kind_is_rejected(self):
        for kind in (["lib"], ["example"], ["test"], ["custom-build"], ["bin", "example"]):
            with self.subTest(kind=kind):
                self.event["target"]["kind"] = kind
                self.assert_selection_failure()

    def test_test_profile_is_rejected(self):
        self.event["profile"]["test"] = True
        self.assert_selection_failure()

    def test_missing_profile_test_identity_is_rejected(self):
        del self.event["profile"]["test"]
        self.assert_selection_failure()

    def test_missing_executable_is_rejected(self):
        self.event["executable"] = None
        self.assert_selection_failure()

    def test_nonexistent_executable_is_rejected(self):
        self.event["executable"] = str(self.binary.parent / "missing")
        self.assert_selection_failure()

    def test_executable_directory_is_rejected(self):
        self.event["executable"] = str(self.binary.parent)
        self.assert_selection_failure()

    def test_duplicate_report_of_the_same_executable_is_rejected(self):
        self.assert_selection_failure(events=[self.event, self.event, self.finished])

    def test_two_distinct_matching_outputs_are_rejected(self):
        other = copy.deepcopy(self.event)
        other_binary = self.binary.with_name("other-plan")
        other_binary.write_bytes(b"second artifact")
        other["executable"] = str(other_binary)
        self.assert_selection_failure(events=[self.event, other, self.finished])

    def test_artifact_after_build_finished_is_not_published(self):
        self.assert_selection_failure(events=[self.finished, self.event])

    def test_successful_json_does_not_override_nonzero_cargo_exit(self):
        self.assert_selection_failure(status=9)

    def test_failed_build_finished_is_rejected(self):
        self.finished["success"] = False
        self.assert_selection_failure()

    def test_numeric_truthy_build_finished_is_rejected(self):
        self.finished["success"] = 1
        self.assert_selection_failure()

    def test_failed_build_forwards_compiler_diagnostics(self):
        diagnostic = {"reason": "compiler-message", "message": {"rendered": "error: fixture compiler failure\n"}}
        self.assert_selection_failure(events=[diagnostic, self.event, self.finished], status=9)
        self.assertIn("error: fixture compiler failure\n", self.stderr.getvalue())

    def test_cargo_pipe_delivers_diagnostics_before_eof_with_exit_status_priority(self):
        diagnostic = {"reason": "compiler-message", "message": {"rendered": "first\n"}}
        late = dict(diagnostic, message={"rendered": "late\n"})
        stderr = io.StringIO()

        def pipe():
            yield json.dumps(diagnostic) + "\n"
            self.assertEqual(stderr.getvalue(), "first\n")
            yield "{malformed\n"
            yield json.dumps(late) + "\n"
            yield json.dumps(self.event) + "\n"
            yield json.dumps(self.finished)

        with (patch.object(subprocess, "Popen") as spawn,
              patch.object(subprocess, "run", side_effect=AssertionError("captured stdout")),
              redirect_stderr(stderr)):
            child = spawn.return_value.__enter__.return_value
            child.stdout = pipe()
            child.wait.return_value = 9
            with self.assertRaises(subprocess.CalledProcessError) as error:
                self.module.built_binaries([self.package], ["cargo", "build"])
        self.assertEqual(error.exception.returncode, 9)
        self.assertEqual(stderr.getvalue(), "first\nlate\n")
        spawn.assert_called_once_with(["cargo", "build"], cwd=self.root,
                                      stdout=subprocess.PIPE, encoding="utf-8")
        child.wait.assert_called_once_with()
        child.kill.assert_not_called()

    def test_malformed_json_fails_but_later_diagnostic_is_preserved(self):
        diagnostic = {"reason": "compiler-message", "message": {"rendered": "warning: fixture diagnostic\n"}}
        raw = "{malformed\n" + "\n".join(json.dumps(e) for e in (diagnostic, self.event, self.finished))
        self.assert_selection_failure(raw=raw)
        self.assertIn("warning: fixture diagnostic\n", self.stderr.getvalue())

    def test_cargo_ndjson_keeps_unicode_separators_inside_paths_and_diagnostics(self):
        self.binary = self.binary.rename(self.binary.with_name("target\u2028\u2029plan"))
        self.event["executable"] = str(self.binary)
        rendered = "warning: " + "x" * (192 * 1024) + "\u2028\u2029end\n"
        diagnostic = {"reason": "compiler-message", "message": {"rendered": rendered}}
        raw = "\r\n".join(json.dumps(event, ensure_ascii=False)
                          for event in (diagnostic, self.event, self.finished))
        self.invoke("--package", "plan", "--dev", raw=raw)
        self.assertEqual(self.stderr.getvalue(), rendered)
        self.assertEqual((self.package / "bin/plan").read_bytes(), self.binary.read_bytes())
        self.assert_untouched()

    def test_non_json_tool_log_does_not_break_valid_build(self):
        raw = "unstructured build-tool log\n" + "\n".join(json.dumps(e) for e in (self.event, self.finished))
        self.invoke("--package", "plan", "--dev", raw=raw)
        self.assertEqual((self.package / "bin/plan").read_bytes(), self.binary.read_bytes())
        self.assert_untouched()

    def test_missing_build_finished_is_rejected(self):
        self.assert_selection_failure(events=[self.event])

    def test_duplicate_build_finished_is_rejected(self):
        self.assert_selection_failure(events=[self.event, self.finished, self.finished])

    def test_missing_artifact_is_rejected(self):
        self.assert_selection_failure(events=[self.finished])

    def test_empty_cargo_stream_is_rejected(self):
        self.assert_selection_failure(events=[])

    def test_unknown_and_traversal_selection_fail_before_subprocess(self):
        for name in ("unknown", "../plan", ".", "", "plan/../files", "plan*", "[pf]*"):
            with self.subTest(name=name):
                self.calls.clear()
                with self.assertRaises((SystemExit, ValueError)):
                    self.invoke("--package", name, "--output", str(self.dist))
                self.assertEqual(self.calls, [])
                self.assert_untouched()

    def test_packaged_output_cannot_feed_back_into_its_source(self):
        nested = self.package / "generated"
        nested.mkdir()
        old = nested / "plan.zip"
        with zipfile.ZipFile(old, "w") as archive:
            archive.writestr("a.txt", "previous release")
        snapshot = self.snapshot(self.package)
        for flags in [
            ("--package", "plan", "--output", str(nested)),
            ("--output", str(nested)),
            ("--bundle", str(self.package / "bundle")),
        ]:
            with (self.subTest(flags=flags),
                  patch.object(self.module, "binaries", side_effect=AssertionError("built before checking destination")),
                  self.assertRaisesRegex(SystemExit, "inside a package source")):
                self.invoke(*flags)
            self.assertEqual(self.snapshot(self.package), snapshot)
            self.assertFalse((self.package / "bundle").exists())
        self.assertEqual(self.calls, [])
        old.unlink()
        nested.rmdir()
        sibling = self.packages / "files" / "local-output"
        for destination in (self.dist, sibling):
            self.invoke("--package", "plan", "--output", str(destination))
            with zipfile.ZipFile(destination / "plan.zip") as archive:
                self.assertIsNone(archive.testzip())
                self.assertEqual(archive.read("asset.txt"), b"plan asset\n")
        self.assertEqual(len(self.calls), 2)

    def test_full_publication_modes_are_mutually_exclusive_before_writes(self):
        release = self.root / "cached" / "release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            binary = release / name
            binary.write_bytes(f"replacement {name}".encode())
            binary.chmod(0o755)
        before = self.snapshot(self.packages)
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}):
            for n in range(3):
                bundle = self.root / f"requested-bundle-{n}"
                output = self.root / f"requested-zips-{n}"
                flags = [
                    ("--bundle", str(bundle), "--dev"),
                    ("--bundle", str(bundle), "--output", str(output)),
                    ("--dev", "--output", str(output)),
                ][n]
                with self.subTest(flags=flags):
                    try:
                        self.invoke("--no-build", *flags)
                    except SystemExit as error:
                        self.assertEqual(error.code, 2)
                        self.assertIn("not allowed with argument", self.stderr.getvalue())
                    else:
                        actual = (self.package / "bin/plan").read_bytes()
                        self.fail(f"reported success: source={actual!r}, bundle={bundle.exists()}, zip={output.exists()}")
                    self.assertEqual(self.snapshot(self.packages), before)
                    self.assertFalse(bundle.exists())
                    self.assertFalse(output.exists())
                    self.assert_untouched()

            valid = self.root / "ordinary-bundle"
            self.invoke("--no-build", "--bundle", str(valid))
        self.assertEqual((valid / "plan/bin/plan").read_bytes(), b"replacement plan")
        self.assertEqual(self.snapshot(self.packages), before)
        self.assertEqual(self.calls, [])

    def test_bundle_plus_selection_fails_before_subprocess(self):
        with self.assertRaises(SystemExit):
            self.invoke("--package", "plan", "--bundle", str(self.root / "bundle"))
        self.assertEqual(self.calls, [])
        self.assertFalse((self.root / "bundle").exists())

    def test_symlink_package_cannot_escape_packages(self):
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "extension.json").write_text('{"id":"escape","command":["bin/escape"]}')
        (self.packages / "escape").symlink_to(outside, target_is_directory=True)
        with self.assertRaises((SystemExit, ValueError)):
            self.invoke("--package", "escape", "--output", str(self.dist))
        self.assertEqual(self.calls, [])
        self.assert_untouched()

    def test_missing_license_preserves_previous_archive(self):
        (self.package / "LICENSE-GPL").unlink()
        self.assert_selection_failure()

    def test_dev_build_failure_preserves_previous_binary(self):
        self.assert_selection_failure(events=[self.event], dev=True)

    def test_invalid_command_cannot_escape_selected_package(self):
        for command in (["bin/../../escape"], ["/absolute/program"], [], ["bin/*"]):
            with self.subTest(command=command):
                self.calls.clear()
                (self.package / "extension.json").write_text(json.dumps({"id":"plan", "command":command}))
                with self.assertRaises((SystemExit, ValueError)):
                    self.invoke("--package", "plan", "--output", str(self.dist))
                self.assertEqual(self.calls, [])
                self.assert_untouched()

    def test_duplicate_selection_fails_before_subprocess(self):
        with self.assertRaises(SystemExit):
            self.invoke("--package", "plan", "--package", "files", "--output", str(self.dist))
        self.assertEqual(self.calls, [])
        self.assert_untouched()

    def test_dev_output_conflict_fails_before_subprocess(self):
        with self.assertRaises(SystemExit):
            self.invoke("--package", "plan", "--dev", "--output", str(self.dist))
        self.assertEqual(self.calls, [])
        self.assert_untouched()

    def test_dev_bin_directory_symlink_fails_before_subprocess(self):
        outside = self.root / "outside"
        (self.package / "bin").rename(outside)
        (self.package / "bin").symlink_to(outside, target_is_directory=True)
        with self.assertRaises(SystemExit):
            self.invoke("--package", "plan", "--dev")
        self.assertEqual(self.calls, [])
        self.assertEqual((outside / "plan").read_bytes(), b"old-plan")
        self.assert_untouched()

    def test_manifest_symlinks_fail_before_subprocess(self):
        for filename in ("Cargo.toml", "extension.json"):
            with self.subTest(filename=filename):
                target = self.root / f"outside-{filename}"
                original = self.package / filename
                original.rename(target)
                original.symlink_to(target)
                try:
                    with self.assertRaises(SystemExit):
                        self.invoke("--package", "plan", "--dev")
                    self.assertEqual(self.calls, [])
                finally:
                    original.unlink()
                    target.rename(original)

    def test_dev_does_not_publish_if_manifest_changes_while_staging(self):
        manifest = self.package / "extension.json"
        original = manifest.read_text()
        files = self.packages / "files"
        files_binary = self.binary.with_name("files")
        files_binary.write_bytes(b"new-files")
        files_binary.chmod(0o755)
        other = dict(self.event, manifest_path=str(files / "Cargo.toml"),
                     target={"kind": ["bin"], "name": "files"}, executable=str(files_binary))
        real_copy = self.module.shutil.copy2

        def copy_then_edit(source, destination, *args, **kwargs):
            result = real_copy(source, destination, *args, **kwargs)
            if Path(source) == self.binary:
                record = json.loads(original)
                record["command"] = ["bin/renamed"]
                manifest.write_text(json.dumps(record))
            return result

        for selected in (True, False):
            with self.subTest(selected=selected):
                manifest.write_text(original)
                flags = ["--package", "plan"] if selected else []
                events = [self.event, self.finished] if selected else [other, self.event, self.finished]
                with patch.object(self.module.shutil, "copy2", copy_then_edit):
                    with self.assertRaisesRegex(SystemExit, "plan: expected command bin/plan"):
                        self.invoke(*flags, "--dev", events=events)
                self.assert_untouched()
                self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
                for package in (files, self.package):
                    self.assertEqual(sorted(p.name for p in (package / "bin").iterdir()), [package.name])

    def test_dev_partial_copy_failure_preserves_old_binary(self):
        def partial_copy(source, destination, *args, **kwargs):
            Path(destination).write_bytes(b"partial output")
            raise OSError("injected copy failure")
        with patch.object(self.module.shutil, "copy2", partial_copy):
            with self.assertRaises(OSError):
                self.invoke("--package", "plan", "--dev")
        self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
        self.assertEqual(sorted(p.name for p in (self.package / "bin").iterdir()), ["plan"])
        self.assert_untouched()

    @unittest.skipUnless(os.name == "posix", "requires POSIX executable mode bits")
    def test_full_dev_refuses_nonexecutable_cached_worker_and_preserves_batch(self):
        release = self.root / "custom-cache/release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            binary = release / name
            binary.write_bytes(b"#!/bin/sh\nexit 0\n")
            binary.chmod(0o751 if name == "files" else 0o640)
        live = [self.packages / name / "bin" / name for name in ("files", "plan")]
        previous = [(p.read_bytes(), p.stat().st_mode, p.stat().st_ino) for p in live]
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}):
            with self.assertRaisesRegex(SystemExit, "plan: expected executable bin/plan"):
                self.invoke("--dev", "--no-build")
            self.assertEqual([(p.read_bytes(), p.stat().st_mode, p.stat().st_ino) for p in live], previous)
            (release / "plan").chmod(0o751)
            self.invoke("--dev", "--no-build")
        for worker in live:
            self.assertEqual(worker.read_bytes(), (release / worker.name).read_bytes())
            self.assertEqual(worker.stat().st_mode & 0o777, 0o751)
        self.assertFalse(self.calls)

    def test_full_dev_stages_all_copies_before_replacing_running_binaries(self):
        release = self.root / "custom-cache/release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            (release / name).write_bytes(b"updated")
            (release / name).chmod(0o755)
        copy = self.module.shutil.copy2

        def fail_second(source, destination):
            copy(source, destination)
            if source.name == "plan":
                raise OSError("failed second copy")

        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(release.parent)}):
            with patch.object(self.module.shutil, "copy2", fail_second), self.assertRaisesRegex(
                    OSError, "failed second copy"):
                self.invoke("--dev", "--no-build")
            self.assert_untouched()
            self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
            self.invoke("--dev", "--no-build")
            for name in ("files", "plan"):
                self.assertEqual((self.packages / name / "bin" / name).read_bytes(), b"updated")

    def test_zip_partial_write_failure_preserves_old_archive(self):
        original = zipfile.ZipFile.write
        def partial_write(archive, *args, **kwargs):
            original(archive, *args, **kwargs)
            raise OSError("injected ZIP failure")
        with patch.object(zipfile.ZipFile, "write", partial_write):
            with self.assertRaises(OSError):
                self.invoke("--package", "plan", "--output", str(self.dist))
        self.assert_untouched()
        self.assertEqual(sorted(p.name for p in self.dist.iterdir()), ["files.zip", "plan.zip"])

    @unittest.skipUnless(hasattr(os, "mkfifo"), "named pipes require POSIX")
    def test_selected_publication_does_not_replace_non_package_file(self):
        for options, destination in (
            (("--output", str(self.dist)), self.dist / "plan.zip"),
            (("--dev",), self.package / "bin/plan"),
        ):
            with self.subTest(options=options):
                destination.unlink()
                os.mkfifo(destination)
                previous = destination.lstat()
                with self.assertRaisesRegex(OSError, "Not a package file"):
                    self.invoke("--package", "plan", *options)
                self.assertTrue(stat.S_ISFIFO(destination.lstat().st_mode))
                self.assertTrue(os.path.samestat(previous, destination.lstat()))
                self.assertFalse(list(destination.parent.glob(".package-*")))
        self.assertEqual((self.dist / "files.zip").read_bytes(), b"old-files-zip")
        self.assertEqual(self.sibling_before, self.snapshot(self.packages / "files"))

    def test_failed_atomic_replace_preserves_old_outputs(self):
        for dev in (False, True):
            with self.subTest(dev=dev):
                with patch.object(os, "replace", side_effect=OSError("injected replace failure")):
                    with self.assertRaises(OSError):
                        self.invoke("--package", "plan", *(["--dev"] if dev else ["--output", str(self.dist)]))
                self.assert_untouched()
                self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
                self.assertEqual(sorted(p.name for p in self.dist.iterdir()), ["files.zip", "plan.zip"])
                self.assertEqual(sorted(p.name for p in (self.package / "bin").iterdir()), ["plan"])

    def test_source_archive_clamps_timestamps_beyond_zip_range(self):
        for timestamp, expected in [(0, (1980, 1, 1, 0, 0, 0)),
                                    (4733510400, (2107, 12, 31, 23, 59, 58))]:
            with self.subTest(timestamp=timestamp):
                os.utime(self.binary, (timestamp, timestamp))
                self.invoke("--package", "plan", "--output", str(self.dist))
                with zipfile.ZipFile(self.dist / "plan.zip") as archive:
                    info = archive.getinfo("bin/plan")
                    self.assertEqual(info.date_time, expected)
                    self.assertEqual(info.external_attr >> 16 & 0o777, 0o755)
                    self.assertEqual(archive.read(info), self.binary.read_bytes())
                    self.assertIsNone(archive.testzip())

    def test_source_archive_retains_binary_executable_mode(self):
        self.invoke("--package", "plan", "--output", str(self.dist))
        with zipfile.ZipFile(self.dist / "plan.zip") as archive:
            mode = archive.getinfo("bin/plan").external_attr >> 16
            self.assertEqual(mode & 0o111, 0o111)

    def test_zip_paths_stream_members_with_original_metadata(self):
        # Exercise both ZIP writers, including a followed license link and
        # nested/empty/Unicode assets. No whole-file Path.read_bytes is allowed
        # while the real packaging code runs; subprocesses remain fakes.
        license_source = self.root / "license-source"
        license_source.write_text("shared license fixture\n")
        license_path = self.package / "LICENSE-GPL"
        license_path.unlink()
        license_path.symlink_to(license_source)
        nested = self.package / "data/пустой файл.txt"
        nested.parent.mkdir()
        nested.write_bytes(b"")
        self.binary.write_bytes(b"streamed binary fixture\0" * 16384)
        self.binary.chmod(0o751)
        expected = {
            "LICENSE-GPL": license_source,
            "asset.txt": self.package / "asset.txt",
            "bin/plan": self.binary,
            "data/пустой файл.txt": nested,
            "extension.json": self.package / "extension.json",
        }
        for path in expected.values():
            os.utime(path, (1700000000, 1700000000))
        nested.chmod(0o640)
        # Build the previous writer's metadata as the compatibility oracle.
        # This tiny test oracle is outside the bounded-production-read guard.
        previous = io.BytesIO()
        with zipfile.ZipFile(previous, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, path in sorted(expected.items()):
                info = zipfile.ZipInfo.from_file(path, name)
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, path.read_bytes())
        previous.seek(0)
        metadata = ("filename", "date_time", "external_attr", "create_system",
                    "compress_type", "file_size", "CRC", "flag_bits")
        other = dict(self.event, manifest_path=str(self.packages / "files/Cargo.toml"),
                     target={"kind": ["bin"], "name": "files"},
                     executable=str(self.packages / "files/bin/files"))
        for selected in (True, False):
            with self.subTest(selected=selected):
                flags = ["--package", "plan"] if selected else []
                events = [self.event, self.finished] if selected else [self.event, other, self.finished]
                with patch.object(Path, "read_bytes", side_effect=AssertionError("whole-file read")):
                    self.invoke(*flags, "--output", str(self.dist), events=events)
                with zipfile.ZipFile(self.dist / "plan.zip") as archive, \
                     zipfile.ZipFile(previous) as old_archive:
                    self.assertEqual(archive.namelist(), old_archive.namelist())
                    self.assertIsNone(archive.testzip())
                    for name, path in expected.items():
                        self.assertEqual(archive.read(name), path.read_bytes())
                        actual, old = archive.getinfo(name), old_archive.getinfo(name)
                        for field in metadata:
                            self.assertEqual(getattr(actual, field), getattr(old, field), (name, field))
                previous.seek(0)

    def test_zip_paths_use_zip64_without_a_large_fixture(self):
        # Lower only the stdlib format threshold, not the fixture's claimed
        # size. Both real writers must round-trip a real ZIP64 member.
        self.binary.write_bytes(b"ZIP64 fixture\0" * 128)
        other = dict(self.event, manifest_path=str(self.packages / "files/Cargo.toml"),
                     target={"kind": ["bin"], "name": "files"},
                     executable=str(self.packages / "files/bin/files"))
        for selected in (True, False):
            with self.subTest(selected=selected):
                flags = ["--package", "plan"] if selected else []
                events = [self.event, self.finished] if selected else [self.event, other, self.finished]
                with patch.object(zipfile, "ZIP64_LIMIT", 64), \
                     patch.object(Path, "read_bytes", side_effect=AssertionError("whole-file read")):
                    self.invoke(*flags, "--output", str(self.dist), events=events)
                with zipfile.ZipFile(self.dist / "plan.zip") as archive:
                    info = archive.getinfo("bin/plan")
                    self.assertEqual(info.extract_version, 45)
                    self.assertEqual(info.file_size, self.binary.stat().st_size)
                    self.assertEqual(archive.read("bin/plan"), self.binary.read_bytes())
                    self.assertIsNone(archive.testzip())

    def test_default_mode_still_builds_all_once(self):
        target = self.root / "target"
        (target / "release").mkdir(parents=True)
        for name in ("plan", "files"):
            (target / "release" / name).write_bytes(b"stale default output")
        events = []
        for name in ("plan", "files"):
            binary = self.binary.parent / name
            binary.write_bytes(f"new default {name}".encode())
            binary.chmod(0o755)
            events.append(dict(self.event, manifest_path=str(self.packages / name / "Cargo.toml"),
                               target={"kind": ["bin"], "name": name}, executable=str(binary)))
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target)}):
            self.invoke("--output", str(self.dist), events=[*events, self.finished])
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.calls[0][0], ["cargo", "build", "--release", "--locked", "--quiet",
                                          "--message-format=json-render-diagnostics"])
        for name in ("plan", "files"):
            with zipfile.ZipFile(self.dist / f"{name}.zip") as archive:
                self.assertEqual(archive.read(f"bin/{name}"), f"new default {name}".encode())

    def test_split_build_follows_sdk_dependency_not_package_name(self):
        files = self.packages / "files"
        opt_out = {"name": "proteus-extension", "kind": None, "uses_default_features": False,
                   "features": [], "rename": "sdk"}
        records = [
            {"manifest_path": str(files / "Cargo.toml"),
             "dependencies": [opt_out, dict(opt_out, kind="dev", uses_default_features=True)]},
            {"manifest_path": str(self.package / "Cargo.toml"),
             "dependencies": [dict(opt_out, uses_default_features=True)]},
        ]
        with (patch.object(subprocess, "check_output", side_effect=lambda *a, **kw: json.dumps({"packages": records})),
              patch.object(self.module, "built_binaries", side_effect=lambda group, cmd: {p: p for p in group}) as cargo):
            self.assertEqual(list(self.module.binaries()), [files, self.package])
            self.assertEqual([call.args[1][6:] for call in cargo.call_args_list],
                             [["-p", "extension-files"], ["-p", "extension-plan"]])
            cargo.reset_mock()
            records[1]["dependencies"] = [dict(opt_out, features=["http-api"])]
            self.module.binaries()
            self.assertEqual(cargo.call_count, 2)
            cargo.reset_mock()
            records[1]["dependencies"] = [opt_out]
            self.module.binaries()
            cargo.assert_called_once()
            self.assertEqual(cargo.call_args.args[1][6:], ["-p", "extension-files", "-p", "extension-plan"])
            records.pop()
            with self.assertRaisesRegex(SystemExit, "plan: package not found"):
                self.module.binaries()
            cargo.assert_called_once()

    @unittest.skipUnless(os.name == "posix", "Unix worker permission bits")
    def test_nonexecutable_cached_worker_preserves_every_publication(self):
        cache = self.root / "release cache"
        release = cache / "release"
        release.mkdir(parents=True)
        for name in ("files", "plan"):
            binary = release / name
            binary.write_bytes(f"new {name}".encode())
            binary.chmod(0o751)
        bad = release / "plan"
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(cache), "CARGO_BUILD_TARGET": ""}):
            for mode in (0o644, 0o655):  # An installer runs as the copied file's owner.
                bundle = self.root / f"bundle-{mode:o}"
                bundle.mkdir()
                bad.chmod(mode)
                for flags in (("--output", str(self.dist)), ("--dev",), ("--bundle", str(bundle))):
                    with self.subTest(mode=oct(mode), flags=flags):
                        with self.assertRaisesRegex(SystemExit, "plan: expected executable bin/plan"):
                            self.invoke("--no-build", *flags)
                        self.assert_untouched()
                        self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")
                        self.assertFalse(list(bundle.iterdir()))
                        self.assertFalse(self.stdout.getvalue())
                        self.assertFalse(list(self.root.rglob(".package-*")))
            self.assertEqual(self.calls, [])
            bad.chmod(0o751)
            bundle = self.root / "recovered-bundle"
            self.invoke("--no-build", "--bundle", str(bundle))
            self.assertEqual((bundle / "plan/bin/plan").read_bytes(), b"new plan")
            self.assertEqual((bundle / "plan/bin/plan").stat().st_mode & 0o777, 0o751)
            self.assertEqual(self.calls, [])

    @unittest.skipUnless(os.name == "posix", "Unix worker permission bits")
    def test_selected_zip_rejects_a_nonexecutable_reported_worker(self):
        self.binary.chmod(0o644)
        with self.assertRaisesRegex(SystemExit, "plan: expected executable bin/plan"):
            self.invoke("--package", "plan", "--output", str(self.dist))
        self.assert_untouched()
        self.assertEqual(len(self.calls), 1)

    def test_full_dev_checks_command_shape_before_cargo_or_publication(self):
        path = self.package / "extension.json"
        good = json.loads(path.read_text(encoding="utf-8"))
        for invalid in ([], None, [42], ["bin/plan", 42], ["", "--flag"]):
            with self.subTest(invalid=invalid):
                path.write_text(json.dumps(dict(good, command=invalid)), encoding="utf-8")
                with self.assertRaisesRegex(SystemExit, "plan: command must be"):
                    self.invoke("--dev")
                self.assertFalse(self.calls)
                self.assert_untouched()
                self.assertEqual((self.package / "bin/plan").read_bytes(), b"old-plan")

    def test_no_build_reuses_complete_set_without_cargo(self):
        target = self.root / "relative cache/release"
        target.mkdir(parents=True)
        for name in ("plan", "files"):
            (target / name).write_bytes(f"cached {name}".encode())
            (target / name).chmod(0o755)
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": "relative cache", "CARGO_BUILD_TARGET": ""}):
            self.invoke("--no-build", "--output", str(self.dist))
        self.assertEqual(self.calls, [])
        for name in ("plan", "files"):
            with zipfile.ZipFile(self.dist / f"{name}.zip") as archive:
                self.assertEqual(archive.read(f"bin/{name}"), f"cached {name}".encode())

    def test_no_build_uses_explicit_cargo_target_without_host_fallback(self):
        cache = self.root / "relative cache"
        triple = "aarch64-unknown-linux-gnu"
        selected = cache / triple / "release"
        selected.mkdir(parents=True)
        host = cache / "release"
        host.mkdir()
        for name in ("plan", "files"):
            (host / name).write_bytes(f"stale host {name}".encode())
            (selected / name).write_bytes(f"requested target {name}".encode())
            (selected / name).chmod(0o755)
        with patch.dict(os.environ, {"CARGO_BUILD_TARGET": triple, "CARGO_TARGET_DIR": "relative cache"}):
            self.invoke("--no-build", "--output", str(self.dist))
            for name in ("plan", "files"):
                with zipfile.ZipFile(self.dist / f"{name}.zip") as archive:
                    self.assertEqual(archive.read(f"bin/{name}"), f"requested target {name}".encode())
            old_archives = self.snapshot(self.dist)
            (selected / "plan").unlink()
            with self.assertRaises(FileNotFoundError):
                self.invoke("--no-build", "--output", str(self.dist))
        self.assertEqual(self.snapshot(self.dist), old_archives)
        self.assertEqual(self.calls, [])

    def test_no_build_ambiguous_target_does_not_use_host_cache(self):
        host = self.root / "target/release"
        host.mkdir(parents=True)
        for name in ("plan", "files"):
            (host / name).write_bytes(f"stale host {name}".encode())
        for target in ("host-tuple", "targets/custom.json", "aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu"):
            with self.subTest(target=target), patch.dict(os.environ, {"CARGO_BUILD_TARGET": target}, clear=True):
                with self.assertRaisesRegex(SystemExit, "single explicit Cargo target"):
                    self.invoke("--no-build", "--output", str(self.dist))
        self.assert_untouched()
        self.assertEqual(self.calls, [])

    def test_selected_no_build_rejected_before_cargo_or_output(self):
        with self.assertRaises(SystemExit):
            self.invoke("--package", "plan", "--no-build", "--output", str(self.dist))
        self.assertEqual(self.calls, [])
        self.assert_untouched()


if __name__ == "__main__":
    unittest.main(verbosity=2)
