"""Wire fixtures isolate preferences and expose compact tool-state input."""
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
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

    def package(self, failure=False, *, tail=None):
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
