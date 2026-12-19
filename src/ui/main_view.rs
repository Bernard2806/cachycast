//! Ventana principal: barra superior, preview interactivo y paneles inferiores.
//!
//! El preview vive en su propia vista: sólo ella se repinta a 30/60 fps; el
//! resto de la ventana queda cacheado y no consume CPU mientras no cambie.

use super::clipboard::{self, Clip};
use super::dialogs;
use super::history::{self, History};
use super::palette;
use super::settings;
use super::chat::Chat;
use super::live_panel::LivePanel;
use super::meters::{self, Meters};
use super::twitch::Twitch;
use super::update::Updater;
use super::youtube::YouTube;
use super::{CopyItem, PasteItem, Redo, Undo};
use super::{
    AppIcon, DeleteSelected, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, OpenSettings, ShowAbout, ToggleRecord,
    ToggleStream, ToggleChatPanel, ChatZoomIn, ChatZoomOut, format_bytes, format_clock, steady,
};
use super::{Scene1, Scene2, Scene3, Scene4, Scene5, Scene6, Scene7, Scene8, Scene9};
use crate::config::{
    Canvas, Config, Countdown, CountdownState, CountdownStyle, Crop, CustomTransition, Destination, MouseAction,
    MouseBinding, Platform, Rect, Scene, SceneTransition, Source,
    FRAME_RATES, SourceKind, TRANSITION_DURATIONS, TransitionKind, now_ms,
};
use crate::engine::compositor;
use crate::engine::devices::{self, DeviceInfo, ShareableContent};
use crate::engine::enhanced::EnhancedState;
use crate::engine::{DestState, DestStats, Engine, FrameHealth, Stats};
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{
    ResizablePanel, ResizablePanelEvent, ResizableState, h_resizable, resizable_panel, resize_handle,
};
use gpui_kit::base::{InteractiveElementExt as _, ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, TitleBar,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use arrayvec::ArrayVec;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// `MIDULIVE_DEBUG_UI`: traza ticks y repintados del preview. Se lee una vez
/// (consultar el entorno en cada frame toma un cerrojo global y reserva memoria).
fn debug_ui() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("MIDULIVE_DEBUG_UI").is_some());
    *ON
}

/// Altura por defecto del panel inferior (sin la barra de estado).
const DOCK_HEIGHT: f32 = 268.;
const DOCK_MIN_HEIGHT: f32 = 160.;
/// Lo mínimo que se deja al preview al agrandar el panel inferior.
const PREVIEW_MIN_HEIGHT: f32 = 140.;
const STATUS_HEIGHT: f32 = 28.;
pub(crate) const TOP_HEIGHT: f32 = 40.;
const STAGE_PADDING: f32 = 18.;
const HANDLE: f32 = 9.;

// Bordes que mueve un tirador (máscara de bits).
pub(super) const LEFT: u8 = 1;
pub(super) const TOP: u8 = 2;
pub(super) const RIGHT: u8 = 4;
pub(super) const BOTTOM: u8 = 8;

/// Recorte y caja resultantes de arrastrar los bordes `edges` de una fuente de
/// tamaño original `native` un desplazamiento `delta` en píxeles de lienzo.
pub(super) fn drag_crop(edges: u8, delta: (f32, f32), native: (f32, f32), rect: Rect, crop: Crop) -> (Rect, Crop) {
    // El recorte va en píxeles originales: se convierte con la escala de la fuente.
    let (_, scale) = crate::config::contain(rect, crop.visible(native));
    let (ux, uy) = (delta.0 / scale.max(1e-6), delta.1 / scale.max(1e-6));
    let start = crop.clamped(native);
    let mut next = start;
    // Cada borde arrastrado choca contra el opuesto, que no se mueve.
    let room = |fixed: f32, size: f32| (size - fixed - crate::config::MIN_VISIBLE).max(0.);
    if edges & LEFT != 0 {
        next.left = (start.left + ux).clamp(0., room(start.right, native.0));
    }
    if edges & RIGHT != 0 {
        next.right = (start.right - ux).clamp(0., room(start.left, native.0));
    }
    if edges & TOP != 0 {
        next.top = (start.top + uy).clamp(0., room(start.bottom, native.1));
    }
    if edges & BOTTOM != 0 {
        next.bottom = (start.bottom - uy).clamp(0., room(start.top, native.1));
    }
    let next = next.clamped(native);
    (start.recrop_rect(next, rect, native), next)
}

/// Tiradores de la caja de selección: posición y bordes que arrastran.
/// Las esquinas van primero para que ganen si se solapan con un lateral.
fn handles((x, y, w, h): Rect) -> [((f32, f32), u8); 8] {
    [
        ((x, y), LEFT | TOP),
        ((x + w, y), RIGHT | TOP),
        ((x, y + h), LEFT | BOTTOM),
        ((x + w, y + h), RIGHT | BOTTOM),
        ((x + w / 2., y), TOP),
        ((x + w / 2., y + h), BOTTOM),
        ((x, y + h / 2.), LEFT),
        ((x + w, y + h / 2.), RIGHT),
    ]
}

#[derive(Clone, Copy, PartialEq)]
enum DragKind {
    Move,
    /// Escala la fuente desde los bordes indicados.
    Resize(u8),
    /// Recorta la fuente (de tamaño original conocido) por los bordes indicados.
    Crop(u8, (f32, f32)),
}

struct Drag {
    id: u64,
    kind: DragKind,
    start_mouse: (f32, f32),
    start_rect: Rect,
    start_crop: Crop,
}

/// Estado de la aplicación y toda la lógica de edición. No es una vista.
pub struct MainView {
    pub config: Config,
    pub engine: Engine,
    pub selected: Option<u64>,
    pub stats: Stats,
    /// Micrófonos conectados y el predeterminado del sistema (se refrescan cada segundo).
    pub mics: Vec<DeviceInfo>,
    pub default_mic: Option<DeviceInfo>,
    drag: Option<Drag>,
    dirty: bool,
    /// Hay un guardado en segundo plano en curso: el siguiente espera a que
    /// acabe, para que uno antiguo nunca quede escrito encima de otro más nuevo.
    saving: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Micros y predeterminado leídos en segundo plano (ver `tick`), y si hay
    /// una lectura en curso.
    device_probe: std::sync::Arc<parking_lot::Mutex<Option<(Vec<DeviceInfo>, Option<DeviceInfo>)>>>,
    probing: std::sync::Arc<std::sync::atomic::AtomicBool>,
    save_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) enumerating_devices: bool,
    mic_slider: Entity<SliderState>,
    system_slider: Entity<SliderState>,
    history: History,
    /// Pantallas conectadas en la última comprobación (`sync_displays`).
    displays_seen: Vec<u32>,
    clipboard: Option<Clip>,
    /// Panel con el que se interactuó por última vez: decide qué copia ⌘C.
    target: EditTarget,
    /// Cuentas atrás de todas las escenas y si se ven ahora mismo.
    countdowns_shown: HashMap<u64, bool>,
    /// Chat combinado de Twitch y YouTube.
    pub chat: Entity<Chat>,
    /// Sesión de Twitch: inicio de sesión, chat e información del canal.
    pub twitch: Entity<Twitch>,
    /// Sesión de YouTube: inicio de sesión y chat.
    pub youtube: Entity<YouTube>,
    /// Versiones nuevas de la app: el botón «Actualizar» de la barra superior.
    pub updater: Entity<Updater>,
    /// Mensaje del chat que se muestra ahora en el directo.
    pub chat_highlight: Option<crate::config::ChatHighlight>,
    /// Lienzo que se edita en el preview (ver `editing_canvas`).
    pub editing: Canvas,
    /// Espectadores en directo según cada plataforma (`None`: sin dato).
    pub viewers: Viewers,
    /// Se notifica cada segundo (CPU, memoria y fps de la barra de estado). El
    /// resto de vistas sólo se repinta si cambia algo más (ver `tick`).
    pub ticker: Entity<Ticker>,
    /// Se notifica al arrastrar en el preview: sólo cambia el recuadro de la
    /// selección, así que no hace falta reconstruir el resto de la ventana.
    pub preview_signal: Entity<Ticker>,
    /// En directo, cada segundo: reloj, kbps y estado de los destinos. Sólo la
    /// observan las vistas que los muestran; el resto de la ventana no se rehace.
    pub live_signal: Entity<Ticker>,
    /// Al arrastrar el volumen del mezclador: sólo repinta la columna del mezclador.
    pub audio_signal: Entity<Ticker>,
    /// Cuentas atrás en marcha en el último tick: al terminar una cambia su botón.
    running_countdowns: Vec<u64>,
    /// Captura de los botones extra del ratón; se crea al asignar el primero.
    mouse_hook: Option<::platform::input::MouseButtonHook>,
    /// Ajustes → Ratón espera a que se pulse el botón que se va a asignar.
    pub mouse_learning: bool,
    /// Escena en pantalla y la anterior, para «volver a la escena de antes».
    scene_now: u64,
    scene_before: Option<u64>,
    _subs: Vec<Subscription>,
}

/// Señal sin estado: de un segundo para la barra de estado o de arrastre para el preview.
pub struct Ticker;

/// Espectadores en directo que informan Twitch y YouTube.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewers {
    pub twitch: Option<u64>,
    pub youtube: Option<u64>,
}


#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTarget {
    Scenes,
    Sources,
}

