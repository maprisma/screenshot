use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use cosmic::app::{Core, Task};
use cosmic::applet::cosmic_panel_config::PanelAnchor;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::destroy_popup;
use cosmic::iced::widget::{container as iced_container, image as iced_image, svg as iced_svg};
use cosmic::iced::{Alignment, Background, Border, Color, ContentFit, Length, Subscription, keyboard, window};
use cosmic::widget::{
    Id, autosize, button, column, container, divider, flex_row, image as cosmic_image, row, scrollable, space, svg,
    text, text_input, toggler,
};
use cosmic::{ApplicationExt, Element, theme};
use maprisma_kit::{AppInfo, corners, look, shot, skin, update, update_ui, window_size};
use maprisma_screenshot::ai::{self, AiResponse};
use maprisma_screenshot::capture::{
    self, CaptureMode, CaptureOutcome, CaptureRequest, ScreenshotEntry, ScreenshotHistory, format_bytes, relative_time,
};
use maprisma_screenshot::i18n::{self, choices, tr, trf};
use maprisma_screenshot::ocr::{self, OcrResult};
use maprisma_screenshot::{
    APP_ID, APP_NAME, AppPrefs, CLOSE_WINDOW, DELAY_OPTIONS, RELOAD_HISTORY, WINDOW_APP_ID, WINDOW_BUS,
    WindowControl, load_prefs, save_pref_key,
};

static AUTOSIZE_ID: LazyLock<Id> = LazyLock::new(|| Id::new("screenshot-autosize"));
static ASK_AI_ID: LazyLock<Id> = LazyLock::new(Id::unique);
static NOTE_ID: LazyLock<Id> = LazyLock::new(Id::unique);

const SHOT_APP: AppInfo = AppInfo::new(APP_ID, APP_NAME);
const UPDATE_APP_WINDOW: update::UpdateApp = update::UpdateApp::new(
    "screenshot",
    Some("maprisma/screenshot"),
    "Maprisma-Screenshot",
    env!("CARGO_PKG_VERSION"),
)
.with_catalog_id("screenshot")
.with_tray(false);
const UPDATE_APP_APPLET: update::UpdateApp = update::UpdateApp::new(
    "screenshot",
    Some("maprisma/screenshot"),
    "Maprisma-Screenshot",
    env!("CARGO_PKG_VERSION"),
)
.with_catalog_id("screenshot")
.with_tray(true);

const POPUP_WIDTH: f32 = 480.0;
const POPUP_HEIGHT: f32 = 720.0;
const POPUP_MAX_HEIGHT: f32 = 800.0;

const GLYPH_CAMERA: &[u8] = include_bytes!("../data/icons/io.github.ubruckhaus.CosmicMaprismaScreenshot-symbolic.svg");
const GLYPH_SETTINGS: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="currentColor" d="M6.6 1.5h2.8l.4 1.8c.4.1.8.3 1.1.5l1.7-.7 1.4 2.4-1.3 1.2c.1.4.1.9 0 1.3l1.3 1.2-1.4 2.4-1.7-.7c-.3.2-.7.4-1.1.5l-.4 1.8H6.6l-.4-1.8c-.4-.1-.8-.3-1.1-.5l-1.7.7-1.4-2.4 1.3-1.2a4.6 4.6 0 0 1 0-1.3L2 5.5l1.4-2.4 1.7.7c.3-.2.7-.4 1.1-.5l.4-1.8zM8 5.6a2.4 2.4 0 1 0 0 4.8 2.4 2.4 0 0 0 0-4.8z"/></svg>"#;
const GLYPH_SPARKLE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="currentColor" d="M8 1.2 9.7 5.8 14.3 7.5 9.7 9.2 8 13.8 6.3 9.2 1.7 7.5 6.3 5.8 8 1.2zm4.3 9.6.7 1.8 1.8.7-1.8.7-.7 1.8-.7-1.8-1.8-.7 1.8-.7.7-1.8z"/></svg>"#;
const GLYPH_COPY: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="currentColor" d="M5 2a2 2 0 0 0-2 2v7h1.5V4a.5.5 0 0 1 .5-.5h6V2H5zm3 3a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h4a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2H8zm0 1.5h4a.5.5 0 0 1 .5.5v6a.5.5 0 0 1-.5.5H8a.5.5 0 0 1-.5-.5V7a.5.5 0 0 1 .5-.5z"/></svg>"#;
const GLYPH_TRASH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="currentColor" d="M6 2a1 1 0 0 0-1 1H2.5v1.5h11V3H11a1 1 0 0 0-1-1H6zM3.5 5.5l.7 8a1.5 1.5 0 0 0 1.5 1.4h4.6a1.5 1.5 0 0 0 1.5-1.4l.7-8H11l-.6 7.5a.4.4 0 0 1-.4.4H6a.4.4 0 0 1-.4-.4L5 5.5H3.5z"/></svg>"#;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Window,
    Applet,
    Mcp,
    Capture {
        mode: CaptureMode,
        ocr: bool,
        delay_secs: u8,
        ocr_lang: Option<String>,
        copy: bool,
    },
    Version,
    Help,
}

