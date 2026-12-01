# RNScripter scene adapter

This standalone crate projects a published RNScripter scene into the Art3m1s shared draw format. Supply decoded images and rasterized glyphs through `FrameAssets`. The Host supplies the target and submits the returned frame with the shared renderer.

From the Art3m1s Core repository root, point `RNSCRIPTER_SOURCE` to a Git repository containing the pinned RNScripter revision. Then run:

```sh
adapter=crates/engines/art3m1s-rnscripter
git clone "$RNSCRIPTER_SOURCE" "$adapter/rnscripter"
git -C "$adapter/rnscripter" checkout --detach f2ff21722fbd81cc95a52f459d00573be51c5498
cargo test --locked --manifest-path "$adapter/Cargo.toml"
```

The adapter is MPL-2.0. The RNScripter checkout includes its LGPL-2.1-only license.