impl MainView {
    fn new(config: Config, engine: Engine, cx: &mut Context<Self>) -> Self {
        let mic_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.mic_volume));
        let system_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.system_volume));
        let subs = vec![
            cx.subscribe(&mic_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.mic_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.mic_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
            cx.subscribe(&system_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.system_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.system_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
        ];

        // Estadísticas, dispositivos de audio y guardado (1 Hz). Los vúmetros van aparte (`meters`).
        cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                tick += 1;
                if debug_ui() {
                    eprintln!("[ui] tick {tick}");
                }
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let active_scene = config.active_scene;
        let history = History::new(&config.scenes, config.active_scene);
        let countdowns_shown = countdowns_shown(&config);
        let weak = cx.weak_entity();
        let chat = cx.new(|cx| Chat::new(weak.clone(), engine.clone(), &config.ui, cx));
        let twitch = cx.new(|_| Twitch::new(weak.clone(), chat.clone()));
        let youtube = cx.new(|_| YouTube::new(weak.clone(), chat.clone()));
        let updater = cx.new(|_| Updater::new(config.check_updates, weak));
        let ticker = cx.new(|_| Ticker);
        let preview_signal = cx.new(|_| Ticker);
        let live_signal = cx.new(|_| Ticker);
        let audio_signal = cx.new(|_| Ticker);
        let mut this = Self {
            config,
            engine,
            selected: None,
            stats: Stats::default(),
            mics: devices::list_microphones(),
            default_mic: devices::default_microphone(),
            drag: None,
            dirty: false,
            saving: Default::default(),
            device_probe: Default::default(),
            probing: Default::default(),
            save_failed: Default::default(),
            enumerating_devices: false,
            mic_slider,
            system_slider,
            history,
            displays_seen: Vec::new(),
            clipboard: None,
            target: EditTarget::Sources,
            countdowns_shown,
            chat,
            twitch,
            youtube,
            updater,
            chat_highlight: None,
            editing: Canvas::Main,
            viewers: Viewers::default(),
            ticker,
            preview_signal,
            live_signal,
            audio_signal,
            running_countdowns: Vec::new(),
            mouse_hook: None,
            mouse_learning: false,
            scene_now: active_scene,
            scene_before: None,
            _subs: subs,
        };
        this.engine.set_preview_canvases(this.shown_canvases());
        this.apply_mouse_buttons(cx);
        this
    }

    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        self.sync_displays(cx);
        let stats = self.engine.stats();
        // Los dispositivos se consultan en segundo plano: AVFoundation puede
        // tardar mientras se conecta uno (Bluetooth, USB) y aquí congelaría la
        // ventana. Lo leído llega en el siguiente tick.
        let probed = self.device_probe.lock().take();
        let (mics, default_mic) = probed.unwrap_or_else(|| (self.mics.clone(), self.default_mic.clone()));
        if !self.probing.swap(true, std::sync::atomic::Ordering::AcqRel) {
            let (engine, slot, probing) = (self.engine.clone(), self.device_probe.clone(), self.probing.clone());
            cx.background_spawn(async move {
                crate::engine::sys::autoreleasepool(|| {
                    // Sigue al micro elegido cuando se enchufa y vuelve al predeterminado si se desenchufa.
                    engine.check_audio_devices();
                    *slot.lock() = Some((devices::list_microphones(), devices::default_microphone()));
                });
                probing.store(false, std::sync::atomic::Ordering::Release);
            })
            .detach();
        }
        let running = self.running_countdowns();
        // En directo cambian cada segundo el reloj, los kbps y el estado de los
        // destinos: sólo se rehacen las vistas que los muestran (`live_signal`).
        // La barra de estado (CPU, memoria, fps) sigue a `ticker`. El resto de
        // la ventana sólo al empezar o terminar el directo o si cambia otra cosa.
        let live = stats.streaming || stats.recording || self.stats.streaming || self.stats.recording;
        let changed = stats.streaming != self.stats.streaming
            || stats.recording != self.stats.recording
            || stats.frames_failed != self.stats.frames_failed
            || mics != self.mics
            || default_mic != self.default_mic
            || running != self.running_countdowns;
        self.stats = stats;
        self.mics = mics;
        self.default_mic = default_mic;
        self.running_countdowns = running;
        if self.save_failed.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.dirty = true;
        }
        if self.dirty && !self.saving.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.dirty = false;
            let config = self.config.clone();
            let seq = crate::config::next_save_seq();
            let saving = self.saving.clone();
            let save_failed = self.save_failed.clone();
            cx.background_spawn(async move {
                if let Err(e) = config.save_seq(seq) {
                    log::warn!("No se pudo guardar la configuración: {e}");
                    save_failed.store(true, std::sync::atomic::Ordering::Release);
                }
                saving.store(false, std::sync::atomic::Ordering::Release);
            })
            .detach();
        }
        if changed {
            cx.notify();
        } else if live {
            self.live_signal.update(cx, |_, cx| cx.notify());
        }
        self.ticker.update(cx, |_, cx| cx.notify());
    }

    /// Ids de las cuentas atrás que siguen en marcha (en todas las escenas).
    fn running_countdowns(&self) -> Vec<u64> {
        let now = now_ms();
        self.config
            .scenes
            .iter()
            .flat_map(|scene| &scene.sources)
            .filter(|s| matches!(&s.kind, SourceKind::Countdown(c) if c.is_running(now)))
            .map(|s| s.id)
            .collect()
    }

    /// Tamaño del lienzo que se edita.
    pub fn canvas(&self) -> (u32, u32) {
        self.config.canvas_size(self.editing_canvas())
    }

    /// Lienzo que se edita: uno de los que se ven en el preview.
    pub fn editing_canvas(&self) -> Canvas {
        let shown = self.shown_canvases();
        if shown.contains(&self.editing) { self.editing } else { shown[0] }
    }

    /// Lienzos que se ven en el preview, en orden: el vertical sólo si está
    /// activado, y nunca ninguno.
    pub fn shown_canvases(&self) -> &'static [Canvas] {
        let hidden = &self.config.ui.hidden_canvases;
        if !self.config.vertical.enabled {
            return &[Canvas::Main];
        }
        match (hidden.contains(&Canvas::Main), hidden.contains(&Canvas::Vertical)) {
            (true, false) => &[Canvas::Vertical],
            (false, true) => &[Canvas::Main],
            _ => &Canvas::ALL,
        }
    }

    /// Lienzos visibles con su tamaño, tal como los reparte el preview.
    fn shown_canvas_sizes(&self) -> ArrayVec<(Canvas, (u32, u32)), 2> {
        self.shown_canvases().iter().map(|&c| (c, self.config.canvas_size(c))).collect()
    }

    /// Cambia el lienzo que se edita (sólo entre los que se ven).
    pub fn set_editing(&mut self, canvas: Canvas, cx: &mut Context<Self>) {
        if self.editing_canvas() != canvas && self.shown_canvases().contains(&canvas) {
            self.editing = canvas;
            self.drag = None;
            cx.notify();
        }
    }

    /// Muestra u oculta un lienzo en el preview. Siempre queda al menos uno y
    /// el que se muestra pasa a ser el que se edita.
    pub fn toggle_canvas_shown(&mut self, canvas: Canvas, cx: &mut Context<Self>) {
        if !self.config.vertical.enabled {
            return;
        }
        let shown = self.shown_canvases();
        let hidden = &mut self.config.ui.hidden_canvases;
        if shown.contains(&canvas) {
            if shown.len() == 1 {
                return;
            }
            hidden.push(canvas);
        } else {
            hidden.retain(|c| *c != canvas);
            self.editing = canvas;
        }
        self.drag = None;
        self.engine.set_preview_canvases(self.shown_canvases());
        self.settings_changed(cx);
    }

    /// Tras cambiar los ajustes del lienzo vertical: da posición vertical a las
    /// fuentes que no la tengan y avisa al motor.
    pub fn vertical_changed(&mut self, cx: &mut Context<Self>) {
        let vertical = &self.config.vertical;
        self.engine.set_vertical(vertical.enabled.then_some((vertical.width, vertical.height)));
        if vertical.enabled {
            self.config.ensure_vertical_layouts();
            self.engine.set_scene(self.config.active_scene());
        }
        self.engine.set_preview_canvases(self.shown_canvases());
        self.refresh_chat_feed(cx);
        self.drag = None;
        self.dirty = true;
        cx.notify();
    }

    /// Enciende o apaga el lienzo vertical. Al encenderlo, Instagram y TikTok
    /// pasan a él; al apagarlo, se desactivan los destinos que sólo tienen
    /// sentido en vertical (como una segunda señal de YouTube).
    pub fn set_vertical_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.vertical.enabled = on;
        for dest in self.config.destinations.iter_mut() {
            if on && dest.platform.is_vertical() {
                dest.canvas = Canvas::Vertical;
            }
            if !on && dest.needs_vertical() {
                dest.enabled = false;
            }
        }
        self.vertical_changed(cx);
    }

    /// Activa o desactiva un destino, también en pleno directo: se suma al
    /// momento y, para quitarlo, se pide confirmación. Un destino del lienzo
    /// vertical enciende ese lienzo.
    pub fn set_destination_enabled(&mut self, id: u64, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = self.config.destinations.iter().find(|d| d.id == id).cloned() else { return };
        let streaming = self.engine.is_streaming();
        if on {
            if !dest.is_configured() {
                // Sin clave no se puede activar: se abre su configuración, desplegada.
                settings::open_destination(self, id, window, cx);
                return;
            }
            if dest.needs_vertical() && !self.config.vertical.enabled {
                self.set_vertical_enabled(true, cx);
            }
            self.set_dest_flag(id, true);
            if streaming && let Err(error) = self.engine.add_destination(&dest, &self.config) {
                self.set_dest_flag(id, false);
                window.push_notification(
                    Notification::error(format!("{error:#}"))
                        .title(trf!("No se pudo emitir a {}", "Couldn't stream to {}", dest.name)),
                    cx,
                );
            }
            self.stats = self.engine.stats();
            self.settings_changed(cx);
            return;
        }
        let sending: Vec<u64> = if streaming { self.engine.stats().dests.iter().map(|d| d.id).collect() } else { Vec::new() };
        if !sending.contains(&id) {
            self.set_dest_flag(id, false);
            self.settings_changed(cx);
            return;
        }
        let last = sending.iter().all(|other| *other == id);
        let (title, detail, confirm) = if last {
            (
                tr("¿Detener la transmisión?", "Stop streaming?").to_string(),
                trf!("{} es el único destino en directo.", "{} is the only live destination.", dest.name),
                tr("Detener", "Stop"),
            )
        } else {
            (
                trf!("¿Dejar de emitir a {}?", "Stop streaming to {}?", dest.name),
                tr("El resto de destinos sigue en directo.", "The other destinations stay live.").to_string(),
                tr("Dejar de emitir", "Stop streaming"),
            )
        };
        let answer =
            window.prompt(PromptLevel::Warning, &title, Some(&detail), &[confirm, tr("Cancelar", "Cancel")], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |m, window, cx| {
                m.set_dest_flag(id, false);
                if last && m.engine.is_streaming() {
                    m.toggle_stream(window, cx);
                } else {
                    m.engine.remove_destination(id);
                    m.stats = m.engine.stats();
                }
                m.settings_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    fn set_dest_flag(&mut self, id: u64, enabled: bool) {
        if let Some(dest) = self.config.destinations.iter_mut().find(|d| d.id == id) {
            dest.enabled = enabled && dest.is_configured();
        }
    }

    /// Activa el grupo de destinos `id` (encendiendo sus canales y apagando el resto)
    /// y cambia a las cuentas de Twitch/YouTube asociadas si siguen guardadas.
    pub fn apply_destination_group(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_streaming() {
            window.push_notification(
                Notification::warning(tr(
                    "Detén la transmisión antes de cambiar de grupo de destinos.",
                    "Stop streaming before switching destination groups.",
                )),
                cx,
            );
            return;
        }
        let Some(applied) = self.config.apply_destination_group(id) else {
            return;
        };
        if applied.needs_vertical && !self.config.vertical.enabled {
            self.set_vertical_enabled(true, cx);
        }
        let switch_twitch = applied.twitch_user_id.filter(|uid| {
            self.config.twitch_accounts.iter().any(|a| a.user_id == *uid)
                && self.config.twitch.as_ref().is_none_or(|a| a.user_id != *uid)
        });
        let switch_youtube = applied.youtube_channel_id.filter(|cid| {
            self.config.youtube_accounts.iter().any(|a| a.channel_id == *cid)
                && self.config.youtube.as_ref().is_none_or(|a| a.channel_id != *cid)
        });
        if switch_twitch.is_some() || switch_youtube.is_some() {
            let twitch = self.twitch.downgrade();
            let youtube = self.youtube.downgrade();
            cx.defer(move |cx| {
                if let Some(uid) = switch_twitch {
                    let _ = twitch.update(cx, |t, cx| t.switch_account(&uid, cx));
                }
                if let Some(cid) = switch_youtube {
                    let _ = youtube.update(cx, |y, cx| y.switch_account(&cid, cx));
                }
            });
        }
        self.settings_changed(cx);
    }

    pub fn set_transition(&mut self, kind: Option<TransitionKind>, duration_ms: Option<u32>, cx: &mut Context<Self>) {
        if let Some(kind) = kind {
            self.config.transition.kind = kind;
            if kind != TransitionKind::Stinger {
                self.config.transition.custom_id = None;
                self.config.transition.stinger = None;
            }
        }
        if let Some(ms) = duration_ms {
            self.config.transition.duration_ms = ms;
            if let Some(id) = self.config.transition.custom_id
                && let Some(custom) = self.config.transitions.iter_mut().find(|t| t.id == id)
                && custom.kind != TransitionKind::Stinger
            {
                custom.duration_ms = ms;
                self.engine.set_custom_transitions(self.config.transitions.clone());
            }
        }
        self.engine.set_transition(self.config.transition.clone());
        self.dirty = true;
        cx.notify();
    }

    pub fn select_custom_transition(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.config.select_custom_transition(id) {
            self.engine.set_transition(self.config.transition.clone());
            self.dirty = true;
            cx.notify();
        }
    }

    pub fn upsert_custom_transition(&mut self, custom: CustomTransition, cx: &mut Context<Self>) {
        self.config.upsert_custom_transition(custom);
        self.engine.set_custom_transitions(self.config.transitions.clone());
        self.engine.set_transition(self.config.transition.clone());
        self.dirty = true;
        cx.notify();
    }

    pub fn delete_custom_transition(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.config.delete_custom_transition(id) {
            self.engine.set_custom_transitions(self.config.transitions.clone());
            self.engine.set_transition(self.config.transition.clone());
            self.dirty = true;
            cx.notify();
        }
    }

    pub fn set_scene_transition(&mut self, scene_id: u64, transition: Option<SceneTransition>, cx: &mut Context<Self>) {
        if let Some(scene) = self.config.scenes.iter_mut().find(|s| s.id == scene_id) {
            scene.transition = transition;
            self.dirty = true;
            cx.notify();
        }
    }

    pub fn set_viewers(&mut self, platform: Platform, count: Option<u64>, cx: &mut Context<Self>) {
        let slot = match platform {
            Platform::Twitch => &mut self.viewers.twitch,
            Platform::YouTube => &mut self.viewers.youtube,
            _ => return,
        };
        if *slot != count {
            *slot = count;
            cx.notify();
        }
    }

    pub fn is_live(&self) -> bool {
        self.engine.is_streaming() || self.engine.is_recording()
    }

    pub fn has_chat_accounts(&self) -> bool {
        self.config.twitch.is_some() || self.config.youtube.is_some()
    }

    pub fn toggle_chat_panel(&mut self, cx: &mut Context<Self>) {
        if self.has_chat_accounts() {
            self.config.ui.twitch_panel = !self.config.ui.twitch_panel;
            self.settings_changed(cx);
        }
    }

    /// Agranda (o reduce) la letra del chat.
    pub fn zoom_chat(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.config.ui.chat_zoom = (self.config.ui.chat_zoom + steps).clamp(-3, 10);
        self.chat_look_changed(cx);
    }

    /// Tras cambiar el aspecto del chat en `config.ui`.
    pub fn chat_look_changed(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.set_look(&self.config.ui, cx));
        self.settings_changed(cx);
    }

    /// Muestra (o quita) un mensaje del chat en el directo. Si la escena activa
    /// no tiene fuente «Chat individual», se añade una abajo a la izquierda.
    pub fn show_chat_highlight(&mut self, highlight: Option<crate::config::ChatHighlight>, cx: &mut Context<Self>) {
        self.engine.set_chat_highlight(highlight.clone());
        let missing =
            highlight.is_some() && !self.config.active_scene().sources.iter().any(|s| matches!(s.kind, SourceKind::Chat(_)));
        self.chat_highlight = highlight;
        if missing {
            let selected = self.selected;
            self.add_source(tr("Chat individual", "Chat message").into(), SourceKind::Chat(Default::default()), cx);
            // Que aparezca no debe quitar la selección con la que se estaba trabajando.
            self.selected = selected;
        }
        cx.notify();
    }

    // ----- cambios -----

    // La escena puede cambiar dentro de una actualización del propio chat.
    fn refresh_chat_feed(&self, cx: &mut Context<Self>) {
        let chat = self.chat.downgrade();
        cx.defer(move |cx| {
            chat.update(cx, |chat, _| chat.update_feeds()).ok();
        });
    }

    /// Tras modificar la escena activa: actualiza el motor, lo apunta en el
    /// historial de deshacer y marca para guardar.
    pub fn scene_changed(&mut self, cx: &mut Context<Self>) {
        self.note_scene_switch();
        self.countdowns_on_shown();
        self.history.record(&self.config.scenes, self.config.active_scene, true);
        self.engine.set_scenes(&self.config.scenes);
        self.engine.set_scene(self.config.active_scene());
        self.refresh_chat_feed(cx);
        self.dirty = true;
        cx.notify();
    }

    /// Al cambiar las pantallas conectadas, pone al día las capturas: macOS da
    /// otro id a la que se apaga y vuelve, y se reconoce por su UUID. Las de
    /// antes, sin UUID, lo toman de la pantalla que tienen si está conectada.
    /// No es una edición: no deja paso de deshacer.
    fn sync_displays(&mut self, cx: &mut Context<Self>) {
        let ids = ::platform::cg::active_displays();
        if ids == self.displays_seen {
            return;
        }
        let displays: Vec<(u32, String)> = ids.iter().map(|&id| (id, ::platform::cg::display_uuid(id))).collect();
        self.displays_seen = ids;
        let mut changed = false;
        for source in self.config.scenes.iter_mut().flat_map(|s| &mut s.sources) {
            changed |= source.sync_display(&displays);
        }
        if !changed {
            return;
        }
        self.history.patch(|source| source.sync_display(&displays));
        self.engine.set_scenes(&self.config.scenes);
        self.engine.set_scene(self.config.active_scene());
        self.dirty = true;
        cx.notify();
    }

    // ----- deshacer, rehacer, copiar y pegar -----

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        // Lo que aún no se hubiera registrado (p. ej. un arrastre a medias) es el último paso.
        self.history.record(&self.config.scenes, self.config.active_scene, false);
        if let Some(step) = self.history.undo() {
            self.restore(step, cx);
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        self.history.record(&self.config.scenes, self.config.active_scene, false);
        if let Some(step) = self.history.redo() {
            self.restore(step, cx);
        }
    }

    fn restore(&mut self, step: history::Step, cx: &mut Context<Self>) {
        let mut scenes = step.scenes;
        history::keep_countdown_state(&mut scenes, &self.config.scenes);
        let prev = std::mem::replace(&mut self.config.scenes, scenes);
        // Un paso anterior a activar el lienzo vertical no tiene sus posiciones.
        self.config.ensure_vertical_layouts();
        let current = (self.config.active_scene, self.selected);
        (self.config.active_scene, self.selected) =
            history::focus_after(&prev, &self.config.scenes, current, step.active_scene);
        self.scene_changed(cx);
    }

    pub fn has_clip(&self) -> bool {
        self.clipboard.is_some()
    }

    /// ⌘C: la fuente seleccionada si se estaba trabajando con fuentes; si no, la escena activa.
    fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected.filter(|_| self.target == EditTarget::Sources) {
            Some(id) => self.copy_source(id, window, cx),
            None => self.copy_scene(self.config.active_scene, window, cx),
        }
    }

    pub fn copy_scene(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.config.scenes.iter().find(|s| s.id == id) else { return };
        self.set_clip(Clip::Scene(scene.clone()), window, cx);
    }

    pub fn copy_source(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // La fuente completa, con su posición en cada lienzo.
        let Some(source) = self.config.active_scene().sources.iter().find(|s| s.id == id) else { return };
        self.set_clip(Clip::Source(source.clone()), window, cx);
    }

    fn set_clip(&mut self, clip: Clip, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(Notification::info(trf!("{} copiada", "{} copied", clip.label())), cx);
        self.clipboard = Some(clip);
        cx.notify();
    }

    /// ⌘V: una escena se pega tras la activa; una fuente, encima de todo en la escena activa.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        match self.clipboard.clone() {
            Some(Clip::Scene(scene)) => self.paste_scene(&scene, cx),
            Some(Clip::Source(source)) => self.paste_source(&source, cx),
            None => {}
        }
    }

    fn paste_scene(&mut self, scene: &Scene, cx: &mut Context<Self>) {
        let copy = clipboard::scene_for(&self.config.scenes, scene);
        let at = self.config.scenes.iter().position(|s| s.id == self.config.active_scene).map_or(0, |ix| ix + 1);
        self.config.active_scene = copy.id;
        self.config.scenes.insert(at.min(self.config.scenes.len()), copy);
        self.selected = None;
        self.target = EditTarget::Scenes;
        self.scene_changed(cx);
    }

    fn paste_source(&mut self, source: &Source, cx: &mut Context<Self>) {
        let copy = clipboard::source_for(self.config.active_scene(), source);
        self.selected = Some(copy.id);
        self.config.active_scene_mut().sources.push(copy);
        self.target = EditTarget::Sources;
        self.scene_changed(cx);
    }

    /// Clic en una fila de escena: la activa y hace que ⌘C copie escenas.
    fn focus_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Scenes;
        self.select_scene(id, cx);
        cx.notify();
    }

    /// Clic en una fila de fuente: la selecciona y hace que ⌘C copie fuentes.
    fn focus_source(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        self.selected = Some(id);
        cx.notify();
    }

    pub fn audio_changed(&mut self, cx: &mut Context<Self>) {
        self.engine.apply_audio(&self.config.audio);
        self.dirty = true;
        cx.notify();
    }

    fn audio_volume_dragging(&mut self, cx: &mut Context<Self>) {
        self.engine.apply_audio(&self.config.audio);
        self.dirty = true;
        self.audio_signal.update(cx, |_, cx| cx.notify());
    }

    pub fn video_changed(&mut self, cx: &mut Context<Self>) {
        self.engine.set_video(&self.config.video);
        self.dirty = true;
        cx.notify();
    }

    /// Cambia los fps del lienzo. Como en Ajustes → Vídeo, no mientras se
    /// emite o se graba: el motor no los aplicaría y la configuración mentiría.
    pub fn set_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        if self.is_live() || self.config.video.fps == fps {
            return;
        }
        self.config.video.fps = fps;
        self.video_changed(cx);
    }

    pub fn toggle_eco_preview(&mut self, cx: &mut Context<Self>) {
        self.config.video.eco_preview = !self.config.video.eco_preview;
        self.video_changed(cx);
    }

    pub fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        cx.notify();
    }

    pub fn save_now(&mut self) {
        self.dirty = false;
        if let Err(e) = self.config.save() {
            log::warn!("No se pudo guardar la configuración: {e}");
        }
    }

    // ----- escenas -----

    fn select_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.config.active_scene != id {
            self.config.active_scene = id;
            self.selected = None;
            self.scene_changed(cx);
        }
    }

    /// La siguiente de la lista (o la anterior, con `step` -1), dando la vuelta.
    pub(super) fn step_scene(&mut self, step: isize, cx: &mut Context<Self>) {
        let scenes = &self.config.scenes;
        let current = scenes.iter().position(|s| s.id == self.config.active_scene);
        if let Some(i) = current {
            let next = (i as isize + step).rem_euclid(scenes.len() as isize) as usize;
            self.select_scene(scenes[next].id, cx);
        }
    }

    /// Apunta qué escena había antes si la activa ha cambiado (por cualquier
    /// camino: clic, atajo, deshacer, borrar…).
    fn note_scene_switch(&mut self) {
        if self.config.active_scene != self.scene_now {
            self.scene_before = Some(self.scene_now);
            self.scene_now = self.config.active_scene;
        }
    }

    /// Vuelve a la escena que estaba antes; otra vez, a la de ahora.
    pub(super) fn last_scene(&mut self, cx: &mut Context<Self>) {
        self.note_scene_switch();
        let before = self.scene_before.filter(|id| self.config.scenes.iter().any(|s| s.id == *id));
        if let Some(id) = before {
            self.select_scene(id, cx);
        }
    }

    /// Inicia las cuentas atrás de la escena activa o, si alguna corre, las pausa.
    fn toggle_countdowns(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let countdowns: Vec<(u64, bool)> = self
            .config
            .active_scene()
            .sources
            .iter()
            .filter_map(|s| match &s.kind {
                SourceKind::Countdown(c) => Some((s.id, c.is_running(now))),
                _ => None,
            })
            .collect();
        let pause = countdowns.iter().any(|(_, running)| *running);
        for (id, running) in countdowns {
            if running == pause {
                self.edit_countdown(id, |c| c.toggle(now), cx);
            }
        }
    }

    pub fn run_mouse_action(&mut self, action: MouseAction, cx: &mut Context<Self>) {
        match action {
            MouseAction::NextScene => self.step_scene(1, cx),
            MouseAction::PreviousScene => self.step_scene(-1, cx),
            MouseAction::LastScene => self.last_scene(cx),
            MouseAction::Scene(id) => {
                if self.config.scenes.iter().any(|s| s.id == id) {
                    self.select_scene(id, cx);
                }
            }
            MouseAction::ToggleMic => {
                self.config.audio.mic_muted = !self.config.audio.mic_muted;
                self.audio_changed(cx);
            }
            MouseAction::ToggleSystemAudio => {
                self.config.audio.system_muted = !self.config.audio.system_muted;
                self.audio_changed(cx);
            }
            MouseAction::ToggleCountdowns => self.toggle_countdowns(cx),
            MouseAction::ClearChatHighlight => {
                if self.chat_highlight.is_some() {
                    self.show_chat_highlight(None, cx);
                }
            }
        }
    }

    /// Pulsación de un botón extra del ratón (llega del hilo del event tap).
    pub(super) fn mouse_button_pressed(&mut self, button: i64, cx: &mut Context<Self>) {
        if self.mouse_learning {
            self.mouse_learning = false;
            if !self.config.mouse_buttons.iter().any(|b| b.button == button) {
                self.config.mouse_buttons.push(MouseBinding { button, action: MouseAction::NextScene });
            }
            self.apply_mouse_buttons(cx);
            self.settings_changed(cx);
            return;
        }
        if let Some(binding) = self.config.mouse_buttons.iter().find(|b| b.button == button).copied() {
            self.run_mouse_action(binding.action, cx);
        }
    }

    /// Ajustes → Ratón: el siguiente botón extra que se pulse se asigna.
    pub fn learn_mouse_button(&mut self, on: bool, cx: &mut Context<Self>) {
        self.mouse_learning = on;
        self.apply_mouse_buttons(cx);
        cx.notify();
    }

    /// Cambia el idioma de la interfaz: menús y ventanas salen ya en el nuevo.
    pub fn set_language(&mut self, language: crate::i18n::Language, cx: &mut Context<Self>) {
        self.config.ui.language = language;
        crate::i18n::apply(language);
        super::set_menus(cx);
        self.settings_changed(cx);
        cx.refresh_windows();
    }

    /// Ajustes → General: los avisos de macOS no salen en las capturas.
    pub fn set_hide_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.hide_notifications = on;
        self.engine.set_hide_notifications(on);
        self.settings_changed(cx);
    }

    /// Ajustes → General: buscar versiones nuevas de la app.
    pub fn set_check_updates(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.check_updates = on;
        self.updater.update(cx, |u, cx| u.set_auto(on, cx));
        self.settings_changed(cx);
    }

    pub fn set_mouse_action(&mut self, button: i64, action: MouseAction, cx: &mut Context<Self>) {
        if let Some(binding) = self.config.mouse_buttons.iter_mut().find(|b| b.button == button) {
            binding.action = action;
            self.settings_changed(cx);
        }
    }

    pub fn remove_mouse_button(&mut self, button: i64, cx: &mut Context<Self>) {
        self.config.mouse_buttons.retain(|b| b.button != button);
        self.apply_mouse_buttons(cx);
        self.settings_changed(cx);
    }

    /// El tap se crea al asignar el primer botón (y entonces macOS pide el
    /// permiso de Accesibilidad); después sólo cambia qué botones captura.
    fn apply_mouse_buttons(&mut self, cx: &mut Context<Self>) {
        let wanted = self.mouse_learning || !self.config.mouse_buttons.is_empty();
        // En los tests no se toca el ratón del sistema.
        if self.mouse_hook.is_none() && wanted && !cfg!(test) {
            let (tx, rx) = async_channel::unbounded::<i64>();
            self.mouse_hook = Some(::platform::input::MouseButtonHook::start(move |button| {
                let _ = tx.try_send(button);
            }));
            cx.spawn(async move |this, cx| {
                while let Ok(button) = rx.recv().await {
                    if this.update(cx, |this, cx| this.mouse_button_pressed(button, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        if let Some(hook) = &self.mouse_hook {
            hook.set_buttons(self.config.mouse_buttons.iter().map(|b| b.button));
            hook.set_learning(self.mouse_learning);
        }
    }

    /// Atajos ⌘1…⌘9.
    fn select_scene_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.config.scenes.get(index).map(|s| s.id) {
            self.select_scene(id, cx);
        }
    }

    pub fn add_scene(&mut self, cx: &mut Context<Self>) {
        let scene = Scene::new(trf!("Escena {}", "Scene {}", self.config.scenes.len() + 1));
        self.config.active_scene = scene.id;
        self.config.scenes.push(scene);
        self.selected = None;
        self.scene_changed(cx);
    }

    fn duplicate_scene(&mut self, cx: &mut Context<Self>) {
        let mut copy = self.config.active_scene().clone();
        copy.id = crate::config::new_id();
        copy.name = trf!("{} (copia)", "{} (copy)", copy.name);
        for source in &mut copy.sources {
            source.id = crate::config::new_id();
        }
        self.config.active_scene = copy.id;
        self.config.scenes.push(copy);
        self.selected = None;
        self.scene_changed(cx);
    }

    fn delete_scene(&mut self, cx: &mut Context<Self>) {
        if self.config.scenes.len() <= 1 {
            return;
        }
        let id = self.config.active_scene;
        if let Some(ix) = self.config.scenes.iter().position(|s| s.id == id) {
            self.config.scenes.remove(ix);
        }
        if let Some(first) = self.config.scenes.first() {
            self.config.active_scene = first.id;
        }
        self.selected = None;
        self.scene_changed(cx);
    }

    #[cfg(test)]
    pub fn rename_scene(&mut self, name: String, cx: &mut Context<Self>) {
        self.rename_scene_by_id(self.config.active_scene, name, cx);
    }

    pub fn rename_scene_by_id(&mut self, scene_id: u64, name: String, cx: &mut Context<Self>) {
        let name = name.trim();
        if !name.is_empty()
            && let Some(scene) = self.config.scenes.iter_mut().find(|s| s.id == scene_id)
        {
            scene.name = name.to_string();
            self.scene_changed(cx);
        }
    }

    // ----- fuentes -----

    /// La fuente tal como está en el lienzo que se edita (posición, recorte y
    /// visibilidad de ese lienzo).
    pub fn source(&self, id: u64) -> Option<Source> {
        let canvas = self.editing_canvas();
        self.config.active_scene().sources.iter().find(|s| s.id == id).map(|s| s.view(canvas))
    }

    /// La fuente tal como está guardada (posición del lienzo principal).
    pub fn source_mut(&mut self, id: u64) -> Option<&mut Source> {
        self.config.active_scene_mut().sources.iter_mut().find(|s| s.id == id)
    }

    /// Edita la fuente tal como está en el lienzo que se edita: los cambios de
    /// posición, recorte y visibilidad van a ese lienzo; el resto, a la fuente.
    pub fn edit_source<R>(&mut self, id: u64, edit: impl FnOnce(&mut Source) -> R) -> Option<R> {
        let canvas = self.editing_canvas();
        let source = self.source_mut(id)?;
        if canvas == Canvas::Main {
            return Some(edit(source));
        }
        let mut view = source.view(canvas);
        let result = edit(&mut view);
        source.apply_view(canvas, view);
        Some(result)
    }

    /// Vuelve a abrir la captura de una fuente (p. ej. recargar una página web).
    pub fn reload_source(&mut self, id: u64) {
        if let Some(source) = self.config.active_scene().sources.iter().find(|s| s.id == id) {
            self.engine.restart_capture(&source.kind);
        }
    }

    pub fn add_source(&mut self, name: String, kind: SourceKind, cx: &mut Context<Self>) -> u64 {
        let source = self.config.new_source(name, kind);
        let id = source.id;
        self.config.active_scene_mut().sources.push(source);
        self.selected = Some(id);
        self.scene_changed(cx);
        id
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.take() {
            self.config.active_scene_mut().sources.retain(|s| s.id != id);
            self.scene_changed(cx);
        }
    }

    /// `delta` > 0 sube la fuente hacia el frente.
    /// Suelta la fuente arrastrada `id` en el sitio de `onto` en la lista.
    fn drop_source(&mut self, id: u64, onto: u64, cx: &mut Context<Self>) {
        self.focus_source(id, cx);
        if self.config.active_scene_mut().move_source(id, onto) {
            self.scene_changed(cx);
        }
    }

    fn reorder_selected(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let sources = &mut self.config.active_scene_mut().sources;
        let Some(ix) = sources.iter().position(|s| s.id == id) else { return };
        let target = ix as i32 + delta;
        if target < 0 || target >= sources.len() as i32 {
            return;
        }
        sources.swap(ix, target as usize);
        self.scene_changed(cx);
    }

    fn nudge(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let moved = self.edit_source(id, |source| {
            if !source.locked {
                source.x += dx;
                source.y += dy;
            }
            !source.locked
        });
        if moved == Some(true) {
            self.scene_changed(cx);
        }
    }

    /// Ajusta la fuente al lienzo respetando su proporción nativa.
    pub fn fit_to_canvas(&mut self, id: u64, cx: &mut Context<Self>) {
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let native = self.engine.native_size(id);
        let fitted = self.edit_source(id, |source| {
            // Con recorte se ajusta la parte visible, no la imagen completa.
            let (nw, nh) = native.map(|n| source.crop.visible(n)).unwrap_or((source.w.max(1.), source.h.max(1.)));
            let scale = (cw / nw).min(ch / nh);
            source.w = (nw * scale).round();
            source.h = (nh * scale).round();
            source.x = ((cw - source.w) / 2.).round();
            source.y = ((ch - source.h) / 2.).round();
        });
        if fitted.is_some() {
            self.scene_changed(cx);
        }
    }

    pub fn center_source(&mut self, id: u64, cx: &mut Context<Self>) {
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let centered = self.edit_source(id, |source| {
            source.x = ((cw - source.w) / 2.).round();
            source.y = ((ch - source.h) / 2.).round();
        });
        if centered.is_some() {
            self.scene_changed(cx);
        }
    }

    // ----- cuenta atrás -----

    /// Modifica una cuenta atrás sin notificar todavía (`(cambió, redimensionó)`).
    pub(super) fn edit_countdown_silent(&mut self, id: u64, edit: impl FnOnce(&mut Countdown)) -> (bool, bool) {
        let editing_canvas = self.editing_canvas();
        let Some(source) = self.source_mut(id) else { return (false, false) };
        let SourceKind::Countdown(countdown) = &mut source.kind else { return (false, false) };
        let before = countdown.clone();
        edit(countdown);
        if *countdown == before {
            return (false, false);
        }
        let after = countdown.clone();
        // La caja se reajusta en cada lienzo que tenga su propia posición.
        let mut resized = relayout_countdown(source, &before, &after);
        if source.vertical.is_some() {
            let mut view = source.view(Canvas::Vertical);
            if relayout_countdown(&mut view, &before, &after) {
                source.apply_view(Canvas::Vertical, view);
                resized |= editing_canvas == Canvas::Vertical;
            }
        }
        (true, resized)
    }

    /// Modifica una cuenta atrás. Si cambia el tamaño de su texto, la caja se
    /// redimensiona alrededor de su centro conservando la escala que tuviera.
    /// Devuelve `true` si la caja ha cambiado.
    pub fn edit_countdown(&mut self, id: u64, edit: impl FnOnce(&mut Countdown), cx: &mut Context<Self>) -> bool {
        let (changed, resized) = self.edit_countdown_silent(id, edit);
        if changed {
            self.scene_changed(cx);
        }
        resized
    }

    /// Inicia, pausa o reanuda (y, si había terminado, vuelve a empezar).
    pub fn countdown_toggle(&mut self, id: u64, cx: &mut Context<Self>) {
        let now = now_ms();
        self.edit_countdown(id, |c| c.toggle(now), cx);
    }

    /// Para la cuenta atrás y la devuelve a la duración completa.
    pub fn countdown_reset(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_countdown(id, Countdown::reset, cx);
    }

    /// Aplica «al mostrar» a las cuentas atrás que acaban de pasar a verse
    /// (mostrada con el ojo o al cambiar a su escena). Las recién creadas o
    /// pegadas no cuentan: antes no existían.
    fn countdowns_on_shown(&mut self) {
        let now = now_ms();
        for source in &mut self.config.active_scene_mut().sources {
            if let SourceKind::Countdown(c) = &mut source.kind
                && source.visible
                && self.countdowns_shown.get(&source.id) == Some(&false)
            {
                c.on_shown(now);
            }
        }
        self.countdowns_shown = countdowns_shown(&self.config);
    }

    /// Devuelve la caja de la cuenta atrás a su tamaño real (1:1), sin moverle el centro.
    pub fn countdown_actual_size(&mut self, id: u64, cx: &mut Context<Self>) {
        let resized = self.edit_source(id, |source| {
            let SourceKind::Countdown(countdown) = &source.kind else { return false };
            let Some((w, h)) = compositor::countdown_size(countdown) else { return false };
            let (cx_, cy_) = (source.x + source.w / 2., source.y + source.h / 2.);
            source.set_rect(((cx_ - w / 2.).round(), (cy_ - h / 2.).round(), w, h));
            true
        });
        if resized == Some(true) {
            self.scene_changed(cx);
        }
    }

    /// Recorta una fuente manteniendo en su sitio lo que ya se veía.
    pub fn set_crop(&mut self, id: u64, crop: Crop, cx: &mut Context<Self>) {
        let native = self.engine.native_size(id);
        let changed = self.edit_source(id, |source| {
            let changed = source.kind.supports_crop() && source.crop != crop;
            if changed {
                source.set_crop(crop, native);
            }
            changed
        });
        if changed == Some(true) {
            self.scene_changed(cx);
        }
    }

    // ----- interacción con el preview (coordenadas de lienzo) -----

    /// `crop_modifier` (⌥): las esquinas recortan en vez de escalar. Los
    /// tiradores laterales siempre recortan las fuentes que lo admiten.
    fn preview_mouse_down(&mut self, pos: (f32, f32), handle_radius: f32, crop_modifier: bool, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        // 1) Tiradores de la fuente seleccionada.
        if let Some(source) = self.selected.and_then(|id| self.source(id)).filter(|s| !s.locked && s.visible) {
            let hit = handles(source.rect()).into_iter().find(|((hx, hy), _)| {
                (pos.0 - hx).abs() <= handle_radius && (pos.1 - hy).abs() <= handle_radius
            });
            if let Some((_, edges)) = hit {
                let corner = edges.count_ones() == 2;
                // Sin un frame todavía no se conoce el tamaño original y no se puede recortar.
                let native = self.engine.native_size(source.id).filter(|_| source.kind.supports_crop());
                let kind = match native {
                    Some(native) if !corner || crop_modifier => DragKind::Crop(edges, native),
                    _ => DragKind::Resize(edges),
                };
                self.drag = Some(Drag {
                    id: source.id,
                    kind,
                    start_mouse: pos,
                    start_rect: source.rect(),
                    start_crop: source.crop,
                });
                return;
            }
        }
        // 2) Fuente bajo el cursor, de delante hacia atrás.
        let canvas = self.editing_canvas();
        let hit = self.config.active_scene().sources.iter().rev().find_map(|source| {
            let l = source.layout(canvas);
            (l.visible && pos.0 >= l.x && pos.0 <= l.x + l.w && pos.1 >= l.y && pos.1 <= l.y + l.h)
                .then_some((source.id, source.locked, (l.x, l.y, l.w, l.h), l.crop))
        });
        match hit {
            Some((id, locked, rect, crop)) => {
                self.selected = Some(id);
                self.drag = (!locked).then_some(Drag {
                    id,
                    kind: DragKind::Move,
                    start_mouse: pos,
                    start_rect: rect,
                    start_crop: crop,
                });
            }
            None => {
                self.selected = None;
                self.drag = None;
            }
        }
        cx.notify();
    }

    fn preview_mouse_move(&mut self, pos: (f32, f32), free: bool, snap: f32, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        let (dx, dy) = (pos.0 - drag.start_mouse.0, pos.1 - drag.start_mouse.1);
        let (sx, sy, sw, sh) = drag.start_rect;
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let mut crop = drag.start_crop;
        let rect = match drag.kind {
            DragKind::Move => {
                let snap_axis = |value: f32, size: f32, canvas: f32| {
                    [0., canvas - size, (canvas - size) / 2.]
                        .into_iter()
                        .find(|target| (value - target).abs() <= snap)
                        .unwrap_or(value)
                };
                let (x, y) = (sx + dx, sy + dy);
                let (x, y) = if free { (x, y) } else { (snap_axis(x, sw, cw), snap_axis(y, sh, ch)) };
                (x.round(), y.round(), sw, sh)
            }
            DragKind::Resize(edges) if edges.count_ones() == 1 => {
                // Lateral: cambia un solo eje.
                let (mut x, mut y, mut w, mut h) = (sx, sy, sw, sh);
                match edges {
                    LEFT => (x, w) = (sx + dx.min(sw - 16.), (sw - dx).max(16.)),
                    RIGHT => w = (sw + dx).max(16.),
                    TOP => (y, h) = (sy + dy.min(sh - 16.), (sh - dy).max(16.)),
                    _ => h = (sh + dy).max(16.),
                }
                (x.round(), y.round(), w.round(), h.round())
            }
            DragKind::Resize(edges) => {
                let right = edges & RIGHT != 0;
                let bottom = edges & BOTTOM != 0;
                let w = (sw + if right { dx } else { -dx }).max(16.);
                let h = if free { (sh + if bottom { dy } else { -dy }).max(16.) } else { w * sh / sw.max(1.) };
                let x = if right { sx } else { sx + sw - w };
                let y = if bottom { sy } else { sy + sh - h };
                (x.round(), y.round(), w.round(), h.round())
            }
            DragKind::Crop(edges, native) => {
                let (rect, new_crop) = drag_crop(edges, (dx, dy), native, drag.start_rect, drag.start_crop);
                crop = new_crop;
                rect
            }
        };
        let id = drag.id;
        let canvas = self.editing_canvas();
        if self.source_mut(id).is_some_and(|source| source.set_geometry(canvas, rect, crop)) {
            self.engine.set_source_geometry(id, canvas, rect, crop);
            // Al soltar (`preview_mouse_up`) se notifica a toda la ventana.
            self.preview_signal.update(cx, |_, cx| cx.notify());
        }
    }

    fn preview_mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            // Cada arrastre es un paso propio de deshacer.
            self.history.record(&self.config.scenes, self.config.active_scene, false);
            self.dirty = true;
            cx.notify();
        }
    }

    // ----- emisión y grabación -----

    /// Botón y atajo de emisión: al iniciar, antes revisa que todo esté en
    /// orden y, si algo no lo está, pregunta si emitir igualmente.
    pub fn toggle_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_streaming() {
            self.engine.stop_stream();
            self.stats = self.engine.stats();
            self.viewers = Viewers::default();
            cx.notify();
            return;
        }
        let problems = self.preflight();
        if problems.is_empty() {
            self.start_stream(window, cx);
            return;
        }
        let detail = problems.iter().map(|p| format!("• {p}")).collect::<Vec<_>>().join("\n");
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("Revisa esto antes de emitir", "Check this before streaming"),
            Some(&detail),
            &[tr("Emitir igualmente", "Stream anyway"), tr("Cancelar", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |m, window, cx| m.start_stream(window, cx)).ok();
            }
        })
        .detach();
    }

    /// Inicia la emisión sin más comprobaciones.
    pub fn start_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.engine.start_stream(&self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}"))
                    .title(tr("No se pudo iniciar la transmisión", "Couldn't start streaming")),
                cx,
            );
        } else {
            self.youtube.read(cx).stream_started();
        }
        self.stats = self.engine.stats();
        cx.notify();
    }

    /// Páginas donde se prepara el directo de los destinos activos, sin repetir
    /// (YouTube puede tener dos señales).
    fn live_pages(&self, cx: &App) -> Vec<String> {
        let mut pages = Vec::new();
        for dest in self.config.destinations.iter().filter(|d| d.enabled) {
            let page = match (dest.platform, &self.twitch.read(cx).user, &self.config.youtube) {
                (Platform::Twitch, Some(user), _) => Some(user.edit_stream_info_url()),
                (Platform::YouTube, _, Some(account)) => {
                    account.live_page().or_else(|| Platform::YouTube.live_page().map(String::from))
                }
                (platform, _, _) => platform.live_page().map(String::from),
            };
            pages.extend(page.filter(|p| !pages.contains(p)));
        }
        pages
    }

    /// Abre `live_pages` en una ventana nueva de Helium.
    fn open_live_pages(&self, window: &mut Window, cx: &mut Context<Self>) {
        let pages = self.live_pages(cx);
        if pages.is_empty() {
            return;
        }
        let mut open = std::process::Command::new("/usr/bin/open");
        // `-n`: con Helium ya abierto, `open` ignoraría los argumentos; Helium los pasa a su instancia.
        open.args(["-n", "-a", "Helium", "--args", "--new-window"]).args(pages);
        let opened = cx.background_spawn(async move { open.output() });
        cx.spawn_in(window, async move |this, cx| {
            let error = match opened.await {
                Ok(out) if out.status.success() => return,
                Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
                Err(e) => e.to_string(),
            };
            this.update_in(cx, |_, window, cx| {
                window.push_notification(
                    Notification::error(error).title(tr("No se pudo abrir Helium", "Couldn't open Helium")),
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Lo que conviene revisar antes de emitir: micrófono silenciado o sin
    /// señal, fuentes en negro o sin imagen y destinos activos sin clave.
    pub fn preflight(&self) -> Vec<String> {
        let mic_live = self.engine.mixer().mic.is_live();
        let health = self.engine.frame_health(self.config.active_scene());
        preflight_problems(&self.config, mic_live, &health)
    }

    pub fn toggle_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_recording() {
            if let Some(path) = self.engine.stop_record() {
                let reveal = path.clone();
                window.push_notification(
                    Notification::success(path.file_name().unwrap_or_default().to_string_lossy().to_string())
                        .title(tr("Grabación guardada", "Recording saved"))
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                    cx,
                );
            }
        } else if let Err(error) = self.engine.start_record(&self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}"))
                    .title(tr("No se pudo iniciar la grabación", "Couldn't start recording")),
                cx,
            );
        }
        self.stats = self.engine.stats();
        cx.notify();
    }

    /// Simula un arrastre completo en el preview (coordenadas de lienzo).
    #[cfg(test)]
    pub fn test_drag(&mut self, from: (f32, f32), to: (f32, f32), free: bool, cx: &mut Context<Self>) {
        self.preview_mouse_down(from, 12., false, cx);
        self.preview_mouse_move(to, free, 10., cx);
        self.preview_mouse_up(cx);
    }

    /// Cada paso de un arrastre en el preview por separado: pulsar, mover (`Some`) o soltar (`None`).
    #[cfg(test)]
    pub fn test_drag_step(&mut self, step: Option<(f32, f32)>, pressed: bool, cx: &mut Context<Self>) {
        match (step, pressed) {
            (Some(pos), true) => self.preview_mouse_down(pos, 12., false, cx),
            (Some(pos), false) => self.preview_mouse_move(pos, true, 0., cx),
            (None, _) => self.preview_mouse_up(cx),
        }
    }

    fn dest_stats(&self, id: u64) -> Option<&DestStats> {
        self.stats.dests.iter().find(|d| d.id == id)
    }
}

/// Crea un manejador de eventos que actúa sobre `MainView`.
pub fn on<E: 'static>(
    main: &Entity<MainView>,
    f: impl Fn(&mut MainView, &E, &mut Window, &mut Context<MainView>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let main = main.clone();
    move |event, window, cx| main.update(cx, |m, cx| f(m, event, window, cx))
}

// =====================================================================
// Shell: raíz de la ventana
// =====================================================================

#[derive(PartialEq, Eq)]
enum CloseState {
    Open,
    Confirming,
    Stopping,
}

pub struct Shell {
    close_state: CloseState,
    main: Entity<MainView>,
    top: Entity<TopBar>,
    preview: Entity<PreviewView>,
    dock: Entity<Dock>,
    status: Entity<StatusBar>,
    /// Vúmetros (~60 Hz): su nivel lo pinta `Shell` encima del panel inferior.
    meters: Entity<Meters>,
    meter_slots: MeterSlots,
    chat_panel: Entity<LivePanel>,
    /// Panel de chat a la derecha del preview (alguna cuenta conectada y panel no oculto).
    show_chat: bool,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

fn chat_panel_visible(main: &Entity<MainView>, cx: &App) -> bool {
    let m = main.read(cx);
    m.config.ui.twitch_panel && m.has_chat_accounts()
}

impl Shell {
    pub fn new(config: Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (engine, preview_rx) = Engine::new(&config);
        let main = cx.new(|cx| MainView::new(config, engine.clone(), cx));
        let top = cx.new(|cx| TopBar::new(main.clone(), cx));
        let meters = cx.new(|cx| Meters::new(engine.clone(), cx));
        let meter_slots = MeterSlots::default();
        let dock = cx.new(|cx| Dock::new(main.clone(), meters.clone(), meter_slots.clone(), cx));
        let status = cx.new(|cx| StatusBar::new(main.clone(), cx));
        let preview = cx.new(|cx| PreviewView::new(main.clone(), engine, preview_rx, meters.clone(), cx));
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // Twitch y YouTube: retoman las sesiones guardadas y se prepara el panel de chat.
        let (chat, twitch, youtube) = {
            let m = main.read(cx);
            (m.chat.clone(), m.twitch.clone(), m.youtube.clone())
        };
        let (twitch_account, youtube_account) = {
            let config = &main.read(cx).config;
            (config.twitch.clone(), config.youtube.clone())
        };
        let handle = window.window_handle();
        twitch.update(cx, |t, cx| t.start(twitch_account, handle, cx));
        youtube.update(cx, |y, cx| y.start(youtube_account, handle, cx));
        let updater = main.read(cx).updater.clone();
        updater.update(cx, |u, cx| u.start(handle, cx));
        // Desde el menú, también con el foco en un diálogo.
        App::on_action(cx, move |_: &super::CheckForUpdates, cx| updater.update(cx, |u, cx| u.check(true, cx)));
        let chat_panel = cx.new(|cx| LivePanel::new(main.clone(), chat, twitch, youtube, window, cx));
        let show_chat = chat_panel_visible(&main, cx);
        let _subs = vec![
            cx.observe(&main, |this: &mut Self, main, cx| {
                let show = chat_panel_visible(&main, cx);
                if show != this.show_chat {
                    this.show_chat = show;
                    cx.notify();
                }
            }),
            cx.observe(&meters, |_, _, cx| cx.notify()),
        ];
        // Al cambiar de app con ⌘ pulsado no llega la suelta de la tecla.
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                this.dock.update(cx, |dock, cx| dock.set_scene_hints(false, cx));
            }
        })
        .detach();

        let shell = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            shell.update(cx, |s, cx| s.request_close(window, cx)).ok();
            false
        });
        // El menú y ⌘Q también funcionan con el foco en un diálogo de ajustes.
        let shell = cx.weak_entity();
        App::on_action(cx, move |_: &super::Quit, cx| {
            let shell = shell.clone();
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, cx| {
                        shell.update(cx, |s, cx| s.request_close(window, cx)).ok();
                    })
                    .ok();
            });
        });
        cx.on_app_quit(|shell, cx| {
            let engine = shell.shutdown(cx);
            cx.background_spawn(async move { engine.wait_for_outputs() })
        })
        .detach();

        // Flags de depuración: --settings[=N], --stream, --record (se ejecutan tras abrir la ventana).
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a.starts_with("--settings") || a == "--stream" || a == "--record") {
            let main = main.clone();
            cx.spawn_in(window, async move |_, cx| {
                cx.background_executor().timer(Duration::from_millis(1200)).await;
                main.update_in(cx, |m, window, cx| {
                    if args.iter().any(|a| a == "--stream") {
                        m.toggle_stream(window, cx);
                    }
                    if args.iter().any(|a| a == "--record") {
                        m.toggle_record(window, cx);
                    }
                    if let Some(arg) = args.iter().find(|a| a.starts_with("--settings")) {
                        let tab = arg.split('=').nth(1).and_then(|t| t.parse().ok()).unwrap_or(0);
                        settings::open_tab(m, tab, window, cx);
                    }
                })
                .ok();
            })
            .detach();
        }

        Self {
            close_state: CloseState::Open, main, top, preview, dock, status, meters, meter_slots,
            chat_panel, show_chat, focus, _subs,
        }
    }
}

