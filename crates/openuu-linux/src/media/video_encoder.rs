//! Low-latency H.264 / HEVC Annex-B GStreamer video encoder with automatic hardware
//! probing (VA-API -> NVENC -> x264 / OpenH264 software fallback), dynamic resolution/bitrate
//! adaptation, dirty-frame skipping for X11 BGRx buffers, and direct `pipewiresrc` support
//! for Wayland Portal & GNOME Mutter streams.

use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::models::{
    ClientStreamQualityConfig, StreamNetworkTier, VIDEO_CODEC_H264, VIDEO_CODEC_HEVC,
    VIDEO_FLAG_KEYFRAME,
};

pub type EncodedFrameCallback = Arc<
    dyn Fn(
            u8,    // codec
            u8,    // flags
            u32,   // window_id
            u64,   // pts_us
            u16,   // reported_width (2x logical points)
            u16,   // reported_height (2x logical points)
            &[u8], // annex_b_data
        ) + Send
        + Sync,
>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamEncodeParams {
    pub enc_w: u32,
    pub enc_h: u32,
    pub reported_w: u16,
    pub reported_h: u16,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: u8,
}

/// Computes adaptive encoder dimensions, FPS, and bitrate matching OpenUU's wire convention
/// (`reported_w = round(logical_w * 2) & !1`).
#[allow(clippy::too_many_arguments)]
pub fn compute_stream_params(
    logical_w: f32,
    logical_h: f32,
    phys_w: u32,
    phys_h: u32,
    base_fps: u32,
    is_popover: bool,
    dyn_res: bool,
    tier: StreamNetworkTier,
    rtt_ms: u32,
    cong_level: u32,
    q: ClientStreamQualityConfig,
) -> StreamEncodeParams {
    let reported_w = (((logical_w * 2.0).round() as u32).max(2) & !1).min(65534) as u16;
    let reported_h = (((logical_h * 2.0).round() as u32).max(2) & !1).min(65534) as u16;

    let native_w = (if phys_w > 0 { phys_w } else { logical_w.round() as u32 }).max(64) & !1;
    let native_h = (if phys_h > 0 { phys_h } else { logical_h.round() as u32 }).max(64) & !1;

    let mut enc_w = native_w;
    let mut enc_h = native_h;

    if is_popover {
        if enc_w < 128 || enc_h < 128 {
            let scale = (128.0f32 / enc_w as f32).max(128.0f32 / enc_h as f32);
            enc_w = (((enc_w as f32 * scale).ceil() as u32).max(128)) & !1;
            enc_h = (((enc_h as f32 * scale).ceil() as u32).max(128)) & !1;
        }
    } else {
        let mut target_max_px: f32 = if dyn_res {
            match tier {
                StreamNetworkTier::Lan => 3200.0,
                StreamNetworkTier::WanDirect => {
                    if rtt_ms >= 140 || cong_level >= 2 {
                        1280.0
                    } else if rtt_ms >= 65 || cong_level == 1 {
                        1600.0
                    } else {
                        2560.0
                    }
                }
                StreamNetworkTier::WanRelay => {
                    if rtt_ms >= 260 || cong_level >= 2 {
                        1280.0
                    } else if rtt_ms >= 160 || cong_level == 1 {
                        1600.0
                    } else {
                        1920.0
                    }
                }
            }
        } else {
            match tier {
                StreamNetworkTier::WanRelay => 2560.0,
                _ => 3840.0,
            }
        };

        target_max_px = match q.mode {
            1 => target_max_px.max(if tier == StreamNetworkTier::Lan { 3200.0 } else { 2560.0 }),
            2 => target_max_px.min(1920.0),
            3 => target_max_px.min(1280.0),
            4 => target_max_px.min(960.0),
            _ => {
                if cong_level >= 2 {
                    target_max_px.min(1280.0)
                } else if cong_level == 1 {
                    target_max_px.min(1600.0)
                } else {
                    target_max_px
                }
            }
        };

        if q.max_long_edge > 0 {
            target_max_px = target_max_px.min(q.max_long_edge.max(640) as f32);
        }

        let max_edge = (native_w.max(native_h)).max(1) as f32;
        if max_edge > target_max_px {
            let scale = target_max_px / max_edge;
            enc_w = (((native_w as f32 * scale).round() as u32).max(64)) & !1;
            enc_h = (((native_h as f32 * scale).round() as u32).max(64)) & !1;
        }
    }

    let mut fps = match tier {
        StreamNetworkTier::Lan => base_fps.clamp(20, 60),
        StreamNetworkTier::WanDirect => {
            base_fps.clamp(20, if rtt_ms >= 95 || cong_level >= 1 { 30 } else { 45 })
        }
        StreamNetworkTier::WanRelay => {
            let relay_cap = if rtt_ms >= 250 || cong_level >= 2 {
                18
            } else if rtt_ms >= 160 || cong_level >= 1 {
                20
            } else {
                24
            };
            base_fps.max(15).min(relay_cap)
        }
    };
    fps = match q.mode {
        1 => fps.min(60),
        2 => fps.min(45),
        3 => fps.min(30),
        4 => fps.min(24),
        _ => if cong_level >= 2 { fps.min(24) } else { fps },
    };
    if q.max_fps > 0 {
        fps = fps.min(q.max_fps.max(15));
    }
    fps = fps.max(15);

    let pixels = (enc_w as u64) * (enc_h as u64);
    let fps_factor = 0.25 + 0.75 * (fps.clamp(20, 60) as f64 / 60.0);
    let mut kbps: u32 = match tier {
        StreamNetworkTier::Lan => (((pixels as f64 * 4.2).clamp(6_000_000.0, 16_000_000.0)
            * fps_factor)
            / 1000.0) as u32,
        StreamNetworkTier::WanDirect => (((pixels as f64 * 2.1).clamp(2_400_000.0, 6_500_000.0)
            * fps_factor)
            / 1000.0) as u32,
        StreamNetworkTier::WanRelay => ((pixels as f64 * 2.1).clamp(1_200_000.0, 4_900_000.0)
            / 1000.0) as u32,
    };
    if cong_level >= 2 {
        kbps = (kbps * 55 / 100).max(700);
    } else if cong_level == 1 {
        kbps = (kbps * 75 / 100).max(900);
    }
    if q.max_bitrate_kbps > 0 {
        kbps = kbps.min(q.max_bitrate_kbps.max(500));
    }

    let want_hevc = !q.hevc_unsupported
        && !is_popover
        && (q.prefer_hevc || matches!(q.mode, 3 | 4))
        && has_hevc_encoder();
    let codec = if want_hevc {
        VIDEO_CODEC_HEVC
    } else {
        VIDEO_CODEC_H264
    };

    StreamEncodeParams {
        enc_w,
        enc_h,
        reported_w,
        reported_h,
        fps,
        bitrate_kbps: kbps.max(600),
        codec,
    }
}

