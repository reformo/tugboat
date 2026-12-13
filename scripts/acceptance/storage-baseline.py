#!/usr/bin/env python3
"""Measure a disposable Hull store on an Apple silicon Mac."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import tempfile


REPO = Path(__file__).resolve().parents[2]
HULL = REPO / ".build/brig-runtime/bin/hull"
HDIUTIL = "/usr/bin/hdiutil"


def guard(root, *paths):
    device = root.stat().st_dev
    for path in paths:
        if not path.is_absolute() or not path.is_relative_to(root) or path == root:
            raise ValueError(f"Path is outside the disposable root: {path}")
        for part in (path, *list(path.parents)[: len(path.parts) - len(root.parts) - 1]):
            if part.is_symlink() or (part.exists() and part.stat().st_dev != device):
                raise ValueError(f"Path crosses a link or volume: {part}")
        if path.resolve() != path:
            raise ValueError(f"Path changed during validation: {path}")


def command(environment, *arguments, timeout=60):
    result = subprocess.run(
        arguments, env=environment, stdin=subprocess.DEVNULL,
        capture_output=True, check=False, timeout=timeout,
    )
    if result.returncode:
        raise RuntimeError(f"{arguments[0]} exited {result.returncode}: {result.stderr.decode(errors='replace')}")
    return result.stdout


def mounts(environment, image):
    images = plistlib.loads(command(environment, HDIUTIL, "info", "-plist"))["images"]
    return [
        Path(entity["mount-point"]).resolve()
        for record in images if Path(record.get("image-path", "/")).resolve() == image
        for entity in record.get("system-entities", []) if "mount-point" in entity
    ]


def fingerprint(path):
    info = path.stat()
    return [info.st_dev, info.st_ino, hashlib.sha256(path.read_bytes()).hexdigest()]


def seed(path, value):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    path.write_text(value)
    return path


def baseline(root, compact, native):
    build = json.loads((HULL.parents[1] / "build.json").read_text())
    pin = json.loads((REPO / "config/hull-compat.json").read_text())
    if build["hull"]["commit"] != pin["commit"] or build["hull"]["version"] != pin["version"]:
        raise ValueError("The prepared Hull is from a different checkout.")
    if hashlib.sha256(HULL.read_bytes()).hexdigest() != build["hull"]["binarySha256"]:
        raise ValueError("The prepared Hull digest changed.")

    homes = [root / name for name in ("home", "second", "missing")]
    home = homes[0]
    sentinel_root = Path(tempfile.mkdtemp(prefix="ts-sentinel.", dir=root.parent))
    sentinel = seed(sentinel_root / "external", "external sentinel")
    outside_before = fingerprint(sentinel)
    alias = root / "redirect"
    alias.symlink_to(sentinel_root, target_is_directory=True)
    for redirected in (sentinel_root, alias):
        try:
            guard(root, redirected / "unwritten")
        except ValueError:
            pass
        else:
            raise AssertionError("A redirected home passed validation.")
    if (sentinel_root / "unwritten").exists() or fingerprint(sentinel) != outside_before:
        raise AssertionError("The external sentinel changed during setup refusal.")
    alias.unlink()

    protected = {}
    for item in [
        (root / "records" / "accounts.json", '{"token":"synthetic"}'),
        (root / "records" / "projects.json", '{"fixtureProjects":["first","second"]}'),
        (root / "records" / "usage.json", '{"fixtureUsage":42}'),
        (root / "first-project" / "source", "first source"),
        (root / "second-project" / "source", "second source"),
        (home / ".brig" / "tugboat-project-homes" / "first" / ".codex" / "sessions" / "chat.jsonl",
         '{"type":"session_meta","payload":{"id":"synthetic-codex"}}\n'),
        (home / ".brig" / "tugboat-project-homes" / "first" / ".claude" / "projects" / "chat.jsonl",
         '{"type":"user","sessionId":"synthetic-claude","message":{"role":"user","content":"fixture"}}\n'),
        (home / ".brig" / "tugboat-project-homes" / "second" / "sentinel", "second home"),
        (home / ".brig" / "policy" / "sentinel", "fixture policy and grant"),
    ]:
        guard(root, item[0])
        path = seed(*item)
        protected[path] = fingerprint(path)

    def environment(selected):
        temporary = root / "tmp"
        guard(root, selected, temporary)
        selected.mkdir(exist_ok=True, mode=0o700)
        temporary.mkdir(exist_ok=True, mode=0o700)
        return {
            "HOME": str(selected), "TMPDIR": str(temporary), "DO_NOT_TRACK": "1",
            "PATH": f"{HULL.parent}:/usr/bin:/bin:/usr/sbin:/sbin",
        }

    env = environment(home)
    version = command(env, HULL, "version").decode().strip()
    print(json.dumps({
        "root": str(root), "hull": version, "storeCompactHelp": command(env, HULL, "store", "compact", "--help").decode(),
        "pruneHelp": command(env, HULL, "prune", "--help").decode(),
        "redirectedHomesRefused": True,
    }, indent=2), flush=True)

    def setup(selected):
        env = environment(selected)
        image = selected / ".hull" / "hull-store.sparseimage"
        mount = image.with_name("store")
        guard(root, image, mount)
        if image.exists() or mount.exists() or mounts(env, image):
            raise ValueError("The disposable store already exists.")
        image.parent.mkdir(mode=0o700)
        command(env, HDIUTIL, "create", "-type", "SPARSE", "-fs", "Case-sensitive APFS",
                "-size", "512m", "-volname", "Tugboat-storage-fixture", image)
        return env, image, mount

    def open_store(env, image, mount):
        guard(root, image, mount)
        command(env, HULL, "images")
        if mounts(env, image) != [mount] or mount.stat().st_dev == image.stat().st_dev:
            raise ValueError("The mounted volume does not belong to the disposable image.")

    def measure(image, mount):
        disk = shutil.disk_usage(mount) if mount.is_mount() else None
        return {
            "allocatedBytes": image.stat().st_blocks * 512,
            "internalUsedBytes": disk.used if disk else None,
            "hostFreeBytes": shutil.disk_usage(image.parent).free,
        }

    first = setup(home)
    second = setup(homes[1])
    _, image, mount = first
    try:
        open_store(*first)
        open_store(*second)
        foreign = seed(mount / "instances/foreign/state.json", '{"id":"foreign","status":"stopped","pid":0}')
        foreign_hash = hashlib.sha256(foreign.read_bytes()).hexdigest()
        other = seed(second[2] / "sentinel", "other store")
        protected[other] = fingerprint(other)
        os.sync()
        other_bytes = second[1].stat().st_blocks * 512
        empty = measure(image, mount)
        payload = mount / "reclaimable"
        with payload.open("xb") as file:
            for _ in range(96):
                file.write(os.urandom(1024 * 1024))
            file.flush()
            os.fsync(file.fileno())
        os.sync()
        full = measure(image, mount)
        payload.unlink()
        os.sync()
        deleted = measure(image, mount)
        print(json.dumps({"empty": empty, "full": full, "afterDelete": deleted}), flush=True)
        if deleted["allocatedBytes"] <= empty["allocatedBytes"] + 16 * 1024 * 1024:
            raise AssertionError("The fixture did not reproduce retained backing allocation.")
        if full["internalUsedBytes"] - deleted["internalUsedBytes"] < 80 * 1024 * 1024:
            raise AssertionError("The fixture did not release internal space.")
        if native:
            print(command({**env, "TUGBOAT_STORAGE_FIXTURE": str(root)}, native,
                          "--ignored", "--exact", "storage::maintenance::compact::tests::compacts_the_reviewed_disposable_store",
                          "--nocapture", timeout=330).decode(), flush=True)
        elif compact:
            command(env, HULL, "store", "compact", timeout=300)
        else:
            command(env, HULL, "store", "detach")
        if mounts(env, image):
            raise AssertionError("The image is still mounted.")
        detached = measure(image, mount)
        if (compact or native) and detached["allocatedBytes"] >= deleted["allocatedBytes"]:
            raise AssertionError("The reclaimable fixture must release host allocation.")
        open_store(*first)
        if hashlib.sha256(foreign.read_bytes()).hexdigest() != foreign_hash:
            raise AssertionError("The foreign instance changed.")
        if any(fingerprint(path) != before for path, before in protected.items()):
            raise AssertionError("A protected fixture changed.")
        if second[1].stat().st_blocks * 512 != other_bytes:
            raise AssertionError("The independent image allocation changed.")
        missing = homes[2] / ".hull" / "hull-store.sparseimage"
        if missing.exists() or homes[2].exists():
            raise AssertionError("The missing store fixture changed.")
        print(json.dumps({
            "full": full, "afterDelete": deleted, "detached": detached,
            "reopened": measure(image, mount), "protected": {
                str(path.relative_to(root)): value for path, value in protected.items()
            },
            "foreignSha256": foreign_hash, "independentAllocatedBytes": other_bytes,
            "missingStoreUntouched": True,
        }, indent=2), flush=True)
    finally:
        for env, image, mount in (first, second):
            if mounts(env, image) == [mount] and mount.stat().st_dev != image.stat().st_dev:
                command(env, HDIUTIL, "detach", mount)
            if mounts(env, image):
                raise AssertionError(f"The harness left its image mounted: {image}")
    print("Both fixture images are detached.", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compact", action="store_true")
    parser.add_argument("--native", type=Path, help="Rust test executable from this checkout")
    options = parser.parse_args()
    if os.uname().sysname != "Darwin" or os.uname().machine != "arm64":
        parser.error("Use an Apple silicon Mac.")
    if options.native:
        native = options.native.resolve(strict=True)
        if native.parent != REPO / "src-tauri/target/debug/deps" or not re.fullmatch(r"tugboat-[0-9a-f]{16}", native.name):
            parser.error("Use the native test executable built by Cargo in this checkout.")
        options.native = native
    os.umask(0o077)
    root = Path(tempfile.mkdtemp(prefix="ts.", dir="/private/tmp"))
    if root.resolve() != root or stat.S_IMODE(root.stat().st_mode) != 0o700:
        raise ValueError("The fixture root is not a private directory.")
    baseline(root, options.compact, options.native)