impl Shell {
    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_state != CloseState::Open {
            return;
        }
        let engine = &self.main.read(cx).engine;
        let detail = match (engine.is_streaming(), engine.is_recording()) {
            (true, true) => tr(
                "Se detendrá la retransmisión y se guardará la grabación antes de salir.",
                "The stream will stop and the recording will be saved before quitting.",
            ),
            (true, false) => tr(
                "Se detendrá la retransmisión antes de salir.",
                "The stream will stop before quitting.",
            ),
            (false, true) => tr(
                "Se guardará la grabación antes de salir.",
                "The recording will be saved before quitting.",
            ),
            (false, false) => return self.finish_close(window, cx),
        };
        self.close_state = CloseState::Confirming;
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("¿Quieres salir de CachyCast?", "Quit CachyCast?"),
            Some(detail),
            &[
                PromptButton::cancel(tr("Cancelar", "Cancel")),
                PromptButton::new(tr("Detener y salir", "Stop and quit")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |shell, cx| {
            let confirmed = answer.await == Ok(1);
            shell
                .update_in(cx, |shell, window, cx| {
                    if confirmed {
                        shell.finish_close(window, cx);
                    } else {
                        shell.close_state = CloseState::Open;
                    }
                })
                .ok();
        })
        .detach();
    }

