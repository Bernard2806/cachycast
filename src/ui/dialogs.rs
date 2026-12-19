//! Diálogos: añadir fuente, selector de pantalla/ventana/cámara, propiedades y renombrar.

use super::main_view::{Devices, MainView};
use super::{AppIcon, palette, parse_hex_color};
use crate::config::{
    BROWSER_FPS, BrowserSource, COUNTDOWN_MAX_SECS, ChatBackground, ChatFeed, ChatPlatforms, ChatPreset, Countdown,
    CountdownFont, CountdownFormat, CountdownState, CountdownWeight, Crop, CustomTransition, Effects, Mask, Platform,
    SceneTransition, SourceKind, StingerConfig, TransitionKind, TwitchAlertStyle, now_ms,
};
use crate::engine::devices::{self, DeviceInfo, DisplayInfo};
use crate::engine::media::VideoProbe;
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
pub enum NewSource {
    Display,
    Window,
    Camera,
    Image,
    Video,
    Text,
    Color,
    Countdown,
    ChatFeed,
    Chat,
    Browser,
    TwitchAlerts,
}

/// Una opción del selector: título, detalle y la fuente que crearía.
#[derive(Clone)]
struct Choice {
    title: String,
    detail: String,
    name: String,
    kind: SourceKind,
}

pub fn add_source(m: &mut MainView, kind: NewSource, window: &mut Window, cx: &mut Context<MainView>) {
    match kind {
        NewSource::Text => {
            let text = SourceKind::Text { text: tr("Texto", "Text").into(), size: 96., rgb: 0xFFFFFF };
            let id = m.add_source(tr("Texto", "Text").into(), text, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Color => {
            let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0x7C6CFF }, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Countdown => {
            let id = m.add_source(tr("Cuenta atrás", "Countdown").into(), SourceKind::Countdown(Countdown::default()), cx);
            // La caja pasa de la estimación al tamaño real del texto, centrada.
            m.countdown_actual_size(id, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::ChatFeed => {
            let id = m.add_source("Chat".into(), SourceKind::ChatFeed(ChatFeed::default()), cx);
            edit_source(m, id, window, cx);
        }
        NewSource::TwitchAlerts => {
            let kind = SourceKind::TwitchAlerts(TwitchAlertStyle::default());
            let id = m.add_source(tr("Alertas de Twitch", "Twitch alerts").into(), kind, cx);
            edit_source(m, id, window, cx);
        }
        // Se ve al elegir un mensaje en el panel de chat.
        NewSource::Chat => {
            m.add_source(tr("Chat individual", "Chat message").into(), SourceKind::Chat(Default::default()), cx);
        }
        NewSource::Browser => {
            // La página, del tamaño del lienzo que se edita.
            let (width, height) = m.canvas();
            let browser = BrowserSource { width, height, ..BrowserSource::default() };
            let id = m.add_source(tr("Navegador", "Browser").into(), SourceKind::Browser(browser), cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Image => {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr("Añadir imagen", "Add image").into()),
            });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = paths.await else { return };
                let Some(path) = paths.into_iter().next() else { return };
                let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(tr("Imagen", "Image").into());
                let kind = SourceKind::Image { path: path.to_string_lossy().to_string() };
                this.update(cx, |m, cx| {
                    m.add_source(name, kind, cx);
                })
                .ok();
            })
            .detach();
        }
        NewSource::Video => {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr("Añadir vídeo", "Add video").into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(paths))) = paths.await else { return };
                let Some(path) = paths.into_iter().next() else { return };
                this.update_in(cx, |m, window, cx| {
                    if !is_supported_video(&path) {
                        window.push_notification(
                            Notification::warning(unsupported_video_message())
                                .title(tr("Formato de vídeo no compatible", "Unsupported video format")),
                            cx,
                        );
                        return;
                    }
                    let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(tr("Vídeo", "Video").into());
                    let kind = SourceKind::Video { path: path.to_string_lossy().to_string(), looping: true, muted: false };
                    m.add_source(name, kind, cx);
                })
                .ok();
            })
            .detach();
        }
        NewSource::Display | NewSource::Window | NewSource::Camera => {
            #[cfg(target_os = "linux")]
            if kind == NewSource::Window && devices::is_wayland() {
                let source_kind = SourceKind::Window {
                    window_id: devices::next_wayland_window_id(),
                    title: tr("Ventana (Wayland)", "Window (Wayland)").into(),
                };
                let id = m.add_source(tr("Ventana", "Window").into(), source_kind, cx);
                m.fit_to_canvas(id, cx);
                window.push_notification(
                    Notification::info(tr(
                        "Elige la ventana que quieres capturar en el diálogo del sistema.",
                        "Choose the window to capture in the system dialog.",
                    ))
                    .title(tr("Captura de ventana (Wayland)", "Window capture (Wayland)")),
                    cx,
                );
                return;
            }
            if kind != NewSource::Camera && !devices::screen_permission() {
                devices::request_screen_permission();
                window.push_notification(
                    Notification::warning(tr(
                        "Activa CachyCast en Ajustes del Sistema → Privacidad y seguridad → Grabación de pantalla y audio del sistema, y vuelve a abrir la app.",
                        "Turn on CachyCast in System Settings → Privacy & Security → Screen & System Audio Recording, then reopen the app.",
                    ))
                    .title(tr("Falta el permiso de grabación de pantalla", "Screen recording permission missing"))
                    .autohide(false),
                    cx,
                );
                return;
            }
            if m.enumerating_devices {
                return;
            }
            m.enumerating_devices = true;
            // La enumeración puede tardar: se hace fuera del hilo de UI.
            let load = cx.background_spawn(async move { Devices::load(kind) });
            cx.spawn_in(window, async move |this, cx| {
                let found = load.await;
                this.update_in(cx, |m, window, cx| {
                    m.enumerating_devices = false;
                    pick_device(m, kind, found, window, cx);
                })
                .ok();
            })
            .detach();
        }
    }
}

/// Formatos de vídeo admitidos en la plataforma actual.
fn is_supported_video(path: &std::path::Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "qt" | "3gp" | "3g2")
    }
    #[cfg(not(target_os = "macos"))]
    {
        matches!(ext.as_str(), "webm" | "mov" | "mp4" | "m4v" | "mkv" | "avi" | "gif" | "ogv" | "qt" | "3gp" | "3g2")
    }
}

fn unsupported_video_message() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        tr(
            "macOS sólo reproduce MP4, MOV y M4V. Convierte el archivo a uno de esos formatos.",
            "macOS only plays MP4, MOV and M4V. Convert the file to one of those formats.",
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        tr(
            "Formato no compatible. Usa WebM, MOV, MP4, MKV o GIF.",
            "Unsupported format. Use WebM, MOV, MP4, MKV or GIF.",
        )
    }
}

/// Una pantalla tal y como se ofrece para elegirla.
#[derive(Clone, Debug, PartialEq)]
struct ScreenOption {
    id: u32,
    uuid: Option<String>,
    title: String,
    detail: String,
}

impl ScreenOption {
    /// Es la pantalla de una fuente: por su UUID si lo tiene (el id cambia al
    /// apagarse y volver) y, si no, por su id.
    fn is(&self, display_id: u32, uuid: Option<&str>) -> bool {
        match (uuid, &self.uuid) {
            (Some(wanted), Some(mine)) => wanted.eq_ignore_ascii_case(mine),
            _ => self.id == display_id,
        }
    }
}

/// Pantallas con el nombre que les da macOS. Llamar en el hilo de UI.
fn screen_options(displays: &[DisplayInfo]) -> Vec<ScreenOption> {
    label_screens(displays, &devices::display_names(), devices::main_display_id())
}

/// Sin nombre conocido se numeran; dos monitores del mismo modelo se distinguen por número.
fn label_screens(displays: &[DisplayInfo], names: &HashMap<u32, String>, main: u32) -> Vec<ScreenOption> {
    let titles: Vec<String> = displays
        .iter()
        .enumerate()
        .map(|(ix, d)| names.get(&d.id).cloned().unwrap_or_else(|| trf!("Pantalla {}", "Screen {}", ix + 1)))
        .collect();
    displays
        .iter()
        .enumerate()
        .map(|(ix, d)| {
            let title = &titles[ix];
            let title = if titles.iter().filter(|t| *t == title).count() > 1 {
                let n = titles[..ix].iter().filter(|t| *t == title).count() + 1;
                format!("{title} ({n})")
            } else {
                title.clone()
            };
            let (w, h) = (d.width, d.height);
            let detail = if d.id == main {
                trf!("{w}×{h} puntos · principal", "{w}×{h} points · main")
            } else {
                trf!("{w}×{h} puntos", "{w}×{h} points")
            };
            let uuid = (!d.uuid.is_empty()).then(|| d.uuid.clone());
            ScreenOption { id: d.id, uuid, title, detail }
        })
        .collect()
}

fn pick_device(m: &mut MainView, kind: NewSource, found: Devices, window: &mut Window, cx: &mut Context<MainView>) {
    let (title, empty, choices): (&'static str, &'static str, Vec<Choice>) = match kind {
        NewSource::Display => (
            tr("Captura de pantalla", "Screen capture"),
            tr("No se encontró ninguna pantalla activa.", "No active screen found."),
            screen_options(&found.shareable.displays)
                .into_iter()
                .map(|d| Choice {
                    name: d.title.clone(),
                    title: d.title,
                    detail: d.detail,
                    kind: SourceKind::Display { display_id: d.id, show_cursor: true, uuid: d.uuid },
                })
                .collect(),
        ),
        NewSource::Window => (
            tr("Captura de ventana", "Window capture"),
            tr("No hay ventanas disponibles para capturar.", "No windows available to capture."),
            found
                .shareable
                .windows
                .iter()
                .map(|w| Choice {
                    title: w.title.clone(),
                    detail: format!("{} · {}×{}", w.app, w.width, w.height),
                    name: format!("{} — {}", w.app, w.title),
                    kind: SourceKind::Window { window_id: w.id, title: w.title.clone() },
                })
                .collect(),
        ),
        _ => (
            tr("Cámara", "Camera"),
            tr("No se encontró ninguna cámara.", "No camera found."),
            found
                .cameras
                .iter()
                .map(|c| Choice {
                    title: c.name.clone(),
                    detail: tr("Dispositivo de vídeo", "Video device").into(),
                    name: c.name.clone(),
                    kind: SourceKind::Camera { device_id: c.id.clone() },
                })
                .collect(),
        ),
    };
    // Con una sola opción no hace falta preguntar.
    if kind == NewSource::Display && choices.len() == 1 {
        let Some(choice) = choices.into_iter().next() else { return };
        let id = m.add_source(choice.name, choice.kind, cx);
        m.fit_to_canvas(id, cx);
        #[cfg(target_os = "linux")]
        if devices::is_wayland() {
            window.push_notification(
                Notification::info(tr(
                    "Elige la pantalla que quieres capturar en el diálogo del sistema.",
                    "Choose the screen to capture in the system dialog.",
                ))
                .title(tr("Captura de pantalla (Wayland)", "Screen capture (Wayland)")),
                cx,
            );
        }
        return;
    }
    let main = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let rows = choices.iter().enumerate().map(|(ix, choice)| {
            let (main, choice2) = (main.clone(), choice.clone());
            v_flex()
                .id(("choice", ix))
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .hover(|s| s.bg(palette::row_hover()))
                .on_click(move |_, window, cx| {
                    let choice = choice2.clone();
                    let is_display = matches!(choice.kind, SourceKind::Display { .. });
                    main.update(cx, |m, cx| {
                        let fit = !matches!(choice.kind, SourceKind::Camera { .. });
                        let id = m.add_source(choice.name, choice.kind, cx);
                        if fit {
                            m.fit_to_canvas(id, cx);
                        }
                    })
                    .ok();
                    #[cfg(target_os = "linux")]
                    if is_display && devices::is_wayland() {
                        window.push_notification(
                            Notification::info(tr(
                                "Elige la pantalla que quieres capturar en el diálogo del sistema.",
                                "Choose the screen to capture in the system dialog.",
                            ))
                            .title(tr("Captura de pantalla (Wayland)", "Screen capture (Wayland)")),
                            cx,
                        );
                    }
                    let _ = is_display;
                    window.close_dialog(cx);
                })
                .child(div().text_sm().truncate().child(choice.title.clone()))
                .child(div().text_xs().truncate().text_color(theme.muted_foreground).child(choice.detail.clone()))
        });
        dialog.title(title).w(px(520.)).child(
            v_flex()
                .max_h(px(420.))
                .gap_0p5()
                .overflow_y_scrollbar()
                .when(choices.is_empty(), |el| {
                    el.child(div().p_3().text_sm().text_color(theme.muted_foreground).child(empty))
                })
                .children(rows),
        )
    });
}

