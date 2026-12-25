#!/usr/bin/env python3
"""Headless Sway interactive UI performance benchmark for Zinc.

Zero-dependency Python 3 script targeting Linux headless Sway sessions. It drives
real compositor input via Wayland virtual pointer + virtual keyboard protocols
(pure stdlib wire-protocol client; optional ``sway-tools`` fallback using
``swaymsg`` + ``wlrctl``/``wtype``), measures process CPU time including **exited**
worker threads via ``clock_gettime_ns((~pid << 3) | 2)`` (Linux
``MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED)``), breaks down surviving thread
runtime/wait from ``/proc/<pid>/task/<tid>/schedstat``, and verifies visual
updates using ``grim`` SHA-256 pixel hashes.

Usage
-----
Attach to an already-running Zinc process inside a headless Sway session::

    python3 gpui-rs/scripts/ui_perf_bench.py \\
        --pid "$(pgrep -n zinc-gpui)" \\
        --actions idle hover scroll click:search_box type:dopamine:8 press:Escape held:Down:1.0 \\
        --window-size 1600x1000 \\
        --json-out /tmp/zinc-ui-perf.json

Compare two binaries with alternating fresh launches inside an isolated headless
Sway compositor (copying ``--db`` to a throwaway temp path on every run)::

    python3 gpui-rs/scripts/ui_perf_bench.py \\
        --compare ./zinc-gpui-before ./zinc-gpui-after \\
        --db /tmp/fixture-12k.sqlite \\
        --runs 5 \\
        --actions idle hover scroll click:search_box type:dopamine:8 press:Escape \\
        --window-size 1600x1000 \\
        --json-out /tmp/zinc-ui-compare.json

Action Syntax
-------------
- ``idle`` or ``idle:<seconds>`` (default ``2.0``)
- ``hover`` or ``hover:<steps>:<step_ms>`` (sweeps pointer across item list)
- ``scroll`` or ``scroll:<steps>:<delta>:<step_ms>`` (vertical wheel over item list)
- ``click`` (clicks ``list_start``) or ``click:<named_region>`` or ``click:<x>,<y>``
- ``press`` (default ``Down``) or ``press:<key>`` (supports ``ctrl+f``, ``shift+Tab``, etc.)
- ``held`` (default ``Down:1.0``) or ``held:<key>:<seconds>``
- ``type:<word>:<rate>`` (types ``<word>`` at ``<rate>`` characters per second)

Coordinate Overrides (``--coords``)
-----------------------------------
Pass either a JSON file path or an inline JSON object overriding any default
coordinate/region for the reference ``1600x1000`` layout (automatically scaled
when ``--window-size`` differs)::

    {
      "search_box": [920, 72],
      "list_start": [640, 220],
      "list_end": [640, 860],
      "sidebar_first_collection": [140, 210],
      "item_pane": [1340, 400],
      "tab_bar": [420, 24],
      "window_center": [800, 500]
    }

Safety Notes
------------
- ``--compare`` NEVER passes ``--db`` directly to a binary. Every run copies the
  database to a fresh temporary directory and removes it afterwards.
- Paths whose basename matches ``library.sqlite`` (case-insensitive) without a
  safety marker (``temp``, ``scratch``, or ``copy``) in the path are refused.
- If a sibling ``storage/`` folder exists next to ``--db``, it is symlinked
  read-only into the throwaway directory so PDF fixtures stay fast without
  duplicating hundreds of megabytes per run.
"""

from __future__ import annotations

import argparse
import array
import ctypes
import hashlib
import json
import os
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

# ---------------------------------------------------------------------------
# Default Layout Coordinates (1600x1000 reference, scaled by --window-size)
# ---------------------------------------------------------------------------

REF_WIDTH = 1600
REF_HEIGHT = 1000

DEFAULT_COORDS: dict[str, tuple[int, int]] = {
    "window_center": (800, 500),
    "sidebar_first_collection": (140, 210),
    "list_start": (640, 220),
    "list_end": (640, 860),
    "search_box": (920, 72),
    "item_pane": (1340, 400),
    "tab_bar": (420, 24),
}

DEFAULT_ACTIONS = [
    "idle",
    "hover",
    "scroll",
    "click:search_box",
    "type:dopamine:8",
    "press:Escape",
    "held:Down:1.0",
]

# Linux evdev keycodes (XKB keycodes = evdev + 8).
EVDEV_KEYS: dict[str, int] = {
    "Escape": 1,
    "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9, "9": 10, "0": 11,
    "-": 12, "=": 13, "BackSpace": 14, "Tab": 15,
    "q": 16, "w": 17, "e": 18, "r": 19, "t": 20, "y": 21, "u": 22, "i": 23, "o": 24, "p": 25,
    "[": 26, "]": 27, "Return": 28, "Control_L": 29,
    "a": 30, "s": 31, "d": 32, "f": 33, "g": 34, "h": 35, "j": 36, "k": 37, "l": 38,
    ";": 39, "'": 40, "`": 41, "Shift_L": 42, "\\": 43,
    "z": 44, "x": 45, "c": 46, "v": 47, "b": 48, "n": 49, "m": 50,
    ",": 51, ".": 52, "/": 53, "Alt_L": 56, " ": 57,
    "Home": 102, "Up": 103, "Page_Up": 104,
    "Left": 105, "Right": 106,
    "End": 107, "Down": 108, "Page_Down": 109,
    "Delete": 111, "Super_L": 125,
}

SHIFTED_CHARS: dict[str, str] = {
    "!": "1", "@": "2", "#": "3", "$": "4", "%": "5",
    "^": "6", "&": "7", "*": "8", "(": "9", ")": "0",
    "_": "-", "+": "=", "{": "[", "}": "]", "|": "\\",
    ":": ";", '"': "'", "~": "`", "<": ",", ">": ".", "?": "/",
}

KEY_ALIASES: dict[str, str] = {
    "esc": "Escape",
    "escape": "Escape",
    "enter": "Return",
    "return": "Return",
    "bs": "BackSpace",
    "backspace": "BackSpace",
    "tab": "Tab",
    "space": " ",
    "del": "Delete",
    "delete": "Delete",
    "up": "Up",
    "down": "Down",
    "left": "Left",
    "right": "Right",
    "home": "Home",
    "end": "End",
    "pgup": "Page_Up",
    "pageup": "Page_Up",
    "page_up": "Page_Up",
    "pgdn": "Page_Down",
    "pagedown": "Page_Down",
    "page_down": "Page_Down",
    "ctrl": "Control_L",
    "control": "Control_L",
    "shift": "Shift_L",
    "alt": "Alt_L",
    "super": "Super_L",
    "meta": "Super_L",
}

