"""Warm/cold equivalence through the shipped renderer's NDJSON boundary.

By default build and install the selected ZIP. For a quick probe of an
already extracted artifact, pass --prepared DIRECTORY to this script.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile

from wire import Process


ROOT = Path(__file__).resolve().parents[1]


def check_prepared_package(package):
    manifest_path = package / "extension.json"
    shipped = ROOT / "packages/markdown-render/extension.json"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise ValueError("expected an extracted Markdown package with a regular extension.json")
    manifest = json.loads(manifest_path.read_text())
    if manifest != json.loads(shipped.read_text()):
        raise ValueError("prepared manifest does not match the shipped Markdown renderer")
    binary = package / manifest["command"][0]
    if (binary.parent.is_symlink() or binary.is_symlink() or
            not binary.is_file() or not os.access(binary, os.X_OK)):
        raise ValueError("expected a regular executable bin/markdown-render")
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    print(f"Prepared artifact probe only; current source was not built: {binary} sha256={digest}",
          file=sys.stderr)


class MarkdownStreamingTests(unittest.TestCase):
    prepared = None

    @classmethod
    def setUpClass(cls):
        if cls.prepared is not None:
            cls.package = cls.prepared
            check_prepared_package(cls.package)
            return

        temporary = tempfile.TemporaryDirectory(prefix="markdown-streaming-")
        cls.addClassCleanup(temporary.cleanup)
        root = Path(temporary.name)
        subprocess.run([sys.executable, str(ROOT / "package.py"),
                        "--package", "markdown-render", "--output", str(root)], check=True)
        cls.package = root / "installed"
        with zipfile.ZipFile(root / "markdown-render.zip") as archive:
            archive.extractall(cls.package)
            for entry in archive.infolist():
                (cls.package / entry.filename).chmod(entry.external_attr >> 16 & 0o777)

    def setUp(self):
        self.renderer = Process(self.package, "", preview=True)
        self.addCleanup(self.renderer.close)

    def render(self, view, source, revision):
        self.renderer.send({
            "type": "render", "view": view, "surface": "content",
            "content": {"language": "markdown", "source": source,
                        "context": {"languages": ["mermaid", "latex", "md"]},
                        "source_revision": revision},
        })
        response = self.renderer.wait(lambda message:
            message.get("view") == view and message.get("source_revision") == revision
            and message.get("type") in ("view", "content_error"))
        self.assertEqual(response["type"], "view", response)
        return response["root"]

    def compare(self, before, after):
        self.render("warm", before, 1)
        warm = self.render("warm", after, 2)
        cold = self.render("cold", after, 1)
        self.assertEqual(warm, cold)
        for view in ("warm", "cold"):
            self.renderer.send({"type": "close", "view": view})

    def test_closing_line_edit_revalidates_retained_code_and_math(self):
        for opening, closing in (("```mermaid", "```"), ("~~~rust", "~~~"),
                                 ("```md", "```"), ("$$", "$$")):
            for ending in ("\n", "\r\n"):
                with self.subTest(opening=opening, ending=repr(ending)):
                    prefix = f"{opening}{ending}A-->{ending}{closing}"
                    self.compare(prefix + ending + "Tail",
                                 prefix + " 🦀" + ending + "Tail")

    def test_removed_terminator_then_restored_append_matches_a_fresh_view(self):
        for opening, closing in (("```mermaid", "```"), ("$$", "$$")):
            with self.subTest(opening=opening):
                prefix = f"{opening}\nA\n{closing}"
                self.render("warm", prefix + "\n", 1)
                self.assertEqual(self.render("warm", prefix, 2),
                                 self.render("cold", prefix, 1))
                self.render("warm", prefix + "\n", 3)
                self.assertEqual(self.render("warm", prefix + "\nTail", 4),
                                 self.render("cold", prefix + "\nTail", 2))
                for view in ("warm", "cold"):
                    self.renderer.send({"type": "close", "view": view})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, add_help=False, allow_abbrev=False)
    parser.add_argument("--prepared", type=Path, metavar="DIRECTORY",
                        help="probe an extracted ZIP without building current sources")
    options, remaining = parser.parse_known_args()
    if "-h" in remaining or "--help" in remaining:
        parser.print_help()
    if options.prepared is not None:
        try:
            MarkdownStreamingTests.prepared = options.prepared.resolve(strict=True)
        except OSError as error:
            parser.error(str(error))
    unittest.main(argv=[__file__, *remaining])
