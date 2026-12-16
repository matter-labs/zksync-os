#!/usr/bin/env python3
"""Convert RV64 advice using the query boundaries from an unpacked replay."""

import argparse
import json
from pathlib import Path
import struct


BATCH_COUNT = 0xDEADBEEF
DISCONNECT = 0x40000000
U32_MAX = (1 << 32) - 1


def transcode(words, receipt, unpack=False):
    """Use the unpacked receipt's (read offset, request end) pairs and CSR writes."""
    writes = receipt["writes"]
    frames = receipt["frames"]
    reads = receipt["reads"]
    if not frames or frames[0][0] != 0:
        raise ValueError("the receipt must begin at advice word zero")

    out = []
    pos = 0
    write_start = 0
    for (start, write_end), (end, _) in zip(frames, [*frames[1:], (reads, 0)]):
        request = writes[write_start:write_end]
        if len(request) < 2 or request[1] != len(request) - 2 or write_end > len(writes):
            raise ValueError(f"invalid request before advice word {start}")
        query_id = request[0]
        write_start = write_end

        if not 0 <= start < end <= reads or pos >= len(words):
            raise ValueError(f"invalid response boundary at advice word {start}")
        length = words[pos]
        pos += 1
        if not 0 <= length <= U32_MAX:
            raise ValueError(f"response header exceeds u32 at advice word {start}")
        out.append(length)

        if query_id == BATCH_COUNT:
            if start != 0 or end != 1 or request[1] != 0:
                raise ValueError("invalid batch count frame")
            continue
        if length % 2:
            raise ValueError(f"odd response length at advice word {start}")
        if query_id == DISCONNECT:
            if end != start + 1 or request[1] != 0:
                raise ValueError("invalid disconnect frame")
            continue
        if end - start != length + 1:
            raise ValueError(f"response length does not match replay at advice word {start}")

        width = length // 2 if unpack else length
        payload = words[pos:pos + width]
        if len(payload) != width:
            raise ValueError(f"truncated response at advice word {start}")
        pos += width
        if unpack:
            for word in payload:
                out.extend((word & U32_MAX, word >> 32))
        else:
            if any(not 0 <= word <= U32_MAX for word in payload):
                raise ValueError(f"response payload exceeds u32 at advice word {start}")
            out.extend(lo | hi << 32 for lo, hi in zip(payload[::2], payload[1::2]))
    if pos != len(words) or write_start != len(writes):
        raise ValueError("unconsumed advice or query writes")
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--unpack", action="store_true")
    parser.add_argument("input", type=Path)
    parser.add_argument("receipt", type=Path, help="unpacked replay's reads, writes and frames")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    words = [word for word, in struct.iter_unpack("<Q", args.input.read_bytes())]
    receipt = json.loads(args.receipt.read_text())
    out = transcode(words, receipt, unpack=args.unpack)
    args.output.write_bytes(b"".join(struct.pack("<Q", word) for word in out))


if __name__ == "__main__":
    main()
