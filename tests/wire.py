"""Exercise every shipped process using synthetic public-API data.

--wire emits the actual messages for the Rust protocol conformance test.
"""

import argparse
import contextlib
import http.server
import json
import os
import shutil
from pathlib import Path
import queue
import selectors
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

from _wire_frames import read_frames

PACKAGES = Path(__file__).resolve().parents[1] / "packages"
TEST_WIRE = PACKAGES.parent / "build" / "test-wire"
BADGE_PREVIEW_FIXTURES = {"context", "git", "mode", "model", "quota", "tps"}


def walk(node):
    yield node
    if node.get("type") == "setting_row":
        yield from walk(node["control"])
    for child in node.get("children", []):
        yield from walk(child)
    for tab in node.get("tabs", []):
        for child in tab.get("children", []):
            yield from walk(child)


def state():
    return {
        "connected":True,"context":{"used":14021,"max":200000,"trigger":180000},
        "execution":{"active":None,"last":None},"pending":{"approvals":[],"user_inputs":[],"queued_user_messages":[]},
        "activity":{"status":"idle"},
        "config":{"profile":"fixture","permission_mode":"normal","model":{"provider":"fixture","name":"gpt-6-astra","label":"Test model"},
                  "session_settings":[
                      {"id":"behavior_mode","name":"Behavior","category":"behavior","control":{"type":"select","value":"_default","options":[{"value":"_default","name":"Из конфига"},{"value":"review","name":"Проверка"}]}},
                      {"id":"mode","name":"Permissions","category":"mode","control":{"type":"select","value":"normal","options":[{"value":mode,"name":"Тестовое разрешение: "+mode} for mode in ("normal","auto","plan")]}},
                      {"id":"model","name":"Model","category":"model","control":{"type":"select","value":"gpt-6-astra","options":[{"value":"gpt-6-astra","name":"Test model"}]}},
                      {"id":"reasoning_effort","name":"Reasoning","category":"thought_level","control":{"type":"select","value":"_default","options":[{"value":"_default","name":"Default"},{"value":"effort:low","name":"low"},{"value":"effort:high","name":"high"}]}},
                  ],
                  "model_options":[{"provider":"fixture","name":"gpt-6-astra","label":"Test model","hidden":False,"reasoning_efforts":["low","high"],"default_reasoning_effort":"high"}],
                  "reasoning":{"enabled":True,"effort":None,"effort_options":["low","high"]},
                  "registered_tools":[{"name":"probe"}],"modules":[{"slot":"model","id":"fake"}]},
    }


def entry():
    return {"role":"assistant","tool":{"call_id":"fixture-plan","name":"update_plan","args":{"plan":[{"step":"One","status":"completed"},{"step":"Two","status":"pending"}]},"effective_args":None,"status":"done"},"subagent":None}


def usage():
    request={"exchange_id":"request-1","turn_id":"turn-1","model":{"provider":"fixture","model":"gpt-6-astra"},"origin":"direct",
             "started_at_ms":1000,"finished_at_ms":2000,"status":"completed","finish_reason":"stop",
             "usage":{"input_tokens":10000,"output_tokens":1000,"cached_input_tokens":2000,"cache_creation_input_tokens":None,"reasoning_output_tokens":400},
             "message_count":3,"tool_count":1,"reasoning_effort":"high","max_output_tokens":None}
    return {"session_id":"session-fixture","revision":1,"latest_turn_id":"turn-1","requests":[request]}


def wait_for_usage_reads(count):
    # The handler records the source after selecting its response. A caller
    # can then change USAGE_MISSES without racing the previous GET.
    deadline = time.monotonic() + 5
    while len(USAGE_SOURCES) < count and time.monotonic() < deadline:
        time.sleep(0.005)
    assert len(USAGE_SOURCES) == count, USAGE_SOURCES


def context():
    return {"session_dir":"/session","session_id":"00000000-0000-0000-0000-000000000000","workspace_path":"/workspace",
            "activity":{"status":"idle","running_runs":0,"running_run_ids":[],"pending_approvals":0,"pending_user_inputs":0},
            "history":{"messages":2,"user_messages":1,"assistant_messages":1,"system_messages":0,"tool_results":0,"estimated_tokens":100},
            "latest_usage":{"model_provider":"fixture","model_name":"gpt-6-astra","phase":None,"estimated_input_tokens":100,
                            "max_input_tokens":200000,"compaction_trigger_tokens":180000,"actual":usage()["requests"][0]["usage"],
                            "categories":[{"name":"messages","tokens":100,"source":"estimated"}],"source":"mixed","turn_id":"turn-1","timestamp_ms":2000},
            "latest_context":{"chunks":3,"token_estimate":100,"turn_id":"turn-1","timestamp_ms":1000},
            "latest_compaction":{"status":"completed","summary_present":True,"turn_id":"turn-1","timestamp_ms":1500,
                                 "report":{"changed":True,"input_messages":10,"output_messages":2,"original_token_estimate":9000,"output_token_estimate":800}},
            "tools":{"requested":1,"finished":1,"failed":0,"names":["probe"]},"diagnostics":["fixture warning"]}


def topology():
    return {"profile":"fixture","cwd":"/workspace","config_path":None,"config_files":[],"module_epoch":1,"permission_mode":"normal","model":None,
            "slots":[{"id":"model","title":"Модель","responsibility":"Select model","active_module":"fake","required":True,"category":"backend","order":1}],
            "modules":[{"id":"fake","slot":"model","active":True,"source":{"kind":"process"},"version":"1","api_version":"v12","capabilities":[],"description":"Fixture"}],
            "tools":[{"name":"probe","description":"Test tool","safety":"read_only","source":"fixture","owner":None,"enabled":True,"runtime_managed":False,"registered":True,"input_schema":{"type":"object"}}],
            "edges":[{"from":"config","to":"slot:model","kind":"configures","label":None},{"from":"slot:model","to":"module:model:fake","kind":"selects","label":None},{"from":"tools","to":"tool:probe","kind":"contains","label":None}],"warnings":[],"hooks":[]}


WRITES=[]
READS=[]
USAGE_SOURCES=[]
USAGE_MISSES=set()
CONTEXT_VIEWS=[]
ROOT_LISTS=[]
TOOL_QUERIES=[]


def historical_tool_state():
    return {"revision":"fixture-history:7", "tool":{
        "call_id":"historical-plan", "name":"update_plan", "status":"done",
        "args":{"plan":[{"step":"Historical plan outside resident window", "status":"completed"}]},
        "effective_args":None,
    }}


def changes():
    return {"repository":True,"refs_revision":"fixture-refs-1","branch":"main","head":{"short":"bbbbbbb","summary":"Merge topic"},"upstream":"origin/main","ahead":1,"behind":0,
            "added":5,"deleted":2,
            "entries":[{"path":"sample.py","original":None,"status":"modified","staged":None,"unstaged":"modified","added":3,"deleted":1,"revision":"fixture:sample.py"},
                       {"path":"docs/new.md","original":None,"status":"untracked","staged":None,"unstaged":"untracked","added":None,"deleted":None,"revision":"fixture:docs/new.md"},
                       {"path":"moved.py","original":"old.py","status":"renamed","staged":"renamed","unstaged":"modified","added":2,"deleted":1,"revision":"fixture:moved.py"}],"truncated":False}


def log():
    """A merge of a side branch: two lanes joined at both ends."""
    commit=lambda hash,parents,summary,refs=(): {"hash":hash*40,"short":hash*7,"parents":[parent*40 for parent in parents],"summary":summary,
                                                 "author":"Fixture","email":"fixture@example.com","time":1700000000,"refs":list(refs)}
    return {"head":"b"*40,"has_more":True,"entries":[
        commit("b","ac","Merge topic",[{"name":"HEAD","kind":"head"},{"name":"main","kind":"branch"},{"name":"origin/main","kind":"remote"}]),
        commit("c","a","Topic change",[{"name":"v1","kind":"tag"}]),
        commit("a","","Initial commit")]}


def patch(path="sample.py"):
    return f"diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1,2 @@\n print('before')\n+print('ok')\n"


def commit_details():
    return {"hash":"b"*40,"short":"bbbbbbb","summary":"Merge topic","body":"Synthetic body","author":"Fixture","email":"fixture@example.com",
            "time":1700000000,"parents":["a"*40,"c"*40],"prefix":"","files":[{"path":"sample.py","original":None,"status":"modified","added":1,"deleted":0}],
            "files_truncated":True,"patch":patch(),"truncated":False}