    fn shutdown(&mut self, cx: &mut Context<Self>) -> Engine {
        if self.close_state != CloseState::Stopping {
            self.close_state = CloseState::Stopping;
            // Los tokens renovados en segundo plano, antes del último guardado.
            let (twitch, youtube) = self.main.read_with(cx, |m, _| (m.twitch.clone(), m.youtube.clone()));
            twitch.update(cx, |t, cx| t.sync_tokens(cx));
            youtube.update(cx, |y, cx| y.sync_tokens(cx));
            self.main.update(cx, |m, _| {
                m.save_now();
                m.engine.shutdown();
            });
        }
        self.main.read(cx).engine.clone()
    }

    fn finish_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.shutdown(cx);
        window.close_all_dialogs(cx);
        cx.notify();
        let stopped = cx.background_spawn(async move { engine.wait_for_outputs() });
        window
            .spawn(cx, async move |cx| {
                stopped.await;
                cx.update(|window, _| window.remove_window()).ok();
            })
            .detach();
    }

    #[cfg(test)]
    pub fn main(&self) -> &Entity<MainView> {
        &self.main
    }

    /// Rectángulo del vídeo en pantalla tal como lo registró el último frame pintado.
    #[cfg(test)]
    pub fn preview_video_rect(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.preview_canvas_rect(self.main.read(cx).editing_canvas(), cx)
    }

    /// Rectángulo en pantalla de un lienzo visible en el preview.
    #[cfg(test)]
    pub fn preview_canvas_rect(&self, canvas: Canvas, cx: &App) -> Option<Bounds<Pixels>> {
        self.preview.read(cx).rects(cx).into_iter().find(|(c, _)| *c == canvas).map(|(_, r)| r)
    }

    #[cfg(test)]
    pub fn chat_panel(&self) -> Option<&Entity<LivePanel>> {
        self.show_chat.then_some(&self.chat_panel)
    }

    /// Estado de las columnas redimensionables del panel inferior.
    #[cfg(test)]
    pub fn dock_columns(&self, cx: &App) -> Entity<ResizableState> {
        self.dock.read(cx).columns.clone()
    }

    /// Veces que se han construido el panel inferior y la barra de estado.
    #[cfg(test)]
    pub fn dock_renders(&self, cx: &App) -> (usize, usize) {
        (self.dock.read(cx).renders, self.status.read(cx).renders)
    }

    #[cfg(test)]
    pub fn notify_dock(&self, cx: &mut App) {
        self.dock.update(cx, |_, cx| cx.notify());
    }

    /// Veces que se ha construido cada columna del panel inferior (escenas,
    /// fuentes, mezclador, destinos y controles).
    #[cfg(test)]
    pub fn dock_panel_renders(&self, cx: &App) -> [usize; 5] {
        self.dock.read(cx).panels.each_ref().map(|panel| panel.read(cx).renders)
    }

    /// Veces que se ha construido el preview.
    #[cfg(test)]
    pub fn preview_renders(&self, cx: &App) -> usize {
        self.preview.read(cx).renders
    }

    /// Dónde se pintan las barras de los vúmetros.
    #[cfg(test)]
    pub fn meter_slots(&self) -> [Option<(Bounds<Pixels>, Bounds<Pixels>)>; 6] {
        *self.meter_slots.borrow()
    }

    /// Simula un frame nuevo del preview (lo que hace el motor 30-60 veces por segundo).
    #[cfg(test)]
    pub fn notify_preview(&self, cx: &mut App) {
        self.preview.update(cx, |_, cx| cx.notify());
    }

    /// Vúmetros del mezclador.
    #[cfg(test)]
    pub fn dock_meters(&self) -> Entity<Meters> {
        self.meters.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.close_state == CloseState::Stopping {
            return v_flex().size_full().bg(cx.theme().background).items_center().justify_center()
                .child(tr("Cerrando CachyCast…", "Closing CachyCast…")).into_any_element();
        }
        let main = &self.main;
        let top_style = StyleRefinement::default().w_full().h(px(TOP_HEIGHT)).flex_none();
        let dock_height = clamp_dock_height(main.read(cx).config.ui.dock_height, window.viewport_size().height.into());
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .key_context("Midulive")
            .track_focus(&self.focus)
            // Arrastre del borde superior del panel inferior: cambia su altura.
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DockResize>, _, cx| {
                let bottom: f32 = ev.bounds.bottom().into();
                let wanted = bottom - f32::from(ev.event.position.y) - STATUS_HEIGHT;
                let height = clamp_dock_height(wanted.max(DOCK_MIN_HEIGHT), ev.bounds.size.height.into()).round();
                this.main.update(cx, |m, _| {
                    if m.config.ui.dock_height != height {
                        m.config.ui.dock_height = height;
                        m.dirty = true;
                    }
                });
                cx.notify();
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                let m = ev.modifiers;
                let only_cmd = m.platform && !(m.shift || m.alt || m.control);
                this.dock.update(cx, |dock, cx| dock.set_scene_hints(only_cmd, cx));
            }))
            .on_action(on(main, |m, _: &OpenSettings, window, cx| settings::open(m, window, cx)))
            .on_action(on(main, |_, _: &ShowAbout, window, cx| super::about::open(window, cx)))
            .on_action(on(main, |m, _: &ToggleStream, window, cx| m.toggle_stream(window, cx)))
            .on_action(on(main, |m, _: &ToggleRecord, window, cx| m.toggle_record(window, cx)))
            .on_action(on(main, |m, _: &DeleteSelected, _, cx| m.delete_selected(cx)))
            .on_action(on(main, |m, _: &Undo, _, cx| m.undo(cx)))
            .on_action(on(main, |m, _: &Redo, _, cx| m.redo(cx)))
            .on_action(on(main, |m, _: &CopyItem, window, cx| m.copy_selection(window, cx)))
            .on_action(on(main, |m, _: &PasteItem, _, cx| m.paste(cx)))
            .on_action(on(main, |m, _: &ToggleChatPanel, _, cx| m.toggle_chat_panel(cx)))
            .on_action(on(main, |m, _: &ChatZoomIn, _, cx| m.zoom_chat(1, cx)))
            .on_action(on(main, |m, _: &ChatZoomOut, _, cx| m.zoom_chat(-1, cx)))
            .on_action(on(main, |m, _: &NudgeLeft, _, cx| m.nudge(-1., 0., cx)))
            .on_action(on(main, |m, _: &NudgeRight, _, cx| m.nudge(1., 0., cx)))
            .on_action(on(main, |m, _: &NudgeUp, _, cx| m.nudge(0., -1., cx)))
            .on_action(on(main, |m, _: &NudgeDown, _, cx| m.nudge(0., 1., cx)))
            .on_action(on(main, |m, _: &Scene1, _, cx| m.select_scene_index(0, cx)))
            .on_action(on(main, |m, _: &Scene2, _, cx| m.select_scene_index(1, cx)))
            .on_action(on(main, |m, _: &Scene3, _, cx| m.select_scene_index(2, cx)))
            .on_action(on(main, |m, _: &Scene4, _, cx| m.select_scene_index(3, cx)))
            .on_action(on(main, |m, _: &Scene5, _, cx| m.select_scene_index(4, cx)))
            .on_action(on(main, |m, _: &Scene6, _, cx| m.select_scene_index(5, cx)))
            .on_action(on(main, |m, _: &Scene7, _, cx| m.select_scene_index(6, cx)))
            .on_action(on(main, |m, _: &Scene8, _, cx| m.select_scene_index(7, cx)))
            .on_action(on(main, |m, _: &Scene9, _, cx| m.select_scene_index(8, cx)))
            .child(AnyView::from(self.top.clone()).cached(top_style))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(PREVIEW_MIN_HEIGHT))
                    .w_full()
                    .child(self.preview.clone())
                    // Cacheado: si no, se volvería a construir con cada frame del preview.
                    .when(self.show_chat, |el| {
                        let style = StyleRefinement::default()
                            .w(px(super::live_panel::PANEL_WIDTH))
                            .flex_none()
                            .h_full()
                            .min_h_0();
                        el.child(AnyView::from(self.chat_panel.clone()).cached(style))
                    }),
            )
            .child(
                v_flex()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(dock_height + STATUS_HEIGHT))
                    .child(AnyView::from(self.dock.clone()).cached(StyleRefinement::default().w_full().h(px(dock_height))))
                    .child(
                        AnyView::from(self.status.clone())
                            .cached(StyleRefinement::default().w_full().flex_none().h(px(STATUS_HEIGHT))),
                    )
                    // El nivel de los vúmetros, encima de sus pistas (ver `MeterSlots`).
                    .child({
                        let slots = self.meter_slots.clone();
                        let db = self.meters.read(cx).db;
                        let audio = &main.read(cx).config.audio;
                        let active = [
                            audio.mic_enabled && !audio.mic_muted,
                            audio.system_enabled && !audio.system_muted,
                            true,
                        ];
                        let gray = cx.theme().border;
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| paint_meter_levels(window, &slots.borrow(), db, active, gray),
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                    })
                    .child(
                        resize_handle::<DockResize, DockResize>("dock-height", Axis::Vertical)
                            .with_appearance(divider_handle())
                            .on_drag(DockResize, |drag, _, _, cx| {
                                cx.stop_propagation();
                                cx.new(|_| drag.clone())
                            })
                            // Doble clic: vuelve a la altura por defecto.
                            .on_double_click(on(main, |m, _: &ClickEvent, _, cx| {
                                m.config.ui.dock_height = 0.;
                                m.settings_changed(cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// Fuente que se arrastra en la lista para cambiar su orden.
#[derive(Clone)]
struct DraggedSource {
    id: u64,
    /// Su fila en la lista al empezar (0 = la de delante).
    row: usize,
    name: SharedString,
    icon: Icon,
}

impl Render for DraggedSource {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(px(30.))
            .max_w(px(260.))
            .pl_2()
            .pr_3()
            .gap_2()
            .rounded(theme.radius)
            .bg(palette::row_selected())
            .border_1()
            .border_color(palette::accent())
            .shadow_md()
            .opacity(0.92)
            .child(self.icon.clone().small().text_color(theme.muted_foreground))
            .child(div().min_w_0().truncate().text_sm().text_color(theme.foreground).child(self.name.clone()))
    }
}

/// Carga del arrastre que cambia la altura del panel inferior.
#[derive(Clone)]
struct DockResize;

impl Render for DockResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Altura del panel inferior (sin la barra de estado): la guardada o la de por
/// defecto, sin bajar del mínimo ni dejar el preview sin sitio.
fn clamp_dock_height(saved: f32, window_height: f32) -> f32 {
    let wanted = if saved.is_finite() && saved > 0. { saved } else { DOCK_HEIGHT };
    let max = (window_height - TOP_HEIGHT - STATUS_HEIGHT - PREVIEW_MIN_HEIGHT).max(DOCK_MIN_HEIGHT);
    wanted.clamp(DOCK_MIN_HEIGHT, max)
}

// =====================================================================
// Barra superior
// =====================================================================

struct TopBar {
    main: Entity<MainView>,
    _subs: [Subscription; 3],
}

impl TopBar {
    fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let (live, updater) = main.read_with(cx, |m, _| (m.live_signal.clone(), m.updater.clone()));
        let _subs = [
            cx.observe(&main, |_, _, cx| cx.notify()),
            cx.observe(&live, |_, _, cx| cx.notify()),
            cx.observe(&updater, |_, _, cx| cx.notify()),
        ];
        Self { main, _subs }
    }
}

/// Que un clic en un control de la barra superior no llegue a la propia barra:
/// su `on_double_click` maximiza la ventana, y dos clics seguidos en un botón
/// (p. ej. «Horizontal») no deben hacerlo.
fn own_clicks<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl Render for TopBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = self.main.clone();
        let m = main.read(cx);
        let theme = cx.theme();
        let (cw, ch) = m.canvas();
        let stats = &m.stats;
        let badge = |label: String, color: Hsla| {
            h_flex()
                .gap_1p5()
                .px_2()
                .h(px(22.))
                .rounded(px(11.))
                .bg(color.opacity(0.16))
                .text_color(color)
                .text_xs()
                .font_semibold()
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(label)
        };
        TitleBar::new()
            .h(px(TOP_HEIGHT))
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().font_bold().text_sm().child("CachyCast"))
                    .child(div().text_color(theme.muted_foreground).text_xs().child("/"))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(m.config.active_scene().name.clone())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .pr_3()
                    .children(super::update::button(&m.updater, m.is_live(), cx))
                    .when(stats.streaming, |el| {
                        el.child(badge(trf!("EN VIVO  {}", "LIVE  {}", format_clock(stats.stream_secs)), palette::live()))
                    })
                    .when(stats.recording, |el| {
                        el.child(badge(format!("REC  {}", format_clock(stats.record_secs)), palette::live()))
                    })
                    .map(|el| {
                        if !m.config.vertical.enabled {
                            return el.child(
                                div().text_xs().text_color(theme.muted_foreground).child(format!("{cw}×{ch}")),
                            );
                        }
                        // Con dos lienzos: qué lienzos se ven en el preview (uno o los dos, nunca ninguno).
                        let shown = m.shown_canvases();
                        let segment = |canvas: Canvas| {
                            let (id, icon) = match canvas {
                                Canvas::Main => ("canvas-main", AppIcon::Monitor),
                                Canvas::Vertical => ("canvas-vertical", AppIcon::Smartphone),
                            };
                            let on_ = shown.contains(&canvas);
                            let last = on_ && shown.len() == 1;
                            let name = canvas.label().to_lowercase();
                            let tip: SharedString = if last {
                                tr("Siempre se ve al menos un lienzo", "At least one canvas is always shown").into()
                            } else if on_ {
                                trf!("Ocultar el lienzo {name} del preview", "Hide the {name} canvas from the preview").into()
                            } else {
                                trf!("Ver también el lienzo {name} en el preview", "Also show the {name} canvas in the preview")
                                    .into()
                            };
                            h_flex()
                                .id(id)
                                .h(px(22.))
                                .px_2p5()
                                .gap_1p5()
                                .rounded(px(5.))
                                .text_xs()
                                .font_medium()
                                .map(|el| {
                                    if on_ {
                                        el.bg(theme.secondary_active)
                                            .text_color(theme.foreground)
                                            .shadow(vec![BoxShadow {
                                                color: hsla(0., 0., 0., 0.35),
                                                offset: point(px(0.), px(1.)),
                                                blur_radius: px(2.),
                                                spread_radius: px(0.),
                                                inset: false,
                                            }])
                                    } else {
                                        el.text_color(theme.muted_foreground)
                                            .hover(|s| s.bg(theme.secondary_hover).text_color(theme.foreground))
                                    }
                                })
                                .when(!last, |el| el.cursor_pointer())
                                .child(icon.icon().small())
                                .child(canvas.label())
                                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                .on_click(on(&main, move |m, _: &ClickEvent, _, cx| m.toggle_canvas_shown(canvas, cx)))
                        };
                        el.child(own_clicks(
                            h_flex()
                                .id("canvas-toggle")
                                .flex_none()
                                .p(px(2.))
                                .gap(px(2.))
                                .rounded(px(7.))
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border)
                                .children(Canvas::ALL.map(segment)),
                        ))
                    })
                    .when(m.has_chat_accounts(), |el| {
                        el.child(own_clicks(
                            super::live_panel::toggle_button(m.config.ui.twitch_panel)
                                .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.toggle_chat_panel(cx))),
                        ))
                    })
                    .child(own_clicks(
                        h_flex()
                            .id("undo-redo")
                            .child(
                                Button::new("undo")
                                    .ghost()
                                    .small()
                                    .icon(lucide("undo-2"))
                                    .tooltip(tr("Deshacer (⌘Z)", "Undo (⌘Z)"))
                                    .disabled(!m.can_undo())
                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.undo(cx))),
                            )
                            .child(
                                Button::new("redo")
                                    .ghost()
                                    .small()
                                    .icon(lucide("redo-2"))
                                    .tooltip(tr("Rehacer (⇧⌘Z)", "Redo (⇧⌘Z)"))
                                    .disabled(!m.can_redo())
                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.redo(cx))),
                            ),
                    ))
                    .child(own_clicks(
                        Button::new("open-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .tooltip(tr("Ajustes (⌘,)", "Settings (⌘,)"))
                            .on_click(on(&main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
                    )),
            )
    }
}

// =====================================================================
// Preview
// =====================================================================

struct PreviewView {
    main: Entity<MainView>,
    engine: Engine,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(not(target_os = "macos"))]
    image_cache: Rc<std::cell::RefCell<[Option<(crate::engine::sys::PixelBuffer, std::sync::Arc<RenderImage>)>; 2]>>,
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 2],
}

/// Alto reservado sobre cada lienzo para su nombre cuando se ven los dos.
const CANVAS_LABEL: f32 = 22.;
/// Separación entre lienzos cuando se ven los dos.
const CANVAS_GAP: f32 = 16.;

type CanvasRects = ArrayVec<(Canvas, Bounds<Pixels>), 2>;

/// Dónde se pinta cada lienzo dentro del contenedor. Uno solo ocupa todo lo
/// que puede ("contain"); varios van uno al lado del otro, a la misma altura y
/// con su nombre encima, centrados como grupo.
fn canvas_rects(container: Bounds<Pixels>, canvases: &[(Canvas, (u32, u32))]) -> CanvasRects {
    if let [(canvas, size)] = canvases {
        return [(*canvas, video_rect(container, *size))].into_iter().collect();
    }
    let (cw, ch): (f32, f32) = (container.size.width.into(), container.size.height.into());
    let aspects = canvases.iter().map(|(_, (w, h))| *w as f32 / (*h).max(1) as f32);
    let aspect_sum: f32 = aspects.clone().sum();
    let gap = CANVAS_GAP * canvases.len().saturating_sub(1) as f32;
    let h = (ch - CANVAS_LABEL).min((cw - gap) / aspect_sum.max(0.01)).max(1.);
    let total = h * aspect_sum + gap;
    let mut x = (cw - total) / 2.;
    let y = (ch - h - CANVAS_LABEL) / 2. + CANVAS_LABEL;
    canvases
        .iter()
        .zip(aspects)
        .map(|((canvas, _), aspect)| {
            let rect = Bounds {
                origin: point(container.origin.x + px(x), container.origin.y + px(y)),
                size: size(px(h * aspect), px(h)),
            };
            x += h * aspect + CANVAS_GAP;
            (*canvas, rect)
        })
        .collect()
}

