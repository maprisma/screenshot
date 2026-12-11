//! KDE / Hyprland StatusNotifierItem bar icon daemon for Maprisma Screenshot.
mod model;

use std::time::Duration;

use maprisma_kit_tray::{Event, Kind, Look, MenuItem, Tray, watch::FileStamp, window::AppWindow};
use maprisma_screenshot::capture::{self, CaptureMode, CaptureRequest, ScreenshotHistory};
use maprisma_screenshot::{
    APP_NAME, ICON, TRAY_BUS, WINDOW_BUS, data_dir, i18n, load_prefs, prefs_path, save_pref_key,
};
use model::Action;

/// Convert the app's menu model into the shared tray's `MenuItem`.
fn menu_of(item: &model::Item) -> MenuItem {
    MenuItem::item(item.id, item.label.clone())
        .enabled(item.enabled)
        .kind(if item.separator {
            Kind::Separator
        } else {
            Kind::Normal
        })
        .children(item.children.iter().map(menu_of).collect())
}

/// Build the tray appearance for the current capture count, OCR state, and menu.
fn look(count: usize, has_last_ocr: bool, menu: &model::Item) -> Look {
    Look {
        id: "maprisma-screenshot".into(),
        title: APP_NAME.into(),
        icon_name: ICON.into(),
        attention_icon_name: ICON.into(),
        tooltip_title: APP_NAME.into(),
        tooltip_body: model::tooltip(count, has_last_ocr),
        menu: menu_of(menu),
        ..Default::default()
    }
}

fn action_of(event: Event, menu: &model::Item) -> Option<Action> {
    match event {
        Event::Activate { .. } | Event::SecondaryActivate { .. } => Some(Action::Activate),
        Event::Menu(id) => menu.activate(id),
        _ => None,
    }
}

fn history_summary() -> (usize, bool) {
    let history = ScreenshotHistory::load();
    let count = history.entries.len();
    let has_last_ocr = history
        .latest()
        .and_then(|e| e.ocr_text.as_deref())
        .is_some_and(|t| !t.trim().is_empty());
    (count, has_last_ocr)
}

async fn refresh_state(tray: &Tray) -> model::Item {
    let (count, has_last_ocr) = tokio::task::spawn_blocking(|| {
        i18n::reload_prefs();
        history_summary()
    })
    .await
    .unwrap_or((0, false));
    let menu = model::menu(has_last_ocr);
    let new = look(count, has_last_ocr, &menu);
    let _ = tray.update(|l| *l = new).await;
    menu
}

/// Notify an open `--window` instance to reload history; silently ignored if not open.
async fn notify_window_reload(connection: &zbus::Connection) {
    let call = async {
        let proxy = zbus::Proxy::new(connection, WINDOW_BUS, "/Window", WINDOW_BUS).await?;
        proxy.call::<_, _, ()>("Reload", &()).await
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), call).await;
}

