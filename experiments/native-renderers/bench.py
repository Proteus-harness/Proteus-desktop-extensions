#!/usr/bin/env python3
"""Protocol-4 smoke and Linux memory probe of a READY renderer package.

No Cargo, GUI or backend is started. Inputs must be synthetic: the source and
returned roots are saved in the new output directory. Example:
  python3 experiments/native-renderers/bench.py --package /path/to/package \
    --source diagram.mmd --language mermaid --output /path/to/new-evidence
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import queue
import select
import shutil
import signal
import subprocess
import threading
import time


THEME = dict(foreground="#eeeeee", background="#111111", muted="#999999",
             border="#555555", accent="#99aaff", danger="#ff9999",
             surface="#222222", surface_alt="#333333",
             font_family="sans-serif", font_family_mono="monospace", radius=8, radius_lg=16)
MAX_LINE = 8 * 1024 * 1024
MAX_SAVED_ROOT_BYTES = 64 * 1024 * 1024
MAX_SOURCE_BYTES = 256 * 1024


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def read_fixture(path, limit, diagnostic):
    with path.open("rb") as fixture:
        data = fixture.read(limit + 1)
    if len(data) > limit:
        raise ValueError(diagnostic)
    return data


def source_text(raw):
    # Match Path.read_text(..., encoding="utf-8") universal newlines.
    return raw.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")


def sampler(path):
    spec = importlib.util.spec_from_file_location("renderer_proc_sampler", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def javascript(row):
    # Versioned Fedora executables (node-22) still have comm=node. Only the
    # executable basename / comm are considered, never arbitrary argv text.
    names = {Path(row.get("exe", "")).name.lower(), row.get("name", "").lower()}
    return any(name in {"node", "nodejs", "bun", "deno", "qjs", "quickjs", "js"}
               or (name.startswith("node-") and name[5:].replace(".", "").isdigit())
               for name in names)


class Process:
    def __init__(self, package, command, output, module, timeout):
        self.started = time.monotonic()
        self.module = module
        self.tree = self.recorder = self.trace = None
        self.readers = []
        self.javascript_processes = {}
        self.saved_root_bytes = 0
        self.child = subprocess.Popen(command, cwd=package, stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                      start_new_session=True)
        try:
            self.tree = module.Tree(self.child.pid, root_group="extensions",
                                    classifier=lambda _: "extensions")
            self.recorder = module.Recorder(self.tree, output / "samples.jsonl")
            self.trace = (output / "protocol.jsonl").open("w", encoding="utf-8")
            self.queue = queue.Queue(maxsize=32)
            self.timeout = timeout
            self.stdout_reader = threading.Thread(target=self.read_stdout, daemon=True)
            self.stderr_reader = threading.Thread(target=self.read_stderr, args=(output,), daemon=True)
            self.readers = [self.stdout_reader, self.stderr_reader]
            self.reader_error = self.stderr_error = None
            os.set_blocking(self.child.stdin.fileno(), False)
            for reader in self.readers:
                reader.start()
        except BaseException:
            # The caller cannot enter its finally block until construction
            # succeeds. Roll back even a partial Tree/Recorder/trace setup here.
            self.cleanup()
            raise

    def read_stdout(self):
        try:
            total = 0
            while line := self.child.stdout.readline(MAX_LINE + 1):
                total += len(line)
                if len(line) > MAX_LINE or not line.endswith(b"\n") or total > 128 * 1024 * 1024:
                    raise RuntimeError("renderer stdout exceeds bounded JSONL budget")
                self.queue.put_nowait((time.monotonic(), json.loads(line)))
        except Exception as error:
            self.reader_error = f"stdout: {error}"

    def read_stderr(self, output):
        stream = None
        try:
            try:
                stream = (output / "stderr.log").open("wb")
            except OSError as error:
                self.stderr_error = f"stderr.log: {error}"
            remaining = 256 * 1024 if stream is not None else 0
            while block := self.child.stderr.read(4096):
                if remaining:
                    try:
                        stream.write(block[:remaining])
                    except OSError as error:
                        self.stderr_error = f"stderr.log: {error}"
                        remaining = 0
                    else:
                        remaining = max(0, remaining - len(block))
                # Drain even when evidence is at its limit or cannot be saved.
        except OSError as error:
            self.stderr_error = self.stderr_error or f"renderer stderr: {error}"
        finally:
            if stream is not None:
                try:
                    stream.close()
                except OSError as error:
                    self.stderr_error = self.stderr_error or f"stderr.log: {error}"

    def event(self, direction, message):
        safe = dict(message)
        if "content" in safe:
            safe["content"] = {k: v for k, v in safe["content"].items() if k != "source"}
        if safe.get("type") == "session_snapshot" and isinstance(safe.get("entries"), list):
            safe["entries"] = {"count": len(safe["entries"]), "saved": False}
        if safe.get("type") == "session_update" and isinstance(safe.get("update"), dict):
            update = dict(safe["update"])
            if isinstance(update.get("entries"), list):
                update["entries"] = {"count": len(update["entries"]), "saved": False}
            safe["update"] = update
        if "root" in safe:
            root = safe["root"]
            safe["root"] = {"type": root.get("type") if isinstance(root, dict) else None, "saved_separately": True}
        if safe.get("type") == "content_error":
            safe["error"] = {"redacted": True}
        self.trace.write(json.dumps(dict(direction=direction, message=safe,
                                        monotonic=time.monotonic()), ensure_ascii=False) + "\n")
        self.trace.flush()

    @staticmethod
    def _wire_payload(message):
        return memoryview((json.dumps(message, ensure_ascii=False) + "\n").encode())

    def send(self, message, *, on_encoded_bytes=None):
        payload = None
        if on_encoded_bytes is not None:
            # Some reports record the planned frame length even if the peer exits.
            payload = self._wire_payload(message)
            on_encoded_bytes(len(payload) - 1)  # Exclude the framing LF.
        if self.child.poll() is not None:
            raise RuntimeError(f"renderer exited: {self.child.returncode}")
        self.event("send", message)
        if payload is None:
            payload = self._wire_payload(message)
        fd = self.child.stdin.fileno()
        writable = select.poll()
        writable.register(fd, select.POLLOUT)
        deadline = time.monotonic() + self.timeout
        while payload:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not writable.poll(math.ceil(remaining * 1000)):
                raise RuntimeError("renderer stdin timed out")
            try:
                payload = payload[os.write(fd, payload):]
            except BlockingIOError:
                continue

    def sample(self):
        sample = self.recorder.sample()
        # A final /proc row may have lost the executable at exit. Keep the
        # observed classification, not argv or a duplicate process history.
        for row in sample["processes"]:
            if javascript(row):
                self.javascript_processes.setdefault(
                    (row["pid"], row["start_ticks"]),
                    {key: row[key] for key in ("pid", "name", "exe") if key in row},
                )
        return sample

    def idle(self, phase, duration):
        self.recorder.mark(phase)
        deadline = time.monotonic() + duration
        while True:
            sample = self.sample()
            if time.monotonic() >= deadline:
                return sample
            time.sleep(min(0.05, max(0, deadline - time.monotonic())))

    def render(self, context, session, view, source, language, revision, output, *, theme=None, root_type="svg"):
        self.recorder.mark(f"render-{view}-{revision}")
        started = time.monotonic()
        theme = THEME if theme is None else theme
        self.send(dict(type="render", context=context, session_dir=session, view=view,
                       surface="content", content=dict(language=language, source=source,
                       source_revision=revision, context=dict(theme=theme))))
        deadline = started + self.timeout
        while time.monotonic() < deadline:
            self.sample()
            if self.reader_error:
                raise RuntimeError(self.reader_error)
            # Process sampling itself takes time. Do not let the last queue
            # wait run past the deadline, or accept a reply the reader saw late.
            remaining = max(0.0, deadline - time.monotonic())
            try:
                received, response = self.queue.get(timeout=min(0.05, remaining))
            except queue.Empty:
                if self.child.poll() is not None:
                    raise RuntimeError(f"renderer exited before view: {self.child.returncode}")
                continue
            if received > deadline:
                break
            self.event("receive", response)
            if response.get("type") not in {"view", "content_error"}:
                continue  # Some SDKs acknowledge hello; others do not.
            if (response.get("view"), response.get("session_dir"), response.get("source_revision")) != (view, session, revision):
                raise RuntimeError("renderer returned an incorrectly addressed/stale view")
            if response["type"] == "content_error":
                # Parser errors can quote an entire input. The benchmark saves
                # synthetic sources separately; never duplicate them in traces
                # or the report, including on failure.
                raise RuntimeError("content_error returned by renderer (details redacted)")
            root = response.get("root")
            if not isinstance(root, dict) or not isinstance(root.get("type"), str) or not root["type"]:
                raise RuntimeError("renderer did not return a widget root")
            is_svg = root["type"] == "svg"
            if root_type == "svg" and not is_svg:
                raise RuntimeError("renderer did not return an SVG root")
            if is_svg:
                if not isinstance(root.get("source"), str) or "<svg" not in root["source"]:
                    raise RuntimeError("renderer did not return an SVG root")
                encoded = root["source"].encode("utf-8")
                suffix = "svg"
            else:
                encoded = json.dumps(root, ensure_ascii=False, sort_keys=True,
                                     separators=(",", ":")).encode("utf-8")
                suffix = "json"
            if len(encoded) > MAX_LINE or self.saved_root_bytes + len(encoded) > MAX_SAVED_ROOT_BYTES:
                raise RuntimeError("rendered-root evidence exceeds bounded byte budget")
            self.saved_root_bytes += len(encoded)
            filename = f"{view}-{revision}.{suffix}"
            (output / filename).write_bytes(encoded)
            digest = hashlib.sha256(encoded).hexdigest()
            result = dict(render_ms=(received - started) * 1000,
                          since_launch_ms=(received - self.started) * 1000,
                          source_revision=revision, source_sha256=hashlib.sha256(source.encode()).hexdigest(),
                          theme_sha256=hashlib.sha256(json.dumps(theme, sort_keys=True).encode()).hexdigest(),
                          root_type=root["type"], root_sha256=digest,
                          saved_root=filename, saved_root_bytes=len(encoded))
            if is_svg:
                result["svg_sha256"] = digest  # Existing report consumers.
            return result
        raise RuntimeError(f"view timed out after {self.timeout}s")

    def finish(self):
        self.child.stdin.close()
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            sample = self.idle("eof-cleanup", 0)
            if self.child.poll() is not None and not sample["process_count"] and not self.group_members():
                if self.child.returncode != 0:
                    raise RuntimeError(f"renderer exited {self.child.returncode}")
                # The child can exit before the reader checks its final frame.
                self.stdout_reader.join(timeout=max(0, deadline - time.monotonic()))
                if self.stdout_reader.is_alive():
                    raise RuntimeError("renderer stdout did not settle before EOF timeout")
                if self.reader_error is not None:
                    raise RuntimeError(self.reader_error)
                self.stderr_reader.join(timeout=max(0, deadline - time.monotonic()))
                if self.stderr_reader.is_alive():
                    raise RuntimeError("renderer stderr did not settle before EOF timeout")
                if self.stderr_error is not None:
                    raise RuntimeError(self.stderr_error)
                return sample
            time.sleep(0.05)
        raise RuntimeError("renderer or its observed children survived EOF")

    def group_members(self):
        members = []
        for pid, row in self.module.table().items():
            try:
                if row["state"] != "Z" and os.getpgid(pid) == self.child.pid:
                    members.append(pid)
            except ProcessLookupError:
                pass
        return members

    def cleanup(self):
        # A dedicated process group covers also very short-lived children that
        # sampling could miss. Tree identities detect any observed escapees.
        if self.child.poll() is None or self.group_members():
            try:
                os.killpg(self.child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for pid, start in (self.tree.owned if self.tree is not None else {}).items():
            try:
                current = (Path("/proc") / str(pid) / "stat").read_text()
                if int(current[current.rindex(")") + 2:].split()[19]) == start:
                    os.kill(pid, signal.SIGKILL)
            except (OSError, ValueError, IndexError):
                pass
        self.child.wait(timeout=3)
        for reader in self.readers:
            if reader.ident is not None:
                reader.join(timeout=1)
        for stream in (self.child.stdin, self.child.stdout, self.child.stderr):
            if not stream.closed:
                stream.close()
        if self.recorder is not None:
            self.recorder.close()
        if self.trace is not None:
            self.trace.close()


def children(sample, root):
    return {(row["pid"], row["start_ticks"]) for row in sample["processes"]
            if row["pid"] != root and row["state"] not in {"Z", "X", "x"}}


def cycles(process, args, source, output, report, *, changed_input):
    """Repeated owners, source updates and theme updates in one process."""
    language = "json-render" if args.language == "json" else args.language
    root_type = getattr(args, "root_type", "svg")
    changed = None
    report["cycles"] = []
    if changed_input is not None:
        changed, report["changed_source_sha256"] = changed_input
        (output / "changed-source.txt").write_text(changed, encoding="utf-8")
    for index in range(args.cycles):
        # Safe for every supported source grammar; raw-source caches must not
        # accumulate variants forever. Use --changed-source for a semantic edit.
        variant = changed if changed is not None else source + "\n" + " " * (index + 1)
        if len(variant.encode("utf-8")) > MAX_SOURCE_BYTES:
            raise ValueError("changed synthetic source exceeds 256 KiB")
        left, right = f"cycle-{index}-left", f"cycle-{index}-right"
        first, second = f"cycle-{index}-first", f"cycle-{index}-second"
        sessions = ("/synthetic/one", "/synthetic/two")
        for context, session in zip((left, right), sessions):
            process.send(dict(type="context", context=context, workspace="/synthetic/workspace", session_dir=session))
        revision = index * 1000 + 1
        common = dict(root_type=root_type)
        item = dict(index=index + 1)
        item["first"] = process.render(left, sessions[0], first, source, language, revision, output, **common)
        item["cached"] = [process.render(left, sessions[0], first, source, language, revision + n + 1, output, **common)
                          for n in range(args.repeats)]
        if any(render["root_sha256"] != item["first"]["root_sha256"] for render in item["cached"]):
            raise RuntimeError("same-source repeat produced different root")
        revision += args.repeats + 1
        item["source_changed"] = process.render(left, sessions[0], first, variant, language, revision, output, **common)
        theme = dict(THEME, foreground="#ddeedd", accent="#f0c080", radius=9 + index % 3)
        revision += 1
        item["theme_changed"] = process.render(left, sessions[0], first, variant, language, revision, output, theme=theme, **common)
        item["second_session"] = process.render(right, sessions[1], second, variant, language, revision, output, theme=theme, **common)
        item["idle"] = process.idle(f"cycle-{index + 1}-two-view-idle", args.idle)
        before = children(item["idle"], process.child.pid)
        process.send(dict(type="close", view=first))
        item["after_first_close"] = process.idle(f"cycle-{index + 1}-one-view-idle", .25)
        process.send(dict(type="close_context", context=left))
        item["after_first_context_close"] = process.idle(f"cycle-{index + 1}-one-context-idle", args.idle)
        if children(item["after_first_close"], process.child.pid) != before or children(item["after_first_context_close"], process.child.pid) != before:
            raise RuntimeError("closing first owner changed the second view's child processes")
        process.render(right, sessions[1], second, variant, language, revision + 1, output, theme=theme, **common)
        process.send(dict(type="close", view=second))
        item["after_last_close"] = process.idle(f"cycle-{index + 1}-closed-view-idle", args.idle)
        process.send(dict(type="close_context", context=right))
        item["after_last_context_close"] = process.idle(f"cycle-{index + 1}-closed-context-idle", args.idle)
        if children(item["after_last_close"], process.child.pid) or children(item["after_last_context_close"], process.child.pid) or process.child.poll() is not None:
            raise RuntimeError("last close must release children and leave extension alive")
        report["cycles"].append(item)
        if index == 0:
            report.update({key: item[key] for key in ("first", "cached", "second_session", "idle", "after_first_close")})
        report["after_last_close"] = item["after_last_close"]
        report["after_last_context_close"] = item["after_last_context_close"]


def ready_protocol(manifest):
    """Current and historical ready packages advertise their hello version."""
    protocol = manifest.get("protocol")
    if type(protocol) is not int or protocol not in (1, 4):
        raise ValueError(f"{manifest.get('id', 'renderer')}: expected protocol 1 or 4")
    return protocol


def run(args):
    package, output = args.package.resolve(), args.output.resolve()
    manifest_path = package / "extension.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    protocol = ready_protocol(manifest)
    command = manifest.get("command")
    if not isinstance(command, list) or not command or not all(isinstance(c, str) for c in command):
        raise ValueError("manifest command must be a nonempty string array")
    executable = (package / command[0]).resolve() if "/" in command[0] else Path(shutil.which(command[0]) or "")
    if not executable.is_file() or not os.access(executable, os.X_OK):
        raise ValueError("package executable is missing; build/install it separately")
    # The captured bytes identify exactly the synthetic input we decode.
    # CRLF can halve the byte count after normalization; preserve that input.
    source_bytes = read_fixture(args.source, 2 * MAX_SOURCE_BYTES, "synthetic source exceeds 256 KiB")
    source = source_text(source_bytes)
    if len(source.encode()) > MAX_SOURCE_BYTES:
        raise ValueError("synthetic source exceeds 256 KiB")
    source_sha256 = hashlib.sha256(source_bytes).hexdigest()
    del source_bytes
    cycle_count = getattr(args, "cycles", 0)
    if not 0 <= cycle_count <= 100:
        raise ValueError("cycles must be 0..100")
    changed_path = getattr(args, "changed_source", None)
    changed_bytes = (read_fixture(changed_path, MAX_SOURCE_BYTES, "changed synthetic source exceeds 256 KiB")
                     if changed_path else None)
    if changed_path and not cycle_count:
        raise ValueError("--changed-source requires --cycles")
    if cycle_count and not changed_path and len(source.encode()) + 1 + cycle_count > MAX_SOURCE_BYTES:
        raise ValueError("changed synthetic source exceeds 256 KiB")
    root_type = getattr(args, "root_type", "svg")
    if root_type not in {"svg", "any"}:
        raise ValueError("root-type must be svg or any")
    language = "json-render" if args.language == "json" else args.language
    command = [str(executable), *command[1:]]
    module = sampler(args.sampler.resolve())
    output.mkdir(parents=True, exist_ok=False)
    (output / "source.txt").write_text(source, encoding="utf-8")
    report = dict(package=manifest["id"], protocol=protocol, command=command, language=args.language,
                  wire_language=language, root_type=root_type, cycle_count=cycle_count,
                  changed_source_mode="fixture" if changed_path else "trailing-whitespace",
                  source_sha256=source_sha256, binary_sha256=sha(executable),
                  manifest_sha256=sha(manifest_path), sampler_sha256=sha(args.sampler),
                  benchmark_sha256=sha(__file__),
                  environment={name: os.environ.get(name) for name in ("HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME")},
                  measurement="GUI-free ready-package process; sampled peaks, warm OS cache; no model or backend")
    process = Process(package, command, output, module, args.timeout)
    try:
        process.send(dict(type="hello", protocol=protocol,
                          features=list(dict.fromkeys([*manifest.get("required_features", []),
                              "surfaces.content.v1", "widgets.svg.v1", "surfaces.content.invalidate.v1"])),
                          server=dict(origin="http://127.0.0.1:1", token="synthetic-unused")))
        process.idle("before-render", 0)
        if cycle_count:
            changed_input = None
            if changed_bytes is not None:
                # Decode here as before: an invalid changed fixture still
                # follows the renderer cleanup and failed-report path.
                changed_input = (source_text(changed_bytes), hashlib.sha256(changed_bytes).hexdigest())
                del changed_bytes
            cycles(process, args, source, output, report, changed_input=changed_input)
        else:
            for context, session in [("left", "/synthetic/one"), ("right", "/synthetic/two")]:
                process.send(dict(type="context", context=context, workspace="/synthetic/workspace", session_dir=session))
            report["first"] = process.render("left", "/synthetic/one", "first", source, language, 1, output, root_type=root_type)
            report["cached"] = [process.render("left", "/synthetic/one", "first", source, language, n + 2, output, root_type=root_type)
                                for n in range(args.repeats)]
            if any(item["root_sha256"] != report["first"]["root_sha256"] for item in report["cached"]):
                raise RuntimeError("same-source repeat produced different root")
            report["second_session"] = process.render("right", "/synthetic/two", "second", source, language, 1, output, root_type=root_type)
            report["idle"] = process.idle("two-view-idle", args.idle)
            before = children(report["idle"], process.child.pid)
            process.send(dict(type="close", view="first"))
            report["after_first_close"] = process.idle("one-view-idle", 0.25)
            if children(report["after_first_close"], process.child.pid) != before:
                raise RuntimeError("closing first view changed the second view's child processes")
            process.render("right", "/synthetic/two", "second", source, language, 2, output, root_type=root_type)
            process.send(dict(type="close", view="second"))
            report["after_last_close"] = process.idle("closed-view-idle", args.idle)
            if children(report["after_last_close"], process.child.pid) or process.child.poll() is not None:
                raise RuntimeError("last close must release children and leave extension alive")
        report["after_eof"] = process.finish()
        js = list(process.javascript_processes.values())
        report["javascript_processes"] = js
        if manifest["id"] in {"mermaid-rust-render", "latex-render"} and js:
            raise RuntimeError("native renderer launched a JavaScript runtime")
        report["ok"] = True
    except Exception as error:
        report.update(ok=False, error=str(error))
        raise
    finally:
        process.cleanup()
        report["resources"] = process.tree.totals()
        (output / "report.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("package", "source", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--language", choices=("mermaid", "latex", "markdown", "json"), required=True)
    parser.add_argument("--root-type", choices=("svg", "any"), default="svg")
    parser.add_argument("--cycles", type=int, default=0, help="0: original two-view smoke; 1..100: repeated owners/source/theme updates")
    parser.add_argument("--changed-source", type=Path, help="optional semantic-edit fixture for --cycles; otherwise append valid whitespace")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--idle", type=float, default=1.0)
    parser.add_argument("--timeout", type=float, default=15.0)
    parser.add_argument("--sampler", type=Path, default=Path(__file__).resolve().parents[3] /
                        "Proteus-core/examples/performance/common/proc_sampler.py")
    args = parser.parse_args()
    if not 0 <= args.cycles <= 100 or not 1 <= args.repeats <= 100 or not 0.1 <= args.idle <= 60 or not 0.1 <= args.timeout <= 120:
        parser.error("cycles: 0..100; repeats: 1..100; idle: 0.1..60s; timeout: 0.1..120s")
    try:
        report = run(args)
    except Exception as error:
        parser.exit(1, f"renderer benchmark failed: {error}\n")
    print(json.dumps(dict(ok=True, first_ms=report["first"]["render_ms"],
                          cached_ms=[item["render_ms"] for item in report["cached"]],
                          idle_pss_kib=report["idle"]["pss_kib"], output=str(args.output))))


if __name__ == "__main__":
    main()