/// Nombre del lienzo encima de él; el que se edita, resaltado y con un punto de acento.
fn paint_canvas_label(
    canvas: Canvas,
    rect: Bounds<Pixels>,
    active: bool,
    foreground: Hsla,
    muted: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let mut font = window.text_style().font();
    if active {
        font.weight = FontWeight::SEMIBOLD;
    }
    let text: SharedString = canvas.label().into();
    let run = TextRun {
        len: text.len(),
        font,
        color: if active { foreground } else { muted },
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line_height = px(16.);
    let top = rect.origin.y - px(CANVAS_LABEL) + (px(CANVAS_LABEL - 4.) - line_height) / 2.;
    let mut x = rect.origin.x;
    if active {
        let dot = px(6.);
        let bounds = Bounds { origin: point(x, top + (line_height - dot) / 2.), size: size(dot, dot) };
        window.paint_quad(fill(bounds, palette::accent()).corner_radii(dot / 2.));
        x += dot + px(6.);
    }
    let line = window.text_system().shape_line(text, px(12.), &[run], None);
    let _ = line.paint(point(x, top), line_height, TextAlign::Left, None, window, cx);
}

#[cfg(not(target_os = "macos"))]
fn paint_linux_frame(
    canvas: Canvas,
    rect: Bounds<Pixels>,
    frame: &crate::engine::sys::PixelBuffer,
    cache: &std::cell::RefCell<[Option<(crate::engine::sys::PixelBuffer, std::sync::Arc<RenderImage>)>; 2]>,
    window: &mut Window,
) {
    let idx = usize::from(canvas == Canvas::Vertical);
    let image = {
        let mut slots = cache.borrow_mut();
        if let Some((prev_buf, prev_img)) = &slots[idx]
            && prev_buf == frame
        {
            Some(prev_img.clone())
        } else {
            let built = pixel_buffer_to_render_image(frame);
            if let Some((_old_buf, old_img)) = slots[idx].take() {
                let _ = window.drop_image(old_img);
            }
            if let Some(img) = &built {
                slots[idx] = Some((frame.clone(), img.clone()));
            }
            built
        }
    };
    if let Some(img) = image
        && let Err(e) = window.paint_image(rect, rect, Corners::default(), img, 0, false)
    {
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            log::error!("No se pudo pintar el frame de preview ({canvas:?}): {e:#}");
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn pixel_buffer_to_render_image(frame: &crate::engine::sys::PixelBuffer) -> Option<std::sync::Arc<RenderImage>> {
    use crate::engine::sys::PIXEL_FORMAT_BGRA;
    let w = frame.width();
    let h = frame.height();
    if w == 0 || h == 0 {
        return None;
    }
    let bgra = if frame.pixel_format() == PIXEL_FORMAT_BGRA {
        let lock = frame.lock_read()?;
        let plane = lock.plane(0)?;
        let row_bytes = w * 4;
        let mut out = vec![0u8; row_bytes * h];
        for y in 0..h {
            let src = plane.row(y, row_bytes);
            out[y * row_bytes..y * row_bytes + src.len()].copy_from_slice(src);
        }
        out
    } else {
        let mut rgba = ::platform::ci::to_rgba(frame)?;
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        rgba
    };
    let buf = image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(w as u32, h as u32, bgra)?;
    Some(std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// Rectángulo del vídeo dentro del contenedor (ajuste "contain").
fn video_rect(container: Bounds<Pixels>, canvas: (u32, u32)) -> Bounds<Pixels> {
    let (cw, ch): (f32, f32) = (container.size.width.into(), container.size.height.into());
    let aspect = canvas.0.max(1) as f32 / canvas.1.max(1) as f32;
    let (w, h) = if cw / ch.max(1.) > aspect { (ch * aspect, ch) } else { (cw, cw / aspect) };
    Bounds {
        origin: point(container.origin.x + px((cw - w) / 2.), container.origin.y + px((ch - h) / 2.)),
        size: size(px(w), px(h)),
    }
}

impl PreviewView {
    fn new(
        main: Entity<MainView>,
        engine: Engine,
        frames: async_channel::Receiver<()>,
        meters: Entity<Meters>,
        cx: &mut Context<Self>,
    ) -> Self {
        let signal = main.read(cx).preview_signal.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&signal, |_, _, cx| cx.notify())];
        // En los tests headless el planificador es determinista y no admite
        // despertares desde el hilo del compositor.
        #[cfg(not(test))]
        cx.spawn(async move |this, cx| {
            let mut n = 0u64;
            while frames.recv().await.is_ok() {
                n += 1;
                if n % 30 == 0 && debug_ui() {
                    eprintln!("[ui] preview frame {n}");
                }
                // Los vúmetros se leen en el mismo repintado que el frame.
                if this.update(cx, |_, cx| {
                    cx.notify();
                    meters.update(cx, |m, cx| m.preview_frame(cx));
                }).is_err() {
                    break;
                }
            }
            if debug_ui() {
                eprintln!("[ui] preview loop ended after {n} frames");
            }
        })
        .detach();
        #[cfg(test)]
        drop((frames, meters));
        Self {
            main,
            engine,
            bounds: Rc::new(Cell::new(None)),
            #[cfg(not(target_os = "macos"))]
            image_cache: Rc::new(std::cell::RefCell::new([None, None])),
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }

    /// Rectángulos en pantalla de los lienzos visibles según el último frame pintado.
    fn rects(&self, cx: &App) -> CanvasRects {
        let Some(container) = self.bounds.get() else { return CanvasRects::new() };
        canvas_rects(container, &self.main.read(cx).shown_canvas_sizes())
    }

    /// X para quitar el mensaje del chat, en su esquina. Es de la interfaz: no sale en el directo.
    fn hide_chat_buttons(&self, cx: &App) -> Vec<AnyElement> {
        const SIZE: f32 = 24.;
        let m = self.main.read(cx);
        let Some(container) = self.bounds.get().filter(|_| m.chat_highlight.is_some()) else { return Vec::new() };
        let button = |(canvas, rect): (Canvas, Bounds<Pixels>)| {
            let (x, y, w, _) = self.engine.chat_rect(canvas)?;
            let k = f32::from(rect.size.width) / m.config.canvas_size(canvas).0.max(1) as f32;
            let corner = rect.origin - container.origin + point(px((x + w) * k), px(y * k));
            let chat = m.chat.clone();
            Some(
                div()
                    .id(("hide-chat", canvas as usize))
                    .debug_selector(|| "hide-chat".into())
                    .absolute()
                    .left(corner.x - px(SIZE / 2.))
                    .top(corner.y - px(SIZE / 2.))
                    .size(px(SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(gpui_kit::white())
                    .shadow_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0xD5D8E0)))
                    // Pulsarla no selecciona la fuente que hay debajo.
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| chat.update(cx, |c, cx| c.hide_on_stream(cx)))
                    .tooltip(|window, cx| Tooltip::new(tr("Quitar del directo", "Remove from stream")).build(window, cx))
                    .child(Icon::new(IconName::Close).with_size(px(14.)).text_color(rgb(0x15171C)))
                    .into_any_element(),
            )
        };
        self.rects(cx).into_iter().filter_map(button).collect()
    }

    /// Marca de las fuentes que sólo salen en Twitch: un marco discontinuo y una
    /// etiqueta. Es de la interfaz: no sale en el directo.
    fn twitch_marks(&self, cx: &App) -> Vec<AnyElement> {
        let m = self.main.read(cx);
        let Some(container) = self.bounds.get() else { return Vec::new() };
        let purple = rgb(super::TWITCH_PURPLE);
        let mut marks = Vec::new();
        for (canvas, rect) in self.rects(cx) {
            let k = f32::from(rect.size.width) / m.config.canvas_size(canvas).0.max(1) as f32;
            for source in m.config.active_scene().sources.iter().filter(|s| s.kind.twitch_only()) {
                let layout = source.layout(canvas);
                if !layout.visible || layout.w < 1. || layout.h < 1. {
                    continue;
                }
                let origin = rect.origin - container.origin + point(px(layout.x * k), px(layout.y * k));
                let tag = h_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_br(px(4.))
                    .bg(purple)
                    .text_color(gpui_kit::white())
                    .text_xs()
                    .child(super::twitch_glyph().with_size(px(11.)))
                    .child(tr("Sólo Twitch", "Twitch only"));
                marks.push(
                    div()
                        .debug_selector(|| "twitch-only".into())
                        .absolute()
                        .left(origin.x)
                        .top(origin.y)
                        .w(px(layout.w * k))
                        .h(px(layout.h * k))
                        .border_1()
                        .border_dashed()
                        .border_color(purple)
                        .child(tag)
                        .into_any_element(),
                );
            }
        }
        marks
    }

    /// Lienzo bajo el puntero; fuera de todos, el que se edita (p. ej. al
    /// agarrar un tirador que sobresale del lienzo).
    fn canvas_at(&self, position: Point<Pixels>, cx: &App) -> Canvas {
        self.rects(cx)
            .into_iter()
            .find(|(_, rect)| rect.contains(&position))
            .map_or_else(|| self.main.read(cx).editing_canvas(), |(canvas, _)| canvas)
    }

    /// Convierte una posición de ventana a coordenadas de un lienzo y devuelve
    /// también cuántos píxeles de lienzo equivalen a un píxel de pantalla.
    fn to_canvas(&self, position: Point<Pixels>, canvas: Canvas, cx: &App) -> Option<((f32, f32), f32)> {
        let rect = self.rects(cx).into_iter().find(|(c, _)| *c == canvas)?.1;
        let (rw, rh): (f32, f32) = (rect.size.width.into(), rect.size.height.into());
        if rw < 1. || rh < 1. {
            return None;
        }
        let x: f32 = (position.x - rect.origin.x).into();
        let y: f32 = (position.y - rect.origin.y).into();
        let scale = self.main.read(cx).config.canvas_size(canvas).0 as f32 / rw;
        Some(((x * scale, y * scale), scale))
    }
}

impl Render for PreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        if debug_ui() {
            static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n % 30 == 0 {
                eprintln!("[ui] preview render {n}");
            }
        }
        let m = self.main.read(cx);
        let editing = m.editing_canvas();
        let canvas_size = m.config.canvas_size(editing);
        let canvases = m.shown_canvas_sizes();
        let selection = m.selected.and_then(|id| m.config.active_scene().sources.iter().find(|s| s.id == id)).map(|source| {
            let layout = source.layout(editing);
            ((layout.x, layout.y, layout.w, layout.h), layout.crop, source.locked)
        });
        let empty = m.config.active_scene().sources.is_empty();
        self.engine.preview_seen();
        let frames: ArrayVec<(Canvas, crate::engine::sys::PixelBuffer), 2> =
            canvases.iter().filter_map(|(c, _)| Some((*c, self.engine.preview_frame(*c)?))).collect();
        let hide_chat = self.hide_chat_buttons(cx);
        let twitch_marks = self.twitch_marks(cx);
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;

        let engine = self.engine.clone();
        let bounds_cell = self.bounds.clone();
        let accent = palette::accent();
        div()
            .id("stage")
            .flex_1()
            .min_h(px(PREVIEW_MIN_HEIGHT))
            .w_full()
            .bg(palette::stage())
            .p(px(STAGE_PADDING))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    // Con los dos lienzos a la vista, se edita el que se pulsa.
                    let canvas = this.canvas_at(ev.position, cx);
                    this.main.update(cx, |m, cx| m.set_editing(canvas, cx));
                    if let Some((pos, scale)) = this.to_canvas(ev.position, canvas, cx) {
                        let alt = ev.modifiers.alt;
                        this.main.update(cx, |m, cx| m.preview_mouse_down(pos, HANDLE * scale, alt, cx));
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                if ev.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let canvas = this.main.read(cx).editing_canvas();
                if let Some((pos, scale)) = this.to_canvas(ev.position, canvas, cx) {
                    let free = ev.modifiers.shift;
                    this.main.update(cx, |m, cx| m.preview_mouse_move(pos, free, 8. * scale, cx));
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.main.update(cx, |m, cx| m.preview_mouse_up(cx))),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.main.update(cx, |m, cx| m.preview_mouse_up(cx))),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .child({
                        let canvases = canvases.clone();
                        #[cfg(not(target_os = "macos"))]
                        let image_cache = self.image_cache.clone();
                        canvas(
                            move |bounds, window, _| {
                                bounds_cell.set(Some(bounds));
                                let rects = canvas_rects(bounds, &canvases);
                                let scale = window.scale_factor();
                                for ((canvas, rect), (_, size)) in rects.iter().zip(&canvases) {
                                    let pw = (f32::from(rect.size.width) * scale) as u32;
                                    let ph = (f32::from(rect.size.height) * scale) as u32;
                                    engine.set_preview_size(*canvas, pw.min(size.0), ph.min(size.1));
                                }
                                rects
                            },
                            move |_, rects, window, cx| {
                                for (canvas, rect) in &rects {
                                    if let Some((_, frame)) = frames.iter().find(|(c, _)| c == canvas) {
                                        #[cfg(target_os = "macos")]
                                        window.paint_surface(*rect, frame.0.clone());
                                        #[cfg(not(target_os = "macos"))]
                                        paint_linux_frame(*canvas, *rect, frame, &image_cache, window);
                                    }
                                }
                                if rects.len() > 1 {
                                    for (canvas, rect) in &rects {
                                        paint_canvas_label(*canvas, *rect, *canvas == editing, foreground, muted, window, cx);
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full()
                    })
                    .when(empty, |el| {
                        el.child(
                            v_flex()
                                .absolute()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .text_color(muted)
                                .child(AppIcon::Layers.icon().with_size(px(28.)))
                                .child(div().text_sm().child(tr("Escena vacía", "Empty scene")))
                                .child(div().text_xs().child(tr(
                                    "Añade una fuente con «+» en el panel Fuentes",
                                    "Add a source with “+” in the Sources panel",
                                ))),
                        )
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let Some(((x, y, w, h), crop, locked)) = selection else { return };
                                let Some((_, rect)) =
                                    canvas_rects(bounds, &canvases).into_iter().find(|(c, _)| *c == editing)
                                else {
                                    return;
                                };
                                let k = f32::from(rect.size.width) / canvas_size.0.max(1) as f32;
                                let color = if locked { palette::warn() } else { accent };
                                let left = rect.origin.x + px(x * k);
                                let top = rect.origin.y + px(y * k);
                                let (bw, bh) = (px(w * k), px(h * k));
                                let t = px(1.5);
                                let quad = |x: Pixels, y: Pixels, w: Pixels, h: Pixels| Bounds {
                                    origin: point(x, y),
                                    size: size(w, h),
                                };
                                // Los lados recortados se marcan en verde.
                                for (edge, cropped) in [
                                    (quad(left, top, bw, t), crop.top > 0.),
                                    (quad(left, top + bh - t, bw, t), crop.bottom > 0.),
                                    (quad(left, top, t, bh), crop.left > 0.),
                                    (quad(left + bw - t, top, t, bh), crop.right > 0.),
                                ] {
                                    window.paint_quad(fill(edge, if cropped { palette::ok() } else { color }));
                                }
                                if !locked {
                                    let hs = px(HANDLE);
                                    for ((hx, hy), edges) in handles((x * k, y * k, w * k, h * k)) {
                                        // Esquinas cuadradas; laterales alargados en el sentido del borde.
                                        let (hw, hh) = match edges {
                                            TOP | BOTTOM => (hs * 1.6, hs * 0.7),
                                            LEFT | RIGHT => (hs * 0.7, hs * 1.6),
                                            _ => (hs, hs),
                                        };
                                        let (hx, hy) = (rect.origin.x + px(hx), rect.origin.y + px(hy));
                                        let handle = quad(hx - hw / 2., hy - hh / 2., hw, hh);
                                        window.paint_quad(fill(handle, gpui_kit::white()));
                                        let inner = quad(hx - hw / 2. + t, hy - hh / 2. + t, hw - t * 2., hh - t * 2.);
                                        window.paint_quad(fill(inner, color));
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(twitch_marks)
                    .children(hide_chat),
            )
    }
}

// =====================================================================
// Paneles inferiores
// =====================================================================

struct Dock {
    main: Entity<MainView>,
    columns: Entity<ResizableState>,
    /// Cada columna es una vista cacheada propia (ver `DockColumn`).
    panels: [Entity<DockColumn>; 5],
    meters: Entity<Meters>,
    /// Dónde quedó cada barra de los vúmetros (ver `paint_meter_levels`).
    meter_slots: MeterSlots,
    /// Señal en el micrófono y en el audio del sistema, y si el micro llega
    /// saturado, al último repintado.
    live: (bool, bool, bool),
    /// ⌘ pulsado: las escenas muestran su atajo (⌘1…⌘9).
    scene_hints: bool,
    /// Botón de emisión: cuánto lleva pulsado (ver `Hold`).
    hold: Hold,
    /// Se soltó antes de tiempo: debajo se recuerda que hay que mantenerlo.
    hold_hint: bool,
    /// Al pulsar, inicia o detiene la emisión cuando se cumple el tiempo; al
    /// soltar, quita el aviso al rato. Soltar o volver a pulsar la cancela.
    hold_task: Option<Task<()>>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 4],
}

/// Qué muestra cada columna del panel inferior.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DockPanel {
    Scenes,
    Sources,
    Mixer,
    Destinations,
    Controls,
}

impl DockPanel {
    const ALL: [DockPanel; 5] =
        [DockPanel::Scenes, DockPanel::Sources, DockPanel::Mixer, DockPanel::Destinations, DockPanel::Controls];
}

/// Una columna del panel inferior como vista cacheada propia. Cada una se
/// rehace sólo cuando cambia lo que muestra: en directo, el tick de cada
/// segundo rehace destinos y controles, no escenas, fuentes ni mezclador.
/// (GPUI rehace todas las vistas que contienen a una que cambia, así que con
/// el panel entero en una sola vista se reconstruían las cinco columnas.)
struct DockColumn {
    dock: WeakEntity<Dock>,
    main: Entity<MainView>,
    panel: DockPanel,
    #[cfg(test)]
    renders: usize,
    _subs: Vec<Subscription>,
}

impl DockColumn {
    fn new(dock: WeakEntity<Dock>, main: Entity<MainView>, panel: DockPanel, cx: &mut Context<Self>) -> Self {
        let mut _subs = vec![cx.observe(&main, |_, _, cx| cx.notify())];
        if matches!(panel, DockPanel::Destinations | DockPanel::Controls) {
            // En directo: kbps y estado de cada destino, y lo que muestran los controles.
            let live = main.read(cx).live_signal.clone();
            _subs.push(cx.observe(&live, |_, _, cx| cx.notify()));
        }
        if panel == DockPanel::Mixer {
            let audio = main.read(cx).audio_signal.clone();
            _subs.push(cx.observe(&audio, |_, _, cx| cx.notify()));
        }
        Self {
            dock,
            main,
            panel,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for DockColumn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let root = v_flex().size_full();
        let Some(dock) = self.dock.upgrade() else { return root };
        let main = self.main.clone();
        let d = dock.read(cx);
        let m = main.read(cx);
        let content = match self.panel {
            DockPanel::Scenes => d.scenes_panel(m, cx),
            DockPanel::Sources => d.sources_panel(m, cx),
            DockPanel::Mixer => d.mixer_panel(m, cx),
            DockPanel::Destinations => d.destinations_panel(m, cx),
            DockPanel::Controls => {
                // Relleno del botón de emisión: mientras se anima, un frame tras otro.
                let hold = d.hold.progress(cx.background_executor().now());
                match d.hold {
                    Hold::Idle => {}
                    Hold::Releasing { .. } if hold == 0. => {}
                    _ => window.request_animation_frame(),
                }
                d.controls_panel(m, hold, self.dock.clone(), cx)
            }
        };
        // Como raíz de una vista cacheada, ocupa todo el hueco de su columna.
        root.child(content)
    }
}

/// Lo que hay que mantener pulsado el botón para iniciar o detener la emisión.
pub const HOLD_TO_TOGGLE: Duration = Duration::from_millis(1200);
/// Lo que tarda la barra en vaciarse del todo al soltar antes de tiempo.
const HOLD_RELEASE: Duration = Duration::from_millis(250);
/// Lo que se ve el aviso «Mantén pulsado…» tras soltar antes de tiempo.
const HOLD_HINT: Duration = Duration::from_millis(2500);

/// Estado del botón de mantener pulsado. Mientras no está en reposo, el panel
/// se repinta en cada frame para animar el relleno (sólo dura lo que la pulsación).
#[derive(Clone, Copy, Default, PartialEq)]
enum Hold {
    #[default]
    Idle,
    /// Pulsado desde este instante.
    Pressed(Instant),
    /// Soltado antes de tiempo: el relleno vuelve a cero desde `from`.
    Releasing { from: f32, at: Instant },
}

impl Hold {
    /// Fracción del botón rellena (0–1).
    fn progress(self, now: Instant) -> f32 {
        let secs = |since: Instant| now.saturating_duration_since(since).as_secs_f32();
        match self {
            Hold::Idle => 0.,
            Hold::Pressed(at) => (secs(at) / HOLD_TO_TOGGLE.as_secs_f32()).min(1.),
            Hold::Releasing { from, at } => (from - secs(at) / HOLD_RELEASE.as_secs_f32()).max(0.),
        }
    }
}

/// Rectángulo de cada barra de los vúmetros (micro, sistema y máster; L y R)
/// y la zona visible que la recorta, según el último repintado del panel.
///
/// El panel inferior está cacheado y sólo pinta las pistas, que no cambian; el
/// nivel lo pinta encima `Shell` (que se reconstruye en cada frame de todos
/// modos). Así los vúmetros (~60 Hz) no reconstruyen el panel: GPUI repinta
/// una vista cacheada si cambia cualquiera de sus descendientes, y entonces
/// rehace también todas las que contiene.
type MeterSlots = Rc<std::cell::RefCell<[Option<(Bounds<Pixels>, Bounds<Pixels>)>; 6]>>;

/// Barra de estado: vista cacheada propia, que se repinta cada segundo (CPU,
/// memoria, fps) sin reconstruir el resto de la ventana.
struct StatusBar {
    main: Entity<MainView>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 2],
}

impl StatusBar {
    fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let ticker = main.read(cx).ticker.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&ticker, |_, _, cx| cx.notify())];
        Self {
            main,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for StatusBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        // Vista cacheada: se maqueta como raíz y necesita su ancho explícito.
        status_bar(&self.main, cx).w_full()
    }
}

/// Una columna del panel inferior. Las fijas conservan su ancho al cambiar el
/// tamaño de la ventana; las demás se reparten el espacio que queda.
struct Column {
    default: Option<f32>,
    min: f32,
    max: f32,
    fixed: bool,
}

/// Escenas, fuentes, mezclador, destinos y controles.
const COLUMNS: [Column; 5] = [
    Column { default: Some(190.), min: 140., max: 420., fixed: true },
    Column { default: None, min: 180., max: f32::MAX, fixed: false },
    Column { default: None, min: 220., max: f32::MAX, fixed: false },
    Column { default: None, min: 180., max: f32::MAX, fixed: false },
    Column { default: Some(236.), min: 200., max: 360., fixed: true },
];
/// Separación horizontal entre columnas (la mitad a cada lado de cada una).
const COLUMN_GAP: f32 = 8.;

impl Dock {
    fn new(main: Entity<MainView>, meters: Entity<Meters>, meter_slots: MeterSlots, cx: &mut Context<Self>) -> Self {
        let columns = cx.new(|_| ResizableState::default());
        let dock = cx.weak_entity();
        let panels = DockPanel::ALL.map(|panel| cx.new(|cx| DockColumn::new(dock.clone(), main.clone(), panel, cx)));
        let _subs = [
            // Los anchos guardados de las columnas.
            cx.observe(&main, |_, _, cx| cx.notify()),
            // De los vúmetros, el mezclador sólo muestra si hay señal; el nivel lo pinta `Shell`.
            cx.observe(&meters, |this: &mut Self, meters, cx| {
                let m = meters.read(cx);
                let live = (m.mic_live, m.system_live, m.mic_clipping);
                if live != this.live {
                    this.live = live;
                    this.notify_panel(DockPanel::Mixer, cx);
                }
            }),
            cx.observe(&columns, |_, _, cx| cx.notify()),
            // Recuerda los anchos al soltar un divisor.
            cx.subscribe(&columns, |this: &mut Self, columns, _: &ResizablePanelEvent, cx| {
                let sizes: Vec<f32> = columns.read(cx).sizes().iter().map(|w| f32::from(*w).round()).collect();
                this.main.update(cx, |m, cx| {
                    if sizes.len() == COLUMNS.len() && m.config.ui.dock_columns != sizes {
                        m.config.ui.dock_columns = sizes;
                        m.settings_changed(cx);
                    }
                });
            }),
        ];
        Self {
            main,
            columns,
            panels,
            meters,
            meter_slots,
            live: (false, false, false),
            scene_hints: false,
            hold: Hold::Idle,
            hold_hint: false,
            hold_task: None,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }

    /// La columna `panel` muestra estado del propio panel (atajos, botón de emisión…).
    fn notify_panel(&self, panel: DockPanel, cx: &mut Context<Self>) {
        self.panels[panel as usize].update(cx, |_, cx| cx.notify());
    }

    /// Pulsar el botón de emisión: si se mantiene `HOLD_TO_TOGGLE`, la inicia o la detiene.
    fn press_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hold = Hold::Pressed(cx.background_executor().now());
        self.hold_hint = false;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_TO_TOGGLE).await;
            this.update_in(cx, |dock, window, cx| {
                if !matches!(dock.hold, Hold::Pressed(_)) {
                    return;
                }
                dock.hold = Hold::Idle;
                dock.main.update(cx, |m, cx| m.toggle_stream(window, cx));
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    /// Soltar el botón (o salir de él) antes de tiempo: no hace nada, el relleno
    /// se vacía y debajo se recuerda que hay que mantenerlo pulsado.
    fn release_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.hold, Hold::Pressed(_)) {
            return;
        }
        let now = cx.background_executor().now();
        self.hold = Hold::Releasing { from: self.hold.progress(now), at: now };
        self.hold_hint = true;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_HINT).await;
            this.update(cx, |dock, cx| {
                dock.hold_hint = false;
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    fn set_scene_hints(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.scene_hints != show {
            self.scene_hints = show;
            self.notify_panel(DockPanel::Scenes, cx);
        }
    }

    /// Anchos con los que arrancan las columnas: los guardados, reajustados a
    /// la ventana actual (las fijas se respetan; las demás, en proporción).
    fn initial_widths(saved: &[f32], available: f32) -> [Option<f32>; 5] {
        if saved.len() != COLUMNS.len() || saved.iter().any(|w| !w.is_finite() || *w <= 0.) {
            return COLUMNS.each_ref().map(|c| c.default);
        }
        let width = |ix: usize| saved[ix].clamp(COLUMNS[ix].min, COLUMNS[ix].max);
        let fixed: f32 = (0..COLUMNS.len()).filter(|&ix| COLUMNS[ix].fixed).map(width).sum();
        let flexible: f32 = (0..COLUMNS.len()).filter(|&ix| !COLUMNS[ix].fixed).map(width).sum();
        let scale = ((available - fixed) / flexible).max(0.);
        std::array::from_fn(|ix| {
            let c = &COLUMNS[ix];
            Some(if c.fixed { width(ix) } else { (width(ix) * scale).max(c.min) })
        })
    }
}

/// Divisor (entre columnas o sobre el panel inferior): una línea fina en
/// reposo y una barra de acento al pasar por encima o arrastrar.
fn divider_handle() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let (length, opacity) = match handle.state() {
            ResizeHandleState::Idle => (0., 0.),
            ResizeHandleState::Hovered => (36., 0.55),
            ResizeHandleState::Pressed => (52., 0.85),
            ResizeHandleState::Dragging => (72., 1.),
        };
        // Vertical: el tirador cambia alturas, así que la línea es horizontal.
        let horizontal = handle.axis() == Axis::Vertical;
        let line = div().flex_none().flex().bg(cx.theme().border.opacity(0.6));
        let line = if horizontal { line.h(px(1.)).w_full().justify_center() } else { line.w(px(1.)).h_full().items_center() };
        Some(
            line.when(length > 0., |line| {
                let bar = div().flex_none().rounded_full().bg(palette::accent()).opacity(opacity);
                line.child(if horizontal {
                    bar.h(px(3.)).mt(px(-1.)).w(px(length))
                } else {
                    bar.w(px(3.)).ml(px(-1.)).h(px(length))
                })
            })
            .into_any_element(),
        )
    })
}

fn column(ix: usize, width: Option<f32>, content: Div) -> ResizablePanel {
    let c = &COLUMNS[ix];
    resizable_panel()
        .px(px(COLUMN_GAP / 2.))
        .size_range(px(c.min)..px(c.max))
        .when_some(width, |panel, w| panel.size(px(w)))
        .when(c.fixed, |panel| panel.fixed())
        .child(content.flex_1())
}

/// `title` y `title_en`: el título en español y en inglés. El selector de los
/// tests usa siempre el español.
fn panel(
    title: &'static str,
    title_en: &'static str,
    actions: impl IntoElement,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    v_flex()
        // El selector sólo existe para comprobar en los tests que ocupa toda su columna.
        .debug_selector(move || format!("panel-{title}"))
        .h_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            h_flex()
                .flex_none()
                .h(px(28.))
                .pl_3()
                .pr_1()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(tr(title, title_en).to_uppercase()),
                )
                .child(actions),
        )
        .child(div().flex_1().min_h_0().child(body))
}

