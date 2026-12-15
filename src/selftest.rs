//! Prueba de extremo a extremo sin UI: compone, codifica, graba y emite.
//! Uso: midulive --selftest [rtmp://127.0.0.1:1935/live clave] [--hevc] [--secs N] [--video RUTA]
//! (con --vertical y --late-vertical, el destino vertical entra y sale en pleno directo)
//! [--resync] resincroniza dos veces durante la emisión de prueba.
//! [--chat MS] añade la fuente «Chat» con un mensaje cada MS milisegundos (0 = sin mensajes).
//! [--browser URL] [--effects] [--remove-bg] [--vertical] [--transition] [--snapshot RUTA.png]
//! [--measure-metal] tiempo GPU acumulado en ns y número de previews escalados.
//! [--image RUTA] añade un logo, [--cover] tapa el vídeo, [--reveal] quita la cartela a mitad, [--browser-adaptive] espacia capturas.
//! [--show-notifications] captura la pantalla sin ocultar los avisos de macOS.

use crate::config::{Config, Destination, EncoderKind, Platform, Scene, Source, SourceKind};
use crate::engine::Engine;
use std::time::Duration;

pub fn run(args: &[String]) -> i32 {
    use crate::engine::compositor::{MEASURE_METAL, METAL_NS, SCALED_PREVIEWS};
    use std::sync::atomic::Ordering::Relaxed;
    let measure = args.iter().any(|a| a == "--measure-metal");
    MEASURE_METAL.store(measure, Relaxed);
    let mut config = Config::default();
    let (width, height, fps, kbps) = if args.iter().any(|a| a == "--1080p60") {
        (1920, 1080, 60, 6000)
    } else if args.iter().any(|a| a == "--1080p30") {
        (1920, 1080, 30, 10_000)
    } else {
        (1280, 720, 30, 2500)
    };
    config.video.width = width;
    config.video.height = height;
    config.video.fps = fps;
    config.output.video_bitrate_kbps = kbps;
    config.output.record_dir = std::env::temp_dir().join("midulive-selftest").to_string_lossy().to_string();
    config.audio.mic_enabled = false;
    config.audio.system_enabled = false;
    // Para comparar el coste de ocultar los avisos de macOS en la captura.
    config.hide_notifications = !args.iter().any(|a| a == "--show-notifications");
    if args.iter().any(|a| a == "--hevc") {
        config.output.encoder = EncoderKind::HevcHardware;
    }
    if args.iter().any(|a| a == "--software") {
        config.output.encoder = EncoderKind::H264Software;
    }
    let secs: u64 = args
        .iter()
        .position(|a| a == "--secs")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(4);
    let rtmp: Vec<&String> = args.iter().filter(|a| a.starts_with("rtmp")).collect();

    let canvas = (config.video.width, config.video.height);
    let mut scene = Scene::new("Selftest");
    scene.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0x1E3A8A }, canvas));
    let mut bar = Source::new("Barra", SourceKind::Color { rgb: 0xFF0000 }, canvas);
    (bar.x, bar.y, bar.w, bar.h) = (0.0, 0.0, 200.0, 200.0);
    scene.sources.push(bar);
    let text = SourceKind::Text { text: "Midulive selftest".into(), size: 96.0, rgb: 0xFFFFFF };
    scene.sources.push(Source::new("Texto", text, canvas));
    if args.iter().any(|a| a == "--demo-config") {
        // Genera un perfil de demostración en MIDULIVE_CONFIG_DIR (para capturas y pruebas de UI).
        let mut demo = Config::default();
        let canvas = (demo.video.width, demo.video.height);
        let scene = &mut demo.scenes[0];
        scene.name = "Directo".into();
        scene.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0x141B3A }, canvas));
        let mut title = Source::new(
            "Título",
            SourceKind::Text { text: "Midulive en directo".into(), size: 120.0, rgb: 0xFFFFFF },
            canvas,
        );
        (title.x, title.y, title.w, title.h) = (120.0, 120.0, 1200.0, 160.0);
        scene.sources.push(title);
        let mut bar = Source::new("Barra", SourceKind::Color { rgb: 0x7C6CFF }, canvas);
        (bar.x, bar.y, bar.w, bar.h) = (120.0, 300.0, 420.0, 14.0);
        scene.sources.push(bar);
        let camera = value_of_arg(args, "--camera-id").unwrap_or_default();
        scene.sources.push(Source::new("Cámara", SourceKind::Camera { device_id: camera }, canvas));
        let mut second = Scene::new("Pausa");
        second.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0x0F172A }, canvas));
        demo.scenes.push(second);
        for (i, url) in rtmp.iter().enumerate() {
            if let Some(dest) = demo.destinations.get_mut(i) {
                dest.server = (*url).clone();
                dest.key = "selftest".into();
                dest.enabled = true;
            }
        }
        demo.output.record_dir = config.output.record_dir.clone();
        return match demo.save() {
            Ok(()) => {
                println!("perfil escrito en {}", Config::path().display());
                0
            }
            Err(e) => {
                eprintln!("FALLO: {e}");
                1
            }
        };
    }
    if args.iter().any(|a| a == "--probe") {
        return probe_platforms();
    }
    if args.iter().any(|a| a == "--list") {
        use crate::engine::devices;
        println!("permiso de pantalla: {}", devices::screen_permission());
        println!("contenido: {:#?}", devices::list_shareable());
        println!("cámaras: {:?}", devices::list_cameras());
        println!("micrófonos: {:?}", devices::list_microphones());
        return 0;
    }
    if args.iter().any(|a| a == "--display") {
        // La pantalla pedida o la primera que ofrezca ScreenCaptureKit (puede no
        // estar la principal: dormida o apagada).
        use crate::engine::devices;
        let display_id = args.iter().position(|a| a == "--display-id").and_then(|i| args.get(i + 1)?.parse().ok())
            .or_else(|| devices::list_shareable().displays.first().map(|d| d.id))
            .unwrap_or_else(devices::main_display_id);
        let display = SourceKind::Display { display_id, show_cursor: true, uuid: None };
        let mut src = Source::new("Pantalla", display, canvas);
        (src.x, src.y, src.w, src.h) = (320.0, 180.0, 640.0, 360.0);
        scene.sources.push(src);
        config.audio.system_enabled = true;
    }
    if let Some(id) = args.iter().position(|a| a == "--window").and_then(|i| args.get(i + 1)) {
        let window = SourceKind::Window { window_id: id.parse().unwrap_or(0), title: String::new() };
        let mut src = Source::new("Ventana", window, canvas);
        (src.x, src.y, src.w, src.h) = (320.0, 240.0, 900.0, 440.0);
        scene.sources.push(src);
    }
    let value_of = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if args.iter().any(|a| a == "--camera") {
        let device_id = value_of("--camera-id").unwrap_or_default();
        scene.sources.push(Source::new("Cámara", SourceKind::Camera { device_id }, canvas));
    }
    if let Some(path) = value_of("--video") {
        // Vídeo en bucle en el cuadrante inferior derecho; su audio sustituye al tono de prueba.
        let mut src = Source::new("Vídeo", SourceKind::Video { path, looping: true, muted: false }, canvas);
        (src.x, src.y, src.w, src.h) = (640.0, 360.0, 640.0, 360.0);
        scene.sources.push(src);
    }
    if let Some(path) = value_of("--image") {
        let mut src = Source::new("Logo", SourceKind::Image { path }, canvas);
        src.set_rect((30., 30., 320., 320.));
        scene.sources.push(src);
    }
    let reveal = args.iter().any(|a| a == "--reveal");
    let mut cover_id = None;
    if reveal || args.iter().any(|a| a == "--cover") {
        let cover = Source::new("Cartela", SourceKind::Color { rgb: 0x166534 }, canvas);
        cover_id = Some(cover.id);
        scene.sources.push(cover);
    }
    if args.iter().any(|a| a == "--countdown") {
        // Cuenta atrás de 3 s que arranca ya: permite ver el cambio de texto cada segundo.
        let mut countdown = crate::config::Countdown { duration_secs: 3, ..Default::default() };
        countdown.style.prefix = "Empezamos en".into();
        countdown.style.end_text = "¡Empezamos!".into();
        countdown.start(crate::config::now_ms());
        let mut src = Source::new("Cuenta atrás", SourceKind::Countdown(countdown.clone()), canvas);
        if let Some((w, h)) = crate::engine::compositor::countdown_size(&countdown) {
            let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
            src.set_rect((((cw - w) / 2.).round(), ((ch - h) / 2.).round(), w, h));
        }
        scene.sources.push(src);
    }
    if let Some(url) = value_of("--browser") {
        let mut browser = crate::config::BrowserSource { url, width: 1280, height: 720, ..Default::default() };
        if let Some(fps) = value_of("--browser-fps").and_then(|v| v.parse().ok()) {
            browser.fps = fps;
        }
        browser.adaptive_fps = args.iter().any(|a| a == "--browser-adaptive");
        scene.sources.push(Source::new("Navegador", SourceKind::Browser(browser), canvas));
    }
    let chat_ms: Option<u64> = value_of("--chat").and_then(|v| v.parse().ok());
    if chat_ms.is_some() {
        scene.sources.push(Source::new("Chat", SourceKind::ChatFeed(Default::default()), canvas));
    }
    // Efectos sobre la cámara o el vídeo: círculo con borde y sombra, y quitar el fondo.
    for source in scene.sources.iter_mut().filter(|s| s.kind.supports_background_removal()) {
        if args.iter().any(|a| a == "--effects") {
            source.effects.mask = crate::config::Mask::Circle;
            source.effects.border_width = 8.0;
            source.effects.border_rgb = 0x7C6CFF;
            source.effects.shadow = true;
        }
        source.effects.remove_background = args.iter().any(|a| a == "--remove-bg");
    }
    if args.iter().any(|a| a == "--mic") {
        config.audio.mic_enabled = true;
        config.audio.mic_device = value_of("--mic-id");
    }
    if args.iter().any(|a| a == "--vertical") {
        config.vertical.enabled = true;
        config.vertical.width = height;
        config.vertical.height = width;
        config.vertical.bitrate_kbps = kbps;
    }
    config.active_scene = scene.id;
    config.scenes = vec![scene];
    config.ensure_vertical_layouts();

    config.destinations.clear();
    for (i, url) in rtmp.iter().enumerate() {
        let mut dest = Destination::new(Platform::Custom);
        dest.name = format!("Destino {}", i + 1);
        dest.server = (*url).clone();
        dest.key = "selftest".into();
        dest.enabled = true;
        // Con --vertical, el último destino recibe el lienzo vertical.
        if config.vertical.enabled && i + 1 == rtmp.len() {
            dest.canvas = crate::config::Canvas::Vertical;
        }
        config.destinations.push(dest);
    }
    let snapshot = value_of("--snapshot");
    let preview_canvas =
        if config.vertical.enabled && args.iter().any(|a| a == "--preview-vertical") { crate::config::Canvas::Vertical } else { crate::config::Canvas::Main };

    let (engine, _preview_rx) = Engine::new(&config);
    engine.set_transition(config.transition.clone());
    engine.set_preview_canvases(&[preview_canvas]);
    let size = config.canvas_size(preview_canvas);
    engine.set_preview_size(preview_canvas, size.0, size.1);
    if let Some(ms) = chat_ms.filter(|ms| *ms > 0) {
        let engine = engine.clone();
        std::thread::spawn(move || {
            let mut messages = std::collections::VecDeque::new();
            for key in 1..u64::MAX {
                let platform = if key % 2 == 0 { Platform::Twitch } else { Platform::YouTube };
                let text = format!("Mensaje número {key} {}", "del chat de prueba ".repeat(key as usize % 5));
                let content = crate::config::ChatHighlight { key, name: "espectador".into(), color: 0xFF8FB1, text, ..Default::default() };
                messages.push_back(crate::config::ChatMessage { platform, content: content.into() });
                if messages.len() > 100 {
                    messages.pop_front();
                }
                engine.set_chat_messages(messages.iter().cloned().collect());
                std::thread::sleep(Duration::from_millis(ms));
            }
        });
    }
    // Señal de audio de prueba: tono de 440 Hz.
    let mic = engine.mixer().mic.clone();
    let tone = !config.audio.mic_enabled && value_of("--video").is_none();
    std::thread::spawn(move || {
        if !tone {
            return;
        }
        let mut n = 0u64;
        loop {
            let block: Vec<f32> = (0..480)
                .map(|i| (((n + i) as f32 / 48000.0) * 440.0 * std::f32::consts::TAU).sin() * 0.3)
                .collect();
            n += 480;
            mic.push_interleaved(&block, 1, None);
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    // Con el preview ya a la vista, como en la app.
    engine.preview_seen();
    std::thread::sleep(Duration::from_millis(300));
    if chat_ms.is_some() && let Some(path) = value_of("--snapshot") {
        save_png(engine.preview_frame(preview_canvas), &path.replace(".png", "-antes.png"));
    }
    let path = match engine.start_record(&config) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("FALLO start_record: {e:#}");
            return 1;
        }
    };
    // --late-vertical: el destino vertical se suma a un tercio de la prueba y se
    // quita a dos tercios, con la emisión en marcha (como el interruptor de la app).
    let late = args.iter().any(|a| a == "--late-vertical") && config.vertical.enabled && config.destinations.len() > 1;
    let late_dest = late.then(|| config.destinations.last().cloned()).flatten();
    if let Some(dest) = &late_dest {
        config.destinations.last_mut().unwrap().enabled = false;
        println!("destino tardío: {}", dest.name);
    }
    if !config.destinations.is_empty() {
        if let Err(e) = engine.start_stream(&config) {
            eprintln!("FALLO start_stream: {e:#}");
            return 1;
        }
    }
    let resync = args.iter().any(|a| a == "--resync");
    let transition = args.iter().any(|a| a == "--transition");
    let start = std::time::Instant::now();
    for i in 0..secs {
        for _ in 0..10 {
            // Mantiene vivo el preview (en la app lo marca la ventana al pintarse).
            engine.preview_seen();
            std::thread::sleep(Duration::from_millis(100));
        }
        // Como la interfaz cada segundo: reabre cámaras y micro caídos o colgados.
        engine.check_audio_devices();
        if resync && (i + 1 == secs / 3 || i + 1 == secs * 2 / 3) {
            if !engine.resync_stream() {
                eprintln!("FALLO: ningún destino conectado para resincronizar");
                return 1;
            }
            println!("t={}s resincronización solicitada", i + 1);
        }
        // A mitad de prueba se cambia la escena para verificar la recomposición en vivo.
        if i == secs / 2 {
            let mut scene = config.scenes[0].clone();
            scene.sources[0].kind = SourceKind::Color { rgb: 0x166534 };
            if reveal {
                scene.sources.retain(|source| Some(source.id) != cover_id);
            }
            if transition {
                // Otra escena: el cambio pasa por la transición (fundido de 300 ms).
                scene.id = crate::config::new_id();
                engine.set_scene(&scene);
                std::thread::sleep(Duration::from_millis(150));
                println!("en transición: {}", engine.in_transition());
                if let Some(path) = &snapshot {
                    let path = path.replace(".png", "-transicion.png");
                    save_png(engine.preview_frame(preview_canvas), &path);
                }
            } else {
                engine.set_scene(&scene);
            }
        }
        if let Some(dest) = &late_dest {
            if i == secs / 3 {
                match engine.add_destination(dest, &config) {
                    Ok(()) => println!("t={}s + {} (en directo)", i + 1, dest.name),
                    Err(e) => {
                        eprintln!("FALLO add_destination: {e:#}");
                        return 1;
                    }
                }
            }
            if i == secs * 2 / 3 {
                engine.remove_destination(dest.id);
                println!("t={}s − {} (en directo)", i + 1, dest.name);
            }
        }
        if measure {
            println!("metal t={:.6} ns={} previews={}", start.elapsed().as_secs_f64(), METAL_NS.load(Relaxed), SCALED_PREVIEWS.load(Relaxed));
        }
        let s = engine.stats();
        let levels = engine.levels();
        println!(
            "t={}s audio: mic={:.3}{} sistema={:.3}{}",
            i + 1,
            levels.mic.0.max(levels.mic.1),
            if levels.mic_live { "" } else { " (sin señal)" },
            levels.system.0.max(levels.system.1),
            if levels.system_live { "" } else { " (sin señal)" },
        );
        println!(
            "t={}s fps={:.1} codificados={} retrasados={} kbps={} cpu={:.1}% mem={:.0}MB grab={}KB destinos={:?}",
            i + 1,
            s.render_fps,
            s.frames_encoded,
            s.frames_lagged,
            s.total_kbps,
            s.cpu_percent,
            s.mem_mb,
            s.record_bytes / 1024,
            s.dests.iter().map(|d| (d.state.clone(), d.kbps, d.dropped_frames)).collect::<Vec<_>>()
        );
        if late_dest.is_some() {
            println!("t={}s lienzos={:?}", i + 1, s.bitrates.iter().map(|b| b.canvas).collect::<Vec<_>>());
        }
    }
    let preview = engine.preview_frame(preview_canvas).map(|p| (p.width(), p.height()));
    println!("preview={preview:?} bitrates={:?}", engine.stats().bitrates);
    let health = engine.frame_health(&config.scenes[0]);
    println!("estado de las fuentes: {health:?}");
    if let Some(path) = &snapshot {
        save_png(engine.preview_frame(preview_canvas), path);
    }
    engine.stop_stream();
    engine.stop_record();
    engine.wait_for_outputs();
    let s = engine.stats();
    engine.shutdown();
    if let Some(err) = s.record_error {
        eprintln!("FALLO grabación: {err}");
        return 1;
    }
    println!("ARCHIVO {}", path.display());
    0
}

