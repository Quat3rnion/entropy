"""Snapshot state and check the complete inventory before restore."""

import fcntl
import hashlib
import json
import os
from datetime import datetime, timezone
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile


SIDECARS = ("-wal", "-shm", "-journal")
PARTS = ("git-objects", "contracts", "skills")
MANIFEST = "MANIFEST.json"
SQLITE_HEADER = b"SQLite format 3\0"


def is_database(path):
    if path.suffix == ".db":
        return True
    with path.open("rb") as file:
        return file.read(16) == SQLITE_HEADER


def sqlite(path, *args, immutable=False, readonly=True):
    filename = path.as_uri() + "?immutable=1" if immutable else str(path)
    options = ["-readonly"] if readonly else []
    result = subprocess.run(
        ["sqlite3", "-batch", "-bail", "-init", "/dev/null", *options,
         "-cmd", ".timeout 5000", filename, *args],
        capture_output=True, text=True,
    )
    if result.returncode:
        raise ValueError(f"SQLite check or backup failed for {path}: {result.stderr.strip()}")
    return result.stdout.rstrip("\n")


def check_database(path):
    result = sqlite(path, "PRAGMA integrity_check;", immutable=True)
    if result != "ok":
        raise ValueError(f"SQLite integrity_check failed for {path}: {result}")
    return result


def sqlite_quote(path):
    # The SQLite CLI parses C escapes inside double quotes.
    escaped = "".join(f"\\{ord(c):03o}" if ord(c) < 32 or c in '"\\' else c for c in str(path))
    return f'"{escaped}"'


def snapshot(source, dest, links=None, skip=(), worker_data=False, overlay=False,
             state_root=False):
    if links is None:
        links = {}
    dest.mkdir()
    whiteout_parent = False
    for path in sorted(source.iterdir()):
        if path.name in skip or (not worker_data and path.name.endswith(SIDECARS)):
            continue
        target = dest / path.name
        status = path.lstat()
        mode = status.st_mode
        if stat.S_ISDIR(mode):
            if state_root and path.name == "transfers":
                # Transferred files are opaque, including SQLite contents.
                # Staging files are not yet associated with durable messages.
                snapshot(path, target, links, skip={"staging"}, worker_data=True)
            elif state_root and path.name in ("projects", "command-quarantine"):
                # Cloned repositories and the files that a command displaced
                # are copied file for file.
                snapshot(path, target, links, worker_data=True)
            else:
                snapshot(path, target, links, worker_data=worker_data, overlay=overlay)
        elif (stat.S_ISREG(mode) and not worker_data and is_database(path)
              and not (state_root and path.name.startswith("command-recovery-"))):
            sqlite(path, f".backup {sqlite_quote(target)}")
            # .backup can copy a WAL-mode header. Make this copy independent
            # of WAL and SHM files, even when a reader opens it later.
            if sqlite(target, "PRAGMA journal_mode=DELETE;", readonly=False) != "delete":
                raise ValueError(f"Cannot disable WAL mode for {target}")
            subprocess.run(["cp", "-a", "--attributes-only", "--", path, target], check=True)
        elif stat.S_ISREG(mode) or stat.S_ISLNK(mode):
            key = (status.st_dev, status.st_ino)
            if key in links:
                os.link(links[key], target, follow_symlinks=False)
            else:
                subprocess.run(["cp", "-a", "--", path, target], check=True)
                if status.st_nlink > 1:
                    links[key] = target
        elif overlay and stat.S_ISCHR(mode) and status.st_rdev == 0:
            # Overlayfs permits an xattr whiteout as well as the kernel's
            # native device marker. The backup stays ordinary files.
            target.touch(mode=0o600)
            os.setxattr(target, "user.overlay.whiteout", b"y")
            whiteout_parent = True
        elif not worker_data:
            raise ValueError(f"Cannot back up special file: {path}")
    if os.geteuid() == 0:
        subprocess.run(["chown", "--reference", source, dest], check=True)
    shutil.copystat(source, dest)
    if whiteout_parent and "user.overlay.opaque" not in os.listxattr(dest):
        os.setxattr(dest, "user.overlay.opaque", b"x")


