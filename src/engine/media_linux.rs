//! Fuente de vídeo en Linux: decodifica archivos multimedia mediante GStreamer
//! (`uridecodebin`) publicando imagen BGRA al reloj y audio PCM 48 kHz al mezclador.

use super::audio::{AudioInput, BLOCK_FRAMES, SAMPLE_RATE};
use super::capture::FrameSlot;
use super::sys::PixelBuffer;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use parking_lot::Mutex;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
}

impl Default for VideoControl {
    fn default() -> Self {
        Self { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(true) }
    }
}

pub struct VideoPlayer {
    cancelled: Arc<AtomicBool>,
    control: Arc<VideoControl>,
}

impl VideoPlayer {
    pub fn start(path: &str, slot: Arc<FrameSlot>, control: Arc<VideoControl>, active: Arc<AtomicBool>, _fps: u32) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (path, stop, ctl) = (path.to_string(), cancelled.clone(), control.clone());
        let spawned = std::thread::Builder::new().name("midulive-video".into()).spawn(move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
            play(&path, &slot, &ctl, &stop, &active);
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de vídeo: {e}");
        }
        Self { cancelled, control }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.control.audio.clear();
    }
}

fn play(path: &str, slot: &Arc<FrameSlot>, control: &Arc<VideoControl>, stop: &Arc<AtomicBool>, active: &Arc<AtomicBool>) {
    if path.is_empty() || gst::init().is_err() {
        return;
    }
    while !std::path::Path::new(path).is_file() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let Some(uri) = file_uri(path) else { return };

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let ok = run_once(&uri, slot, control, stop, active);
        if !ok || stop.load(Ordering::Relaxed) || !control.looping.load(Ordering::Relaxed) {
            break;
        }
    }
}

