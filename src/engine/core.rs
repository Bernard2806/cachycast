//! Núcleo del motor: hilo de composición, sesiones de codificación y salidas.
//!
//! Hay hasta dos lienzos: el principal y, opcionalmente, uno vertical con sus
//! propias posiciones de fuentes. Cada lienzo que se emite (o se graba) tiene
//! su codificador y su reparto a destinos; el audio se codifica una sola vez y
//! va a todos (salvo a los que lo piden a otra frecuencia).

use super::audio::{Mixer, SAMPLE_RATE};
use super::capture::{CaptureKey, FrameSlot, MaskedSlot};
use super::compositor::{Compositor, MetalResources, SourceFrame, Target};
use super::enhanced::{EnhancedState, Interleaver};
use super::flv::{self, MediaPacket, StreamInfo};
use super::gpu::{EncoderStatus, GpuSampler, GpuStats, Renderer};
use super::media::{StingerPlayer, VideoControl};
use super::output::{BroadcastOptions, Broadcaster, DestState, Headers, OutputWorkers, QueueSample};
use super::recorder::Recorder;
use super::segment::Segmenter;
use super::sys::PixelBuffer;
use super::video_encoder::{FrameTick, KeyframeNeed, KeyframeRequester, VideoEncoder, VideoEncoderConfig};
use crate::config::{
    AudioSettings, Canvas, Config, CountdownState, CustomTransition, Destination, EncoderKind, H264Profile,
    RateControl, Scene, Source, SourceKind, TransitionKind, TransitionSettings, VideoSettings,
    resolve_scene_transition,
};
use crate::i18n::tr;
use anyhow::{Result, bail};
use parking_lot::{Mutex, RwLock};
use std::any::Any;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

mod enhanced_session;

#[cfg(test)]
pub(crate) use enhanced_session::tests::fake_server;

/// Recibe los paquetes codificados de un lienzo y los reparte a directo y grabación.
#[derive(Default)]
struct Hub {
    interleaver: Option<Mutex<Interleaver>>,
    headers: Mutex<Headers>,
    broadcaster: RwLock<Option<Broadcaster>>,
    recorder: RwLock<Option<Recorder>>,
}

impl Hub {
    fn push(&self, pkt: &MediaPacket) {
        if let Some(interleaver) = &self.interleaver
            && pkt.kind != flv::PacketKind::Script
        {
            // Se conserva el orden también cuando AAC y VideoToolbox llaman desde hilos distintos.
            let mut interleaver = interleaver.lock();
            let late_video = |track| {
                if let Some(output) = self.broadcaster.read().as_ref() {
                    output.late_video(track);
                }
            };
            interleaver.push_with(pkt.clone(), Instant::now(), late_video, |ready| self.forward(&ready));
        } else {
            self.forward(pkt);
        }
    }

    fn forward(&self, pkt: &MediaPacket) {
        if pkt.header {
            self.headers.lock().update(pkt);
        }
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.push(pkt);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            r.push(pkt);
        }
    }

    fn idle(&self) -> bool {
        self.broadcaster.read().is_none() && self.recorder.read().is_none()
    }

    /// Tras instalar un reparto o una grabación con una copia de las cabeceras:
    /// le pasa las que llegaron entre la copia y la instalación. Sin esto, un
    /// destino o un MP4 podían quedarse sin la del vídeo para siempre.
    fn sync_headers(&self) {
        // Copia fuera del cerrojo: `add_regular_destination` toma los dos al revés.
        let headers = self.headers.lock().clone();
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.adopt_headers(&headers);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            // La grabación conserva la primera cabecera de cada tipo e ignora las repetidas.
            for pkt in headers.video.iter().chain(&headers.audio) {
                r.push(pkt);
            }
        }
    }
}

/// Reparte el audio (codificado una vez) a los lienzos que están en marcha.
#[derive(Default)]
struct AudioFanout {
    hubs: RwLock<Vec<Arc<Hub>>>,
    /// Cabecera AAC: la necesita cualquier lienzo que arranque más tarde.
    header: Mutex<Option<MediaPacket>>,
}

impl AudioFanout {
    fn push(&self, pkt: MediaPacket) {
        if pkt.track != 0 {
            // A otra frecuencia: sólo para los destinos que la piden, nunca para la
            // grabación ni para Enhanced Broadcasting.
            for hub in self.hubs.read().iter().filter(|h| h.interleaver.is_none()) {
                if let Some(b) = hub.broadcaster.read().as_ref() {
                    b.push(&pkt);
                }
            }
            return;
        }
        if pkt.header {
            *self.header.lock() = Some(pkt.clone());
        }
        for hub in self.hubs.read().iter() {
            hub.push(&pkt);
        }
    }

    fn add(&self, hub: &Arc<Hub>) {
        let mut hubs = self.hubs.write();
        if let Some(header) = self.header.lock().clone() {
            hub.push(&header);
        }
        hubs.push(hub.clone());
    }

    fn remove(&self, hub: &Arc<Hub>) {
        self.hubs.write().retain(|h| !Arc::ptr_eq(h, hub));
    }
}

/// Codificador y reparto de un lienzo.
struct Pipeline {
    encoder: Arc<VideoEncoder>,
    kind: EncoderKind,
    hub: Arc<Hub>,
    info: SessionInfo,
    /// Bitrate dinámico (`None` si está desactivado).
    governor: Option<Mutex<Governor>>,
}

struct Session {
    /// Por lienzo: [principal, vertical].
    pipelines: [Option<Pipeline>; 2],
    /// Codificador propio para grabación local cuando no reutiliza el de emisión.
    recording: Option<Pipeline>,
    /// Twitch Enhanced Broadcasting: sus calidades y su conexión.
    enhanced: Option<enhanced_session::Enhanced>,
    audio: Arc<AudioFanout>,
    started: Instant,
}

fn ix(canvas: Canvas) -> usize {
    match canvas {
        Canvas::Main => 0,
        Canvas::Vertical => 1,
    }
}

#[derive(Clone)]
struct SessionInfo {
    width: u32,
    height: u32,
    fps: u32,
    video_kbps: u32,
    audio_kbps: u32,
    hevc: bool,
}

impl SessionInfo {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            width: self.width,
            height: self.height,
            fps: self.fps,
            video_kbps: self.video_kbps,
            audio_kbps: self.audio_kbps,
            hevc: self.hevc,
        }
    }
}

#[derive(Clone)]
struct CaptureSlot {
    raw: Arc<FrameSlot>,
    mask: Option<Arc<MaskedSlot>>,
}

impl CaptureSlot {
    fn generation(&self) -> (u64, u64) {
        let masked = self.mask.as_ref().map_or(0, |m| m.generation());
        if masked == 0 { (self.raw.generation(), 0) } else { (0, masked) }
    }

    fn frame(&self) -> Option<SourceFrame> {
        if let Some((frame, person, stamp)) = self.mask.as_ref().and_then(|m| m.get()) {
            return Some(SourceFrame { frame, person: Some(person), stamp });
        }
        self.raw.stamped().map(|(frame, stamp)| SourceFrame { frame, person: None, stamp })
    }
}

type CaptureSlots = HashMap<CaptureKey, CaptureSlot>;

/// Sesión de una captura que se está reabriendo (ver `Inner::reopen_capture`).
struct Reopening;

struct CaptureEntry {
    slot: Arc<FrameSlot>,
    /// Sólo en vídeos: silencio y bucle, que se ajustan sin reiniciar.
    video: Option<Arc<VideoControl>>,
    /// Sólo mientras alguna fuente visible de esta captura quita el fondo.
    segmenter: Option<Segmenter>,
    _session: Arc<dyn Any + Send + Sync>,
}

/// Modo de una transición en curso.
enum TransitionMode {
    Blend {
        duration: Duration,
        kind: TransitionKind,
    },
    Stinger {
        player: StingerPlayer,
        vertical_player: Option<StingerPlayer>,
        transition_point_ms: u64,
    },
}

/// Cambio de escena en curso.
struct Transition {
    from: Arc<Scene>,
    start: Instant,
    mode: TransitionMode,
}

/// Estado de la transición resuelto para el tick actual del compositor.
enum TransitionFrame {
    Blend {
        from: Arc<Scene>,
        t: f32,
        kind: TransitionKind,
    },
    Stinger {
        from: Arc<Scene>,
        /// Fotograma Stinger por lienzo: `[Main, Vertical]`.
        overlays: [Option<PixelBuffer>; 2],
        switched: bool,
    },
}