BTN_LEFT = 0x110  # 272


def _build_minimal_xkb_keymap() -> bytes:
    """Return a minimal US XKB v1 keymap covering EVDEV_KEYS (xkb_code = evdev + 8)."""
    xkb_keycodes = [
        ("ESC", 1), ("AE01", 2), ("AE02", 3), ("AE03", 4), ("AE04", 5),
        ("AE05", 6), ("AE06", 7), ("AE07", 8), ("AE08", 9), ("AE09", 10),
        ("AE10", 11), ("AE11", 12), ("AE12", 13), ("BKSP", 14), ("TAB", 15),
        ("AD01", 16), ("AD02", 17), ("AD03", 18), ("AD04", 19), ("AD05", 20),
        ("AD06", 21), ("AD07", 22), ("AD08", 23), ("AD09", 24), ("AD10", 25),
        ("AD11", 26), ("AD12", 27), ("RTRN", 28), ("LCTL", 29),
        ("AC01", 30), ("AC02", 31), ("AC03", 32), ("AC04", 33), ("AC05", 34),
        ("AC06", 35), ("AC07", 36), ("AC08", 37), ("AC09", 38), ("AC10", 39),
        ("AC11", 40), ("TLDE", 41), ("LFSH", 42), ("BKSL", 43),
        ("AB01", 44), ("AB02", 45), ("AB03", 46), ("AB04", 47), ("AB05", 48),
        ("AB06", 49), ("AB07", 50), ("AB08", 51), ("AB09", 52), ("AB10", 53),
        ("LALT", 56), ("SPCE", 57),
        ("HOME", 102), ("UP", 103), ("PGUP", 104), ("LEFT", 105),
        ("RGHT", 106), ("END", 107), ("DOWN", 108), ("PGDN", 109),
        ("DELE", 111), ("LWIN", 125),
    ]
    kc_lines = "\n".join(f"  <{name}> = {evdev + 8};" for name, evdev in xkb_keycodes)
    symbols = [
        ("ESC", "[ Escape ]"),
        ("AE01", "[ 1, exclam ]"), ("AE02", "[ 2, at ]"), ("AE03", "[ 3, numbersign ]"),
        ("AE04", "[ 4, dollar ]"), ("AE05", "[ 5, percent ]"), ("AE06", "[ 6, asciicircum ]"),
        ("AE07", "[ 7, ampersand ]"), ("AE08", "[ 8, asterisk ]"), ("AE09", "[ 9, parenleft ]"),
        ("AE10", "[ 0, parenright ]"), ("AE11", "[ minus, underscore ]"),
        ("AE12", "[ equal, plus ]"), ("BKSP", "[ BackSpace ]"), ("TAB", "[ Tab, ISO_Left_Tab ]"),
        ("AD01", "[ q, Q ]"), ("AD02", "[ w, W ]"), ("AD03", "[ e, E ]"), ("AD04", "[ r, R ]"),
        ("AD05", "[ t, T ]"), ("AD06", "[ y, Y ]"), ("AD07", "[ u, U ]"), ("AD08", "[ i, I ]"),
        ("AD09", "[ o, O ]"), ("AD10", "[ p, P ]"), ("AD11", "[ bracketleft, braceleft ]"),
        ("AD12", "[ bracketright, braceright ]"), ("RTRN", "[ Return ]"),
        ("LCTL", "[ Control_L ]"),
        ("AC01", "[ a, A ]"), ("AC02", "[ s, S ]"), ("AC03", "[ d, D ]"), ("AC04", "[ f, F ]"),
        ("AC05", "[ g, G ]"), ("AC06", "[ h, H ]"), ("AC07", "[ j, J ]"), ("AC08", "[ k, K ]"),
        ("AC09", "[ l, L ]"), ("AC10", "[ semicolon, colon ]"), ("AC11", "[ apostrophe, quotedbl ]"),
        ("TLDE", "[ grave, asciitilde ]"), ("LFSH", "[ Shift_L ]"), ("BKSL", "[ backslash, bar ]"),
        ("AB01", "[ z, Z ]"), ("AB02", "[ x, X ]"), ("AB03", "[ c, C ]"), ("AB04", "[ v, V ]"),
        ("AB05", "[ b, B ]"), ("AB06", "[ n, N ]"), ("AB07", "[ m, M ]"),
        ("AB08", "[ comma, less ]"), ("AB09", "[ period, greater ]"), ("AB10", "[ slash, question ]"),
        ("LALT", "[ Alt_L ]"), ("SPCE", "[ space ]"),
        ("HOME", "[ Home ]"), ("UP", "[ Up ]"), ("PGUP", "[ Prior ]"), ("LEFT", "[ Left ]"),
        ("RGHT", "[ Right ]"), ("END", "[ End ]"), ("DOWN", "[ Down ]"), ("PGDN", "[ Next ]"),
        ("DELE", "[ Delete ]"), ("LWIN", "[ Super_L ]"),
    ]
    sym_lines = "\n".join(f"  key <{name}> {{ {body} }};" for name, body in symbols)
    keymap = (
        "xkb_keymap {\n"
        "xkb_keycodes \"minimal\" {\n"
        "  minimum = 8;\n"
        "  maximum = 255;\n"
        f"{kc_lines}\n"
        "};\n"
        "xkb_types \"minimal\" {\n"
        "  type \"ONE_LEVEL\" { modifiers = none; map[none] = Level1; level_name[Level1] = \"Any\"; };\n"
        "  type \"TWO_LEVEL\" { modifiers = Shift; map[Shift] = Level2; level_name[Level1] = \"Base\"; level_name[Level2] = \"Shift\"; };\n"
        "};\n"
        "xkb_compatibility \"minimal\" { interpret Any { action = NoAction(); }; };\n"
        "xkb_symbols \"minimal\" {\n"
        f"{sym_lines}\n"
        "  modifier_map Shift { <LFSH> };\n"
        "  modifier_map Control { <LCTL> };\n"
        "  modifier_map Mod1 { <LALT> };\n"
        "  modifier_map Mod4 { <LWIN> };\n"
        "};\n"
        "};\n\0"
    )
    return keymap.encode("ascii")


# ---------------------------------------------------------------------------
# Pure-Python Wayland Virtual Pointer + Keyboard Client
# ---------------------------------------------------------------------------

def _wl_pack_str(s: str) -> bytes:
    raw = s.encode("utf-8") + b"\x00"
    pad = (-len(raw)) % 4
    return struct.pack("=I", len(raw)) + raw + (b"\x00" * pad)