fn tool(id: &'static str, icon: impl Into<Icon>, tip: &'static str) -> Button {
    Button::new(id).ghost().xsmall().icon(icon.into()).tooltip(tip)
}

/// Icono del set Lucide incluido en gpui-kit que no tiene variante en `IconName`.
fn lucide(name: &'static str) -> Icon {
    Icon::default().path(SharedString::from(format!("icons/{name}.svg")))
}

/// Opción de menú contextual que actúa sobre `MainView`.
fn menu_item(
    main: &WeakEntity<MainView>,
    label: &'static str,
    f: impl Fn(&mut MainView, &mut Window, &mut Context<MainView>) + 'static,
) -> PopupMenuItem {
    let main = main.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        main.update(cx, |m, cx| f(m, window, cx)).ok();
    })
}

fn scene_menu(
    menu: PopupMenu,
    main: &WeakEntity<MainView>,
    id: u64,
    current_transition: Option<SceneTransition>,
    custom_transitions: Vec<CustomTransition>,
    default_duration_ms: u32,
    can_paste: bool,
    can_delete: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let weak_sub = main.clone();
    menu.item(menu_item(main, tr("Copiar escena", "Copy scene"), move |m, window, cx| m.copy_scene(id, window, cx)).action(Box::new(CopyItem)))
        .item(
            menu_item(main, tr("Pegar", "Paste"), move |m, _, cx| {
                m.focus_scene(id, cx);
                m.paste(cx);
            })
            .action(Box::new(PasteItem))
            .disabled(!can_paste),
        )
        .item(menu_item(main, tr("Duplicar", "Duplicate"), move |m, _, cx| {
            m.focus_scene(id, cx);
            m.duplicate_scene(cx);
        }))
        .separator()
        .submenu(tr("Transición", "Transition"), window, cx, move |mut sub, _, _| {
            let weak = weak_sub.clone();
            sub = sub.item(
                PopupMenuItem::new(tr("Global (predeterminada)", "Global (default)"))
                    .checked(current_transition.is_none())
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.set_scene_transition(id, None, cx)).ok();
                    }),
            );
            sub = sub.separator();
            for kind in TransitionKind::ALL {
                let weak = weak_sub.clone();
                let dur = if kind == TransitionKind::Cut { 0 } else { default_duration_ms };
                let checked = matches!(current_transition, Some(SceneTransition::Builtin { kind: k, .. }) if k == kind);
                let label = if kind == TransitionKind::Cut {
                    kind.label().to_string()
                } else {
                    format!("{} ({dur} ms)", kind.label())
                };
                sub = sub.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                    weak.update(cx, |m, cx| {
                        m.set_scene_transition(id, Some(SceneTransition::Builtin { kind, duration_ms: dur }), cx)
                    })
                    .ok();
                }));
            }
            if !custom_transitions.is_empty() {
                sub = sub.separator().label(tr("Personalizadas", "Custom"));
                for custom in &custom_transitions {
                    let weak = weak_sub.clone();
                    let tid = custom.id;
                    let checked = current_transition == Some(SceneTransition::Custom(tid));
                    let icon = if custom.kind == TransitionKind::Stinger {
                        AppIcon::Film.icon()
                    } else {
                        AppIcon::Blend.icon()
                    };
                    sub = sub.item(
                        PopupMenuItem::new(custom.name.clone())
                            .icon(icon.mr_1())
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                weak.update(cx, |m, cx| m.set_scene_transition(id, Some(SceneTransition::Custom(tid)), cx))
                                    .ok();
                            }),
                    );
                }
            }
            let weak = weak_sub.clone();
            sub.separator().item(
                PopupMenuItem::new(tr("Gestionar transiciones…", "Manage transitions…"))
                    .icon(Icon::new(IconName::Settings).mr_1())
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |m, cx| dialogs::manage_transitions(m, window, cx)).ok();
                    }),
            )
        })
        .separator()
        .item(menu_item(main, tr("Renombrar…", "Rename…"), move |m, window, cx| {
            m.focus_scene(id, cx);
            dialogs::rename_scene(m, window, cx);
        }))
        .item(
            menu_item(main, tr("Eliminar", "Delete"), move |m, _, cx| {
                m.focus_scene(id, cx);
                m.delete_scene(cx);
            })
            .disabled(!can_delete),
        )
}