def snapshot_workstations(state, dest):
    """The general state snapshot skips runtime mount directories."""
    source = state / "workstations"
    if not source.is_dir():
        return
    # Use the project's saved setting, including before its next command.
    config_db = dest.parent / "board.db"
    if not config_db.is_file():
        raise ValueError("The workstation backup requires the saved project configuration.")
    has_settings = sqlite(config_db,
                          "SELECT count(*) FROM pragma_table_info('projects') WHERE name = 'worker_settings';")
    config = sqlite(config_db, """
        SELECT id FROM projects
        WHERE json_extract(worker_settings, '$.workstation.cache_only') = 1;
    """) if has_settings == "1" else ""
    cache_only = set(config.splitlines())
    per_agent = {}
    if has_settings == "1":
        policy = sqlite(config_db, """
            SELECT coalesce(json_group_object(id, json_extract(worker_settings,
                '$.workstation.cache_only_agents')), '{}') FROM projects;
        """)
        per_agent = json.loads(policy)
    dest.mkdir(mode=0o700)
    for project in sorted(source.iterdir()):
        if not project.is_dir() or project.is_symlink() or project.name in cache_only:
            continue
        project_dest = dest / project.name
        for workstation in sorted(project.iterdir()):
            if not workstation.is_dir() or workstation.is_symlink():
                continue
            if not (workstation / "identity").is_file():
                continue
            if (workstation / "identity").read_text() in (per_agent.get(project.name) or []):
                continue
            target = project_dest / workstation.name
            project_dest.mkdir(mode=0o700, exist_ok=True)
            target.mkdir(mode=0o700)
            # Use the same lock order as the controller. A live command or
            # overlay merge must not change a tree while it is copied.
            with (workstation / "home.lock").open("a") as home_lock, \
                    (workstation / "base.lock").open("a") as base_lock:
                fcntl.flock(home_lock, fcntl.LOCK_EX)
                fcntl.flock(base_lock, fcntl.LOCK_EX)
                for name in ("home", "upper"):
                    src = workstation / name
                    if src.is_dir() and not src.is_symlink():
                        snapshot(src, target / name, worker_data=True, overlay=(name == "upper"))
                for name in ("identity", "generation", "conflicts.json", "quota-blocked"):
                    src = workstation / name
                    if src.is_file() and not src.is_symlink():
                        shutil.copy2(src, target / name)


def inventory(root):
    def walk(directory):
        for path in sorted(directory.iterdir()):
            if directory == root and path.name == MANIFEST:
                continue
            if path.name.endswith(SIDECARS) and not is_worker_data(path.relative_to(root)):
                raise ValueError(f"Unexpected SQLite sidecar: {path}")
            status = path.lstat()
            entry = {"path": path.relative_to(root).as_posix()}
            if is_worker_data(entry["path"]) and not stat.S_ISLNK(status.st_mode):
                attrs = {key: os.getxattr(path, key).hex() for key in os.listxattr(path)
                         if key.startswith("user.overlay.")}
                if attrs:
                    entry["overlay_xattrs"] = attrs
            if stat.S_ISDIR(status.st_mode):
                yield {**entry, "type": "directory"}
                yield from walk(path)
            elif stat.S_ISLNK(status.st_mode):
                link = os.fsencode(os.readlink(path))
                yield {**entry, "type": "symlink", "size": len(link),
                       "sha256": hashlib.sha256(link).hexdigest()}
            elif stat.S_ISREG(status.st_mode):
                digest = hashlib.sha256()
                with path.open("rb") as file:
                    for data in iter(lambda: file.read(1024 * 1024), b""):
                        digest.update(data)
                yield {**entry, "type": "file", "size": status.st_size, "sha256": digest.hexdigest()}
            else:
                raise ValueError(f"Unexpected special file: {path}")
    return list(walk(root))


