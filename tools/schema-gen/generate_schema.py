#!/usr/bin/env python3
"""Generate the Vintage Story 1.22.7 network schema from VintagestoryLib.dll.

The Vintage Story packet classes are not annotated with protobuf-net attributes.
Instead each packet class has a static `<FieldName>FieldID` constant that holds
the protobuf field number used by the hand-written `Packet_*Serializer`
classes.  This tool reads those constants, the CLR field signatures and the
packet id enums directly from ECMA-335 metadata.

Requires: dnfile (pip install dnfile)

Usage:
    python3 generate_schema.py --dll extracted/VintagestoryLib.dll \
        --proto docs/protocol/vintage_story_1.22.7.proto \
        --ids docs/protocol/packet-ids.md \
        --json docs/protocol/schema-1.22.7.json

    python3 generate_schema.py ... --check
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import struct
import sys
from dataclasses import dataclass, field

import dnfile


# ---------------------------------------------------------------------------
# ECMA-335 metadata helpers
# ---------------------------------------------------------------------------

PRIMITIVES = {
    0x02: "bool",
    0x03: "string",   # char; never used on the wire in these packets
    0x04: "i8",
    0x05: "u8",
    0x06: "int32",
    0x07: "uint32",
    0x08: "int32",
    0x09: "uint32",
    0x0A: "int64",
    0x0B: "uint64",
    0x0C: "float",
    0x0D: "double",
    0x0E: "string",
    0x18: "int32",    # native int
    0x19: "uint32",   # native uint
    0x1C: "bytes",
}

# Field attributes
FIELD_STATIC = 0x0010
FIELD_LITERAL = 0x0040


def read_compressed_uint(data: bytes, off: int) -> tuple[int, int]:
    """Read an ECMA-335 compressed unsigned integer.

    The format is big-endian groups with continuation bits in the first byte:
      0xxxxxxx                              -> 7 bits
      10xxxxxx yyyyyyyy                     -> 14 bits
      110xxxxx yyyyyyyy zzzzzzzz wwwwwwww  -> 29 bits
      1110xxxx ...                          -> 32 bits
    """
    b0 = data[off]
    if b0 & 0x80 == 0:
        return b0, off + 1
    if b0 & 0xC0 == 0x80:
        return ((b0 & 0x3F) << 8) | data[off + 1], off + 2
    if b0 & 0xE0 == 0xC0:
        return (
            ((b0 & 0x1F) << 24)
            | (data[off + 1] << 16)
            | (data[off + 2] << 8)
            | data[off + 3]
        ), off + 4
    return (
        ((b0 & 0x0F) << 28)
        | (data[off + 1] << 20)
        | (data[off + 2] << 12)
        | (data[off + 3] << 4)
        | (data[off + 4] >> 4)
    ), off + 5


def sanitize_identifier(name: str) -> str:
    name = name.replace("+", "_").replace("/", "_").replace(".", "_")
    if not re.match(r"^[A-Za-z_]", name):
        name = "_" + name
    return name


def proto_type_name(clr_name: str) -> str:
    """Map a CLR type name to the proto message/enum name.

    Packet_Foo -> Foo, Packet_ClientIdEnum -> ClientId.
    Names that are not packet types are left alone.
    """
    short = clr_name.split(".")[-1]
    if short.startswith("Packet_"):
        short = short[len("Packet_"):]
    if short.endswith("Enum"):
        short = short[: -len("Enum")]
    return sanitize_identifier(short)


@dataclass
class SchemaField:
    name: str
    clr_type: str
    proto_type: str
    field_id: int | None
    row: int
    signature_hex: str


@dataclass
class SchemaMessage:
    clr_name: str
    proto_name: str
    fields: list[SchemaField] = field(default_factory=list)
    non_wire_fields: list[str] = field(default_factory=list)


@dataclass
class SchemaEnum:
    clr_name: str
    proto_name: str
    values: list[tuple[str, int]] = field(default_factory=list)


class Metadata:
    def __init__(self, dll_path: str):
        self.dll_path = dll_path
        self.dn = dnfile.dnPE(dll_path)
        self.md = self.dn.net.mdtables
        self.typedefs = self.md.TypeDef.rows

        self.nested_parent: dict[int, int] = {}
        for nc in self.md.NestedClass.rows:
            self.nested_parent[nc.NestedClass.row_index] = nc.EnclosingClass.row_index

        self.constants: dict[int, object] = {}
        for c in self.md.Constant.rows:
            try:
                if c.Parent.table.name == "Field":
                    value = c.Value
                    self.constants[c.Parent.row_index] = (
                        value.value if hasattr(value, "value") else value
                    )
            except Exception:
                pass

    def fields_of(self, typedef_index: int) -> range:
        td = self.typedefs[typedef_index - 1]
        start = td.struct.FieldList_Index
        end = (
            self.typedefs[typedef_index].struct.FieldList_Index
            if typedef_index < len(self.typedefs)
            else len(self.md.Field.rows) + 1
        )
        return range(start, end)

    def field_constant_int(self, field_row: int) -> int | None:
        value = self.constants.get(field_row)
        if isinstance(value, (bytes, bytearray)) and len(value) >= 4:
            return struct.unpack_from("<i", value, 0)[0]
        return None

    def type_name_from_token(self, tag: int, index: int) -> str:
        if tag == 0:
            td = self.typedefs[index - 1]
            chain = [str(td.TypeName)]
            cur = index
            while cur in self.nested_parent:
                cur = self.nested_parent[cur]
                chain.append(str(self.typedefs[cur - 1].TypeName))
            return ".".join(reversed(chain))
        if tag == 1:
            tr = self.md.TypeRef.rows[index - 1]
            ns = str(tr.TypeNamespace)
            name = str(tr.TypeName)
            return (ns + "." if ns else "") + name
        if tag == 2:
            ts = self.md.TypeSpec.rows[index - 1]
            return self.parse_type(ts.Signature.value, 0)[0]
        return f"<token:{tag}:{index}>"

    def parse_type(self, data: bytes, off: int) -> tuple[str, int]:
        element_type = data[off]
        off += 1
        if element_type in PRIMITIVES:
            return PRIMITIVES[element_type], off
        if element_type in (0x11, 0x12):  # VALUETYPE / CLASS
            coded, off = read_compressed_uint(data, off)
            tag = coded & 3
            index = coded >> 2
            return self.type_name_from_token(tag, index), off
        if element_type == 0x1D:  # SZARRAY
            inner, off = self.parse_type(data, off)
            if inner in ("u8", "i8", "bytes"):
                return "bytes", off
            return "repeated " + inner, off
        if element_type == 0x14:  # ARRAY
            inner, off = self.parse_type(data, off)
            rank, off = read_compressed_uint(data, off)
            for _ in range(rank):
                _, off = read_compressed_uint(data, off)
            for _ in range(rank):
                _, off = read_compressed_uint(data, off)
            return "repeated " + inner, off
        if element_type == 0x15:  # GENERICINST
            cls, off = self.parse_type(data, off)
            argc, off = read_compressed_uint(data, off)
            args = []
            for _ in range(argc):
                arg, off = self.parse_type(data, off)
                args.append(arg)
            if cls.endswith("List`1") or cls.endswith("List"):
                return "repeated " + args[0], off
            return f"{cls}<{','.join(args)}>", off
        if element_type in (0x13, 0x1E):  # VAR / MVAR
            _, off = read_compressed_uint(data, off)
            return "bytes", off
        return f"<element_type:0x{element_type:02x}>", off

    def is_enum(self, td) -> bool:
        coded = td.struct.Extends_CodedIndex
        if coded == 0:
            return False
        tag = coded & 3
        index = coded >> 2
        return self.type_name_from_token(tag, index) == "System.Enum"

    def read(self) -> tuple[list[SchemaMessage], list[SchemaEnum]]:
        messages: list[SchemaMessage] = []
        enums: list[SchemaEnum] = []

        for typedef_index, td in enumerate(self.typedefs, 1):
            clr_name = str(td.TypeName)

            # The game represents id spaces as static classes full of
            # `public const int` fields, not as CLR enums. Treat any
            # Packet_*Enum class as a proto enum.
            if clr_name.startswith("Packet_") and clr_name.endswith("Enum"):
                enum = SchemaEnum(clr_name, proto_type_name(clr_name))
                for field_row in self.fields_of(typedef_index):
                    f = self.md.Field.rows[field_row - 1]
                    if not (f.struct.Flags & FIELD_LITERAL):
                        continue
                    value = self.field_constant_int(field_row)
                    if value is not None:
                        enum.values.append((str(f.Name), value))
                enums.append(enum)
                continue

            if not clr_name.startswith("Packet_"):
                continue
            if clr_name.endswith("Serializer"):
                continue

            message = SchemaMessage(clr_name, proto_type_name(clr_name))

            # First pass: collect static literal `<Name>FieldID` constants.
            field_ids: dict[str, int] = {}
            for field_row in self.fields_of(typedef_index):
                f = self.md.Field.rows[field_row - 1]
                flags = f.struct.Flags
                if flags & FIELD_STATIC and flags & FIELD_LITERAL:
                    value = self.field_constant_int(field_row)
                    if value is not None:
                        field_ids[str(f.Name)] = value

            # Second pass: instance fields.
            for field_row in self.fields_of(typedef_index):
                f = self.md.Field.rows[field_row - 1]
                flags = f.struct.Flags
                name = str(f.Name)
                if flags & FIELD_STATIC:
                    continue
                if name == "size":
                    message.non_wire_fields.append(name)
                    continue

                field_id = field_ids.get(name + "FieldID")
                if field_id is None:
                    # Arrays in these packet classes carry generated
                    # <Name>Count and <Name>Length bookkeeping fields.
                    message.non_wire_fields.append(name)
                    continue

                try:
                    signature = f.Signature.value
                except Exception:
                    signature = b""
                clr_type, _ = self.parse_type(signature, 1)
                message.fields.append(
                    SchemaField(
                        name=name,
                        clr_type=clr_type,
                        proto_type=self.proto_type_for(clr_type),
                        field_id=field_id,
                        row=field_row,
                        signature_hex=signature.hex(),
                    )
                )

            messages.append(message)

        return messages, enums

    @staticmethod
    def proto_type_for(clr_type: str) -> str:
        repeated = clr_type.startswith("repeated ")
        base = clr_type[len("repeated "):] if repeated else clr_type
        if base == "u8":
            base = "uint32"
        elif base == "i8":
            base = "int32"
        elif base not in {
            "bool", "string", "int32", "uint32", "int64", "uint64",
            "float", "double", "bytes",
        }:
            base = proto_type_name(base)
        return ("repeated " if repeated else "") + base


# ---------------------------------------------------------------------------
# Output
# ---------------------------------------------------------------------------

def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def render_proto(meta: Metadata, messages: list[SchemaMessage], enums: list[SchemaEnum]) -> str:
    dll_sha = sha256_file(meta.dll_path)
    lines = [
        "// Vintage Story 1.22.7 network schema",
        f"// Source: {os.path.basename(meta.dll_path)} sha256={dll_sha}",
        "// Generated by tools/schema-gen/generate_schema.py. Do not edit by hand.",
        "//",
        "// Field numbers are taken from the static <Name>FieldID constants in each",
        "// Packet_* class. Array bookkeeping fields (NameCount/NameLength) are not on",
        "// the wire and are intentionally omitted.",
        'syntax = "proto2";',
        "",
        "package Packet;",
        "",
    ]

    for enum in enums:
        if not enum.values:
            continue
        lines.append(f"// {enum.clr_name}")
        lines.append(f"enum {enum.proto_name} {{")
        # proto2 enum values share the package scope; prefix them to avoid
        # collisions with message names (e.g. LoginTokenQuery).
        for name, value in enum.values:
            lines.append(f"  {enum.proto_name}_{sanitize_identifier(name)} = {value};")
        lines.append("}")
        lines.append("")

    for message in messages:
        lines.append(f"// {message.clr_name} ({len(message.fields)} wire fields)")
        lines.append(f"message {message.proto_name} {{")
        for f in message.fields:
            options = ""
            # Both Packet_Client and Packet_Server initialize Id to 1 and
            # omit the field when it has the default value.
            if f.name == "Id" and message.proto_name in ("Client", "Server"):
                options = " [default = 1]"
            if f.proto_type.startswith("repeated "):
                lines.append(f"  {f.proto_type} {sanitize_identifier(f.name)} = {f.field_id};")
            else:
                lines.append(
                    f"  optional {f.proto_type} {sanitize_identifier(f.name)} = {f.field_id}{options};"
                )
        if message.non_wire_fields:
            lines.append(
                "  // non-wire: " + ", ".join(sanitize_identifier(n) for n in message.non_wire_fields)
            )
        lines.append("}")
        lines.append("")

    return "\n".join(lines)


def render_packet_ids(messages: list[SchemaMessage], enums: list[SchemaEnum]) -> str:
    by_name = {m.proto_name: m for m in messages}
    lines = [
        "# Vintage Story 1.22.7 packet ids",
        "",
        "Generated from `VintagestoryLib.dll` metadata. Do not edit by hand.",
        "",
        "There are two independent numbering spaces:",
        "",
        "* `ClientId` / `ServerId` are the dispatch ids carried in the `Id` field",
        "  of the outer envelope (`Client.Id` = tag 1, `Server.Id` = tag 90).",
        "  The game uses this value to select the payload type.",
        "* The `Client` / `Server` envelope field tags are the protobuf tags that",
        "  carry the payload object. A payload tag does not have to equal the",
        "  dispatch id; for example the server dispatches `EntityAttributes` as",
        "  id 37 while the payload field tag is 38. The `Id` field is",
        "  authoritative for dispatch; the payload tag identifies the message.",
        "",
    ]

    for enum_name in ("ClientId", "ServerId", "UdpPacketId"):
        enum = next((e for e in enums if e.proto_name == enum_name), None)
        if not enum:
            continue
        lines += [f"## `{enum_name}`", "", "| Value | Name |", "| ---: | --- |"]
        for name, value in enum.values:
            lines.append(f"| {value} | `{name}` |")
        lines.append("")

    for message_name in ("Client", "Server"):
        message = by_name[message_name]
        lines += [
            f"## `{message_name}` envelope fields",
            "",
            "| Tag | Field | Wire type |",
            "| ---: | --- | --- |",
        ]
        for f in sorted(message.fields, key=lambda x: x.field_id or 0):
            lines.append(f"| {f.field_id} | `{f.name}` | `{f.proto_type}` |")
        lines.append("")

    return "\n".join(lines)


def render_json(meta: Metadata, messages: list[SchemaMessage], enums: list[SchemaEnum]) -> str:
    payload = {
        "schema": "vintagestory-1.22.7",
        "source": {
            "file": os.path.basename(meta.dll_path),
            "sha256": sha256_file(meta.dll_path),
        },
        "enums": [
            {
                "clr_name": e.clr_name,
                "name": e.proto_name,
                "values": [{"name": n, "value": v} for n, v in e.values],
            }
            for e in enums
        ],
        "messages": [
            {
                "clr_name": m.clr_name,
                "name": m.proto_name,
                "fields": [
                    {
                        "name": f.name,
                        "field_id": f.field_id,
                        "clr_type": f.clr_type,
                        "proto_type": f.proto_type,
                        "signature_hex": f.signature_hex,
                    }
                    for f in m.fields
                ],
                "non_wire_fields": m.non_wire_fields,
            }
            for m in messages
        ],
    }
    return json.dumps(payload, indent=2, sort_keys=False) + "\n"


def write_or_check(path: str, content: str, check: bool) -> bool:
    if check:
        if not os.path.exists(path):
            print(f"missing: {path}", file=sys.stderr)
            return False
        with open(path, "r", encoding="utf-8") as fh:
            existing = fh.read()
        if existing != content:
            print(f"changed: {path}", file=sys.stderr)
            return False
        return True
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(content)
    return True


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--dll", required=True)
    parser.add_argument("--proto", required=True)
    parser.add_argument("--ids", required=True)
    parser.add_argument("--json", required=True)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()

    meta = Metadata(args.dll)
    messages, enums = meta.read()

    missing_wire = [
        (m.clr_name, f.name)
        for m in messages
        for f in m.fields
        if f.field_id is None
    ]
    if missing_wire:
        print(f"error: {len(missing_wire)} packet fields have no FieldID", file=sys.stderr)
        for item in missing_wire[:20]:
            print(f"  {item}", file=sys.stderr)
        return 2

    # Fields without a FieldID are serializer bookkeeping. If a new game
    # version adds a real wire field without a FieldID, fail loudly instead
    # of silently dropping it.
    unexpected_non_wire = [
        (m.clr_name, name)
        for m in messages
        for name in m.non_wire_fields
        if name != "size" and not name.endswith("Count") and not name.endswith("Length")
    ]
    if unexpected_non_wire:
        print(
            f"error: {len(unexpected_non_wire)} fields have no FieldID and are not "
            "known bookkeeping fields",
            file=sys.stderr,
        )
        for item in unexpected_non_wire[:20]:
            print(f"  {item}", file=sys.stderr)
        return 2

    ok = True
    ok &= write_or_check(args.proto, render_proto(meta, messages, enums), args.check)
    ok &= write_or_check(args.ids, render_packet_ids(messages, enums), args.check)
    ok &= write_or_check(args.json, render_json(meta, messages, enums), args.check)

    if not ok:
        return 1

    print(
        f"schema ok: {len(messages)} messages, {len(enums)} enums, "
        f"{sum(len(m.fields) for m in messages)} wire fields"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