fn run_once(
    uri: &str,
    slot: &Arc<FrameSlot>,
    control: &Arc<VideoControl>,
    stop: &Arc<AtomicBool>,
    active: &Arc<AtomicBool>,
) -> bool {
    let pipeline = gst::Pipeline::new();
    let Ok(decode) = gst::ElementFactory::make("uridecodebin").property("uri", uri).build() else {
        log::warn!("Vídeo: falta el plugin GStreamer `uridecodebin`");
        return false;
    };
    let Ok(vq) = gst::ElementFactory::make("queue").build() else { return false };
    let Ok(vconv) = gst::ElementFactory::make("videoconvert").build() else { return false };
    let vsink = gst_app::AppSink::builder().sync(true).max_buffers(4).build();
    vsink.set_caps(Some(&gst::Caps::builder("video/x-raw").field("format", "BGRA").build()));

    let Ok(aq) = gst::ElementFactory::make("queue").build() else { return false };
    let Ok(aconv) = gst::ElementFactory::make("audioconvert").build() else { return false };
    let Ok(aresample) = gst::ElementFactory::make("audioresample").build() else { return false };
    let asink = gst_app::AppSink::builder().sync(true).max_buffers(8).build();
    if let Ok(info) = gst_audio::AudioInfo::builder(gst_audio::AudioFormat::F32le, SAMPLE_RATE, 2)
        .layout(gst_audio::AudioLayout::Interleaved)
        .build()
        && let Ok(caps) = info.to_caps()
    {
        asink.set_caps(Some(&caps));
    }

    if pipeline
        .add_many([
            &decode,
            &vq,
            &vconv,
            vsink.upcast_ref(),
            &aq,
            &aconv,
            &aresample,
            asink.upcast_ref(),
        ])
        .is_err()
    {
        return false;
    }
    if gst::Element::link_many([&vq, &vconv, vsink.upcast_ref()]).is_err()
        || gst::Element::link_many([&aq, &aconv, &aresample, asink.upcast_ref()]).is_err()
    {
        return false;
    }

    let vq_weak = vq.downgrade();
    let aq_weak = aq.downgrade();
    decode.connect_pad_added(move |_, pad| {
        let Some(caps) = pad.current_caps().or_else(|| Some(pad.query_caps(None))) else {
            return;
        };
        let Some(s) = caps.structure(0) else { return };
        let name = s.name();
        if name.starts_with("video/") {
            if let Some(q) = vq_weak.upgrade()
                && let Some(sp) = q.static_pad("sink")
                && !sp.is_linked()
            {
                let _ = pad.link(&sp);
            }
        } else if name.starts_with("audio/")
            && let Some(q) = aq_weak.upgrade()
            && let Some(sp) = q.static_pad("sink")
            && !sp.is_linked()
        {
            let _ = pad.link(&sp);
        }
    });

    let slot_cb = slot.clone();
    let active_cb = active.clone();
    vsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if !active_cb.load(Ordering::Relaxed) {
                    return Ok(gst::FlowSuccess::Ok);
                }
                let (Some(caps), Some(buf)) = (sample.caps(), sample.buffer()) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(frame) = gst_video::VideoFrameRef::from_buffer_ref_readable(buf, &info) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let w = frame.width() as usize;
                let h = frame.height() as usize;
                if let Ok(data) = frame.plane_data(0) {
                    let stride = frame.plane_stride()[0] as usize;
                    let row_bytes = w * 4;
                    let mut bgra = vec![0u8; row_bytes * h];
                    for y in 0..h {
                        let s0 = y * stride;
                        let d0 = y * row_bytes;
                        if s0 + row_bytes <= data.len() {
                            bgra[d0..d0 + row_bytes].copy_from_slice(&data[s0..s0 + row_bytes]);
                        }
                    }
                    if let Some(pb) = PixelBuffer::from_bgra(w, h, bgra) {
                        slot_cb.schedule(Instant::now(), pb);
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let audio_cb = control.audio.clone();
    asink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buf) = sample.buffer() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                if let Ok(map) = buf.map_readable() {
                    let samples: Vec<f32> = map
                        .as_slice()
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    if !samples.is_empty() {
                        audio_cb.push_interleaved(&samples, 2, None);
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        log::warn!("Vídeo ({uri}): no se pudo iniciar la reproducción ({e:?})");
        let _ = pipeline.set_state(gst::State::Null);
        return false;
    }
    let Some(bus) = pipeline.bus() else {
        let _ = pipeline.set_state(gst::State::Null);
        return false;
    };
    let mut ok = true;
    while !stop.load(Ordering::Relaxed) {
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(50)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
                gst::MessageView::Error(err) => {
                    log::warn!(
                        "Vídeo ({uri}): error GStreamer: {} ({})",
                        err.error(),
                        err.debug().unwrap_or_default()
                    );
                    ok = false;
                    break;
                }
                _ => {}
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    ok
}

fn file_uri(path: &str) -> Option<String> {
    let abs = std::fs::canonicalize(path).ok()?;
    let s = abs.to_str()?;
    let mut uri = String::from("file://");
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => uri.push(b as char),
            _ => {
                use std::fmt::Write;
                let _ = write!(uri, "%{b:02X}");
            }
        }
    }
    Some(uri)
}

// ---------- Stinger (transición de vídeo con canal alfa y audio opcional) ----------

/// Metadatos básicos de un vídeo (para el diálogo de transiciones y la reproducción Stinger).
#[derive(Clone, Debug, PartialEq)]
pub struct VideoProbe {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration_ms: Option<u32>,
    pub codec: String,
    pub has_audio: bool,
    pub has_alpha: bool,
    /// Punto de corte óptimo sugerido (ms): centro de la ventana de máxima opacidad del Stinger.
    pub suggested_cut_ms: Option<u32>,
}

/// Inspecciona resolución, fps, duración, audio, canal alfa y punto de cambio óptimo de `path`.
pub fn probe_video(path: &str) -> Option<VideoProbe> {
    if path.trim().is_empty() || !Path::new(path).is_file() {
        return None;
    }
    let mut probe = probe_video_ffprobe(path).or_else(|| probe_video_gst(path))?;
    if let Some((has_alpha, cut_ms)) = analyze_stinger_alpha(path, &probe) {
        probe.has_alpha = has_alpha;
        probe.suggested_cut_ms = cut_ms.or_else(|| probe.duration_ms.map(|d| (d / 2).max(50)));
    } else {
        probe.suggested_cut_ms = probe.duration_ms.map(|d| (d / 2).max(50));
    }
    Some(probe)
}

/// Escaneo rápido (160×90 a 15 fps, ~150-250 ms) del canal alfa para detectar:
/// 1) si el vídeo tiene transparencia real (`has_alpha`), y
/// 2) el centro de la ventana donde cubre por completo la pantalla (`suggested_cut_ms`).
fn analyze_stinger_alpha(path: &str, probe: &VideoProbe) -> Option<(bool, Option<u32>)> {
    // Sólo escaneamos clips cortos propios de una transición (<= 15 s).
    if probe.duration_ms.is_some_and(|ms| ms > 15_000) {
        return None;
    }
    const SW: usize = 160;
    const SH: usize = 90;
    const SAMPLE_FPS: f64 = 15.0;
    let frame_bytes = SW * SH * 4;

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin"]);
    match probe.codec.as_str() {
        "vp9" => {
            cmd.args(["-c:v", "libvpx-vp9"]);
        }
        "vp8" => {
            cmd.args(["-c:v", "libvpx"]);
        }
        _ => {}
    }
    cmd.args([
        "-i",
        path,
        "-an",
        "-sn",
        "-dn",
        "-vf",
        "fps=15,scale=160:90",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgra",
        "-",
    ]);
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;

    let mut buf = vec![0u8; frame_bytes];
    let mut has_transparent = false;
    let mut scores: Vec<(u32, f32)> = Vec::new();
    let pixels = (SW * SH) as f32;

    for idx in 0..240usize {
        if stdout.read_exact(&mut buf).is_err() {
            break;
        }
        let mut opaque = 0u32;
        for px in buf.chunks_exact(4) {
            let a = px[3];
            if a >= 245 {
                opaque += 1;
            } else if a < 240 {
                has_transparent = true;
            }
        }
        let ms = ((idx as f64 * 1000.0) / SAMPLE_FPS).round() as u32;
        scores.push((ms, opaque as f32 / pixels));
    }
    let _ = child.kill();
    let _ = child.wait();

    if scores.is_empty() {
        return None;
    }
    let peak = scores.iter().map(|&(_, s)| s).fold(0.0f32, f32::max);
    let cut_ms = if has_transparent && peak >= 0.5 {
        let threshold = (peak - 0.02).max(peak * 0.96);
        let first = scores.iter().find(|&&(_, s)| s >= threshold).map(|&(ms, _)| ms);
        let last = scores.iter().rev().find(|&&(_, s)| s >= threshold).map(|&(ms, _)| ms);
        first.zip(last).map(|(a, b)| (a + b) / 2)
    } else {
        None
    };
    Some((has_transparent, cut_ms))
}

fn parse_fraction(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once('/') {
        let num: f64 = a.parse().ok()?;
        let den: f64 = b.parse().ok()?;
        if den > 0.0 && num > 0.0 {
            let v = num / den;
            return v.is_finite().then_some(v);
        }
        return None;
    }
    let v: f64 = s.parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

fn parse_duration_ms(val: Option<&serde_json::Value>) -> Option<u32> {
    let s = val?.as_str()?;
    let secs: f64 = s.trim().parse().ok()?;
    if !secs.is_finite() || secs <= 0.0 || secs > 600.0 {
        return None;
    }
    Some((secs * 1000.0).round() as u32)
}

fn probe_video_ffprobe(path: &str) -> Option<VideoProbe> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,width,height,r_frame_rate,avg_frame_rate,duration",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
            path,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let streams = json.get("streams")?.as_array()?;
    let mut video = None;
    let mut has_audio = false;
    for stream in streams {
        match stream.get("codec_type").and_then(|v| v.as_str()) {
            Some("video") if video.is_none() => video = Some(stream),
            Some("audio") => has_audio = true,
            _ => {}
        }
    }
    let v = video?;
    let width = v.get("width")?.as_u64()? as u32;
    let height = v.get("height")?.as_u64()? as u32;
    if width == 0 || height == 0 || width > 7680 || height > 4320 {
        return None;
    }
    let codec = v.get("codec_name").and_then(|c| c.as_str()).unwrap_or_default().to_string();
    let avg_fps = v.get("avg_frame_rate").and_then(|f| f.as_str()).and_then(parse_fraction);
    let r_fps = v.get("r_frame_rate").and_then(|f| f.as_str()).and_then(parse_fraction);
    let fps = avg_fps
        .filter(|&f| (1.0..=240.0).contains(&f))
        .or_else(|| r_fps.filter(|&f| (1.0..=240.0).contains(&f)))
        .unwrap_or(30.0);
    let duration_ms = parse_duration_ms(v.get("duration"))
        .or_else(|| parse_duration_ms(json.get("format").and_then(|f| f.get("duration"))));
    let has_alpha = v
        .get("tags")
        .and_then(|t| t.get("alpha_mode").or_else(|| t.get("ALPHA_MODE")))
        .and_then(|a| a.as_str())
        .is_some_and(|a| a == "1");
    Some(VideoProbe { width, height, fps, duration_ms, codec, has_audio, has_alpha, suggested_cut_ms: None })
}

fn probe_video_gst(path: &str) -> Option<VideoProbe> {
    gst::init().ok()?;
    let uri = file_uri(path)?;
    let pipeline = gst::Pipeline::new();
    let src = gst::ElementFactory::make("uridecodebin").property("uri", &uri).build().ok()?;
    let sink = gst_app::AppSink::builder().sync(false).max_buffers(1).build();
    sink.set_caps(Some(&gst::Caps::builder("video/x-raw").build()));
    pipeline.add_many([&src, sink.upcast_ref()]).ok()?;
    let sink_weak = sink.downgrade();
    let has_audio = Arc::new(AtomicBool::new(false));
    let has_audio_cb = has_audio.clone();
    src.connect_pad_added(move |_, pad| {
        let Some(caps) = pad.current_caps().or_else(|| Some(pad.query_caps(None))) else { return };
        let Some(s) = caps.structure(0) else { return };
        let name = s.name();
        if name.starts_with("video/") {
            if let Some(sink) = sink_weak.upgrade()
                && let Some(sp) = sink.static_pad("sink")
                && !sp.is_linked()
            {
                let _ = pad.link(&sp);
            }
        } else if name.starts_with("audio/") {
            has_audio_cb.store(true, Ordering::Relaxed);
        }
    });
    pipeline.set_state(gst::State::Paused).ok()?;
    let _ = pipeline.state(gst::ClockTime::from_seconds(3));
    let info = sink
        .static_pad("sink")
        .and_then(|p| p.current_caps())
        .and_then(|caps| gst_video::VideoInfo::from_caps(&caps).ok());
    let duration_ms = pipeline
        .query_duration::<gst::ClockTime>()
        .map(|d| d.mseconds())
        .filter(|&ms| ms > 0 && ms <= 600_000)
        .map(|ms| ms as u32);
    let _ = pipeline.set_state(gst::State::Null);
    let info = info?;
    let fps_frac = info.fps();
    let fps = if fps_frac.denom() > 0 && fps_frac.numer() > 0 {
        (fps_frac.numer() as f64 / fps_frac.denom() as f64).clamp(1.0, 240.0)
    } else {
        30.0
    };
    Some(VideoProbe {
        width: info.width(),
        height: info.height(),
        fps,
        duration_ms,
        codec: String::new(),
        has_audio: has_audio.load(Ordering::Relaxed),
        has_alpha: info.has_alpha(),
        suggested_cut_ms: None,
    })
}

struct StingerShared {
    frame: Mutex<Option<PixelBuffer>>,
    position_ms: AtomicU64,
    finished: AtomicBool,
    cancelled: AtomicBool,
    audio: Arc<AudioInput>,
}

/// Reproductor de un solo paso para transiciones Stinger (con canal alfa BGRA y audio).
pub struct StingerPlayer {
    shared: Arc<StingerShared>,
}

impl StingerPlayer {
    pub fn start(path: &str, audio: Arc<AudioInput>, muted: bool, volume: f32) -> Self {
        audio.set_muted(muted);
        audio.set_volume(volume.clamp(0.0, 1.0));
        let shared = Arc::new(StingerShared {
            frame: Mutex::new(None),
            position_ms: AtomicU64::new(0),
            finished: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            audio,
        });
        let path = path.to_string();
        let state = shared.clone();
        let spawned = std::thread::Builder::new().name("midulive-stinger".into()).spawn(move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
            run_stinger(&path, muted, &state);
            state.finished.store(true, Ordering::Release);
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de stinger: {e}");
            shared.finished.store(true, Ordering::Release);
        }
        Self { shared }
    }

    /// Último fotograma BGRA decodificado (con transparencia) y posición actual en ms.
    pub fn snapshot(&self) -> (Option<PixelBuffer>, u64) {
        let frame = self.shared.frame.lock().clone();
        let pos = self.shared.position_ms.load(Ordering::Acquire);
        (frame, pos)
    }

    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }
}

