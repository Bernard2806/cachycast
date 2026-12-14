//! Ventana de ajustes: destinos de emisión, codificador, vídeo, audio y grabación.

use super::main_view::{MainView, on};
use super::twitch::lucide;
use super::{AppIcon, palette};
use crate::i18n::tr;
use crate::config::{
    AUDIO_BITRATES, Canvas, Destination, EncoderKind, FRAME_RATES, H264Profile, MouseAction, Platform, RESOLUTIONS,
    RateControl,
    RecordCodec, RecordQuality, VERTICAL_RESOLUTIONS, YouTubeClient,
};
use crate::engine::devices::{self, DeviceInfo};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct DestInputs {
    id: u64,
    name: Entity<InputState>,
    server: Entity<InputState>,
    key: Entity<InputState>,
}

pub struct SettingsView {
    main: Entity<MainView>,
    tab: usize,
    /// Destino desplegado en Emisión (sólo uno a la vez).
    expanded: Option<u64>,
    dests: Vec<DestInputs>,
    bitrate: Entity<InputState>,
    vertical_bitrate: Entity<InputState>,
    record_dir: Entity<InputState>,
    /// Nombre para guardar un grupo de destinos (p. ej. «CODES», «Personal»).
    group_name: Entity<InputState>,
    /// Cliente OAuth de YouTube: Client ID y secreto.
    youtube_client: [Entity<InputState>; 2],
    /// Idioma de los textos de ejemplo de los campos (se puede cambiar con Ajustes abierto).
    english: bool,
    _subs: Vec<Subscription>,
}

pub fn open(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    open_tab(m, 0, window, cx);
}

pub fn open_tab(m: &mut MainView, tab: usize, window: &mut Window, cx: &mut Context<MainView>) {
    open_with(m, tab, None, window, cx);
}

/// Abre Ajustes → Emisión con el destino `id` desplegado (para ponerle la clave).
pub fn open_destination(m: &mut MainView, id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    open_with(m, 0, Some(id), window, cx);
}

fn open_with(m: &mut MainView, tab: usize, expanded: Option<u64>, window: &mut Window, cx: &mut Context<MainView>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main = cx.entity();
    let config = m.config.clone();
    let twitch = m.twitch.clone();
    let youtube = m.youtube.clone();
    let live = m.live_signal.clone();
    let view = cx.new(|cx| {
        let mut view = SettingsView::new(main, twitch, youtube, live, &config, window, cx);
        view.tab = tab.min(SECTIONS - 1);
        view.expanded = expanded;
        view
    });
    // La capa del diálogo se reconstruye con cada frame de la ventana (el preview
    // pinta 30-60 por segundo): barra lateral y cuerpo van cacheados y sólo se rehacen al cambiar.
    let nav = cx.new(|cx| SettingsNav { _sub: cx.observe(&view, |_, _, cx| cx.notify()), view: view.clone() });
    window.open_dialog(cx, move |dialog, window, _| {
        // Alto fijo (lo que no cabe se desplaza): al cambiar de sección el diálogo no salta.
        let height = (window.viewport_size().height - px(80.)).min(px(DIALOG_HEIGHT)).max(px(360.));
        dialog.w(px(DIALOG_WIDTH)).p_0().child(
            h_flex()
                .h(height)
                .child(AnyView::from(nav.clone()).cached(StyleRefinement::default().flex_none().w(px(NAV_WIDTH)).h_full()))
                .child(AnyView::from(view.clone()).cached(StyleRefinement::default().flex_1().min_w_0().h_full())),
        )
    });
}

const SECTIONS: usize = 6;
const DIALOG_WIDTH: f32 = 880.;
const DIALOG_HEIGHT: f32 = 640.;
const NAV_WIDTH: f32 = 208.;

/// Secciones de Ajustes, en el idioma actual y en el orden de la barra lateral
/// (`open_tab` recibe su índice).
fn tabs() -> [&'static str; SECTIONS] {
    [
        tr("Emisión", "Stream"),
        tr("Salida", "Output"),
        tr("Vídeo", "Video"),
        tr("Audio", "Audio"),
        tr("Grabación", "Recording"),
        tr("General", "General"),
    ]
}

/// Lo que se ajusta en cada sección, bajo su título.
fn section_lead(ix: usize) -> &'static str {
    match ix {
        0 => tr("Adónde va el directo y con qué clave.", "Where your stream goes, and with which key."),
        1 => tr("Cómo se codifican el vídeo y el audio de la emisión.", "How the stream's video and audio are encoded."),
        2 => tr("Resolución, fotogramas y lienzo vertical.", "Resolution, frame rate and the vertical canvas."),
        3 => tr("Micrófono y sonido del Mac.", "Microphone and Mac sound."),
        4 => tr("Dónde y con qué calidad se guardan las grabaciones.", "Where recordings go, and at what quality."),
        _ => tr("Idioma, notificaciones y botones del ratón.", "Language, notifications and mouse buttons."),
    }
}

fn section_icon(ix: usize) -> Icon {
    match ix {
        0 => AppIcon::Radio.icon(),
        1 => lucide("settings-2"),
        2 => AppIcon::Monitor.icon(),
        3 => AppIcon::Volume.icon(),
        4 => AppIcon::Record.icon(),
        _ => lucide("settings"),
    }
}

/// Barra lateral de Ajustes (cacheada aparte del cuerpo).
struct SettingsNav {
    view: Entity<SettingsView>,
    _sub: Subscription,
}

impl Render for SettingsNav {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view.read(cx);
        let selected = view.tab;
        let active = view.main.read(cx).config.destinations.iter().filter(|d| d.enabled).count();
        let theme = cx.theme();
        // El diálogo tiene las esquinas redondeadas y un borde de 1 px: el fondo las sigue.
        let radius = theme.radius_lg - px(1.);
        v_flex()
            .size_full()
            .px_3()
            .pt_5()
            .pb_4()
            .gap_0p5()
            .bg(theme.title_bar)
            .border_r_1()
            .border_color(theme.border)
            .rounded_tl(radius)
            .rounded_bl(radius)
            .child(div().px_2().pb_4().text_lg().font_semibold().child(tr("Ajustes", "Settings")))
            .children((0..SECTIONS).map(|ix| {
                let on = ix == selected;
                let view = self.view.clone();
                h_flex()
                    .id(("settings-section", ix))
                    .debug_selector(move || format!("settings-section-{ix}"))
                    .h(px(34.))
                    .px_2p5()
                    .gap_2p5()
                    .rounded(theme.radius)
                    .text_sm()
                    .cursor_pointer()
                    .map(|el| {
                        if on {
                            el.bg(palette::row_selected()).text_color(theme.foreground).font_medium()
                        } else {
                            el.text_color(theme.muted_foreground).hover(|s| s.bg(palette::row_hover()).text_color(theme.foreground))
                        }
                    })
                    .child(section_icon(ix).size(px(16.)).text_color(if on { palette::accent() } else { theme.muted_foreground }))
                    .child(div().flex_1().child(tabs()[ix]))
                    // Destinos activos: se ve de un vistazo adónde saldría el directo.
                    .when(ix == 0 && active > 0, |el| {
                        el.child(
                            div()
                                .px_1p5()
                                .rounded_full()
                                .bg(palette::ok().opacity(0.14))
                                .text_xs()
                                .font_medium()
                                .text_color(palette::ok())
                                .child(active.to_string()),
                        )
                    })
                    .on_click(move |_, _, cx| view.update(cx, |this, cx| this.set_tab(ix, cx)))
            }))
            .child(div().flex_1())
            .child(div().px_2().text_xs().text_color(theme.muted_foreground).child(concat!("CachyCast ", env!("CARGO_PKG_VERSION"))))
    }
}

