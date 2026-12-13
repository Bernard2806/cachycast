//! Twitch en la interfaz: la sesión (entidad `Twitch`) y el bloque «Conectar
//! con Twitch» de Ajustes → Emisión. Sus mensajes van al chat combinado.

use super::chat::{self as combined, Badge, BadgeKey, Chat, Line};
use super::main_view::MainView;
use super::{AppIcon, palette};
use crate::config::{Destination, Platform, TwitchAccount, TwitchAlertEvent};
use crate::i18n::tr;
use crate::twitch::chat::{ChatEvent, ChatMessage, ChatStatus, NoticeKind};
use crate::twitch::commands::{self, Command};
use crate::twitch::{self, api, chat};
use anyhow::{anyhow, bail};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Twitch pide validar el token cada hora mientras la app esté abierta.
const VALIDATE_EVERY: Duration = Duration::from_secs(3600);
/// Cada cuánto se leen los espectadores mientras se emite.
const VIEWERS_EVERY: Duration = Duration::from_secs(20);

/// Idiomas de emisión más habituales (códigos ISO 639-1 que acepta Twitch),
/// con su nombre en el idioma de la interfaz.
pub fn languages() -> [(&'static str, &'static str); 12] {
    [
        ("es", tr("Español", "Spanish")),
        ("en", tr("Inglés", "English")),
        ("ca", tr("Catalán", "Catalan")),
        ("pt", tr("Portugués", "Portuguese")),
        ("fr", tr("Francés", "French")),
        ("de", tr("Alemán", "German")),
        ("it", tr("Italiano", "Italian")),
        ("ja", tr("Japonés", "Japanese")),
        ("ko", tr("Coreano", "Korean")),
        ("zh", tr("Chino", "Chinese")),
        ("ru", tr("Ruso", "Russian")),
        ("other", tr("Otro", "Other")),
    ]
}

pub fn lucide(name: &'static str) -> Icon {
    Icon::default().path(SharedString::from(format!("icons/{name}.svg")))
}

/// Ejecuta `f` en un hilo propio (las llamadas HTTP bloquean) y espera su resultado.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new().name("twitch-api".into()).spawn(move || {
        let _ = tx.send_blocking(f());
    })?;
    rx.recv().await.map_err(|_| anyhow!(tr("La petición a Twitch se interrumpió", "The request to Twitch was interrupted")))?
}

/// Cola compartida con 2 hilos dedicados para descargar insignias y emojis sin abrir
/// decenas de hilos del SO durante una raid.
pub(super) async fn download_image(url: String) -> anyhow::Result<Vec<u8>> {
    type Job = (String, async_channel::Sender<anyhow::Result<Vec<u8>>>);
    static POOL: std::sync::LazyLock<crossbeam_channel::Sender<Job>> = std::sync::LazyLock::new(|| {
        let (tx, rx) = crossbeam_channel::bounded::<Job>(256);
        for n in 0..2 {
            let rx = rx.clone();
            let _ = std::thread::Builder::new().name(format!("twitch-badge-{n}")).spawn(move || {
                while let Ok((url, reply)) = rx.recv() {
                    let _ = reply.send_blocking(twitch::http::download(&url));
                }
            });
        }
        tx
    });
    let (reply_tx, reply_rx) = async_channel::bounded(1);
    POOL.try_send((url, reply_tx)).map_err(|_| anyhow!("Cola de imágenes llena"))?;
    reply_rx.recv().await.map_err(|_| anyhow!("Descarga de imagen interrumpida"))?
}

// =====================================================================
// Sesión
// =====================================================================

#[derive(Clone, Debug, PartialEq)]
pub enum Login {
    Idle,
    /// Pidiendo el código de dispositivo.
    Requesting,
    /// Esperando a que el usuario autorice en el navegador.
    Waiting { user_code: String, uri: String },
    /// Autorizado: leyendo el canal y la clave de emisión.
    Finishing,
    Failed(String),
}

/// Nombre, color e insignias propios en el chat (de USERSTATE).
#[derive(Clone)]
struct Me {
    display_name: String,
    color: Option<u32>,
    badges: Vec<BadgeKey>,
}

pub struct Twitch {
    main: WeakEntity<MainView>,
    window: Option<AnyWindowHandle>,
    client: Option<Arc<api::Client>>,
    /// Usuario conectado (copia de `config.twitch`, para no leer `MainView` desde aquí).
    pub user: Option<api::User>,
    /// Cambia al conectar o desconectar: descarta lo que llegue de sesiones anteriores.
    session: u64,
    pub login: Login,
    login_attempt: u64,
    /// La sesión guardada dejó de valer: hay que volver a conectar.
    pub expired: bool,
    irc: Option<chat::ChatHandle>,
    pub chat_status: ChatStatus,
    /// Chat combinado donde se añaden los mensajes.
    chat: Entity<Chat>,
    me: Option<Me>,
    /// Insignias disponibles: (set, versión) → (título, URL). `None` hasta que se cargan.
    badge_info: Option<HashMap<BadgeKey, (String, String)>>,
    /// Emotes globales y del canal (nombre → id), para los mensajes propios.
    emotes: HashMap<String, String>,
    badge_images: HashMap<BadgeKey, Arc<Image>>,
    badge_pending: HashSet<BadgeKey>,
    badge_failed: HashMap<BadgeKey, Instant>,
    /// El token no tiene todos los permisos (sesión de una versión anterior).
    pub missing_scopes: bool,
    pub channel: Option<api::ChannelInfo>,
    /// Aumenta cada vez que llega información del canal nueva.
    pub channel_revision: u64,
    pub channel_busy: bool,
    pub channel_error: Option<String>,
}

