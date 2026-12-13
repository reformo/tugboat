#!/usr/bin/env python3
"""Prepare and verify a disposable Tugboat Settings acceptance fixture."""

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time


sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("storage_baseline", Path(__file__).with_name("storage-baseline.py"))
baseline = importlib.util.module_from_spec(spec)
spec.loader.exec_module(baseline)
REPO = baseline.REPO
BIN = REPO / ".build/brig-runtime/bin"
APP_NAME = "Tugboat Storage Proof"
IDENTIFIER = "sh.brig.desktop.storage-proof"


def fixture_environment(root):
    home = root / "home"
    temporary = root / "tmp"
    baseline.guard(root, home, temporary)
    return {
        "HOME": str(home), "CFFIXED_USER_HOME": str(home), "TMPDIR": str(temporary),
        "DO_NOT_TRACK": "1", "PATH": f"{BIN}:/usr/bin:/bin:/usr/sbin:/sbin",
    }


def fixture(root):
    if root.parent != Path("/private/tmp") or not root.name.startswith("tbs-ui."):
        raise ValueError("Use a new private desktop proof root.")
    if root.resolve() != root or root.stat().st_uid != os.getuid() or stat.S_IMODE(root.stat().st_mode) != 0o700:
        raise ValueError("The desktop proof root does not have verified ownership.")
    baseline.guard(root, root / "fixture.json")
    result = json.loads((root / "fixture.json").read_text())
    home = root / "home"
    if Path(result["records"]) != home / "Library/Application Support/Tugboat Dev":
        raise ValueError("Unexpected records root.")
    if Path(result["runtimeHome"]) != home / ".tugboat-dev":
        raise ValueError("Unexpected runtime home.")
    baseline.guard(root, Path(result["records"]), Path(result["runtimeHome"]))
    return result


def log_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def identity(path):
    status = path.stat()
    return {"Device": status.st_dev, "Inode": status.st_ino}


def digest(body):
    return hashlib.sha256(body).hexdigest()


def seed_installations(runtime, project, agent):
    home = Path(project["home"])
    cache = runtime / ".brig/agent-packages"
    records = cache / "projects" / home.name
    binary = "bin/codex" if agent == "codex" else "claude"
    names = []
    entries = []
    for index in range(1, 4):
        version = f"{index}.0.0"
        name = f".tugboat-{agent}-{version}-" + str(index) * 24
        payload = (f"#!/bin/sh\nprintf '%s\\n' 'synthetic {agent} {version}'\n").encode() + b"#" * 65536
        target = baseline.seed(home / name / binary, payload.decode())
        target.chmod(0o700)
        files = {binary: {"Size": len(payload), "Hash": digest(payload), "Executable": True}}
        package = cache / f"{agent}-{version}"
        package.mkdir(parents=True, mode=0o700)
        (package / "files.json").write_text(json.dumps(files))
        payload_path = package / "payload" / binary
        payload_path.parent.mkdir(parents=True, mode=0o700)
        payload_path.write_bytes(payload)
        entries.append({
            "Name": name, "Version": version, "Directory": identity(home / name), "Legacy": False,
            "Receipt": digest(json.dumps(files, separators=(",", ":")).encode()),
        })
        names.append(name)
    (home / (".tugboat-active-" + agent)).symlink_to(names[-1])
    records.mkdir(parents=True, exist_ok=True, mode=0o700)
    log_json(records / (agent + ".json.installations"), {
        "Environment": project["environment"], "Agent": agent, "Home": identity(home),
        "Entries": entries, "Pending": None, "Removal": None,
    })
    (records / (agent + ".json.lock")).touch()
    return [str(home / name) for name in names]


def bundle(root, application):
    if application.resolve(strict=True) != REPO / "src-tauri/target/debug/tugboat":
        raise ValueError("Build the debug executable in this checkout.")
    app = root / (APP_NAME + ".app") / "Contents"
    macos = app / "MacOS"
    resources = app / "Resources"
    macos.mkdir(parents=True)
    resources.mkdir()
    shutil.copy2(application, macos / "tugboat")
    for binary in BIN.iterdir():
        shutil.copy2(binary, macos / binary.name, follow_symlinks=True)
    runtime = resources / "runtime"
    runtime.mkdir()
    for name in ["build.json", "mke2fs.conf", "network-attribution"]:
        shutil.copy2(BIN.parent / name, runtime)
    shutil.copytree(BIN.parent / "registry", runtime / "registry")
    shutil.copytree(REPO / "resources/fonts", resources / "fonts")
    launcher = macos / "storage-proof"
    bindings = " ".join(f"{name}={shlex.quote(value)}" for name, value in fixture_environment(root).items())
    launcher.write_text(
        "#!/bin/sh\nset -eu\n"
        f"test \"$(cd {shlex.quote(str(root))} && pwd -P)\" = {shlex.quote(str(root))}\n"
        f"cd {shlex.quote(str(REPO))}\n"
        f"exec /usr/bin/env -i {bindings} {shlex.quote(str(macos / 'tugboat'))} \"$@\"\n"
    )
    launcher.chmod(0o700)
    (app / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleExecutable": launcher.name, "CFBundleIdentifier": IDENTIFIER,
        "CFBundleName": APP_NAME, "CFBundleDisplayName": APP_NAME,
        "CFBundlePackageType": "APPL", "CFBundleVersion": "1",
    }))
    return macos / "tugboat"


