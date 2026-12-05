#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

import ctypes as c
import hashlib
import os
from pathlib import Path
import struct
import sys
from tempfile import TemporaryDirectory


def make_empty_cpz6() -> bytes:
    header = bytearray(64)
    header[0:4] = b"CPZ6"
    struct.pack_into("<I", header, 4, 0 ^ 0xFE3A53DA)
    struct.pack_into("<I", header, 8, 0 ^ 0x37F298E8)
    struct.pack_into("<I", header, 12, 0 ^ 0x7A6F3A2D)
    header[16:32] = hashlib.md5(b"").digest()
    for i, mask in enumerate((0x43DE7C1A, 0xCC65F416, 0xD016A93D, 0x97A3BA9B)):
        struct.pack_into("<I", header, 32 + i * 4, mask)
    struct.pack_into("<I", header, 48, 0xAE7D39B7)
    struct.pack_into("<I", header, 52, 1 ^ 0xFB73A956)
    struct.pack_into("<I", header, 56, 0x37ACF832)
    sum32 = 0x5A902B7C
    for offset in range(0, 60, 4):
        (word,) = struct.unpack_from("<I", header, offset)
        sum32 = (sum32 + word) & 0xFFFFFFFF
    checksum = (sum32 - 0x5A902B7C - 0x6DC5A9B4) & 0xFFFFFFFF
    struct.pack_into("<I", header, 60, checksum)
    return bytes(header)


def push_command(code: bytearray, op: int, args: list[int]) -> None:
    for arg in reversed(args):
        code.extend((0x40, 0x04, 4, 0))
        code.extend(struct.pack("<I", arg & 0xFFFFFFFF))
    code.extend(struct.pack("<H", op))


def encode_ps2a(code: bytes, text: bytes) -> bytes:
    header = bytearray(b"PS2A")
    for word in (
        48,
        0,
        0,
        0,
        len(code),
        0,
        len(text),
        0,
        0,
        len(code) + len(text),
        0,
    ):
        header.extend(struct.pack("<I", word))
    payload = bytes(
        ((((b << 1) | (b >> 7)) & 0xFF) + 124) & 0xFF for b in (code + text)
    )
    return bytes(header) + payload


def write_synthetic_game(root: Path) -> None:
    pack = root / "data" / "pack"
    pack.mkdir(parents=True)
    (root / "cmvs.cfg").write_text("[WINDOW_RESOLVING]\nBASE=64,48\n", encoding="ascii")
    (root / "key.cfg").write_text(
        "[KEY_FUNCTION_01]\nKEY_DATA_01=1\n", encoding="ascii"
    )
    (pack / "script.cpz").write_bytes(make_empty_cpz6())

    code = bytearray()
    # Start a long skippable fade to #F04020 and wait for action 0 release (click).
    push_command(code, 0x2220, [0, 0x00F04020, 10_000, 0])
    push_command(code, 0x2224, [1])
    # Allocate slot 3 with draw state, request deferred capture, then assign capture to slot 3.
    push_command(code, 0x2020, [3])
    push_command(code, 0x2040, [3])
    push_command(code, 0x2043, [3, 0xFFFFFFFF, 64, 48, 0])
    push_command(code, 0x2304, [])
    push_command(code, 0x2000, [])
    push_command(code, 0x203C, [3, 0xFFFFFFFF])
    # Switch fade off so Metal renders the captured #F04020 frame via slot 3, then yield.
    push_command(code, 0x2221, [])
    push_command(code, 0x2000, [])
    # Render #20E040 via fade, immediately capture via 0x203e (TickBackend::read_device_frame),
    # clear fade, and yield again to verify #20E040 rendered from slot 3.
    push_command(code, 0x2220, [0, 0x0020E040, 100, 0])
    push_command(code, 0x2222, [])
    push_command(code, 0x2000, [])
    push_command(code, 0x203E, [3, 0xFFFFFFFF])
    push_command(code, 0x2221, [])
    push_command(code, 0x2000, [])
    # Clear fade and hide slot 3 so black clear background shows the 64x48 message window glyph, then quit.
    push_command(code, 0x2221, [])
    push_command(code, 0x2026, [3, 0xFFFFFFFF, 0])
    push_command(code, 0x215D, [0, 7, 0, 0, 64, 48, 64, 48])
    push_command(code, 0x2152, [0, 0xFFFFFFFF, 1])
    push_command(code, 0x2000, [])
    push_command(code, 0x2001, [])
    text = b"\x00\\wc" + "あ".encode("cp932") + b"\x00"
    (pack / "start.ps3").write_bytes(encode_ps2a(bytes(code), text))


