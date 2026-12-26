"""Packs the RNNoise model and transform tables into the file the engine embeds.

    python rnnoise_model.py <rnnoise source folder> <output file>

The source folder is the unpacked rnnoise-0.2 release (it holds src/rnnoise_data.c and src/rnnoise_tables.c).

File layout, little endian: the magic "SXRN0002", then one record per array: name length (u8), name, element type (u8),
element count (u32), zero padding up to a multiple of 4 bytes from the start of the file, the elements. Types: 0 = f32,
1 = i8, 2 = u16.
"""

import re
import struct
import sys
from pathlib import Path

FLOAT, INT8, UINT16 = 0, 1, 2
GRU = ["gru1_input", "gru1_recurrent", "gru2_input", "gru2_recurrent", "gru3_input", "gru3_recurrent"]


def read_arrays(path):
    text = path.read_text("ascii")
    found = {}
    for match in re.finditer(r"const \w+ (\w+)\[(\d*)\] = \{(.*?)\};", text, re.S):
        name, count, body = match.groups()
        numbers = re.findall(r"[-+]?\d[\d.]*(?:e[-+]?\d+)?", body)
        if count and int(count) * (2 if "twiddles" in name else 1) != len(numbers):
            raise SystemExit(f"{name} holds {len(numbers)} values, expected {count}")
        found[name] = numbers
    return found


def check_pairs(name, weights):
    """The integer kernels add two u8*i8 products in 16 bits. Inputs reach 254, so a pair may weigh 129 at most."""
    worst = max(max(a, 0) + max(b, 0) for a, b in zip(weights[0::2], weights[1::2]))
    lowest = min(min(a, 0) + min(b, 0) for a, b in zip(weights[0::2], weights[1::2]))
    if 254 * worst > 32767 or 254 * lowest < -32768:
        raise SystemExit(f"{name}: a pair of weights ({lowest}..{worst}) would saturate")
    return max(worst, -lowest)


def main():
    source, output = Path(sys.argv[1]) / "src", Path(sys.argv[2])
    data = read_arrays(source / "rnnoise_data.c")
    data.update(read_arrays(source / "rnnoise_tables.c"))
    records, heaviest = [], 0

    def add(name, kind, count, stored=None):
        nonlocal heaviest
        values = data[name]
        if len(values) != count:
            raise SystemExit(f"{name} holds {len(values)} values, expected {count}")
        numbers = [float(v) for v in values] if kind == FLOAT else [int(v) for v in values]
        if kind == INT8:
            heaviest = max(heaviest, check_pairs(name, numbers))
        records.append((stored or name, kind, numbers))

    add("conv1_weights_float", FLOAT, 195 * 128)
    add("conv1_bias", FLOAT, 128)
    add("conv2_weights_int8", INT8, 384 * 384)
    add("conv2_subias", FLOAT, 384)
    add("conv2_scale", FLOAT, 384)
    for layer in GRU:
        add(f"{layer}_weights_int8", INT8, 147456)
        add(f"{layer}_weights_idx", UINT16, 4752)
        add(f"{layer}_subias", FLOAT, 1152)
        add(f"{layer}_scale", FLOAT, 1152)
        if layer.endswith("recurrent"):
            add(f"{layer}_weights_diag", FLOAT, 1152)
    add("dense_out_weights_float", FLOAT, 384 * 32)
    add("dense_out_bias", FLOAT, 32)
    add("vad_dense_weights_float", FLOAT, 384)
    add("vad_dense_bias", FLOAT, 1)
    add("fft_bitrev", UINT16, 960)
    add("fft_twiddles", FLOAT, 1920)
    add("rnn_half_window", FLOAT, 480, "half_window")
    add("rnn_dct_table", FLOAT, 1024, "dct_table")

    blob = bytearray(b"SXRN0002")
    for name, kind, numbers in records:
        encoded = name.encode("ascii")
        blob += struct.pack("<B", len(encoded)) + encoded + struct.pack("<BI", kind, len(numbers))
        blob += bytes(-len(blob) % 4)
        blob += struct.pack(f"<{len(numbers)}{'fbH'[kind]}", *numbers)
    output.write_bytes(blob)
    print(f"{output}: {len(records)} arrays, {len(blob)} bytes, heaviest weight pair {heaviest} (limit 129)")


if __name__ == "__main__":
    main()
