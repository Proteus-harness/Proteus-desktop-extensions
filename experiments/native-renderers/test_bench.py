"""Exercise the benchmark against an inert ready executable; never build Cargo."""
import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("native_renderer_bench", ROOT / "bench.py")
BENCH = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BENCH)
FAKE = '''import hashlib, json, sys, time
if sys.argv[1] == 'no-read':
    time.sleep(10)
if sys.argv[1] == 'loud':
    sys.stderr.buffer.write(b'ordinary diagnostics\\n' * 40000)
    sys.stderr.buffer.flush()
for line in sys.stdin:
    msg = json.loads(line)
    if msg['type'] == 'render':
        if sys.argv[1] == 'hang':
            time.sleep(10)
        if sys.argv[1] == 'content-error' or sys.argv[1] == 'theme-error' and msg['content']['context']['theme']['foreground'] != '#eeeeee':
            print(json.dumps(dict(type='content_error', view=msg['view'], session_dir=msg['session_dir'],
                source_revision=msg['content']['source_revision'], error=msg['content']['source'])), flush=True)
            continue
        root = dict(type='svg', source='<svg xmlns="http://www.w3.org/2000/svg"><text>fixture</text></svg>')
        if sys.argv[1] in ('generic','generic-unicode'):
            content = msg['content']
            digest = hashlib.sha256(content['source'].encode()).hexdigest()
            root = dict(type='метка' if sys.argv[1] == 'generic-unicode' else 'text', text=content['language'] + ':' + digest + ':' + content['context']['theme']['foreground'])
        print(json.dumps(dict(type='view', view=msg['view'],
            session_dir=msg['session_dir'],
            source_revision=0 if sys.argv[1] == 'stale' else msg['content']['source_revision'],
            root=root)), flush=True)
if sys.argv[1] == 'eof-partial':
    print('{"type":"view"', end='', flush=True)
elif sys.argv[1] == 'eof-valid':
    print(json.dumps(dict(type='view', view='first', session_dir='/synthetic/one',
        source_revision=2, root=dict(type='svg', source='<svg xmlns="http://www.w3.org/2000/svg"/>'))), flush=True)
'''