def _wl_fixed(v: float) -> int:
    return int(round(v * 256.0))


def _wl_msg(obj_id: int, opcode: int, payload: bytes = b"") -> bytes:
    size = 8 + len(payload)
    return struct.pack("=II", obj_id, (size << 16) | opcode) + payload


class WaylandVirtualInput:
    """Minimal pure-stdlib Wayland client speaking wlr-virtual-pointer and virtual-keyboard."""

    WL_DISPLAY = 1

    def __init__(self, width: int, height: int, wayland_display: str | None = None) -> None:
        self.width = max(1, width)
        self.height = max(1, height)
        self._next_id = 2
        self._rx = bytearray()
        self._globals: dict[str, tuple[int, int]] = {}
        self._pending_callbacks: set[int] = set()
        self._done_callbacks: set[int] = set()
        self._keymap_fd: int | None = None
        self._mods_depressed = 0

        disp = wayland_display or os.environ.get("WAYLAND_DISPLAY")
        if not disp:
            raise RuntimeError("WAYLAND_DISPLAY is not set")
        if os.path.isabs(disp):
            sock_path = disp
        else:
            runtime_dir = os.environ.get("XDG_RUNTIME_DIR")
            if not runtime_dir:
                raise RuntimeError("XDG_RUNTIME_DIR is not set for relative WAYLAND_DISPLAY")
            sock_path = os.path.join(runtime_dir, disp)

        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5.0)
        self.sock.connect(sock_path)

        # Bind globals
        self.registry_id = self._alloc_id()
        self._send(_wl_msg(self.WL_DISPLAY, 1, struct.pack("=I", self.registry_id)))
        self.roundtrip()

        if "zwlr_virtual_pointer_manager_v1" not in self._globals:
            self.close()
            raise RuntimeError("compositor does not expose zwlr_virtual_pointer_manager_v1")
        if "zwp_virtual_keyboard_manager_v1" not in self._globals:
            self.close()
            raise RuntimeError("compositor does not expose zwp_virtual_keyboard_manager_v1")
        if "wl_seat" not in self._globals:
            self.close()
            raise RuntimeError("compositor does not expose wl_seat")

        seat_name, seat_ver = self._globals["wl_seat"]
        self.seat_id = self._bind(seat_name, "wl_seat", min(seat_ver, 1))

        pm_name, pm_ver = self._globals["zwlr_virtual_pointer_manager_v1"]
        self.ptr_mgr_id = self._bind(
            pm_name, "zwlr_virtual_pointer_manager_v1", min(pm_ver, 1)
        )
        km_name, km_ver = self._globals["zwp_virtual_keyboard_manager_v1"]
        self.kbd_mgr_id = self._bind(
            km_name, "zwp_virtual_keyboard_manager_v1", min(km_ver, 1)
        )

        # Create virtual pointer (null seat binds compositor default seat).
        self.ptr_id = self._alloc_id()
        self._send(_wl_msg(self.ptr_mgr_id, 0, struct.pack("=II", 0, self.ptr_id)))

        # Create virtual keyboard + upload minimal XKB keymap.
        self.kbd_id = self._alloc_id()
        self._send(_wl_msg(self.kbd_mgr_id, 0, struct.pack("=II", self.seat_id, self.kbd_id)))
        self._upload_keymap(_build_minimal_xkb_keymap())
        self.roundtrip()

    def _alloc_id(self) -> int:
        oid = self._next_id
        self._next_id += 1
        return oid

    def _bind(self, name: int, interface: str, version: int) -> int:
        oid = self._alloc_id()
        payload = struct.pack("=I", name) + _wl_pack_str(interface) + struct.pack("=II", version, oid)
        self._send(_wl_msg(self.registry_id, 0, payload))
        return oid

    def _send(self, data: bytes) -> None:
        self.sock.sendall(data)

    def _upload_keymap(self, keymap: bytes) -> None:
        if hasattr(os, "memfd_create"):
            fd = os.memfd_create("zinc-perf-xkb", 0)
            os.write(fd, keymap)
            os.lseek(fd, 0, os.SEEK_SET)
        else:
            tmp = tempfile.TemporaryFile()
            tmp.write(keymap)
            tmp.flush()
            tmp.seek(0)
            fd = os.dup(tmp.fileno())
            tmp.close()
        self._keymap_fd = fd
        # zwp_virtual_keyboard_v1.keymap(format=1 [XKB_V1], fd, size)
        msg = _wl_msg(self.kbd_id, 0, struct.pack("=II", 1, len(keymap)))
        fds = array.array("i", [fd])
        self.sock.sendmsg([msg], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, fds.tobytes())])

    def _read_events(self) -> None:
        chunk = self.sock.recv(8192)
        if not chunk:
            raise RuntimeError("Wayland socket closed unexpectedly")
        self._rx.extend(chunk)
        while len(self._rx) >= 8:
            obj_id, size_op = struct.unpack_from("=II", self._rx, 0)
            size = size_op >> 16
            opcode = size_op & 0xFFFF
            if size < 8:
                raise RuntimeError(f"invalid Wayland message size {size}")
            if len(self._rx) < size:
                break
            body = bytes(self._rx[8:size])
            del self._rx[:size]
            self._handle_event(obj_id, opcode, body)

    def _handle_event(self, obj_id: int, opcode: int, body: bytes) -> None:
        if obj_id == self.WL_DISPLAY and opcode == 0:
            err_obj, err_code = struct.unpack_from("=II", body, 0)
            str_len = struct.unpack_from("=I", body, 8)[0]
            msg = body[12 : 12 + max(0, str_len - 1)].decode("utf-8", errors="replace")
            raise RuntimeError(f"Wayland protocol error on object {err_obj} (code {err_code}): {msg}")
        if obj_id == self.registry_id and opcode == 0:
            name = struct.unpack_from("=I", body, 0)[0]
            str_len = struct.unpack_from("=I", body, 4)[0]
            iface = body[8 : 8 + max(0, str_len - 1)].decode("utf-8", errors="replace")
            padded = str_len + ((-str_len) % 4)
            ver = struct.unpack_from("=I", body, 8 + padded)[0]
            self._globals[iface] = (name, ver)
        elif opcode == 0 and obj_id in self._pending_callbacks:
            # wl_callback.done
            self._pending_callbacks.discard(obj_id)
            self._done_callbacks.add(obj_id)

    def roundtrip(self) -> None:
        cb = self._alloc_id()
        self._pending_callbacks.add(cb)
        self._send(_wl_msg(self.WL_DISPLAY, 0, struct.pack("=I", cb)))
        while cb not in self._done_callbacks:
            self._read_events()
        self._done_callbacks.discard(cb)

    @staticmethod
    def _ts_ms() -> int:
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def move_abs(self, x: int, y: int) -> None:
        cx = max(0, min(self.width - 1, int(x)))
        cy = max(0, min(self.height - 1, int(y)))
        self._send(
            _wl_msg(
                self.ptr_id,
                1,
                struct.pack("=IIIII", self._ts_ms(), cx, cy, self.width, self.height),
            )
            + _wl_msg(self.ptr_id, 4)
        )

    def click(self, x: int, y: int, button: int = BTN_LEFT) -> None:
        self.move_abs(x, y)
        ts = self._ts_ms()
        self._send(
            _wl_msg(self.ptr_id, 2, struct.pack("=III", ts, button, 1))
            + _wl_msg(self.ptr_id, 4)
        )
        time.sleep(0.025)
        ts2 = self._ts_ms()
        self._send(
            _wl_msg(self.ptr_id, 2, struct.pack("=III", ts2, button, 0))
            + _wl_msg(self.ptr_id, 4)
        )

    def scroll_vertical(self, delta: float, discrete: int) -> None:
        ts = self._ts_ms()
        self._send(
            _wl_msg(self.ptr_id, 5, struct.pack("=I", 0))  # axis_source = wheel
            + _wl_msg(self.ptr_id, 7, struct.pack("=IIii", ts, 0, _wl_fixed(delta), discrete))
            + _wl_msg(self.ptr_id, 4)
        )

    def _set_modifiers(self, depressed: int) -> None:
        if depressed != self._mods_depressed:
            self._mods_depressed = depressed
            self._send(_wl_msg(self.kbd_id, 2, struct.pack("=IIII", depressed, 0, 0, 0)))

    def key_event(self, evdev_code: int, pressed: bool) -> None:
        self._send(
            _wl_msg(self.kbd_id, 1, struct.pack("=III", self._ts_ms(), evdev_code, 1 if pressed else 0))
        )

    def press_combo(self, combo: str, hold_s: float = 0.0) -> None:
        parts = [p.strip() for p in combo.split("+") if p.strip()]
        if not parts:
            raise ValueError(f"empty key specification: {combo!r}")
        mods: list[int] = []
        mod_mask = 0
        key_name = parts[-1]
        for m in parts[:-1]:
            canon = KEY_ALIASES.get(m.lower(), m)
            if canon == "Shift_L":
                mod_mask |= 1
            elif canon == "Control_L":
                mod_mask |= 4
            elif canon == "Alt_L":
                mod_mask |= 8
            elif canon == "Super_L":
                mod_mask |= 64
            if canon in EVDEV_KEYS:
                mods.append(EVDEV_KEYS[canon])
        canon_key = KEY_ALIASES.get(key_name.lower(), key_name)
        need_shift = False
        if canon_key not in EVDEV_KEYS and len(canon_key) == 1:
            if canon_key in SHIFTED_CHARS:
                canon_key = SHIFTED_CHARS[canon_key]
                need_shift = True
            elif canon_key.isupper():
                canon_key = canon_key.lower()
                need_shift = True
        if canon_key not in EVDEV_KEYS:
            raise ValueError(f"unsupported key {key_name!r} in combo {combo!r}")
        evdev = EVDEV_KEYS[canon_key]
        if need_shift:
            mod_mask |= 1
            mods.append(EVDEV_KEYS["Shift_L"])

        for mc in mods:
            self.key_event(mc, True)
        if mod_mask:
            self._set_modifiers(mod_mask)
        self.key_event(evdev, True)
        if hold_s > 0:
            time.sleep(hold_s)
        self.key_event(evdev, False)
        if mod_mask:
            self._set_modifiers(0)
        for mc in reversed(mods):
            self.key_event(mc, False)

    def type_text(self, text: str, chars_per_sec: float) -> None:
        interval = 1.0 / max(0.5, chars_per_sec)
        for i, ch in enumerate(text):
            if i > 0:
                time.sleep(interval)
            if ch in SHIFTED_CHARS:
                self.press_combo(f"shift+{SHIFTED_CHARS[ch]}")
            elif ch.isupper():
                self.press_combo(f"shift+{ch.lower()}")
            elif ch == " ":
                self.press_combo("space")
            else:
                self.press_combo(ch)

    def flush(self) -> None:
        self.roundtrip()

    def close(self) -> None:
        for obj_id, op in ((getattr(self, "ptr_id", 0), 8), (getattr(self, "kbd_id", 0), 3)):
            if obj_id:
                try:
                    self._send(_wl_msg(obj_id, op))
                except OSError:
                    pass
        if self._keymap_fd is not None:
            try:
                os.close(self._keymap_fd)
            except OSError:
                pass
            self._keymap_fd = None
        try:
            self.sock.close()
        except OSError:
            pass


