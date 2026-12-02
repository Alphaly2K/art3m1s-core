#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
import ctypes as ffi
import json
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory


def verify_text_sprites(library):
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
    read = bind("read_rgba", ffi.c_int32, handle, ffi.c_void_p, ffi.c_size_t)
    click = bind("click", None, handle, ffi.c_int32, ffi.c_int32)
    online = bind("set_online_translation", ffi.c_int32, handle, ffi.c_bool)
    take = bind("take_translation_request", ffi.c_ssize_t, handle, ffi.c_void_p, ffi.c_size_t)
    patch = bind("set_translation", ffi.c_int32, handle, ffi.c_char_p)
    width, height = 320, 240
    pixels = (ffi.c_ubyte * (width * height * 4))()
    request = ffi.create_string_buffer(256)

    with TemporaryDirectory(prefix="rnscripter-text-sprites-") as directory:
        (Path(directory) / "0.txt").write_text(''';mode320
*define
game
*start
bg #102030,1
lsp 5,":s/24,24;#ff0000#00ff00H",20,30
strsp 6,"I",20,90,14,2,24,24,0,0,0,0,#0000ff
getspsize 5,%1,%2
print 1
spbtn 5,7
btnwait %0
getspsize 5,%3,%4
if %0=7 & %1>0 & %2>0 & %1=%3 & %2=%4 goto *passed
bg #a02030,1
click
end
*passed
bg #206030,1
click
end
''', encoding="ascii")
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"

        def frame():
            assert read(game, pixels, len(pixels)) == 0
            return bytes(pixels)

        def region(picture, top, bottom):
            return b"".join(
                picture[(y * width + 60) * 4:(y + 1) * width * 4]
                for y in range(top, bottom)
            )

        try:
            assert tick(game, 0) == 1
            original = frame()
            assert take(game, request, len(request)) == 0
            assert online(game, True) == 0 and tick(game, 0) == 1
            assert frame() == original
            submitted = set()
            while (length := take(game, request, len(request))) > 0:
                submitted.add(request.raw[:length].decode())
            assert length == 0 and submitted == {"H", "I"}, submitted

            replacements = json.dumps({"H": "HHHHHHHH", "I": "IIIIIIII"}).encode()
            assert patch(game, replacements) == 0 and tick(game, 0) == 1
            translated = frame()
            assert region(translated, 30, 70) != region(original, 30, 70)
            assert region(translated, 90, 130) != region(original, 90, 130)
            assert patch(game, None) == 0 and tick(game, 0) == 1 and frame() == original
            assert patch(game, replacements) == 0 and tick(game, 0) == 1
            click(game, 76, 39)
            assert tick(game, 0) == 1 and frame()[:4] == bytes.fromhex("206030ff")
        finally:
            close(game)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: python3 rnscripter_text_sprites.py PATH_TO_RNSCRIPTER_HOST_DYLIB")
    verify_text_sprites(sys.argv[1])