impl TransitionFrame {
    fn from_scene(&self) -> &Arc<Scene> {
        match self {
            TransitionFrame::Blend { from, .. } | TransitionFrame::Stinger { from, .. } => from,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DestStats {
    pub id: u64,
    pub state: Option<DestState>,
    pub kbps: u32,
    pub dropped_frames: u64,
    /// Fotogramas de vídeo que llegaron a este destino (enviados + descartados).
    pub total_frames: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Levels {
    pub mic: (f32, f32),
    pub system: (f32, f32),
    pub master: (f32, f32),
    pub mic_live: bool,
    pub system_live: bool,
    /// El micrófono llega recortado del dispositivo (ver `AudioInput::clipping`).
    pub mic_clipping: bool,
}

/// Bitrate de vídeo de un lienzo en marcha: el configurado y el que usa ahora
/// (menor si el bitrate dinámico lo ha bajado por congestión).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasBitrate {
    pub canvas: Canvas,
    pub current: u32,
    pub target: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub render_fps: f32,
    pub streaming: bool,
    pub recording: bool,
    pub stream_secs: u64,
    pub record_secs: u64,
    pub frames_encoded: u64,
    pub frames_lagged: u64,
    /// Frames que el codificador no pudo procesar.
    pub frames_failed: u64,
    pub total_kbps: u32,
    pub dests: Vec<DestStats>,
    pub bitrates: Vec<CanvasBitrate>,
    pub record_bytes: u64,
    pub record_error: Option<String>,
    pub cpu_percent: f32,
    pub mem_mb: f32,
    pub gpu: GpuStats,
    /// Codificadores activos (uno por lienzo que emite o graba, más las
    /// calidades de Twitch Enhanced Broadcasting).
    pub encoders: Vec<EncoderStatus>,
    /// Twitch Enhanced Broadcasting en la emisión en curso.
    pub enhanced: Option<EnhancedState>,
}

/// Estado de la imagen de una fuente antes de emitir.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHealth {
    /// Todavía no ha llegado ningún frame (permiso denegado, dispositivo ocupado…).
    Missing,
    /// La imagen es negra.
    Black,
    Ok,
}

/// Se publica al cambiar los codificadores. El hilo de composición sólo lee
/// esta instantánea mientras se prepara otra sesión de VideoToolbox.
struct RenderSession {
    encoders: enhanced_session::CanvasEncoders,
    started: Instant,
}

struct Inner {
    scene: Mutex<Arc<Scene>>,
    scene_version: AtomicU64,
    video: Mutex<VideoSettings>,
    /// Tamaño del lienzo vertical (`None`: desactivado).
    vertical: Mutex<Option<(u32, u32)>>,
    transition: Mutex<TransitionSettings>,
    custom_transitions: Mutex<Vec<CustomTransition>>,
    active_transition: Mutex<Option<Transition>>,
    /// Lienzos que muestra el preview (por índice de lienzo).
    preview_canvases: Mutex<[bool; 2]>,
    /// Alguien usa los frames (preview visible, emisión o grabación).
    consuming: Arc<AtomicBool>,
    captures: Mutex<HashMap<CaptureKey, CaptureEntry>>,
    /// Pantallas, ventanas y cámaras visibles en las demás escenas. En directo
    /// (o grabando) siguen abiertas: al cambiar de escena ya tienen imagen.
    standby: Mutex<Vec<CaptureKey>>,
    capture_slots: Mutex<Arc<CaptureSlots>>,
    audio_sessions: Mutex<AudioSessions>,
    /// Último preview de cada lienzo.
    preview: Mutex<[Option<PixelBuffer>; 2]>,
    /// Tamaño en pantalla del preview de cada lienzo.
    preview_size: Mutex<[(u32, u32); 2]>,
    /// Mensaje del chat que muestran las fuentes «Chat individual».
    chat_highlight: Mutex<Option<Arc<crate::config::ChatHighlight>>>,
    /// Alerta que muestran las fuentes «Alertas de Twitch».
    twitch_alert: Mutex<Option<Arc<crate::config::TwitchAlert>>>,
    /// Últimos mensajes, para las fuentes «Chat».
    chat_messages: Mutex<Arc<Vec<crate::config::ChatMessage>>>,
    /// Última vez (ns) que la UI pintó el preview; si deja de pintarse (ventana
    /// oculta, pantalla bloqueada) el motor deja de renderizarlo.
    preview_seen_ns: AtomicU64,
    preview_tx: async_channel::Sender<()>,
    native_sizes: Mutex<HashMap<u64, (f32, f32)>>,
    /// Dónde está el mensaje del chat en cada lienzo (ver `Compositor::chat_rect`).
    chat_rects: Mutex<[Option<(f32, f32, f32, f32)>; 2]>,
    mixer: Arc<Mixer>,
    /// Serializa la creación y precalentamiento de codificadores fuera de `session.lock()`
    /// para que `Engine::stats()` en la UI nunca espere a VideoToolbox.
    pipeline_init: Mutex<()>,
    session: Mutex<Option<Session>>,
    render_session: Mutex<Option<Arc<RenderSession>>>,
    output_workers: OutputWorkers,
    stream_started: Mutex<Option<Instant>>,
    record_started: Mutex<Option<Instant>>,
    last_record_path: Mutex<Option<PathBuf>>,
    last_record_error: Mutex<Arc<Mutex<Option<String>>>>,
    render_fps_x100: AtomicU32,
    frames_lagged: AtomicU64,
    running: AtomicBool,
    cpu: Mutex<CpuSampler>,
    gpu: Mutex<GpuSampler>,
    /// Con qué compone el compositor (lo actualiza su hilo).
    renderer: Mutex<Renderer>,
    /// Hilo del compositor: se espera al apagar para liberar GPU/NVENC antes de salir.
    compositor_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    enhanced: enhanced_session::Shared,
}

#[derive(Default)]
struct AudioSessions {
    mic: Option<(Option<String>, Arc<dyn Any + Send + Sync>)>,
    system: Option<Arc<dyn Any + Send + Sync>>,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

/// ¿Se ve la fuente en algún lienzo activo?
fn shown(source: &Source, vertical: bool) -> bool {
    source.visible || (vertical && source.layout(Canvas::Vertical).visible)
}

fn drawable(source: &Source, canvas: Canvas) -> bool {
    let layout = source.layout(canvas);
    layout.visible && source.opacity > 0.001 && layout.w >= 1.0 && layout.h >= 1.0
}

/// Capturas que conviene tener abiertas en directo aunque no se vean: las que
/// tardan en dar su primera imagen (abrir una pantalla o una cámara lleva de
/// 0,2 a 1 s, más que una transición). Los vídeos y las páginas no: sonarían o
/// gastarían CPU sin verse.
fn standby_captures(scenes: &[Scene], vertical: bool) -> Vec<CaptureKey> {
    let mut keys = Vec::new();
    for source in scenes.iter().flat_map(|s| &s.sources).filter(|s| shown(s, vertical)) {
        let warm = matches!(source.kind, SourceKind::Display { .. } | SourceKind::Window { .. } | SourceKind::Camera { .. });
        if let Some(key) = CaptureKey::for_source(&source.kind).filter(|k| warm && !keys.contains(k)) {
            keys.push(key);
        }
    }
    keys
}

impl Inner {
    /// Llamar con el cerrojo de sesión tomado para publicar los cambios en orden.
    fn publish_encoders(&self, session: Option<&Session>) {
        let next = session.filter(|s| !s.is_empty()).map(|s| Arc::new(RenderSession {
            encoders: s.canvas_encoders(),
            started: s.started,
        }));
        let previous = std::mem::replace(&mut *self.render_session.lock(), next);
        // El último Arc puede drenar VideoToolbox al soltarse, fuera del cerrojo de render.
        drop(previous);
    }

    /// Vuelve a abrir la captura `key` conservando su hueco de frames: la fuente
    /// sigue mostrando la última imagen hasta que llegue la primera nueva. La
    /// anterior se cierra antes (en otro hilo: cerrarla bloquea un rato), por si
    /// el dispositivo no admite dos sesiones a la vez.
    fn reopen_capture(self: &Arc<Self>, key: &CaptureKey) {
        let old = {
            let mut captures = self.captures.lock();
            let Some(entry) = captures.get_mut(key) else { return };
            std::mem::replace(&mut entry._session, Arc::new(Reopening))
        };
        let inner = Arc::downgrade(self);
        let key = key.clone();
        platform::process::spawn_detached("midulive-reopen", move || {
            drop(old);
            let Some(inner) = inner.upgrade() else { return };
            let video = inner.video.lock().clone();
            let mut captures = inner.captures.lock();
            // Si entretanto la escena dejó de necesitarla (o se volvió a crear), nada que hacer.
            let Some(entry) = captures.get_mut(&key) else { return };
            if entry._session.downcast_ref::<Reopening>().is_none() {
                return;
            }
            entry._session = super::start_capture(&key, entry.slot.clone(), &video, entry.video.clone(), &inner.consuming);
        });
    }

    /// Arranca las capturas que necesitan la escena (y la saliente, durante una
    /// transición) y suelta las demás. Lo mismo con la segmentación de personas.
    fn sync_captures(&self) {
        let scene = self.scene.lock().clone();
        let from = self.active_transition.lock().as_ref().map(|t| t.from.clone());
        let video = self.video.lock().clone();
        let vertical = self.vertical.lock().is_some();
        let sources: Vec<&Source> = scene
            .sources
            .iter()
            .chain(from.iter().flat_map(|s| s.sources.iter()))
            .filter(|s| shown(s, vertical))
            .collect();
        let mut needed: Vec<CaptureKey> = sources.iter().filter_map(|s| CaptureKey::for_source(&s.kind)).collect();
        let foreground = needed.len();
        if self.stream_started.lock().is_some() || self.record_started.lock().is_some() {
            for key in self.standby.lock().iter() {
                if !needed.contains(key) {
                    needed.push(key.clone());
                }
            }
        }
        // Captura → calidad del recorte (rápida sólo si todas sus fuentes la piden).
        let mut segmented: HashMap<CaptureKey, bool> = HashMap::new();
        for source in sources.iter().filter(|s| s.effects.remove_background && s.kind.supports_background_removal()) {
            if let Some(key) = CaptureKey::for_source(&source.kind) {
                let fast = segmented.entry(key).or_insert(true);
                *fast &= source.effects.fast_cutout;
            }
        }
        let mut captures = self.captures.lock();
        let unused: Vec<CaptureKey> = captures.keys().filter(|key| !needed.contains(key)).cloned().collect();
        let removed: Vec<CaptureEntry> = unused.iter().filter_map(|key| captures.remove(key)).collect();
        if !removed.is_empty() {
            // Cerrar una cámara o una captura puede tardar: nunca en el hilo de
            // composición (al acabar una transición) ni en el de la interfaz.
            platform::process::spawn_detached("midulive-close-capture", move || drop(removed));
        }
        for (index, key) in needed.into_iter().enumerate() {
            let standby = index >= foreground;
            if let Some(entry) = captures.get(&key) {
                entry.slot.standby.store(standby, Ordering::Relaxed);
                continue;
            }
            let slot = Arc::new(FrameSlot::default());
            slot.standby.store(standby, Ordering::Relaxed);
            let control = matches!(key, CaptureKey::Video(_)).then(|| {
                let control = Arc::new(VideoControl::default());
                self.mixer.add_input(&control.audio);
                control
            });
            let session = super::start_capture(&key, slot.clone(), &video, control.clone(), &self.consuming);
            captures.insert(key, CaptureEntry { slot, video: control, segmenter: None, _session: session });
        }
        for (key, entry) in captures.iter_mut() {
            let wanted = segmented.get(key).copied();
            if entry.segmenter.as_ref().map(|s| s.fast) != wanted {
                entry.segmenter = wanted.map(|fast| Segmenter::start(entry.slot.clone(), fast, self.consuming.clone()));
            }
        }
        // Varias fuentes pueden compartir un vídeo: suena si alguna no está
        // silenciada y se repite si alguna lo pide.
        for (key, entry) in captures.iter() {
            let (CaptureKey::Video(path), Some(control)) = (key, &entry.video) else { continue };
            let (mut muted, mut looping) = (true, false);
            for source in &sources {
                if let SourceKind::Video { path: p, looping: l, muted: m } = &source.kind
                    && p == path
                {
                    muted &= *m;
                    looping |= *l;
                }
            }
            control.audio.set_muted(muted);
            control.looping.store(looping, Ordering::Relaxed);
        }
        // El render lee una instantánea inmutable, incluso mientras se abre una captura nueva.
        *self.capture_slots.lock() = Arc::new(captures.iter().map(|(key, entry)| {
            (key.clone(), CaptureSlot { raw: entry.slot.clone(), mask: entry.segmenter.as_ref().map(|s| s.output.clone()) })
        }).collect());
    }

    /// Progreso de la transición en curso. Si acaba de terminar, la quita y
    /// devuelve `ended = true`.
    fn transition_progress(&self) -> (Option<TransitionFrame>, bool) {
        let mut active = self.active_transition.lock();
        let Some(transition) = active.as_ref() else { return (None, false) };
        match &transition.mode {
            TransitionMode::Blend { duration, kind } => {
                let t = transition.start.elapsed().as_secs_f32() / duration.as_secs_f32().max(0.001);
                if t >= 1.0 {
                    *active = None;
                    return (None, true);
                }
                (Some(TransitionFrame::Blend { from: transition.from.clone(), t, kind: *kind }), false)
            }
            TransitionMode::Stinger { player, vertical_player, transition_point_ms } => {
                let both_done = player.is_finished() && vertical_player.as_ref().is_none_or(StingerPlayer::is_finished);
                if both_done {
                    *active = None;
                    return (None, true);
                }
                let (main_overlay, pos_ms) = player.snapshot();
                let vert_overlay = vertical_player.as_ref().and_then(|vp| vp.snapshot().0);
                let elapsed = transition.start.elapsed();
                if (main_overlay.is_none() && vert_overlay.is_none() && elapsed > Duration::from_secs(3))
                    || elapsed > Duration::from_secs(60)
                {
                    log::warn!("Transición Stinger cancelada por tiempo de espera agotado");
                    *active = None;
                    return (None, true);
                }
                let switched = main_overlay.is_some() && pos_ms >= *transition_point_ms;
                let overlays = [main_overlay.clone(), vert_overlay.or(main_overlay)];
                (Some(TransitionFrame::Stinger { from: transition.from.clone(), overlays, switched }), false)
            }
        }
    }
}

impl Engine {
    /// Crea el motor y arranca el hilo de composición. Devuelve también el canal
    /// que avisa a la UI de que hay un frame de preview nuevo.
    pub fn new(config: &Config) -> (Self, async_channel::Receiver<()>) {
        // Antes de abrir ninguna captura: la primera ya sale sin los avisos.
        super::devices::set_hide_notifications(config.hide_notifications);
        let (preview_tx, preview_rx) = async_channel::bounded(1);
        let vertical = config.vertical.enabled.then_some((config.vertical.width, config.vertical.height));
        let inner = Arc::new(Inner {
            scene: Mutex::new(Arc::new(config.active_scene().clone())),
            scene_version: AtomicU64::new(1),
            video: Mutex::new(config.video.clone()),
            vertical: Mutex::new(vertical),
            transition: Mutex::new(config.transition.clone()),
            custom_transitions: Mutex::new(config.transitions.clone()),
            active_transition: Mutex::new(None),
            preview_canvases: Mutex::new([true, false]),
            consuming: Arc::new(AtomicBool::new(true)),
            captures: Mutex::new(HashMap::new()),
            standby: Mutex::new(standby_captures(&config.scenes, vertical.is_some())),
            capture_slots: Mutex::default(),
            audio_sessions: Mutex::new(AudioSessions::default()),
            preview: Mutex::new([None, None]),
            preview_size: Mutex::new([(960, 540), (540, 960)]),
            chat_highlight: Mutex::new(None),
            twitch_alert: Mutex::new(None),
            chat_messages: Mutex::default(),
            preview_seen_ns: AtomicU64::new(super::sys::now_ns()),
            preview_tx,
            native_sizes: Mutex::new(HashMap::new()),
            chat_rects: Mutex::default(),
            mixer: Mixer::start(),
            pipeline_init: Mutex::new(()),
            session: Mutex::new(None),
            render_session: Mutex::new(None),
            output_workers: OutputWorkers::default(),
            stream_started: Mutex::new(None),
            record_started: Mutex::new(None),
            last_record_path: Mutex::new(None),
            last_record_error: Default::default(),
            render_fps_x100: AtomicU32::new(0),
            frames_lagged: AtomicU64::new(0),
            running: AtomicBool::new(true),
            cpu: Mutex::new(CpuSampler::default()),
            gpu: Mutex::new(GpuSampler::default()),
            renderer: Mutex::new(Renderer::Pending),
            compositor_thread: Mutex::new(None),
            enhanced: enhanced_session::Shared::default(),
        });
        // VideoToolbox puede tardar en aplicar un bitrate. El compositor sólo
        // avisa al hilo de control y nunca espera a que termine ese ajuste.
        let (adapt_tx, adapt_rx) = crossbeam_channel::bounded(1);
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("midulive-bitrate".into())
            .spawn(move || {
                let mut next_revive = Instant::now();
                while adapt_rx.recv().is_ok() {
                    let Some(inner) = weak.upgrade() else { break };
                    let now = Instant::now();
                    adapt_bitrate(&inner, now);
                    if now >= next_revive {
                        next_revive = now + Duration::from_secs(1);
                        Engine { inner }.revive_enhanced();
                    }
                }
            })
            .expect("spawn bitrate thread");
        let weak = Arc::downgrade(&inner);
        let compositor_thread = std::thread::Builder::new()
            .name("midulive-compositor".into())
            .spawn(move || compositor_loop(weak, adapt_tx))
            .expect("spawn compositor thread");
        *inner.compositor_thread.lock() = Some(compositor_thread);
        let engine = Self { inner };
        engine.inner.sync_captures();
        engine.apply_audio(&config.audio);
        (engine, preview_rx)
    }

    pub fn mixer(&self) -> &Arc<Mixer> {
        &self.inner.mixer
    }

    // ----- escena y captura -----

    /// Últimos mensajes del chat, en orden, para las fuentes «Chat».
    pub fn set_chat_messages(&self, messages: Vec<crate::config::ChatMessage>) {
        *self.inner.chat_messages.lock() = Arc::new(messages);
    }

    pub fn wants_chat_feed(&self) -> bool {
        let vertical = self.inner.vertical.lock().is_some();
        let wanted = |scene: &Scene| scene.sources.iter().any(|s| {
            matches!(s.kind, SourceKind::ChatFeed(_)) && (drawable(s, Canvas::Main) || (vertical && drawable(s, Canvas::Vertical)))
        });
        wanted(&self.inner.scene.lock()) || self.inner.active_transition.lock().as_ref().is_some_and(|t| wanted(&t.from))
    }

    pub fn chat_messages(&self) -> Arc<Vec<crate::config::ChatMessage>> {
        self.inner.chat_messages.lock().clone()
    }

    /// Muestra (o quita) un mensaje del chat en las fuentes «Chat individual».
    pub fn set_chat_highlight(&self, chat: Option<crate::config::ChatHighlight>) {
        *self.inner.chat_highlight.lock() = chat.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Muestra (o quita) una alerta en las fuentes «Alertas de Twitch»: sólo la
    /// reciben los codificadores de Twitch (y el preview).
    pub fn set_twitch_alert(&self, alert: Option<crate::config::TwitchAlert>) {
        *self.inner.twitch_alert.lock() = alert.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Cambia la escena. Si es otra escena (no una edición de la misma), el
    /// cambio se hace con la transición configurada.
    pub fn set_scene(&self, scene: &Scene) {
        let next = Arc::new(scene.clone());
        {
            let mut current = self.inner.scene.lock();
            if current.id != next.id {
                let global = self.inner.transition.lock().clone();
                let custom = self.inner.custom_transitions.lock().clone();
                let settings = resolve_scene_transition(&next, &global, &custom);
                let next_transition = if let Some(stinger) = settings.active_stinger() {
                    if std::path::Path::new(&stinger.path).is_file() {
                        let audio = Arc::new(super::audio::AudioInput::default());
                        self.inner.mixer.add_input(&audio);
                        let player =
                            StingerPlayer::start(&stinger.path, audio, stinger.muted, stinger.clamped_volume());
                        let vertical_player = self.inner.vertical.lock().is_some().then(|| {
                            stinger.vertical_path_opt().filter(|vp| std::path::Path::new(vp).is_file()).map(|vp| {
                                let silent = Arc::new(super::audio::AudioInput::default());
                                StingerPlayer::start(vp, silent, true, 0.0)
                            })
                        }).flatten();
                        Some(Transition {
                            from: current.clone(),
                            start: Instant::now(),
                            mode: TransitionMode::Stinger {
                                player,
                                vertical_player,
                                transition_point_ms: u64::from(stinger.transition_point_ms),
                            },
                        })
                    } else {
                        log::warn!("Archivo de transición Stinger no encontrado: {}", stinger.path);
                        None
                    }
                } else {
                    let duration = settings.duration();
                    (!duration.is_zero()).then(|| Transition {
                        from: current.clone(),
                        start: Instant::now(),
                        mode: TransitionMode::Blend { duration, kind: settings.kind },
                    })
                };
                *self.inner.active_transition.lock() = next_transition;
            }
            *current = next;
        }
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        self.inner.sync_captures();
    }

    /// Todas las escenas. En directo, sus pantallas, ventanas y cámaras siguen
    /// abiertas (ver `standby_captures`); se aplica en el siguiente `set_scene`.
    pub fn set_scenes(&self, scenes: &[Scene]) {
        let vertical = self.inner.vertical.lock().is_some();
        *self.inner.standby.lock() = standby_captures(scenes, vertical);
    }

    /// Un arrastre sólo cambia la geometría. Los lectores conservan su escena
    /// y varios movimientos entre dos fotogramas pueden editar la misma copia.
    pub fn set_source_geometry(&self, id: u64, canvas: Canvas, rect: crate::config::Rect, crop: crate::config::Crop) {
        let mut scene = self.inner.scene.lock();
        if let Some(source) = Arc::make_mut(&mut scene).sources.iter_mut().find(|s| s.id == id) {
            source.set_geometry(canvas, rect, crop);
        }
    }

    /// Oculta (o deja de ocultar) los avisos de macOS en las capturas de pantalla
    /// y del audio del sistema. Las que están en marcha se reabren al momento.
    pub fn set_hide_notifications(&self, on: bool) {
        super::devices::set_hide_notifications(on);
    }

    pub fn set_transition(&self, transition: TransitionSettings) {
        *self.inner.transition.lock() = transition;
    }

    pub fn set_custom_transitions(&self, transitions: Vec<CustomTransition>) {
        *self.inner.custom_transitions.lock() = transitions;
    }

    /// ¿Hay una transición en curso? (Para pruebas e interfaz.)
    pub fn in_transition(&self) -> bool {
        self.inner.active_transition.lock().is_some()
    }

    /// Cambia resolución/fps. Se ignora el tamaño mientras hay una sesión activa.
    pub fn set_video(&self, video: &VideoSettings) {
        let live = self.inner.session.lock().is_some() || self.is_streaming() || self.is_recording();
        let mut current = self.inner.video.lock();
        let mut next = video.clone();
        if live {
            next.width = current.width;
            next.height = current.height;
            next.fps = current.fps;
        }
        let restart_captures = (current.width, current.height, current.fps) != (next.width, next.height, next.fps);
        *current = next;
        drop(current);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        if restart_captures {
            let old: Vec<_> = self.inner.captures.lock().drain().map(|(_, v)| v).collect();
            if !old.is_empty() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            self.inner.sync_captures();
        }
    }

    /// Activa (con su tamaño) o desactiva el lienzo vertical. Mientras se emite
    /// en vertical, el tamaño no cambia.
    pub fn set_vertical(&self, size: Option<(u32, u32)>) {
        let vertical_live = self.inner.session.lock().as_ref().is_some_and(|s| {
            s.pipelines[1].is_some() || s.enhanced.as_ref().is_some_and(|e| e.uses_vertical())
        });
        if vertical_live {
            return;
        }
        let mut current = self.inner.vertical.lock();
        if *current != size {
            *current = size;
            drop(current);
            self.inner.scene_version.fetch_add(1, Ordering::Release);
            self.inner.sync_captures();
        }
    }

    /// Lienzos que se ven en el preview (al menos uno; sin ninguno, el principal).
    pub fn set_preview_canvases(&self, canvases: &[Canvas]) {
        let mut wanted = [false; 2];
        for canvas in canvases {
            wanted[ix(*canvas)] = true;
        }
        if wanted == [false; 2] {
            wanted[ix(Canvas::Main)] = true;
        }
        let mut current = self.inner.preview_canvases.lock();
        *current = wanted;
    }

    /// Cierra y vuelve a abrir la captura de una fuente (recargar una página).
    pub fn restart_capture(&self, kind: &SourceKind) {
        #[cfg(target_os = "linux")]
        super::devices::forget_capture(kind);
        if let Some(key) = CaptureKey::for_source(kind) {
            if let Some(removed) = self.inner.captures.lock().remove(&key) {
                platform::process::spawn_detached("midulive-close-capture", move || drop(removed));
            }
            self.inner.sync_captures();
        }
    }

    pub fn apply_audio(&self, audio: &AudioSettings) {
        let mixer = &self.inner.mixer;
        mixer.mic.set_volume(audio.mic_volume);
        mixer.mic.set_muted(audio.mic_muted);
        mixer.mic.set_voice_processing(audio.voice_processing);
        mixer.system.set_volume(audio.system_volume);
        mixer.system.set_muted(audio.system_muted);
        let mut sessions = self.inner.audio_sessions.lock();
        // Micrófono
        let want_mic = audio.mic_enabled.then(|| audio.mic_device.clone());
        let have_mic = sessions.mic.as_ref().map(|(device, _)| device.clone());
        if want_mic != have_mic {
            if let Some((_, old)) = sessions.mic.take() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            mixer.mic.clear();
            if let Some(device) = want_mic
                && let Some(session) = super::start_mic(device.as_deref(), mixer.mic.clone())
            {
                sessions.mic = Some((device, session));
            }
        }
        // Audio del sistema
        if audio.system_enabled != sessions.system.is_some() {
            if let Some(old) = sessions.system.take() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            mixer.system.clear();
            if audio.system_enabled {
                sessions.system = super::start_system_audio(mixer.system.clone());
            }
        }
    }

    /// Reabre el micrófono y las cámaras cuando su dispositivo deja de ser el
    /// adecuado o deja de funcionar (ver `AvCapture::needs_restart`): sigue al
    /// micro elegido cuando se enchufa, vuelve al predeterminado si se
    /// desenchufa y recupera una cámara que se desconecta, se para o se cuelga.
    /// En directo no cambia al nuevo predeterminado del sistema mientras el
    /// abierto funcione. Las consultas a CoreAudio/AVFoundation se hacen fuera
    /// de los cerrojos del motor para no frenar el compositor ni la interfaz.
    pub fn check_audio_devices(&self) {
        use super::devices::AvCapture;
        let follow_default = !(self.is_streaming() || self.is_recording());
        let mixer = &self.inner.mixer;
        let mic_snapshot = self.inner.audio_sessions.lock().mic.clone();
        if let Some((device, session)) = mic_snapshot
            && session.downcast_ref::<AvCapture>().is_some_and(|c| c.needs_restart(follow_default))
        {
            let mut sessions = self.inner.audio_sessions.lock();
            if sessions.mic.as_ref().is_some_and(|(_, cur)| Arc::ptr_eq(cur, &session)) {
                log::info!("Reabriendo el micrófono ({})", device.as_deref().unwrap_or("predeterminado del sistema"));
                let old = sessions.mic.take();
                mixer.mic.clear();
                if let Some(fresh) = super::start_mic(device.as_deref(), mixer.mic.clone()) {
                    sessions.mic = Some((device, fresh));
                }
                drop(sessions);
                if let Some((_, old)) = old {
                    platform::process::spawn_detached("midulive-close-capture", move || drop(old));
                }
            }
        }
        let cameras: Vec<(CaptureKey, Arc<dyn Any + Send + Sync>)> = self
            .inner
            .captures
            .lock()
            .iter()
            .filter(|(key, _)| matches!(key, CaptureKey::Camera(_)))
            .map(|(key, entry)| (key.clone(), entry._session.clone()))
            .collect();
        for (key, session) in cameras {
            if session.downcast_ref::<AvCapture>().is_some_and(|c| c.is_camera() && c.needs_restart(follow_default)) {
                log::info!("Reabriendo la cámara ({key:?})");
                self.inner.reopen_capture(&key);
            }
        }
    }

    /// Cómo está la imagen de cada fuente con captura de `scene` que se ve
    /// (para avisar antes de emitir).
    pub fn frame_health(&self, scene: &Scene) -> Vec<(u64, FrameHealth)> {
        let vertical = self.inner.vertical.lock().is_some();
        let captures = self.inner.captures.lock();
        scene
            .sources
            .iter()
            .filter(|s| shown(s, vertical))
            .filter_map(|source| {
                let key = CaptureKey::for_source(&source.kind)?;
                let health = match captures.get(&key).and_then(|entry| entry.slot.get()) {
                    None => FrameHealth::Missing,
                    // Una página puede ser transparente a propósito.
                    Some(_) if matches!(source.kind, SourceKind::Browser(_)) => FrameHealth::Ok,
                    Some(frame) if super::sys::is_black(&frame) => FrameHealth::Black,
                    Some(_) => FrameHealth::Ok,
                };
                Some((source.id, health))
            })
            .collect()
    }

    // ----- preview -----

    pub fn preview_frame(&self, canvas: Canvas) -> Option<PixelBuffer> {
        self.inner.preview.lock()[ix(canvas)].clone()
    }

    pub fn set_preview_size(&self, canvas: Canvas, width: u32, height: u32) {
        let size = (width.clamp(64, 3840), height.clamp(64, 3840));
        let mut current = self.inner.preview_size.lock();
        current[ix(canvas)] = size;
    }

    /// La UI lo llama cada vez que dibuja el preview.
    pub fn preview_seen(&self) {
        self.inner.preview_seen_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    }

    /// ¿Se está pintando el preview (ventana visible)?
    pub fn preview_visible(&self) -> bool {
        super::sys::now_ns().saturating_sub(self.inner.preview_seen_ns.load(Ordering::Relaxed)) < PREVIEW_STALE_NS
    }

    /// Dónde está el mensaje del chat en un lienzo (x, y, ancho, alto), si se ve.
    pub fn chat_rect(&self, canvas: Canvas) -> Option<(f32, f32, f32, f32)> {
        self.inner.chat_rects.lock()[ix(canvas)]
    }

    pub fn native_size(&self, source_id: u64) -> Option<(f32, f32)> {
        self.inner.native_sizes.lock().get(&source_id).copied()
    }

    // ----- sesión -----

    /// La sesión de codificación (audio incluido), creándola si hace falta.
    fn ensure_session<'a>(&self, guard: &'a mut Option<Session>, config: &Config) -> Result<&'a mut Session> {
        if guard.is_none() {
            let audio = Arc::new(AudioFanout::default());
            let sink = audio.clone();
            let started = self.inner.mixer.start_encoding(config.output.audio_bitrate_kbps, Box::new(move |pkt| sink.push(pkt)))?;
            *guard = Some(Session { pipelines: [None, None], recording: None, enhanced: None, audio, started });
        }
        Ok(guard.as_mut().expect("sesión creada"))
    }

    /// Codifica el audio también a la frecuencia que pide cada destino (ver
    /// `Platform::audio_rate`). Necesita la sesión ya creada.
    fn ensure_audio_rates(&self, destinations: &[Destination], config: &Config) -> Result<()> {
        for rate in destinations.iter().map(|d| d.platform.audio_rate()).filter(|r| *r != SAMPLE_RATE) {
            let Some(audio) = self.inner.session.lock().as_ref().map(|s| s.audio.clone()) else { return Ok(()) };
            self.inner.mixer.add_rate(rate, config.output.audio_bitrate_kbps, Box::new(move |pkt| audio.push(pkt)))?;
        }
        Ok(())
    }

    /// Codificador y reparto del lienzo `canvas`, creándolos si hace falta.
    /// El codificador se abre y precalienta fuera de `session.lock()` para no
    /// bloquear las consultas de estadísticas desde la interfaz.
    fn ensure_pipeline(&self, canvas: Canvas, config: &Config) -> Result<Arc<Hub>> {
        let _init = self.inner.pipeline_init.lock();
        {
            let guard = self.inner.session.lock();
            if let Some(session) = guard.as_ref()
                && let Some(pipeline) = &session.pipelines[ix(canvas)]
            {
                return Ok(pipeline.hub.clone());
            }
        }
        let video = self.inner.video.lock().clone();
        let out = &config.output;
        let mut vertical_changed = false;
        let (width, height) = match canvas {
            Canvas::Main => (video.width, video.height),
            Canvas::Vertical => {
                let size = (config.vertical.width, config.vertical.height);
                let mut v = self.inner.vertical.lock();
                if *v != Some(size) {
                    *v = Some(size);
                    vertical_changed = true;
                }
                size
            }
        };
        if vertical_changed {
            self.inner.sync_captures();
        }
        // Las plataformas verticales no aceptan HEVC: el vertical va siempre en H.264.
        let kind = match canvas {
            Canvas::Vertical if out.encoder.is_hevc() => EncoderKind::H264Hardware,
            _ => out.encoder,
        };
        let video_kbps = config.stream_bitrate(canvas);
        if video_kbps < config.canvas_bitrate(canvas) {
            log::info!("{width}×{height}: {video_kbps} kbps, el máximo que admiten todos sus destinos");
        }
        let info = SessionInfo {
            width,
            height,
            fps: video.fps,
            video_kbps,
            audio_kbps: out.audio_bitrate_kbps,
            hevc: kind.is_hevc(),
        };
        let hub = Arc::new(Hub::default());
        hub.push(&flv::metadata_packet(&info.stream_info()));
        let encoder_cfg = VideoEncoderConfig {
            width,
            height,
            fps: video.fps,
            bitrate_kbps: video_kbps,
            keyframe_sec: out.keyframe_interval_sec,
            kind,
            profile: out.profile,
            rate_control: out.rate_control,
            real_time: true,
            quality: None,
        };
        let sink_hub = hub.clone();
        let encoder = Arc::new(VideoEncoder::new(&encoder_cfg, Box::new(move |pkt| sink_hub.push(&pkt)))?);
        let mut guard = self.inner.session.lock();
        let session = self.ensure_session(&mut guard, config)?;
        session.audio.add(&hub);
        let governor = out.dynamic_bitrate.then(|| Mutex::new(Governor::new(video_kbps, 1)));
        session.pipelines[ix(canvas)] = Some(Pipeline { encoder, kind, hub: hub.clone(), info, governor });
        self.inner.publish_encoders(Some(session));
        drop(guard);
        // Fuerza recomposición a resolución completa en el siguiente tick.
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        Ok(hub)
    }

    /// Suelta los lienzos que ya no emiten ni graban (y la sesión si no queda ninguno).
    fn end_idle_pipelines(&self) {
        let mut guard = self.inner.session.lock();
        let Some(session) = guard.as_mut() else { return };
        for slot in session.pipelines.iter_mut().chain(std::iter::once(&mut session.recording)) {
            if slot.as_ref().is_some_and(|p| p.hub.idle())
                && let Some(pipeline) = slot.take()
            {
                session.audio.remove(&pipeline.hub);
            }
        }
        if session.is_empty() {
            self.inner.mixer.stop_encoding();
            *guard = None;
        }
        self.inner.publish_encoders(guard.as_ref());
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Codificador propio de grabación (calidad independiente del directo).
    fn ensure_recording_pipeline(&self, config: &Config) -> Result<(Arc<Hub>, StreamInfo, KeyframeRequester)> {
        let video = self.inner.video.lock().clone();
        let Some(video_kbps) = config.output.record_quality.bitrate_kbps(video.width, video.height, video.fps) else {
            let hub = self.ensure_pipeline(Canvas::Main, config)?;
            let info = self.inner.session.lock().as_ref()
                .and_then(|s| s.pipelines[0].as_ref())
                .map(|p| p.info.stream_info());
            let Some(info) = info else { bail!(tr("No hay sesión de codificación", "No encoding session")) };
            return Ok((hub, info, self.keyframe_requester(Canvas::Main)));
        };
        let _init = self.inner.pipeline_init.lock();
        {
            let guard = self.inner.session.lock();
            if let Some(session) = guard.as_ref()
                && let Some(pipeline) = &session.recording
            {
                return Ok((pipeline.hub.clone(), pipeline.info.stream_info(), requester_for(&pipeline.encoder)));
            }
        }
        let out = &config.output;
        let kind = out.record_codec.encoder_kind();
        let info = SessionInfo {
            width: video.width,
            height: video.height,
            fps: video.fps,
            video_kbps,
            audio_kbps: out.audio_bitrate_kbps,
            hevc: kind.is_hevc(),
        };
        let hub = Arc::new(Hub::default());
        hub.push(&flv::metadata_packet(&info.stream_info()));
        let encoder_cfg = VideoEncoderConfig {
            width: video.width,
            height: video.height,
            fps: video.fps,
            bitrate_kbps: video_kbps,
            keyframe_sec: out.keyframe_interval_sec,
            kind,
            profile: H264Profile::High,
            rate_control: RateControl::Abr,
            real_time: false,
            quality: out.record_quality.vt_quality(),
        };
        let sink_hub = hub.clone();
        let encoder = Arc::new(VideoEncoder::new(&encoder_cfg, Box::new(move |pkt| sink_hub.push(&pkt)))?);
        let mut guard = self.inner.session.lock();
        let session = self.ensure_session(&mut guard, config)?;
        session.audio.add(&hub);
        let requester = requester_for(&encoder);
        let stream_info = info.stream_info();
        session.recording = Some(Pipeline { encoder, kind, hub: hub.clone(), info, governor: None });
        self.inner.publish_encoders(Some(session));
        drop(guard);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        Ok((hub, stream_info, requester))
    }

    fn keyframe_requester(&self, canvas: Canvas) -> KeyframeRequester {
        let encoder = self.inner.session.lock().as_ref()
            .and_then(|s| s.pipelines[ix(canvas)].as_ref())
            .map(|p| Arc::downgrade(&p.encoder));
        Arc::new(move |_, need| {
            if let Some(encoder) = encoder.as_ref().and_then(Weak::upgrade) {
                encoder.request(need);
            }
        })
    }

    fn hub(&self, canvas: Canvas) -> Option<Arc<Hub>> {
        self.inner.session.lock().as_ref().and_then(|s| s.pipelines[ix(canvas)].as_ref()).map(|p| p.hub.clone())
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.stream_started.lock().is_some()
    }

    pub fn is_recording(&self) -> bool {
        self.inner.record_started.lock().is_some()
    }

    pub fn start_stream(&self, config: &Config) -> Result<()> {
        if !self.inner.running.load(Ordering::Relaxed) {
            bail!(tr("Midulive se está cerrando", "Midulive is closing"));
        }
        if self.is_streaming() {
            return Ok(());
        }
        let destinations: Vec<_> =
            config.destinations.iter().filter(|d| d.enabled && d.is_configured()).map(Destination::for_stream).collect();
        if destinations.is_empty() {
            bail!(tr(
                "No hay destinos activos con servidor y clave. Configúralos en Ajustes → Emisión.",
                "No active destinations with a server and stream key. Set them up in Settings → Stream.",
            ));
        }
        // Twitch con Enhanced Broadcasting va por su cuenta (su servidor lo da Twitch).
        let (enhanced, destinations): (Vec<_>, Vec<_>) =
            destinations.into_iter().partition(|d| d.uses_enhanced(config));
        for dest in &destinations {
            super::rtmp::parse_url(&dest.server).map_err(|e| anyhow::anyhow!("{}: {e}", dest.name))?;
        }
        let groups: Vec<(Canvas, Vec<_>)> = Canvas::ALL
            .into_iter()
            .map(|canvas| (canvas, destinations.iter().filter(|d| config.dest_canvas(d) == canvas).cloned().collect::<Vec<_>>()))
            .filter(|(_, dests)| !dests.is_empty())
            .collect();
        let mut hubs = Vec::with_capacity(groups.len());
        for (canvas, _) in &groups {
            match self.ensure_pipeline(*canvas, config) {
                Ok(hub) => hubs.push(hub),
                Err(e) => {
                    self.end_idle_pipelines();
                    return Err(e);
                }
            }
        }
        if let Err(e) = self.ensure_audio_rates(&destinations, config) {
            self.end_idle_pipelines();
            return Err(e);
        }
        for ((canvas, dests), hub) in groups.iter().zip(hubs) {
            let headers = hub.headers.lock().clone();
            let broadcaster = Broadcaster::start(
                self.inner.output_workers.clone(),
                dests,
                self.broadcast_options(*canvas, config),
                headers,
                self.keyframe_requester(*canvas),
            );
            *hub.broadcaster.write() = Some(broadcaster);
            hub.sync_headers();
        }
        *self.inner.stream_started.lock() = Some(Instant::now());
        self.inner.sync_captures();
        let names: Vec<&str> = destinations.iter().chain(&enhanced).map(|d| d.name.as_str()).collect();
        let video = self.inner.video.lock().clone();
        log::info!(
            "Emisión iniciada: {} · {}×{}@{} · {} {} kbps · audio {} kbps",
            names.join(", "), video.width, video.height, video.fps,
            config.output.encoder.label(), config.output.video_bitrate_kbps, config.output.audio_bitrate_kbps,
        );
        if let Some(dest) = enhanced.first() {
            self.start_enhanced(dest, config);
        }
        Ok(())
    }

    fn broadcast_options(&self, canvas: Canvas, config: &Config) -> BroadcastOptions {
        let hevc = self
            .inner
            .session
            .lock()
            .as_ref()
            .and_then(|s| s.pipelines[ix(canvas)].as_ref())
            .is_some_and(|p| p.info.hevc);
        BroadcastOptions {
            hevc,
            auto_reconnect: config.output.auto_reconnect,
            // Un directo no se da por perdido: si la red o el servidor vuelven
            // dentro de una hora, el destino vuelve como mucho 10 s después.
            max_reconnect_attempts: None,
            video_tracks: 1,
        }
    }

    /// Suma un destino a la emisión en curso. Si es el primero de su lienzo,
    /// arranca el codificador de ese lienzo.
    pub fn add_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !self.is_streaming() {
            return Ok(());
        }
        if !dest.is_configured() {
            bail!("{}", trf!("{}: falta el servidor o la clave", "{}: missing server or stream key", dest.name));
        }
        let dest = &dest.for_stream();
        if dest.uses_enhanced(config) {
            self.start_enhanced(dest, config);
            return Ok(());
        }
        self.add_regular_destination(dest, config)
    }

    /// Como [`Self::add_destination`], sin Enhanced Broadcasting.
    fn add_regular_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !self.is_streaming() {
            return Ok(());
        }
        super::rtmp::parse_url(&dest.server).map_err(|e| anyhow::anyhow!("{}: {e}", dest.name))?;
        let canvas = config.dest_canvas(dest);
        let hub = self.ensure_pipeline(canvas, config)?;
        if let Err(e) = self.ensure_audio_rates(std::slice::from_ref(dest), config) {
            self.end_idle_pipelines();
            return Err(e);
        }
        self.limit_bitrate(canvas, dest.platform.max_bitrate_kbps());
        let options = self.broadcast_options(canvas, config);
        let requester = self.keyframe_requester(canvas);
        let mut broadcaster = hub.broadcaster.write();
        match broadcaster.as_mut() {
            Some(b) => b.add(dest),
            None => {
                let headers = hub.headers.lock().clone();
                *broadcaster = Some(Broadcaster::start(
                    self.inner.output_workers.clone(), std::slice::from_ref(dest), options, headers, requester,
                ));
            }
        }
        Ok(())
    }

    /// Baja el bitrate de un lienzo que ya emite si supera `max` (el de un
    /// destino que se suma en pleno directo).
    fn limit_bitrate(&self, canvas: Canvas, max: u32) {
        let guard = self.inner.session.lock();
        let Some(pipeline) = guard.as_ref().and_then(|s| s.pipelines[ix(canvas)].as_ref()) else { return };
        if let Some(governor) = &pipeline.governor {
            governor.lock().limit(max);
        }
        let current = pipeline.encoder.bitrate_kbps();
        if current > max && pipeline.encoder.set_bitrate(max) {
            log::info!("Bitrate limitado por un destino nuevo: {current} → {max} kbps");
        }
    }

    /// Quita un destino de la emisión en curso. Si su lienzo se queda sin
    /// destinos (y no se graba), se para su codificador.
    pub fn remove_destination(&self, id: u64) {
        if self.remove_enhanced(id) {
            self.end_idle_pipelines();
            return;
        }
        let mut emptied = false;
        for canvas in Canvas::ALL {
            let Some(hub) = self.hub(canvas) else { continue };
            let mut slot = hub.broadcaster.write();
            if let Some(b) = slot.as_mut()
                && b.remove(id)
                && b.is_empty()
            {
                slot.take();
                emptied = true;
            }
        }
        if emptied {
            self.end_idle_pipelines();
        }
    }

    /// Recupera un punto común de audio y vídeo en las publicaciones conectadas.
    pub fn resync_stream(&self) -> bool {
        let guard = self.inner.session.lock();
        let Some(session) = guard.as_ref() else { return false };
        let now = Instant::now();
        let cutoff = now.saturating_duration_since(session.started).as_millis() as u32;
        let hubs = session.pipelines.iter().flatten().map(|p| &p.hub)
            .chain(session.enhanced.iter().map(|e| &e.hub));
        let mut requested = false;
        for hub in hubs {
            if let Some(b) = hub.broadcaster.read().as_ref() {
                requested |= b.resync(cutoff);
            }
        }
        if requested { self.inner.mixer.resync(now); }
        requested
    }

    pub fn stop_stream(&self) {
        let _install = self.inner.enhanced.installing.lock();
        self.inner.enhanced.reset();
        if let Some(session) = self.inner.session.lock().as_mut() {
            session.stop_enhanced();
        }
        for canvas in Canvas::ALL {
            if let Some(hub) = self.hub(canvas)
                && let Some(b) = hub.broadcaster.write().take()
            {
                b.stop();
            }
        }
        if let Some(started) = self.inner.stream_started.lock().take() {
            log::info!("Emisión detenida tras {} s", started.elapsed().as_secs());
        }
        self.end_idle_pipelines();
        self.inner.sync_captures();
    }

    /// Graba el lienzo principal.
    pub fn start_record(&self, config: &Config) -> Result<PathBuf> {
        if !self.inner.running.load(Ordering::Relaxed) {
            bail!(tr("Midulive se está cerrando", "Midulive is closing"));
        }
        if let Some(path) = self.inner.last_record_path.lock().clone().filter(|_| self.is_recording()) {
            return Ok(path);
        }
        let (hub, info, requester) = self.ensure_recording_pipeline(config)?;
        let headers = hub.headers.lock().clone();
        let result = Recorder::start(
            &config.output.record_dir, info, headers, requester.clone(), &self.inner.output_workers,
        );
        match result {
            Ok(recorder) => {
                let path = recorder.path.clone();
                *self.inner.last_record_error.lock() = recorder.error.clone();
                *hub.recorder.write() = Some(recorder);
                hub.sync_headers();
                requester(None, KeyframeNeed::Now);
                *self.inner.record_started.lock() = Some(Instant::now());
                *self.inner.last_record_path.lock() = Some(path.clone());
                self.inner.sync_captures();
                Ok(path)
            }
            Err(e) => {
                self.end_idle_pipelines();
                Err(e)
            }
        }
    }

    pub fn stop_record(&self) -> Option<PathBuf> {
        let mut path = None;
        let hubs: Vec<Arc<Hub>> = {
            let guard = self.inner.session.lock();
            guard.as_ref().map(|s| {
                s.recording.iter().chain(s.pipelines[0].iter()).map(|p| p.hub.clone()).collect()
            }).unwrap_or_default()
        };
        for hub in hubs {
            if let Some(r) = hub.recorder.write().take() {
                // Al cerrarse el canal, el grabador drena la cola y finaliza el archivo.
                path = Some(r.path);
            }
        }
        *self.inner.record_started.lock() = None;
        self.end_idle_pipelines();
        self.inner.sync_captures();
        path
    }

    /// Picos de audio desde la última lectura (para los vúmetros).
    pub fn levels(&self) -> Levels {
        let mixer = &self.inner.mixer;
        Levels {
            mic: mixer.mic.take_peak(),
            system: mixer.system.take_peak(),
            master: mixer.take_master_peak(),
            mic_live: mixer.mic.is_live(),
            system_live: mixer.system.is_live(),
            mic_clipping: mixer.mic.clipping(),
        }
    }

    pub fn stats(&self) -> Stats {
        let inner = &self.inner;
        // Cada lock en su propia sentencia: los temporales de un literal de struct
        // viven hasta el final de la expresión y se bloquearían entre sí.
        let stream_started = *inner.stream_started.lock();
        let record_started = *inner.record_started.lock();
        let mut stats = Stats {
            render_fps: inner.render_fps_x100.load(Ordering::Relaxed) as f32 / 100.0,
            frames_lagged: inner.frames_lagged.load(Ordering::Relaxed),
            stream_secs: stream_started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
            record_secs: record_started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
            streaming: stream_started.is_some(),
            recording: record_started.is_some(),
            ..Stats::default()
        };
        let session = inner.session.lock();
        self.enhanced_stats(session.as_ref(), &mut stats);
        if let Some(session) = session.as_ref() {
            for (canvas, pipeline) in Canvas::ALL.into_iter().zip(&session.pipelines) {
                let Some(pipeline) = pipeline else { continue };
                stats.frames_encoded += pipeline.encoder.frames_encoded();
                stats.frames_failed += pipeline.encoder.frames_failed();
                stats.encoders.push(EncoderStatus {
                    canvas,
                    kind: pipeline.kind,
                    hardware: pipeline.encoder.hardware(),
                    detail: None,
                });
                stats.bitrates.push(CanvasBitrate {
                    canvas,
                    current: pipeline.encoder.bitrate_kbps(),
                    target: pipeline.info.video_kbps,
                });
                if let Some(b) = pipeline.hub.broadcaster.read().as_ref() {
                    for status in b.statuses() {
                        let kbps = status.kbps.load(Ordering::Relaxed);
                        stats.total_kbps += kbps;
                        stats.dests.push(DestStats {
                            id: status.id,
                            state: Some(status.state()),
                            kbps,
                            dropped_frames: status.dropped_frames.load(Ordering::Relaxed),
                            total_frames: status.total_frames.load(Ordering::Relaxed),
                        });
                    }
                }
                if let Some(r) = pipeline.hub.recorder.read().as_ref() {
                    stats.record_bytes = r.bytes.load(Ordering::Relaxed);
                }
            }
            if let Some(recording) = &session.recording {
                if session.pipelines[0].is_none() {
                    stats.frames_encoded += recording.encoder.frames_encoded();
                }
                stats.frames_failed += recording.encoder.frames_failed();
                stats.encoders.push(EncoderStatus {
                    canvas: Canvas::Main,
                    kind: recording.kind,
                    hardware: recording.encoder.hardware(),
                    detail: Some(tr("Grabación", "Recording").into()),
                });
                if let Some(r) = recording.hub.recorder.read().as_ref() {
                    stats.record_bytes = r.bytes.load(Ordering::Relaxed);
                }
            }
        }
        drop(session);
        stats.record_error = inner.last_record_error.lock().lock().clone();
        let (cpu, mem) = inner.cpu.lock().sample();
        stats.cpu_percent = cpu;
        stats.mem_mb = mem;
        let renderer = inner.renderer.lock().clone();
        stats.gpu = inner.gpu.lock().sample(&renderer);
        stats
    }

    pub fn wait_for_outputs(&self) {
        self.inner.output_workers.wait();
    }

    pub fn shutdown(&self) {
        self.stop_stream();
        self.stop_record();
        self.inner.running.store(false, Ordering::Relaxed);
        // Esperar al compositor evita carreras entre `libnvcuvid`/Vulkan y `exit(0)`.
        if let Some(handle) = self.inner.compositor_thread.lock().take() {
            let _ = handle.join();
        }
        self.inner.mixer.shutdown();
        self.inner.captures.lock().clear();
        *self.inner.capture_slots.lock() = Arc::default();
        *self.inner.audio_sessions.lock() = AudioSessions::default();
    }
}

// =====================================================================
// Bitrate dinámico
// =====================================================================

const ADAPT_INTERVAL: Duration = Duration::from_millis(250);

struct Governor {
    target: u32,
    minimum: u32,
    last_sample: Option<Instant>,
    last_change: Option<Instant>,
    calm_since: Option<Instant>,
    previous: HashMap<u64, QueueSample>,
}

impl Governor {
    fn new(target: u32, tracks: usize) -> Self {
        let minimum = (tracks as u32 * 100).max(300).min(target);
        Self { target, minimum, last_sample: None, last_change: None, calm_since: None, previous: HashMap::new() }
    }

    /// No volver a subir por encima de `max`.
    fn limit(&mut self, max: u32) {
        self.target = self.target.min(max);
        self.minimum = self.minimum.min(self.target);
    }

    /// Con varios destinos manda el más sano: si la subida no da abasto se
    /// saturan todos y se baja; si sólo uno va lento (su servidor, su ruta),
    /// él descarta frames sin rebajar la calidad de los demás.
    fn step(&mut self, samples: &[QueueSample], current: u32, now: Instant) -> Option<u32> {
        let interval = self.last_sample.replace(now).map(|t| now.saturating_duration_since(t));
        let since_change = self.last_change.map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        let mut next: Option<u32> = None;
        let mut calm = false;
        self.previous.retain(|id, _| samples.iter().any(|s| s.id == *id));
        for &sample in samples {
            let previous = self.previous.insert(sample.id, sample);
            let full = previous.map_or(sample.overflows > 0, |p| sample.overflows > p.overflows);
            calm |= !full && sample.fill <= 0.05;
            let draining = previous.is_some_and(|p| sample.fill + 0.02 < p.fill);
            let sustained = sample.fill >= 0.16 && previous.is_some_and(|p| p.fill >= 0.10);
            let throughput = previous.zip(interval).filter(|(_, dt)| !dt.is_zero()).map(|(p, dt)| {
                let bytes = sample.video_bytes.saturating_sub(p.video_bytes);
                (bytes as f64 * 8.0 * 0.90 / (1000.0 * dt.as_secs_f64())) as u32
            });
            let surge = previous.is_some_and(|p| sample.fill - p.fill > 0.10)
                && throughput.is_some_and(|kbps| kbps < current / 3);
            let urgent = full || surge || sample.fill >= 0.55;
            let proposal = 'proposal: {
                if !full && (draining || !(sustained || urgent)) {
                    break 'proposal current;
                }
                let cooldown = if urgent { Duration::from_millis(500) } else { Duration::from_secs(1) };
                if since_change < cooldown {
                    break 'proposal current;
                }
                // Sólo una cola con trabajo pendiente permite estimar la capacidad de subida.
                let measured = throughput.filter(|_| surge || previous.is_some_and(|p| p.fill >= 0.10));
                // Tras una bajada pueden quedar fotogramas grandes en la cola. Si ya sale
                // vídeo al ritmo necesario, deja que se vacíe antes de recortar más calidad.
                if !full && measured.is_some_and(|kbps| kbps >= current * 95 / 100) {
                    break 'proposal current;
                }
                let ceiling = current * 3 / 4;
                let (bitrate, floor) = match measured {
                    Some(0) => (current / 2, self.target / 4),
                    Some(kbps) => (kbps, self.minimum),
                    None => (ceiling, self.target / 4),
                };
                bitrate.min(if full { ceiling } else { current }).max(floor).max(self.minimum).min(current)
            };
            next = Some(next.map_or(proposal, |n| n.max(proposal)));
        }
        let mut next = next.unwrap_or(current);
        if !calm {
            self.calm_since = None;
        } else {
            let since = *self.calm_since.get_or_insert(now);
            if current < self.target && now.saturating_duration_since(since) >= Duration::from_secs(10)
                && since_change >= Duration::from_secs(5) {
                next = (current + (self.target / 10).max(100)).min(self.target);
            }
        }
        if next == current {
            return None;
        }
        self.last_change = Some(now);
        Some(next)
    }
}

fn adapt_bitrate(inner: &Inner, now: Instant) {
    let Some(session) = inner.session.try_lock() else { return };
    let Some(session) = session.as_ref() else { return };
    enhanced_session::adapt_enhanced(session, now);
    for pipeline in session.pipelines.iter().flatten() {
        let Some(governor) = &pipeline.governor else { continue };
        let broadcaster = pipeline.hub.broadcaster.read();
        let Some(broadcaster) = broadcaster.as_ref() else { continue };
        let samples = broadcaster.queue_samples();
        let current = pipeline.encoder.bitrate_kbps();
        if let Some(kbps) = governor.lock().step(&samples, current, now)
            && pipeline.encoder.set_bitrate(kbps)
        {
            log::info!("Bitrate dinámico: {current} → {kbps} kbps ({}×{})", pipeline.info.width, pipeline.info.height);
        }
    }
}

// =====================================================================
// Hilo de composición
// =====================================================================

const PREVIEW_STALE_NS: u64 = 1_500_000_000;
const PREVIEW_POKE_NS: u64 = 700_000_000;

/// Suavizado de las transiciones (entra y sale despacio).
pub(super) fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct RenderInput {
    slot: CaptureSlot,
    generation: (u64, u64),
    size_only: bool,
    last_size: Option<(usize, usize)>,
}

impl Drop for RenderInput {
    fn drop(&mut self) {
        if !self.size_only {
            self.slot.raw.video_users.fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(mask) = &self.slot.mask {
            mask.release();
        }
    }
}

impl RenderInput {
    fn changed(&mut self) -> bool {
        let generation = self.slot.generation();
        if std::mem::replace(&mut self.generation, generation) == generation {
            return false;
        }
        if !self.size_only {
            return true;
        }
        // Aunque no aporte píxeles, el editor necesita el tamaño nativo para el recorte.
        let size = self.slot.frame().map(|s| (s.frame.width(), s.frame.height()));
        std::mem::replace(&mut self.last_size, size) != size
    }
}

/// Entradas resueltas para una escena y un lienzo. Sólo las fuentes que se ven
/// invalidan el frame. Una fuente con máscara sigue la generación del par
/// (imagen, máscara) en cuanto Vision entrega su primer resultado.
struct RenderScene {
    original: Arc<Scene>,
    layout: Arc<Scene>,
    size: (u32, u32),
    frames: HashMap<usize, RenderInput>,
    /// Final (ms UNIX) y segundos visibles en la última comprobación.
    clocks: Vec<(u64, u64)>,
}

impl RenderScene {
    fn resolve(original: &Arc<Scene>, canvas: Canvas, size: (u32, u32), slots: &CaptureSlots) -> Self {
        let layout = match canvas {
            Canvas::Main => original.clone(),
            Canvas::Vertical => Arc::new(original.for_canvas(canvas)),
        };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let background = layout.sources.iter().rposition(|s| {
            s.visible && matches!(s.kind, SourceKind::Color { .. }) && s.opacity >= 1.0
                && s.x <= 0.0 && s.y <= 0.0 && s.x + s.w >= w && s.y + s.h >= h
        });
        let mut frames = HashMap::new();
        let mut clocks = Vec::new();
        for (i, source) in layout.sources.iter().enumerate() {
            if !source.visible || source.w < 1.0 || source.h < 1.0 || source.opacity <= 0.001 {
                continue;
            }
            if let Some(key) = CaptureKey::for_source(&source.kind)
                && let Some(mut slot) = slots.get(&key).cloned()
            {
                let outside = source.x >= w || source.y >= h || source.x + source.w <= 0.0 || source.y + source.h <= 0.0;
                let size_only = background.is_some_and(|bg| i < bg) || (outside && !source.effects.shadow);
                if !size_only {
                    slot.raw.video_users.fetch_add(1, Ordering::Relaxed);
                }
                if size_only || !source.effects.remove_background {
                    slot.mask = None;
                } else if let Some(mask) = &slot.mask {
                    mask.acquire();
                }
                frames.insert(i, RenderInput { slot, generation: (0, 0), size_only, last_size: None });
            }
            if let SourceKind::Countdown(c) = &source.kind
                && let CountdownState::Running { ends_at_ms } = c.state
            {
                clocks.push((ends_at_ms, u64::MAX));
            }
        }
        Self { original: original.clone(), layout, size, frames, clocks }
    }