class SwayToolsInput:
    """Fallback input driver using swaymsg + wlrctl/wtype when virtual protocols are unavailable."""

    def __init__(self, width: int, height: int) -> None:
        self.width = width
        self.height = height
        self._has_swaymsg = shutil.which("swaymsg") is not None
        self._has_wlrctl = shutil.which("wlrctl") is not None
        self._has_wtype = shutil.which("wtype") is not None
        if not self._has_swaymsg:
            raise RuntimeError("sway-tools backend requires swaymsg on PATH")

    def move_abs(self, x: int, y: int) -> None:
        subprocess.run(
            ["swaymsg", "-q", "seat", "-", "cursor", "set", str(int(x)), str(int(y))],
            check=True,
        )

    def click(self, x: int, y: int) -> None:
        self.move_abs(x, y)
        subprocess.run(["swaymsg", "-q", "seat", "-", "cursor", "press", "button1"], check=True)
        time.sleep(0.025)
        subprocess.run(["swaymsg", "-q", "seat", "-", "cursor", "release", "button1"], check=True)

    def scroll_vertical(self, delta: float, discrete: int) -> None:
        if self._has_wlrctl:
            subprocess.run(
                ["wlrctl", "pointer", "scroll", str(int(round(delta)))],
                check=True,
            )
        else:
            key = "Down" if discrete >= 0 else "Up"
            for _ in range(max(1, abs(discrete))):
                self.press_combo(key)

    def press_combo(self, combo: str, hold_s: float = 0.0) -> None:
        if self._has_wtype:
            parts = [p.strip() for p in combo.split("+") if p.strip()]
            cmd = ["wtype"]
            for m in parts[:-1]:
                cmd.extend(["-M", KEY_ALIASES.get(m.lower(), m)])
            cmd.extend(["-k", KEY_ALIASES.get(parts[-1].lower(), parts[-1])])
            if hold_s > 0:
                cmd.extend(["-s", str(int(hold_s * 1000))])
            for m in reversed(parts[:-1]):
                cmd.extend(["-m", KEY_ALIASES.get(m.lower(), m)])
            subprocess.run(cmd, check=True)
        elif self._has_wlrctl:
            subprocess.run(["wlrctl", "keyboard", "type", combo], check=True)
        else:
            raise RuntimeError("sway-tools backend requires wtype or wlrctl for keyboard events")

    def type_text(self, text: str, chars_per_sec: float) -> None:
        interval = 1.0 / max(0.5, chars_per_sec)
        for i, ch in enumerate(text):
            if i > 0:
                time.sleep(interval)
            if self._has_wtype:
                subprocess.run(["wtype", ch], check=True)
            elif self._has_wlrctl:
                subprocess.run(["wlrctl", "keyboard", "type", ch], check=True)
            else:
                raise RuntimeError("sway-tools backend requires wtype or wlrctl for typing")

    def flush(self) -> None:
        pass

    def close(self) -> None:
        pass


