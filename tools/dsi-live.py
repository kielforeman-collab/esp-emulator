#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
#
# SPDX-License-Identifier: Apache-2.0

"""One-command high-FPS live viewer for a virtual MIPI-DSI display.

    python3 tools/dsi-live.py --firmware ~/workspace/open-solar-esp32-muse.bin

Spawns `esp-emu` on auto-picked loopback ports, serves a live display page
on a local HTTP port, and opens it in the default browser (or prints the URL
with `--no-open`). Pure Python 3 stdlib: the page is a `<canvas>` fed by
binary WebSocket frames, so there is nothing to install.

Two video transports, both feeding the same page:

* `--cosim-tcp` (default in launcher mode): registers as the DSI panel on
  `--cosim-tcp` and pushes raw `DpiRows` (RGB565/BGR888) straight to the
  page the moment they arrive — zero polling, zero hex inflation.
* `--control-tcp` board-part mode (`--part display`): polls
  `part display render` on one persistent socket and forwards the part's
  RGBA bands. Use it to watch `dsi_panel.wasm` on `--cosim-board`, or
  attach to an emulator that is already running.
  In launcher mode `--board` selects this mode: the board part already
  claims DSI VC 0, so a second `--cosim-tcp` claim on the same channel
  would fight it - the cosim video loop is not started then.

The page also offers Fit / 1:1 / 2x zoom, a live HUD (FPS, resolution,
dirty %, throughput), screenshot (`S`), reset (`R`, over `--control-tcp`),
auto-reconnect, and pointer capture (forwarded to a GT911 part once
`--touch-part` names one; Phase 2).

Attach modes, for an emulator that is already running:

    python3 tools/dsi-live.py --cosim-tcp 127.0.0.1:5595
    python3 tools/dsi-live.py --control-tcp 127.0.0.1:5556 --part display

Binary WebSocket message, server -> page (all integers little-endian):

    byte 0: kind (0 = RGB565 rows, 1 = BGR888 rows, 2 = RGBA rows)
    bytes 1..5: frame (u32; 0 for part bands, which carry no frame number)
    bytes 5..9: first row y (u32)
    bytes 9..13: row count (u32)
    bytes 13..17: width (u32)
    bytes 17..21: height (u32)
    bytes 21..: rows * width * bpp pixel bytes

Text messages, server -> page (JSON): {"type":"format","width","height",
"format","streaming"} on every `DpiFormat`, and {"type":"status","text"}
for connection state. Page -> server (JSON): {"cmd":"reset"},
{"cmd":"redraw"}, {"cmd":"touch","kind":"down|move|up","x","y"}.
"""
import argparse
import base64
import hashlib
import http.server
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import sys
import threading
import time
import webbrowser

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from cosim_tcp import wire  # noqa: E402

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
BYTES_PER_PIXEL = {1: 2, 2: 3}  # DpiPixelFormat: RGB565_LE, BGR888
KIND_RGB565, KIND_BGR888, KIND_RGBA = 0, 1, 2


def free_port():
    """An unused loopback port (bind port 0, read it back, let it go)."""
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def rows_message(kind, frame, y, rows, width, height, pixels):
    """One binary WebSocket payload: the 21-byte header plus raw pixels."""
    return (
        bytes([kind])
        + struct.pack("<5I", frame, y, rows, width, height)
        + pixels
    )


# ---------------------------------------------------------------- WebSocket

def ws_handshake(handler):
    """The RFC 6455 server handshake, or None when this is not one."""
    key = handler.headers.get("Sec-WebSocket-Key")
    if handler.headers.get("Upgrade", "").lower() != "websocket" or not key:
        return None
    accept = base64.b64encode(
        hashlib.sha1((key + WS_GUID).encode()).digest()
    ).decode()
    handler.send_response(101, "Switching Protocols")
    handler.send_header("Upgrade", "websocket")
    handler.send_header("Connection", "Upgrade")
    handler.send_header("Sec-WebSocket-Accept", accept)
    handler.end_headers()
    return handler.connection