    fn changed(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        for input in self.frames.values_mut() {
            changed |= input.changed();
        }
        if !self.clocks.is_empty() {
            for (end, previous) in &mut self.clocks {
                let seconds = end.saturating_sub(now_ms).div_ceil(1000);
                changed |= std::mem::replace(previous, seconds) != seconds;
            }
        }
        changed
    }

    fn layers(&self, comp: &mut Compositor, now_ms: u64) -> Vec<super::compositor::Layer> {
        comp.compose_at(&self.layout, now_ms, |i| self.frames.get(&i)?.slot.frame())
    }
}

enum ActiveTransition<'a> {
    Blend {
        from: &'a RenderScene,
        t: f32,
        kind: TransitionKind,
    },
    Stinger {
        from: &'a RenderScene,
        overlay: Option<PixelBuffer>,
        switched: bool,
    },
}

/// Encola todos los pases del lienzo en Metal (`commit`) sin bloquear la CPU aún.
fn submit_scene(
    comp: &mut Compositor,
    scene: &RenderScene,
    from: Option<ActiveTransition<'_>>,
    now_ms: u64,
    target: Target,
    preview_size: Option<(u32, u32)>,
    twitch_only: bool,
) -> Option<(super::compositor::PendingRender, Option<Vec<super::compositor::Layer>>)> {
    // Las de un `compose` anterior ya no valen.
    comp.take_twitch_layers();
    let Some(active) = from else {
        let mut layers = scene.layers(comp, now_ms);
        on_top_in_preview(comp, target, &mut layers);
        if twitch_only {
            comp.append_live_alert(&mut layers);
        }
        let pending = comp
            .submit_frame(&layers, target, preview_size)
            .or_else(|| preview_size.and_then(|_| comp.submit_frame(&layers, target, None)))?;
        return Some((pending, Some(layers)));
    };
    match active {
        ActiveTransition::Stinger { from, overlay, switched } => {
            let base = if switched { scene } else { from };
            let mut layers = base.layers(comp, now_ms);
            on_top_in_preview(comp, target, &mut layers);
            if twitch_only {
                comp.append_live_alert(&mut layers);
            }
            if let Some(frame) = overlay {
                layers.push(comp.cover_layer(frame, 1.0));
            }
            let pending = comp
                .submit_frame(&layers, target, preview_size)
                .or_else(|| preview_size.and_then(|_| comp.submit_frame(&layers, target, None)))?;
            Some((pending, Some(layers)))
        }
        ActiveTransition::Blend { from, t, kind } => {
            let (mut first, mut second, opacity) = match kind {
                TransitionKind::FadeToBlack => {
                    let (shown, opacity) =
                        if t < 0.5 { (from, 1.0 - ease(t * 2.0)) } else { (scene, ease(t * 2.0 - 1.0)) };
                    (shown.layers(comp, now_ms), None, opacity)
                }
                TransitionKind::Fade | TransitionKind::Cut | TransitionKind::Stinger => {
                    (from.layers(comp, now_ms), Some(scene.layers(comp, now_ms)), ease(t))
                }
            };
            on_top_in_preview(comp, target, second.as_mut().unwrap_or(&mut first));
            let mut submit = |preview| comp.submit_transition(&first, second.as_deref(), opacity, target, preview);
            let pending = submit(preview_size).or_else(|| preview_size.and_then(|_| submit(None)))?;
            Some((pending, None))
        }
    }
}

/// En el preview sin emisión, lo que sólo va a Twitch se pinta encima de todo,
/// como en la copia para Twitch. En la salida de programa se queda en `comp`.
fn on_top_in_preview(comp: &mut Compositor, target: Target, layers: &mut Vec<super::compositor::Layer>) {
    if matches!(target, Target::Preview(..))
        && let Some(twitch) = comp.take_twitch_layers()
    {
        layers.extend(twitch.layers);
    }
}

/// La salida que se ve en el preview: la que lleva lo de Twitch, si la hay.
fn shown_output<'a>(twitch: &'a Option<(PixelBuffer, bool)>, out: &'a Option<PixelBuffer>) -> Option<&'a PixelBuffer> {
    twitch.as_ref().map(|(frame, _)| frame).or(out.as_ref())
}

/// Peticiones de keyframe a un codificador de una sola pista (sin retenerlo).
fn requester_for(encoder: &Arc<VideoEncoder>) -> KeyframeRequester {
    let weak = Arc::downgrade(encoder);
    Arc::new(move |_, need| {
        if let Some(encoder) = weak.upgrade() {
            encoder.request(need);
        }
    })
}

/// Reparte 30 actualizaciones en la rejilla del programa, también a 50 Hz.
fn preview_tick(index: u64, fps: u32) -> bool {
    fps <= 30 || (index % u64::from(fps)) * 30 % u64::from(fps) < 30
}

fn lcm(a: u64, b: u64) -> u64 {
    fn gcd(a: u64, b: u64) -> u64 { if b == 0 { a } else { gcd(b, a % b) } }
    (a / gcd(a, b).max(1)).saturating_mul(b)
}

fn time_stage<T>(enabled: bool, elapsed: &mut Duration, work: impl FnOnce() -> T) -> T {
    let Some(start) = enabled.then(Instant::now) else { return work() };
    let result = work();
    *elapsed += start.elapsed();
    result
}

/// Indica a macOS que la sesión tiene plazos de audio/vídeo también cuando
/// la ventana pasa al fondo. Impide el reposo por inactividad mientras haya
/// codificación; la pantalla puede apagarse y el token se libera al parar.
/// Con una pantalla o ventana capturada en directo, impide también que se
/// apague la pantalla: apagada, la captura se queda en negro o congelada (y
/// muchos monitores externos se desconectan y paran la captura).
struct LiveActivity {
    _activity: platform::process::Activity,
    keeps_display: bool,
}

impl LiveActivity {
    fn start(keep_display: bool) -> Self {
        #[cfg(target_os = "macos")]
        let activity = {
            use objc2_foundation::{NSActivityOptions, ns_string};
            let mut options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
            if keep_display {
                options |= NSActivityOptions::IdleDisplaySleepDisabled;
            }
            platform::process::Activity::begin(options, ns_string!("Grabación o transmisión en curso"))
        };
        #[cfg(not(target_os = "macos"))]
        let activity = platform::process::Activity::begin(keep_display, "Grabación o transmisión en curso");
        Self { _activity: activity, keeps_display: keep_display }
    }
}

fn compositor_loop(weak: Weak<Inner>, adapt_tx: crossbeam_channel::Sender<()>) {
    // Cada frame tiene plazo: sin QoS interactiva el `sleep` hasta el siguiente
    // tick despierta ~2 ms tarde por la holgura de temporizadores de macOS.
    platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
    // Prepara los pipelines una vez, antes de poner en marcha el reloj.
    // El vertical comparte Metal y sólo reserva sus buffers cuando se usa.
    let metal = loop {
        let Some(inner) = weak.upgrade() else { return };
        if !inner.running.load(Ordering::Relaxed) {
            return;
        }
        if let Some(metal) = super::sys::autoreleasepool(MetalResources::prepare) {
            break metal;
        }
        *inner.renderer.lock() = Renderer::Failed;
        drop(inner);
        std::thread::sleep(Duration::from_millis(500));
    };
    let mut comps = [Compositor::new(metal.clone()), Compositor::new(metal)];
    let [main_comp, vertical_comp] = &mut comps;
    vertical_comp.share_images(main_comp);
    if let Some(inner) = weak.upgrade() {
        *inner.renderer.lock() = comps[0].renderer();
    }
    let mut outputs: [Option<PixelBuffer>; 2] = [None, None];
    // La salida con las capas que sólo van a Twitch encima, y si es sólo para el
    // preview (una prueba). Sin alerta a la vista, `None`.
    let mut twitch_outputs: [Option<(PixelBuffer, bool)>; 2] = [None, None];
    let mut next = Instant::now();
    let mut last_started = None;
    let mut live_activity = None;
    let mut previous_tick = None;
    let mut frame_index = 0u64;
    let mut last_version = 0u64;
    let mut last_slots = Arc::<CaptureSlots>::default();
    let mut scenes: [Option<RenderScene>; 2] = [None, None];
    let mut outgoing: [Option<RenderScene>; 2] = [None, None];
    let mut was_live = [false; 2];
    let mut last_twitch = [(false, false); 2];
    let mut preview_dirty = [false; 2];
    let mut was_preview = [false; 2];
    let mut last_preview_size = [(0, 0); 2];
    let mut last_poke_ns = 0u64;
    let mut fps_window = Instant::now();
    let mut fps_frames = 0u32;
    let mut next_adapt = Instant::now();
    let mut render_failures = 0u64;
    let profile = super::frame_timings_enabled();

    loop {
        let Some(inner) = weak.upgrade() else { break };
        if !inner.running.load(Ordering::Relaxed) {
            break;
        }
        let begin = profile.then(Instant::now);
        let video = inner.video.lock().clone();
        let vertical = *inner.vertical.lock();
        let session = inner.render_session.lock().clone();
        let live = session.as_ref().map_or(&[None, None], |s| &s.encoders);
        let started = session.as_ref().map(|s| s.started);
        let any_live = live.iter().any(Option::is_some);
        let keep_display = any_live
            && last_slots.iter().any(|(key, _)| matches!(key, CaptureKey::Display { .. } | CaptureKey::Window(_)));
        if any_live != live_activity.is_some()
            || live_activity.as_ref().is_some_and(|a: &LiveActivity| a.keeps_display != keep_display)
        {
            // La nueva antes de soltar la anterior: el sistema no ve un hueco.
            let next = super::sys::autoreleasepool(|| any_live.then(|| LiveActivity::start(keep_display)));
            live_activity = next;
        }
        let now_ns = super::sys::now_ns();
        let preview_enabled =
            now_ns.saturating_sub(inner.preview_seen_ns.load(Ordering::Relaxed)) < PREVIEW_STALE_NS;
        if !preview_enabled && now_ns.saturating_sub(last_poke_ns) >= PREVIEW_POKE_NS {
            // Nadie está pintando el preview. Se avisa de vez en cuando: si la ventana
            // vuelve a ser visible, pintará, marcará `preview_seen` y se reanuda.
            last_poke_ns = now_ns;
            let _ = inner.preview_tx.try_send(());
        }
        inner.consuming.store(any_live || preview_enabled, Ordering::Relaxed);

        if !any_live && !preview_enabled {
            // Nada que renderizar: ventana oculta y sin emisión.
            if was_live.contains(&true) || was_preview.contains(&true) {
                outputs = [None, None];
                twitch_outputs = [None, None];
                *inner.preview.lock() = [None, None];
                comps[0].clear_images();
                scenes = [None, None];
                outgoing = [None, None];
                last_slots = Arc::default();
                for comp in &mut comps {
                    comp.release_unused_pools(false, false);
                }
            }
            was_preview = [false; 2];
            was_live = [false; 2];
            drop(inner);
            std::thread::sleep(Duration::from_millis(100));
            next = Instant::now();
            previous_tick = None;
            continue;
        }

        let fps = if any_live || !video.eco_preview { video.fps } else { video.fps.min(30) }.max(1);
        let interval = Duration::from_nanos(1_000_000_000 / fps as u64);
        let now = Instant::now();
        if started.is_some() && started != last_started {
            next = now;
            previous_tick = None;
            frame_index = 0;
            fps_window = now;
            fps_frames = 0;
        }
        last_started = started;
        if next > now {
            drop(inner);
            std::thread::sleep(next - now);
            continue;
        }
        let (index, tick, following) = super::sys::video_ticks(now, fps);
        next = following;
        if started.is_some_and(|start| tick < start) {
            continue;
        }
        let skipped = match previous_tick.replace((fps, index)) {
            Some((old_fps, last)) if old_fps == fps => index.saturating_sub(last + 1),
            _ => 0,
        };
        if skipped > 0 {
            inner.frames_lagged.fetch_add(skipped, Ordering::Relaxed);
        }
        frame_index += skipped;

        let (transition, transition_ended) = inner.transition_progress();
        if transition_ended {
            // Ya no hacen falta las capturas de la escena saliente.
            inner.sync_captures();
        }
        let version = inner.scene_version.load(Ordering::Acquire);
        let scene = inner.scene.lock().clone();
        let slots = inner.capture_slots.lock().clone();
        let slots_changed = !Arc::ptr_eq(&last_slots, &slots);
        last_slots = slots;
        for (key, slot) in last_slots.iter() {
            if !matches!(key, CaptureKey::Browser(_)) {
                slot.raw.present_through(tick + interval / 2);
            }
        }
        // El vertical sólo se puede ver si existe; si no queda ninguno, el principal.
        let mut preview_target = *inner.preview_canvases.lock();
        preview_target[ix(Canvas::Vertical)] &= vertical.is_some() || live[1].is_some();
        if preview_target == [false; 2] {
            preview_target[ix(Canvas::Main)] = true;
        }
        let preview_target = preview_target.map(|wanted| wanted && preview_enabled);
        let is_live = live.each_ref().map(Option::is_some);
        let settings_changed = version != last_version;
        last_version = version;
        comps.iter_mut().for_each(|comp| comp.set_clock(tick));
        if settings_changed || transition_ended || was_live != is_live || was_preview != preview_target {
            let mut keep = HashMap::new();
            let sources = scene.sources.iter().chain(transition.iter().flat_map(|tr| tr.from_scene().sources.iter()));
            for source in sources {
                let rasterized = matches!(source.kind, SourceKind::Image { .. } | SourceKind::Text { .. }
                    | SourceKind::Chat(_) | SourceKind::ChatFeed(_) | SourceKind::Countdown(_)
                    | SourceKind::TwitchAlerts(_));
                let visible = ((is_live[0] || preview_target[0]) && drawable(source, Canvas::Main))
                    || ((is_live[1] || preview_target[1]) && drawable(source, Canvas::Vertical));
                *keep.entry(source.id).or_default() |= rasterized && visible;
            }
            let chat = inner.chat_highlight.lock().clone();
            let alert = inner.twitch_alert.lock().clone();
            for comp in &mut comps {
                comp.retain_sources(&keep, chat.clone());
                comp.set_twitch_alert(alert.clone());
            }
        }
        comps[0].poll_images();
        comps[0].trim_hidden(tick);
        let chat_messages = inner.chat_messages.lock().clone();
        let feeds_changed = comps.each_mut().map(|comp| comp.update_feeds(&chat_messages, any_live));
        let preview_size = *inner.preview_size.lock();
        let mut new_preview: [Option<PixelBuffer>; 2] = [None, None];

        let mut program = Duration::ZERO;
        let mut preview = Duration::ZERO;
        let mut submit = Duration::ZERO;

        // Sin este pool, los objetos autoliberados de CoreImage (y con ellos los
        // frames que referencian) se acumularían para siempre en este hilo.
        super::sys::autoreleasepool(|| {
            let wall_ms = crate::config::now_ms();
            enum Submitted {
                None,
                Program {
                    pending: super::compositor::PendingRender,
                    fallback_layers: Option<Vec<super::compositor::Layer>>,
                    wants_preview: bool,
                },
                ProgramFailed { wants_preview: bool },
                PreviewOnly(super::compositor::PendingRender),
            }
            let mut submitted: [Submitted; 2] = [Submitted::None, Submitted::None];

            // Fase 1: preparar y enviar (`commit`) ambos lienzos a Metal sin esperar,
            // de modo que la GPU encadene el vertical detrás del principal sin huecos.
            for canvas in Canvas::ALL {
                let i = ix(canvas);
                let encoder = &live[i];
                let wants_preview = preview_target[i];
                if was_live[i] != is_live[i] || was_preview[i] != wants_preview {
                    comps[i].release_unused_pools(is_live[i], wants_preview);
                }
                if encoder.is_none() && !wants_preview {
                    outputs[i] = None;
                    twitch_outputs[i] = None;
                    scenes[i] = None;
                    outgoing[i] = None;
                    continue;
                }
                let size = match (encoder, canvas) {
                    (Some((_, size)), _) => *size,
                    (None, Canvas::Main) => (video.width, video.height),
                    (None, Canvas::Vertical) => match vertical {
                        Some(size) => size,
                        None => continue,
                    },
                };
                let comp = &mut comps[i];
                comp.set_canvas(size.0, size.1);
                let refresh = slots_changed || scenes[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, &scene));
                if refresh {
                    scenes[i] = Some(RenderScene::resolve(&scene, canvas, size, &last_slots));
                }
                let shown = scenes[i].as_mut().unwrap();
                let inputs_changed = shown.changed(wall_ms);
                let from = transition.as_ref().map(|tr| {
                    let from_scene = tr.from_scene();
                    if slots_changed || outgoing[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, from_scene)) {
                        outgoing[i] = Some(RenderScene::resolve(from_scene, canvas, size, &last_slots));
                    }
                    let out = outgoing[i].as_ref().unwrap();
                    match tr {
                        TransitionFrame::Blend { t, kind, .. } => ActiveTransition::Blend { from: out, t: *t, kind: *kind },
                        TransitionFrame::Stinger { overlays, switched, .. } => {
                            ActiveTransition::Stinger { from: out, overlay: overlays[i].clone(), switched: *switched }
                        }
                    }
                });
                // Una grabación o un destino nuevo puede requerir una copia
                // limpia aunque la escena y sus píxeles sigan iguales.
                let routing = encoder.as_ref().map_or((false, false), |(encoders, _)| {
                    (encoders.iter().any(|e| e.2), !encoders.is_empty() && encoders.iter().all(|e| e.2))
                });
                let twitch_only = routing.1 && from.is_none();
                let routing_changed = std::mem::replace(&mut last_twitch[i], routing) != routing;
                let rerender = routing_changed || inputs_changed || refresh || settings_changed || transition_ended || from.is_some()
                    || was_live[i] != is_live[i] || (encoder.is_some() && outputs[i].is_none())
                    || comp.has_fresh_images()
                    || comp.animating() || comp.needs_chat_settle() || feeds_changed[i];
                let preview_changed = wants_preview && (!was_preview[i] || preview_size[i] != last_preview_size[i]);
                // No perder el último cambio si llegó entre dos ticks del
                // preview y la escena se queda quieta (también en vertical).
                preview_dirty[i] = wants_preview && (preview_dirty[i] || rerender || preview_changed);
                let wants_preview = preview_dirty[i] && (preview_changed || !video.eco_preview || preview_tick(frame_index, fps));
                let variant = wants_preview && comp.needs_alert_variant(twitch_only);
                let rerender = rerender || variant;
                if (rerender && encoder.is_some()) || wants_preview {
                    if encoder.is_some() {
                        if rerender {
                            // VT retiene los frames en vuelo. Suelta nuestra referencia antes de
                            // pedir otro IOSurface para que el pool pueda volver a usarlo.
                            outputs[i] = None;
                            twitch_outputs[i] = None;
                            // Con una alerta de Twitch, el preview sale de la copia que la lleva.
                            let scaled = (wants_preview && !variant).then_some(preview_size[i]);
                            let enqueued = time_stage(profile, &mut program, || {
                                submit_scene(comp, shown, from, wall_ms, Target::Program, scaled, twitch_only)
                            });
                            submitted[i] = match enqueued {
                                Some((pending, fallback_layers)) => {
                                    Submitted::Program { pending, fallback_layers, wants_preview }
                                }
                                None => Submitted::ProgramFailed { wants_preview },
                            };
                        } else if wants_preview && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            if super::compositor::direct_preview(out, w, h) {
                                new_preview[i] = Some(out.clone());
                                continue;
                            }
                            let layer = comp.full_layer(out.clone(), 1.0);
                            if let Some(pending) = time_stage(profile, &mut preview, || {
                                comp.submit_frame(&[layer], Target::Preview(w, h), None)
                            }) {
                                submitted[i] = Submitted::PreviewOnly(pending);
                            }
                        }
                    } else {
                        outputs[i] = None;
                        twitch_outputs[i] = None;
                        let target = Target::Preview(preview_size[i].0, preview_size[i].1);
                        if let Some((pending, layers)) = time_stage(profile, &mut preview, || {
                            submit_scene(comp, shown, from, wall_ms, target, None, false)
                        }) {
                            if let Some(layers) = layers {
                                comp.recycle_layers(layers);
                            }
                            submitted[i] = Submitted::PreviewOnly(pending);
                        }
                    }
                }
            }

            // Los GOP empiezan en ticks que reciben todos los codificadores de
            // ambos lienzos (mcm de sus divisores): las calidades de Twitch
            // pueden repartirse entre los dos.
            let align = live.iter().flatten().flat_map(|(encoders, _)| encoders)
                .fold(1u64, |acc, (_, d, _)| lcm(acc, u64::from((*d).max(1))));
            // Fase 2: esperar la finalización en GPU y enviar las salidas a VideoToolbox.
            for (canvas, sub) in Canvas::ALL.into_iter().zip(submitted) {
                let i = ix(canvas);
                let encoder = &live[i];
                let comp = &mut comps[i];
                match sub {
                    Submitted::None => {}
                    Submitted::Program { pending, fallback_layers, wants_preview } => {
                        let completed = time_stage(profile, &mut program, || comp.complete_render(pending))
                            .or_else(|| {
                                fallback_layers.as_deref().and_then(|layers| {
                                    time_stage(profile, &mut program, || {
                                        comp.render(layers, Target::Program).map(|f| (f, None))
                                    })
                                })
                            });
                        if let Some(layers) = fallback_layers {
                            comp.recycle_layers(layers);
                        }
                        if let Some((output, scaled)) = completed {
                            outputs[i] = Some(output);
                            new_preview[i] = scaled;
                        } else {
                            render_failures += 1;
                            if render_failures.is_power_of_two() {
                                log::warn!("La composición del lienzo {canvas:?} falló ({render_failures} veces)");
                            }
                        }
                        // Lo que sólo va a Twitch, encima de la salida común y en otro
                        // buffer: los demás destinos y la grabación no lo reciben.
                        let twitch = comp.take_twitch_layers();
                        let for_twitch = encoder.as_ref().is_some_and(|(encoders, _)| encoders.iter().any(|e| e.2));
                        if let (Some(twitch), Some(out)) = (twitch, &outputs[i])
                            && (wants_preview || (for_twitch && !twitch.preview_only))
                        {
                            let mut layers = twitch.layers;
                            layers.insert(0, comp.full_layer(out.clone(), 1.0));
                            let scaled = wants_preview.then_some(preview_size[i]);
                            let variant = time_stage(profile, &mut program, || {
                                comp.render_frame(&layers, Target::Program, scaled)
                            });
                            comp.recycle_alert_layers(layers);
                            if let Some((variant, scaled)) = variant {
                                twitch_outputs[i] = Some((variant, twitch.preview_only));
                                new_preview[i] = scaled.or(new_preview[i].take());
                            }
                        }
                        if wants_preview && new_preview[i].is_none() && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            new_preview[i] = time_stage(profile, &mut preview, || comp.render_preview_from_output(out, w, h));
                        }
                    }
                    Submitted::ProgramFailed { wants_preview } => {
                        render_failures += 1;
                        if render_failures.is_power_of_two() {
                            log::warn!("La composición del lienzo {canvas:?} falló ({render_failures} veces)");
                        }
                        comp.take_twitch_layers();
                        if wants_preview && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            new_preview[i] = time_stage(profile, &mut preview, || comp.render_preview_from_output(out, w, h));
                        }
                    }
                    Submitted::PreviewOnly(pending) => {
                        new_preview[i] = time_stage(profile, &mut preview, || {
                            comp.complete_render(pending).map(|(frame, _)| frame)
                        });
                    }
                }
                if let (Some((encoders, _)), Some(out), Some(started)) = (encoder, &outputs[i], started) {
                    let pts = tick.saturating_duration_since(started).as_millis() as u64;
                    let tick = FrameTick { index: frame_index, fps, align };
                    let twitch = match &twitch_outputs[i] {
                        Some((variant, false)) => variant,
                        _ => out,
                    };
                    time_stage(profile, &mut submit, || {
                        for (encoder, divisor, for_twitch) in encoders {
                            let divisor = (*divisor).max(1) as u64;
                            if frame_index % divisor == 0 {
                                let frame = if *for_twitch { twitch } else { out };
                                encoder.encode_at(frame, pts, 1000 * divisor / fps as u64, tick);
                            }
                        }
                    });
                }
            }
        });

        if transition_ended {
            for comp in &comps {
                comp.finish_transition();
            }
        }
        for (dirty, updated) in preview_dirty.iter_mut().zip(&new_preview) {
            if updated.is_some() {
                *dirty = false;
            }
        }
        let preview_removed = [0, 1].map(|i| was_preview[i] && !preview_target[i]);
        last_preview_size = preview_size;
        was_preview = preview_target;
        was_live = is_live;
        if transition.is_none() {
            outgoing = [None, None];
        }
        *inner.chat_rects.lock() = comps.each_ref().map(|comp| comp.chat_rect);
        let sizes_changed = comps.each_mut().map(Compositor::take_sizes_changed);
        if sizes_changed.contains(&true) {
            let mut merged: HashMap<u64, (f32, f32)> = HashMap::new();
            for comp in comps.iter().rev() {
                merged.extend(comp.native_sizes.iter().map(|(k, v)| (*k, *v)));
            }
            let mut sizes = inner.native_sizes.lock();
            if *sizes != merged {
                *sizes = merged;
            }
        }
        if preview_removed.contains(&true) || new_preview.iter().any(Option::is_some) {
            let mut stored = inner.preview.lock();
            for ((slot, preview), removed) in stored.iter_mut().zip(new_preview).zip(preview_removed) {
                if removed || preview.is_some() {
                    *slot = preview;
                }
            }
            drop(stored);
            let _ = inner.preview_tx.try_send(());
        }

        frame_index += 1;
        fps_frames += 1;
        let elapsed = fps_window.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let fps_now = fps_frames as f32 / elapsed.as_secs_f32();
            inner.render_fps_x100.store((fps_now * 100.0) as u32, Ordering::Relaxed);
            fps_window = Instant::now();
            fps_frames = 0;
        }
        let now = Instant::now();
        if any_live && now >= next_adapt {
            next_adapt = now + ADAPT_INTERVAL;
            let _ = adapt_tx.try_send(());
        }
        if let Some(begin) = begin {
            let end = Instant::now();
            let total = end.saturating_duration_since(begin);
            let other = total.saturating_sub(program).saturating_sub(preview).saturating_sub(submit);
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            log::info!(
                "frame live={is_live:?} saltados={skipped} programa={:.2} preview={:.2} envío_vt={:.2} otros={:.2} total={:.2} margen={:.2} ms",
                ms(program),
                ms(preview),
                ms(submit),
                ms(other),
                ms(total),
                ms(interval) - ms(end.saturating_duration_since(tick)),
            );
        }
    }
}

