#!/usr/bin/env python3
"""Synthetic Git history retention probe. Ready package only; no Cargo or real Git.

One badge keeps its session alive while commit document previews are replaced.
All HTTP data is generated locally. Output roots are consumed then discarded;
only scalar samples and address-only protocol traces are retained by the driver.
"""
from __future__ import annotations

import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import queue
import threading
import time
from urllib.parse import parse_qs, urlsplit

EXTENSIONS = Path(__file__).resolve().parents[3]


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def full_hash(index):
    return f"{index:07x}" + "0" * 33


def backend(payload_bytes, commits=1):
    calls = Counter()
    lock = threading.Lock()
    # One shared immutable synthetic string, no growing server-side body cache.
    patch = "diff --git a/synthetic.txt b/synthetic.txt\n--- a/synthetic.txt\n+++ b/synthetic.txt\n@@ -1 +1 @@\n-previous\n+" + "x" * payload_bytes + "\n"

    def encode(data):
        return json.dumps(data).encode()

    # The fixture gives every commit the same per-file payload.
    file_diff = encode(dict(path="synthetic.txt", kind="text", patch=patch))
    log = encode(dict(head=full_hash(1), has_more=False, entries=[
        dict(hash=full_hash(index), short=full_hash(index)[:7], summary=f"Synthetic {index}",
             parents=[], refs=[], author="Synthetic", time=0)
        for index in range(1, commits + 1)
    ]))

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            path = urlsplit(self.path)
            query = parse_qs(path.query)
            with lock:
                calls[path.path] += 1
            if path.path == "/workspace/changes":
                body = encode(dict(repository=True, branch="synthetic", head=dict(short="0000001", summary="Synthetic"), entries=[], ahead=0, behind=0))
            elif path.path == "/workspace/commit":
                supplied = query["hash"][0]
                index = int(supplied[:7], 16)
                data = dict(hash=full_hash(index), short=full_hash(index)[:7], summary=f"Synthetic {index}", body="", author="Synthetic", email="synthetic@invalid", time=0, parents=[], patch=patch, files=[dict(path="synthetic.txt", status="modified", added=1, deleted=1)])
                body = encode(data)
            elif path.path == "/workspace/commit/diff":
                body = file_diff
            elif path.path == "/workspace/log":
                body = log
            elif path.path == "/workspace/changes/refs":
                body = encode({"refs_revision": "synthetic"})
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread, calls, patch


def wait_response(process, matches, label):
    deadline = time.monotonic() + process.timeout
    while time.monotonic() < deadline:
        process.recorder.sample()
        if process.reader_error:
            raise RuntimeError(process.reader_error)
        try:
            _, response = process.queue.get(timeout=.05)
        except queue.Empty:
            if process.child.poll() is not None:
                raise RuntimeError(f"Git exited {process.child.returncode}")
            continue
        process.event("receive", response)
        if matches(response):
            return  # Do not retain the root in the harness.
    raise RuntimeError(f"Timed out waiting for {label}")


def wait_view(process, view, kind="view", ready=lambda _: True):
    wait_response(process, lambda response:
                  response.get("type") == kind and response.get("view") == view
                  and ready(response.get("root", {})), f"{view}/{kind}")


def root_has(root, kind, ready=lambda _: True):
    return root.get("type") == kind and ready(root) or any(
        root_has(child, kind, ready) for child in root.get("children", [])
    )


def current_preview(process, context, hash_, argument):
    # The current worker accepts commit selection from a mounted Graph.
    # Follow the open_document command as Desktop does; neither graph
    # replies nor aggregate previews prove a per-file document was ready.
    process.send(dict(type="render", view="graph", surface="document",
                      argument="Граф коммитов", **context))
    wait_view(process, "graph", ready=lambda root: root_has(root, "lanes"))
    process.send(dict(type="action", view="graph", action="graph_log",
                      value=dict(id=hash_, event="select"), **context))
    process.send(dict(type="action", view="graph", action="detail_file",
                      value=dict(id="synthetic.txt", event="preview"), **context))
    wait_response(process, lambda response: response.get("type") == "open_document"
                  and response.get("view") == "graph"
                  and response.get("context") == context["context"]
                  and response.get("argument") == argument
                  and response.get("preview") is True, "graph file preview command")
    process.send(dict(type="render", view="preview", surface="document", argument=argument, **context))
    wait_view(process, "preview", ready=lambda root:
              root_has(root, "diff", lambda diff: any(
                  file.get("path") == "synthetic.txt" for file in diff.get("files", [])
              ))
              and root_has(root, "button", lambda button: button.get("action") == "all_commit_files"))
    process.send(dict(type="action", view="graph", action="close_commit_details", value=None, **context))
    process.send(dict(type="close", view="graph", **context))