def ws_send(sock, payload, binary=True, opcode=None):
    """One server frame, unmasked, FIN set (handles 64-bit lengths).
    `opcode` defaults to 2 (binary) / 1 (text); a pong is opcode 10."""
    if opcode is None:
        opcode = 2 if binary else 1
    header = bytes([0x80 | opcode])
    n = len(payload)
    if n < 126:
        header += bytes([n])
    elif n < 65536:
        header += bytes([126]) + struct.pack(">H", n)
    else:
        header += bytes([127]) + struct.pack(">Q", n)
    sock.sendall(header + payload)


def ws_recv(sock):
    """One client frame: (opcode, payload) — masked, as clients send them.

    Returns (None, None) on close or a broken connection.
    """
    head = sock.recv(2)
    if len(head) < 2:
        return None, None
    fin = head[0] & 0x80
    opcode = head[0] & 0x0F
    masked = head[1] & 0x80
    length = head[1] & 0x7F
    if length == 126:
        (length,) = struct.unpack(">H", sock.recv(2))
    elif length == 127:
        (length,) = struct.unpack(">Q", sock.recv(8))
    mask = sock.recv(4) if masked else b""
    data = b""
    while len(data) < length:
        chunk = sock.recv(min(65536, length - len(data)))
        if not chunk:
            return None, None
        data += chunk
    if masked:
        data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
    if not fin:
        # No fragmentation in what the page sends; drop the rest.
        while True:
            op, _ = ws_recv(sock)
            if op is None or op == 0:
                break
    return opcode, data


class Clients:
    """The browsers watching right now; broadcast skips the dead ones."""

    def __init__(self):
        self.sockets = set()
        self.lock = threading.Lock()

    def add(self, sock):
        with self.lock:
            self.sockets.add(sock)

    def drop(self, sock):
        with self.lock:
            self.sockets.discard(sock)

    def broadcast(self, payload, binary=True):
        dead = []
        with self.lock:
            targets = list(self.sockets)
        for sock in targets:
            try:
                ws_send(sock, payload, binary)
            except (OSError, BrokenPipeError):
                dead.append(sock)
        for sock in dead:
            self.drop(sock)

    def text(self, obj):
        self.broadcast(json.dumps(obj).encode(), binary=False)


# ---------------------------------------------------------------- control channel

class Control:
    """One persistent socket to `--control-tcp`, one command at a time."""

    def __init__(self, host, port):
        self.sock = socket.create_connection((host, port), timeout=30)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.lock = threading.Lock()
        self.buf = bytearray()

    def command(self, line):
        """Send one line, return its reply line (without the newline)."""
        with self.lock:
            self.sock.sendall((line + "\n").encode())
            while True:
                i = self.buf.find(b"\n")
                if i >= 0:
                    out = bytes(self.buf[:i]).decode(errors="replace")
                    del self.buf[: i + 1]
                    return out
                chunk = self.sock.recv(65536)
                if not chunk:
                    raise ConnectionError("control channel closed")
                self.buf += chunk

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass

# ---------------------------------------------------------------- viewer

