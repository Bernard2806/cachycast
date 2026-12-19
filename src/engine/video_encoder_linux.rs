//! Codificador de vídeo en Linux mediante GStreamer (NVENC / VAAPI / x264 / x265).

use super::flv::{self, MediaPacket};
use super::sys::{PIXEL_FORMAT_BGRA, PixelBuffer};
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::{Result, anyhow, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[derive(Clone, Debug)]
pub struct VideoEncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_sec: u32,
    pub kind: EncoderKind,
    pub profile: H264Profile,
    pub rate_control: RateControl,
    pub real_time: bool,
    #[allow(dead_code)]
    pub quality: Option<f32>,
}

pub type PacketSink = Box<dyn Fn(MediaPacket) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeNeed {
    Now,
    Recovery,
}

pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct FrameTick {
    pub index: u64,
    pub fps: u32,
    pub align: u64,
}

const RECOVERY_MAX_WAIT_SEC: u64 = 3;
const NO_GOP: u64 = u64::MAX;

pub struct KeyframeClock(Mutex<ClockState>);

struct ClockState {
    now: bool,
    recovery: bool,
    last_gop: u64,
    last_key_tick: u64,
    decided: Option<(u64, bool)>,
}

impl KeyframeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(ClockState {
            now: true,
            recovery: false,
            last_gop: NO_GOP,
            last_key_tick: NO_GOP,
            decided: None,
        })))
    }

    fn request(&self, need: KeyframeNeed) {
        let mut state = self.0.lock();
        match need {
            KeyframeNeed::Now => state.now = true,
            KeyframeNeed::Recovery => state.recovery = true,
        }
    }

    fn decide(&self, tick: FrameTick, keyframe_sec: u32) -> bool {
        let mut state = self.0.lock();
        if let Some((index, keyframe)) = state.decided
            && index == tick.index
        {
            return keyframe;
        }
        if !tick.index.is_multiple_of(tick.align.max(1)) {
            return false;
        }
        let fps = u64::from(tick.fps.max(1));
        let gop_ticks = (fps * u64::from(keyframe_sec.clamp(1, 10))).max(1);
        let gop = tick.index / gop_ticks;
        let scheduled = std::mem::replace(&mut state.last_gop, gop) != gop;
        let next_gop_tick = (gop + 1) * gop_ticks;
        let long_wait = next_gop_tick.saturating_sub(tick.index) > fps * RECOVERY_MAX_WAIT_SEC;
        let min_gap = state.last_key_tick == NO_GOP || tick.index.saturating_sub(state.last_key_tick) >= fps;
        let keyframe = scheduled || state.now || (state.recovery && long_wait && min_gap);
        if keyframe {
            state.now = false;
            state.recovery = false;
            state.last_key_tick = tick.index;
        }
        state.decided = Some((tick.index, keyframe));
        keyframe
    }
}

struct GstEncoder {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    appsink: gst_app::AppSink,
    encoder: gst::Element,
    in_width: u32,
    in_height: u32,
    in_format: gst_video::VideoFormat,
    pushed: u64,
}

pub struct VideoEncoder {
    cfg: VideoEncoderConfig,
    gst: Mutex<GstEncoder>,
    keyframes: Arc<KeyframeClock>,
    bitrate_kbps: AtomicU32,
    hardware: bool,
    encoded: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    pub fn new_in_group(
        cfg: &VideoEncoderConfig,
        track: u8,
        input_size: (u32, u32),
        sink: PacketSink,
        keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        gst::init().map_err(|e| anyhow!("GStreamer init: {e}"))?;
        let kbps = cfg.bitrate_kbps.max(100);
        let encoded = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicU64::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let sink_cb = Arc::new(sink);

        let candidates: &[(&str, bool)] = match cfg.kind {
            EncoderKind::H264Hardware => &[
                ("nvh264enc", true),
                ("vah264enc", true),
                ("vaapih264enc", true),
                ("x264enc", false),
                ("openh264enc", false),
            ],
            EncoderKind::H264Software => &[("x264enc", false), ("openh264enc", false)],
            EncoderKind::HevcHardware => &[
                ("nvh265enc", true),
                ("vah265enc", true),
                ("vaapih265enc", true),
                ("x265enc", false),
            ],
        };

        let mut last_err = None;
        for &(name, hw) in candidates {
            match build_gst_pipeline(cfg, name, kbps, track, input_size, &sink_cb, &encoded, &stopped) {
                Ok(gst_enc) => {
                    log::info!(
                        "Codificador de vídeo Linux iniciado: {name} ({}×{} @ {} fps, {} kbps, hw={hw})",
                        cfg.width,
                        cfg.height,
                        cfg.fps,
                        kbps
                    );
                    return Ok(Self {
                        cfg: cfg.clone(),
                        gst: Mutex::new(gst_enc),
                        keyframes,
                        bitrate_kbps: AtomicU32::new(kbps),
                        hardware: hw,
                        encoded,
                        failed,
                        stopped,
                    });
                }
                Err(e) => {
                    log::warn!("Codificador {name} no disponible o rechazó la sesión ({e}); probando alternativa");
                    last_err = Some(e);
                }
            }
        }

        bail!(
            "No se pudo iniciar ningún codificador para {}: {}",
            cfg.kind.label(),
            last_err.map_or_else(|| "sin plugins disponibles".into(), |e| e.to_string())
        )
    }

