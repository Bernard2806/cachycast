//! Dispositivos y captura nativa en Linux:
//! - Pantallas y ventanas: XDG Desktop Portal (`ashpd`) + PipeWire (`pipewiresrc`) en Wayland,
//!   con fallback X11 (`ximagesrc` + `x11rb`) en sesiones X11.
//! - Audio del sistema: captura de monitor PipeWire (`pipewiresrc` con `stream.capture.sink=true`).
//! - Cámaras: V4L2 (`/dev/video*`) mediante el crate `v4l`.
//! - Micrófonos: `cpal` (PipeWire/PulseAudio/ALSA).

use super::audio::{AudioInput, SAMPLE_RATE};
use super::capture::{DisplayRef, FrameSlot};
use super::sys::PixelBuffer;
use crate::config::VideoSettings;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
#[cfg(not(test))]
use gstreamer_video as gst_video;
#[cfg(not(test))]
use gstreamer_video::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use v4l::FourCC;
use v4l::buffer::Type as V4lBufType;
use v4l::io::traits::CaptureStream;
use v4l::video::Capture as _;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

pub fn list_shareable() -> ShareableContent {
    let displays = platform::cg::list_displays()
        .into_iter()
        .map(|d| DisplayInfo { id: d.id, uuid: d.uuid, width: d.width, height: d.height })
        .collect();
    let windows = list_x11_windows();
    ShareableContent { displays, windows }
}

pub fn display_names() -> HashMap<u32, String> {
    platform::cg::list_displays().into_iter().map(|d| (d.id, d.name)).collect()
}

pub fn main_display_id() -> u32 {
    let list = platform::cg::list_displays();
    list.iter()
        .find(|d| d.primary)
        .or_else(|| list.first())
        .map_or(1, |d| d.id)
}

pub fn list_cameras() -> Vec<DeviceInfo> {
    let mut out = Vec::new();
    for dev in v4l::context::enum_devices() {
        let path = dev.path().to_string_lossy().to_string();
        let Ok(d) = v4l::Device::with_path(dev.path()) else { continue };
        let Ok(caps) = d.query_caps() else { continue };
        if !caps.capabilities.contains(v4l::capability::Flags::VIDEO_CAPTURE) {
            continue;
        }
        if d.enum_formats().map(|f| f.is_empty()).unwrap_or(true) {
            continue;
        }
        let name = if caps.card.trim().is_empty() { path.clone() } else { caps.card.trim().to_string() };
        out.push(DeviceInfo { id: path, name });
    }
    out
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|dev| {
            let desc = dev.description().ok()?;
            let name = desc.name().to_string();
            let id = dev.id().map(|id| id.to_string()).unwrap_or_else(|_| name.clone());
            Some(DeviceInfo { id, name })
        })
        .collect()
}

pub fn default_microphone() -> Option<DeviceInfo> {
    let host = cpal::default_host();
    let dev = host.default_input_device()?;
    let desc = dev.description().ok()?;
    let name = desc.name().to_string();
    let id = dev.id().map(|id| id.to_string()).unwrap_or_else(|_| name.clone());
    Some(DeviceInfo { id, name })
}

pub fn name_from_unique_id(id: &str) -> Option<String> {
    (!id.is_empty()).then(|| id.to_string())
}

pub fn set_hide_notifications(_on: bool) {}

fn list_x11_windows() -> Vec<WindowInfo> {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let root = conn.setup().roots[screen_num].root;
    let Some(net_client_list) = conn.intern_atom(false, b"_NET_CLIENT_LIST").ok().and_then(|c| c.reply().ok()) else {
        return Vec::new();
    };
    let Some(net_wm_name) = conn.intern_atom(false, b"_NET_WM_NAME").ok().and_then(|c| c.reply().ok()) else {
        return Vec::new();
    };
    let Some(utf8) = conn.intern_atom(false, b"UTF8_STRING").ok().and_then(|c| c.reply().ok()) else {
        return Vec::new();
    };
    let Some(prop) = conn
        .get_property(false, root, net_client_list.atom, AtomEnum::WINDOW, 0, 1024)
        .ok()
        .and_then(|c| c.reply().ok())
    else {
        return Vec::new();
    };
    let Some(ids) = prop.value32() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for wid in ids {
        let title = conn
            .get_property(false, wid, net_wm_name.atom, utf8.atom, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| String::from_utf8(r.value).ok())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                conn.get_property(false, wid, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| String::from_utf8_lossy(&r.value).to_string())
            })
            .unwrap_or_default();
        if title.trim().is_empty() {
            continue;
        }
        let app = conn
            .get_property(false, wid, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| {
                r.value
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .last()
                    .map(|s| String::from_utf8_lossy(s).to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let (width, height) = conn
            .get_geometry(wid)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|g| (u32::from(g.width), u32::from(g.height)))
            .unwrap_or((0, 0));
        if width < 120 || height < 80 {
            continue;
        }
        out.push(WindowInfo { id: wid, title, app, width, height });
    }
    out
}