#[cfg(test)]
#[test]
fn recording_quality_uses_dedicated_high_bitrate_encoder_and_releases_cleanly() {
    use crate::config::{RecordCodec, RecordQuality};
    let files = tempfile::tempdir().unwrap();
    for (codec, expected_kind) in [
        (RecordCodec::Hevc, EncoderKind::HevcHardware),
        (RecordCodec::H264, EncoderKind::H264Hardware),
    ] {
        let mut cfg = Config::default();
        cfg.audio.mic_enabled = false;
        cfg.audio.system_enabled = false;
        cfg.video.width = 1280;
        cfg.video.height = 720;
        cfg.video.fps = 30;
        cfg.output.video_bitrate_kbps = 2500;
        cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
        cfg.output.record_quality = RecordQuality::High;
        cfg.output.record_codec = codec;

        let (engine, _preview) = Engine::new(&cfg);
        let path = engine.start_record(&cfg).unwrap();
        {
            let guard = engine.inner.session.lock();
            let session = guard.as_ref().unwrap();
            assert!(session.pipelines[0].is_none(), "no crea pipeline de emisión sólo por grabar");
            let rec = session.recording.as_ref().expect("codificador dedicado de grabación");
            assert_eq!(rec.kind, expected_kind);
            assert_eq!(rec.info.hevc, codec == RecordCodec::Hevc);
            assert_eq!(rec.info.video_kbps, RecordQuality::High.bitrate_kbps(1280, 720, 30).unwrap());
            assert!(rec.info.video_kbps > cfg.output.video_bitrate_kbps);
            assert!(rec.governor.is_none(), "el bitrate dinámico de red no debe degradar la grabación");
        }
        let stats = engine.stats();
        assert!(stats.encoders.iter().any(|e| e.detail.as_deref() == Some("Grabación") && e.kind == expected_kind));
        let until = Instant::now() + Duration::from_secs(5);
        while engine.stats().frames_encoded < 2 {
            assert!(Instant::now() < until, "la grabación no produjo dos fotogramas a tiempo");
            std::thread::sleep(Duration::from_millis(3));
        }
        engine.stop_record();
        engine.wait_for_outputs();
        assert!(engine.inner.session.lock().is_none(), "al parar la grabación se suelta la sesión");
        assert!(engine.stats().record_error.is_none());
        assert!(path.metadata().unwrap().len() > 0);
        engine.shutdown();
    }
}