class Api(http.server.BaseHTTPRequestHandler):
    def git_changes(self, session, *, staged=None, paths=()):
        # Keep the synthetic index consistent across Stage, polls and peer views.
        data=changes()
        with self.server.git_lock:
            index=self.server.git_staging.get(session, {})
            if staged is not None:
                for entry in data["entries"]:
                    if paths is None or entry["path"] in paths:
                        index[entry["path"]]=staged
                self.server.git_staging[session]=index
            for entry in data["entries"]:
                if entry["path"] in index:
                    checked=index[entry["path"]]
                    entry.update(staged=entry["status"] if checked else None,
                                 unstaged=None if checked else entry["status"])
        return data

    def do_GET(self):
        if self.headers.get("Authorization") != "Bearer fixture":
            self.send_error(403)
            return
        parsed=urllib.parse.urlsplit(self.path)
        query=urllib.parse.parse_qs(parsed.query)
        path=parsed.path
        READS.append((path, query.get("session_dir", [None])[0]))
        if path=="/sessions": data=[{"session_dir":"/session","preview":"Synthetic session","message_count":2}]
        elif path=="/sessions/current":
            session=query.get("session_dir",[""])[0]
            data=[{"session_dir":"/unrelated","workspace_path":"/wrong-project"},
                  {"session_dir":session,"workspace_path":"/other-workspace" if session in ("/other-session","/legacy-session") else "/workspace"}]
        elif path=="/config":
            # A model catalogue/configuration outage must not delay Files.
            self.send_error(503, "Synthetic model catalogue unavailable");return
        elif path=="/usage":
            # Only the TPS popup needs the cached ledger to compute its mean.
            assert query.get("source")==["cache"],query
            data=usage()
            if query.get("session_dir")==["/empty-metrics"]:
                data["requests"]=[]
        elif path=="/usage/latest":
            assert query.get("source")==["cache"],query
            session=query.get("session_dir",[""])[0]
            if session in ("/tps-legacy","/tps-missing"):
                reason="unknown app-server HTTP endpoint" if session=="/tps-legacy" else "session not found"
                self.send_response(404);self.send_header("Content-Type","application/json");self.end_headers()
                self.wfile.write(json.dumps({"error":reason}).encode());return
            if session=="/empty-metrics":
                data={"requests":[]}
            else:
                request=usage()["requests"][0]
                models=(query.get("provider"),query.get("model"))
                assert models in ((None,None),(["fixture"],["gpt-6-astra"])),models
                data={"requests":[{key:request[key] for key in ("model","origin","status","started_at_ms","finished_at_ms")} |
                                  {"usage":{"output_tokens":request["usage"]["output_tokens"]}}]}
        elif path=="/usage/summary":
            assert query.get("window")==["20"] and query.get("split")==["272000"], query
            assert "gpt-6-astra" in query["models"][0].split(","), query
            session = query.get("session_dir", [None])[0]
            if session in USAGE_MISSES:
                assert query.get("if_current")==(["current"] if session=="/session" else None), query
                data = None
            elif query.get("if_current")==["current"]:
                data = {"unchanged":True}
            else:
                data = {"revision":"current", "requests":1, "input":10000, "output":1000,
                        "cache_input":10000, "cache_hits":2000, "cache_unmeasured":0,
                        "mean":{"sum":0.2,"n":1}, "recent":{"sum":0.2,"n":1}, "last":0.2,
                        "groups":[{"model":"gpt-6-astra","long":False,"requests":1,
                                   "fresh":8000,"cached":2000,"written":0,"output":1000}]}
            USAGE_SOURCES.append(query.get("source", [None])[0])
        elif path=="/context":
            view=query.get("view")
            CONTEXT_VIEWS.append(view)
            data=context()
            if view==["usage"]: data={"latest_usage":data["latest_usage"]}
        elif path=="/model/quota":
            session = query.get("session_dir")
            if session == ["/empty-metrics"]:
                data = None
            elif session == ["/zero-credits"]:
                data = {"observed_at": 1700000000, "buckets": [],
                        "credits": {"available": False, "unlimited": False, "balance": "0"}}
            else:
                data = {"observed_at": 1700000000, "buckets": [
                    {"id": "main", "windows": [{"id": "week", "duration_seconds": 604800, "used_percent": 80}]}]}
        elif path=="/workspace/changes/paths":
            session=query.get("session_dir",[""])[0]
            if session in ("/git-legacy","/git-missing"):
                reason="unknown app-server HTTP endpoint" if session=="/git-legacy" else "session not found"
                self.send_response(404);self.send_header("Content-Type","application/json");self.end_headers()
                self.wfile.write(json.dumps({"error":reason}).encode());return
            full=changes()
            data={"repository":full["repository"],"truncated":full["truncated"],
                  "entries":[{key:entry[key] for key in ("path","status")} for entry in full["entries"]]}
        elif path=="/workspace/changes":
            data=self.git_changes(query.get("session_dir", [None])[0])
            if query.get("view")==["summary"]:
                data={**{k:data[k] for k in ("repository","branch","upstream","ahead","behind","truncated")},
                      "detached_head":None,"count":len(data["entries"])}
        elif path=="/workspace/branches": data={"current":"main","branches":[{"name":"main","upstream":"origin/main","last_commit_time":1700000000},{"name":"topic","upstream":None,"last_commit_time":1690000000}],"truncated":False}
        elif path=="/workspace/log": data=log()
        elif path=="/workspace/commit": data=commit_details()
        elif path=="/workspace/commit/diff": data={"path":query["path"][0],"kind":"text","patch":patch(query["path"][0]),"revision":None}
        elif path=="/workspace/list":
            folder=query.get("path",[""])[0]
            tree={"":[("src","directory"),("sample.py","file")],"src":[("lib","directory")],"src/lib":[("mod.rs","file")]}
            if folder not in tree:
                self.send_error(404);return
            data={"path":folder,"entries":[{"name":name,"path":f"{folder}/{name}".lstrip("/"),"kind":kind} for name,kind in tree[folder]],"truncated":False}
            session=query.get("session_dir",[""])[0]
            if not folder:
                ROOT_LISTS.append(session)
                if session != "/legacy-session":
                    data["workspace_path"]="/other-workspace" if session=="/other-session" else "/workspace"
        elif path=="/workspace/search": data={"query":query["q"][0],"entries":[{"name":"sample.py","path":"sample.py","kind":"file"}],"truncated":False}
        elif path=="/workspace/file": data={"path":"sample.py","size":12,"kind":"text","text":"print('ok')\n"}
        elif path=="/workspace/diff": data={"path":query["path"][0],"kind":"text","patch":patch(query["path"][0]),"revision":"fixture:"+query["path"][0]}
        elif path=="/inspect/topology": data=topology()
        elif path=="/inspect/topology.mmd":
            self.send_response(200);self.end_headers();self.wfile.write(b"graph LR\n  config --> model\n");return
        elif path=="/history/tool-state":
            TOOL_QUERIES.append((query.get("name",[None])[0], query.get("session_dir",[None])[0]))
            if query.get("name") != ["update_plan"]:
                self.send_error(400, "Expected exact tool name");return
            if getattr(self.server, "tool_state_status", 200)==409:
                self.send_response(409);self.send_header("Content-Type", "application/json");self.end_headers()
                self.wfile.write(json.dumps({"error":"tool-state cache not ready"}).encode());return
            data=getattr(self.server, "tool_state", historical_tool_state())
        else:
            self.send_error(404);return
        self.send_response(200);self.send_header("Content-Type","application/json");self.end_headers();self.wfile.write(json.dumps(data).encode())

    def do_POST(self):
        if self.headers.get("Authorization") != "Bearer fixture":
            self.send_error(403)
            return
        body=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        WRITES.append((self.path.split("?")[0],body))
        path=self.path.split("?")[0]
        if path=="/workspace/commit":
            with self.server.git_lock:
                self.server.git_staging.pop(body.get("session_dir"), None)
            data={"commit":{"short":"bbbbbbb","summary":body.get("message","")},"changes":changes()}
        elif path in ("/workspace/stage","/workspace/unstage"):
            data=self.git_changes(body.get("session_dir"), staged=path=="/workspace/stage",
                                  paths=None if body.get("all") else body["paths"])
        elif path=="/workspace/delete": data={"ok":True}
        else: data=changes()
        if self.path.split("?")[0] in ("/workspace/create","/workspace/rename","/workspace/delete"): data={"ok":True}
        self.send_response(200);self.send_header("Content-Type","application/json");self.end_headers();self.wfile.write(json.dumps(data).encode())

    def log_message(self,*_): pass


def hello_contract(manifest, supplied):
    required = manifest.get("required_features", [])
    if supplied is None:
        # Standalone fixtures exercise the optional badge sample on these packages.
        optional = ["widgets.badge_preview.v1"] if manifest["id"] in BADGE_PREVIEW_FIXTURES else []
        if manifest["id"] == "context":
            optional.append("widgets.cells.legend.v1")
        if manifest["id"] == "model":
            optional.extend([
                "widgets.steps.state.v1", "widgets.steps.empty_label.v1", "widgets.popup_layout.v1",
            ])
        return {"protocol": manifest["protocol"], "features": list(dict.fromkeys(required + optional))}
    try:
        advertised = json.loads(supplied)
        version, features = advertised["protocol"], advertised["features"]
        if type(version) is not int or not isinstance(features, list) or not all(
            isinstance(feature, str) for feature in features
        ):
            raise ValueError("expected an integer protocol and a string array")
    except (ValueError, TypeError, KeyError) as error:
        raise ValueError(f"Invalid PROTEUS_TEST_EXTENSION_HELLO: {error}") from error
    if version != manifest["protocol"]:
        raise ValueError(f"{manifest['id']}: fixture protocol {version} does not match manifest")
    missing = sorted(set(required).difference(features))
    if missing:
        raise ValueError(f"{manifest['id']}: host did not advertise {', '.join(missing)}")
    return {"protocol": version, "features": features}


class _StderrPreview:
    """Drain normal child diagnostics without retaining the whole stream."""

    LIMIT = 8 * 1024

    def __init__(self, stream):
        self.prefix = bytearray()
        self.stopping = threading.Event()
        self.failure = None
        self.encoding = stream.encoding or "utf-8"
        if os.name == "posix":
            os.set_blocking(stream.fileno(), False)
        self.thread = threading.Thread(target=self._drain, args=(stream,), daemon=True)
        self.thread.start()

    def _drain(self, stream):
        try:
            if os.name != "posix":
                with stream:
                    while block := stream.buffer.read1(self.LIMIT):
                        self.prefix.extend(block[:self.LIMIT + 1 - len(self.prefix)])
                return
            with stream, selectors.DefaultSelector() as ready:
                fd = stream.fileno()
                ready.register(fd, selectors.EVENT_READ)
                while True:
                    room = self.LIMIT + 1 - len(self.prefix)
                    stopping = self.stopping.is_set()
                    if stopping and not room:
                        return
                    try:
                        data = os.read(fd, room if stopping else self.LIMIT)
                    except BlockingIOError:
                        if stopping:
                            return
                        ready.select(timeout=0.05)
                        continue
                    if not data:
                        return
                    self.prefix.extend(data[:room])
        except OSError as error:
            self.failure = str(error)

    def finish(self):
        # The direct child has exited. Capture only available prefix bytes:
        # a descendant may hold the write end without ever sending EOF.
        self.stopping.set()
        self.thread.join(timeout=5)
        if self.thread.is_alive():
            raise AssertionError("stderr reader did not stop")

    def excerpt(self):
        prefix = bytes(self.prefix)
        diagnostic = prefix[:self.LIMIT].decode(self.encoding, errors="replace")
        if len(prefix) > self.LIMIT:
            diagnostic += "\n[stderr truncated]"
        if self.failure:
            diagnostic += f"\n[stderr read failed: {self.failure}]"
        return diagnostic


