//! Configuración persistente: escenas, fuentes, destinos y ajustes de salida.

use crate::i18n::tr;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_save_seq() -> u64 {
    NEXT_SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub fn new_id() -> u64 {
    let seed = NEXT_ID.load(Ordering::Relaxed);
    if seed == 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(1);
        let _ = NEXT_ID.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    }
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum Platform {
    YouTube,
    Twitch,
    Kick,
    Instagram,
    TikTok,
    X,
    Facebook,
    Custom,
}

impl Platform {
    pub const ALL: [Platform; 8] = [
        Platform::YouTube,
        Platform::Twitch,
        Platform::Kick,
        Platform::Instagram,
        Platform::TikTok,
        Platform::X,
        Platform::Facebook,
        Platform::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Platform::YouTube => "YouTube",
            Platform::Twitch => "Twitch",
            Platform::Kick => "Kick",
            Platform::Instagram => "Instagram",
            Platform::TikTok => "TikTok",
            Platform::X => "X",
            Platform::Facebook => "Facebook",
            Platform::Custom => tr("RTMP personalizado", "Custom RTMP"),
        }
    }

    /// Servidor de ingesta por defecto. Vacío = el usuario debe pegarlo.
    pub fn default_server(self) -> &'static str {
        match self {
            Platform::YouTube => "rtmps://a.rtmps.youtube.com:443/live2",
            Platform::Twitch => "rtmps://live.twitch.tv:443/app",
            Platform::Kick => "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app",
            Platform::Instagram => "rtmps://live-upload.instagram.com:443/rtmp",
            Platform::TikTok => "",
            Platform::X => "rtmps://va.pscp.tv:443/x",
            // Sólo acepta RTMPS: por RTMP sin cifrar rechaza la conexión.
            Platform::Facebook => "rtmps://live-api-s.facebook.com:443/rtmp",
            Platform::Custom => "",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Platform::YouTube => tr(
                "YouTube Studio → Emitir en directo → Clave de emisión",
                "YouTube Studio → Go live → Stream key",
            ),
            Platform::Twitch => tr(
                "Panel de control del creador → Configuración → Emisión",
                "Creator Dashboard → Settings → Stream",
            ),
            Platform::Kick => "Dashboard → Settings → Stream URL & Key",
            Platform::Instagram => tr(
                "Instagram web → Crear → Vídeo en directo → Clave de stream",
                "Instagram web → Create → Live video → Stream key",
            ),
            Platform::TikTok => tr(
                "TikTok LIVE Studio / LIVE Producer → URL del servidor y clave (requiere acceso RTMP)",
                "TikTok LIVE Studio / LIVE Producer → Server URL and key (requires RTMP access)",
            ),
            Platform::X => tr(
                "Media Studio → Producer → Sources → RTMP (requiere Premium)",
                "Media Studio → Producer → Sources → RTMP (requires Premium)",
            ),
            Platform::Facebook => tr(
                "Live Producer → Software de streaming → Clave de transmisión",
                "Live Producer → Streaming software → Stream key",
            ),
            Platform::Custom => tr("Cualquier servidor RTMP o RTMPS", "Any RTMP or RTMPS server"),
        }
    }

    /// Página web donde se prepara el directo.
    pub fn live_page(self) -> Option<&'static str> {
        match self {
            // Con sesión iniciada se usa `YouTubeAccount::live_page`.
            Platform::YouTube => Some("https://studio.youtube.com/"),
            // Con sesión iniciada se usa `User::edit_stream_info_url`.
            Platform::Twitch => Some("https://dashboard.twitch.tv/stream-manager"),
            Platform::Kick => Some("https://dashboard.kick.com/stream"),
            // Sin enlace directo a Live Producer: Crear → Vídeo en directo.
            Platform::Instagram => Some("https://www.instagram.com/"),
            Platform::TikTok => Some("https://livecenter.tiktok.com/producer"),
            Platform::X => Some("https://x.com/i/live-studio"),
            Platform::Facebook => Some("https://www.facebook.com/live/producer"),
            Platform::Custom => None,
        }
    }

    /// Bitrate de vídeo máximo recomendado (kbps).
    pub fn max_bitrate_kbps(self) -> u32 {
        match self {
            Platform::YouTube => 51_000,
            Platform::Twitch => 8_500,
            Platform::Kick => 8_000,
            Platform::Instagram => 6_000,
            Platform::TikTok => 6_000,
            Platform::X => 12_000,
            // Lo que recomienda Facebook para 1080p a 60 fps.
            Platform::Facebook => 9_000,
            Platform::Custom => u32::MAX,
        }
    }

    /// Frecuencia del audio (Hz) que espera la plataforma. Instagram documenta
    /// 44,1 kHz; a 48 kHz la voz puede sonar más grave y lenta.
    pub fn audio_rate(self) -> u32 {
        match self {
            Platform::Instagram => 44_100,
            _ => 48_000,
        }
    }

    pub fn supports_hevc(self) -> bool {
        matches!(self, Platform::YouTube | Platform::Custom)
    }

    /// Plataformas pensadas para vídeo vertical.
    pub fn is_vertical(self) -> bool {
        matches!(self, Platform::Instagram | Platform::TikTok)
    }
}

/// Lienzo de salida: el principal (horizontal) o el vertical opcional, que se
/// compone y codifica aparte con sus propias posiciones de fuentes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Canvas {
    #[default]
    Main,
    Vertical,
}

impl Canvas {
    pub const ALL: [Canvas; 2] = [Canvas::Main, Canvas::Vertical];