    pub fn hardware(&self) -> Option<bool> {
        Some(self.hardware)
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let kbps = kbps.clamp(100, 500_000);
        let g = self.gst.lock();
        if g.encoder.find_property("bitrate").is_some() {
            g.encoder.set_property("bitrate", kbps);
            self.bitrate_kbps.store(kbps, Ordering::Relaxed);
            return true;
        }
        false
    }

    pub fn request(&self, need: KeyframeNeed) {
        self.keyframes.request(need);
    }

    #[cfg(test)]
    pub fn encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64) -> bool {
        let fps = self.cfg.fps.max(1);
        let tick = FrameTick { index: pts_ms * u64::from(fps) / 1000, fps, align: 1 };
        self.encode_at(frame, pts_ms, duration_ms, tick)
    }

    pub fn encode_at(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, tick: FrameTick) -> bool {
        let keyframe = self.keyframes.decide(tick, self.cfg.keyframe_sec);
        let mut g = self.gst.lock();
        let w = frame.width() as u32;
        let h = frame.height() as u32;
        if w < 2 || h < 2 {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let fmt = if frame.pixel_format() == PIXEL_FORMAT_BGRA {
            gst_video::VideoFormat::Bgra
        } else {
            gst_video::VideoFormat::Nv12
        };

        if g.in_width != w || g.in_height != h || g.in_format != fmt {
            if let Ok(info) = gst_video::VideoInfo::builder(fmt, w, h)
                .fps(gst::Fraction::new(self.cfg.fps.max(1) as i32, 1))
                .build()
                && let Ok(caps) = info.to_caps()
            {
                g.appsrc.set_caps(Some(&caps));
                g.in_width = w;
                g.in_height = h;
                g.in_format = fmt;
            }
        }

        // El primer frame ya es un keyframe; sólo enviamos ForceKeyUnit a partir del segundo,
        // usando UpstreamForceKeyUnitEvent por el pad de appsink (recomendado por gstreamer-rs).
        if keyframe
            && g.pushed > 0
            && let Some(pad) = g.appsink.static_pad("sink")
        {
            pad.push_event(gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build());
        }

        let Some(lock) = frame.lock_read() else {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return false;
        };

        let buf_result = if fmt == gst_video::VideoFormat::Bgra {
            let Some(p0) = lock.plane(0) else {
                self.failed.fetch_add(1, Ordering::Relaxed);
                return false;
            };
            let row_bytes = (w as usize) * 4;
            let total = row_bytes * (h as usize);
            gst::Buffer::with_size(total).map(|mut b| {
                if let Some(bm) = b.get_mut() {
                    bm.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                    bm.set_duration(gst::ClockTime::from_mseconds(duration_ms.max(1)));
                    if let Ok(mut map) = bm.map_writable() {
                        let dst = map.as_mut_slice();
                        for y in 0..(h as usize) {
                            let src_row = p0.row(y, row_bytes);
                            dst[y * row_bytes..y * row_bytes + src_row.len()].copy_from_slice(src_row);
                        }
                    }
                }
                b
            })
        } else {
            let (Some(p0), Some(p1)) = (lock.plane(0), lock.plane(1)) else {
                self.failed.fetch_add(1, Ordering::Relaxed);
                return false;
            };
            let y_size = (w as usize) * (h as usize);
            let uv_w = (w as usize).div_ceil(2) * 2;
            let uv_h = (h as usize).div_ceil(2);
            let uv_size = uv_w * uv_h;
            gst::Buffer::with_size(y_size + uv_size).map(|mut b| {
                if let Some(bm) = b.get_mut() {
                    bm.set_pts(gst::ClockTime::from_mseconds(pts_ms));
                    bm.set_duration(gst::ClockTime::from_mseconds(duration_ms.max(1)));
                    if let Ok(mut map) = bm.map_writable() {
                        let dst = map.as_mut_slice();
                        for y in 0..(h as usize) {
                            let src_row = p0.row(y, w as usize);
                            dst[y * (w as usize)..y * (w as usize) + src_row.len()].copy_from_slice(src_row);
                        }
                        for y in 0..uv_h {
                            let src_row = p1.row(y, uv_w);
                            let off = y_size + y * uv_w;
                            dst[off..off + src_row.len()].copy_from_slice(src_row);
                        }
                    }
                }
                b
            })
        };

        let Ok(buffer) = buf_result else {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return false;
        };

        let ok = g.appsrc.push_buffer(buffer).is_ok();
        if ok {
            g.pushed = g.pushed.saturating_add(1);
        } else {
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    pub fn frames_encoded(&self) -> u64 {
        self.encoded.load(Ordering::Relaxed)
    }

    pub fn frames_failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let g = self.gst.lock();
        g.appsink.set_callbacks(gst_app::AppSinkCallbacks::builder().build());
        let _ = g.pipeline.send_event(gst::event::FlushStart::new());
        let _ = g.appsrc.end_of_stream();
        let _ = g.pipeline.set_state(gst::State::Null);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_gst_pipeline(
    cfg: &VideoEncoderConfig,
    encoder_name: &'static str,
    kbps: u32,
    track: u8,
    input_size: (u32, u32),
    sink_cb: &Arc<PacketSink>,
    encoded: &Arc<AtomicU64>,
    stopped: &Arc<AtomicBool>,
) -> Result<GstEncoder> {
    let gop = (cfg.fps.max(1) * cfg.keyframe_sec.clamp(1, 10)) as i32;
    let hevc = cfg.kind.is_hevc();
    let encoder = gst::ElementFactory::make(encoder_name).build()?;
    configure_encoder(&encoder, encoder_name, cfg, kbps, gop);

    let pipeline = gst::Pipeline::new();
    let in_w = input_size.0.max(2);
    let in_h = input_size.1.max(2);
    let in_format = gst_video::VideoFormat::Nv12;

    let appsrc = gst_app::AppSrc::builder()
        .name("vid-src")
        .format(gst::Format::Time)
        .is_live(false)
        .build();
    let src_info = gst_video::VideoInfo::builder(in_format, in_w, in_h)
        .fps(gst::Fraction::new(cfg.fps.max(1) as i32, 1))
        .build()
        .map_err(|e| anyhow!("VideoInfo src: {e}"))?;
    appsrc.set_caps(Some(&src_info.to_caps().map_err(|e| anyhow!("src caps: {e}"))?));

    let convert = gst::ElementFactory::make("videoconvert").build()?;
    let scale = gst::ElementFactory::make("videoscale").build()?;
    let scale_caps = gst::ElementFactory::make("capsfilter").build()?;
    // No fijar `format=NV12`: `x265enc` y `openh264enc` requieren `I420`, mientras
    // NVENC/VAAPI/`x264enc` siguen negociando `NV12` directamente vía `videoconvert`.
    scale_caps.set_property(
        "caps",
        gst::Caps::builder("video/x-raw")
            .field("width", cfg.width.max(2) as i32)
            .field("height", cfg.height.max(2) as i32)
            .build(),
    );

    let parser = gst::ElementFactory::make(if hevc { "h265parse" } else { "h264parse" }).build()?;
    if parser.find_property("config-interval").is_some() {
        parser.set_property("config-interval", -1i32);
    }

    let out_caps = gst::ElementFactory::make("capsfilter").build()?;
    if hevc {
        out_caps.set_property(
            "caps",
            gst::Caps::builder("video/x-h265")
                .field("stream-format", "hvc1")
                .field("alignment", "au")
                .build(),
        );
    } else {
        out_caps.set_property(
            "caps",
            gst::Caps::builder("video/x-h264")
                .field("stream-format", "avc")
                .field("alignment", "au")
                .build(),
        );
    }

    let appsink = gst_app::AppSink::builder()
        .name("vid-sink")
        .sync(false)
        .max_buffers(32)
        .build();

    let last_config = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink_cb = sink_cb.clone();
    let enc_count = encoded.clone();
    let stop_flag = stopped.clone();

    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |appsink| {
                if stop_flag.load(Ordering::Relaxed) {
                    return Err(gst::FlowError::Eos);
                }
                let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buffer) = sample.buffer() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);

                // Usa el segmento de GStreamer (`to_running_time`) para deshacer el
                // desplazamiento interno de `GstVideoEncoder` (p. ej. +1000000 h).
                let seg = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>());
                let to_ms = |t: Option<gst::ClockTime>| -> Option<u64> {
                    let t = t?;
                    if let Some(seg) = seg
                        && let Some(rt) = seg.to_running_time(t)
                    {
                        return Some(rt.mseconds());
                    }
                    Some(t.mseconds())
                };
                let pts_ms = to_ms(buffer.pts()).unwrap_or(0);
                let dts_ms = to_ms(buffer.dts()).unwrap_or(pts_ms);
                let ts_ms = dts_ms as u32;
                let cts = (pts_ms as i64 - dts_ms as i64).clamp(0, 10_000) as i32;

                if keyframe
                    && let Some(caps) = sample.caps()
                    && let Some(s) = caps.structure(0)
                    && let Ok(codec_buf) = s.get::<gst::Buffer>("codec_data")
                    && let Ok(map) = codec_buf.map_readable()
                {
                    let config = map.as_slice();
                    let mut last = last_config.lock();
                    if *last != config {
                        let mut header = flv::video_sequence_header_track(config, hevc, track);
                        header.ts_ms = ts_ms;
                        (sink_cb)(header);
                        last.clear();
                        last.extend_from_slice(config);
                    }
                }

                if let Ok(map) = buffer.map_readable() {
                    let bytes = map.as_slice();
                    if !bytes.is_empty()
                        && let Some(pkt) =
                            flv::video_frame_track(bytes.len(), keyframe, ts_ms, cts, hevc, track, |body| {
                                body.extend_from_slice(bytes);
                                true
                            })
                    {
                        enc_count.fetch_add(1, Ordering::Relaxed);
                        (sink_cb)(pkt);
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    pipeline.add_many([
        appsrc.upcast_ref(),
        &convert,
        &scale,
        &scale_caps,
        &encoder,
        &parser,
        &out_caps,
        appsink.upcast_ref(),
    ])?;
    gst::Element::link_many([
        appsrc.upcast_ref(),
        &convert,
        &scale,
        &scale_caps,
        &encoder,
        &parser,
        &out_caps,
        appsink.upcast_ref(),
    ])?;

    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let detail = pipeline.bus().and_then(|bus| {
            while let Some(msg) = bus.pop() {
                if let gst::MessageView::Error(err) = msg.view() {
                    let debug = err.debug().unwrap_or_default();
                    return Some(format!("{} ({debug})", err.error()));
                }
            }
            None
        });
        let _ = pipeline.set_state(gst::State::Null);
        if let Some(detail) = detail {
            bail!("set_state(Playing) falló en {encoder_name}: {e:?} ({detail})");
        }
        bail!("set_state(Playing) falló en {encoder_name}: {e:?}");
    }

    Ok(GstEncoder {
        pipeline,
        appsrc,
        appsink,
        encoder,
        in_width: in_w,
        in_height: in_h,
        in_format,
        pushed: 0,
    })
}

fn configure_encoder(el: &gst::Element, name: &str, cfg: &VideoEncoderConfig, kbps: u32, gop: i32) {
    match name {
        "nvh264enc" | "nvh265enc" => {
            if el.find_property("bitrate").is_some() {
                el.set_property("bitrate", kbps);
            }
            if el.find_property("gop-size").is_some() {
                el.set_property("gop-size", gop);
            }
            if el.find_property("bframes").is_some() {
                el.set_property("bframes", 0u32);
            }
            if el.find_property("rc-lookahead").is_some() {
                el.set_property("rc-lookahead", 0u32);
            }
            if el.find_property("zerolatency").is_some() {
                el.set_property("zerolatency", true);
            }
            if el.find_property("rc-mode").is_some() {
                let rc = match cfg.rate_control {
                    RateControl::Cbr => "cbr",
                    RateControl::Abr => "vbr",
                };
                el.set_property_from_str("rc-mode", rc);
            }
            if el.find_property("preset").is_some() {
                el.set_property_from_str("preset", if cfg.real_time { "low-latency-hq" } else { "hq" });
            }
        }
        "vah264enc" | "vah265enc" | "vaapih264enc" | "vaapih265enc" => {
            if el.find_property("bitrate").is_some() {
                el.set_property("bitrate", kbps);
            }
            if el.find_property("key-int-max").is_some() {
                el.set_property("key-int-max", gop as u32);
            }
        }
        "x264enc" => {
            el.set_property("bitrate", kbps);
            el.set_property("key-int-max", gop as u32);
            el.set_property("bframes", 0u32);
            el.set_property_from_str("speed-preset", if cfg.real_time { "veryfast" } else { "fast" });
            el.set_property_from_str("tune", "zerolatency");
            let _ = cfg.profile;
        }
        "x265enc" => {
            el.set_property("bitrate", kbps);
            el.set_property("key-int-max", gop);
            el.set_property_from_str("speed-preset", if cfg.real_time { "veryfast" } else { "fast" });
            el.set_property_from_str("tune", "zerolatency");
        }
        "openh264enc" => {
            el.set_property("bitrate", kbps.saturating_mul(1000));
            el.set_property("gop-size", gop as u32);
        }
        _ => {}
    }
}