class Viewer:
    """The live display: a video source (cosim push or part poll) feeding
    the browsers, plus the control channel for reset / redraw / touch."""

    def __init__(self, args):
        self.args = args
        self.clients = Clients()
        self.stop = threading.Event()
        self.control = None
        self.width = self.height = 0
        self.format = 1
        self.child = None
        self.emu_cmdline = None

    # -- video sources -------------------------------------------------

    def cosim_loop(self, host, port):
        """Register as the DSI panel and push every `DpiRows` to the page."""
        while not self.stop.is_set():
            try:
                sock = wire.connect(port, host)
                wire.send(sock, wire.register("dsi-live", wire.dsi_claim(self.args.vc)))
                _topic, ack = wire.recv(sock)
                ok, reason = wire.accepted(ack)
                if not ok:
                    print(f"dsi-live: refused on --cosim-tcp: {reason or ack!r}", flush=True)
                    return
                print(f"dsi-live: panel on --cosim-tcp {host}:{port} (vc {self.args.vc})", flush=True)
                while not self.stop.is_set():
                    _topic, payload = wire.recv(sock)
                    if payload is None:
                        break
                    ev = wire.dsi_event(payload)
                    if ev is None:
                        continue
                    if ev[0] == "format":
                        _, streaming, w, h, fmt = ev
                        if fmt not in BYTES_PER_PIXEL:
                            continue
                        self.width, self.height, self.format = w, h, fmt
                        self.clients.text({
                            "type": "format", "width": w, "height": h,
                            "format": fmt, "streaming": streaming,
                        })
                    elif ev[0] == "rows" and self.width:
                        _, frame, y, rows, pixels = ev
                        bpp = BYTES_PER_PIXEL[self.format]
                        if len(pixels) != rows * self.width * bpp:
                            continue
                        kind = KIND_RGB565 if self.format == 1 else KIND_BGR888
                        self.clients.broadcast(rows_message(
                            kind, frame, y, rows, self.width, self.height, pixels))
            except (OSError, ValueError) as e:
                if self.stop.is_set():
                    return
                print(f"dsi-live: --cosim-tcp lost ({e}); reconnecting…", flush=True)
                self.clients.text({"type": "status", "text": "emulator link lost, reconnecting…"})
                self.stop.wait(1.0)
        # The loop only leaves when told to, or when the emulator is gone
        # for good in attach mode: say so once.
        if not self.stop.is_set():
            print("dsi-live: emulator left; stopping", flush=True)
            self.stop.set()

    def part_loop(self):
        """Poll `part <name> render` and forward its RGBA bands."""
        name = self.args.part
        warned = False
        # A fresh viewer gets the current static screen at once.
        self.redraw_part()
        while not self.stop.is_set():
            try:
                reply = self.control.command(f"part {name} render")
            except (OSError, ConnectionError) as e:
                print(f"dsi-live: control channel lost ({e}); stopping", flush=True)
                self.stop.set()
                return
            if reply == "ok":
                self.stop.wait(1 / 30)
                continue
            if not reply.startswith("ok "):
                if not warned:
                    print(f"dsi-live: part {name} render: {reply}", flush=True)
                    warned = True
                self.stop.wait(1.0)
                continue
            warned = False
            try:
                raw = bytes.fromhex(reply[3:])
            except ValueError:
                continue
            if len(raw) < 8:
                continue
            y, rows, w, h = struct.unpack("<4H", raw[:8])
            if len(raw) != 8 + rows * w * 4 or w == 0 or h == 0:
                continue
            if (w, h) != (self.width, self.height):
                self.width, self.height, self.format = w, h, 1
                self.clients.text({
                    "type": "format", "width": w, "height": h,
                    "format": 1, "streaming": True,
                })
            self.clients.broadcast(rows_message(
                KIND_RGBA, 0, y, rows, w, h, raw[8:]))
            # A band arrived: drain the next one at once.

    # -- control commands (page -> emulator) ---------------------------

    def redraw_part(self):
        if self.control is not None:
            try:
                self.control.command(f"part {self.args.part} input redraw")
            except (OSError, ConnectionError):
                pass

    def reset(self):
        if self.control is not None:
            try:
                print(f"dsi-live: reset ({self.control.command('reset')})", flush=True)
            except (OSError, ConnectionError) as e:
                print(f"dsi-live: reset failed ({e})", flush=True)

    def touch(self, kind, x, y):
        part = self.args.touch_part
        if part is None or self.control is None:
            return
        try:
            reply = self.control.command(f"part {part} input {kind}:{x},{y}")
            print(f"dsi-live: touch {kind} {x},{y} ({reply})", flush=True)
        except (OSError, ConnectionError):
            pass

    def handle_page_message(self, text):
        try:
            msg = json.loads(text)
        except (ValueError, TypeError):
            return
        cmd = msg.get("cmd")
        if cmd == "reset":
            self.reset()
        elif cmd == "redraw":
            self.redraw_part()
        elif cmd == "touch":
            self.touch(msg.get("kind", "tap"), int(msg.get("x", 0)), int(msg.get("y", 0)))

    # -- HTTP + WebSocket ----------------------------------------------

    def http_handler(self):
        viewer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_GET(self):
                if self.path in ("/", "/index.html"):
                    data = PAGE.encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                    return
                if self.path == "/ws":
                    sock = ws_handshake(self)
                    if sock is None:
                        self.send_error(400, "expected a WebSocket handshake")
                        return
                    viewer.ws_client(sock)
                    return
                self.send_error(404)

        return Handler

    def ws_client(self, sock):
        """One browser: feed it the current format, then its messages."""
        self.clients.add(sock)
        if self.width:
            try:
                ws_send(sock, json.dumps({
                    "type": "format", "width": self.width, "height": self.height,
                    "format": self.format, "streaming": True,
                }).encode(), binary=False)
            except OSError:
                pass
        self.redraw_part()
        try:
            while not self.stop.is_set():
                opcode, data = ws_recv(sock)
                if opcode is None:
                    break
                if opcode == 9:  # ping -> pong (opcode 10)
                    ws_send(sock, data, opcode=10)
                elif opcode == 1:
                    self.handle_page_message(data.decode(errors="replace"))
                elif opcode == 8:
                    break
        except OSError:
            pass
        finally:
            self.clients.drop(sock)
            try:
                sock.close()
            except OSError:
                pass

    def serve(self, port):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", port), self.http_handler())
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server

    # -- launcher ------------------------------------------------------

    def spawn_emu(self, cosim_port, control_port):
        emu = self.args.emu or shutil.which("esp-emu") or os.path.expanduser("~/.local/bin/esp-emu")
        cmd = [emu, "--chip", self.args.chip,
               "--firmware", self.args.firmware,
               "--cosim-tcp", f"127.0.0.1:{cosim_port}",
               "--control-tcp", f"127.0.0.1:{control_port}",
               "--net", "user"]
        if self.args.board:
            cmd += ["--cosim-board", self.args.board]
        cmd += self.args.emu_arg
        self.emu_cmdline = " ".join(cmd)
        print(f"dsi-live: {' '.join(cmd)}", flush=True)
        self.child = subprocess.Popen(
            cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1)
        threading.Thread(target=self.forward_logs, daemon=True).start()

    def forward_logs(self):
        """The emulator's UART/console output, straight to our stdout."""
        try:
            for line in self.child.stdout:
                print(line, end="", flush=True)
        except (OSError, ValueError):
            pass

    def wait_child(self):
        if self.child is None:
            return
        code = self.child.wait()
        if not self.stop.is_set():
            print(f"dsi-live: esp-emu exited (code {code}); stopping", flush=True)
            self.stop.set()


