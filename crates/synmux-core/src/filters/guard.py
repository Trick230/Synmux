# The guards for a process with an AI model that takes the PC's memory: Linux's, and Windows's on the processor. Rust
# joins this file in front of filter.py and of source.py, which set ERR, the stream for the line that says why, and may set
# `prefix` and `step`, its first words.
import os
import sys
import threading
import time

LINUX = sys.platform.startswith("linux")
shared = LINUX  # a model takes the PC's memory and guard() watches it; on Windows guard() says so
NO_MEMORY = "Not enough free memory for this model" if LINUX else "Not enough graphics card memory for this model"
FLOOR = 3 << 29  # bytes of memory that a model leaves free
START = 4 << 30  # the least there must be to load one
LOCK_WAIT = 30  # seconds for another process's model to leave
AI = r"\b(ort|onnx|mlrt|ncnn|vsscale|vsmlrt|DPIR|ArtCNN)\b"  # what a script that loads a model by itself says
NCNN_SCRIPT = "Scripts can use the graphics card for AI models only through ai_model()"
watched = None  # the files with the used and the total memory of the graphics card in use
prefix = "Filters"
step = "start"
status = None  # Windows: what available() reads into, made once
guarded = None  # the lock's file, once guard() ran
refused = None  # why it did not get it


class NoFit(Exception):
    pass


class Refused(Exception):
    pass


def available():
    """The bytes of memory that can still be had."""
    if not LINUX:  # Windows: the smaller of the free physical memory and the free commit
        import ctypes
        global status
        if status is None:
            class Status(ctypes.Structure):  # MEMORYSTATUSEX
                _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32)] + [(n, ctypes.c_uint64) for n in (
                    "physical", "free", "commit", "free_commit", "virtual", "free_virtual", "extended")]

            status = Status(ctypes.sizeof(Status))
        if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            raise OSError("GlobalMemoryStatusEx failed")
        return min(status.free, status.free_commit)
    with open("/proc/meminfo", "rb") as f:
        for line in f:
            if line.startswith(b"MemAvailable:"):
                return int(line.split()[1]) * 1024
    raise OSError("no MemAvailable")


def room(need):
    """Raises NoFit unless `need` bytes of memory can be had."""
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


def says_ncnn(text):
    """Whether a script's code names the graphics card's plugin; comments and strings, so paths, do not count."""
    import io
    import tokenize
    try:
        tokens = tokenize.generate_tokens(io.StringIO(text).readline)
        words = [t.string for t in tokens if t.type in (tokenize.NAME, tokenize.OP)]
    except (tokenize.TokenError, SyntaxError):  # the script cannot run
        return False
    return "NCNN" in words or any(words[i:i + 3] == ["core", ".", "ncnn"] for i in range(len(words)))


def card_full():
    """Whether over 85 % of the memory of the graphics card in use is taken."""
    if watched is None:
        return False
    used, total = (sysfs(path) for path in watched)
    return used * 100 > total * 85


def sysfs(path):
    """The number in one of the system's files."""
    with open(path) as f:
        return int(f.read(), 0)


def guard(alone=True):
    """Once per process and before a model is loaded: it ends before the memory does. On Linux also: the kernel is to
    take this process first, one process at a time has a model, and the graphics card shares that memory. `alone`
    False, for what only reads a script (source.py's `info`): no lock, and it leaves before the watchdog of the job
    that has it."""
    global guarded, refused, shared, NO_MEMORY
    if guarded is not None:
        return
    if refused:
        raise RuntimeError(refused)
    if LINUX:
        try:
            with open("/proc/self/oom_score_adj", "w") as f:
                f.write("1000")
        except OSError:
            pass
    else:
        shared, NO_MEMORY = True, "Not enough free memory for this model"
    held = locked() if alone and LINUX else True
    floor = FLOOR if alone else 2 * FLOOR
    try:
        available()
    except OSError as e:
        refused = "Cannot read the free memory (/proc/meminfo)" if LINUX else "Cannot read the free memory"
        raise RuntimeError(refused) from e

    def watch():
        try:
            while available() >= floor and not card_full():
                time.sleep(0.02)
            print(f"\n{prefix}: {step}: {NO_MEMORY}", file=ERR, flush=True)
        except (OSError, ValueError) as e:
            print(f"\n{prefix}: {step}: Cannot read the free memory: {e}", file=ERR, flush=True)
        finally:
            os._exit(4)

    threading.Thread(target=watch, daemon=True).start()
    guarded = held