def prepare(test, application):
    root = Path(tempfile.mkdtemp(prefix="tbs-ui.", dir="/private/tmp"))
    if root.resolve() != root or stat.S_IMODE(root.stat().st_mode) != 0o700:
        raise ValueError("The desktop proof requires a fresh private directory.")
    print(root, flush=True)
    env = fixture_environment(root)
    for directory in ("home", "tmp"):
        (root / directory).mkdir(mode=0o700)
    if test.resolve().parent != REPO / "src-tauri/target/debug/deps" or not re.fullmatch("tugboat-[0-9a-f]{16}", test.name):
        raise ValueError("Use this checkout's Rust test executable.")
    baseline.command({**env, "TUGBOAT_STORAGE_DESKTOP_FIXTURE": str(root)}, test,
                     "--ignored", "--exact", "storage::maintenance::desktop_fixture::seed_desktop_storage")
    data = fixture(root)
    runtime = Path(data["runtimeHome"])
    first, second = data["projects"]
    registry = Path(data["records"]) / "projects.json"
    baseline.guard(root, registry)
    saved = json.loads(registry.read_text())
    sibling = next(project for project in saved["projects"] if project["name"] == "second")
    sibling["name"] = "Second project with a long name for the storage layout check " * 2
    log_json(registry, saved)
    for project in [first, second]:
        baseline.guard(root, Path(project["home"]))
    protected = [
        baseline.seed(root / "first/source.txt", "first project"),
        baseline.seed(root / "second/source.txt", "second project"),
        baseline.seed(Path(second["home"]) / "sibling", "second home"),
        baseline.seed(Path(data["records"]) / "synthetic-accounts.json", '{"access":"synthetic"}'),
        baseline.seed(Path(data["records"]) / "synthetic-usage.json", '{"agent":"codex","requests":3,"environment":"fixture"}'),
        baseline.seed(Path(data["records"]) / "synthetic-membership.json", '{"codex":"first","claude-code":"first"}'),
        baseline.seed(Path(data["records"]) / "synthetic-grants.json", '{"credential":"synthetic-grant","scope":"fixture"}'),
        baseline.seed(runtime / ".brig/policies/synthetic-policy.yaml", "egress: deny\n"),
        baseline.seed(Path(first["home"]) / ".codex/sessions/chat.jsonl", '{"type":"session_meta","payload":{"id":"synthetic"}}\n'),
        baseline.seed(Path(first["home"]) / ".claude/projects/chat.jsonl", '{"type":"user","sessionId":"synthetic"}\n'),
    ]
    data["installations"] = {agent: seed_installations(runtime, first, agent) for agent in ("codex", "claude")}
    data["executable"] = str(bundle(root, application))
    data["protected"] = {str(path): baseline.fingerprint(path) for path in protected}

    store = runtime / ".hull/store"
    image = store.with_name("hull-store.sparseimage")
    baseline.guard(root, image, store)
    image.parent.mkdir(mode=0o700)
    hull_env = {**env, "HOME": str(runtime)}
    baseline.command(hull_env, baseline.HDIUTIL, "create", "-type", "SPARSE", "-fs",
                     "Case-sensitive APFS", "-size", "512m", "-volname", "Tugboat desktop proof", image)
    baseline.command(hull_env, baseline.HULL, "images")
    require_mount(root, data)
    baseline.seed(store / "instances/foreign/state.json", '{"id":"foreign","status":"running","pid":0}')
    with (store / "payload").open("xb") as target:
        for _ in range(96):
            target.write(os.urandom(1024 * 1024))
        target.flush()
        os.fsync(target.fileno())
    (store / "payload").unlink()
    os.sync()
    data["beforeAllocatedBytes"] = image.stat().st_blocks * 512
    log_json(root / "fixture.json", data)
    print("Prepared synthetic records, two project homes, two agent histories, and a foreign instance.", flush=True)


def require_mount(root, data):
    mount = Path(data["runtimeHome"]) / ".hull/store"
    image = mount.with_name("hull-store.sparseimage")
    baseline.guard(root, image)
    if mount.resolve() != mount or baseline.mounts(fixture_environment(root), image) != [mount] or mount.stat().st_dev == image.stat().st_dev:
        raise ValueError("The desktop proof mount does not belong to its backing image.")
    return mount


