#!/usr/bin/env python3
"""Send only LoginTokenQuery and print the server's TokenAnswer.

This uses the Python standard library only. It is the quickest way to tell
whether a running server is accepting TCP connections and answering the
first handshake packet.

Usage:
    python3 tools/probe/token_probe.py --host 127.0.0.1 --port 42420
"""

from __future__ import annotations

import argparse
import socket
import struct
import sys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=42420)
    args = parser.parse_args()

    # Packet_Client { Id = 33, LoginTokenQuery {} }
    payload = bytes.fromhex("08218a0200")
    frame = struct.pack(">i", len(payload)) + payload

    print(f"connecting to {args.host}:{args.port} ...")
    with socket.create_connection((args.host, args.port), timeout=10) as sock:
        print(f"connected; sending LoginTokenQuery ({len(payload)} bytes)")
        sock.sendall(frame)
        header = sock.recv(4)
        if len(header) < 4:
            print("server closed without a frame header", file=sys.stderr)
            return 1
        signed = struct.unpack(">i", header)[0]
        compressed = signed < 0
        length = signed & 0x7FFFFFFF
        data = b""
        while len(data) < length:
            chunk = sock.recv(length - len(data))
            if not chunk:
                break
            data += chunk
        print(f"received frame: length={length} compressed={compressed}")
        print(f"payload hex: {data.hex()}")
        if not compressed and len(data) > 2:
            print("expected TokenAnswer (dispatch id 77 / tag 618)")
            print("If this is not a TokenAnswer, the server is responding but"
                  " with a different packet.")
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