def open_input_backend(
    backend: str, width: int, height: int
) -> WaylandVirtualInput | SwayToolsInput:
    if backend == "wayland":
        return WaylandVirtualInput(width, height)
    if backend == "sway-tools":
        return SwayToolsInput(width, height)
    try:
        return WaylandVirtualInput(width, height)
    except Exception as exc:
        print(
            f"[ui_perf_bench] Wayland virtual input unavailable ({exc}); falling back to sway-tools",
            file=sys.stderr,
        )
        return SwayToolsInput(width, height)


# ---------------------------------------------------------------------------
# Process CPU / Schedstat / Grim Pixel-Hash Samplers
# ---------------------------------------------------------------------------

def process_sched_clock_id(pid: int) -> int:
    """Linux ``MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED)`` = ``(~pid << 3) | 2``."""
    return ctypes.c_int32((~pid << 3) | 2).value


def read_process_cpu_ns(pid: int) -> int | None:
    """Read process-wide sched CPU time including exited worker threads."""
    if not hasattr(time, "clock_gettime_ns"):
        return None
    clk_id = process_sched_clock_id(pid)
    try:
        return time.clock_gettime_ns(clk_id)
    except OSError:
        return None


@dataclass
class ThreadSample:
    tid: int
    comm: str
    run_ns: int
    wait_ns: int
    timeslices: int


def read_schedstat(pid: int) -> dict[int, ThreadSample]:
    """Read ``/proc/<pid>/task/<tid>/schedstat`` for all currently live threads."""
    out: dict[int, ThreadSample] = {}
    task_dir = Path(f"/proc/{pid}/task")
    try:
        entries = list(task_dir.iterdir())
    except OSError:
        return out
    for entry in entries:
        if not entry.name.isdigit():
            continue
        tid = int(entry.name)
        try:
            parts = (entry / "schedstat").read_text(encoding="ascii").strip().split()
            if len(parts) < 3:
                continue
            run_ns, wait_ns, slices = int(parts[0]), int(parts[1]), int(parts[2])
        except OSError:
            # Worker thread exited between iterdir() and read_text().
            continue
        try:
            comm = (entry / "comm").read_text(encoding="utf-8", errors="replace").strip()
        except OSError:
            comm = "?"
        out[tid] = ThreadSample(tid=tid, comm=comm, run_ns=run_ns, wait_ns=wait_ns, timeslices=slices)
    return out


def read_rss_mb(pid: int) -> float | None:
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="ascii").splitlines():
            if line.startswith("VmRSS:"):
                kb = int(line.split()[1])
                return round(kb / 1024.0, 2)
    except (OSError, ValueError, IndexError):
        return None
    return None


def capture_grim_hash(output_name: str | None = None) -> str | None:
    """Capture frame via ``grim`` and return SHA-256 hex digest of pixels."""
    if shutil.which("grim") is None:
        return None
    base = ["grim"]
    if output_name:
        base.extend(["-o", output_name])
    for extra in (["-t", "ppm", "-"], ["-"]):
        try:
            proc = subprocess.run(
                base + extra,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                check=False,
                timeout=10,
            )
            if proc.returncode == 0 and proc.stdout:
                return hashlib.sha256(proc.stdout).hexdigest()
        except (OSError, subprocess.SubprocessError):
            return None
    return None


# ---------------------------------------------------------------------------
# Coordinate Resolution & Action Execution
# ---------------------------------------------------------------------------

def parse_window_size(raw: str) -> tuple[int, int]:
    parts = raw.lower().split("x")
    if len(parts) != 2:
        raise argparse.ArgumentTypeError(f"invalid --window-size {raw!r}; expected WxH")
    try:
        w, h = int(parts[0]), int(parts[1])
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"invalid --window-size {raw!r}; expected WxH") from exc
    if w < 100 or h < 100:
        raise argparse.ArgumentTypeError("--window-size dimensions must be >= 100")
    return w, h


def load_coords(override: str | None, width: int, height: int) -> dict[str, tuple[int, int]]:
    sx = width / REF_WIDTH
    sy = height / REF_HEIGHT
    coords = {k: (int(round(x * sx)), int(round(y * sy))) for k, (x, y) in DEFAULT_COORDS.items()}
    if not override:
        return coords
    p = Path(override)
    raw = p.read_text(encoding="utf-8") if p.is_file() else override
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError("--coords must be a JSON object mapping region names to [x, y]")
    for k, v in data.items():
        if not (isinstance(v, list) and len(v) == 2):
            raise ValueError(f"--coords[{k!r}] must be [x, y]")
        coords[str(k)] = (int(v[0]), int(v[1]))
    return coords


def resolve_point(target: str | None, coords: dict[str, tuple[int, int]]) -> tuple[int, int]:
    if not target:
        return coords["list_start"]
    if target in coords:
        return coords[target]
    if "," in target:
        xs, ys = target.split(",", 1)
        return int(xs.strip()), int(ys.strip())
    raise ValueError(
        f"unknown click target {target!r}; expected x,y or one of {sorted(coords)}"
    )