// ---------- Captura de pantalla / ventana / audio del sistema ----------

#[derive(Clone, Debug)]
pub enum ScreenTarget {
    Display { display: DisplayRef, cursor: bool },
    Window(u32),
    SystemAudio,
}

pub struct ScreenCapture {
    stop: Arc<AtomicBool>,
}

impl ScreenCapture {
    pub fn start(
        target: ScreenTarget,
        slot: Option<Arc<FrameSlot>>,
        audio: Option<Arc<AudioInput>>,
        video: &VideoSettings,
        _consuming: Option<Arc<AtomicBool>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let fps = video.fps.max(1);
        let _ = std::thread::Builder::new().name("midulive-screen".into()).spawn(move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
            match target {
                ScreenTarget::SystemAudio => {
                    if let Some(audio) = audio {
                        run_system_audio(audio, flag);
                    }
                }
                ScreenTarget::Display { display, cursor } => {
                    if let Some(slot) = slot {
                        let portal_key = portal_key_for_display(&display);
                        run_screen_capture(false, None, portal_key, cursor, fps, slot, flag);
                    }
                }
                ScreenTarget::Window(wid) => {
                    if let Some(slot) = slot {
                        let portal_key = portal_key_for_window(wid);
                        run_screen_capture(true, Some(wid), portal_key, true, fps, slot, flag);
                    }
                }
            }
        });
        Self { stop }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Indica si la sesión actual es Wayland según `WAYLAND_DISPLAY` o `XDG_SESSION_TYPE`.
pub fn is_wayland() -> bool {
    is_wayland_env(
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("XDG_SESSION_TYPE").as_deref(),
    )
}

fn is_wayland_env(wayland_display: Option<&std::ffi::OsStr>, session_type: Option<&std::ffi::OsStr>) -> bool {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        return true;
    }
    session_type
        .and_then(|v| v.to_str())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("wayland"))
}

/// Genera un identificador único no nulo (bit alto activo) para ventanas capturadas por el portal de Wayland,
/// evitando colisiones entre varias fuentes de ventana y con XIDs reales de X11.
pub fn next_wayland_window_id() -> u32 {
    static NEXT_WAYLAND_WIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let bump = NEXT_WAYLAND_WIN.fetch_add(1, Ordering::Relaxed);
    let mixed = (crate::config::new_id() as u32).wrapping_add(bump.wrapping_mul(0x9E37_79B9));
    0x8000_0000 | (mixed & 0x7FFF_FFFF)
}

fn portal_tokens() -> &'static parking_lot::Mutex<HashMap<String, String>> {
    static TOKENS: std::sync::OnceLock<parking_lot::Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();
    TOKENS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

fn portal_key_for_display(display: &DisplayRef) -> String {
    match display {
        DisplayRef::Uuid(uuid) => format!("display:uuid:{}", uuid.to_ascii_lowercase()),
        DisplayRef::Id(id) => format!("display:id:{id}"),
    }
}

fn portal_key_for_window(window_id: u32) -> String {
    format!("window:{window_id}")
}

fn should_cache_portal_token(stop: bool) -> bool {
    !stop
}

fn store_portal_token(portal_key: &str, token: Option<String>, stop: bool) {
    if should_cache_portal_token(stop)
        && let Some(tok) = token
    {
        portal_tokens().lock().insert(portal_key.to_owned(), tok);
    }
}

/// Olvida el `restore_token` en memoria de una fuente de pantalla/ventana para que
/// al recargarla se vuelva a abrir el selector del sistema en Wayland.
pub fn forget_capture(kind: &crate::config::SourceKind) {
    let key = match kind {
        crate::config::SourceKind::Display { display_id, uuid, .. } => {
            portal_key_for_display(&DisplayRef::of(*display_id, uuid.as_deref()))
        }
        crate::config::SourceKind::Window { window_id, .. } => portal_key_for_window(*window_id),
        _ => return,
    };
    portal_tokens().lock().remove(&key);
}

fn select_cursor_mode(
    wanted_cursor: bool,
    available: ashpd::enumflags2::BitFlags<ashpd::desktop::screencast::CursorMode>,
) -> Option<ashpd::desktop::screencast::CursorMode> {
    use ashpd::desktop::screencast::CursorMode;
    let preferred = if wanted_cursor {
        [CursorMode::Embedded, CursorMode::Metadata, CursorMode::Hidden]
    } else {
        [CursorMode::Hidden, CursorMode::Metadata, CursorMode::Embedded]
    };
    preferred.into_iter().find(|&mode| available.contains(mode))
}