def start(root, data):
    exe = Path(data["executable"])
    baseline.guard(root, exe)
    env = fixture_environment(root)
    build = baseline.command(env, exe, "--runtime-check").decode()
    (root / "runtime-check.json").write_text(build)
    with (root / "app.log").open("a") as log:
        child = subprocess.Popen([exe], env=env, stdout=log, stderr=log, cwd=REPO)
        print(f"{APP_NAME} pid {child.pid}. HOME={env['HOME']}.", flush=True)
        if child.wait() not in (0, -signal.SIGTERM):
            raise RuntimeError("The desktop proof exited with an error. Read the isolated app.log.")


def stop_foreign_fixture(root, data):
    state = require_mount(root, data) / "instances/foreign/state.json"
    if state.resolve() != state or json.loads(state.read_text()) != {"id": "foreign", "status": "running", "pid": 0}:
        raise ValueError("The synthetic foreign state changed.")
    log_json(state, {"id": "foreign", "status": "stopped", "pid": 0})


def verify(root, data):
    image = Path(data["runtimeHome"]) / ".hull/hull-store.sparseimage"
    baseline.guard(root, image)
    after = image.stat().st_blocks * 512
    assert after < data["beforeAllocatedBytes"]
    for name, paths in data["installations"].items():
        for index, value in enumerate(paths):
            path = Path(value)
            baseline.guard(root, path)
            assert path.exists() == (index != 0), (name, value)
        current = Path(paths[-1])
        assert (current.parent / (".tugboat-active-" + name)).readlink() == Path(current.name)
    for path, before in data["protected"].items():
        path = Path(path)
        baseline.guard(root, path)
        assert baseline.fingerprint(path) == before
    print(json.dumps({
        "build": data["executable"], "records": data["records"], "runtime": data["runtimeHome"],
        "beforeAllocatedBytes": data["beforeAllocatedBytes"], "afterAllocatedBytes": after,
        "protectedFiles": len(data["protected"]),
    }, indent=2))


def check_runtime(root, data, test):
    if test.parent != REPO / "src-tauri/target/debug/deps" or not re.fullmatch("tugboat-[0-9a-f]{16}", test.name):
        raise ValueError("Use this checkout's Rust test executable.")
    env = {**fixture_environment(root), "TUGBOAT_STORAGE_DESKTOP_FIXTURE": str(root)}
    require_mount(root, data)
    print(baseline.command(env, test, "--ignored", "--exact",
                           "storage::maintenance::desktop_fixture::exercise_desktop_storage_runtime",
                           "--nocapture", timeout=300).decode())
    verify(root, data)


def detach(root, data):
    image = Path(data["runtimeHome"]) / ".hull/hull-store.sparseimage"
    env = fixture_environment(root)
    baseline.guard(root, image)
    if baseline.mounts(env, image):
        mount = require_mount(root, data)
        baseline.command(env, baseline.HDIUTIL, "detach", mount)
    assert not baseline.mounts(env, image)
    print("The desktop proof image is detached.")


def end(root, data):
    executable = Path(data["executable"])
    baseline.guard(root, executable)
    env = fixture_environment(root)

    def running():
        output = baseline.command(env, "/bin/ps", "-axww", "-o", "uid=,pid=,command=")
        rows = (line.strip().split(maxsplit=2) for line in output.decode(errors="replace").splitlines())
        return [int(pid) for uid, pid, command in rows if int(uid) == os.getuid() and
                (command == str(executable) or command.startswith(str(executable) + " "))]

    for pid in running():
        os.kill(pid, signal.SIGTERM)
    deadline = time.monotonic() + 10
    while running() and time.monotonic() < deadline:
        time.sleep(0.1)
    if running():
        raise RuntimeError("The fixture application is still running.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    seed = actions.add_parser("prepare")
    seed.add_argument("test", type=Path)
    seed.add_argument("application", type=Path)
    for action in ["start", "stop-foreign-fixture", "verify", "detach", "end"]:
        actions.add_parser(action).add_argument("root", type=Path)
    runtime = actions.add_parser("check-runtime")
    runtime.add_argument("root", type=Path)
    runtime.add_argument("test", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    if args.action == "prepare":
        prepare(args.test.resolve(), args.application.resolve())
    elif args.action == "check-runtime":
        check_runtime(args.root, fixture(args.root), args.test.resolve(strict=True))
    else:
        actions = {"start": start, "stop-foreign-fixture": stop_foreign_fixture, "verify": verify, "detach": detach, "end": end}
        actions[args.action](args.root, fixture(args.root))