class BenchmarkTests(unittest.TestCase):
    def fixture(self, folder, mode="ok"):
        package = folder / "package"
        package.mkdir()
        (package / "fake.py").write_text(FAKE)
        (package / "extension.json").write_text(json.dumps(dict(protocol=4, id="fixture", required_features=["fixture.required.v1"],
            command=[sys.executable, "fake.py", mode])))
        source = folder / "synthetic.mmd"
        source.write_text("flowchart LR\n A-->B\n")
        return argparse.Namespace(package=package, source=source, output=folder / "evidence",
            language="mermaid", root_type="svg", cycles=0, changed_source=None, repeats=2, idle=0.1, timeout=0.2,
            sampler=ROOT.parents[2] / "Proteus-core/examples/performance/common/proc_sampler.py")

    @unittest.skipUnless(sys.platform == "linux", "Linux address-space limit")
    def test_large_fixture_is_rejected_without_allocating_file_size(self):
        # An accidental selection of a large input must yield the configured
        # size diagnostic even on a memory-constrained verification runner.
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            big = Path(directory) / "large.mmd"
            with big.open("wb") as output:
                output.truncate(96 * 1024 * 1024)
            limit = ("import resource, runpy, sys; "
                     "resource.setrlimit(resource.RLIMIT_AS, (48 << 20, 48 << 20)); "
                     "sys.argv = sys.argv[1:]; runpy.run_path(sys.argv[0], run_name='__main__')")
            common = [sys.executable, "-B", "-c", limit, str(ROOT / "bench.py"),
                      "--package", str(args.package), "--output", str(args.output),
                      "--language", args.language, "--sampler", str(args.sampler)]
            for extra, error in [
                (["--source", str(big)], "synthetic source exceeds 256 KiB"),
                (["--source", str(args.source), "--cycles", "1", "--changed-source", str(big)],
                 "changed synthetic source exceeds 256 KiB"),
            ]:
                with self.subTest(extra=extra):
                    result = subprocess.run(common + extra, capture_output=True, text=True, timeout=5)
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(error, result.stderr)
                    self.assertFalse(args.output.exists())

    @unittest.skipUnless(sys.platform == "linux", "Linux address-space limit and ELF")
    def test_large_ready_executable_is_hashed_with_bounded_memory(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            wrapper = args.package / "large-worker"
            # A real executable with non-runtime padding, as can happen with
            # debug information. Linux maps only the original load segments.
            shutil.copy2("/bin/sh", wrapper)
            with wrapper.open("ab") as output:
                output.truncate(96 * 1024 * 1024)
            path = args.package / "extension.json"
            manifest = json.loads(path.read_text())
            manifest["command"] = ["./large-worker", "-c",
                                   'exec "$1" fake.py ok', "fake-wrapper", sys.executable]
            path.write_text(json.dumps(manifest))
            limit = ("import resource, runpy, sys; "
                     "resource.setrlimit(resource.RLIMIT_AS, (48 << 20, 48 << 20)); "
                     "sys.argv = sys.argv[1:]; runpy.run_path(sys.argv[0], run_name='__main__')")
            result = subprocess.run(
                [sys.executable, "-B", "-c", limit, str(ROOT / "bench.py"),
                 "--package", str(args.package), "--output", str(args.output),
                 "--source", str(args.source), "--language", args.language,
                 "--sampler", str(args.sampler), "--idle", "0.1", "--timeout", "2"],
                capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads((args.output / "report.json").read_text())
            self.assertTrue(report["ok"])
            with wrapper.open("rb") as executable:
                self.assertEqual(report["binary_sha256"],
                                 hashlib.file_digest(executable, "sha256").hexdigest())

    def test_large_windows_fixture_still_honors_normalized_limit(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            raw = b"\r\n" * BENCH.MAX_SOURCE_BYTES
            args.source.write_bytes(raw)
            report = BENCH.run(args)
            self.assertTrue(report["ok"])
            self.assertEqual(report["source_sha256"], hashlib.sha256(raw).hexdigest())
            self.assertEqual((args.output / "source.txt").stat().st_size, BENCH.MAX_SOURCE_BYTES)

    def test_utf8_evidence_and_manifest_under_ascii_locale(self):
        env = dict(os.environ, LC_ALL="C", PYTHONUTF8="0", PYTHONCOERCECLOCALE="0",
                   PYTHONIOENCODING="utf-8")
        for mode in ("generic-unicode", "content-error"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                args = self.fixture(Path(directory), mode)
                manifest = args.package / "extension.json"
                spec = json.loads(manifest.read_text(encoding="utf-8"))
                spec["description"] = "Схема"
                manifest.write_text(json.dumps(spec, ensure_ascii=False), encoding="utf-8")
                args.source.write_text("flowchart LR\n A[Схема]-->B\n", encoding="utf-8")
                result = subprocess.run(
                    [sys.executable, "-B", ROOT / "bench.py", "--package", args.package,
                     "--source", args.source, "--output", args.output, "--language", "mermaid",
                     "--sampler", args.sampler, "--root-type", "any", "--idle", "0.1", "--timeout", "0.3"],
                    env=env, capture_output=True, text=True, encoding="utf-8", timeout=5)
                self.assertEqual(result.returncode, 0 if mode == "generic-unicode" else 1, result.stderr)
                self.assertNotIn("Unicode", result.stderr)
                evidence = json.loads((args.output / "report.json").read_text(encoding="utf-8"))
                self.assertIs(evidence["ok"], mode == "generic-unicode")
                if mode == "generic-unicode":
                    self.assertEqual(evidence["first"]["root_type"], "метка")
                else:
                    self.assertEqual(evidence["error"], "content_error returned by renderer (details redacted)")

    @unittest.skipUnless(sys.platform == "linux", "needs /dev/full and Linux process sampler")
    def test_stderr_evidence_failure_drains_pipe_and_preserves_render_result(self):
        create = BENCH.Process.__init__
        for failure in ("open", "write"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as directory:
                args = self.fixture(Path(directory), "loud")
                args.timeout = 0.6
                def blocked_log(child, package, command, output, module, timeout):
                    path = output / "stderr.log"
                    if failure == "open":
                        path.mkdir()
                    else:
                        path.symlink_to("/dev/full")
                    create(child, package, command, output, module, timeout)
                with mock.patch.object(BENCH.Process, "__init__", blocked_log):
                    with self.assertRaisesRegex(RuntimeError, "stderr.log:"):
                        BENCH.run(args)
                report = json.loads((args.output / "report.json").read_text(encoding="utf-8"))
                self.assertFalse(report["ok"])
                self.assertEqual(report["first"]["root_type"], "svg")

    def test_eof_protocol_failure_cannot_pass_a_valid_render_run(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "eof-partial")
            with self.assertRaisesRegex(RuntimeError, "stdout: renderer stdout exceeds bounded JSONL budget"):
                BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            self.assertFalse(report["ok"])
            self.assertEqual(report["first"]["root_type"], "svg")
            root = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{root}").exists())

    def test_eof_valid_final_frame_does_not_fail_the_benchmark(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "eof-valid")
            report = BENCH.run(args)
            self.assertTrue(report["ok"])
            self.assertEqual(report["after_eof"]["process_count"], 0)

    def test_two_views_cache_eof_and_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            report = BENCH.run(args)
            self.assertTrue(report["ok"])
            self.assertEqual(len(report["cached"]), 2)
            self.assertEqual(report["after_eof"]["process_count"], 0)
            self.assertEqual(report["idle"]["process_count"], 1)
            self.assertTrue((args.output / "first-1.svg").is_file())
            trace = (args.output / "protocol.jsonl").read_text()
            self.assertNotIn("A-->B", trace)
            self.assertIn("fixture.required.v1", trace)
            self.assertEqual(json.loads((args.output / "report.json").read_text())["source_sha256"],
                             BENCH.sha(args.source))
            samples = [json.loads(line) for line in (args.output / "samples.jsonl").read_text().splitlines()]
            self.assertEqual(samples[-1]["type"], "summary")
            # Evidence must not overwrite a previous run.
            with self.assertRaises(FileExistsError):
                BENCH.run(args)

    def test_current_manifest_supplies_hello_and_report_protocol(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            manifest = args.package / "extension.json"
            manifest.write_text(json.dumps(dict(json.loads(manifest.read_text()), protocol=1)))
            report = BENCH.run(args)
            self.assertEqual(report["protocol"], 1)
            first = json.loads((args.output / "protocol.jsonl").read_text().splitlines()[0])
            self.assertEqual((first["message"]["type"], first["message"]["protocol"]), ("hello", 1))

    def test_sampled_javascript_survives_loss_of_executable_after_exit(self):
        process = BENCH.Process.__new__(BENCH.Process)
        process.javascript_processes = {}
        node = dict(pid=42, start_ticks=123, name="MainThread", exe="/usr/bin/node",
                    argv=["node", "not evidence"])
        process.recorder = mock.Mock()
        process.recorder.sample.side_effect = [
            {"processes": [node]},
            {"processes": [dict(node, exe="", argv=[])]},
            {"processes": []},
        ]
        for _ in range(3):
            process.sample()
        self.assertEqual(process.javascript_processes, {
            (42, 123): dict(pid=42, name="MainThread", exe="/usr/bin/node"),
        })

    def test_cycles_change_source_theme_and_close_views_before_contexts(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "generic")
            args.language, args.root_type, args.cycles = "markdown", "any", 2
            args.source.write_text("Synthetic markdown **fixture**")
            report = BENCH.run(args)
            self.assertEqual(len(report["cycles"]), 2)
            self.assertEqual(report["after_eof"]["process_count"], 0)
            self.assertNotIn("Synthetic markdown", json.dumps(report))
            trace = [json.loads(line) for line in (args.output / "protocol.jsonl").read_text().splitlines()]
            sent = [event["message"] for event in trace if event["direction"] == "send"]
            self.assertNotIn("Synthetic markdown", json.dumps(trace))
            for n, cycle in enumerate(report["cycles"]):
                first, second = f"cycle-{n}-first", f"cycle-{n}-second"
                left, right = f"cycle-{n}-left", f"cycle-{n}-right"
                renders = [msg for msg in sent if msg["type"] == "render" and msg["view"] == first]
                self.assertEqual(len(renders), args.repeats + 3)
                revisions = [msg["content"]["source_revision"] for msg in renders]
                self.assertEqual(revisions, sorted(set(revisions)))
                self.assertEqual(renders[-2]["content"]["context"]["theme"], BENCH.THEME)
                self.assertNotEqual(renders[-1]["content"]["context"]["theme"], BENCH.THEME)
                self.assertEqual(cycle["first"]["root_sha256"], cycle["cached"][0]["root_sha256"])
                self.assertNotEqual(cycle["source_changed"]["root_sha256"], cycle["first"]["root_sha256"])
                self.assertNotEqual(cycle["theme_changed"]["root_sha256"], cycle["source_changed"]["root_sha256"])
                self.assertGreater(cycle["theme_changed"]["source_revision"], cycle["source_changed"]["source_revision"])
                close_first = next(i for i, msg in enumerate(sent) if msg["type"] == "close" and msg["view"] == first)
                context_first = next(i for i, msg in enumerate(sent) if msg["type"] == "close_context" and msg["context"] == left)
                close_second = next(i for i, msg in enumerate(sent) if msg["type"] == "close" and msg["view"] == second)
                context_second = next(i for i, msg in enumerate(sent) if msg["type"] == "close_context" and msg["context"] == right)
                self.assertLess(close_first, context_first)
                self.assertLess(context_first, close_second)
                self.assertLess(close_second, context_second)
                root = args.output / cycle["first"]["saved_root"]
                self.assertEqual(json.loads(root.read_text())["type"], "text")
                self.assertEqual(BENCH.sha(root), cycle["first"]["root_sha256"])
                self.assertEqual(cycle["after_last_context_close"]["process_count"], 1)

    def test_json_wire_language_and_explicit_changed_source_are_supported(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "generic")
            args.language, args.root_type, args.cycles = "json", "any", 1
            args.source.write_text('{"type":"text","text":"first"}')
            args.changed_source = Path(directory) / "changed.json"
            args.changed_source.write_text('{"type":"text","text":"second"}')
            report = BENCH.run(args)
            self.assertEqual(report["wire_language"], "json-render")
            self.assertEqual(report["changed_source_sha256"], BENCH.sha(args.changed_source))
            self.assertEqual((args.output / "changed-source.txt").read_text(), args.changed_source.read_text())
            root = json.loads((args.output / report["first"]["saved_root"]).read_text())
            self.assertTrue(root["text"].startswith("json-render:"))

    def test_captured_sources_keep_original_bytes_when_fixture_is_replaced(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "generic")
            args.root_type, args.cycles = "any", 1
            args.repeats, args.idle = 0, 0
            args.changed_source = Path(directory) / "edited.mmd"
            fixtures = {
                args.source: ("First π\r\nSecond\rThird\n".encode(), b"replacement"),
                args.changed_source: ("Edit 🟢\r\nFourth\r".encode(), b"new edit"),
            }
            opened = dict.fromkeys(fixtures, 0)
            original_open = Path.open
            for path, (original, _) in fixtures.items():
                path.write_bytes(original)

            def replace(path, *values, **options):
                stream = original_open(path, *values, **options)
                if path in fixtures:
                    opened[path] += 1
                    if opened[path] == 1:
                        sibling = path.with_suffix(".new")
                        sibling.write_bytes(fixtures[path][1])
                        sibling.replace(path)
                return stream

            with mock.patch.object(Path, "open", replace):
                report = BENCH.run(args)
            self.assertEqual(list(opened.values()), [1, 1])
            for path, name, result in [
                (args.source, "source.txt", report["first"]),
                (args.changed_source, "changed-source.txt", report["cycles"][0]["source_changed"]),
            ]:
                raw = fixtures[path][0]
                cooked = raw.replace(b"\r\n", b"\n").replace(b"\r", b"\n")
                self.assertEqual((args.output / name).read_bytes(), cooked)
                cooked_sha256 = hashlib.sha256(cooked).hexdigest()
                self.assertEqual(result["source_sha256"], cooked_sha256)
                frame = json.loads((args.output / result["saved_root"]).read_bytes())
                self.assertEqual(frame["text"].split(":")[1], cooked_sha256)
                key = "source_sha256" if path == args.source else "changed_source_sha256"
                self.assertEqual(report[key], hashlib.sha256(raw).hexdigest())

    def test_svg_default_rejects_non_svg_and_cleans_up(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "generic")
            with self.assertRaisesRegex(RuntimeError, "SVG root"):
                BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            pid = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{pid}").exists())

    def test_saved_root_budget_is_bounded_and_failure_cleans_up(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            with mock.patch.object(BENCH, "MAX_SAVED_ROOT_BYTES", 1):
                with self.assertRaisesRegex(RuntimeError, "bounded byte budget"):
                    BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            pid = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{pid}").exists())
            self.assertFalse(list(args.output.glob("*.svg")))

    def test_content_errors_cannot_copy_source_into_trace_or_report(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "content-error")
            args.source.write_text("large-synthetic-source-marker" * 1000)
            with self.assertRaisesRegex(RuntimeError, "details redacted"):
                BENCH.run(args)
            for name in ("report.json", "protocol.jsonl"):
                self.assertNotIn("large-synthetic-source-marker", (args.output / name).read_text())

    def test_cycle_failure_after_source_update_reaps_the_process(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "theme-error")
            args.cycles = 2
            with self.assertRaisesRegex(RuntimeError, "details redacted"):
                BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            self.assertFalse(report["ok"])
            self.assertTrue(list(args.output.glob("*.svg")))
            pid = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{pid}").exists())

    def test_cycle_range_is_validated_before_starting_a_process(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            args.cycles = 101
            with mock.patch.object(BENCH, "Process") as process:
                with self.assertRaisesRegex(ValueError, "cycles must be"):
                    BENCH.run(args)
                process.assert_not_called()
            self.assertFalse(args.output.exists())

    def test_session_entries_are_scrubbed_without_mutating_the_message(self):
        import io
        process = BENCH.Process.__new__(BENCH.Process)
        process.trace = io.StringIO()
        entries = [{"text": "synthetic-heavy-transcript", "result": "large-result"}]
        snapshot = dict(type="session_snapshot", entries=entries)
        update = dict(type="session_update", update=dict(start=3, entries=entries))
        process.event("send", snapshot)
        process.event("send", update)
        rows = [json.loads(line)["message"] for line in process.trace.getvalue().splitlines()]
        self.assertEqual(rows[0]["entries"], dict(count=1, saved=False))
        self.assertEqual(rows[1]["update"]["entries"], dict(count=1, saved=False))
        self.assertEqual(rows[1]["update"]["start"], 3)
        self.assertNotIn("synthetic-heavy-transcript", process.trace.getvalue())
        self.assertIs(snapshot["entries"], entries)
        self.assertIs(update["update"]["entries"], entries)

    def test_stale_revision_fails_and_process_is_reaped(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "stale")
            with self.assertRaisesRegex(RuntimeError, "stale view"):
                BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            self.assertFalse(report["ok"])
            root = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{root}").exists())

    def test_render_deadline_uses_the_wire_receipt_time(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            process = BENCH.Process.__new__(BENCH.Process)
            process.started = 99.0
            process.timeout = 0.1
            process.reader_error = None
            process.saved_root_bytes = 0
            process.queue = mock.Mock()
            process.recorder = mock.Mock()
            process.send = mock.Mock()
            process.sample = mock.Mock()
            process.event = mock.Mock()
            response = dict(type="view", view="test", session_dir="/synthetic",
                            source_revision=1, root=dict(type="svg", source="<svg/>"))

            def render(received):
                process.queue.reset_mock()
                process.queue.get.return_value = (received, response)
                with mock.patch.object(BENCH.time, "monotonic", side_effect=[100., 100.095, 100.096]):
                    return process.render("left", "/synthetic", "test", "sample", "mermaid", 1, output)

            with self.assertRaisesRegex(RuntimeError, "timed out"):
                render(100.101)
            self.assertFalse(list(output.glob("*.svg")))
            self.assertEqual(process.saved_root_bytes, 0)
            self.assertAlmostEqual(render(100.099)["render_ms"], 99.)
            wait = process.queue.get.call_args.kwargs["timeout"]
            self.assertAlmostEqual(wait, 0.004)

    def test_timeout_fails_and_process_is_reaped(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "hang")
            with self.assertRaisesRegex(RuntimeError, "timed out"):
                BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            self.assertFalse(report["ok"])
            root = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{root}").exists())

    def test_versioned_node_classification_ignores_path_arguments(self):
        self.assertTrue(BENCH.javascript(dict(exe="/usr/bin/node-22", name="node")))
        self.assertFalse(BENCH.javascript(dict(exe="/bin/renderer", name="renderer",
                                              argv=["renderer", "/node/fixture"])))

    @unittest.skipUnless(sys.platform == "linux", "Linux renderer benchmark")
    def test_renderer_stdin_works_when_host_has_many_open_descriptors(self):
        import resource

        soft_limit, _ = resource.getrlimit(resource.RLIMIT_NOFILE)
        if soft_limit != resource.RLIM_INFINITY and soft_limit < 1050:
            self.skipTest("requires capacity for at least 1050 file descriptors")
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory))
            args.timeout = 2
            descriptors = []
            try:
                # Like a larger harness, keep other evidence files open while
                # running this standalone probe in the same Python process.
                while not descriptors or descriptors[-1] < 1030:
                    descriptors.append(os.open(os.devnull, os.O_RDONLY))
                report = BENCH.run(args)
            finally:
                for fd in descriptors:
                    os.close(fd)
            self.assertTrue(report["ok"])
            self.assertEqual(len(report["cached"]), args.repeats)

    def test_nonreading_process_cannot_block_large_request_forever(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "no-read")
            args.source.write_text("A" * 200_000)
            with self.assertRaisesRegex(RuntimeError, "stdin timed out"):
                BENCH.run(args)
            report = json.loads((args.output / "report.json").read_text())
            self.assertFalse(report["ok"])
            root = report["resources"]["per_process_vm_hwm_kib"][0]["pid"]
            self.assertFalse(Path(f"/proc/{root}").exists())

    def test_recorder_setup_failure_rolls_back_started_process(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "no-read")
            args.output.mkdir()
            module = BENCH.sampler(args.sampler)
            children = []
            real_popen = BENCH.subprocess.Popen

            def spawn(*values, **options):
                child = real_popen(*values, **options)
                children.append(child)
                return child

            with mock.patch.object(BENCH.subprocess, "Popen", side_effect=spawn), \
                 mock.patch.object(module, "Recorder", side_effect=OSError("injected recorder failure")):
                with self.assertRaisesRegex(OSError, "injected recorder failure"):
                    BENCH.Process(args.package, [sys.executable, "fake.py", "no-read"],
                                  args.output, module, args.timeout)
            self.assertEqual(len(children), 1)
            child = children[0]
            self.assertIsNotNone(child.returncode)
            self.assertFalse(Path(f"/proc/{child.pid}").exists())
            self.assertTrue(all(stream.closed for stream in (child.stdin, child.stdout, child.stderr)))

    def test_trace_setup_failure_also_closes_created_recorder(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self.fixture(Path(directory), "no-read")
            (args.output / "protocol.jsonl").mkdir(parents=True)
            module = BENCH.sampler(args.sampler)
            recorders = []
            real_recorder = module.Recorder

            def record(*values, **options):
                recorder = real_recorder(*values, **options)
                recorders.append(recorder)
                return recorder

            with mock.patch.object(module, "Recorder", side_effect=record):
                with self.assertRaises(IsADirectoryError):
                    BENCH.Process(args.package, [sys.executable, "fake.py", "no-read"],
                                  args.output, module, args.timeout)
            self.assertEqual(len(recorders), 1)
            self.assertTrue(recorders[0].file.closed)
            self.assertFalse(Path(f"/proc/{recorders[0].tree.root}").exists())


if __name__ == "__main__":
    unittest.main()
