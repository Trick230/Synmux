# Linux's guards for a process with an AI model. Rust joins this file in front of filter.py and of source.py, which set
# ERR, the stream for the line that says why, and may set `prefix` and `step`, its first words.
import os
import sys
import threading
import time

LINUX = sys.platform.startswith("linux")
NO_MEMORY = "Not enough free memory for this model" if LINUX else "Not enough graphics card memory for this model"
FLOOR = 3 << 29  # bytes of memory that a model leaves free on Linux
START = 4 << 30  # the least there must be to load one
LOCK_WAIT = 30  # seconds for another process's model to leave
AI = r"\b(ort|onnx|mlrt|vsscale|vsmlrt|DPIR|ArtCNN)\b"  # what a script that loads a model by itself says
prefix = "Filters"
step = "start"
guarded = None  # the lock's file, once guard() ran
refused = None  # why it did not get it


class NoFit(Exception):
    pass


class Refused(Exception):
    pass


def available():
    """Linux: the bytes of memory that can still be had."""
    with open("/proc/meminfo", "rb") as f:
        for line in f:
            if line.startswith(b"MemAvailable:"):
                return int(line.split()[1]) * 1024
    raise OSError("no MemAvailable")


def room(need):
    """Linux: raises NoFit unless `need` bytes of memory can be had."""
    if available() < need:
        raise NoFit(NO_MEMORY)


def locked():
    """Linux: waits for the one lock of a process with a model; its file."""
    global refused
    import fcntl
    import pwd
    folder = os.environ.get("XDG_RUNTIME_DIR", "")
    other = os.path.join(folder, "synmux-ai.lock") if os.path.isdir(folder) else f"/tmp/synmux-ai-{os.getuid()}.lock"
    flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC
    try:
        try:  # the real home, whatever the variables say: Flatpak windows and a native install share this one
            path = os.path.join(pwd.getpwuid(os.getuid()).pw_dir, ".cache", "synmux-ai.lock")
            held = os.open(path, flags, 0o600)
        except (KeyError, OSError):
            path = other
            held = os.open(path, flags, 0o600)
        until = time.monotonic() + LOCK_WAIT
        while True:
            try:
                fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= until:
                    refused = "Another AI model is already running in Synmux"
                    raise RuntimeError(refused)
                time.sleep(0.1)
    except OSError as e:
        raise RuntimeError(f"Cannot lock {path}: {e.strerror}") from e
    return held


def guard(alone=True):
    """Linux, once per process and before a model is loaded: the kernel is to take this process first, one process at a
    time has a model, and it ends before the memory does, which the graphics card shares. `alone`
    False, for what only reads a script (source.py's `info`): no lock, and it leaves before the watchdog of the job
    that has it."""
    global guarded, refused
    if guarded is not None:
        return
    if refused:
        raise RuntimeError(refused)
    try:
        with open("/proc/self/oom_score_adj", "w") as f:
            f.write("1000")
    except OSError:
        pass
    held = locked() if alone else True
    floor = FLOOR if alone else 2 * FLOOR
    try:
        available()
    except OSError as e:
        refused = "Cannot read the free memory (/proc/meminfo)"
        raise RuntimeError(refused) from e

    def watch():
        try:
            while available() >= floor:
                time.sleep(0.02)
            print(f"\n{prefix}: {step}: {NO_MEMORY}", file=ERR, flush=True)
        finally:
            os._exit(4)

    threading.Thread(target=watch, daemon=True).start()
    guarded = held
