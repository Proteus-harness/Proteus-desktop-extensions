"""Protocol exercise never starts an implicit Cargo/package build."""
import contextlib
import gc
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
import weakref

SPEC = importlib.util.spec_from_file_location("wire_readiness_candidate", Path(__file__).with_name("wire.py"))
wire = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(wire)


class ReadinessTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.packages = self.root / "packages"
        self.package = self.packages / "sample"
        self.package.mkdir(parents=True)
        (self.package / "extension.json").write_text(json.dumps({"command": ["bin/sample"]}))

    def test_exercise_fails_before_server_or_build_when_missing(self):
        with patch.object(wire.subprocess, "run") as build, patch.object(wire.http.server, "ThreadingHTTPServer") as server:
            with self.assertRaisesRegex(SystemExit, "missing executable.*--build"):
                wire.exercise(self.packages)
            build.assert_not_called()
            server.assert_not_called()

    def test_default_source_directory_does_not_trigger_build(self):
        # The old implementation built when packages == PACKAGES.
        with patch.object(wire, "PACKAGES", self.packages), patch.object(wire.subprocess, "run") as build:
            with self.assertRaisesRegex(SystemExit, "missing executable"):
                wire.exercise(self.packages)
            build.assert_not_called()

    @unittest.skipUnless(wire.os.name == "posix", "POSIX subprocess PATH search")
    def test_relative_and_empty_search_paths_are_checked_in_the_workers_cwd(self):
        command = "proteus-relative-path-fixture"
        (self.package / "extension.json").write_text(json.dumps({"id": "sample", "protocol": 1, "command": [command]}))
        for lookup in ("bin", ""):
            with self.subTest(path=lookup):
                launcher = self.package / lookup / command
                launcher.parent.mkdir(exist_ok=True)
                launcher.write_text("#!/bin/sh\nread hello; printf '%s\\n' '{\"type\":\"ready\"}'; /bin/cat >/dev/null\n")
                launcher.chmod(0o755)
                with patch.dict(wire.os.environ, {"PATH": lookup}):
                    ((package, manifest),) = wire.require_ready(self.packages)
                    child = wire.Process(package, "http://127.0.0.1:1", manifest=manifest)
                    try:
                        child.wait(lambda message: message.get("type") == "ready")
                    finally:
                        child.close()

    def test_ready_executable_and_execute_permission(self):
        binary = self.package / "bin/sample"
        binary.parent.mkdir()
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o644)
        with self.assertRaisesRegex(SystemExit, "missing executable"):
            wire.require_ready(self.packages)
        binary.chmod(0o755)
        wire.require_ready(self.packages)

    def test_stdout_read_failure_after_valid_reply_is_not_clean_eof(self):
        read_frames = wire.read_frames
        failure = OSError("fixture stdout read failed")

        def broken_reader(stream, inbox, capture):
            def broken_stream():
                yield next(stream)
                raise failure
            return read_frames(broken_stream(), inbox, capture)

        spec = {"id": "sample", "protocol": 1, "command": [
            sys.executable, "-c",
            'import sys; sys.stdin.readline(); print(\"{\\\"type\\\":\\\"ready\\\"}\", flush=True)',
        ]}
        for inspect_at_close in (False, True):
            with (self.subTest(inspect_at_close=inspect_at_close),
                patch.object(wire, "read_frames", broken_reader),
                patch.object(wire.threading, "excepthook"),
                patch.object(wire, "TEST_WIRE", self.root / "wire"),
            ):
                child = wire.Process(self.package, "http://127.0.0.1:1", manifest=spec)
                try:
                    child.wait(lambda message: message.get("type") == "ready")
                    check = child.close if inspect_at_close else lambda: child.wait(lambda _: False)
                    with self.assertRaisesRegex(AssertionError, "extension stdout read failed") as caught:
                        check()
                    self.assertIs(caught.exception.__cause__, failure)
                finally:
                    if not inspect_at_close:
                        child.close()

    def test_regular_and_preview_use_one_checked_manifest(self):
        manifest = self.package / "extension.json"
        fixture = self.package / "fixture.py"
        fixture.write_text("""import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message["type"] == "hello":
        reply = {"type": "fixture_hello", "protocol": message["protocol"],
                 "preview": not bool(message["server"]["token"])}
    elif message["type"] == "render":
        reply = {"type": "view", "view": message["view"], "session_dir": None,
                 "root": {"type": "text", "text": "synthetic preview"}}
    else:
        continue
    print(json.dumps(reply), flush=True)
""")
        manifest.write_text(json.dumps({
            "id": "sample", "protocol": 1, "command": [sys.executable, str(fixture)],
            "surfaces": {"preview": {}},
        }))
        reads = []
        read_text = Path.read_text

        def track(path, *args, **kwargs):
            if path == manifest:
                reads.append(path)
            return read_text(path, *args, **kwargs)

        with (patch.object(Path, "read_text", track),
              patch.object(wire, "TEST_WIRE", self.root / "wire"),
              patch.dict(wire.os.environ, {"HOME": str(self.root)}, clear=True),
              patch.object(wire.http.server, "ThreadingHTTPServer")):
            messages = wire.exercise(self.packages)

        self.assertEqual(messages, [
            {"type": "fixture_hello", "protocol": 1, "preview": False},
            {"type": "fixture_hello", "protocol": 1, "preview": True},
            {"type": "view", "view": "preview", "session_dir": None,
             "root": {"type": "text", "text": "synthetic preview"}},
        ])
        self.assertEqual(reads, [manifest])

        with (patch.object(wire, "TEST_WIRE", self.root / "wire"),
              patch.dict(wire.os.environ, {"HOME": str(self.root)}, clear=True),
              patch.object(wire.http.server, "ThreadingHTTPServer")):
            self.assertEqual(wire.exercise(self.packages, keep_wire=False), 3)

    def test_closed_process_capture_does_not_overlap_next_worker(self):
        fixture = self.root / "capture_fixture.py"
        fixture.write_text("""import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message["type"] == "hello":
        for i in range(8):
            print(json.dumps({"type": "fixture_frame", "index": i, "payload": "x" * 131072}), flush=True)
    if message["type"] == "render":
        print(json.dumps({"type": "view", "view": message["view"], "session_dir": None,
                          "root": {"type": "text", "text": "synthetic preview"}}), flush=True)
""", encoding="utf-8")
        sibling = self.packages / "second"
        sibling.mkdir()
        for package in (self.package, sibling):
            (package / "extension.json").write_text(json.dumps({
                "id": package.name, "protocol": 1, "command": [sys.executable, str(fixture)],
                "surfaces": {"preview": {}},
            }), encoding="utf-8")

        real_process = wire.Process
        refs, retained_payloads = [], []

        class ObservedProcess(real_process):
            def __init__(self, *args, **kwargs):
                if refs:
                    gc.collect()
                    previous = refs[-1]()
                    retained_payloads.append(sum(len(row.get("payload", ""))
                                                 for row in previous.wire) if previous else 0)
                super().__init__(*args, **kwargs)
                refs.append(weakref.ref(self))

        for keep_wire in (False, True):
            with self.subTest(keep_wire=keep_wire):
                refs.clear()
                retained_payloads.clear()
                with (patch.object(wire, "Process", ObservedProcess),
                      patch.object(wire, "TEST_WIRE", self.root / "wire"),
                      patch.object(wire.http.server, "ThreadingHTTPServer")):
                    result = wire.exercise(self.packages, keep_wire=keep_wire)
                if keep_wire:
                    self.assertEqual(len(result), 34)
                    self.assertEqual([row["index"] for row in result if row["type"] == "fixture_frame"],
                                     list(range(8)) * 4)
                else:
                    self.assertEqual(result, 34)
                self.assertEqual(len(refs), 4)
                self.assertEqual(retained_payloads, [0, 0, 0],
                                 "bytes reachable from the previously closed process")

    def test_cli_wire_without_build_is_read_only(self):
        with patch.object(wire, "exercise", return_value=[{"type": "fixture"}]) as exercise, patch.object(wire.subprocess, "run") as build, contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(wire.main(["--wire", "--packages", str(self.packages)]), 0)
            build.assert_not_called()
            exercise.assert_called_once_with(self.packages)
            self.assertEqual(json.loads(output.getvalue()), {"type": "fixture"})

    def test_cli_build_is_explicit_and_precedes_exercise(self):
        builder = self.root / "package.py"
        builder.write_text("# fake builder; never executed\n")
        events = []
        with patch.object(wire.subprocess, "run", side_effect=lambda *args, **kwargs: events.append("build")) as build, patch.object(wire, "exercise", side_effect=lambda *_, **options: events.append("exercise") or 0), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(wire.main(["--build", "--packages", str(self.packages)]), 0)
            self.assertEqual(events, ["build", "exercise"])
            self.assertEqual(build.call_args.args[0], [wire.sys.executable, str(builder), "--dev"])


if __name__ == "__main__":
    unittest.main()