#[cfg(test)]
#[test]
#[ignore = "50 ciclos con codificación de hardware, MP4 y RTMP local"]
fn repeated_publications_release_native_sessions() {
    use crate::config::Platform;
    let files = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
    let mut destination = Destination::new(Platform::Custom);
    destination.key = "selftest".into();
    destination.enabled = true;
    cfg.destinations = vec![destination];
    let (engine, _preview) = Engine::new(&cfg);
    for _ in 0..50 {
        let (port, received) = fake_server();
        cfg.destinations[0].server = format!("rtmp://127.0.0.1:{port}/live");
        let recording = engine.start_record(&cfg).unwrap();
        engine.start_stream(&cfg).unwrap();
        let (encoder, hub) = {
            let guard = engine.inner.session.lock();
            let pipeline = guard.as_ref().unwrap().pipelines[0].as_ref().unwrap();
            (Arc::downgrade(&pipeline.encoder), Arc::downgrade(&pipeline.hub))
        };
        let mut media = [false; 2];
        let deadline = Instant::now() + Duration::from_secs(5);
        while !media.iter().all(|seen| *seen) {
            let m = received.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            if m.payload.get(1) == Some(&1) {
                media[0] |= m.type_id == 9;
                media[1] |= m.type_id == 8;
            }
        }
        engine.stop_stream();
        engine.stop_record();
        engine.wait_for_outputs();
        assert!(engine.stats().record_error.is_none());
        assert!(recording.metadata().unwrap().len() > 0);
        // El compositor puede conservar el último snapshot hasta su siguiente tick.
        let deadline = Instant::now() + Duration::from_secs(2);
        while encoder.strong_count() != 0 || hub.strong_count() != 0 {
            assert!(Instant::now() < deadline, "la sesión detenida aún retiene el codificador o sus salidas");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    engine.shutdown();
}

#[cfg(test)]
#[test]
fn eco_preview_follows_the_program_grid() {
    for fps in crate::config::FRAME_RATES {
        let ticks = (0..u64::from(fps)).filter(|&i| preview_tick(i, fps)).collect::<Vec<_>>();
        assert_eq!(ticks.len(), fps.min(30) as usize);
        assert!(ticks.windows(2).all(|pair| pair[1] - pair[0] <= 2));
    }
}

#[cfg(test)]
#[test]
fn masks_sleep_only_when_all_views_are_covered() {
    let size = (128, 72);
    let mut scene = Scene::new("Cámara");
    let mut camera = Source::new("Cámara", SourceKind::Camera { device_id: "1".into() }, size);
    camera.effects.remove_background = true;
    camera.set_layout(Canvas::Vertical, camera.layout(Canvas::Main));
    let mut cover = Source::new("Fondo", SourceKind::Color { rgb: 0 }, size);
    let mut hidden = cover.layout(Canvas::Main);
    hidden.visible = false;
    cover.set_layout(Canvas::Vertical, hidden);
    scene.sources.extend([camera, cover]);
    let mask = Arc::<MaskedSlot>::default();
    let slot = CaptureSlot { raw: Arc::default(), mask: Some(mask.clone()) };
    let slots = HashMap::from([(CaptureKey::Camera("1".into()), slot)]);
    let mut scene = Arc::new(scene);
    let covered = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    assert!(!mask.needed());
    let vertical = RenderScene::resolve(&scene, Canvas::Vertical, size, &slots);
    assert!(mask.needed());
    Arc::make_mut(&mut scene).sources.pop();
    let revealed = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    drop(vertical);
    assert!(mask.needed());
    drop(revealed);
    assert!(!mask.needed());
    drop(covered);
}

#[cfg(test)]
#[test]
fn only_visible_inputs_and_completed_masks_invalidate_each_canvas() {
    use super::sys::{BufferPool, ColorMatrix, PIXEL_FORMAT_BGRA};

    let size = (1280, 720);
    let mut scene = Scene::new("Captura compartida");
    let mut raw = Source::new("Original", SourceKind::Window { window_id: 1, title: String::new() }, size);
    let mut masked = Source::new("Recortada", raw.kind.clone(), size);
    let mut hidden = raw.layout(Canvas::Main);
    hidden.visible = false;
    raw.set_layout(Canvas::Vertical, hidden);
    masked.effects.remove_background = true;
    masked.set_layout(Canvas::Vertical, masked.layout(Canvas::Main));
    masked.visible = false;
    scene.sources.extend([raw, masked]);
    let scene = Arc::new(scene);
    let raw = Arc::<FrameSlot>::default();
    let mask = Arc::<MaskedSlot>::default();
    let slots = HashMap::from([(CaptureKey::Window(1), CaptureSlot { raw: raw.clone(), mask: Some(mask.clone()) })]);
    let mut main = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    let mut vertical = RenderScene::resolve(&scene, Canvas::Vertical, size, &slots);
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 2);
    let frame = BufferPool::new(16, 16, PIXEL_FORMAT_BGRA, ColorMatrix::Bt709).unwrap().next().unwrap();
    raw.publish(frame.clone());
    assert!(main.changed(0) && vertical.changed(0), "hasta la primera máscara ambos usan el original");
    assert!(!main.changed(0) && !vertical.changed(0));
    mask.publish(frame.clone(), frame.clone());
    assert!(!main.changed(0) && vertical.changed(0));
    raw.publish(frame.clone());
    assert!(main.changed(0) && !vertical.changed(0));
    mask.publish(frame.clone(), frame);
    assert!(!main.changed(0) && vertical.changed(0));
    drop(main);
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 1);
    drop(vertical);
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 0);
}

