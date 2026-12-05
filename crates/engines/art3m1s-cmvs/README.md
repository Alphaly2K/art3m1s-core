# CMVS / CVNS adapter

The adapter projects CMVS and CVNS scenes and decoded video frames into the shared Art3m1s draw format. The macOS Host uses Metal to draw each frame and can present through an IOSurface or return RGBA pixels. The Host reads the game's read-only resources, writes isolated per-game saves and preferences into the supplied save directory, and handles system fonts, input, and audio playback.

From the Art3m1s Core repository root, prepare a build as follows:

```sh
adapter=crates/engines/art3m1s-cmvs
git clone https://github.com/Shizuku-in/cmvs-rs.git "$adapter/cmvs-rs"
git -C "$adapter/cmvs-rs" checkout --detach 4f893928b0147a3424cccb299d87a56bfbf47a32
cargo build --locked --manifest-path "$adapter/host/Cargo.toml"
```

The [Host C header](host/include/art3m1s_cmvs_host.h) defines the playback, input, and presentation API. The adapter and macOS Host are licensed under MPL-2.0, while the pinned upstream `cmvs-rs` crates are licensed under `MIT OR Apache-2.0`. Distributions must include the upstream licenses and retain the attribution and third-party dependency notices in `cmvs-rs/THIRD_PARTY_NOTICES.txt`.

On macOS, run `python3 tools/host-smoke/cmvs_session.py PATH_TO_HOST_DYLIB` to verify rendering, deferred capture, pause/resume, IOSurface presentation, and save isolation with a generated synthetic CMVS project.
