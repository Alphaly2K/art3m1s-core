#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
import ctypes as ffi
import os
from pathlib import Path
import struct
import sys
from tempfile import TemporaryDirectory


def verify_pause(library):
    host = ffi.CDLL(str(Path(library).resolve()))
    handle = ffi.c_void_p
    integer = ffi.c_int32
    unsigned = ffi.c_uint32

    def bind(name, result, *parameters):
        function = getattr(host, f"arns_{name}")
        function.argtypes = parameters
        function.restype = result
        return function

    open_game = bind("open", handle, ffi.c_char_p)
    close = bind("close", None, handle)
    tick = bind("tick", integer, handle, unsigned)
    pause = bind("set_paused", None, handle, ffi.c_bool)
    click = bind("click", None, handle, integer, integer)
    pointer_button = bind(
        "pointer_button", None, handle, unsigned, ffi.c_bool, integer, integer
    )
    key = bind("key", None, handle, unsigned)
    key_event = bind("key_event", None, handle, unsigned, ffi.c_bool)
    move = bind("pointer_move", None, handle, integer, integer)
    wheel = bind("wheel", None, handle, ffi.c_bool)
    read = bind("read_rgba", integer, handle, ffi.c_void_p, ffi.c_size_t)
    set_translation = bind("set_translation", integer, handle, ffi.c_char_p)
    pixels = (ffi.c_ubyte * (640 * 480 * 4))()

    def send_key(game, code):
        key_event(game, code, True)
        key_event(game, code, False)

    def frame(game):
        assert read(game, pixels, len(pixels)) == 0
        return bytes(pixels)

    with TemporaryDirectory(prefix="rnscripter-pause-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nbg #102030,1\nwait 300\nbg #224466,1\n"
            "click\nbg #446688,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"

        def first_pixel():
            assert read(game, pixels, len(pixels)) == 0
            return bytes(pixels[:4]).hex()

        try:
            assert tick(game, 0) == 1 and first_pixel() == "102030ff"
            assert tick(game, 100) == 0
            pause(game, True)
            assert tick(game, 1000) == 0 and first_pixel() == "102030ff"
            pause(game, False)
            assert tick(game, 199) == 0
            assert tick(game, 1) == 1 and first_pixel() == "224466ff"

            click(game, 40, 40)
            pause(game, True)
            click(game, 40, 40)
            key(game, 13)
            assert tick(game, 1000) == 0 and first_pixel() == "224466ff"
            pause(game, False)
            assert tick(game, 0) == 0
            click(game, 40, 40)
            assert tick(game, 16) == 1 and first_pixel() == "446688ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-window-effect-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\nwindoweffect 10,1000\ngame\n*start\n"
            "setwindow 10,35,20,3,22,22,0,0,0,0,0,#303030,0,20,399,169\n"
            "bg #304050,1\nwait 100\ntexton\nclick\ntextoff\n"
            "bg #406080,10,1000\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            background = frame(game)
            assert tick(game, 100) == 1
            assert tick(game, 1000) == 1
            window = frame(game)
            assert window != background
            click(game, 40, 40)
            assert tick(game, 0) == 1 and frame(game) == window
            assert tick(game, 250) == 1
            closing = frame(game)
            assert closing != window and closing != background
            pause(game, True)
            assert tick(game, 1000) == 0 and frame(game) == closing
            pause(game, False)
            assert tick(game, 750) == 1
            assert frame(game) == background, "the next transition started with the closing window"
            assert tick(game, 1000) == 1 and frame(game)[:4].hex() == "406080ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-button-key-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nbg #102030,1\nmov %0,99\nbtnwait2 %0\n"
            "if %0=0 bg #224466,1\ngetenter\nbtnwait %1\n"
            "if %1=-19 bg #446688,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            key_event(game, 13, True)
            assert tick(game, 0) == 0
            pause(game, True)
            pause(game, False)
            key_event(game, 13, False)
            assert tick(game, 0) == 0, "release from before pause advanced the wait"

            key_event(game, 13, True)
            key_event(game, 13, False)
            assert tick(game, 0) == 1, "Enter with no hovered button did not advance"
            assert frame(game)[:4].hex() == "224466ff"
            key_event(game, 13, True)
            key_event(game, 13, False)
            assert tick(game, 0) == 1
            assert frame(game)[:4].hex() == "446688ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-button-navigation-") as directory:
        root = Path(directory)
        (root / "0.txt").write_text(
            "*define\nselectcolor #ff0000,#00ff00\ngame\n*start\nbg #102030,1\n"
            'csel "HHHH",*first,"HHHH",*second\n*customsel\n'
            "cselbtn 0,17,20,60\ncselbtn 1,23,20,120\nselectbtnwait %0\n"
            "if %0=17 cselgoto 0\nif %0=23 cselgoto 1\ngoto *wrong\n"
            "*first\nbg #224466,1\ngoto *next\n*second\nbg #446688,1\n"
            "*next\ngetcursor\nbtnwait2 %1\nif %1=-40 bg #6688aa,1\n"
            "usewheel\nbtnwait2 %2\nif %2=-2 bg #88aacc,1\nclick\nend\n"
            "*wrong\nbg #a01010,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"

        def highlighted(y):
            picture = frame(game)
            return any(
                picture[(row * 640 + x) * 4:(row * 640 + x + 1) * 4] == bytes.fromhex("ff0000ff")
                for row in range(y, y + 24)
                for x in range(20, 65)
            )

        try:
            assert tick(game, 0) == 1
            send_key(game, 40)
            assert tick(game, 0) == 1 and highlighted(60)
            send_key(game, 40)
            assert tick(game, 0) == 1 and highlighted(120)
            send_key(game, 40)
            assert tick(game, 0) == 1 and highlighted(60)
            move(game, 27, 123)
            assert tick(game, 0) == 1 and highlighted(120)
            send_key(game, 38)
            assert tick(game, 0) == 1 and highlighted(60)
            key_event(game, 13, True)
            pause(game, True)
            pause(game, False)
            key_event(game, 13, False)
            assert tick(game, 0) == 0 and highlighted(60)
            key_event(game, 13, True)
            wheel(game, True)
            assert tick(game, 0) == 0 and highlighted(60), "uncaptured wheel changed focus"
            key_event(game, 13, False)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "224466ff"
            send_key(game, 38)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "6688aaff"
            wheel(game, True)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "88aaccff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-button-waits-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nbg #102030,1\n"
            "btn 17,20,60,60,30,0,0\nbtn 23,20,120,60,30,0,0\n"
            "btnwait2 %0\ngetmousepos %4,%5\n"
            "if %0=23 if %4=50 if %5=135 bg #224466,1\n"
            "btnwait2 %6\ncheckkey %7,\"SPACE\"\n"
            "if %6=0 if %7=1 bg #334477,1\n"
            "btnwait2 %1\nif %1=23 bg #446688,1\n"
            "bclear\nbtn 31,20,120,60,30,0,0\n"
            "btnwait %2\nif %2=31 bg #6688aa,1\n"
            "btnwait2 %3\nif %3=0 bg #88aacc,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            move(game, 27, 70)
            send_key(game, 40)
            assert tick(game, 0) == 1

            send_key(game, 13)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "224466ff"
            send_key(game, 32)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "334477ff", (
                "Space should return 0 and SPACE with a button hovered"
            )
            click(game, 50, 135)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "446688ff", (
                "the hovered button should still accept a real click after Space"
            )

            for color, expected in [
                ("6688aaff", "replacement button at the same coordinates"),
                ("88aaccff", "empty hit after btnwait clears the button"),
            ]:
                send_key(game, 13)
                assert tick(game, 0) == 1 and frame(game)[:4].hex() == color, expected
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-history-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nbg #123456,1\n前のページ\\\n今のページ@\n"
            "systemcall lookback\nbg #aa3300,1\nclick\nend\n",
            encoding="utf-8-sig",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            key(game, 13)
            assert tick(game, 0) == 1
            key(game, 13)
            assert tick(game, 0) == 1
            newest = frame(game)
            key(game, 13)
            assert tick(game, 0) == 1
            earlier = frame(game)
            assert newest != earlier, "should navigate to an earlier page"
            key(game, 40)
            assert tick(game, 0) == 1
            original = frame(game)
            assert original != earlier, "should focus Back"

            pause(game, True)
            patch = '{"前のページ":"Translated previous page"}'.encode()
            assert set_translation(game, patch) == 0
            assert tick(game, 0) == 0 and frame(game) == original
            pause(game, False)
            assert tick(game, 0) == 1
            assert frame(game) != original, "active historical page did not refresh"
            assert set_translation(game, None) == 0
            assert tick(game, 0) == 1 and frame(game) == original
            key(game, 13)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "aa3300ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-hidden-sprite-btn-") as directory:
        root = Path(directory)
        cell0 = bytes((0x55, 0x44, 0x33)) * 32
        cell1 = bytes((0x00, 0x00, 0xFF)) * 32
        body = (cell0 + cell1) * 32
        header = b"BM" + struct.pack(
            "<I4xIIiiHH24x", 54 + len(body), 54, 40, 64, 32, 1, 24
        )
        (root / "btn.bmp").write_bytes(header + body)
        (root / "0.txt").write_text(
            "*define\ngame\n*start\nbg #102030,1\n"
            'lsph 1,":c/2;btn.bmp",20,30\nprint 1\n'
            'exbtn_d "C1"\nexbtn 1,7,"P1,1"\nbtnwait2 %0\n'
            'if %0=7 bg #224466,1\n'
            'transbtn\nexbtn_d "C1"\nexbtn 1,8,"P1,1"\nbtnwait2 %1\n'
            'if %1=0 bg #446688,1\nclick\nend\n',
            encoding="ascii",
        )
        game = open_game(os.fsencode(root))
        assert game, "could not start RNScripter Host"

        def btn_pixel():
            picture = frame(game)
            index = (40 * 640 + 30) * 4
            return picture[index:index + 4].hex()

        try:
            assert tick(game, 0) == 1 and btn_pixel() == "102030ff"
            move(game, 30, 40)
            assert tick(game, 0) == 1 and btn_pixel() == "ff0000ff"
            move(game, 100, 100)
            assert tick(game, 0) == 1 and btn_pixel() == "102030ff"
            send_key(game, 40)
            assert tick(game, 0) == 1 and btn_pixel() == "ff0000ff"
            send_key(game, 13)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "224466ff"

            move(game, 30, 40)
            assert tick(game, 0) == 0 and btn_pixel() == "224466ff"
            click(game, 30, 40)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "446688ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-spclclk-same-tick-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nbg #102030,1\n"
            "btn 17,20,60,40,30,0,0\nspclclk\nbtnwait2 %0\n"
            "if %0=17 bg #224466,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            move(game, 30, 70)
            key_event(game, 32, True)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "224466ff"
            key_event(game, 32, False)
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-f10-boundaries-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nbg #102030,1\n"
            "getfunction\nbtnwait %0\nif %0=-30 bg #224466,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            send_key(game, 121)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "224466ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-f10-automode-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\nautomode\nautomode_time 50\ngame\n*start\n"
            'bg #102030,1\n"line1"@\nisskip %0\nif %0=2 bg #224466,1\nclick\nend\n',
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            send_key(game, 121)
            assert tick(game, 0) == 1
            send_key(game, 13)
            assert tick(game, 0) == 1
            assert tick(game, 50) == 1 and frame(game)[:4].hex() == "224466ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-automode-button-press-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\ngame\n*start\nmenu_automode\nbg #102030,1\n"
            "btn 17,20,60,40,30,0,0\nbtntime 5000\nbtnwait2 %0\n"
            "isskip %1\nif %0=-2 & %1=0 bg #224466,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"
        try:
            assert tick(game, 0) == 1
            move(game, 30, 70)
            assert tick(game, 0) == 1
            pointer_button(game, 1, True, 30, 70)
            pointer_button(game, 1, False, 30, 70)
            assert tick(game, 0) == 0 and frame(game)[:4].hex() == "102030ff"
            assert tick(game, 5000) == 1 and frame(game)[:4].hex() == "224466ff"
        finally:
            close(game)

    with TemporaryDirectory(prefix="rnscripter-windowerase-choices-") as directory:
        (Path(directory) / "0.txt").write_text(
            "*define\nselectcolor #ff0000,#ff0000\n"
            'rmenu "Hide",windowerase\ngame\n*start\n'
            "bg #102030,1\ncsel \"HHHH\",*first\n*customsel\n"
            "cselbtn 0,17,20,60\nsystemcall windowerase\nselectbtnwait %0\n"
            "if %0=17 cselgoto 0\nend\n"
            '*first\nbg #224466,1\nselect "Choice",*second\n'
            "*second\nbg #446688,1\nclick\nend\n",
            encoding="ascii",
        )
        game = open_game(os.fsencode(directory))
        assert game, "could not start RNScripter Host"

        def has_red_choice():
            picture = frame(game)
            return any(
                picture[(row * 640 + x) * 4:(row * 640 + x + 1) * 4] == bytes.fromhex("ff0000ff")
                for row in range(60, 84)
                for x in range(20, 65)
            )

        try:
            assert tick(game, 0) == 1
            assert not has_red_choice(), "cselbtn should stay hidden during windowerase"
            click(game, 5, 5)
            assert tick(game, 0) == 1
            assert has_red_choice(), "cselbtn should appear after restoring dialogue"
            click(game, 27, 65)
            assert tick(game, 0) == 1 and frame(game)[:4].hex() == "224466ff"
            plain_choice_frame = frame(game)
            pointer_button(game, 2, True, 5, 5)
            pointer_button(game, 2, False, 5, 5)
            assert tick(game, 0) == 1
            send_key(game, 13)
            assert tick(game, 0) == 1
            erased = frame(game)
            assert erased[:4].hex() == "224466ff"
            assert all(
                erased[i:i + 4] == bytes.fromhex("224466ff")
                for i in range(0, len(erased), 4)
            ), "standard choice should be hidden during windowerase"
            click(game, 5, 5)
            assert tick(game, 0) == 1 and frame(game) == plain_choice_frame
        finally:
            close(game)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: python3 rnscripter_pause.py PATH_TO_RNSCRIPTER_HOST_DYLIB")
    verify_pause(sys.argv[1])