fn decide_cli_mode(args: &[String], cosmic_panel_env: bool) -> CliAction {
    let mut i = 0;
    let mut capture_mode: Option<CaptureMode> = None;
    let mut ocr = false;
    let mut delay_secs: u8 = 0;
    let mut ocr_lang: Option<String> = None;
    let mut copy = true;
    let mut force_window = false;
    let mut force_applet = false;

    while i < args.len() {
        match args[i].as_str() {
            "-V" | "--version" => return CliAction::Version,
            "-h" | "--help" => return CliAction::Help,
            "--mcp" => return CliAction::Mcp,
            "--applet" => force_applet = true,
            "--window" | "--toggle" => force_window = true,
            "--ocr" => {
                ocr = true;
                if capture_mode.is_none() {
                    capture_mode = Some(CaptureMode::Region);
                }
            }
            "--no-copy" => copy = false,
            "--capture" => {
                if let Some(val) = args.get(i + 1) {
                    capture_mode = CaptureMode::from_str_opt(val).or(Some(CaptureMode::Region));
                    i += 1;
                } else {
                    capture_mode = Some(CaptureMode::Region);
                }
            }
            "--delay" => {
                if let Some(val) = args.get(i + 1) {
                    delay_secs = val.parse::<u8>().unwrap_or(0).min(10);
                    i += 1;
                }
            }
            "--lang" => {
                if let Some(val) = args.get(i + 1) {
                    ocr_lang = Some(val.clone());
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    if let Some(mode) = capture_mode {
        return CliAction::Capture {
            mode,
            ocr,
            delay_secs,
            ocr_lang,
            copy,
        };
    }
    if force_window {
        return CliAction::Window;
    }
    if force_applet || cosmic_panel_env {
        return CliAction::Applet;
    }
    CliAction::Window
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct EscState {
    shown: bool,
    note: bool,
    menus: bool,
    subpage: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscStep {
    Note,
    Menus,
    Back,
    Close,
    Nothing,
}

fn esc_step(s: EscState) -> EscStep {
    if !s.shown {
        return EscStep::Nothing;
    }
    if s.note {
        EscStep::Note
    } else if s.menus {
        EscStep::Menus
    } else if s.subpage {
        EscStep::Back
    } else {
        EscStep::Close
    }
}

fn toggle_window() {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("maprisma-screenshot"));
    if let Ok(mut child) = std::process::Command::new(exe)
        .arg("--window")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

async fn close_running_window(bus_name: &str) {
    if let Ok(conn) = zbus::Connection::session().await {
        let _ = conn.call_method(Some(bus_name), "/Window", Some(bus_name), "Close", &()).await;
    }
}

fn window_start_size() -> (f32, f32) {
    let prefs = load_prefs();
    window_size::parse(prefs.window_size.as_ref()).unwrap_or((POPUP_WIDTH, POPUP_HEIGHT))
}

fn main() -> cosmic::iced::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cosmic_panel_env =
        std::env::var_os("COSMIC_PANEL_SIZE").is_some() || std::env::var_os("COSMIC_PANEL_ANCHOR").is_some();

    match decide_cli_mode(&args, cosmic_panel_env) {
        CliAction::Version => {
            println!("maprisma-screenshot {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliAction::Help => {
            println!(
                "Maprisma Screenshot {}\n\n\
                 Usage:\n  maprisma-screenshot [OPTIONS]\n\n\
                 Options:\n  \
                 --window, --toggle          Open or toggle the standalone window (default outside COSMIC panel)\n  \
                 --applet                    Run as a COSMIC panel applet\n  \
                 --mcp                       Run as an MCP JSON-RPC 2.0 stdio server\n  \
                 --capture <region|full|window>  Take a screenshot immediately and exit\n  \
                 --ocr                       Run OCR on the captured screenshot and copy text to clipboard\n  \
                 --delay <0..10>             Seconds to wait before capture\n  \
                 --lang <spec>               Tesseract OCR language (e.g. eng, deu, eng+deu)\n  \
                 --no-copy                   Do not copy image/OCR to clipboard\n  \
                 -V, --version               Print version information\n  \
                 -h, --help                  Print this help message",
                env!("CARGO_PKG_VERSION")
            );
            return Ok(());
        }
        CliAction::Mcp => {
            if let Err(err) = maprisma_screenshot::mcp::run_stdio_server() {
                eprintln!("MCP server error: {err}");
                std::process::exit(1);
            }
            return Ok(());
        }
        CliAction::Capture {
            mode,
            ocr,
            delay_secs,
            ocr_lang,
            copy,
        } => {
            let prefs = load_prefs();
            let req = CaptureRequest {
                mode,
                delay_secs,
                run_ocr: ocr,
                ocr_lang: ocr_lang.unwrap_or_else(|| prefs.ocr_language.clone()),
                copy_image: copy && !ocr,
                copy_ocr_text: copy && ocr,
                save_dir: prefs.effective_save_dir(),
            };
            match capture::capture_now(&req) {
                Ok(out) => {
                    println!("{}", out.entry.path);
                    if let Some(text) = &out.entry.ocr_text
                        && !text.is_empty()
                    {
                        println!("\n{text}");
                    }
                    if let Some(err) = out.ocr_error {
                        eprintln!("OCR warning: {err}");
                    }
                    return Ok(());
                }
                Err(err) => {
                    eprintln!("Capture failed: {err}");
                    std::process::exit(1);
                }
            }
        }
        CliAction::Applet => {
            look::keep_fonts();
            return cosmic::applet::run::<Panel<false>>(LaunchFlags { window_mode: false });
        }
        CliAction::Window => {
            let runtime = tokio::runtime::Runtime::new().expect("D-Bus runtime");
            let offshot = std::env::var_os("MAPRISMA_OFFSHOT").is_some();
            let _connection = if offshot {
                None
            } else {
                let connection = runtime.block_on(async {
                    let connection = zbus::connection::Builder::session()?
                        .serve_at("/Window", WindowControl)?
                        .build()
                        .await?;
                    connection
                        .request_name_with_flags(WINDOW_BUS, zbus::fdo::RequestNameFlags::DoNotQueue.into())
                        .await?;
                    Ok::<_, zbus::Error>(connection)
                });
                match connection {
                    Ok(connection) => Some(connection),
                    Err(zbus::Error::NameTaken) => {
                        runtime.block_on(close_running_window(WINDOW_BUS));
                        return Ok(());
                    }
                    Err(error) => {
                        eprintln!("Window D-Bus: {error}");
                        std::process::exit(1);
                    }
                }
            };
            cosmic::app::run::<Panel<true>>(
                cosmic::app::Settings::default()
                    .default_font(look::default_font())
                    .size({
                        let (width, height) = window_start_size();
                        cosmic::iced::Size::new(width, height)
                    })
                    .resizable(Some(8.0))
                    .transparent(false)
                    .is_daemon(false),
                LaunchFlags { window_mode: true },
            )
        }
    }
}

#[derive(Debug, Clone)]
struct LaunchFlags {
    window_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    AskAi,
    Settings,
}

struct UpdateState {
    status: update::Status,
    prefs: update::Prefs,
    labels: update_ui::UpdateLabels,
    menu_open: bool,
    busy: bool,
    progress: Option<update::Progress>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            status: update::Status {
                current: env!("CARGO_PKG_VERSION").into(),
                latest: None,
                skipped: None,
                compat: update::Compat::default(),
                mode: update::InstallMode::Unknown,
                checked_at: None,
                action: update::Action::None,
                error: None,
            },
            prefs: update::Prefs::default(),
            labels: update_ui::UpdateLabels::default(),
            menu_open: false,
            busy: false,
            progress: None,
        }
    }
}

impl UpdateState {
    fn load(app: &update::UpdateApp) -> Self {
        Self {
            status: update::load_status(app),
            prefs: update::prefs(app),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    TogglePopup,
    Capture(CaptureMode, bool),
    CaptureFinished(Result<CaptureOutcome, String>),
    SelectEntry(String),
    CopyImage(String),
    CopyImageFinished(Result<(), String>),
    CopyOcrText(String),
    RunOcr(String),
    OcrFinished(String, Result<OcrResult, String>),
    TogglePin(String),
    DeleteEntry(String),
    OpenFolder(String),
    SetDelay(u8),
    SetOcrLang(String),
    ToggleAutoCopyImage(bool),
    ToggleAutoCopyOcr(bool),
    ToggleHideOnCapture(bool),
    ToggleAskAiEnabled(bool),
    SetLanguage(String),
    SetCorners(String),
    SetSkin(String),
    OpenPage(Page),
    AiInputChanged(String),
    AiChipSelected(String),
    AiToggleContext(bool),
    AiSubmit,
    AiFinished(Result<AiResponse, String>),
    AiCopyReply,
    AiClear,
    DismissBanner,
    HistoryReloaded,
    CloseRequested,
    KeyEvent(keyboard::Key, keyboard::Modifiers),
    WindowResized(f32, f32),
    Tick,
    LookRefreshed(bool),
    ShotStart,
    ShotCaptured(Result<shot::Saved, String>),
    ShotNoteInput(String),
    ShotNoteDone,
    ShotNoteSaved(Result<(), String>),
    Update(update_ui::UpdateMsg),
}

struct Panel<const WINDOW: bool> {
    core: Core,
    window_mode: bool,
    popup: Option<window::Id>,
    prefs: AppPrefs,
    history: ScreenshotHistory,
    selected_id: Option<String>,
    installed_ocr_langs: Vec<String>,
    tesseract_ok: bool,
    page: Page,
    busy_label: Option<String>,
    hid_for_capture: bool,
    status_banner: Option<String>,
    error_banner: Option<String>,
    // Ask AI state
    ai_input: String,
    ai_include_context: bool,
    ai_busy: bool,
    ai_response: Option<AiResponse>,
    ai_error: Option<String>,
    ai_helper_label: String,
    // Kit states
    resolved_skin: String,
    cached_theme: Option<cosmic::Theme>,
    size_debounce: window_size::Debounce,
    shot_phase: shot::Phase,
    update: UpdateState,
}

impl<const WINDOW: bool> Panel<WINDOW> {
    fn update_app(&self) -> &'static update::UpdateApp {
        if self.window_mode {
            &UPDATE_APP_WINDOW
        } else {
            &UPDATE_APP_APPLET
        }
    }

    fn selected_entry(&self) -> Option<&ScreenshotEntry> {
        let id = self.selected_id.as_deref()?;
        self.history.get(id)
    }

    fn refresh_theme(&mut self) {
        corners::set_current(&self.prefs.corners);
        self.resolved_skin = skin::resolve_app_skin(Some(&self.prefs.skin)).to_string();
        self.cached_theme = skin::theme(&self.resolved_skin, &self.prefs.corners)
            .or_else(|| corners::theme(&self.prefs.corners))
            .or_else(look::theme);
    }

    fn close_popup(&mut self) -> Task<Message> {
        if let Some(id) = self.popup.take() {
            destroy_popup(id)
        } else {
            Task::none()
        }
    }

    fn shutdown(&mut self) -> Task<Message> {
        if let Some(size) = self.size_debounce.flush(|| window_size::not_users_size(self.prefs.corners == "square")) {
            let _ = save_pref_key(window_size::KEY, window_size::to_value(size));
        }
        if let Some(pos) = window_size::current_position() {
            let _ = save_pref_key(window_size::POSITION_KEY, window_size::position_value(pos));
        }
        if self.window_mode {
            cosmic::iced::exit()
        } else {
            self.close_popup()
        }
    }

    fn shot_labels(&self) -> shot::ShotLabels {
        shot::ShotLabels {
            saved_heading: tr("shot_saved"),
            saved_as_template: tr("shot_saved_as"),
            note_placeholder: tr("shot_note_placeholder"),
            done_button: tr("shot_done"),
            save_error_template: tr("shot_save_error"),
            note_error_template: tr("shot_note_error"),
        }
    }

    fn ocr_lang_presets(&self) -> Vec<String> {
        let mut list = Vec::new();
        if self.installed_ocr_langs.iter().any(|l| l == "eng")
            && self.installed_ocr_langs.iter().any(|l| l == "deu")
        {
            list.push("eng+deu".to_string());
        }
        for l in &self.installed_ocr_langs {
            if !list.contains(l) {
                list.push(l.clone());
            }
        }
        if list.is_empty() {
            list.push("eng".into());
        }
        list
    }

    fn small_radius(&self) -> f32 {
        corners::sizes(&self.prefs.corners).small
    }

    fn themed_window_content(&self) -> Element<'_, Message> {
        let content = self.popup_content();
        let framed = skin::apply_window(&self.resolved_skin, &self.prefs.corners, content);
        match self.cached_theme.clone() {
            Some(t) => cosmic::iced::widget::themer(Some(t), framed)
                .text_color(|t: &cosmic::Theme| t.cosmic().on_bg_color().into())
                .into(),
            None => framed,
        }
    }

    fn popup_content(&self) -> Element<'_, Message> {
        let mut root = column([]).spacing(10).padding(14).width(Length::Fill);

        // Header bar
        root = root.push(self.header_bar());

        // Optional update dropdown menu
        if self.update.menu_open {
            root = root.push(update_ui::header_menu(
                &self.update.status,
                self.update.busy,
                &self.update.labels,
                Message::Update,
            ));
        }
        if let Some(progress) = &self.update.progress {
            root = root.push(update_ui::progress_view(
                progress,
                &self.update.labels,
                Message::Update,
            ));
        }

        // F12 shot note overlay
        if let Some(overlay) = shot::note_overlay(
            &self.shot_phase,
            NOTE_ID.clone(),
            &self.shot_labels(),
            skin::card(&self.resolved_skin),
            Length::Fixed(POPUP_WIDTH - 28.0),
            Message::ShotNoteInput,
            Message::ShotNoteDone,
        ) {
            root = root.push(overlay);
        }

        // Status / error banners
        if let Some(busy) = &self.busy_label {
            root = root.push(self.banner_card(busy, false));
        } else if let Some(err) = &self.error_banner {
            root = root.push(self.banner_card(err, true));
        } else if let Some(msg) = &self.status_banner {
            root = root.push(self.banner_card(msg, false));
        }

        root = root.push(divider::horizontal::default());

        let body: Element<'_, Message> = match self.page {
            Page::Main => self.main_page(),
            Page::AskAi => self.ask_ai_page(),
            Page::Settings => self.settings_page(),
        };

        root = root.push(scrollable(body).height(Length::Fill));

        container(root)
            .width(Length::Fill)
            .height(if self.window_mode {
                Length::Fill
            } else {
                Length::Fixed(POPUP_MAX_HEIGHT)
            })
            .into()
    }

    fn header_bar(&self) -> Element<'_, Message> {
        let mut r = row([]).spacing(8).align_y(Alignment::Center).width(Length::Fill);

        if self.page != Page::Main {
            r = r.push(
                button::standard(format!("← {}", tr("back")))
                    .on_press(Message::OpenPage(Page::Main)),
            );
            let title = match self.page {
                Page::AskAi => tr("ask_ai_title"),
                Page::Settings => tr("settings"),
                Page::Main => tr("app_title"),
            };
            r = r.push(text::title4(title));
            r = r.push(space::horizontal());
            return r.into();
        }

        r = r.push(svg_glyph(GLYPH_CAMERA, 18.0));
        r = r.push(text::title4(tr("app_title")));
        r = r.push(space::horizontal());

        if self.prefs.ask_ai_enabled {
            r = r.push(
                button::custom(
                    row([])
                        .spacing(5)
                        .align_y(Alignment::Center)
                        .push(svg_glyph(GLYPH_SPARKLE, 14.0))
                        .push(text::body(tr("ask_ai")).size(12.5)),
                )
                .padding([5, 9])
                .class(theme::Button::Standard)
                .on_press(Message::OpenPage(Page::AskAi)),
            );
        }

        if let Some(upd_btn) = update_ui::header_button(
            &self.update.status,
            self.update.busy,
            &self.update.labels,
            Message::Update,
        ) {
            r = r.push(upd_btn);
        }

        r = r.push(
            button::custom(svg_glyph(GLYPH_SETTINGS, 16.0))
                .padding([6, 8])
                .class(theme::Button::Standard)
                .on_press(Message::OpenPage(Page::Settings)),
        );

        r.into()
    }

    fn banner_card(&self, msg: &str, is_error: bool) -> Element<'_, Message> {
        let r_val = self.small_radius();
        let bg = if is_error {
            Color::from_rgba(0.85, 0.22, 0.22, 0.16)
        } else {
            Color::from_rgba(0.18, 0.65, 0.55, 0.16)
        };
        let border_c = if is_error {
            Color::from_rgba(0.9, 0.3, 0.3, 0.45)
        } else {
            Color::from_rgba(0.2, 0.72, 0.6, 0.45)
        };
        let content = row([])
            .spacing(8)
            .align_y(Alignment::Center)
            .push(text::body(msg.to_string()).size(12.5).width(Length::Fill))
            .push(button::text("✕").on_press(Message::DismissBanner));
        container(content)
            .padding([6, 10])
            .width(Length::Fill)
            .class(theme::Container::custom(move |_| iced_container::Style {
                background: Some(Background::Color(bg)),
                border: Border {
                    color: border_c,
                    width: 1.0,
                    radius: r_val.into(),
                },
                ..Default::default()
            }))
            .into()
    }

    fn main_page(&self) -> Element<'_, Message> {
        let mut col = column([]).spacing(12).width(Length::Fill);

        // Quick Capture Card
        let capture_row1 = row([])
            .spacing(8)
            .width(Length::Fill)
            .push(
                button::suggested(tr("capture_region_ocr"))
                    .width(Length::FillPortion(3))
                    .on_press_maybe(
                        self.busy_label
                            .is_none()
                            .then_some(Message::Capture(CaptureMode::Region, true)),
                    ),
            )
            .push(
                button::standard(tr("capture_region"))
                    .width(Length::FillPortion(2))
                    .on_press_maybe(
                        self.busy_label
                            .is_none()
                            .then_some(Message::Capture(CaptureMode::Region, false)),
                    ),
            );

        let capture_row2 = row([])
            .spacing(8)
            .width(Length::Fill)
            .push(
                button::standard(tr("capture_full"))
                    .width(Length::Fill)
                    .on_press_maybe(
                        self.busy_label
                            .is_none()
                            .then_some(Message::Capture(CaptureMode::Full, false)),
                    ),
            )
            .push(
                button::standard(tr("capture_window"))
                    .width(Length::Fill)
                    .on_press_maybe(
                        self.busy_label
                            .is_none()
                            .then_some(Message::Capture(CaptureMode::Window, false)),
                    ),
            );

        // Compact Delay + OCR language bar
        let mut delay_row = row([]).spacing(4).align_y(Alignment::Center);
        delay_row = delay_row.push(text::caption(format!("{}:", tr("delay"))));
        for &sec in DELAY_OPTIONS {
            let label = if sec == 0 {
                tr("delay_none")
            } else {
                trf("delay_secs", &[("n", &sec.to_string())])
            };
            let btn = if self.prefs.delay_secs == sec {
                button::suggested(label)
            } else {
                button::standard(label)
            };
            delay_row = delay_row.push(btn.on_press(Message::SetDelay(sec)));
        }

        let presets = self.ocr_lang_presets();
        let next_lang = presets
            .iter()
            .position(|l| l == &self.prefs.ocr_language)
            .map(|idx| presets[(idx + 1) % presets.len()].clone())
            .unwrap_or_else(|| presets[0].clone());

        let options_row = row([])
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .push(delay_row)
            .push(space::horizontal())
            .push(
                button::standard(format!("OCR: {}", self.prefs.ocr_language))
                    .on_press(Message::SetOcrLang(next_lang)),
            );

        let capture_card = container(
            column([])
                .spacing(8)
                .push(capture_row1)
                .push(capture_row2)
                .push(options_row),
        )
        .padding(10)
        .width(Length::Fill)
        .class(skin::card(&self.resolved_skin));

        col = col.push(capture_card);

        if !self.tesseract_ok {
            col = col.push(self.banner_card(&tr("tesseract_missing"), true));
        }

        // Selected capture detail card
        if let Some(entry) = self.selected_entry() {
            col = col.push(self.detail_card(entry));
        }

        // Recent Captures list
        col = col.push(text::caption(tr("recent_captures")));

        if self.history.entries.is_empty() {
            let empty = container(
                column([])
                    .spacing(4)
                    .align_x(Alignment::Center)
                    .width(Length::Fill)
                    .push(text::body(tr("empty_title")))
                    .push(text::caption(tr("empty_hint"))),
            )
            .padding(20)
            .width(Length::Fill)
            .class(skin::sub_card(&self.resolved_skin));
            col = col.push(empty);
        } else {
            let mut list = column([]).spacing(6).width(Length::Fill);
            for entry in &self.history.entries {
                list = list.push(self.history_row(entry));
            }
            col = col.push(list);
        }

        col.into()
    }

    fn detail_card(&self, entry: &ScreenshotEntry) -> Element<'_, Message> {
        let mut inner = column([]).spacing(8).width(Length::Fill);

        // Preview image if file exists
        let path = PathBuf::from(&entry.path);
        if path.is_file() {
            let handle = iced_image::Handle::from_path(&path);
            let preview = container(
                cosmic_image(handle)
                    .content_fit(ContentFit::Contain)
                    .width(Length::Fill)
                    .height(Length::Fixed(150.0)),
            )
            .width(Length::Fill)
            .align_x(Alignment::Center);
            inner = inner.push(preview);
        }

        let meta = format!(
            "{} · {}×{} · {} · {}",
            mode_label(entry.mode),
            entry.width,
            entry.height,
            format_bytes(entry.size_bytes),
            relative_time(entry.timestamp),
        );
        inner = inner.push(text::caption(meta));

        // Action row
        let mut action_btns: Vec<Element<'_, Message>> = vec![
            button::standard(tr("copy_image"))
                .on_press(Message::CopyImage(entry.id.clone()))
                .into(),
            button::suggested(tr("run_ocr"))
                .on_press_maybe(self.busy_label.is_none().then_some(Message::RunOcr(entry.id.clone())))
                .into(),
        ];

        if let Some(ocr_text) = &entry.ocr_text
            && !ocr_text.is_empty()
        {
            action_btns.push(
                button::standard(tr("copy_text"))
                    .on_press(Message::CopyOcrText(entry.id.clone()))
                    .into(),
            );
        }
        if self.prefs.ask_ai_enabled {
            action_btns.push(
                button::standard(tr("ask_ai"))
                    .on_press(Message::OpenPage(Page::AskAi))
                    .into(),
            );
        }
        action_btns.push(
            button::standard(tr("open_folder"))
                .on_press(Message::OpenFolder(entry.path.clone()))
                .into(),
        );
        let actions = flex_row(action_btns).row_spacing(6).column_spacing(6);
        inner = inner.push(actions);

        // OCR text preview box
        if let Some(ocr_text) = &entry.ocr_text {
            let snippet = if ocr_text.is_empty() {
                tr("ocr_empty")
            } else {
                ocr_text.chars().take(1200).collect::<String>()
            };
            let ocr_box = container(
                scrollable(text::body(snippet).size(12.5))
                    .height(Length::Fixed(110.0)),
            )
            .padding(8)
            .width(Length::Fill)
            .class(skin::sub_card(&self.resolved_skin));
            inner = inner.push(ocr_box);
        }

        container(inner)
            .padding(10)
            .width(Length::Fill)
            .class(skin::card(&self.resolved_skin))
            .into()
    }

    fn history_row(&self, entry: &ScreenshotEntry) -> Element<'_, Message> {
        let is_selected = self.selected_id.as_deref() == Some(entry.id.as_str());
        let ocr_preview = entry
            .ocr_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let first: String = s.lines().next().unwrap_or("").chars().take(48).collect();
                format!("OCR: {first}")
            })
            .unwrap_or_else(|| format!("{}×{} · {}", entry.width, entry.height, format_bytes(entry.size_bytes)));

        let pin_mark = if entry.pinned { "★ " } else { "" };
        let title_line = format!(
            "{}{} · {}",
            pin_mark,
            mode_label(entry.mode),
            relative_time(entry.timestamp)
        );

        let left = column([])
            .spacing(2)
            .width(Length::Fill)
            .push(text::body(title_line).size(13.0))
            .push(text::caption(ocr_preview));

        let mut r = row([])
            .spacing(6)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .push(
                button::custom(left)
                    .width(Length::Fill)
                    .padding([4, 6])
                    .class(if is_selected {
                        theme::Button::Suggested
                    } else {
                        theme::Button::Text
                    })
                    .on_press(Message::SelectEntry(entry.id.clone())),
            );

        if entry.ocr_text.as_deref().is_some_and(|s| !s.is_empty()) {
            r = r.push(
                button::custom(svg_glyph(GLYPH_COPY, 14.0))
                    .padding([5, 6])
                    .class(theme::Button::Standard)
                    .on_press(Message::CopyOcrText(entry.id.clone())),
            );
        }

        r = r.push(
            button::text(if entry.pinned { "★" } else { "☆" })
                .on_press(Message::TogglePin(entry.id.clone())),
        );

        r = r.push(
            button::custom(svg_glyph(GLYPH_TRASH, 14.0))
                .padding([5, 6])
                .class(theme::Button::Standard)
                .on_press(Message::DeleteEntry(entry.id.clone())),
        );

        container(r)
            .padding([4, 6])
            .width(Length::Fill)
            .class(skin::sub_card(&self.resolved_skin))
            .into()
    }

    fn ask_ai_page(&self) -> Element<'_, Message> {
        let mut col = column([]).spacing(10).width(Length::Fill);

        col = col.push(
            text::caption(format!("AI helper: {}", self.ai_helper_label)),
        );

        if let Some(entry) = self.selected_entry() {
            let ocr_chars = entry.ocr_text.as_deref().map(str::len).unwrap_or(0);
            let ctx_label = format!(
                "{} ({}×{}, {} OCR chars)",
                tr("ask_ai_include_ocr"),
                entry.width,
                entry.height,
                ocr_chars
            );
            col = col.push(
                row([])
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .push(text::body(ctx_label).size(12.5).width(Length::Fill))
                    .push(toggler(self.ai_include_context).on_toggle(Message::AiToggleContext)),
            );
        }

        // Example prompt chips
        let chips = vec![
            tr("ask_ai_chip_explain"),
            tr("ask_ai_chip_clean_ocr"),
            tr("ask_ai_chip_translate"),
            tr("ask_ai_chip_summarize"),
            tr("ask_ai_chip_code"),
        ];
        let chip_widgets: Vec<Element<'_, Message>> = chips
            .into_iter()
            .map(|c| {
                let c2 = c.clone();
                button::standard(c)
                    .on_press(Message::AiChipSelected(c2))
                    .into()
            })
            .collect();
        col = col.push(flex_row(chip_widgets).row_spacing(6).column_spacing(6));

        // Prompt input + send button
        let input_row = row([])
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .push(
                text_input(tr("ask_ai_placeholder"), &self.ai_input)
                    .id(ASK_AI_ID.clone())
                    .on_input(Message::AiInputChanged)
                    .on_submit(|_| Message::AiSubmit)
                    .width(Length::Fill),
            )
            .push(
                button::suggested(if self.ai_busy {
                    tr("ask_ai_thinking")
                } else {
                    tr("ask_ai_send")
                })
                .on_press_maybe((!self.ai_busy && !self.ai_input.trim().is_empty()).then_some(Message::AiSubmit)),
            );
        col = col.push(input_row);

        if let Some(err) = &self.ai_error {
            col = col.push(self.banner_card(err, true));
        }

        if let Some(resp) = &self.ai_response {
            let reply_card = container(
                column([])
                    .spacing(8)
                    .width(Length::Fill)
                    .push(
                        row([])
                            .spacing(8)
                            .align_y(Alignment::Center)
                            .push(text::caption(format!("{} · {} ms", resp.helper, resp.duration_ms)))
                            .push(space::horizontal())
                            .push(button::standard(tr("ask_ai_copy_reply")).on_press(Message::AiCopyReply))
                            .push(button::text(tr("clear")).on_press(Message::AiClear)),
                    )
                    .push(divider::horizontal::default())
                    .push(text::body(resp.reply.clone()).size(13.0)),
            )
            .padding(10)
            .width(Length::Fill)
            .class(skin::card(&self.resolved_skin));
            col = col.push(reply_card);
        }

        col.into()
    }

    fn settings_page(&self) -> Element<'_, Message> {
        let mut col = column([]).spacing(12).width(Length::Fill);

        // Capture & OCR section
        col = col.push(text::caption(tr("settings_capture")));
        let mut cap_card = column([]).spacing(8).width(Length::Fill);
        cap_card = cap_card
            .push(setting_toggle(
                tr("settings_auto_copy_image"),
                self.prefs.auto_copy_image,
                Message::ToggleAutoCopyImage,
            ))
            .push(setting_toggle(
                tr("settings_auto_copy_ocr"),
                self.prefs.auto_copy_ocr,
                Message::ToggleAutoCopyOcr,
            ))
            .push(setting_toggle(
                tr("settings_hide_on_capture"),
                self.prefs.hide_on_capture,
                Message::ToggleHideOnCapture,
            ))
            .push(setting_toggle(
                tr("settings_ask_ai"),
                self.prefs.ask_ai_enabled,
                Message::ToggleAskAiEnabled,
            ));

        // OCR language presets
        let ocr_buttons: Vec<Element<'_, Message>> = self
            .ocr_lang_presets()
            .into_iter()
            .map(|l| {
                let active = self.prefs.ocr_language == l;
                let btn = if active {
                    button::suggested(l.clone())
                } else {
                    button::standard(l.clone())
                };
                btn.on_press(Message::SetOcrLang(l)).into()
            })
            .collect();
        cap_card = cap_card
            .push(text::caption(tr("ocr_lang")))
            .push(flex_row(ocr_buttons).row_spacing(6).column_spacing(6));

        col = col.push(
            container(cap_card)
                .padding(10)
                .width(Length::Fill)
                .class(skin::card(&self.resolved_skin)),
        );

        // Appearance section (Language, Corners, Skin)
        col = col.push(text::caption(tr("settings_appearance")));
        let mut app_card = column([]).spacing(8).width(Length::Fill);

        // Languages
        let lang_btns: Vec<Element<'_, Message>> = choices()
            .into_iter()
            .map(|(code, label)| {
                let active = self.prefs.language == code;
                let btn = if active {
                    button::suggested(label)
                } else {
                    button::standard(label)
                };
                btn.on_press(Message::SetLanguage(code)).into()
            })
            .collect();
        app_card = app_card
            .push(text::caption(tr("settings_language")))
            .push(flex_row(lang_btns).row_spacing(6).column_spacing(6));

        // Corners
        let corner_btns: Vec<Element<'_, Message>> = corners::CHOICES
            .iter()
            .map(|&c| {
                let active = self.prefs.corners == c;
                let btn = if active {
                    button::suggested(c)
                } else {
                    button::standard(c)
                };
                btn.on_press(Message::SetCorners(c.to_string())).into()
            })
            .collect();
        app_card = app_card
            .push(text::caption(tr("settings_corners")))
            .push(flex_row(corner_btns).row_spacing(6).column_spacing(6));

        // Skins
        let skin_btns: Vec<Element<'_, Message>> = skin::APP_SKINS
            .iter()
            .map(|&s| {
                let active = self.prefs.skin == s;
                let label = skin::label(s, tr);
                let btn = if active {
                    button::suggested(label)
                } else {
                    button::standard(label)
                };
                btn.on_press(Message::SetSkin(s.to_string())).into()
            })
            .collect();
        app_card = app_card
            .push(text::caption(tr("settings_skin")))
            .push(flex_row(skin_btns).row_spacing(6).column_spacing(6));

        col = col.push(
            container(app_card)
                .padding(10)
                .width(Length::Fill)
                .class(skin::card(&self.resolved_skin)),
        );

        // Updates section
        col = col.push(update_ui::settings_section(
            &self.update.status,
            &self.update.prefs,
            self.update.busy,
            &self.update.labels,
            Message::Update,
        ));

        // MCP server info
        col = col.push(text::caption(tr("settings_mcp")));
        col = col.push(
            container(
                column([])
                    .spacing(4)
                    .push(text::body("maprisma-screenshot --mcp").size(12.5))
                    .push(text::caption(tr("settings_mcp_hint"))),
            )
            .padding(10)
            .width(Length::Fill)
            .class(skin::sub_card(&self.resolved_skin)),
        );

        col.into()
    }
}