class IOSurfaceHelper:
    def __init__(self) -> None:
        self.cf = c.CDLL(
            "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"
        )
        self.io = c.CDLL("/System/Library/Frameworks/IOSurface.framework/IOSurface")

        self.cf.CFNumberCreate.argtypes = [c.c_void_p, c.c_long, c.c_void_p]
        self.cf.CFNumberCreate.restype = c.c_void_p
        self.cf.CFDictionaryCreate.argtypes = [
            c.c_void_p,
            c.POINTER(c.c_void_p),
            c.POINTER(c.c_void_p),
            c.c_long,
            c.c_void_p,
            c.c_void_p,
        ]
        self.cf.CFDictionaryCreate.restype = c.c_void_p
        self.cf.CFRelease.argtypes = [c.c_void_p]
        self.cf.CFRelease.restype = None

        self.io.IOSurfaceCreate.argtypes = [c.c_void_p]
        self.io.IOSurfaceCreate.restype = c.c_void_p
        self.io.IOSurfaceLock.argtypes = [c.c_void_p, c.c_uint32, c.c_void_p]
        self.io.IOSurfaceLock.restype = c.c_int32
        self.io.IOSurfaceUnlock.argtypes = [c.c_void_p, c.c_uint32, c.c_void_p]
        self.io.IOSurfaceUnlock.restype = c.c_int32
        self.io.IOSurfaceGetBaseAddress.argtypes = [c.c_void_p]
        self.io.IOSurfaceGetBaseAddress.restype = c.c_void_p

        self.k_key_cb = c.c_void_p.in_dll(self.cf, "kCFTypeDictionaryKeyCallBacks")
        self.k_val_cb = c.c_void_p.in_dll(self.cf, "kCFTypeDictionaryValueCallBacks")
        self.k_width = c.c_void_p.in_dll(self.io, "kIOSurfaceWidth")
        self.k_height = c.c_void_p.in_dll(self.io, "kIOSurfaceHeight")
        self.k_format = c.c_void_p.in_dll(self.io, "kIOSurfacePixelFormat")
        self.k_bpe = c.c_void_p.in_dll(self.io, "kIOSurfaceBytesPerElement")

    def create_bgra(self, width: int, height: int) -> int:
        kCFNumberSInt32Type = 3
        nums = [c.c_int32(v) for v in (width, height, 0x42475241, 4)]
        vals = (c.c_void_p * 4)(
            *(self.cf.CFNumberCreate(None, kCFNumberSInt32Type, c.byref(n)) for n in nums)
        )
        keys = (c.c_void_p * 4)(self.k_width, self.k_height, self.k_format, self.k_bpe)
        config = self.cf.CFDictionaryCreate(
            None, keys, vals, 4, c.byref(self.k_key_cb), c.byref(self.k_val_cb)
        )
        for v in vals:
            self.cf.CFRelease(v)
        surface = self.io.IOSurfaceCreate(config)
        self.cf.CFRelease(config)
        assert surface, "IOSurfaceCreate failed"
        return surface

    def read_bgra_pixel0(self, surface: int) -> tuple[int, int, int, int]:
        # kIOSurfaceLockReadOnly = 0x1
        assert self.io.IOSurfaceLock(surface, 1, None) == 0
        try:
            addr = self.io.IOSurfaceGetBaseAddress(surface)
            raw = (c.c_uint8 * 4).from_address(addr)
            return tuple(raw)
        finally:
            self.io.IOSurfaceUnlock(surface, 1, None)

    def release(self, surface: int) -> None:
        self.cf.CFRelease(surface)


