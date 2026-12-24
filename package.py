#!/usr/bin/env python3
"""Collect standalone extension packages (ZIPs or a bundled directory).

Rust packages are built with cargo; their manifest runs `bin/<name>`, which
`--dev` also places into the source tree for local runs and tests.
"""
import argparse
from contextlib import ExitStack, contextmanager
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PACKAGES = ROOT / "packages"
SOURCE = ("src", "Cargo.toml", "bin", "__pycache__", "*.pyc", "update-vendor.py")

CARGO_RELEASE = ("cargo", "build", "--release", "--locked", "--quiet")
CARGO_JSON = "--message-format=json-render-diagnostics"


def workspace_crates():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version=1", "--locked", "--offline"],
        cwd=ROOT))
    return {Path(crate["manifest_path"]).parent: crate for crate in metadata["packages"]}


def build_groups(packages, key):
    workspace = workspace_crates()
    groups = {}
    for package in packages:
        crate = workspace.get(package.resolve())
        if crate is None:
            raise SystemExit(f"{package.name}: package not found in the Cargo workspace")
        groups.setdefault(key(crate), []).append(package)
    return groups


def sdk_groups(packages):
    """Keep each package's requested SDK features out of other Cargo builds."""
    # Cargo resolves workspace dependencies and reports the original crate
    # name even for aliases. Development/build dependencies are separate.
    return build_groups(packages, lambda crate: tuple(sorted(
        (dep["uses_default_features"], tuple(sorted(dep["features"])))
        for dep in crate["dependencies"] if dep["kind"] is None and dep["name"] == "proteus-extension"
    )))


def selected_build_key(crate):
    # An explicitly selected build has always been feature-isolated. Matching
    # SDK features alone cannot prove that other dependencies will not unify.
    # Keep the complete declarations, including targets, kinds and sources.
    if (any(field not in crate for field in ("edition", "rust_version", "targets", "features", "dependencies"))
            or any("custom-build" in target["kind"] for target in crate["targets"])):
        return crate["manifest_path"]
    return json.dumps([crate[field] for field in ("edition", "rust_version", "features", "dependencies")],
                      sort_keys=True)


def binaries(build=True):
    """Build Rust packages and map their folders to verified artifacts."""
    programs = {}
    for manifest in sorted(PACKAGES.glob("*/Cargo.toml")):
        package = manifest.parent
        command = read_manifest(package).get("command")
        if (not isinstance(command, list) or not command
                or not all(isinstance(arg, str) for arg in command) or not command[0]):
            raise SystemExit(f"{package.name}: command must be a nonempty string array with an executable")
        program = command[0]
        if program.startswith("bin/"):
            if ".." in Path(program).parts:
                raise SystemExit(f"{package.name}: invalid binary path")
            programs[package] = program
    if not programs:
        return {}
    if build:
        groups = sdk_groups(programs)
        # Return manifest order even when builds are split by SDK features.
        artifacts = dict.fromkeys(programs)
        for features, group in groups.items():
            command = [*CARGO_RELEASE, CARGO_JSON]
            # Even a single opt-out group must exclude the SDK workspace member.
            if features or len(groups) > 1:
                command.extend(arg for p in group for arg in ("-p", f"extension-{p.name}"))
            paths = built_binaries(group, command)
            for package in group:
                artifacts[package] = paths[package], programs[package]
        return artifacts
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    if not target.is_absolute():
        target = ROOT / target
    if triple := os.environ.get("CARGO_BUILD_TARGET"):
        # Cargo keeps an explicitly targeted release separate from the host
        # build. Reuse that directory or fail; a host artifact may be stale.
        if (not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", triple)
                or triple == "host-tuple" or triple.endswith(".json")):
            raise SystemExit("--no-build needs a single explicit Cargo target triple; otherwise use a fresh build")
        target = target / triple
    target = target / "release"
    return {package: (target / Path(program).name, program) for package, program in programs.items()}


def package_sources():
    return [path.parent for path in sorted(PACKAGES.glob("*/extension.json"))]


def outside_package_sources(destination, packages):
    resolved = destination.resolve()
    for package in packages:
        if resolved.is_relative_to(package.resolve()):
            raise SystemExit(f"Output directory must not be inside a package source: {resolved}")


