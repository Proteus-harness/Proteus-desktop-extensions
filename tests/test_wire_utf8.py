"""The smoke process and --wire capture use UTF-8, independent of Python's locale."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


WIRE = Path(__file__).with_name("wire.py")
TITLE = "Проверка 🧭"


class WireUtf8Tests(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.packages = Path(root.name)
        package = self.packages / "fixture"
        package.mkdir()
        self.manifest = package / "extension.json"
        # The stand-in talks the same JSONL as a real Rust worker and writes
        # explicit UTF-8 bytes even when the host interpreter uses ASCII.
        response = json.dumps(
            {"type": "view", "view": "panel", "root": {"type": "text", "text": TITLE}},
            ensure_ascii=False,
        ).encode("utf-8") + b"\n"
        script = (
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    if json.loads(line)['type'] == 'render':\n"
            f"        sys.stdout.buffer.write({response!r})\n"
            "        sys.stdout.buffer.flush()\n"
        )
        self.spec = {
            "id": "fixture",
            "protocol": 4,
            "command": [sys.executable, "-c", script],
            "surfaces": {"panel": {}},
        }
        self.environment = dict(
            os.environ, LC_ALL="C", PYTHONCOERCECLOCALE="0",
            PYTHONUTF8="0", PYTHONIOENCODING="ascii",
        )
        self.environment.pop("PROTEUS_TEST_EXTENSION_HELLO", None)

    def invoke(self, *flags):
        return subprocess.run(
            [sys.executable, str(WIRE), "--packages", str(self.packages), *flags],
            env=self.environment, capture_output=True, timeout=15,
        )

    def test_utf8_reply_counts_and_captures_in_ascii_locale(self):
        self.manifest.write_text(json.dumps(self.spec), encoding="utf-8")
        count = self.invoke()
        self.assertEqual(count.returncode, 0, count.stderr)
        self.assertEqual(count.stdout.splitlines(), [b"1 packages: 1 real protocol messages checked"])
        capture = self.invoke("--wire")
        self.assertEqual(capture.returncode, 0, capture.stderr)
        self.assertIn(TITLE.encode("utf-8"), capture.stdout)
        self.assertEqual(json.loads(capture.stdout)["root"]["text"], TITLE)

    def test_utf8_manifest_is_ready_in_ascii_locale(self):
        self.manifest.write_text(json.dumps(dict(self.spec, name=TITLE), ensure_ascii=False),
                                 encoding="utf-8")
        count = self.invoke()
        self.assertEqual(count.returncode, 0, count.stderr)
        self.assertEqual(count.stdout.splitlines(), [b"1 packages: 1 real protocol messages checked"])


if __name__ == "__main__":
    unittest.main()