def run(args):
    bench = load(EXTENSIONS / "experiments/native-renderers/bench.py", "git_probe_process")
    sampler_path = EXTENSIONS.parent / "Proteus-core/examples/performance/common/proc_sampler.py"
    module = bench.sampler(sampler_path)
    package, output = args.package.resolve(), args.output.resolve()
    manifest_path = package / "extension.json"
    manifest = json.loads(manifest_path.read_text())
    if manifest["id"] != "git":
        raise ValueError("Expected a ready Git package")
    protocol = bench.ready_protocol(manifest)
    command = [(package / manifest["command"][0]).resolve(), *manifest["command"][1:]]
    output.mkdir(parents=True, exist_ok=False)
    server, thread, calls, patch = backend(args.payload_kib * 1024, args.commits)
    report = dict(ok=False, protocol=protocol, measurement="Synthetic ready Git process only; loopback backend and driver excluded; warm OS cache; sampled peaks are not heap-live bytes", binary_sha256=bench.sha(command[0]), manifest_sha256=bench.sha(manifest_path), benchmark_sha256=bench.sha(__file__), process_helper_sha256=bench.sha(EXTENSIONS / "experiments/native-renderers/bench.py"), sampler_sha256=bench.sha(sampler_path), unique_commits=args.commits, patch_utf8_bytes=len(patch.encode()), points=[])
    process = None
    try:
        process = bench.Process(package, list(map(str, command)), output, module, args.timeout)
        process.send(dict(type="hello", protocol=protocol, features=manifest.get("required_features", []), server=dict(origin=f"http://127.0.0.1:{server.server_port}", token="synthetic-unused")))
        context = dict(context="git-probe", session_dir="/synthetic/git-session")
        process.send(dict(type="context", workspace="/synthetic/workspace", **context))
        process.send(dict(type="render", view="badge", surface="badge", **context))
        wait_view(process, "badge", "badge")
        report["baseline"] = process.idle("badge-only-baseline", args.idle)
        for index in range(1, args.commits + 1):
            hash_ = full_hash(index)
            argument = f"Коммит {hash_[:7]}"
            process.send(dict(type="render", view="preview", surface="document", argument=argument, **context))
            if protocol == 1:
                wait_view(process, "preview", ready=lambda root: root_has(root, "diff"))
                current_preview(process, context, hash_, argument)
            else:
                # Historical probe for the old protocol-4 worker.
                wait_view(process, "preview")
                process.send(dict(type="action", view="badge", action="open_commit", value=hash_, **context))
                wait_view(process, "preview")
                process.send(dict(type="action", view="badge", action="detail_file",
                                  value=dict(id="synthetic.txt", event="preview"), **context))
                wait_view(process, "preview")
            process.send(dict(type="close", view="preview", **context))
            # Ordered badge reply acts as a barrier after close.
            barrier = f"barrier-{index}"
            process.send(dict(type="render", view=barrier, surface="badge", **context))
            wait_view(process, barrier, "badge")
            process.send(dict(type="close", view=barrier, **context))
            if index % args.sample_every == 0 or index == args.commits:
                sample = process.idle(f"closed-previews-{index}", args.idle)
                report["points"].append(dict(commits=index, sample=sample, http_calls=dict(calls)))
        if protocol == 1 and calls["/workspace/commit/diff"] != args.commits:
            raise RuntimeError("each selected file must make one cold diff request")
        report["badge_only_after_previews"] = process.idle("badge-only-after-previews", args.idle)
        process.send(dict(type="close", view="badge", **context))
        process.send(dict(type="close_context", context="git-probe"))
        report["after_close_context"] = process.idle("after-close-context", args.idle)
        report["calls_before_reopen"] = dict(calls)
        # The package cache aliases full and short hashes, but the SDK's
        # short-lived HTTP cache keys the exact query. Use the cold full
        # alias for protocol 1 so a warm GET cannot mimic a retained owner.
        final_hash = full_hash(args.commits)
        reopen_hash = final_hash if protocol == 1 else final_hash[:7]
        reopened = dict(context="git-reopened", session_dir="/synthetic/git-session")
        process.send(dict(type="context", workspace="/synthetic/workspace", **reopened))
        process.send(dict(type="render", view="reopened", surface="document",
                          argument=f"Коммит {reopen_hash}", **reopened))
        if protocol == 1:
            wait_view(process, "reopened", ready=lambda root: root_has(root, "diff"))
        else:
            wait_view(process, "reopened")
        report["calls_after_reopen"] = dict(calls)
        if calls["/workspace/commit"] != report["calls_before_reopen"].get("/workspace/commit", 0) + 1:
            raise RuntimeError("close_context retained the old commit owner")
        report["reopen_new_commit_request"] = True
        process.send(dict(type="close", view="reopened", **reopened))
        process.send(dict(type="close_context", context="git-reopened"))
        process.finish()
        report.update(ok=True, http_calls=dict(calls))
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        if process is not None:
            process.cleanup()
            report["resources"] = process.tree.totals()
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
        (output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--commits", type=int, default=48)
    parser.add_argument("--payload-kib", type=int, default=384)
    parser.add_argument("--sample-every", type=int, default=8)
    parser.add_argument("--idle", type=float, default=.3)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    if not 1 <= args.commits <= 64 or not 1 <= args.payload_kib <= 512 or not 1 <= args.sample_every <= args.commits or not .1 <= args.idle <= 10 or not 1 <= args.timeout <= 120:
        parser.error("bounds: commits1..64; payload1..512KiB; sample-every1..commits; idle.1..10; timeout1..120")
    report = run(args)
    print(json.dumps(dict(ok=report["ok"], baseline_pss_kib=report["baseline"]["pss_kib"], badge_only_after_previews_pss_kib=report["badge_only_after_previews"]["pss_kib"], after_close_context_pss_kib=report["after_close_context"]["pss_kib"], calls=report["http_calls"])))


if __name__ == "__main__":
    main()