#[cfg(test)]
#[test]
fn covered_capture_only_invalidates_on_resize_and_resumes_on_reveal() {
    use super::sys::{BufferPool, ColorMatrix, PIXEL_FORMAT_BGRA};

    let size = (128, 72);
    let mut scene = Scene::new("Cartela sobre vídeo");
    scene.sources.push(Source::new("Vídeo", SourceKind::Window { window_id: 1, title: String::new() }, size));
    scene.sources.push(Source::new("Cartela", SourceKind::Color { rgb: 0 }, size));
    let raw = Arc::<FrameSlot>::default();
    let slots = HashMap::from([(CaptureKey::Window(1), CaptureSlot { raw: raw.clone(), mask: None })]);
    let mut scene = Arc::new(scene);
    let mut render = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    let frame = |w| BufferPool::new(w, 16, PIXEL_FORMAT_BGRA, ColorMatrix::Bt709).unwrap().next().unwrap();
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 0);
    raw.publish(frame(16));
    assert!(render.changed(0));
    raw.publish(frame(16));
    assert!(!render.changed(0));
    raw.publish(frame(24));
    assert!(render.changed(0), "el editor recibe los cambios de tamaño");
    Arc::make_mut(&mut scene).sources[1].opacity = 0.99;
    let mut render = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    assert!(render.changed(0));
    raw.publish(frame(24));
    assert!(render.changed(0), "la transparencia vuelve a mostrar la captura");
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 1);
}

