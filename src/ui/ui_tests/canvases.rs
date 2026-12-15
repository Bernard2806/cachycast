//! Lienzo vertical, transiciones, efectos, fuente de navegador y comprobaciones previas.

use super::{frame, open, open_shell, test_config};
use crate::config::{
    BrowserSource, Canvas, CustomTransition, Mask, Platform, SceneTransition, SourceKind, TransitionKind,
};
use crate::engine::FrameHealth;
use crate::ui::main_view::{format_count, preflight_problems};
use crate::ui::dialogs;
use gpui_kit::{AppContext as _, TestAppContext};
use gpui_kit::component::WindowExt as _;

#[gpui_kit::test]
fn vertical_canvas_has_its_own_positions(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, _, cx| {
        main.update(cx, |m, cx| {
            let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0x112233 }, cx);
            let main_rect = m.source(id).unwrap().rect();
            // Al activar el vertical, la fuente recibe una posición encajada en él.
            m.config.vertical.enabled = true;
            m.vertical_changed(cx);
            m.set_editing(Canvas::Vertical, cx);
            assert_eq!(m.canvas(), (1080, 1920));
            let vertical = m.source(id).unwrap();
            assert_eq!(vertical.rect(), (0., 656., 1080., 608.), "1920×1080 encajado en 1080×1920");

            // Mover y ocultar en el vertical no toca el principal.
            m.test_drag((500., 900.), (500., 1000.), true, cx);
            m.edit_source(id, |s| s.visible = false);
            m.scene_changed(cx);
            assert_eq!(m.source(id).unwrap().rect(), (0., 756., 1080., 608.));
            assert!(!m.source(id).unwrap().visible);
            m.set_editing(Canvas::Main, cx);
            assert_eq!(m.source(id).unwrap().rect(), main_rect);
            assert!(m.source(id).unwrap().visible);

            // Deshacer: primero la visibilidad y luego el arrastre en el vertical.
            m.set_editing(Canvas::Vertical, cx);
            m.undo(cx);
            assert!(m.source(id).unwrap().visible);
            assert_eq!(m.source(id).unwrap().rect(), (0., 756., 1080., 608.));
            m.undo(cx);
            assert_eq!(m.source(id).unwrap().rect(), (0., 656., 1080., 608.));
            assert_eq!(m.selected, Some(id));

            // Desactivado el vertical, se vuelve a editar el principal.
            m.config.vertical.enabled = false;
            m.vertical_changed(cx);
            assert_eq!(m.editing_canvas(), Canvas::Main);
            assert_eq!(m.canvas(), (1920, 1080));
        });
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn media_source_editors_render(cx: &mut TestAppContext) {
    let mut config = test_config();
    let sources = [
        SourceKind::Browser(BrowserSource { url: "about:blank".into(), ..BrowserSource::default() }),
        SourceKind::Camera { device_id: "no-existe".into() },
        SourceKind::Video { path: "/no/existe.mp4".into(), looping: true, muted: false },
    ].map(|kind| {
        let name = kind.type_label();
        let mut source = config.new_source(name, kind);
        source.visible = false; // El editor funciona sin arrancar la captura ni el reproductor.
        source.effects.mask = Mask::Rounded;
        source.effects.remove_background = true;
        source.effects.shadow = true;
        let id = source.id;
        config.scenes[0].sources.push(source);
        (id, name)
    });
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    for (id, name) in sources {
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| dialogs::edit_source(m, id, window, cx));
            frame(window, cx);
            assert!(window.has_active_dialog(cx), "editor de {name}");
            window.close_dialog(cx);
        })
        .unwrap();
    }
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "usa el selector del dispositivo")]
fn camera_properties_can_replace_a_disconnected_capture_device(cx: &mut TestAppContext) {
    let mut config = test_config();
    let mut source = config.new_source("Video Capture Device", SourceKind::Camera { device_id: "anterior".into() });
    source.visible = false;
    let id = source.id;
    let mut expected = source.clone();
    config.scenes[0].sources.push(source);
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| dialogs::edit_source(m, id, window, cx));
    }).unwrap();
    cx.run_until_parked();
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    cx.update(|window, cx| frame(window, cx));
    let picker = cx.debug_bounds("camera-picker").expect("selector en propiedades");
    cx.simulate_click(gpui_kit::point(picker.left() + gpui_kit::px(15.), picker.center().y), gpui_kit::Modifiers::none());
    cx.simulate_keystrokes("down enter");
    expected.kind = SourceKind::Camera { device_id: String::new() };
    main.read_with(&cx, |m, _| assert_eq!(m.source(id).unwrap(), expected));
    let cameras = crate::engine::devices::list_cameras();
    if !cameras.is_empty() {
        cx.update(|window, cx| frame(window, cx));
        let picker = cx.debug_bounds("camera-picker").unwrap();
        cx.simulate_click(gpui_kit::point(picker.left() + gpui_kit::px(15.), picker.center().y), gpui_kit::Modifiers::none());
        cx.simulate_keystrokes("down down enter");
        let kind = main.read_with(&cx, |m, _| m.source(id).unwrap().kind);
        assert!(matches!(&kind, SourceKind::Camera { device_id } if cameras.iter().any(|d| d.id == *device_id)));
        expected.kind = kind;
    }
    main.update(&mut cx, |m, _| {
        assert_eq!(m.source(id).unwrap(), expected);
        assert!(m.can_undo());
        m.save_now();
        assert_eq!(crate::config::Config::load().active_scene().sources.iter().find(|s| s.id == id), Some(&expected));
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn transitions_follow_the_settings(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, _, cx| {
        main.update(cx, |m, cx| {
            m.add_scene(cx);
            assert!(m.engine.in_transition(), "por defecto, fundido al cambiar de escena");
            m.set_transition(Some(TransitionKind::Cut), None, cx);
            let first = m.config.scenes[0].id;
            let second = m.config.scenes[1].id;
            m.config.active_scene = first;
            m.scene_changed(cx);
            assert!(!m.engine.in_transition(), "el corte es instantáneo");
            assert_eq!(m.config.transition.kind, TransitionKind::Cut);

            // Añadir transición personalizada y asignarla a la segunda escena (mientras la global es Cut).
            let custom = CustomTransition::new_preset("Suave", TransitionKind::FadeToBlack, 600);
            let custom_id = custom.id;
            m.upsert_custom_transition(custom, cx);
            m.set_scene_transition(second, Some(SceneTransition::Custom(custom_id)), cx);
            m.config.active_scene = second;
            m.scene_changed(cx);
            assert!(m.engine.in_transition(), "la transición por escena anula el corte global");

            // Seleccionar la personalizada como global actualiza la etiqueta y se limpia al borrarla.
            m.select_custom_transition(custom_id, cx);
            assert_eq!(m.config.active_transition_label(), "Suave · 600 ms");
            m.delete_custom_transition(custom_id, cx);
            assert!(m.config.transition.custom_id.is_none());
            assert!(m.config.scenes[1].transition.is_none());
        });
    })
    .unwrap();
    main.update(cx, |m, _| m.engine.shutdown());
}

#[test]
fn preflight_lists_what_to_fix() {
    let mut config = test_config();
    assert!(preflight_problems(&config, false, &[]).is_empty(), "sin micro ni fuentes, nada que avisar");

    config.audio.mic_enabled = true;
    let problems = preflight_problems(&config, false, &[]);
    assert!(problems[0].contains("no recibe señal"), "{problems:?}");
    config.audio.mic_muted = true;
    assert!(preflight_problems(&config, true, &[])[0].contains("silenciado"));
    config.audio.mic_enabled = false;

    let source = config.new_source("Cámara", SourceKind::Camera { device_id: String::new() });
    let id = source.id;
    config.scenes[0].sources.push(source);
    let problems = preflight_problems(&config, true, &[(id, FrameHealth::Black)]);
    assert_eq!(problems, ["«Cámara» se ve en negro."]);
    assert!(preflight_problems(&config, true, &[(id, FrameHealth::Missing)])[0].contains("no muestra imagen"));
    assert!(preflight_problems(&config, true, &[(id, FrameHealth::Ok)]).is_empty());

    let kick = config.destinations.iter_mut().find(|d| d.platform == Platform::Kick).unwrap();
    kick.enabled = true;
    let problems = preflight_problems(&config, true, &[]);
    assert_eq!(problems, ["Kick: falta la clave de emisión."]);
}

#[test]
fn counts_use_spanish_thousands() {
    assert_eq!(format_count(0), "0");
    assert_eq!(format_count(999), "999");
    assert_eq!(format_count(1234), "1.234");
    assert_eq!(format_count(1234567), "1.234.567");
}

#[gpui_kit::test]
fn youtube_vertical_signal_toggles_with_one_switch(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let id = cx
        .update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| {
                assert!(!m.config.vertical.enabled);
                let id = m.config.add_vertical_destination(Platform::YouTube).id;
                let enabled = |m: &crate::ui::main_view::MainView| m.config.destinations.iter().find(|d| d.id == id).unwrap().enabled;
                // Sin clave no se activa: se abren los ajustes.
                m.set_destination_enabled(id, true, window, cx);
                assert!(!enabled(m) && window.has_active_dialog(cx));
                window.close_dialog(cx);

                m.config.destinations.iter_mut().find(|d| d.id == id).unwrap().key = "clave-vertical".into();
                m.set_destination_enabled(id, true, window, cx);
                assert!(enabled(m) && m.config.vertical.enabled, "encender la señal enciende el lienzo vertical");
                let dest = m.config.destinations.iter().find(|d| d.id == id).unwrap().clone();
                assert_eq!(m.config.dest_canvas(&dest), Canvas::Vertical);

                // Sin emitir, apagarla no pide confirmación y el lienzo se queda.
                m.set_destination_enabled(id, false, window, cx);
                assert!(!enabled(m) && !window.has_active_dialog(cx) && m.config.vertical.enabled);

                // Apagar el lienzo vertical apaga la señal; el YouTube principal no se toca.
                m.set_destination_enabled(id, true, window, cx);
                let primary = m.config.primary_destination(Platform::YouTube).unwrap().id;
                m.config.destinations.iter_mut().find(|d| d.id == primary).unwrap().enabled = false;
                m.set_vertical_enabled(false, cx);
                assert!(!enabled(m));
                assert_eq!(m.config.primary_destination(Platform::YouTube).unwrap().canvas, Canvas::Main);
                id
            })
        })
        .unwrap();
    assert!(main.read_with(cx, |m, _| m.config.destinations.iter().any(|d| d.id == id && d.name == "YouTube vertical")));
    main.update(cx, |m, _| m.engine.shutdown());
}