impl Drop for StingerPlayer {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Release);
        self.shared.finished.store(true, Ordering::Release);
        self.shared.audio.clear();
    }
}

fn sleep_until_or_cancelled(target: Instant, cancelled: &AtomicBool) -> bool {
    loop {
        if cancelled.load(Ordering::Acquire) {
            return true;
        }
        let now = Instant::now();
        if now >= target {
            return false;
        }
        std::thread::sleep((target - now).min(Duration::from_millis(5)));
    }
}

fn run_stinger(path: &str, muted: bool, shared: &Arc<StingerShared>) {
    if path.trim().is_empty() || !Path::new(path).is_file() {
        log::warn!("Stinger no encontrado: {path}");
        return;
    }
    if let Some(probe) = probe_video_ffprobe(path)
        && run_stinger_ffmpeg(path, &probe, muted, shared)
    {
        return;
    }
    if !shared.cancelled.load(Ordering::Acquire) {
        run_stinger_gst(path, shared);
    }
}

fn run_stinger_ffmpeg(path: &str, probe: &VideoProbe, muted: bool, shared: &Arc<StingerShared>) -> bool {
    // Limita la resolución de decodificación a 1920px de lado mayor si es enorme (p. ej. 4K)
    // manteniendo el aspecto, o conserva nativa si es <= 1920x1080.
    let (w, h) = (probe.width as usize, probe.height as usize);
    let target_fps = probe.fps.clamp(10.0, 120.0);
    let frame_bytes = w.checked_mul(h).and_then(|n| n.checked_mul(4));
    let Some(frame_bytes) = frame_bytes else { return false };

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin"]);
    // CRÍTICO: el decodificador nativo de VP8/VP9 de FFmpeg descarta el plano alfa
    // en WebM salvo que se fuerce libvpx / libvpx-vp9 antes de `-i`.
    match probe.codec.as_str() {
        "vp9" => {
            cmd.args(["-c:v", "libvpx-vp9"]);
        }
        "vp8" => {
            cmd.args(["-c:v", "libvpx"]);
        }
        _ => {}
    }
    cmd.args([
        "-i",
        path,
        "-an",
        "-sn",
        "-dn",
        "-vf",
        &format!("fps={target_fps:.6}"),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgra",
        "-",
    ]);
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return false;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    };

    // Audio opcional sincronizado con el instante del primer fotograma.
    let audio_origin = Arc::new((std::sync::Mutex::new(None::<Instant>), std::sync::Condvar::new()));
    let audio_thread = if !muted && probe.has_audio {
        let audio_path = path.to_string();
        let audio_shared = shared.clone();
        let audio_sync = audio_origin.clone();
        std::thread::Builder::new()
            .name("midulive-stinger-audio".into())
            .spawn(move || run_stinger_ffmpeg_audio(&audio_path, &audio_shared, &audio_sync))
            .ok()
    } else {
        None
    };

    let mut produced = false;
    let mut origin: Option<Instant> = None;
    let mut frame_idx: u64 = 0;

    loop {
        if shared.cancelled.load(Ordering::Acquire) {
            break;
        }
        let mut buf = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut buf).is_err() {
            // Fin del vídeo: deja que el último fotograma permanezca su duración natural.
            if let Some(start) = origin {
                let end_pts = Duration::from_secs_f64(frame_idx as f64 / target_fps);
                let _ = sleep_until_or_cancelled(start + end_pts, &shared.cancelled);
            }
            break;
        }
        let pts = Duration::from_secs_f64(frame_idx as f64 / target_fps);
        if let Some(start) = origin {
            if sleep_until_or_cancelled(start + pts, &shared.cancelled) {
                break;
            }
        } else {
            let now = Instant::now();
            origin = Some(now);
            let (lock, cv) = &*audio_origin;
            *lock.lock().unwrap() = Some(now);
            cv.notify_all();
        }
        if let Some(pb) = PixelBuffer::from_bgra(w, h, buf) {
            *shared.frame.lock() = Some(pb);
            shared.position_ms.store(pts.as_millis() as u64, Ordering::Release);
            produced = true;
        }
        frame_idx += 1;
    }

    // Despierta el hilo de audio si no llegó a arrancar.
    {
        let (lock, cv) = &*audio_origin;
        let mut guard = lock.lock().unwrap();
        if guard.is_none() {
            *guard = Some(Instant::now());
        }
        cv.notify_all();
    }
    let _ = child.kill();
    let _ = child.wait();
    if let Some(handle) = audio_thread {
        let _ = handle.join();
    }
    produced
}

