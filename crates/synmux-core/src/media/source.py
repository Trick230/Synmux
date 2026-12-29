# Runs in the filter engine's Python and reads a user's .vpy as a source: `info` prints what it is as JSON, `at=S`
# writes its pictures from S seconds on as y4m to stdout. A failure ends with one line that says why.
# Exit code: 1 the reader of the pictures left, 2 the script failed, 4 (Linux) its AI model has not the memory. The
# last line says so too: a plugin can end the process with any code. guard.py is joined in front.
import json
import math
import os
import re
import sys
import traceback


class ReaderLeft(Exception):
    pass


def described(e, path):
    """The error's own message, with the last place in a file that is not the engine's."""
    raw = str(e).strip()
    if "Traceback (most recent call last)" in raw:  # from a function called for each picture: VapourSynth gives only text
        places = re.findall(r'File "(.+?)", line (\d+)', raw)
        own = [p for p in places if os.path.dirname(p[0]) == os.path.dirname(path)]
        return raw.splitlines()[-1].strip() + (f" ({own[-1][0]}, line {own[-1][1]})" if own else "")
    text = " ".join(raw.split())
    at = ""
    if isinstance(e, SyntaxError) and e.filename:
        text, at = e.msg, f" ({e.filename}, line {e.lineno})"
    else:
        folder = os.path.dirname(path)
        for f in traceback.extract_tb(e.__traceback__):
            if f.filename == path or os.path.dirname(f.filename) == folder:
                at = f" ({f.filename}, line {f.lineno})"
    return f"{type(e).__name__}: {text}{at}"


def load(path, stamp, alone):
    """The script's clip, as y4m can hold it, and its first picture's properties."""
    with open(path, "rb") as f:
        code = f.read()
    s = os.stat(path)
    if stamp and stamp != f"{s.st_size}:{s.st_mtime_ns}":
        raise SystemExit("The script changed since it was added: add it again")
    folder = os.path.dirname(path)
    if LINUX and says_ncnn(code.decode("utf-8-sig", "replace")):
        raise SystemExit(NCNN_SCRIPT)
    ai = LINUX and re.search(AI.encode(), code)
    if ai:  # the script loads a model by itself
        try:
            guard(alone)
        except RuntimeError as e:
            raise SystemExit(str(e)) from e
        room(START)
    sys.path.insert(0, folder)
    os.chdir(folder)
    exec(compile(code, path, "exec"), {"__name__": "__vapoursynth__", "__file__": path})
    import vapoursynth as vs

    if LINUX and hasattr(vs.core, "ncnn"):  # the script loaded it: no picture is asked for
        raise SystemExit(NCNN_SCRIPT)
    if ai:
        vs.core.max_cache_size = 1024  # MB
    out = vs.get_outputs().get(0)
    clip = getattr(out, "clip", out)
    if not isinstance(clip, vs.VideoNode):
        raise SystemExit("The script sets no video output")
    if not clip.width or not clip.height or clip.format is None:
        raise SystemExit("The script's picture changes its size or format")
    if not clip.fps.numerator:
        raise SystemExit("The script has no constant frame rate")
    first = dict(clip.get_frame(0).props)
    props = {k: int(v) for k, v in first.items() if isinstance(v, int)}
    props["mastering"] = mastering(first)
    f = clip.format
    if f.color_family == vs.RGB:
        clip = clip.resize.Bicubic(format=vs.YUV444P16, matrix=1, range=0)
        props.update(_Matrix=1, _Range=0)
    elif f.color_family == vs.GRAY:
        # not as gray: ffmpeg takes that for full range. A plane of an RGB clip still says it is RGB.
        if props.get("_Matrix") == 0:
            del props["_Matrix"]
            clip = clip.std.RemoveFrameProps("_Matrix")
        eight = f.sample_type != vs.FLOAT and f.bits_per_sample == 8
        if clip.width % 2 or clip.height % 2:
            to = vs.YUV444P8 if eight else vs.YUV444P16
        else:
            to = vs.YUV420P8 if eight else vs.YUV420P16
        clip = clip.resize.Point(format=to, range=int(full_range(props)))
    elif f.sample_type == vs.FLOAT or (f.subsampling_w, f.subsampling_h) not in ((0, 0), (1, 0), (1, 1)) or f.bits_per_sample not in (8, 10, 12, 14, 16):
        sub = (f.subsampling_w, f.subsampling_h)
        clip = clip.resize.Bicubic(format={(1, 1): vs.YUV420P16, (1, 0): vs.YUV422P16}.get(sub, vs.YUV444P16))
    return clip, props


