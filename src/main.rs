//! Minimal reproduction of the LiveKit video packet-trailer decode failure.
//!
//! Background
//! ----------
//! The Foxglove remote-access gateway publishes each video channel with the
//! `user_timestamp` packet-trailer feature enabled (see
//! `sdk/rust/foxglove/src/remote_access/session.rs`). With that feature on, the
//! LiveKit/libwebrtc send pipeline appends an `LKTS` trailer (a TLV blob) to the
//! tail of *every encoded video frame*, after the encoder and before
//! packetization. The intent is to carry the original capture timestamp in-band.
//!
//! The trailer is only stripped again by a matching *native* (C++) receive-side
//! transformer. A browser viewer (livekit-client + the browser's native WebRTC
//! decoder) has no such transformer: it feeds the encoded bitstream — including
//! the appended trailer bytes — straight to its H.264 decoder. Whether the
//! decoder tolerates those trailing bytes depends on the codec and on how the
//! encoder laid out the bitstream, which is why the failure is so fragile.
//!
//! This program publishes two H.264 video tracks to a LiveKit room:
//!   * `gradient`  — a near-static scrolling grayscale gradient (mono → I420 with
//!                   neutral chroma), mimicking `/video/gradient`. Low motion ⇒
//!                   tiny inter-frames ⇒ the appended trailer is a large fraction
//!                   of the frame and the browser decoder typically rejects it.
//!   * `testcard`  — a busy, every-pixel-changes pattern. Large frames that the
//!                   decoder happily decodes even with the trailer appended.
//!
//! Point the web app (../web) at the same room and watch `chrome://webrtc-internals`
//! (or the in-page stats): the `gradient` track shows bytes/packets received but
//! `framesDecoded` stuck at 0, while `testcard` decodes normally.
//!
//! A/B the theory by flipping the trailer off:
//!   cargo run -- --user-timestamp false      # both tracks now decode
//!   cargo run -- --codec vp9                  # VP9 decoder tolerates the trailer
//!
//! Defaults target a `livekit-server --dev` instance (devkey/secret).

use anyhow::Result;
use clap::Parser;
use livekit::options::{PacketTrailerFeatures, TrackPublishOptions, VideoCodec};
use livekit::prelude::*;
use livekit::webrtc::video_frame::{FrameMetadata, I420Buffer, VideoFrame, VideoRotation};
use livekit::webrtc::video_source::native::NativeVideoSource;
use livekit::webrtc::video_source::{RtcVideoSource, VideoResolution};
use livekit_api::access_token;
use log::info;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser, Debug, Clone)]
#[command(about = "Reproduce the LiveKit video packet-trailer decode failure")]
struct Args {
    /// LiveKit server URL.
    #[arg(long, env = "LIVEKIT_URL", default_value = "ws://localhost:7880")]
    url: String,

    /// LiveKit API key (dev server default: "devkey").
    #[arg(long, env = "LIVEKIT_API_KEY", default_value = "devkey")]
    api_key: String,

    /// LiveKit API secret (dev server default: "secret").
    #[arg(long, env = "LIVEKIT_API_SECRET", default_value = "secret")]
    api_secret: String,

    /// Room name. Must match the web app.
    #[arg(long, default_value = "packet-trailer-repro")]
    room: String,

    /// Publisher participant identity.
    #[arg(long, default_value = "device")]
    identity: String,

    #[arg(long, default_value_t = 960)]
    width: u32,

    #[arg(long, default_value_t = 540)]
    height: u32,

    #[arg(long, default_value_t = 30)]
    fps: u32,

    /// Video codec: h264 | vp8 | vp9 | av1 | h265.
    #[arg(long, default_value = "h264")]
    codec: String,

    /// Enable the `user_timestamp` packet trailer (the suspected culprit).
    /// Set to `false` to confirm the theory: `--user-timestamp false`.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    user_timestamp: bool,

    /// Publish with simulcast (note: hardware H.264/nvenc generally can't
    /// simulcast, so this can force a software encoder path).
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    simulcast: bool,

    /// Only publish the gradient track (skip the busy control track).
    #[arg(long, default_value_t = false)]
    gradient_only: bool,
}

#[derive(Clone, Copy)]
enum Pattern {
    /// Scrolling grayscale gradient (mimics `/video/gradient`). Low complexity.
    Gradient,
    /// Busy, every-pixel-changes pattern. High complexity control track.
    TestCard,
}