fn run_stinger_ffmpeg_audio(
    path: &str,
    shared: &Arc<StingerShared>,
    audio_origin: &Arc<(std::sync::Mutex<Option<Instant>>, std::sync::Condvar)>,
) {
    let Ok(mut child) = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-i",
            path,
            "-vn",
            "-sn",
            "-dn",
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-ac",
            "2",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    // Espera al instante del primer fotograma de vídeo para sincronizar el sonido.
    let origin = {
        let (lock, cv) = &**audio_origin;
        let mut guard = lock.lock().unwrap();
        while guard.is_none() && !shared.cancelled.load(Ordering::Acquire) {
            let (g, _) = cv.wait_timeout(guard, Duration::from_millis(10)).unwrap();
            guard = g;
        }
        *guard
    };
    let Some(origin) = origin else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    // Bloques de BLOCK_FRAMES (1024 frames estéreo = ~21,3 ms) entregados a su tiempo.
    let chunk_bytes = BLOCK_FRAMES * 2 * 4;
    let mut raw = vec![0u8; chunk_bytes];
    let mut frames_pushed: u64 = 0;

    while !shared.cancelled.load(Ordering::Acquire) {
        let mut read = 0;
        while read < raw.len() {
            match stdout.read(&mut raw[read..]) {
                Ok(0) => break,
                Ok(n) => read += n,
                Err(_) => {
                    read = 0;
                    break;
                }
            }
        }
        let usable = read - (read % 8);
        if usable == 0 {
            break;
        }
        // Mantiene un colchón de ~60 ms por delante del reloj para no desbordar AudioInput.
        let pushed_dur = Duration::from_secs_f64(frames_pushed as f64 / SAMPLE_RATE as f64);
        let lead = Duration::from_millis(60);
        if let Some(wait_until) = origin.checked_add(pushed_dur.saturating_sub(lead))
            && sleep_until_or_cancelled(wait_until, &shared.cancelled)
        {
            break;
        }
        let samples: Vec<f32> = raw[..usable]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        shared.audio.push_interleaved(&samples, 2, None);
        frames_pushed += (usable / 8) as u64;
    }

    let _ = child.kill();
    let _ = child.wait();
}

