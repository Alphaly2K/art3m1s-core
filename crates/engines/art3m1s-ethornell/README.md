# Ethornell adapter

The adapter projects Ethornell scene commands into the shared Art3m1s draw format. The macOS Host uses Metal to draw the frame and can present it through an IOSurface or return RGBA pixels. The Host opens the game's read-only resources and keeps writable data in the supplied save directory.

From the Art3m1s Core repository root, prepare a build as follows:

```sh
adapter=crates/engines/art3m1s-ethornell
git clone https://github.com/xmoezzz/ethornell-rs.git "$adapter/ethornell-rs"
git -C "$adapter/ethornell-rs" checkout --detach 39eb8f3ef98001b12a77b3afeed61dabca6e964e
git -C "$adapter/ethornell-rs" apply ../patches/external-frames.patch
cargo build --locked --manifest-path "$adapter/host/Cargo.toml"
```

The [Host C header](host/include/art3m1s_ethornell_host.h) defines the playback and presentation API. The adapter and pinned upstream are licensed under MPL-2.0. Distributions must include the upstream license and make the patched covered source available.

On macOS, use `python3 tools/host-smoke/ethornell_session.py PATH_TO_HOST_DYLIB` to verify playback, pause, and resume with a generated game.
