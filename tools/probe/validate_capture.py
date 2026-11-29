#!/usr/bin/env python3
"""Validate a recorded handshake/join fixture against the generated schema.

Reads ``manifest.json`` + ``frames.bin`` produced by
``tools/probe/capture_handshake.py``, parses every frame with the generated
protobuf classes, and walks the raw wire fields against the descriptor so
that unknown field numbers are detected even on protobuf runtimes that do
not expose unknown fields.

Requires: protobuf, zstandard
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys

import zstandard
from google.protobuf import descriptor_pb2, descriptor_pool, message_factory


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
        if shift > 35:
            raise ValueError("varint too long")


class Schema:
    def __init__(self, path: str):
        self.fds = descriptor_pb2.FileDescriptorSet()
        with open(path, "rb") as fh:
            self.fds.ParseFromString(fh.read())

        self.messages: dict[str, descriptor_pb2.DescriptorProto] = {}
        for file_proto in self.fds.file:
            package = file_proto.package
            for message in file_proto.message_type:
                full = f"{package}.{message.name}" if package else message.name
                self.messages[full] = message

        self.pool = descriptor_pool.DescriptorPool()
        for file_proto in self.fds.file:
            self.pool.AddSerializedFile(file_proto.SerializeToString())

    def class_for(self, name: str):
        return message_factory.GetMessageClass(
            self.pool.FindMessageTypeByName(name)
        )

    def check(self, root_name: str, data: bytes) -> list[str]:
        problems: list[str] = []
        root_proto = self.messages[root_name]
        self._walk(root_proto, data, root_name, problems)
        return problems

    def _walk(
        self,
        message: descriptor_pb2.DescriptorProto,
        data: bytes,
        path: str,
        problems: list[str],
    ) -> None:
        fields = {f.number: f for f in message.field}
        off = 0
        try:
            while off < len(data):
                key, off = read_varint(data, off)
                number = key >> 3
                wire = key & 7
                field = fields.get(number)
                if field is None:
                    problems.append(f"{path}: unknown field {number} (wire {wire})")
                if wire == 0:
                    _, off = read_varint(data, off)
                elif wire == 1:
                    off += 8
                elif wire == 2:
                    length, off = read_varint(data, off)
                    payload = data[off:off + length]
                    off += length
                    if field is not None and field.type == descriptor_pb2.FieldDescriptorProto.TYPE_MESSAGE:
                        child_name = field.type_name.lstrip(".")
                        child = self.messages.get(child_name)
                        if child is not None:
                            self._walk(child, payload, f"{path}.{field.name}", problems)
                elif wire == 5:
                    off += 4
                elif wire == 3:
                    problems.append(f"{path}: unsupported group field {number}")
                    return
                elif wire == 4:
                    problems.append(f"{path}: unsupported end-group field {number}")
                    return
                else:
                    problems.append(f"{path}: invalid wire type {wire}")
                    return
        except Exception as exc:
            problems.append(f"{path}: parse error at offset {off}: {exc}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--capture", required=True, help="fixture directory")
    parser.add_argument(
        "--descriptor",
        default="docs/protocol/vintage_story_1.22.7.desc",
    )
    args = parser.parse_args()

    schema = Schema(args.descriptor)
    manifest = json.load(
        open(os.path.join(args.capture, "manifest.json"), encoding="utf-8")
    )
    frame_path = os.path.join(args.capture, manifest.get("frame_file", "frames.bin"))
    blob = open(frame_path, "rb").read()

    if "frame_file_sha256" in manifest:
        actual = hashlib.sha256(blob).hexdigest()
        if actual != manifest["frame_file_sha256"]:
            print(
                f"frames.bin sha256 mismatch: {actual} != {manifest['frame_file_sha256']}",
                file=sys.stderr,
            )
            return 1

    problems: list[str] = []
    for frame in manifest["frames"]:
        raw = blob[frame["offset"]:frame["offset"] + frame["length"]]
        if frame["compressed"]:
            raw = zstandard.ZstdDecompressor().decompress(raw)

        digest = hashlib.sha256(raw).hexdigest()
        if frame.get("decompressed_sha256") and digest != frame["decompressed_sha256"]:
            problems.append(
                f"frame[{frame['index']}]: decompressed sha256 mismatch"
            )

        direction = frame.get("direction", "server")
        message_name = "Packet.Client" if direction == "client" else "Packet.Server"
        packet = schema.class_for(message_name)()
        packet.ParseFromString(raw)
        problems.extend(
            f"frame[{frame['index']}] {p}"
            for p in schema.check(message_name, raw)
        )
        payloads = [f.name for f, _ in packet.ListFields() if f.name != "Id"]
        print(
            f"frame {frame['index']:02d} {direction:6s}: "
            f"dispatch_id={packet.Id} payloads={payloads}"
        )

    if problems:
        print("schema mismatch:", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        return 1

    print("all frames decoded with known fields")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
