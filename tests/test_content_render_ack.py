"""Real ordered NDJSON, including an optional unmodified protocol-1 SDK peer.

Discovery builds both current peers once in a locked release Cargo invocation.
Pass --candidate and --markdown to use prebuilt peers without invoking Cargo.
--legacy is the same fixture linked to the unmodified SDK.
"""
import argparse
import io
import json
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import unittest

from _wire_frames import read_frames

FEATURE = "surfaces.content.render_ack.v1"
BINARIES = {}
ROOT = Path(__file__).resolve().parents[1]


def build_peers():
    expected = {
        (ROOT / "sdk/Cargo.toml", "content-render-ack-fixture", ("example",)): "candidate",
        (ROOT / "packages/markdown-render/Cargo.toml", "markdown-render", ("bin",)): "markdown",
    }
    build = subprocess.run(
        ["cargo", "build", "--release", "--locked", "-p", "proteus-extension",
         "-p", "extension-markdown-render", "--example", "content-render-ack-fixture",
         "--bin", "markdown-render", "--message-format=json-render-diagnostics"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    )
    binaries = {}
    for line in build.stdout.split("\n"):
        if not line.lstrip().startswith("{"):
            continue
        event = json.loads(line)
        if event.get("reason") != "compiler-artifact" or not event.get("executable"):
            continue
        target = event["target"]
        name = expected.get((Path(event["manifest_path"]), target["name"], tuple(target["kind"])))
        if name is not None:
            path = Path(event["executable"])
            if name in binaries or not path.is_absolute() or not path.is_file():
                raise RuntimeError(f"invalid or duplicate Cargo executable for {name}: {path}")
            binaries[name] = path
    if len(binaries) != len(expected):
        raise RuntimeError(f"Cargo did not report both render-ack executables: {sorted(binaries)}")
    return binaries


class Peer:
    def __init__(self, binary, *args):
        self.process = subprocess.Popen([str(binary), *map(str, args)], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.lines = queue.Queue()
        self.reader = threading.Thread(target=self._read, args=(self.process.stdout,), daemon=True)
        self.reader.start()

    def _read(self, stream):
        read_frames(stream, self.lines)

    def send(self, message):
        self.process.stdin.write((json.dumps(message, ensure_ascii=False) + "\n").encode("utf-8"))
        self.process.stdin.flush()

    def receive(self):
        result = self.lines.get(timeout=10)
        if isinstance(result, OSError):
            raise AssertionError("extension stdout read failed") from result
        if isinstance(result, ValueError):
            raise AssertionError("extension emitted an invalid NDJSON frame") from result
        if result is None:
            raise AssertionError("extension closed stdout before the expected reply")
        return result

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.reader.join(timeout=5)
        if self.reader.is_alive():
            raise AssertionError("extension stdout did not reach EOF after shutdown")
        self.process.stdout.close()
        # A fixture can already have read its final expected reply when a
        # worker emits another completion. Check the drained queue as well.
        while not self.lines.empty():
            frame = self.lines.get_nowait()
            if isinstance(frame, dict) and frame.get("type") == "render_done":
                raise AssertionError(f"unread render_done: {frame.get('render_request_id')!r}")


class PeerReaderTests(unittest.TestCase):
    def test_valid_prefix_precedes_malformed_frame_and_eof(self):
        for invalid, cause in [(b"bad JSON", json.JSONDecodeError),
                               (b"\xff", UnicodeDecodeError), (b"null", ValueError)]:
            with self.subTest(cause=cause):
                peer = Peer.__new__(Peer)
                peer.lines = queue.Queue()
                peer._read(io.BytesIO(b'{"n":1}\n' + invalid + b"\n"))
                self.assertEqual(peer.receive(), {"n": 1})
                with self.assertRaisesRegex(AssertionError, "invalid NDJSON") as caught:
                    peer.receive()
                self.assertIsInstance(caught.exception.__cause__, cause)
                self.assertIsNone(peer.lines.get_nowait())

    def test_cleanup_rejects_a_duplicate_done_after_the_last_checked_frame(self):
        for extra_type in ["view", "render_done"]:
            with self.subTest(extra_type=extra_type), tempfile.TemporaryDirectory() as temp:
                script = Path(temp) / "fixture with spaces.py"
                script.write_text(
                    "import json, sys\n"
                    "reply = {'type':'render_done', 'render_request_id':'last-request'}\n"
                    "print(json.dumps(reply), flush=True)\n"
                    "sys.stdin.read()\n"
                    f"tail = reply if {extra_type!r} == 'render_done' else "
                    "{'type':'view', 'root':{'type':'text', 'text':'legacy'}}\n"
                    "print(json.dumps(tail), flush=True)\n",
                    encoding="utf-8",
                )
                peer = Peer(sys.executable, script)
                self.assertEqual(peer.receive()["render_request_id"], "last-request")
                if extra_type == "render_done":
                    with self.assertRaisesRegex(AssertionError, "unread render_done.*last-request"):
                        peer.close()
                else:
                    peer.close()
                self.assertEqual(peer.process.returncode, 0)


def hello(advertised):
    return {"type": "hello", "protocol": 1, "workspace": "/synthetic",
            "server": {"origin": "", "token": ""},
            "features": [FEATURE] if advertised else []}


def render(source, request=None, revision=7):
    message = {"type": "render", "context": "fixture", "view": "content:fixture",
               "surface": "content", "session_dir": "/synthetic-session",
               "content": {"language": "markdown", "source": source,
                           "context": {}, "source_revision": revision}}
    if request is not None:
        message["render_request_id"] = request
    return message


class RenderAckTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binaries = BINARIES or build_peers()

    def peer(self, name="candidate"):
        peer = Peer(self.binaries[name])
        self.addCleanup(peer.close)
        return peer

    def enabled(self, peer):
        peer.send(hello(True))
        self.assertEqual(peer.receive(), {"type": "capabilities", "features": [FEATURE]})
        peer.send({"type": "enable_content_render_ack", "nonce": "fifo"})
        self.assertEqual(peer.receive(), {"type": "content_render_ack_ready", "nonce": "fifo"})

    def test_new_sdk_with_old_desktop_has_only_legacy_roots(self):
        peer = self.peer()
        peer.send(hello(False))
        peer.send(render("many"))
        for _ in range(2):
            frame = peer.receive()
            self.assertEqual(frame["type"], "view")
            self.assertNotIn("content_render", frame)

    def test_old_sdk_with_new_desktop_ignores_unknown_feature_and_renders(self):
        if "legacy" not in self.binaries:
            self.skipTest("unmodified SDK fixture not provided")
        peer = self.peer("legacy")
        peer.send(hello(True))
        peer.send(render("many"))
        for _ in range(2):
            frame = peer.receive()
            self.assertEqual(frame["type"], "view")
            self.assertNotIn("content_render", frame)

    def test_fifo_upgrade_drains_all_legacy_roots_before_ready(self):
        peer = self.peer()
        # Queue all three frames before reading: Hello is not a request barrier.
        peer.send(hello(True))
        peer.send(render("many"))
        peer.send({"type": "enable_content_render_ack", "nonce": "fifo"})
        frames = [peer.receive() for _ in range(4)]
        self.assertEqual([frame["type"] for frame in frames],
                         ["capabilities", "view", "view", "content_render_ack_ready"])
        self.assertTrue(all("content_render" not in frame for frame in frames[1:3]))

    def test_zero_many_error_and_panic_complete_in_order_with_one_terminal(self):
        peer = self.peer()
        self.enabled(peer)
        for source, outcome, roots in [("none", "declined", 0), ("many", "complete", 2),
                                       ("error", "error", 1), ("panic", "error", 1)]:
            peer.send(render(source, request=source))
            frames = []
            while True:
                frame = peer.receive()
                frames.append(frame)
                if frame["type"] == "render_done":
                    break
            self.assertEqual(frames[-1]["render_request_id"], source)
            self.assertEqual(frames[-1]["outcome"], outcome)
            self.assertEqual(sum(frame["type"] == "view" for frame in frames), roots)
            for frame in frames[:-1]:
                self.assertEqual(frame["content_render"], {"request_id": source})
            self.assertEqual(frames[-1]["session_dir"], "/synthetic-session")

    def test_rehost_output_is_unsolicited_and_does_not_echo_the_prior_request(self):
        peer = self.peer()
        self.enabled(peer)
        peer.send(render("one", request="original"))
        self.assertEqual(peer.receive()["content_render"], {"request_id": "original"})
        self.assertEqual(peer.receive()["type"], "render_done")
        peer.send({"type": "rehost", "view": "content:fixture", "context": "fixture"})
        self.assertEqual(peer.receive()["content_render"], {"request_id": None})
        peer.send(render("one", request="next"))
        self.assertEqual(peer.receive()["content_render"], {"request_id": "next"})
        self.assertEqual(peer.receive()["render_request_id"], "next")

    def test_real_markdown_preserves_roots_in_both_modes_and_finishes_each_request(self):
        if "markdown" not in self.binaries:
            self.skipTest("Markdown binary not provided")
        old = self.peer("markdown")
        new = self.peer("markdown")
        old.send(hello(False))
        self.enabled(new)
        for revision, source in enumerate(["Привет **мир** 🧪", "Привет **мир** 🧪\n\n```rust\nfn main() {}\n```", "# Замена\n\n[link][r]\n\n[r]: https://example.invalid"], 1):
            old.send(render(source, revision=revision))
            new.send(render(source, request=str(revision), revision=revision))
            legacy = old.receive()
            modern = new.receive()
            self.assertEqual(legacy["type"], "view")
            self.assertEqual(legacy["root"], modern["root"])
            self.assertNotIn("content_render", legacy)
            self.assertEqual(modern["content_render"], {"request_id": str(revision)})
            done = new.receive()
            self.assertEqual(done["type"], "render_done")
            self.assertEqual(done["render_request_id"], str(revision))

    def test_real_markdown_keeps_nested_content_after_edit_and_view_reopen(self):
        if "markdown" not in self.binaries:
            self.skipTest("Markdown binary not provided")
        peer = self.peer("markdown")
        self.enabled(peer)
        fence = "\n\n```mermaid\nA --> B\n```\n\n"
        initial = "First" + fence + "Read [doc]\n\n[doc]: /old"
        edited = "я" * 900 + "\n\nSecond" + fence + "Read [doc]\n\n[doc]: /new"
        roots = []
        for request, source, revision in [("initial", initial, 1), ("edited", edited, 2),
                                          ("revisited", edited, 2), ("reopened", edited, 1)]:
            if request == "reopened":
                peer.send({"type": "close", "view": "content:fixture"})
            message = render(source, request=request, revision=revision)
            message["content"]["context"]["languages"] = ["mermaid"]
            peer.send(message)
            frame = peer.receive()
            self.assertEqual(frame["type"], "view")
            self.assertEqual(frame["source_revision"], revision)
            self.assertEqual(frame["content_render"], {"request_id": request})
            roots.append(frame["root"])
            done = peer.receive()
            self.assertEqual((done["type"], done["render_request_id"], done["outcome"]),
                             ("render_done", request, "complete"))

        diagram = {"type": "content", "id": "code-0", "language": "mermaid", "source": "A --> B\n"}
        for root, destination in zip(roots, ["/old", "/new", "/new", "/new"]):
            self.assertIn(diagram, root["children"])
            self.assertTrue(any(f'href="{destination}"' in child.get("html", "")
                                for child in root["children"]))
        self.assertEqual(roots[1], roots[2])
        self.assertEqual(roots[1], roots[3])

    def test_close_after_queued_render_and_reopen_keep_distinct_completions(self):
        peer = self.peer()
        self.enabled(peer)
        peer.send(render("many", request="closing"))
        peer.send({"type": "close", "view": "content:fixture"})
        peer.send(render("one", request="reopened"))
        frames = [peer.receive() for _ in range(5)]
        self.assertEqual([frame["type"] for frame in frames],
                         ["view", "view", "render_done", "view", "render_done"])
        self.assertEqual(frames[2]["render_request_id"], "closing")
        self.assertEqual(frames[4]["render_request_id"], "reopened")

    def test_bad_identity_fails_process_without_guessing_a_done(self):
        peer = self.peer()
        self.enabled(peer)
        peer.send(render("one"))
        self.assertEqual(peer.process.wait(timeout=5), 1)
        self.assertIsNone(peer.lines.get(timeout=5))

    def test_public_raw_send_keeps_working_for_old_and_new_hosts(self):
        peer = self.peer()
        self.enabled(peer)
        for source, kind, outcome in [("raw", "view", "complete"), ("raw-error", "content_error", "error")]:
            peer.send(render(source, request=source))
            frame = peer.receive()
            self.assertEqual(frame["type"], kind)
            self.assertEqual(frame["content_render"], {"request_id": source})
            done = peer.receive()
            self.assertEqual(done["type"], "render_done")
            self.assertEqual(done["outcome"], outcome)
        old = self.peer()
        old.send(hello(False))
        old.send(render("raw"))
        frame = old.receive()
        self.assertEqual(frame["type"], "view")
        self.assertNotIn("content_render", frame)
        old.send(render("one"))
        self.assertEqual(old.receive()["type"], "view")

    def test_negotiated_mode_keeps_unrelated_legacy_error_recovery(self):
        peer = self.peer()
        self.enabled(peer)
        # Missing context is a legacy non-Content envelope error. It must not
        # become fatal merely because this process negotiated Content acks.
        peer.send({"type": "render", "surface": "panel", "view": "panel"})
        peer.send(render("one", request="after-legacy-error"))
        self.assertEqual(peer.receive()["type"], "view")
        self.assertEqual(peer.receive()["render_request_id"], "after-legacy-error")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--legacy", type=Path)
    parser.add_argument("--markdown", type=Path)
    options, remaining = parser.parse_known_args()
    BINARIES.update({name: path.resolve() for name, path in vars(options).items() if path is not None})
    for path in BINARIES.values():
        if not path.is_file():
            parser.error(f"binary does not exist: {path}")
    unittest.main(argv=[__file__, *remaining])