fn video_capture_caps() -> gst::Caps {
    // Sin restricción de framerate: KWin/Wayland suele negociar 0/1 (variable) o Hz > fps
    // y el compositor ya muestrea el último frame disponible en `FrameSlot` al ritmo de salida.
    gst::Caps::builder("video/x-raw").field("format", "BGRA").build()
}

#[cfg(not(test))]
fn make_leaky_capture_queue() -> Result<gst::Element, gst::glib::BoolError> {
    let queue = gst::ElementFactory::make("queue")
        .property("max-size-buffers", 2u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .build()?;
    // Evita retener buffers de PipeWire (KWin 6.6+ asigna ~3 buffers por stream).
    queue.set_property_from_str("leaky", "downstream");
    Ok(queue)
}

fn copy_bgra_frame(data: &[u8], stride: usize, w: usize, h: usize, force_opaque: bool) -> Vec<u8> {
    let row_bytes = w * 4;
    let mut bgra = vec![0u8; row_bytes * h];
    for y in 0..h {
        let s0 = y * stride;
        let d0 = y * row_bytes;
        if s0 + row_bytes <= data.len() {
            let dst = &mut bgra[d0..d0 + row_bytes];
            dst.copy_from_slice(&data[s0..s0 + row_bytes]);
            if force_opaque {
                for px in dst.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
    }
    bgra
}

fn run_screen_capture(
    window: bool,
    window_id: Option<u32>,
    portal_key: String,
    cursor: bool,
    fps: u32,
    slot: Arc<FrameSlot>,
    stop: Arc<AtomicBool>,
) {
    // En tests unitarios con IDs sintéticos no abrimos el diálogo interactivo del portal KDE/Wayland.
    #[cfg(test)]
    {
        let _ = (window, window_id, portal_key, cursor, fps, slot, stop);
        return;
    }
    #[cfg(not(test))]
    {
        if gst::init().is_err() {
            log::error!("No se pudo inicializar GStreamer para captura de pantalla");
            return;
        }

        if is_wayland() {
            if let Err(e) = run_wayland_portal_capture(window, &portal_key, cursor, &slot, &stop) {
                match e.downcast_ref::<ashpd::Error>() {
                    Some(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                        log::info!(
                            "Captura Wayland de {} cancelada por el usuario",
                            if window { "ventana" } else { "pantalla" }
                        );
                    }
                    Some(ashpd::Error::PortalNotFound(_)) => {
                        log::error!(
                            "No se encontró org.freedesktop.portal.ScreenCast ({e:#}). Instala/inicia xdg-desktop-portal y su backend (p. ej. xdg-desktop-portal-kde)."
                        );
                    }
                    _ => {
                        log::error!(
                            "Captura Wayland de {} falló ({e:#}). No se usa fallback ximagesrc en Wayland.",
                            if window { "ventana" } else { "pantalla" }
                        );
                    }
                }
            }
        } else {
            run_x11_capture(window_id, cursor, fps, &slot, &stop);
        }
    }
}

#[cfg(not(test))]
fn is_portal_cancelled(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<ashpd::Error>(),
        Some(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled))
    )
}

#[cfg(not(test))]
fn is_portal_not_found(err: &anyhow::Error) -> bool {
    matches!(err.downcast_ref::<ashpd::Error>(), Some(ashpd::Error::PortalNotFound(_)))
}

#[cfg(not(test))]
fn open_wayland_portal_stream(
    window: bool,
    cursor: bool,
    restore_token: Option<&str>,
) -> anyhow::Result<(
    std::os::fd::OwnedFd,
    u32,
    Option<String>,
    ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>,
)> {
    use ashpd::desktop::PersistMode;
    use ashpd::desktop::screencast::{Screencast, SelectSourcesOptions, SourceType};
    use ashpd::enumflags2::BitFlags;

    pollster::block_on(async {
        let proxy = Screencast::new().await?;
        let source_type = if window { SourceType::Window } else { SourceType::Monitor };
        if let Ok(available_types) = proxy.available_source_types().await
            && !available_types.contains(source_type)
        {
            anyhow::bail!(
                "El portal ScreenCast no admite captura de {} (disponibles: {available_types:?})",
                if window { "ventanas" } else { "pantallas" }
            );
        }
        let cursor_mode = match proxy.available_cursor_modes().await {
            Ok(available) => select_cursor_mode(cursor, available),
            Err(_) => Some(if cursor {
                ashpd::desktop::screencast::CursorMode::Embedded
            } else {
                ashpd::desktop::screencast::CursorMode::Hidden
            }),
        };

        let session = proxy.create_session(Default::default()).await?;
        let mut opts = SelectSourcesOptions::default()
            .set_sources(BitFlags::from(source_type))
            .set_multiple(false);
        if let Some(mode) = cursor_mode {
            opts = opts.set_cursor_mode(mode);
        }
        if proxy.version() >= 4 {
            opts = opts.set_persist_mode(PersistMode::Application);
            if let Some(tok) = restore_token {
                opts = opts.set_restore_token(tok);
            }
        }

        let select_res = proxy.select_sources(&session, opts).await;
        if let Err(e) = select_res.and_then(|r| r.response()) {
            let _ = session.close().await;
            return Err(e.into());
        }
        let response = match proxy.start(&session, None, Default::default()).await.and_then(|r| r.response()) {
            Ok(resp) => resp,
            Err(e) => {
                let _ = session.close().await;
                return Err(e.into());
            }
        };
        let Some(stream) = response.streams().first() else {
            let _ = session.close().await;
            anyhow::bail!("El portal no devolvió ningún stream de pantalla");
        };
        let node_id = stream.pipe_wire_node_id();
        log::info!(
            "Portal Wayland listo: node_id={node_id}, tipo={:?}, tamaño={:?}, pos={:?}",
            stream.source_type(),
            stream.size(),
            stream.position()
        );
        let new_token = response.restore_token().map(str::to_owned);
        let fd = match proxy.open_pipe_wire_remote(&session, Default::default()).await {
            Ok(fd) => fd,
            Err(e) => {
                let _ = session.close().await;
                return Err(e.into());
            }
        };
        Ok::<_, anyhow::Error>((fd, node_id, new_token, session))
    })
}

#[cfg(not(test))]
fn run_wayland_portal_capture(
    window: bool,
    portal_key: &str,
    cursor: bool,
    slot: &Arc<FrameSlot>,
    stop: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    use std::os::fd::AsRawFd;

    let label = if window { "Captura Wayland (ventana)" } else { "Captura Wayland (pantalla)" };
    let cached_token = portal_tokens().lock().get(portal_key).cloned();
    if cached_token.is_some() {
        log::info!("{label}: intentando restaurar sesión del portal ({portal_key})");
    } else {
        log::info!("{label}: abriendo selector de XDG Desktop Portal ({portal_key})");
    }

    let (fd, node_id, new_token, session) = match open_wayland_portal_stream(window, cursor, cached_token.as_deref()) {
        Ok(ok) => ok,
        Err(e) if cached_token.is_some() && !is_portal_cancelled(&e) && !is_portal_not_found(&e) => {
            log::warn!("{label}: no se pudo restaurar la sesión previa ({e:#}); abriendo selector nuevo");
            portal_tokens().lock().remove(portal_key);
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            open_wayland_portal_stream(window, cursor, None)?
        }
        Err(e) => return Err(e),
    };

    if stop.load(Ordering::Relaxed) {
        drop(fd);
        let _ = pollster::block_on(session.close());
        return Ok(());
    }
    store_portal_token(portal_key, new_token, false);

    let result: anyhow::Result<()> = (|| {
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("pipewiresrc")
            .property("fd", fd.as_raw_fd())
            .property("path", node_id.to_string())
            .property("do-timestamp", true)
            .build()
            .map_err(|e| anyhow::anyhow!("Falta el plugin GStreamer `pipewiresrc` (instala gst-plugin-pipewire): {e}"))?;
        let queue = make_leaky_capture_queue()?;
        let convert = gst::ElementFactory::make("videoconvert").build()?;
        let caps = gst::ElementFactory::make("capsfilter").build()?;
        caps.set_property("caps", video_capture_caps());
        let appsink = gst_app::AppSink::builder()
            .sync(false)
            .max_buffers(1)
            .drop(true)
            .enable_last_sample(false)
            .build();

        pipeline.add_many([&src, &queue, &convert, &caps, appsink.upcast_ref()])?;
        gst::Element::link_many([&src, &queue, &convert, &caps, appsink.upcast_ref()])?;
        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            let detail = pipeline
                .bus()
                .and_then(|bus| drain_bus_messages(&bus, label).err());
            let _ = pipeline.set_state(gst::State::Null);
            if let Some(detail) = detail {
                anyhow::bail!("No se pudo arrancar el pipeline PipeWire: {e:?} ({detail})");
            }
            anyhow::bail!("No se pudo arrancar el pipeline PipeWire: {e:?}");
        }

        let pump_err = pump_video_appsink(&pipeline, &appsink, slot, stop, true, label);
        let _ = pipeline.set_state(gst::State::Null);
        if let Some(err) = pump_err {
            anyhow::bail!("{err}");
        }
        Ok(())
    })();

    drop(fd);
    let _ = pollster::block_on(session.close());
    result
}