def run_action(
    spec: str,
    inp: WaylandVirtualInput | SwayToolsInput,
    coords: dict[str, tuple[int, int]],
) -> None:
    parts = spec.split(":")
    kind = parts[0].strip().lower()

    if kind == "idle":
        secs = float(parts[1]) if len(parts) >= 2 else 2.0
        time.sleep(max(0.0, secs))
    elif kind == "hover":
        steps = int(parts[1]) if len(parts) >= 2 else 30
        step_ms = float(parts[2]) if len(parts) >= 3 else 25.0
        x0, y0 = coords["list_start"]
        x1, y1 = coords["list_end"]
        for i in range(max(1, steps)):
            t = i / max(1, steps - 1)
            inp.move_abs(int(x0 + (x1 - x0) * t), int(y0 + (y1 - y0) * t))
            time.sleep(max(0.0, step_ms / 1000.0))
        inp.flush()
    elif kind == "scroll":
        steps = int(parts[1]) if len(parts) >= 2 else 25
        delta = float(parts[2]) if len(parts) >= 3 else 30.0
        step_ms = float(parts[3]) if len(parts) >= 4 else 25.0
        x, y = coords["list_start"]
        inp.move_abs(x, y)
        discrete = 1 if delta >= 0 else -1
        for _ in range(max(1, steps)):
            inp.scroll_vertical(delta, discrete)
            time.sleep(max(0.0, step_ms / 1000.0))
        inp.flush()
    elif kind == "click":
        target = parts[1] if len(parts) >= 2 else "list_start"
        x, y = resolve_point(target, coords)
        inp.click(x, y)
        inp.flush()
        time.sleep(0.1)
    elif kind == "press":
        key = parts[1] if len(parts) >= 2 else "Down"
        inp.press_combo(key)
        inp.flush()
        time.sleep(0.1)
    elif kind == "held":
        key = parts[1] if len(parts) >= 2 else "Down"
        secs = float(parts[2]) if len(parts) >= 3 else 1.0
        inp.press_combo(key, hold_s=max(0.05, secs))
        inp.flush()
        time.sleep(0.05)
    elif kind == "type":
        if len(parts) < 2:
            raise ValueError(f"type action requires text: {spec!r} (expected type:<word>:<rate>)")
        word = parts[1]
        rate = float(parts[2]) if len(parts) >= 3 else 8.0
        inp.type_text(word, rate)
        inp.flush()
        time.sleep(0.15)
    else:
        raise ValueError(
            f"unknown action {spec!r}; supported: idle, hover, scroll, click, press, held, type:<word>:<rate>"
        )


def measure_actions(
    pid: int,
    actions: list[str],
    inp: WaylandVirtualInput | SwayToolsInput,
    coords: dict[str, tuple[int, int]],
    output_name: str | None = None,
    post_settle_s: float = 0.08,
) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    for spec in actions:
        hash_before = capture_grim_hash(output_name)
        cpu_before = read_process_cpu_ns(pid)
        sched_before = read_schedstat(pid)
        t0 = time.monotonic_ns()

        run_action(spec, inp, coords)
        if post_settle_s > 0:
            time.sleep(post_settle_s)

        t1 = time.monotonic_ns()
        cpu_after = read_process_cpu_ns(pid)
        sched_after = read_schedstat(pid)
        hash_after = capture_grim_hash(output_name)

        wall_ms = (t1 - t0) / 1e6
        cpu_ms: float | None = None
        cpu_pct: float | None = None
        if cpu_before is not None and cpu_after is not None and cpu_after >= cpu_before:
            cpu_ms = (cpu_after - cpu_before) / 1e6
            cpu_pct = (cpu_ms / wall_ms * 100.0) if wall_ms > 0 else 0.0

        thread_deltas: list[dict[str, Any]] = []
        sched_run_ns = 0
        sched_wait_ns = 0
        for tid, after in sched_after.items():
            before = sched_before.get(tid)
            dr = after.run_ns - (before.run_ns if before else 0)
            dw = after.wait_ns - (before.wait_ns if before else 0)
            ds = after.timeslices - (before.timeslices if before else 0)
            if dr > 0 or dw > 0:
                sched_run_ns += max(0, dr)
                sched_wait_ns += max(0, dw)
                thread_deltas.append(
                    {
                        "tid": tid,
                        "comm": after.comm,
                        "run_ms": round(max(0, dr) / 1e6, 3),
                        "wait_ms": round(max(0, dw) / 1e6, 3),
                        "timeslices": max(0, ds),
                    }
                )
        thread_deltas.sort(key=lambda t: t["run_ms"], reverse=True)

        pixels_changed: bool | None = None
        if hash_before is not None and hash_after is not None:
            pixels_changed = hash_before != hash_after

        results.append(
            {
                "action": spec,
                "wall_ms": round(wall_ms, 3),
                "cpu_ms": round(cpu_ms, 3) if cpu_ms is not None else None,
                "cpu_pct": round(cpu_pct, 2) if cpu_pct is not None else None,
                "sched_run_ms": round(sched_run_ns / 1e6, 3),
                "sched_wait_ms": round(sched_wait_ns / 1e6, 3),
                "rss_mb": read_rss_mb(pid),
                "pixel_hash_before": hash_before,
                "pixel_hash_after": hash_after,
                "pixels_changed": pixels_changed,
                "top_threads": thread_deltas[:8],
            }
        )
    return results


# ---------------------------------------------------------------------------
# Safety Guard + Headless Sway Runner (--compare mode)
# ---------------------------------------------------------------------------

def looks_like_live_library(path: Path) -> bool:
    norm = str(path).replace("\\", "/").lower()
    ends_with_lib = norm == "library.sqlite" or norm.endswith("/library.sqlite")
    has_marker = any(m in norm for m in ("temp", "scratch", "copy"))
    return ends_with_lib and not has_marker


def copy_db_to_temp(src_db: Path, tmp_dir: Path) -> Path:
    if not src_db.is_file():
        raise FileNotFoundError(f"--db file does not exist: {src_db}")
    if looks_like_live_library(src_db):
        raise RuntimeError(
            f"refusing --db {src_db}: looks like a live library.sqlite; "
            "pass a fixture or throwaway copy (path containing temp/scratch/copy)"
        )
    dst = tmp_dir / "bench.sqlite"
    shutil.copy2(src_db, dst)
    for suffix in ("-wal", "-shm"):
        sidecar = Path(f"{src_db}{suffix}")
        if sidecar.is_file():
            shutil.copy2(sidecar, Path(f"{dst}{suffix}"))
    # Symlink sibling storage/ read-only-style so PDF fixtures avoid copying gigabytes per run.
    sibling_storage = src_db.parent / "storage"
    if sibling_storage.is_dir():
        os.symlink(sibling_storage, tmp_dir / "storage")
    return dst