    pub fn label(self) -> &'static str {
        match self {
            Canvas::Main => "Horizontal",
            Canvas::Vertical => "Vertical",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Destination {
    pub id: u64,
    pub platform: Platform,
    pub name: String,
    pub enabled: bool,
    pub server: String,
    pub key: String,
    /// Lienzo que recibe (sólo cuenta con el lienzo vertical activado).
    #[serde(default)]
    pub canvas: Canvas,
    /// Twitch Enhanced Broadcasting: Midulive codifica las calidades que pide
    /// Twitch y las envía juntas por una sola conexión.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enhanced: bool,
    /// Con Enhanced Broadcasting, envía también el lienzo vertical (Dual Format).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enhanced_vertical: bool,
    /// Twitch: modo prueba (`bandwidthtest`). Twitch recibe la emisión pero no
    /// la publica ni avisa a los seguidores.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bandwidth_test: bool,
}

impl Destination {
    pub fn new(platform: Platform) -> Self {
        Self {
            id: new_id(),
            platform,
            name: platform.label().to_string(),
            enabled: false,
            server: platform.default_server().to_string(),
            key: String::new(),
            canvas: if platform.is_vertical() { Canvas::Vertical } else { Canvas::Main },
            enhanced: false,
            enhanced_vertical: false,
            bandwidth_test: false,
        }
    }

    /// Emisión de prueba de Twitch: no sale en directo.
    pub fn test_mode(&self) -> bool {
        self.platform == Platform::Twitch && self.bandwidth_test
    }

    /// El destino tal como se conecta: en modo prueba, la clave lleva
    /// `bandwidthtest=true` (también con Enhanced Broadcasting).
    pub fn for_stream(&self) -> Destination {
        let mut dest = self.clone();
        let key = dest.key.trim();
        if self.test_mode() && !key.contains("bandwidthtest") {
            let sep = if key.contains('?') { '&' } else { '?' };
            dest.key = format!("{key}{sep}bandwidthtest=true");
        }
        dest
    }

    /// Usa Enhanced Broadcasting (sólo Twitch, en el lienzo principal).
    pub fn uses_enhanced(&self, config: &Config) -> bool {
        self.platform == Platform::Twitch && self.enhanced && config.dest_canvas(self) == Canvas::Main
    }

    pub fn is_configured(&self) -> bool {
        !self.server.trim().is_empty() && !self.key.trim().is_empty()
    }

    /// Puesto a propósito en el lienzo vertical sin que su plataforma lo sea
    /// (una segunda señal de YouTube, por ejemplo): sólo tiene sentido con el
    /// lienzo vertical activo, que se enciende y apaga con él.
    pub fn needs_vertical(&self) -> bool {
        self.canvas == Canvas::Vertical && !self.platform.is_vertical()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderKind {
    /// H.264 por hardware (VideoToolbox, Apple Silicon / Intel QSV).
    H264Hardware,
    /// H.264 por software (VideoToolbox, sin aceleración).
    H264Software,
    /// HEVC por hardware (Enhanced RTMP; sólo algunas plataformas).
    HevcHardware,
}

impl EncoderKind {
    pub const ALL: [EncoderKind; 3] =
        [EncoderKind::H264Hardware, EncoderKind::H264Software, EncoderKind::HevcHardware];

    pub fn label(self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            match self {
                EncoderKind::H264Hardware => "Apple VT H.264 (hardware)",
                EncoderKind::H264Software => "Apple VT H.264 (software)",
                EncoderKind::HevcHardware => "Apple VT HEVC (hardware, Enhanced RTMP)",
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            match self {
                EncoderKind::H264Hardware => "H.264 (hardware: NVENC / VAAPI)",
                EncoderKind::H264Software => "H.264 (software: x264)",
                EncoderKind::HevcHardware => "HEVC (hardware, Enhanced RTMP)",
            }
        }
    }

    pub fn is_hevc(self) -> bool {
        matches!(self, EncoderKind::HevcHardware)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum H264Profile {
    Baseline,
    Main,
    High,
}

impl H264Profile {
    pub const ALL: [H264Profile; 3] = [H264Profile::Baseline, H264Profile::Main, H264Profile::High];
    pub fn label(self) -> &'static str {
        match self {
            H264Profile::Baseline => "Baseline",
            H264Profile::Main => "Main",
            H264Profile::High => "High",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControl {
    /// Bitrate constante (recomendado para streaming).
    Cbr,
    /// Bitrate medio con picos limitados.
    Abr,
}

impl RateControl {
    pub const ALL: [RateControl; 2] = [RateControl::Cbr, RateControl::Abr];
    pub fn label(self) -> &'static str {
        match self {
            RateControl::Cbr => tr("CBR (constante)", "CBR (constant)"),
            RateControl::Abr => tr("ABR (medio)", "ABR (average)"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordQuality {
    /// Reutiliza el vídeo ya codificado para el directo (sin segundo codificador).
    SameAsStream,
    /// Alta calidad en un codificador por hardware propio (recomendado).
    #[default]
    High,
    /// Calidad muy alta (archivos más grandes, máxima nitidez para texto y edición).
    Indistinguishable,
}

impl RecordQuality {
    pub const ALL: [RecordQuality; 3] =
        [RecordQuality::High, RecordQuality::Indistinguishable, RecordQuality::SameAsStream];

    pub fn label(self) -> &'static str {
        match self {
            RecordQuality::SameAsStream => tr("Igual que la emisión", "Same as stream"),
            RecordQuality::High => tr("Alta calidad (recomendado)", "High quality (recommended)"),
            RecordQuality::Indistinguishable => tr("Calidad muy alta (archivos grandes)", "Very high quality (large files)"),
        }
    }

    /// Calidad constante de VideoToolbox (`kVTCompressionPropertyKey_Quality`, 0..1)
    /// para grabación local: mantiene QP bajo desde el primer fotograma clave.
    /// `None` cuando reutiliza el codificador de emisión.
    pub fn vt_quality(self) -> Option<f32> {
        match self {
            RecordQuality::SameAsStream => None,
            RecordQuality::High => Some(0.84),
            RecordQuality::Indistinguishable => Some(0.92),
        }
    }

    /// Bitrate objetivo de respaldo (y para metadatos FLV/MP4) escalado según resolución y fps.
    /// `None` cuando reutiliza el codificador de emisión.
    pub fn bitrate_kbps(self, width: u32, height: u32, fps: u32) -> Option<u32> {
        let base = match self {
            RecordQuality::SameAsStream => return None,
            RecordQuality::High => 18_000.0,
            RecordQuality::Indistinguishable => 35_000.0,
        };
        let pixels = (f64::from(width.max(1)) * f64::from(height.max(1))) / (1920.0 * 1080.0);
        let rate = (f64::from(fps.max(1)) / 30.0).powf(0.7);
        let kbps = (base * pixels * rate / 500.0).round() as u32 * 500;
        Some(kbps.clamp(4_000, 120_000))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordCodec {
    /// HEVC (H.265) por hardware: mejor definición en texto y archivos más pequeños.
    #[default]
    Hevc,
    /// H.264 por hardware: máxima compatibilidad en cualquier reproductor o app.
    H264,
}

impl RecordCodec {
    pub const ALL: [RecordCodec; 2] = [RecordCodec::Hevc, RecordCodec::H264];

    pub fn label(self) -> &'static str {
        match self {
            RecordCodec::Hevc => tr("HEVC (H.265, recomendado)", "HEVC (H.265, recommended)"),
            RecordCodec::H264 => tr("H.264 (máxima compatibilidad)", "H.264 (maximum compatibility)"),
        }
    }

    pub fn encoder_kind(self) -> EncoderKind {
        match self {
            RecordCodec::Hevc => EncoderKind::HevcHardware,
            RecordCodec::H264 => EncoderKind::H264Hardware,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Limita sólo el preview a 30 fps, también en directo.
    pub eco_preview: bool,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { width: 1920, height: 1080, fps: 30, eco_preview: true }
    }
}

/// Resoluciones del lienzo con su nombre en español y en inglés. `iter()` da
/// `(ancho, alto, nombre)` con el nombre en el idioma actual.
#[derive(Clone, Copy)]
pub struct Resolutions(&'static [(u32, u32, &'static str, &'static str)]);

impl Resolutions {
    pub fn iter(self) -> impl Iterator<Item = (&'static u32, &'static u32, &'static str)> {
        self.0.iter().map(|(w, h, es, en)| (w, h, tr(es, en)))
    }
}

pub const RESOLUTIONS: Resolutions = Resolutions(&[
    (1280, 720, "1280×720 (720p)", "1280×720 (720p)"),
    (1920, 1080, "1920×1080 (1080p)", "1920×1080 (1080p)"),
    (2560, 1440, "2560×1440 (1440p)", "2560×1440 (1440p)"),
    (3840, 2160, "3840×2160 (4K)", "3840×2160 (4K)"),
    (720, 1280, "720×1280 (vertical 720p)", "720×1280 (vertical 720p)"),
    (1080, 1920, "1080×1920 (vertical 1080p)", "1080×1920 (vertical 1080p)"),
    (1080, 1080, "1080×1080 (cuadrado)", "1080×1080 (square)"),
]);

pub const FRAME_RATES: [u32; 5] = [24, 25, 30, 50, 60];

/// Segundo lienzo, vertical, que se emite a la vez que el principal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerticalSettings {
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
}

impl Default for VerticalSettings {
    fn default() -> Self {
        Self { enabled: false, width: 1080, height: 1920, bitrate_kbps: 6000 }
    }
}

pub const VERTICAL_RESOLUTIONS: [(u32, u32, &str); 3] = [
    (720, 1280, "720×1280 (720p)"),
    (1080, 1920, "1080×1920 (1080p)"),
    (1080, 1350, "1080×1350 (4:5)"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    /// Cambio instantáneo.
    Cut,
    /// Fundido cruzado entre las dos escenas.
    #[default]
    Fade,
    /// La escena saliente se funde a negro y la entrante aparece desde negro.
    FadeToBlack,
    /// Vídeo personalizado (Stinger) con transparencia sobre el cambio de escena.
    Stinger,
}

impl TransitionKind {
    /// Transiciones integradas que no necesitan un archivo externo.
    pub const ALL: [TransitionKind; 3] = [TransitionKind::Cut, TransitionKind::Fade, TransitionKind::FadeToBlack];
    /// Todos los tipos admitidos en transiciones personalizadas.
    pub const CUSTOM_KINDS: [TransitionKind; 4] =
        [TransitionKind::Stinger, TransitionKind::Fade, TransitionKind::FadeToBlack, TransitionKind::Cut];

    pub fn label(self) -> &'static str {
        match self {
            TransitionKind::Cut => tr("Corte", "Cut"),
            TransitionKind::Fade => tr("Fundido", "Fade"),
            TransitionKind::FadeToBlack => tr("Fundido a negro", "Fade to black"),
            TransitionKind::Stinger => tr("Stinger (vídeo)", "Stinger (video)"),
        }
    }
}

/// Configuración de una transición Stinger (vídeo con transparencia sobre el cambio de escena).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StingerConfig {
    /// Ruta al archivo de vídeo horizontal / principal (WebM VP8/VP9 con alfa, MOV ProRes 4444, MP4…).
    pub path: String,
    /// Ruta opcional al vídeo vertical (9:16, p. ej. para TikTok/Shorts). Si está vacío se reutiliza `path`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vertical_path: String,
    /// Milisegundos desde el inicio del vídeo en que cambia de escena saliente a entrante.
    pub transition_point_ms: u32,
    /// Silenciar la pista de audio del vídeo de transición.
    pub muted: bool,
    /// Volumen del audio del stinger (0.0 ..= 1.0).
    pub volume: f32,
}

impl Default for StingerConfig {
    fn default() -> Self {
        Self { path: String::new(), vertical_path: String::new(), transition_point_ms: 500, muted: false, volume: 1.0 }
    }
}

impl StingerConfig {
    pub fn clamped_volume(&self) -> f32 {
        self.volume.clamp(0.0, 1.0)
    }

    pub fn file_name(&self) -> Option<&str> {
        let p = self.path.trim();
        if p.is_empty() {
            return None;
        }
        std::path::Path::new(p).file_name().and_then(|s| s.to_str())
    }

    pub fn vertical_path_opt(&self) -> Option<&str> {
        let p = self.vertical_path.trim();
        (!p.is_empty()).then_some(p)
    }
}

fn default_transition_duration() -> u32 {
    300
}

/// Una transición personalizada guardada en la lista del usuario (estilo OBS).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomTransition {
    pub id: u64,
    pub name: String,
    pub kind: TransitionKind,
    /// Duración en ms (para Fundido / Fundido a negro; ignorada en Corte y Stinger).
    #[serde(default = "default_transition_duration")]
    pub duration_ms: u32,
    /// Configuración del vídeo cuando `kind == TransitionKind::Stinger`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stinger: Option<StingerConfig>,
}

impl CustomTransition {
    pub fn new_stinger(name: impl Into<String>, path: impl Into<String>, transition_point_ms: u32) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            kind: TransitionKind::Stinger,
            duration_ms: 300,
            stinger: Some(StingerConfig { path: path.into(), transition_point_ms, ..StingerConfig::default() }),
        }
    }

    pub fn new_preset(name: impl Into<String>, kind: TransitionKind, duration_ms: u32) -> Self {
        let stinger = (kind == TransitionKind::Stinger).then(StingerConfig::default);
        Self { id: new_id(), name: name.into(), kind, duration_ms: duration_ms.clamp(50, 5000), stinger }
    }

    /// Convierte esta entrada en un [`TransitionSettings`] autocontenido para el motor.
    pub fn to_settings(&self) -> TransitionSettings {
        TransitionSettings {
            kind: self.kind,
            duration_ms: self.duration_ms.clamp(50, 5000),
            custom_id: Some(self.id),
            stinger: if self.kind == TransitionKind::Stinger {
                Some(self.stinger.clone().unwrap_or_default())
            } else {
                None
            },
        }
    }

    /// Resumen corto para listas y menús.
    pub fn detail(&self) -> String {
        match self.kind {
            TransitionKind::Cut => self.kind.label().to_string(),
            TransitionKind::Fade | TransitionKind::FadeToBlack => {
                format!("{} · {} ms", self.kind.label(), self.duration_ms)
            }
            TransitionKind::Stinger => {
                let stinger = self.stinger.as_ref();
                let point = stinger.map_or(500, |s| s.transition_point_ms);
                match stinger.and_then(StingerConfig::file_name) {
                    Some(file) => format!("Stinger · {file} · {point} ms"),
                    None => trf!("Stinger · sin archivo ({point} ms)", "Stinger · no file ({point} ms)"),
                }
            }
        }
    }
}

/// Transición específica asignada a una escena (sobrescribe la global al entrar en ella).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneTransition {
    Builtin { kind: TransitionKind, duration_ms: u32 },
    Custom(u64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransitionSettings {
    pub kind: TransitionKind,
    pub duration_ms: u32,
    /// Id de la transición personalizada activa en `Config::transitions`, si procede.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_id: Option<u64>,
    /// Parámetros del vídeo si `kind == TransitionKind::Stinger`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stinger: Option<StingerConfig>,
}

impl Default for TransitionSettings {
    fn default() -> Self {
        Self { kind: TransitionKind::Fade, duration_ms: 300, custom_id: None, stinger: None }
    }
}

pub const TRANSITION_DURATIONS: [u32; 6] = [150, 300, 500, 750, 1000, 1500];

impl TransitionSettings {
    /// Duración efectiva (cero para el corte; para Stinger la duración la marca el vídeo).
    pub fn duration(&self) -> std::time::Duration {
        match self.kind {
            TransitionKind::Cut | TransitionKind::Stinger => std::time::Duration::ZERO,
            _ => std::time::Duration::from_millis(self.duration_ms.clamp(50, 5000) as u64),
        }
    }

    pub fn active_stinger(&self) -> Option<&StingerConfig> {
        (self.kind == TransitionKind::Stinger).then_some(self.stinger.as_ref()?).filter(|s| !s.path.trim().is_empty())
    }
}

/// Resuelve la transición efectiva al cambiar hacia `scene`: usa su override si existe
/// y es válido, o `global` (actualizando la definición custom si `global.custom_id` existe).
pub fn resolve_scene_transition(
    scene: &Scene,
    global: &TransitionSettings,
    custom: &[CustomTransition],
) -> TransitionSettings {
    if let Some(override_t) = &scene.transition {
        match override_t {
            SceneTransition::Builtin { kind, duration_ms } => {
                return TransitionSettings {
                    kind: *kind,
                    duration_ms: (*duration_ms).clamp(50, 5000),
                    custom_id: None,
                    stinger: None,
                };
            }
            SceneTransition::Custom(id) => {
                if let Some(found) = custom.iter().find(|t| t.id == *id) {
                    return found.to_settings();
                }
            }
        }
    }
    if let Some(id) = global.custom_id
        && let Some(found) = custom.iter().find(|t| t.id == id)
    {
        return found.to_settings();
    }
    global.clone()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    pub encoder: EncoderKind,
    pub rate_control: RateControl,
    pub profile: H264Profile,
    pub video_bitrate_kbps: u32,
    pub keyframe_interval_sec: u32,
    pub audio_bitrate_kbps: u32,
    pub record_dir: String,
    pub record_quality: RecordQuality,
    pub record_codec: RecordCodec,
    /// Reintentar la conexión automáticamente si un destino se cae.
    pub auto_reconnect: bool,
    /// Reintentos de la conexión de Twitch Enhanced antes de pedir a Twitch
    /// otra configuración. Los demás destinos reintentan mientras dure el directo.
    pub max_reconnect_attempts: u32,
    /// Baja el bitrate de vídeo mientras algún destino está saturado y lo
    /// recupera poco a poco cuando la red se normaliza.
    pub dynamic_bitrate: bool,
}

impl Default for OutputSettings {
    fn default() -> Self {
        let record_dir = dirs::video_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .to_string_lossy()
            .to_string();
        Self {
            encoder: EncoderKind::H264Hardware,
            rate_control: RateControl::Cbr,
            profile: H264Profile::High,
            video_bitrate_kbps: 6000,
            keyframe_interval_sec: 2,
            audio_bitrate_kbps: 160,
            record_dir,
            record_quality: RecordQuality::High,
            record_codec: RecordCodec::Hevc,
            auto_reconnect: true,
            // ≈10 minutos de reintentos (ver `output::retry_delay`).
            max_reconnect_attempts: 60,
            dynamic_bitrate: true,
        }
    }
}

pub const AUDIO_BITRATES: [u32; 5] = [96, 128, 160, 192, 256];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub mic_enabled: bool,
    /// uniqueID del dispositivo; None = micrófono por defecto del sistema.
    pub mic_device: Option<String>,
    pub mic_volume: f32,
    pub mic_muted: bool,
    /// Filtro de graves y compresor en el micrófono (evitan los golpes de aire
    /// y que la voz sature al acercarse o subir el tono).
    pub voice_processing: bool,
    pub system_enabled: bool,
    pub system_volume: f32,
    pub system_muted: bool,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            mic_enabled: true,
            mic_device: None,
            mic_volume: 1.0,
            mic_muted: false,
            voice_processing: true,
            // Desactivado de serie: requiere el permiso de grabación de pantalla y
            // es mejor pedirlo cuando el usuario lo activa, no al primer arranque.
            system_enabled: false,
            system_volume: 1.0,
            system_muted: false,
        }
    }
}

/// Milisegundos desde la época UNIX (reloj de pared: sobrevive a reinicios de la app).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Tipografía de la cuenta atrás. Todas usan cifras de ancho fijo para que el
/// número no «baile» al cambiar cada segundo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownFont {
    #[default]
    System,
    Rounded,
    Serif,
    Mono,
}

impl CountdownFont {
    pub const ALL: [CountdownFont; 4] =
        [CountdownFont::System, CountdownFont::Rounded, CountdownFont::Serif, CountdownFont::Mono];
    pub fn label(self) -> &'static str {
        match self {
            CountdownFont::System => tr("Sistema", "System"),
            CountdownFont::Rounded => tr("Redondeada", "Rounded"),
            CountdownFont::Serif => "Serif",
            CountdownFont::Mono => tr("Monoespaciada", "Monospaced"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownWeight {
    Regular,
    Semibold,
    #[default]
    Bold,
    Black,
}

impl CountdownWeight {
    pub const ALL: [CountdownWeight; 4] =
        [CountdownWeight::Regular, CountdownWeight::Semibold, CountdownWeight::Bold, CountdownWeight::Black];
    pub fn label(self) -> &'static str {
        match self {
            CountdownWeight::Regular => tr("Normal", "Regular"),
            CountdownWeight::Semibold => tr("Seminegrita", "Semibold"),
            CountdownWeight::Bold => tr("Negrita", "Bold"),
            CountdownWeight::Black => tr("Extra negrita", "Black"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownFormat {
    /// H:MM:SS si queda al menos una hora; si no, MM:SS.
    #[default]
    Auto,
    HoursMinutesSeconds,
    MinutesSeconds,
    Seconds,
}

impl CountdownFormat {
    pub const ALL: [CountdownFormat; 4] = [
        CountdownFormat::Auto,
        CountdownFormat::HoursMinutesSeconds,
        CountdownFormat::MinutesSeconds,
        CountdownFormat::Seconds,
    ];
    pub fn label(self) -> &'static str {
        match self {
            CountdownFormat::Auto => tr("Automático", "Automatic"),
            CountdownFormat::HoursMinutesSeconds => "HH:MM:SS",
            CountdownFormat::MinutesSeconds => "MM:SS",
            CountdownFormat::Seconds => tr("Segundos", "Seconds"),
        }
    }

    pub fn format(self, secs: u64) -> String {
        let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
        match self {
            CountdownFormat::Auto if h > 0 => format!("{h}:{m:02}:{s:02}"),
            CountdownFormat::Auto => format!("{m:02}:{s:02}"),
            CountdownFormat::HoursMinutesSeconds => format!("{h:02}:{m:02}:{s:02}"),
            CountdownFormat::MinutesSeconds => format!("{:02}:{s:02}", secs / 60),
            CountdownFormat::Seconds => secs.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CountdownStyle {
    /// Tamaño de letra en píxeles de lienzo.
    pub size: f32,
    pub rgb: u32,
    pub font: CountdownFont,
    pub weight: CountdownWeight,
    pub format: CountdownFormat,
    /// Texto delante del tiempo, p. ej. «Empezamos en ».
    pub prefix: String,
    /// Texto al llegar a cero; vacío = se queda el tiempo a cero.
    pub end_text: String,
    /// Caja redondeada detrás del texto.
    pub background: bool,
    pub bg_rgb: u32,
    pub bg_opacity: f32,
    pub bg_radius: f32,
    pub bg_padding: f32,
}

impl Default for CountdownStyle {
    fn default() -> Self {
        Self {
            size: 120.0,
            rgb: 0xFFFFFF,
            font: CountdownFont::default(),
            weight: CountdownWeight::default(),
            format: CountdownFormat::default(),
            prefix: String::new(),
            end_text: String::new(),
            background: true,
            bg_rgb: 0x000000,
            bg_opacity: 0.6,
            bg_radius: 28.0,
            bg_padding: 36.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountdownState {
    /// Parada: muestra la duración completa.
    #[default]
    Stopped,
    /// En marcha: llega a cero en este instante (ms UNIX).
    Running { ends_at_ms: u64 },
    Paused { remaining_ms: u64 },
}

/// Mayor duración admitida: 99:59:59.
pub const COUNTDOWN_MAX_SECS: u64 = 99 * 3600 + 59 * 60 + 59;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Countdown {
    pub duration_secs: u64,
    pub state: CountdownState,
    pub style: CountdownStyle,
    /// Se pone en marcha al pasar a verse (mostrarla o cambiar a su escena).
    pub auto_start: bool,
    /// Vuelve a la duración completa al pasar a verse.
    pub auto_reset: bool,
}

impl Default for Countdown {
    fn default() -> Self {
        Self {
            duration_secs: 5 * 60,
            state: CountdownState::Stopped,
            style: CountdownStyle::default(),
            auto_start: true,
            auto_reset: true,
        }
    }
}

impl Countdown {
    pub fn remaining_ms(&self, now: u64) -> u64 {
        match self.state {
            CountdownState::Stopped => self.duration_secs.saturating_mul(1000),
            CountdownState::Running { ends_at_ms } => ends_at_ms.saturating_sub(now),
            CountdownState::Paused { remaining_ms } => remaining_ms,
        }
    }

    /// Segundos a mostrar: se redondea hacia arriba, así el cero sólo aparece al terminar.
    pub fn remaining_secs(&self, now: u64) -> u64 {
        self.remaining_ms(now).div_ceil(1000)
    }

    pub fn is_running(&self, now: u64) -> bool {
        matches!(self.state, CountdownState::Running { .. }) && self.remaining_ms(now) > 0
    }

    pub fn is_finished(&self, now: u64) -> bool {
        !matches!(self.state, CountdownState::Stopped) && self.remaining_ms(now) == 0
    }

    /// Arranca o reanuda. Si ya había terminado, vuelve a empezar desde la duración completa.
    pub fn start(&mut self, now: u64) {
        let remaining = match self.state {
            CountdownState::Running { .. } if self.is_running(now) => return,
            CountdownState::Paused { remaining_ms } if remaining_ms > 0 => remaining_ms,
            _ => self.duration_secs.saturating_mul(1000),
        };
        self.state = CountdownState::Running { ends_at_ms: now.saturating_add(remaining) };
    }

    pub fn pause(&mut self, now: u64) {
        if self.is_running(now) {
            self.state = CountdownState::Paused { remaining_ms: self.remaining_ms(now) };
        }
    }

    pub fn toggle(&mut self, now: u64) {
        if self.is_running(now) { self.pause(now) } else { self.start(now) }
    }

    pub fn reset(&mut self) {
        self.state = CountdownState::Stopped;
    }

    /// Lo que hace al pasar a verse, según `auto_reset` y `auto_start`.
    pub fn on_shown(&mut self, now: u64) {
        if self.auto_reset {
            self.reset();
        }
        if self.auto_start {
            self.start(now);
        }
    }

    /// Sólo el tiempo, sin prefijo ni texto final.
    pub fn clock_text(&self, now: u64) -> String {
        self.style.format.format(self.remaining_secs(now))
    }

    /// El prefijo (si lo hay) y el tiempo, separados por un espacio.
    fn with_prefix(&self, clock: String) -> String {
        match self.style.prefix.trim_end() {
            "" => clock,
            prefix => format!("{prefix} {clock}"),
        }
    }

    /// Lo que se ve en pantalla en el instante `now`.
    pub fn display_text(&self, now: u64) -> String {
        if self.is_finished(now) && !self.style.end_text.trim().is_empty() {
            return self.style.end_text.clone();
        }
        self.with_prefix(self.clock_text(now))
    }

    /// Textos que determinan el tamaño de la caja: la duración completa y el texto final.
    pub fn layout_texts(&self) -> Vec<String> {
        let mut texts = vec![self.with_prefix(self.style.format.format(self.duration_secs))];
        if !self.style.end_text.trim().is_empty() {
            texts.push(self.style.end_text.clone());
        }
        texts
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SourceKind {
    Display {
        display_id: u32,
        show_cursor: bool,
        /// UUID de la pantalla. El id cambia si se apaga y vuelve (un monitor que
        /// se suspende, otro cable): con el UUID se vuelve a encontrar.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uuid: Option<String>,
    },
    Window { window_id: u32, title: String },
    Camera { device_id: String },
    Image { path: String },
    /// Archivo de vídeo; su audio entra en la mezcla salvo que esté silenciado.
    Video {
        path: String,
        #[serde(default = "yes")]
        looping: bool,
        #[serde(default)]
        muted: bool,
    },
    Color { rgb: u32 },
    Text { text: String, size: f32, rgb: u32 },
    Countdown(Countdown),
    /// «Chat individual»: el mensaje elegido en el panel de chat para mostrarlo en el directo.
    Chat(ChatOverlayStyle),
    /// «Chat»: los últimos mensajes de las plataformas elegidas.
    ChatFeed(ChatFeed),
    /// Página web (overlays, alertas). Sólo se carga mientras se ve.
    Browser(BrowserSource),
    /// Suscripciones y regalos de Twitch: sólo salen en la emisión de Twitch.
    TwitchAlerts(TwitchAlertStyle),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserSource {
    /// URL http(s) o ruta de un archivo HTML local.
    pub url: String,
    /// Tamaño de la página en píxeles CSS.
    pub width: u32,
    pub height: u32,
    /// Fotogramas por segundo a los que se captura la página.
    pub fps: u32,
    /// Espacia las instantáneas de páginas estáticas (opcional por la latencia).
    pub adaptive_fps: bool,
    /// CSS que se inyecta en la página (fondo transparente por defecto).
    pub css: String,
}

pub const BROWSER_DEFAULT_CSS: &str = "body { background-color: rgba(0, 0, 0, 0); margin: 0 auto; overflow: hidden; }";
pub const BROWSER_FPS: [u32; 5] = [10, 15, 24, 30, 60];

impl Default for BrowserSource {
    fn default() -> Self {
        Self { url: String::new(), width: 1920, height: 1080, fps: 30, adaptive_fps: false, css: BROWSER_DEFAULT_CSS.into() }
    }
}

impl BrowserSource {
    /// URL lista para cargar: añade `https://` si falta y acepta rutas locales.
    pub fn resolved_url(&self) -> Option<String> {
        let url = self.url.trim();
        if url.is_empty() {
            return None;
        }
        if url.starts_with('/') || url.starts_with('~') {
            let path = if let Some(rest) = url.strip_prefix("~/") {
                dirs::home_dir()?.join(rest).to_string_lossy().to_string()
            } else {
                url.to_string()
            };
            return Some(format!("file://{path}"));
        }
        if url.contains("://") || url.starts_with("about:") || url.starts_with("data:") {
            return Some(url.to_string());
        }
        Some(format!("https://{url}"))
    }
}

/// Forma de la máscara de una fuente.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mask {
    #[default]
    None,
    Rounded,
    Circle,
}

impl Mask {
    pub const ALL: [Mask; 3] = [Mask::None, Mask::Rounded, Mask::Circle];

    pub fn label(self) -> &'static str {
        match self {
            Mask::None => tr("Rectangular", "Rectangle"),
            Mask::Rounded => tr("Esquinas redondeadas", "Rounded corners"),
            Mask::Circle => tr("Círculo", "Circle"),
        }
    }
}

/// Efectos de las fuentes con imagen: quitar el fondo (cámara), máscara,
/// borde y sombra. Se aplican en la GPU al componer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    /// Recorta a la persona con Vision (sin croma).
    pub remove_background: bool,
    /// Recorte más ligero: la mitad de CPU a cambio de bordes algo peores.
    pub fast_cutout: bool,
    pub mask: Mask,
    /// Radio de las esquinas redondeadas, en píxeles de lienzo.
    pub radius: f32,
    /// Grosor del borde en píxeles de lienzo (0 = sin borde).
    pub border_width: f32,
    pub border_rgb: u32,
    pub shadow: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            remove_background: false,
            fast_cutout: false,
            mask: Mask::None,
            radius: 32.0,
            border_width: 0.0,
            border_rgb: 0xFFFFFF,
            shadow: false,
        }
    }
}

impl Effects {
    pub fn is_default(&self) -> bool {
        *self == Effects::default()
    }

}

/// Posición, tamaño, recorte y visibilidad de una fuente en un lienzo.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub crop: Crop,
    #[serde(default = "yes")]
    pub visible: bool,
}

impl Layout {
    /// Lleva una caja del lienzo `from` al lienzo `to` encajando el primero
    /// entero en el segundo (centrado, sin deformar).
    pub fn mapped(&self, from: (u32, u32), to: (u32, u32)) -> Layout {
        let (fw, fh) = (from.0.max(1) as f32, from.1.max(1) as f32);
        let ((ox, oy, _, _), scale) = contain((0.0, 0.0, to.0 as f32, to.1 as f32), (fw, fh));
        Layout {
            x: (ox + self.x * scale).round(),
            y: (oy + self.y * scale).round(),
            w: (self.w * scale).round().max(1.0),
            h: (self.h * scale).round().max(1.0),
            ..*self
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatOverlayStyle {
    /// Tamaño de letra del mensaje en píxeles de lienzo (el nombre va algo menor).
    pub size: f32,
}

impl ChatOverlayStyle {
    const SIZE: f32 = 40.0;
    /// Tamaño por defecto anterior. No se puede cambiar desde la interfaz, así
    /// que una fuente guardada con él se pasa al actual.
    const OLD_SIZE: f32 = 34.0;
}

impl Default for ChatOverlayStyle {
    fn default() -> Self {
        Self { size: ChatOverlayStyle::SIZE }
    }
}

/// Qué chats muestra una fuente «Chat».
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatPlatforms {
    #[default]
    Both,
    Twitch,
    YouTube,
}

impl ChatPlatforms {
    pub const ALL: [ChatPlatforms; 3] = [ChatPlatforms::Both, ChatPlatforms::Twitch, ChatPlatforms::YouTube];

    pub fn label(self) -> &'static str {
        match self {
            ChatPlatforms::Both => tr("Ambos", "Both"),
            ChatPlatforms::Twitch => "Twitch",
            ChatPlatforms::YouTube => "YouTube",
        }
    }

    pub fn includes(self, platform: Platform) -> bool {
        match self {
            ChatPlatforms::Both => true,
            ChatPlatforms::Twitch => platform == Platform::Twitch,
            ChatPlatforms::YouTube => platform == Platform::YouTube,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatBackground {
    None,
    /// Una caja por mensaje.
    #[default]
    Bubbles,
    /// Una sola caja del tamaño de la fuente.
    Panel,
}

impl ChatBackground {
    pub const ALL: [ChatBackground; 3] = [ChatBackground::Bubbles, ChatBackground::Panel, ChatBackground::None];

    pub fn label(self) -> &'static str {
        match self {
            ChatBackground::None => tr("Sin fondo", "No background"),
            ChatBackground::Bubbles => tr("Burbujas", "Bubbles"),
            ChatBackground::Panel => "Panel",
        }
    }
}

/// Fuente «Chat». Las medidas van en píxeles de lienzo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatFeed {
    pub platforms: ChatPlatforms,
    /// Tamaño de letra.
    pub size: f32,
    pub font: CountdownFont,
    pub rgb: u32,
    /// Color de los nombres; sin él, el de cada autor.
    pub name_rgb: Option<u32>,
    /// Logo de la plataforma delante de cada mensaje.
    pub logos: bool,
    /// Sombra del texto, para que se lea sin fondo.
    pub shadow: bool,
    pub background: ChatBackground,
    pub bg_rgb: u32,
    pub bg_opacity: f32,
    pub bg_radius: f32,
    /// Separación entre mensajes.
    pub gap: f32,
}

impl Default for ChatFeed {
    fn default() -> Self {
        Self {
            platforms: ChatPlatforms::default(),
            size: 28.0,
            font: CountdownFont::default(),
            rgb: 0xFFFFFF,
            name_rgb: None,
            logos: true,
            shadow: false,
            background: ChatBackground::default(),
            bg_rgb: 0x101116,
            bg_opacity: 0.8,
            bg_radius: 14.0,
            gap: 8.0,
        }
    }
}

/// Lo que cambia un estilo respecto al de por defecto.
pub type ChatPreset = fn(ChatFeed) -> ChatFeed;

impl ChatFeed {
    /// Estilos listos para usar, con su nombre.
    pub const PRESETS: [(&'static str, ChatPreset); 4] = [
        ("Burbujas", |base| base),
        ("Panel", |base| ChatFeed { background: ChatBackground::Panel, bg_opacity: 0.65, bg_radius: 20.0, gap: 10.0, ..base }),
        ("Transparente", |base| ChatFeed { background: ChatBackground::None, shadow: true, gap: 4.0, ..base }),
        ("Claro", |base| ChatFeed {
            rgb: 0x1B1C22,
            name_rgb: Some(0x6D28D9),
            bg_rgb: 0xFFFFFF,
            bg_opacity: 0.94,
            bg_radius: 18.0,
            ..base
        }),
    ];

    /// La fuente con un estilo de `PRESETS`. Conserva las plataformas, el tamaño
    /// de letra y los logos.
    pub fn with_preset(&self, preset: ChatPreset) -> ChatFeed {
        preset(ChatFeed { platforms: self.platforms, size: self.size, logos: self.logos, ..ChatFeed::default() })
    }
}

/// Mensaje para las fuentes «Chat». Es estado de la sesión: no se guarda.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub platform: Platform,
    pub content: std::sync::Arc<ChatHighlight>,
}

/// Mensaje del chat que se está mostrando en el directo. Es estado de la
/// sesión: no se guarda ni entra en deshacer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatHighlight {
    /// Identifica el mensaje: si sólo cambia lo demás (llega el avatar), no
    /// vuelve a animarse.
    pub key: u64,
    pub name: String,
    pub color: u32,
    /// Super Chat: su color de fondo; todo el texto va entonces en `color`.
    pub background: Option<u32>,
    pub text: String,
    /// Foto del autor (los bytes del archivo).
    pub avatar: Option<std::sync::Arc<[u8]>>,
    /// Emojis con imagen: qué parte de `text` sustituyen (en bytes) y su archivo.
    pub emotes: Vec<(std::ops::Range<usize>, std::sync::Arc<Vec<u8>>)>,
}

/// De qué avisa una alerta de Twitch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TwitchAlertEvent {
    #[default]
    Subscription,
    /// Renueva su suscripción.
    Resubscription,
    /// Regala una o varias suscripciones.
    Gift,
}

/// Fuente «Alertas de Twitch»: las suscripciones y los regalos, sólo en la
/// emisión de Twitch. Las medidas van en píxeles de lienzo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwitchAlertStyle {
    /// Tamaño de letra del nombre (el resto va en proporción).
    pub size: f32,
    pub font: CountdownFont,
    pub rgb: u32,
    pub bg_rgb: u32,
    pub bg_opacity: f32,
    /// Lo que se queda cada alerta a la vista.
    pub duration_secs: u32,
    /// El mensaje que escribe quien se suscribe.
    pub message: bool,
    pub subscriptions: bool,
    pub resubscriptions: bool,
    pub gifts: bool,
}

impl Default for TwitchAlertStyle {
    fn default() -> Self {
        Self {
            size: 40.0,
            font: CountdownFont::default(),
            rgb: 0xFFFFFF,
            bg_rgb: 0x9146FF,
            bg_opacity: 1.0,
            duration_secs: 8,
            message: true,
            subscriptions: true,
            resubscriptions: true,
            gifts: true,
        }
    }
}

impl TwitchAlertStyle {
    pub const DURATION_SECS: std::ops::RangeInclusive<u32> = 2..=60;

    pub fn shows(&self, event: TwitchAlertEvent) -> bool {
        match event {
            TwitchAlertEvent::Subscription => self.subscriptions,
            TwitchAlertEvent::Resubscription => self.resubscriptions,
            TwitchAlertEvent::Gift => self.gifts,
        }
    }
}

/// Alerta de Twitch que se está mostrando. Es estado de la sesión: no se guarda.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TwitchAlert {
    /// Identifica la alerta: si sólo cambia lo demás (llega el avatar), no
    /// vuelve a animarse.
    pub key: u64,
    pub event: TwitchAlertEvent,
    pub name: String,
    /// El del autor en el chat: su círculo, si no hay foto.
    pub color: u32,
    /// «Suscripción de nivel 1 · 5 meses», «Regala 5 suscripciones»…
    pub title: String,
    /// Lo que ha escrito (puede estar vacío).
    pub text: String,
    pub avatar: Option<std::sync::Arc<[u8]>>,
    /// Emojis con imagen: qué parte de `text` sustituyen (en bytes) y su archivo.
    pub emotes: Vec<(std::ops::Range<usize>, std::sync::Arc<Vec<u8>>)>,
    /// Prueba desde el editor de la fuente: se ve en el preview, pero no se emite.
    pub test: bool,
}

impl SourceKind {
    /// Sólo sale en la emisión de Twitch (y en el preview, marcada).
    pub fn twitch_only(&self) -> bool {
        matches!(self, SourceKind::TwitchAlerts(_))
    }

    /// Las fuentes con contenido propio admiten recorte. El color sólido no tiene
    /// imagen y la cuenta atrás cambia de tamaño según el texto que muestra.
    pub fn supports_crop(&self) -> bool {
        !matches!(
            self,
            SourceKind::Color { .. }
                | SourceKind::Countdown(_)
                | SourceKind::Chat(_)
                | SourceKind::ChatFeed(_)
                | SourceKind::TwitchAlerts(_)
        )
    }

    /// Fuentes con imagen propia: admiten máscara, borde y sombra.
    pub fn supports_effects(&self) -> bool {
        matches!(
            self,
            SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Image { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_)
        )
    }

    /// Quitar el fondo sólo tiene sentido con una persona delante de la cámara.
    pub fn supports_background_removal(&self) -> bool {
        matches!(self, SourceKind::Camera { .. } | SourceKind::Video { .. })
    }

    pub fn type_label(&self) -> &'static str {
        match self {
            SourceKind::Display { .. } => tr("Pantalla", "Screen"),
            SourceKind::Window { .. } => tr("Ventana", "Window"),
            SourceKind::Camera { .. } => tr("Cámara", "Camera"),
            SourceKind::Image { .. } => tr("Imagen", "Image"),
            SourceKind::Video { .. } => tr("Vídeo", "Video"),
            SourceKind::Color { .. } => "Color",
            SourceKind::Text { .. } => tr("Texto", "Text"),
            SourceKind::Countdown(_) => tr("Cuenta atrás", "Countdown"),
            SourceKind::Chat(_) => tr("Chat individual", "Chat message"),
            SourceKind::ChatFeed(_) => "Chat",
            SourceKind::Browser(_) => tr("Navegador", "Browser"),
            SourceKind::TwitchAlerts(_) => tr("Alertas de Twitch", "Twitch alerts"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub id: u64,
    pub name: String,
    pub kind: SourceKind,
    pub visible: bool,
    pub locked: bool,
    /// Rectángulo en coordenadas del lienzo principal (origen arriba-izquierda).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default = "one")]
    pub opacity: f32,
    #[serde(default)]
    pub crop: Crop,
    /// Disposición en el lienzo vertical (`None` hasta que se activa).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertical: Option<Layout>,
    #[serde(default, skip_serializing_if = "Effects::is_default")]
    pub effects: Effects,
}

fn one() -> f32 {
    1.0
}

/// Caja por defecto del mensaje del chat en un lienzo de `cw`×`ch`. En
/// horizontal, la mitad del ancho abajo a la izquierda (el mensaje crece hacia
/// arriba desde el borde inferior); en vertical, centrada (y el compositor
/// centra en ella la tarjeta).
fn chat_rect(cw: f32, ch: f32) -> Rect {
    if ch > cw {
        let (w, h) = ((cw * 0.9).round(), (ch * 0.4).round());
        (((cw - w) / 2.0).round(), ((ch - h) / 2.0).round(), w, h)
    } else {
        let (w, h) = ((cw * 0.5).round(), (ch * 0.42).round());
        ((cw * 0.03).round(), (ch - h - ch * 0.06).round(), w, h)
    }
}

/// Caja por defecto de la fuente «Chat»: en horizontal, una columna arriba a la
/// derecha (encima de donde se pone la cámara); en vertical, sobre la zona que
/// tapan los botones de cada plataforma.
fn chat_feed_rect(cw: f32, ch: f32) -> Rect {
    if ch > cw {
        ((cw * 0.05).round(), (ch * 0.5).round(), (cw * 0.72).round(), (ch * 0.28).round())
    } else {
        let w = (cw * 0.28).round();
        (cw - w - 32.0, 32.0, w, (ch * 0.6).round())
    }
}

/// Caja por defecto de la fuente «Alertas de Twitch»: arriba, centrada.
fn twitch_alerts_rect(cw: f32, ch: f32) -> Rect {
    let (w, h) = if ch > cw { ((cw * 0.9).round(), (ch * 0.2).round()) } else { ((cw * 0.42).round(), (ch * 0.3).round()) };
    (((cw - w) / 2.0).round(), (ch * 0.06).round(), w, h)
}

/// La caja que se le daba antes en cualquier lienzo: un tercio del ancho, abajo
/// a la izquierda.
fn old_chat_rect(cw: f32, ch: f32) -> Rect {
    let (w, h) = ((cw * 0.34).round(), (ch * 0.42).round());
    ((cw * 0.03).round(), (ch - h - ch * 0.06).round(), w, h)
}

fn yes() -> bool {
    true
}

/// Rectángulo (x, y, ancho, alto) en coordenadas de lienzo.
pub type Rect = (f32, f32, f32, f32);

/// Píxeles que siempre quedan visibles por eje, por mucho que se recorte.
pub const MIN_VISIBLE: f32 = 8.0;

/// Recorte en píxeles de la imagen original de la fuente (antes de escalarla).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// "Contain": rectángulo y escala (lienzo / original) con que `content` cabe
/// centrado dentro de `rect` sin deformarse.
pub fn contain(rect: Rect, content: (f32, f32)) -> (Rect, f32) {
    let (x, y, w, h) = rect;
    let scale = (w / content.0.max(1.0)).min(h / content.1.max(1.0));
    let (cw, ch) = (content.0 * scale, content.1 * scale);
    ((x + (w - cw) / 2.0, y + (h - ch) / 2.0, cw, ch), scale)
}

impl Crop {
    pub fn is_empty(&self) -> bool {
        *self == Crop::default()
    }

    /// Recorte válido para una imagen de tamaño `native`: valores enteros, no
    /// negativos y dejando al menos `MIN_VISIBLE` píxeles por eje.
    pub fn clamped(self, native: (f32, f32)) -> Self {
        let axis = |a: f32, b: f32, size: f32| {
            let room = (size - MIN_VISIBLE.min(size)).max(0.0);
            let a = a.round().clamp(0.0, room);
            (a, b.round().clamp(0.0, room - a))
        };
        let (left, right) = axis(self.left, self.right, native.0);
        let (top, bottom) = axis(self.top, self.bottom, native.1);
        Self { left, top, right, bottom }
    }

    /// Tamaño de la parte visible de una imagen de tamaño `native`.
    pub fn visible(&self, native: (f32, f32)) -> (f32, f32) {
        let c = self.clamped(native);
        (native.0 - c.left - c.right, native.1 - c.top - c.bottom)
    }

    /// Región visible normalizada (u0, v0, u1, v1) para muestrear la textura.
    pub fn uv(&self, native: (f32, f32)) -> [f32; 4] {
        let c = self.clamped(native);
        let (w, h) = (native.0.max(1.0), native.1.max(1.0));
        [c.left / w, c.top / h, 1.0 - c.right / w, 1.0 - c.bottom / h]
    }

    /// Caja que corresponde a pasar de este recorte a `to` sin cambiar la escala
    /// ni la posición en el lienzo de lo que ya se veía.
    pub fn recrop_rect(&self, to: Crop, rect: Rect, native: (f32, f32)) -> Rect {
        let from = self.clamped(native);
        let to = to.clamped(native);
        let ((x, y, _, _), scale) = contain(rect, from.visible(native));
        let (vw, vh) = to.visible(native);
        (
            (x + (to.left - from.left) * scale).round(),
            (y + (to.top - from.top) * scale).round(),
            (vw * scale).round().max(1.0),
            (vh * scale).round().max(1.0),
        )
    }
}

impl Source {
    /// Disposición en `canvas`. Sin disposición vertical propia se usa la principal.
    pub fn layout(&self, canvas: Canvas) -> Layout {
        let main = Layout { x: self.x, y: self.y, w: self.w, h: self.h, crop: self.crop, visible: self.visible };
        match canvas {
            Canvas::Main => main,
            Canvas::Vertical => self.vertical.unwrap_or(main),
        }
    }

    pub fn set_layout(&mut self, canvas: Canvas, layout: Layout) {
        match canvas {
            Canvas::Main => {
                (self.x, self.y, self.w, self.h) = (layout.x, layout.y, layout.w, layout.h);
                self.crop = layout.crop;
                self.visible = layout.visible;
            }
            Canvas::Vertical => self.vertical = Some(layout),
        }
    }

    pub fn set_geometry(&mut self, canvas: Canvas, rect: Rect, crop: Crop) -> bool {
        let mut layout = self.layout(canvas);
        if (layout.x, layout.y, layout.w, layout.h) == rect && layout.crop == crop {
            return false;
        }
        (layout.x, layout.y, layout.w, layout.h) = rect;
        layout.crop = crop;
        self.set_layout(canvas, layout);
        true
    }

    /// Copia de la fuente tal como está en `canvas`: los campos de posición,
    /// recorte y visibilidad pasan a ser los de ese lienzo.
    pub fn view(&self, canvas: Canvas) -> Source {
        let mut view = self.clone();
        if canvas != Canvas::Main {
            view.set_layout(Canvas::Main, self.layout(canvas));
        }
        view
    }

    /// Guarda una vista editada (ver [`Source::view`]) en la fuente.
    pub fn apply_view(&mut self, canvas: Canvas, view: Source) {
        match canvas {
            Canvas::Main => *self = view,
            Canvas::Vertical => {
                let main = self.layout(Canvas::Main);
                let layout = view.layout(Canvas::Main);
                *self = view;
                self.set_layout(Canvas::Main, main);
                self.vertical = Some(layout);
            }
        }
    }

    pub fn rect(&self) -> Rect {
        (self.x, self.y, self.w, self.h)
    }

    pub fn set_rect(&mut self, rect: Rect) {
        (self.x, self.y, self.w, self.h) = rect;
    }

    /// Aplica un recorte manteniendo en su sitio y a su escala lo que ya se veía.
    /// Pone al día la pantalla de una captura con las conectadas (`(id, uuid)`):
    /// con UUID, el id que tiene ahora; sin él, el UUID de la que tiene su id.
    /// Devuelve si ha cambiado algo.
    pub fn sync_display(&mut self, displays: &[(u32, String)]) -> bool {
        let SourceKind::Display { display_id, uuid, .. } = &mut self.kind else { return false };
        match uuid {
            Some(known) => match displays.iter().find(|(_, u)| u.eq_ignore_ascii_case(known)) {
                Some((id, _)) if id != display_id => {
                    *display_id = *id;
                    true
                }
                _ => false,
            },
            None => match displays.iter().find(|(id, u)| id == display_id && !u.is_empty()) {
                Some((_, u)) => {
                    *uuid = Some(u.clone());
                    true
                }
                None => false,
            },
        }
    }

    /// Sin tamaño original conocido sólo se guarda el recorte.
    pub fn set_crop(&mut self, crop: Crop, native: Option<(f32, f32)>) {
        match native {
            Some(native) => {
                let rect = self.crop.recrop_rect(crop, self.rect(), native);
                self.set_rect(rect);
                self.crop = crop.clamped(native);
            }
            None => {
                self.crop = Crop {
                    left: crop.left.round().max(0.0),
                    top: crop.top.round().max(0.0),
                    right: crop.right.round().max(0.0),
                    bottom: crop.bottom.round().max(0.0),
                };
            }
        }
    }

    pub fn new(name: impl Into<String>, kind: SourceKind, canvas: (u32, u32)) -> Self {
        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
        let (x, y, w, h) = match &kind {
            SourceKind::Camera { .. } => {
                let w = (cw * 0.28).round();
                let h = (w * 9.0 / 16.0).round();
                (cw - w - 32.0, ch - h - 32.0, w, h)
            }
            SourceKind::Text { size, text, .. } => {
                (48.0, 48.0, (text.chars().count() as f32 * size * 0.6).max(64.0), size * 1.3)
            }
            SourceKind::Countdown(countdown) => {
                // Estimación; la UI la sustituye por la medida real del texto.
                let style = &countdown.style;
                let pad = if style.background { style.bg_padding.max(0.0) * 2.0 } else { 0.0 };
                let chars = countdown.layout_texts().iter().map(|t| t.chars().count()).max().unwrap_or(5);
                let (w, h) = ((chars as f32 * style.size * 0.62).max(64.0) + pad, style.size * 1.25 + pad);
                (((cw - w) / 2.0).round(), ((ch - h) / 2.0).round(), w.round(), h.round())
            }
            SourceKind::Chat(_) => chat_rect(cw, ch),
            SourceKind::ChatFeed(_) => chat_feed_rect(cw, ch),
            SourceKind::TwitchAlerts(_) => twitch_alerts_rect(cw, ch),
            _ => (0.0, 0.0, cw, ch),
        };
        Self {
            id: new_id(),
            name: name.into(),
            kind,
            visible: true,
            locked: false,
            x,
            y,
            w,
            h,
            opacity: 1.0,
            crop: Crop::default(),
            vertical: None,
            effects: Effects::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: u64,
    pub name: String,
    /// Orden de pintado: el primero queda al fondo.
    pub sources: Vec<Source>,
    /// Transición específica al cambiar a esta escena (`None` = transición global).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<SceneTransition>,
}

impl Scene {
    pub fn new(name: impl Into<String>) -> Self {
        Self { id: new_id(), name: name.into(), sources: Vec::new(), transition: None }
    }

    /// Pone la fuente `id` en el sitio de `onto`: delante de ella si venía de
    /// detrás y detrás si venía de delante. Devuelve si se ha movido.
    pub fn move_source(&mut self, id: u64, onto: u64) -> bool {
        let find = |id| self.sources.iter().position(|s| s.id == id);
        let (Some(from), Some(to)) = (find(id), find(onto)) else { return false };
        if from == to {
            return false;
        }
        let source = self.sources.remove(from);
        self.sources.insert(to, source);
        true
    }

    /// La escena tal como se ve en `canvas` (ver [`Source::view`]).
    pub fn for_canvas(&self, canvas: Canvas) -> Scene {
        match canvas {
            Canvas::Main => self.clone(),
            Canvas::Vertical => Scene {
                id: self.id,
                name: self.name.clone(),
                sources: self.sources.iter().map(|s| s.view(canvas)).collect(),
                transition: self.transition.clone(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub video: VideoSettings,
    /// Lienzo vertical simultáneo (TikTok, Instagram, Shorts).
    pub vertical: VerticalSettings,
    pub transition: TransitionSettings,
    /// Lista de transiciones personalizadas (Stingers y presets propios, estilo OBS).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<CustomTransition>,
    pub output: OutputSettings,
    pub audio: AudioSettings,
    pub destinations: Vec<Destination>,
    /// Grupos de destinos (p. ej. «Personal», «CODES») para alternar varios canales con un clic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destination_groups: Vec<DestinationGroup>,
    pub scenes: Vec<Scene>,
    pub active_scene: u64,
    pub ui: UiSettings,
    /// Cuenta de Twitch activa conectada con «Conectar con Twitch».
    pub twitch: Option<TwitchAccount>,
    /// Cuentas de Twitch guardadas para alternar entre canales con un clic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub twitch_accounts: Vec<TwitchAccount>,
    /// Canal de YouTube activo conectado con «Conectar con YouTube».
    pub youtube: Option<YouTubeAccount>,
    /// Canales de YouTube guardados para alternar entre cuentas con un clic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub youtube_accounts: Vec<YouTubeAccount>,
    /// Cliente OAuth de Google con el que se inicia sesión en YouTube.
    pub youtube_client: YouTubeClient,
    /// Botones extra del ratón asignados en Ajustes → Ratón. Funcionan aunque
    /// la app esté en segundo plano (con el permiso de Accesibilidad).
    pub mouse_buttons: Vec<MouseBinding>,
    /// Los avisos de macOS no salen en las capturas de pantalla ni en el audio
    /// del sistema (Ajustes → General). Activado por defecto.
    pub hide_notifications: bool,
    /// Buscar versiones nuevas al abrir la app y cada pocas horas (Ajustes →
    /// General). Activado por defecto; sólo se instalan al pedirlo.
    pub check_updates: bool,
    /// Última versión de Midulive que abrió este perfil. Al abrirlo una más
    /// nueva, enseña las novedades de las que hay en medio.
    #[serde(default = "version_before_whats_new")]
    pub last_version: String,
}

/// Un perfil guardado sin `last_version` viene de una versión que todavía no
/// lo anotaba: la 0.4.0 o una anterior.
fn version_before_whats_new() -> String {
    "0.4.0".into()
}

/// Un botón extra del ratón y lo que hace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseBinding {
    /// `buttonNumber` de macOS: 2 es la rueda, 3 y 4 los laterales.
    pub button: i64,
    pub action: MouseAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseAction {
    NextScene,
    PreviousScene,
    /// La escena que estaba en pantalla antes de la actual: pulsando otra vez, se alterna.
    LastScene,
    /// Una escena concreta, por su id.
    Scene(u64),
    ToggleMic,
    ToggleSystemAudio,
    /// Inicia o pausa las cuentas atrás de la escena activa.
    ToggleCountdowns,
    ClearChatHighlight,
}

/// Cliente OAuth «App de escritorio» de Google Cloud, pegado en Ajustes → Emisión.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YouTubeClient {
    pub id: String,
    pub secret: String,
}

/// Sesión de YouTube (OAuth de Google). Se guarda con permisos 600, como el resto.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct YouTubeAccount {
    pub channel_id: String,
    pub title: String,
    pub access_token: String,
    pub refresh_token: String,
}

impl YouTubeAccount {
    /// Página de YouTube Studio donde se prepara el directo de este canal.
    pub fn live_page(&self) -> Option<String> {
        let id = self.channel_id.trim();
        (!id.is_empty()).then(|| format!("https://studio.youtube.com/channel/{id}/livestreaming"))
    }
}

/// Grupo (preset) de destinos: permite alternar con un clic entre perfiles de canales
/// (por ejemplo «Personal» y «CODES»), encendiendo sus destinos y apagando los demás.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationGroup {
    pub id: u64,
    pub name: String,
    /// IDs de los destinos que quedan activos al aplicar este grupo.
    #[serde(default)]
    pub destination_ids: Vec<u64>,
    /// Cuenta de Twitch asociada al grupo (si había una conectada al guardarlo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twitch_user_id: Option<String>,
    /// Canal de YouTube asociado al grupo (si había uno conectado al guardarlo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_channel_id: Option<String>,
}

/// Resultado de aplicar un [`DestinationGroup`] sobre la configuración.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppliedGroup {
    pub needs_vertical: bool,
    pub twitch_user_id: Option<String>,
    pub youtube_channel_id: Option<String>,
}

/// Sesión de Twitch (OAuth, flujo de código de dispositivo). Se guarda con el
/// resto de la configuración, que ya tiene permisos 600.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TwitchAccount {
    pub user_id: String,
    pub login: String,
    pub display_name: String,
    pub access_token: String,
    pub refresh_token: String,
}

/// Preferencias de la ventana que se recuerdan entre sesiones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// Anchos (px) de las columnas del panel inferior, de izquierda a derecha.
    /// Vacío: los anchos por defecto.
    pub dock_columns: Vec<f32>,
    /// Altura (px) del panel inferior, sin la barra de estado. 0: la de por defecto.
    pub dock_height: f32,
    /// Panel lateral de Twitch (chat e información del stream) visible.
    pub twitch_panel: bool,
    /// Pasos del 10 % que se ha agrandado (o reducido) la letra del chat.
    pub chat_zoom: i32,
    /// Insignias de Twitch (suscriptor, moderador…) junto a cada mensaje del chat.
    pub twitch_badges: bool,
    /// Lienzos ocultos en el preview cuando hay lienzo vertical (siempre se ve alguno).
    pub hidden_canvases: Vec<Canvas>,
    /// Idioma de la interfaz.
    pub language: crate::i18n::Language,
}

impl Default for Config {
    fn default() -> Self {
        let scene = Scene::new(tr("Escena", "Scene"));
        let active_scene = scene.id;
        Self {
            video: VideoSettings::default(),
            vertical: VerticalSettings::default(),
            transition: TransitionSettings::default(),
            transitions: Vec::new(),
            output: OutputSettings::default(),
            audio: AudioSettings::default(),
            destinations: Platform::ALL
                .iter()
                .filter(|p| **p != Platform::Custom)
                .map(|p| Destination::new(*p))
                .collect(),
            destination_groups: Vec::new(),
            scenes: vec![scene],
            active_scene,
            ui: UiSettings::default(),
            twitch: None,
            twitch_accounts: Vec::new(),
            youtube: None,
            youtube_accounts: Vec::new(),
            youtube_client: YouTubeClient::default(),
            mouse_buttons: Vec::new(),
            hide_notifications: true,
            check_updates: true,
            // Un perfil nuevo no tiene novedades que contar.
            last_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Perfil de las pruebas (en vez de `MIDULIVE_CONFIG_DIR`: cambiar el entorno
/// con otros hilos en marcha no es seguro).
#[cfg(test)]
static TEST_DIR: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    /// Perfil de la prueba que corre en este hilo: las pruebas en paralelo no
    /// se pisan el archivo (el planificador de GPUI de los tests ejecuta las
    /// tareas en segundo plano en el mismo hilo).
    static THREAD_TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Las pruebas guardan la configuración en `dir` (en una carpeta propia de su
/// hilo), nunca en el perfil real.
#[cfg(test)]
pub fn use_test_dir(dir: PathBuf) {
    let thread = format!("{:?}", std::thread::current().id()).replace(|c: char| !c.is_ascii_alphanumeric(), "");
    THREAD_TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.join(thread)));
    *TEST_DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

impl Config {
    pub fn path() -> PathBuf {
        #[cfg(test)]
        if let Some(dir) = THREAD_TEST_DIR.with(|d| d.borrow().clone()) {
            return dir.join("config.json");
        }
        #[cfg(test)]
        if let Some(dir) = TEST_DIR.read().unwrap_or_else(|e| e.into_inner()).clone() {
            return dir.join("config.json");
        }
        // MIDULIVE_CONFIG_DIR permite perfiles alternativos (y pruebas sin tocar el real).
        if let Some(dir) = std::env::var_os("MIDULIVE_CONFIG_DIR") {
            return PathBuf::from(dir).join("config.json");
        }
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        #[cfg(target_os = "macos")]
        {
            base.join("CachyCast").join("config.json")
        }
        #[cfg(not(target_os = "macos"))]
        {
            base.join("cachycast").join("config.json")
        }
    }

    pub fn load() -> Self {
        let path = Self::path();
        let mut cfg: Config = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(cfg) => cfg,
                Err(e) => {
                    // Se arranca con la configuración por defecto, pero el primer
                    // guardado sobrescribiría escenas, destinos y claves: se aparta
                    // antes una copia del archivo que no se pudo leer.
                    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
                    let backup = path.with_extension(format!("json.unreadable-{stamp}"));
                    match std::fs::copy(&path, &backup) {
                        Ok(_) => log::error!("No se pudo leer {} ({e}); copia en {}", path.display(), backup.display()),
                        Err(copy) => log::error!("No se pudo leer {} ({e}) ni copiarlo: {copy}", path.display()),
                    }
                    Config::default()
                }
            },
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::error!("No se pudo abrir {}: {e}", path.display());
                }
                Config::default()
            }
        };
        cfg.normalize();
        cfg
    }

    /// Garantiza invariantes: al menos una escena, valores finitos y una escena activa válida.
    pub fn normalize(&mut self) {
        fn finite_clamp(v: f32, default: f32, min: f32, max: f32) -> f32 {
            if v.is_finite() { v.clamp(min, max) } else { default }
        }
        fn sanitize_crop(crop: &mut Crop) {
            crop.left = finite_clamp(crop.left, 0.0, 0.0, 32768.0);
            crop.top = finite_clamp(crop.top, 0.0, 0.0, 32768.0);
            crop.right = finite_clamp(crop.right, 0.0, 0.0, 32768.0);
            crop.bottom = finite_clamp(crop.bottom, 0.0, 0.0, 32768.0);
        }
        if self.scenes.is_empty() {
            self.scenes.push(Scene::new(tr("Escena", "Scene")));
        }
        self.video.fps = self.video.fps.clamp(1, 120);
        self.video.width = self.video.width.clamp(160, 7680) & !1;
        self.video.height = self.video.height.clamp(90, 4320) & !1;
        self.vertical.width = self.vertical.width.clamp(160, 4320) & !1;
        self.vertical.height = self.vertical.height.clamp(160, 7680) & !1;
        self.vertical.bitrate_kbps = self.vertical.bitrate_kbps.clamp(200, 100_000);
        self.output.video_bitrate_kbps = self.output.video_bitrate_kbps.clamp(200, 150_000);
        self.output.keyframe_interval_sec = self.output.keyframe_interval_sec.clamp(1, 30);
        if !AUDIO_BITRATES.contains(&self.output.audio_bitrate_kbps) {
            self.output.audio_bitrate_kbps = 160;
        }
        self.audio.mic_volume = finite_clamp(self.audio.mic_volume, 1.0, 0.0, 2.0);
        self.audio.system_volume = finite_clamp(self.audio.system_volume, 1.0, 0.0, 2.0);
        self.ui.dock_height = if self.ui.dock_height.is_finite() && self.ui.dock_height > 0.0 {
            self.ui.dock_height.clamp(100.0, 2000.0)
        } else {
            0.0
        };
        for col in &mut self.ui.dock_columns {
            *col = finite_clamp(*col, 220.0, 80.0, 2000.0);
        }

        // Asegura que NEXT_ID supera cualquier id cargado antes de reparar duplicados.
        let initial_max = self
            .scenes
            .iter()
            .flat_map(|s| std::iter::once(s.id).chain(s.sources.iter().map(|x| x.id)))
            .chain(self.destinations.iter().map(|d| d.id))
            .chain(self.destination_groups.iter().map(|g| g.id))
            .max()
            .unwrap_or(0);
        new_id();
        NEXT_ID.fetch_max(initial_max.saturating_add(1), Ordering::Relaxed);

        // Cada plataforma tiene su destino principal, que no se puede borrar. Un
        // perfil guardado antes de que existiera una plataforma la recibe
        // desactivada, detrás de las demás y antes de los personalizados.
        for platform in Platform::ALL {
            if platform == Platform::Custom || self.destinations.iter().any(|d| d.platform == platform) {
                continue;
            }
            let at = self.destinations.iter().rposition(|d| d.platform != Platform::Custom).map_or(0, |ix| ix + 1);
            self.destinations.insert(at, Destination::new(platform));
        }

        let mut seen_ids = std::collections::HashSet::new();
        for dest in &mut self.destinations {
            if dest.id == 0 || !seen_ids.insert(dest.id) {
                dest.id = new_id();
                seen_ids.insert(dest.id);
            }
        }
        let valid_dest_ids: std::collections::HashSet<u64> = self.destinations.iter().map(|d| d.id).collect();
        for group in &mut self.destination_groups {
            if group.id == 0 || !seen_ids.insert(group.id) {
                group.id = new_id();
                seen_ids.insert(group.id);
            }
            group.destination_ids.retain(|id| valid_dest_ids.contains(id));
        }
        // Sincroniza perfiles antiguos que sólo tenían `twitch` / `youtube` sin lista de cuentas.
        if let Some(acc) = self.twitch.clone()
            && !self.twitch_accounts.iter().any(|a| a.user_id == acc.user_id)
        {
            self.twitch_accounts.push(acc);
        }
        if let Some(acc) = self.youtube.clone()
            && !self.youtube_accounts.iter().any(|a| a.channel_id == acc.channel_id)
        {
            self.youtube_accounts.push(acc);
        }
        for scene in &mut self.scenes {
            if scene.id == 0 || !seen_ids.insert(scene.id) {
                scene.id = new_id();
                seen_ids.insert(scene.id);
            }
            for source in &mut scene.sources {
                if source.id == 0 || !seen_ids.insert(source.id) {
                    source.id = new_id();
                    seen_ids.insert(source.id);
                }
                source.x = finite_clamp(source.x, 0.0, -32768.0, 32768.0);
                source.y = finite_clamp(source.y, 0.0, -32768.0, 32768.0);
                source.w = finite_clamp(source.w, 64.0, 1.0, 32768.0);
                source.h = finite_clamp(source.h, 64.0, 1.0, 32768.0);
                source.opacity = finite_clamp(source.opacity, 1.0, 0.0, 1.0);
                sanitize_crop(&mut source.crop);
                if let Some(v) = &mut source.vertical {
                    v.x = finite_clamp(v.x, 0.0, -32768.0, 32768.0);
                    v.y = finite_clamp(v.y, 0.0, -32768.0, 32768.0);
                    v.w = finite_clamp(v.w, 64.0, 1.0, 32768.0);
                    v.h = finite_clamp(v.h, 64.0, 1.0, 32768.0);
                    sanitize_crop(&mut v.crop);
                }
                source.effects.radius = finite_clamp(source.effects.radius, 32.0, 0.0, 8192.0);
                source.effects.border_width = finite_clamp(source.effects.border_width, 0.0, 0.0, 512.0);
                match &mut source.kind {
                    SourceKind::Text { size, .. } => *size = finite_clamp(*size, 48.0, 4.0, 2000.0),
                    SourceKind::Chat(style) => style.size = finite_clamp(style.size, ChatOverlayStyle::SIZE, 8.0, 500.0),
                    SourceKind::ChatFeed(feed) => {
                        let default = ChatFeed::default();
                        feed.size = finite_clamp(feed.size, default.size, 8.0, 400.0);
                        feed.bg_opacity = finite_clamp(feed.bg_opacity, default.bg_opacity, 0.0, 1.0);
                        feed.bg_radius = finite_clamp(feed.bg_radius, default.bg_radius, 0.0, 1000.0);
                        feed.gap = finite_clamp(feed.gap, default.gap, 0.0, 500.0);
                    }
                    SourceKind::Browser(b) => {
                        b.width = b.width.clamp(1, 8192);
                        b.height = b.height.clamp(1, 8192);
                        b.fps = b.fps.clamp(1, 60);
                    }
                    SourceKind::TwitchAlerts(style) => {
                        let default = TwitchAlertStyle::default();
                        style.size = finite_clamp(style.size, default.size, 8.0, 400.0);
                        style.bg_opacity = finite_clamp(style.bg_opacity, default.bg_opacity, 0.0, 1.0);
                        let durations = TwitchAlertStyle::DURATION_SECS;
                        style.duration_secs = style.duration_secs.clamp(*durations.start(), *durations.end());
                    }
                    SourceKind::Countdown(c) => {
                        c.duration_secs = c.duration_secs.clamp(1, COUNTDOWN_MAX_SECS);
                        c.style.size = finite_clamp(c.style.size, 120.0, 8.0, 2000.0);
                        c.style.bg_opacity = finite_clamp(c.style.bg_opacity, 0.6, 0.0, 1.0);
                        c.style.bg_radius = finite_clamp(c.style.bg_radius, 28.0, 0.0, 2000.0);
                        c.style.bg_padding = finite_clamp(c.style.bg_padding, 36.0, 0.0, 1000.0);
                    }
                    _ => {}
                }
            }
        }

        if !self.scenes.iter().any(|s| s.id == self.active_scene) {
            self.active_scene = self.scenes[0].id;
        }
        self.ensure_vertical_layouts();
        self.update_chat_defaults();
    }

    /// Guarda de forma atómica y con permisos 0600 (contiene claves de emisión).
    pub fn save(&self) -> std::io::Result<()> {
        self.save_seq(next_save_seq())
    }

    /// Guarda sólo si ningún estado posterior (`seq` mayor) se ha guardado ya en la misma ruta.
    pub fn save_seq(&self, seq: u64) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // Un guardado de fondo y el de salir pueden coincidir: con el mismo
        // temporal, uno truncaría el que el otro está a punto de renombrar, o un
        // clon antiguo en segundo plano pisaría uno más reciente.
        static SAVING: std::sync::LazyLock<parking_lot::Mutex<std::collections::BTreeMap<PathBuf, u64>>> =
            std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::BTreeMap::new()));
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let path = Self::path();
        let mut latest = SAVING.lock();
        if latest.get(&path).is_some_and(|&done| seq < done) {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        file.write_all(&data)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        latest.insert(path, seq);
        Ok(())
    }

    pub fn active_scene(&self) -> &Scene {
        self.scenes.iter().find(|s| s.id == self.active_scene).unwrap_or(&self.scenes[0])
    }

    pub fn active_scene_mut(&mut self) -> &mut Scene {
        let id = self.active_scene;
        let idx = self.scenes.iter().position(|s| s.id == id).unwrap_or(0);
        &mut self.scenes[idx]
    }

    pub fn custom_transition(&self, id: u64) -> Option<&CustomTransition> {
        self.transitions.iter().find(|t| t.id == id)
    }

    /// Resuelve la transición efectiva al entrar en `scene`: su override si tiene
    /// uno válido, o la transición global en caso contrario.
    #[cfg(test)]
    pub fn resolve_transition_for(&self, scene: &Scene) -> TransitionSettings {
        resolve_scene_transition(scene, &self.transition, &self.transitions)
    }

    /// Etiqueta corta de la transición global activa (para el botón de Controles).
    pub fn active_transition_label(&self) -> String {
        if let Some(id) = self.transition.custom_id
            && let Some(custom) = self.custom_transition(id)
        {
            return match custom.kind {
                TransitionKind::Cut | TransitionKind::Stinger => custom.name.clone(),
                TransitionKind::Fade | TransitionKind::FadeToBlack => {
                    format!("{} · {} ms", custom.name, custom.duration_ms)
                }
            };
        }
        match self.transition.kind {
            TransitionKind::Cut => self.transition.kind.label().to_string(),
            TransitionKind::Stinger => self
                .transition
                .stinger
                .as_ref()
                .and_then(StingerConfig::file_name)
                .map_or_else(|| self.transition.kind.label().to_string(), |f| format!("Stinger · {f}")),
            kind => format!("{} · {} ms", kind.label(), self.transition.duration_ms),
        }
    }

    /// Etiqueta del override de transición de una escena (`None` si usa la global).
    pub fn scene_transition_label(&self, scene: &Scene) -> Option<String> {
        match scene.transition.as_ref()? {
            SceneTransition::Builtin { kind: TransitionKind::Cut, .. } => Some(TransitionKind::Cut.label().to_string()),
            SceneTransition::Builtin { kind, duration_ms } => Some(format!("{} · {duration_ms} ms", kind.label())),
            SceneTransition::Custom(id) => self.custom_transition(*id).map(|t| t.name.clone()),
        }
    }

    /// Selecciona una transición personalizada de `self.transitions` como transición global activa.
    pub fn select_custom_transition(&mut self, id: u64) -> bool {
        let Some(custom) = self.custom_transition(id).cloned() else { return false };
        self.transition = custom.to_settings();
        true
    }

    /// Inserta o actualiza una transición personalizada y sincroniza la transición activa si coincide.
    pub fn upsert_custom_transition(&mut self, custom: CustomTransition) {
        if let Some(existing) = self.transitions.iter_mut().find(|t| t.id == custom.id) {
            *existing = custom.clone();
        } else {
            self.transitions.push(custom.clone());
        }
        if self.transition.custom_id == Some(custom.id) {
            self.transition = custom.to_settings();
        }
    }

    /// Elimina una transición personalizada, limpiando cualquier escena o selección activa que la usara.
    pub fn delete_custom_transition(&mut self, id: u64) -> bool {
        let before = self.transitions.len();
        self.transitions.retain(|t| t.id != id);
        if self.transitions.len() == before {
            return false;
        }
        if self.transition.custom_id == Some(id) {
            self.transition = TransitionSettings::default();
        }
        for scene in &mut self.scenes {
            if scene.transition == Some(SceneTransition::Custom(id)) {
                scene.transition = None;
            }
        }
        true
    }

    /// Tamaño de un lienzo.
    pub fn canvas_size(&self, canvas: Canvas) -> (u32, u32) {
        match canvas {
            Canvas::Main => (self.video.width, self.video.height),
            Canvas::Vertical => (self.vertical.width, self.vertical.height),
        }
    }

    /// Lienzo que recibe un destino: con el vertical desactivado, todos el principal.
    /// Destino principal de una plataforma, al que se vincula su cuenta: el
    /// primero en horizontal o, si no hay, el primero.
    pub fn primary_destination(&self, platform: Platform) -> Option<&Destination> {
        let mut of_platform = self.destinations.iter().filter(|d| d.platform == platform);
        let first = of_platform.clone().next();
        of_platform.find(|d| d.canvas == Canvas::Main).or(first)
    }

    /// Añade un canal/destino adicional para cualquier plataforma (p. ej. un segundo
    /// canal de Twitch, YouTube, Kick, TikTok, Instagram, X, Facebook o RTMP).
    pub fn add_destination(&mut self, platform: Platform) -> Destination {
        let mut dest = Destination::new(platform);
        let count = self.destinations.iter().filter(|d| d.platform == platform).count();
        if platform == Platform::Custom {
            if count > 0 {
                dest.name = format!("{} {}", platform.label(), count + 1);
            }
            self.destinations.push(dest.clone());
        } else {
            dest.name = format!("{} {}", platform.label(), count + 1);
            let at = self
                .destinations
                .iter()
                .rposition(|d| d.platform == platform)
                .map_or(self.destinations.len(), |ix| ix + 1);
            self.destinations.insert(at, dest.clone());
        }
        dest
    }

    /// Añade, desactivada, una segunda señal de `platform` para el lienzo vertical.
    pub fn add_vertical_destination(&mut self, platform: Platform) -> Destination {
        let mut dest = Destination::new(platform);
        dest.name = format!("{} vertical", platform.label());
        dest.canvas = Canvas::Vertical;
        // Justo detrás de los de su plataforma, para que se vean juntos.
        let at = self.destinations.iter().rposition(|d| d.platform == platform).map_or(self.destinations.len(), |ix| ix + 1);
        self.destinations.insert(at, dest.clone());
        dest
    }

    /// Guarda o actualiza una cuenta de Twitch y la deja como activa.
    pub fn save_twitch_account(&mut self, account: TwitchAccount) {
        if let Some(existing) = self.twitch_accounts.iter_mut().find(|a| a.user_id == account.user_id) {
            *existing = account.clone();
        } else {
            self.twitch_accounts.push(account.clone());
        }
        self.twitch = Some(account);
    }

    /// Actualiza los tokens de la cuenta de Twitch activa y su copia guardada.
    pub fn update_twitch_tokens(&mut self, access: &str, refresh: &str) -> bool {
        let Some(acc) = self.twitch.as_mut() else { return false };
        if acc.access_token == access && acc.refresh_token == refresh {
            return false;
        }
        acc.access_token = access.to_string();
        acc.refresh_token = refresh.to_string();
        let uid = acc.user_id.clone();
        if let Some(saved) = self.twitch_accounts.iter_mut().find(|a| a.user_id == uid) {
            saved.access_token = access.to_string();
            saved.refresh_token = refresh.to_string();
        }
        true
    }

    /// Elimina una cuenta guardada de Twitch (y limpia la activa si coincide).
    pub fn remove_twitch_account(&mut self, user_id: &str) -> bool {
        let before = self.twitch_accounts.len();
        self.twitch_accounts.retain(|a| a.user_id != user_id);
        let cleared = self.twitch.as_ref().is_some_and(|a| a.user_id == user_id);
        if cleared {
            self.twitch = None;
        }
        self.twitch_accounts.len() != before || cleared
    }

    /// Guarda o actualiza un canal de YouTube y lo deja como activo.
    pub fn save_youtube_account(&mut self, account: YouTubeAccount) {
        if let Some(existing) = self.youtube_accounts.iter_mut().find(|a| a.channel_id == account.channel_id) {
            *existing = account.clone();
        } else {
            self.youtube_accounts.push(account.clone());
        }
        self.youtube = Some(account);
    }

    /// Actualiza los tokens del canal de YouTube activo y su copia guardada.
    pub fn update_youtube_tokens(&mut self, access: &str, refresh: &str) -> bool {
        let Some(acc) = self.youtube.as_mut() else { return false };
        if acc.access_token == access && acc.refresh_token == refresh {
            return false;
        }
        acc.access_token = access.to_string();
        acc.refresh_token = refresh.to_string();
        let cid = acc.channel_id.clone();
        if let Some(saved) = self.youtube_accounts.iter_mut().find(|a| a.channel_id == cid) {
            saved.access_token = access.to_string();
            saved.refresh_token = refresh.to_string();
        }
        true
    }

    /// Elimina un canal guardado de YouTube (y limpia el activo si coincide).
    pub fn remove_youtube_account(&mut self, channel_id: &str) -> bool {
        let before = self.youtube_accounts.len();
        self.youtube_accounts.retain(|a| a.channel_id != channel_id);
        let cleared = self.youtube.as_ref().is_some_and(|a| a.channel_id == channel_id);
        if cleared {
            self.youtube = None;
        }
        self.youtube_accounts.len() != before || cleared
    }

    /// Guarda los destinos activos actuales (y las cuentas conectadas de Twitch/YouTube)
    /// en un grupo con nombre `name`. Si ya existe un grupo con ese mismo nombre,
    /// lo actualiza en lugar de duplicarlo.
    pub fn save_current_as_group(&mut self, name: &str) -> Option<DestinationGroup> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let destination_ids: Vec<u64> = self.destinations.iter().filter(|d| d.enabled).map(|d| d.id).collect();
        let twitch_user_id = self.twitch.as_ref().map(|a| a.user_id.clone());
        let youtube_channel_id = self.youtube.as_ref().map(|a| a.channel_id.clone());
        if let Some(existing) = self.destination_groups.iter_mut().find(|g| g.name.eq_ignore_ascii_case(name)) {
            existing.name = name.to_string();
            existing.destination_ids = destination_ids;
            existing.twitch_user_id = twitch_user_id;
            existing.youtube_channel_id = youtube_channel_id;
            return Some(existing.clone());
        }
        let group = DestinationGroup {
            id: new_id(),
            name: name.to_string(),
            destination_ids,
            twitch_user_id,
            youtube_channel_id,
        };
        self.destination_groups.push(group.clone());
        Some(group)
    }

    /// Actualiza un grupo existente con los destinos y cuentas activos en este momento.
    pub fn update_group_from_current(&mut self, id: u64) -> bool {
        let destination_ids: Vec<u64> = self.destinations.iter().filter(|d| d.enabled).map(|d| d.id).collect();
        let twitch_user_id = self.twitch.as_ref().map(|a| a.user_id.clone());
        let youtube_channel_id = self.youtube.as_ref().map(|a| a.channel_id.clone());
        let Some(group) = self.destination_groups.iter_mut().find(|g| g.id == id) else {
            return false;
        };
        group.destination_ids = destination_ids;
        group.twitch_user_id = twitch_user_id;
        group.youtube_channel_id = youtube_channel_id;
        true
    }

    /// Activa los destinos configurados del grupo `id` y desactiva todos los demás.
    pub fn apply_destination_group(&mut self, id: u64) -> Option<AppliedGroup> {
        let group = self.destination_groups.iter().find(|g| g.id == id)?.clone();
        let mut needs_vertical = false;
        for dest in &mut self.destinations {
            let on = group.destination_ids.contains(&dest.id) && dest.is_configured();
            dest.enabled = on;
            if on && dest.needs_vertical() {
                needs_vertical = true;
            }
        }
        Some(AppliedGroup {
            needs_vertical,
            twitch_user_id: group.twitch_user_id,
            youtube_channel_id: group.youtube_channel_id,
        })
    }

    /// Elimina un grupo de destinos por su `id`.
    pub fn remove_destination_group(&mut self, id: u64) -> bool {
        let before = self.destination_groups.len();
        self.destination_groups.retain(|g| g.id != id);
        self.destination_groups.len() != before
    }

    /// Indica si los destinos y cuentas activos coinciden exactamente con `group`.
    pub fn group_matches_current(&self, group: &DestinationGroup) -> bool {
        let dests_match = self.destinations.iter().all(|d| {
            let expected = group.destination_ids.contains(&d.id) && d.is_configured();
            d.enabled == expected
        });
        let twitch_match = match &group.twitch_user_id {
            Some(uid) if self.twitch_accounts.iter().any(|a| a.user_id == *uid) => {
                self.twitch.as_ref().is_some_and(|a| a.user_id == *uid)
            }
            _ => true,
        };
        let youtube_match = match &group.youtube_channel_id {
            Some(cid) if self.youtube_accounts.iter().any(|a| a.channel_id == *cid) => {
                self.youtube.as_ref().is_some_and(|a| a.channel_id == *cid)
            }
            _ => true,
        };
        dests_match && twitch_match && youtube_match
    }

    /// Limpia de todos los grupos el `dest_id` de un destino eliminado.
    pub fn prune_destination_from_groups(&mut self, dest_id: u64) {
        for group in &mut self.destination_groups {
            group.destination_ids.retain(|id| *id != dest_id);
        }
    }

    pub fn dest_canvas(&self, dest: &Destination) -> Canvas {
        if self.vertical.enabled { dest.canvas } else { Canvas::Main }
    }

    /// Bitrate de vídeo de un lienzo.
    pub fn canvas_bitrate(&self, canvas: Canvas) -> u32 {
        match canvas {
            Canvas::Main => self.output.video_bitrate_kbps,
            Canvas::Vertical => self.vertical.bitrate_kbps,
        }
    }

    /// Bitrate con el que se emite un lienzo: el suyo, sin pasar del máximo de
    /// ninguno de sus destinos activos (todos reciben el mismo vídeo y Kick, por
    /// ejemplo, puede cortar la emisión si lo supera).
    pub fn stream_bitrate(&self, canvas: Canvas) -> u32 {
        self.destinations
            .iter()
            .filter(|d| d.enabled && d.is_configured() && !d.uses_enhanced(self) && self.dest_canvas(d) == canvas)
            .map(|d| d.platform.max_bitrate_kbps())
            .fold(self.canvas_bitrate(canvas), u32::min)
    }

    /// Con el lienzo vertical activo, da a cada fuente sin disposición vertical
    /// la del lienzo principal encajada en el vertical.
    /// Las fuentes del chat que siguen con el tamaño de letra y las cajas por
    /// defecto anteriores pasan a las actuales (ninguna de las dos cosas se
    /// distingue de una elección del usuario salvo por coincidir exactamente).
    fn update_chat_defaults(&mut self) {
        let sizes = Canvas::ALL.map(|canvas| {
            let (w, h) = self.canvas_size(canvas);
            (w as f32, h as f32)
        });
        for source in self.scenes.iter_mut().flat_map(|scene| scene.sources.iter_mut()) {
            let SourceKind::Chat(style) = &mut source.kind else { continue };
            // El nombre que se le ponía antes.
            if source.name == "Mensaje del chat" {
                source.name = tr("Chat individual", "Chat message").into();
            }
            if style.size == ChatOverlayStyle::OLD_SIZE {
                style.size = ChatOverlayStyle::SIZE;
            }
            for (canvas, (cw, ch)) in Canvas::ALL.into_iter().zip(sizes) {
                let layout = match canvas {
                    Canvas::Main => source.layout(canvas),
                    Canvas::Vertical => match source.vertical {
                        Some(layout) => layout,
                        None => continue,
                    },
                };
                if (layout.x, layout.y, layout.w, layout.h) == old_chat_rect(cw, ch) {
                    source.set_geometry(canvas, chat_rect(cw, ch), layout.crop);
                }
            }
        }
    }

    pub fn ensure_vertical_layouts(&mut self) {
        if !self.vertical.enabled {
            return;
        }
        let (main, vertical) = (self.canvas_size(Canvas::Main), self.canvas_size(Canvas::Vertical));
        for source in self.scenes.iter_mut().flat_map(|s| s.sources.iter_mut()) {
            if source.vertical.is_none() {
                source.vertical = Some(source.layout(Canvas::Main).mapped(main, vertical));
            }
        }
    }

    /// Alguna escena tiene fuentes que sólo salen en Twitch.
    pub fn has_twitch_only_sources(&self) -> bool {
        self.scenes.iter().flat_map(|s| &s.sources).any(|s| s.kind.twitch_only())
    }

    /// Fuente nueva con su disposición por defecto en cada lienzo.
    pub fn new_source(&self, name: impl Into<String>, kind: SourceKind) -> Source {
        let mut source = Source::new(name, kind.clone(), self.canvas_size(Canvas::Main));
        if self.vertical.enabled {
            let vertical = Source::new("", kind, self.canvas_size(Canvas::Vertical));
            source.vertical = Some(vertical.layout(Canvas::Main));
        }
        source
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn youtube_live_page_is_the_connected_channel() {
        assert_eq!(Platform::YouTube.live_page(), Some("https://studio.youtube.com/"), "sin sesión, ningún canal fijo");
        let mut account = YouTubeAccount {
            channel_id: "UCcanal".into(),
            title: "Canal".into(),
            access_token: String::new(),
            refresh_token: String::new(),
        };
        assert_eq!(account.live_page().as_deref(), Some("https://studio.youtube.com/channel/UCcanal/livestreaming"));
        account.channel_id.clear();
        assert_eq!(account.live_page(), None);
    }

    #[test]
    fn stream_bitrate_respects_every_active_destination() {
        let mut config = Config::default();
        config.output.video_bitrate_kbps = 10_000;
        config.vertical.enabled = true;
        for d in &mut config.destinations {
            d.enabled = matches!(d.platform, Platform::YouTube | Platform::X);
            (d.server, d.key) = ("rtmps://servidor/app".into(), "clave".into());
        }
        assert_eq!(config.stream_bitrate(Canvas::Main), 10_000);
        config.destinations.iter_mut().find(|d| d.platform == Platform::Kick).unwrap().enabled = true;
        assert_eq!(config.stream_bitrate(Canvas::Main), 8_000);
        assert_eq!(config.stream_bitrate(Canvas::Vertical), config.vertical.bitrate_kbps, "cada lienzo, los suyos");
    }

    #[test]
    fn twitch_test_mode_key() {
        let mut d = Destination::new(Platform::Twitch);
        d.key = " live_abc ".into();
        assert_eq!(d.for_stream().key, " live_abc ", "sin modo prueba no cambia");
        d.bandwidth_test = true;
        assert_eq!(d.for_stream().key, "live_abc?bandwidthtest=true");
        d.key = "live_abc?foo=1".into();
        assert_eq!(d.for_stream().key, "live_abc?foo=1&bandwidthtest=true");
        d.key = "live_abc?bandwidthtest=true".into();
        assert_eq!(d.for_stream().key, "live_abc?bandwidthtest=true", "no se duplica");
        let mut k = Destination::new(Platform::Kick);
        k.key = "x".into();
        k.bandwidth_test = true;
        assert_eq!(k.for_stream().key, "x", "sólo existe en Twitch");
    }
    use super::*;

    #[test]
    fn chat_sources_with_the_old_defaults_take_the_new_ones() {
        let mut cfg = Config::default();
        cfg.vertical.enabled = true;
        let (main, vertical) = ((1920.0, 1080.0), (1080.0, 1920.0));
        let old = |source: &mut Source| {
            source.kind = SourceKind::Chat(ChatOverlayStyle { size: 34.0 });
            source.set_geometry(Canvas::Main, old_chat_rect(main.0, main.1), Crop::default());
            source.set_geometry(Canvas::Vertical, old_chat_rect(vertical.0, vertical.1), Crop::default());
        };
        let mut untouched = cfg.new_source("Chat", SourceKind::Chat(Default::default()));
        old(&mut untouched);
        let mut moved = untouched.clone();
        moved.x += 10.0;
        cfg.scenes[0].sources = vec![untouched, moved];
        cfg.normalize();
        let [default, custom] = &cfg.scenes[0].sources[..] else { panic!() };
        let rect = |l: Layout| (l.x, l.y, l.w, l.h);
        assert_eq!(rect(default.layout(Canvas::Main)), chat_rect(main.0, main.1));
        assert_eq!(rect(default.layout(Canvas::Vertical)), chat_rect(vertical.0, vertical.1));
        assert_eq!(default.layout(Canvas::Main).w, 960.0, "la mitad del ancho");
        let v = default.layout(Canvas::Vertical);
        assert_eq!((v.x + v.w / 2.0, v.y + v.h / 2.0), (540.0, 960.0), "centrada en vertical");
        // Movida a mano en horizontal: se respeta; en vertical seguía por defecto.
        assert_eq!(custom.x, old_chat_rect(main.0, main.1).0 + 10.0);
        assert_eq!(rect(custom.layout(Canvas::Vertical)), chat_rect(vertical.0, vertical.1));
        assert!(cfg.scenes[0].sources.iter().all(|s| s.kind == SourceKind::Chat(ChatOverlayStyle::default())));
    }

    const FULL_HD: (f32, f32) = (1920.0, 1080.0);

    #[test]
    fn video_source_defaults_to_looping_with_sound() {
        let kind: SourceKind = serde_json::from_str(r#"{"Video":{"path":"/clip.mp4"}}"#).unwrap();
        assert_eq!(kind, SourceKind::Video { path: "/clip.mp4".into(), looping: true, muted: false });
        assert_eq!(kind.type_label(), "Vídeo");
        assert!(kind.supports_crop());
    }

    #[test]
    fn unreadable_config_is_kept_aside_before_defaults_overwrite_it() {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().to_path_buf());
        let path = Config::path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // P. ej. un campo que cambió de tipo entre versiones.
        let broken = br#"{"destinations":[{"id":1,"platform":"Desconocida"}]}"#;
        std::fs::write(&path, broken).unwrap();
        let config = Config::load();
        assert_eq!(config.scenes.len(), 1, "arranca con la configuración por defecto");
        config.save().unwrap();
        let backups: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("unreadable"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), broken);
    }

    #[test]
    fn crop_is_clamped_to_the_image() {
        let crop = Crop { left: -5.0, top: 10.4, right: 5000.0, bottom: 1200.0 }.clamped(FULL_HD);
        assert_eq!(crop, Crop { left: 0.0, top: 10.0, right: 1912.0, bottom: 1062.0 });
        assert_eq!(crop.visible(FULL_HD), (MIN_VISIBLE, MIN_VISIBLE));
    }

    #[test]
    fn crop_uv_covers_the_visible_region() {
        let crop = Crop { left: 480.0, top: 270.0, right: 480.0, bottom: 0.0 };
        assert_eq!(crop.uv(FULL_HD), [0.25, 0.25, 0.75, 1.0]);
        assert_eq!(Crop::default().uv(FULL_HD), [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn recrop_keeps_scale_and_position() {
        // Pantalla 1920×1080 dibujada a la mitad en (100, 100).
        let rect = (100.0, 100.0, 960.0, 540.0);
        let crop = Crop { left: 200.0, top: 100.0, right: 0.0, bottom: 0.0 };
        assert_eq!(Crop::default().recrop_rect(crop, rect, FULL_HD), (200.0, 150.0, 860.0, 490.0));
        // Deshacer el recorte devuelve la caja original.
        assert_eq!(crop.recrop_rect(Crop::default(), (200.0, 150.0, 860.0, 490.0), FULL_HD), rect);
    }

    #[test]
    fn recrop_ignores_letterboxing_of_the_box() {
        // Caja más ancha que la imagen: el contenido (16:9) va centrado con barras.
        let rect = (0.0, 0.0, 1920.0, 540.0);
        let crop = Crop { right: 960.0, ..Crop::default() };
        assert_eq!(Crop::default().recrop_rect(crop, rect, FULL_HD), (480.0, 0.0, 480.0, 540.0));
    }

    #[test]
    fn set_crop_without_native_size_only_stores_it() {
        let mut source = Source::new("Cámara", SourceKind::Camera { device_id: String::new() }, (1920, 1080));
        let rect = source.rect();
        source.set_crop(Crop { left: 10.6, top: -3.0, ..Crop::default() }, None);
        assert_eq!(source.rect(), rect);
        assert_eq!(source.crop, Crop { left: 11.0, ..Crop::default() });
    }

    #[test]
    fn sources_move_onto_the_place_of_another() {
        let mut scene = Scene::new("Escena");
        scene.sources = (1..=4)
            .map(|id| {
                let mut s = Source::new("Color", SourceKind::Color { rgb: 0 }, (1920, 1080));
                s.id = id;
                s
            })
            .collect();
        let order = |scene: &Scene| scene.sources.iter().map(|s| s.id).collect::<Vec<_>>();
        // De detrás hacia delante: queda justo delante de la de destino.
        assert!(scene.move_source(1, 3));
        assert_eq!(order(&scene), [2, 3, 1, 4]);
        // De delante hacia detrás: queda justo detrás.
        assert!(scene.move_source(4, 2));
        assert_eq!(order(&scene), [4, 2, 3, 1]);
        assert!(!scene.move_source(3, 3));
        assert!(!scene.move_source(9, 3));
        assert_eq!(order(&scene), [4, 2, 3, 1]);
    }

    #[test]
    fn screen_sources_follow_their_display_uuid() {
        let screen = |display_id, uuid: Option<&str>| {
            let kind = SourceKind::Display { display_id, show_cursor: true, uuid: uuid.map(Into::into) };
            Source::new("Pantalla", kind, (1920, 1080))
        };
        let displays = [(1, "MAIN".to_string()), (9, "AAAA-MSI".to_string()), (3, "BBBB-MSI".to_string())];

        let mut moved = screen(2, Some("aaaa-msi"));
        assert!(moved.sync_display(&displays));
        assert_eq!(moved.kind, screen(9, Some("aaaa-msi")).kind, "toma el id nuevo y conserva el UUID");
        assert!(!moved.sync_display(&displays), "ya al día");

        let mut gone = screen(5, Some("CCCC"));
        assert!(!gone.sync_display(&displays), "desconectada: se queda como estaba");

        let mut legacy = screen(3, None);
        assert!(legacy.sync_display(&displays));
        assert_eq!(legacy.kind, screen(3, Some("BBBB-MSI")).kind, "las antiguas toman el UUID de su pantalla");
        let mut legacy_gone = screen(2, None);
        assert!(!legacy_gone.sync_display(&displays), "sin su pantalla no se adivina cuál era");

        // Las configuraciones de antes no tienen `uuid`.
        let mut json = serde_json::to_value(screen(2, None)).unwrap();
        assert!(json["kind"].to_string().contains("display_id") && !json["kind"].to_string().contains("uuid"));
        json["kind"].as_object_mut().unwrap().values_mut().for_each(|v| {
            v.as_object_mut().map(|o| o.remove("uuid"));
        });
        let loaded: Source = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.kind, screen(2, None).kind);
    }

    #[test]
    fn old_configs_load_without_crop() {
        let mut source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: true, uuid: None }, (1920, 1080));
        source.crop = Crop { left: 4.0, ..Crop::default() };
        let mut json = serde_json::to_value(&source).unwrap();
        json.as_object_mut().unwrap().remove("crop");
        let loaded: Source = serde_json::from_value(json).unwrap();
        assert!(loaded.crop.is_empty());
    }
}

#[cfg(test)]
mod canvas_tests {
    use super::*;

    #[test]
    fn layouts_are_per_canvas() {
        let mut source = Source::new("Cámara", SourceKind::Camera { device_id: String::new() }, (1920, 1080));
        let main = source.layout(Canvas::Main);
        assert_eq!(source.layout(Canvas::Vertical), main, "sin posición vertical se usa la principal");

        let mut view = source.view(Canvas::Vertical);
        view.set_rect((10.0, 20.0, 300.0, 400.0));
        view.visible = false;
        view.name = "Cara".into();
        source.apply_view(Canvas::Vertical, view);
        assert_eq!(source.layout(Canvas::Main), main, "el principal no cambia");
        let vertical = source.layout(Canvas::Vertical);
        assert_eq!((vertical.x, vertical.y, vertical.w, vertical.h, vertical.visible), (10.0, 20.0, 300.0, 400.0, false));
        assert_eq!(source.name, "Cara", "el resto de cambios van a la fuente");
    }

    #[test]
    fn vertical_layouts_fit_the_main_canvas() {
        let mut config = Config::default();
        let mut source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: true, uuid: None }, (1920, 1080));
        source.set_rect((960.0, 540.0, 960.0, 540.0));
        config.scenes[0].sources.push(source);
        config.ensure_vertical_layouts();
        assert!(config.scenes[0].sources[0].vertical.is_none(), "sólo con el vertical activado");
        config.vertical.enabled = true;
        config.ensure_vertical_layouts();
        let layout = config.scenes[0].sources[0].vertical.unwrap();
        assert_eq!((layout.x, layout.y, layout.w, layout.h), (540.0, 960.0, 540.0, 304.0));

        // Las fuentes nuevas llevan su posición por defecto en cada lienzo.
        let camera = config.new_source("Cámara", SourceKind::Camera { device_id: String::new() });
        assert_eq!(camera.rect(), Source::new("", camera.kind.clone(), (1920, 1080)).rect());
        let vertical = camera.layout(Canvas::Vertical);
        assert!(vertical.x + vertical.w <= 1080.0 && vertical.y + vertical.h <= 1920.0);
        let projected = config.scenes[0].for_canvas(Canvas::Vertical);
        assert_eq!(projected.sources[0].rect(), (540.0, 960.0, 540.0, 304.0));
    }

    #[test]
    fn destinations_use_the_vertical_canvas_only_when_enabled() {
        let mut config = Config::default();
        let tiktok = config.destinations.iter().find(|d| d.platform == Platform::TikTok).unwrap().clone();
        assert_eq!(tiktok.canvas, Canvas::Vertical);
        assert_eq!(config.dest_canvas(&tiktok), Canvas::Main);
        config.vertical.enabled = true;
        assert_eq!(config.dest_canvas(&tiktok), Canvas::Vertical);
        assert_eq!(config.canvas_bitrate(Canvas::Vertical), config.vertical.bitrate_kbps);
    }

    #[test]
    fn second_youtube_signal_goes_vertical() {
        let mut config = Config::default();
        let main_id = config.primary_destination(Platform::YouTube).unwrap().id;
        let vertical = config.add_vertical_destination(Platform::YouTube);
        assert_eq!((vertical.name.as_str(), vertical.canvas, vertical.enabled), ("YouTube vertical", Canvas::Vertical, false));
        assert!(vertical.needs_vertical());
        // Va justo detrás del YouTube principal, que sigue siendo el vinculado a la cuenta.
        let ix = config.destinations.iter().position(|d| d.id == vertical.id).unwrap();
        assert_eq!(config.destinations[ix - 1].id, main_id);
        assert_eq!(config.primary_destination(Platform::YouTube).unwrap().id, main_id);
        // Las plataformas verticales no dependen del interruptor.
        assert!(!Destination::new(Platform::TikTok).needs_vertical());
    }

    #[test]
    fn saved_profiles_get_new_platforms_before_custom_destinations() {
        let mut config = Config::default();
        config.destinations.retain(|d| d.platform != Platform::Facebook);
        let custom = Destination::new(Platform::Custom);
        config.destinations.push(custom.clone());
        config.normalize();
        let facebook = config.destinations.iter().position(|d| d.platform == Platform::Facebook).unwrap();
        assert!(!config.destinations[facebook].enabled);
        assert_eq!(config.destinations[facebook].server, "rtmps://live-api-s.facebook.com:443/rtmp");
        assert_eq!(config.destinations[facebook + 1].id, custom.id, "antes de los personalizados");
        let before = config.destinations.len();
        config.normalize();
        assert_eq!(config.destinations.len(), before, "no se duplica");
        assert_eq!(Config::default().destinations.len(), Platform::ALL.len() - 1, "sin personalizado de serie");
    }

    #[test]
    fn old_configs_load_without_new_fields() {
        let source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: true, uuid: None }, (1920, 1080));
        let json = serde_json::to_value(&source).unwrap();
        assert!(json.get("vertical").is_none() && json.get("effects").is_none(), "no se guardan si no se usan");
        let loaded: Source = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.effects, Effects::default());
        let dest: Destination =
            serde_json::from_str(r#"{"id":1,"platform":"Twitch","name":"Twitch","enabled":true,"server":"s","key":"k"}"#).unwrap();
        assert_eq!(dest.canvas, Canvas::Main);
        let config: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(config.transition, TransitionSettings::default());
        assert!(!config.vertical.enabled && config.output.dynamic_bitrate);
        assert!(config.hide_notifications, "los avisos se ocultan por defecto, también en configuraciones de antes");
        assert!(config.check_updates, "se buscan versiones nuevas por defecto");
        assert_eq!(config.last_version, "0.4.0", "un perfil de antes viene de la 0.4.0 o de una anterior");
        assert_eq!(Config::default().last_version, env!("CARGO_PKG_VERSION"), "uno nuevo, de esta");
    }

    #[test]
    fn browser_urls_are_normalized() {
        let url = |u: &str| BrowserSource { url: u.into(), ..BrowserSource::default() }.resolved_url();
        assert_eq!(url(""), None);
        assert_eq!(url("streamlabs.com/alert"), Some("https://streamlabs.com/alert".into()));
        assert_eq!(url("http://localhost:3000"), Some("http://localhost:3000".into()));
        assert_eq!(url("/Users/yo/overlay.html"), Some("file:///Users/yo/overlay.html".into()));
        assert!(url("~/overlay.html").unwrap().starts_with("file:///"));
    }

    #[test]
    fn transition_durations() {
        let mut t = TransitionSettings::default();
        assert_eq!(t.duration(), std::time::Duration::from_millis(300));
        t.kind = TransitionKind::Cut;
        assert!(t.duration().is_zero());
        t.kind = TransitionKind::Stinger;
        assert!(t.duration().is_zero());
    }

    #[test]
    fn custom_and_per_scene_transitions_roundtrip_and_resolve() {
        let mut cfg = Config::default();
        let mut second = Scene::new("Juego");
        let mut stinger = CustomTransition::new_stinger("Mi Stinger", "/tmp/stinger.webm", 450);
        stinger.stinger.as_mut().unwrap().vertical_path = "/tmp/stinger-vertical.webm".into();
        let stinger_id = stinger.id;
        let fast = CustomTransition::new_preset("Fundido rápido", TransitionKind::FadeToBlack, 180);
        let fast_id = fast.id;

        cfg.upsert_custom_transition(stinger.clone());
        cfg.upsert_custom_transition(fast);
        assert!(cfg.select_custom_transition(stinger_id));
        assert_eq!(cfg.transition.kind, TransitionKind::Stinger);
        assert_eq!(cfg.transition.custom_id, Some(stinger_id));
        assert_eq!(cfg.transition.active_stinger().map(|s| s.transition_point_ms), Some(450));
        assert_eq!(cfg.active_transition_label(), "Mi Stinger");

        // Escena sin override hereda la transición global (Stinger).
        assert_eq!(cfg.resolve_transition_for(&second).custom_id, Some(stinger_id));

        // Escena con override de preset personalizado sobrescribe la global.
        second.transition = Some(SceneTransition::Custom(fast_id));
        let resolved = cfg.resolve_transition_for(&second);
        assert_eq!(resolved.kind, TransitionKind::FadeToBlack);
        assert_eq!(resolved.duration_ms, 180);
        assert_eq!(cfg.scene_transition_label(&second).as_deref(), Some("Fundido rápido"));

        // Escena con override Cut integrado.
        second.transition = Some(SceneTransition::Builtin { kind: TransitionKind::Cut, duration_ms: 0 });
        assert_eq!(cfg.resolve_transition_for(&second).kind, TransitionKind::Cut);

        // Serialización y deserialización conservan todo.
        second.transition = Some(SceneTransition::Custom(stinger_id));
        cfg.scenes.push(second);
        let json = serde_json::to_string(&cfg).unwrap();
        let loaded: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.transitions.len(), 2);
        assert_eq!(
            loaded.custom_transition(stinger_id).and_then(|t| t.stinger.as_ref()).and_then(StingerConfig::vertical_path_opt),
            Some("/tmp/stinger-vertical.webm")
        );
        assert_eq!(loaded.scenes[1].transition, Some(SceneTransition::Custom(stinger_id)));

        // Editar la transición activa actualiza `cfg.transition` al vuelo.
        let mut edited = stinger;
        edited.stinger.as_mut().unwrap().transition_point_ms = 700;
        cfg.upsert_custom_transition(edited);
        assert_eq!(cfg.transition.active_stinger().map(|s| s.transition_point_ms), Some(700));

        // Eliminar la transición personalizada limpia tanto la activa como las escenas que la usaban.
        assert!(cfg.delete_custom_transition(stinger_id));
        assert_eq!(cfg.transition, TransitionSettings::default());
        assert_eq!(cfg.scenes[1].transition, None);
    }
}

#[cfg(test)]
mod countdown_tests {
    use super::*;

    #[core::prelude::v1::test]
    fn formats_remaining_time() {
        assert_eq!(CountdownFormat::Auto.format(65), "01:05");
        assert_eq!(CountdownFormat::Auto.format(3723), "1:02:03");
        assert_eq!(CountdownFormat::HoursMinutesSeconds.format(65), "00:01:05");
        assert_eq!(CountdownFormat::MinutesSeconds.format(3723), "62:03");
        assert_eq!(CountdownFormat::Seconds.format(3723), "3723");
    }

    #[core::prelude::v1::test]
    fn start_pause_resume_and_finish() {
        let mut c = Countdown { duration_secs: 10, ..Countdown::default() };
        assert_eq!(c.display_text(0), "00:10");
        c.start(1_000);
        assert!(c.is_running(1_000));
        // Redondeo hacia arriba: a 9,5 s restantes se muestra 10.
        assert_eq!(c.remaining_secs(1_500), 10);
        assert_eq!(c.display_text(2_000), "00:09");
        c.pause(4_000);
        assert_eq!(c.state, CountdownState::Paused { remaining_ms: 7_000 });
        assert_eq!(c.display_text(60_000), "00:07", "en pausa no avanza");
        c.toggle(100_000);
        assert_eq!(c.state, CountdownState::Running { ends_at_ms: 107_000 });
        assert!(c.is_finished(107_000));
        assert!(!c.is_running(107_000));
        assert_eq!(c.display_text(200_000), "00:00");
        c.style.end_text = "¡Empezamos!".into();
        assert_eq!(c.display_text(200_000), "¡Empezamos!");
        // Terminada, «iniciar» vuelve a empezar desde la duración completa.
        c.toggle(300_000);
        assert_eq!(c.state, CountdownState::Running { ends_at_ms: 310_000 });
        c.reset();
        assert_eq!(c.display_text(400_000), "00:10");
    }

    #[core::prelude::v1::test]
    fn prefix_and_layout_texts() {
        let mut c = Countdown { duration_secs: 3600, ..Countdown::default() };
        c.style.prefix = "Empezamos en".into();
        assert_eq!(c.display_text(0), "Empezamos en 1:00:00", "el espacio se añade solo");
        c.style.prefix = "Empezamos en ".into();
        assert_eq!(c.display_text(0), "Empezamos en 1:00:00");
        assert_eq!(c.layout_texts(), vec!["Empezamos en 1:00:00".to_string()]);
        c.style.end_text = "¡Ya!".into();
        assert_eq!(c.layout_texts().len(), 2);
    }

    #[core::prelude::v1::test]
    fn old_countdowns_load_with_defaults() {
        let kind: SourceKind = serde_json::from_str(r#"{"Countdown":{"duration_secs":90}}"#).unwrap();
        let SourceKind::Countdown(c) = kind else { panic!("no es una cuenta atrás") };
        assert_eq!(c.duration_secs, 90);
        assert_eq!(c.state, CountdownState::Stopped);
        assert_eq!(c.style, CountdownStyle::default());
        assert!(c.auto_start && c.auto_reset, "activadas por defecto");
    }

    #[core::prelude::v1::test]
    fn on_shown_follows_auto_options() {
        let paused = CountdownState::Paused { remaining_ms: 4_000 };
        let shown = |auto_start, auto_reset| {
            let mut c = Countdown { duration_secs: 10, state: paused, auto_start, auto_reset, ..Countdown::default() };
            c.on_shown(1_000);
            c.state
        };
        assert_eq!(shown(true, true), CountdownState::Running { ends_at_ms: 11_000 }, "desde el principio");
        assert_eq!(shown(true, false), CountdownState::Running { ends_at_ms: 5_000 }, "reanuda");
        assert_eq!(shown(false, true), CountdownState::Stopped);
        assert_eq!(shown(false, false), paused);
    }

    #[core::prelude::v1::test]
    fn normalize_sanitizes_non_finite_values_and_duplicate_ids() {
        let mut cfg = Config::default();
        let dup_id = cfg.scenes[0].id;
        let mut s2 = Scene::new("Segunda");
        s2.id = dup_id;
        let mut src = Source::new("Texto", SourceKind::Text { text: "x".into(), size: f32::NAN, rgb: 0 }, (1920, 1080));
        src.id = dup_id;
        src.x = f32::INFINITY;
        src.w = f32::NEG_INFINITY;
        src.opacity = f32::NAN;
        s2.sources.push(src);
        cfg.scenes.push(s2);
        cfg.audio.mic_volume = f32::NAN;
        cfg.normalize();

        assert_ne!(cfg.scenes[0].id, cfg.scenes[1].id);
        assert_ne!(cfg.scenes[1].id, cfg.scenes[1].sources[0].id);
        assert!(cfg.scenes[1].sources[0].x.is_finite());
        assert!(cfg.scenes[1].sources[0].w >= 1.0 && cfg.scenes[1].sources[0].w.is_finite());
        assert_eq!(cfg.scenes[1].sources[0].opacity, 1.0);
        assert_eq!(cfg.audio.mic_volume, 1.0);
    }

    #[core::prelude::v1::test]
    fn save_seq_ignores_stale_background_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().to_path_buf());
        let mut old = Config::default();
        old.scenes[0].name = "Antigua".into();
        let old_seq = next_save_seq();

        let mut newer = old.clone();
        newer.scenes[0].name = "Nueva".into();
        newer.save().unwrap();

        // El hilo en segundo plano termina más tarde con `old_seq`: no debe pisar `newer`.
        old.save_seq(old_seq).unwrap();
        let loaded = Config::load();
        assert_eq!(loaded.scenes[0].name, "Nueva");
    }

    #[core::prelude::v1::test]
    fn add_destination_supports_multiple_channels_per_platform() {
        let mut cfg = Config::default();
        let t2 = cfg.add_destination(Platform::Twitch);
        let t3 = cfg.add_destination(Platform::Twitch);
        let k2 = cfg.add_destination(Platform::Kick);
        assert_eq!(t2.name, "Twitch 2");
        assert_eq!(t3.name, "Twitch 3");
        assert_eq!(k2.name, "Kick 2");
        assert_ne!(t2.id, t3.id);
        let twitch_count = cfg.destinations.iter().filter(|d| d.platform == Platform::Twitch).count();
        assert_eq!(twitch_count, 3);
    }

    #[core::prelude::v1::test]
    fn saved_accounts_support_multiple_channels_and_token_updates() {
        let mut cfg = Config::default();
        let a1 = TwitchAccount {
            user_id: "1".into(),
            login: "canal_uno".into(),
            display_name: "Canal Uno".into(),
            access_token: "a1".into(),
            refresh_token: "r1".into(),
        };
        let a2 = TwitchAccount {
            user_id: "2".into(),
            login: "canal_dos".into(),
            display_name: "Canal Dos".into(),
            access_token: "a2".into(),
            refresh_token: "r2".into(),
        };
        cfg.save_twitch_account(a1);
        cfg.save_twitch_account(a2);
        assert_eq!(cfg.twitch_accounts.len(), 2);
        assert_eq!(cfg.twitch.as_ref().unwrap().user_id, "2");
        assert!(cfg.update_twitch_tokens("a2_new", "r2_new"));
        assert_eq!(cfg.twitch_accounts[1].access_token, "a2_new");
        assert!(cfg.remove_twitch_account("2"));
        assert!(cfg.twitch.is_none());
        assert_eq!(cfg.twitch_accounts.len(), 1);

        let y1 = YouTubeAccount {
            channel_id: "UC1".into(),
            title: "YT Principal".into(),
            access_token: "ya1".into(),
            refresh_token: "yr1".into(),
        };
        let y2 = YouTubeAccount {
            channel_id: "UC2".into(),
            title: "YT Secundario".into(),
            access_token: "ya2".into(),
            refresh_token: "yr2".into(),
        };
        cfg.save_youtube_account(y1);
        cfg.save_youtube_account(y2);
        assert_eq!(cfg.youtube_accounts.len(), 2);
        assert!(cfg.update_youtube_tokens("ya2_new", "yr2_new"));
        assert_eq!(cfg.youtube_accounts[1].access_token, "ya2_new");
        assert!(cfg.remove_youtube_account("UC1"));
        assert_eq!(cfg.youtube_accounts.len(), 1);
        assert_eq!(cfg.youtube.as_ref().unwrap().channel_id, "UC2");
    }

    #[core::prelude::v1::test]
    fn destination_groups_toggle_sets_of_channels_exclusively() {
        let mut cfg = Config::default();
        let tw_personal = cfg.destinations.iter().find(|d| d.platform == Platform::Twitch).unwrap().id;
        let yt_personal = cfg.destinations.iter().find(|d| d.platform == Platform::YouTube).unwrap().id;
        let tw_codes = cfg.add_destination(Platform::Twitch).id;
        let yt_codes = cfg.add_destination(Platform::YouTube).id;
        let kick_codes = cfg.add_destination(Platform::Kick).id;

        for id in [tw_personal, yt_personal, tw_codes, yt_codes, kick_codes] {
            let d = cfg.destinations.iter_mut().find(|d| d.id == id).unwrap();
            d.server = "rtmps://live.example/app".into();
            d.key = format!("key-{id}");
        }

        cfg.save_twitch_account(TwitchAccount {
            user_id: "tw-p".into(),
            login: "personal".into(),
            display_name: "Personal".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
        });
        for d in &mut cfg.destinations {
            d.enabled = d.id == tw_personal || d.id == yt_personal;
        }
        let personal = cfg.save_current_as_group("Personal").unwrap();
        assert!(cfg.group_matches_current(&personal));

        cfg.save_twitch_account(TwitchAccount {
            user_id: "tw-c".into(),
            login: "codes".into(),
            display_name: "CODES".into(),
            access_token: "a2".into(),
            refresh_token: "r2".into(),
        });
        for d in &mut cfg.destinations {
            d.enabled = matches!(d.id, id if id == tw_codes || id == yt_codes || id == kick_codes);
        }
        let codes = cfg.save_current_as_group("CODES").unwrap();
        assert!(cfg.group_matches_current(&codes));
        assert!(!cfg.group_matches_current(&personal));

        // Cambiar al grupo Personal apaga automáticamente todos los de CODES y enciende los de Personal.
        let applied = cfg.apply_destination_group(personal.id).unwrap();
        assert_eq!(applied.twitch_user_id.as_deref(), Some("tw-p"));
        let active: Vec<u64> = cfg.destinations.iter().filter(|d| d.enabled).map(|d| d.id).collect();
        assert_eq!(active.len(), 2);
        assert!(active.contains(&tw_personal) && active.contains(&yt_personal));

        // Cambiar al grupo CODES hace lo inverso.
        let applied = cfg.apply_destination_group(codes.id).unwrap();
        assert_eq!(applied.twitch_user_id.as_deref(), Some("tw-c"));
        let active: Vec<u64> = cfg.destinations.iter().filter(|d| d.enabled).map(|d| d.id).collect();
        assert!(active.contains(&tw_codes) && active.contains(&yt_codes) && active.contains(&kick_codes));
        assert!(!active.contains(&tw_personal) && !active.contains(&yt_personal));

        // Actualizar grupo y eliminar destino limpia referencias.
        cfg.prune_destination_from_groups(kick_codes);
        assert!(!cfg.destination_groups.iter().find(|g| g.id == codes.id).unwrap().destination_ids.contains(&kick_codes));
        assert!(cfg.remove_destination_group(personal.id));
        assert_eq!(cfg.destination_groups.len(), 1);
    }
}
