# Runs in the filter engine's Python, between the decoder and the encoder: y4m on stdin, the filters asked for as
# key=value arguments, y4m on stdout, progress on stderr like ffmpeg's -progress. A failure ends with one line
# that says why. Exit code: 1 the encoder left, 2 a filter failed, 3 the input is bad, 4 (only with fit=) the
# picture does not fit the graphics card's memory, 5 (only with tensorrt=prepare) TensorRT cannot use the model.
# With keep=1 it stays, for the preview: keep() says what then goes in and out.
import os
import sys
import threading
import time
from fractions import Fraction

KEEP = 64  # pictures behind the newest one that a filter may still ask for
LENGTH = 120120000  # the real length is only known when the input ends; 2^6*3*5^4*7*11*13 divides by the usual rate changes
NOT_IMAGE = "Not an image model (3 colour channels in and out, any picture size)"
NO_MEMORY = "Not enough graphics card memory for this model"
WRONG = "The graphics card draws this model wrong"
step = "start"
assumed = False  # a script changed the size without saying what shape its pixels are
modelled = False  # an AI model is in the graph: it takes few pictures at a time
enlarged = False  # an AI model made the picture bigger
trt = {}  # (ONNX path, row): the prepared model that TensorRT runs in its place, and the CUDA device
windows = False  # pictures come in windows (keep), whose numbers may come back with other pictures


class BadInput(Exception):
    pass


class EncoderLeft(Exception):
    pass


class NoFit(Exception):
    pass


class Refused(Exception):
    pass


class Input:
    def __init__(self, f, start=0, last=b""):
        import numpy
        import vapoursynth as vs
        self.np, self.f, self.last = numpy, f, last  # the line that ends the input
        self.line = f.readline()
        head = self.line.decode("ascii", "replace").split()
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
        # pictures are numbered as in the whole source: the first one here is number `start`
        self.begin(start)
        self.lock = threading.Lock()

    def begin(self, start):
        self.have, self.first, self.next, self.end, self.error = {}, start, start, None, None

    def read(self):
        line = self.f.readline()
        if line == self.last:
            self.end = self.next
            return
        if not line.startswith(b"FRAME"):
            self.end = self.next
            self.error = "what arrived is not a picture"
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
            n = max(n, self.first)
            while n >= self.next and self.end is None:
                self.read()
            if self.end is not None:
                n = min(n, self.end - 1)  # past the end: the last picture again
            buf = self.have.get(n)
        if buf is None:
            raise RuntimeError("no picture arrived" if self.end == self.first else f"picture {n} is gone")
        out, at = f.copy(), 0
        for p, (h, w) in enumerate(self.planes):
            a = self.np.frombuffer(buf, self.dt, h * w, at).reshape(h, w)
            self.np.asarray(out[p])[:] = a
            at += a.nbytes
        return out


def options(args):
    o = dict(a.split("=", 1) for a in args)
    return lambda key, default=None: o.get(key, default)


def fraction(text):
    n, d = map(int, text.split(":"))
    return Fraction(n, d) if n and d else Fraction(1)  # 0:0 is ffmpeg's "unknown"


class Shape(Input):
    """A probe's input: blank pictures of the given shape, nothing is read."""

    def __init__(self, text, aspect):
        import numpy
        import vapoursynth as vs
        size, rest = text.split("@")
        self.w, self.h = map(int, size.split("x"))
        self.num, self.den, depth = map(int, rest.split(":"))
        self.fmt = vs.YUV420P10 if depth == 10 else vs.YUV420P8
        self.dt = numpy.dtype("<u2" if depth == 10 else "u1")
        a = fraction(aspect)
        self.field, self.aspect = "p", f"{a.numerator}:{a.denominator}"

    def frame(self, n, f):
        return f


def method(this, index, *types):
    """The function at `index` of a COM object's table."""
    import ctypes
    table = ctypes.cast(this, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p)))[0]
    call = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, *types)(table[index])
    return lambda *args: call(this, *args)


def card(whole=False):
    """The number DirectML gives the graphics card with the most memory of its own; `whole`: that memory, the number
    and the adapter."""
    import ctypes

    class Desc(ctypes.Structure):  # DXGI_ADAPTER_DESC1
        _fields_ = [("name", ctypes.c_wchar * 128), ("ids", ctypes.c_uint * 4), ("video", ctypes.c_size_t),
                    ("system", ctypes.c_size_t), ("shared", ctypes.c_size_t), ("luid", ctypes.c_uint * 2), ("flags", ctypes.c_uint)]

    iid = bytes.fromhex("78ae0a776ff2ba4da829253c83d1b387")  # IDXGIFactory1
    factory = ctypes.c_void_p()
    best = None
    if ctypes.WinDLL("dxgi").CreateDXGIFactory1(iid, ctypes.byref(factory)) >= 0:
        enum = method(factory, 12, ctypes.c_uint, ctypes.POINTER(ctypes.c_void_p))  # EnumAdapters1
        n, adapter = 0, ctypes.c_void_p()
        while enum(n, ctypes.byref(adapter)) >= 0:
            desc = Desc()
            if method(adapter, 10, ctypes.POINTER(Desc))(ctypes.byref(desc)) >= 0 and not desc.flags & 2:  # 2: software
                if best is None or desc.video > best[0]:
                    best = desc.video, n, adapter.value
            n += 1
    if best is None:
        raise RuntimeError("No DirectX 12 graphics card")
    return best if whole else best[1]


