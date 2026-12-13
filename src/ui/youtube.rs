//! YouTube en la interfaz: la sesión (entidad `YouTube`) y el bloque «Conectar
//! con YouTube» de Ajustes → Emisión. Sus mensajes van al chat combinado.

use super::chat::{self as combined, Badge, Chat, Line};
use super::main_view::MainView;
use super::twitch::{blocking, lucide, status_box};
use super::{AppIcon, palette};
use crate::config::{Destination, Platform, YouTubeAccount};
use crate::i18n::tr;
use crate::youtube::chat::{self as yt_chat, Event, Status};
use crate::youtube::{self, api};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq)]
pub enum Login {
    Idle,
    /// Esperando a que el usuario autorice en el navegador.
    Waiting { url: String },
    /// Autorizado: leyendo el canal y la clave de emisión.
    Finishing,
    Failed(String),
}

pub struct YouTube {
    main: WeakEntity<MainView>,
    chat: Entity<Chat>,
    window: Option<AnyWindowHandle>,
    client: Option<Arc<api::Client>>,
    pub channel: Option<api::Channel>,
    /// Cambia al conectar o desconectar: descarta lo que llegue de sesiones anteriores.
    session: u64,
    pub login: Login,
    login_attempt: u64,
    cancel: Option<Arc<AtomicBool>>,
    pub expired: bool,
    poller: Option<yt_chat::ChatHandle>,
    pub status: Status,
}

impl YouTube {
    pub fn new(main: WeakEntity<MainView>, chat: Entity<Chat>) -> Self {
        Self {
            main,
            chat,
            window: None,
            client: None,
            channel: None,
            session: 0,
            login: Login::Idle,
            login_attempt: 0,
            cancel: None,
            expired: false,
            poller: None,
            status: Status::Waiting,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self.status, Status::Live { .. }) && !self.expired
    }

    fn credentials(&self, cx: &App) -> Option<youtube::Credentials> {
        youtube::credentials(&self.main.upgrade()?.read(cx).config.youtube_client)
    }

    /// Si Ajustes debe pedir el cliente OAuth. Con la sesión abierta no: sus
    /// tokens sólo valen con el cliente que los creó.
    pub fn asks_client(&self) -> bool {
        youtube::built_in().is_none()
            && (self.channel.is_none() || self.expired)
            && matches!(self.login, Login::Idle | Login::Failed(_))
    }

    /// Al abrir la ventana: retoma la sesión guardada, si la hay.
    pub fn start(&mut self, account: Option<YouTubeAccount>, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.window = Some(window);
        let Some(account) = account else { return };
        let channel = api::Channel { id: account.channel_id, title: account.title };
        let Some(credentials) = self.credentials(cx) else {
            self.channel = Some(channel);
            self.expired = true;
            self.status = Status::Error(tr("falta el Client ID de YouTube", "YouTube Client ID missing").into());
            cx.notify();
            return;
        };
        let client =
            Arc::new(api::Client::new(credentials.id, credentials.secret, account.access_token, account.refresh_token));
        self.begin_session(client, channel, false, cx);
    }

    /// Sesión ficticia para los tests de interfaz (sin red).
    #[cfg(test)]
    pub fn fake_session(&mut self, cx: &mut Context<Self>) {
        self.channel = Some(api::Channel { id: "UC1".into(), title: "midudev".into() });
        self.expired = false;
        self.status = Status::Live { title: "Directo de prueba".into() };
        let message = |id: &str, name: &str, text: &str, amount: Option<&str>, moderator: bool| {
            Event::Message(yt_chat::Message {
                id: id.into(),
                channel_id: format!("UC{name}"),
                name: name.into(),
                text: text.into(),
                amount: amount.map(str::to_string),
                tier: 3,
                owner: false,
                moderator,
                member: !moderator,
                verified: false,
                avatar: String::new(),
            })
        };
        self.on_event(message("y1", "Laura", "¡Hola desde YouTube!", None, true), cx);
        self.on_event(message("y2", "Pedro", "Toma un café", Some("5,00 €"), false), cx);
        cx.notify();
    }