impl SettingsView {
    fn new(
        main: Entity<MainView>,
        twitch: Entity<super::twitch::Twitch>,
        youtube: Entity<super::youtube::YouTube>,
        live: Entity<super::main_view::Ticker>,
        config: &crate::config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subs = vec![
            // Al conectar Twitch la clave cambia fuera de este formulario: se refleja aquí.
            cx.observe_in(&main, window, |this: &mut Self, main, window, cx| {
                this.sync_dest_inputs(&main, window, cx);
                this.sync_placeholders(window, cx);
                cx.notify();
            }),
            cx.observe(&twitch, |_, _, cx| cx.notify()),
            cx.observe(&youtube, |_, _, cx| cx.notify()),
            // Estado de Enhanced Broadcasting durante el directo.
            cx.observe(&live, |_, _, cx| cx.notify()),
            // Al cerrar Ajustes deja de esperar el botón del ratón que se iba a asignar.
            cx.on_release(|this: &mut Self, cx| {
                this.main.update(cx, |m, cx| {
                    if m.mouse_learning {
                        m.learn_mouse_button(false, cx);
                    }
                })
            }),
        ];
        let bitrate = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.output.video_bitrate_kbps.to_string()).placeholder("6000")
        });
        subs.push(cx.subscribe(&bitrate, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            if let Ok(kbps) = state.read(cx).value().trim().parse::<u32>() {
                if (200..=100_000).contains(&kbps) {
                    this.main.update(cx, |m, cx| {
                        m.config.output.video_bitrate_kbps = kbps;
                        m.settings_changed(cx);
                    });
                }
            }
        }));
        let vertical_bitrate = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.vertical.bitrate_kbps.to_string()).placeholder("6000")
        });
        subs.push(cx.subscribe(&vertical_bitrate, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            if let Ok(kbps) = state.read(cx).value().trim().parse::<u32>()
                && (200..=100_000).contains(&kbps)
            {
                this.main.update(cx, |m, cx| {
                    m.config.vertical.bitrate_kbps = kbps;
                    m.settings_changed(cx);
                });
            }
        }));
        let record_dir = cx.new(|cx| InputState::new(window, cx).default_value(config.output.record_dir.clone()));
        let group_name = cx.new(|cx| InputState::new(window, cx).placeholder(group_name_placeholder()));
        subs.push(cx.subscribe_in(&group_name, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.save_group(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        }));
        subs.push(cx.subscribe(&record_dir, |this: &mut Self, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let dir = state.read(cx).value().trim().to_string();
                if !dir.is_empty() {
                    this.main.update(cx, |m, cx| {
                        m.config.output.record_dir = dir;
                        m.settings_changed(cx);
                    });
                }
            }
        }));
        let saved = &config.youtube_client;
        let set_id: fn(&mut YouTubeClient, String) = |c, v| c.id = v;
        let set_secret: fn(&mut YouTubeClient, String) = |c, v| c.secret = v;
        let [id_placeholder, secret_placeholder] = youtube_client_placeholders();
        let youtube_client = [
            (&saved.id, id_placeholder, false, set_id),
            (&saved.secret, secret_placeholder, true, set_secret),
        ]
        .map(|(value, placeholder, masked, set)| {
            let state =
                cx.new(|cx| InputState::new(window, cx).default_value(value.clone()).placeholder(placeholder).masked(masked));
            subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let value = state.read(cx).value().trim().to_string();
                    this.main.update(cx, |m, cx| {
                        set(&mut m.config.youtube_client, value);
                        m.settings_changed(cx);
                    });
                }
            }));
            state
        });
        let mut this = Self {
            main,
            tab: 0,
            expanded: None,
            dests: Vec::new(),
            bitrate,
            vertical_bitrate,
            record_dir,
            group_name,
            youtube_client,
            english: crate::i18n::is_english(),
            _subs: subs,
        };
        for dest in &config.destinations {
            this.add_dest_inputs(dest, window, cx);
        }
        this
    }

    fn add_dest_inputs(&mut self, dest: &Destination, window: &mut Window, cx: &mut Context<Self>) {
        let id = dest.id;
        let mut field = |value: &str,
                         placeholder: &'static str,
                         masked: bool,
                         set: fn(&mut Destination, String),
                         cx: &mut Context<Self>| {
            let state = cx.new(|cx| {
                InputState::new(window, cx).default_value(value.to_string()).placeholder(placeholder).masked(masked)
            });
            self._subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let value = state.read(cx).value().trim().to_string();
                this.main.update(cx, |m, cx| {
                    if let Some(dest) = m.config.destinations.iter_mut().find(|d| d.id == id) {
                        set(dest, value);
                        // Un destino sin clave o servidor no puede quedar activo.
                        if !dest.is_configured() {
                            dest.enabled = false;
                        }
                        m.settings_changed(cx);
                    }
                });
            }));
            state
        };
        let [name_placeholder, server_placeholder, key_placeholder] = dest_placeholders();
        let name = field(&dest.name, name_placeholder, false, |d, v| d.name = if v.is_empty() { d.platform.label().into() } else { v }, cx);
        let server = field(&dest.server, server_placeholder, false, |d, v| d.server = v, cx);
        let key = field(&dest.key, key_placeholder, true, |d, v| d.key = v, cx);
        self.dests.push(DestInputs { id, name, server, key });
    }

    /// Pone en el idioma actual los textos de ejemplo de los campos.
    fn sync_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let english = crate::i18n::is_english();
        if english == self.english {
            return;
        }
        self.english = english;
        let mut set = |input: &Entity<InputState>, text: &'static str| {
            input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        };
        for dest in &self.dests {
            for (input, text) in [&dest.name, &dest.server, &dest.key].into_iter().zip(dest_placeholders()) {
                set(input, text);
            }
        }
        for (input, text) in self.youtube_client.iter().zip(youtube_client_placeholders()) {
            set(input, text);
        }
        set(&self.group_name, group_name_placeholder());
    }

    /// Crea los campos de destinos nuevos y actualiza las claves o servidores cambiados desde fuera.
    fn sync_dest_inputs(&mut self, main: &Entity<MainView>, window: &mut Window, cx: &mut Context<Self>) {
        // Se llama con cada cambio de la app: sólo se copia lo que hay que tocar.
        let (mut missing, mut updates) = (Vec::new(), Vec::new());
        for dest in &main.read(cx).config.destinations {
            match self.dests.iter().find(|d| d.id == dest.id) {
                None => missing.push(dest.clone()),
                Some(inputs) => {
                    if inputs.server.read(cx).value().trim() != dest.server {
                        updates.push((inputs.server.clone(), dest.server.clone()));
                    }
                    if inputs.key.read(cx).value().trim() != dest.key {
                        updates.push((inputs.key.clone(), dest.key.clone()));
                    }
                }
            }
        }
        for dest in &missing {
            self.add_dest_inputs(dest, window, cx);
        }
        for (input, value) in updates {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    fn set_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    /// Despliega el destino `id` o, si ya lo estaba, lo pliega.
    fn toggle_dest(&mut self, id: u64, cx: &mut Context<Self>) {
        self.expanded = if self.expanded == Some(id) { None } else { Some(id) };
        cx.notify();
    }

    fn add_channel(&mut self, platform: Platform, window: &mut Window, cx: &mut Context<Self>) {
        let dest = self.main.update(cx, |m, cx| {
            let dest = m.config.add_destination(platform);
            m.settings_changed(cx);
            dest
        });
        self.add_dest_inputs(&dest, window, cx);
        self.expanded = Some(dest.id);
    }

    fn add_vertical(&mut self, platform: Platform, window: &mut Window, cx: &mut Context<Self>) {
        let dest = self.main.update(cx, |m, cx| {
            let dest = m.config.add_vertical_destination(platform);
            m.settings_changed(cx);
            dest
        });
        self.add_dest_inputs(&dest, window, cx);
        // Recién añadido: desplegado, para ponerle la clave.
        self.expanded = Some(dest.id);
    }

    fn add_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dest = Destination::new(Platform::Custom);
        self.add_dest_inputs(&dest, window, cx);
        self.expanded = Some(dest.id);
        self.main.update(cx, |m, cx| {
            m.config.destinations.push(dest);
            m.settings_changed(cx);
        });
    }

    fn remove_dest(&mut self, id: u64, cx: &mut Context<Self>) {
        self.dests.retain(|d| d.id != id);
        self.main.update(cx, |m, cx| {
            m.config.destinations.retain(|d| d.id != id);
            m.config.prune_destination_from_groups(id);
            m.settings_changed(cx);
        });
    }

    fn save_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.group_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.main.update(cx, |m, cx| {
            if m.config.save_current_as_group(&name).is_some() {
                m.settings_changed(cx);
            }
        });
        self.group_name.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn update_group(&mut self, id: u64, cx: &mut Context<Self>) {
        self.main.update(cx, |m, cx| {
            if m.config.update_group_from_current(id) {
                m.settings_changed(cx);
            }
        });
        cx.notify();
    }

    fn remove_group(&mut self, id: u64, cx: &mut Context<Self>) {
        self.main.update(cx, |m, cx| {
            if m.config.remove_destination_group(id) {
                m.settings_changed(cx);
            }
        });
        cx.notify();
    }
}

