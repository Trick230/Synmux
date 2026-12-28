# TensorRT in the filter engine's Python. "card": the CUDA device that is filter.py's card. "test DEVICE": in an
# install's folder, compiles a tiny model and runs it with vstrt. Ends with one result line.
import ctypes
import os
import sys

step = "start"


def check(result):
    if result != 0:
        raise RuntimeError(f"CUDA error {result}")


def card():
    global step
    step = "graphics card"
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # the engine's ._pth leaves it off
    import filter as F

    class Desc(ctypes.Structure):  # DXGI_ADAPTER_DESC1
        _fields_ = [("name", ctypes.c_wchar * 128), ("ids", ctypes.c_uint * 4), ("video", ctypes.c_size_t),
                    ("system", ctypes.c_size_t), ("shared", ctypes.c_size_t), ("luid", ctypes.c_uint * 2), ("flags", ctypes.c_uint)]

    adapter, desc = ctypes.c_void_p(F.card(True)[2]), Desc()
    if F.method(adapter, 10, ctypes.POINTER(Desc))(ctypes.byref(desc)) < 0:
        raise RuntimeError("DirectX cannot describe it")
    if desc.ids[0] != 0x10DE:
        raise RuntimeError("not an NVIDIA card")
    step = "CUDA"
    cuda = ctypes.WinDLL("nvcuda")
    check(cuda.cuInit(0))
    version, count = ctypes.c_int(), ctypes.c_int()
    check(cuda.cuDriverGetVersion(ctypes.byref(version)))
    check(cuda.cuDeviceGetCount(ctypes.byref(count)))
    for n in range(count.value):
        device, mask, luid = ctypes.c_int(), ctypes.c_uint(), ctypes.create_string_buffer(8)
        check(cuda.cuDeviceGet(ctypes.byref(device), n))
        if cuda.cuDeviceGetLuid(luid, ctypes.byref(mask), device) != 0 or luid.raw != bytes(desc.luid):
            continue
        major, minor = ctypes.c_int(), ctypes.c_int()
        check(cuda.cuDeviceGetAttribute(ctypes.byref(major), 75, device))  # compute capability
        check(cuda.cuDeviceGetAttribute(ctypes.byref(minor), 76, device))
        return f"cc={major.value}.{minor.value} cuda={version.value} device={n} python=cp{sys.version_info[0]}{sys.version_info[1]}"
    raise RuntimeError("CUDA does not see it")


def num(v):
    out = bytearray()
    while v > 127:
        out.append(v & 127 | 128)
        v >>= 7
    out.append(v)
    return bytes(out)


def message(*fields):
    """A protobuf message of (field, value): a number, bytes or a text."""
    out = b""
    for field, v in fields:
        if isinstance(v, int):
            out += num(field << 3) + num(v)
        else:
            v = v.encode() if isinstance(v, str) else v
            out += num(field << 3 | 2) + num(len(v)) + v
    return out


def model():
    """ONNX: one 3x3 Conv on 1x3x64x64 that gives x / 2 + 1/4."""
    import struct

    def tensor(name, dims, values):
        return message(*[(1, d) for d in dims], (2, 1), (8, name), (9, struct.pack(f"<{len(values)}f", *values)))

    def picture(name):
        shape = message(*[(1, message((1, d))) for d in (1, 3, 64, 64)])
        return message((1, name), (2, message((1, message((1, 1), (2, shape))))))

    def ints(name, values):
        return message((1, name), *[(8, v) for v in values], (20, 7))

    weights = [0.5 if o == i and at == 4 else 0.0 for o in range(3) for i in range(3) for at in range(9)]
    node = message((1, "x"), (1, "w"), (1, "b"), (2, "y"), (4, "Conv"), (5, ints("kernel_shape", [3, 3])), (5, ints("pads", [1, 1, 1, 1])))
    graph = message((1, node), (2, "test"), (5, tensor("w", [3, 3, 3, 3], weights)), (5, tensor("b", [3], [0.25] * 3)),
                    (11, picture("x")), (12, picture("y")))
    return message((1, 8), (7, graph), (8, message((2, 17))))


def test(device):
    global step
    here = os.getcwd()
    step = "libraries"
    for name in ("nvinfer_11.dll", "nvinfer_plugin_11.dll", "nvonnxparser_11.dll"):
        ctypes.WinDLL(os.path.join(here, "tensorrt_libs", name))
    step = "CUDA"
    cuda = ctypes.WinDLL("nvcuda")
    handle, context = ctypes.c_int(), ctypes.c_void_p()
    check(cuda.cuInit(0))
    check(cuda.cuDeviceGet(ctypes.byref(handle), device))
    check(cuda.cuDevicePrimaryCtxRetain(ctypes.byref(context), handle))
    check(cuda.cuCtxSetCurrent(context))  # the builder compiles for the current device
    step = "compile"
    sys.path.insert(0, here)
    import tensorrt_bindings as trt
    log = trt.Logger(trt.Logger.ERROR)
    builder = trt.Builder(log)
    network = builder.create_network(0)
    parser = trt.OnnxParser(network, log)
    if not parser.parse(model()):
        raise RuntimeError(" | ".join(str(parser.get_error(i)) for i in range(parser.num_errors)))
    engine = builder.build_serialized_network(network, builder.create_builder_config())
    if engine is None:
        raise RuntimeError("the model did not compile")
    with open(os.path.join("tmp", "selftest.engine"), "wb") as f:
        f.write(engine)
    step = "run"
    import numpy as np
    import vapoursynth as vs
    from vapoursynth import core
    core.std.LoadPlugin(os.path.join(here, "vapoursynth", "plugins", "trt", "vstrt.dll"))
    blank = core.std.BlankClip(width=64, height=64, format=vs.RGBS, length=1)
    clip = blank.akarin.Expr(["X 64 /", "Y 64 /", "X Y + 128 /"])
    got = core.trt.Model([clip], "tmp/selftest.engine", device_id=device, num_streams=1).get_frame(0)
    want = clip.get_frame(0)
    for p in range(3):
        off = np.abs(np.asarray(got[p]) - (np.asarray(want[p]) / 2 + 0.25)).max()
        if not off < 0.002:
            raise RuntimeError(f"wrong pixels (off by {off:.4f})")
    return ""


try:
    line = "ok " + (card() if sys.argv[1] == "card" else test(int(sys.argv[2])))
except Exception as e:
    line = f"fail {step}: {type(e).__name__}: {' '.join(str(e).split())}"
print("\nSYNMUX-RESULT " + line, flush=True)
os._exit(0)  # nothing is left to save