/// Con el vertical activado se ven los dos lienzos; se puede ocultar
/// cualquiera, pero nunca los dos, y el que se vuelve a mostrar pasa a editarse.
#[gpui_kit::test]
fn preview_shows_one_or_both_canvases(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, _, cx| {
        main.update(cx, |m, cx| {
            assert_eq!(m.shown_canvases(), [Canvas::Main]);
            m.toggle_canvas_shown(Canvas::Main, cx);
            assert_eq!(m.shown_canvases(), [Canvas::Main], "sin vertical no hay nada que alternar");

            m.set_vertical_enabled(true, cx);
            assert_eq!(m.shown_canvases(), Canvas::ALL);
            assert_eq!(m.editing_canvas(), Canvas::Main);

            m.toggle_canvas_shown(Canvas::Main, cx);
            assert_eq!(m.shown_canvases(), [Canvas::Vertical]);
            assert_eq!(m.editing_canvas(), Canvas::Vertical, "se edita el único que se ve");
            assert_eq!(m.config.ui.hidden_canvases, [Canvas::Main], "se recuerda entre sesiones");
            m.set_editing(Canvas::Main, cx);
            assert_eq!(m.editing_canvas(), Canvas::Vertical, "no se edita un lienzo oculto");

            m.toggle_canvas_shown(Canvas::Vertical, cx);
            assert_eq!(m.shown_canvases(), [Canvas::Vertical], "siempre queda uno a la vista");

            m.toggle_canvas_shown(Canvas::Main, cx);
            assert_eq!(m.shown_canvases(), Canvas::ALL);
            assert_eq!(m.editing_canvas(), Canvas::Main, "el que se muestra pasa a editarse");

            m.set_vertical_enabled(false, cx);
            assert_eq!(m.shown_canvases(), [Canvas::Main]);
            assert_eq!(m.editing_canvas(), Canvas::Main);
        })
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
}