def memory_full():
    """A function that says whether over 90 % of card()'s memory budget is used; None when DXGI cannot tell, and for a
    card with under 1 GB of its own."""
    import ctypes

    class Memory(ctypes.Structure):  # DXGI_QUERY_VIDEO_MEMORY_INFO
        _fields_ = [(n, ctypes.c_uint64) for n in ("budget", "used", "available", "reserved")]

    try:
        own, _, value = card(True)
        if own < 1 << 30:  # integrated graphics share the PC's memory: spilling costs little there
            return None
        adapter, three = ctypes.c_void_p(value), ctypes.c_void_p()
        iid = bytes.fromhex("a467596492131043a7988053ce3e93fd")  # IDXGIAdapter3
        if method(adapter, 0, ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p))(iid, ctypes.byref(three)) < 0:
            return None
        # QueryVideoMemoryInfo
        ask = method(three, 14, ctypes.c_uint, ctypes.c_uint, ctypes.POINTER(Memory))
    except Exception:
        return None

    def full():
        m = Memory()  # node 0, segment 0: the card's own memory
        return ask(0, 0, ctypes.byref(m)) >= 0 and m.budget > 0 and m.used * 10 > m.budget * 9

    return full


def piece(w, h, tile, overlap):
    """The size of the pieces, no side over `tile`, that cut a `w`x`h` picture with the least waste."""

    def side(n):
        if n <= tile:
            return n
        count = -(-(n - 2 * overlap) // (tile - 2 * overlap))
        return (-(-(n - 2 * overlap) // count) + 2 * overlap + 63) // 64 * 64

    return side(w), side(h)


def layout(path, w, h, tile):
    """For a `w`x`h` picture: the size it is padded to, its pieces' size (the whole when `tile` is 0) and their overlaps."""
    own = tile and input_side(path) == tile  # a model with a square of its own takes nothing else
    w, h = (max(n, tile) if own else (n + 63) // 64 * 64 for n in (w, h))
    overlap = 32 if tile >= 512 else 16
    sides = [tile, tile] if own else piece(w, h, tile, overlap) if tile else [w, h]
    # a side in one piece has no seam
    return w, h, list(sides), [overlap if own or s < n else 0 for s, n in zip(sides, (w, h))]


def enlarge(rgb, path, half, tile, row="model"):
    """The model's output for an RGBS clip, and the size the clip was padded to (mirrored) before it."""
    from vapoursynth import core
    global modelled
    modelled = True
    if not hasattr(core, "ort"):
        raise RuntimeError("Update the filter engine in Settings")
    if not os.path.isfile(path):
        raise RuntimeError("The model file is missing")
    w, h, sides, overlap = layout(path, rgb.width, rgb.height, tile)
    if (w, h) != (rgb.width, rgb.height):
        rgb = rgb.resize.Point(w, h, src_width=w, src_height=h)
    tiles = {"tilesize": sides, "overlap": overlap} if tile else {}
    if (path, row) in trt:
        engine, device = trt[path, row]
        libraries(engine)
        return core.trt.Model([rgb], engine, num_streams=1, device_id=device, **tiles), w, h
    return core.ort.Model([rgb], path, provider="DML", fp16=half, device_id=card(), **tiles), w, h


def libraries(engine):
    """Loads TensorRT and its plugin from the install whose models folder holds `engine`; the install's folder."""
    import ctypes
    from vapoursynth import core
    root = os.path.dirname(os.path.dirname(engine))
    for name in ("nvinfer_11.dll", "nvinfer_plugin_11.dll", "nvonnxparser_11.dll"):
        ctypes.WinDLL(os.path.join(root, "tensorrt_libs", name))
    if not hasattr(core, "trt"):
        core.std.LoadPlugin(os.path.join(root, "vapoursynth", "plugins", "trt", "vstrt.dll"))
    return root


def unrepeated(clip, out):
    """`out`, made from `clip` one picture at a time, where a picture of `clip` equal to the one before is given that one's."""
    before = clip.std.DuplicateFrames(0)[:-1]
    stats = [clip.std.PlaneStats(before, plane=p) for p in range(3)]
    lock, made = threading.Lock(), {}

    def pick(n, f):
        with lock:
            at = n
            if n and all(s.props["PlaneStatsDiff"] == 0 for s in f):
                at = made.get(n - 1, n - 1)
                if n - at > 8:  # not too far back: the input may be gone if it has to be made again
                    at = n
            made[n] = at
            made.pop(n - 64, None)
        return out if at == n else out[at]  # past its end a clip gives its last picture

    return out.std.FrameEval(pick, prop_src=stats, clip_src=[out])


def ai_model(clip, path, factor, half, tile, matrix, row="model"):
    """`clip` (YUV420P16) enlarged `factor` times by the ONNX model at `path`. `half`: in half precision; `tile`: the side
    of the squares the picture is cut into, or the most a piece's side may be, 0 for the whole picture; `matrix`: the clip's;
    `row`: "model2" for the second model."""
    global enlarged
    enlarged |= factor > 1
    import vapoursynth as vs
    if matrix == 14:
        raise RuntimeError("AI models cannot take ICtCp video")
    rgb = clip.resize.Bicubic(format=vs.RGBS, matrix_in=matrix).std.Expr("x 0 max 1 min")
    out, w, h = enlarge(rgb, path, half, tile, row)
    if (out.width, out.height) != (w * factor, h * factor):
        raise RuntimeError(f"The model does not enlarge {factor} times")
    out = out.std.Crop(right=out.width - clip.width * factor, bottom=out.height - clip.height * factor)
    # the plugin's frames say RGB
    out = out.resize.Bicubic(format=vs.YUV420P16, matrix=matrix)
    return (out if windows else unrepeated(clip, out)).std.CopyFrameProps(clip)


def fields(data, at, end):
    """The (number, value) pairs of a protobuf message; a value is a number or the (start, end) of its bytes."""

    def varint():
        nonlocal at
        n = 0
        for shift in range(0, 70, 7):
            if at >= end:
                break
            byte = data[at]
            at += 1
            n |= (byte & 127) << shift
            if byte < 128:
                return n
        raise ValueError

    while at < end:
        key = varint()
        wire = key & 7
        if wire == 0:
            yield key >> 3, varint()
        elif wire == 2:
            n = varint()
            if n > end - at:
                raise ValueError
            yield key >> 3, (at, at + n)
            at += n
        elif wire in (1, 5):
            at += 8 if wire == 1 else 4
        else:
            raise ValueError


def input_side(path):
    """The side of the square picture the model's input declares, 0 if it declares none of a usable size."""
    import mmap
    with open(path, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
        left = 1_000_000  # fields read in all: a file made of tiny ones must not use up the memory

        def read(span):
            nonlocal left
            for field in fields(data, *span):
                left -= 1
                if left < 0:
                    raise ValueError
                yield field

        def inner(span, number):
            return (v for k, v in read(span) if k == number and isinstance(v, tuple))

        try:
            for graph in inner((0, len(data)), 7):
                weights = {data[slice(*name)] for t in inner(graph, 5) for name in inner(t, 8)}
                for value in inner(graph, 11):  # old models list their weights as inputs too
                    if any(data[slice(*name)] in weights for name in inner(value, 1)):
                        continue
                    dims = [dict(read(d)).get(1) for t in inner(value, 2) for tensor in inner(t, 1)
                            for shape in inner(tensor, 2) for d in inner(shape, 1)]
                    if len(dims) == 4 and dims[2] == dims[3] and isinstance(dims[2], int) and 64 <= dims[2] <= 1024:
                        return dims[2]
                    return 0
        except ValueError:
            pass
    return 0


def texture(n, f):
    """A picture's colour planes filled with fine detail, for a model to work on."""
    import numpy
    out = f.copy()
    y, x = numpy.mgrid[0:f.height, 0:f.width]
    for p in range(3):
        numpy.asarray(out[p])[:] = ((x * (7 + p) + y * 13) % 32 / 31 * 0.6 + x / 960).astype(numpy.float32)
    return out


def compare(want, path, factor, tile):
    """Raises unless the card gives, within 0.02, PyTorch's answer for the picture in `want`: a 3x128x192 picture,
    then its 3x(128*factor)x(192*factor) answer, float32."""
    import numpy
    import vapoursynth as vs
    from vapoursynth import core
    data = numpy.fromfile(want, "<f4")
    size = 3 * 128 * 192
    if data.size != size * (1 + factor * factor):
        raise RuntimeError("The converted model is damaged. Delete the models folder beside the tools folder")

    def fill(n, f):
        out = f.copy()
        for p, plane in enumerate(data[:size].reshape(3, 128, 192)):
            numpy.asarray(out[p])[:] = plane
        return out

    blank = core.std.BlankClip(width=192, height=128, format=vs.RGBS, length=1)
    out = enlarge(blank.std.ModifyFrame(blank, fill), path, False, tile)[0]
    with out.get_frame(0) as f:
        got = numpy.stack([numpy.asarray(f[p]) for p in range(3)])
    # written so that NaN fails
    if got.shape != (3, 128 * factor, 192 * factor) or not numpy.abs(got.ravel() - data[size:]).max() <= 0.02:
        raise RuntimeError(WRONG)


def check_model(path, want=None):
    """Tries the model on one picture: how many times it enlarges, whether half precision will do, and its tile.
    `want`: the .check file of a converted model, see compare()."""
    global step
    step = "AI model"
    import numpy
    import vapoursynth as vs
    from vapoursynth import core
    if not os.path.isfile(path):
        raise RuntimeError("The model file is missing")
    if not os.path.getsize(path):  # nothing to map: input_side would say something else
        raise RuntimeError("The model file cannot be read")
    if os.path.getsize(path) > 1 << 30:
        raise RuntimeError("The model file is over 1 GB")

    blank = core.std.BlankClip(width=192, height=64, format=vs.RGBS, length=1)
    picture = blank.std.ModifyFrame(blank, texture)

    def run(half, tile):
        out, w, h = enlarge(picture, path, half, tile)
        factor = out.width // w
        if out.format.id != vs.RGBS or factor < 1 or (out.width, out.height) != (w * factor, h * factor):
            raise RuntimeError(NOT_IMAGE)
        with out.get_frame(0) as f:
            return factor, numpy.stack([numpy.asarray(f[p]) for p in range(3)])

    tile = 0
    try:
        factor, full = run(False, 0)
    except Exception:
        tile = input_side(path)
        if not tile:
            raise
        factor, full = run(False, tile)
    if want:
        compare(want, path, factor, tile)
    if not numpy.isfinite(full).all():
        raise RuntimeError(NOT_IMAGE)
    try:
        halved = run(True, tile)[1]
        half = bool(numpy.isfinite(halved).all() and numpy.abs(halved - full).mean() < 0.01)
    except Exception:
        half = False
    return factor, half, tile


def fit(path, size, run, held=None):
    """Renders one picture of `size`, or one piece of it, as `run` (factor:half:tile) says. Raises NoFit, or ends the process with 4 as soon
    as the card's memory is nearly full: a full card does not fail, it crawls. `held`: (path, size, run) of the model that runs
    before it, which gives its picture first and stays loaded."""
    global step
    step = "AI model"
    import vapoursynth as vs
    from vapoursynth import core

    def tried(path, size, run):
        w, h = map(int, size.split("x"))
        _, half, tile = map(int, run.split(":"))
        if tile:  # one piece takes as much memory as all of them in turn
            w, h = (tile, tile) if input_side(path) == tile else piece((w + 63) // 64 * 64, (h + 63) // 64 * 64, tile, 32 if tile >= 512 else 16)
        return path, w, h, half == 1

    models = [tried(*m) for m in (held, (path, size, run)) if m]
    full = memory_full()
    lock, done = threading.Lock(), threading.Event()

    def look():
        with lock:
            if full and not done.is_set() and full():
                print(f"\nFilters: {step}: {NO_MEMORY}", file=ERR, flush=True)
                os._exit(4)

    def watch():
        while not done.wait(0.02):
            look()

    if full:
        threading.Thread(target=watch, daemon=True).start()
    try:
        loaded = []  # alive until the last one gave its picture
        for path, w, h, half in models:
            loaded.append(enlarge(core.std.BlankClip(width=w, height=h, format=vs.RGBS, length=1), path, half, 0)[0])
            with loaded[-1].get_frame(0):
                look()
    except Exception as e:
        if model_error(str(e)) != NO_MEMORY:
            raise
        raise NoFit(NO_MEMORY)
    finally:
        with lock:
            done.set()


def model_key(path, w, h, half):
    """What a prepared model depends on, on one line; the model file's sha256 is its first word."""
    import ctypes
    import hashlib
    with open(path, "rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    adapter, desc, driver = ctypes.c_void_p(card(True)[2]), ctypes.create_string_buffer(512), ctypes.c_int64()
    iid = bytes.fromhex("fa77ec547713e6448c3288fd5f44c84c")  # IDXGIDevice
    if (method(adapter, 10, ctypes.c_void_p)(desc) < 0  # GetDesc1, which starts with the name
            or method(adapter, 9, ctypes.c_char_p, ctypes.POINTER(ctypes.c_int64))(iid, ctypes.byref(driver)) < 0):  # CheckInterfaceSupport
        raise RuntimeError("DirectX cannot describe the graphics card")
    return f"{digest} {w}x{h} half={half:d} driver={driver.value} card={ctypes.wstring_at(desc)}"


def prepare(path, w, h, half, digest):
    """Compiles the model whose sha256 is `digest` for the CUDA device and pieces of `w`x`h`, into the file of model_trt=."""
    import ctypes
    import hashlib
    engine, device = trt[path, "model"]
    with open(path, "rb") as f:
        data = f.read()
    if hashlib.sha256(data).hexdigest() != digest:
        raise RuntimeError("The model changed")
    if half:
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # the engine's ._pth leaves it off
        from half import convert
        data = convert(data)
    root = libraries(engine)
    cuda = ctypes.WinDLL("nvcuda")
    handle, context = ctypes.c_int(), ctypes.c_void_p()
    for result in (cuda.cuInit(0), cuda.cuDeviceGet(ctypes.byref(handle), device),
                   cuda.cuDevicePrimaryCtxRetain(ctypes.byref(context), handle), cuda.cuCtxSetCurrent(context)):
        if result != 0:
            raise RuntimeError(f"CUDA error {result}")
    sys.path.insert(0, root)
    import tensorrt_bindings as tensorrt
    log = tensorrt.Logger(tensorrt.Logger.ERROR)
    builder = tensorrt.Builder(log)
    network = builder.create_network(0)
    parser = tensorrt.OnnxParser(network, log)
    if not parser.parse(data):
        raise Refused("TensorRT cannot read it: " + " | ".join(str(parser.get_error(i)) for i in range(parser.num_errors)))
    del data
    given = network.get_input(0)
    if len(given.shape) != 4 or any(n not in (-1, want) for n, want in zip(given.shape, (1, 3, h, w))):
        raise RuntimeError(f"The model does not take {w}x{h} pictures")
    given.shape = (1, 3, h, w)
    config = builder.create_builder_config()
    config.builder_optimization_level = 5
    if not half:  # such a model is touchy: TF32, on by default, rounds its products to 10 bits
        config.clear_flag(tensorrt.BuilderFlag.TF32)
    made = builder.build_serialized_network(network, config)
    if made is None:
        raise RuntimeError("TensorRT cannot compile it")
    if memoryview(made).nbytes > 1 << 30:
        raise Refused("TensorRT makes more than 1 GB of it")
    with open(engine, "wb") as f:
        f.write(made)
        f.flush()
        os.fsync(f.fileno())


def trial(path, w, h, half, tile, picture, result):
    """Runs one piece of the y4m file `picture` again and again: pictures a second. Without TensorRT the enlarged piece is
    saved as `result`; with it, also the PSNR against that one."""
    import numpy
    import vapoursynth as vs
    from vapoursynth import core
    with open(picture, "rb") as f:
        src = Input(f)
        blank = core.std.BlankClip(width=src.w, height=src.h, format=src.fmt, length=1, keep=True)
        clip = blank.std.ModifyFrame(blank, src.frame)
        scale = max(w / src.w, h / src.h, 1)
        clip = clip.resize.Bicubic(-int(-src.w * scale // 1), -int(-src.h * scale // 1), format=vs.RGBS, matrix_in=1, range_in=0)
        left, top = (clip.width - w) // 2, (clip.height - h) // 2
        clip = clip.std.Crop(left, clip.width - w - left, top, clip.height - h - top)
        # a black or flat middle must not let a poor model pass: detail and black above the real picture
        quarter = core.std.BlankClip(width=w // 2, height=h // 2, format=vs.RGBS, length=1)
        black = core.std.BlankClip(width=w - w // 2, height=h // 2, format=vs.RGBS, length=1)
        above = core.std.StackHorizontal([quarter.std.ModifyFrame(quarter, texture), black])
        clip = core.std.StackVertical([above, clip.std.Crop(top=h // 2)]).std.Expr("x 0 max 1 min")
        clip.get_frame(0).close()
        out = enlarge(clip.std.Loop(1000000), path, half, tile)[0]
        n, begin, counted = 0, time.monotonic(), None
        for f in out.frames(prefetch=4, backlog=4, close=True):
            if n == 0:
                made = numpy.stack([numpy.asarray(f[p]) for p in range(3)])
            n += 1
            now = time.monotonic()
            if counted is None:  # the first pictures wait for the card to wake up
                if n >= 3 and now - begin > 1:
                    counted = n, now
            elif n - counted[0] >= 3 and now - counted[1] > 3:
                break
    rate = (n - counted[0]) / (now - counted[1])
    good = bool(numpy.isfinite(made).all())
    made = made.clip(0, 1)
    if not trt:
        if not good:
            raise RuntimeError(NOT_IMAGE)
        numpy.save(result, made)
        return f"{rate:.3f}"
    want = numpy.load(result)
    if want.shape != made.shape:
        raise RuntimeError("TensorRT gives another picture size")
    error = float(((made.astype("f8") - want) ** 2).mean()) if good else 1
    return f"{rate:.3f} {min(-10 * numpy.log10(max(error, 1e-12)), 120):.2f}"


def tensorrt(what, opt):
    """TensorRT's tasks, for the model on a picture of the size fit=, run as model_run= says."""
    global step
    step = "AI model"
    path = opt("model")
    _, half, tile = map(int, opt("model_run").split(":"))
    w, h = layout(path, *map(int, opt("fit").split("x")), tile)[2]
    if what == "key":
        return model_key(path, w, h, half == 1)
    if what == "prepare":
        prepare(path, w, h, half == 1, opt("sha256"))
        return ""
    return trial(path, w, h, half == 1, tile, opt("picture"), opt("result"))


def model_error(text):
    """The plugin's and ONNX Runtime's long errors, as one of a few plain texts."""
    low = text.lower()
    if "external data" in low:
        return "The model keeps data in other files, which is not allowed"
    if any(s in low for s in ("out of memory", "not enough memory", "8007000e", "887a0005", "887a0006")):
        return NO_MEMORY
    if "887a0004" in low:
        return "No DirectX 12 graphics card"
    if "parse" in low:
        return "The model file cannot be read"
    if any(s in low for s in ("input planes", "shape", "dimension", "80070057")):
        return NOT_IMAGE
    return "ONNX Runtime cannot run this model"


def graph(src, opt):
    """The filtered clip, in the format that came in; its pixel aspect; with a script, the colours it was given."""
    global step
    step = "VapourSynth"
    import vapoursynth as vs
    from vapoursynth import core
    seq = opt("order", "").split(",")
    # a temporal denoise after the model re-reads several enlarged pictures: at 1024 MB the model runs again for them
    late = opt("denoise") and "denoise" in seq and any(opt(m) and m in seq and seq.index("denoise") > seq.index(m) for m in ("model", "model2"))
    core.max_cache_size = 2048 if late else 1024  # MB
    gpu = opt("gpu") == "1"
    vulkan = set(filter(None, opt("vulkan", "").split(",")))
    cpu = set(filter(None, opt("cpu", "").split(",")))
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

    if opt("deblock"):  # before the crop and the turn: its 8x8 blocks are counted from the picture's corner
        step = "deblock"
        from vsdenoise import deblock_qed
        n = int(opt("deblock"))
        clip = deblock_qed(clip.resize.Point(format=vs.YUV420P16), quant=(n, n + 2))

    crop = opt("crop")
    if crop:
        step = "crop"
        left, top, right, bottom = map(int, crop.split(","))
        clip = clip.std.Crop(left, right, top, bottom)

    turn = opt("rotate")
    quarter = turn in ("right", "left")  # width and height change places
    if turn:
        step = "rotate"
        if turn == "right":
            clip = clip.std.Transpose().std.FlipHorizontal()
        elif turn == "left":
            clip = clip.std.Transpose().std.FlipVertical()
        elif turn == "180":
            clip = clip.std.Turn180()
        else:
            clip = clip.std.FlipHorizontal() if turn == "fliph" else clip.std.FlipVertical()

    clip = clip.resize.Point(format=vs.YUV420P16)

    shape = opt("par") or src.aspect
    if quarter:
        shape = ":".join(reversed(shape.split(":")))
    par = fraction(shape)
    space = {"vs": vs, "core": core, "clip": clip, "gpu": gpu, "vulkan": vulkan, "cpu": cpu,
             "full_height": src.w if quarter else src.h, "par": par, "ai_model": ai_model, "matrix": color["Matrix"]}
    if opt("script"):
        step = "script"
        clip, aspect = script(opt("script"), opt("script_name") or opt("script"), space)
    else:
        for row, name in (("model", "AI model"), ("model2", "AI model 2")):
            if opt(row + "_stamp"):
                step = name
                found = os.stat(opt(row)) if os.path.isfile(opt(row)) else None
                if found and f"{found.st_size}:{found.st_mtime_ns}" != opt(row + "_stamp"):
                    raise RuntimeError("The model changed")
        for step, text in chain(opt):
            exec(text, space)
        clip = space["clip"]
        aspect = "1:1" if opt("size") else shape  # a resize squares the pixels

    step = "output"
    way = clip.resize.Point if (clip.format.subsampling_w, clip.format.subsampling_h) == (1, 1) else clip.resize.Bicubic
    return way(format=src.fmt, dither_type="error_diffusion"), aspect, color | {"Range": 0} if opt("script") else None


def chain(opt):
    """The rows after the crop, as (step, Python text) pieces that change `clip`."""
    pieces = []
    if opt("denoise"):
        way, amount = opt("denoise"), int(opt("denoise_strength")) / 10
        if way == "dfttest":
            text = f"""from vsdenoise import DFTTest
clip = DFTTest(backend=DFTTest.Backend.cuFFT if gpu and "dfttest" not in cpu else DFTTest.Backend.CPU).denoise(clip, {amount})"""
        elif way == "nlmeans":
            text = f"""from vsdenoise import nl_means
clip = clip.resize.Point(format=vs.YUV420PS)
clip = nl_means(clip, {amount}, tr=1, backend=nl_means.Backend.CUDA if gpu else nl_means.Backend.CPU)
clip = clip.resize.Point(format=vs.YUV420P16)"""
        elif way == "degrain":
            text = f"""from vsdenoise import DFTTest, mc_degrain
prefilter = DFTTest(backend=DFTTest.Backend.cuFFT if gpu else DFTTest.Backend.CPU).denoise(clip, 40)
clip = mc_degrain(clip, prefilter=prefilter, tr=2, thsad={int(opt("denoise_strength"))}, thscd=(1200, 80))"""
        else:
            # Vulkan takes no subsampled YUV: plane by plane, and back from the card for what follows
            text = f"""from vsdenoise import bm3d
from vstools import join, split
clip = clip.resize.Point(format=vs.YUV420PS)
if "bm3d" in vulkan:
    planes = [core.std.GPUDownload(bm3d(p, {amount}, tr=1, backend=bm3d.Backend.VULKAN)) for p in split(clip)]
    clip = join(planes).std.CopyFrameProps(clip)
else:
    clip = bm3d(clip, {amount}, tr=1, backend=bm3d.Backend.CUDA if gpu else bm3d.Backend.CPU)
clip = clip.resize.Point(format=vs.YUV420P16)"""
        pieces.append(("denoise", text))

    if opt("dehalo"):
        pieces.append(("dehalo", f"""from vsdehalo import fine_dehalo
clip = fine_dehalo(clip, brightstr={int(opt("dehalo")) / 100})"""))

    if opt("aa"):
        way = "EEDI3(backend=EEDI3.Backend.VULKAN if gpu else EEDI3.Backend.CPU)" if opt("aa") == "eedi3" else 'NNEDI3(gpu=gpu or "nnedi3" in vulkan)'
        pieces.append(("anti-aliasing", f"""from vsaa import EEDI3, NNEDI3
from vsmasktools import Prewitt
from vstools import get_y, join
way = {way}
luma = get_y(clip)
# at the picture's own size: based_aa's supersampling leaves steps of one pixel as they are
done = core.std.Merge(luma, way.antialias(luma), {int(opt("aa_strength")) / 100})
edges = Prewitt.edgemask(luma).std.Maximum().std.Maximum()
clip = join(core.std.MaskedMerge(luma, done, edges.std.Binarize(60 << 8)), clip)"""))

    for row, name in (("model", "AI model"), ("model2", "AI model 2")):
        if opt(row):  # par * 1: a written script says the pixel aspect, which a change of size would lose
            factor, half, tile = map(int, opt(row + "_run").split(":"))
            which = "" if row == "model" else f", {row!r}"
            pieces.append((name, f"""clip = ai_model(clip, {opt(row)!r}, {factor}, {bool(half)}, {tile}, matrix{which})
par = par * 1
full_height *= {factor}"""))

    kernel = {"soft": "Hermite", "sharp": "Lanczos"}.get(opt("kernel"), "Spline36")
    if opt("size"):
        w, h = map(int, opt("size").split("x"))
        pieces.append(("resize", f"""import vskernels
clip = vskernels.{kernel}().scale(clip, {w}, {h})"""))
    elif opt("height"):  # a written script: the size follows from the video it is used on
        height = int(opt("height"))
        order = (opt("order") or "model,model2,resize").split(",")
        exact = any(opt(m) and int(opt(m + "_run").split(":")[0]) > 1 and order.index(m) < order.index("resize") for m in ("model", "model2"))
        pieces.append(("resize", f"""import math
import vskernels
if full_height {"!=" if exact else ">"} {height}:
    s = {height} / full_height
    w, h = (math.floor(x / 2 + 0.5) * 2 for x in (clip.width * float(par) * s, clip.height * s))
    clip = vskernels.{kernel}().scale(clip, w, h)
    par = 1"""))

    if opt("sharpen"):
        pieces.append(("sharpen", f"""from vsrgtools import fine_sharp
clip = fine_sharp(clip, sstr={int(opt("sharpen")) / 10})"""))

    if opt("order"):  # the pieces so far are the ones that can change places
        order = opt("order").split(",")
        pieces.sort(key=lambda p: order.index({"anti-aliasing": "aa", "AI model": "model", "AI model 2": "model2"}.get(p[0], p[0])))

    if opt("deband"):
        pieces.append(("deband", f"""from vsdeband import f3k_deband
clip = f3k_deband(clip, thr={int(opt("deband_strength"))})"""))

    if opt("grain"):
        pieces.append(("grain", f"""from vsdeband import Grainer
clip = Grainer.GAUSS(clip, {int(opt("grain")) / 10})"""))
    return pieces


def write(path, opt):
    """The rows as a script of the user's own."""
    text = """# Synmux sets: vs, core, clip (YUV420P16, after deinterlace, deblock, crop and rotate), gpu (True with a usable NVIDIA GPU),
# vulkan (the filters that are faster with Vulkan than with CUDA, or than on the processor without an NVIDIA GPU: "bm3d", "nnedi3"),
# cpu (the filters that are faster on the processor than with CUDA: "dfttest"),
# full_height (the height before the crop, once rotated), par (pixel aspect, a Fraction), __file__ (this script),
# ai_model(clip, path, factor, half, tile, matrix) (runs an ONNX model), matrix (the video's).
# The result is output 0.
"""
    for name, piece in chain(opt):
        text += f"\n# {name}\n{piece}\n"
    with open(path, "w", encoding="utf-8") as f:
        f.write(text + "\nclip.set_output()\n")


def script(path, name, space):
    """Runs the user's script, compiled under `name`; its video and pixel aspect."""
    global assumed
    import vapoursynth as vs
    clip, par = space["clip"], space["par"]
    folder = os.path.dirname(os.path.abspath(name))
    space |= {"__name__": "__vapoursynth__", "__file__": name}
    with open(path, encoding="utf-8-sig") as f:
        text = f.read()
    os.chdir(folder)
    sys.path.insert(0, folder)
    try:
        exec(compile(text, name, "exec"), space)
    except BaseException as e:  # leaving or interrupting is a failure too
        line, said = None, str(e) or type(e).__name__
        if isinstance(e, SyntaxError) and e.filename == name:
            line, said = e.lineno, e.msg
        else:
            at = e.__traceback__
            while at:  # the deepest place inside the script
                if at.tb_frame.f_code.co_filename == name:
                    line = at.tb_lineno
                at = at.tb_next
        if not isinstance(e, Exception):
            said = f"{type(e).__name__} {e}"
        raise RuntimeError(f"line {line}: {said}" if line else said) from e

    out = vs.get_outputs().get(0)
    if out is None:
        done = space.get("clip")
        if done is clip:
            raise RuntimeError("The script sets no output")
    elif isinstance(out, vs.VideoOutputTuple):
        if out.alpha is not None:
            raise RuntimeError("The script's video has alpha")
        done = out.clip
    else:
        done = out
    if not isinstance(done, vs.VideoNode):
        raise RuntimeError("The script gives no video")
    if done.format is None or not done.width or not done.height or not done.fps.numerator:
        raise RuntimeError("The script's video has a variable format, size or rate")
    if done.format.color_family != vs.YUV:
        raise RuntimeError("The script's video is not YUV")
    size = f"{done.width}x{done.height}"
    if done.width % 2 or done.height % 2:
        raise RuntimeError(f"The script's video has an odd size ({size})")
    if done.width < 64 or done.height < 64:
        raise RuntimeError(f"The script's video is under 64x64 ({size})")
    if done.num_frames / done.fps != clip.num_frames / clip.fps:
        raise RuntimeError("The script changes the duration")
    if space.get("par") is par:  # not assigned
        if (done.width, done.height) != (clip.width, clip.height):
            par, assumed = Fraction(1), True
    else:
        par = Fraction(space["par"]).limit_denominator(1000000)
        if par <= 0:
            raise RuntimeError("The script's par is not a pixel aspect")
    return done, f"{par.numerator}:{par.denominator}"


def report(n, clip, fps, keyed, end=False):
    us = n * clip.fps.denominator * 1000000 // clip.fps.numerator
    own = f"synmux_frame={n}\n" if keyed else ""  # a script may print a frame= of its own
    # the newline first: text printed without one must not swallow the report
    print(f"\n{own}frame={n}\nfps={fps:.2f}\nout_time_us={us}\nprogress={'end' if end else 'continue'}", file=ERR, flush=True)


def send(data):
    try:
        OUT.write(data)
    except OSError as e:  # Windows calls a closed pipe an invalid argument
        raise EncoderLeft from e


def flush():
    try:
        OUT.flush()
    except OSError as e:
        raise EncoderLeft from e


def send_header(src, clip, aspect):
    chroma = "420p10 XYSCSS=420P10" if src.dt.itemsize == 2 else "420mpeg2 XYSCSS=420MPEG2"
    send(f"YUV4MPEG2 W{clip.width} H{clip.height} F{clip.fps.numerator}:{clip.fps.denominator} Ip A{aspect} C{chroma}\n".encode())


def send_picture(np, f):
    send(b"FRAME\n")
    for p in range(3):
        send(np.ascontiguousarray(np.asarray(f[p])).data)


def checked(src, opt, offset=0):
    """What graph() gives for this input, once the first picture was read and the sizes are the planned ones."""
    planned = opt("source")  # WxH, what the sizes were worked out from
    if planned and planned != f"{src.w}x{src.h}":
        raise RuntimeError(f"the decoder gives {src.w}x{src.h} instead of {planned}")
    clip = None
    # the rows with Vulkan: a card that fails at the first picture gives way to CUDA or the processor
    vulkan = opt("vulkan", "").split(",")
    used = any(opt(row) == name and name in vulkan for row, name in (("denoise", "bm3d"), ("aa", "nnedi3")))
    if used and not opt("script") and src.end != src.first:
        try:
            clip, aspect, colors = graph(src, opt)
            ratio = clip.fps / src.num * src.den
            clip.get_frame(-(-src.first * ratio.numerator // ratio.denominator) + offset)
        except Exception as e:
            if step.startswith("AI model") or "ortapi->" in str(e):
                raise  # the model's own failure
            way = "CUDA" if opt("gpu") == "1" else "the processor"
            print(f"Filters: Vulkan failed, using {way}: {' '.join(str(e).split())}", file=ERR, flush=True)
            clip, opt = None, lambda key, default=None, o=opt: default if key == "vulkan" else o(key, default)
    if clip is None:
        clip, aspect, colors = graph(src, opt)
    want = opt("expect")  # WxH@num:den, what the encoder is told; with a script, par=n:d too
    got = f"{clip.width}x{clip.height}@{clip.fps.numerator}:{clip.fps.denominator}"
    if opt("script"):
        got += f" par={aspect}"
    if want and want != got and src.end != src.first:  # a header with no picture after it may lie
        raise RuntimeError(f"the filters give {got} instead of {want}")
    return clip, aspect, colors


def past_end(src, at, ratio):
    """Whether output picture `at` lies past the input's end; reads on until that is known."""
    with src.lock:
        while src.end is None and src.next * ratio.numerator <= at * ratio.denominator:
            src.read()
    return src.end is not None and at >= -(-src.end * ratio.numerator // ratio.denominator)


def keep(opt):
    """One output picture per window of source pictures, until stdin ends. A window is `WINDOW base offset`, a y4m
    stream and `END`; its pictures are numbered from `base` on, and output picture `offset` of it is wanted. The
    answer is a y4m stream of one picture, or `NONE` past the end. Some filters keep results by picture number:
    `base` must grow, and be a multiple of 5 for the inverse telecine."""
    from vapoursynth import core
    global windows
    windows = True
    src = None
    while True:
        line = IN.readline()
        if not line:
            return
        word, base, offset = line.split()
        if word != b"WINDOW":
            raise BadInput("what arrived is not a window")
        base, offset = int(base), int(offset)
        if src is None:
            src = Input(IN, base, b"END\n")
            src.read()
            clip, aspect, _ = checked(src, opt, offset)
            ratio = clip.fps / src.num * src.den
        else:
            if IN.readline() != src.line:
                raise BadInput("the pictures changed their format")
            core.clear_cache()
            with src.lock:
                src.begin(base)
        at = -(-base * ratio.numerator // ratio.denominator) + offset
        if past_end(src, at, ratio):
            send(b"NONE\n")
        else:
            with clip.get_frame(at) as f:
                send_header(src, clip, aspect)
                send_picture(src.np, f)
        flush()
        with src.lock:
            while src.end is None:
                src.read()
        if src.error:
            raise BadInput(src.error)
        core.clear_cache()


def main():
    global step
    opt = options(sys.argv[1:])
    if opt("write"):
        step = "write"
        write(opt("write"), opt)
        return
    if opt("probe"):
        step = "input"
        clip, aspect, _ = graph(Shape(opt("probe"), opt("par", "1:1")), opt)
        OUT.write(f"{clip.width}x{clip.height}@{clip.fps.numerator}:{clip.fps.denominator} par={aspect}{' assumed' if assumed else ''}{' enlarged' if enlarged else ''}\n".encode())
        OUT.flush()
        return
    if opt("check"):
        if opt("fit"):
            fit(opt("check"), opt("fit"), opt("model_run"), opt("held") and (opt("held"), opt("held_fit"), opt("held_run")))
            return
        factor, half, tile = check_model(opt("check"), opt("want"))
        OUT.write(f"{factor} {half:d} {tile}\n".encode())
        OUT.flush()
        return
    if opt("keep"):
        keep(opt)
        return
    for row in ("model", "model2"):
        if opt(row + "_trt"):
            engine, device = opt(row + "_trt").rsplit(":", 1)
            trt[opt(row), row] = engine, int(device)
    if opt("tensorrt"):
        OUT.write(f"{tensorrt(opt('tensorrt'), opt)}\n".encode())
        OUT.flush()
        return
    step = "input"
    src = Input(IN, int(opt("start", 0)))
    src.read()
    clip, aspect, colors = checked(src, opt)
    step = "filters"
    np = src.np
    send_header(src, clip, aspect)
    ratio = clip.fps / src.num * src.den
    n, start, last = 0, time.monotonic(), 0.0
    if src.end == src.first:
        raise BadInput(src.error or "no picture arrived")
    first = -(-src.first * ratio.numerator // ratio.denominator)  # the output picture at the input's first one
    keyed = bool(opt("script"))
    rest = clip[first:] if first else clip
    prefetch, backlog = (4, 4) if modelled else (int(opt("ahead", 16)), 32)
    for f in rest.frames(prefetch=prefetch, backlog=backlog, close=True):
        at = first + n
        # a script may not have asked for the input this far
        if past_end(src, at, ratio):
            break
        if n == 0 and colors:
            for key, value in colors.items():
                got = f.props.get("_" + key)
                # 2 is "unspecified", which the output conversion writes where there was nothing
                if got is not None and got != value and (key == "Range" or got != 2):
                    step = "script"
                    raise RuntimeError(f"The script changes the colours ({key.lower()} {value} to {int(got)}); Synmux would label the video wrong")
        send_picture(np, f)
        n += 1
        now = time.monotonic()
        if now - last > 0.5:
            last = now
            report(n, clip, n / max(now - start, 1e-6), keyed)
    flush()
    if src.error:
        raise BadInput(src.error)
    report(n, clip, n / max(time.monotonic() - start, 1e-6), keyed, True)


# A script must not reach the pictures: they get private handles, its fd 0 is NUL, its fd 1 and sys.stdout are stderr.
if __name__ == "__main__":  # multiprocessing in a script imports this file again
    IN, OUT = os.fdopen(os.dup(0), "rb"), os.fdopen(os.dup(1), "wb")
    ERR = os.fdopen(os.dup(2), "w", encoding=sys.stderr.encoding, errors=sys.stderr.errors)
    nul = os.open(os.devnull, os.O_RDONLY)
    os.dup2(nul, 0)
    os.close(nul)
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    code, failure = 0, None
    try:
        main()
    except EncoderLeft:
        code = 1  # the encoder is gone; it says why
    except BaseException as e:
        code = 3 if isinstance(e, BadInput) else 4 if isinstance(e, NoFit) else 5 if isinstance(e, Refused) else 2
        text = str(e).strip()  # VapourSynth puts a newline before a traceback
        if step == "filters" and text.startswith("Traceback"):  # a script's own function, run for a picture
            text = text.splitlines()[-1]
        text = " ".join(text.split()) or type(e).__name__
        if modelled and ("ortapi->" in text or not trt and "operator ()" in text):
            step, text = "AI model", model_error(text)
            # a converted model that PyTorch ran: the card is what cannot
            if any(a.startswith("want=") for a in sys.argv) and text not in (NO_MEMORY, "No DirectX 12 graphics card", "The model file cannot be read"):
                text = "The graphics card cannot run this model"
        failure = f"\nFilters: {step}: {text}"
    for stream in (sys.__stdout__, sys.__stderr__, sys.stdout, sys.stderr):
        try:
            stream.flush()  # what a script printed goes before the line that says why
        except Exception:
            pass
    if failure:
        print(failure, file=ERR)
    ERR.flush()
    os._exit(code)  # frames may still be on their way; nothing is left to save