#[cfg(not(test))]
fn run_x11_capture(window_id: Option<u32>, cursor: bool, fps: u32, slot: &Arc<FrameSlot>, stop: &Arc<AtomicBool>) {
    let label = if window_id.is_some() { "Captura X11 (ventana)" } else { "Captura X11 (pantalla)" };
    let Ok(src) = gst::ElementFactory::make("ximagesrc").build() else {
        log::warn!("{label}: plugin GStreamer `ximagesrc` no disponible");
        return;
    };
    src.set_property("use-damage", false);
    src.set_property("show-pointer", cursor);
    if let Some(wid) = window_id {
        src.set_property("xid", u64::from(wid));
    }
    let Ok(queue) = make_leaky_capture_queue() else { return };
    let Ok(convert) = gst::ElementFactory::make("videoconvert").build() else { return };
    let Ok(caps) = gst::ElementFactory::make("capsfilter").build() else { return };
    caps.set_property(
        "caps",
        gst::Caps::builder("video/x-raw")
            .field("format", "BGRA")
            .field("framerate", gst::Fraction::new(fps as i32, 1))
            .build(),
    );
    let appsink = gst_app::AppSink::builder()
        .sync(false)
        .max_buffers(1)
        .drop(true)
        .enable_last_sample(false)
        .build();
    let pipeline = gst::Pipeline::new();
    if pipeline.add_many([&src, &queue, &convert, &caps, appsink.upcast_ref()]).is_err()
        || gst::Element::link_many([&src, &queue, &convert, &caps, appsink.upcast_ref()]).is_err()
    {
        log::warn!("{label}: no se pudieron enlazar los elementos GStreamer");
        return;
    }
    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let detail = pipeline
            .bus()
            .and_then(|bus| drain_bus_messages(&bus, label).err());
        if let Some(detail) = detail {
            log::warn!("{label}: no se pudo arrancar la captura X11 ({e:?}: {detail})");
        } else {
            log::warn!("{label}: no se pudo arrancar la captura X11 ({e:?})");
        }
        let _ = pipeline.set_state(gst::State::Null);
        return;
    }
    if let Some(err) = pump_video_appsink(&pipeline, &appsink, slot, stop, true, label) {
        log::warn!("{label}: {err}");
    }
    let _ = pipeline.set_state(gst::State::Null);
}

