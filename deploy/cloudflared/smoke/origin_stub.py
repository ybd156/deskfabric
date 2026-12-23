#!/usr/bin/env python3
"""Minimal origin stub for the Cloudflare Tunnel smoke test (no dependencies).

It mimics the two things the relay exposes through the tunnel:
  * HTTP  GET /healthz  -> JSON with the headers the tunnel forwarded
  * WS    GET /ws       -> echo server (text and binary frames, unchanged)

Why a stub instead of the real relay: the smoke test must be runnable before
t6 (relay) is merged, and it must not touch relay/ while relay-dev works on it.
The relay-specific checks (Origin check, token auth, 6-digit pairing) are
covered by the relay test-suite and the t13 smoke run once the relay lands.

Usage:  python deploy/cloudflared/smoke/origin_stub.py [--port 27183] [--bind 127.0.0.1]
"""
from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import json
import struct
import sys
import time

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
MAX_WS_MESSAGE = 8 * 1024 * 1024  # echo cap; tunnel/relay limits are lower
INTERESTING = (
    "host",
    "cf-connecting-ip",
    "cf-ray",
    "cf-visitor",
    "cf-ipcountry",
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "origin",
    "user-agent",
    "cdn-loop",
)


def header_map(raw_headers: list[tuple[str, str]]) -> dict[str, str]:
    out: dict[str, str] = {}
    for k, v in raw_headers:
        out.setdefault(k.lower(), v)
    return out


async def read_request(reader: asyncio.StreamReader) -> tuple[str, str, list[tuple[str, str]]]:
    line = await reader.readline()
    if not line:
        raise ConnectionError("eof")
    parts = line.decode("latin1").strip().split(" ")
    if len(parts) < 3:
        raise ConnectionError("bad request line")
    method, path, _version = parts[0], parts[1], parts[2]
    headers: list[tuple[str, str]] = []
    while True:
        h = await reader.readline()
        if not h or h in (b"\r\n", b"\n"):
            break
        k, _, v = h.decode("latin1").partition(":")
        headers.append((k.strip(), v.strip()))
    return method, path, headers


def http_response(status: str, body: bytes, content_type: str = "application/json") -> bytes:
    return (
        f"HTTP/1.1 {status}\r\n"
        f"Content-Type: {content_type}\r\n"
        f"Content-Length: {len(body)}\r\n"
        "Cache-Control: no-store\r\n"
        "Connection: close\r\n"
        "\r\n"
    ).encode("latin1") + body


async def handle_ws(reader: asyncio.StreamReader, writer: asyncio.StreamWriter, headers: dict[str, str], path: str) -> None:
    key = headers.get("sec-websocket-key")
    if not key:
        writer.write(http_response("400 Bad Request", b'{"error":"missing key"}'))
        await writer.drain()
        return
    accept = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
    writer.write(
        (
            "HTTP/1.1 101 Switching Protocols\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Accept: {accept}\r\n"
            "\r\n"
        ).encode("latin1")
    )
    await writer.drain()
    sys.stdout.write(f"[ws] open path={path} origin={headers.get('origin')} cf-connecting-ip={headers.get('cf-connecting-ip')}\n")
    sys.stdout.flush()
    try:
        while True:
            opcode, payload = await ws_read_frame(reader)
            if opcode == 0x8:  # close
                await ws_send(writer, 0x8, payload[:2] if len(payload) >= 2 else b"")
                break
            if opcode == 0x9:  # ping -> pong
                await ws_send(writer, 0xA, payload)
                continue
            if opcode == 0xA:  # pong
                continue
            if opcode in (0x1, 0x2):  # text / binary echo
                await ws_send(writer, opcode, payload)
    except (ConnectionError, asyncio.IncompleteReadError):
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def ws_read_frame(reader: asyncio.StreamReader) -> tuple[int, bytes]:
    hdr = await reader.readexactly(2)
    b1, b2 = hdr[0], hdr[1]
    opcode = b1 & 0x0F
    masked = b2 & 0x80
    length = b2 & 0x7F
    if length == 126:
        length = struct.unpack("!H", await reader.readexactly(2))[0]
    elif length == 127:
        length = struct.unpack("!Q", await reader.readexactly(8))[0]
    if length > MAX_WS_MESSAGE:
        raise ConnectionError(f"message too large: {length}")
    mask = await reader.readexactly(4) if masked else b"\x00\x00\x00\x00"
    payload = await reader.readexactly(length)
    if masked:
        payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
    return opcode, payload


async def ws_send(writer: asyncio.StreamWriter, opcode: int, payload: bytes) -> None:
    head = bytes([0x80 | opcode])
    n = len(payload)
    if n < 126:
        head += bytes([n])
    elif n < 65536:
        head += bytes([126]) + struct.pack("!H", n)
    else:
        head += bytes([127]) + struct.pack("!Q", n)
    writer.write(head + payload)
    await writer.drain()


async def handle(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
    try:
        method, path, raw_headers = await read_request(reader)
    except (ConnectionError, asyncio.IncompleteReadError):
        writer.close()
        return
    headers = header_map(raw_headers)
    try:
        if headers.get("upgrade", "").lower() == "websocket" and path.split("?")[0] == "/ws":
            await handle_ws(reader, writer, headers, path)
            return
        if method == "GET" and path.split("?")[0] == "/healthz":
            body = json.dumps(
                {
                    "ok": True,
                    "service": "origin-stub",
                    "path": path,
                    "ts": int(time.time()),
                    "headers": {k: headers[k] for k in INTERESTING if k in headers},
                }
            ).encode()
            writer.write(http_response("200 OK", body))
        elif method == "GET" and path.split("?")[0] == "/":
            writer.write(http_response("200 OK", b"origin-stub: PWA placeholder", "text/plain; charset=utf-8"))
        else:
            writer.write(http_response("404 Not Found", b'{"error":"not found"}'))
        await writer.drain()
    except (ConnectionError, asyncio.IncompleteReadError):
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=27183)
    args = ap.parse_args()
    server = await asyncio.start_server(handle, args.bind, args.port)
    sys.stdout.write(f"origin-stub listening on http://{args.bind}:{args.port}\n")
    sys.stdout.flush()
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