fn setting_toggle<'a>(label: String, value: bool, on_toggle: impl Fn(bool) -> Message + 'a) -> Element<'a, Message> {
    row([])
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .push(text::body(label).size(13.0).width(Length::Fill))
        .push(toggler(value).on_toggle(on_toggle))
        .into()
}

fn mode_label(mode: CaptureMode) -> String {
    match mode {
        CaptureMode::Region => tr("mode_region"),
        CaptureMode::Full => tr("mode_full"),
        CaptureMode::Window => tr("mode_window"),
    }
}

fn svg_glyph<'a>(bytes: &'static [u8], size: f32) -> Element<'a, Message> {
    svg(iced_svg::Handle::from_memory(bytes))
        .symbolic(true)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .into()
}

impl<const WINDOW: bool> cosmic::Application for Panel<WINDOW> {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = LaunchFlags;
    type Message = Message;
    const APP_ID: &'static str = if WINDOW { WINDOW_APP_ID } else { APP_ID };

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(mut core: Core, flags: Self::Flags) -> (Self, Task<Self::Message>) {
        let prefs = load_prefs();
        i18n::set_language(&prefs.language);
        corners::set_current(&prefs.corners);
        if flags.window_mode {
            look::solid(&mut core);
        }

        let history = ScreenshotHistory::load();
        let selected_id = history.latest().map(|e| e.id.clone());
        let installed_ocr_langs = ocr::available_languages();
        let tesseract_ok = ocr::tesseract_installed();
        let ai_helper_label = ai::resolve_helper(&ai::shared_helper_choice())
            .unwrap_or_else(|| "none detected".into());

        let start_size = window_size::parse(prefs.window_size.as_ref()).unwrap_or((POPUP_WIDTH, POPUP_HEIGHT));
        let saved_pos = window_size::parse_position(prefs.window_position.as_ref());
        if flags.window_mode
            && let Some(pos) = saved_pos
        {
            window_size::restore_position(Some(pos), start_size);
        }

        let update_app = if flags.window_mode {
            &UPDATE_APP_WINDOW
        } else {
            &UPDATE_APP_APPLET
        };
        let update_state = UpdateState::load(update_app);

        let mut panel = Self {
            core,
            window_mode: flags.window_mode,
            popup: None,
            prefs,
            history,
            selected_id,
            installed_ocr_langs,
            tesseract_ok,
            page: Page::Main,
            busy_label: None,
            hid_for_capture: false,
            status_banner: None,
            error_banner: None,
            ai_input: String::new(),
            ai_include_context: true,
            ai_busy: false,
            ai_response: None,
            ai_error: None,
            ai_helper_label,
            resolved_skin: String::new(),
            cached_theme: None,
            size_debounce: window_size::Debounce::new(start_size).with_position(saved_pos),
            shot_phase: shot::Phase::Idle,
            update: update_state,
        };
        panel.refresh_theme();

        let upd_task = Task::perform(update_ui::check_if_due(update_app, false), move |status| {
            cosmic::Action::App(Message::Update(update_ui::UpdateMsg::CheckFinished(
                status.unwrap_or_else(|| update::load_status(update_app)),
            )))
        });

        let title_task = if let Some(id) = panel.core.main_window_id() {
            panel.set_window_title(APP_NAME.into(), id)
        } else {
            Task::none()
        };

        (panel, Task::batch([title_task, upd_task]))
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        let mut subs = vec![
            cosmic::iced::event::listen_with(|event, _status, _id| match event {
                cosmic::iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    Some(Message::KeyEvent(key, modifiers))
                }
                cosmic::iced::Event::Window(window::Event::Resized(size)) => {
                    Some(Message::WindowResized(size.width, size.height))
                }
                _ => None,
            }),
            cosmic::iced::time::every(Duration::from_millis(600)).map(|_| Message::Tick),
        ];