/// Texto de ejemplo del nombre de grupo de destinos.
fn group_name_placeholder() -> &'static str {
    tr("Nombre del grupo (p. ej. CODES, Personal)", "Group name (e.g. CODES, Personal)")
}

/// Textos de ejemplo de los campos de un destino: nombre, servidor y clave.
fn dest_placeholders() -> [&'static str; 3] {
    [tr("Nombre", "Name"), tr("rtmps://servidor/app", "rtmps://server/app"), tr("Clave de emisión", "Stream key")]
}

/// Textos de ejemplo del cliente OAuth de YouTube: Client ID y secreto.
fn youtube_client_placeholders() -> [&'static str; 2] {
    ["Client ID (….apps.googleusercontent.com)", tr("Secreto del cliente", "Client secret")]
}

/// Opciones del selector de micrófono: el predeterminado del sistema (con el
/// nombre del que es ahora), los conectados y, si el elegido no está conectado,
/// ese mismo marcado como tal para que se vea cuál era.
pub fn mic_choices(
    mics: &[DeviceInfo],
    default: Option<&DeviceInfo>,
    current: &Option<String>,
) -> Vec<(String, Option<String>)> {
    let default = match default {
        Some(d) => trf!("Predeterminado del sistema ({})", "System default ({})", d.name),
        None => tr("Predeterminado del sistema", "System default").into(),
    };
    let mut out = vec![(default, None)];
    out.extend(mics.iter().map(|d| (d.name.clone(), Some(d.id.clone()))));
    if !out.iter().any(|(_, id)| id == current) {
        let name = current
            .as_deref()
            .and_then(devices::name_from_unique_id)
            .unwrap_or_else(|| tr("Micrófono", "Microphone").into());
        out.push((trf!("{name} (no conectado)", "{name} (not connected)"), current.clone()));
    }
    out
}

/// Selector desplegable de una opción entre varias.
fn choice<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    main: &Entity<MainView>,
    options: Vec<(String, T)>,
    current: T,
    disabled: bool,
    apply: fn(&mut MainView, T, &mut Context<MainView>),
) -> AnyElement {
    let label = options.iter().find(|(_, v)| *v == current).map(|(l, _)| l.clone()).unwrap_or_else(|| "—".into());
    let button = Button::new(id).outline().small().label(label).dropdown_caret(true);
    if disabled {
        return button.disabled(true).into_any_element();
    }
    let weak = main.downgrade();
    button
        .dropdown_menu(move |mut menu, _, _| {
            for (label, value) in options.iter().cloned() {
                let weak = weak.clone();
                let checked = value == current;
                menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                    weak.update(cx, |m, cx| apply(m, value.clone(), cx)).ok();
                }));
            }
            menu
        })
        .into_any_element()
}

/// Título de un grupo de ajustes, en mayúsculas sobre su tarjeta.
fn group_title(title: &'static str, cx: &App) -> Div {
    div().px_1().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(title.to_uppercase())
}

/// Tarjeta con una fila por ajuste, separadas por una línea.
fn card(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex().rounded(theme.radius_lg).border_1().border_color(theme.border).bg(palette::panel()).children(
        rows.into_iter()
            .enumerate()
            .map(|(i, row)| div().when(i > 0, |el| el.border_t_1().border_color(theme.border)).child(row)),
    )
}

/// Grupo de ajustes: su título y la tarjeta con sus filas.
fn group(title: &'static str, rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    v_flex().gap_2().child(group_title(title, cx)).child(card(rows, cx))
}

/// Fila de un ajuste: el nombre y su explicación a la izquierda, el control a la derecha.
fn row(label: impl Into<SharedString>, hint: Option<&'static str>, control: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .gap_6()
        .px_4()
        .py_3()
        .min_h(px(52.))
        .child(row_label(label, hint, cx).flex_1())
        .child(h_flex().flex_none().max_w(px(340.)).justify_end().child(control))
        .into_any_element()
}

/// Fila de un ajuste con un control ancho (una ruta, por ejemplo): va debajo del nombre.
fn row_stacked(label: impl Into<SharedString>, hint: Option<&'static str>, control: impl IntoElement, cx: &App) -> AnyElement {
    v_flex().gap_2p5().px_4().py_3().child(row_label(label, hint, cx)).child(control).into_any_element()
}

fn row_label(label: impl Into<SharedString>, hint: Option<&'static str>, cx: &App) -> Div {
    v_flex()
        .min_w_0()
        .gap_0p5()
        .child(div().text_sm().child(label.into()))
        .when_some(hint, |el, hint| el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(hint)))
}

/// Campo con su nombre encima, dentro de un destino desplegado.
fn labeled(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .gap_1p5()
        .child(div().text_xs().font_medium().text_color(cx.theme().muted_foreground).child(label))
        .child(control)
}

/// Nota bajo un grupo.
fn footnote(text: impl Into<SharedString>, cx: &App) -> Div {
    div().px_1().text_xs().text_color(cx.theme().muted_foreground).child(text.into())
}

/// Estado de un destino: listo, le falta la clave o está sin configurar.
fn dest_status(dest: &Destination, cx: &App) -> (&'static str, Hsla) {
    if dest.is_configured() {
        (tr("Listo", "Ready"), palette::ok())
    } else if dest.server.trim().is_empty() {
        (tr("Sin configurar", "Not set up"), cx.theme().muted_foreground)
    } else {
        (tr("Falta la clave", "Missing key"), palette::warn())
    }
}

/// Etiqueta pequeña de una opción activa en un destino (modo prueba, Enhanced Broadcasting).
fn tag(text: &'static str, color: Hsla) -> Div {
    div().px_1p5().py_0p5().rounded(px(4.)).bg(color.opacity(0.14)).text_xs().font_medium().text_color(color).child(text)
}

/// Lienzo que recibe un destino, con su icono.
fn canvas_chip(canvas: Canvas, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let icon = match canvas {
        Canvas::Main => AppIcon::Monitor.icon(),
        Canvas::Vertical => AppIcon::Smartphone.icon(),
    };
    h_flex()
        .flex_none()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded(px(4.))
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(muted)
        .child(icon.size(px(12.)).text_color(muted))
        .child(canvas.label())
}

#[derive(Clone, Copy)]
enum TwitchOption {
    Enhanced,
    DualFormat,
    TestMode,
}

/// Cambia una opción de Twitch del destino `id`.
fn set_twitch(main: &Entity<MainView>, id: u64, option: TwitchOption) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    on(main, move |m: &mut MainView, on: &bool, _, cx| {
        if let Some(d) = m.config.destinations.iter_mut().find(|d| d.id == id) {
            match option {
                TwitchOption::Enhanced => d.enhanced = *on,
                TwitchOption::DualFormat => d.enhanced_vertical = *on,
                TwitchOption::TestMode => d.bandwidth_test = *on,
            }
            m.settings_changed(cx);
        }
    })
}