    fn begin_session(&mut self, client: Arc<api::Client>, channel: api::Channel, fresh: bool, cx: &mut Context<Self>) {
        self.session += 1;
        let session = self.session;
        let (refresh_tx, refresh_rx) = async_channel::bounded::<(String, String)>(8);
        client.set_on_refresh(move |access, refresh| {
            let _ = refresh_tx.try_send((access, refresh));
        });
        cx.spawn(async move |this, cx| {
            while let Ok((access, refresh)) = refresh_rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        if this.session != session {
                            return false;
                        }
                        this.update_main(cx, move |m| m.config.update_youtube_tokens(&access, &refresh));
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        self.client = Some(client);
        self.channel = Some(channel);
        self.expired = false;
        self.status = Status::Waiting;
        self.chat.update(cx, |c, cx| c.remove_platform(Platform::YouTube, cx));
        self.start_chat(cx);
        // Al arrancar se comprueba que la clave sigue siendo la misma.
        if !fresh {
            self.refresh_ingest(cx);
        }
        cx.notify();
    }

    fn refresh_ingest(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.ingest()).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                match result {
                    Ok(ingest) => {
                        this.sync_tokens(cx);
                        this.update_main(cx, |m| apply_ingest(m, ingest, false));
                    }
                    Err(e) => this.api_error(e, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    // ----- inicio de sesión -----

    pub fn begin_login(&mut self, cx: &mut Context<Self>) {
        let Some(youtube::Credentials { id: client_id, secret: client_secret }) = self.credentials(cx) else {
            self.login = Login::Failed(tr("Falta el Client ID de YouTube.", "YouTube Client ID missing.").into());
            cx.notify();
            return;
        };
        let auth = match api::Authorization::start(&client_id) {
            Ok(auth) => auth,
            Err(e) => {
                self.login = Login::Failed(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        self.login_attempt += 1;
        let attempt = self.login_attempt;
        self.login = Login::Waiting { url: auth.url.clone() };
        cx.open_url(&auth.url);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let secret = client_secret.clone();
            let id = client_id.clone();
            let flag = cancel.clone();
            let tokens = blocking(move || auth.finish(&id, secret.as_deref(), &flag)).await;
            let tokens = match tokens {
                Ok(tokens) => tokens,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        if this.login_attempt == attempt {
                            this.login = Login::Failed(format!("{e:#}"));
                            cx.notify();
                        }
                    })
                    .ok();
                    return;
                }
            };
            let still_active = this
                .update(cx, |this, cx| {
                    let active = this.login_attempt == attempt;
                    if active {
                        this.login = Login::Finishing;
                        cx.notify();
                    }
                    active
                })
                .unwrap_or(false);
            if !still_active {
                return;
            }
            let client = Arc::new(api::Client::new(
                client_id,
                client_secret,
                tokens.access_token,
                tokens.refresh_token,
            ));
            let c = client.clone();
            // Sin clave (canal sin emisiones activadas) la cuenta se conecta igual.
            let result = blocking(move || Ok((c.channel()?, c.ingest().map_err(|e| format!("{e:#}"))))).await;
            this.update(cx, |this, cx| {
                if this.login_attempt != attempt {
                    return;
                }
                match result {
                    Ok((channel, ingest)) => this.finish_login(client, channel, ingest, cx),
                    Err(e) => {
                        this.login = Login::Failed(format!("{e:#}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login_attempt += 1;
        self.login = Login::Idle;
        cx.notify();
    }

    fn finish_login(
        &mut self,
        client: Arc<api::Client>,
        channel: api::Channel,
        ingest: Result<api::Ingest, String>,
        cx: &mut Context<Self>,
    ) {
        let (access_token, refresh_token) = client.tokens();
        let account = YouTubeAccount {
            channel_id: channel.id.clone(),
            title: channel.title.clone(),
            access_token,
            refresh_token,
        };
        self.login = Login::Idle;
        self.cancel = None;
        let key_ok = ingest.is_ok();
        self.update_main(cx, move |m| {
            m.config.save_youtube_account(account);
            m.config.ui.twitch_panel = true;
            if let Ok(ingest) = ingest.as_ref() {
                apply_ingest(m, ingest.clone(), true);
            }
            true
        });
        let name = channel.title.clone();
        self.begin_session(client, channel, true, cx);
        let notification = if key_ok {
            Notification::success(trf!(
                "Conectado como {name}. El chat aparecerá al empezar el directo.",
                "Connected as {name}. The chat will appear when the stream starts."
            ))
        } else {
            Notification::warning(trf!(
                "Conectado como {name}, pero no se pudo leer la clave de emisión.",
                "Connected as {name}, but the stream key couldn't be read."
            ))
        };
        self.toast(notification.title("YouTube"), cx);
    }

    pub fn logout(&mut self, cx: &mut Context<Self>) {
        self.session += 1;
        self.login_attempt += 1;
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login = Login::Idle;
        self.poller = None;
        if let Some(client) = self.client.take() {
            let (access, refresh) = client.tokens();
            // Revocar el refresh token anula también los de acceso.
            ::platform::process::spawn_detached("youtube-revoke", move || {
                api::revoke(if refresh.is_empty() { &access } else { &refresh });
            });
        }
        self.channel = None;
        self.expired = false;
        self.status = Status::Waiting;
        self.chat.update(cx, |c, cx| c.remove_platform(Platform::YouTube, cx));
        self.update_main(cx, |m| {
            let active_id = m.config.youtube.as_ref().map(|a| a.channel_id.clone());
            match active_id {
                Some(id) => m.config.remove_youtube_account(&id),
                None => false,
            }
        });
        cx.notify();
    }

    /// Cambia a otro canal de YouTube guardado sin repetir OAuth.
    pub fn switch_account(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let Some(main) = self.main.upgrade() else { return };
        let account = main.read(cx).config.youtube_accounts.iter().find(|a| a.channel_id == channel_id).cloned();
        let Some(account) = account else { return };
        if self.channel.as_ref().is_some_and(|c| c.id == account.channel_id) && !self.expired {
            return;
        }
        self.login_attempt += 1;
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login = Login::Idle;
        let channel = api::Channel { id: account.channel_id.clone(), title: account.title.clone() };
        let name = channel.title.clone();
        let Some(credentials) = self.credentials(cx) else {
            self.channel = Some(channel);
            self.expired = true;
            self.status = Status::Error(tr("falta el Client ID de YouTube", "YouTube Client ID missing").into());
            cx.notify();
            return;
        };
        let client = Arc::new(api::Client::new(
            credentials.id,
            credentials.secret,
            account.access_token.clone(),
            account.refresh_token.clone(),
        ));
        self.update_main(cx, move |m| {
            m.config.save_youtube_account(account);
            m.config.ui.twitch_panel = true;
            true
        });
        self.begin_session(client, channel, false, cx);
        self.toast(
            Notification::success(trf!("Cambiado a {name}.", "Switched to {name}.")).title("YouTube"),
            cx,
        );
    }

    /// Elimina un canal de YouTube guardado (si es el activo, cierra sesión).
    pub fn remove_saved_account(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        if self.channel.as_ref().is_some_and(|c| c.id == channel_id) {
            self.logout(cx);
            return;
        }
        let target = channel_id.to_string();
        let Some(main) = self.main.upgrade() else { return };
        if let Some(acc) = main.read(cx).config.youtube_accounts.iter().find(|a| a.channel_id == target).cloned() {
            let token = if acc.refresh_token.is_empty() { acc.access_token } else { acc.refresh_token };
            ::platform::process::spawn_detached("youtube-revoke", move || api::revoke(&token));
        }
        self.update_main(cx, move |m| m.config.remove_youtube_account(&target));
        cx.notify();
    }

    // ----- utilidades -----

    fn update_main(&self, cx: &mut App, f: impl FnOnce(&mut MainView) -> bool) {
        if let Some(main) = self.main.upgrade() {
            main.update(cx, |m, cx| {
                if f(m) {
                    m.settings_changed(cx);
                }
            });
        }
    }

    /// Empezó una emisión: el chat busca el directo enseguida.
    pub(super) fn stream_started(&self) {
        if let Some(poller) = &self.poller {
            poller.look_now();
        }
    }

    pub(super) fn sync_tokens(&self, cx: &mut App) {
        let Some(client) = &self.client else { return };
        let (access, refresh) = client.tokens();
        self.update_main(cx, move |m| m.config.update_youtube_tokens(&access, &refresh));
    }

    fn api_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.sync_tokens(cx);
        if api::needs_login(&error) {
            self.expire(cx);
        } else {
            log::warn!("YouTube: {error:#}");
        }
        cx.notify();
    }

    fn expire(&mut self, cx: &mut Context<Self>) {
        if self.expired {
            return;
        }
        self.expired = true;
        self.poller = None;
        self.status = Status::Error(api::NeedsLogin.to_string());
        self.toast(Notification::warning(api::NeedsLogin.to_string()).title("YouTube"), cx);
    }

    fn toast(&self, notification: Notification, cx: &mut App) {
        let Some(window) = self.window else { return };
        if window.update(cx, |_, window, cx| window.push_notification(notification, cx)).is_err() {
            log::warn!("No se pudo mostrar el aviso de YouTube");
        }
    }

    // ----- chat -----

    fn start_chat(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else { return };
        let (tx, rx) = combined::events();
        self.poller = Some(yt_chat::connect(client, tx));
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let mut batch = Vec::with_capacity(combined::EVENT_BATCH);
            while let Ok(first) = rx.recv().await {
                batch.push(first);
                batch.extend((1..combined::EVENT_BATCH).map_while(|_| rx.try_recv().ok()));
                let full = batch.len() == combined::EVENT_BATCH;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.session != session {
                            return false;
                        }
                        this.on_event_batch(batch.drain(..), cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                if full {
                    cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                }
            }
        })
        .detach();
    }

    fn push(&self, line: Line, cx: &mut App) {
        self.chat.update(cx, |c, cx| c.push(line, cx));
    }

    #[cfg(test)]
    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        self.on_event_batch(std::iter::once(event), cx);
    }

    fn on_event_batch(&mut self, events: impl IntoIterator<Item = Event>, cx: &mut Context<Self>) {
        let mut lines = Vec::new();
        let flush = |chat: &Entity<Chat>, lines: &mut Vec<Line>, cx: &mut Context<Self>| {
            if !lines.is_empty() {
                let batch = std::mem::take(lines);
                chat.update(cx, |c, cx| c.push_batch(batch, cx));
            }
        };
        for event in events {
            match event {
                Event::Status(status) => {
                    if matches!(status, Status::Live { .. }) {
                        self.sync_tokens(cx);
                    } else {
                        self.set_viewers(None, cx);
                    }
                    self.status = status;
                }
                Event::Viewers(viewers) => self.set_viewers(viewers, cx),
                Event::Message(message) => lines.push(Line::Message(to_message(message))),
                Event::Notice(text) => lines.push(Line::Notice(format!("YouTube · {text}"))),
                Event::Banned(channel_id) => {
                    flush(&self.chat, &mut lines, cx);
                    self.chat.update(cx, |c, cx| {
                        c.mark_deleted(|m| m.platform == Platform::YouTube && m.author == channel_id, cx)
                    });
                }
                Event::SendFailed(error) => lines.push(Line::Error(error)),
                Event::Expired => {
                    flush(&self.chat, &mut lines, cx);
                    self.expire(cx);
                }
            }
        }
        flush(&self.chat, &mut lines, cx);
    }

    fn set_viewers(&self, viewers: Option<u64>, cx: &mut App) {
        if let Some(main) = self.main.upgrade() {
            main.update(cx, |m, cx| m.set_viewers(Platform::YouTube, viewers, cx));
        }
    }

    /// Envía un mensaje al chat del directo activo. Aparece al confirmarlo YouTube.
    pub fn send_message(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        match (&self.poller, self.is_live()) {
            (Some(poller), true) => {
                let sent = poller.send(text.to_string());
                if !sent {
                    self.push(Line::Error(tr("YouTube: no se pudo encolar el mensaje", "YouTube: couldn't queue the message").into()), cx);
                }
                sent
            }
            _ => {
                self.push(Line::Error(tr("YouTube: no hay ningún directo activo con chat", "YouTube: there's no active live stream with chat").into()), cx);
                false
            }
        }
    }
}

/// Mensaje de YouTube en el formato del chat combinado.
fn to_message(m: yt_chat::Message) -> combined::Message {
    let mut badges = Vec::new();
    if m.owner {
        badges.push(Badge::Owner);
    }
    if m.moderator {
        badges.push(Badge::Moderator);
    }
    if m.member {
        badges.push(Badge::Member);
    }
    if m.verified {
        badges.push(Badge::Verified);
    }
    combined::Message {
        platform: Platform::YouTube,
        id: m.id,
        author: m.channel_id,
        name: m.name,
        color: None,
        emotes: crate::youtube::emojis::find(&m.text)
            .into_iter()
            .map(|(range, url)| combined::Emote { range, url })
            .collect(),
        text: m.text,
        action: false,
        badges,
        label: None,
        super_chat: m.amount.map(|amount| {
            // Los colores de YouTube para cada nivel, con el del texto que se lee encima.
            let (background, color) = match m.tier {
                0 | 1 => (0x1565C0, 0xFFFFFF),
                2 => (0x00E5FF, 0x101116),
                3 => (0x1DE9B6, 0x101116),
                4 => (0xFFCA28, 0x101116),
                5 => (0xE65100, 0xFFFFFF),
                6 => (0xC2185B, 0xFFFFFF),
                _ => (0xD00000, 0xFFFFFF),
            };
            combined::SuperChat { amount, background, color }
        }),
        avatar: Some(m.avatar).filter(|url| !url.is_empty()),
    }
}

/// Pone servidor y clave en el destino YouTube (lo crea si no existe) si aún no
/// tiene clave. Tras iniciar sesión, además lo activa.
///
/// Una clave ya puesta no se toca: es la que decide a qué directo programado va
/// la señal, y la de la cuenta puede ser la de otro (p. ej. el vertical).
fn apply_ingest(m: &mut MainView, ingest: api::Ingest, enable: bool) -> bool {
    let primary = m.config.primary_destination(Platform::YouTube).map(|d| d.id);
    let ix = match m.config.destinations.iter().position(|d| Some(d.id) == primary) {
        Some(ix) => ix,
        None => {
            m.config.destinations.push(Destination::new(Platform::YouTube));
            m.config.destinations.len() - 1
        }
    };
    // Dos señales con la misma clave se cortarían entre sí.
    let taken = m.config.destinations.iter().enumerate().any(|(i, d)| {
        i != ix && d.platform == Platform::YouTube && d.key.trim() == ingest.key
    });
    let dest = &mut m.config.destinations[ix];
    let fill = dest.key.trim().is_empty() && !taken;
    let enable = enable && (fill || dest.is_configured());
    let changed = fill || (enable && !dest.enabled);
    if fill {
        dest.server = ingest.server;
        dest.key = ingest.key;
    }
    if enable {
        dest.enabled = true;
    }
    changed
}

// =====================================================================
// Ajustes → Emisión: bloque «Conectar con YouTube»
// =====================================================================

pub fn settings_block(yt: &Entity<YouTube>, main: &Entity<MainView>, cx: &App) -> AnyElement {
    let t = yt.read(cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let act = |f: fn(&mut YouTube, &mut Context<YouTube>)| {
        let yt = yt.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| yt.update(cx, |t, cx| f(t, cx))
    };
    if t.credentials(cx).is_none() {
        return h_flex()
            .gap_3()
            .child(
                Button::new("yt-google-cloud")
                    .outline()
                    .small()
                    .icon(lucide("external-link"))
                    .label(tr("Abrir Google Cloud", "Open Google Cloud"))
                    .on_click(|_, _, cx| cx.open_url("https://console.cloud.google.com/apis/credentials")),
            )
            .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(
                "Para ver el chat de YouTube, activa la YouTube Data API v3, crea un cliente OAuth «App de escritorio» \
                 y pega arriba su Client ID y su secreto.",
                "To see the YouTube chat, enable the YouTube Data API v3, create a “Desktop app” OAuth client \
                 and paste its Client ID and secret above.",
            )))
            .into_any_element();
    }
    let relogging = t.expired && t.login != Login::Idle;
    if let Some(channel) = t.channel.as_ref().filter(|_| !relogging) {
        let (color, title, detail) = if t.expired {
            (
                palette::warn(),
                trf!("La sesión de {} ha caducado", "{}'s session has expired", channel.title),
                tr("Vuelve a conectar para usar el chat de YouTube.", "Reconnect to use the YouTube chat.").to_string(),
            )
        } else {
            let detail = match &t.status {
                Status::Live { title } => trf!("En directo: {title}", "Live: {title}"),
                Status::Waiting => tr("El chat aparecerá al empezar el directo.", "The chat will appear when the stream starts.").into(),
                Status::Error(e) => e.clone(),
            };
            (palette::ok(), trf!("Conectado como {}", "Connected as {}", channel.title), detail)
        };
        let status = status_box(color, cx)
            .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_semibold().child(title))
                    .child(div().text_xs().text_color(muted).child(detail)),
            )
            .when(t.expired, |el| {
                el.child(Button::new("yt-relogin").primary().small().label(tr("Volver a conectar", "Reconnect")).on_click(act(YouTube::begin_login)))
            })
            .when(!t.expired, |el| {
                let main = main.clone();
                el.child(
                    Button::new("yt-show-panel")
                        .ghost()
                        .small()
                        .icon(lucide("panel-right"))
                        .tooltip(tr("Mostrar el panel de chat", "Show the chat panel"))
                        .on_click(move |_, _, cx| {
                            main.update(cx, |m, cx| {
                                m.config.ui.twitch_panel = true;
                                m.settings_changed(cx);
                            })
                        }),
                )
            })
            .child(Button::new("yt-logout").ghost().small().label(tr("Desconectar", "Disconnect")).on_click(act(YouTube::logout)));

        let saved_accounts = main.read(cx).config.youtube_accounts.clone();
        let active_id = channel.id.clone();
        let switcher = {
            let mut row = h_flex().gap_1p5().flex_wrap().items_center();
            if saved_accounts.len() > 1 {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Cambiar canal:", "Switch channel:")),
                );
                for (i, acc) in saved_accounts.iter().enumerate() {
                    let is_active = acc.channel_id == active_id;
                    let cid = acc.channel_id.clone();
                    let yt_sw = yt.clone();
                    let label = acc.title.clone();
                    let btn = Button::new(("yt-acc", i))
                        .xsmall()
                        .when(is_active, |b| b.primary())
                        .when(!is_active, |b| b.outline())
                        .label(label)
                        .on_click(move |_, _, cx| {
                            yt_sw.update(cx, |y, cx| y.switch_account(&cid, cx));
                        });
                    row = row.child(btn);
                    if !is_active {
                        let cid_rm = acc.channel_id.clone();
                        let yt_rm = yt.clone();
                        row = row.child(
                            Button::new(("yt-acc-rm", i))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .tooltip(tr("Quitar canal guardado", "Remove saved channel"))
                                .on_click(move |_, _, cx| {
                                    yt_rm.update(cx, |y, cx| y.remove_saved_account(&cid_rm, cx));
                                }),
                        );
                    }
                }
            }
            if matches!(t.login, Login::Idle | Login::Failed(_)) {
                row = row.child(
                    Button::new("yt-add-account")
                        .xsmall()
                        .outline()
                        .icon(IconName::Plus)
                        .label(tr("Añadir otro canal", "Add another channel"))
                        .on_click(act(YouTube::begin_login)),
                );
            }
            row
        };
        let extra_login: Option<AnyElement> = match &t.login {
            Login::Waiting { .. } => {
                let reopen = {
                    let yt = yt.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Login::Waiting { url } = &yt.read(cx).login {
                            let url = url.clone();
                            cx.open_url(&url);
                        }
                    }
                };
                Some(
                    v_flex()
                        .gap_2()
                        .px_3()
                        .py_2p5()
                        .rounded(theme.radius)
                        .bg(palette::accent().opacity(0.1))
                        .child(div().text_sm().child(tr(
                            "Autoriza CachyCast con tu otro canal de Google en el navegador.",
                            "Authorize CachyCast with your other Google channel in the browser.",
                        )))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("yt-add-open")
                                        .outline()
                                        .small()
                                        .icon(lucide("external-link"))
                                        .label(tr("Abrir de nuevo", "Open again"))
                                        .on_click(reopen),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new("yt-add-cancel")
                                        .ghost()
                                        .small()
                                        .label(tr("Cancelar", "Cancel"))
                                        .on_click(act(YouTube::cancel_login)),
                                ),
                        )
                        .into_any_element(),
                )
            }
            Login::Finishing => Some(
                status_box(palette::accent(), cx)
                    .child(div().text_sm().child(tr(
                        "Autorizado. Obteniendo tu canal y la clave de emisión…",
                        "Authorized. Getting your channel and stream key…",
                    )))
                    .child(div().flex_1())
                    .child(Button::new("yt-add-finishing").ghost().small().loading(true).disabled(true))
                    .into_any_element(),
            ),
            Login::Failed(error) => Some(div().text_xs().text_color(palette::live()).child(error.clone()).into_any_element()),
            Login::Idle => None,
        };
        return v_flex()
            .gap_2()
            .child(status)
            .child(switcher)
            .when_some(extra_login, |el, block| el.child(block))
            .into_any_element();
    }
    match &t.login {
        Login::Idle | Login::Failed(_) => v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("yt-login")
                            .primary()
                            .small()
                            .icon(AppIcon::LogIn.icon())
                            .label(tr("Conectar con YouTube", "Connect to YouTube"))
                            .on_click(act(YouTube::begin_login)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(muted)
                            .child(tr(
                                "Configura la clave sola y añade el chat de YouTube al panel. O pega la clave a mano:",
                                "Sets up the stream key for you and adds the YouTube chat to the panel. Or paste the key manually:",
                            )),
                    ),
            )
            .when_some(
                match &t.login {
                    Login::Failed(error) => Some(error.clone()),
                    _ => None,
                },
                |el, error| el.child(div().text_xs().text_color(palette::live()).child(error)),
            )
            .into_any_element(),
        Login::Waiting { .. } => {
            let reopen = {
                let yt = yt.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Login::Waiting { url } = &yt.read(cx).login {
                        let url = url.clone();
                        cx.open_url(&url);
                    }
                }
            };
            v_flex()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded(theme.radius)
                .bg(palette::accent().opacity(0.1))
                .child(div().text_sm().child(tr(
                    "Autoriza CachyCast con tu cuenta de Google en el navegador.",
                    "Authorize CachyCast with your Google account in the browser.",
                )))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("yt-open")
                                .outline()
                                .small()
                                .icon(lucide("external-link"))
                                .label(tr("Abrir de nuevo", "Open again"))
                                .on_click(reopen),
                        )
                        .child(div().flex_1())
                        .child(Button::new("yt-cancel").ghost().small().label(tr("Cancelar", "Cancel")).on_click(act(YouTube::cancel_login))),
                )
                .into_any_element()
        }
        Login::Finishing => status_box(palette::accent(), cx)
            .child(div().text_sm().child(tr(
                "Autorizado. Obteniendo tu canal y la clave de emisión…",
                "Authorized. Getting your channel and stream key…",
            )))
            .child(div().flex_1())
            .child(Button::new("yt-finishing").ghost().small().loading(true).disabled(true))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    // `gpui_kit::*` también exporta un `test`.
    use core::prelude::v1::test;

    /// De la respuesta de la API de YouTube a lo que pinta la fuente «Chat».
    #[gpui_kit::test]
    fn api_messages_reach_the_canvas_chat(cx: &mut TestAppContext) {
        use serde_json::json;
        let item = |id: &str, name: &str, snippet: serde_json::Value| {
            json!({ "kind": "youtube#liveChatMessage", "id": id, "snippet": snippet, "authorDetails": {
                "channelId": format!("UC{name}"), "displayName": name, "profileImageUrl": "", "isVerified": false,
                "isChatOwner": false, "isChatSponsor": false, "isChatModerator": false } })
        };
        let text = |text: &str| json!({ "type": "textMessageEvent", "displayMessage": text, "textMessageDetails": { "messageText": text } });
        let items = [
            item("1", "@laura", text("¡Hola desde YouTube! 👋")),
            item("2", "@troll", text("spam")),
            item("3", "@pedro", json!({ "type": "superChatEvent", "displayMessage": "5,00 € de @pedro: \"Gracias\"",
                "superChatDetails": { "amountDisplayString": "5,00 €", "userComment": "Gracias", "tier": 3 } })),
            item("4", "@mod", json!({ "type": "userBannedEvent",
                "userBannedDetails": { "bannedUserDetails": { "channelId": "UC@troll", "displayName": "@troll" } } })),
        ];
        let (_, main) = crate::ui::ui_tests::open(cx);
        let youtube = main.read_with(cx, |m, _| m.youtube.clone());
        main.update(cx, |m, cx| m.add_source("Chat".into(), crate::config::SourceKind::ChatFeed(Default::default()), cx));
        youtube.update(cx, |y, cx| y.on_event_batch(items.iter().filter_map(yt_chat::parse_item), cx));
        main.update(cx, |m, _| {
            let feed = m.engine.chat_messages();
            let shown: Vec<_> = feed.iter().map(|m| (m.platform, m.content.name.as_str(), m.content.text.as_str())).collect();
            assert_eq!(shown.len(), 2, "{shown:?}");
            assert_eq!(shown[0], (Platform::YouTube, "@laura", "¡Hola desde YouTube! 👋"));
            assert_eq!(shown[1], (Platform::YouTube, "@pedro · 5,00 €", "Gracias"));
            assert!(feed[1].content.background.is_some(), "el Super Chat lleva su color");
            m.engine.shutdown();
        });
    }

    #[gpui_kit::test]
    fn account_key_never_replaces_the_chosen_one(cx: &mut TestAppContext) {
        let ingest = |key: &str| api::Ingest { server: "rtmps://a.rtmps.youtube.com/live2".into(), key: key.into() };
        let (_, main) = crate::ui::ui_tests::open(cx);
        main.update(cx, |m, _| {
            m.config = Config::default();
            let key = |m: &MainView| m.config.primary_destination(Platform::YouTube).unwrap().key.clone();
            let vertical = m.config.add_vertical_destination(Platform::YouTube).id;
            m.config.destinations.iter_mut().find(|d| d.id == vertical).unwrap().key = "vertical".into();
            // La clave del vertical no sirve para el horizontal.
            apply_ingest(m, ingest("vertical"), true);
            assert_eq!(key(m), "");
            assert!(apply_ingest(m, ingest("horizontal"), true));
            assert_eq!(key(m), "horizontal");
            assert!(!apply_ingest(m, ingest("otra"), true));
            assert_eq!(key(m), "horizontal");
            m.engine.shutdown();
        });
    }
}