        if self.window_mode {
            subs.push(Subscription::run(|| {
                cosmic::iced::futures::stream::unfold(CLOSE_WINDOW.subscribe(), |mut rx| async move {
                    loop {
                        if *rx.borrow_and_update() {
                            return Some((Message::CloseRequested, rx));
                        }
                        if rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                })
            }));
            subs.push(Subscription::run(|| {
                cosmic::iced::futures::stream::unfold(RELOAD_HISTORY.subscribe(), |mut rx| async move {
                    loop {
                        if rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                        return Some((Message::HistoryReloaded, rx));
                    }
                })
            }));
        }

        Subscription::batch(subs)
    }

    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        match message {
            Message::TogglePopup => {
                if self.window_mode {
                    return Task::none();
                }
                if self.popup.is_some() {
                    return self.close_popup();
                }
                toggle_window();
            }
            Message::Capture(mode, run_ocr) => {
                self.error_banner = None;
                self.status_banner = None;
                self.busy_label = Some(if run_ocr {
                    format!("{} + OCR…", tr("capturing"))
                } else {
                    tr("capturing")
                });
                let hide = self.prefs.hide_on_capture;
                let hide_task = if hide {
                    if self.window_mode {
                        if let Some(id) = self.core.main_window_id() {
                            self.hid_for_capture = true;
                            window::minimize(id, true)
                        } else {
                            Task::none()
                        }
                    } else if self.popup.is_some() {
                        self.close_popup()
                    } else {
                        Task::none()
                    }
                } else {
                    Task::none()
                };
                let req = CaptureRequest {
                    mode,
                    delay_secs: self.prefs.delay_secs,
                    run_ocr,
                    ocr_lang: self.prefs.ocr_language.clone(),
                    copy_image: self.prefs.auto_copy_image && !run_ocr,
                    copy_ocr_text: self.prefs.auto_copy_ocr && run_ocr,
                    save_dir: self.prefs.effective_save_dir(),
                };
                let cap_task = Task::perform(
                    tokio::task::spawn_blocking(move || {
                        if hide {
                            std::thread::sleep(Duration::from_millis(180));
                        }
                        capture::capture_now(&req)
                    }),
                    |res| {
                        let out = match res {
                            Ok(r) => r,
                            Err(e) => Err(format!("Capture worker failed: {e}")),
                        };
                        cosmic::Action::App(Message::CaptureFinished(out))
                    },
                );
                return Task::batch([hide_task, cap_task]);
            }
            Message::CaptureFinished(res) => {
                self.busy_label = None;
                let restore_task = if self.hid_for_capture {
                    self.hid_for_capture = false;
                    if let Some(id) = self.core.main_window_id() {
                        window::minimize(id, false)
                    } else {
                        Task::none()
                    }
                } else {
                    Task::none()
                };
                match res {
                    Ok(outcome) => {
                        self.history = ScreenshotHistory::load();
                        self.selected_id = Some(outcome.entry.id.clone());
                        if let Some(err) = outcome.ocr_error {
                            self.error_banner = Some(err);
                        } else if outcome.ocr_copied {
                            let chars = outcome.entry.ocr_text.as_deref().map(str::len).unwrap_or(0);
                            self.status_banner = Some(trf("ocr_done", &[("n", &chars.to_string())]));
                        } else if outcome.image_copied {
                            self.status_banner = Some(tr("copied_image"));
                        } else {
                            self.status_banner = Some(outcome.entry.path);
                        }
                    }
                    Err(err) => {
                        if err != "Selection cancelled" {
                            self.error_banner = Some(err);
                        }
                    }
                }
                return restore_task;
            }
            Message::SelectEntry(id) => {
                self.selected_id = Some(id);
            }
            Message::CopyImage(id) => {
                if let Some(entry) = self.history.get(&id) {
                    let path = PathBuf::from(&entry.path);
                    return Task::perform(
                        tokio::task::spawn_blocking(move || {
                            let bytes = capture::read_regular_file_bounded(&path, 64 * 1024 * 1024)?;
                            capture::copy_png_to_clipboard(&bytes)
                        }),
                        |r| {
                            let res = match r {
                                Ok(inner) => inner,
                                Err(e) => Err(format!("Copy worker failed: {e}")),
                            };
                            cosmic::Action::App(Message::CopyImageFinished(res))
                        },
                    );
                }
            }
            Message::CopyImageFinished(res) => match res {
                Ok(()) => {
                    self.error_banner = None;
                    self.status_banner = Some(tr("copied_image"));
                }
                Err(err) => self.error_banner = Some(err),
            },
            Message::CopyOcrText(id) => {
                if let Some(text) = self.history.get(&id).and_then(|e| e.ocr_text.as_deref()) {
                    match capture::copy_text_to_clipboard(text) {
                        Ok(()) => {
                            self.error_banner = None;
                            self.status_banner = Some(tr("copied_text"));
                        }
                        Err(err) => self.error_banner = Some(err),
                    }
                }
            }
            Message::RunOcr(id) => {
                let Some(entry) = self.history.get(&id) else {
                    return Task::none();
                };
                let path = PathBuf::from(&entry.path);
                let lang = self.prefs.ocr_language.clone();
                let auto_copy = self.prefs.auto_copy_ocr;
                self.busy_label = Some(tr("ocr_running"));
                self.error_banner = None;
                return Task::perform(
                    tokio::task::spawn_blocking(move || {
                        let res = ocr::run_ocr(&path, &lang)?;
                        if auto_copy && !res.text.is_empty() {
                            let _ = capture::copy_text_to_clipboard(&res.text);
                        }
                        Ok::<OcrResult, String>(res)
                    }),
                    move |r| {
                        let res = match r {
                            Ok(inner) => inner,
                            Err(e) => Err(format!("OCR worker failed: {e}")),
                        };
                        cosmic::Action::App(Message::OcrFinished(id, res))
                    },
                );
            }
            Message::OcrFinished(id, res) => {
                self.busy_label = None;
                match res {
                    Ok(ocr_res) => {
                        let chars = ocr_res.text.len();
                        let text = ocr_res.text;
                        let lang = ocr_res.language;
                        let _ = ScreenshotHistory::mutate(|h| {
                            h.update_ocr(&id, text, lang);
                        });
                        self.history = ScreenshotHistory::load();
                        self.status_banner = Some(if chars == 0 {
                            tr("ocr_empty")
                        } else {
                            trf("ocr_done", &[("n", &chars.to_string())])
                        });
                    }
                    Err(err) => self.error_banner = Some(err),
                }
            }
            Message::TogglePin(id) => {
                let _ = ScreenshotHistory::mutate(|h| {
                    h.toggle_pin(&id);
                });
                self.history = ScreenshotHistory::load();
            }
            Message::DeleteEntry(id) => {
                let _ = ScreenshotHistory::mutate(|h| {
                    h.delete(&id, true);
                });
                self.history = ScreenshotHistory::load();
                if self.selected_id.as_deref() == Some(id.as_str()) {
                    self.selected_id = self.history.latest().map(|e| e.id.clone());
                }
            }
            Message::OpenFolder(path) => {
                let p = PathBuf::from(&path);
                let dir = p.parent().unwrap_or(&p);
                if let Err(err) = capture::open_folder(dir) {
                    self.error_banner = Some(err);
                }
            }
            Message::SetDelay(sec) => {
                self.prefs.delay_secs = sec;
                let _ = save_pref_key("delay_secs", serde_json::json!(sec));
            }
            Message::SetOcrLang(lang) => {
                if ocr::is_valid_lang_spec(&lang) {
                    self.prefs.ocr_language = lang.clone();
                    let _ = save_pref_key("ocr_language", serde_json::json!(lang));
                }
            }
            Message::ToggleAutoCopyImage(v) => {
                self.prefs.auto_copy_image = v;
                let _ = save_pref_key("auto_copy_image", serde_json::json!(v));
            }
            Message::ToggleAutoCopyOcr(v) => {
                self.prefs.auto_copy_ocr = v;
                let _ = save_pref_key("auto_copy_ocr", serde_json::json!(v));
            }
            Message::ToggleHideOnCapture(v) => {
                self.prefs.hide_on_capture = v;
                let _ = save_pref_key("hide_on_capture", serde_json::json!(v));
            }
            Message::ToggleAskAiEnabled(v) => {
                self.prefs.ask_ai_enabled = v;
                let _ = save_pref_key("ask_ai_enabled", serde_json::json!(v));
            }
            Message::SetLanguage(lang) => {
                self.prefs.language = lang.clone();
                i18n::set_language(&lang);
                let _ = save_pref_key("language", serde_json::json!(lang));
            }
            Message::SetCorners(c) => {
                self.prefs.corners = corners::normalize(&c).into();
                self.refresh_theme();
                let _ = save_pref_key("corners", serde_json::json!(self.prefs.corners));
            }
            Message::SetSkin(s) => {
                self.prefs.skin = skin::normalize_app(Some(&s)).into();
                self.refresh_theme();
                let _ = save_pref_key("skin", serde_json::json!(self.prefs.skin));
            }
            Message::OpenPage(page) => {
                self.page = page;
                self.update.menu_open = false;
                if page == Page::AskAi {
                    self.ai_helper_label = ai::resolve_helper(&ai::shared_helper_choice())
                        .unwrap_or_else(|| "none detected".into());
                    return cosmic::widget::text_input::focus(ASK_AI_ID.clone());
                }
            }
            Message::AiInputChanged(s) => {
                self.ai_input = s;
            }
            Message::AiChipSelected(chip) => {
                self.ai_input = chip;
                return self.update(Message::AiSubmit);
            }
            Message::AiToggleContext(v) => {
                self.ai_include_context = v;
            }
            Message::AiSubmit => {
                let prompt = self.ai_input.trim().to_string();
                if prompt.is_empty() || self.ai_busy {
                    return Task::none();
                }
                self.ai_busy = true;
                self.ai_error = None;
                let (img_path, ocr_text) = if self.ai_include_context {
                    if let Some(entry) = self.selected_entry() {
                        (Some(PathBuf::from(&entry.path)), entry.ocr_text.clone())
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };
                return Task::perform(
                    tokio::task::spawn_blocking(move || {
                        ai::ask_ai(&prompt, img_path.as_deref(), ocr_text.as_deref())
                    }),
                    |r| {
                        let res = match r {
                            Ok(inner) => inner,
                            Err(e) => Err(format!("AI worker failed: {e}")),
                        };
                        cosmic::Action::App(Message::AiFinished(res))
                    },
                );
            }
            Message::AiFinished(res) => {
                self.ai_busy = false;
                match res {
                    Ok(resp) => self.ai_response = Some(resp),
                    Err(err) => self.ai_error = Some(err),
                }
            }
            Message::AiCopyReply => {
                if let Some(resp) = &self.ai_response {
                    match capture::copy_text_to_clipboard(&resp.reply) {
                        Ok(()) => self.status_banner = Some(tr("copied_text")),
                        Err(err) => self.error_banner = Some(err),
                    }
                }
            }
            Message::AiClear => {
                self.ai_response = None;
                self.ai_error = None;
                self.ai_input.clear();
            }
            Message::DismissBanner => {
                self.status_banner = None;
                self.error_banner = None;
            }
            Message::HistoryReloaded => {
                self.history = ScreenshotHistory::load();
                self.prefs = load_prefs();
                i18n::set_language(&self.prefs.language);
                self.refresh_theme();
                if self.selected_id.is_none() {
                    self.selected_id = self.history.latest().map(|e| e.id.clone());
                }
            }
            Message::CloseRequested => {
                return self.shutdown();
            }
            Message::KeyEvent(key, modifiers) => {
                if shot::is_shot_key(&key, modifiers) {
                    return self.update(Message::ShotStart);
                }
                if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                    let step = esc_step(EscState {
                        shown: self.window_mode || self.popup.is_some(),
                        note: self.shot_phase.open(),
                        menus: self.update.menu_open,
                        subpage: self.page != Page::Main,
                    });
                    match step {
                        EscStep::Note => self.shot_phase = shot::Phase::Idle,
                        EscStep::Menus => self.update.menu_open = false,
                        EscStep::Back => self.page = Page::Main,
                        EscStep::Close => return self.shutdown(),
                        EscStep::Nothing => {}
                    }
                }
            }
            Message::WindowResized(w, h) => {
                if self.window_mode {
                    self.size_debounce.resized(w, h, Instant::now());
                }
            }
            Message::Tick => {
                if self.window_mode
                    && let Some(size) = self.size_debounce.due(
                        Instant::now(),
                        || window_size::not_users_size(self.prefs.corners == "square"),
                    )
                {
                    let _ = save_pref_key(window_size::KEY, window_size::to_value(size));
                }
                if look::is_refresh_due() {
                    return look::refresh_task(|changed| cosmic::Action::App(Message::LookRefreshed(changed)));
                }
            }
            Message::LookRefreshed(changed) => {
                let resolved = skin::resolve_app_skin(Some(&self.prefs.skin)).to_string();
                if changed || resolved != self.resolved_skin {
                    self.refresh_theme();
                }
            }
            Message::ShotStart => {
                if matches!(self.shot_phase, shot::Phase::Busy | shot::Phase::Noting) {
                    return Task::none();
                }
                if let Some(id) = self.core.main_window_id() {
                    self.shot_phase = shot::Phase::Busy;
                    return window::screenshot(id).map(|shot_img| {
                        let saved = shot::save_screenshot_for(
                            &SHOT_APP,
                            &shot_img.rgba,
                            shot_img.size.width,
                            shot_img.size.height,
                        );
                        cosmic::Action::App(Message::ShotCaptured(saved))
                    });
                }
            }
            Message::ShotCaptured(res) => match res {
                Ok(saved) => {
                    self.shot_phase = shot::Phase::Note {
                        path: saved.path,
                        shown: saved.shown,
                        text: String::new(),
                    };
                    return cosmic::widget::text_input::focus(NOTE_ID.clone());
                }
                Err(err) => self.shot_phase = shot::Phase::Error(err),
            },
            Message::ShotNoteInput(s) => {
                if let shot::Phase::Note { text, .. } = &mut self.shot_phase {
                    *text = s;
                }
            }
            Message::ShotNoteDone => {
                if let shot::Phase::Note { path, text, .. } = std::mem::replace(&mut self.shot_phase, shot::Phase::Idle)
                {
                    let trimmed = text.trim().to_string();
                    if !trimmed.is_empty() {
                        self.shot_phase = shot::Phase::Noting;
                        return Task::perform(
                            tokio::task::spawn_blocking(move || shot::save_note_for(&SHOT_APP, &path, &trimmed)),
                            |r| {
                                let res = match r {
                                    Ok(inner) => inner.map(|_| ()).map_err(|e| e.to_string()),
                                    Err(e) => Err(e.to_string()),
                                };
                                cosmic::Action::App(Message::ShotNoteSaved(res))
                            },
                        );
                    }
                }
            }
            Message::ShotNoteSaved(res) => match res {
                Ok(()) => self.shot_phase = shot::Phase::Idle,
                Err(err) => self.shot_phase = shot::Phase::Error(err),
            },
            Message::Update(msg) => match msg {
                update_ui::UpdateMsg::ToggleMenu => self.update.menu_open = !self.update.menu_open,
                update_ui::UpdateMsg::Check => {
                    if !self.update.busy {
                        self.update.busy = true;
                        self.update.progress = Some(update::Progress::Checking);
                        let app = self.update_app();
                        return Task::perform(update_ui::check_if_due(app, true), move |status| {
                            cosmic::Action::App(Message::Update(update_ui::UpdateMsg::CheckFinished(
                                status.unwrap_or_else(|| update::load_status(app)),
                            )))
                        });
                    }
                }
                update_ui::UpdateMsg::UpdateNow => {
                    if !self.update.busy {
                        self.update.busy = true;
                        self.update.menu_open = false;
                        self.update.progress = Some(update::Progress::Checking);
                        let app = self.update_app();
                        return update_ui::run_update_task(app, |m| cosmic::Action::App(Message::Update(m)));
                    }
                }
                update_ui::UpdateMsg::UpdateViaSettings => {
                    self.update.menu_open = false;
                    if let Err(err) = update::launch_settings_update(self.update_app().id) {
                        self.update.progress = Some(update::Progress::Failed(err.to_string()));
                    }
                }
                update_ui::UpdateMsg::OpenReleaseNotes => {
                    let url = self
                        .update
                        .status
                        .latest
                        .as_ref()
                        .map(|r| r.release_url.clone())
                        .or_else(|| {
                            self.update_app()
                                .validated_repo()
                                .map(|repo| format!("https://github.com/{repo}/releases"))
                        });
                    if let Some(url) = url
                        && let Err(err) = update::open_url(&url)
                    {
                        self.update.progress = Some(update::Progress::Failed(err.to_string()));
                    }
                }
                update_ui::UpdateMsg::OpenSettings => {
                    self.update.menu_open = false;
                    self.page = Page::Settings;
                }
                update_ui::UpdateMsg::SetSchedule(schedule) => {
                    self.update.prefs.schedule = schedule;
                    let _ = update::set_prefs(self.update_app(), self.update.prefs);
                }
                update_ui::UpdateMsg::SetCompat(compat) => {
                    self.update.prefs.compat = compat;
                    if update::set_prefs(self.update_app(), self.update.prefs).is_ok() {
                        self.update.status = update::load_status(self.update_app());
                    }
                }
                update_ui::UpdateMsg::CheckFinished(status) => {
                    self.update.busy = false;
                    if matches!(self.update.progress, Some(update::Progress::Checking)) {
                        self.update.progress = None;
                    }
                    self.update.status = status;
                }
                update_ui::UpdateMsg::Progress(p) => self.update.progress = Some(p),
                update_ui::UpdateMsg::UpdateFinished(res) => {
                    self.update.busy = false;
                    match res {
                        Ok(restart) => {
                            self.update.progress = Some(update::Progress::Restarting);
                            if update::relaunch(&restart).is_ok() {
                                return self.shutdown();
                            }
                        }
                        Err(reason) => self.update.progress = Some(update::Progress::Failed(reason)),
                    }
                }
                update_ui::UpdateMsg::DismissError => {
                    self.update.progress = None;
                    self.update.status.error = None;
                }
            },
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Self::Message> {
        look::keep_fonts();
        if self.window_mode {
            return self.themed_window_content();
        }
        let horizontal = matches!(self.core.applet.anchor, PanelAnchor::Top | PanelAnchor::Bottom);
        let padding = self.core.applet.suggested_padding(true).0;
        let size = self.core.applet.suggested_size(true).0 as f32;
        let btn = button::custom(svg_glyph(GLYPH_CAMERA, size))
            .padding(if horizontal { [0, padding] } else { [padding, 0] })
            .on_press_down(Message::TogglePopup)
            .class(theme::Button::AppletIcon);
        autosize::autosize(btn, AUTOSIZE_ID.clone()).into()
    }

    fn view_window(&self, _id: window::Id) -> Element<'_, Self::Message> {
        look::keep_fonts();
        if self.window_mode {
            return self.themed_window_content();
        }
        self.core.applet.popup_container(self.popup_content()).into()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        if self.window_mode {
            None
        } else {
            Some(cosmic::applet::style())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_hierarchy() {
        let all = EscState {
            shown: true,
            note: true,
            menus: true,
            subpage: true,
        };
        assert_eq!(esc_step(all), EscStep::Note);
        assert_eq!(esc_step(EscState { note: false, ..all }), EscStep::Menus);
        assert_eq!(esc_step(EscState { note: false, menus: false, ..all }), EscStep::Back);
        assert_eq!(esc_step(EscState { shown: true, ..Default::default() }), EscStep::Close);
        assert_eq!(esc_step(EscState::default()), EscStep::Nothing);
    }

    #[test]
    fn cli_modes() {
        assert_eq!(decide_cli_mode(&[], false), CliAction::Window);
        assert_eq!(decide_cli_mode(&[], true), CliAction::Applet);
        assert_eq!(decide_cli_mode(&["--applet".into()], false), CliAction::Applet);
        assert_eq!(decide_cli_mode(&["--window".into()], true), CliAction::Window);
        assert_eq!(decide_cli_mode(&["--mcp".into()], false), CliAction::Mcp);
        assert_eq!(decide_cli_mode(&["--version".into()], false), CliAction::Version);
        assert_eq!(decide_cli_mode(&["--help".into()], false), CliAction::Help);
        assert_eq!(
            decide_cli_mode(&["--capture".into(), "region".into(), "--ocr".into(), "--delay".into(), "2".into()], false),
            CliAction::Capture {
                mode: CaptureMode::Region,
                ocr: true,
                delay_secs: 2,
                ocr_lang: None,
                copy: true,
            }
        );
    }
}
