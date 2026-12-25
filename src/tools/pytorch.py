# PyTorch models in the filter engine's Python. "test": in an install's folder, saves a tiny Compact model, reads it
# back and converts it to ONNX. Ends with one result line.
import os
import struct
import sys
import warnings

sys.path.insert(0, os.getcwd())  # the install; the engine's ._pth leaves it off
for name in ("onnxscript", "onnx_ir", "setuptools"):
    sys.modules[name] = None  # not installed, and the engine's are not wanted
warnings.filterwarnings("ignore")

step = "start"


def legacy(path):
    """The format from before PyTorch 1.6, read with the weights-only unpickler: never torch.load nor pickle."""
    import pickle
    import torch
    import torch.serialization as S
    from torch import _weights_only_unpickler as W

    left = os.path.getsize(path)
    with open(path, "rb") as f:
        if W.load(f) != S.MAGIC_NUMBER or W.load(f) != S.PROTOCOL_VERSION:
            raise ValueError("not a PyTorch file")
        W.load(f)
        made = {}

        def storage(pid):
            nonlocal left
            if type(pid) is not tuple or len(pid) != 6 or pid[0] != "storage" or pid[5] is not None:
                raise pickle.UnpicklingError("unexpected storage")
            _, kind, key, _, n, _ = pid
            if type(key) is not str or type(n) is not int or n < 0:
                raise pickle.UnpicklingError("unexpected storage")
            if key not in made:
                size = n * torch._utils._element_size(kind.dtype)
                left -= size
                if left < 0:
                    raise pickle.UnpicklingError("storage larger than the file")
                made[key] = torch.storage.TypedStorage(wrap_storage=torch.UntypedStorage(size), dtype=kind.dtype, _internal=True), n
            return made[key][0]

        u = W.Unpickler(f, encoding="utf-8")
        u.persistent_load = storage
        result = u.load()
        keys = W.load(f)
        if sorted(keys) != sorted(made):
            raise pickle.UnpicklingError("storages missing")
        for key in keys:
            s, n = made[key]
            if struct.unpack("<q", f.read(8))[0] != n:
                raise pickle.UnpicklingError("storage size")
            raw = s._untyped_storage
            if raw.nbytes():
                view = memoryview(torch.empty(0, dtype=torch.uint8).set_(raw).numpy())
                if f.readinto(view) != raw.nbytes():
                    raise pickle.UnpicklingError("cut short")
        return result


def read(path):
    """The weights in a .pth, .pt or .safetensors file; the first bytes say which, not the name."""
    with open(path, "rb") as f:
        head = f.read(9)
    if head[8:9] == b"{":  # before the others: its header's length may look like their magic
        from safetensors.torch import load_file
        return load_file(path, device="cpu")
    if head.startswith(b"PK\x03\x04"):
        import torch
        return torch.load(path, map_location="cpu", weights_only=True)
    if head.startswith(b"\x80"):
        return legacy(path)
    raise ValueError("not a model file")


def convert(source, target):
    """The model in `source` as ONNX in `target`, for any batch and picture size."""
    import torch
    from spandrel import ImageModelDescriptor, ModelLoader

    model = ModelLoader(device="cpu").load_from_state_dict(read(source))
    if not isinstance(model, ImageModelDescriptor) or model.input_channels != 3 or model.output_channels != 3 or model.scale < 1:
        raise ValueError("not a picture model")

    class One(torch.nn.Module):  # one argument, whatever the model's forward takes
        def __init__(self, m):
            super().__init__()
            self.m = m

        def forward(self, x):
            return self.m(x)

    with torch.inference_mode(False), torch.no_grad():
        torch.onnx.export(One(model.model).eval(), (torch.rand(1, 3, 64, 128),), target, input_names=["input"],
                          output_names=["output"], opset_version=17, dynamo=False,
                          dynamic_axes={"input": {0: "b", 2: "h", 3: "w"}, "output": {0: "b", 2: "H", 3: "W"}})


def test():
    global step
    step = "libraries"
    import onnx
    import torch
    from safetensors.torch import save
    from spandrel.architectures.Compact import Compact

    step = "save"
    torch.manual_seed(1)
    weights = Compact(num_in_ch=3, num_out_ch=3, num_feat=8, num_conv=2, upscale=2).state_dict()
    files = [os.path.join("tmp", n) for n in ("selftest.pth", "selftest-old.pth", "selftest.safetensors")]
    torch.save(weights, files[0])
    torch.save(weights, files[1], _use_new_zipfile_serialization=False)
    for n in range(1, 257):  # a name long enough for the file to start like a pickle, with 0x80
        padded = dict(weights, **{"p" * n: torch.zeros(1)})
        data = save(padded)
        if data[0] == 0x80:
            break
    else:
        raise RuntimeError("no header of that length")
    with open(files[2], "wb") as f:
        f.write(data)
    step = "load"
    for file, want in zip(files, (weights, weights, padded)):
        got = read(file)
        if got.keys() != want.keys() or not all(torch.equal(got[k], want[k]) for k in want):
            raise RuntimeError(f"wrong weights from {os.path.basename(file)}")
    step = "convert"
    target = os.path.join("tmp", "selftest.onnx")
    convert(files[1], target)
    onnx.checker.check_model(target)


if __name__ == "__main__":
    try:
        if sys.argv[1] != "test":
            raise ValueError("unknown command")
        test()
        line = "ok"
    except Exception as e:
        line = f"fail {step}: {type(e).__name__}: {' '.join(str(e).split())}"
    print("\nSYNMUX-RESULT " + line, flush=True)
    os._exit(0)  # nothing is left to save
