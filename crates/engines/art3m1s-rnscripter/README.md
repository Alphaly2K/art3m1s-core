# RNScripter scene adapter

This standalone crate projects a published RNScripter scene into the Art3m1s shared draw format. Supply decoded images and rasterized glyphs through `FrameAssets`. The Host supplies the target and submits the returned frame with the shared renderer.

From the Art3m1s Core repository root, point `RNSCRIPTER_SOURCE` to a Git repository containing the pinned RNScripter revision. Then run:

```sh
adapter=crates/engines/art3m1s-rnscripter
git clone "$RNSCRIPTER_SOURCE" "$adapter/rnscripter"
git -C "$adapter/rnscripter" checkout --detach a1b4bedc35693b08ed7d1f92083b3006cb60aacc
cargo test --locked --manifest-path "$adapter/Cargo.toml"
```

The adapter is MPL-2.0. The RNScripter checkout includes its LGPL-2.1-only license.

Build the macOS Host library with the same checkout.

```sh
cargo build --locked --manifest-path "$adapter/host/Cargo.toml"
```

The Host library provides the `arns_*` session API. Configure the save directory and translations before the first tick. The tick result identifies a new frame (`1`) or end of play (`2`). Read a new frame into a buffer of `width × height × 4` bytes. Use `0` elapsed milliseconds for the first tick after a pause.