def split_host_port(value, default_port):
    if ":" in value:
        host, port = value.rsplit(":", 1)
        return host or "127.0.0.1", int(port)
    return "127.0.0.1", int(value) if value.isdigit() else default_port


def main():
    ap = argparse.ArgumentParser(
        description="Live viewer for a virtual MIPI-DSI display (pure stdlib).")
    ap.add_argument("--firmware", help="firmware .bin: spawn esp-emu for it (launcher mode)")
    ap.add_argument("--chip", default="esp32p4", help="chip for the spawned emulator (default esp32p4)")
    ap.add_argument("--emu", help="esp-emu binary (default: esp-emu on PATH, else ~/.local/bin/esp-emu)")
    ap.add_argument("--emu-arg", action="append", default=[], help="extra argument for the spawned esp-emu (repeatable)")
    ap.add_argument("--board", help="board JSON for the spawned emulator (--cosim-board)")
    ap.add_argument("--cosim-tcp", help="attach to an emulator's --cosim-tcp (host:port or port)")
    ap.add_argument("--control-tcp", help="attach to an emulator's --control-tcp (host:port or port)")
    ap.add_argument("--part", default="display", help="board part to poll in --control-tcp mode (default display)")
    ap.add_argument("--vc", type=int, default=0, help="DSI virtual channel (default 0)")
    ap.add_argument("--port", type=int, default=0, help="HTTP port for the live page (default: auto-picked)")
    ap.add_argument("--no-open", action="store_true", help="print the URL instead of opening a browser")
    ap.add_argument("--touch-part", help="board part to forward pointer taps to (GT911, Phase 2)")
    args = ap.parse_args()

    if not args.firmware and not args.cosim_tcp and not args.control_tcp:
        ap.error("nothing to watch: give --firmware, --cosim-tcp, or --control-tcp")

    viewer = Viewer(args)
    cosim = control = None
    if args.firmware:
        cosim_port, control_port = free_port(), free_port()
        viewer.spawn_emu(cosim_port, control_port)
        cosim, control = ("127.0.0.1", cosim_port), ("127.0.0.1", control_port)
        threading.Thread(target=viewer.wait_child, daemon=True).start()
    if args.cosim_tcp:
        cosim = split_host_port(args.cosim_tcp, 5595)
    if args.control_tcp:
        control = split_host_port(args.control_tcp, 5556)
    if control is not None:
        deadline = time.time() + 15
        while True:
            try:
                viewer.control = Control(*control)
                break
            except OSError as e:
                if time.time() >= deadline:
                    sys.exit(f"dsi-live: cannot reach --control-tcp {control[0]}:{control[1]} ({e})")
                time.sleep(0.2)

    http_port = args.port or free_port()
    server = viewer.serve(http_port)
    url = f"http://127.0.0.1:{http_port}/"
    print(f"dsi-live: live display at {url}", flush=True)
    if not args.no_open:
        webbrowser.open(url)

    threads = []
    if cosim is not None and not args.board:
        t = threading.Thread(target=viewer.cosim_loop, args=cosim, daemon=True)
        t.start()
        threads.append(t)
    elif control is not None:
        t = threading.Thread(target=viewer.part_loop, daemon=True)
        t.start()
        threads.append(t)
    if cosim is not None and control is not None and not args.firmware:
        # Both transports given in attach mode: cosim video wins; the
        # control socket stays for reset / redraw / touch.
        pass

    def shutdown(*_):
        viewer.stop.set()

    signal.signal(signal.SIGINT, shutdown)
    signal.signal(signal.SIGTERM, shutdown)
    try:
        while not viewer.stop.is_set():
            time.sleep(0.2)
    except KeyboardInterrupt:
        viewer.stop.set()
    server.shutdown()
    if viewer.child is not None and viewer.child.poll() is None:
        viewer.child.terminate()
        try:
            viewer.child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            viewer.child.kill()
    if viewer.child is not None:
        print(f"dsi-live: esp-emu stopped (was: {viewer.emu_cmdline})", flush=True)
    print("dsi-live: done", flush=True)

