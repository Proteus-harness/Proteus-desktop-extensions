#!/usr/bin/env python3
"""Collect standalone extension packages (ZIPs or a bundled directory).

Rust packages are built with cargo; their manifest runs `bin/<name>`, which
`--dev` also places into the source tree for local runs and tests.
"""
import argparse
from contextlib import contextmanager
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PACKAGES = ROOT / "packages"
SOURCE = ("src", "Cargo.toml", "bin", "__pycache__", "*.pyc", "update-vendor.py")

CARGO_RELEASE = ("cargo", "build", "--release", "--locked", "--quiet")
CARGO_JSON = "--message-format=json-render-diagnostics"

# These packages opt out of the SDK's HTTP feature. Cargo would turn it
# back on if they shared the normal extension build.
HTTP_FREE_PACKAGES = frozenset(("json-render", "markdown-render", "mermaid-render", "mode", "model", "terminal"))


def binaries(build=True, *, isolate_http_free=False):
    """Build Rust packages and map their folders to verified artifacts."""
    programs = {}
    for manifest in sorted(PACKAGES.glob("*/Cargo.toml")):
        package = manifest.parent
        program = json.loads((package / "extension.json").read_text())["command"][0]
        if program.startswith("bin/"):
            programs[package] = program
    if not programs:
        return {}
    if build:
        ordinary, http_free = [], []
        for package in programs:
            group = http_free if isolate_http_free and package.name in HTTP_FREE_PACKAGES else ordinary
            group.append(package)
        # Return manifest order even when builds are split by SDK features.
        artifacts = dict.fromkeys(programs)
        for group in (ordinary, http_free):
            if not group:
                continue
            command = [*CARGO_RELEASE, CARGO_JSON]
            if http_free:
                command.extend(arg for p in group for arg in ("-p", f"extension-{p.name}"))
            paths = built_binaries(group, command)
            for package in group:
                artifacts[package] = paths[package], programs[package]
        return artifacts
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    if not target.is_absolute():
        target = ROOT / target
    target = target / "release"
    return {package: (target / Path(program).name, program) for package, program in programs.items()}


def place(artifact, destination):
    binary, program = artifact
    target = destination / program
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(binary, target)


def stage_package(source, destination, artifact):
    """Stage the same distributable layout for a bundle or a standalone ZIP."""
    shutil.copytree(source, destination, ignore=shutil.ignore_patterns(*SOURCE))
    if artifact is not None:
        place(artifact, destination)
    # copytree follows the crate's LICENSE-GPL/LICENSE-APACHE symlink.
    if not any(path.is_file() for path in destination.glob("LICENSE*")):
        raise SystemExit(f"{source.name}: no LICENSE-GPL or LICENSE-APACHE")


def _stage_bundle(root, built):
    """Prepare every package before publishing a bundle or its first ZIP."""
    for manifest in sorted(PACKAGES.glob("*/extension.json")):
        source = manifest.parent
        stage_package(source, root / source.name, built.get(source))


def assemble(destination, build=True):
    destination = destination.resolve()
    mode = None
    if destination.exists():
        if not destination.is_dir() or any(destination.iterdir()):
            raise SystemExit(f"Bundle destination must be a new or empty directory: {destination}")
        mode = stat.S_IMODE(destination.stat().st_mode)
    built = binaries(build=build, isolate_http_free=True)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        staged = Path(temporary) / "bundle"
        staged.mkdir()
        _stage_bundle(staged, built)
        if mode is not None:
            staged.chmod(mode)
        os.replace(staged, destination)


def develop(build=True):
    """Puts fresh binaries next to the manifests of the source tree."""
    for package, artifact in binaries(build=build).items():
        place(artifact, package)


