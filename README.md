# LiveKit video packet-trailer decode failure — minimal repro

Reproduces the bug where a Foxglove remote-access video channel shows **bytes
received but no frames decoded** in the browser viewer — most reliably on a
low-complexity stream like `/video/gradient`.

## What this repro contains

- `src/main.rs` — a Rust publisher (uses the same `livekit`/`libwebrtc` crate
  versions as the SDK) that publishes two H.264 tracks:
  - **`gradient`** — scrolling grayscale gradient (mono → I420), like
    `/video/gradient`. Expected to fail to decode in the browser.
  - **`testcard`** — busy, every-pixel-changes pattern. Expected to decode fine.
    Both are published with `packet_trailer_features.user_timestamp = true`.
- `web/index.html` — a self-contained livekit-client viewer that subscribes to
  the tracks and polls `inbound-rtp` stats, highlighting any track that receives
  data but decodes 0 frames. It also wires up the livekit-client **packet-trailer
  worker** on the room (toggle: **Strip packet trailers**, on by default) which
  strips the `LKTS` trailer off encoded frames before the decoder — so the
  `gradient` track decodes correctly.

## Prerequisites

> **This does _not_ reproduce against a localhost LiveKit dev server — you must
> run it against the LiveKit Cloud SFU.** On a loopback path the bandwidth
> estimator ramps the publisher to a very high bitrate almost instantly, so even
> the low-complexity `gradient` track gets encoded into large frames and the
> ~15-byte `LKTS` trailer is a negligible fraction the browser decoder tolerates.
> Over a real (Cloud) network path the estimate stays bounded, the near-static
> gradient settles into tiny inter-frames, and the trailer becomes a large enough
> fraction that the decoder rejects them — `framesReceived` climbs but
> `framesDecoded` stays at 0. The SFU itself does nothing to the payload: the
> trailer is appended by the publisher's libwebrtc send pipeline and forwarded
> opaquely, so this is **not** a Cloud account setting — it's a side effect of
> realistic network conditions on the encoder's output.

You need a **LiveKit Cloud** project. From the
[Cloud dashboard](https://cloud.livekit.io) grab its:

- **Project URL** — `wss://<your-project>.livekit.cloud` (note `wss://`)
- **API key** — e.g. `APIxxxxxxxx`
- **API secret**

> **You must also use the nvenc H.264 encoder to see the hard failure.** With the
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

Point the publisher at your Cloud project via env vars (or the matching
`--url` / `--api-key` / `--api-secret` flags):

```sh
cd livekit_packet_trailer
CUDA_HOME=/usr RUST_LOG=info \
LIVEKIT_URL="wss://<your-project>.livekit.cloud" \
LIVEKIT_API_KEY="APIxxxxxxxx" \
LIVEKIT_API_SECRET="<your-secret>" \
cargo run                                # H.264 (nvenc), user_timestamp trailer ON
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

Open <http://localhost:8000>, then fill in the form with the **same Cloud
project credentials** you gave the publisher — set **Server URL** to
`wss://<your-project>.livekit.cloud` and the **API key** / **API secret** to your
Cloud values, keeping **Room** matching the publisher (`packet-trailer-repro`).
Click **Connect**.

> The viewer signs its JWT in-browser, so your Cloud API secret is exposed to
> anyone who loads the page. That's fine for a throwaway repro, but use a
> disposable Cloud project/secret — don't reuse production credentials.

## What you should see

To reproduce the failure, **uncheck "Strip packet trailers"** in the viewer
before connecting (publisher defaults: trailer ON, H.264):

| track    |  packets |    bytes | frames recv | frames decoded | verdict           |
| -------- | -------: | -------: | ----------: | -------------: | ----------------- |
| gradient | climbing | climbing |    climbing |          **0** | NO FRAMES DECODED |
| testcard | climbing | climbing |    climbing |       climbing | decoding          |

The `gradient` `<video>` stays black; `testcard` shows moving stripes. This is
the same signature as `chrome://webrtc-internals` (open it in parallel to
cross-check `framesReceived` vs `framesDecoded`).

Two ways to make `gradient` decode again:

- **Leave "Strip packet trailers" checked** (the default). The livekit-client
  packet-trailer worker removes the `LKTS` trailer before the decoder, so
  `gradient` reports a climbing `frames decoded` and renders.
- Re-run the publisher with `--user-timestamp false` and reconnect, so the
  trailer is never appended in the first place.

## Confirms

Data is delivered end-to-end (packets/bytes/frames _received_ all climb), so
this is **not** a track-publish, SFU, or subscription problem — it is a
**decode** failure caused by the un-stripped `LKTS` packet trailer in the
encoded bitstream handed to the browser decoder.
