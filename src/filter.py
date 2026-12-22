# Runs in the filter engine's Python, between the decoder and the encoder: y4m on stdin, the filters asked for as
# key=value arguments, y4m on stdout, progress on stderr like ffmpeg's -progress. A failure ends with one line
# that says why. Exit code: 1 the encoder left, 2 a filter failed, 3 the input is bad.
import os
import sys
import threading
import time

KEEP = 64  # pictures behind the newest one that a filter may still ask for
LENGTH = 1 << 24  # the real length is only known when the input ends
step = "start"


class BadInput(Exception):
    pass


class EncoderLeft(Exception):
    pass


class Input:
    def __init__(self, f):
        import numpy
        import vapoursynth as vs
        self.np, self.f = numpy, f
        head = f.readline().decode("ascii", "replace").split()
        if not head or head[0] != "YUV4MPEG2":
            raise BadInput("no picture arrived")
        tag = {t[0]: t[1:] for t in head[1:] if t[0] != "X"}
        self.w, self.h = int(tag["W"]), int(tag["H"])
        self.num, self.den = map(int, tag["F"].split(":"))
        self.field = tag.get("I", "p")
        self.aspect = tag.get("A", "1:1")
        chroma = tag.get("C", "420")
        if not chroma.startswith("420") or (chroma[3:4] == "p" and chroma[3:6] not in ("p10", "pal")):
            raise RuntimeError(f"unexpected picture format {chroma}")
        ten = chroma.startswith("420p10")
        self.fmt = vs.YUV420P10 if ten else vs.YUV420P8
        self.dt = numpy.dtype("<u2" if ten else "u1")
        self.planes = [(self.h, self.w), (self.h // 2, self.w // 2), (self.h // 2, self.w // 2)]
        self.size = sum(a * b for a, b in self.planes) * self.dt.itemsize
        self.have, self.next, self.end, self.error = {}, 0, None, None
        self.lock = threading.Lock()

    def read(self):
        if not self.f.readline():
            self.end = self.next
            return
        buf = bytearray(self.size)
        if self.f.readinto(buf) != self.size:
            self.end = self.next
            self.error = "the last picture is cut short"
            return
        self.have[self.next] = buf
        self.have.pop(self.next - KEEP, None)
        self.next += 1

    def frame(self, n, f):
        with self.lock:
            while n >= self.next and self.end is None:
                self.read()
            if self.end is not None:
                n = min(n, self.end - 1)  # past the end: the last picture again
            buf = self.have.get(n)
        if buf is None:
            raise RuntimeError("no picture arrived" if self.end == 0 else f"picture {n} is gone")
        out, at = f.copy(), 0
        for p, (h, w) in enumerate(self.planes):
            a = self.np.frombuffer(buf, self.dt, h * w, at).reshape(h, w)
            self.np.asarray(out[p])[:] = a
            at += a.nbytes
        return out


def options(args):
    o = dict(a.split("=", 1) for a in args)
    return lambda key, default=None: o.get(key, default)


def graph(src, opt):
    """The filtered clip, in the format that came in."""
    global step
    step = "VapourSynth"
    import vapoursynth as vs
    from vapoursynth import core
    core.max_cache_size = 1024  # MB
    gpu = opt("gpu") == "1"
    blank = core.std.BlankClip(width=src.w, height=src.h, format=src.fmt, length=LENGTH, fpsnum=src.num, fpsden=src.den, keep=True)
    clip = blank.std.ModifyFrame(blank, src.frame)
    guess = 1 if src.h > 576 else 6
    color = {k: int(opt(k.lower(), guess)) for k in ("Matrix", "Transfer", "Primaries")}
    props = {"_" + k: v for k, v in color.items()} | {"_Range": 0, "_FieldBased": 0}
    clip = clip.std.SetFrameProps(**props)

    deint = opt("deint")
    if deint:
        step = "deinterlace"
        order = opt("field", "auto")
        top = src.field != "b" if order == "auto" else order == "tff"
        clip = clip.std.SetFrameProps(_FieldBased=2 if top else 1)
        if deint == "ivtc":
            from vsdeinterlace import vdecimate, vfm
            low = clip.resize.Point(format=vs.YUV420P8)  # vivtc only measures; the pictures keep their depth
            matched = vfm(low, tff=top, clip2=clip) if src.dt.itemsize == 2 else vfm(clip, tff=top)
            clip = vdecimate(matched.resize.Point(format=vs.YUV420P8), clip2=matched) if src.dt.itemsize == 2 else vdecimate(matched)
        else:
            from vsdeinterlace import QTempGaussMC
            rate = clip.fps
            clip = QTempGaussMC().deinterlace(clip.resize.Point(format=vs.YUV420P16), top)
            if clip.fps == rate * 2:
                clip = clip.std.SelectEvery(2, 0)
        clip = clip.std.SetFrameProps(_FieldBased=0)

    crop = opt("crop")
    if crop:
        step = "crop"
        left, top, right, bottom = map(int, crop.split(","))
        clip = clip.std.Crop(left, right, top, bottom)

    clip = clip.resize.Point(format=vs.YUV420P16)

    if opt("denoise"):
        step = "denoise"
        way, amount = opt("denoise"), int(opt("denoise_strength")) / 10
        if way == "dfttest":
            from vsdenoise import DFTTest
            clip = DFTTest(backend=DFTTest.Backend.cuFFT if gpu else DFTTest.Backend.CPU).denoise(clip, amount)
        else:
            clip = clip.resize.Point(format=vs.YUV420PS)
            if way == "nlmeans":
                from vsdenoise import nl_means
                clip = nl_means(clip, amount, tr=1, backend=nl_means.Backend.CUDA if gpu else nl_means.Backend.CPU)
            else:
                from vsdenoise import bm3d
                clip = bm3d(clip, amount, tr=1, backend=bm3d.Backend.CUDA if gpu else bm3d.Backend.CPU)
            clip = clip.resize.Point(format=vs.YUV420P16)

    if opt("dehalo"):
        step = "dehalo"
        from vsdehalo import fine_dehalo
        clip = fine_dehalo(clip, brightstr=int(opt("dehalo")) / 100)

    if opt("aa"):
        step = "anti-aliasing"
        from vsaa import EEDI3, NNEDI3
        from vsmasktools import Prewitt
        from vstools import get_y, join
        way = EEDI3(backend=EEDI3.Backend.VULKAN if gpu else EEDI3.Backend.CPU) if opt("aa") == "eedi3" else NNEDI3(gpu=gpu)
        luma = get_y(clip)
        # at the picture's own size: based_aa's supersampling leaves steps of one pixel as they are
        done = core.std.Merge(luma, way.antialias(luma), int(opt("aa_strength")) / 100)
        edges = Prewitt.edgemask(luma).std.Maximum().std.Maximum()
        clip = join(core.std.MaskedMerge(luma, done, edges.std.Binarize(60 << 8)), clip)

    if opt("size"):
        step = "resize"
        import vskernels
        w, h = map(int, opt("size").split("x"))
        kernel = {"soft": vskernels.Hermite, "sharp": vskernels.Lanczos}.get(opt("kernel"), vskernels.Spline36)
        clip = kernel().scale(clip, w, h)

    if opt("deband"):
        step = "deband"
        from vsdeband import f3k_deband, placebo_deband
        if opt("deband") == "placebo":
            clip = placebo_deband(clip, thr=int(opt("deband_strength")) / 10)
        else:
            clip = f3k_deband(clip, thr=int(opt("deband_strength")))

    if opt("grain"):
        step = "grain"
        from vsdeband import Grainer
        clip = Grainer.GAUSS(clip, int(opt("grain")) / 10)

    step = "output"
    return clip.resize.Point(format=src.fmt, dither_type="error_diffusion")


def report(n, clip, fps, end=False):
    us = n * clip.fps.denominator * 1000000 // clip.fps.numerator
    print(f"frame={n}\nfps={fps:.2f}\nout_time_us={us}\nprogress={'end' if end else 'continue'}", file=sys.stderr, flush=True)


def main():
    global step
    opt = options(sys.argv[1:])
    step = "input"
    src = Input(sys.stdin.buffer)
    planned = opt("source")  # WxH, what the sizes were worked out from
    if planned and planned != f"{src.w}x{src.h}":
        raise RuntimeError(f"the decoder gives {src.w}x{src.h} instead of {planned}")
    clip = graph(src, opt)
    want = opt("expect")  # WxH@num:den, what the encoder is told
    got = f"{clip.width}x{clip.height}@{clip.fps.numerator}:{clip.fps.denominator}"
    if want and want != got:
        raise RuntimeError(f"the filters give {got} instead of {want}")
    step = "filters"
    np, out = src.np, sys.stdout.buffer
    chroma = "420p10 XYSCSS=420P10" if src.dt.itemsize == 2 else "420mpeg2 XYSCSS=420MPEG2"
    aspect = "1:1" if opt("size") else src.aspect  # a resize squares the pixels

    def send(data):
        try:
            out.write(data)
        except OSError as e:  # Windows calls a closed pipe an invalid argument
            raise EncoderLeft from e

    send(f"YUV4MPEG2 W{clip.width} H{clip.height} F{clip.fps.numerator}:{clip.fps.denominator} Ip A{aspect} C{chroma}\n".encode())
    ratio = clip.fps / src.num * src.den
    n, start, last = 0, time.monotonic(), 0.0
    with src.lock:
        if src.end is None and src.next == 0:
            src.read()
    if src.end == 0:
        raise BadInput(src.error or "no picture arrived")
    for f in clip.frames(prefetch=int(opt("ahead", 16)), backlog=32, close=True):
        # picture n needs input at or past it, so the end is known by now
        if src.end is not None and n >= -(-src.end * ratio.numerator // ratio.denominator):
            break
        send(b"FRAME\n")
        for p in range(3):
            send(np.ascontiguousarray(np.asarray(f[p])).data)
        n += 1
        now = time.monotonic()
        if now - last > 0.5:
            last = now
            report(n, clip, n / max(now - start, 1e-6))
    try:
        out.flush()
    except OSError as e:
        raise EncoderLeft from e
    if src.error:
        raise BadInput(src.error)
    report(n, clip, n / max(time.monotonic() - start, 1e-6), True)


code = 0
try:
    main()
except EncoderLeft:
    code = 1  # the encoder is gone; it says why
except BaseException as e:
    code = 3 if isinstance(e, BadInput) else 2
    text = " ".join(str(e).split()) or type(e).__name__
    print(f"Filters: {step}: {text}", file=sys.stderr)
sys.stderr.flush()
os._exit(code)  # frames may still be on their way; nothing is left to save