impl Twitch {
    pub fn new(main: WeakEntity<MainView>, chat: Entity<Chat>) -> Self {
        Self {
            main,
            window: None,
            client: None,
            user: None,
            session: 0,
            login: Login::Idle,
            login_attempt: 0,
            expired: false,
            irc: None,
            chat_status: ChatStatus::Connecting,
            chat,
            me: None,
            badge_info: None,
            emotes: HashMap::new(),
            badge_images: HashMap::new(),
            badge_pending: HashSet::new(),
            badge_failed: HashMap::new(),
            missing_scopes: false,
            channel: None,
            channel_revision: 0,
            channel_busy: false,
            channel_error: None,
        }
    }

    /// Al abrir la ventana: retoma la sesión guardada, si la hay.
    pub fn start(&mut self, account: Option<TwitchAccount>, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.window = Some(window);
        let Some(account) = account else { return };
        let user = api::User { id: account.user_id, login: account.login, display_name: account.display_name };
        let Some(client_id) = twitch::client_id() else {
            // Sin Client ID no se puede usar la sesión guardada: se ofrece volver a conectar.
            self.user = Some(user);
            self.expired = true;
            self.chat_status = ChatStatus::Disconnected(tr("falta el Client ID de Twitch", "Twitch Client ID missing").into());
            cx.notify();
            return;
        };
        let client = Arc::new(api::Client::new(client_id, account.access_token, account.refresh_token));
        self.begin_session(client, user, false, cx);
    }

    /// Sesión ficticia para los tests de interfaz (sin red).
    #[cfg(test)]
    pub fn fake_session(&mut self, cx: &mut Context<Self>) {
        self.user = Some(api::User { id: "1".into(), login: "midudev".into(), display_name: "midudev".into() });
        self.expired = false;
        self.chat_status = ChatStatus::Connected;
        let message = |login: &str, text: &str, badges: &[&str]| ChatMessage {
            id: format!("{login}-{text}"),
            login: login.into(),
            display_name: login.into(),
            color: (login == "viewer").then_some(0x0000FF),
            text: text.into(),
            action: false,
            badges: badges.iter().map(|b| (b.to_string(), "1".to_string())).collect(),
            emotes: Vec::new(),
            notice: None,
        };
        self.on_chat_event(ChatEvent::Message(message("midudev", "¡Hola a todos!", &["broadcaster"])), cx);
        self.on_chat_event(ChatEvent::Message(message("viewer", "hola midu, un texto bastante largo para que tenga que partirse en varias líneas dentro del panel", &["subscriber", "vip"])), cx);
        self.on_chat_event(ChatEvent::Message(message("troll", "spam", &[])), cx);
        self.on_chat_event(ChatEvent::Notice("viewer se ha suscrito con Prime".into()), cx);
        self.on_chat_event(ChatEvent::Clear(Some("troll".into())), cx);
        self.channel = Some(api::ChannelInfo {
            title: "Programando Midulive".into(),
            game_id: "1469308723".into(),
            game_name: "Software and Game Development".into(),
            broadcaster_language: "es".into(),
            tags: vec!["Español".into(), "programacion".into()],
        });
        self.channel_revision += 1;
        cx.notify();
    }