/// Guarda un frame (NV12 o BGRA) como PNG.
fn save_png(frame: Option<crate::engine::sys::PixelBuffer>, path: &str) {
    let Some(frame) = frame else {
        eprintln!("sin frame para {path}");
        return;
    };
    crate::engine::sys::autoreleasepool(|| {
        match platform::ci::write_png(&frame, path) {
            Ok(()) => println!("PNG {path}"),
            Err(e) => eprintln!("no se pudo guardar {path}: {e}"),
        }
    });
}

fn value_of_arg(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

/// Sonda de conectividad: abre una sesión RTMP(S) real contra el servidor de ingesta
/// por defecto de cada plataforma con una clave inventada. No envía audio ni vídeo.
/// Sirve para comprobar DNS, TLS, handshake RTMP y el comando `connect`.
fn probe_platforms() -> i32 {
    use crate::engine::rtmp::RtmpClient;
    let mut failures = 0;
    for platform in Platform::ALL {
        let server = platform.default_server();
        if server.is_empty() {
            println!("{:<10} (sin servidor por defecto: lo indica la propia plataforma)", platform.label());
            continue;
        }
        let started = std::time::Instant::now();
        let outcome = match RtmpClient::connect(server, "midulive-probe-clave-invalida", false) {
            Ok(client) => {
                client.close();
                "OK    sesión RTMP completa; el servidor aceptó `publish` (valida la clave al recibir vídeo)".to_string()
            }
            Err(e) => {
                let text = format!("{e:#}");
                // Llegar hasta `publish` y que rechace la clave inventada es el resultado esperado.
                if text.contains("rechazó la publicación") {
                    format!("OK    handshake y `connect` correctos; clave inventada rechazada ({text})")
                } else {
                    failures += 1;
                    format!("FALLO {text}")
                }
            }
        };
        println!("{:<10} {server}\n           {outcome} [{} ms]", platform.label(), started.elapsed().as_millis());
    }
    (failures > 0) as i32
}