fn source_menu(menu: PopupMenu, main: &WeakEntity<MainView>, id: u64, can_paste: bool) -> PopupMenu {
    menu.item(menu_item(main, tr("Copiar fuente", "Copy source"), move |m, window, cx| m.copy_source(id, window, cx)).action(Box::new(CopyItem)))
        .item(menu_item(main, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
        .separator()
        .item(menu_item(main, tr("Propiedades…", "Properties…"), move |m, window, cx| {
            m.focus_source(id, cx);
            dialogs::edit_source(m, id, window, cx);
        }))
        .item(
            menu_item(main, tr("Eliminar", "Delete"), move |m, _, cx| {
                m.focus_source(id, cx);
                m.delete_selected(cx);
            })
            .action(Box::new(DeleteSelected)),
        )
}

/// Problemas que conviene revisar antes de emitir (vacío: todo en orden).
pub fn preflight_problems(config: &Config, mic_live: bool, health: &[(u64, FrameHealth)]) -> Vec<String> {
    let mut problems = Vec::new();
    let audio = &config.audio;
    if audio.mic_enabled && audio.mic_muted {
        problems.push(tr("El micrófono está silenciado.", "The microphone is muted.").to_string());
    } else if audio.mic_enabled && !mic_live {
        problems.push(
            tr(
                "El micrófono no recibe señal: revisa que esté conectado y que CachyCast tenga permiso.",
                "The microphone has no signal: check that it's connected and that CachyCast has permission.",
            )
            .into(),
        );
    }
    let scene = config.active_scene();
    for (id, state) in health {
        let Some(source) = scene.sources.iter().find(|s| s.id == *id) else { continue };
        match state {
            FrameHealth::Missing => problems.push(trf!(
                "«{}» no muestra imagen: revisa el permiso, el dispositivo o la ventana capturada.",
                "“{}” shows no image: check the permission, the device or the captured window.",
                source.name
            )),
            FrameHealth::Black => problems.push(trf!("«{}» se ve en negro.", "“{}” is showing black.", source.name)),
            FrameHealth::Ok => {}
        }
    }
    for dest in config.destinations.iter().filter(|d| d.enabled) {
        if dest.key.trim().is_empty() {
            problems.push(trf!("{}: falta la clave de emisión.", "{}: stream key missing.", dest.name));
        } else if dest.server.trim().is_empty() {
            problems.push(trf!("{}: falta la URL del servidor.", "{}: server URL missing.", dest.name));
        } else if config.dest_canvas(dest) == Canvas::Main
            && config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc()
            && !dest.uses_enhanced(config)
        {
            problems.push(trf!(
                "{} no admite HEVC: elige H.264 en Ajustes → Salida.",
                "{} doesn't support HEVC: choose H.264 in Settings → Output.",
                dest.name
            ));
        }
        if dest.test_mode() {
            problems.push(trf!(
                "{} está en modo prueba: no saldrás en directo ahí.",
                "{} is in test mode: you won't go live there.",
                dest.name
            ));
        }
    }
    problems
}

/// "1.234" (separador de miles español; en inglés, "1,234").
pub fn format_count(n: u64) -> String {
    let separator = if crate::i18n::is_english() { ',' } else { '.' };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// Cada cuenta atrás de todas las escenas y si se ve (visible en la escena activa).
fn countdowns_shown(config: &Config) -> HashMap<u64, bool> {
    config
        .scenes
        .iter()
        .flat_map(|scene| {
            let active = scene.id == config.active_scene;
            scene
                .sources
                .iter()
                .filter(|s| matches!(s.kind, SourceKind::Countdown(_)))
                .map(move |s| (s.id, active && s.visible))
        })
        .collect()
}

/// Lo que influye en el tamaño de la caja de una cuenta atrás (no los colores).
fn countdown_layout(c: &Countdown) -> (Vec<String>, CountdownStyle) {
    let mut style = c.style.clone();
    (style.rgb, style.bg_rgb, style.bg_opacity, style.bg_radius) = (0, 0, 0., 0.);
    if !style.background {
        style.bg_padding = 0.;
    }
    (c.layout_texts(), style)
}

fn relayout_countdown(source: &mut Source, before: &Countdown, after: &Countdown) -> bool {
    if countdown_layout(before) == countdown_layout(after) {
        return false;
    }
    let Some(new) = compositor::countdown_size(after) else { return false };
    // Escala actual de la caja respecto a su contenido: se conserva al cambiar el texto.
    let old = compositor::countdown_size(before).unwrap_or(new);
    let scale = (source.w / old.0.max(1.)).min(source.h / old.1.max(1.));
    let (w, h) = ((new.0 * scale).round().max(1.), (new.1 * scale).round().max(1.));
    let (cx, cy) = (source.x + source.w / 2., source.y + source.h / 2.);
    source.set_rect(((cx - w / 2.).round(), (cy - h / 2.).round(), w, h));
    true
}

fn source_icon(kind: &SourceKind) -> Icon {
    match kind {
        SourceKind::Display { .. } => AppIcon::Monitor.icon(),
        SourceKind::Window { .. } => AppIcon::Window.icon(),
        SourceKind::Camera { .. } => AppIcon::Camera.icon(),
        SourceKind::Image { .. } => AppIcon::Image.icon(),
        SourceKind::Video { .. } => AppIcon::Film.icon(),
        SourceKind::Color { .. } => Icon::new(IconName::Palette),
        SourceKind::Text { .. } => AppIcon::Type.icon(),
        SourceKind::Countdown(_) => AppIcon::Timer.icon(),
        SourceKind::Chat(_) => AppIcon::MessageSquare.icon(),
        SourceKind::ChatFeed(_) => AppIcon::MessagesSquare.icon(),
        SourceKind::Browser(_) => lucide("globe"),
        SourceKind::TwitchAlerts(_) => super::twitch_glyph(),
    }
}

impl Dock {
    fn scenes_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let actions = h_flex()
            .gap_0p5()
            .child(tool("scene-add", IconName::Plus, tr("Nueva escena", "New scene")).on_click(on(main, |m, _: &ClickEvent, _, cx| m.add_scene(cx))))
            .child(tool("scene-dup", IconName::Copy, tr("Duplicar escena", "Duplicate scene")).on_click(on(main, |m, _: &ClickEvent, _, cx| m.duplicate_scene(cx))))
            .child(
                tool("scene-rename", AppIcon::Pencil.icon(), tr("Renombrar escena", "Rename scene"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| dialogs::rename_scene(m, window, cx))),
            )
            .child(
                tool("scene-del", IconName::Delete, tr("Eliminar escena", "Delete scene"))
                    .disabled(m.config.scenes.len() <= 1)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.delete_scene(cx))),
            );
        let can_paste = m.has_clip();
        let can_delete = m.config.scenes.len() > 1;
        let custom_transitions = m.config.transitions.clone();
        let default_duration_ms = m.config.transition.duration_ms;
        let rows = m.config.scenes.iter().enumerate().map(|(ix, scene)| {
            let active = scene.id == m.config.active_scene;
            let id = scene.id;
            let scene_transition = scene.transition.clone();
            let transition_badge = m.config.scene_transition_label(scene);
            let custom_for_menu = custom_transitions.clone();
            h_flex()
                .id(("scene", ix))
                .h(px(30.))
                .px_2()
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(active, |el| el.bg(palette::row_selected()))
                .when(!active, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.focus_scene(id, cx)))
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| m.focus_scene(id, cx)))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(if active { palette::accent() } else { theme.border }),
                )
                .child(div().flex_1().min_w_0().truncate().text_sm().child(scene.name.clone()))
                .when_some(transition_badge, |el, label| {
                    let tip = trf!("Transición de esta escena: {label}", "Transition for this scene: {label}");
                    el.child(
                        div()
                            .id(("scene-tr", ix))
                            .text_color(theme.muted_foreground)
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .child(AppIcon::Blend.icon().xsmall()),
                    )
                })
                .when(self.scene_hints && ix < 9, |el| {
                    el.child(div().text_xs().text_color(theme.muted_foreground).child(format!("⌘{}", ix + 1)))
                })
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, window, cx| {
                        scene_menu(
                            menu,
                            &weak,
                            id,
                            scene_transition.clone(),
                            custom_for_menu.clone(),
                            default_duration_ms,
                            can_paste,
                            can_delete,
                            window,
                            cx,
                        )
                    }
                })
        });
        let list = v_flex().size_full().p_1().gap_0p5().overflow_y_scrollbar().children(rows);
        let body = div().id("scenes-list").size_full().child(list).context_menu({
            let weak = main.downgrade();
            move |menu, _, _| {
                menu.item(menu_item(&weak, tr("Nueva escena", "New scene"), |m, _, cx| m.add_scene(cx)))
                    .item(menu_item(&weak, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
            }
        });
        panel("Escenas", "Scenes", actions, body, cx)
    }

    fn sources_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let has_selection = m.selected.is_some();
        let weak = main.downgrade();
        let add = Button::new("source-add").ghost().xsmall().icon(IconName::Plus).tooltip(tr("Añadir fuente", "Add source")).dropdown_menu(
            move |menu, _, _| {
                let item = |label: &'static str, icon: Icon, kind: dialogs::NewSource| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).icon(icon.mr_1()).on_click(move |_, window, cx| {
                        weak.update(cx, |m, cx| dialogs::add_source(m, kind, window, cx)).ok();
                    })
                };
                menu.item(item(tr("Captura de pantalla", "Screen capture"), AppIcon::Monitor.icon(), dialogs::NewSource::Display))
                    .item(item(tr("Captura de ventana", "Window capture"), AppIcon::Window.icon(), dialogs::NewSource::Window))
                    .item(item(tr("Cámara", "Camera"), AppIcon::Camera.icon(), dialogs::NewSource::Camera))
                    .separator()
                    .item(item(tr("Imagen", "Image"), AppIcon::Image.icon(), dialogs::NewSource::Image))
                    .item(item(tr("Vídeo", "Video"), AppIcon::Film.icon(), dialogs::NewSource::Video))
                    .item(item(tr("Texto", "Text"), AppIcon::Type.icon(), dialogs::NewSource::Text))
                    .item(item("Color", Icon::new(IconName::Palette), dialogs::NewSource::Color))
                    .item(item(tr("Cuenta atrás", "Countdown"), AppIcon::Timer.icon(), dialogs::NewSource::Countdown))
                    .item(item("Chat", AppIcon::MessagesSquare.icon(), dialogs::NewSource::ChatFeed))
                    .item(item(tr("Chat individual", "Chat message"), AppIcon::MessageSquare.icon(), dialogs::NewSource::Chat))
                    .item(item(tr("Alertas de Twitch", "Twitch alerts"), super::twitch_glyph(), dialogs::NewSource::TwitchAlerts))
                    .item(item(tr("Navegador (web)", "Browser (web)"), lucide("globe"), dialogs::NewSource::Browser))
            },
        );
        let actions = h_flex()
            .gap_0p5()
            .child(add)
            .child(
                tool("source-up", IconName::ArrowUp, tr("Traer adelante", "Bring forward"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.reorder_selected(1, cx))),
            )
            .child(
                tool("source-down", IconName::ArrowDown, tr("Enviar atrás", "Send backward"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.reorder_selected(-1, cx))),
            )
            .child(
                tool("source-props", IconName::Settings2, tr("Propiedades", "Properties"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        if let Some(id) = m.selected {
                            dialogs::edit_source(m, id, window, cx);
                        }
                    })),
            )
            .child(
                tool("source-del", IconName::Delete, tr("Eliminar fuente (⌫)", "Delete source (⌫)"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.delete_selected(cx))),
            );
        let can_paste = matches!(m.clipboard, Some(Clip::Source(_)));
        // La lista muestra primero la fuente que queda delante.
        let now = now_ms();
        let editing = m.editing_canvas();
        let rows = m.config.active_scene().sources.iter().rev().enumerate().map(|(ix, source)| {
            let id = source.id;
            let selected = m.selected == Some(id);
            let visible = source.layout(editing).visible;
            let dim = if visible { theme.foreground } else { theme.muted_foreground };
            let countdown = match &source.kind {
                SourceKind::Countdown(c) => Some((c.is_running(now), c.state == CountdownState::Stopped)),
                _ => None,
            };
            let dragged = DraggedSource { id, row: ix, name: source.name.clone().into(), icon: source_icon(&source.kind) };
            h_flex()
                .id(("source", ix))
                .debug_selector(move || format!("source-row-{ix}"))
                .h(px(30.))
                .pl_2()
                .pr_1()
                // El hueco de la raya que marca dónde caerá una fuente arrastrada.
                .py(px(2.))
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(selected, |el| el.bg(palette::row_selected()))
                .when(!selected, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                // Raya arriba si sube (queda delante) y abajo si baja.
                .drag_over::<DraggedSource>(move |style, dragged, _, _| match dragged.row.cmp(&ix) {
                    std::cmp::Ordering::Greater => style.border_t_2().pt_0().border_color(palette::accent()),
                    std::cmp::Ordering::Less => style.border_b_2().pb_0().border_color(palette::accent()),
                    std::cmp::Ordering::Equal => style,
                })
                .on_drop(on(main, move |m, dragged: &DraggedSource, _, cx| m.drop_source(dragged.id, id, cx)))
                .on_click(on(main, move |m, ev: &ClickEvent, window, cx| {
                    m.focus_source(id, cx);
                    if ev.click_count() >= 2 {
                        dialogs::edit_source(m, id, window, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| m.focus_source(id, cx)))
                .child(source_icon(&source.kind).small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(dim).child(source.name.clone()))
                .when_some(countdown, |el, (running, stopped)| {
                    el.child(
                        Button::new(("source-timer", ix))
                            .ghost()
                            .xsmall()
                            .icon(if running { AppIcon::Pause.icon() } else { AppIcon::Play.icon() })
                            .tooltip(if running { tr("Pausar cuenta atrás", "Pause countdown") } else { tr("Iniciar cuenta atrás", "Start countdown") })
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.countdown_toggle(id, cx))),
                    )
                    // Siempre presente (deshabilitado si está parada) para que los
                    // botones de la fila no se desplacen al pulsar play.
                    .child(
                        Button::new(("source-timer-reset", ix))
                            .ghost()
                            .xsmall()
                            .icon(AppIcon::RotateCcw.icon())
                            .tooltip(tr("Reiniciar cuenta atrás", "Reset countdown"))
                            .disabled(stopped)
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.countdown_reset(id, cx))),
                    )
                })
                .child(
                    Button::new(("source-lock", ix))
                        .ghost()
                        .xsmall()
                        .icon(if source.locked { AppIcon::Lock.icon() } else { AppIcon::Unlock.icon() })
                        .tooltip(if source.locked { tr("Desbloquear", "Unlock") } else { tr("Bloquear posición", "Lock position") })
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                            if let Some(s) = m.source_mut(id) {
                                s.locked = !s.locked;
                                m.scene_changed(cx);
                            }
                        })),
                )
                .child(
                    Button::new(("source-eye", ix))
                        .ghost()
                        .xsmall()
                        .icon(if visible { IconName::Eye } else { IconName::EyeOff })
                        .tooltip(if visible { tr("Ocultar", "Hide") } else { tr("Mostrar", "Show") })
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                            if m.edit_source(id, |s| s.visible = !s.visible).is_some() {
                                m.scene_changed(cx);
                            }
                        })),
                )
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, _, _| source_menu(menu, &weak, id, can_paste)
                })
        });
        let list = v_flex().size_full().p_1().gap_0p5().overflow_y_scrollbar().children(rows);
        let body = div().id("sources-list").size_full().child(list).context_menu({
            let weak = main.downgrade();
            move |menu, _, _| menu.item(menu_item(&weak, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
        });
        panel("Fuentes", "Sources", actions, body, cx)
    }

    /// Tramos de la escala de color de `meters::segments` hasta `db`, con opacidad `alpha`.
    fn meter_scale(db: f32, alpha: f32) -> Div {
        let segments = meters::segments(db);
        let last = segments.len().saturating_sub(1);
        h_flex().size_full().children(segments.into_iter().enumerate().map(|(i, (width, from, to))| {
            let (from, to) = (from.opacity(alpha), to.opacity(alpha));
            let fill: Background = if from == to {
                from.into()
            } else {
                linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.))
            };
            div()
                .h_full()
                .w(relative(width))
                .flex_none()
                .when(i == 0, |d| d.rounded_l_full())
                .when(i == last, |d| d.rounded_r_full())
                .bg(fill)
        }))
    }

    /// Par de barras L/R (huecos `slot` y `slot + 1` de `meter_slots`). Activas,
    /// el fondo deja ver tenue la escala de color (verde → amarillo → rojo según
    /// la zona de dB) y el nivel la pinta entera encima; desactivadas o en
    /// silencio, en gris. Aquí sólo se pinta la pista, que no cambia: el nivel
    /// lo pinta `paint_meter_levels` en la posición que se anota aquí.
    fn meter(&self, slot: usize, active: bool, cx: &App) -> Div {
        let theme = cx.theme();
        let bar = |slot: usize| {
            let slots = self.meter_slots.clone();
            let track = div().relative().h(px(4.)).w_full().rounded_full().bg(theme.muted).overflow_hidden();
            track.when(active, |track| track.child(Self::meter_scale(0., 0.2))).child(
                canvas(
                    move |bounds, window, _| {
                        slots.borrow_mut()[slot] = Some((bounds, window.content_mask().bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
        };
        v_flex().gap(px(3.)).child(bar(slot)).child(bar(slot + 1))
    }

    /// Selector del micrófono del mezclador. Los dispositivos se vuelven a listar al
    /// abrirlo, así aparece lo que se acabe de enchufar.
    fn mic_device_menu(&self, m: &MainView) -> impl IntoElement {
        let current = m.config.audio.mic_device.clone();
        let label = settings::mic_choices(&m.mics, m.default_mic.as_ref(), &current)
            .into_iter()
            .find(|(_, id)| *id == current)
            .map(|(label, _)| label)
            .unwrap_or_default();
        let weak = self.main.downgrade();
        Button::new("mixer-mic-device")
            .ghost()
            .xsmall()
            .max_w_full()
            .icon(IconName::Mic)
            .label(label)
            .dropdown_caret(true)
            .tooltip(tr("Dispositivo de entrada", "Input device"))
            .dropdown_menu(move |mut menu, _, cx| {
                // Usa la caché refrescada cada segundo en segundo plano para no bloquear
                // el hilo de la UI en CoreAudio al abrir el menú.
                let (mics, default, current) = weak
                    .read_with(cx, |m, _| (m.mics.clone(), m.default_mic.clone(), m.config.audio.mic_device.clone()))
                    .unwrap_or_default();
                for (label, id) in settings::mic_choices(&mics, default.as_ref(), &current) {
                    let weak = weak.clone();
                    let checked = id == current;
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| {
                            m.config.audio.mic_device = id.clone();
                            m.audio_changed(cx);
                        })
                        .ok();
                    }));
                }
                menu
            })
    }

    fn mixer_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let audio = &m.config.audio;
        let meters = self.meters.read(cx);
        let channel = |id: &'static str,
                       name: &'static str,
                       source: AnyElement,
                       enabled: bool,
                       muted: bool,
                       volume: f32,
                       live: bool,
                       clipping: bool,
                       slot: usize,
                       slider: &Entity<SliderState>,
                       icons: (Icon, Icon),
                       toggle: fn(&mut MainView),
                       enable: fn(&mut MainView)| {
            let db = if volume <= 0.001 { "-∞ dB".to_string() } else { format!("{:+.1} dB", 20. * volume.log10()) };
            let state = if !enabled {
                tr("desactivado", "disabled")
            } else if live {
                ""
            } else {
                tr("sin señal", "no signal")
            };
            // Lo que llega recortado del dispositivo no se puede reparar aquí.
            let clipping = enabled && live && clipping;
            v_flex()
                .gap_1p5()
                .px_3()
                .py_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().text_sm().child(name))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(state))
                                .when(clipping, |el| {
                                    el.child(
                                        div()
                                            .id((id, 2usize))
                                            .text_xs()
                                            .text_color(palette::live())
                                            .child(tr("satura", "clipping"))
                                            .tooltip(|window, cx| {
                                                Tooltip::new(tr(
                                                    "La señal ya llega recortada del micrófono o de la interfaz. \
                                                     Baja su ganancia de entrada (o el volumen de entrada en \
                                                     Ajustes del Sistema → Sonido) hasta que deje de aparecer.",
                                                    "The signal is already clipped when it leaves the microphone \
                                                     or the interface. Lower its input gain (or the input volume \
                                                     in System Settings → Sound) until this goes away.",
                                                ))
                                                .build(window, cx)
                                            }),
                                    )
                                }),
                        )
                        .when(!enabled, |el| {
                            el.child(Button::new((id, 1usize)).xsmall().outline().label(tr("Activar", "Enable")).on_click(on(
                                main,
                                move |m, _: &ClickEvent, _, cx| {
                                    enable(m);
                                    m.audio_changed(cx);
                                },
                            )))
                        })
                        .when(enabled, |el| el.child(div().text_xs().text_color(theme.muted_foreground).child(db))),
                )
                .child(source)
                .child(self.meter(slot, enabled && !muted, cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new(id)
                                .ghost()
                                .xsmall()
                                .icon(if muted { icons.1 } else { icons.0 })
                                .when(muted, |b| b.text_color(palette::live()))
                                .tooltip(if muted { tr("Activar sonido", "Unmute") } else { tr("Silenciar", "Mute") })
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                                    toggle(m);
                                    m.audio_changed(cx);
                                })),
                        )
                        .child(div().flex_1().child(Slider::new(slider).disabled(!enabled))),
                )
        };
        let body = v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(channel(
                "mute-mic",
                tr("Micrófono", "Microphone"),
                // El selector sólo existe para localizar el desplegable en los tests de clic.
                h_flex().min_w_0().debug_selector(|| "mixer-mic-device".into()).child(self.mic_device_menu(m)).into_any_element(),
                audio.mic_enabled,
                audio.mic_muted,
                audio.mic_volume,
                meters.mic_live,
                meters.mic_clipping,
                0,
                &m.mic_slider,
                (Icon::new(IconName::Mic), AppIcon::MicOff.icon()),
                |m| m.config.audio.mic_muted = !m.config.audio.mic_muted,
                |m| m.config.audio.mic_enabled = true,
            ))
            .child(div().h(px(1.)).mx_3().bg(theme.border))
            .child(channel(
                "mute-system",
                tr("Audio del sistema", "System audio"),
                // No hay dispositivo que elegir: se captura la mezcla de todo el Mac.
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(tr(
                        "Todo lo que suena en el sistema (PipeWire / escritorio)",
                        "Everything playing on the system (PipeWire / desktop)",
                    ))
                    .into_any_element(),
                audio.system_enabled,
                audio.system_muted,
                audio.system_volume,
                meters.system_live,
                false,
                2,
                &m.system_slider,
                (AppIcon::Volume.icon(), AppIcon::VolumeOff.icon()),
                |m| m.config.audio.system_muted = !m.config.audio.system_muted,
                |m| m.config.audio.system_enabled = true,
            ))
            .child(div().h(px(1.)).mx_3().bg(theme.border))
            .child(
                v_flex()
                    .gap_1p5()
                    .px_3()
                    .py_2()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(tr("Salida (máster)", "Output (master)")))
                    .child(self.meter(4, true, cx)),
            );
        panel("Mezclador de audio", "Audio mixer", div(), body, cx)
    }

    fn destination_row(&self, ix: usize, dest: &Destination, m: &MainView, cx: &App) -> Stateful<Div> {
        let main = &self.main;
        let theme = cx.theme();
        let id = dest.id;
        let stat = m.dest_stats(id);
        // Una señal vertical sigue siéndolo aunque el lienzo esté apagado (se enciende con ella).
        let canvas = if dest.needs_vertical() { Canvas::Vertical } else { m.config.dest_canvas(dest) };
        // Twitch con Enhanced Broadcasting lleva sus propios codificadores.
        let enhanced = dest.uses_enhanced(&m.config);
        let enhanced_state = if enhanced && m.stats.streaming { m.stats.enhanced.clone() } else { None };
        let hevc_unsupported = !enhanced
            && canvas == Canvas::Main
            && m.config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc();
        let over_bitrate = !enhanced && m.config.canvas_bitrate(canvas) > dest.platform.max_bitrate_kbps();
        let (status, status_color, detail): (String, Hsla, Option<String>) = match stat.and_then(|s| Some((s, s.state.clone()?))) {
            Some((s, DestState::Live)) => {
                let dropped = if s.dropped_frames > 0 {
                    trf!(" · {} perdidos", " · {} dropped", s.dropped_frames)
                } else {
                    String::new()
                };
                // En modo prueba Twitch recibe la emisión pero no la publica.
                let on_air =
                    if dest.test_mode() { tr("Prueba (no público)", "Test (not public)") } else { tr("En vivo", "Live") };
                let live = format!("{on_air} · {} kbps{dropped}", s.kbps);
                match enhanced_state {
                    Some(EnhancedState::Active { summary, warning }) => (
                        format!("{on_air} · Enhanced · {} kbps{dropped}", s.kbps),
                        palette::ok(),
                        Some(match warning {
                            Some(w) => format!("Enhanced Broadcasting: {summary}\n{w}"),
                            None => format!("Enhanced Broadcasting: {summary}"),
                        }),
                    ),
                    Some(EnhancedState::Fallback(reason)) => (
                        live,
                        palette::warn(),
                        Some(trf!(
                            "Enhanced Broadcasting no disponible ({reason}). Twitch recibe la emisión normal.",
                            "Enhanced Broadcasting unavailable ({reason}). Twitch gets the regular stream."
                        )),
                    ),
                    _ => (live, palette::ok(), None),
                }
            }
            Some((_, DestState::Connecting)) if enhanced_state == Some(EnhancedState::Preparing) => {
                (tr("Pidiendo calidades a Twitch…", "Asking Twitch for qualities…").into(), palette::warn(), None)
            }
            Some((_, DestState::Connecting)) => (tr("Conectando…", "Connecting…").into(), palette::warn(), None),
            Some((_, DestState::Reconnecting { attempt, error })) => (
                trf!("Reconectando (intento {attempt})", "Reconnecting (attempt {attempt})"),
                palette::warn(),
                Some(error),
            ),
            Some((_, DestState::Failed(error))) => ("Error".into(), palette::live(), Some(error)),
            Some((_, DestState::Stopped)) => (tr("Detenido", "Stopped").into(), theme.muted_foreground, None),
            None if !dest.is_configured() => {
                (tr("Falta la clave de emisión", "Stream key missing").into(), theme.muted_foreground, None)
            }
            None if hevc_unsupported && dest.enabled => {
                (tr("No admite HEVC: usa H.264", "No HEVC support: use H.264").into(), palette::warn(), None)
            }
            None if over_bitrate && dest.enabled => (
                trf!(
                    "Listo · el directo irá a {} kbps",
                    "Ready · will stream at {} kbps",
                    m.config.stream_bitrate(canvas)
                ),
                palette::warn(),
                None,
            ),
            None if dest.test_mode() && dest.enabled => {
                (tr("Listo · modo prueba", "Ready · test mode").into(), palette::warn(), None)
            }
            None if enhanced && dest.enabled => (
                tr("Listo · Enhanced Broadcasting", "Ready · Enhanced Broadcasting").into(),
                theme.muted_foreground,
                None,
            ),
            None => (
                if dest.enabled { tr("Listo", "Ready") } else { tr("Desactivado", "Disabled") }.into(),
                theme.muted_foreground,
                None,
            ),
        };
        h_flex()
            .id(("dest", ix))
            .h(px(36.))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .hover(|s| s.bg(palette::row_hover()))
            .when_some(detail, |el, detail| {
                el.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    // Desactivado: logo y textos atenuados; el interruptor queda nítido.
                    .when(!dest.enabled, |el| el.opacity(0.4))
                    .child(super::platform_logo(dest.platform, theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(dest.name.clone()))
                                    .when(canvas == Canvas::Vertical, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .px_1()
                                                .rounded(px(4.))
                                                .bg(palette::accent().opacity(0.18))
                                                .text_color(palette::accent())
                                                .text_xs()
                                                .child("Vertical"),
                                        )
                                    }),
                            )
                            .child(div().text_xs().truncate().text_color(status_color).child(status)),
                    ),
            )
            .child(
                Switch::new(("dest-switch", ix))
                    .small()
                    .checked(dest.enabled)
                    .on_change(on(main, move |m, on: &bool, window, cx| m.set_destination_enabled(id, *on, window, cx))),
            )
    }

    fn destinations_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let actions = h_flex()
            .child(
                tool("dest-pages", lucide("globe"), tr("Abrir las páginas de los destinos activos", "Open the pages of the active destinations"))
                    .disabled(m.live_pages(cx).is_empty())
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| m.open_live_pages(window, cx))),
            )
            .child(
                tool("dest-config", IconName::Settings2, tr("Configurar destinos", "Set up destinations"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            );
        let theme = cx.theme();
        let groups: Vec<_> = m
            .config
            .destination_groups
            .iter()
            .enumerate()
            .map(|(ix, g)| {
                let id = g.id;
                let active = m.config.group_matches_current(g);
                let count = g.destination_ids.len();
                let tip = trf!("{count} destinos en este grupo", "{count} destinations in this group");
                Button::new(("dock-dest-group", ix))
                    .xsmall()
                    .label(g.name.clone())
                    .tooltip(tip)
                    .map(|b| if active { b.primary() } else { b.outline() })
                    .on_click(on(main, move |m, _: &ClickEvent, window, cx| m.apply_destination_group(id, window, cx)))
            })
            .collect();
        let rows: Vec<_> =
            m.config.destinations.iter().enumerate().map(|(ix, d)| self.destination_row(ix, d, m, cx)).collect();
        let body = v_flex()
            .size_full()
            .when(!groups.is_empty(), |el| {
                el.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .px_2()
                        .py_1p5()
                        .border_b_1()
                        .border_color(theme.border)
                        .children(groups),
                )
            })
            .child(v_flex().flex_1().min_h_0().p_1().overflow_y_scrollbar().children(rows));
        panel("Destinos", "Destinations", actions, body, cx)
    }

    /// `hold`: fracción rellena del botón de emisión, que se mantiene pulsado.
    fn controls_panel(&self, m: &MainView, hold: f32, dock: WeakEntity<Dock>, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let streaming = m.stats.streaming;
        let recording = m.stats.recording;
        let active = m.config.destinations.iter().filter(|d| d.enabled && d.is_configured()).count();
        let stream = hold_button(
            "toggle-stream",
            if streaming { Icon::new(IconName::Square) } else { AppIcon::Radio.icon() },
            if streaming { tr("Detener transmisión", "Stop streaming") } else { tr("Iniciar transmisión", "Start streaming") },
            if streaming { palette::live() } else { palette::accent() },
            hold,
            dock,
        );
        // Parar una grabación no necesita confirmación: se detiene al hacer clic.
        let record = Button::new("toggle-record")
            .w_full()
            .icon(if recording { Icon::new(IconName::Square) } else { AppIcon::Record.icon() })
            .label(if recording { tr("Detener grabación", "Stop recording") } else { tr("Iniciar grabación", "Start recording") })
            .map(|b| if recording { b.danger() } else { b.outline() })
            .on_click(on(main, |m, _: &ClickEvent, window, cx| m.toggle_record(window, cx)));
        let summary = format!(
            "{} · {} kbps · AAC {} kbps",
            if m.config.output.encoder.is_hevc() { "HEVC" } else { "H.264" },
            m.config.output.video_bitrate_kbps,
            m.config.output.audio_bitrate_kbps
        );
        let transition = m.config.transition.clone();
        let custom_transitions = m.config.transitions.clone();
        let transition_label = m.config.active_transition_label();
        let weak = main.downgrade();
        let transition_menu = Button::new("transition")
            .ghost()
            .small()
            .w_full()
            .icon(if transition.kind == TransitionKind::Stinger {
                AppIcon::Film.icon()
            } else {
                AppIcon::Blend.icon()
            })
            .label(transition_label)
            .dropdown_caret(true)
            .tooltip(tr("Transición al cambiar de escena", "Transition between scenes"))
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.label(tr("Transición", "Transition"));
                for kind in TransitionKind::ALL {
                    let weak = weak.clone();
                    let checked = transition.custom_id.is_none() && kind == transition.kind;
                    menu = menu.item(PopupMenuItem::new(kind.label()).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.set_transition(Some(kind), None, cx)).ok();
                    }));
                }
                if !custom_transitions.is_empty() {
                    menu = menu.separator().label(tr("Personalizadas", "Custom"));
                    for custom in &custom_transitions {
                        let weak = weak.clone();
                        let tid = custom.id;
                        let checked = transition.custom_id == Some(tid);
                        let icon = if custom.kind == TransitionKind::Stinger {
                            AppIcon::Film.icon()
                        } else {
                            AppIcon::Blend.icon()
                        };
                        menu = menu.item(
                            PopupMenuItem::new(custom.name.clone())
                                .icon(icon.mr_1())
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    weak.update(cx, |m, cx| m.select_custom_transition(tid, cx)).ok();
                                }),
                        );
                    }
                }
                let duration_disabled = matches!(transition.kind, TransitionKind::Cut | TransitionKind::Stinger);
                menu = menu.separator().label(tr("Duración", "Duration"));
                for ms in TRANSITION_DURATIONS {
                    let weak = weak.clone();
                    let item = PopupMenuItem::new(format!("{ms} ms"))
                        .checked(!duration_disabled && ms == transition.duration_ms)
                        .disabled(duration_disabled)
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(None, Some(ms), cx)).ok();
                        });
                    menu = menu.item(item);
                }
                let weak_quick = weak.clone();
                let weak_mgr = weak.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new(tr("Añadir Stinger (vídeo)…", "Add Stinger (video)…"))
                            .icon(AppIcon::Film.icon().mr_1())
                            .on_click(move |_, window, cx| {
                                weak_quick.update(cx, |_, cx| dialogs::quick_add_stinger(window, cx)).ok();
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr("Gestionar transiciones…", "Manage transitions…"))
                            .icon(Icon::new(IconName::Settings).mr_1())
                            .on_click(move |_, window, cx| {
                                weak_mgr.update(cx, |m, cx| dialogs::manage_transitions(m, window, cx)).ok();
                            }),
                    )
            });
        let body = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            // El selector sólo existe para localizar el botón en los tests de clic.
            .child(div().w_full().debug_selector(|| "toggle-stream".into()).child(stream))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_xs()
                    .text_color(if self.hold_hint || active == 0 { palette::warn() } else { theme.muted_foreground })
                    .child(match active {
                        _ if self.hold_hint && streaming => tr("Mantén pulsado para detener", "Hold to stop").to_string(),
                        _ if self.hold_hint => tr("Mantén pulsado para iniciar", "Hold to start").to_string(),
                        0 => tr("Ningún destino activo", "No active destinations").to_string(),
                        1 => tr("Emitirás a 1 destino", "You'll stream to 1 destination").to_string(),
                        n => trf!("Emitirás a {n} destinos a la vez", "You'll stream to {n} destinations at once"),
                    }),
            )
            .when(streaming, |body| {
                let resync = Button::new("resync-stream")
                    .w_full()
                    .small()
                    .outline()
                    .label(tr("Resincronizar audio y vídeo", "Resync audio and video"))
                    .tooltip(tr(
                        "Retoma el directo desde un fotograma clave y realinea el audio",
                        "Restarts the stream from a keyframe and realigns the audio",
                    ))
                    .disabled(!m.stats.dests.iter().any(|d| d.state == Some(DestState::Live)))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        let message = if m.engine.resync_stream() {
                            tr("Resincronización solicitada", "Resync requested")
                        } else {
                            tr("Esperando a que se conecte un destino", "Waiting for a destination to connect")
                        };
                        window.push_notification(Notification::info(message), cx);
                    }));
                body.child(div().w_full().debug_selector(|| "resync-stream".into()).child(resync))
            })
            .child(record)
            .child(div().w_full().debug_selector(|| "transition".into()).child(transition_menu))
            .child(div().flex_1())
            .child(div().w_full().text_center().text_xs().text_color(theme.muted_foreground).child(summary))
            .child(
                Button::new("controls-settings")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(IconName::Settings)
                    .label(tr("Ajustes", "Settings"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            )
            // Si la columna es demasiado estrecha y el texto ocupa más líneas, se desplaza en vez de recortarse.
            .overflow_y_scrollbar();
        panel("Controles", "Controls", div(), body, cx)
    }

}