class Process:
    def __init__(self,package,origin,preview=False,*,manifest=None):
        self.manifest = (json.loads((package/"extension.json").read_text(encoding="utf-8"))
                         if manifest is None else manifest)
        environment=os.environ.copy()
        contract=hello_contract(self.manifest, environment.pop("PROTEUS_TEST_EXTENSION_HELLO", None))
        self.features = contract["features"]
        TEST_WIRE.mkdir(parents=True, exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(prefix=self.manifest.get("id", "fixture")+"-", dir=TEST_WIRE)
        self.config_home=Path(self.temporary.name)
        environment["XDG_CONFIG_HOME"]=str(self.config_home)
        try:
            self.process=subprocess.Popen(self.manifest["command"],cwd=package,env=environment,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,encoding="utf-8")
        except BaseException:
            self.temporary.cleanup()
            raise
        self.stderr_preview = None
        self.reader = None
        try:
            self._start(contract, origin, preview)
        except BaseException as error:
            try:
                self._release()
            except Exception as cleanup_error:
                if hasattr(error, "add_note"):
                    error.add_note(f"extension cleanup failed: {cleanup_error}")
            if self.stderr_preview is not None and hasattr(error, "add_note"):
                if details := self.stderr_preview.excerpt():
                    error.add_note(details)
            raise

    def _start(self, contract, origin, preview):
        self.stderr_preview = _StderrPreview(self.process.stderr)
        self.messages=queue.Queue()
        self.wire=[]
        self.visual_revision=0
        self.visual_values={}
        self.reader_failure = None
        self.reported_reader_failure = False
        def read():
            self.reader_failure = read_frames(self.process.stdout, self.messages, self.wire)
        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        self.reader = reader
        self.send({"type":"hello",**contract,"workspace":"" if preview else "/workspace",
                   "server":{"origin":origin,"token":"" if preview else "fixture"}})
        if "preferences.visual.v1" in self.features:
            self.send({"type":"context", "session_dir":None if preview else "/session",
                       "workspace":"" if preview else "/workspace"})
        if self.manifest.get("session_events") and not preview:
            entries = [{"role":"user","tool":None,"subagent":None},entry()] if self.manifest.get("session_entries", True) else []
            self.send({"type":"session_snapshot","session_dir":"/session","state":state(),"entries":entries})

    def send(self,message):
        if message.get("type") in ("context","render","session_snapshot","session_update","event","command_result","visual_preferences_result"):
            message={"context":"fixture",**message}
        if message.get("type")=="context":
            message.setdefault("window_visual", {"revision":self.visual_revision,"preferences":self.visual_values})
        if message.get("type")=="render" and "content" in message:
            message["content"].setdefault("context",{})
            message["content"]["context"].setdefault("theme",{
                "foreground":"#e6e6e6","background":"#161616","muted":"#999999",
                "border":"#444444","accent":"#5fafff","danger":"#ff7777",
                "surface":"#222222","surface_alt":"#2a2a2a",
                "font_family":"Sans","font_family_mono":"Monospace",
            })
        self.process.stdin.write(json.dumps(message)+"\n");self.process.stdin.flush()

    def wait(self,predicate):
        deadline = time.monotonic() + 10
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AssertionError(f"{self.manifest['id']}: timed out waiting for an extension response")
            try:
                message = self.messages.get(timeout=remaining)
            except queue.Empty as error:
                raise AssertionError(f"{self.manifest['id']}: timed out waiting for an extension response") from error
            if isinstance(message, (OSError, ValueError)):
                self._fail_reader(message)
            if message is None:
                # EOF on stdout need not mean EOF on stderr.
                if self.process.poll() is not None:
                    self.stderr_preview.finish()
                error = self.stderr_preview.excerpt()
                raise AssertionError("Extension exited: " + error)
            if message.get("type")=="view" and message["root"].get("tone")=="danger":
                raise AssertionError(f"{self.manifest['id']}: {message['root']}")
            if predicate(message): return message

    def render(self,surface,ready=lambda _: True):
        argument="1" if self.manifest["id"]=="terminal" else "sample.py"
        view="document:"+argument if surface=="document" else surface
        message={"type":"render","surface":surface,"view":view,"session_dir":"/session","argument":argument if surface=="document" else None}
        if surface=="content":
            registration=self.manifest["surfaces"]["content"]
            language=(registration.get("formats") or registration["languages"])[0]
            sources={
                "json-render":json.dumps({"type":"card","title":"Synthetic visualization","children":[{"type":"metric","label":"Completed","value":"12"},{"type":"table","columns":["Name","Value"],"rows":[["A","12"]]}]}),
                "mermaid":"flowchart LR\n A[Start] --> B[Done]",
                "text/markdown":"# Synthetic heading\n\nA **formatted** fixture with `code` and $E=mc^2$.",
                "md":"# Synthetic heading\n\nA **formatted** fixture with $E=mc^2$.",
                "markdown":"# Synthetic heading\n\nA **formatted** fixture with $E=mc^2$.",
                "latex":r"\sum_{i=1}^{n} i",
                "tex":r"\frac{a}{b}",
                "svg":'<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>',
            }
            message["content"]={"language":language,"source":sources[language],"context":{"languages":["latex"]} if language in ("text/markdown","md","markdown") else {},"source_revision":1}
        self.send(message)
        response=self.wait(lambda message:message.get("view")==view and (
            message["type"]=="content_error" or message["type"] in ("view","badge") and ready(message)
        ))
        if response["type"]=="content_error":raise AssertionError(f"{self.manifest['id']}: {response['error']}")
        return response

    def acknowledge_visual(self, write):
        assert write["context"]=="fixture" and write["view"]=="page",write
        assert write["expected_revision"]==self.visual_revision,write
        self.visual_revision+=1
        self.visual_values=write["values"]
        self.send({"type":"visual_preferences_result", "id":write["id"],
                   "revision":self.visual_revision, "values":self.visual_values, "error":None})

    def action(self,view,action,value,sequence=1):
        self.send({"type":"action","view":view,"action":action,"value":value,"sequence":sequence})

    def _fail_reader(self, error):
        self.reported_reader_failure = True
        detail = ("extension stdout read failed" if isinstance(error, OSError)
                  else "extension emitted an invalid NDJSON frame")
        raise AssertionError(f"{self.manifest['id']}: {detail}") from error

    def _release(self):
        try:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait(timeout=5)
        finally:
            try:
                if self.stderr_preview is None:
                    self.process.stderr.close()
                else:
                    self.stderr_preview.finish()
            finally:
                try:
                    if self.reader is not None:
                        self.reader.join(timeout=5)
                    with contextlib.suppress(BrokenPipeError):
                        self.process.stdin.close()
                    self.process.stdout.close()
                finally:
                    self.temporary.cleanup()

    def close(self):
        try:
            self.process.stdin.close()
            self.process.wait(timeout=10)
        finally:
            self._release()
        error = self.stderr_preview.excerpt()
        if self.process.returncode or error: raise AssertionError(f"{self.manifest['id']}: {error}")
        if self.reader_failure is not None and not self.reported_reader_failure:
            self._fail_reader(self.reader_failure)


def exercise_plan(process, server):
    """Exercise the composer widget, its popup, settings and compact history."""
    surfaces = process.manifest["surfaces"]
    assert surfaces["badge"]["place"] == "composer_controls_start"
    assert surfaces["badge"]["initially_hidden"] is True and "activity" not in surfaces
    views={"badge", "popup", "page"}

    def settled(message):
        return message.get("root", {}).get("type") != "loading"

    def replies():
        pending=set(views)
        result={}
        while pending:
            response=process.wait(lambda message: message.get("view") in pending
                                  and message["type"] in ("view", "badge") and settled(message))
            pending.remove(response["view"])
            result[response["view"]]=response
        return result

    def snapshot(entries):
        process.send({"type":"session_snapshot","session_dir":"/session", "state":state(), "entries":entries})
        return replies()

    def texts(response):
        return [node["text"] for node in walk(response["root"]) if node.get("type")=="text"]

    reads=len(READS)
    badge=process.render("badge")
    popup=process.render("popup")
    assert badge["hidden"] is False and badge["title"]=="План 1/2",badge
    assert badge["lines"] == [],badge
    assert texts(popup)==["One", "Two"],popup
    empty=snapshot([])
    assert empty["badge"]["hidden"] is True and not texts(empty["popup"]),empty
    denied=entry()
    denied["tool"]["status"]="denied"
    denied["tool"]["args"]={"plan":[{"step":"Rejected", "status":"pending"}]}
    accepted=snapshot([entry(), denied])
    assert accepted["badge"]["title"]=="План 1/2" and texts(accepted["popup"])==["One", "Two"],accepted
    boundary=snapshot([entry(), None, {"role":"user"}, None])
    assert boundary["badge"]["hidden"] is True,boundary
    process.send({"type":"session_update", "session_dir":"/session", "update":{
        "type":"entries", "start":3, "removed":1, "entries":[entry()]
    }})
    patched=replies()
    assert patched["badge"]["title"]=="План 1/2" and texts(patched["popup"])==["One", "Two"],patched
    cleared=entry()
    cleared["tool"]["args"]={"plan":[]}
    assert snapshot([entry(), cleared])["badge"]["hidden"] is True
    # The authoritative plan exists before every row of this resident window.
    resident=[{"role":"user"}]+[None]*50
    snapshot(resident)
    assert len(READS)==reads,READS[reads:]
    server.tool_state=historical_tool_state()
    process.action("page", "visibility", "always", sequence=7)
    process.acknowledge_visual(process.wait(lambda message: message["type"]=="set_visual_preferences"))
    always=replies()
    assert always["page"]["sequence"]==7,always["page"]
    assert always["badge"]["hidden"] is False and always["badge"]["title"]=="План 1/1",always
    assert texts(always["popup"])==["Historical plan outside resident window"],always
    assert process.visual_values["visibility"]=="always"
    assert not (process.config_home/"dev.proteus.native/extension-preferences").exists()
    assert READS[reads:]==[("/history/tool-state", "/session")],READS[reads:]
    assert TOOL_QUERIES[-1]==("update_plan", "/session"),TOOL_QUERIES
    process.render("badge")
    process.render("popup")
    process.send({"type":"session_update", "session_dir":"/session", "update":{
        "type":"entries", "start":len(resident), "removed":0, "entries":[None]
    }})
    replies()
    assert READS[reads:]==[("/history/tool-state", "/session")],READS[reads:]

    # Same session instance, different window preferences. Its Current badge
    # must not discard history the Always badge and popup are still using.
    process.send({"type":"context", "context":"other-window", "workspace":"/workspace",
                  "session_dir":"/session", "window_visual":{"revision":1,"preferences":{}}})

    def current_badge():
        process.send({"type":"render", "context":"other-window", "surface":"badge",
                      "view":"current-badge", "session_dir":"/session"})
        message = process.wait(lambda message: message.get("view")=="current-badge")
        assert message["hidden"] is True, message

    current_badge()
    assert texts(process.render("popup"))==["Historical plan outside resident window"]
    assert READS[reads:]==[("/history/tool-state", "/session")],READS[reads:]

    # An idle cold cache remains visible and can recover without another event.
    server.tool_state_status=409
    unavailable=snapshot(resident)
    assert unavailable["badge"]["hidden"] is False and unavailable["badge"]["title"]=="План недоступен",unavailable
    assert any(node.get("action")=="retry_plan" for node in walk(unavailable["popup"]["root"])),unavailable
    assert "0/0" not in json.dumps(unavailable, ensure_ascii=False),unavailable
    current_badge()
    process.render("badge")
    process.render("popup")
    assert READS[reads:]==[("/history/tool-state", "/session")]*2,READS[reads:]
    server.tool_state_status=200
    process.action("popup", "retry_plan", None, sequence=9)
    recovered=replies()
    assert recovered["popup"]["sequence"]==9 and recovered["badge"]["title"]=="План 1/1",recovered
    assert texts(recovered["popup"])==["Historical plan outside resident window"],recovered
    assert READS[reads:]==[("/history/tool-state", "/session")]*3,READS[reads:]

    # The second click can arrive after the first recovered the plan. It is not
    # a Refresh command and must not discard success for the other open surface.
    server.tool_state_status=409
    process.action("popup", "retry_plan", None, sequence=10)
    kept=replies()
    assert kept["popup"]["sequence"]==10 and kept["badge"]["title"]=="План 1/1",kept
    assert texts(kept["popup"])==texts(recovered["popup"]),kept
    assert READS[reads:]==[("/history/tool-state", "/session")]*3,READS[reads:]
    server.tool_state_status=200

    # Releasing one consumer preserves the result; releasing the last one
    # must drop it even though the settings page and Current badge stay open.
    process.send({"type":"close", "view":"badge"})
    assert texts(process.render("popup"))==["Historical plan outside resident window"]
    assert READS[reads:]==[("/history/tool-state", "/session")]*3,READS[reads:]
    process.send({"type":"close", "view":"popup"})
    server.tool_state=historical_tool_state()
    server.tool_state["tool"]["args"]["plan"][0]["step"]="Fresh after last close"
    assert texts(process.render("popup", ready=settled))==["Fresh after last close"]
    process.render("badge")
    assert READS[reads:]==[("/history/tool-state", "/session")]*4,READS[reads:]

    process.action("page", "reset_visibility", None, sequence=8)
    process.acknowledge_visual(process.wait(lambda message: message["type"]=="set_visual_preferences"))
    reset=replies()
    assert reset["page"]["sequence"]==8 and reset["badge"]["hidden"] is True,reset
    assert "visibility" not in process.visual_values
    assert not (process.config_home/"dev.proteus.native/extension-preferences").exists()
    assert READS[reads:]==[("/history/tool-state", "/session")]*4,READS[reads:]


    # Session routing belongs to the SDK: same epochs and entries, distinct
    # stored plans. Keep both popups mounted and revisit the first one.
    previous_tool=server.tool_state
    def scoped_plan(scope, session):
        before=len(READS)
        server.tool_state=historical_tool_state()
        server.tool_state["tool"]["args"]["plan"][0]["step"]=scope
        process.send({"type":"render", "context":scope, "session_dir":session, "view":scope, "surface":"popup"})
        frame=process.wait(lambda m: m["type"]=="view" and m.get("view")==scope and settled(m))
        assert frame["session_dir"]==session,frame
        assert all(row==("/history/tool-state",session) for row in READS[before:]),READS[before:]
        return texts(frame)
    start=len(READS)
    for scope,session in (("plan-a","/plan/a"),("plan-b","/plan/b")):
        process.send({"type":"context", "context":scope, "session_dir":session,
                      "window_visual":{"revision":1,"preferences":{"visibility":"always"}}})
        process.send({"type":"session_snapshot","context":scope,"session_dir":session,"state":state(),"entries":[]})
        assert scoped_plan(scope,session)==[scope]
    assert scoped_plan("plan-a","/plan/a")==["plan-a"]
    assert scoped_plan("plan-b","/plan/b")==["plan-b"]
    assert READS[start:]==[("/history/tool-state","/plan/a"),("/history/tool-state","/plan/b")],READS[start:]
    # An authoritative full snapshot of A, even with identical resident rows,
    # still reloads A. It must neither expire nor reload the mounted B.
    server.tool_state["tool"]["args"]["plan"][0]["step"]="A after own snapshot"
    process.send({"type":"session_snapshot","context":"plan-a","session_dir":"/plan/a","state":state(),"entries":[]})
    own=process.wait(lambda m: m.get("view")=="plan-a" and m["type"]=="view" and settled(m))
    assert texts(own)==["A after own snapshot"],own
    assert scoped_plan("plan-b","/plan/b")==["plan-b"]
    assert READS[start:]==[("/history/tool-state",s) for s in ("/plan/a","/plan/b","/plan/a")],READS[start:]
    server.tool_state=previous_tool
    for scope in ("plan-a","plan-b"):
        process.send({"type":"close","view":scope})


def exercise_metric_widget(process, identity):
    def change_setting(key, value, expected, sequence):
        process.action("page", key, value, sequence=sequence)
        write = process.wait(lambda message: message["type"] == "set_visual_preferences")
        assert write["values"] == expected, write
        process.acknowledge_visual(write)

    def badge(session, predicate):
        return process.wait(lambda message: message["type"] == "badge"
                            and message.get("session_dir") == session and predicate(message))

    if identity == "context":
        popup = next(message["root"] for message in process.wire if message.get("view") == "popup"
                     and message["root"]["type"] != "loading")
        assert popup["type"] == "stack", popup
        assert [node["type"] for node in popup["children"]] == ["text", "text", "cells"], popup
        headline, footer, grid = popup["children"]
        assert headline["text"] == "Занято 10\u202f000 / 200\u202f000 · 5.0%", headline
        assert footer["text"] == "Свободно 190\u202f000 · Автокомпакт 180\u202f000", footer
        assert grid["columns"] == 16, grid
        if "widgets.cells.legend.v1" in process.features:
            assert grid["legend"] is False, grid
        else:
            assert "legend" not in grid, grid
        segments = grid["segments"]
        assert [(part["label"], part["value"]) for part in segments] == [
            ("история сообщений", "≈ 10k"),
            ("до автокомпакта", "170k"),
            ("резерв автокомпакта", "20k"),
        ], grid
        assert segments[0]["detail"] == "≈ 5.0%", segments[0]
        # Equal badge counters do not imply an equal detailed report after a turn.
        before = len(CONTEXT_VIEWS)
        start = len(READS)
        for event in ("navigation_changed", "run_settled"):
            process.send({"type": "event", "event": event, "session_dir": "/session"})
            process.wait(lambda message: message.get("type") == "view" and message.get("view") == "popup"
                         and message["root"]["type"] == "stack")
        assert READS[start:] == [("/context", "/session")], READS[start:]
        assert CONTEXT_VIEWS[before:] == [["usage"]], CONTEXT_VIEWS[before:]

    if identity == "tps":
        regular = next(message for message in process.wire if message.get("type") == "badge"
                       and message["face"].get("text") == "1000 TPS")
        assert regular["session_dir"] == "/session", regular
        popup = next(message["root"] for message in process.wire if message.get("view") == "popup")
        assert all(node["size"] == "small" for node in walk(popup) if node["type"] == "text"), popup
        change_setting("precision", "decimal", {"precision": "decimal"}, 1)
        badge("/session", lambda message: message["face"]["text"] == "1000,0 TPS")
        popup = process.render("popup", lambda message:
            message["root"]["children"][0]["text"] == "1000,0 TPS"
            and any(n.get("text", "").startswith("AVG · ") for n in walk(message["root"])))
        assert any(node.get("text") == "AVG · 1000,0 TPS" for node in walk(popup["root"])), popup
        change_setting("precision", "whole", {}, 2)
        badge("/session", lambda message: message["face"]["text"] == "1000 TPS")
        for session,expected in (("/tps-legacy","— TPS"),("/tps-missing","— TPS")):
            process.send({"type":"context","session_dir":session,"workspace":"/workspace"})
            process.send({"type":"session_snapshot","session_dir":session,"state":state(),"entries":[]})
            response = badge(session, lambda message: message["title"] == "Не удалось получить TPS")
            assert response["face"]["text"] == expected,response
        assert ("/usage/latest","/session") in READS,READS
        assert ("/usage","/session") in READS,READS
        assert ("/usage","/tps-legacy") not in READS,READS
        assert ("/usage","/tps-missing") not in READS,READS

    page = next(message for message in process.wire if message.get("view") == "page")
    selectors = {node["id"]: node for node in walk(page["root"]) if node["type"] == "select"}
    assert [option["value"] for option in selectors["hide_when_empty"]["options"]] == [True, False]
    if identity == "tps":
        assert [option["value"] for option in selectors["precision"]["options"]] == ["whole", "decimal"]
    else:
        assert [option["value"] for option in selectors["ring_display"]["options"]] == ["ring_number", "ring", "number"]
        change_setting("ring_display", "number", {"ring_display": "number"}, 1)
        response = badge("/session", lambda message: message["face"].get("display") == "number")
        assert response["face"]["percent"] == (20 if identity == "quota" else 14021 / 200000 * 100)
        change_setting("reset_ring_display", None, {}, 2)
        badge("/session", lambda message: message["face"]["type"] == "ring" and "display" not in message["face"])

    # Only the badges need empty-session data. Leaving the detail views
    # open starts async requests that can outlive the process and appear
    # in the next preview's HTTP counters.
    if identity in {"context", "tps"}:
        process.send({"type": "close", "view": "popup"})
    badge_reads = len(READS)
    process.send({"type": "context", "workspace": "/workspace", "session_dir": "/empty-metrics"})
    empty_state = state()
    empty_state["context"] = None
    process.send({"type": "session_snapshot", "session_dir": "/empty-metrics", "state": empty_state, "entries": []})
    response = badge("/empty-metrics", lambda _: True)
    assert response["hidden"] == (identity == "tps"), response
    hide = identity != "tps"
    change_setting("hide_when_empty", hide, {"hide_when_empty": hide}, 3)
    badge("/empty-metrics", lambda message: message["hidden"] == hide)
    if identity == "tps":
        assert ("/usage", "/empty-metrics") not in READS[badge_reads:], READS[badge_reads:]
    if identity == "context":
        empty_state["context"] = {"used": 0, "max": 200000, "trigger": 0}
        process.send({"type": "session_snapshot", "session_dir": "/empty-metrics", "state": empty_state, "entries": []})
        response = badge("/empty-metrics", lambda message: message["face"]["type"] == "ring")
        assert not response["hidden"] and response["face"]["percent"] == 0, response
        assert response["face"]["tone"] == "muted", response
        assert not any("Автокомпакт" in line for line in response["lines"]), response
        assert len(READS) == badge_reads, READS[badge_reads:]
    if identity == "quota":
        control = next(node["control"] for node in walk(page["root"]) if node.get("id") == "zero-credits")
        assert control["checked"] is True, control
        session = "/zero-credits"

        def credit_views(hidden):
            def visible_result(message):
                if message.get("session_dir") != session:
                    return False
                if message.get("view") == "badge":
                    return ("Загрузка…" not in message["lines"]
                            and message["hidden"] is hidden
                            and ("Кредиты: 0" in message["lines"]) is (not hidden))
                if message.get("view") == "popup":
                    nodes = list(walk(message["root"]))
                    return (not any(node.get("text") == "Загрузка…" for node in nodes)
                            and any(node.get("text") == "Кредиты · 0" for node in nodes) is (not hidden))
                return False

            views = {}
            while len(views) < 2:
                message = process.wait(visible_result)
                views[message["view"]] = message
            quota_badge = views["badge"]
            assert quota_badge["hidden"] is hidden, quota_badge
            assert ("Кредиты: 0" in quota_badge["lines"]) is (not hidden), quota_badge
            assert any(node.get("text") == "Кредиты · 0" for node in walk(views["popup"]["root"])) is (not hidden)

        process.send({"type": "context", "workspace": "/workspace", "session_dir": session})
        process.send({"type": "session_snapshot", "session_dir": session, "state": state(), "entries": []})
        credit_views(True)
        change_setting("hide_zero_credits", {"checked": False},
                       {"hide_when_empty": True, "hide_zero_credits": False}, 4)
        credit_views(False)
        change_setting("reset_hide_zero_credits", None, {"hide_when_empty": True}, 5)
        credit_views(True)


def exercise_model(process, initial_effort):
    def badge(label):
        return process.wait(lambda message: message["type"] == "badge"
                            and message["face"].get("text") == label)

    def select(model, sequence, default=None, options=None):
        process.action("popup", "model", model, sequence=sequence)
        command = process.wait(lambda message: message["type"] == "set_session")
        assert command["setting"] == {"id": "model", "value": model}, command
        summary = process.wait(lambda message: message["type"] == "view"
                               and message.get("view") == "popup"
                               and message.get("sequence") == sequence)
        assert summary["root"]["transition"] == "summary", summary
        steps = [node for node in walk(summary["root"]) if node["type"] == "steps"]
        if options and "widgets.steps.state.v1" in process.features:
            assert len(steps) == 1, summary
            assert steps[0]["options"] == options and steps[0]["disabled"], summary
            assert steps[0]["selected"] == options.index(default), summary
        else:
            assert not steps, summary
        assert not any(node.get("text", "").startswith("Доступно:") for node in walk(summary["root"])), summary
        return command

    def result(command, config=None, error=None):
        process.send({"type": "command_result", "id": command["id"],
                      "session_dir": "/session", "config": config, "error": error})

    config = state()["config"]
    effort = next(setting["control"] for setting in config["session_settings"]
                  if setting["id"] == "reasoning_effort")
    effort["value"] = "effort:low"
    config["model_options"].append({"provider": "opencode", "name": "first-choice",
                                    "reasoning_efforts": ["medium", "high"],
                                    "default_reasoning_effort": "high"})
    result(initial_effort, config)
    badge("gpt-6-astra · low")

    # Delay the replies until both the popup and compact caption have
    # changed. The selector must take another choice in that interval.
    first = select({"provider": "opencode", "model": "first-choice"}, 2, "high", ["medium", "high"])
    assert "Переключаем модель" in badge("first-choice · high")["lines"]
    process.action("popup", "models", None, sequence=3)
    choices = process.wait(lambda message: message.get("view") == "popup"
                           and message.get("sequence") == 3)
    assert choices["root"]["transition"] == "models", choices
    latest = select({"provider": "fixture", "model": "latest-choice"}, 4)
    badge("latest-choice")
    config["model"].update(provider="opencode", name="first-choice")
    model_control = next(setting["control"] for setting in config["session_settings"]
                         if setting["id"] == "model")
    model_control["value"] = "first-choice"
    effort["value"] = "effort:medium"
    effort["options"][1] = {"value": "effort:medium", "name": "medium"}
    result(first, config)
    badge("latest-choice")
    result(latest, error="fixture rejection")
    assert "fixture rejection" in badge("first-choice · medium")["lines"]

    confirmed = select("confirmed-choice", 5)
    badge("confirmed-choice")
    config["model"]["name"] = "confirmed-choice"
    model_control["value"] = "confirmed-choice"
    result(confirmed, config)
    assert "Переключаем модель" not in badge("confirmed-choice · medium")["lines"]

    config["model_options"].append({"provider": "opencode", "name": "confirmed-choice",
                                    "reasoning_efforts": ["high", "medium"]})
    effort["value"] = "_default"
    update = state()
    update["config"] = config
    process.send({"type": "session_update", "session_dir": "/session",
                  "update": {"type": "state", "state": update}})
    fallback = process.wait(lambda message: message["type"] == "set_session")
    assert fallback["setting"] == {
        "id": "reasoning_effort",
        "value": {
            "model": {"provider": "opencode", "model": "confirmed-choice"},
            "if_unset": "effort:medium",
        },
    }, fallback
    effort["value"] = "effort:medium"
    result(fallback, config)
    automatic = process.wait(lambda message: message.get("view") == "popup" and any(
        node["type"] == "steps" and "medium" in node["options"]
        and ("widgets.steps.state.v1" not in process.features
             or node["selected"] == node["options"].index("medium"))
        for node in walk(message["root"])))
    steps = next(node for node in walk(automatic["root"]) if node["type"] == "steps")
    assert all(node.get("action") != "setting:behavior_mode" for node in walk(automatic["root"])), automatic
    process.action("popup", "effort", steps["options"].index("high"), sequence=6)
    explicit = process.wait(lambda message: message["type"] == "set_session")
    assert explicit["view"] == "popup" and explicit["setting"] == {
        "id": "reasoning_effort", "value": "effort:high"
    }, explicit
    effort["value"] = "effort:high"
    result(explicit, config)
    badge("confirmed-choice · high")
    process.action("popup", "models", None, sequence=7)
    models = process.wait(lambda message: message.get("view") == "popup" and message.get("sequence") == 7)
    if "widgets.popup_layout.v1" in process.features:
        assert models["root"]["popup_layout"] == {"width": "fixed", "page": "child"}, models
    process.action("popup", "escape", None, sequence=8)
    summary = process.wait(lambda message: message.get("view") == "popup" and message.get("sequence") == 8)
    assert any(node["type"] == "steps" for node in walk(summary["root"])), summary
    assert [message["id"] for message in process.wire if message["type"] == "set_session"] == [
        command["id"] for command in [initial_effort, first, latest, confirmed, fallback, explicit]
    ]


def exercise_badge_preview(preview, response, identity):
    def face(response):
        samples = [node["face"] for node in walk(response["root"])
                   if node.get("type") == "badge_preview"]
        assert len(samples) == 1, response
        return samples[0]

    def next_preview():
        return preview.wait(lambda message: message.get("view") == "preview" and message["type"] == "view")

    sample = face(response)
    if identity in {"context", "quota"}:
        assert sample["type"] == "ring" and "display" not in sample, sample
        expected = 28.75 if identity == "context" else 42
        assert abs(sample["percent"] - expected) < 1e-6, sample
        if identity == "quota":
            assert not any(node.get("text") == "Кредиты · 0" for node in walk(response["root"]))
        preview.visual_revision += 1
        preview.visual_values = {"ring_display": "number" if identity == "context" else "ring"}
        if identity == "quota":
            preview.visual_values["hide_zero_credits"] = False
        preview.send({"type": "context", "workspace": "", "session_dir": None})
        updated = next_preview()
        assert face(updated) == {**sample, "display": preview.visual_values["ring_display"]}, updated
        if identity == "quota":
            assert any(node.get("text") == "Кредиты · 0" for node in walk(updated["root"]))
    else:
        expected = {"git": "main", "mode": "По умолчанию", "model": "Модель A", "tps": "48 TPS"}
        assert sample["type"] == "text" and expected[identity] in sample["text"], sample
        if identity == "mode":
            preview.action("preview", "behavior_mode", "review")
            assert face(next_preview())["text"] == "Ревью"
        if identity == "model":
            assert sample["text"] == "Модель A · high", sample
            preview.action("preview", "model", "Модель B")
            assert face(next_preview())["text"] == "Модель B · low"


def require_ready(packages):
    """Capture the checked manifests without triggering a build."""
    manifests = sorted(Path(packages).glob("*/extension.json"))
    if not manifests:
        raise SystemExit(f"No extension manifests in {packages}; prepare them with python3 tests/wire.py --build")
    prepared = []
    for manifest in manifests:
        try:
            spec = json.loads(manifest.read_text(encoding="utf-8"))
            command = spec["command"]
            if not isinstance(command, list) or not command or not all(isinstance(arg, str) for arg in command):
                raise ValueError("command must be a nonempty string array")
            program = Path(command[0])
            if program.is_absolute() or "/" in command[0] or "\\" in command[0]:
                program = program if program.is_absolute() else manifest.parent / program
                ready = program.is_file() and os.access(program, os.X_OK)
            else:
                search_path = None
                if os.name == "posix":
                    # Popen changes to the package directory before exec.
                    # A relative (or empty) PATH entry is relative to that cwd.
                    search_path = os.pathsep.join(
                        str(manifest.parent.absolute() / directory)
                        for directory in os.get_exec_path()
                    )
                ready = shutil.which(command[0], path=search_path) is not None
            if not ready:
                raise ValueError(f"missing executable {command[0]}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise SystemExit(f"Extension {manifest.parent.name}: {error}; prepare explicitly with python3 tests/wire.py --build") from error
        prepared.append((manifest.parent, spec))
    return prepared


@contextlib.contextmanager
def api_server():
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Api) as server:
        server.git_staging={}
        server.git_lock=threading.Lock()
        # Only the local fixture needs to stop promptly; the stdlib
        # default can leave each exercise waiting up to half a second.
        thread = threading.Thread(target=server.serve_forever,
                                  kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def exercise(packages=PACKAGES, *, keep_wire=True):
    def file_rows(message):
        if message["type"] != "view" or message.get("view") != "panel":
            return []
        children = message["root"].get("children", [])
        return children[-1].get("rows", []) if children else []

    def tree_ready(message):
        return any(row["id"] == "src" and row["label"] == "src/lib" for row in file_rows(message))

    def check_folder(process, session, message):
        # A folded label may already say src/lib while its child listing
        # is still in flight. Check the actual leaf before changing session.
        folder = next(row for row in file_rows(message) if row["id"] == "src")
        if not folder["expanded"]:
            process.action("panel", "files", {"id": "src", "event": "select"})
        elif any(row["id"] == "src/lib/mod.rs" for row in file_rows(message)):
            return
        process.wait(lambda response: response.get("session_dir") == session and any(
            row["id"] == "src/lib/mod.rs" for row in file_rows(response)))

    prepared = require_ready(packages)
    wire = [] if keep_wire else None
    frame_count = 0

    def record(frames):
        nonlocal frame_count
        if wire is None:
            frame_count += len(frames)
        else:
            wire.extend(frames)

    with api_server() as server:
        for package, manifest in prepared:
            read_start=len(READS)
            process=Process(package,f"http://127.0.0.1:{server.server_port}",manifest=manifest)
            try:
                identity=package.name
                surfaces=process.manifest["surfaces"]
                if identity=="git":
                    # A new commit tab needs the object, not a live worktree
                    # snapshot. A later working-tree view still loads status.
                    independent=Process(package,f"http://127.0.0.1:{server.server_port}",manifest=manifest)
                    try:
                        start=len(READS)
                        independent.send({"type":"render","surface":"document","view":"cold-commit",
                                          "session_dir":"/session","argument":"Коммит bbbbbbb"})
                        commit=independent.wait(lambda msg:msg.get("view")=="cold-commit" and msg["type"]=="view")
                        assert commit["title"]=="Commit bbbbbbb", commit
                        assert any(node["type"]=="diff" for node in walk(commit["root"])), commit
                        assert READS[start:]==[("/workspace/commit","/session")], READS[start:]
                        start=len(READS)
                        independent.render("document")
                        assert READS[start:]==[("/workspace/changes","/session"),("/workspace/diff","/session")], READS[start:]
                    finally:
                        independent.close()
                    process.render("badge")
                    start=len(READS)
                    popup=process.render("popup")
                    branches=next(node for node in walk(popup["root"]) if node["type"]=="picker")
                    assert READS[start:]==[("/workspace/branches", "/session")], READS[start:]
                    assert [option["value"] for option in branches["options"] if option["selected"]]==["main"], branches
                if "activity" in surfaces:
                    process.render("badge")
                for surface in surfaces:
                    if surface not in ("preview", "activity") and not (
                        identity=="git" and surface in ("badge", "popup")
                    ) and not (
                        identity=="usage" and surface=="page"
                    ):
                        # The first asynchronous popup frame has no report yet.
                        # Keep that frame in the protocol trace and check its successor.
                        if identity=="tps" and surface=="badge":
                            process.render(surface, lambda message: message["face"].get("text") == "1000 TPS")
                        elif identity=="context" and surface=="popup":
                            process.render(surface, lambda message: message["root"]["type"] != "loading")
                        elif identity=="usage" and surface=="popup":
                            process.render(surface, lambda message:
                                any(n.get("text") == "Вход 10 000" for n in walk(message["root"])))
                        elif identity=="files" and surface=="panel":
                            process.render(surface, tree_ready)
                        else:
                            process.render(surface)
                if identity=="plan":
                    exercise_plan(process, server)
                elif identity in {"tps", "context", "quota"}:
                    exercise_metric_widget(process, identity)
                elif identity=="mode":
                    badge=next(message for message in process.wire if message.get("type")=="badge")
                    assert badge["lines"]==["Разрешения: Тестовое разрешение: normal"],badge
                    popup=next(message for message in process.wire if message.get("type")=="view" and message.get("view")=="popup")
                    pickers={node["id"]:node for node in walk(popup["root"]) if node.get("type")=="picker"}
                    chooser=pickers["permission-modes"]
                    assert chooser["search"] is False and chooser["title"]=="Разрешения",chooser
                    behavior=pickers["behavior-modes"]
                    assert behavior["search"] is False and behavior["action"]=="behavior_mode",behavior
                    assert not any(node.get("type")=="choice" for node in walk(popup["root"])),popup
                    process.action("popup","behavior_mode","review")
                    command=process.wait(lambda message:message["type"]=="set_session")
                    assert command["session_dir"]=="/session" and command["setting"]=={"id":"behavior_mode","value":"review"}
                    process.action("popup","mode","plan")
                    command=process.wait(lambda message:message["type"]=="set_session")
                    assert command["session_dir"]=="/session" and command["setting"]=={"id":"mode","value":"plan"}
                elif identity=="model":
                    process.action("popup","effort",0)
                    effort=process.wait(lambda message:message["type"]=="set_session")
                    assert effort["setting"]=={"id":"reasoning_effort","value":"effort:low"}
                    exercise_model(process, effort)
                elif identity=="files":
                    process.action("panel","files",{"id":"src","event":"select"})
                    expanded=process.wait(lambda message:message.get("sequence")==1 and any(
                        row["id"]=="src/lib/mod.rs" for row in file_rows(message)))
                    rows=file_rows(expanded)
                    assert [row["label"] for row in rows]==["workspace","src/lib","mod.rs","sample.py"],rows
                    assert (rows[3]["tone"],rows[3]["icon"],rows[3]["icon_tone"])==("default","file-code","warning"),rows
                    assert rows[1]["expanded"] and not rows[1]["selected"],rows
                    process.action("panel","files",{"id":"sample.py","event":"open"})
                    assert process.wait(lambda message:message["type"]=="open_document")["argument"]=="sample.py"
                    process.action("panel","new-file",{"value":"src/lib","text":"new.rs"})
                    assert process.wait(lambda message:message["type"]=="open_document")["argument"]=="src/lib/new.rs"
                    assert WRITES[-1]==("/workspace/create",{"session_dir":"/session","path":"src/lib/new.rs","kind":"file"}),WRITES
                    process.action("panel","rename",{"value":"sample.py","text":"renamed.py"})
                    retarget=process.wait(lambda message:message["type"]=="retarget_document")
                    assert retarget=={"type":"retarget_document","context":"fixture","from":"sample.py","to":"renamed.py"},retarget
                    # The initial hello.workspace stays /workspace. A later
                    # session must use its own metadata for labels and paths.
                    process.send({"type":"render","surface":"panel","view":"panel","session_dir":"/other-session"})
                    other=process.wait(lambda message:message.get("session_dir")=="/other-session" and tree_ready(message)
                                       and any(row["id"]=="sample.py" for row in file_rows(message)))
                    root=file_rows(other)[0]
                    assert (root["label"],root["hint"])==("other-workspace","/other-workspace"),root
                    assert any(item.get("action")=="copy" and item.get("value")=="/other-workspace"
                               for item in root["menu"]),root
                    assert ROOT_LISTS.count("/other-session")==1,ROOT_LISTS
                    check_folder(process, "/other-session", other)
                    process.send({"type":"render","surface":"panel","view":"panel","session_dir":"/legacy-session"})
                    legacy=process.wait(lambda message:message.get("session_dir")=="/legacy-session" and tree_ready(message)
                                        and any(row.get("hint")==root["hint"] for row in file_rows(message)))
                    assert file_rows(legacy)[0] == root, legacy
                    check_folder(process, "/legacy-session", legacy)
                    reads=READS[read_start:]
                    catalog_reads=[session for path,session in reads if path=="/sessions/current"]
                    assert catalog_reads == ["/legacy-session"],reads
                    assert not any(path=="/config" for path,_ in reads),reads
                    assert ("/workspace/changes/paths","/session") in reads,reads
                    assert not any(path=="/workspace/changes" for path,_ in reads),reads
                    for session,expected_tone in (("/git-legacy","warning"),("/git-missing","default")):
                        process.send({"type":"render","surface":"panel","view":"panel","session_dir":session})
                        message=process.wait(lambda message:message.get("session_dir")==session and tree_ready(message) and any(
                            row["id"]=="sample.py" and row["icon_tone"]==expected_tone
                            for row in file_rows(message)))
                        file=next(row for row in file_rows(message) if row["id"]=="sample.py")
                        assert file["icon_tone"]==expected_tone,file
                        check_folder(process, session, message)
                    git_reads=[entry for entry in READS[read_start:] if entry[0].startswith("/workspace/changes")]
                    assert ("/workspace/changes","/git-legacy") in git_reads,git_reads
                    assert not any(path=="/workspace/changes" and session!="/git-legacy"
                                   for path,session in git_reads),git_reads
                elif identity=="usage":
                    assert manifest.get("session_events") is True and manifest.get("session_entries") is False, manifest
                    assert "session.state_only.v1" in manifest["required_features"], manifest
                    start = len(READS)
                    badge = process.render("badge")
                    assert badge["face"]["text"] == "Объём" and badge["face"]["icon"] is True, badge
                    assert badge.get("lines", []) == [], badge
                    assert READS[start:] == [], READS[start:]
                    popup = next(message["root"] for message in reversed(process.wire) if message.get("view") == "popup")
                    assert [node["text"] for node in popup["children"]] == [
                        "Вход 10 000", "Выход 1 000", "Cache hit 20 %", "Стоимость ≈ $0.132",
                    ], popup
                    assert all(node["type"] == "text" and node["size"] == "small" for node in popup["children"]), popup
                    assert READS[read_start:].count(("/usage/summary", "/session")) == 1, READS[read_start:]
                    assert USAGE_SOURCES[-1] is None, USAGE_SOURCES
                    assert not any(path in ("/context", "/usage") for path, _ in READS[read_start:]), READS[read_start:]
                    assert "document" not in surfaces, surfaces
                    assert surfaces["page"]["embedded"] is True, surfaces
                    settings = Process(package, "", preview=True, manifest=manifest)
                    try:
                        start = len(READS)
                        settings.send({"type":"render", "surface":"page", "view":"page", "session_dir":None})
                        page = settings.wait(lambda message: message.get("view") == "page" and message["type"] == "view")["root"]
                        assert {node["type"] for node in walk(page)} == {"stack", "setting_row", "select"}, page
                        selects = {node["id"]: node["options"] for node in walk(page) if node["type"] == "select"}
                        assert set(selects) == {"badge_display", "badge_length", "badge_labels"}, selects
                        options = selects["badge_display"]
                        assert [option["value"] for option in options] == ["title", "icon", "cache", "input", "output", "all"], options
                        assert options[2]["label"] == "Cache hit", options
                        assert [option["value"] for option in options if option["selected"]] == ["title"], options
                        assert READS[start:] == [], READS[start:]
                        expected = {}
                        defaults = {"badge_display": "title", "badge_length": "compact", "badge_labels": "named"}
                        for sequence, (key, value, text) in enumerate([
                            ("badge_display", "icon", None),
                            ("badge_display", "cache", "20%"),
                            ("badge_display", "input", "10k"),
                            ("badge_display", "output", "1k"),
                            ("badge_display", "all", "Cache hit 20% · Вх 10k · Вых 1k"),
                            ("badge_length", "exact", "Cache hit 20% · Вх 10 000 · Вых 1 000"),
                            ("badge_labels", "bare", "20% · 10 000 · 1 000"),
                            ("badge_length", "compact", "20% · 10k · 1k"),
                            ("badge_labels", "named", "Cache hit 20% · Вх 10k · Вых 1k"),
                            ("badge_display", "title", "Объём"),
                        ], start=1):
                            settings.action("page", key, value, sequence=sequence)
                            write = settings.wait(lambda message: message["type"] == "set_visual_preferences")
                            if value == defaults[key]:
                                expected.pop(key)
                            else:
                                expected[key] = value
                            assert write["values"] == expected, write
                            settings.acknowledge_visual(write)
                            settings.wait(lambda message: message.get("view") == "page" and message["type"] == "view"
                                          and any(option["selected"] and option["value"] == value
                                                  for node in walk(message["root"]) if node.get("id") == key and node["type"] == "select"
                                                  for option in node["options"]))
                            process.send({"type":"context", "session_dir":"/session", "workspace":"/workspace",
                                          "window_visual":{"revision":settings.visual_revision,"preferences":settings.visual_values}})
                            badge = process.wait(lambda message: message["type"] == "badge" and (
                                message["face"]["type"] == "icon" if text is None else message["face"].get("text") == text))
                            if text is not None:
                                assert badge["face"]["icon"] is (text == "Объём"), badge
                    finally:
                        settings.close()
                    restored = Process(package, f"http://127.0.0.1:{server.server_port}", manifest=manifest)
                    try:
                        restored.send({"type":"context", "session_dir":"/session", "workspace":"/workspace",
                                       "window_visual":{"revision":1,"preferences":{"badge_display":"all"}}})
                        start = len(READS)
                        source_start = len(USAGE_SOURCES)
                        badge = restored.render("badge", lambda m: m["face"].get("text") != "Объём")
                        assert badge["face"]["text"] == "Cache hit 20% · Вх 10k · Вых 1k", badge
                        restored.render("popup")
                        assert READS[start:] == [("/usage/summary", "/session")], READS[start:]
                        assert USAGE_SOURCES[source_start:] == [None], USAGE_SOURCES
                        # Reannouncing the same chat and varying only live TPS must
                        # not turn state-only updates into storage reads.
                        for tps in (10, 20, 30):
                            restored.send({"type":"session_snapshot", "session_dir":"/session", "state":state(), "entries":[]})
                            restored.send({"type":"event", "session_dir":"/session", "event":"session_opened"})
                            unchanged = state()
                            unchanged["generation_metrics"] = {"live_tps":tps}
                            restored.send({"type":"session_update", "session_dir":"/session",
                                           "update":{"type":"state", "state":unchanged}})
                        restored.send({"type":"render", "surface":"badge", "view":"state-fence", "session_dir":"/session"})
                        restored.wait(lambda message: message.get("view") == "state-fence")
                        assert READS[start:] == [("/usage/summary", "/session")], READS[start:]
                        # One new request can refresh the shared totals before the run settles.
                        active = state()
                        active["generation_metrics"] = {"ttft_samples":1, "live_tps":30}
                        restored.send({"type":"session_update", "session_dir":"/session",
                                       "update":{"type":"state", "state":active}})
                        wait_for_usage_reads(source_start + 2)
                        assert READS[start:] == [("/usage/summary", "/session")] * 2, READS[start:]
                        assert USAGE_SOURCES[source_start:] == [None, None], USAGE_SOURCES
                        USAGE_MISSES.update(["/session", "/cold-usage"])
                        try:
                            start = len(READS)
                            restored.send({"type":"event", "event":"run_settled", "session_dir":"/session"})
                            restored.send({"type":"render", "surface":"badge", "view":"still-running", "session_dir":"/session"})
                            badge = restored.wait(lambda message: message["type"] == "badge" and message.get("view") == "still-running")
                            # A stale badge is available before the asynchronous GET returns.
                            wait_for_usage_reads(source_start + 3)
                            assert READS[start:] == [("/usage/summary", "/session")], READS[start:]
                            assert badge["face"]["text"] == "Cache hit 20% · Вх 10k · Вых 1k", badge
                            restored.send({"type":"context", "session_dir":"/cold-usage", "workspace":"/workspace",
                                           "window_visual":{"revision":1,"preferences":{"badge_display":"all"}}})
                            restored.send({"type":"session_snapshot", "session_dir":"/cold-usage", "state":state(), "entries":[]})
                            restored.send({"type":"event", "session_dir":"/cold-usage", "event":"session_opened"})
                            restored.send({"type":"render", "surface":"badge", "view":"cold-badge", "session_dir":"/cold-usage"})
                            badge = restored.wait(lambda message: message["type"] == "badge" and message.get("view") == "cold-badge")
                            assert badge["session_dir"] == "/cold-usage" and badge["face"]["text"] == "Объём", badge
                            wait_for_usage_reads(source_start + 4)
                            assert READS[start:] == [("/usage/summary", "/session"), ("/usage/summary", "/cold-usage")], READS[start:]
                        finally:
                            USAGE_MISSES.difference_update(["/session", "/cold-usage"])
                    finally:
                        restored.close()
                elif identity=="markdown-render":
                    rendered=next(message for message in process.wire if message.get("type")=="view" and message.get("view")=="content")
                    prose=next(node for node in walk(rendered["root"]) if node.get("inlines"))
                    assert prose["inlines"]==[{"id":"inline-0","language":"latex","source":"E=mc^2"}],prose
                    assert '<span data-content="inline-0">$E=mc^2$</span>' in prose["html"],prose
                    assert rendered["source_revision"]==1,rendered
                elif identity=="json-render":
                    source='<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>'
                    process.send({"type":"render","surface":"content","view":"content:svg","session_dir":"/session","content":{"language":"svg","source":source}})
                    svg=process.wait(lambda message:message.get("view")=="content:svg" and message["type"]=="view")
                    assert svg["root"]["type"]=="svg" and svg["root"]["source"]==source,svg
                    process.send({"type":"render","surface":"content","view":"content:invalid","session_dir":"/session","content":{"language":"json-render","source":'{"type":"button","label":"Never execute","action":"run"}'}})
                    failed=process.wait(lambda message:message.get("view")=="content:invalid" and message["type"]=="content_error")
                    assert failed["error"] and failed["session_dir"]=="/session",failed
                    assert not any(message["type"] in ("set_session","open_document") for message in process.wire),process.wire
                elif identity=="git":
                    assert READS[read_start:].count(("/workspace/branches", "/session"))==1, READS[read_start:]
                    panel=next(message["root"] for message in process.wire if message.get("view")=="panel")
                    changes_tab=next(node["tabs"][0] for node in walk(panel) if node["type"]=="tabs")
                    toolbar=changes_tab["children"][0]
                    assert toolbar["type"]=="bar" and toolbar["border"] is False,toolbar
                    split=next(index for index,node in enumerate(toolbar["children"]) if node["type"]=="spacer")
                    assert toolbar["children"][0]["action"]=="diff_all",toolbar
                    filter_menu,stage=toolbar["children"][split+1:]
                    assert filter_menu["type"]=="menu" and stage["action"]=="stage_all" and stage["menu"],toolbar
                    process.action("panel","tree",{"id":"file:sample.py","event":"check"})
                    process.wait(lambda message:message.get("view")=="panel" and message.get("sequence")==1
                                 and any(row.get("id")=="file:sample.py" and row.get("checked") is True
                                         for node in walk(message["root"]) if node["type"]=="tree"
                                         for row in node["rows"]))
                    assert WRITES[-1]==("/workspace/stage",{"session_dir":"/session","paths":["sample.py"]}),WRITES
                    # Staging belongs to the worktree, but each mounted tree owns its highlight.
                    process.send({"type":"context","context":"other-window","session_dir":"/session","workspace":"/workspace"})
                    process.send({"type":"render","context":"other-window","session_dir":"/session","surface":"panel","view":"other-panel"})
                    peer=process.wait(lambda m:m.get("view")=="other-panel" and m["type"]=="view"
                                      and any(n.get("id")=="changes" for n in walk(m["root"])))
                    tree=next(n for n in walk(peer["root"]) if n.get("id")=="changes")
                    same_file=next(r for r in tree["rows"] if r.get("id")=="file:sample.py")
                    assert same_file["checked"] is True and not same_file["selected"],same_file
                    process.send({"type":"close","view":"other-panel"})
                    process.send({"type":"close_context","context":"other-window"})
                    process.action("panel","commit","Fixture commit",sequence=2)
                    process.wait(lambda message:message.get("view")=="panel" and message.get("sequence")==2
                                 and any(node.get("id")=="message" and node.get("value")==""
                                         for node in walk(message["root"])))
                    assert WRITES[-1]==("/workspace/commit",{"session_dir":"/session","message":"Fixture commit","amend":False,
                                                             "signoff":False,"no_verify":False,"all_tracked":False}),WRITES
                    process.action("panel","toggle_editor",None,sequence=3)
                    folded=process.wait(lambda message:message.get("view")=="panel" and message.get("sequence")==3 and "chevron-up" in json.dumps(message))
                    assert '"type": "input"' not in json.dumps(folded),folded
                    process.action("panel","tab",1,sequence=4)
                    history=process.wait(lambda message:message.get("view")=="panel" and message.get("sequence")==4 and '"type": "list"' in json.dumps(message))
                    rows=next(node for node in walk(history["root"]) if node["type"]=="list")["rows"]
                    assert all("mark" not in row for row in rows) and rows[1]["chips"]==["v1"],rows
                    assert any(node.get("text")=="Коммитов впереди origin/main: 1."
                               for node in walk(history["root"])),history
                    assert rows[0]["meta"][0]=="Fixture" and rows[0]["meta"][2]=="bbbbbbb",rows
                    for event,preview,focus in (("preview",True,False),("open",False,True)):
                        process.action("panel","log",{"id":"b"*40,"event":event})
                        opened=process.wait(lambda message:message["type"]=="open_document")
                        assert (opened["argument"],opened["preview"],opened["focus"])==("Коммит bbbbbbb",preview,focus),opened
                    # Select inside the graph, not through a click on the separate history list. The graph
                    # and close button stay usable; a pending read is not an error.
                    process.send({"type":"render","surface":"document","view":"pending-graph",
                                  "session_dir":"/session","argument":"Граф коммитов"})
                    empty_graph=process.wait(lambda m:m.get("view")=="pending-graph" and m["type"]=="view"
                                             and any(n["type"]=="lanes" for n in walk(m["root"])))
                    assert not any(n.get("action")=="close_commit_details" for n in walk(empty_graph["root"])),empty_graph
                    process.action("pending-graph","graph_log",{"id":"b"*40,"event":"select"})
                    pending=process.wait(lambda m:m.get("view")=="pending-graph" and m["type"]=="view"
                                         and any(n.get("action")=="close_commit_details" for n in walk(m["root"])))
                    assert any(n["type"]=="loading" for n in walk(pending["root"])),pending
                    process.send({"type":"close","view":"pending-graph"})
                    for argument in ("sample.py · diff","Коммит bbbbbbb","Граф коммитов","Все изменения"):
                        view="document:"+argument
                        process.send({"type":"render","surface":"document","view":view,"session_dir":"/session","argument":argument})
                        def document_ready(message):
                            if message.get("view") != view or message["type"] != "view":
                                return False
                            if argument != "Все изменения":
                                return True
                            # Earlier frames contain only the available prefix.
                            # Keep them on the wire and wait for all text patches.
                            expected = "".join(patch(entry["path"]) for entry in changes()["entries"])
                            return any(node.get("patch") == expected for node in walk(message["root"]))
                        document = process.wait(document_ready)
                        if argument=="Коммит bbbbbbb":
                            assert document["title"]=="Commit bbbbbbb",document
                            assert any(n.get("text")=="Список файлов коммита неполный." for n in walk(document["root"])),document
                        if argument=="Граф коммитов":
                            assert document["title"]=="Commit Graph",document
                            search=next(node for node in walk(document["root"]) if node.get("id")=="graph-search")
                            assert search["type"]=="input" and search["search"] is True,search
                            table=next(node for node in walk(document["root"]) if node["type"]=="lanes")
                            assert len(table["columns"])==5 and table["rows"][0]["cells"][4]=="bbbbbbb",table
                            process.action(view,"graph_log",{"id":"b"*40,"event":"select"})
                            selected=process.wait(lambda m:m.get("view")==view and m["type"]=="view" and any(n["type"]=="person" for n in walk(m["root"])))
                            assert any(n["type"]=="disclosure" for n in walk(selected["root"])),selected
                            process.action(view,"open_commit","b"*40)
                            assert process.wait(lambda m:m["type"]=="open_document")["preview"] is True
                            process.action(view,"keep_commit","b"*40)
                            assert process.wait(lambda m:m["type"]=="open_document")["preview"] is False
                            process.action(view,"detail_file",{"id":"sample.py","event":"select"})
                            assert process.wait(lambda m:m["type"]=="open_document")["preview"] is True
                            commit_view="document:Коммит bbbbbbb"
                            selected_file=process.wait(lambda m:m.get("view")==commit_view and m["type"]=="view" and any(n.get("action")=="all_commit_files" for n in walk(m["root"])))
                            assert not any(n.get("text")=="Список файлов коммита неполный." for n in walk(selected_file["root"])),selected_file
                            assert next(n for n in walk(selected_file["root"]) if n["type"]=="diff")["files"][0]["path"]=="sample.py"
                            process.action(commit_view,"all_commit_files",None)
                            process.wait(lambda m:m.get("view")==commit_view and m["type"]=="view" and not any(n.get("action")=="all_commit_files" for n in walk(m["root"])))
                        if argument!="Граф коммитов":
                            diffs=[node for node in walk(document["root"]) if node["type"]=="diff"]
                            assert len(diffs)==1,document
                            assert diffs[0]["patch"].startswith("diff --git "),diffs
                            if argument=="Все изменения":
                                assert len(diffs[0]["files"])==len(changes()["entries"]),diffs
                                start=len(READS)
                                process.action(view,"diff_all",None,sequence=2)
                                process.wait(lambda message:message.get("view")==view and message.get("sequence")==2
                                             and any(n.get("patch")==diffs[0]["patch"] for n in walk(message["root"])))
                                assert ("/workspace/changes","/session") in READS[start:],READS[start:]
                        if argument=="Граф коммитов": assert '"to": 1' in json.dumps(document),document
            finally:
                process.close()
                record(process.wire)
            # The result owns only the requested frames, not the closed
            # process (which also owns any unread frames and its capture).
            del process
            if "preview" in manifest["surfaces"]:
                # A separate process matches the on-demand host lifecycle and
                # has no token, active session, snapshots or subscription events.
                reads, writes = len(READS), len(WRITES)
                preview = Process(package, "", preview=True, manifest=manifest)
                try:
                    preview.send({"type":"context","workspace":"","session_dir":None})
                    preview.send({"type":"render","surface":"preview","view":"preview","session_dir":None,
                                  "content":{"language":"","source":"","context":{}}})
                    response = preview.wait(lambda message: message.get("view")=="preview" and message["type"]=="view")
                    assert response.get("session_dir") is None, response
                    assert not any(node.get("type")=="button" and node.get("label")=="Повторить" for node in walk(response["root"])), response
                    assert response["root"].get("children", [True]) or response["root"].get("type") != "stack", response
                    assert not any(node.get("type")=="terminal" for node in walk(response["root"])), response
                    if identity in BADGE_PREVIEW_FIXTURES:
                        exercise_badge_preview(preview, response, identity)
                    preview.send({"type":"close","view":"preview"})
                finally:
                    preview.close()
                    record(preview.wire)
                assert len(READS)==reads and len(WRITES)==writes, preview.wire
                assert not any(message["type"] in ("set_session","open_document") for message in preview.wire), preview.wire
                del preview
    return frame_count if wire is None else wire


def main(args=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packages", type=Path, default=PACKAGES)
    parser.add_argument("--wire", action="store_true")
    parser.add_argument("--build", action="store_true", help="explicitly build source packages before exercise")
    options = parser.parse_args(args)
    if options.build:
        builder = options.packages.parent / "package.py"
        if not builder.is_file():
            raise SystemExit(f"Cannot build packages: missing {builder}")
        subprocess.run([sys.executable, str(builder), "--dev"], check=True)
    if options.wire:
        for message in exercise(options.packages):
            print(json.dumps(message, ensure_ascii=False))
    else:
        frame_count = exercise(options.packages, keep_wire=False)
        count = sum(1 for package in options.packages.iterdir() if (package / "extension.json").exists())
        print(f"{count} packages: {frame_count} real protocol messages checked")
    return 0


if __name__ == "__main__":
    # --wire writes NDJSON for the Rust conformance reader, not locale text.
    sys.stdout.reconfigure(encoding="utf-8")
    raise SystemExit(main())
