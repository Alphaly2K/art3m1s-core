# RNScripter scene adapter

This standalone crate projects a published RNScripter scene into the Art3m1s shared draw format. Supply decoded images and rasterized glyphs through `FrameAssets`. The Host supplies the target and submits the returned frame with the shared renderer. Use `project_interactive_frame_at` for scene effects and choice hit areas. Supply script time in milliseconds. Apply each returned effect to the composited prefix, then continue drawing in order.

From the Art3m1s Core repository root, point `RNSCRIPTER_SOURCE` to a Git repository containing the pinned RNScripter revision. Then run:

```sh
adapter=crates/engines/art3m1s-rnscripter
git clone "$RNSCRIPTER_SOURCE" "$adapter/rnscripter"
git -C "$adapter/rnscripter" checkout --detach ebcba22242ad4279aba3211ea794429d50d6e099
cargo test --locked --manifest-path "$adapter/Cargo.toml"
```

The adapter is MPL-2.0. The RNScripter checkout includes its LGPL-2.1-only license.

Build the macOS Host library with the same checkout.

```sh
cargo build --locked --manifest-path "$adapter/host/Cargo.toml"
```

The Host library provides the `arns_*` session API. Configure the save directory and translations before the first tick. The tick result identifies a new frame (`1`) or end of play (`2`). Read a new frame into a buffer of `width × height × 4` bytes. While paused, ticks return `0` and game input is ignored. Use `0` elapsed milliseconds for the first tick after resuming. Use `arns_sync_pointer` to refresh the pointer position after resuming without completing a script button wait.

On macOS, the Host may attach a stage-sized BGRA IOSurface with `arns_attach_iosurface`. Call `arns_present` to publish the latest rendered frame, then notify the texture consumer after it returns zero. The Host can present the last frame after reattaching while paused. Detach with `arns_detach_iosurface` or close the session before releasing or reusing the surface. RGBA readback is available without an attached surface.

After a tick, `arns_take_fullscreen_request` returns `1` for fullscreen, `0` for windowed, or `-1` if there is no request. Apply the request using the Host’s window rules before the next tick. Supply the current window state with `arns_set_fullscreen` at startup and after window changes.

On a macOS host with Metal, run `python3 tools/host-smoke/rnscripter_pause.py PATH_TO_RNSCRIPTER_HOST_DYLIB` from the Core repository root to verify pause and resume through the session API. The check generates its own script.

Use `tools/host-smoke/rnscripter_layers.py` and `tools/host-smoke/rnscripter_screenshot.py` with the same library argument to verify layer effects and scripted screenshot behavior on Metal. Use `tools/host-smoke/rnscripter_text_sprites.py` to check replacement of scripted text sprites and selection of the translated buttons.