/// Botón que hay que mantener pulsado `HOLD_TO_TOGGLE` (iniciar y detener la
/// emisión, para que no se haga por un clic sin querer). En reposo va tintado
/// de `color`; al pulsarlo se rellena de izquierda a derecha y, si se suelta o
/// se sale de él antes de llenarse, se vacía sin hacer nada.
fn hold_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    color: Hsla,
    progress: f32,
    dock: WeakEntity<Dock>,
) -> Stateful<Div> {
    let press = {
        let dock = dock.clone();
        move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            window.prevent_default();
            dock.update(cx, |dock, cx| dock.press_stream(window, cx)).ok();
        }
    };
    let release = move |window: &mut Window, cx: &mut App| {
        dock.update(cx, |dock, cx| dock.release_stream(window, cx)).ok();
    };
    let (on_up, on_up_out, on_leave) = (release.clone(), release.clone(), release);
    div()
        .id(id)
        .relative()
        .w_full()
        .h_9()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(color.opacity(0.6))
        .bg(color.opacity(0.18))
        .hover(|el| el.bg(color.opacity(0.26)))
        .text_base()
        .text_color(gpui_kit::white())
        // GPUI recorta en rectángulo: el relleno redondea sus propias esquinas (por dentro del borde).
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(progress))
                .rounded_l(px(5.))
                .when(progress >= 1., |el| el.rounded_r(px(5.)))
                .bg(color),
        )
        .child(
            h_flex()
                .relative()
                .size_full()
                .px_3()
                .gap_2()
                .justify_center()
                .whitespace_nowrap()
                .child(icon)
                .child(div().min_w_0().text_ellipsis().child(label)),
        )
        .on_mouse_down(MouseButton::Left, press)
        .on_mouse_up(MouseButton::Left, move |_, window, cx| on_up(window, cx))
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| on_up_out(window, cx))
        .on_hover(move |hovered, window, cx| {
            if !hovered {
                on_leave(window, cx);
            }
        })
}

/// Barra de estado: emisión, grabación, avisos y rendimiento.
fn status_bar(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let theme = cx.theme();
    let s = &m.stats;
    let dropped: u64 = s.dests.iter().map(|d| d.dropped_frames).sum();
    let total: u64 = s.dests.iter().map(|d| d.total_frames).sum();
    let dropped_pct = if total > 0 { dropped as f64 * 100. / total as f64 } else { 0. };
    // Desglose por destino para el tooltip.
    let dropped_detail = s
        .dests
        .iter()
        .filter_map(|d| {
            let name = &m.config.destinations.iter().find(|c| c.id == d.id)?.name;
            let pct = if d.total_frames > 0 { d.dropped_frames as f64 * 100. / d.total_frames as f64 } else { 0. };
            Some(format!("{name}: {} / {} ({pct:.1} %)", d.dropped_frames, d.total_frames))
        })
        .chain(
            (s.frames_lagged > 0)
                .then(|| trf!("Por retraso de renderizado: {}", "Due to render lag: {}", s.frames_lagged)),
        )
        .collect::<Vec<_>>()
        .join("\n");
    fn item(icon: Option<Icon>, text: impl IntoElement, color: Hsla) -> Div {
        h_flex()
            .gap_1p5()
            .text_color(color)
            .when_some(icon, |el, icon| el.child(icon.xsmall()))
            .child(text)
    }
    let muted = theme.muted_foreground;
    h_flex()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        // El selector sólo existe para comprobar en los tests que ocupa todo el ancho.
        .debug_selector(|| "status-bar".into())
        .px_3()
        .gap_4()
        .text_xs()
        .font_features(super::tabular_figures())
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.title_bar)
        .child(if s.streaming {
            item(Some(AppIcon::Radio.icon()), trf!("EN VIVO {}", "LIVE {}", format_clock(s.stream_secs)), palette::live())
        } else {
            item(Some(AppIcon::Radio.icon()), tr("Sin emisión", "Not streaming"), muted)
        })
        .when(s.recording, |el| {
            el.child(item(
                Some(AppIcon::Record.icon()),
                steady(
                    format!("REC {} · {}", format_clock(s.record_secs), format_bytes(s.record_bytes)),
                    "REC 00:00:00 · 000.0 MB",
                ),
                palette::live(),
            ))
        })
        .when(s.frames_failed > 0, |el| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Codificador: {} frames fallidos", "Encoder: {} failed frames", s.frames_failed),
                palette::warn(),
            ))
        })
        .when_some(s.record_error.clone(), |el, error| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Grabación: {error}", "Recording: {error}"),
                palette::live(),
            ))
        })
        .child(div().flex_1())
        .when(m.viewers != Viewers::default(), |el| {
            let viewers = m.viewers;
            let count = |platform: Platform, n: u64| {
                h_flex()
                    .gap_1()
                    .child(super::platform_logo_sized(platform, 12., muted))
                    .child(format_count(n))
            };
            el.child(
                h_flex()
                    .id("viewers")
                    .gap_2()
                    .text_color(theme.foreground)
                    .child(Icon::new(IconName::Eye).xsmall().text_color(muted))
                    .when_some(viewers.twitch, |el, n| el.child(count(Platform::Twitch, n)))
                    .when_some(viewers.youtube, |el, n| el.child(count(Platform::YouTube, n)))
                    .tooltip(move |window, cx| {
                        let total = viewers.twitch.unwrap_or(0) + viewers.youtube.unwrap_or(0);
                        Tooltip::new(trf!("Espectadores en directo: {}", "Live viewers: {}", format_count(total)))
                            .build(window, cx)
                    }),
            )
        })
        .children(s.bitrates.iter().filter(|b| b.current < b.target).map(|b| {
            let canvas = if m.config.vertical.enabled { format!(" ({})", b.canvas.label().to_lowercase()) } else { String::new() };
            item(
                Some(Icon::new(IconName::Network)),
                trf!("Bitrate reducido{canvas}: {} / {} kbps", "Reduced bitrate{canvas}: {} / {} kbps", b.current, b.target),
                palette::warn(),
            )
        }))
        // Sólo si se ha perdido alguno: a cero no dice nada.
        .when(dropped > 0, |el| {
            el.child(
                item(
                    Some(Icon::new(IconName::TriangleAlert)),
                    steady(
                        trf!(
                            "Fotogramas perdidos: {dropped} ({dropped_pct:.1} %)",
                            "Dropped frames: {dropped} ({dropped_pct:.1} %)"
                        ),
                        tr("Fotogramas perdidos: 000 (0.0 %)", "Dropped frames: 000 (0.0 %)"),
                    ),
                    if dropped_pct >= 5. { palette::live() } else { palette::warn() },
                )
                .id("dropped-frames")
                .when(!dropped_detail.is_empty(), |el| {
                    el.tooltip(move |window, cx| Tooltip::new(dropped_detail.clone()).build(window, cx))
                }),
            )
        })
        .when(s.streaming, |el| {
            el.child(item(Some(Icon::new(IconName::Network)), steady(format!("{} kbps", s.total_kbps), "00000 kbps"), muted))
        })
        .child(fps_status(main, cx))
        .child(super::gpu::status_item(main, cx))
        .child(item(Some(Icon::new(IconName::Cpu)), steady(format!("{:.1} %", s.cpu_percent), "000.0 %"), muted))
        .child(item(Some(Icon::new(IconName::MemoryStick)), steady(format!("{:.0} MB", s.mem_mb), "0000 MB"), muted))
}

/// Fps de la barra de estado: los que da el render y, al hacer clic, un menú
/// para elegir los del lienzo y el modo ahorro del preview.
fn fps_status(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let video = m.config.video.clone();
    let live = m.is_live();
    let eco = video.eco_preview && video.fps > 30;
    let tooltip = if eco {
        trf!(
            "Preview en modo ahorro: hasta 30 fps.\nLa emisión y la grabación van a {} fps. Haz clic para cambiarlo.",
            "Eco preview: up to 30 fps.\nThe stream and the recording run at {} fps. Click to change it.",
            video.fps
        )
    } else if live {
        trf!(
            "Lienzo a {} fps. Detén la emisión y la grabación para cambiarlos.",
            "Canvas at {} fps. Stop streaming and recording to change it.",
            video.fps
        )
    } else {
        trf!("Lienzo a {} fps. Haz clic para cambiarlos.", "Canvas at {} fps. Click to change it.", video.fps)
    };
    let weak = main.downgrade();
    let button = Button::new("fps-status")
        .ghost()
        .xsmall()
        .child(steady(format!("{:.0} fps", m.stats.render_fps), "00 fps"))
        .when(eco, |el| el.child(tr("· ahorro", "· eco")))
        .text_color(cx.theme().muted_foreground)
        .tooltip(tooltip)
        // La barra está al pie de la ventana: el menú se abre hacia arriba.
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
            menu = menu.label(tr("Fotogramas por segundo", "Frames per second"));
            for fps in FRAME_RATES {
                let weak = weak.clone();
                let item = PopupMenuItem::new(format!("{fps} fps"))
                    .checked(fps == video.fps)
                    .disabled(live)
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.set_fps(fps, cx)).ok();
                    });
                menu = menu.item(item);
            }
            if live {
                menu = menu.label(tr(
                    "Detén la emisión y la grabación para cambiarlos",
                    "Stop streaming and recording to change it",
                ));
            }
            let weak = weak.clone();
            menu.separator().item(
                PopupMenuItem::new(tr("Preview en modo ahorro (30 fps)", "Eco preview (30 fps)")).checked(video.eco_preview).on_click(
                    move |_, _, cx| {
                        weak.update(cx, |m, cx| m.toggle_eco_preview(cx)).ok();
                    },
                ),
            )
        });
    // El selector sólo existe para localizar el botón en los tests de clic.
    div().debug_selector(|| "fps-status".into()).child(button)
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let main = self.main.clone();
        let m = main.read(cx);
        let cx: &App = cx;
        // Sólo cuentan hasta que la columna tiene tamaño propio (primer frame).
        let available = f32::from(window.viewport_size().width) - COLUMN_GAP;
        let widths = Self::initial_widths(&m.config.ui.dock_columns, available);
        v_flex().size_full().child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(COLUMN_GAP / 2.))
                .py_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    h_resizable("dock-columns")
                        .with_state(&self.columns)
                        .with_handle_appearance(divider_handle())
                        .children(self.panels.iter().enumerate().map(|(ix, panel)| {
                            let view = AnyView::from(panel.clone()).cached(StyleRefinement::default().size_full());
                            column(ix, widths[ix], v_flex().size_full().child(view))
                        })),
                ),
        )
    }
}

/// Pinta el nivel de cada vúmetro sobre su pista (ver `MeterSlots`), igual que
/// lo haría el panel: la escala de color hasta el nivel si el canal está
/// activo y una barra gris si no. `active`: micro, sistema y máster.
fn paint_meter_levels(window: &mut Window, slots: &[Option<(Bounds<Pixels>, Bounds<Pixels>)>; 6], db: [f32; 6], active: [bool; 3], gray: Hsla) {
    // `rounded_full`: radio de la mitad del lado menor.
    let quad = |bounds: Bounds<Pixels>, background: Background, left: bool, right: bool| {
        let r = bounds.size.width.min(bounds.size.height) / 2.;
        let (l, r) = (if left { r } else { px(0.) }, if right { r } else { px(0.) });
        fill(bounds, background).corner_radii(Corners { top_left: l, bottom_left: l, top_right: r, bottom_right: r })
    };
    for (ix, slot) in slots.iter().enumerate() {
        let Some((track, visible)) = *slot else { continue };
        let width = f32::from(track.size.width);
        // La pista recorta su contenido (`overflow_hidden`), igual que la zona visible del panel.
        let mask = ContentMask { bounds: track.intersect(&visible) };
        window.with_content_mask(Some(mask), |window| {
            if !active[ix / 2] {
                let w = width * meters::fraction(db[ix]);
                if w > 0. {
                    let bounds = Bounds { origin: track.origin, size: size(px(w), track.size.height) };
                    window.paint_quad(quad(bounds, gray.into(), true, true));
                }
                return;
            }
            let segments = meters::segments(db[ix]);
            let last = segments.len().saturating_sub(1);
            let mut x = track.origin.x;
            for (i, (fraction, from, to)) in segments.into_iter().enumerate() {
                let w = px(width * fraction);
                let background: Background = if from == to {
                    from.into()
                } else {
                    linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.))
                };
                let bounds = Bounds { origin: point(x, track.origin.y), size: size(w, track.size.height) };
                window.paint_quad(quad(bounds, background, i == 0, i == last));
                x += w;
            }
        });
    }
}

/// Datos de dispositivos para los diálogos de «Añadir fuente».
pub struct Devices {
    pub shareable: ShareableContent,
    pub cameras: Vec<DeviceInfo>,
}

impl Devices {
    /// Bloqueante (hasta ~3 s): llamar en segundo plano.
    pub fn load(kind: dialogs::NewSource) -> Self {
        if kind == dialogs::NewSource::Camera {
            Self { shareable: ShareableContent::default(), cameras: devices::list_cameras() }
        } else {
            Self { shareable: devices::list_shareable(), cameras: Vec::new() }
        }
    }
}