fn parse_codec(s: &str) -> VideoCodec {
    match s.to_ascii_lowercase().as_str() {
        "vp8" => VideoCodec::VP8,
        "vp9" => VideoCodec::VP9,
        "av1" => VideoCodec::AV1,
        "h265" | "hevc" => VideoCodec::H265,
        _ => VideoCodec::H264,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();

    let token = access_token::AccessToken::with_api_key(&args.api_key, &args.api_secret)
        .with_identity(&args.identity)
        .with_name(&args.identity)
        .with_grants(access_token::VideoGrants {
            room_join: true,
            room: args.room.clone(),
            can_publish: true,
            can_subscribe: true,
            ..Default::default()
        })
        .to_jwt()?;

    info!("connecting to {} (room='{}', identity='{}')", args.url, args.room, args.identity);
    let mut room_options = RoomOptions::default();
    room_options.auto_subscribe = false;
    let (room, _events) = Room::connect(&args.url, &token, room_options).await?;
    let room = Arc::new(room);
    info!("connected: {}", room.name());

    let codec = parse_codec(&args.codec);
    info!(
        "publish options: codec={} user_timestamp(packet trailer)={} simulcast={}",
        codec.as_str(),
        args.user_timestamp,
        args.simulcast
    );

    publish_track(room.clone(), &args, "gradient", codec, Pattern::Gradient).await?;
    if !args.gradient_only {
        publish_track(room.clone(), &args, "testcard", codec, Pattern::TestCard).await?;
    }

    info!("publishing {} fps {}x{}. Open the web app and watch decode stats. Ctrl-C to stop.", args.fps, args.width, args.height);
    tokio::signal::ctrl_c().await?;
    info!("shutting down");
    let _ = room.close().await;
    Ok(())
}

async fn publish_track(
    room: Arc<Room>,
    args: &Args,
    name: &'static str,
    codec: VideoCodec,
    pattern: Pattern,
) -> Result<()> {
    let source = NativeVideoSource::new(VideoResolution { width: args.width, height: args.height }, false);
    let track = LocalVideoTrack::create_video_track(name, RtcVideoSource::Native(source.clone()));

    let mut packet_trailer_features = PacketTrailerFeatures::default();
    packet_trailer_features.user_timestamp = args.user_timestamp;

    let opts = TrackPublishOptions {
        source: TrackSource::Camera,
        video_codec: codec,
        packet_trailer_features,
        simulcast: args.simulcast,
        ..Default::default()
    };

    room.local_participant()
        .publish_track(LocalTrack::Video(track), opts)
        .await?;
    info!("published track '{name}'");

    let (w, h, fps, user_ts) = (args.width, args.height, args.fps, args.user_timestamp);
    tokio::spawn(async move {
        capture_loop(source, w, h, fps, pattern, user_ts).await;
    });
    Ok(())
}

async fn capture_loop(
    source: NativeVideoSource,
    w: u32,
    h: u32,
    fps: u32,
    pattern: Pattern,
    user_ts_enabled: bool,
) {
    let mut interval = tokio::time::interval(Duration::from_micros(1_000_000 / fps.max(1) as u64));
    let mut frame = VideoFrame {
        rotation: VideoRotation::VideoRotation0,
        timestamp_us: 0,
        frame_metadata: None,
        buffer: I420Buffer::new(w, h),
    };
    let wu = w as usize;
    let hu = h as usize;
    let mut n: u64 = 0;

    loop {
        interval.tick().await;

        {
            let (sy, su, sv) = frame.buffer.strides();
            let (data_y, data_u, data_v) = frame.buffer.data_mut();
            match pattern {
                Pattern::Gradient => {
                    render_gradient(n, wu, hu, sy as usize, data_y, su as usize, data_u, sv as usize, data_v)
                }
                Pattern::TestCard => {
                    render_testcard(n, wu, hu, sy as usize, data_y, su as usize, data_u, sv as usize, data_v)
                }
            }
        }

        // Mirror the SDK: timestamp_us = capture_ns / 1000, and stash the full
        // nanosecond capture time in the packet-trailer `user_timestamp` field.
        let now_ns = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
        frame.timestamp_us = (now_ns / 1000) as i64;
        frame.frame_metadata = if user_ts_enabled {
            Some(FrameMetadata { user_timestamp: Some(now_ns), frame_id: None })
        } else {
            None
        };

        source.capture_frame(&frame);
        n += 1;
    }
}

/// Scrolling horizontal grayscale gradient with neutral (128) chroma.
/// Low spatial + temporal complexity ⇒ tiny encoded inter-frames.
#[allow(clippy::too_many_arguments)]
fn render_gradient(
    n: u64,
    w: usize,
    h: usize,
    stride_y: usize,
    data_y: &mut [u8],
    stride_u: usize,
    data_u: &mut [u8],
    stride_v: usize,
    data_v: &mut [u8],
) {
    let offset = (n as usize) % w;
    for y in 0..h {
        let row = y * stride_y;
        for x in 0..w {
            data_y[row + x] = (((x + offset) % w) * 255 / w) as u8;
        }
    }
    let cw = (w + 1) / 2;
    let ch = (h + 1) / 2;
    for y in 0..ch {
        let ru = y * stride_u;
        let rv = y * stride_v;
        for x in 0..cw {
            data_u[ru + x] = 128;
            data_v[rv + x] = 128;
        }
    }
}

/// Busy, high-frequency pattern where (nearly) every pixel changes each frame,
/// producing large encoded frames. Decodes fine even with the trailer appended.
#[allow(clippy::too_many_arguments)]
fn render_testcard(
    n: u64,
    w: usize,
    h: usize,
    stride_y: usize,
    data_y: &mut [u8],
    stride_u: usize,
    data_u: &mut [u8],
    stride_v: usize,
    data_v: &mut [u8],
) {
    let f = n as usize;
    for y in 0..h {
        let row = y * stride_y;
        for x in 0..w {
            // Fine moving diagonal stripes: high spatial frequency + motion.
            let stripe = (((x + y + f * 5) >> 2) & 1) as u8;
            data_y[row + x] = if stripe == 0 { 16 } else { 235 };
        }
    }
    let cw = (w + 1) / 2;
    let ch = (h + 1) / 2;
    for y in 0..ch {
        let ru = y * stride_u;
        let rv = y * stride_v;
        for x in 0..cw {
            data_u[ru + x] = ((x + f) & 0xFF) as u8;
            data_v[rv + x] = ((y + f) & 0xFF) as u8;
        }
    }
}