fn drain_bus_messages(bus: &gst::Bus, label: &str) -> Result<bool, String> {
    while let Some(msg) = bus.pop() {
        match msg.view() {
            gst::MessageView::Error(err) => {
                let debug = err.debug().unwrap_or_default();
                return Err(format!("error GStreamer: {} ({debug})", err.error()));
            }
            gst::MessageView::Warning(warn) => {
                let debug = warn.debug().unwrap_or_default();
                log::warn!("{label}: aviso GStreamer: {} ({debug})", warn.error());
            }
            gst::MessageView::Eos(_) => {
                log::info!("{label}: fin del stream (EOS)");
                return Ok(true);
            }
            _ => {}
        }
    }
    Ok(false)
}

#[cfg(not(test))]
fn pump_video_appsink(
    pipeline: &gst::Pipeline,
    appsink: &gst_app::AppSink,
    slot: &Arc<FrameSlot>,
    stop: &Arc<AtomicBool>,
    force_opaque: bool,
    label: &str,
) -> Option<String> {
    let bus = pipeline.bus();
    let mut got_first = false;
    while !stop.load(Ordering::Relaxed) {
        if let Some(bus) = &bus {
            match drain_bus_messages(bus, label) {
                Ok(true) => return None,
                Ok(false) => {}
                Err(err) => return Some(err),
            }
        }
        let Some(sample) = appsink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else {
            continue;
        };
        let (Some(caps), Some(buffer)) = (sample.caps(), sample.buffer()) else {
            continue;
        };
        let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
            continue;
        };
        let Ok(frame) = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info) else {
            continue;
        };
        let w = frame.width() as usize;
        let h = frame.height() as usize;
        if w == 0 || h == 0 {
            continue;
        }
        let Ok(data) = frame.plane_data(0) else { continue };
        let stride = frame.plane_stride()[0] as usize;
        let bgra = copy_bgra_frame(data, stride, w, h, force_opaque);
        if !got_first {
            got_first = true;
            log::info!("{label}: primer frame recibido ({w}×{h})");
        }
        if let Some(pb) = PixelBuffer::from_bgra(w, h, bgra) {
            slot.publish(pb);
        }
    }
    None
}