def full_range(props):
    return props.get("_Range", props.get("_ColorRange") == 0) == 1


def colorspace(f):
    sub = {(0, 0): "444", (1, 0): "422", (1, 1): "420"}[f.subsampling_w, f.subsampling_h]
    if f.bits_per_sample == 8:
        return "420mpeg2" if sub == "420" else sub
    return f"{sub}p{f.bits_per_sample} XYSCSS={sub}P{f.bits_per_sample}"


def mastering(props):
    """x and y of red, green, blue and white, then the luminances; None when the picture has none."""
    try:
        x, y = props["MasteringDisplayPrimariesX"], props["MasteringDisplayPrimariesY"]
        white = props["MasteringDisplayWhitePointX"], props["MasteringDisplayWhitePointY"]
        light = props["MasteringDisplayMinLuminance"], props["MasteringDisplayMaxLuminance"]
        return [float(v) for v in (x[0], y[0], x[1], y[1], x[2], y[2], *white, *light)]
    except (KeyError, IndexError, TypeError):
        return None


def pictures(clip, props, at, out):
    import numpy as np

    # the first picture at or after `at`, which is rounded to microseconds
    start = max(0, math.ceil(at * clip.fps.numerator / clip.fps.denominator - 0.001))

    def send(data):
        try:
            out.write(data)
        except OSError as e:  # Windows calls a closed pipe an invalid argument
            raise ReaderLeft from e

    field = {1: "b", 2: "t"}.get(props.get("_FieldBased"), "p")
    aspect = f"{props.get('_SARNum', 0) or 1}:{props.get('_SARDen', 0) or 1}"
    full = " XCOLORRANGE=FULL" if full_range(props) else ""
    send(f"YUV4MPEG2 W{clip.width} H{clip.height} F{clip.fps.numerator}:{clip.fps.denominator} I{field} A{aspect} C{colorspace(clip.format)}{full}\n".encode())
    if start < len(clip):
        few = {} if guarded is None else {"prefetch": 1, "backlog": 1}  # as filter.py asks a model for them
        for f in (clip[start:] if start else clip).frames(close=True, **few):
            send(b"FRAME\n")
            for p in range(clip.format.num_planes):
                send(np.ascontiguousarray(np.asarray(f[p])).data)
    try:
        out.flush()
    except OSError as e:
        raise ReaderLeft from e


# The script must not reach the pictures: they get a private handle, its fd 1 and sys.stdout are stderr.
if __name__ == "__main__":
    OUT = os.fdopen(os.dup(1), "wb")
    ERR = os.fdopen(os.dup(2), "w", encoding="utf-8", errors="replace")
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    path, stamp, what = sys.argv[1:4]
    sys.argv = [path]
    code, failure = 0, None
    prefix, step = "Script", "AI model"
    try:
        clip, props = load(path, stamp, what != "info")
        if what == "info":
            f = clip.format
            info = {"width": clip.width, "height": clip.height, "bits": f.bits_per_sample, "num": clip.fps.numerator, "den": clip.fps.denominator}
            OUT.write(json.dumps({**info, "frames": len(clip), "props": props}).encode())
            OUT.flush()
        else:
            pictures(clip, props, float(what.removeprefix("at=")), OUT)
    except ReaderLeft:
        code = 1
    except SystemExit as e:
        code, failure = 2, str(e.code) if isinstance(e.code, str) and e.code else "The script ended itself"
    except BaseException as e:
        if isinstance(e, NoFit) or guarded is not None and (isinstance(e, MemoryError) or any(s in str(e).lower() for s in ("bad_alloc", "failed to allocate"))):
            code, failure = 4, f"{step}: {NO_MEMORY}"
        else:
            code, failure = 2, described(e, path)
    for stream in (sys.__stderr__, sys.stdout, sys.stderr):
        try:
            stream.flush()  # what the script printed goes before the line that says why
        except Exception:
            pass
    print("\nScript: " + (failure[:400] if failure else ("sent", "left")[code]), file=ERR)
    ERR.flush()
    os._exit(code)  # pictures may still be on their way; nothing is left to save