PAGE = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>dsi-live — virtual DSI display</title>
<style>
  html,body{margin:0;height:100%;background:#111;color:#ddd;font:14px/1.4 system-ui,sans-serif}
  #bar{display:flex;gap:8px;align-items:center;padding:8px 12px;background:#1c1c1c;border-bottom:1px solid #333;flex-wrap:wrap}
  #bar b{color:#fff}
  button{background:#2a2a2a;color:#ddd;border:1px solid #555;border-radius:4px;padding:4px 10px;cursor:pointer}
  button:hover{background:#3a3a3a}
  button.on{background:#0b5cad;color:#fff;border-color:#0b5cad}
  #status{margin-left:auto;color:#9a9a9a}
  #wrap{display:flex;justify-content:center;padding:16px;overflow:auto;height:calc(100% - 53px);box-sizing:border-box}
  canvas{background:#000;image-rendering:pixelated;touch-action:none}
  #hud{position:fixed;right:12px;bottom:12px;background:rgba(0,0,0,.75);border:1px solid #444;
       border-radius:6px;padding:8px 12px;font:12px/1.6 monospace;color:#cfcfcf;white-space:pre}
</style>
</head>
<body>
<div id="bar">
  <b>dsi-live</b>
  <span id="res">waiting for format&hellip;</span>
  <button id="fit" class="on">Fit</button>
  <button id="one">1:1</button>
  <button id="two">2&times;</button>
  <button id="shot">Screenshot (S)</button>
  <button id="reset">Reset (R)</button>
  <button id="redraw">Redraw</button>
  <button id="hudbtn">HUD</button>
  <span id="status">connecting&hellip;</span>
</div>
<div id="wrap"><canvas id="screen" width="1280" height="800"></canvas></div>
<div id="hud"></div>
<script>
const canvas = document.getElementById('screen');
const ctx = canvas.getContext('2d');
const res = document.getElementById('res');
const statusEl = document.getElementById('status');
const hudEl = document.getElementById('hud');
let W = 1280, H = 800, img = null, buf32 = null;
let zoom = 'fit', hudOn = true;
let lastFrame = -1, frames = 0, bands = 0, bytesIn = 0, rowsPainted = 0;
let winFrames = 0, winBands = 0, winBytes = 0, winRows = 0;

// 65,536-entry RGB565 -> ABGR lookup table, built once (<1 ms).
const LUT = new Uint32Array(65536);
for (let v = 0; v < 65536; v++) {
  const r = (v >> 11) & 31, g = (v >> 5) & 63, b = v & 31;
  LUT[v] = (255 << 24) | (((b << 3) | (b >> 2)) << 16) | (((g << 2) | (g >> 4)) << 8) | ((r << 3) | (r >> 2));
}

function setFormat(w, h) {
  if (w === W && h === H && img) return;
  W = w; H = h;
  canvas.width = w; canvas.height = h;
  img = ctx.createImageData(w, h);
  buf32 = new Uint32Array(img.data.buffer);
  res.textContent = w + 'x' + h;
  applyZoom();
}

function applyZoom() {
  canvas.style.width = zoom === 'fit' ? 'min(100%, ' + W + 'px)' : (zoom === 'one' ? W + 'px' : (2 * W) + 'px');
  canvas.style.height = 'auto';
  for (const [id, z] of [['fit', 'fit'], ['one', 'one'], ['two', 'two']])
    document.getElementById(id).classList.toggle('on', zoom === z);
}

function paintRows(kind, frame, y, rows, w, h, data) {
  if (w !== W || h !== H) setFormat(w, h);
  if (frame !== 0 && frame !== lastFrame) { lastFrame = frame; frames++; winFrames++; }
  bands++; winBands++; bytesIn += data.byteLength; winBytes += data.byteLength;
  rowsPainted += rows; winRows += rows;
  if (kind === 2) { // RGBA band from the part: copy straight in.
    img.data.set(new Uint8Array(data, 21, rows * w * 4), y * w * 4);
  } else if (kind === 0) { // RGB565
    const px = new Uint16Array(data, 21, rows * w);
    for (let r = 0; r < rows; r++)
      for (let x = 0; x < w; x++)
        buf32[(y + r) * W + x] = LUT[px[r * w + x]];
  } else { // BGR888: wire bytes are blue, green, red.
    const px = new Uint8Array(data, 21, rows * w * 3);
    for (let r = 0; r < rows; r++)
      for (let x = 0; x < w; x++) {
        const i = (r * w + x) * 3;
        buf32[(y + r) * W + x] = (255 << 24) | (px[i] << 16) | (px[i + 1] << 8) | px[i + 2];
      }
  }
  ctx.putImageData(img, 0, 0, 0, y, w, rows);
}

let ws = null, reconnectTimer = null;
function connect() {
  statusEl.textContent = 'connecting…';
  ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws');
  ws.binaryType = 'arraybuffer';
  ws.onopen = () => { statusEl.textContent = 'live'; ws.send(JSON.stringify({cmd: 'redraw'})); };
  ws.onclose = () => {
    statusEl.textContent = 'reconnecting…';
    clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(connect, 1000);
  };
  ws.onmessage = (ev) => {
    if (typeof ev.data === 'string') {
      const msg = JSON.parse(ev.data);
      if (msg.type === 'format') setFormat(msg.width, msg.height);
      else if (msg.type === 'status') statusEl.textContent = msg.text;
      return;
    }
    const d = new DataView(ev.data);
    const kind = d.getUint8(0);
    const frame = d.getUint32(1, true);
    const y = d.getUint32(5, true);
    const rows = d.getUint32(9, true);
    const w = d.getUint32(13, true);
    const h = d.getUint32(17, true);
    paintRows(kind, frame, y, rows, w, h, ev.data);
  };
}
connect();

setInterval(() => {
  if (!hudOn) { hudEl.style.display = 'none'; return; }
  hudEl.style.display = 'block';
  const fps = winFrames || winBands; // distinct frames (cosim) or bands (part poll)
  hudEl.textContent =
    W + 'x' + H + '  ' + fps + ' fps\n' +
    'bands ' + winBands + '  rows ' + winRows + '  paint ' + Math.round(100 * winRows / H) + '%/s\n' +
    (winBytes / 1024).toFixed(0) + ' KB/s  frames ' + frames;
  winFrames = winBands = winBytes = winRows = 0;
}, 500);

function screenshot() {
  canvas.toBlob((blob) => {
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = 'dsi-' + new Date().toISOString().replace(/[:.]/g, '-') + '.png';
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  });
}
document.getElementById('shot').onclick = screenshot;
document.getElementById('reset').onclick = () => ws && ws.send(JSON.stringify({cmd: 'reset'}));
document.getElementById('redraw').onclick = () => ws && ws.send(JSON.stringify({cmd: 'redraw'}));
document.getElementById('hudbtn').onclick = () => { hudOn = !hudOn; };
document.getElementById('fit').onclick = () => { zoom = 'fit'; applyZoom(); };
document.getElementById('one').onclick = () => { zoom = 'one'; applyZoom(); };
document.getElementById('two').onclick = () => { zoom = 'two'; applyZoom(); };
document.addEventListener('keydown', (e) => {
  if (e.key === 's' || e.key === 'S') screenshot();
  if (e.key === 'r' || e.key === 'R') ws && ws.send(JSON.stringify({cmd: 'reset'}));
});

// Pointer capture for Phase 2 touch: map CSS pixels back to panel pixels.
function panelPoint(e) {
  const r = canvas.getBoundingClientRect();
  return {
    x: Math.max(0, Math.min(W - 1, Math.round((e.clientX - r.left) * W / r.width))),
    y: Math.max(0, Math.min(H - 1, Math.round((e.clientY - r.top) * H / r.height))),
  };
}
let pointerDown = false;
canvas.addEventListener('pointerdown', (e) => {
  pointerDown = true;
  const p = panelPoint(e);
  ws && ws.send(JSON.stringify({cmd: 'touch', kind: 'down', x: p.x, y: p.y}));
});
canvas.addEventListener('pointermove', (e) => {
  if (!pointerDown) return;
  const p = panelPoint(e);
  ws && ws.send(JSON.stringify({cmd: 'touch', kind: 'move', x: p.x, y: p.y}));
});
canvas.addEventListener('pointerup', (e) => {
  pointerDown = false;
  const p = panelPoint(e);
  ws && ws.send(JSON.stringify({cmd: 'touch', kind: 'up', x: p.x, y: p.y}));
});
applyZoom();
</script>
</body>
</html>
"""


if __name__ == "__main__":
    main()
