"""The synthetic backend must not depend on a real workspace or Git state."""
import importlib.util
import json
import queue
from pathlib import Path
import unittest
from types import SimpleNamespace
from urllib.request import urlopen

spec = importlib.util.spec_from_file_location("git_cache_probe", Path(__file__).with_name("bench.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


class SyntheticBackendTests(unittest.TestCase):
    def test_unique_hashes_and_full_short_requests_keep_the_same_synthetic_patch(self):
        server, thread, calls, patch = bench.backend(1024)
        try:
            origin = f"http://127.0.0.1:{server.server_port}"
            def get(path):
                with urlopen(origin + path, timeout=2) as response:
                    return json.load(response)
            first = get("/workspace/commit?hash=" + bench.full_hash(1))
            alias = get("/workspace/commit?hash=" + bench.full_hash(1)[:7])
            second = get("/workspace/commit?hash=" + bench.full_hash(2))
            self.assertEqual(first, alias)
            self.assertNotEqual(first["hash"], second["hash"])
            self.assertEqual(first["patch"], patch)
            self.assertEqual(first["patch"], second["patch"])
            diff = get("/workspace/commit/diff?hash=" + bench.full_hash(1) + "&path=synthetic.txt")
            self.assertEqual(diff["patch"], patch)
            self.assertEqual(get("/workspace/changes/refs"), {"refs_revision": "synthetic"})
            log = get("/workspace/log?all=true")
            self.assertEqual(log["head"], bench.full_hash(1))
            self.assertEqual(log["entries"][0]["short"], bench.full_hash(1)[:7])
            self.assertFalse(log["has_more"])
            self.assertEqual(calls["/workspace/commit"], 3)
            self.assertEqual(calls["/workspace/commit/diff"], 1)
            changes = get("/workspace/changes")
            self.assertEqual(changes["branch"], "synthetic")
            self.assertEqual(changes["entries"], [])
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)
        self.assertFalse(thread.is_alive())


class CurrentPreviewTests(unittest.TestCase):
    def test_waits_for_the_graph_command_and_actual_file_diff(self):
        pending = queue.Queue()
        context = {"context": "test", "session_dir": "/fixture"}
        hash_ = bench.full_hash(1)
        argument = f"Коммит {hash_[:7]}"
        frames = [
            dict(type="view", view="graph", root={"type": "loading"}),
            dict(type="view", view="graph", root={"type": "lanes"}),
            dict(type="open_document", view="unrelated", context="test",
                 argument=argument, preview=True),
            dict(type="open_document", view="graph", context="test",
                 argument=argument, preview=True),
            # A lagged aggregate has the same preview ID and file metadata.
            dict(type="view", view="preview", root={
                "type": "diff", "files": [{"path": "synthetic.txt"}]}),
            dict(type="view", view="preview", root={
                "type": "fill", "children": [
                    {"type": "diff", "files": [{"path": "synthetic.txt"}]},
                    {"type": "button", "action": "all_commit_files"},
                ]}),
        ]
        for frame in frames:
            pending.put((0, frame))
        sent, received = [], []
        process = SimpleNamespace(
            timeout=.1, reader_error=None, queue=pending,
            recorder=SimpleNamespace(sample=lambda: None),
            send=sent.append,
            event=lambda direction, frame: received.append(frame),
        )
        bench.current_preview(process, context, hash_, argument)
        self.assertEqual(received, frames)
        self.assertEqual(
            [(m["type"], m["view"], m.get("action")) for m in sent],
            [("render", "graph", None), ("action", "graph", "graph_log"),
             ("action", "graph", "detail_file"), ("render", "preview", None),
             ("action", "graph", "close_commit_details"), ("close", "graph", None)],
        )
        self.assertEqual(sent[3]["argument"], argument)


if __name__ == "__main__":
    unittest.main()
