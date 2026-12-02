# SPDX-License-Identifier: MPL-2.0

import ctypes as c
from pathlib import Path
import struct
import sys
import tempfile


def write_game(root):
    def integer(value):
        return b'\x02' + struct.pack('<I', value)

    def graph(operation, *values):
        return b''.join(map(integer, values)) + bytes((0x90, operation))

    def scene(rgb):
        return (graph(0x13, 1, rgb) + graph(0x40, 1) + graph(0x00, 1)
                + b'\x80\x5f')

    script = (graph(0x4c, 1, 1) + graph(0x05, 1, 1)
              + scene(0xfff04020) + scene(0xff20e040) + b'\x17')
    root.mkdir()
    record = struct.pack('<96sII24x', b'ipl._bp', 0, len(script))
    (root / 'system.arc').write_bytes(b'BURIKO ARC20' + struct.pack('<I', 1) + record + script)


def check_session(library):
    lib = c.CDLL(library)

    def bind(name, args, result):
        call = getattr(lib, 'aeth_' + name)
        call.argtypes = args
        call.restype = result
        return call

    pointer, uint, integer = c.c_void_p, c.c_uint32, c.c_int32
    open_game = bind('open', [c.c_char_p, c.c_char_p], pointer)
    close = bind('close', [pointer], None)
    width = bind('width', [pointer], uint)
    height = bind('height', [pointer], uint)
    tick = bind('tick', [pointer, uint], integer)
    read = bind('read_rgba', [pointer, pointer, c.c_size_t], integer)
    pause = bind('set_paused', [pointer, c.c_bool], None)
    error = bind('last_error', [], c.c_char_p)

    with tempfile.TemporaryDirectory(prefix='art3m1s-ethornell-') as temp:
        root = Path(temp) / 'game'
        saves = Path(temp) / 'save'
        write_game(root)
        handle = open_game(bytes(root), bytes(saves))
        assert handle, error()
        try:
            size = width(handle) * height(handle) * 4
            assert size > 0
            pixels = (c.c_uint8 * size)()

            def step(elapsed, expected):
                result = tick(handle, elapsed)
                assert result == expected, (result, expected, error())

            def first_pixel():
                assert read(handle, pixels, len(pixels)) == 0, error()
                return tuple(pixels[:4])

            step(17, 1)
            step(17, 1)
            assert first_pixel() == (240, 64, 32, 255)
            pause(handle, True)
            step(1000, 0)
            assert first_pixel() == (240, 64, 32, 255)
            pause(handle, False)
            step(1000, 0)
            step(17, 1)
            assert first_pixel() == (32, 224, 64, 255)
            step(17, 2)
        finally:
            close(handle)


if __name__ == '__main__':
    check_session(sys.argv[1])
    print('Ethornell Metal frame, pause, resume and exit passed')
