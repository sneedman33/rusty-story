#!/usr/bin/env python3
"""Extract `MapRegion.BlockPatchMaps` from an official `.vcdbs` save.

Vanilla serializes `BlockPatchMaps` as field 16 of the map region record.
They are seeded from `.NET` string hashes, which are randomized per process,
so maps saved by the generating process must be reused to reproduce an
existing world. The output format is the one consumed by
`crates/vs-worldgen/examples/generator_ref.rs` (`read_patch_maps`).

Usage:
  extract_patch_maps.py <save.vcdbs> <regionX> <regionZ> <out.bin>
"""

import sqlite3
import struct
import sys


def read_varint(data, offset):
    value = 0
    shift = 0
    while True:
        byte = data[offset]
        offset += 1
        value |= (byte & 0x7F) << shift
        if not byte & 0x80:
            return value, offset
        shift += 7


def iter_fields(data):
    offset = 0
    while offset < len(data):
        tag, offset = read_varint(data, offset)
        field = tag >> 3
        wire = tag & 7
        if wire == 0:
            value, offset = read_varint(data, offset)
            yield field, wire, value
        elif wire == 1:
            yield field, wire, data[offset : offset + 8]
            offset += 8
        elif wire == 2:
            length, offset = read_varint(data, offset)
            yield field, wire, data[offset : offset + length]
            offset += length
        elif wire == 5:
            yield field, wire, data[offset : offset + 4]
            offset += 4
        else:
            raise ValueError(f"unsupported wire type {wire}")


def parse_int_map(data):
    out = {"data": [], "size": 0, "top_left_padding": 0, "bottom_right_padding": 0}
    for field, wire, value in iter_fields(data):
        if field == 1:
            if wire == 2:
                # protobuf-net packs int[] as packed varints.
                packed = value
                offset = 0
                while offset < len(packed):
                    item, offset = read_varint(packed, offset)
                    if item >= 1 << 31:
                        item -= 1 << 32
                    out["data"].append(item)
            else:
                out["data"].append(value)
        elif field == 2:
            out["size"] = value
        elif field == 3:
            out["top_left_padding"] = value
        elif field == 4:
            out["bottom_right_padding"] = value
    return out


def parse_map_region_patch_maps(data):
    maps = {}
    for field, wire, value in iter_fields(data):
        if field != 16 or wire != 2:
            continue
        key = None
        map_data = None
        for sub_field, sub_wire, sub_value in iter_fields(value):
            if sub_field == 1 and sub_wire == 2:
                key = sub_value.decode("utf-8")
            elif sub_field == 2 and sub_wire == 2:
                map_data = parse_int_map(sub_value)
        if key is not None and map_data is not None:
            maps[key] = map_data
    return maps


def region_index(region_x, region_z):
    # Server map region index packs x and z into the low/high 27 bits.
    return (region_x & ((1 << 27) - 1)) | ((region_z & ((1 << 27) - 1)) << 27)


def main():
    if len(sys.argv) != 5:
        print(__doc__)
        return 2
    save, region_x, region_z, out_path = (
        sys.argv[1],
        int(sys.argv[2]),
        int(sys.argv[3]),
        sys.argv[4],
    )
    connection = sqlite3.connect(f"file:{save}?mode=ro", uri=True)
    row = connection.execute(
        "SELECT data FROM mapregion WHERE position = ?1",
        (region_index(region_x, region_z),),
    ).fetchone()
    connection.close()
    if row is None:
        print(f"region {region_x}/{region_z} not found", file=sys.stderr)
        return 1
    maps = parse_map_region_patch_maps(row[0])
    if not maps:
        print("no block patch maps in region", file=sys.stderr)
        return 1
    with open(out_path, "wb") as out:
        out.write(struct.pack("<I", len(maps)))
        for code, value in maps.items():
            encoded = code.encode("utf-8")
            out.write(struct.pack("<I", len(encoded)))
            out.write(encoded)
            out.write(
                struct.pack(
                    "<IIII",
                    value["size"],
                    value["top_left_padding"],
                    value["bottom_right_padding"],
                    len(value["data"]),
                )
            )
            out.write(struct.pack(f"<{len(value['data'])}i", *value["data"]))
    print(f"wrote {len(maps)} maps to {out_path}")
    for code, value in sorted(maps.items()):
        print(f"  {code}: size={value['size']} values={len(value['data'])}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