    fn begin_session(&mut self, client: Arc<api::Client>, user: api::User, fresh: bool, cx: &mut Context<Self>) {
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
                        this.update_main(cx, move |m| m.config.update_twitch_tokens(&access, &refresh));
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
        self.user = Some(user);
        self.expired = false;
        self.me = None;
        self.badge_info = None;
        self.badge_images.clear();
        self.badge_pending.clear();
        self.badge_failed.clear();
        self.badge_failed.clear();
        self.chat.update(cx, |c, cx| c.remove_platform(Platform::Twitch, cx));
        self.start_chat(cx);
        self.load_channel(cx);
        self.load_badges(cx);
        if fresh {
            self.missing_scopes = false;
        }
        // Recién conectada ya está validada y con la clave al día.
        if !fresh {
            self.revalidate(true, cx);
        }
        // Espectadores: sólo se preguntan mientras Midulive emite.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(VIEWERS_EVERY).await;
                let request = this.update(cx, |this, cx| {
                    if this.session != session || this.expired {
                        return None;
                    }
                    let streaming = this.main.upgrade().is_some_and(|m| m.read(cx).engine.is_streaming());
                    Some(this.client.clone().zip(this.user.clone()).filter(|_| streaming))
                });
                let Ok(Some(request)) = request else { break };
                let viewers = match request {
                    Some((client, user)) => blocking(move || client.viewers(&user.id)).await.unwrap_or_else(|e| {
                        log::warn!("Twitch: no se pudieron leer los espectadores: {e:#}");
                        None
                    }),
                    None => None,
                };
                let alive = this
                    .update(cx, |this, cx| {
                        // La consulta puede haber renovado el token (el refresh de
                        // Twitch es de un solo uso): se guarda ya, no al cerrar.
                        this.sync_tokens(cx);
                        if let Some(main) = this.main.upgrade() {
                            main.update(cx, |m, cx| m.set_viewers(Platform::Twitch, viewers, cx));
                        }
                        this.session == session
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(VALIDATE_EVERY).await;
                let alive = this
                    .update(cx, |this, cx| {
                        let alive = this.session == session && !this.expired;
                        if alive {
                            this.revalidate(false, cx);
                        }
                        alive
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Valida el token (renovándolo si hace falta) y, opcionalmente, actualiza la clave de emisión.
    fn revalidate(&mut self, refresh_key: bool, cx: &mut Context<Self>) {
        let (Some(client), Some(user)) = (self.client.clone(), self.user.clone()) else { return };
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || {
                let scopes = client.validate()?;
                let key = if refresh_key { Some(client.stream_key(&user.id)?) } else { None };
                Ok((scopes, key))
            })
            .await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                match result {
                    Ok((scopes, key)) => {
                        this.sync_tokens(cx);
                        this.missing_scopes = !api::missing_scopes(&scopes).is_empty();
                        cx.notify();
                        if let Some(key) = key {
                            this.update_main(cx, |m| apply_stream_key(m, key, false));
                        }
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
        let Some(client_id) = twitch::client_id() else {
            self.login = Login::Failed(
                tr("Falta el Client ID de Twitch (MIDULIVE_TWITCH_CLIENT_ID).", "Twitch Client ID missing (MIDULIVE_TWITCH_CLIENT_ID).")
                    .into(),
            );
            cx.notify();
            return;
        };
        self.login_attempt += 1;
        let attempt = self.login_attempt;
        self.login = Login::Requesting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = run_login(&this, attempt, client_id, cx).await;
            this.update(cx, |this, cx| {
                if this.login_attempt != attempt {
                    return;
                }
                match result {
                    Ok((client, user, key)) => this.finish_login(client, user, key, cx),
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
        self.login_attempt += 1;
        self.login = Login::Idle;
        cx.notify();
    }

    fn finish_login(&mut self, client: Arc<api::Client>, user: api::User, key: String, cx: &mut Context<Self>) {
        let (access_token, refresh_token) = client.tokens();
        let account = TwitchAccount {
            user_id: user.id.clone(),
            login: user.login.clone(),
            display_name: user.display_name.clone(),
            access_token,
            refresh_token,
        };
        self.login = Login::Idle;
        // La clave se configura sola y se abren los paneles de Twitch.
        self.update_main(cx, move |m| {
            m.config.save_twitch_account(account);
            m.config.ui.twitch_panel = true;
            apply_stream_key(m, key, true);
            true
        });
        let name = user.display_name.clone();
        self.begin_session(client, user, true, cx);
        self.toast(
            Notification::success(trf!(
                "Conectado como {name}. La clave de emisión ya está configurada.",
                "Connected as {name}. The stream key is already set up."
            ))
                .title("Twitch"),
            cx,
        );
    }

    pub fn logout(&mut self, cx: &mut Context<Self>) {
        self.session += 1;
        self.login_attempt += 1;
        self.login = Login::Idle;
        self.irc = None;
        if let Some(client) = self.client.take() {
            let (access, _) = client.tokens();
            let client_id = client.client_id.clone();
            ::platform::process::spawn_detached("twitch-revoke", move || api::revoke(&client_id, &access));
        }
        self.user = None;
        self.expired = false;
        self.me = None;
        self.badge_info = None;
        self.badge_images.clear();
        self.badge_pending.clear();
        self.badge_failed.clear();
        self.channel = None;
        self.channel_busy = false;
        self.channel_error = None;
        self.chat.update(cx, |c, cx| c.remove_platform(Platform::Twitch, cx));
        // La clave de emisión se queda en el destino: se puede seguir emitiendo.
        self.update_main(cx, |m| {
            let active_id = m.config.twitch.as_ref().map(|a| a.user_id.clone());
            match active_id {
                Some(id) => m.config.remove_twitch_account(&id),
                None => false,
            }
        });
        cx.notify();
    }

    /// Cambia a otra cuenta de Twitch ya guardada (sin volver a iniciar sesión).
    pub fn switch_account(&mut self, user_id: &str, cx: &mut Context<Self>) {
        let Some(main) = self.main.upgrade() else { return };
        let account = main.read(cx).config.twitch_accounts.iter().find(|a| a.user_id == user_id).cloned();
        let Some(account) = account else { return };
        if self.user.as_ref().is_some_and(|u| u.id == account.user_id) && !self.expired {
            return;
        }
        self.login_attempt += 1;
        self.login = Login::Idle;
        let user = api::User {
            id: account.user_id.clone(),
            login: account.login.clone(),
            display_name: account.display_name.clone(),
        };
        let name = user.display_name.clone();
        let Some(client_id) = twitch::client_id() else {
            self.user = Some(user);
            self.expired = true;
            self.chat_status = ChatStatus::Disconnected(tr("falta el Client ID de Twitch", "Twitch Client ID missing").into());
            cx.notify();
            return;
        };
        let client = Arc::new(api::Client::new(client_id, account.access_token.clone(), account.refresh_token.clone()));
        self.update_main(cx, move |m| {
            m.config.save_twitch_account(account);
            m.config.ui.twitch_panel = true;
            true
        });
        self.begin_session(client, user, false, cx);
        self.toast(
            Notification::success(trf!("Cambiado a {name}.", "Switched to {name}.")).title("Twitch"),
            cx,
        );
    }

    /// Elimina una cuenta guardada de Twitch (si es la activa, cierra su sesión).
    pub fn remove_saved_account(&mut self, user_id: &str, cx: &mut Context<Self>) {
        if self.user.as_ref().is_some_and(|u| u.id == user_id) {
            self.logout(cx);
            return;
        }
        let target = user_id.to_string();
        let Some(main) = self.main.upgrade() else { return };
        if let Some(acc) = main.read(cx).config.twitch_accounts.iter().find(|a| a.user_id == target).cloned()
            && let Some(client_id) = twitch::client_id()
        {
            let token = acc.access_token;
            ::platform::process::spawn_detached("twitch-revoke", move || api::revoke(&client_id, &token));
        }
        self.update_main(cx, move |m| m.config.remove_twitch_account(&target));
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

    /// Guarda en la configuración los tokens renovados.
    pub(super) fn sync_tokens(&self, cx: &mut App) {
        let Some(client) = &self.client else { return };
        let (access, refresh) = client.tokens();
        self.update_main(cx, move |m| m.config.update_twitch_tokens(&access, &refresh));
    }

    fn api_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.sync_tokens(cx);
        if api::needs_login(&error) {
            if !self.expired {
                self.expired = true;
                self.irc = None;
                self.chat_status = ChatStatus::Disconnected(error.to_string());
                self.toast(Notification::warning(error.to_string()).title("Twitch"), cx);
            }
        } else {
            log::warn!("Twitch: {error:#}");
        }
        cx.notify();
    }

    fn toast(&self, notification: Notification, cx: &mut App) {
        let Some(window) = self.window else { return };
        if window.update(cx, |_, window, cx| window.push_notification(notification, cx)).is_err() {
            log::warn!("No se pudo mostrar el aviso de Twitch");
        }
    }

    // ----- chat -----

    fn start_chat(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(user)) = (self.client.clone(), self.user.clone()) else { return };
        let (tx, rx) = combined::events();
        self.irc = Some(chat::connect(client, user.login, tx));
        self.chat_status = ChatStatus::Connecting;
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
                        this.on_chat_batch(batch.drain(..), cx);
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

    #[cfg(test)]
    pub fn on_chat_event(&mut self, event: ChatEvent, cx: &mut Context<Self>) {
        self.on_chat_batch(std::iter::once(event), cx);
    }

    fn on_chat_batch(&mut self, events: impl IntoIterator<Item = ChatEvent>, cx: &mut Context<Self>) {
        let mut lines = Vec::new();
        let mut alerts = Vec::new();
        let flush = |chat: &Entity<Chat>, lines: &mut Vec<Line>, cx: &mut Context<Self>| {
            if !lines.is_empty() {
                let batch = std::mem::take(lines);
                chat.update(cx, |c, cx| c.push_batch(batch, cx));
            }
        };
        for event in events {
            match event {
                ChatEvent::Status(status) => {
                    if status == ChatStatus::Connected {
                        self.sync_tokens(cx);
                    }
                    self.chat_status = status;
                }
                ChatEvent::Message(message) => {
                    for badge in &message.badges {
                        self.ensure_badge(badge, cx);
                    }
                    let alert = message.notice.as_ref().and_then(|(kind, _)| alert_event(*kind));
                    let message = to_message(message);
                    if let Some(event) = alert {
                        alerts.push((event, message.clone()));
                    }
                    lines.push(Line::Message(message));
                }
                ChatEvent::Notice(text) => lines.push(Line::Notice(text)),
                ChatEvent::Clear(Some(login)) => {
                    flush(&self.chat, &mut lines, cx);
                    self.mark_deleted(move |m| m.author == login, cx);
                }
                ChatEvent::Clear(None) => {
                    flush(&self.chat, &mut lines, cx);
                    self.mark_deleted(|_| true, cx);
                    lines.push(Line::Notice(tr("Un moderador ha vaciado el chat de Twitch", "A moderator cleared the Twitch chat").into()));
                }
                ChatEvent::Delete(id) => {
                    flush(&self.chat, &mut lines, cx);
                    self.mark_deleted(move |m| m.id == id, cx);
                }
                ChatEvent::Me { display_name, color, badges } => {
                    for badge in &badges {
                        self.ensure_badge(badge, cx);
                    }
                    self.me = Some(Me { display_name, color, badges });
                }
                ChatEvent::Expired => {
                    flush(&self.chat, &mut lines, cx);
                    self.api_error(api::NeedsLogin.into(), cx);
                }
            }
        }
        flush(&self.chat, &mut lines, cx);
        if !alerts.is_empty() {
            self.chat.update(cx, |c, cx| c.queue_twitch_alerts(alerts, cx));
        }
    }

    fn push(&mut self, line: Line, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.push(line, cx));
    }

    /// Borra (marca como eliminados) mensajes de Twitch.
    fn mark_deleted(&mut self, matches: impl Fn(&combined::Message) -> bool + 'static, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.mark_deleted(|m| m.platform == Platform::Twitch && matches(m), cx));
    }

    /// Envía un mensaje al chat o ejecuta un comando («/ban», «/slow»…).
    /// Devuelve si se ha enviado (para vaciar el campo).
    pub fn send_chat(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let text = text.trim();
        if text.is_empty() || self.user.is_none() {
            return false;
        }
        let command = match commands::parse(text) {
            Ok(command) => command,
            Err(error) => {
                self.push(Line::Error(error), cx);
                cx.notify();
                return false;
            }
        };
        match command {
            None => self.send_message(text, false, cx),
            Some(Command::Me(action)) => self.send_message(&action, true, cx),
            Some(command) => {
                self.run_command(command, cx);
                true
            }
        }
    }

    /// Twitch no devuelve los mensajes propios: se añaden a la lista al momento.
    fn send_message(&mut self, text: &str, action: bool, cx: &mut Context<Self>) -> bool {
        let (Some(chat), Some(user)) = (&self.irc, &self.user) else { return false };
        if self.chat_status != ChatStatus::Connected {
            return false;
        }
        if !chat.send(if action { format!("/me {text}") } else { text.to_string() }) {
            self.push(Line::Error(tr("Twitch: no se pudo encolar el mensaje", "Twitch: couldn't queue the message").into()), cx);
            return false;
        }
        let me = self.me.clone().unwrap_or_else(|| Me {
            display_name: user.display_name.clone(),
            color: None,
            badges: vec![("broadcaster".into(), "1".into())],
        });
        let message = ChatMessage {
            id: String::new(),
            login: user.login.clone(),
            display_name: me.display_name,
            color: me.color,
            text: text.to_string(),
            action,
            badges: me.badges,
            emotes: combined::words(text)
                .filter_map(|range| Some((range.clone(), self.emotes.get(&text[range])?.clone())))
                .collect(),
            notice: None,
        };
        self.push(Line::Message(to_message(message)), cx);
        cx.notify();
        true
    }

    fn run_command(&mut self, command: Command, cx: &mut Context<Self>) {
        let (Some(client), Some(user)) = (self.client.clone(), self.user.clone()) else {
            self.push(Line::Error(tr("Vuelve a conectar Twitch para usar los comandos", "Reconnect Twitch to use commands").into()), cx);
            cx.notify();
            return;
        };
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.run_command(&user.id, &command)).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                match result {
                    Ok(done) => {
                        this.sync_tokens(cx);
                        this.push(Line::Notice(done), cx);
                    }
                    Err(e) => {
                        this.push(Line::Error(format!("{e:#}")), cx);
                        this.api_error(e, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ----- insignias -----

    fn load_badges(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(user)) = (self.client.clone(), self.user.clone()) else { return };
        let session = self.session;
        let (emote_client, emote_user) = (client.clone(), user.id.clone());
        cx.spawn(async move |this, cx| match blocking(move || emote_client.emotes(&emote_user)).await {
            Ok(emotes) => {
                this.update(cx, |this, _| {
                    if this.session == session {
                        this.emotes = emotes;
                    }
                })
                .ok();
            }
            Err(e) => log::warn!("Emotes de Twitch: {e:#}"),
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.badges(&user.id)).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                match result {
                    Ok(info) => {
                        this.badge_info = Some(info);
                        // Las insignias de los mensajes ya recibidos.
                        let pending: Vec<BadgeKey> = this
                            .chat
                            .read(cx)
                            .lines()
                            .iter()
                            .filter_map(|l| match &l.line {
                                Line::Message(m) if m.platform == Platform::Twitch => Some(m.badges.clone()),
                                _ => None,
                            })
                            .flatten()
                            .filter_map(|b| match b {
                                Badge::Twitch(key) => Some(key),
                                _ => None,
                            })
                            .chain(this.me.iter().flat_map(|me| me.badges.clone()))
                            .collect();
                        for badge in &pending {
                            this.ensure_badge(badge, cx);
                        }
                        // Las desconocidas dejan de ocupar sitio: cambia la altura de algunas filas.
                        let scroller = this.chat.read(cx).scroller.clone();
                        scroller.update(cx, |s, cx| s.remeasure(cx));
                    }
                    Err(e) => log::warn!("Insignias de Twitch: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn client(&self) -> Option<Arc<api::Client>> {
        self.client.clone()
    }

    /// Descarga la imagen de una insignia la primera vez que aparece.
    fn ensure_badge(&mut self, key: &BadgeKey, cx: &mut Context<Self>) {
        if self.badge_images.contains_key(key) || self.badge_pending.contains(key) {
            return;
        }
        if self.badge_failed.get(key).is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
            return;
        }
        let Some((_, url)) = self.badge_info.as_ref().and_then(|info| info.get(key)).cloned() else { return };
        self.badge_pending.insert(key.clone());
        let key = key.clone();
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = download_image(url).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                this.badge_pending.remove(&key);
                match result {
                    Ok(bytes) => {
                        this.badge_failed.remove(&key);
                        this.badge_images.insert(key, Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
                        cx.notify();
                    }
                    Err(e) => {
                        this.badge_failed.insert(key, Instant::now());
                        log::warn!("Insignia de Twitch: {e:#}");
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// `None`: la insignia no existe (no se pinta). `Some(None)`: aún se está cargando.
    pub fn badge(&self, key: &BadgeKey) -> Option<(Option<Arc<Image>>, String)> {
        match &self.badge_info {
            None => Some((None, String::new())),
            Some(info) => {
                let (title, _) = info.get(key)?;
                Some((self.badge_images.get(key).cloned(), title.clone()))
            }
        }
    }

    // ----- información del canal -----

    pub fn load_channel(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(user)) = (self.client.clone(), self.user.clone()) else { return };
        self.channel_busy = true;
        self.channel_error = None;
        cx.notify();
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.channel(&user.id)).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                this.channel_busy = false;
                match result {
                    Ok(info) => {
                        this.channel = Some(info);
                        this.channel_revision += 1;
                        this.sync_tokens(cx);
                    }
                    Err(e) => {
                        this.channel_error = Some(format!("{e:#}"));
                        this.api_error(e, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn save_channel(&mut self, info: api::ChannelInfo, cx: &mut Context<Self>) {
        let (Some(client), Some(user)) = (self.client.clone(), self.user.clone()) else { return };
        self.channel_busy = true;
        self.channel_error = None;
        cx.notify();
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let sent = info.clone();
            let result = blocking(move || client.update_channel(&user.id, &sent)).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                this.channel_busy = false;
                match result {
                    Ok(()) => {
                        this.channel = Some(info);
                        this.channel_revision += 1;
                        this.sync_tokens(cx);
                        this.toast(Notification::success(tr("Información del stream actualizada", "Stream info updated")).title("Twitch"), cx);
                    }
                    Err(e) => {
                        this.channel_error = Some(format!("{e:#}"));
                        this.api_error(e, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn search_categories(
        &self,
        query: String,
    ) -> Option<impl Future<Output = anyhow::Result<Vec<api::Category>>> + use<>> {
        let client = self.client.clone()?;
        Some(blocking(move || client.search_categories(&query)))
    }
}

/// Flujo de código de dispositivo: pide el código, abre el navegador y espera
/// a que el usuario autorice. Devuelve el cliente, el usuario y su clave de emisión.
async fn run_login(
    this: &WeakEntity<Twitch>,
    attempt: u64,
    client_id: String,
    cx: &mut AsyncApp,
) -> anyhow::Result<(Arc<api::Client>, api::User, String)> {
    let id = client_id.clone();
    let code = blocking(move || api::start_device_flow(&id)).await?;
    let still_active = this.update(cx, |this, cx| {
        if this.login_attempt != attempt {
            return false;
        }
        this.login = Login::Waiting { user_code: code.user_code.clone(), uri: code.verification_uri.clone() };
        cx.open_url(&code.verification_uri);
        cx.notify();
        true
    })?;
    if !still_active {
        bail!(tr("Cancelado", "Cancelled"));
    }
    let deadline = Instant::now() + Duration::from_secs(code.expires_in.max(60));
    let interval = Duration::from_secs(code.interval.clamp(1, 30));
    let tokens = loop {
        cx.background_executor().timer(interval).await;
        if !this.update(cx, |this, _| this.login_attempt == attempt)? {
            bail!(tr("Cancelado", "Cancelled"));
        }
        if Instant::now() > deadline {
            bail!(tr("El código ha caducado. Vuelve a intentarlo.", "The code has expired. Try again."));
        }
        let (id, device_code) = (client_id.clone(), code.device_code.clone());
        match blocking(move || api::poll_device(&id, &device_code)).await? {
            api::DevicePoll::Pending => continue,
            api::DevicePoll::Done(tokens) => break tokens,
        }
    };
    this.update(cx, |this, cx| {
        this.login = Login::Finishing;
        cx.notify();
    })?;
    let client = Arc::new(api::Client::new(client_id, tokens.access_token, tokens.refresh_token));
    let c = client.clone();
    let (user, key) = blocking(move || {
        let user = c.user()?;
        let key = c.stream_key(&user.id)?;
        Ok((user, key))
    })
    .await?;
    Ok((client, user, key))
}

/// Qué alerta merece un aviso de Twitch, si alguna.
fn alert_event(kind: NoticeKind) -> Option<TwitchAlertEvent> {
    match kind {
        NoticeKind::Subscription { renewal: false } => Some(TwitchAlertEvent::Subscription),
        NoticeKind::Subscription { renewal: true } => Some(TwitchAlertEvent::Resubscription),
        NoticeKind::Gift { bundled: false } => Some(TwitchAlertEvent::Gift),
        _ => None,
    }
}

/// Mensaje de Twitch en el formato del chat combinado.
fn to_message(m: ChatMessage) -> combined::Message {
    combined::Message {
        platform: Platform::Twitch,
        id: m.id,
        author: m.login,
        name: m.display_name,
        color: m.color,
        text: m.text,
        action: m.action,
        badges: m.badges.into_iter().map(Badge::Twitch).collect(),
        label: m.notice.map(|(kind, text)| combined::Label {
            icon: match kind {
                NoticeKind::Announcement => AppIcon::Megaphone,
                NoticeKind::Subscription { .. } => AppIcon::Star,
                NoticeKind::Gift { .. } => AppIcon::Gift,
                NoticeKind::Raid => AppIcon::Users,
                NoticeKind::Streak => AppIcon::Flame,
                NoticeKind::Other => AppIcon::Sparkles,
            },
            text,
            color: 0xBF94FF,
        }),
        super_chat: None,
        emotes: m
            .emotes
            .into_iter()
            .map(|(range, id)| combined::Emote {
                range,
                url: format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/static/dark/3.0"),
            })
            .collect(),
        avatar: None,
    }
}

/// Pone la clave en el destino Twitch (lo crea si no existe). Tras iniciar sesión, además lo activa.
fn apply_stream_key(m: &mut MainView, key: String, enable: bool) -> bool {
    let primary = m.config.primary_destination(Platform::Twitch).map(|d| d.id);
    let ix = match m.config.destinations.iter().position(|d| Some(d.id) == primary) {
        Some(ix) => ix,
        None => {
            m.config.destinations.push(Destination::new(Platform::Twitch));
            m.config.destinations.len() - 1
        }
    };
    let dest = &mut m.config.destinations[ix];
    let changed = dest.key != key || (enable && !dest.enabled);
    if dest.server.trim().is_empty() {
        dest.server = Platform::Twitch.default_server().into();
    }
    dest.key = key;
    if enable {
        dest.enabled = true;
    }
    changed
}

// =====================================================================
// Ajustes → Emisión: bloque «Conectar con Twitch»
// =====================================================================

pub fn status_box(color: Hsla, cx: &App) -> Div {
    h_flex().gap_2().px_3().py_2().rounded(cx.theme().radius).bg(color.opacity(0.1))
}

pub fn settings_block(twitch: &Entity<Twitch>, main: &Entity<MainView>, cx: &App) -> AnyElement {
    let t = twitch.read(cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let act = |f: fn(&mut Twitch, &mut Context<Twitch>)| {
        let twitch = twitch.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| twitch.update(cx, |t, cx| f(t, cx))
    };
    if twitch::client_id().is_none() {
        return div()
            .text_xs()
            .text_color(muted)
            .child(tr(
                "Para iniciar sesión con Twitch hace falta el Client ID de una aplicación registrada en \
                 dev.twitch.tv/console (tipo de cliente «Público»), en MIDULIVE_TWITCH_CLIENT_ID o, al compilar, en .env.local.",
                "Signing in with Twitch requires the Client ID of an app registered at \
                 dev.twitch.tv/console (client type “Public”), in MIDULIVE_TWITCH_CLIENT_ID or, at build time, in .env.local.",
            ))
            .into_any_element();
    }
    // Con la sesión caducada, al volver a conectar se muestra el proceso de inicio de sesión.
    let relogging = (t.expired || t.missing_scopes) && t.login != Login::Idle;
    if let Some(user) = t.user.as_ref().filter(|_| !relogging) {
        let (color, title, detail) = if t.expired {
            (
                palette::warn(),
                trf!("La sesión de {} ha caducado", "{}'s session has expired", user.display_name),
                tr("Vuelve a conectar para usar el chat y la información del stream.", "Reconnect to use the chat and stream info."),
            )
        } else if t.missing_scopes {
            (
                palette::warn(),
                trf!("Conectado como {}", "Connected as {}", user.display_name),
                tr(
                    "Vuelve a conectar para conceder los permisos de los comandos del chat (/ban, /slow, /raid…).",
                    "Reconnect to grant the permissions for chat commands (/ban, /slow, /raid…).",
                ),
            )
        } else {
            (
                palette::ok(),
                trf!("Conectado como {}", "Connected as {}", user.display_name),
                tr("La clave de emisión se obtiene de tu cuenta.", "The stream key comes from your account."),
            )
        };
        let show_panel = {
            let main = main.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                main.update(cx, |m, cx| {
                    m.config.ui.twitch_panel = true;
                    m.settings_changed(cx);
                })
            }
        };
        let badges = {
            let main = main.clone();
            h_flex()
                .gap_2()
                .child(div().flex_1().text_sm().child(tr("Mostrar las insignias de Twitch en el chat", "Show Twitch badges in the chat")))
                .child(Switch::new("twitch-badges").small().checked(main.read(cx).config.ui.twitch_badges).on_change(
                    move |on, _, cx| {
                        let on = *on;
                        main.update(cx, |m, cx| {
                            m.config.ui.twitch_badges = on;
                            m.chat_look_changed(cx);
                        })
                    },
                ))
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
            .when(t.expired || t.missing_scopes, |el| {
                el.child(
                    Button::new("twitch-relogin").primary().small().label(tr("Volver a conectar", "Reconnect")).on_click(act(Twitch::begin_login)),
                )
            })
            .when(!t.expired, |el| {
                el.child(
                    Button::new("twitch-show-panel")
                        .ghost()
                        .small()
                        .icon(lucide("panel-right"))
                        .tooltip(tr("Mostrar el panel de Twitch", "Show the Twitch panel"))
                        .on_click(show_panel),
                )
            })
            .child(Button::new("twitch-logout").ghost().small().label(tr("Desconectar", "Disconnect")).on_click(act(Twitch::logout)));

        let saved_accounts = main.read(cx).config.twitch_accounts.clone();
        let active_id = user.id.clone();
        let switcher = {
            let mut row = h_flex().gap_1p5().flex_wrap().items_center();
            if saved_accounts.len() > 1 {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Cambiar cuenta:", "Switch account:")),
                );
                for (i, acc) in saved_accounts.iter().enumerate() {
                    let is_active = acc.user_id == active_id;
                    let uid = acc.user_id.clone();
                    let twitch_sw = twitch.clone();
                    let label = acc.display_name.clone();
                    let btn = Button::new(("twitch-acc", i))
                        .xsmall()
                        .when(is_active, |b| b.primary())
                        .when(!is_active, |b| b.outline())
                        .label(label)
                        .on_click(move |_, _, cx| {
                            twitch_sw.update(cx, |t, cx| t.switch_account(&uid, cx));
                        });
                    row = row.child(btn);
                    if !is_active {
                        let uid_rm = acc.user_id.clone();
                        let twitch_rm = twitch.clone();
                        row = row.child(
                            Button::new(("twitch-acc-rm", i))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .tooltip(tr("Quitar cuenta guardada", "Remove saved account"))
                                .on_click(move |_, _, cx| {
                                    twitch_rm.update(cx, |t, cx| t.remove_saved_account(&uid_rm, cx));
                                }),
                        );
                    }
                }
            }
            if matches!(t.login, Login::Idle | Login::Failed(_)) {
                row = row.child(
                    Button::new("twitch-add-account")
                        .xsmall()
                        .outline()
                        .icon(IconName::Plus)
                        .label(tr("Añadir otra cuenta", "Add another account"))
                        .on_click(act(Twitch::begin_login)),
                );
            }
            row
        };
        let extra_login: Option<AnyElement> = match &t.login {
            Login::Requesting => Some(
                h_flex()
                    .child(
                        Button::new("twitch-add-loading")
                            .primary()
                            .small()
                            .loading(true)
                            .label(tr("Conectando con Twitch…", "Connecting to Twitch…"))
                            .disabled(true),
                    )
                    .into_any_element(),
            ),
            Login::Waiting { user_code, uri } => {
                let (code, uri) = (user_code.clone(), uri.clone());
                Some(
                    v_flex()
                        .gap_2()
                        .px_3()
                        .py_2p5()
                        .rounded(theme.radius)
                        .bg(palette::accent().opacity(0.1))
                        .child(div().text_sm().child(tr(
                            "Autoriza CachyCast con tu otra cuenta de Twitch en el navegador.",
                            "Authorize CachyCast with your other Twitch account in the browser.",
                        )))
                        .child(
                            h_flex()
                                .gap_3()
                                .child(div().text_xs().text_color(muted).child(tr("Código:", "Code:")))
                                .child(div().text_lg().font_bold().font_family("Menlo").child(code.clone())),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("twitch-add-open")
                                        .outline()
                                        .small()
                                        .icon(lucide("external-link"))
                                        .label(tr("Abrir de nuevo", "Open again"))
                                        .on_click(move |_, _, cx| cx.open_url(&uri)),
                                )
                                .child(
                                    Button::new("twitch-add-copy")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Copy)
                                        .label(tr("Copiar código", "Copy code"))
                                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.clone()))),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new("twitch-add-cancel")
                                        .ghost()
                                        .small()
                                        .label(tr("Cancelar", "Cancel"))
                                        .on_click(act(Twitch::cancel_login)),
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
            .child(badges)
            .into_any_element();
    }
    let connect = |label: &'static str| {
        Button::new("twitch-login").primary().small().icon(AppIcon::LogIn.icon()).label(label).on_click(act(Twitch::begin_login))
    };
    match &t.login {
        Login::Idle | Login::Failed(_) => v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_3()
                    .child(connect(tr("Conectar con Twitch", "Connect to Twitch")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(tr(
                                "Configura la clave sola y abre el chat y la información del stream. O pega la clave a mano:",
                                "Sets up the stream key for you and opens the chat and stream info. Or paste the key manually:",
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
        Login::Requesting => h_flex()
            .child(Button::new("twitch-login").primary().small().loading(true).label(tr("Conectando con Twitch…", "Connecting to Twitch…")).disabled(true))
            .into_any_element(),
        Login::Waiting { user_code, uri } => {
            let (code, uri) = (user_code.clone(), uri.clone());
            v_flex()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded(theme.radius)
                .bg(palette::accent().opacity(0.1))
                .child(div().text_sm().child(tr(
                    "Autoriza CachyCast en la pestaña que se ha abierto en tu navegador.",
                    "Authorize CachyCast in the tab that opened in your browser.",
                )))
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().text_xs().text_color(muted).child(tr("Si te lo pide, introduce el código:", "If asked, enter the code:")))
                        .child(div().text_lg().font_bold().font_family("Menlo").child(code.clone())),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("twitch-open").outline().small().icon(lucide("external-link")).label(tr("Abrir de nuevo", "Open again")).on_click(
                                move |_, _, cx| cx.open_url(&uri),
                            ),
                        )
                        .child(Button::new("twitch-copy").ghost().small().icon(IconName::Copy).label(tr("Copiar código", "Copy code")).on_click(
                            move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.clone())),
                        ))
                        .child(div().flex_1())
                        .child(Button::new("twitch-cancel").ghost().small().label(tr("Cancelar", "Cancel")).on_click(act(Twitch::cancel_login))),
                )
                .into_any_element()
        }
        Login::Finishing => status_box(palette::accent(), cx)
            .child(div().text_sm().child(tr(
                "Autorizado. Obteniendo tu canal y la clave de emisión…",
                "Authorized. Getting your channel and stream key…",
            )))
            .into_any_element(),
    }
}