#[cfg(test)]
#[test]
fn frame_grid_recovers_after_a_stall_without_losing_phase() {
    for fps in [24, 30, 60] {
        let (_, _, start) = super::sys::video_ticks(Instant::now(), fps);
        let (idx, current, next) = super::sys::video_ticks(start, fps);
        assert_eq!(current, start);
        assert_eq!(super::sys::video_ticks(next - Duration::from_nanos(1), fps).0, idx);
        let hour = Duration::from_secs(3600);
        assert_eq!(super::sys::video_ticks(start + hour, fps), (idx + 3600 * u64::from(fps), start + hour, next + hour));
    }
}

#[cfg(test)]
mod governor_tests {
    use super::{ADAPT_INTERVAL, Governor, QueueSample};
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    fn sample(fill: f32, overflows: u64, video_bytes: u64) -> QueueSample {
        QueueSample { id: 1, fill, overflows, video_bytes }
    }

    #[test]
    fn lowers_on_sustained_backlog_and_recovers_slowly() {
        let start = Instant::now();
        let mut g = Governor::new(6000, 1);
        let mut step = |tick, fill, overflows, bytes, current| {
            g.step(&[sample(fill, overflows, bytes)], current, start + ADAPT_INTERVAL * tick)
        };
        assert_eq!(step(0, 0.0, 0, 0, 6000), None);
        assert_eq!(step(1, 0.3, 0, 100_000, 6000), None, "tolera una ráfaga");
        assert_eq!(step(2, 0.4, 0, 225_000, 6000), Some(3600), "90 % de los 4000 kbps enviados");
        assert_eq!(step(3, 0.6, 1, 225_000, 3600), None, "no baja dos veces seguidas");
        assert_eq!(step(4, 0.8, 2, 225_000, 3600), Some(1800));
        assert_eq!(step(8, 0.4, 2, 500_000, 1800), None, "ya está vaciándose");
        let mut current = 1800;
        let mut raises = Vec::new();
        for tick in 9..200 {
            if let Some(next) = step(tick, 0.0, 2, 500_000, current) {
                raises.push((tick, next));
                current = next;
            }
        }
        assert_eq!(raises[0], (49, 2400));
        assert_eq!(raises[1], (69, 3000));
        assert_eq!(current, 6000);
    }

