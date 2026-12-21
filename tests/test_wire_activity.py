"""Wire fixtures isolate preferences and expose compact tool-state input."""
import importlib.util
import json
import os
import queue
from pathlib import Path
import sys
import tempfile
import threading
import unittest
import urllib.request
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("wire_activity_candidate", Path(__file__).with_name("wire.py"))
wire = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(wire)


class ActivityWireFixtureTests(unittest.TestCase):
    def setUp(self):
        wire.TEST_WIRE.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(prefix="unit-", dir=wire.TEST_WIRE)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.enterContext(patch.dict(os.environ, {}))
        os.environ.pop("PROTEUS_TEST_EXTENSION_HELLO", None)

    def package(self, failure=False, *, tail=None, loud=False, eof_wait=False):
        package = self.root / "fixture"
        package.mkdir(exist_ok=True)
        program = """
import json, os, pathlib, sys
hello = json.loads(sys.stdin.readline())
root = pathlib.Path(os.environ['XDG_CONFIG_HOME'])
(root / 'synthetic-setting.json').write_text('{"fixture":true}')
print(json.dumps({'type':'fixture', 'config':str(root), 'hello':hello}), flush=True)
for line in sys.stdin:
    pass
"""
        if tail is not None:
            program = program.replace("    pass\n", f"""
    if json.loads(line).get("type") == "fixture_tail":
        sys.stdout.buffer.write({tail!r})
        sys.stdout.buffer.flush()
        break
""")
        if loud:
            program = program.replace("print(json.dumps", """
sys.stderr.write('synthetic verbose startup\\n' + 'ordinary diagnostic line\\n' * 12_000)
sys.stderr.flush()
print(json.dumps""")
        if eof_wait:
            program = program.replace("    pass\n", """
    if json.loads(line).get("type") == "finish_stdout":
        os.close(sys.stdout.fileno())
        sys.stderr.write('synthetic after stdout EOF\\n')
        sys.stderr.flush()
        sys.stdin.readline()
        break
""")
        if failure:
            program += "sys.stderr.write('synthetic failure')\n"
        (package / "extension.json").write_text(json.dumps({
            "protocol":1, "id":"wire-fixture", "command":[sys.executable, "-c", program], "surfaces":{},
            "required_features":["session.tool_state.v1", "manifest.dependencies.tools.v1"],
        }))
        return package

    def test_process_preferences_are_private_and_removed_on_close(self):
        real = self.root / "existing-user-config"
        real.mkdir()
        marker = real / "do-not-change.json"
        marker.write_text('{"existing":true}')
        with patch.dict(os.environ, {"XDG_CONFIG_HOME":str(real)}):
            process = wire.Process(self.package(), "http://fixture.invalid")
            try:
                response = process.wait(lambda message: message["type"] == "fixture")
                isolated = Path(response["config"])
                self.assertEqual(isolated.parent, wire.TEST_WIRE)
                self.assertNotEqual(isolated, real)
                self.assertTrue((isolated / "synthetic-setting.json").is_file())
                self.assertIn("session.tool_state.v1", response["hello"]["features"])
                self.assertIn("manifest.dependencies.tools.v1", response["hello"]["features"])
            finally:
                process.close()
        self.assertFalse(isolated.exists())
        self.assertEqual(list(real.iterdir()), [marker])
        self.assertEqual(marker.read_text(), '{"existing":true}')

    def test_process_receives_exact_host_hello_when_provided(self):
        features = ["session.tool_state.v1", "host.test-feature", "manifest.dependencies.tools.v1"]
        supplied = json.dumps({"protocol": 1, "features": features})
        with patch.dict(os.environ, {"PROTEUS_TEST_EXTENSION_HELLO": supplied}):
            process = wire.Process(self.package(), "http://fixture.invalid")
            try:
                response = process.wait(lambda message: message["type"] == "fixture")
                self.assertEqual(response["hello"]["protocol"], 1)
                self.assertEqual(response["hello"]["features"], features)
            finally:
                process.close()

    def test_inconsistent_host_is_rejected_before_launch(self):
        for host, error in [
            ({"protocol": 1, "features": []}, "did not advertise"),
            ({"protocol": 4, "features": []}, "does not match manifest"),
            ({"protocol": 1, "features": "not-an-array"}, "Invalid PROTEUS_TEST_EXTENSION_HELLO"),
        ]:
            with self.subTest(host=host), patch.object(wire.subprocess, "Popen") as launch:
                with patch.dict(os.environ, {"PROTEUS_TEST_EXTENSION_HELLO": json.dumps(host)}):
                    with self.assertRaisesRegex(ValueError, error):
                        wire.Process(self.package(), "")
                launch.assert_not_called()

    def test_failed_process_close_still_removes_preferences(self):
        process = wire.Process(self.package(failure=True), "", preview=True)
        response = process.wait(lambda message: message["type"] == "fixture")
        isolated = Path(response["config"])
        self.assertEqual(response["hello"]["server"]["token"], "")
        self.assertEqual(response["hello"]["workspace"], "")
        with self.assertRaisesRegex(AssertionError, "synthetic failure"):
            process.close()
        self.assertFalse(isolated.exists())

    def test_failed_startup_write_reaps_worker_and_removes_private_fixture(self):
        real_send = wire.Process.send
        for after_hello in [False, True]:
            with self.subTest(after_hello=after_hello):
                package = self.package()
                manifest = json.loads((package / "extension.json").read_text())
                target = "context" if after_hello else "hello"
                if after_hello:
                    manifest["required_features"].append("preferences.visual.v1")
                setup = "sys.stdin.readline()" if after_hello else "pass"
                manifest["command"] = [sys.executable, "-c", f"""
import os, sys, time
{setup}
os.close(sys.stdin.fileno())
print("fixture declined startup input", file=sys.stderr, flush=True)
print('{{"type":"startup_declined"}}', flush=True)
time.sleep(20)
"""]
                captured = []

                def send_at_closed_pipe(worker, message):
                    if message["type"] == target:
                        captured.append(worker)
                        marker = worker.messages.get(timeout=2)
                        self.assertEqual(marker["type"], "startup_declined")
                    return real_send(worker, message)

                try:
                    with patch.object(wire.Process, "send", send_at_closed_pipe):
                        with self.assertRaises(BrokenPipeError) as caught:
                            wire.Process(package, "", manifest=manifest)
                    self.assertEqual(len(captured), 1)
                    worker = captured[0]
                    self.assertIsNotNone(worker.process.poll(), "startup left a live worker")
                    self.assertFalse(worker.config_home.exists())
                    self.assertTrue(all(stream.closed for stream in (
                        worker.process.stdin, worker.process.stdout, worker.process.stderr
                    )))
                    self.assertFalse(worker.reader.is_alive())
                    self.assertFalse(worker.stderr_preview.thread.is_alive())
                    self.assertIn(
                        "fixture declined startup input",
                        " ".join(caught.exception.__notes__),
                    )
                finally:
                    # The old implementation fails the assertions but never
                    # leaves a live child behind in the test runner.
                    for worker in captured:
                        if worker.process.poll() is None:
                            worker.process.kill()
                            try:
                                worker.close()
                            except (BrokenPipeError, AssertionError):
                                pass

    def test_verbose_stderr_does_not_block_the_wire_or_hide_failed_smoke(self):
        process = wire.Process(self.package(loud=True), "", preview=True)
        try:
            frame = process.messages.get(timeout=1.5)
        except queue.Empty:
            process.process.kill()
            raise
        finally:
            with self.assertRaisesRegex(AssertionError, "synthetic verbose startup") as caught:
                process.close()
        self.assertEqual(frame["type"], "fixture")
        diagnostic = str(caught.exception)
        self.assertIn("[stderr truncated]", diagnostic)
        self.assertLess(len(diagnostic.encode()), 70 * 1024)
        self.assertFalse(process.config_home.exists())

    def test_stdout_eof_does_not_wait_for_a_running_child_to_close_stderr(self):
        process = wire.Process(self.package(eof_wait=True), "", preview=True)
        completed = queue.Queue()
        def wait_for_reply():
            try:
                process.wait(lambda frame: frame["type"] == "unreachable")
            except Exception as error:
                completed.put(error)

        try:
            process.wait(lambda frame: frame["type"] == "fixture")
            process.send({"type": "finish_stdout"})
            waiter = threading.Thread(target=wait_for_reply, daemon=True)
            waiter.start()
            error = completed.get(timeout=1.5)
            self.assertIsInstance(error, AssertionError)
            self.assertIn("Extension exited", str(error))
            self.assertIsNone(process.process.poll())
        finally:
            process.send({"type": "quit"})
            with self.assertRaisesRegex(AssertionError, "synthetic after stdout EOF"):
                process.close()
        self.assertFalse(process.config_home.exists())

    @unittest.skipUnless(os.name == "posix", "the bounded reader owns POSIX pipes")
    def test_verbose_stderr_does_not_block_peer_shutdown(self):
        package = self.package(failure=True)
        manifest_file = package / "extension.json"
        manifest = json.loads(manifest_file.read_text())
        manifest["command"][2] += "sys.stderr.write('x' * (1 << 20))\n"
        manifest_file.write_text(json.dumps(manifest))
        process = wire.Process(package, "", preview=True)
        wait = process.process.wait
        try:
            process.wait(lambda message: message["type"] == "fixture")
        finally:
            def bounded_wait(timeout):
                return wait(2 if timeout == 10 else timeout)
            with patch.object(process.process, "wait", side_effect=bounded_wait):
                with self.assertRaisesRegex(AssertionError, "synthetic failure") as caught:
                    process.close()
        self.assertIn("[stderr truncated]", str(caught.exception))
        self.assertLess(len(str(caught.exception)), 8300)
        self.assertEqual(process.process.returncode, 0)
        self.assertFalse(process.config_home.exists())

    @unittest.skipUnless(os.name == "posix", "the bounded reader owns POSIX pipes")
    def test_stderr_reader_releases_pipe_without_writer_eof(self):
        read_end, write_end = os.pipe()
        self.addCleanup(os.close, write_end)
        with os.fdopen(read_end, "r", encoding="utf-8") as stream:
            preview = wire._StderrPreview(stream)
            try:
                os.write(write_end, b"pending diagnostic")
            finally:
                preview.finish()
            self.assertEqual(preview.excerpt(), "pending diagnostic")
            self.assertFalse(preview.thread.is_alive())
            self.assertTrue(stream.closed)

    def test_close_rejects_malformed_wire_after_the_expected_prefix(self):
        for tail, cause in [(b"\n", json.JSONDecodeError),
                            (b"not-json\n", json.JSONDecodeError),
                            (b"null\n", ValueError), (b"[1]\n", ValueError),
                            (b"42\n", ValueError), (b"\xff\n", UnicodeDecodeError)]:
            with self.subTest(tail=tail):
                process = wire.Process(self.package(tail=tail), "", preview=True)
                try:
                    frame = process.wait(lambda message: message["type"] == "fixture")
                    process.send({"type": "fixture_tail"})
                finally:
                    with self.assertRaisesRegex(AssertionError, "invalid NDJSON") as caught:
                        process.close()
                self.assertIsInstance(caught.exception.__cause__, cause)
                self.assertEqual(process.wire, [frame])
                self.assertFalse(process.config_home.exists())

    def test_wait_reports_malformed_wire_once_after_the_expected_prefix(self):
        process = wire.Process(self.package(tail=b"null\n"), "", preview=True)
        try:
            process.wait(lambda message: message["type"] == "fixture")
            process.send({"type": "fixture_tail"})
            with self.assertRaisesRegex(AssertionError, "invalid NDJSON") as caught:
                process.wait(lambda message: message["type"] == "never")
            self.assertIsInstance(caught.exception.__cause__, ValueError)
        finally:
            process.close()

    def test_process_failure_keeps_precedence_over_malformed_wire(self):
        process = wire.Process(self.package(failure=True, tail=b"null\n"), "", preview=True)
        try:
            process.wait(lambda message: message["type"] == "fixture")
            process.send({"type": "fixture_tail"})
        finally:
            with self.assertRaisesRegex(AssertionError, "synthetic failure"):
                process.close()

    def test_api_compact_tool_fixture_has_explicit_revision_and_exact_name(self):
        reads, queries = len(wire.READS), len(wire.TOOL_QUERIES)
        with wire.api_server() as server:
            server.tool_state = wire.historical_tool_state()
            query = wire.urllib.parse.urlencode({"session_dir":"/synthetic chat", "name":"update_plan"})
            request = urllib.request.Request(
                f"http://127.0.0.1:{server.server_port}/history/tool-state?{query}",
                headers={"Authorization":"Bearer fixture"},
            )
            with urllib.request.urlopen(request) as response:
                payload = json.load(response)
            self.assertIsInstance(payload["revision"], str)
            self.assertEqual(payload["tool"]["name"], "update_plan")
            self.assertEqual(set(payload["tool"]), {"call_id", "name", "status", "args", "effective_args"})
        self.assertEqual(wire.READS[reads:], [("/history/tool-state", "/synthetic chat")])
        self.assertEqual(wire.TOOL_QUERIES[queries:], [("update_plan", "/synthetic chat")])


if __name__ == "__main__":
    unittest.main()