def is_worker_data(path):
    part, *names = Path(path).parts[:2]
    return part == "state" and bool(names) and (
        names[0] in ("workstations", "projects", "command-quarantine")
        or names[0].startswith("command-recovery-"))


def check_databases(root, files):
    for entry in files:
        if (entry["type"] == "file" and not is_worker_data(entry["path"])
                and Path(entry["path"]).parts[:2] != ("state", "transfers")):
            path = root / entry["path"]
            if is_database(path):
                entry["sqlite_integrity_check"] = check_database(path)


def create(state, logs, dest, version):
    state = Path(state).resolve()
    logs = Path(logs).resolve()
    dest = Path(dest).resolve()
    if not state.is_dir():
        raise ValueError(f"No state directory at {state}")
    if dest.is_relative_to(state) or dest.is_relative_to(logs):
        raise ValueError("Use a backup destination outside the state and log directories.")

    started = datetime.now(timezone.utc)
    dest.mkdir(parents=True, exist_ok=True)
    target = Path(tempfile.mkdtemp(prefix=started.strftime("%Y%m%dT%H%M%S-"), dir=dest))
    print(f"Backing up {state} to {target}", flush=True)
    # Older builds could leave grep artifacts in state after a crash.
    # Scratch holds temporary files and worktrees. The command originals are
    # copies for commands that run now.
    snapshot(state, target / "state",
             skip={"workstations", "tool-results", "scratch", "command-originals"},
             state_root=True)
    snapshot_workstations(state, target / "state" / "workstations")
    if logs.is_dir():
        snapshot(logs, target / "logs")
    for name in PARTS:
        part = target / "state" / name
        if part.is_dir() and not part.is_symlink():
            subprocess.run(["cp", "-a", "--", part, target / name], check=True)
    files = inventory(target)
    check_databases(target, files)
    manifest = {"timestamp": started.isoformat(), "controller_version": version, "files": files}
    (target / MANIFEST).write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    with tempfile.NamedTemporaryFile(dir=dest, prefix=".latest-", delete=False, mode="w") as latest:
        print(target, file=latest)
    os.replace(latest.name, dest / "latest")
    print(f"Backup ready: {target}")


def verify(source, state, logs):
    source = Path(source).resolve()
    manifest_path = source / MANIFEST
    if not manifest_path.is_file() or manifest_path.is_symlink():
        raise ValueError(f"No manifest at {manifest_path}")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    expected = manifest.get("files") if isinstance(manifest, dict) else None
    if not isinstance(expected, list) or not all(isinstance(entry, dict) for entry in expected):
        raise ValueError("Invalid manifest file list.")
    files = inventory(source)
    if ([{k: v for k, v in entry.items() if k != "sqlite_integrity_check"} for entry in expected]
            != files):
        raise ValueError("Backup checksum or file list does not match the manifest.")
    for name in ("state", "logs", *PARTS):
        part = source / name
        if (name == "state" or os.path.lexists(part)) and (not part.is_dir() or part.is_symlink()):
            raise ValueError(f"Invalid backup directory: {part}")
    check_databases(source, files)
    if expected != files:
        raise ValueError("SQLite integrity results do not match the manifest.")

    # Old sidecars can be replayed against a restored database. Do not delete
    # them or let the copy proceed when a destination still has them.
    for entry in files:
        if "sqlite_integrity_check" not in entry:
            continue
        part, _, path = entry["path"].partition("/")
        if part == "logs":
            dest = Path(logs) / path
        elif part in ("state", *PARTS):
            dest = Path(state) / (path if part == "state" else entry["path"])
        else:
            continue
        for suffix in SIDECARS:
            if os.path.lexists(str(dest) + suffix):
                raise ValueError(f"Existing SQLite sidecar for {dest}. Use a fresh state directory.")


if __name__ == "__main__":
    try:
        if sys.argv[1] == "create":
            create(*sys.argv[2:])
        else:
            verify(*sys.argv[2:])
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