pub fn rename_scene(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let scene_id = m.config.active_scene().id;
    let current = m.config.active_scene().name.clone();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(current).placeholder(tr("Nombre de la escena", "Scene name")));
    let main = cx.entity().downgrade();
    input.update(cx, |state, cx| state.focus(window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (input2, main) = (input.clone(), main.clone());
        dialog
            .title(tr("Renombrar escena", "Rename scene"))
            .w(px(420.))
            .child(Input::new(&input))
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("rename-ok").primary().label(tr("Renombrar", "Rename")))),
            )
            .on_ok(move |_, _, cx| {
                let name = input2.read(cx).value().to_string();
                main.update(cx, |m, cx| m.rename_scene_by_id(scene_id, name, cx)).ok();
                true
            })
    });
}

// ---------- Propiedades de una fuente ----------

struct SourceEditor {
    main: WeakEntity<MainView>,
    source_id: u64,
    name: Entity<InputState>,
    text: Option<Entity<InputState>>,
    font_size: Option<Entity<InputState>>,
    color: Option<Entity<InputState>>,
    path: Option<Entity<InputState>>,
    rect: [Entity<InputState>; 4],
    /// Izquierda, arriba, derecha, abajo (píxeles de la imagen original).
    crop: Option<[Entity<InputState>; 4]>,
    opacity: Entity<SliderState>,
    countdown: Option<CountdownFields>,
    browser: Option<BrowserFields>,
    effects: Option<EffectsFields>,
    /// Pantallas entre las que elegir (fuente de pantalla); `None` mientras se buscan.
    screens: Option<Vec<ScreenOption>>,
    _screens_task: Option<Task<()>>,
    cameras: Option<Rc<[DeviceInfo]>>,
    cameras_task: Option<Task<()>>,
    chat: Option<ChatFields>,
    alerts: Option<AlertFields>,
    /// Repinta el editor mientras está abierto para que el tiempo restante avance.
    _ticker: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

/// Campos de la fuente de navegador. Se aplican al pulsar Intro o salir del
/// campo: cada cambio recarga la página.
struct BrowserFields {
    url: Entity<InputState>,
    size: [Entity<InputState>; 2],
    css: Entity<InputState>,
}

/// Campos numéricos y de color de los efectos (el resto son interruptores).
struct EffectsFields {
    radius: Entity<InputState>,
    border_width: Entity<InputState>,
    border_color: Entity<InputState>,
}

/// Campos de la fuente «Chat» (el resto son menús e interruptores).
struct ChatFields {
    size: Entity<InputState>,
    rgb: Entity<InputState>,
    name_rgb: Entity<InputState>,
    gap: Entity<InputState>,
    bg_rgb: Entity<InputState>,
    bg_radius: Entity<InputState>,
    bg_opacity: Entity<SliderState>,
}

impl ChatFields {
    /// Vuelca los campos válidos; los inválidos no tocan el valor actual.
    fn apply_to(&self, feed: &mut ChatFeed, cx: &App) {
        let number = |state: &Entity<InputState>, value: &mut f32, range: std::ops::RangeInclusive<f32>| {
            let text = state.read(cx).value().trim().replace(',', ".");
            if let Some(v) = text.parse().ok().filter(|v| range.contains(v)) {
                *value = v;
            }
        };
        number(&self.size, &mut feed.size, 8.0..=400.0);
        number(&self.gap, &mut feed.gap, 0.0..=500.0);
        number(&self.bg_radius, &mut feed.bg_radius, 0.0..=1000.0);
        let color = |state: &Entity<InputState>, value: &mut u32| {
            if let Some(v) = parse_hex_color(&state.read(cx).value()) {
                *value = v;
            }
        };
        color(&self.rgb, &mut feed.rgb);
        color(&self.bg_rgb, &mut feed.bg_rgb);
        if let Some(rgb) = &mut feed.name_rgb {
            color(&self.name_rgb, rgb);
        }
        feed.bg_opacity = self.bg_opacity.read(cx).value().start().clamp(0., 1.);
    }
}

/// Campos de la fuente «Alertas de Twitch» (el resto son menús e interruptores).
struct AlertFields {
    size: Entity<InputState>,
    rgb: Entity<InputState>,
    bg_rgb: Entity<InputState>,
    bg_opacity: Entity<SliderState>,
    duration: Entity<InputState>,
}

impl AlertFields {
    /// Vuelca los campos válidos; los inválidos no tocan el valor actual.
    fn apply_to(&self, style: &mut TwitchAlertStyle, cx: &App) {
        let read = |state: &Entity<InputState>| state.read(cx).value().trim().replace(',', ".");
        if let Some(v) = read(&self.size).parse::<f32>().ok().filter(|v| (8.0..=400.0).contains(v)) {
            style.size = v;
        }
        if let Some(v) = read(&self.duration).parse::<u32>().ok().filter(|v| TwitchAlertStyle::DURATION_SECS.contains(v)) {
            style.duration_secs = v;
        }
        if let Some(v) = parse_hex_color(&read(&self.rgb)) {
            style.rgb = v;
        }
        if let Some(v) = parse_hex_color(&read(&self.bg_rgb)) {
            style.bg_rgb = v;
        }
        style.bg_opacity = self.bg_opacity.read(cx).value().start().clamp(0., 1.);
    }
}

/// Campos propios de la cuenta atrás (tamaño y color de letra usan los comunes).
struct CountdownFields {
    /// Horas, minutos y segundos.
    duration: [Entity<InputState>; 3],
    prefix: Entity<InputState>,
    end_text: Entity<InputState>,
    bg_color: Entity<InputState>,
    bg_radius: Entity<InputState>,
    bg_padding: Entity<InputState>,
    bg_opacity: Entity<SliderState>,
}

/// Valores leídos de los campos; los inválidos (`None`) no tocan el valor actual.
struct CountdownInput {
    duration: Option<u64>,
    size: Option<f32>,
    rgb: Option<u32>,
    prefix: String,
    end_text: String,
    bg_rgb: Option<u32>,
    bg_radius: Option<f32>,
    bg_padding: Option<f32>,
    bg_opacity: f32,
}

impl CountdownInput {
    fn apply_to(self, c: &mut Countdown) {
        if let Some(secs) = self.duration {
            c.duration_secs = secs;
        }
        let style = &mut c.style;
        if let Some(v) = self.size.filter(|v| (4.0..=2000.0).contains(v)) {
            style.size = v;
        }
        if let Some(v) = self.rgb {
            style.rgb = v;
        }
        style.prefix = self.prefix;
        style.end_text = self.end_text;
        if let Some(v) = self.bg_rgb {
            style.bg_rgb = v;
        }
        if let Some(v) = self.bg_radius.filter(|v| (0.0..=1000.0).contains(v)) {
            style.bg_radius = v;
        }
        if let Some(v) = self.bg_padding.filter(|v| (0.0..=1000.0).contains(v)) {
            style.bg_padding = v;
        }
        style.bg_opacity = self.bg_opacity.clamp(0., 1.);
    }
}

/// Horas, minutos y segundos (vacío = 0). `None` si algo no es un número o la
/// duración queda fuera de 1 s … 99:59:59.
fn parse_duration(fields: [String; 3]) -> Option<u64> {
    let mut total = 0u64;
    for (text, unit) in fields.iter().zip([3600u64, 60, 1]) {
        let text = text.trim();
        let value: u64 = if text.is_empty() { 0 } else { text.parse().ok()? };
        total = total.checked_add(value.checked_mul(unit)?)?;
    }
    (1..=COUNTDOWN_MAX_SECS).contains(&total).then_some(total)
}

impl SourceEditor {
    fn new(m: &MainView, id: u64, source: crate::config::Source, main: WeakEntity<MainView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        // Va cacheado (ver `measured`): se rehace al cambiar la app y una vez por
        // segundo, por el tamaño nativo de la fuente que informa el motor.
        if let Some(main) = main.upgrade() {
            subs.push(cx.observe(&main, |_, _, cx| cx.notify()));
        }
        subs.push(cx.observe(&m.ticker, |_, _, cx| cx.notify()));
        let mut bg_opacity = match &source.kind {
            SourceKind::Countdown(c) => Some(c.style.bg_opacity),
            SourceKind::ChatFeed(feed) => Some(feed.bg_opacity),
            SourceKind::TwitchAlerts(style) => Some(style.bg_opacity),
            _ => None,
        }
        .map(|value| {
            let slider = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.01).default_value(value));
            subs.push(cx.subscribe_in(&slider, window, |this: &mut Self, _, _: &SliderEvent, window, cx| {
                this.apply(window, cx)
            }));
            slider
        });
        let mut field = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder(placeholder));
            subs.push(cx.subscribe_in(&state, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.apply(window, cx);
                }
            }));
            state
        };
        let name = field(source.name.clone(), tr("Nombre", "Name"), cx);
        let (mut text, mut font_size, mut color, mut path) = (None, None, None, None);
        let (mut countdown, mut chat, mut alerts) = (None, None, None);
        let effects = source.kind.supports_effects().then(|| {
            let fx = &source.effects;
            EffectsFields {
                radius: field(format!("{:.0}", fx.radius), "32", cx),
                border_width: field(format!("{:.0}", fx.border_width), "0", cx),
                border_color: field(format!("#{:06X}", fx.border_rgb), "#RRGGBB", cx),
            }
        });
        match &source.kind {
            SourceKind::Text { text: t, size, rgb } => {
                text = Some(field(t.clone(), tr("Texto", "Text"), cx));
                font_size = Some(field(format!("{size:.0}"), tr("Tamaño", "Size"), cx));
                color = Some(field(format!("#{rgb:06X}"), "#RRGGBB", cx));
            }
            SourceKind::Color { rgb } => color = Some(field(format!("#{rgb:06X}"), "#RRGGBB", cx)),
            SourceKind::Image { path: p } | SourceKind::Video { path: p, .. } => {
                path = Some(field(p.clone(), tr("Ruta del archivo", "File path"), cx))
            }
            SourceKind::Countdown(c) => {
                let style = &c.style;
                font_size = Some(field(format!("{:.0}", style.size), tr("Tamaño", "Size"), cx));
                color = Some(field(format!("#{:06X}", style.rgb), "#RRGGBB", cx));
                let d = c.duration_secs;
                countdown = bg_opacity.take().map(|bg_opacity| CountdownFields {
                    duration: [
                        field((d / 3600).to_string(), "0", cx),
                        field(((d / 60) % 60).to_string(), "0", cx),
                        field((d % 60).to_string(), "0", cx),
                    ],
                    prefix: field(style.prefix.clone(), tr("Empezamos en", "Starting in"), cx),
                    end_text: field(style.end_text.clone(), tr("¡Empezamos! (vacío = se queda a cero)", "Starting now! (empty = stays at zero)"), cx),
                    bg_color: field(format!("#{:06X}", style.bg_rgb), "#RRGGBB", cx),
                    bg_radius: field(format!("{:.0}", style.bg_radius), "0", cx),
                    bg_padding: field(format!("{:.0}", style.bg_padding), "0", cx),
                    bg_opacity,
                });
            }
            SourceKind::ChatFeed(feed) => {
                chat = bg_opacity.take().map(|bg_opacity| ChatFields {
                    size: field(format!("{:.0}", feed.size), "28", cx),
                    rgb: field(format!("#{:06X}", feed.rgb), "#RRGGBB", cx),
                    name_rgb: field(format!("#{:06X}", feed.name_rgb.unwrap_or(feed.rgb)), "#RRGGBB", cx),
                    gap: field(format!("{:.0}", feed.gap), "0", cx),
                    bg_rgb: field(format!("#{:06X}", feed.bg_rgb), "#RRGGBB", cx),
                    bg_radius: field(format!("{:.0}", feed.bg_radius), "0", cx),
                    bg_opacity,
                });
            }
            SourceKind::TwitchAlerts(style) => {
                alerts = bg_opacity.take().map(|bg_opacity| AlertFields {
                    size: field(format!("{:.0}", style.size), "40", cx),
                    rgb: field(format!("#{:06X}", style.rgb), "#RRGGBB", cx),
                    bg_rgb: field(format!("#{:06X}", style.bg_rgb), "#RRGGBB", cx),
                    bg_opacity,
                    duration: field(style.duration_secs.to_string(), "8", cx),
                });
            }
            _ => {}
        }
        let rect = [
            field(format!("{:.0}", source.x), "X", cx),
            field(format!("{:.0}", source.y), "Y", cx),
            field(format!("{:.0}", source.w), tr("Ancho", "Width"), cx),
            field(format!("{:.0}", source.h), tr("Alto", "Height"), cx),
        ];
        let c = source.crop;
        let crop = source.kind.supports_crop().then(|| {
            [
                field(format!("{:.0}", c.left), tr("Izquierda", "Left"), cx),
                field(format!("{:.0}", c.top), tr("Arriba", "Top"), cx),
                field(format!("{:.0}", c.right), tr("Derecha", "Right"), cx),
                field(format!("{:.0}", c.bottom), tr("Abajo", "Bottom"), cx),
            ]
        });
        let browser = match &source.kind {
            SourceKind::Browser(b) => {
                let mut page_field = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
                    let state = cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder(placeholder));
                    subs.push(cx.subscribe_in(&state, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            this.apply_browser(window, cx);
                        }
                    }));
                    state
                };
                Some(BrowserFields {
                    url: page_field(b.url.clone(), tr("https://… o /ruta/al/overlay.html", "https://… or /path/to/overlay.html"), cx),
                    size: [page_field(b.width.to_string(), "1920", cx), page_field(b.height.to_string(), "1080", cx)],
                    css: page_field(b.css.clone(), tr("CSS personalizado", "Custom CSS"), cx),
                })
            }
            _ => None,
        };
        let opacity = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.01).default_value(source.opacity));
        subs.push(cx.subscribe_in(&opacity, window, |this: &mut Self, _, _: &SliderEvent, window, cx| {
            this.apply(window, cx)
        }));
        let ticker = countdown.is_some().then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    let alive = this.update(cx, |this, cx| {
                        let running = this
                            .main
                            .upgrade()
                            .and_then(|m| m.read(cx).source(this.source_id))
                            .is_some_and(|s| matches!(&s.kind, SourceKind::Countdown(c) if c.is_running(now_ms())));
                        if running {
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
        });
        // La enumeración puede tardar: se hace fuera del hilo de UI.
        let screens_task = matches!(source.kind, SourceKind::Display { .. }).then(|| {
            let load = cx.background_spawn(async { devices::list_shareable().displays });
            cx.spawn(async move |this, cx| {
                let displays = load.await;
                this.update(cx, |this, cx| {
                    this.screens = Some(screen_options(&displays));
                    cx.notify();
                })
                .ok();
            })
        });
        Self {
            main,
            source_id: id,
            name,
            text,
            font_size,
            color,
            path,
            rect,
            crop,
            opacity,
            countdown,
            browser,
            effects,
            screens: None,
            _screens_task: screens_task,
            cameras: None,
            cameras_task: matches!(source.kind, SourceKind::Camera { .. }).then(|| Self::load_cameras(cx)),
            chat,
            alerts,
            _ticker: ticker,
            _subs: subs,
        }
    }

    /// Vuelca los campos válidos a la fuente; los inválidos se ignoran sin tocar el valor actual.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = |state: &Entity<InputState>, cx: &App| state.read(cx).value().to_string();
        let number = |state: &Entity<InputState>, cx: &App| {
            read(state, cx).trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite())
        };
        let name = read(&self.name, cx);
        let text = self.text.as_ref().map(|s| read(s, cx));
        let font_size = self.font_size.as_ref().and_then(|s| number(s, cx));
        let color = self.color.as_ref().and_then(|s| parse_hex_color(&read(s, cx)));
        let path = self.path.as_ref().map(|s| read(s, cx));
        let rect: Vec<Option<f32>> = self.rect.iter().map(|s| number(s, cx)).collect();
        let crop: Option<Vec<Option<f32>>> = self.crop.as_ref().map(|fields| {
            fields.iter().map(|s| number(s, cx).filter(|v| (0.0..=32768.0).contains(v))).collect()
        });
        let opacity = self.opacity.read(cx).value().start();
        let effect_fields = self.effects.as_ref().map(|f| {
            (number(&f.radius, cx), number(&f.border_width, cx), parse_hex_color(&read(&f.border_color, cx)))
        });
        let countdown = self.countdown.as_ref().map(|f| CountdownInput {
            duration: parse_duration(f.duration.each_ref().map(|s| read(s, cx))),
            size: font_size,
            rgb: color,
            prefix: read(&f.prefix, cx),
            end_text: read(&f.end_text, cx),
            bg_rgb: parse_hex_color(&read(&f.bg_color, cx)),
            bg_radius: number(&f.bg_radius, cx),
            bg_padding: number(&f.bg_padding, cx),
            bg_opacity: f.bg_opacity.read(cx).value().start(),
        });
        let id = self.source_id;
        let chat = self.chat.as_ref();
        let alerts = self.alerts.as_ref();
        let recropped = self
            .main
            .update(cx, |m, cx| {
                // Posición y recorte del lienzo que se edita.
                let Some(current) = m.edit_source(id, |source| {
                    if !name.trim().is_empty() {
                        source.name = name.trim().to_string();
                    }
                    match &mut source.kind {
                        SourceKind::Text { text: t, size, rgb } => {
                            if let Some(text) = text {
                                *t = text;
                            }
                            if let Some(v) = font_size.filter(|v| (4.0..=2000.0).contains(v)) {
                                *size = v;
                            }
                            if let Some(c) = color {
                                *rgb = c;
                            }
                        }
                        SourceKind::Color { rgb } => {
                            if let Some(c) = color {
                                *rgb = c;
                            }
                        }
                        SourceKind::Image { path: p } | SourceKind::Video { path: p, .. } => {
                            if let Some(path) = path {
                                *p = path;
                            }
                        }
                        SourceKind::ChatFeed(feed) => {
                            if let Some(fields) = chat {
                                fields.apply_to(feed, cx);
                            }
                        }
                        SourceKind::TwitchAlerts(style) => {
                            if let Some(fields) = alerts {
                                fields.apply_to(style, cx);
                            }
                        }
                        _ => {}
                    }
                    if let Some(v) = rect[0].filter(|v| (-32768.0..=32768.0).contains(v)) {
                        source.x = v;
                    }
                    if let Some(v) = rect[1].filter(|v| (-32768.0..=32768.0).contains(v)) {
                        source.y = v;
                    }
                    if let Some(v) = rect[2].filter(|v| (1.0..=32768.0).contains(v)) {
                        source.w = v;
                    }
                    if let Some(v) = rect[3].filter(|v| (1.0..=32768.0).contains(v)) {
                        source.h = v;
                    }
                    source.opacity = opacity.clamp(0., 1.);
                    if let Some((radius, border, border_rgb)) = effect_fields {
                        let fx = &mut source.effects;
                        if let Some(v) = radius.filter(|v| (0.0..=2000.0).contains(v)) {
                            fx.radius = v;
                        }
                        if let Some(v) = border.filter(|v| (0.0..=500.0).contains(v)) {
                            fx.border_width = v;
                        }
                        if let Some(c) = border_rgb {
                            fx.border_rgb = c;
                        }
                    }
                    source.crop
                }) else {
                    return false;
                };
                // Los campos vacíos o inválidos conservan el valor actual.
                let crop = crop.map(|v| Crop {
                    left: v[0].unwrap_or(current.left),
                    top: v[1].unwrap_or(current.top),
                    right: v[2].unwrap_or(current.right),
                    bottom: v[3].unwrap_or(current.bottom),
                });
                // Cambiar el texto de una cuenta atrás puede redimensionar su caja.
                let (countdown_changed, resized) = match countdown {
                    Some(input) => m.edit_countdown_silent(id, |c| input.apply_to(c)),
                    None => (false, false),
                };
                let recropped = match crop.filter(|c| *c != current) {
                    Some(crop) => {
                        m.set_crop(id, crop, cx);
                        true
                    }
                    None => false,
                };
                if !recropped {
                    let _ = countdown_changed;
                    m.scene_changed(cx);
                }
                recropped || resized
            })
            .unwrap_or(false);
        // Recortar (o reajustar una cuenta atrás) mueve y redimensiona la caja:
        // los campos de geometría deben reflejarlo.
        if recropped {
            self.reload_rect(window, cx);
        }
        cx.notify();
    }

    /// Vuelca URL, tamaño y CSS a la fuente de navegador (recarga la página).
    fn apply_browser(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = &self.browser else { return };
        let read = |state: &Entity<InputState>, cx: &App| state.read(cx).value().trim().to_string();
        let size = |state: &Entity<InputState>, cx: &App| read(state, cx).parse::<u32>().ok().filter(|v| (16..=4096).contains(v));
        let (url, width, height, css) =
            (read(&fields.url, cx), size(&fields.size[0], cx), size(&fields.size[1], cx), read(&fields.css, cx));
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                let Some(SourceKind::Browser(b)) = m.source_mut(id).map(|s| &mut s.kind) else { return };
                let before = b.clone();
                b.url = url;
                b.width = width.unwrap_or(b.width);
                b.height = height.unwrap_or(b.height);
                b.css = css;
                if *b != before {
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn set_browser_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Browser(b)) = m.source_mut(id).map(|s| &mut s.kind)
                    && b.fps != fps
                {
                    b.fps = fps;
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Interruptores y menús de los efectos (los campos van por `apply`).
    fn update_effects(&mut self, edit: impl FnOnce(&mut Effects), cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(source) = m.source_mut(id) {
                    edit(&mut source.effects);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Cambios de la fuente «Chat» que no pasan por un campo de texto.
    fn update_chat(&mut self, edit: impl FnOnce(&mut ChatFeed), cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::ChatFeed(feed)) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(feed);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Cambios de la fuente «Alertas de Twitch» que no pasan por un campo de texto.
    fn update_alerts(&mut self, edit: impl FnOnce(&mut TwitchAlertStyle), cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::TwitchAlerts(style)) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(style);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn alert_rows(&self, style: &TwitchAlertStyle, cx: &Context<Self>) -> Vec<Div> {
        let Some(f) = &self.alerts else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let unit = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let main = self.main.upgrade();
        let twitch = main.as_ref().and_then(|m| m.read(app).config.primary_destination(Platform::Twitch).cloned());
        // Sin codificador propio, Twitch recibe la misma señal que los demás.
        let warning = match &twitch {
            None => Some(tr("Añade un destino de Twitch en Ajustes → Emisión.", "Add a Twitch destination in Settings → Stream.")),
            Some(dest) if !dest.enhanced => {
                Some(tr(
                    "Activa Enhanced Broadcasting en el destino de Twitch: sin él, Twitch comparte la señal con los demás destinos y la alerta no llega.",
                    "Turn on Enhanced Broadcasting in the Twitch destination: without it, Twitch shares the same feed as the other destinations and the alert never reaches it.",
                ))
            }
            Some(_) => None,
        };
        let editor = cx.entity().downgrade();
        let font = picker("alert-font", CountdownFont::ALL.map(|v| (v.label(), v)).to_vec(), style.font, move |font, _, cx| {
            editor.update(cx, |this, cx| this.update_alerts(|style| style.font = font, cx)).ok();
        });
        let event = |id: &'static str, label: &'static str, on: bool, set: fn(&mut TwitchAlertStyle, bool)| {
            Switch::new(id).small().label(label).checked(on).on_change(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.update_alerts(|style| set(style, on), cx);
            }))
        };
        let test = Button::new("alert-test").small().outline().label(tr("Probar alerta", "Test alert")).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                if let Some(main) = this.main.upgrade() {
                    let chat = main.read(cx).chat.clone();
                    chat.update(cx, |c, cx| c.test_twitch_alert(cx));
                }
            },
        ));
        vec![
            row(
                tr("Dónde", "Where"),
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(
                        tr(
                            "Sólo en la emisión de Twitch. En el preview se ve con un marco morado; el resto de destinos y la grabación no la reciben. Va siempre por encima de las demás fuentes.",
                            "Only on the Twitch stream. The preview shows it with a purple frame; other destinations and the recording don't get it. It always stays above the other sources.",
                        ),
                    ))
                    .when_some(warning, |el, warning| el.child(div().text_xs().text_color(palette::warn()).child(warning))),
                app,
            ),
            row(
                tr("Avisar de", "Alert on"),
                h_flex()
                    .gap_4()
                    .child(event("alert-subs", tr("Suscripciones", "Subscriptions"), style.subscriptions, |s, on| s.subscriptions = on))
                    .child(event("alert-resubs", tr("Renovaciones", "Resubscriptions"), style.resubscriptions, |s, on| s.resubscriptions = on))
                    .child(event("alert-gifts", tr("Regalos", "Gifts"), style.gifts, |s, on| s.gifts = on)),
                app,
            ),
            row(
                tr("Letra", "Font"),
                h_flex().gap_2().child(font).child(div().w(px(110.)).flex_none().child(Input::new(&f.size).suffix(unit("px")))),
                app,
            ),
            color_row(tr("Texto", "Text"), &f.rgb, app),
            row(
                tr("Fondo", "Background"),
                v_flex().gap_2().child(color_input(&f.bg_rgb, app)).child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().child(Slider::new(&f.bg_opacity)))
                        .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", style.bg_opacity * 100.))),
                ),
                app,
            ),
            row(
                tr("Mensaje", "Message"),
                Switch::new("alert-message").small().label(tr("Lo que escribe al suscribirse", "What they write when subscribing")).checked(style.message).on_change(
                    cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.update_alerts(|style| style.message = on, cx);
                    }),
                ),
                app,
            ),
            row(tr("Duración", "Duration"), div().w(px(110.)).child(Input::new(&f.duration).suffix(unit("s"))), app),
            row(
                tr("Prueba", "Test"),
                h_flex().gap_3().child(test).child(unit(tr("Se ve en el preview; no se emite.", "Shown in the preview; not streamed."))),
                app,
            ),
        ]
    }

    fn set_chat_preset(&mut self, preset: ChatPreset, window: &mut Window, cx: &mut Context<Self>) {
        let mut feed = None;
        self.update_chat(
            |f| {
                *f = f.with_preset(preset);
                feed = Some(f.clone());
            },
            cx,
        );
        let (Some(fields), Some(feed)) = (&self.chat, feed) else { return };
        for (state, value) in [
            (&fields.rgb, format!("#{:06X}", feed.rgb)),
            (&fields.name_rgb, format!("#{:06X}", feed.name_rgb.unwrap_or(feed.rgb))),
            (&fields.gap, format!("{:.0}", feed.gap)),
            (&fields.bg_rgb, format!("#{:06X}", feed.bg_rgb)),
            (&fields.bg_radius, format!("{:.0}", feed.bg_radius)),
        ] {
            state.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        fields.bg_opacity.update(cx, |s, cx| s.set_value(feed.bg_opacity, window, cx));
    }

    fn chat_rows(&self, feed: &ChatFeed, cx: &Context<Self>) -> Vec<Div> {
        let Some(f) = &self.chat else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let unit = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let connected = self.main.upgrade().is_some_and(|m| m.read(app).has_chat_accounts());
        let presets = ChatFeed::PRESETS.into_iter().enumerate().map(|(i, (name, preset))| {
            let button = Button::new(("chat-preset", i))
                .small()
                .outline()
                .label(chat_preset_label(name))
                .selected(*feed == feed.with_preset(preset))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_chat_preset(preset, window, cx)));
            div().debug_selector(move || format!("chat-preset-{name}")).child(button)
        });
        let editor = cx.entity().downgrade();
        let font = picker("chat-font", CountdownFont::ALL.map(|v| (v.label(), v)).to_vec(), feed.font, move |font, _, cx| {
            editor.update(cx, |this, cx| this.update_chat(|feed| feed.font = font, cx)).ok();
        });
        let name_rgb = feed.name_rgb;
        vec![
            row(
                tr("Mostrar", "Show"),
                v_flex()
                    .gap_1()
                    .child(
                        TabBar::new("chat-platforms")
                            .segmented()
                            .small()
                            .selected_index(ChatPlatforms::ALL.iter().position(|p| *p == feed.platforms).unwrap_or(0))
                            .children(ChatPlatforms::ALL.map(|p| Tab::new().label(p.label())))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                let platforms = ChatPlatforms::ALL[*ix];
                                this.update_chat(|feed| feed.platforms = platforms, cx);
                            })),
                    )
                    .when(!connected, |el| el.child(unit(tr("Conecta Twitch o YouTube en Ajustes → Emisión.", "Connect Twitch or YouTube in Settings → Stream.")))),
                app,
            ),
            row(tr("Estilo", "Style"), h_flex().debug_selector(|| "chat-presets".into()).gap_1().children(presets), app),
            row(
                tr("Letra", "Font"),
                h_flex().gap_2().child(font).child(div().w(px(110.)).flex_none().child(Input::new(&f.size).suffix(unit("px")))),
                app,
            ),
            color_row(tr("Texto", "Text"), &f.rgb, app),
            row(
                tr("Nombres", "Names"),
                v_flex()
                    .gap_2()
                    .child(
                        Switch::new("chat-author-colors")
                            .small()
                            .label(tr("El color de cada autor", "Each author's color"))
                            .checked(name_rgb.is_none())
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let color = this.chat.as_ref().and_then(|f| parse_hex_color(&f.name_rgb.read(cx).value()));
                                let name_rgb = (!*on).then(|| color.unwrap_or(0xFFFFFF));
                                this.update_chat(|feed| feed.name_rgb = name_rgb, cx);
                            })),
                    )
                    .when(name_rgb.is_some(), |el| el.child(color_input(&f.name_rgb, app))),
                app,
            ),
            row(
                tr("Fondo", "Background"),
                v_flex()
                    .gap_2()
                    .child(
                        TabBar::new("chat-background")
                            .segmented()
                            .small()
                            .selected_index(ChatBackground::ALL.iter().position(|b| *b == feed.background).unwrap_or(0))
                            .children(ChatBackground::ALL.map(|b| Tab::new().label(b.label())))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                let background = ChatBackground::ALL[*ix];
                                this.update_chat(|feed| feed.background = background, cx);
                            })),
                    )
                    .when(feed.background != ChatBackground::None, |el| {
                        el.child(color_input(&f.bg_rgb, app))
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(div().flex_1().child(Slider::new(&f.bg_opacity)))
                                    .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", feed.bg_opacity * 100.))),
                            )
                            .child(Input::new(&f.bg_radius).prefix(unit(tr("Radio", "Radius"))).suffix(unit("px")))
                    }),
                app,
            ),
            row(tr("Separación", "Spacing"), div().w(px(110.)).child(Input::new(&f.gap).suffix(unit("px"))), app),
            row(
                tr("Detalles", "Details"),
                h_flex()
                    .gap_4()
                    .child(Switch::new("chat-logos").small().label(tr("Logo de la plataforma", "Platform logo")).checked(feed.logos).on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.update_chat(|feed| feed.logos = on, cx);
                        }),
                    ))
                    .child(Switch::new("chat-shadow").small().label(tr("Sombra del texto", "Text shadow")).checked(feed.shadow).on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.update_chat(|feed| feed.shadow = on, cx);
                        }),
                    )),
                app,
            ),
        ]
    }

    fn browser_rows(&self, browser: &BrowserSource, cx: &Context<Self>) -> Vec<Div> {
        let Some(fields) = &self.browser else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let id = self.source_id;
        let editor = cx.entity().downgrade();
        let current = browser.fps;
        let fps = Button::new("browser-fps")
            .outline()
            .small()
            .label(format!("{current} fps"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for fps in BROWSER_FPS {
                    let editor = editor.clone();
                    menu = menu.item(PopupMenuItem::new(format!("{fps} fps")).checked(fps == current).on_click(
                        move |_, _, cx| {
                            editor.update(cx, |this, cx| this.set_browser_fps(fps, cx)).ok();
                        },
                    ));
                }
                menu
            });
        let reload = Button::new("browser-reload").small().outline().label(tr("Recargar", "Reload")).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.main.update(cx, |m, _| m.reload_source(id)).ok();
            },
        ));
        vec![
            row("URL", h_flex().gap_2().child(div().flex_1().child(Input::new(&fields.url))).child(reload), app),
            row(
                tr("Página", "Page"),
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&fields.size[0]).prefix(div().text_xs().child(tr("An", "W"))))
                            .child(Input::new(&fields.size[1]).prefix(div().text_xs().child(tr("Al", "H"))))
                            .child(fps),
                    )
                    .child(Switch::new("browser-adaptive").small()
                        .label(tr("Reducir FPS si no hay cambios", "Reduce FPS when idle"))
                        .checked(browser.adaptive_fps)
                        .on_change(cx.listener(move |this, on: &bool, _, cx| {
                            this.main.update(cx, |m, cx| {
                                if let Some(SourceKind::Browser(b)) = m.source_mut(id).map(|s| &mut s.kind) {
                                    b.adaptive_fps = *on;
                                    m.scene_changed(cx);
                                }
                            }).ok();
                            cx.notify();
                        })))
                    .child(div().text_xs().text_color(muted).child(
                        tr(
                            "Sólo se carga mientras la fuente se ve y sólo se captura si hay preview o emisión. Intro aplica los cambios.",
                            "Only loaded while the source is visible, and only captured when there is a preview or stream. Enter applies changes.",
                        ),
                    )),
                app,
            ),
            row("CSS", Input::new(&fields.css), app),
        ]
    }

    fn effect_rows(&self, kind: &SourceKind, fx: &Effects, cx: &Context<Self>) -> Vec<Div> {
        let Some(fields) = &self.effects else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let editor = cx.entity().downgrade();
        let current = fx.mask;
        let shape = Button::new("fx-mask")
            .outline()
            .small()
            .label(current.label())
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for mask in Mask::ALL {
                    let editor = editor.clone();
                    menu = menu.item(PopupMenuItem::new(mask.label()).checked(mask == current).on_click(
                        move |_, _, cx| {
                            editor.update(cx, |this, cx| this.update_effects(|fx| fx.mask = mask, cx)).ok();
                        },
                    ));
                }
                menu
            });
        let mut rows = vec![
            row(
                tr("Forma", "Shape"),
                h_flex().gap_2().child(shape).when(fx.mask == Mask::Rounded, |el| {
                    el.child(div().w(px(110.)).child(Input::new(&fields.radius).prefix(div().text_xs().child(tr("Radio", "Radius")))))
                }),
                app,
            ),
            row(
                tr("Borde", "Border"),
                h_flex()
                    .gap_2()
                    .child(div().w(px(110.)).child(Input::new(&fields.border_width).prefix(div().text_xs().child("Px"))))
                    .child(div().flex_1().child(color_input(&fields.border_color, app))),
                app,
            ),
            row(
                tr("Sombra", "Shadow"),
                Switch::new("fx-shadow").small().label(tr("Sombra suave debajo", "Soft shadow underneath")).checked(fx.shadow).on_change(cx.listener(
                    |this, on: &bool, _, cx| {
                        let on = *on;
                        this.update_effects(|fx| fx.shadow = on, cx);
                    },
                )),
                app,
            ),
        ];
        if kind.supports_background_removal() {
            rows.push(row(
                tr("Fondo", "Background"),
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                Switch::new("fx-remove-bg")
                                    .small()
                                    .label(tr("Quitar el fondo (sin croma)", "Remove background (no chroma key)"))
                                    .checked(fx.remove_background)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.update_effects(|fx| fx.remove_background = on, cx);
                                    })),
                            )
                            .child(
                                Switch::new("fx-fast-cutout")
                                    .small()
                                    .label(tr("Recorte rápido", "Fast cutout"))
                                    .checked(fx.fast_cutout)
                                    .disabled(!fx.remove_background)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.update_effects(|fx| fx.fast_cutout = on, cx);
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(
                        tr(
                            "Vision recorta a la persona en el Neural Engine. El recorte rápido gasta la mitad de CPU con bordes algo peores.",
                            "Vision cuts out the person on the Neural Engine. Fast cutout uses half the CPU, with slightly rougher edges.",
                        ),
                    )),
                app,
            ));
        }
        rows
    }

    /// Cambia el bucle o el silencio de un vídeo (no reinicia la reproducción).
    fn update_video(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut bool, &mut bool)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Video { looping, muted, .. }) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(looping, muted);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Cambia la pantalla capturada. Si la fuente se llamaba como la pantalla
    /// anterior, pasa a llamarse como la nueva.
    fn set_screen(&mut self, screen_id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let screens = self.screens.clone().unwrap_or_default();
        let title_of = |id: u32| screens.iter().find(|s| s.id == id).map(|s| s.title.clone());
        let id = self.source_id;
        let renamed = self
            .main
            .update(cx, |m, cx| {
                let source = m.source_mut(id)?;
                let SourceKind::Display { display_id, uuid, .. } = &mut source.kind else { return None };
                let chosen = screens.iter().find(|s| s.id == screen_id).and_then(|s| s.uuid.clone());
                if *display_id == screen_id && *uuid == chosen {
                    return None;
                }
                let previous = screens.iter().find(|s| s.is(*display_id, uuid.as_deref())).map(|s| s.title.clone());
                *display_id = screen_id;
                *uuid = chosen;
                let renamed = title_of(screen_id).filter(|_| previous.as_deref() == Some(source.name.as_str()));
                if let Some(name) = &renamed {
                    source.name = name.clone();
                }
                m.scene_changed(cx);
                renamed
            })
            .ok()
            .flatten();
        if let Some(name) = renamed {
            self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        }
        cx.notify();
    }

    fn set_cursor(&mut self, on: bool, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Display { show_cursor, .. }) = m.source_mut(id).map(|s| &mut s.kind) {
                    *show_cursor = on;
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn load_cameras(cx: &mut Context<Self>) -> Task<()> {
        let load = cx.background_spawn(async { devices::list_cameras() });
        cx.spawn(async move |this, cx| {
            let cameras = load.await;
            this.update(cx, |this, cx| {
                this.cameras = Some(cameras.into());
                cx.notify();
            }).ok();
        })
    }

    fn set_camera(&mut self, id: &str, cx: &mut Context<Self>) {
        self.main.update(cx, |m, cx| {
            if let Some(SourceKind::Camera { device_id }) = m.source_mut(self.source_id).map(|s| &mut s.kind)
                && device_id != id
            {
                id.clone_into(device_id);
                m.scene_changed(cx);
            }
        }).ok();
        cx.notify();
    }

    fn camera_row(&self, device_id: &str, cx: &Context<Self>) -> Div {
        let default = tr("Predeterminado del sistema", "System default");
        let cameras = self.cameras.as_deref().unwrap_or_default();
        let label = if self.cameras.is_none() {
            tr("Buscando dispositivos…", "Looking for devices…")
        } else if device_id.is_empty() {
            default
        } else {
            cameras
                .iter()
                .find(|d| d.id == device_id)
                .map(|d| d.name.as_str())
                .unwrap_or(tr("Dispositivo desconectado", "Device disconnected"))
        };
        let devices = self.cameras.clone();
        let current = device_id.to_owned();
        let editor = cx.entity().downgrade();
        let picker = Button::new("camera-picker")
            .outline()
            .small()
            .label(label.to_owned())
            .dropdown_caret(true)
            .disabled(self.cameras.is_none())
            .dropdown_menu(move |mut menu, _, _| {
                let cameras = devices.as_deref().unwrap_or_default();
                let options = std::iter::once(("", default)).chain(cameras.iter().map(|d| (d.id.as_str(), d.name.as_str())));
                for (id, name) in options {
                    let (editor, id) = (editor.clone(), id.to_owned());
                    menu = menu.item(PopupMenuItem::new(name.to_owned()).checked(id == current).on_click(move |_, _, cx| {
                        editor.update(cx, |this, cx| this.set_camera(&id, cx)).ok();
                    }));
                }
                let editor = editor.clone();
                menu.separator().item(PopupMenuItem::new(tr("Actualizar dispositivos", "Refresh devices")).on_click(move |_, _, cx| {
                    editor.update(cx, |this, cx| {
                        this.cameras = None;
                        this.cameras_task = Some(Self::load_cameras(cx));
                        cx.notify();
                    }).ok();
                }))
            });
        row(tr("Dispositivo de vídeo", "Video device"), v_flex().gap_1()
            .child(h_flex().debug_selector(|| "camera-picker".into()).child(picker))
            .when(self.cameras.is_some() && cameras.is_empty(), |el| {
                el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(tr("No se detectan cámaras ni capturadoras.", "No cameras or capture cards detected.")))
            }), cx)
    }

    /// Selector de pantalla y cursor de una captura de pantalla.
    fn screen_row(&self, display_id: u32, uuid: Option<&str>, cursor: bool, cx: &Context<Self>) -> Div {
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let current = self.screens.as_ref().map(|screens| screens.iter().find(|s| s.is(display_id, uuid)));
        let current_id = current.flatten().map(|s| s.id);
        let (label, detail): (String, Option<String>) = match current {
            None => (tr("Buscando pantallas…", "Looking for screens…").into(), None),
            Some(Some(screen)) => (screen.title.clone(), Some(screen.detail.clone())),
            Some(None) => (
                tr("Pantalla no conectada", "Screen not connected").into(),
                Some(
                    tr(
                        "No se captura otra en su lugar: aparece en cuanto vuelva.",
                        "No other screen is captured instead: it shows up as soon as it's back.",
                    )
                    .into(),
                ),
            ),
        };
        let options = self.screens.clone().unwrap_or_default();
        let editor = cx.entity().downgrade();
        let picker = Button::new("screen-picker")
            .outline()
            .small()
            .label(label)
            .dropdown_caret(true)
            .disabled(options.is_empty())
            .dropdown_menu(move |mut menu, _, _| {
                for screen in &options {
                    let (editor, screen_id) = (editor.clone(), screen.id);
                    let item = PopupMenuItem::new(format!("{} · {}", screen.title, screen.detail))
                        .checked(Some(screen.id) == current_id)
                        .on_click(move |_, window, cx| {
                            editor.update(cx, |this, cx| this.set_screen(screen_id, window, cx)).ok();
                        });
                    menu = menu.item(item);
                }
                menu
            });
        let cursor = Switch::new("screen-cursor")
            .small()
            .label(tr("Mostrar cursor", "Show cursor"))
            .checked(cursor)
            .on_change(cx.listener(|this, on: &bool, _, cx| this.set_cursor(*on, cx)));
        let repick = {
            #[cfg(target_os = "linux")]
            {
                let id = self.source_id;
                devices::is_wayland().then(|| {
                    Button::new("screen-repick")
                        .small()
                        .outline()
                        .label(tr("Volver a elegir", "Choose again"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.main.update(cx, |m, _| m.reload_source(id)).ok();
                        }))
                })
            }
            #[cfg(not(target_os = "linux"))]
            {
                None::<Button>
            }
        };
        row(
            "Monitor",
            v_flex()
                .gap_1()
                .child(h_flex().gap_4().child(picker).child(cursor).children(repick))
                .when_some(detail, |el, detail| el.child(div().text_xs().text_color(muted).child(detail))),
            app,
        )
    }

    #[cfg(target_os = "linux")]
    fn window_row(&self, cx: &Context<Self>) -> Div {
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let id = self.source_id;
        let repick = Button::new("window-repick")
            .small()
            .outline()
            .label(tr("Volver a elegir", "Choose again"))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.main.update(cx, |m, _| m.reload_source(id)).ok();
            }));
        row(
            tr("Ventana", "Window"),
            v_flex().gap_1().child(h_flex().gap_2().child(repick)).child(
                div().text_xs().text_color(muted).child(tr(
                    "En Wayland la ventana se elige en el diálogo del sistema.",
                    "On Wayland the window is selected in the system dialog.",
                )),
            ),
            app,
        )
    }

    /// Quita el recorte y refleja la nueva geometría en todos los campos.
    fn reset_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main.update(cx, |m, cx| m.set_crop(id, Crop::default(), cx)).ok();
        for state in self.crop.iter().flatten() {
            state.update(cx, |s, cx| s.set_value("0", window, cx));
        }
        self.reload_rect(window, cx);
    }

    /// Tras «ajustar» o «centrar», refleja en los campos la geometría resultante.
    fn reload_rect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(main) = self.main.upgrade() else { return };
        let Some(source) = main.read(cx).source(self.source_id) else { return };
        for (state, value) in self.rect.iter().zip([source.x, source.y, source.w, source.h]) {
            state.update(cx, |s, cx| s.set_value(format!("{value:.0}"), window, cx));
        }
    }

    /// Cambios de la cuenta atrás que no pasan por un campo de texto (botones, menús).
    fn update_countdown(&mut self, edit: impl FnOnce(&mut Countdown), window: &mut Window, cx: &mut Context<Self>) {
        let id = self.source_id;
        let resized = self.main.update(cx, |m, cx| m.edit_countdown(id, edit, cx)).unwrap_or(false);
        if resized {
            self.reload_rect(window, cx);
        }
        cx.notify();
    }

    fn set_duration(&mut self, secs: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(fields) = &self.countdown {
            for (state, value) in fields.duration.iter().zip([secs / 3600, (secs / 60) % 60, secs % 60]) {
                state.update(cx, |s, cx| s.set_value(value.to_string(), window, cx));
            }
        }
        self.update_countdown(move |c| c.duration_secs = secs, window, cx);
    }

    fn countdown_rows(&self, c: &Countdown, cx: &Context<Self>) -> Vec<Div> {
        let (Some(f), Some(size), Some(color)) = (&self.countdown, &self.font_size, &self.color) else {
            return Vec::new();
        };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let editor = cx.entity().downgrade();
        let now = now_ms();
        let clock = c.clock_text(now);
        let (status, toggle_label, toggle_icon) = match c.state {
            CountdownState::Stopped => (trf!("Parada · {clock}", "Stopped · {clock}"), tr("Iniciar", "Start"), AppIcon::Play),
            _ if c.is_finished(now) => (tr("Terminada", "Finished").to_string(), tr("Volver a empezar", "Start over"), AppIcon::Play),
            CountdownState::Running { .. } => (trf!("En marcha · {clock}", "Running · {clock}"), tr("Pausar", "Pause"), AppIcon::Pause),
            CountdownState::Paused { .. } => (trf!("En pausa · {clock}", "Paused · {clock}"), tr("Reanudar", "Resume"), AppIcon::Play),
        };
        let stopped = c.state == CountdownState::Stopped;
        let unit = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let presets = [1u64, 5, 10, 15, 30].map(|min| {
            Button::new(("countdown-preset", min as usize)).xsmall().ghost().label(format!("{min} min")).on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| this.set_duration(min * 60, window, cx)),
            )
        });
        let style = &c.style;
        vec![
            row(
                tr("Duración", "Duration"),
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&f.duration[0]).suffix(unit("h")))
                            .child(Input::new(&f.duration[1]).suffix(unit("min")))
                            .child(Input::new(&f.duration[2]).suffix(unit("s"))),
                    )
                    .child(h_flex().gap_1().children(presets))
                    .when(!stopped, |el| {
                        el.child(div().text_xs().text_color(muted).child(tr("La nueva duración se aplica al reiniciar.", "The new duration applies on reset.")))
                    }),
                app,
            ),
            row(
                "Control",
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("countdown-toggle").small().primary().icon(toggle_icon.icon()).label(toggle_label).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                let now = now_ms();
                                this.update_countdown(move |c| c.toggle(now), window, cx);
                            }),
                        ),
                    )
                    .child(
                        Button::new("countdown-reset")
                            .small()
                            .outline()
                            .icon(AppIcon::RotateCcw.icon())
                            .label(tr("Reiniciar", "Reset"))
                            .disabled(stopped)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.update_countdown(Countdown::reset, window, cx)
                            })),
                    )
                    .child(div().flex_1().text_sm().text_right().child(status)),
                app,
            ),
            row(
                tr("Al mostrar", "When shown"),
                v_flex()
                    .gap_2()
                    .child(
                        Switch::new("countdown-auto-start")
                            .small()
                            .label(tr("Iniciar automáticamente al mostrar", "Start automatically when shown"))
                            .checked(c.auto_start)
                            .on_change(cx.listener(|this, on: &bool, window, cx| {
                                let on = *on;
                                this.update_countdown(move |c| c.auto_start = on, window, cx);
                            })),
                    )
                    .child(
                        Switch::new("countdown-auto-reset")
                            .small()
                            .label(tr("Reiniciar automáticamente al mostrar", "Reset automatically when shown"))
                            .checked(c.auto_reset)
                            .on_change(cx.listener(|this, on: &bool, window, cx| {
                                let on = *on;
                                this.update_countdown(move |c| c.auto_reset = on, window, cx);
                            })),
                    ),
                app,
            ),
            row(tr("Texto antes", "Text before"), Input::new(&f.prefix), app),
            row(tr("Al terminar", "When finished"), Input::new(&f.end_text), app),
            row(
                tr("Formato", "Format"),
                countdown_picker(
                    "countdown-format",
                    editor.clone(),
                    CountdownFormat::ALL.map(|v| (v.label(), v)).to_vec(),
                    style.format,
                    |c, v| c.style.format = v,
                ),
                app,
            ),
            row(
                tr("Letra", "Font"),
                h_flex()
                    .gap_2()
                    .child(countdown_picker(
                        "countdown-font",
                        editor.clone(),
                        CountdownFont::ALL.map(|v| (v.label(), v)).to_vec(),
                        style.font,
                        |c, v| c.style.font = v,
                    ))
                    .child(countdown_picker(
                        "countdown-weight",
                        editor,
                        CountdownWeight::ALL.map(|v| (v.label(), v)).to_vec(),
                        style.weight,
                        |c, v| c.style.weight = v,
                    ))
                    .child(div().w(px(110.)).flex_none().child(Input::new(size).suffix(unit("px")))),
                app,
            ),
            color_row("Color", color, app),
            row(
                tr("Fondo", "Background"),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Switch::new("countdown-bg").small().checked(style.background).on_change(cx.listener(
                                |this, on: &bool, window, cx| {
                                    let on = *on;
                                    this.update_countdown(move |c| c.style.background = on, window, cx);
                                },
                            )))
                            .child(div().text_xs().text_color(muted).child(if style.background {
                                tr("Caja redondeada detrás del texto", "Rounded box behind the text")
                            } else {
                                tr("Sin fondo", "No background")
                            })),
                    )
                    .when(style.background, |el| {
                        el.child(color_input(&f.bg_color, app))
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(div().flex_1().child(Slider::new(&f.bg_opacity)))
                                    .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", style.bg_opacity * 100.))),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(Input::new(&f.bg_radius).prefix(unit(tr("Radio", "Radius"))).suffix(unit("px")))
                                    .child(Input::new(&f.bg_padding).prefix(unit(tr("Margen", "Padding"))).suffix(unit("px"))),
                            )
                    }),
                app,
            ),
        ]
    }
}