def selected_package(name):
    """Validate a single shipped package before invoking Cargo or writing files."""
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,47}", name):
        raise SystemExit(f"invalid package id: {name!r}")
    package = PACKAGES / name
    if package.is_symlink() or not package.is_dir():
        raise SystemExit(f"unknown package: {name}")
    for filename in ("Cargo.toml", "extension.json"):
        path = package / filename
        if path.is_symlink() or not path.is_file():
            raise SystemExit(f"{name}: missing regular {filename}")
    try:
        manifest = json.loads((package / "extension.json").read_text())
    except (OSError, ValueError) as error:
        raise SystemExit(f"{name}: invalid extension.json: {error}") from error
    if not isinstance(manifest, dict) or manifest.get("id") != name:
        raise SystemExit(f"{name}: manifest id must equal the package folder")
    command = manifest.get("command")
    if (not isinstance(command, list) or not command
            or not all(isinstance(argument, str) for argument in command)
            or command[0] != f"bin/{name}"):
        raise SystemExit(f"{name}: expected command bin/{name}")
    if not any(path.is_file() for path in package.glob("LICENSE*")):
        raise SystemExit(f"{name}: no LICENSE-GPL or LICENSE-APACHE")
    return package


def selected_binary(package):
    """Use only the selected bin artifact reported by this successful build."""
    name = package.name
    command = [*CARGO_RELEASE, "-p", f"extension-{name}", "--bin", name, CARGO_JSON]
    return built_binaries([package], command)[package]


def cargo_lines(output):
    """Split Cargo NDJSON on LF without collecting the whole line list."""
    start = 0
    while (end := output.find("\n", start)) != -1:
        yield output[start:end]
        start = end + 1
    if start < len(output):
        yield output[start:]


def built_binaries(packages, command):
    """Resolve every requested executable from one successful Cargo invocation."""
    name = ", ".join(package.name for package in packages)
    manifests = {str((package / "Cargo.toml").resolve()): package for package in packages}
    # Keep request order, not Cargo event order. A repeated path is still a duplicate.
    artifacts = dict.fromkeys(packages)
    duplicate = False
    result = subprocess.run(command,
        cwd=ROOT, check=False, stdout=subprocess.PIPE, text=True)
    finished = []
    invalid_json = False
    for line in cargo_lines(result.stdout):
        # Cargo permits unrelated tool output. JSON-looking damaged records
        # are not treated as harmless log lines or replaced by stale files.
        if not line.lstrip().startswith("{"):
            continue
        try:
            message = json.loads(line)
        except ValueError:
            invalid_json = True
            continue
        if not isinstance(message, dict):
            continue
        diagnostic = message.get("message")
        if message.get("reason") == "compiler-message" and isinstance(diagnostic, dict):
            rendered = diagnostic.get("rendered")
            if isinstance(rendered, str):
                sys.stderr.write(rendered)
        if message.get("reason") == "build-finished":
            finished.append(message.get("success"))
        target = message.get("target", {})
        profile = message.get("profile", {})
        package = manifests.get(message.get("manifest_path"))
        if (message.get("reason") == "compiler-artifact"
                and package is not None
                and isinstance(target, dict) and target.get("kind") == ["bin"]
                and target.get("name") == package.name
                and isinstance(profile, dict) and profile.get("test") is False
                and isinstance(message.get("executable"), str)
                and message["executable"]):
            if artifacts[package] is not None:
                duplicate = True
            else:
                artifacts[package] = Path(message["executable"])
    if result.returncode != 0:
        raise subprocess.CalledProcessError(result.returncode, result.args, output=result.stdout)
    if invalid_json:
        raise SystemExit(f"{name}: invalid Cargo JSON output")
    if len(finished) != 1 or finished[0] is not True or duplicate or None in artifacts.values():
        raise SystemExit(f"{name}: expected one executable from one successful Cargo build")
    for package, binary in artifacts.items():
        if not binary.is_absolute() or not binary.is_file():
            raise SystemExit(f"{package.name}: Cargo executable is not an existing absolute file: {binary}")
    return artifacts