/// Opciones propias de Twitch: Enhanced Broadcasting (con Dual Format y su
/// estado en directo) y el modo prueba.
fn twitch_block(ix: usize, dest: &Destination, main: &Entity<MainView>, m: &MainView, cx: &App) -> Div {
    use crate::engine::enhanced::EnhancedState;
    let theme = cx.theme();
    let main = main.clone();
    let id = dest.id;
    let vertical_on = m.config.vertical.enabled;
    let status = (dest.enhanced && m.stats.streaming).then(|| m.stats.enhanced.clone()).flatten().map(|state| match state {
        EnhancedState::Preparing => {
            (tr("Pidiendo las calidades a Twitch…", "Requesting qualities from Twitch…").to_string(), theme.muted_foreground)
        }
        EnhancedState::Active { summary, warning } => (
            match warning {
                Some(w) => trf!("En directo: {summary}. Aviso de Twitch: {w}", "Live: {summary}. Twitch warning: {w}"),
                None => trf!("En directo: {summary}", "Live: {summary}"),
            },
            palette::ok(),
        ),
        EnhancedState::Fallback(reason) => (
            trf!(
                "No disponible ({reason}). Twitch recibe la emisión normal.",
                "Unavailable ({reason}). Twitch gets the regular stream."
            ),
            palette::warn(),
        ),
    });
    let hint = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
    v_flex()
        .gap_1p5()
        .pt_1()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().text_sm().child("Enhanced Broadcasting"))
                .child(Switch::new(("enhanced", ix)).small().checked(dest.enhanced).on_change(set_twitch(&main, id, TwitchOption::Enhanced))),
        )
        .child(hint(tr(
            "CachyCast codifica aquí las calidades que pide Twitch y las envía juntas: \
             tus espectadores eligen calidad sin depender de la transcodificación de Twitch.",
            "CachyCast encodes the qualities Twitch asks for here and sends them \
             together: your viewers pick a quality without relying on Twitch transcoding.",
        )))
        .when(dest.enhanced, |el| {
            el.child(
                h_flex()
                    .gap_2()
                    .pt_1()
                    .child(div().flex_1().text_sm().child(tr("Dual Format: también en vertical", "Dual Format: vertical too")))
                    .child(
                        Switch::new(("enhanced-vertical", ix))
                            .small()
                            .checked(dest.enhanced_vertical && vertical_on)
                            .disabled(!vertical_on)
                            .on_change(set_twitch(&main, id, TwitchOption::DualFormat)),
                    ),
            )
            .child(hint(if vertical_on {
                tr(
                    "Envía también el lienzo vertical: Twitch lo muestra a quien ve el directo en el móvil.",
                    "Also sends the vertical canvas: Twitch shows it to viewers watching on mobile.",
                )
            } else {
                tr(
                    "Activa el lienzo vertical en Ajustes → Vídeo para enviarlo también.",
                    "Turn on the vertical canvas in Settings → Video to send it too.",
                )
            }))
        })
        .when(dest.enhanced && vertical_on && dest.canvas == Canvas::Vertical, |el| {
            el.child(hint(tr(
                "Sólo funciona con Twitch en el lienzo principal; en el vertical emite como siempre.",
                "Only works with Twitch on the main canvas; on the vertical one it streams as usual.",
            )))
        })
        .when(dest.enhanced && m.engine.is_streaming() && status.is_none(), |el| {
            el.child(hint(tr("Se aplicará en la próxima emisión.", "Applies from the next stream.")))
        })
        .when_some(status, |el, (text, color)| el.child(div().text_xs().text_color(color).child(text)))
        .child(
            h_flex()
                .gap_2()
                .pt_2()
                .child(div().flex_1().text_sm().child(tr("Modo prueba: no sale en directo", "Test mode: doesn't go live")))
                .child(
                    Switch::new(("twitch-test", ix))
                        .small()
                        .checked(dest.bandwidth_test)
                        .on_change(set_twitch(&main, id, TwitchOption::TestMode)),
                ),
        )
        .child(hint(tr(
            "Twitch recibe la emisión pero no la publica ni avisa a tus seguidores (bandwidthtest). \
             Sirve para probar la conexión y Enhanced Broadcasting.",
            "Twitch receives the stream but doesn't publish it or notify your followers (bandwidthtest). \
             Useful for testing the connection and Enhanced Broadcasting.",
        )))
        .when(dest.bandwidth_test, |el| {
            el.child(
                h_flex().child(
                    Button::new(("twitch-inspector", ix))
                        .xsmall()
                        .ghost()
                        .icon(IconName::ExternalLink)
                        .label(tr("Ver la prueba en Twitch Inspector", "View the test in Twitch Inspector"))
                        .on_click(|_, _, cx| cx.open_url("https://inspector.twitch.tv")),
                ),
            )
        })
}

fn notice(text: &'static str, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2p5()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(palette::warn().opacity(0.25))
        .bg(palette::warn().opacity(0.08))
        .text_color(palette::warn())
        .text_xs()
        .child(Icon::new(IconName::TriangleAlert).size(px(14.)).flex_none())
        .child(div().flex_1().child(text))
}