def complete_set(build):
    """A bundle can also contain non-Cargo packages with no built artifact."""
    built = binaries(build=build)
    return {package: built.get(package) for package in package_sources()}


def selected_set(packages):
    if not packages:
        return {}
    if len(packages) == 1:
        package, = packages
        return {package: (selected_binary(package), f"bin/{package.name}")}
    # Group only declarations that already resolve to the same features
    # individually; retain the user's publication order across groups.
    paths = {}
    for group in build_groups(packages, selected_build_key).values():
        paths.update(build_selected(group))
    return {package: (paths[package], f"bin/{package.name}") for package in packages}


def copy_binary(package, binary, program, target):
    """Copy a usable worker into the private stage without running it."""
    mode = binary.stat().st_mode
    # ZIP extraction creates a new owner. The source's group access (or a
    # local noexec mount) does not determine whether that owner may run it.
    if not stat.S_ISREG(mode) or (os.name == "posix" and not mode & stat.S_IXUSR):
        raise SystemExit(f"{package.name}: expected executable {program} at {binary}")
    shutil.copy2(binary, target)
    if os.name == "posix" and not target.stat().st_mode & stat.S_IXUSR:
        raise SystemExit(f"{package.name}: expected executable {program}")


def stage_package(root, source, artifact):
    """Materialize the same distributable layout for bundles, ZIPs and user installs."""
    destination = root / source.name
    ignore_source = shutil.ignore_patterns(*SOURCE)

    def development_files(directory, names):
        ignored = ignore_source(directory, names)
        if (artifact is None and Path(directory) == source
                and not (source / "Cargo.toml").exists()):
            ignored.discard("bin")
        # Rust integration fixtures are checkout-only. Do not strip a
        # same-named directory inside the package's vendored runtime assets.
        if (artifact is not None and Path(directory) == source and "tests" in names
                and (source / "tests").is_dir()):
            ignored.add("tests")
        return ignored

    if artifact is not None:
        destination.mkdir(parents=True)
        binary, program = artifact
        target = destination / program
        target.parent.mkdir(parents=True, exist_ok=True)
        copy_binary(source, binary, program, target)
    # SOURCE ignores bin. Apply source directory modes only after staging
    # the generated worker so read-only source trees can be packaged.
    shutil.copytree(source, destination, ignore=development_files,
                    dirs_exist_ok=artifact is not None)
    # copytree follows the crate's LICENSE-GPL/LICENSE-APACHE symlink.
    if not any(path.is_file() for path in destination.glob("LICENSE*")):
        raise SystemExit(f"{source.name}: no LICENSE-GPL or LICENSE-APACHE")
    return destination