@contextmanager
def _staged_file(destination):
    """Replace a file only after writing and any validation finish."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(prefix=f".{destination.name}.", dir=destination.parent)
    os.close(descriptor)
    try:
        yield temporary
        os.replace(temporary, destination)
    finally:
        Path(temporary).unlink(missing_ok=True)


def selected_develop(package, binary):
    destination = package / "bin" / package.name
    if destination.parent.is_symlink():
        raise SystemExit(f"{package.name}: bin must not be a symlink")
    with _staged_file(destination) as temporary:
        shutil.copy2(binary, temporary)


def selected_archive(package, binary, output):
    """Stage one complete package and atomically publish only its ZIP."""
    with tempfile.TemporaryDirectory() as directory:
        staged = Path(directory) / package.name
        stage_package(package, staged, (binary, f"bin/{package.name}"))
        publish_archive(staged, output)


def ready_desktop(base):
    """Read compatibility from the selected built Desktop, not its sources."""
    binary = base / "bin/proteus-native"
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise SystemExit(f"{base}: missing executable bin/proteus-native")
    try:
        record = json.loads((base / "share/release-sources.json").read_text())
        protocol = record["desktop_protocol"]
        features = record["desktop_features"]
        if (type(protocol) is not int or protocol <= 0 or not isinstance(features, list)
                or not all(isinstance(feature, str) and feature for feature in features)):
            raise ValueError("invalid Desktop protocol or features")
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise SystemExit(f"{base}: missing or invalid Desktop compatibility metadata: {error}") from error
    return protocol, set(features)


def check_compatibility(package, desktop):
    try:
        manifest = json.loads((package / "extension.json").read_text())
        if not isinstance(manifest, dict) or manifest.get("id") != package.name:
            raise ValueError("manifest id must equal the package folder")
    except (OSError, ValueError) as error:
        raise SystemExit(f"{package.name}: invalid extension.json: {error}") from error
    protocol, features = desktop
    if type(manifest.get("protocol")) is not int or manifest["protocol"] != protocol:
        raise SystemExit(f"{package.name}: extension protocol {manifest.get('protocol')!r} "
                         f"does not match ready Desktop protocol {protocol}")
    required = manifest.get("required_features", [])
    if not isinstance(required, list) or not all(isinstance(feature, str) for feature in required):
        raise SystemExit(f"{package.name}: required_features must be a string array")
    missing = sorted(set(required) - features)
    if missing:
        raise SystemExit(f"{package.name}: ready Desktop lacks features: {', '.join(missing)}")
    return manifest


def user_extension_root():
    """Match Desktop's preferences directory, not Core's config directory."""
    config = Path(os.environ.get("XDG_CONFIG_HOME", ""))
    if not config.is_absolute():
        home = os.environ.get("HOME")
        if not home or not Path(home).is_absolute():
            raise SystemExit("Set HOME or an absolute XDG_CONFIG_HOME to install an extension")
        config = Path(home) / ".config"
    return config / "dev.proteus.native" / "extensions"


def exchange_directories(staged, destination):
    """Publish a replacement as one Linux filesystem operation."""
    import ctypes

    rename = getattr(ctypes.CDLL(None, use_errno=True), "renameat2", None)
    if rename is None:
        raise OSError("atomic directory replacement is unavailable; use the ZIP installer")
    rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    at_fdcwd, rename_exchange = -100, 2
    if rename(at_fdcwd, os.fsencode(staged), at_fdcwd, os.fsencode(destination), rename_exchange):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(destination))


def replaceable(destination):
    if destination.is_symlink():
        raise ValueError(f"{destination}: destination is a symlink")
    if not destination.exists():
        return False
    previous = json.loads((destination / "extension.json").read_text())
    if not isinstance(previous, dict) or previous.get("id") != destination.name:
        raise ValueError(f"{destination}: existing directory belongs to a different package")
    return True


def selected_install(artifacts, root, desktop):
    """Stage all selected overrides before publishing each one atomically."""
    try:
        root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=".extension-install-", dir=root) as directory:
            staged_packages = []
            for package, binary in artifacts.items():
                staged = Path(directory) / package.name
                program = f"bin/{package.name}"
                stage_package(package, staged, (binary, program))
                manifest = check_compatibility(staged, desktop)
                command = manifest.get("command")
                if (not isinstance(command, list) or not command or command[0] != program
                        or not all(isinstance(argument, str) for argument in command)
                        or not os.access(staged / program, os.X_OK)):
                    raise ValueError(f"{package.name}: expected executable {program}")
                destination = root / package.name
                replaceable(destination)
                staged_packages.append((staged, destination))
            for staged, destination in staged_packages:
                if replaceable(destination):
                    exchange_directories(staged, destination)
                else:
                    os.rename(staged, destination)
                print(f"Installed {destination}", flush=True)
    except (OSError, ValueError) as error:
        raise SystemExit(f"Cannot install packages in {root}: {error}") from error
    print("Restart Proteus Desktop to load the installed packages.")


def publish_archive(package, output):
    """Publish a validated ZIP on the destination filesystem, in either mode."""
    archive = output / (package.name + ".zip")
    with _staged_file(archive) as temporary:
        with zipfile.ZipFile(temporary, "w", zipfile.ZIP_DEFLATED, compresslevel=5) as zipped:
            for path in sorted(package.rglob("*")):
                if path.is_file():
                    zipped.write(path, path.relative_to(package))
        with zipfile.ZipFile(temporary) as zipped:
            if zipped.testzip() is not None:
                raise SystemExit(f"{package.name}: failed ZIP validation")
    print(archive)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="ZIP directory (default: dist)")
    parser.add_argument("--bundle", type=Path, help="assemble packages into a new directory instead of ZIPs")
    parser.add_argument("--dev", action="store_true", help="build binaries into the source packages")
    parser.add_argument("--no-build", action="store_true", help="package existing release binaries without Cargo")
    parser.add_argument("--package", action="append", metavar="ID",
                        help="build only this package (repeat with --install-for)")
    parser.add_argument("--install-for", type=Path, metavar="PORTABLE",
                        help="install selected user overrides compatible with this ready Desktop (Linux)")
    args = parser.parse_args()
    if args.install_for is not None:
        if not args.package or args.dev or args.output is not None or args.bundle is not None:
            parser.error("--install-for requires --package and replaces --dev, --output and --bundle")
        if sys.platform != "linux":
            parser.error("--install-for is available on Linux; use the ZIP installer otherwise")
        if args.no_build:
            parser.error("--install-for requires fresh builds and cannot be combined with --no-build")
        if len(set(args.package)) != len(args.package):
            parser.error("--install-for requires distinct package IDs")
        packages = [selected_package(name) for name in args.package]
        desktop = ready_desktop(args.install_for)
        root = user_extension_root()
        for package in packages:
            check_compatibility(package, desktop)
        artifacts = {package: selected_binary(package) for package in packages}
        selected_install(artifacts, root, desktop)
        return
    if args.package:
        if len(args.package) != 1:
            parser.error("--package must be supplied exactly once")
        if args.no_build:
            parser.error("--package requires a fresh selected build; --no-build is for reusing the complete set")
        if args.bundle:
            parser.error("--package cannot be combined with --bundle; use a selected ZIP or --dev")
        if args.dev and args.output is not None:
            parser.error("--output cannot be combined with --package --dev")
        package = selected_package(args.package[0])
        if args.dev and (package / "bin").is_symlink():
            parser.error("the selected package bin directory must not be a symlink")
        binary = selected_binary(package)
        if args.dev:
            selected_develop(package, binary)
        else:
            selected_archive(package, binary, args.output or ROOT / "dist")
        return
    args.output = args.output or ROOT / "dist"
    if args.dev:
        develop(build=not args.no_build)
        return
    if args.bundle:
        assemble(args.bundle, build=not args.no_build)
        return
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as directory:
        staged = Path(directory)
        _stage_bundle(staged, binaries(build=not args.no_build, isolate_http_free=True))
        for package in sorted(staged.iterdir()):
            publish_archive(package, args.output)


if __name__ == "__main__":
    main()
