# LiveKit video packet-trailer decode failure — minimal repro

Reproduces the bug where a Foxglove remote-access video channel shows **bytes
received but no frames decoded** in the browser viewer — most reliably on a
low-complexity stream like `/video/gradient`.

## Theory being demonstrated

The Foxglove SDK publishes each video channel with the `user_timestamp`
packet-trailer feature enabled (`sdk/rust/foxglove/src/remote_access/session.rs`).
With it on, libwebrtc's send pipeline appends an `LKTS` trailer (a TLV blob) to
the tail of **every encoded video frame**, after the encoder and before
packetization.

That trailer is only stripped by a matching **native (C++) receive-side
transformer**. The browser viewer (livekit-client + the browser's native WebRTC
decoder) has **no such transformer** — nothing in the app strips `LKTS` or reads
the video `userTimestamp`. So the browser feeds the encoded bitstream *plus the
trailer bytes* straight into its H.264 decoder.

Whether the decoder tolerates the trailing bytes depends on the codec and the
encoder's bitstream layout:

- **Low-complexity content** (the scrolling `gradient`) produces tiny
  inter-frames, so the ~15-byte trailer is a large fraction of the frame and the
  decoder rejects it → **0 frames decoded**.
- **High-complexity content** (`testcard`) produces large frames the decoder
  decodes fine even with the trailer appended.
- Disabling the trailer, or switching to **VP9**, makes both decode.

## What this repro contains

- `src/main.rs` — a Rust publisher (uses the same `livekit`/`libwebrtc` crate
  versions as the SDK) that publishes two H.264 tracks:
  - **`gradient`** — scrolling grayscale gradient (mono → I420), like
    `/video/gradient`. Expected to fail to decode in the browser.
  - **`testcard`** — busy, every-pixel-changes pattern. Expected to decode fine.
  Both are published with `packet_trailer_features.user_timestamp = true`.
- `web/index.html` — a self-contained livekit-client viewer that subscribes to
  the tracks and polls `inbound-rtp` stats, highlighting any track that receives
  data but decodes 0 frames.

## Prerequisites

A local LiveKit dev server (devkey/secret):

```sh
docker run --rm -p 7880:7880 -p 7881:7881 -p 7882:7882/udp \
    livekit/livekit-server:v1.11 \
    --dev --bind 0.0.0.0 --node-ip 127.0.0.1
```

> **You must use the nvenc H.264 encoder to see the hard failure.** With the
> software H.264 encoder (OpenH264) the gradient typically still decodes (or
> recovers after a delay) even with the trailer; only the nvenc bitstream layout
> makes the browser decoder reject it permanently. See the build note below.

### Building with nvenc (required to reproduce)

`webrtc-sys`'s `build.rs` only compiles the nvenc encoder when it finds the CUDA
**driver** header at `$CUDA_HOME/include/cuda.h` (default `/usr/local/cuda`). If
it isn't found it prints `cuda.h not found; building without hardware
accelerated video codec support` and silently falls back to software H.264 — in
which case both tracks decode and the bug does **not** reproduce.

On a host with an NVIDIA GPU and the CUDA toolkit installed under `/usr`
(headers in `/usr/include`), point `CUDA_HOME` at it and force a `webrtc-sys`
rebuild:

```sh
cd livekit_packet_trailer
cargo clean -p webrtc-sys           # force webrtc-sys to recompile
CUDA_HOME=/usr cargo build          # must NOT print "cuda.h not found"
```

(Adjust `CUDA_HOME` to wherever `include/cuda.h` lives, e.g. `/usr/local/cuda`.)

## Run the publisher

```sh
cd livekit_packet_trailer
CUDA_HOME=/usr RUST_LOG=info cargo run    # H.264 (nvenc), user_timestamp trailer ON
```

Confirm nvenc is actually active by watching the encoder utilization while the
publisher runs:

```sh
nvidia-smi dmon -s u      # the "enc" column should be non-zero
```

Useful flags (A/B the theory):

```sh
cargo run -- --user-timestamp false   # trailer OFF  → gradient decodes
cargo run -- --codec vp9              # VP9          → gradient decodes
cargo run -- --simulcast true         # may force software encoder path
cargo run -- --gradient-only true     # publish only the failing track
```

## Run the viewer

Serve the `web/` directory (the viewer token is minted in-browser with a
bundled pure-JS HMAC, so no secure context is required, but `localhost` is
recommended):

```sh
cd web
python3 -m http.server 8000
```

Open <http://localhost:8000>, keep the defaults (they match the publisher), and
click **Connect**.

## What you should see

With the default (trailer ON, H.264):

| track    | packets | bytes | frames recv | frames decoded | verdict           |
| -------- | ------: | ----: | ----------: | -------------: | ----------------- |
| gradient |   climbing | climbing | climbing | **0**       | NO FRAMES DECODED |
| testcard |   climbing | climbing | climbing | climbing    | decoding          |

The `gradient` `<video>` stays black; `testcard` shows moving stripes. This is
the same signature as `chrome://webrtc-internals` (open it in parallel to
cross-check `framesReceived` vs `framesDecoded`).

Re-run the publisher with `--user-timestamp false` and reconnect: `gradient`
now reports a climbing `frames decoded` and renders.

## Confirms

Data is delivered end-to-end (packets/bytes/frames *received* all climb), so
this is **not** a track-publish, SFU, or subscription problem — it is a
**decode** failure caused by the un-stripped `LKTS` packet trailer in the
encoded bitstream handed to the browser decoder.
