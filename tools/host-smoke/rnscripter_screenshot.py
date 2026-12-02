#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
import ctypes as ffi
import os
from pathlib import Path
import struct
import sys
from tempfile import TemporaryDirectory


def verify_screenshot(library):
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
    click = bind("click", None, handle, ffi.c_int32, ffi.c_int32)
    read = bind("read_rgba", ffi.c_int32, handle, ffi.c_void_p, ffi.c_size_t)
    pixels = (ffi.c_ubyte * (640 * 480 * 4))()

    with TemporaryDirectory(prefix="rnscripter-screenshot-") as directory:
        root = Path(directory)
        (root / "0.txt").write_text(
            '*define\ngame\n*start\nbg #102030,1\ngetscreenshot 32,32\n'
            'savescreenshot "shots\\current.bmp"\n'
            'bg #334455,1\nlsp 0,":c;./shots//CURRENT.BMP",0,0\nprint 1\nclick\n'
            'csp 0\nbg #224466,1\ngetscreenshot 32,32\nsavescreenshot "shots/current.bmp"\n'
            'savescreenshot2 "repeat.bmp"\nbg #334455,1\n'
            'lsp 0,":c;./shots//CURRENT.BMP",0,0\nprint 1\nclick\nend\n',
            encoding="ascii",
        )
        game = open_game(os.fsencode(root))
        assert game, "could not start RNScripter Host"

        def verify_frame(sprite_rgb):
            assert read(game, pixels, len(pixels)) == 0
            assert bytes(pixels[:4]).hex() == sprite_rgb + "ff"
            assert bytes(pixels[128:132]).hex() == "334455ff"

        try:
            assert tick(game, 0) == 1
            verify_frame("102030")
            click(game, 40, 40)
            assert tick(game, 16) == 1
            verify_frame("224466")
            bitmap = (root / "shots" / "current.bmp").read_bytes()
            assert bitmap == (root / "repeat.bmp").read_bytes()
            assert bitmap[:2] == b"BM"
            assert struct.unpack_from("<ii", bitmap, 18) == (32, 32)
            offset, = struct.unpack_from("<I", bitmap, 10)
            assert bitmap[offset:offset + 3].hex() == "664422"
        finally:
            close(game)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: python3 rnscripter_screenshot.py PATH_TO_RNSCRIPTER_HOST_DYLIB")
    verify_screenshot(sys.argv[1])