/// Desplegable para elegir un valor de estilo de la cuenta atrás.
fn countdown_picker<T: Copy + PartialEq + 'static>(
    id: &'static str,
    editor: WeakEntity<SourceEditor>,
    options: Vec<(&'static str, T)>,
    current: T,
    set: fn(&mut Countdown, T),
) -> AnyElement {
    picker(id, options, current, move |value, window, cx| {
        editor.update(cx, |this, cx| this.update_countdown(|c| set(c, value), window, cx)).ok();
    })
}

/// Nombre visible de un estilo de `ChatFeed::PRESETS` (el original, en
/// español, sigue sirviendo de identificador).
fn chat_preset_label(name: &'static str) -> &'static str {
    match name {
        "Burbujas" => tr("Burbujas", "Bubbles"),
        "Transparente" => tr("Transparente", "Transparent"),
        "Claro" => tr("Claro", "Light"),
        other => other,
    }
}

/// Desplegable para elegir un valor.
fn picker<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: Vec<(&'static str, T)>,
    current: T,
    set: impl Fn(T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = options.iter().find(|(_, v)| *v == current).map(|(l, _)| *l).unwrap_or("—");
    let set = Rc::new(set);
    Button::new(id)
        .outline()
        .small()
        .label(label)
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, _| {
            for (label, value) in options.iter().copied() {
                let set = set.clone();
                menu = menu.item(
                    PopupMenuItem::new(label).checked(value == current).on_click(move |_, window, cx| set(value, window, cx)),
                );
            }
            menu
        })
        .into_any_element()
}

/// Muestra del color + campo hexadecimal (avisa si no es válido).
fn color_input(state: &Entity<InputState>, cx: &App) -> Div {
    let valid = parse_hex_color(&state.read(cx).value());
    let swatch: Option<Hsla> = valid.map(|v| rgb(v).into());
    let theme = cx.theme();
    h_flex()
        .gap_2()
        .child(
            div()
                .size(px(28.))
                .flex_none()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .when_some(swatch, |el, c| el.bg(c)),
        )
        .child(Input::new(state))
        .when(valid.is_none(), |el| el.child(div().text_xs().text_color(palette::warn()).child(tr("Usa #RRGGBB", "Use #RRGGBB"))))
}

fn color_row(label: &'static str, state: &Entity<InputState>, cx: &App) -> Div {
    row(label, color_input(state, cx), cx)
}

fn row(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .gap_3()
        .child(div().w(px(96.)).flex_none().text_sm().text_color(cx.theme().muted_foreground).child(label))
        .child(div().flex_1().min_w_0().child(control))
}

impl Render for SourceEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opacity = self.opacity.read(cx).value().start();
        let id = self.source_id;
        // Una sola copia de la fuente por render (la ventana puede rehacer este
        // diálogo con cada frame del preview).
        let main = self.main.upgrade();
        let current = main.as_ref().and_then(|main| main.read(cx).source(id));
        // Tamaño original y recorte actual, para orientar al usuario.
        let native = main.as_ref().and_then(|main| main.read(cx).engine.native_size(id));
        let crop = current.as_ref().map(|s| s.crop).unwrap_or_default();
        let cropped = !crop.is_empty();
        let crop_hint = match native {
            Some(n) => {
                let (vw, vh) = crop.visible(n);
                format!("Original {:.0}×{:.0} · visible {vw:.0}×{vh:.0}", n.0, n.1)
            }
            None => tr("Esperando la primera imagen de la fuente…", "Waiting for the source's first frame…").to_string(),
        };
        let kind = current.as_ref().map(|s| &s.kind);
        // La cuenta atrás tiene su propia sección (incluye tamaño y color de letra).
        let countdown = match kind {
            Some(SourceKind::Countdown(c)) if self.countdown.is_some() => Some(c),
            _ => None,
        };
        let is_countdown = countdown.is_some();
        let video = match kind {
            Some(SourceKind::Video { looping, muted, .. }) => Some((*looping, *muted)),
            _ => None,
        };
        let countdown_rows = countdown.map(|c| self.countdown_rows(c, cx)).unwrap_or_default();
        let chat_rows = match kind {
            Some(SourceKind::ChatFeed(feed)) => self.chat_rows(feed, cx),
            _ => Vec::new(),
        };
        let browser_rows = match kind {
            Some(SourceKind::Browser(b)) => self.browser_rows(b, cx),
            _ => Vec::new(),
        };
        let alert_rows = match kind {
            Some(SourceKind::TwitchAlerts(style)) => self.alert_rows(style, cx),
            _ => Vec::new(),
        };
        let effect_rows = current.as_ref().map(|s| self.effect_rows(&s.kind, &s.effects, cx)).unwrap_or_default();
        let device_row = match kind {
            Some(SourceKind::Camera { device_id }) => Some(self.camera_row(device_id, cx)),
            Some(SourceKind::Display { display_id, show_cursor, uuid }) => {
                Some(self.screen_row(*display_id, uuid.as_deref(), *show_cursor, cx))
            }
            #[cfg(target_os = "linux")]
            Some(SourceKind::Window { .. }) if devices::is_wayland() => Some(self.window_row(cx)),
            _ => None,
        };
        let app: &App = cx;
        v_flex()
            .gap_3()
            .child(row(tr("Nombre", "Name"), Input::new(&self.name), app))
            .children(device_row)
            .children(countdown_rows)
            .children(chat_rows)
            .children(alert_rows)
            .when_some(self.text.as_ref(), |el, text| el.child(row(tr("Texto", "Text"), Input::new(text), app)))
            .when(!is_countdown, |el| {
                el.when_some(self.font_size.as_ref(), |el, size| el.child(row(tr("Tamaño (px)", "Size (px)"), Input::new(size), app)))
                    .when_some(self.color.as_ref(), |el, color| el.child(color_row("Color", color, app)))
            })
            .when_some(self.path.as_ref(), |el, path| el.child(row(tr("Archivo", "File"), Input::new(path), app)))
            .children(browser_rows)
            .when_some(video, |el, (looping, muted)| {
                el.child(row(
                    tr("Reproducción", "Playback"),
                    h_flex()
                        .gap_4()
                        .child(Switch::new("video-loop").small().label(tr("Repetir en bucle", "Loop")).checked(looping).on_change(
                            cx.listener(move |this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_video(cx, |looping, _| *looping = on);
                            }),
                        ))
                        .child(Switch::new("video-mute").small().label(tr("Silenciar audio", "Mute audio")).checked(muted).on_change(
                            cx.listener(move |this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_video(cx, |_, muted| *muted = on);
                            }),
                        )),
                    app,
                ))
            })
            .child(row(
                tr("Posición", "Position"),
                h_flex().gap_2().child(Input::new(&self.rect[0]).prefix(div().text_xs().child("X"))).child(
                    Input::new(&self.rect[1]).prefix(div().text_xs().child("Y")),
                ),
                app,
            ))
            .child(row(
                tr("Tamaño", "Size"),
                h_flex().gap_2().child(Input::new(&self.rect[2]).prefix(div().text_xs().child(tr("An", "W")))).child(
                    Input::new(&self.rect[3]).prefix(div().text_xs().child(tr("Al", "H"))),
                ),
                app,
            ))
            .when_some(self.crop.as_ref(), |el, [left, top, right, bottom]| {
                let muted = app.theme().muted_foreground;
                el.child(row(
                    tr("Recorte (px)", "Crop (px)"),
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Input::new(left).prefix(div().text_xs().child(tr("Izq", "L"))))
                                .child(Input::new(top).prefix(div().text_xs().child(tr("Arr", "T"))))
                                .child(Input::new(right).prefix(div().text_xs().child(tr("Der", "R"))))
                                .child(Input::new(bottom).prefix(div().text_xs().child(tr("Abj", "B")))),
                        )
                        .child(div().text_xs().text_color(muted).child(crop_hint))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr(
                                    "En el preview: arrastra los tiradores laterales, o ⌥ + esquina.",
                                    "In the preview: drag the side handles, or ⌥ + corner.",
                                )),
                        ),
                    app,
                ))
            })
            .child(row(
                tr("Opacidad", "Opacity"),
                h_flex()
                    .gap_3()
                    .child(div().flex_1().child(Slider::new(&self.opacity)))
                    .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", opacity * 100.))),
                app,
            ))
            .children(effect_rows)
            .child(row(
                tr("Ajuste", "Arrange"),
                h_flex()
                    .gap_2()
                    .child(Button::new("fit").small().outline().label(tr("Ajustar al lienzo", "Fit to canvas")).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.main.update(cx, |m, cx| m.fit_to_canvas(id, cx)).ok();
                            this.reload_rect(window, cx);
                        },
                    )))
                    .child(Button::new("center").small().outline().label(tr("Centrar", "Center")).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.main.update(cx, |m, cx| m.center_source(id, cx)).ok();
                            this.reload_rect(window, cx);
                        },
                    )))
                    .when(is_countdown, |el| {
                        el.child(
                            Button::new("actual-size")
                                .small()
                                .outline()
                                .label(tr("Tamaño real", "Actual size"))
                                .tooltip(tr("Caja al tamaño de la letra (1:1), sin escalar", "Box at the font size (1:1), unscaled"))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.main.update(cx, |m, cx| m.countdown_actual_size(id, cx)).ok();
                                    this.reload_rect(window, cx);
                                })),
                        )
                    })
                    .when(self.crop.is_some(), |el| {
                        el.child(
                            Button::new("reset-crop")
                                .small()
                                .outline()
                                .label(tr("Quitar recorte", "Remove crop"))
                                .disabled(!cropped)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.reset_crop(window, cx))),
                        )
                    }),
                app,
            ))
    }
}