fn run_system_audio(audio: Arc<AudioInput>, stop: Arc<AtomicBool>) {
    let label = "Audio del sistema (PipeWire)";
    if gst::init().is_err() {
        return;
    }
    let pipeline = gst::Pipeline::new();
    let src = match gst::ElementFactory::make("pipewiresrc").build() {
        Ok(el) => {
            if let Ok(props) = "props,stream.capture.sink=true".parse::<gst::Structure>() {
                el.set_property("stream-properties", props);
            }
            el
        }
        Err(_) => {
            log::warn!("{label}: falta el plugin GStreamer `pipewiresrc`");
            return;
        }
    };
    let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else { return };
    let Ok(resample) = gst::ElementFactory::make("audioresample").build() else { return };
    let Ok(caps) = gst::ElementFactory::make("capsfilter").build() else { return };
    let out_info = gst_audio::AudioInfo::builder(gst_audio::AudioFormat::F32le, SAMPLE_RATE, 2)
        .layout(gst_audio::AudioLayout::Interleaved)
        .build();
    let Ok(out_info) = out_info else { return };
    let Ok(audio_caps) = out_info.to_caps() else { return };
    caps.set_property("caps", &audio_caps);

    let appsink = gst_app::AppSink::builder()
        .sync(false)
        .max_buffers(8)
        .drop(true)
        .enable_last_sample(false)
        .build();
    if pipeline.add_many([&src, &conv, &resample, &caps, appsink.upcast_ref()]).is_err()
        || gst::Element::link_many([&src, &conv, &resample, &caps, appsink.upcast_ref()]).is_err()
    {
        log::warn!("{label}: no se pudieron enlazar los elementos GStreamer");
        return;
    }
    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let detail = pipeline
            .bus()
            .and_then(|bus| drain_bus_messages(&bus, label).err());
        if let Some(detail) = detail {
            log::warn!("{label}: no se pudo iniciar la captura de audio del sistema via PipeWire ({e:?}: {detail})");
        } else {
            log::warn!("{label}: no se pudo iniciar la captura de audio del sistema via PipeWire ({e:?})");
        }
        let _ = pipeline.set_state(gst::State::Null);
        return;
    }
    let bus = pipeline.bus();
    let mut pcm = Vec::<f32>::new();
    while !stop.load(Ordering::Relaxed) {
        if let Some(bus) = &bus {
            match drain_bus_messages(bus, label) {
                Ok(true) => break,
                Ok(false) => {}
                Err(err) => {
                    log::warn!("{label}: {err}");
                    break;
                }
            }
        }
        let Some(sample) = appsink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else {
            continue;
        };
        let Some(buf) = sample.buffer() else { continue };
        let Ok(map) = buf.map_readable() else { continue };
        let bytes = map.as_slice();
        pcm.clear();
        pcm.extend(bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
        if !pcm.is_empty() {
            audio.push_interleaved(&pcm, 2, None);
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
}

// ---------- Cámara (V4L2) y Micrófono (cpal) ----------

pub struct AvCapture {
    stop: Arc<AtomicBool>,
    camera: bool,
}

impl AvCapture {
    pub fn camera(device_id: &str, slot: Arc<FrameSlot>, canvas: (u32, u32), active: Arc<AtomicBool>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let path = device_id.to_string();
        let _ = std::thread::Builder::new().name("midulive-cam".into()).spawn(move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
            run_v4l2_camera(&path, slot, canvas, active, flag);
        });
        Self { stop, camera: true }
    }

    pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let wanted = device_id.map(str::to_string);
        let _ = std::thread::Builder::new().name("midulive-mic".into()).spawn(move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
            run_cpal_mic(wanted.as_deref(), input, flag);
        });
        Self { stop, camera: false }
    }

    pub fn needs_restart(&self, _follow_default: bool) -> bool {
        false
    }

    pub fn is_camera(&self) -> bool {
        self.camera
    }
}