def verify_session(library: str) -> None:
    lib = c.CDLL(str(Path(library).resolve()))

    def bind(name: str, args: list, result):
        fn = getattr(lib, "acmvs_" + name)
        fn.argtypes = args
        fn.restype = result
        return fn

    ptr, u32, i32 = c.c_void_p, c.c_uint32, c.c_int32
    open_profile = bind("open_profile", [c.c_char_p, c.c_char_p, c.c_char_p], ptr)
    close = bind("close", [ptr], None)
    width = bind("width", [ptr], u32)
    height = bind("height", [ptr], u32)
    tick = bind("tick", [ptr, u32], i32)
    read_rgba = bind("read_rgba", [ptr, ptr, c.c_size_t], i32)
    set_paused = bind("set_paused", [ptr, c.c_bool], None)
    send_input = bind(
        "input", [ptr, u32, c.c_float, c.c_float, i32, c.c_float], None
    )
    last_error = bind("last_error", [], c.c_char_p)
    attach = bind("attach_iosurface", [ptr, ptr, u32, u32], i32)
    detach = bind("detach_iosurface", [ptr], None)
    present = bind("present", [ptr], i32)

    iosurf = IOSurfaceHelper()

    with TemporaryDirectory(prefix="art3m1s-cmvs-") as tmp:
        tmp_path = Path(tmp)
        root = tmp_path / "game"
        saves_a = tmp_path / "saves_a"
        saves_b = tmp_path / "saves_b"
        write_synthetic_game(root)

        # Lock down game directory permissions to enforce read-only root.
        os.chmod(root / "data" / "pack", 0o555)
        os.chmod(root / "data", 0o555)
        os.chmod(root, 0o555)
        try:
            handle = open_profile(
                os.fsencode(root), os.fsencode(saves_a), b"cmvs-20160201"
            )
            assert handle, last_error()
            surf1 = None
            surf2 = None
            try:
                assert width(handle) == 64 and height(handle) == 48
                pixels = (c.c_uint8 * (64 * 48 * 4))()

                def first_rgba() -> tuple[int, int, int, int]:
                    assert read_rgba(handle, pixels, len(pixels)) == 0, last_error()
                    return tuple(pixels[:4])

                # 1. Start fade (elapsed=0, opacity=0 -> black clear background).
                assert tick(handle, 0) == 1, last_error()
                assert first_rgba() == (0, 0, 0, 255)

                # 2. Pause keeps frame frozen and ignores inputs sent while paused.
                set_paused(handle, True)
                send_input(handle, 2, 10.0, 10.0, 1, 0.0)
                send_input(handle, 3, 10.0, 10.0, 1, 0.0)
                assert tick(handle, 5000) == 0, last_error()
                assert first_rgba() == (0, 0, 0, 255)
                set_paused(handle, False)

                # 3. Advance fade slightly (opacity > 0, < 255) — paused click did not skip wait.
                assert tick(handle, 1000) == 1, last_error()
                mid = first_rgba()
                assert 0 < mid[0] < 240, mid

                # 4. Left-click skips skippable fade wait (down -> pressed, up -> released -> 0x2224 finishes #F04020).
                send_input(handle, 2, 10.0, 10.0, 1, 0.0)
                assert tick(handle, 16) == 1, last_error()
                send_input(handle, 3, 10.0, 10.0, 1, 0.0)
                assert tick(handle, 16) == 1, last_error()
                got = first_rgba()
                assert got == (240, 64, 32, 255), got

                # 5. Next tick runs 0x2304 + 0x2000 -> Metal readback captures #F04020; bind IOSurface #1 and present.
                assert tick(handle, 16) == 1, last_error()
                got = first_rgba()
                assert got == (240, 64, 32, 255), got
                surf1 = iosurf.create_bgra(64, 48)
                assert attach(handle, surf1, 64, 48) == 0, last_error()
                assert present(handle) == 0, last_error()
                bgra1 = iosurf.read_bgra_pixel0(surf1)
                assert bgra1 == (32, 64, 240, 255), bgra1

                # 6. Next yield assigns captured frame to slot 3 and clears fade; rendered #F04020 comes from slot 3!
                assert tick(handle, 16) == 1, last_error()
                got = first_rgba()
                assert got == (240, 64, 32, 255), got

                # Pause + rebind IOSurface #2 + present + detach.
                set_paused(handle, True)
                surf2 = iosurf.create_bgra(64, 48)
                assert attach(handle, surf2, 64, 48) == 0, last_error()
                assert present(handle) == 0, last_error()
                bgra2 = iosurf.read_bgra_pixel0(surf2)
                assert bgra2 == (32, 64, 240, 255), bgra2
                detach(handle)
                set_paused(handle, False)

                # 7. Next frame switches fade to #20E040, 0x203e reads Metal device frame, clears fade and renders slot 3.
                assert tick(handle, 16) == 1, last_error()
                got = first_rgba()
                assert got == (32, 224, 64, 255), got
                assert tick(handle, 16) == 1, last_error()
                got = first_rgba()
                assert got == (32, 224, 64, 255), got

                # 8. Message window + macOS system CJK font rasterizes glyph pixels onto Metal, then quits (2).
                assert tick(handle, 100) == 1, last_error()
                assert tick(handle, 100) == 1, last_error()
                assert read_rgba(handle, pixels, len(pixels)) == 0, last_error()
                frame_bytes = bytes(pixels)
                assert any(
                    frame_bytes[i : i + 3] != b"\x00\x00\x00"
                    for i in range(0, len(frame_bytes), 4)
                ), "expected non-black CJK glyph pixels"
                assert tick(handle, 16) == 2, last_error()
            finally:
                if surf1:
                    iosurf.release(surf1)
                if surf2:
                    iosurf.release(surf2)
                close(handle)

            # Verify save isolation: saves_a populated, root completely untouched, second session uses saves_b cleanly.
            assert any(saves_a.iterdir()), "expected isolated save files in saves_a"
            assert not (root / "savedata").exists()
            assert not (root / "system.dat").exists()

            handle_b = open_profile(
                os.fsencode(root), os.fsencode(saves_b), b"cmvs-20160201"
            )
            assert handle_b, last_error()
            try:
                assert tick(handle_b, 0) == 1, last_error()
            finally:
                close(handle_b)
            assert any(saves_b.iterdir()), "expected isolated save files in saves_b"
        finally:
            os.chmod(root, 0o755)
            os.chmod(root / "data", 0o755)
            os.chmod(root / "data" / "pack", 0o755)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: python3 cmvs_session.py PATH_TO_CMVS_HOST_DYLIB")
    verify_session(sys.argv[1])
    print("CMVS Metal render, capture, input, pause/resume, IOSurface and save isolation passed")