pub fn edit_source(m: &mut MainView, id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    let main = cx.entity().downgrade();
    let Some(source) = m.source(id) else { return };
    let title = format!("{} · {}", source.kind.type_label(), source.name);
    let entity = cx.new(|cx| SourceEditor::new(m, id, source, main, window, cx));
    // Cacheado: la capa de diálogos se rehace con cada frame del preview.
    let body = cx.new(|_| super::measured::Measured::new(entity));
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(title.clone())
            .w(px(520.))
            .child(div().max_h(px(560.)).overflow_y_scrollbar().child(super::measured::Measured::element(&body, cx)))
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Hecho", "Done")))))
    });
}

// ---------- Gestor de transiciones personalizadas (Stingers, presets y por escena) ----------

struct TransitionManager {
    main: WeakEntity<MainView>,
    selected: Option<u64>,
    name: Entity<InputState>,
    path: Entity<InputState>,
    vertical_path: Entity<InputState>,
    point_ms: Entity<InputState>,
    duration_ms: Entity<InputState>,
    volume: Entity<SliderState>,
    /// Último archivo analizado con `probe_video` y su resultado.
    probed: Option<(String, Option<VideoProbe>)>,
    /// Evita realimentar cambios programáticos al cargar otra transición en los inputs.
    loading: bool,
    _subs: Vec<Subscription>,
}

