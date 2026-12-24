# An ONNX model in half precision, for TensorRT: 16 bits inside, 32 at both ends. Loaded by filter.py.
import numpy


def fields(b):
    """The (number, wire type, value) parts of a protobuf message."""
    i, n = 0, len(b)

    def num():
        nonlocal i
        v = s = 0
        while True:
            c = b[i]
            i += 1
            v |= (c & 127) << s
            s += 7
            if c < 128:
                return v

    while i < n:
        k = num()
        f, t = k >> 3, k & 7
        if t == 0:
            yield f, t, num()
        else:
            size = num() if t == 2 else {5: 4, 1: 8}[t]
            if size > n - i:
                raise ValueError("The model file cannot be read")
            yield f, t, b[i:i + size]
            i += size


def num(v):
    v &= (1 << 64) - 1
    out = bytearray()
    while v > 127:
        out.append(v & 127 | 128)
        v >>= 7
    out.append(v)
    return bytes(out)


def message(parts):
    out = []
    for f, t, v in parts:
        out.append(num(f << 3 | t))
        if t == 0:
            out.append(num(v))
        elif t == 2:
            out += [num(len(v)), bytes(v)]
        else:
            out.append(bytes(v))
    return b"".join(out)


def texts(parts, field):
    return [bytes(v).decode() for f, _, v in parts if f == field]


def cast(source, to, kind):
    attribute = message([(1, 2, b"to"), (3, 0, kind), (20, 0, 2)])
    return [(1, 2, source.encode()), (2, 2, to.encode()), (3, 2, f"{to}/Cast".encode()), (4, 2, b"Cast"), (5, 2, attribute)]


def tensor(data):
    """A tensor of 32-bit floats in 16 bits; any other as it is."""
    parts = list(fields(data))
    if any(f in (13, 14) and v != 0 for f, _, v in parts):
        raise RuntimeError("The model keeps data in other files, which is not allowed")
    if [v for f, _, v in parts if f == 2] != [1]:
        return data
    raw = [v for f, _, v in parts if f == 9] or [v for f, _, v in parts if f == 4]
    full = numpy.frombuffer(b"".join(raw), "<f4")
    with numpy.errstate(over="ignore"):
        short = full.astype("<f2")
    if (numpy.isinf(short) & numpy.isfinite(full)).any():
        raise RuntimeError("a weight does not fit in half precision")
    lost = (short == 0) & (full != 0)  # a normalisation's epsilon must not vanish
    short[lost] = numpy.copysign(1e-7, full[lost])
    return message([p for p in parts if p[0] not in (2, 4, 9)] + [(2, 0, 10), (9, 2, short.tobytes())])


def attribute(data, op):
    """A node's attribute, with the floats it makes in half precision."""
    parts = list(fields(data))
    name = texts(parts, 1)[0]
    if op in ("Constant", "ConstantOfShape") and name == "value":
        return message([(f, t, tensor(v) if f == 5 else v) for f, t, v in parts])
    if op == "Cast" and name == "to":
        return message([(f, t, 10 if f == 3 and v == 1 else v) for f, t, v in parts])
    return data


def convert(model):
    """The model's bytes in half precision."""
    model = list(fields(memoryview(model)))
    graph = list(fields([v for f, _, v in model if f == 7][0]))
    nodes = [list(fields(v)) for f, _, v in graph if f == 1]
    # the sizes and scales of a Resize are always 32-bit
    keep = {i for n in nodes if texts(n, 4) == ["Resize"] for i in texts(n, 1)[1:]}
    label = lambda data, field: texts(fields(data), field)[0]
    weights = {label(v, 8) for f, _, v in graph if f == 5}  # old models list them as inputs too
    inputs = [n for n in (label(v, 1) for f, _, v in graph if f == 11) if n not in weights]
    outputs = [label(v, 1) for f, _, v in graph if f == 12]
    inner = {n: n + "/half" for n in inputs + outputs}
    made = [cast(i, inner[i], 10) for i in inputs]
    for n in nodes:
        op = texts(n, 4)[0]
        if not set(texts(n, 2)) & keep:
            n = [(f, t, attribute(v, op) if f == 5 else v) for f, t, v in n]
        made.append([(f, t, inner.get(bytes(v).decode(), bytes(v).decode()).encode()) if f in (1, 2) else (f, t, v) for f, t, v in n])
    made += [cast(inner[o], o, 1) for o in outputs]
    # 13: the types of what is in between, no longer true
    rest = [(f, t, tensor(v) if f == 5 and label(v, 8) not in keep else v) for f, t, v in graph if f not in (1, 13)]
    graph = message([(1, 2, message(n)) for n in made] + rest)
    return message([(f, t, graph if f == 7 else v) for f, t, v in model])