def read_manifest(package):
    try:
        manifest = json.loads((package / "extension.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise SystemExit(f"{package.name}: invalid extension.json: {error}") from error
    if not isinstance(manifest, dict) or manifest.get("id") != package.name:
        raise SystemExit(f"{package.name}: invalid extension.json: manifest id must equal the package folder")
    return manifest


def stage_packages(root, artifacts):
    """Finish the entire batch before publishing the bundle or its first ZIP."""
    staged = []
    for source, artifact in artifacts.items():
        package = stage_package(root, source, artifact)
        manifest = read_manifest(package)
        if artifact is not None and not _matches_command(manifest, artifact[1]):
            raise SystemExit(f"{package.name}: expected command {artifact[1]}")
        staged.append(package)
    return staged


def assemble(destination, build=True):
    destination = destination.resolve()
    outside_package_sources(destination, package_sources())
    mode = None
    if destination.exists():
        if not destination.is_dir() or any(destination.iterdir()):
            raise SystemExit(f"Bundle destination must be a new or empty directory: {destination}")
        mode = stat.S_IMODE(destination.stat().st_mode)
    artifacts = complete_set(build)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".bundle-", dir=destination.parent) as temporary:
        staged = Path(temporary)
        if mode is None:
            # Preserve the ordinary umask-derived mode for new destinations.
            staged /= "bundle"
            staged.mkdir()
        stage_packages(staged, artifacts)
        if mode is not None:
            staged.chmod(mode)
        os.replace(staged, destination)


def _matches_command(manifest, program):
    command = manifest.get("command") if isinstance(manifest, dict) else None
    return (isinstance(command, list) and bool(command)
            and command[0] == program and all(isinstance(arg, str) for arg in command))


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
    manifest = read_manifest(package)
    if not _matches_command(manifest, f"bin/{name}"):
        raise SystemExit(f"{name}: expected command bin/{name}")
    if not any(path.is_file() for path in package.glob("LICENSE*")):
        raise SystemExit(f"{name}: no LICENSE-GPL or LICENSE-APACHE")
    return package


def selected_binary(package):
    return build_selected([package])[package]


def build_selected(packages):
    """Use only the requested bin artifacts from this successful build."""
    selection = (arg for package in packages
                 for arg in ("-p", f"extension-{package.name}", "--bin", package.name))
    return built_binaries(packages, [*CARGO_RELEASE, *selection, CARGO_JSON])


def built_binaries(packages, command):
    """Resolve every requested executable from one successful Cargo invocation."""
    name = ", ".join(package.name for package in packages)
    manifests = {str((package / "Cargo.toml").resolve()): package for package in packages}
    # Keep request order, not Cargo event order. A repeated path is still a duplicate.
    artifacts = dict.fromkeys(packages)
    duplicate = False
    finished = None
    artifact_after_finish = False
    invalid_json = False
    # Cargo's JSON stream and package metadata are UTF-8, regardless of the CI locale.
    with subprocess.Popen(command, cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8") as process:
        try:
            for line in process.stdout:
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
                    duplicate |= finished is not None
                    finished = message.get("success") is True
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
                    if finished is not None:
                        # Cargo's terminal record closes the build receipt.
                        artifact_after_finish = True
                    elif artifacts[package] is not None:
                        duplicate = True
                    else:
                        artifacts[package] = Path(message["executable"])
            status = process.wait()
        except BaseException:
            # Do not wait for a build whose output will no longer be drained.
            process.kill()
            raise
    if status != 0:
        raise subprocess.CalledProcessError(status, command)
    if invalid_json:
        raise SystemExit(f"{name}: invalid Cargo JSON output")
    if artifact_after_finish:
        raise SystemExit(f"{name}: Cargo executable reported after build-finished")
    if finished is not True or duplicate or None in artifacts.values():
        raise SystemExit(f"{name}: expected one executable from one successful Cargo build")
    for package, binary in artifacts.items():
        if not binary.is_absolute() or not binary.is_file():
            raise SystemExit(f"{package.name}: Cargo executable is not an existing absolute file: {binary}")
    return artifacts


class RollbackFailed(ValueError):
    """The private stage may still contain the only copy of an earlier release."""


@contextmanager
def record_before_interrupt():
    """Do not lose the receipt for a rename completed immediately before Ctrl+C."""
    if (threading.current_thread() is not threading.main_thread()
            or signal.getsignal(signal.SIGINT) is not signal.default_int_handler):
        yield
        return

    interrupted = False

    def interrupt(_signum, _frame):
        nonlocal interrupted
        interrupted = True

    previous = signal.signal(signal.SIGINT, interrupt)
    try:
        yield
    finally:
        signal.signal(signal.SIGINT, previous)
    if interrupted:
        raise KeyboardInterrupt


def publish_set(items, commit, restore):
    """Return previously published entries in reverse order if a later one fails."""
    published = []
    try:
        for staged, destination in items:
            identity = staged.lstat()
            with record_before_interrupt():
                previous = commit(staged, destination)
                published.append((staged, destination, identity, previous))
    except BaseException as error:
        failures = []
        for staged, destination, identity, previous in reversed(published):
            try:
                if not os.path.samestat(identity, destination.lstat()):
                    reason = "installed directory changed" if stat.S_ISDIR(identity.st_mode) else "published file changed"
                    raise OSError(reason)
                if previous is None:
                    os.rename(destination, staged)
                else:
                    restore(previous, destination)
            except Exception as failure:
                failures.append(f"{destination}: {failure}")
        if failures:
            raise RollbackFailed(f"{error}; rollback failed for {'; '.join(failures)}") from error
        raise


def existing_package_file(destination):
    try:
        mode = destination.lstat().st_mode
    except FileNotFoundError:
        return False
    if not (stat.S_ISREG(mode) or stat.S_ISLNK(mode)):
        raise OSError(f"Not a package file: {destination}")
    return True


def replace_file(staged, destination):
    # Keep the live pathname present even on filesystems without hard links.
    previous = None
    if existing_package_file(destination):
        previous = staged.with_name("old")
        try:
            os.link(destination, previous, follow_symlinks=False)
        except (OSError, NotImplementedError):
            shutil.copy2(destination, previous, follow_symlinks=False)
    os.replace(staged, destination)
    return previous


@contextmanager
def staged_files():
    """Write and check the full set on its destination filesystems before committing."""
    items = []
    with ExitStack() as cleanup:
        def stage(destination):
            destination.parent.mkdir(parents=True, exist_ok=True)
            work = Path(tempfile.mkdtemp(prefix=".package-", dir=destination.parent))
            cleanup.callback(discard_stage, work)
            path = work / "new"
            path.touch(mode=0o600)
            items.append((path, destination))
            return path

        yield stage
        if len(items) == 1:
            staged, destination = items[0]
            existing_package_file(destination)
            os.replace(staged, destination)
            return
        try:
            publish_set(items, replace_file, os.replace)
        except RollbackFailed as error:
            cleanup.pop_all()
            paths = "; ".join(f"{dst}: {src.parent}" for src, dst in items)
            raise RollbackFailed(f"{error}; recovery directories: {paths}") from error


def develop(artifacts):
    """Finish every copy before replacing the first live dev executable."""
    with staged_files() as stage:
        for package, (binary, program) in artifacts.items():
            if any((package / parent).is_symlink() for parent in Path(program).parents):
                raise SystemExit(f"{package.name}: invalid development binary directory")
            temporary = stage(package / program)
            copy_binary(package, binary, program, temporary)
        # As with bundles and ZIPs, refuse a launcher that changed while building.
        for package, (_, program) in artifacts.items():
            if not _matches_command(read_manifest(package), program):
                raise SystemExit(f"{package.name}: expected command {program}")


def ready_desktop(base):
    """Read compatibility from the selected built Desktop, not its sources."""
    binary = base / "bin/proteus-native"
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise SystemExit(f"{base}: missing executable bin/proteus-native")
    try:
        record = json.loads((base / "share/release-sources.json").read_text(encoding="utf-8"))
        protocol = record["desktop_protocol"]
        features = record["desktop_features"]
        if (type(protocol) is not int or not 0 < protocol < (1 << 32) or not isinstance(features, list)
                or not all(isinstance(feature, str) and feature for feature in features)):
            raise ValueError("invalid Desktop protocol or features")
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise SystemExit(f"{base}: missing or invalid Desktop compatibility metadata: {error}") from error
    return protocol, set(features)


def check_compatibility(package, desktop):
    manifest = read_manifest(package)
    protocol, features = desktop
    if type(manifest.get("protocol")) is not int or manifest["protocol"] != protocol:
        raise SystemExit(f"{package.name}: extension protocol {manifest.get('protocol')!r} "
                         f"does not match ready Desktop protocol {protocol}")
    required = manifest.get("required_features", [])
    if not isinstance(required, list) or not all(isinstance(feature, str) for feature in required):
        raise SystemExit(f"{package.name}: required_features must be a string array")
    unique = set(required)
    missing = sorted(unique - features)
    if missing:
        raise SystemExit(f"{package.name}: ready Desktop lacks features: {', '.join(missing)}")
    if len(unique) != len(required):
        raise SystemExit(f"{package.name}: required_features must not contain duplicate entries")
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
    previous = json.loads((destination / "extension.json").read_text(encoding="utf-8"))
    if not isinstance(previous, dict) or previous.get("id") != destination.name:
        raise ValueError(f"{destination}: existing directory belongs to a different package")
    return True


def discard_stage(directory):
    """Only clean our private staging tree. Copied package directories may be read-only."""
    try:
        try:
            shutil.rmtree(directory)
        except PermissionError:
            if not hasattr(os, "fwalk"):
                raise
            for _, _, _, fd in os.fwalk(directory, follow_symlinks=False):
                os.fchmod(fd, 0o700)
            shutil.rmtree(directory)
    except OSError as error:
        print(f"Cannot clean extension staging directory {directory}: {error}", file=sys.stderr)


def replace_install(staged, destination):
    if replaceable(destination):
        exchange_directories(staged, destination)
        return staged
    os.rename(staged, destination)
    return None


def publish_installs(root, packages):
    """Keep the Desktop root lock until every selected package is installed or rolled back."""
    import fcntl  # --install-for is Linux-only

    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ValueError("extension directory is busy; retry installation") from error
        # A Desktop install may have replaced any destination during staging.
        for _, destination in packages:
            replaceable(destination)
        publish_set(packages, replace_install, exchange_directories)
    finally:
        os.close(fd)
    for _, destination in packages:
        print(f"Installed {destination}", flush=True)


def selected_install(artifacts, root, desktop):
    """Stage the entire selection; delay publication until every package passes."""
    try:
        root.mkdir(parents=True, exist_ok=True)
        with ExitStack() as cleanup:
            directory = Path(tempfile.mkdtemp(prefix=".extension-install-", dir=root))
            cleanup.callback(discard_stage, directory)
            staged_packages = []
            for package, artifact in artifacts.items():
                staged = stage_package(directory, package, artifact)
                program = artifact[1]
                manifest = check_compatibility(staged, desktop)
                if not _matches_command(manifest, program) or not os.access(staged / program, os.X_OK):
                    raise ValueError(f"{package.name}: expected executable {program}")
                staged_packages.append((staged, root / package.name))
            try:
                publish_installs(root, staged_packages)
            except RollbackFailed as error:
                cleanup.pop_all()
                raise ValueError(f"{error}; recovery directory: {directory}") from error
    except (OSError, ValueError) as error:
        raise SystemExit(f"Cannot install packages in {root}: {error}") from error
    print("Restart Proteus Desktop to rescan user extensions. Bundled IDs take precedence.")


def write_archive(package, temporary):
    """Write and validate the same ZIP for both selected and complete releases."""
    with zipfile.ZipFile(temporary, "w", zipfile.ZIP_DEFLATED, compresslevel=5,
                         strict_timestamps=False) as zipped:
        for path in sorted(package.rglob("*")):
            if path.is_file():
                zipped.write(path, path.relative_to(package))
    with zipfile.ZipFile(temporary) as zipped:
        if zipped.testzip() is not None:
            raise SystemExit(f"{package.name}: failed ZIP validation")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    publication = parser.add_mutually_exclusive_group()
    publication.add_argument("--output", type=Path, help="ZIP directory (default: dist)")
    publication.add_argument("--bundle", type=Path, help="assemble packages into a new directory instead of ZIPs")
    publication.add_argument("--dev", action="store_true", help="build binaries into the source packages")
    parser.add_argument("--no-build", action="store_true", help="package existing release binaries without Cargo")
    parser.add_argument("--package", action="append", metavar="ID",
                        help="build only this package (repeat with --install-for)")
    parser.add_argument("--install-for", type=Path, metavar="PORTABLE",
                        help="install selected user packages for this Desktop; bundled IDs take precedence (Linux)")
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
        artifacts = selected_set(packages)
        # A portable may have been rebuilt while Cargo was compiling the extensions.
        selected_install(artifacts, root, ready_desktop(args.install_for))
        return
    output = args.output or ROOT / "dist"
    if args.package:
        if len(args.package) != 1:
            parser.error("--package must be supplied exactly once")
        if args.no_build:
            parser.error("--package requires a fresh selected build; --no-build is for reusing the complete set")
        if args.bundle:
            parser.error("--package cannot be combined with --bundle; use a selected ZIP or --dev")
        package = selected_package(args.package[0])
        if args.dev and (package / "bin").is_symlink():
            parser.error("the selected package bin directory must not be a symlink")
        if not args.dev:
            outside_package_sources(output, [package])
        artifacts = selected_set([package])
    elif args.dev:
        artifacts = binaries(build=not args.no_build)
    elif args.bundle:
        assemble(args.bundle, build=not args.no_build)
        return
    else:
        outside_package_sources(output, package_sources())
        output.mkdir(parents=True, exist_ok=True)
        artifacts = complete_set(not args.no_build)

    if args.dev:
        develop(artifacts)
    else:
        with tempfile.TemporaryDirectory() as directory:
            packages = stage_packages(Path(directory), artifacts)
            with staged_files() as stage:
                for package in packages:
                    write_archive(package, stage(output / f"{package.name}.zip"))
            for package in packages:
                print(output / f"{package.name}.zip")


if __name__ == "__main__":
    main()