impl TransitionManager {
    fn new(m: &MainView, main: WeakEntity<MainView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = m
            .config
            .transition
            .custom_id
            .filter(|id| m.config.custom_transition(*id).is_some())
            .or_else(|| m.config.transitions.first().map(|t| t.id));
        let selected_item = initial.and_then(|id| m.config.custom_transition(id).cloned());
        let stinger = selected_item.as_ref().and_then(|t| t.stinger.as_ref());

        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(selected_item.as_ref().map_or_else(String::new, |t| t.name.clone()))
                .placeholder(tr("Ej. Stinger principal", "e.g. Main stinger"))
        });
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(stinger.map_or_else(String::new, |s| s.path.clone()))
                .placeholder(tr("/ruta/a/transicion.webm", "/path/to/transition.webm"))
        });
        let vertical_path = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(stinger.map_or_else(String::new, |s| s.vertical_path.clone()))
                .placeholder(tr("Opcional: vídeo 9:16 (TikTok/Shorts)", "Optional: 9:16 video (TikTok/Shorts)"))
        });
        let point_ms = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(stinger.map_or(500, |s| s.transition_point_ms).to_string())
                .placeholder("500")
        });
        let duration_ms = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(selected_item.as_ref().map_or(300, |t| t.duration_ms).to_string())
                .placeholder("300")
        });
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(1.)
                .step(0.05)
                .default_value(stinger.map_or(1.0, StingerConfig::clamped_volume))
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&name, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) || this.loading {
                return;
            }
            let val = state.read(cx).value().to_string();
            this.edit_selected(cx, |t| t.name = val);
        }));
        subs.push(cx.subscribe_in(&path, window, |this: &mut Self, state, ev: &InputEvent, window, cx| {
            if !matches!(ev, InputEvent::Change) || this.loading {
                return;
            }
            let val = state.read(cx).value().trim().to_string();
            this.edit_selected(cx, |t| {
                t.stinger.get_or_insert_with(StingerConfig::default).path = val.clone();
            });
            this.probe_path(val, false, window, cx);
        }));
        subs.push(cx.subscribe(&vertical_path, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) || this.loading {
                return;
            }
            let val = state.read(cx).value().trim().to_string();
            this.edit_selected(cx, |t| {
                t.stinger.get_or_insert_with(StingerConfig::default).vertical_path = val;
            });
        }));
        subs.push(cx.subscribe(&point_ms, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) || this.loading {
                return;
            }
            if let Ok(ms) = state.read(cx).value().trim().parse::<u32>() {
                let ms = ms.min(60_000);
                this.edit_selected(cx, |t| {
                    t.stinger.get_or_insert_with(StingerConfig::default).transition_point_ms = ms;
                });
            }
        }));
        subs.push(cx.subscribe(&duration_ms, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) || this.loading {
                return;
            }
            if let Ok(ms) = state.read(cx).value().trim().parse::<u32>()
                && (50..=5000).contains(&ms)
            {
                this.edit_selected(cx, |t| t.duration_ms = ms);
            }
        }));
        subs.push(cx.subscribe(&volume, |this: &mut Self, _, ev: &SliderEvent, cx| {
            if this.loading {
                return;
            }
            let SliderEvent::Change(val) = ev else { return };
            let vol = val.start().clamp(0.0, 1.0);
            this.edit_selected(cx, |t| {
                t.stinger.get_or_insert_with(StingerConfig::default).volume = vol;
            });
        }));

        let initial_path = stinger.map(|s| s.path.clone()).unwrap_or_default();
        let mut mgr = Self {
            main,
            selected: initial,
            name,
            path,
            vertical_path,
            point_ms,
            duration_ms,
            volume,
            probed: None,
            loading: false,
            _subs: subs,
        };
        if !initial_path.is_empty() {
            mgr.probe_path(initial_path, false, window, cx);
        }
        mgr
    }

    fn current(&self, cx: &App) -> Option<CustomTransition> {
        let id = self.selected?;
        self.main.upgrade()?.read(cx).config.custom_transition(id).cloned()
    }

    fn edit_selected(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut CustomTransition)) {
        let Some(mut item) = self.current(cx) else { return };
        f(&mut item);
        self.main.update(cx, |m, cx| m.upsert_custom_transition(item, cx)).ok();
        cx.notify();
    }

    fn select(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = id;
        let item = id.and_then(|id| self.main.upgrade()?.read(cx).config.custom_transition(id).cloned());
        self.load_inputs(item.as_ref(), window, cx);
        cx.notify();
    }

    fn load_inputs(&mut self, item: Option<&CustomTransition>, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        let name = item.map_or_else(String::new, |t| t.name.clone());
        let stinger = item.and_then(|t| t.stinger.as_ref());
        let path = stinger.map_or_else(String::new, |s| s.path.clone());
        let vertical_path = stinger.map_or_else(String::new, |s| s.vertical_path.clone());
        let point = stinger.map_or(500, |s| s.transition_point_ms);
        let dur = item.map_or(300, |t| t.duration_ms);
        let vol = stinger.map_or(1.0, StingerConfig::clamped_volume);

        self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        self.path.update(cx, |s, cx| s.set_value(path.clone(), window, cx));
        self.vertical_path.update(cx, |s, cx| s.set_value(vertical_path, window, cx));
        self.point_ms.update(cx, |s, cx| s.set_value(point.to_string(), window, cx));
        self.duration_ms.update(cx, |s, cx| s.set_value(dur.to_string(), window, cx));
        self.volume.update(cx, |s, cx| s.set_value(vol, window, cx));
        self.loading = false;
        self.probed = None;
        if !path.is_empty() {
            self.probe_path(path, false, window, cx);
        }
    }

    fn probe_path(&mut self, path: String, auto_midpoint: bool, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = path.trim().to_string();
        if trimmed.is_empty() {
            self.probed = None;
            cx.notify();
            return;
        }
        let target_id = self.selected;
        let lookup = trimmed.clone();
        let task = cx.background_spawn(async move { crate::engine::media::probe_video(&lookup) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                if this.selected != target_id {
                    return;
                }
                if auto_midpoint
                    && let Some(cut) = result
                        .as_ref()
                        .and_then(|p| p.suggested_cut_ms.or_else(|| p.duration_ms.map(|d| (d / 2).max(50))))
                {
                    this.loading = true;
                    this.point_ms.update(cx, |s, cx| s.set_value(cut.to_string(), window, cx));
                    this.loading = false;
                    this.edit_selected(cx, |t| {
                        t.stinger.get_or_insert_with(StingerConfig::default).transition_point_ms = cut;
                    });
                }
                this.probed = Some((trimmed, result));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_transition(&mut self, kind: TransitionKind, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.main.upgrade().map_or(0, |m| m.read(cx).config.transitions.len());
        let base = if kind == TransitionKind::Stinger {
            tr("Stinger", "Stinger")
        } else {
            tr("Personalizada", "Custom")
        };
        let name = if count == 0 { base.to_string() } else { format!("{base} {}", count + 1) };
        let item = if kind == TransitionKind::Stinger {
            CustomTransition::new_stinger(name, "", 500)
        } else {
            CustomTransition::new_preset(name, kind, 500)
        };
        let id = item.id;
        self.main
            .update(cx, |m, cx| {
                m.upsert_custom_transition(item, cx);
            })
            .ok();
        self.select(Some(id), window, cx);
    }

    fn delete_transition(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.main.update(cx, |m, cx| m.delete_custom_transition(id, cx)).ok();
        if self.selected == Some(id) {
            let next = self.main.upgrade().and_then(|m| m.read(cx).config.transitions.first().map(|t| t.id));
            self.select(next, window, cx);
        } else {
            cx.notify();
        }
    }

    fn browse_video(&mut self, vertical: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target_id = self.selected;
        let prompt = if vertical {
            tr("Elegir vídeo Stinger vertical (9:16)", "Choose vertical Stinger video (9:16)")
        } else {
            tr("Elegir vídeo Stinger", "Choose Stinger video")
        };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(chosen) = paths.into_iter().next() else { return };
            this.update_in(cx, |this, window, cx| {
                if this.selected != target_id {
                    return;
                }
                if !is_supported_video(&chosen) {
                    window.push_notification(
                        Notification::warning(unsupported_video_message())
                            .title(tr("Formato de vídeo no compatible", "Unsupported video format")),
                        cx,
                    );
                    return;
                }
                let path_str = chosen.to_string_lossy().to_string();
                if vertical {
                    this.loading = true;
                    this.vertical_path.update(cx, |s, cx| s.set_value(path_str.clone(), window, cx));
                    this.loading = false;
                    this.edit_selected(cx, |t| {
                        t.kind = TransitionKind::Stinger;
                        t.stinger.get_or_insert_with(StingerConfig::default).vertical_path = path_str;
                    });
                    return;
                }
                let stem = chosen.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let should_rename = this.current(cx).is_some_and(|t| {
                    let n = t.name.trim();
                    n.is_empty() || n.starts_with("Stinger") || n.starts_with("Personalizada") || n.starts_with("Custom")
                });
                this.loading = true;
                this.path.update(cx, |s, cx| s.set_value(path_str.clone(), window, cx));
                if should_rename && !stem.is_empty() {
                    this.name.update(cx, |s, cx| s.set_value(stem.clone(), window, cx));
                }
                this.loading = false;
                this.edit_selected(cx, |t| {
                    if should_rename && !stem.is_empty() {
                        t.name = stem;
                    }
                    t.kind = TransitionKind::Stinger;
                    t.stinger.get_or_insert_with(StingerConfig::default).path = path_str.clone();
                });
                this.probe_path(path_str, true, window, cx);
            })
            .ok();
        })
        .detach();
    }
}