async fn run_capture(mode: CaptureMode, run_ocr: bool, tray: &Tray) -> model::Item {
    let _ = tokio::task::spawn_blocking(move || {
        let prefs = load_prefs();
        let req = CaptureRequest {
            mode,
            delay_secs: prefs.delay_secs,
            run_ocr,
            ocr_lang: prefs.ocr_language.clone(),
            copy_image: !run_ocr && prefs.auto_copy_image,
            copy_ocr_text: run_ocr && prefs.auto_copy_ocr,
            save_dir: prefs.effective_save_dir(),
        };
        let _ = capture::capture_now(&req);
    })
    .await;
    notify_window_reload(tray.connection()).await;
    refresh_state(tray).await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    i18n::reload_prefs();
    let (count, has_last_ocr) = history_summary();
    let mut menu = model::menu(has_last_ocr);

    // Single tray instance per session.
    let Some((tray, mut events)) =
        maprisma_kit_tray::start(TRAY_BUS, look(count, has_last_ocr, &menu)).await?
    else {
        return Ok(());
    };

    let window = AppWindow::sibling(
        WINDOW_BUS,
        "/Window",
        WINDOW_BUS,
        "maprisma-screenshot",
        &["--window"],
    );

    let mut history_stamp = FileStamp::new(data_dir().join("history.json"));
    let mut prefs_stamp = FileStamp::new(prefs_path());
    let mut poll_tick = tokio::time::interval(Duration::from_secs(2));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = poll_tick.tick() => {
                if history_stamp.changed() || prefs_stamp.changed() {
                    menu = refresh_state(&tray).await;
                }
            }
            Some(event) = events.recv() => {
                let Some(action) = action_of(event, &menu) else { continue };
                match action {
                    Action::Quit => return Ok(()),
                    Action::Activate => window.toggle(tray.connection()).await,
                    Action::CaptureRegionOcr => {
                        menu = run_capture(CaptureMode::Region, true, &tray).await;
                        let _ = history_stamp.changed();
                    }
                    Action::CaptureRegion => {
                        menu = run_capture(CaptureMode::Region, false, &tray).await;
                        let _ = history_stamp.changed();
                    }
                    Action::CaptureFull => {
                        menu = run_capture(CaptureMode::Full, false, &tray).await;
                        let _ = history_stamp.changed();
                    }
                    Action::CaptureWindow => {
                        menu = run_capture(CaptureMode::Window, false, &tray).await;
                        let _ = history_stamp.changed();
                    }
                    Action::CopyLastOcr => {
                        let _ = tokio::task::spawn_blocking(|| {
                            let history = ScreenshotHistory::load();
                            if let Some(text) = history
                                .latest()
                                .and_then(|e| e.ocr_text.as_deref())
                                .filter(|t| !t.trim().is_empty())
                            {
                                let _ = capture::copy_text_to_clipboard(text);
                            }
                        })
                        .await;
                    }
                    Action::SetLanguage(code) => {
                        let _ = tokio::task::spawn_blocking(move || {
                            if code == "auto" || i18n::LANGUAGES.contains(&code.as_str()) {
                                let _ = save_pref_key("language", serde_json::Value::String(code));
                            }
                        })
                        .await;
                        let _ = prefs_stamp.changed();
                        menu = refresh_state(&tray).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(a: &MenuItem, b: &model::Item) {
        assert_eq!((a.id, &a.label, a.enabled), (b.id, &b.label, b.enabled));
        assert_eq!(a.kind == Kind::Separator, b.separator);
        assert_eq!(a.children.len(), b.children.len());
        a.children.iter().zip(&b.children).for_each(|(a, b)| same(a, b));
    }

    #[test]
    fn shared_menu_mirrors_model_and_maps_events() {
        let ours = model::menu(true);
        let shared = menu_of(&ours);
        same(&shared, &ours);

        assert_eq!(
            action_of(Event::Activate { x: 0, y: 0 }, &ours),
            Some(Action::Activate)
        );
        assert_eq!(
            action_of(Event::SecondaryActivate { x: 0, y: 0 }, &ours),
            Some(Action::Activate)
        );
        assert_eq!(
            action_of(Event::Menu(10), &ours),
            Some(Action::CaptureRegionOcr)
        );
        assert_eq!(
            action_of(Event::Menu(15), &ours),
            Some(Action::CopyLastOcr)
        );
        assert_eq!(action_of(Event::Menu(14), &ours), None);
        assert_eq!(action_of(Event::Menu(20), &ours), Some(Action::Quit));
        assert_eq!(action_of(Event::MenuOpened(0), &ours), None);
        assert_eq!(action_of(Event::MenuClosed(0), &ours), None);
    }

    #[test]
    fn look_sets_icon_and_tooltip() {
        let m = model::menu(true);
        let l = look(3, true, &m);
        assert_eq!(l.id, "maprisma-screenshot");
        assert_eq!(l.title, APP_NAME);
        assert_eq!(l.icon_name, ICON);
        assert_eq!(l.attention_icon_name, ICON);
        assert_eq!(l.tooltip_title, APP_NAME);
        assert_eq!(l.tooltip_body, model::tooltip(3, true));
    }
}
