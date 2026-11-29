#!/usr/bin/env python3
"""Capture the Vintage Story TCP handshake into a reproducible fixture.

This is deliberately a *probe*, not a client. It performs:

    LoginTokenQuery -> LoginTokenAnswer
    PlayerIdentification -> spawn position, server identification, server ready

It records every frame as hex (plus a zstd-decompressed copy) so the Rust
implementation can replay and diff it.

Requires: zstandard
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import socket
import struct
import sys
import time

try:
    import zstandard
except ImportError:
    zstandard = None


def varint(value: int) -> bytes:
    out = bytearray()
    while True:
        b = value & 0x7F
        value >>= 7
        if value:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def read_varint(buf: bytes, off: int = 0) -> tuple[int, int]:
    value = 0
    shift = 0
    while True:
        b = buf[off]
        off += 1
        value |= (b & 0x7F) << shift
        if not (b & 0x80):
            return value, off
        shift += 7
        if shift > 35:
            raise ValueError("varint too long")


def tag(field: int, wire: int) -> bytes:
    return varint((field << 3) | wire)


def pb_string(field: int, text: str) -> bytes:
    data = text.encode("utf-8")
    return tag(field, 2) + varint(len(data)) + data


def pb_int(field: int, value: int) -> bytes:
    return tag(field, 0) + varint(value)


def pb_int64(field: int, value: int) -> bytes:
    return tag(field, 0) + varint(value & 0xFFFFFFFFFFFFFFFF)


def pb_message(field: int, data: bytes) -> bytes:
    return tag(field, 2) + varint(len(data)) + data


def parse_fields(buf: bytes) -> list[dict]:
    out: list[dict] = []
    off = 0
    while off < len(buf):
        key, off = read_varint(buf, off)
        field = key >> 3
        wire = key & 7
        if wire == 0:
            value, off = read_varint(buf, off)
            out.append({"field": field, "wire": wire, "value": value})
        elif wire == 2:
            length, off = read_varint(buf, off)
            value = buf[off:off + length]
            off += length
            out.append({"field": field, "wire": wire, "length": length, "hex": value.hex()})
        elif wire == 5:
            value = buf[off:off + 4]
            off += 4
            out.append({"field": field, "wire": wire, "hex": value.hex()})
        elif wire == 1:
            value = buf[off:off + 8]
            off += 8
            out.append({"field": field, "wire": wire, "hex": value.hex()})
        else:
            raise ValueError(f"unsupported wire type {wire} at offset {off}")
    return out


def recv_frame(sock: socket.socket) -> dict | None:
    header = b""
    while len(header) < 4:
        chunk = sock.recv(4 - len(header))
        if not chunk:
            return None
        header += chunk
    signed_length = struct.unpack(">i", header)[0]
    compressed = signed_length < 0
    length = signed_length & 0x7FFFFFFF
    data = b""
    while len(data) < length:
        chunk = sock.recv(length - len(data))
        if not chunk:
            break
        data += chunk

    decompressed = data
    if compressed:
        if zstandard is None:
            raise RuntimeError("zstandard is required to decompress frames")
        decompressed = zstandard.ZstdDecompressor().decompress(data)

    try:
        fields = parse_fields(decompressed)
    except Exception as exc:  # pragma: no cover - diagnostic path
        fields = [{"parse_error": str(exc)}]

    # Keep the manifest small: strip payload hex from the field summaries.
    summary = []
    for f in fields:
        item = {k: v for k, v in f.items() if k != "hex"}
        summary.append(item)

    return {
        "length": length,
        "compressed": compressed,
        "payload": data,
        "decompressed_length": len(decompressed),
        "decompressed_sha256": hashlib.sha256(decompressed).hexdigest(),
        "fields": summary,
    }


def send_frame(sock: socket.socket, payload: bytes) -> None:
    sock.sendall(struct.pack(">i", len(payload)) + payload)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=42420)
    parser.add_argument("--name", default="ProbeUser")
    parser.add_argument("--uid", default="probe-uid-0001")
    parser.add_argument("--game-version", default="1.22.7")
    parser.add_argument("--network-version", default="1.22.6")
    parser.add_argument("--view-distance", type=int, default=128)
    parser.add_argument("--idle-timeout", type=float, default=8.0)
    parser.add_argument("--max-frames", type=int, default=32)
    parser.add_argument(
        "--join",
        action="store_true",
        help="send RequestJoin after ServerReady and capture the world load",
    )
    parser.add_argument("--join-timeout", type=float, default=60.0)
    parser.add_argument(
        "--playing",
        action="store_true",
        help="send ClientLoaded and ClientPlaying after LevelFinalize",
    )
    parser.add_argument("--playing-timeout", type=float, default=10.0)
    parser.add_argument("--move-x", type=int)
    parser.add_argument("--move-z", type=int)
    parser.add_argument("--chat")
    parser.add_argument("--creative-tab", type=int)
    parser.add_argument("--creative-slot", type=int)
    parser.add_argument("--hotbar-slot", type=int)
    parser.add_argument("--select-slot", type=int)
    parser.add_argument(
        "--move",
        action="append",
        default=[],
        help="move srcInv:slot>dstInv:slot (repeatable)",
    )
    parser.add_argument(
        "--craft-output",
        action="store_true",
        help="click the crafting grid output slot",
    )
    parser.add_argument(
        "--hotbar-block",
        type=int,
        help="send a SelectedHotbarSlot holding this block id",
    )
    parser.add_argument(
        "--block-action",
        choices=["place", "break"],
        help="send a block place/break action after joining",
    )
    parser.add_argument("--block-x", type=int, default=512000)
    parser.add_argument("--block-y", type=int, default=100)
    parser.add_argument("--block-z", type=int, default=512000)
    parser.add_argument("--block-id", type=int, default=11045)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    os.makedirs(args.out, exist_ok=True)
    frames: list[dict] = []

    sock = socket.create_connection((args.host, args.port), timeout=10)
    sock.settimeout(args.idle_timeout)
    try:
        query = pb_int(1, 33) + pb_message(33, b"")
        send_frame(sock, query)
        token_frame = recv_frame(sock)
        if token_frame is None:
            print("server closed before LoginTokenAnswer", file=sys.stderr)
            return 1
        token_frame["direction"] = "server"
        token_frame["name"] = "LoginTokenAnswer"
        frames.append(token_frame)

        identification = (
            pb_string(1, args.game_version)
            + pb_string(2, args.name)
            + pb_string(6, args.uid)
            + pb_int(7, args.view_distance)
            + pb_int(8, 1)
            + pb_string(9, args.network_version)
            + pb_string(10, args.game_version)
        )
        send_frame(sock, pb_int(1, 1) + pb_message(2, identification))

        ready = False
        while len(frames) < args.max_frames:
            try:
                frame = recv_frame(sock)
            except socket.timeout:
                break
            if frame is None:
                break
            frame["direction"] = "server"
            frames.append(frame)
            # Stop once the server has sent ServerReady (dispatch id 73).
            if any(f.get("field") == 90 and f.get("value") == 73 for f in frame["fields"]):
                ready = True
                break

        if ready and args.join:
            # RequestJoin: Id=11, RequestJoin{Language="en"}.
            join = pb_int(1, 11) + pb_message(5, pb_string(1, "en"))
            send_frame(sock, join)
            frames.append(
                {
                    "direction": "client",
                    "name": "RequestJoin",
                    "length": len(join),
                    "compressed": False,
                    "payload": join,
                    "decompressed_length": len(join),
                    "decompressed_sha256": hashlib.sha256(join).hexdigest(),
                    "fields": parse_fields(join),
                }
            )
            sock.settimeout(args.join_timeout)
            while len(frames) < args.max_frames:
                try:
                    frame = recv_frame(sock)
                except socket.timeout:
                    break
                if frame is None:
                    break
                frame["direction"] = "server"
                frames.append(frame)
                # LevelFinalize completes the world load sequence.
                if any(f.get("field") == 90 and f.get("value") == 6 for f in frame["fields"]):
                    break

        if args.playing:
            for name, payload in (
                ("ClientLoaded", pb_int(1, 26)),
                ("ClientPlaying", pb_int(1, 29) + pb_message(28, b"")),
            ):
                send_frame(sock, payload)
                frames.append(
                    {
                        "direction": "client",
                        "name": name,
                        "length": len(payload),
                        "compressed": False,
                        "payload": payload,
                        "decompressed_length": len(payload),
                        "decompressed_sha256": hashlib.sha256(payload).hexdigest(),
                        "fields": parse_fields(payload),
                    }
                )
            if args.chat is not None:
                chat = pb_int(1, 4) + pb_message(4, pb_string(1, args.chat))
                send_frame(sock, chat)
                frames.append(
                    {
                        "direction": "client",
                        "name": "ChatLine",
                        "length": len(chat),
                        "compressed": False,
                        "payload": chat,
                        "decompressed_length": len(chat),
                        "decompressed_sha256": hashlib.sha256(chat).hexdigest(),
                        "fields": parse_fields(chat),
                    }
                )

            inventory_actions = []
            if args.creative_tab is not None and args.creative_slot is not None:
                activate = (
                    pb_int(1, 0)
                    + pb_string(2, f"creative-{args.uid}")
                    + pb_int(3, args.creative_slot)
                    + pb_int(6, args.creative_tab)
                )
                inventory_actions.append(
                    (
                        "CreativeClick",
                        pb_int(1, 7) + pb_message(19, activate),
                    )
                )
            for move in args.move:
                try:
                    source, target = move.split(">", 1)
                    source_inv, source_slot = source.rsplit(":", 1)
                    target_inv, target_slot = target.rsplit(":", 1)
                except ValueError:
                    raise SystemExit(f"invalid --move {move!r}, expected src:slot>dst:slot")
                payload = (
                    pb_int(1, 8)
                    + pb_message(
                        14,
                        pb_string(1, f"{source_inv}-{args.uid}")
                        + pb_string(2, f"{target_inv}-{args.uid}")
                        + pb_int(3, int(source_slot))
                        + pb_int(4, int(target_slot))
                        + pb_int(5, 1),
                    )
                )
                inventory_actions.append(("MoveItemstack", payload))
            if args.craft_output:
                payload = (
                    pb_int(1, 7)
                    + pb_message(
                        19,
                        pb_int(1, 0)
                        + pb_string(2, f"craftinggrid-{args.uid}")
                        + pb_int(3, 9),
                    )
                )
                inventory_actions.append(("CraftOutput", payload))

            if args.hotbar_slot is not None:
                activate = (
                    pb_int(1, 0)
                    + pb_string(2, f"hotbar-{args.uid}")
                    + pb_int(3, args.hotbar_slot)
                )
                inventory_actions.append(
                    (
                        "HotbarClick",
                        pb_int(1, 7) + pb_message(19, activate),
                    )
                )
            if args.select_slot is not None:
                inventory_actions.append(
                    (
                        "SelectHotbar",
                        pb_int(1, 13)
                        + pb_message(8, pb_int(1, args.select_slot)),
                    )
                )
            for name, payload in inventory_actions:
                send_frame(sock, payload)
                frames.append(
                    {
                        "direction": "client",
                        "name": name,
                        "length": len(payload),
                        "compressed": False,
                        "payload": payload,
                        "decompressed_length": len(payload),
                        "decompressed_sha256": hashlib.sha256(payload).hexdigest(),
                        "fields": parse_fields(payload),
                    }
                )

            hotbar_and_block = []
            if args.hotbar_block is not None:
                itemstack = (
                    pb_int(1, 0)  # EnumItemClass.Block
                    + pb_int(2, args.hotbar_block)
                    + pb_int(3, 1)
                )
                slot = pb_int(1, 0) + pb_int(2, 0) + pb_message(3, itemstack)
                hotbar_and_block.append(
                    (
                        "SelectedHotbarSlot",
                        pb_int(1, 13) + pb_message(8, slot),
                    )
                )
            if args.block_action is not None:
                mode = 1 if args.block_action == "place" else 0
                block = (
                    pb_int(1, args.block_x)
                    + pb_int(2, args.block_y)
                    + pb_int(3, args.block_z)
                    + pb_int(4, mode)
                )
                hotbar_and_block.append(
                    (
                        f"Block{args.block_action.title()}",
                        pb_int(1, 3) + pb_message(3, block),
                    )
                )
            for name, payload in hotbar_and_block:
                send_frame(sock, payload)
                frames.append(
                    {
                        "direction": "client",
                        "name": name,
                        "length": len(payload),
                        "compressed": False,
                        "payload": payload,
                        "decompressed_length": len(payload),
                        "decompressed_sha256": hashlib.sha256(payload).hexdigest(),
                        "fields": parse_fields(payload),
                    }
                )

            if args.move_x is not None and args.move_z is not None:
                position = (
                    pb_int64(1, 1)
                    + pb_int64(2, args.move_x * 16384)
                    + pb_int64(3, 116 * 16384)
                    + pb_int64(4, args.move_z * 16384)
                )
                udp = pb_int(1, 2) + pb_message(2, position)
                movement = pb_int(1, 35) + pb_message(34, udp)
                send_frame(sock, movement)
                frames.append(
                    {
                        "direction": "client",
                        "name": "UdpPacket(Position)",
                        "length": len(movement),
                        "compressed": False,
                        "payload": movement,
                        "decompressed_length": len(movement),
                        "decompressed_sha256": hashlib.sha256(movement).hexdigest(),
                        "fields": parse_fields(movement),
                    }
                )

            deadline = time.monotonic() + args.playing_timeout
            while len(frames) < args.max_frames:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                sock.settimeout(min(remaining, 5.0))
                try:
                    frame = recv_frame(sock)
                except socket.timeout:
                    continue
                if frame is None:
                    break
                frame["direction"] = "server"
                frames.append(frame)
    finally:
        sock.close()

    manifest_frames = []
    blob = bytearray()
    for index, frame in enumerate(frames):
        payload = frame.pop("payload")
        offset = len(blob)
        blob.extend(payload)
        manifest_frames.append(
            {
                "index": index,
                "direction": frame.get("direction", "server"),
                "name": frame.get("name"),
                "offset": offset,
                "length": len(payload),
                "compressed": frame["compressed"],
                "decompressed_length": frame["decompressed_length"],
                "decompressed_sha256": frame["decompressed_sha256"],
                "dispatch_id": (
                    next(
                        (
                            f.get("value")
                            for f in frame["fields"]
                            if f.get("field") == (1 if frame.get("direction") == "client" else 90)
                        ),
                        None,
                    )
                    or 1
                ),
                "fields": frame["fields"],
            }
        )

    manifest = {
        "target": {
            "host": args.host,
            "port": args.port,
            "name": args.name,
            "uid": args.uid,
            "game_version": args.game_version,
            "network_version": args.network_version,
            "view_distance": args.view_distance,
        },
        "captured_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "frame_file": "frames.bin",
        "frame_file_sha256": hashlib.sha256(blob).hexdigest(),
        "frames": manifest_frames,
    }

    path = os.path.join(args.out, "manifest.json")
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(manifest, fh, indent=2)
        fh.write("\n")
    with open(os.path.join(args.out, "frames.bin"), "wb") as fh:
        fh.write(blob)

    print(f"captured {len(frames)} frames -> {path} + frames.bin")
    for i, frame in enumerate(frames):
        is_client = frame.get("direction") == "client"
        id_field = 1 if is_client else 90
        ids = [f.get("value") for f in frame["fields"] if f.get("field") == id_field]
        label = "client_id" if is_client else "server_id"
        print(
            f"  {i:02d} len={frame['length']:6d} compressed={frame['compressed']} "
            f"{label}={ids[0] if ids else 1}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