impl Render for TransitionManager {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(main) = self.main.upgrade() else { return v_flex() };
        let (transitions, active_custom_id, scenes, default_dur) = {
            let m = main.read(cx);
            (
                m.config.transitions.clone(),
                m.config.transition.custom_id,
                m.config.scenes.clone(),
                m.config.transition.duration_ms,
            )
        };
        let selected_item = self.selected.and_then(|id| transitions.iter().find(|t| t.id == id).cloned());

        let header = h_flex()
            .gap_2()
            .child(
                Button::new("tr-add-stinger")
                    .small()
                    .primary()
                    .icon(AppIcon::Film.icon())
                    .label(tr("Añadir Stinger", "Add Stinger"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_transition(TransitionKind::Stinger, window, cx);
                    })),
            )
            .child(
                Button::new("tr-add-preset")
                    .small()
                    .outline()
                    .icon(AppIcon::Blend.icon())
                    .label(tr("Añadir preset", "Add preset"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_transition(TransitionKind::Fade, window, cx);
                    })),
            );

        let list = if transitions.is_empty() {
            div()
                .p_4()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .text_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(tr(
                    "Aún no tienes transiciones personalizadas. Añade un Stinger (vídeo con transparencia) o un preset con duración propia.",
                    "No custom transitions yet. Add a Stinger (video with transparency) or a preset with custom duration.",
                ))
                .into_any_element()
        } else {
            let rows = transitions.iter().enumerate().map(|(ix, item)| {
                let id = item.id;
                let is_selected = self.selected == Some(id);
                let is_active = active_custom_id == Some(id);
                let icon = if item.kind == TransitionKind::Stinger {
                    AppIcon::Film.icon()
                } else {
                    AppIcon::Blend.icon()
                };
                h_flex()
                    .id(("custom-tr", ix))
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .rounded(theme.radius)
                    .cursor_pointer()
                    .when(is_selected, |el| el.bg(palette::row_selected()))
                    .when(!is_selected, |el| el.hover(|s| s.bg(palette::row_hover())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select(Some(id), window, cx);
                    }))
                    .child(icon.small().text_color(theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().child(item.name.clone()))
                            .child(div().truncate().text_xs().text_color(theme.muted_foreground).child(item.detail())),
                    )
                    .child(if is_active {
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(palette::accent().opacity(0.18))
                            .text_xs()
                            .text_color(palette::accent())
                            .child(tr("Activa", "Active"))
                            .into_any_element()
                    } else {
                        Button::new(("tr-use", ix))
                            .ghost()
                            .xsmall()
                            .label(tr("Usar", "Use"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.main.update(cx, |m, cx| m.select_custom_transition(id, cx)).ok();
                                cx.notify();
                            }))
                            .into_any_element()
                    })
                    .child(
                        Button::new(("tr-del", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Delete)
                            .tooltip(tr("Eliminar transición", "Delete transition"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.delete_transition(id, window, cx);
                            })),
                    )
            });
            v_flex()
                .p_1()
                .gap_0p5()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .max_h(px(160.))
                .overflow_y_scrollbar()
                .children(rows)
                .into_any_element()
        };

        let editor = selected_item.map(|item| {
            let kind = item.kind;
            let view = cx.entity().downgrade();
            let kind_options: Vec<(&'static str, TransitionKind)> =
                TransitionKind::CUSTOM_KINDS.iter().map(|&k| (k.label(), k)).collect();
            let kind_picker = picker("tr-kind", kind_options, kind, move |next_kind, window, cx| {
                view.update(cx, |this, cx| {
                    this.edit_selected(cx, |t| {
                        t.kind = next_kind;
                        if next_kind == TransitionKind::Stinger && t.stinger.is_none() {
                            t.stinger = Some(StingerConfig::default());
                        }
                    });
                    if let Some(updated) = this.current(cx) {
                        this.load_inputs(Some(&updated), window, cx);
                    }
                })
                .ok();
            });

            let stinger_section = (kind == TransitionKind::Stinger).then(|| {
                let stinger = item.stinger.clone().unwrap_or_default();
                let path_trimmed = stinger.path.trim();
                let missing = !path_trimmed.is_empty() && !std::path::Path::new(path_trimmed).is_file();
                let probe = self
                    .probed
                    .as_ref()
                    .filter(|(p, _)| p == path_trimmed)
                    .and_then(|(_, res)| res.as_ref());
                let duration_ms = probe.and_then(|p| p.duration_ms);
                let suggested_cut_ms =
                    probe.and_then(|p| p.suggested_cut_ms.or_else(|| p.duration_ms.map(|d| (d / 2).max(50))));
                let opaque_warning = probe.is_some_and(|p| !p.has_alpha);
                let probe_summary = probe.map(|p| {
                    let dur = p
                        .duration_ms
                        .map(|ms| format!(" · {:.2} s", ms as f64 / 1000.0))
                        .unwrap_or_default();
                    let alpha = if p.has_alpha {
                        tr(" · Con alfa", " · With alpha")
                    } else {
                        tr(" · Sin alfa (opaco)", " · No alpha (opaque)")
                    };
                    let audio = if p.has_audio {
                        tr(" · Con audio", " · With audio")
                    } else {
                        tr(" · Sin audio", " · No audio")
                    };
                    format!("{}×{} · {:.0} fps{dur}{alpha}{audio}", p.width, p.height, p.fps)
                });
                let v_trimmed = stinger.vertical_path.trim();
                let v_missing = !v_trimmed.is_empty() && !std::path::Path::new(v_trimmed).is_file();
                let alpha_tip = if cfg!(target_os = "macos") {
                    tr(
                        "Usa un vídeo con canal alfa (MOV ProRes 4444 o HEVC con alfa).",
                        "Use a video with an alpha channel (MOV ProRes 4444 or HEVC with alpha).",
                    )
                } else {
                    tr(
                        "Usa un vídeo con canal alfa (WebM VP8/VP9, MOV ProRes 4444 o GIF).",
                        "Use a video with an alpha channel (WebM VP8/VP9, MOV ProRes 4444 or GIF).",
                    )
                };
                let pct_hint = duration_ms.filter(|&d| d > 0).map(|d| {
                    let pct = ((stinger.transition_point_ms as f64 / d as f64) * 100.0).clamp(0.0, 100.0);
                    trf!(
                        "Momento del cambio de escena ({pct:.0} % del vídeo)",
                        "Scene switch point ({pct:.0}% of video)"
                    )
                });
                let vol = stinger.clamped_volume();
                let muted = stinger.muted;

                v_flex()
                    .gap_2p5()
                    .child(row(
                        tr("Vídeo", "Video"),
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(Input::new(&self.path)))
                                    .child(
                                        Button::new("tr-browse")
                                            .small()
                                            .outline()
                                            .label(tr("Elegir…", "Browse…"))
                                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.browse_video(false, window, cx);
                                            })),
                                    ),
                            )
                            .when(missing, |el| {
                                el.child(div().text_xs().text_color(palette::warn()).child(tr(
                                    "El archivo no existe en disco.",
                                    "File does not exist on disk.",
                                )))
                            })
                            .when_some(probe_summary, |el, info| {
                                let color = if opaque_warning { palette::warn() } else { palette::ok() };
                                el.child(div().text_xs().text_color(color).child(info))
                            })
                            .child(div().text_xs().text_color(theme.muted_foreground).child(alpha_tip)),
                        cx,
                    ))
                    .child(row(
                        tr("Vertical", "Vertical"),
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(Input::new(&self.vertical_path)))
                                    .child(
                                        Button::new("tr-browse-vert")
                                            .small()
                                            .outline()
                                            .label(tr("Elegir…", "Browse…"))
                                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.browse_video(true, window, cx);
                                            })),
                                    )
                                    .when(!v_trimmed.is_empty(), |el| {
                                        el.child(
                                            Button::new("tr-clear-vert")
                                                .small()
                                                .ghost()
                                                .icon(IconName::Close)
                                                .tooltip(tr("Usar el vídeo horizontal", "Use horizontal video"))
                                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                    this.loading = true;
                                                    this.vertical_path.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                                    this.loading = false;
                                                    this.edit_selected(cx, |t| {
                                                        t.stinger.get_or_insert_with(StingerConfig::default).vertical_path.clear();
                                                    });
                                                })),
                                        )
                                    }),
                            )
                            .when(v_missing, |el| {
                                el.child(div().text_xs().text_color(palette::warn()).child(tr(
                                    "El archivo vertical no existe en disco.",
                                    "Vertical file does not exist on disk.",
                                )))
                            }),
                        cx,
                    ))
                    .child(row(
                        tr("Punto (ms)", "Point (ms)"),
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().w(px(120.)).child(Input::new(&self.point_ms)))
                                    .when_some(suggested_cut_ms, |el, cut| {
                                        el.child(
                                            Button::new("tr-midpoint")
                                                .small()
                                                .outline()
                                                .label(trf!("Auto ({cut} ms)", "Auto ({cut} ms)"))
                                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                    this.loading = true;
                                                    this.point_ms.update(cx, |s, cx| s.set_value(cut.to_string(), window, cx));
                                                    this.loading = false;
                                                    this.edit_selected(cx, |t| {
                                                        t.stinger
                                                            .get_or_insert_with(StingerConfig::default)
                                                            .transition_point_ms = cut;
                                                    });
                                                })),
                                        )
                                    }),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                pct_hint.unwrap_or_else(|| {
                                    tr(
                                        "Milisegundos desde el inicio del vídeo en que cambia a la nueva escena.",
                                        "Milliseconds from video start when switching to the incoming scene.",
                                    )
                                    .to_string()
                                }),
                            )),
                        cx,
                    ))
                    .child(row(
                        tr("Audio", "Audio"),
                        v_flex()
                            .gap_2()
                            .child(
                                Switch::new("tr-stinger-mute")
                                    .small()
                                    .label(tr("Silenciar audio del vídeo", "Mute video audio"))
                                    .checked(muted)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.edit_selected(cx, |t| {
                                            t.stinger.get_or_insert_with(StingerConfig::default).muted = on;
                                        });
                                    })),
                            )
                            .when(!muted, |el| {
                                el.child(
                                    h_flex()
                                        .gap_3()
                                        .child(div().flex_1().child(Slider::new(&self.volume)))
                                        .child(div().w(px(40.)).text_xs().child(format!("{:.0} %", vol * 100.0))),
                                )
                            }),
                        cx,
                    ))
            });

            let duration_section = matches!(kind, TransitionKind::Fade | TransitionKind::FadeToBlack).then(|| {
                row(
                    tr("Duración (ms)", "Duration (ms)"),
                    h_flex()
                        .gap_2()
                        .child(div().w(px(120.)).child(Input::new(&self.duration_ms)))
                        .child(div().text_xs().text_color(theme.muted_foreground).child("50–5000 ms")),
                    cx,
                )
            });

            v_flex()
                .p_3()
                .gap_2p5()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .child(row(tr("Nombre", "Name"), Input::new(&self.name), cx))
                .child(row(tr("Tipo", "Type"), kind_picker, cx))
                .when_some(stinger_section, |el, s| el.child(s))
                .when_some(duration_section, |el, d| el.child(d))
        });

        // Sección «Transición por escena»: permite asignar cualquier transición a cada escena.
        let scene_rows = scenes.iter().enumerate().map(|(ix, scene)| {
            let sid = scene.id;
            let current_tr = scene.transition.clone();
            let current_label = match &current_tr {
                None => tr("Global (predeterminada)", "Global (default)").to_string(),
                Some(SceneTransition::Builtin { kind: TransitionKind::Cut, .. }) => {
                    TransitionKind::Cut.label().to_string()
                }
                Some(SceneTransition::Builtin { kind, duration_ms }) => format!("{} ({duration_ms} ms)", kind.label()),
                Some(SceneTransition::Custom(id)) => transitions
                    .iter()
                    .find(|t| t.id == *id)
                    .map_or_else(|| tr("Global (predeterminada)", "Global (default)").to_string(), |t| t.name.clone()),
            };
            let custom_list = transitions.clone();
            let weak_main = self.main.clone();
            let view = cx.entity().downgrade();
            let dropdown = Button::new(("scene-tr-pick", ix))
                .outline()
                .small()
                .label(current_label)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    let wm = weak_main.clone();
                    let vw = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr("Global (predeterminada)", "Global (default)"))
                            .checked(current_tr.is_none())
                            .on_click(move |_, _, cx| {
                                wm.update(cx, |m, cx| m.set_scene_transition(sid, None, cx)).ok();
                                vw.update(cx, |_, cx| cx.notify()).ok();
                            }),
                    );
                    menu = menu.separator();
                    for kind in TransitionKind::ALL {
                        let wm = weak_main.clone();
                        let vw = view.clone();
                        let dur = if kind == TransitionKind::Cut { 0 } else { default_dur };
                        let checked =
                            matches!(current_tr, Some(SceneTransition::Builtin { kind: k, .. }) if k == kind);
                        let label = if kind == TransitionKind::Cut {
                            kind.label().to_string()
                        } else {
                            format!("{} ({dur} ms)", kind.label())
                        };
                        menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                            wm.update(cx, |m, cx| {
                                m.set_scene_transition(sid, Some(SceneTransition::Builtin { kind, duration_ms: dur }), cx)
                            })
                            .ok();
                            vw.update(cx, |_, cx| cx.notify()).ok();
                        }));
                    }
                    if !custom_list.is_empty() {
                        menu = menu.separator().label(tr("Personalizadas", "Custom"));
                        for custom in &custom_list {
                            let wm = weak_main.clone();
                            let vw = view.clone();
                            let tid = custom.id;
                            let checked = current_tr == Some(SceneTransition::Custom(tid));
                            menu = menu.item(PopupMenuItem::new(custom.name.clone()).checked(checked).on_click(
                                move |_, _, cx| {
                                    wm.update(cx, |m, cx| {
                                        m.set_scene_transition(sid, Some(SceneTransition::Custom(tid)), cx)
                                    })
                                    .ok();
                                    vw.update(cx, |_, cx| cx.notify()).ok();
                                },
                            ));
                        }
                    }
                    menu
                });
            h_flex()
                .gap_3()
                .justify_between()
                .child(div().flex_1().min_w_0().truncate().text_sm().child(scene.name.clone()))
                .child(dropdown)
        });

        let scenes_section = v_flex()
            .gap_2()
            .pt_1()
            .child(
                div()
                    .text_xs()
                    .font_bold()
                    .text_color(theme.muted_foreground)
                    .child(tr("TRANSICIÓN POR ESCENA (AL ENTRAR)", "PER-SCENE TRANSITION (ON ENTER)")),
            )
            .child(
                v_flex()
                    .p_2p5()
                    .gap_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .children(scene_rows),
            );

        v_flex()
            .gap_3()
            .child(header)
            .child(list)
            .when_some(editor, |el, e| el.child(e))
            .child(scenes_section)
    }
}