fn has_hevc_encoder() -> bool {
    let _ = gst::init();
    ["vah265lpenc", "vah265enc", "nvh265enc", "x265enc"]
        .iter()
        .any(|&name| gst::ElementFactory::find(name).is_some())
}

fn build_encoder_stage(codec: u8, bitrate_kbps: u32, fps: u32) -> Result<(u8, String), String> {
    let _ = gst::init();
    let gop = (fps * 2).max(30);
    let bps = bitrate_kbps * 1000;

    if codec == VIDEO_CODEC_HEVC {
        if gst::ElementFactory::find("vah265lpenc").is_some() {
            return Ok((
                VIDEO_CODEC_HEVC,
                format!(
                    "vah265lpenc bitrate={bitrate_kbps} key-int-max={gop} target-usage=7 ! \
                     h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
                ),
            ));
        }
        if gst::ElementFactory::find("vah265enc").is_some() {
            return Ok((
                VIDEO_CODEC_HEVC,
                format!(
                    "vah265enc bitrate={bitrate_kbps} key-int-max={gop} target-usage=7 ! \
                     h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
                ),
            ));
        }
        if gst::ElementFactory::find("nvh265enc").is_some() {
            return Ok((
                VIDEO_CODEC_HEVC,
                format!(
                    "nvh265enc bitrate={bitrate_kbps} gop-size={gop} preset=low-latency-hq zerolatency=true ! \
                     h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
                ),
            ));
        }
    }

    // H.264 hardware -> software cascade
    if gst::ElementFactory::find("vah264lpenc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "vah264lpenc bitrate={bitrate_kbps} key-int-max={gop} target-usage=7 ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("vah264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "vah264enc bitrate={bitrate_kbps} key-int-max={gop} target-usage=7 ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("nvh264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "nvh264enc bitrate={bitrate_kbps} gop-size={gop} preset=low-latency-hq zerolatency=true ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("openh264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "openh264enc bitrate={bps} gop-size={gop} complexity=low rate-control=bitrate usage-type=screen ! \
                 video/x-h264,profile=constrained-baseline ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("x264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "x264enc bitrate={bitrate_kbps} key-int-max={gop} tune=zerolatency speed-preset=ultrafast bframes=0 threads=4 ! \
                 video/x-h264,profile=constrained-baseline ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }

    Err("No H.264/HEVC GStreamer encoder plugin found (install gstreamer1.0-plugins-bad / ugly)".to_string())
}

/// Checks Annex-B byte-stream NALU headers to detect IDR/CRA keyframes reliably across
/// hardware & software encoders (in addition to `BufferFlags::DELTA_UNIT`).
pub fn is_annexb_keyframe(codec: u8, data: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 5 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let hdr = data[i + sc_len];
        if codec == VIDEO_CODEC_HEVC {
            let nal_type = (hdr >> 1) & 0x3F;
            // IDR_W_RADL(19), IDR_N_LP(20), CRA_NUT(21)
            if (19..=21).contains(&nal_type) {
                return true;
            }
        } else {
            let nal_type = hdr & 0x1F;
            // H.264 IDR slice = 5
            if nal_type == 5 {
                return true;
            }
        }
        i += sc_len + 1;
    }
    false
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Raw BGRx frame encoder used by X11 full-screen and `XComposite` single-window capture.
pub struct BgraVideoEncoder {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    params: StreamEncodeParams,
    actual_codec: u8,
    start_instant: Instant,
    last_hash: u64,
    frames_pushed: u64,
}

impl BgraVideoEncoder {
    pub fn new(
        window_id: u32,
        src_w: u32,
        src_h: u32,
        params: StreamEncodeParams,
        on_encoded: EncodedFrameCallback,
    ) -> Result<Self, String> {
        let _ = gst::init();
        let (actual_codec, enc_stage) =
            build_encoder_stage(params.codec, params.bitrate_kbps, params.fps)?;

        let scale_stage = if src_w != params.enc_w || src_h != params.enc_h {
            format!(
                "videoscale ! video/x-raw,width={},height={} ! ",
                params.enc_w, params.enc_h
            )
        } else {
            String::new()
        };

        let desc = format!(
            "appsrc name=src is-live=true format=time do-timestamp=true \
             caps=\"video/x-raw,format=BGRx,width={src_w},height={src_h},framerate={}/1\" ! \
             {scale_stage}videoconvert ! video/x-raw,format=I420 ! \
             {enc_stage} ! appsink name=sink sync=false max-buffers=4 drop=true emit-signals=true",
            params.fps
        );

        let elem = gst::parse::launch(&desc).map_err(|e| format!("encoder launch failed: {e}"))?;
        let pipeline = elem
            .dynamic_cast::<gst::Pipeline>()
            .map_err(|_| "encoder pipeline cast failed".to_string())?;
        let appsrc = pipeline
            .by_name("src")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSrc>().ok())
            .ok_or_else(|| "missing encoder appsrc".to_string())?;
        let appsink = pipeline
            .by_name("sink")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSink>().ok())
            .ok_or_else(|| "missing encoder appsink".to_string())?;

        let rep_w = params.reported_w;
        let rep_h = params.reported_h;

        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let is_delta = buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let data = map.as_slice();
                    if !data.is_empty() {
                        let kf = !is_delta || is_annexb_keyframe(actual_codec, data);
                        let flags = if kf { VIDEO_FLAG_KEYFRAME } else { 0 };
                        on_encoded(actual_codec, flags, window_id, now_us(), rep_w, rep_h, data);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("failed to start encoder pipeline: {e}"))?;

        Ok(Self {
            pipeline,
            appsrc,
            params,
            actual_codec,
            start_instant: Instant::now(),
            last_hash: 0,
            frames_pushed: 0,
        })
    }

    pub fn params(&self) -> StreamEncodeParams {
        self.params
    }

    pub fn actual_codec(&self) -> u8 {
        self.actual_codec
    }

    pub fn request_keyframe(&self) {
        let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
            .all_headers(true)
            .build();
        let _ = self.appsrc.send_event(ev);
    }

    /// Pushes a BGRx frame (`src_w * src_h * 4` bytes). Automatically skips identical idle frames
    /// unless `force_push` is true (e.g. keyframe requested or initial startup frames).
    pub fn push_bgrx_frame(&mut self, bgrx: &[u8], force_push: bool) -> Result<bool, String> {
        let hash = fast_sample_hash(bgrx);
        if !force_push && self.frames_pushed > 3 && hash == self.last_hash {
            return Ok(false);
        }
        self.last_hash = hash;

        if force_push {
            self.request_keyframe();
        }

        let mut buf = gst::Buffer::with_size(bgrx.len()).map_err(|e| e.to_string())?;
        {
            let buf_ref = buf.get_mut().ok_or_else(|| "buffer mut failed".to_string())?;
            let pts_ns = self.start_instant.elapsed().as_nanos() as u64;
            buf_ref.set_pts(gst::ClockTime::from_nseconds(pts_ns));
            let mut map = buf_ref.map_writable().map_err(|e| e.to_string())?;
            map.as_mut_slice().copy_from_slice(bgrx);
        }

        self.appsrc
            .push_buffer(buf)
            .map_err(|e| format!("appsrc push failed: {e}"))?;
        self.frames_pushed += 1;
        Ok(true)
    }
}

impl Drop for BgraVideoEncoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Direct PipeWire stream encoder used for Wayland `xdg-desktop-portal` and Ubuntu 26.04
/// GNOME Mutter `RecordWindow` streams.
pub struct PipeWireVideoEncoder {
    pipeline: gst::Pipeline,
    src_elem: gst::Element,
    stopped: Arc<AtomicBool>,
}

impl PipeWireVideoEncoder {
    pub fn new(
        window_id: u32,
        pipewire_node_id: u32,
        pipewire_fd: Option<RawFd>,
        params: StreamEncodeParams,
        on_encoded: EncodedFrameCallback,
    ) -> Result<Self, String> {
        let _ = gst::init();
        let (actual_codec, enc_stage) =
            build_encoder_stage(params.codec, params.bitrate_kbps, params.fps)?;

        let fd_prop = match pipewire_fd {
            Some(fd) if fd >= 0 => format!("fd={fd} "),
            _ => String::new(),
        };

        let desc = format!(
            "pipewiresrc name=pwsrc {fd_prop}path={pipewire_node_id} do-timestamp=true keepalive-time=1000 ! \
             videorate drop-only=true max-rate={} ! \
             videoscale ! videoconvert ! \
             video/x-raw,format=I420,width={},height={} ! \
             {enc_stage} ! appsink name=sink sync=false max-buffers=4 drop=true emit-signals=true",
            params.fps, params.enc_w, params.enc_h
        );

        let elem =
            gst::parse::launch(&desc).map_err(|e| format!("pipewiresrc launch failed: {e}"))?;
        let pipeline = elem
            .dynamic_cast::<gst::Pipeline>()
            .map_err(|_| "pipewire pipeline cast failed".to_string())?;
        let src_elem = pipeline
            .by_name("pwsrc")
            .ok_or_else(|| "missing pwsrc".to_string())?;
        let appsink = pipeline
            .by_name("sink")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSink>().ok())
            .ok_or_else(|| "missing appsink".to_string())?;

        let stopped = Arc::new(AtomicBool::new(false));
        let stop_cb = stopped.clone();
        let rep_w = params.reported_w;
        let rep_h = params.reported_h;

        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    if stop_cb.load(Ordering::Relaxed) {
                        return Err(gst::FlowError::Eos);
                    }
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let is_delta = buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let data = map.as_slice();
                    if !data.is_empty() {
                        let kf = !is_delta || is_annexb_keyframe(actual_codec, data);
                        let flags = if kf { VIDEO_FLAG_KEYFRAME } else { 0 };
                        on_encoded(actual_codec, flags, window_id, now_us(), rep_w, rep_h, data);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("failed to start PipeWire encoder pipeline: {e}"))?;

        Ok(Self {
            pipeline,
            src_elem,
            stopped,
        })
    }

    pub fn request_keyframe(&self) {
        let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
            .all_headers(true)
            .build();
        let _ = self.src_elem.send_event(ev);
    }
}

impl Drop for PipeWireVideoEncoder {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Fast strided FNV-1a sample hash across the frame buffer (~2048 samples) to detect unchanged
/// windows in < 20 microseconds without hashing every single pixel on 4K frames.
fn fast_sample_hash(buf: &[u8]) -> u64 {
    if buf.is_empty() {
        return 0;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    let step = (buf.len() / 2048).max(4) & !3;
    let mut idx = 0usize;
    while idx + 3 < buf.len() {
        // Ignore byte 3 (X/Alpha padding byte in BGRx)
        h ^= buf[idx] as u64;
        h = h.wrapping_mul(0x100000001b3);
        h ^= buf[idx + 1] as u64;
        h = h.wrapping_mul(0x100000001b3);
        h ^= buf[idx + 2] as u64;
        h = h.wrapping_mul(0x100000001b3);
        idx += step;
    }
    h
}