impl Drop for AvCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run_v4l2_camera(
    device_path: &str,
    slot: Arc<FrameSlot>,
    canvas: (u32, u32),
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let dev = if device_path.is_empty() {
        v4l::Device::new(0)
    } else {
        v4l::Device::with_path(device_path)
    };
    let Ok(dev) = dev else {
        log::warn!("No se pudo abrir la cámara V4L2: {device_path}");
        return;
    };
    let mut fmt = match dev.format() {
        Ok(f) => f,
        Err(e) => {
            log::warn!("V4L2 format error ({device_path}): {e}");
            return;
        }
    };
    let target_h = canvas.0.clamp(480, 1080);
    let target_w = target_h * 16 / 9;
    fmt.width = target_w;
    fmt.height = target_h;
    // Preferir MJPG o YUYV por compatibilidad universal con webcams USB Linux.
    for fcc in [*b"MJPG", *b"YUYV"] {
        fmt.fourcc = FourCC::new(&fcc);
        if let Ok(applied) = dev.set_format(&fmt) {
            fmt = applied;
            break;
        }
    }
    let Ok(mut stream) = v4l::prelude::MmapStream::with_buffers(&dev, V4lBufType::VideoCapture, 4) else {
        log::warn!("No se pudo iniciar MmapStream V4L2 en {device_path}");
        return;
    };

    while !stop.load(Ordering::Relaxed) {
        if !active.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let Ok((buf, _meta)) = stream.next() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        if !slot.camera_due(super::sys::now_ns()) {
            continue;
        }
        let pb = match &fmt.fourcc.repr {
            b"MJPG" => image::load_from_memory_with_format(buf, image::ImageFormat::Jpeg).ok().and_then(|img| {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let mut bgra = vec![0u8; (w * h * 4) as usize];
                for (s, d) in rgba.as_raw().chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
                PixelBuffer::from_bgra(w as usize, h as usize, bgra)
            }),
            b"YUYV" => yuyv_to_bgra(buf, fmt.width as usize, fmt.height as usize),
            _ => None,
        };
        if let Some(pb) = pb {
            slot.publish(pb);
        }
    }
}

fn yuyv_to_bgra(src: &[u8], w: usize, h: usize) -> Option<PixelBuffer> {
    if src.len() < w * h * 2 {
        return None;
    }
    let mut bgra = vec![0u8; w * h * 4];
    let clamp = |v: i32| v.clamp(0, 255) as u8;
    for i in 0..(w * h / 2) {
        let y0 = i32::from(src[i * 4]) - 16;
        let u = i32::from(src[i * 4 + 1]) - 128;
        let y1 = i32::from(src[i * 4 + 2]) - 16;
        let v = i32::from(src[i * 4 + 3]) - 128;

        for (k, y) in [y0, y1].into_iter().enumerate() {
            let c = 298 * y;
            let r = clamp((c + 409 * v + 128) >> 8);
            let g = clamp((c - 100 * u - 208 * v + 128) >> 8);
            let b = clamp((c + 516 * u + 128) >> 8);
            let di = (i * 2 + k) * 4;
            bgra[di] = b;
            bgra[di + 1] = g;
            bgra[di + 2] = r;
            bgra[di + 3] = 255;
        }
    }
    PixelBuffer::from_bgra(w, h, bgra)
}