pub fn manage_transitions(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let main = cx.entity().downgrade();
    let entity = cx.new(|cx| TransitionManager::new(m, main, window, cx));
    let body = cx.new(|_| super::measured::Measured::new(entity));
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(tr("Transiciones personalizadas", "Custom transitions"))
            .w(px(600.))
            .child(div().max_h(px(560.)).overflow_y_scrollbar().child(super::measured::Measured::element(&body, cx)))
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Hecho", "Done")))))
    });
}

/// Acceso directo en 1 clic: elige un vídeo renderizado (`.webm`, `.mov`, …),
/// autodetecta el punto de cambio de escena y lo activa como transición Stinger.
pub fn quick_add_stinger(window: &mut Window, cx: &mut Context<MainView>) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr("Añadir transición Stinger (vídeo)", "Add Stinger transition (video)").into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = paths.await else { return };
        let Some(chosen) = paths.into_iter().next() else { return };
        if !is_supported_video(&chosen) {
            let _ = this.update_in(cx, |_, window, cx| {
                window.push_notification(
                    Notification::warning(unsupported_video_message())
                        .title(tr("Formato de vídeo no compatible", "Unsupported video format")),
                    cx,
                );
            });
            return;
        }
        let path_str = chosen.to_string_lossy().to_string();
        let name = chosen
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Stinger".into());
        let probe_path = path_str.clone();
        let probe = cx.background_spawn(async move { crate::engine::media::probe_video(&probe_path) }).await;
        let cut_ms = probe
            .as_ref()
            .and_then(|p| p.suggested_cut_ms.or_else(|| p.duration_ms.map(|d| (d / 2).max(50))))
            .unwrap_or(500);
        let opaque = probe.as_ref().is_some_and(|p| !p.has_alpha);

        let _ = this.update_in(cx, |m, window, cx| {
            let custom = CustomTransition::new_stinger(name.clone(), path_str, cut_ms);
            let id = custom.id;
            m.upsert_custom_transition(custom, cx);
            m.select_custom_transition(id, cx);
            let msg = if opaque {
                trf!(
                    "«{name}» activado (cambio en {cut_ms} ms). Aviso: este archivo no tiene canal alfa (es opaco).",
                    "“{name}” active (switch at {cut_ms} ms). Note: this file has no alpha channel (opaque)."
                )
            } else {
                trf!(
                    "Stinger «{name}» activado · cambio automático en {cut_ms} ms.",
                    "Stinger “{name}” active · auto switch at {cut_ms} ms."
                )
            };
            let note = if opaque { Notification::warning(msg) } else { Notification::info(msg) };
            window.push_notification(note, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{DisplayInfo, HashMap, label_screens};

    fn display(id: u32, width: u32, height: u32) -> DisplayInfo {
        DisplayInfo { id, uuid: String::new(), width, height }
    }

    #[test]
    fn screens_take_macos_names_and_number_duplicates() {
        let displays = [display(34, 1024, 600), display(4, 1920, 1080), display(5, 1920, 1080), display(9, 800, 600)];
        let names = HashMap::from([(34, "Elgato Prompter".to_string()), (4, "DELL P2419H".into()), (5, "DELL P2419H".into())]);
        let screens = label_screens(&displays, &names, 4);
        let titles: Vec<&str> = screens.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Elgato Prompter", "DELL P2419H (1)", "DELL P2419H (2)", "Pantalla 4"]);
        assert_eq!(screens[1].detail, "1920×1080 puntos · principal");
        assert_eq!(screens[0].detail, "1024×600 puntos");
    }
}