impl SettingsView {
    fn stream_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = self.main.clone();
        let m = main.read(cx);
        let auto_reconnect = m.config.output.auto_reconnect;
        let dests: Vec<Destination> = m.config.destinations.clone();
        let first_youtube = m.config.primary_destination(Platform::YouTube).map(|d| d.id);
        let has_youtube_vertical = dests.iter().any(|d| d.platform == Platform::YouTube && Some(d.id) != first_youtube);
        let active = dests.iter().filter(|d| d.enabled).count();
        let last = dests.len().saturating_sub(1);
        let rows: Vec<AnyElement> =
            dests.iter().enumerate().filter_map(|(ix, dest)| self.dest_row(ix, ix == 0, ix == last, dest, cx)).collect();
        let add_channel = {
            let view = cx.entity().downgrade();
            Button::new("add-channel")
                .outline()
                .small()
                .icon(IconName::Plus)
                .label(tr("Añadir canal", "Add channel"))
                .dropdown_caret(true)
                .tooltip(tr(
                    "Añade otro canal o cuenta para emitir a varias cuentas de la misma plataforma",
                    "Add another channel or account to stream to multiple channels on the same platform",
                ))
                .dropdown_menu(move |mut menu, _, _| {
                    for platform in Platform::ALL {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(platform.label()).on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| this.add_channel(platform, window, cx)).ok();
                        }));
                    }
                    menu
                })
        };
        let add_custom = Button::new("add-custom")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir RTMP personalizado", "Add custom RTMP"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_custom(window, cx)));
        let add_youtube_vertical = Button::new("add-youtube-vertical")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir YouTube vertical", "Add YouTube vertical"))
            .tooltip(tr(
                "Un segundo directo en YouTube, con otra clave, que recibe el lienzo vertical",
                "A second YouTube stream, with its own key, that gets the vertical canvas",
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_vertical(Platform::YouTube, window, cx)));
        let groups_data: Vec<_> = {
            let m = main.read(cx);
            m.config
                .destination_groups
                .iter()
                .map(|g| (g.id, g.name.clone(), g.destination_ids.len(), m.config.group_matches_current(g)))
                .collect()
        };
        let can_save_group = !self.group_name.read(cx).value().trim().is_empty();
        let save_group = Button::new("save-dest-group")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Guardar actuales", "Save current"))
            .disabled(!can_save_group)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save_group(window, cx)));
        let group_items: Vec<AnyElement> = groups_data
            .into_iter()
            .enumerate()
            .map(|(ix, (id, name, count, is_active))| {
                let main_apply = main.clone();
                let update_click = cx.listener(move |this, _: &ClickEvent, _, cx| this.update_group(id, cx));
                let remove_click = cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_group(id, cx));
                let theme = cx.theme();
                h_flex()
                    .gap_1()
                    .px_1p5()
                    .py_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if is_active { palette::accent() } else { theme.border })
                    .bg(if is_active { palette::accent().opacity(0.10) } else { theme.secondary.opacity(0.4) })
                    .child(
                        Button::new(("settings-dest-group", ix))
                            .xsmall()
                            .label(format!("{name} ({count})"))
                            .map(|b| if is_active { b.primary() } else { b.ghost() })
                            .on_click(on(&main_apply, move |m, _: &ClickEvent, window, cx| {
                                m.apply_destination_group(id, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("settings-dest-group-sync", ix))
                            .ghost()
                            .xsmall()
                            .icon(lucide("refresh-cw"))
                            .tooltip(tr(
                                "Actualizar este grupo con los destinos activos actuales",
                                "Update this group with currently active destinations",
                            ))
                            .on_click(update_click),
                    )
                    .child(
                        Button::new(("settings-dest-group-del", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(tr("Eliminar grupo", "Delete group"))
                            .on_click(remove_click),
                    )
                    .into_any_element()
            })
            .collect();
        let group_name_input = self.group_name.clone();
        let cx: &App = cx;
        let mut group_rows: Vec<AnyElement> = vec![
            h_flex()
                .gap_2()
                .px_4()
                .py_3()
                .child(div().flex_1().child(Input::new(&group_name_input).small()))
                .child(save_group)
                .into_any_element(),
        ];
        if !group_items.is_empty() {
            group_rows.push(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .children(group_items)
                    .into_any_element(),
            );
        }
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .child(group_title(tr("Grupos de destinos", "Destination groups"), cx))
                    .child(card(group_rows, cx))
                    .child(footnote(
                        tr(
                            "Activa los canales que quieras, ponle un nombre (p. ej. CODES o Personal) y guárdalo para alternar perfiles con un clic; al elegir un grupo se apagan los demás canales.",
                            "Enable the channels you want, give the group a name (e.g. CODES or Personal) and save it to switch profiles in one click; picking a group turns off all other channels.",
                        ),
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .child(group_title(tr("Destinos", "Destinations"), cx))
                            .child(div().flex_1())
                            .child(footnote(trf!("{active} de {} activos", "{active} of {} on", dests.len()), cx)),
                    )
                    .child(card(rows, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .pt_1()
                            .child(add_channel)
                            .child(add_custom)
                            .when(!has_youtube_vertical, |el| el.child(add_youtube_vertical)),
                    ),
            )
            .child(
                group(
                    tr("General", "General"),
                    [row(
                        tr("Reconexión automática", "Auto reconnect"),
                        Some(tr(
                            "Si un destino se cae, se reintenta sin detener los demás.",
                            "If a destination drops, it retries without stopping the others.",
                        )),
                        Switch::new("auto-reconnect").checked(auto_reconnect).on_change(on(&main, |m, on: &bool, _, cx| {
                            m.config.output.auto_reconnect = *on;
                            m.settings_changed(cx);
                        })),
                        cx,
                    )],
                    cx,
                )
                .child(footnote(
                    tr(
                        "Las claves se guardan sólo en este equipo (archivo con permisos 600).",
                        "Keys are stored only on this computer (file with 600 permissions).",
                    ),
                    cx,
                )),
            )
    }

    /// Fila de un destino: logo, nombre, lienzo, estado e interruptor. Al pulsarla
    /// se despliegan su cuenta, su servidor, su clave y sus opciones.
    fn dest_row(&self, ix: usize, first: bool, last: bool, dest: &Destination, cx: &mut Context<Self>) -> Option<AnyElement> {
        let inputs = self.dests.iter().find(|d| d.id == dest.id)?;
        let id = dest.id;
        let expanded = self.expanded == Some(id);
        let configured = dest.is_configured();
        let toggle = cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_dest(id, cx));
        let switch_changed = cx.listener(move |this, on: &bool, window, cx| {
            if configured {
                this.main.update(cx, |m, cx| m.set_destination_enabled(id, *on, window, cx));
            } else {
                // Sin clave no se puede activar: se despliega para ponérsela.
                this.expanded = Some(id);
                cx.notify();
            }
        });
        let remove = cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_dest(id, cx));
        let cx: &App = cx;
        let main = self.main.clone();
        let m = main.read(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let custom = dest.platform == Platform::Custom;
        // Las cuentas se vinculan al destino principal de su plataforma.
        let primary = m.config.primary_destination(dest.platform).map(|d| d.id) == Some(id);
        let linked = primary && dest.platform == Platform::Twitch;
        let linked_youtube = primary && dest.platform == Platform::YouTube;
        // Señal extra de una plataforma (p. ej. segundo canal de Twitch/Kick/YouTube): se puede borrar.
        let extra = !custom && !primary;
        // Permitir poner nombre personalizado a cualquier destino para distinguir varios canales.
        let named = true;
        let twitch_options = dest.platform == Platform::Twitch && !extra;
        // En YouTube la clave elige el directo programado: se puede cambiar siempre.
        let key_from_account = linked && m.config.twitch.is_some();
        let vertical_on = m.config.vertical.enabled;
        let twitch = m.twitch.clone();
        let youtube = m.youtube.clone();
        let account = if linked {
            twitch.read(cx).user.as_ref().map(|u| u.display_name.clone())
        } else if linked_youtube {
            youtube.read(cx).channel.as_ref().map(|c| c.title.clone())
        } else {
            None
        };
        let title = if dest.name.trim().is_empty() { dest.platform.label().to_string() } else { dest.name.clone() };
        let (status, status_color) = dest_status(dest, cx);
        // Las esquinas de la tarjeta (radio menos su borde) recortan el fondo al pasar el ratón.
        let radius = theme.radius_lg - px(1.);
        let header = h_flex()
            .id(("settings-dest", ix))
            .debug_selector(move || format!("settings-dest-{ix}"))
            .h(px(56.))
            .px_4()
            .gap_3()
            .cursor_pointer()
            .hover(|s| s.bg(palette::row_hover()))
            .when(first, |el| el.rounded_tl(radius).rounded_tr(radius))
            .when(last && !expanded, |el| el.rounded_bl(radius).rounded_br(radius))
            .on_click(toggle)
            .child(super::platform_logo_sized(dest.platform, 20., muted))
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().min_w_0().text_sm().font_medium().truncate().child(title))
                            .child(canvas_chip(dest.canvas, cx)),
                    )
                    .when_some(account, |el, name| {
                        el.child(div().text_xs().text_color(muted).truncate().child(trf!("Conectado como {name}", "Connected as {name}")))
                    }),
            )
            .child(div().flex_1())
            .when(twitch_options && dest.bandwidth_test, |el| el.child(tag(tr("Modo prueba", "Test mode"), palette::warn())))
            .when(twitch_options && dest.enhanced, |el| el.child(tag("Enhanced", palette::accent())))
            .child(
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .child(div().size(px(6.)).rounded_full().bg(status_color))
                    .child(div().text_xs().text_color(status_color).child(status)),
            )
            // El interruptor no despliega la fila.
            .child(
                div()
                    .debug_selector(move || format!("settings-dest-on-{ix}"))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Switch::new(("settings-dest-on", ix)).small().checked(dest.enabled).on_change(switch_changed)),
            )
            .child(lucide(if expanded { "chevron-down" } else { "chevron-right" }).size(px(16.)).text_color(muted));
        let details = expanded.then(|| {
            v_flex()
                .gap_3()
                // Alineado con el nombre: margen, logo y hueco de la fila.
                .pl(px(48.))
                .pr_4()
                .pt_1()
                .pb_4()
                .when(linked, |el| el.child(super::twitch::settings_block(&twitch, &main, cx)))
                .when(linked_youtube && youtube.read(cx).asks_client(), |el| {
                    let [client_id, secret] = &self.youtube_client;
                    el.child(labeled(
                        tr("Cliente OAuth de YouTube", "YouTube OAuth client"),
                        v_flex()
                            .gap_2()
                            .child(div().debug_selector(|| "youtube-client-id".into()).child(Input::new(client_id).small()))
                            .child(Input::new(secret).small().mask_toggle()),
                        cx,
                    ))
                })
                .when(linked_youtube, |el| el.child(super::youtube::settings_block(&youtube, &main, cx)))
                .when(named, |el| el.child(labeled(tr("Nombre", "Name"), Input::new(&inputs.name).small(), cx)))
                .child(labeled(tr("Servidor", "Server"), Input::new(&inputs.server).small(), cx))
                .when(!key_from_account, |el| {
                    el.child(labeled(tr("Clave de emisión", "Stream key"), Input::new(&inputs.key).small().mask_toggle(), cx))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .text_xs()
                                .text_color(muted)
                                .child(lucide("info").size(px(12.)).flex_none().text_color(muted))
                                .child(dest.platform.hint()),
                        )
                })
                .when(vertical_on, |el| {
                    let current = dest.canvas;
                    let weak = main.downgrade();
                    el.child(labeled(
                        tr("Lienzo", "Canvas"),
                        h_flex().child(
                            Button::new(("settings-dest-canvas", ix))
                                .outline()
                                .small()
                                .label(current.label())
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for canvas in Canvas::ALL {
                                        let weak = weak.clone();
                                        menu = menu.item(PopupMenuItem::new(canvas.label()).checked(canvas == current).on_click(
                                            move |_, _, cx| {
                                                weak.update(cx, |m, cx| {
                                                    if let Some(d) = m.config.destinations.iter_mut().find(|d| d.id == id) {
                                                        d.canvas = canvas;
                                                        m.settings_changed(cx);
                                                    }
                                                })
                                                .ok();
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        ),
                        cx,
                    ))
                })
                .when(dest.needs_vertical() && !vertical_on, |el| {
                    el.child(div().text_xs().text_color(muted).child(tr(
                        "Emite el lienzo vertical: al activar este destino se activa también el lienzo.",
                        "Streams the vertical canvas: turning on this destination turns on the canvas too.",
                    )))
                })
                .when(twitch_options, |el| {
                    el.child(div().pt_3().border_t_1().border_color(theme.border).child(twitch_block(ix, dest, &main, m, cx)))
                })
                .when(named, |el| {
                    el.child(
                        h_flex().justify_end().child(
                            Button::new(("settings-dest-del", ix))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .label(tr("Eliminar destino", "Remove destination"))
                                .on_click(remove),
                        ),
                    )
                })
        });
        Some(v_flex().debug_selector(move || format!("settings-dest-block-{ix}")).child(header).children(details).into_any_element())
    }

    fn output_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let out = m.config.output.clone();
        let live = m.is_live();
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .when(live, |el| {
                el.child(notice(
                    tr(
                        "Hay una emisión o grabación en curso: los cambios se aplicarán en la siguiente.",
                        "A stream or recording is in progress: changes will apply to the next one.",
                    ),
                    cx,
                ))
            })
            .child(group(
                tr("Vídeo", "Video"),
                [
                    row(
                        tr("Codificador", "Encoder"),
                        Some(tr(
                            "Hardware = mínimo uso de CPU. HEVC sólo en plataformas con Enhanced RTMP (YouTube).",
                            "Hardware = minimal CPU use. HEVC only on platforms with Enhanced RTMP (YouTube).",
                        )),
                        choice(
                            "encoder",
                            main,
                            EncoderKind::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.encoder,
                            false,
                            |m, v, cx| {
                                m.config.output.encoder = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Control de bitrate", "Rate control"),
                        Some(tr("CBR es lo que piden las plataformas de directo.", "CBR is what streaming platforms ask for.")),
                        choice(
                            "rate-control",
                            main,
                            RateControl::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.rate_control,
                            false,
                            |m, v, cx| {
                                m.config.output.rate_control = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Bitrate (kbps)", "Bitrate (kbps)"),
                        Some("1080p30: 4500–6000 · 1080p60: 6000–9000 · 720p30: 2500–4000"),
                        Input::new(&self.bitrate).small().w(px(120.)),
                        cx,
                    ),
                    row(
                        tr("Perfil H.264", "H.264 profile"),
                        out.encoder.is_hevc().then_some(tr("Sólo se aplica con H.264.", "Only applies to H.264.")),
                        choice(
                            "profile",
                            main,
                            H264Profile::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.profile,
                            out.encoder.is_hevc(),
                            |m, v, cx| {
                                m.config.output.profile = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Intervalo de keyframes", "Keyframe interval"),
                        Some(tr(
                            "2 s es el valor recomendado por Twitch, YouTube y Kick.",
                            "2 s is the value Twitch, YouTube and Kick recommend.",
                        )),
                        choice(
                            "keyframe",
                            main,
                            (1..=4u32).map(|s| (format!("{s} s"), s)).collect(),
                            out.keyframe_interval_sec,
                            false,
                            |m, v, cx| {
                                m.config.output.keyframe_interval_sec = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr("Red", "Network"),
                [row(
                    tr("Bitrate dinámico", "Dynamic bitrate"),
                    Some(tr(
                        "Si un destino se satura, baja el bitrate de vídeo de su lienzo hasta que la red se recupera (y luego lo sube poco a poco).",
                        "If a destination gets congested, lowers its canvas's video bitrate until the network recovers (then raises it gradually).",
                    )),
                    Switch::new("dynamic-bitrate").checked(out.dynamic_bitrate).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.output.dynamic_bitrate = *on;
                        m.settings_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
            .child(group(
                "Audio",
                [row(
                    tr("Bitrate de audio (AAC)", "Audio bitrate (AAC)"),
                    None,
                    choice(
                        "audio-bitrate",
                        main,
                        AUDIO_BITRATES.iter().map(|b| (format!("{b} kbps"), *b)).collect(),
                        out.audio_bitrate_kbps,
                        false,
                        |m, v, cx| {
                            m.config.output.audio_bitrate_kbps = v;
                            m.settings_changed(cx);
                        },
                    ),
                    cx,
                )],
                cx,
            ))
    }

    fn video_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let video = m.config.video.clone();
        let vertical = m.config.vertical.clone();
        let live = m.is_live();
        let cx: &App = cx;
        let mut vertical_resolutions: Vec<(String, (u32, u32))> =
            VERTICAL_RESOLUTIONS.iter().map(|(w, h, label)| (label.to_string(), (*w, *h))).collect();
        if !vertical_resolutions.iter().any(|(_, r)| *r == (vertical.width, vertical.height)) {
            vertical_resolutions.push((format!("{}×{}", vertical.width, vertical.height), (vertical.width, vertical.height)));
        }
        let mut resolutions: Vec<(String, (u32, u32))> =
            RESOLUTIONS.iter().map(|(w, h, label)| (label.to_string(), (*w, *h))).collect();
        if !resolutions.iter().any(|(_, r)| *r == (video.width, video.height)) {
            resolutions.push((format!("{}×{}", video.width, video.height), (video.width, video.height)));
        }
        let mut vertical_rows = vec![row(
            tr("Emitir también en vertical", "Also stream vertically"),
            Some(tr(
                "Un segundo lienzo, con sus propias posiciones, que se codifica aparte para TikTok, Instagram o Shorts mientras emites en horizontal. Elige qué destinos lo reciben en Emisión.",
                "A second canvas, with its own layout, encoded separately for TikTok, Instagram or Shorts while you stream in landscape. Choose which destinations get it in Stream.",
            )),
            Switch::new("vertical-enabled")
                .checked(vertical.enabled)
                .disabled(live)
                .on_change(on(main, |m, on: &bool, _, cx| m.set_vertical_enabled(*on, cx))),
            cx,
        )];
        if vertical.enabled {
            vertical_rows.push(row(
                tr("Resolución", "Resolution"),
                None,
                choice("vertical-resolution", main, vertical_resolutions, (vertical.width, vertical.height), live, |m, (w, h), cx| {
                    m.config.vertical.width = w;
                    m.config.vertical.height = h;
                    m.vertical_changed(cx);
                }),
                cx,
            ));
            vertical_rows.push(row(
                tr("Bitrate (kbps)", "Bitrate (kbps)"),
                Some(tr(
                    "Se suma al del lienzo principal: asegúrate de que tu subida aguanta los dos.",
                    "Adds to the main canvas bitrate: make sure your upload can handle both.",
                )),
                Input::new(&self.vertical_bitrate).small().w(px(120.)),
                cx,
            ));
        }
        v_flex()
            .gap_6()
            .when(live, |el| {
                el.child(notice(
                    tr(
                        "Detén la emisión y la grabación para cambiar la resolución o los fps.",
                        "Stop streaming and recording to change the resolution or fps.",
                    ),
                    cx,
                ))
            })
            .child(group(
                tr("Lienzo principal", "Main canvas"),
                [
                    row(
                        tr("Resolución", "Resolution"),
                        Some(tr(
                            "Es también la resolución de salida. Para TikTok o Instagram a la vez, activa el lienzo vertical.",
                            "It's also the output resolution. For TikTok or Instagram at the same time, turn on the vertical canvas.",
                        )),
                        choice("resolution", main, resolutions, (video.width, video.height), live, |m, (w, h), cx| {
                            m.config.video.width = w;
                            m.config.video.height = h;
                            m.video_changed(cx);
                        }),
                        cx,
                    ),
                    row(
                        tr("Fotogramas por segundo", "Frames per second"),
                        None,
                        choice(
                            "fps",
                            main,
                            FRAME_RATES.iter().map(|f| (format!("{f} fps"), *f)).collect(),
                            video.fps,
                            live,
                            |m, v, cx| {
                                m.config.video.fps = v;
                                m.video_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(tr("Lienzo vertical", "Vertical canvas"), vertical_rows, cx))
            .child(group(
                tr("Vista previa", "Preview"),
                [row(
                    tr("Modo ahorro", "Eco mode"),
                    Some(tr(
                        "Limita el preview a 30 fps sin cambiar la emisión ni la grabación.",
                        "Limits the preview to 30 fps without affecting streaming or recording.",
                    )),
                    Switch::new("eco").checked(video.eco_preview).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.video.eco_preview = *on;
                        m.video_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
    }

    fn audio_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let audio = main.read(cx).config.audio.clone();
        let m = main.read(cx);
        let mics = mic_choices(&m.mics, m.default_mic.as_ref(), &audio.mic_device);
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .child(group(
                tr("Micrófono", "Microphone"),
                [
                    row(
                        tr("Usar el micrófono", "Use the microphone"),
                        None,
                        Switch::new("mic-enabled").checked(audio.mic_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                            m.config.audio.mic_enabled = *on;
                            m.audio_changed(cx);
                        })),
                        cx,
                    ),
                    row(
                        tr("Dispositivo de entrada", "Input device"),
                        None,
                        choice("mic-device", main, mics, audio.mic_device.clone(), !audio.mic_enabled, |m, v, cx| {
                            m.config.audio.mic_device = v;
                            m.audio_changed(cx);
                        }),
                        cx,
                    ),
                    row(
                        tr("Procesado de voz", "Voice processing"),
                        Some(tr(
                            "Filtro de graves (80 Hz) y compresor en el micrófono: evitan los golpes de aire y que la voz \
                             sature al acercarte o subir el tono. La salida siempre pasa por un limitador a −1 dBFS.",
                            "Low-cut filter (80 Hz) and compressor on the mic: they prevent plosives and stop your voice \
                             clipping when you get closer or louder. The output always goes through a −1 dBFS limiter.",
                        )),
                        Switch::new("voice-processing").checked(audio.voice_processing).disabled(!audio.mic_enabled).on_change(
                            on(main, |m, on: &bool, _, cx| {
                                m.config.audio.voice_processing = *on;
                                m.audio_changed(cx);
                            }),
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr("Sonido del Mac", "Mac sound"),
                [row(
                    tr("Audio del sistema", "System audio"),
                    Some(tr(
                        "Captura lo que suena en el sistema (PipeWire en Linux / audio del sistema en macOS).",
                        "Captures system desktop audio (PipeWire on Linux / system audio on macOS).",
                    )),
                    Switch::new("system-enabled").checked(audio.system_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.audio.system_enabled = *on;
                        m.audio_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
    }

    fn record_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = self.main.clone();
        let m = main.read(cx);
        let quality = m.config.output.record_quality;
        let codec = m.config.output.record_codec;
        let recording = m.stats.recording;
        let dir_state = self.record_dir.clone();
        let browse = Button::new("browse-dir").outline().small().label(tr("Elegir…", "Choose…")).on_click(cx.listener(
            move |_, _: &ClickEvent, window, cx| {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr("Elegir carpeta", "Choose folder").into()),
                });
                let dir_state = dir_state.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(paths))) = paths.await else { return };
                    let Some(dir) = paths.into_iter().next().map(|p| p.to_string_lossy().to_string()) else { return };
                    this.update_in(cx, |this, window, cx| {
                        dir_state.update(cx, |s, cx| s.set_value(dir.clone(), window, cx));
                        this.main.update(cx, |m, cx| {
                            m.config.output.record_dir = dir;
                            m.settings_changed(cx);
                        });
                    })
                    .ok();
                })
                .detach();
            },
        ));
        let reveal = Button::new("reveal-dir").ghost().small().icon(IconName::FolderOpen).tooltip(tr("Abrir en Finder", "Open in Finder")).on_click(
            on(&main, |m, _: &ClickEvent, _, cx| cx.open_with_system(std::path::Path::new(&m.config.output.record_dir))),
        );
        let app: &App = cx;
        let codec_name = match codec {
            RecordCodec::Hevc => "HEVC",
            RecordCodec::H264 => "H.264",
        };
        let summary = match quality {
            RecordQuality::High => trf!(
                "Usa un codificador {codec_name} por hardware propio con calidad constante alta ({}×{} {} fps): texto y detalles nítidos sin depender del bitrate de emisión.",
                "Uses its own {codec_name} hardware encoder at high constant quality ({}×{} {} fps): sharp text and detail regardless of the stream bitrate.",
                m.config.video.width, m.config.video.height, m.config.video.fps,
            ),
            RecordQuality::Indistinguishable => trf!(
                "Usa un codificador {codec_name} por hardware propio con calidad casi sin pérdidas ({}×{} {} fps): máxima nitidez para edición y texto pequeño.",
                "Uses its own {codec_name} hardware encoder at near-lossless quality ({}×{} {} fps): maximum sharpness for editing and small text.",
                m.config.video.width, m.config.video.height, m.config.video.fps,
            ),
            RecordQuality::SameAsStream => tr(
                "La grabación reutiliza el vídeo ya codificado para el directo: no añade carga al codificador.",
                "The recording reuses the video already encoded for the stream: no extra encoder load.",
            )
            .into(),
        };
        v_flex()
            .gap_6()
            .when(recording, |el| {
                el.child(notice(
                    tr(
                        "Hay una grabación en curso: los cambios se aplicarán en la siguiente.",
                        "A recording is in progress: changes will apply to the next one.",
                    ),
                    app,
                ))
            })
            .child(group(
                tr("Archivos", "Files"),
                [row_stacked(
                    tr("Carpeta de grabaciones", "Recordings folder"),
                    None,
                    h_flex().gap_2().child(div().flex_1().min_w_0().child(Input::new(&self.record_dir).small())).child(browse).child(reveal),
                    app,
                )],
                app,
            ))
            .child(
                group(
                    tr("Calidad", "Quality"),
                    [
                        row(
                            tr("Calidad", "Quality"),
                            Some(tr(
                                "Alta calidad graba con mayor nitidez y color fiel sin depender del bitrate de emisión.",
                                "High quality records sharper, with accurate color, regardless of the stream bitrate.",
                            )),
                            choice(
                                "record-quality",
                                &main,
                                RecordQuality::ALL.iter().map(|q| (q.label().to_string(), *q)).collect(),
                                quality,
                                false,
                                |m, v, cx| {
                                    m.config.output.record_quality = v;
                                    m.settings_changed(cx);
                                },
                            ),
                            app,
                        ),
                        row(
                            tr("Códec", "Codec"),
                            Some(tr(
                                "HEVC da mejor nitidez en texto y archivos más ligeros. H.264 ofrece la máxima compatibilidad.",
                                "HEVC gives sharper text and smaller files. H.264 offers the widest compatibility.",
                            )),
                            choice(
                                "record-codec",
                                &main,
                                RecordCodec::ALL.iter().map(|c| (c.label().to_string(), *c)).collect(),
                                codec,
                                quality == RecordQuality::SameAsStream,
                                |m, v, cx| {
                                    m.config.output.record_codec = v;
                                    m.settings_changed(cx);
                                },
                            ),
                            app,
                        ),
                    ],
                    app,
                )
                .child(footnote(summary, app)),
            )
    }

    fn mouse_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let bindings = m.config.mouse_buttons.clone();
        let learning = m.mouse_learning;
        let scenes: Vec<(u64, String)> = m.config.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
        let cx: &App = cx;
        let theme = cx.theme();
        let mut rows: Vec<AnyElement> = bindings
            .iter()
            .map(|binding| {
                let button = binding.button;
                let mut options: Vec<(String, (i64, MouseAction))> =
                    mouse_actions(&scenes).into_iter().map(|(label, action)| (label, (button, action))).collect();
                if !options.iter().any(|(_, (_, a))| *a == binding.action) {
                    options.push((tr("Escena borrada (no hace nada)", "Deleted scene (does nothing)").into(), (button, binding.action)));
                }
                row(
                    mouse_button_name(button),
                    None,
                    h_flex()
                        .gap_1()
                        .child(choice(("mouse-action", button as usize), main, options, (button, binding.action), false, |m, (b, a), cx| {
                            m.set_mouse_action(b, a, cx)
                        }))
                        .child(
                            Button::new(("mouse-remove", button as usize))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .tooltip(tr("Quitar este botón", "Remove this button"))
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.remove_mouse_button(button, cx))),
                        ),
                    cx,
                )
            })
            .collect();
        if learning {
            rows.push(
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(theme.primary)
                            .child(tr("Pulsa el botón del ratón que quieras asignar…", "Press the mouse button you want to assign…")),
                    )
                    .child(
                        Button::new("mouse-learn-cancel")
                            .outline()
                            .small()
                            .label(tr("Cancelar", "Cancel"))
                            .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_mouse_button(false, cx))),
                    )
                    .into_any_element(),
            );
        } else if rows.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("Todavía no hay botones asignados.", "No buttons assigned yet."))
                    .into_any_element(),
            );
        }
        let missing_permission = (learning || !bindings.is_empty()) && !::platform::input::has_permission();
        let language = m.config.ui.language;
        let languages = crate::i18n::Language::ALL.iter().map(|l| (l.label().to_string(), *l)).collect();
        let hide_notifications = m.config.hide_notifications;
        let check_updates = m.config.check_updates;
        v_flex()
            .gap_6()
            .child(group(
                tr("Aplicación", "App"),
                [
                    row(
                        tr("Idioma", "Language"),
                        None,
                        choice("language", main, languages, language, false, |m, l, cx| m.set_language(l, cx)),
                        cx,
                    ),
                    row(
                        tr("Ocultar las notificaciones", "Hide notifications"),
                        Some(tr(
                            "Los avisos de macOS no salen en el directo ni en las grabaciones al capturar la pantalla. Tú los sigues viendo.",
                            "macOS notifications stay out of your stream and recordings when you capture the screen. You still see them.",
                        )),
                        Switch::new("hide-notifications")
                            .checked(hide_notifications)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_hide_notifications(*on, cx))),
                        cx,
                    ),
                    row(
                        tr("Buscar actualizaciones", "Check for updates"),
                        Some(tr(
                            "Al abrir la app y cada 6 horas. Si hay una versión nueva, sale un botón para instalarla arriba a la derecha; nunca se instala sola.",
                            "When the app opens and every 6 hours. If there's a new version, a button to install it shows up at the top right; it never installs on its own.",
                        )),
                        Switch::new("check-updates")
                            .checked(check_updates)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_check_updates(*on, cx))),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(
                v_flex()
                    .gap_2()
                    .child(group_title(tr("Botones del ratón", "Mouse buttons"), cx))
                    .when(missing_permission, |el| {
                        // El aviso se va solo al volver a la app con el permiso
                        // dado: la ventana se repinta al activarse.
                        el.child(
                            notice(
                                tr(
                                    "Falta el permiso de Accesibilidad: actívalo para CachyCast en Ajustes del Sistema.",
                                    "Accessibility permission missing: turn it on for CachyCast in System Settings.",
                                ),
                                cx,
                            )
                            .child(
                                Button::new("mouse-permission")
                                    .xsmall()
                                    .outline()
                                    .flex_none()
                                    .icon(IconName::ExternalLink)
                                    .label(tr("Dar permiso", "Grant permission"))
                                    .on_click(|_, _, cx| {
                                        ::platform::input::request_permission();
                                        cx.open_url(::platform::input::PERMISSION_SETTINGS_URL);
                                    }),
                            ),
                        )
                    })
                    .child(card(rows, cx))
                    .child(footnote(
                        tr(
                            "Los botones extra del ratón (la rueda y los laterales; nunca el izquierdo ni el derecho) funcionan aunque estés en otra app, y allí dejan de hacer lo que hacían: por ejemplo, atrás y adelante en el navegador.",
                            "Extra mouse buttons (the wheel and side buttons; never left or right) work even while you're in another app, and stop doing what they did there: back and forward in the browser, for example.",
                        ),
                        cx,
                    ))
                    .when(!learning, |el| {
                        el.child(
                            h_flex().pt_1().child(
                                Button::new("mouse-learn")
                                    .outline()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label(tr("Asignar botón", "Assign button"))
                                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_mouse_button(true, cx))),
                            ),
                        )
                    }),
            )
    }
}

/// Nombre de un botón del ratón por su `buttonNumber` de macOS.
fn mouse_button_name(button: i64) -> String {
    match button {
        2 => tr("Rueda (clic central)", "Wheel (middle click)").into(),
        3 => tr("Lateral trasero", "Back side button").into(),
        4 => tr("Lateral delantero", "Forward side button").into(),
        n => trf!("Botón {}", "Button {}", n + 1),
    }
}

/// Lo que puede hacer un botón del ratón. Emitir y grabar se quedan fuera: un
/// clic sin querer no debe cortar un directo.
fn mouse_actions(scenes: &[(u64, String)]) -> Vec<(String, MouseAction)> {
    let mut out = vec![
        (tr("Escena siguiente", "Next scene").to_string(), MouseAction::NextScene),
        (tr("Escena anterior", "Previous scene").into(), MouseAction::PreviousScene),
        (tr("Volver a la escena de antes", "Back to the last scene").into(), MouseAction::LastScene),
    ];
    out.extend(scenes.iter().map(|(id, name)| (trf!("Ir a «{name}»", "Go to “{name}”"), MouseAction::Scene(*id))));
    out.extend([
        (tr("Silenciar o activar el micrófono", "Mute or unmute the mic").into(), MouseAction::ToggleMic),
        (tr("Silenciar o activar el audio del sistema", "Mute or unmute system audio").into(), MouseAction::ToggleSystemAudio),
        (
            tr("Iniciar o pausar las cuentas atrás de la escena", "Start or pause the scene's countdowns").into(),
            MouseAction::ToggleCountdowns,
        ),
        (tr("Quitar el mensaje destacado del chat", "Clear the highlighted chat message").into(), MouseAction::ClearChatHighlight),
    ]);
    out
}

/// Veces que se ha construido el cuerpo de Ajustes en este hilo.
#[cfg(test)]
pub fn renders() -> usize {
    RENDERS.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    static RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        RENDERS.with(|n| n.set(n.get() + 1));
        let tab = self.tab;
        let body = match tab {
            0 => self.stream_tab(cx),
            1 => self.output_tab(cx),
            2 => self.video_tab(cx),
            3 => self.audio_tab(cx),
            4 => self.record_tab(cx),
            _ => self.mouse_tab(cx),
        };
        let theme = cx.theme();
        // La barra lateral la pinta `SettingsNav` (ver `open_with`): aquí la cabecera y el cuerpo.
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .gap_1()
                    .pl_8()
                    // Hueco para el botón de cerrar del diálogo.
                    .pr_12()
                    .pt_6()
                    .pb_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_xl().font_semibold().child(tabs()[tab]))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(section_lead(tab))),
            )
            .child(
                div().flex_1().min_h_0().child(
                    v_flex()
                        .size_full()
                        .child(body.px_8().pt_6().pb_8())
                        .overflow_y_scrollbar()
                        // Cada sección con su desplazamiento: al cambiar de una a otra se empieza arriba.
                        .id(("settings-body", tab)),
                ),
            )
    }
}