fn run_cpal_mic(wanted_id: Option<&str>, input: Arc<AudioInput>, stop: Arc<AtomicBool>) {
    let host = cpal::default_host();
    let device = wanted_id
        .and_then(|id| {
            host.input_devices().ok()?.find(|d| {
                d.id().map(|did| did.to_string() == id).unwrap_or(false)
                    || d.description().map(|desc| desc.name() == id).unwrap_or(false)
            })
        })
        .or_else(|| host.default_input_device());
    let Some(device) = device else {
        log::warn!("No se encontró ningún micrófono en Linux");
        return;
    };
    let Ok(config) = device.default_input_config() else {
        log::warn!("No se pudo leer la configuración del micrófono");
        return;
    };
    let channels = usize::from(config.channels());
    let rate = config.sample_rate();
    let input_cb = input.clone();
    let err_fn = |err| log::warn!("Error en captura de micrófono: {err}");

    let push_f32 = move |input: &AudioInput, data: &[f32]| {
        if channels == 0 || data.is_empty() {
            return;
        }
        if rate == SAMPLE_RATE {
            input.push_interleaved(data, channels, None);
        } else {
            let frames = data.len() / channels;
            input.push_resampled(frames, rate, None, |i| {
                let l = data[i * channels];
                let r = if channels > 1 { data[i * channels + 1] } else { l };
                [l, r]
            });
        }
    };

    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            config.into(),
            move |data: &[f32], _| push_f32(&input_cb, data),
            err_fn,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            config.into(),
            move |data: &[i16], _| {
                if rate == SAMPLE_RATE {
                    input_cb.push_i16_interleaved(data, channels, None);
                } else {
                    let f: Vec<f32> = data.iter().map(|&s| f32::from(s) / 32768.0).collect();
                    push_f32(&input_cb, &f);
                }
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::U16 => device.build_input_stream(
            config.into(),
            move |data: &[u16], _| {
                let f: Vec<f32> = data.iter().map(|&s| (f32::from(s) - 32768.0) / 32768.0).collect();
                push_f32(&input_cb, &f);
            },
            err_fn,
            None,
        ),
        _ => {
            log::warn!("Formato de audio de micrófono no soportado");
            return;
        }
    };
    let Ok(stream) = stream else {
        log::warn!("No se pudo abrir el stream del micrófono");
        return;
    };
    if stream.play().is_err() {
        return;
    }
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn detects_wayland_from_display_or_session_type() {
        assert!(!is_wayland_env(None, None));
        assert!(!is_wayland_env(Some(OsStr::new("")), Some(OsStr::new("x11"))));
        assert!(is_wayland_env(Some(OsStr::new("wayland-0")), None));
        assert!(is_wayland_env(Some(OsStr::new("wayland-1")), Some(OsStr::new("x11"))));
        assert!(is_wayland_env(None, Some(OsStr::new("wayland"))));
        assert!(is_wayland_env(None, Some(OsStr::new(" Wayland "))));
    }

    #[test]
    fn wayland_window_ids_are_unique_and_high_bit() {
        let a = next_wayland_window_id();
        let b = next_wayland_window_id();
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        assert_ne!(a, b);
        assert!(a & 0x8000_0000 != 0);
        assert!(b & 0x8000_0000 != 0);
    }

    #[test]
    fn forget_capture_clears_matching_portal_token() {
        let display = crate::config::SourceKind::Display {
            display_id: 1,
            show_cursor: true,
            uuid: Some("DP-1".into()),
        };
        let window = crate::config::SourceKind::Window { window_id: 0x8000_0042, title: "App".into() };
        portal_tokens().lock().insert(portal_key_for_display(&DisplayRef::of(1, Some("dp-1"))), "tok-d".into());
        portal_tokens().lock().insert(portal_key_for_window(0x8000_0042), "tok-w".into());

        forget_capture(&display);
        assert!(!portal_tokens().lock().contains_key("display:uuid:dp-1"));
        assert_eq!(portal_tokens().lock().get("window:2147483714").map(String::as_str), Some("tok-w"));

        forget_capture(&window);
        assert!(!portal_tokens().lock().contains_key("window:2147483714"));
    }

    #[test]
    fn selects_supported_cursor_mode() {
        use ashpd::desktop::screencast::CursorMode;
        use ashpd::enumflags2::BitFlags;

        let all = CursorMode::Hidden | CursorMode::Embedded | CursorMode::Metadata;
        assert_eq!(select_cursor_mode(true, all), Some(CursorMode::Embedded));
        assert_eq!(select_cursor_mode(false, all), Some(CursorMode::Hidden));
        assert_eq!(select_cursor_mode(true, CursorMode::Hidden | CursorMode::Metadata), Some(CursorMode::Metadata));
        assert_eq!(select_cursor_mode(false, BitFlags::from(CursorMode::Embedded)), Some(CursorMode::Embedded));
        assert_eq!(select_cursor_mode(true, BitFlags::empty()), None);
    }

    #[test]
    fn copy_bgra_frame_handles_stride_and_forces_opaque_alpha() {
        // 2x2 frame con stride 12 (4 bytes de padding por fila) y alfa inicial 0.
        let src = vec![
            10, 20, 30, 0, 40, 50, 60, 128, 0xAA, 0xBB, 0xCC, 0xDD,
            70, 80, 90, 0, 100, 110, 120, 10, 0xEE, 0xFF, 0x11, 0x22,
        ];
        let opaque = copy_bgra_frame(&src, 12, 2, 2, true);
        assert_eq!(
            opaque,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255,
                70, 80, 90, 255, 100, 110, 120, 255,
            ]
        );
        let preserved = copy_bgra_frame(&src, 12, 2, 2, false);
        assert_eq!(preserved[3], 0);
        assert_eq!(preserved[7], 128);
        assert_eq!(preserved[15], 10);
    }

    #[test]
    fn capture_caps_omits_framerate_restriction() {
        let _ = gst::init();
        let caps = video_capture_caps();
        let s = caps.structure(0).expect("caps structure");
        assert_eq!(s.name(), "video/x-raw");
        assert_eq!(s.get::<&str>("format").ok(), Some("BGRA"));
        assert!(!s.has_field("framerate"));
    }

    #[test]
    fn does_not_cache_portal_token_after_stop() {
        let key = "window:test-stop-token";
        portal_tokens().lock().remove(key);
        store_portal_token(key, Some("stale-tok".into()), true);
        assert!(!portal_tokens().lock().contains_key(key));
        store_portal_token(key, Some("fresh-tok".into()), false);
        assert_eq!(portal_tokens().lock().get(key).map(String::as_str), Some("fresh-tok"));
        portal_tokens().lock().remove(key);
    }
}

