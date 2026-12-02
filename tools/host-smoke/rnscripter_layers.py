#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
import ctypes as ffi
import os
from pathlib import Path
import struct
import sys
from tempfile import TemporaryDirectory


def verify_layers(library):
    host = ffi.CDLL(str(Path(library).resolve()))
    handle = ffi.c_void_p

    def bind(name, result, *parameters):
        function = getattr(host, f"arns_{name}")
        function.argtypes = parameters
        function.restype = result
        return function

    open_game = bind("open", handle, ffi.c_char_p)
    close = bind("close", None, handle)
    tick = bind("tick", ffi.c_int32, handle, ffi.c_uint32)
    pause = bind("set_paused", None, handle, ffi.c_bool)
    click = bind("click", None, handle, ffi.c_int32, ffi.c_int32)
    read = bind("read_rgba", ffi.c_int32, handle, ffi.c_void_p, ffi.c_size_t)
    pixels = (ffi.c_ubyte * (640 * 480 * 4))()

    with TemporaryDirectory(prefix="rnscripter-layers-") as directory:
        root = Path(directory)

        def bitmap(name, rgb, width, height):
            body = bytes(rgb[::-1]) * width * height
            header = b"BM" + struct.pack(
                "<I4xIIiiHH24x", 54 + len(body), 54, 40, width, height, 1, 24
            )
            (root / name).write_bytes(header + body)

        bitmap("solid.bmp", (18, 52, 86), 64, 32)
        bitmap("dust.bmp", (255, 0, 128), 8, 4)
        (root / "0.txt").write_text(
            '*define\nsetlayer 2,100,"oldmovie.dll/0"\ngame\n*start\nbg #8090a0,1\n'
            'lsph 8,":c/2;dust.bmp",0,0\nlsp 4,"*2",900,800,0\n'
            'lsp 3,":c;solid.bmp",0,0\nlayermessage 2,"s|2,12,4,400,400,8"\n'
            'print 1\nclick\nnega 1\nprint 1\ngetscreenshot 640,480\n'
            'savescreenshot "filtered.bmp"\nclick\ncsp 4\nnega 0\nprint 1\nclick\nend\n',
            encoding="ascii",
        )
        game = open_game(os.fsencode(root))
        assert game, "could not start RNScripter Host"

        def frame():
            assert read(game, pixels, len(pixels)) == 0
            return bytes(pixels)

        try:
            assert tick(game, 0) == 1
            first = frame()
            assert first[:4].hex() == "123456ff"
            assert len(set(first[256:2560:4])) > 8
            assert first.count(b"\xff\x00\x80\xff") >= 16
            assert tick(game, 99) == 0
            assert tick(game, 1) == 1
            frozen = frame()
            assert frozen != first
            pause(game, True)
            assert tick(game, 1000) == 0 and frame() == frozen
            pause(game, False)
            assert tick(game, 0) == 0

            click(game, 400, 400)
            assert tick(game, 0) == 1
            inverted = frame()
            assert inverted[:4].hex() == "edcba9ff"
            assert all(inverted[i] == 255 - channel for i, channel in enumerate(frozen) if i % 4 != 3)
            screenshot = (root / "filtered.bmp").read_bytes()
            assert screenshot[54:57] == inverted[-2560:-2557][::-1]

            click(game, 400, 400)
            assert tick(game, 0) == 1 and frame()[256:260].hex() == "8090a0ff"
            assert tick(game, 1000) == 0
        finally:
            close(game)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: python3 rnscripter_layers.py PATH_TO_RNSCRIPTER_HOST_DYLIB")
    verify_layers(sys.argv[1])