@dataclass
class HeadlessSwaySession:
    width: int
    height: int
    tmpdir: tempfile.TemporaryDirectory[str] = field(init=False)
    proc: subprocess.Popen[bytes] = field(init=False)
    swaysock: str = field(init=False)
    wayland_display: str = field(init=False)
    output_name: str = "HEADLESS-1"
    _prev_env: dict[str, str | None] = field(default_factory=dict, init=False)

    def __enter__(self) -> "HeadlessSwaySession":
        if shutil.which("sway") is None or shutil.which("swaymsg") is None:
            raise RuntimeError("--compare requires sway and swaymsg on PATH")
        self.tmpdir = tempfile.TemporaryDirectory(prefix="zinc-sway-")
        root = Path(self.tmpdir.name)
        xdg = root / "xdg"
        xdg.mkdir(mode=0o700)
        cfg = root / "sway.conf"
        cfg.write_text(
            f"output * resolution {self.width}x{self.height}\n"
            "default_border none\n"
            "gaps inner 0\n"
            "gaps outer 0\n"
            "focus_follows_mouse no\n"
            "seat * hide_cursor 0\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["WLR_BACKENDS"] = "headless"
        env["WLR_LIBINPUT_NO_DEVICES"] = "1"
        env["WLR_RENDERER_ALLOW_SOFTWARE"] = env.get("WLR_RENDERER_ALLOW_SOFTWARE", "1")
        env["XDG_RUNTIME_DIR"] = str(xdg)
        env.pop("DISPLAY", None)
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("SWAYSOCK", None)

        self.proc = subprocess.Popen(
            ["sway", "-c", str(cfg)],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

        deadline = time.monotonic() + 10.0
        swaysock: Path | None = None
        wdisp: Path | None = None
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"sway exited early with code {self.proc.returncode}")
            socks = list(xdg.glob("sway-ipc.*.sock"))
            wls = [p for p in xdg.glob("wayland-*") if not p.name.endswith(".lock")]
            if socks and wls:
                swaysock = socks[0]
                wdisp = wls[0]
                break
            time.sleep(0.05)
        if swaysock is None or wdisp is None:
            self.__exit__(None, None, None)
            raise RuntimeError("timed out waiting for headless sway sockets")

        self.swaysock = str(swaysock)
        self.wayland_display = wdisp.name

        for k, v in (
            ("XDG_RUNTIME_DIR", str(xdg)),
            ("SWAYSOCK", self.swaysock),
            ("WAYLAND_DISPLAY", self.wayland_display),
        ):
            self._prev_env[k] = os.environ.get(k)
            os.environ[k] = v

        # Query actual output name from swaymsg.
        try:
            out = subprocess.check_output(["swaymsg", "-t", "get_outputs"], text=True, timeout=5)
            outputs = json.loads(out)
            if outputs:
                self.output_name = outputs[0].get("name", self.output_name)
        except (OSError, subprocess.SubprocessError, ValueError):
            pass
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        for k, old in self._prev_env.items():
            if old is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = old
        proc = getattr(self, "proc", None)
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        tmpdir = getattr(self, "tmpdir", None)
        if tmpdir is not None:
            tmpdir.cleanup()


def wait_for_pid_window(pid: int, timeout_s: float = 20.0) -> bool:
    """Poll ``swaymsg -t get_tree`` until a window owned by ``pid`` is mapped."""
    def has_pid(node: dict[str, Any]) -> bool:
        if node.get("pid") == pid and node.get("type") in ("con", "floating_con"):
            return True
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            if has_pid(child):
                return True
        return False

    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            raw = subprocess.check_output(["swaymsg", "-t", "get_tree"], text=True, timeout=3)
            tree = json.loads(raw)
            if has_pid(tree):
                subprocess.run(
                    ["swaymsg", "-q", f"[pid={pid}]", "focus"],
                    check=False,
                    timeout=3,
                )
                return True
        except (OSError, subprocess.SubprocessError, ValueError):
            pass
        time.sleep(0.1)
    return False


def _stats(vals: list[float]) -> dict[str, float] | None:
    if not vals:
        return None
    return {
        "median": round(statistics.median(vals), 3),
        "min": round(min(vals), 3),
        "max": round(max(vals), 3),
    }


def summarize_runs(runs: list[list[dict[str, Any]]], actions: list[str]) -> dict[str, dict[str, Any]]:
    summary: dict[str, dict[str, Any]] = {}
    for action in actions:
        samples = [r_item for run in runs for r_item in run if r_item["action"] == action]
        summary[action] = {
            "wall_ms": _stats([s["wall_ms"] for s in samples]),
            "cpu_ms": _stats([s["cpu_ms"] for s in samples if s["cpu_ms"] is not None]),
            "cpu_pct": _stats([s["cpu_pct"] for s in samples if s["cpu_pct"] is not None]),
            "sched_run_ms": _stats([s["sched_run_ms"] for s in samples]),
            "sched_wait_ms": _stats([s["sched_wait_ms"] for s in samples]),
            "rss_mb": _stats([s["rss_mb"] for s in samples if s["rss_mb"] is not None]),
            "pixels_changed_count": sum(1 for s in samples if s["pixels_changed"] is True),
            "pixel_checks": sum(1 for s in samples if s["pixels_changed"] is not None),
        }
    return summary


def print_single_summary(actions: list[dict[str, Any]]) -> None:
    print(
        f"{'Action':<24} {'Wall ms':>9} {'CPU ms':>9} {'CPU %':>8} "
        f"{'Wait ms':>9} {'RSS MB':>8} {'Px Δ':>6}"
    )
    print("-" * 80)
    for r in actions:
        cpu_ms = f"{r['cpu_ms']:.1f}" if r["cpu_ms"] is not None else "n/a"
        cpu_pct = f"{r['cpu_pct']:.1f}" if r["cpu_pct"] is not None else "n/a"
        rss = f"{r['rss_mb']:.1f}" if r["rss_mb"] is not None else "n/a"
        px = "yes" if r["pixels_changed"] is True else ("no" if r["pixels_changed"] is False else "n/a")
        print(
            f"{r['action']:<24} {r['wall_ms']:>9.1f} {cpu_ms:>9} {cpu_pct:>8} "
            f"{r['sched_wait_ms']:>9.1f} {rss:>8} {px:>6}"
        )


def print_compare_summary(
    label_a: str,
    sum_a: dict[str, dict[str, Any]],
    label_b: str,
    sum_b: dict[str, dict[str, Any]],
    actions: list[str],
) -> None:
    def fmt_stat(d: dict[str, float] | None) -> str:
        if d is None:
            return "n/a"
        return f"{d['median']:.1f} ({d['min']:.1f}-{d['max']:.1f})"

    print(f"\nCompare: A={label_a}  vs  B={label_b}  [median (min-max)]")
    print(f"{'Action':<22} {'A CPU ms':>24} {'B CPU ms':>24} {'Δ%':>8} {'A Wait':>10} {'B Wait':>10}")
    print("-" * 104)
    for action in actions:
        ca = sum_a[action]["cpu_ms"]
        cb = sum_b[action]["cpu_ms"]
        wa = sum_a[action]["sched_wait_ms"]
        wb = sum_b[action]["sched_wait_ms"]
        delta = ""
        if ca and cb and ca["median"] > 0:
            pct = (cb["median"] - ca["median"]) / ca["median"] * 100.0
            delta = f"{pct:+.1f}%"
        wa_s = f"{wa['median']:.1f}" if wa else "n/a"
        wb_s = f"{wb['median']:.1f}" if wb else "n/a"
        print(
            f"{action:<22} {fmt_stat(ca):>24} {fmt_stat(cb):>24} {delta:>8} {wa_s:>10} {wb_s:>10}"
        )


def run_compare_mode(
    bin_a: Path,
    bin_b: Path,
    db_path: Path,
    runs: int,
    actions: list[str],
    width: int,
    height: int,
    coords: dict[str, tuple[int, int]],
    input_backend: str,
    settle_secs: float,
) -> dict[str, Any]:
    for b in (bin_a, bin_b):
        if not b.is_file():
            raise FileNotFoundError(f"binary not found: {b}")

    results_a: list[list[dict[str, Any]]] = []
    results_b: list[list[dict[str, Any]]] = []

    with HeadlessSwaySession(width, height) as sway:
        inp = open_input_backend(input_backend, width, height)
        try:
            for r in range(runs):
                # Alternate order (A, B on even runs; B, A on odd runs) to cancel drift.
                order = [("A", bin_a, results_a), ("B", bin_b, results_b)]
                if r % 2 == 1:
                    order.reverse()
                for tag, binary, bucket in order:
                    with tempfile.TemporaryDirectory(prefix=f"zinc-bench-{tag}-{r}-") as run_dir:
                        tmp_db = copy_db_to_temp(db_path, Path(run_dir))
                        proc = subprocess.Popen(
                            [
                                str(binary),
                                "--db",
                                str(tmp_db),
                                "--width",
                                str(width),
                                "--height",
                                str(height),
                            ],
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                        )
                        try:
                            mapped = wait_for_pid_window(proc.pid, timeout_s=20.0)
                            if not mapped:
                                raise RuntimeError(
                                    f"timed out waiting for {binary} (pid={proc.pid}) window"
                                )
                            time.sleep(settle_secs)
                            print(f"[run {r + 1}/{runs}] {tag} ({binary.name}, pid={proc.pid})")
                            run_metrics = measure_actions(
                                proc.pid,
                                actions,
                                inp,
                                coords,
                                output_name=sway.output_name,
                            )
                            bucket.append(run_metrics)
                        finally:
                            if proc.poll() is None:
                                proc.terminate()
                                try:
                                    proc.wait(timeout=5)
                                except subprocess.TimeoutExpired:
                                    proc.kill()
                                    proc.wait(timeout=5)
        finally:
            inp.close()

    sum_a = summarize_runs(results_a, actions)
    sum_b = summarize_runs(results_b, actions)
    print_compare_summary(str(bin_a), sum_a, str(bin_b), sum_b, actions)

    return {
        "mode": "compare",
        "window_size": f"{width}x{height}",
        "db": str(db_path),
        "runs": runs,
        "actions": actions,
        "coords": {k: list(v) for k, v in coords.items()},
        "binary_a": {
            "path": str(bin_a),
            "summary": sum_a,
            "runs": results_a,
        },
        "binary_b": {
            "path": str(bin_b),
            "summary": sum_b,
            "runs": results_b,
        },
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Headless Sway interactive UI performance benchmark for Zinc.",
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--pid", type=int, help="Attach to an existing Zinc process ID.")
    mode.add_argument(
        "--compare",
        nargs=2,
        metavar=("BIN_A", "BIN_B"),
        help="Launch headless Sway and alternate fresh runs between BIN_A and BIN_B.",
    )
    parser.add_argument("--db", type=Path, help="Fixture SQLite DB path (required with --compare).")
    parser.add_argument("--runs", type=int, default=5, help="Runs per binary in --compare mode (default: 5).")
    parser.add_argument(
        "--actions",
        nargs="+",
        default=list(DEFAULT_ACTIONS),
        help="Actions to execute (idle, hover, scroll, click, press, held, type:<word>:<rate>).",
    )
    parser.add_argument(
        "--window-size",
        type=parse_window_size,
        default=(REF_WIDTH, REF_HEIGHT),
        help="Target window size WxH (default: 1600x1000).",
    )
    parser.add_argument(
        "--coords",
        default=None,
        help="JSON file path or inline JSON object overriding default region coordinates.",
    )
    parser.add_argument(
        "--input-backend",
        choices=("auto", "wayland", "sway-tools"),
        default="auto",
        help="Virtual input backend (default: auto).",
    )
    parser.add_argument(
        "--settle-secs",
        type=float,
        default=2.0,
        help="Seconds to wait after window maps in --compare mode (default: 2.0).",
    )
    parser.add_argument(
        "--output",
        default=None,
        help="Optional Sway output name for grim capture in --pid mode.",
    )
    parser.add_argument("--json-out", type=Path, default=None, help="Write JSON report to this path.")
    args = parser.parse_args(argv)

    width, height = args.window_size
    coords = load_coords(args.coords, width, height)

    if args.compare is not None:
        if args.db is None:
            parser.error("--db is required when using --compare")
        if args.runs < 1:
            parser.error("--runs must be >= 1")
        report = run_compare_mode(
            bin_a=Path(args.compare[0]),
            bin_b=Path(args.compare[1]),
            db_path=args.db,
            runs=args.runs,
            actions=args.actions,
            width=width,
            height=height,
            coords=coords,
            input_backend=args.input_backend,
            settle_secs=args.settle_secs,
        )
    else:
        if args.pid <= 0:
            parser.error("--pid must be a positive integer")
        inp = open_input_backend(args.input_backend, width, height)
        try:
            action_results = measure_actions(
                pid=args.pid,
                actions=args.actions,
                inp=inp,
                coords=coords,
                output_name=args.output,
            )
        finally:
            inp.close()
        print_single_summary(action_results)
        report = {
            "mode": "attach",
            "pid": args.pid,
            "window_size": f"{width}x{height}",
            "coords": {k: list(v) for k, v in coords.items()},
            "actions": action_results,
        }

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"wrote report to {args.json_out}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