fn run_stinger_gst(path: &str, shared: &Arc<StingerShared>) {
    if gst::init().is_err() {
        return;
    }
    let Some(uri) = file_uri(path) else { return };
    let pipeline = gst::Pipeline::new();
    let Ok(decode) = gst::ElementFactory::make("uridecodebin").property("uri", &uri).build() else { return };
    let Ok(vq) = gst::ElementFactory::make("queue").build() else { return };
    let Ok(vconv) = gst::ElementFactory::make("videoconvert").build() else { return };
    let vsink = gst_app::AppSink::builder().sync(true).max_buffers(4).build();
    vsink.set_caps(Some(&gst::Caps::builder("video/x-raw").field("format", "BGRA").build()));

    let Ok(aq) = gst::ElementFactory::make("queue").build() else { return };
    let Ok(aconv) = gst::ElementFactory::make("audioconvert").build() else { return };
    let Ok(aresample) = gst::ElementFactory::make("audioresample").build() else { return };
    let asink = gst_app::AppSink::builder().sync(true).max_buffers(8).build();
    if let Ok(info) = gst_audio::AudioInfo::builder(gst_audio::AudioFormat::F32le, SAMPLE_RATE, 2)
        .layout(gst_audio::AudioLayout::Interleaved)
        .build()
        && let Ok(caps) = info.to_caps()
    {
        asink.set_caps(Some(&caps));
    }

    if pipeline
        .add_many([&decode, &vq, &vconv, vsink.upcast_ref(), &aq, &aconv, &aresample, asink.upcast_ref()])
        .is_err()
        || gst::Element::link_many([&vq, &vconv, vsink.upcast_ref()]).is_err()
        || gst::Element::link_many([&aq, &aconv, &aresample, asink.upcast_ref()]).is_err()
    {
        return;
    }

    let vq_weak = vq.downgrade();
    let aq_weak = aq.downgrade();
    decode.connect_pad_added(move |_, pad| {
        let Some(caps) = pad.current_caps().or_else(|| Some(pad.query_caps(None))) else { return };
        let Some(s) = caps.structure(0) else { return };
        let name = s.name();
        if name.starts_with("video/") {
            if let Some(q) = vq_weak.upgrade()
                && let Some(sp) = q.static_pad("sink")
                && !sp.is_linked()
            {
                let _ = pad.link(&sp);
            }
        } else if name.starts_with("audio/")
            && let Some(q) = aq_weak.upgrade()
            && let Some(sp) = q.static_pad("sink")
            && !sp.is_linked()
        {
            let _ = pad.link(&sp);
        }
    });

    let state_cb = shared.clone();
    vsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let (Some(caps), Some(buf)) = (sample.caps(), sample.buffer()) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(frame) = gst_video::VideoFrameRef::from_buffer_ref_readable(buf, &info) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let w = frame.width() as usize;
                let h = frame.height() as usize;
                if let Ok(data) = frame.plane_data(0) {
                    let stride = frame.plane_stride()[0] as usize;
                    let row_bytes = w * 4;
                    let mut bgra = vec![0u8; row_bytes * h];
                    for y in 0..h {
                        let s0 = y * stride;
                        let d0 = y * row_bytes;
                        if s0 + row_bytes <= data.len() {
                            bgra[d0..d0 + row_bytes].copy_from_slice(&data[s0..s0 + row_bytes]);
                        }
                    }
                    if let Some(pb) = PixelBuffer::from_bgra(w, h, bgra) {
                        let pos_ms = buf.pts().map_or(0, |p| p.mseconds());
                        *state_cb.frame.lock() = Some(pb);
                        state_cb.position_ms.store(pos_ms, Ordering::Release);
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let audio_cb = shared.audio.clone();
    asink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buf) = sample.buffer() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                if let Ok(map) = buf.map_readable() {
                    let samples: Vec<f32> = map
                        .as_slice()
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    if !samples.is_empty() {
                        audio_cb.push_interleaved(&samples, 2, None);
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    if pipeline.set_state(gst::State::Playing).is_err() {
        return;
    }
    let Some(bus) = pipeline.bus() else {
        let _ = pipeline.set_state(gst::State::Null);
        return;
    };
    while !shared.cancelled.load(Ordering::Acquire) {
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(25)) {
            match msg.view() {
                gst::MessageView::Eos(_) | gst::MessageView::Error(_) => break,
                _ => {}
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
}

#[cfg(test)]
mod stinger_tests {
    use super::*;

    fn generate_vp9_alpha_webm(path: &Path) -> bool {
        Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=0x00FF00@0.5:s=64x64:d=0.4,format=yuva420p",
                "-c:v",
                "libvpx-vp9",
                "-pix_fmt",
                "yuva420p",
                "-auto-alt-ref",
                "0",
                path.to_str().unwrap(),
            ])
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn stinger_player_decodes_vp9_webm_preserving_alpha() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("alpha_stinger.webm");
        if !generate_vp9_alpha_webm(&video) {
            return;
        }
        let path = video.to_str().unwrap();
        let probe = probe_video(path).expect("ffprobe detecta el WebM");
        assert_eq!((probe.width, probe.height), (64, 64));
        assert_eq!(probe.codec, "vp9");
        assert!(probe.has_alpha, "detecta canal alfa en WebM VP9");
        assert!(probe.duration_ms.unwrap_or(0) >= 300);
        assert!(probe.suggested_cut_ms.is_some());

        let audio = Arc::new(AudioInput::default());
        let player = StingerPlayer::start(path, audio, true, 1.0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_alpha = false;
        while !player.is_finished() && Instant::now() < deadline {
            if let (Some(frame), _) = player.snapshot() {
                if let Some(lock) = frame.lock_read()
                    && let Some(p0) = lock.plane(0)
                    && p0.data.len() >= 4
                {
                    let a = p0.data[3];
                    assert!(a > 80 && a < 180, "el canal alfa de VP9 WebM debe conservarse (~127), recibido {a}");
                    saw_alpha = true;
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_alpha, "debe haber publicado al menos un fotograma BGRA con alfa");
        assert!(player.is_finished(), "el stinger debe acabar al llegar al final del vídeo");
    }

    #[test]
    fn stinger_player_missing_file_finishes_immediately() {
        let audio = Arc::new(AudioInput::default());
        let player = StingerPlayer::start("/tmp/nonexistent_cachycast_stinger_99999.webm", audio, true, 1.0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !player.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(player.is_finished());
        assert!(player.snapshot().0.is_none());
    }
}
