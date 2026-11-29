#!/usr/bin/env python3
"""Build a minimal ServerAssets frame from the official capture.

This copies selected raw BlockType/ItemType/EntityType/TagRegistry entries
from the captured frame, preserving the game's exact wire encoding, and
writes a smaller complete ServerAssets frame. It is a development bridge for
the flat-world prototype, not the final JSON asset pipeline.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import zstandard

# The generated Python module is built locally, e.g. with:
#   protoc --proto_path=docs/protocol --python_out=/tmp/pyproto \
#     docs/protocol/vintage_story_1.22.7.proto
# and then PYTHONPATH=/tmp/pyproto.
try:
    import vs_1_22_7_pb2 as pb
except ImportError:
    print("error: build the Python protobuf module first", file=sys.stderr)
    raise


def read_varint(data: bytes, off: int) -> tuple[int, int]:
    value = 0
    shift = 0
    while True:
        b = data[off]
        off += 1
        value |= (b & 0x7F) << shift
        if not (b & 0x80):
            return value, off
        shift += 7


def write_varint(value: int) -> bytes:
    out = bytearray()
    while True:
        b = value & 0x7F
        value >>= 7
        if value:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def field(field_number: int, wire: int, payload: bytes | int) -> bytes:
    key = write_varint((field_number << 3) | wire)
    if wire == 0:
        return key + write_varint(int(payload))
    assert isinstance(payload, bytes)
    return key + write_varint(len(payload)) + payload


def split_fields(data: bytes) -> list[tuple[int, int, bytes | int]]:
    out = []
    off = 0
    while off < len(data):
        key, off = read_varint(data, off)
        number = key >> 3
        wire = key & 7
        if wire == 0:
            value, off = read_varint(data, off)
            out.append((number, wire, value))
        elif wire == 2:
            length, off = read_varint(data, off)
            value = data[off:off + length]
            off += length
            out.append((number, wire, value))
        else:
            raise ValueError(f"unsupported wire type {wire}")
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frame", default="data/serverassets.frame")
    parser.add_argument("--out", default="data/minimal-assets.frame")
    args = parser.parse_args()

    frame = Path(args.frame).read_bytes()
    signed = int.from_bytes(frame[:4], "big", signed=True)
    compressed = signed < 0
    length = signed & 0x7FFFFFFF
    body = frame[4:4 + length]
    raw = zstandard.ZstdDecompressor().decompress(body) if compressed else body

    server_fields = split_fields(raw)
    assets_raw = None
    for number, wire, value in server_fields:
        if number == 19 and wire == 2:
            assets_raw = value
            break
    if assets_raw is None:
        raise SystemExit("ServerAssets field not found")

    assets_fields = split_fields(assets_raw)
    blocks = [(n, w, v) for n, w, v in assets_fields if n == 1]
    items = [(n, w, v) for n, w, v in assets_fields if n == 2]
    entities = [(n, w, v) for n, w, v in assets_fields if n == 3]
    tags = [(n, w, v) for n, w, v in assets_fields if n == 5]

    def block_code(raw_block):
        b = pb.BlockType()
        b.ParseFromString(raw_block)
        return b.Code

    def item_code(raw_item):
        i = pb.ItemType()
        i.ParseFromString(raw_item)
        return i.Code

    def entity_code(raw_entity):
        e = pb.EntityType()
        e.ParseFromString(raw_entity)
        return e.Code

    selected_blocks = []
    wanted_blocks = {"air", "rock-granite", "soil-medium-normal"}
    for _, _, raw_block in blocks:
        code = block_code(raw_block)
        if code in wanted_blocks:
            selected_blocks.append(raw_block)

    selected_items = []
    wanted_items = {"air", "stone-granite"}
    for _, _, raw_item in items:
        code = item_code(raw_item)
        if code in wanted_items:
            selected_items.append(raw_item)

    selected_entities = []
    wanted_entities = {"player", "item"}
    for _, _, raw_entity in entities:
        code = entity_code(raw_entity)
        if code in wanted_entities:
            selected_entities.append(raw_entity)

    out = bytearray()
    for raw_block in selected_blocks:
        out += field(1, 2, raw_block)
    for raw_item in selected_items:
        out += field(2, 2, raw_item)
    for raw_entity in selected_entities:
        out += field(3, 2, raw_entity)
    for _, _, raw_tag in tags:
        out += field(5, 2, raw_tag)

    server = field(90, 0, 19) + field(19, 2, bytes(out))
    compressed_payload = zstandard.ZstdCompressor(level=-3).compress(server)
    wire = ((len(compressed_payload) | 0x80000000).to_bytes(4, "big")
            + compressed_payload)
    Path(args.out).write_bytes(wire)
    print(f"wrote {args.out}: {len(selected_blocks)} blocks, "
          f"{len(selected_items)} items, {len(selected_entities)} entities, "
          f"{len(tags)} tag registries, {len(wire)} bytes")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