    #[test]
    fn one_slow_destination_does_not_lower_the_others() {
        let start = Instant::now();
        let mut g = Governor::new(10_000, 1);
        let at = |tick| start + ADAPT_INTERVAL * tick;
        let slow = |fill, overflows| QueueSample { id: 1, fill, overflows, video_bytes: 0 };
        let healthy = |bytes| QueueSample { id: 2, fill: 0.0, overflows: 0, video_bytes: bytes };
        let mut current = 10_000;
        for tick in 0..120u32 {
            let fill = (0.2 + tick as f32 * 0.05).min(1.0);
            if let Some(next) = g.step(&[slow(fill, u64::from(tick / 4)), healthy(u64::from(tick) * 300_000)], current, at(tick)) {
                current = next;
            }
        }
        assert_eq!(current, 10_000, "un servidor lento no debe rebajar al resto");
        // Si todos se saturan (la subida no da abasto), sí baja.
        let both = |tick: u32| [slow(0.6, u64::from(tick)), QueueSample { id: 2, fill: 0.6, overflows: u64::from(tick), video_bytes: 0 }];
        let lowered = (120..130).find_map(|tick| g.step(&both(tick), current, at(tick)));
        assert!(lowered.is_some_and(|kbps| kbps < 10_000));
    }

    #[test]
    fn ignores_offline_destinations_and_respects_floor() {
        let start = Instant::now();
        let mut g = Governor::new(2000, 1);
        let mut current = 2000;
        for i in 0..16 {
            current = g.step(&[sample(0.9, i, 0)], current, start + ADAPT_INTERVAL * i as u32).unwrap_or(current);
        }
        assert_eq!(current, 500);
        for i in 16..100 {
            assert_eq!(g.step(&[], current, start + ADAPT_INTERVAL * i), None);
        }
    }

    #[test]
    fn handles_an_uplink_drop_with_three_tracks() {
        for (fps, uplink_kbps) in [(30, 4000), (60, 2000), (60, 4000), (60, 8000), (60, 16000)] {
            simulate_uplink(fps, uplink_kbps);
        }
    }

    // Cola FIFO con tres calidades y AAC. Limita la lectura durante 5 s y
    // cuenta los bytes de vídeo al terminar cada paquete, como el emisor RTMP.
    fn simulate_uplink(track_fps: u32, uplink_kbps: u32) {
        let start = Instant::now();
        let mut governor = Governor::new(12000, 3);
        let mut current = 12000;
        let mut queue = VecDeque::<(u64, u64)>::new();
        let mut sent_video = 0u64;
        let mut lost = 0;
        let mut peak = 0;
        let mut lowest = current;
        let mut recovered_peak = 0;
        // Tres pistas de vídeo: la cola de la conexión multipista es tres veces la de una.
        const CAPACITY: usize = super::super::output::QUEUE_CAPACITY * 3;
        for ms in 0..9000u32 {
            for (fps, share) in [(track_fps, 65), (track_fps, 25), (track_fps, 10), (47, 0)] {
                if (ms + 1) * fps / 1000 == ms * fps / 1000 { continue; }
                let bytes = if share == 0 { 160000 / 8 / fps } else { current * 1000 * share / 100 / 8 / fps };
                if queue.len() == CAPACITY { lost += 1; } else { queue.push_back((bytes as u64, if share == 0 { 0 } else { bytes as u64 })); }
            }
            let mut budget = if (1000..6000).contains(&ms) { u64::from(uplink_kbps) / 8 } else { 2000 };
            while let Some((bytes, video)) = queue.front_mut() {
                let n = budget.min(*bytes);
                budget -= n;
                *bytes -= n;
                if *bytes == 0 {
                    sent_video += *video;
                    queue.pop_front();
                }
                if budget == 0 { break; }
            }
            peak = peak.max(queue.len());
            if ms >= 8000 { recovered_peak = recovered_peak.max(queue.len()); }
            if ms % 250 == 0 {
                let input = sample(queue.len() as f32 / CAPACITY as f32, lost, sent_video);
                if let Some(next) = governor.step(&[input], current, start + Duration::from_millis(ms as u64)) {
                    current = next;
                    lowest = lowest.min(current);
                }
            }
        }
        println!("{track_fps} fps, subida {uplink_kbps} kbps: cola {peak}/{CAPACITY}, descartes {lost}, bitrate mínimo {lowest}");
        assert_eq!(lost, 0);
        if uplink_kbps < 12000 {
            assert!(lowest < uplink_kbps);
        } else {
            assert_eq!(lowest, 12000, "un enlace sano conserva la calidad configurada");
        }
        assert!(recovered_peak <= 4, "tras recuperarse el enlace sólo queda la ráfaga de un frame");
    }
}

/// Uso de CPU (porcentaje de un núcleo) y memoria física del proceso.
#[derive(Default)]
struct CpuSampler {
    last: Option<(Instant, f64)>,
    cpu: f32,
    mem: f32,
}

impl CpuSampler {
    fn sample(&mut self) -> (f32, f32) {
        let now = Instant::now();
        if self.last.is_some_and(|(t, _)| now.saturating_duration_since(t) < Duration::from_millis(900)) {
            return (self.cpu, self.mem);
        }
        let total = platform::process::cpu_time_secs();
        if let Some((t, prev)) = self.last {
            let dt = now.saturating_duration_since(t).as_secs_f64();
            if dt > 0.0 {
                self.cpu = (((total - prev).max(0.0) / dt) * 100.0) as f32;
            }
        }
        self.last = Some((now, total));
        if let Some(footprint) = platform::process::phys_footprint() {
            self.mem = footprint as f32 / (1024.0 * 1024.0);
        }
        (self.cpu, self.mem)
    }
}

#[cfg(test)]
#[test]
fn live_keeps_captures_of_other_scenes_open() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    let window = |id| Source::new("Ventana", SourceKind::Window { window_id: id, title: String::new() }, (1920, 1080));
    let mut hidden = window(3);
    hidden.visible = false;
    let mut other = Scene::new("Otra");
    other.sources = vec![window(2), hidden, Source::new("Fondo", SourceKind::Color { rgb: 0 }, (1920, 1080))];
    cfg.scenes[0].sources.push(window(1));
    cfg.scenes.push(other);
    let (engine, _preview) = Engine::new(&cfg);
    let open = || {
        let mut keys: Vec<_> = engine.inner.captures.lock().keys().cloned().collect();
        keys.sort_by_key(|k| format!("{k:?}"));
        keys
    };
    engine.set_scene(&cfg.scenes[0]);
    assert_eq!(open(), [CaptureKey::Window(1)]);
    // En directo también la de la otra escena (no la oculta); al terminar se cierra.
    *engine.inner.stream_started.lock() = Some(Instant::now());
    engine.set_scenes(&cfg.scenes);
    engine.set_scene(&cfg.scenes[0]);
    assert_eq!(open(), [CaptureKey::Window(1), CaptureKey::Window(2)]);
    let standby = |id| engine.inner.captures.lock()[&CaptureKey::Window(id)].slot.standby.load(Ordering::Relaxed);
    assert!(!standby(1) && standby(2));
    engine.set_scene(&cfg.scenes[1]);
    assert_eq!(open(), [CaptureKey::Window(1), CaptureKey::Window(2)]);
    assert!(!standby(2), "la nueva escena se acelera al entrar");
    engine.stop_stream();
    while engine.in_transition() {
        std::thread::sleep(Duration::from_millis(10));
    }
    engine.inner.sync_captures();
    assert_eq!(open(), [CaptureKey::Window(2)]);
    engine.shutdown();
}

#[cfg(test)]
#[test]
fn per_scene_and_stinger_transitions_work_in_engine() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.transition.kind = TransitionKind::Fade;
    cfg.transition.duration_ms = 300;

    let mut scene_cut = Scene::new("Corte");
    scene_cut.transition = Some(crate::config::SceneTransition::Builtin { kind: TransitionKind::Cut, duration_ms: 0 });
    let mut scene_custom = Scene::new("Lenta");
    let custom_fade = CustomTransition::new_preset("Lenta", TransitionKind::FadeToBlack, 400);
    let custom_id = custom_fade.id;
    scene_custom.transition = Some(crate::config::SceneTransition::Custom(custom_id));
    cfg.transitions.push(custom_fade);
    cfg.scenes.push(scene_cut.clone());
    cfg.scenes.push(scene_custom.clone());

    let (engine, _preview) = Engine::new(&cfg);
    // Global es Fade, pero `scene_cut` fuerza Cut (sin transición activa).
    engine.set_scene(&scene_cut);
    assert!(!engine.in_transition(), "el override Cut por escena es instantáneo");

    // Global cambia a Cut, pero `scene_custom` fuerza la transición custom FadeToBlack.
    engine.set_transition(TransitionSettings { kind: TransitionKind::Cut, ..Default::default() });
    engine.set_scene(&scene_custom);
    assert!(engine.in_transition(), "el override personalizado de la escena se aplica sobre el corte global");

    // Stinger con archivo inexistente hace corte limpio sin colgarse.
    let missing_stinger = CustomTransition::new_stinger("Rota", "/tmp/no_existe_stinger_12345.webm", 200);
    engine.set_transition(missing_stinger.to_settings());
    engine.set_scene(&cfg.scenes[0]);
    assert!(!engine.in_transition(), "un stinger sin archivo cae limpiamente a corte");

    // Si hay ffmpeg disponible, comprueba un Stinger WebM real end-to-end en el motor.
    let dir = tempfile::tempdir().unwrap();
    let webm = dir.path().join("engine_stinger.webm");
    let created = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue@0.5:s=64x64:d=0.35,format=yuva420p",
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuva420p",
            "-auto-alt-ref",
            "0",
            webm.to_str().unwrap(),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if created {
        let stinger = CustomTransition::new_stinger("Real", webm.to_str().unwrap(), 150);
        let sid = stinger.id;
        let mut scene_stinger = Scene::new("Con Stinger");
        scene_stinger.transition = Some(crate::config::SceneTransition::Custom(sid));
        engine.set_custom_transitions(vec![stinger]);
        engine.set_scene(&scene_stinger);
        assert!(engine.in_transition(), "el stinger real arranca la transición");
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.in_transition() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!engine.in_transition(), "el stinger real termina limpiamente al acabar el vídeo");
    }

    engine.shutdown();
}
