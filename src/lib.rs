pub mod aria2;
pub mod chunked;
pub mod manager;
pub mod multilink;
#[cfg(target_os = "android")]
mod android_share;
#[cfg(all(target_os = "android", ndk_hash_memory_shim))]
mod ndk_shim;
pub mod probe;
pub mod stream;
pub mod video;
mod add_dialog;

use manager::{Cmd, Manager, Settings, Snapshot};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

slint::include_modules!();

/// Plattformabhaengige Pfade
pub struct Platform {
    pub data_dir: PathBuf,
    pub default_download_dir: PathBuf,
    pub aria2_bin: PathBuf,
    /// ffmpeg fuer Videos (Android: libffmpeg.so im nativeLibraryDir)
    pub ffmpeg_bin: PathBuf,
    pub ca_bundle: Option<PathBuf>,
    /// Android: aria2 beim Schliessen der Activity weiterlaufen lassen
    pub keep_aria2_running: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Config {
    max_connections: u32,
    max_concurrent: u32,
    download_dir: String,
    rpc_secret: String,
    multilink: bool,
    avoid_slow: bool,
    /// Grundfarbe als #rrggbb
    accent: String,
    /// Tempolimit in Bytes/s, 0 = aus
    speed_limit: u64,
    /// Videos: Qualitaet, Container, SponsorBlock je Kategorie
    video: video::VideoSettings,
}

/// Stufen fuers Tempolimit (Bytes/s), 0 = aus
const LIMITS: [u64; 10] = [0, 256 << 10, 512 << 10, 1 << 20, 2 << 20, 5 << 20, 10 << 20, 20 << 20, 50 << 20, 100 << 20];

fn limit_label(b: u64) -> String {
    if b == 0 { "aus".into() } else if b < 1 << 20 { format!("{} KB/s", b >> 10) } else { format!("{} MB/s", b >> 20) }
}

impl Default for Config {
    fn default() -> Self {
        Config { max_connections: 8, max_concurrent: 3, download_dir: String::new(), rpc_secret: String::new(),
            multilink: false,
            avoid_slow: true,
            accent: "#2e7d32".into(),
            speed_limit: 0,
            video: video::VideoSettings::default(),
        }
    }
}

fn load_config(path: &Path) -> Config {
    std::fs::read(path).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

fn save_config(path: &Path, c: &Config) {
    if let Ok(d) = serde_json::to_vec_pretty(c) {
        let _ = std::fs::write(path, d);
    }
}

fn random_secret() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut s = String::new();
    for i in 0..2u8 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u8(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        h.write_u32(std::process::id());
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s
}

thread_local! {
    /// Im Auswahlmodus markierte Karten (nur UI-Thread)
    static SELECTED: std::cell::RefCell<std::collections::HashSet<String>> = Default::default();
}

/// Markierungen in die Liste uebernehmen, verschwundene Eintraege vergessen, Anzahl setzen
fn refresh_selection(ui: &AppWindow) {
    let rows = ui.get_downloads();
    let Some(model) = rows.as_any().downcast_ref::<VecModel<DownloadItem>>() else { return };
    let ids: std::collections::HashSet<String> = model.iter().map(|it| it.id.to_string()).collect();
    let count = SELECTED.with(|s| {
        let mut s = s.borrow_mut();
        s.retain(|id| ids.contains(id));
        for i in 0..model.row_count() {
            if let Some(mut it) = model.row_data(i) {
                let sel = s.contains(it.id.as_str());
                if it.selected != sel {
                    it.selected = sel;
                    model.set_row_data(i, it);
                }
            }
        }
        s.len()
    });
    ui.set_selected_count(count as i32);
}

fn to_item(r: manager::Row) -> DownloadItem {
    DownloadItem {
        selected: SELECTED.with(|s| s.borrow().contains(&r.id)),
        id: r.id.into(),
        name: r.name.into(),
        state: r.state.into(),
        state_text: r.state_text.into(),
        progress: r.progress,
        sizes: r.sizes.into(),
        speed: r.speed.into(),
        eta: r.eta.into(),
        info: r.info.into(),
        error: r.error.into(),
        url: r.url.into(),
        links: r.links.into(),
        mobile_share: r.mobile_share,
        path: r.path.into(),
        resume_ms: r.resume_ms as i32,
    }
}

/// Zaehlt UI-Instanzen. Android startet fuer jede neue Activity ein eigenes android_main
/// im selben Prozess; eine alte Instanz kann weiterlaufen, obwohl ihre Activity weg ist.
static UI_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn run(p: Platform) -> Result<(), slint::PlatformError> {
    install_tls_provider();
    let my_gen = UI_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let ui = AppWindow::new()?;
    std::fs::create_dir_all(&p.data_dir).ok();
    let cfg_path = p.data_dir.join("settings.json");
    let mut cfg = load_config(&cfg_path);
    if cfg.rpc_secret.is_empty() {
        cfg.rpc_secret = random_secret();
    }
    if cfg.download_dir.is_empty() {
        cfg.download_dir = p.default_download_dir.display().to_string();
    }
    save_config(&cfg_path, &cfg);
    // Absturz beim letzten Lauf? Meldung anzeigen (erste Zeile genuegt)
    let crash_file = p.data_dir.join("crash.txt");
    if let Ok(c) = std::fs::read_to_string(&crash_file) {
        let first = c.lines().next().unwrap_or("").to_string();
        ui.set_message(format!("Letzter Absturz: {first}").into());
        let _ = std::fs::remove_file(&crash_file);
    }

    ui.set_set_max_connections(cfg.max_connections as i32);
    ui.set_set_max_concurrent(cfg.max_concurrent as i32);
    ui.set_set_download_dir(cfg.download_dir.clone().into());
    let model = Rc::new(VecModel::<DownloadItem>::default());
    ui.set_downloads(ModelRc::from(model.clone()));

    let settings = Settings {
        max_connections: cfg.max_connections,
        max_concurrent: cfg.max_concurrent,
        download_dir: PathBuf::from(&cfg.download_dir),
        multilink: cfg.multilink,
        data_dir: p.data_dir.clone(),
        speed_limit: cfg.speed_limit,
        video: cfg.video.clone(),
        ffmpeg: p.ffmpeg_bin.clone(),
    };
    video_settings_ui(&ui, &cfg.video, &p.data_dir);
    ui.set_limit_labels(ModelRc::new(VecModel::from(
        LIMITS.iter().map(|b| SharedString::from(limit_label(*b))).collect::<Vec<_>>(),
    )));
    ui.set_set_speed_limit(LIMITS.iter().position(|b| *b == cfg.speed_limit).unwrap_or(0) as i32);
    ui.set_multilink_enabled(cfg.multilink);
    ui.set_set_avoid_slow(cfg.avoid_slow);
    multilink::global().set_avoid_slow(cfg.avoid_slow);
    if let Some(c) = parse_hex_color(&cfg.accent) {
        ui.global::<Theme>().set_accent(c);
    }
    let _ = std::fs::create_dir_all(&settings.download_dir);

    let (tx, rx) = mpsc::channel::<Cmd>();

    // ---- Worker-Thread: startet aria2 und laeuft dann in der Manager-Schleife ----
    {
        let weak = ui.as_weak();
        let tx2 = tx.clone();
        let launch = aria2::LaunchConfig {
            binary: p.aria2_bin.clone(),
            data_dir: p.data_dir.clone(),
            download_dir: settings.download_dir.clone(),
            ca_bundle: p.ca_bundle.clone(),
            secret: cfg.rpc_secret.clone(),
            max_concurrent: cfg.max_concurrent,
        };
        std::thread::spawn(move || {
            let push = {
                let weak = weak.clone();
                move |snap: Snapshot| {
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else { return };
                        ui.set_global_stat(snap.global.into());
                        ui.set_multilink_status(snap.multilink.into());
                        if let Some(m) = snap.message {
                            ui.set_message(m.into());
                        }
                        let rows = ui.get_downloads();
                        let Some(model) = rows.as_any().downcast_ref::<VecModel<DownloadItem>>() else { return };
                        let items: Vec<DownloadItem> = snap.rows.into_iter().map(to_item).collect();
                        if model.row_count() == items.len() {
                            for (i, it) in items.into_iter().enumerate() {
                                if model.row_data(i).as_ref() != Some(&it) {
                                    model.set_row_data(i, it);
                                }
                            }
                        } else {
                            model.set_vec(items);
                        }
                        refresh_selection(&ui);
                    });
                }
            };
            match aria2::Aria2::start(launch) {
                Ok(aria) => Manager::new(aria, settings, tx2, rx, Box::new(push)).run(),
                Err(e) => push(Snapshot {
                    rows: vec![],
                    global: "aria2 nicht gestartet".into(),
                    message: Some(e),
                    multilink: String::new(),
                }),
            }
        });
    }

    // ---- UI-Callbacks -> Befehle an den Worker ----
    let send = {
        let tx = tx.clone();
        move |c: Cmd| {
            let _ = tx.send(c);
        }
    };
    add_dialog::wire(&ui, send.clone(), PathBuf::from(&cfg.download_dir));
    ui.on_move({ let s = send.clone(); move |g, how| s(Cmd::Move(g.to_string(), how)) });
    ui.on_pause({ let s = send.clone(); move |g| s(Cmd::Pause(g.to_string())) });
    ui.on_resume({ let s = send.clone(); move |g| s(Cmd::Resume(g.to_string())) });
    ui.on_retry({ let s = send.clone(); move |g| s(Cmd::Retry(g.to_string())) });
    ui.on_remove({ let s = send.clone(); move |g, del| s(Cmd::Remove(g.to_string(), del)) });
    ui.on_toggle_select({
        let weak = ui.as_weak();
        move |id| {
            SELECTED.with(|s| {
                let mut s = s.borrow_mut();
                if !s.remove(id.as_str()) {
                    s.insert(id.to_string());
                }
            });
            if let Some(ui) = weak.upgrade() {
                refresh_selection(&ui);
            }
        }
    });
    ui.on_select_where({
        let weak = ui.as_weak();
        move |mode| {
            let Some(ui) = weak.upgrade() else { return };
            let rows = ui.get_downloads();
            SELECTED.with(|s| {
                let mut s = s.borrow_mut();
                s.clear();
                for it in rows.iter() {
                    if mode == 1 || (mode == 2 && it.state == "complete") {
                        s.insert(it.id.to_string());
                    }
                }
            });
            refresh_selection(&ui);
        }
    });
    ui.on_remove_selected({
        let s = send.clone();
        let weak = ui.as_weak();
        move |del| {
            let ids: Vec<String> = SELECTED.with(|sel| sel.borrow_mut().drain().collect());
            for id in ids {
                s(Cmd::Remove(id, del));
            }
            if let Some(ui) = weak.upgrade() {
                refresh_selection(&ui);
            }
        }
    });
    ui.on_play_item({ let s = send.clone(); move |id| s(Cmd::PlayItem(id.to_string())) });
    ui.on_pause_all({ let s = send.clone(); move || s(Cmd::PauseAll) });
    ui.on_resume_all({ let s = send.clone(); move || s(Cmd::ResumeAll) });
    ui.on_clear_finished({ let s = send.clone(); move || s(Cmd::ClearFinished) });
    ui.on_toggle_avoid_slow({
        let cfg_path = cfg_path.clone();
        move |on| {
            multilink::global().set_avoid_slow(on);
            let mut cfg = load_config(&cfg_path);
            cfg.avoid_slow = on;
            save_config(&cfg_path, &cfg);
        }
    });
    ui.on_accent_changed({
        let cfg_path = cfg_path.clone();
        move |c| {
            let mut cfg = load_config(&cfg_path);
            cfg.accent = format!("#{:02x}{:02x}{:02x}", c.red(), c.green(), c.blue());
            save_config(&cfg_path, &cfg);
        }
    });
    ui.on_share({
        let weak = ui.as_weak();
        move |url| {
            #[cfg(target_os = "android")]
            if android_share::share_text(&url) {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_message(format!("Link: {url}").into());
            }
        }
    });
    ui.on_open_file({
        let weak = ui.as_weak();
        move |path, position| {
            #[cfg(target_os = "android")]
            let r = android_share::open_file(&path, position);
            #[cfg(not(target_os = "android"))]
            let _ = position;
            #[cfg(not(target_os = "android"))]
            let r: Result<(), String> = Err(format!("Datei: {path}"));
            if let (Err(e), Some(ui)) = (r, weak.upgrade()) {
                ui.set_message(e.into());
            }
        }
    });
    ui.on_open_folder({
        let weak = ui.as_weak();
        move |path| {
            let dir = std::path::Path::new(path.as_str()).parent().map(|d| d.display().to_string()).unwrap_or_default();
            #[cfg(target_os = "android")]
            let r = android_share::open_folder(&dir);
            #[cfg(not(target_os = "android"))]
            let r: Result<(), String> = Err(format!("Ordner: {dir}"));
            if let (Err(e), Some(ui)) = (r, weak.upgrade()) {
                ui.set_message(e.into());
            }
        }
    });
    // Per "Teilen" aus anderen Apps empfangene Links abholen
    let share_timer = slint::Timer::default();
    {
        #[cfg(target_os = "android")]
        let play = send.clone();
        let weak = ui.as_weak();
        share_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(600), move || {
            // Geteilte Links gehoeren der neuesten Instanz (eine aeltere kann kurz parallel
            // laufen, bis Android ihre Activity zerstoert). Nicht quit_event_loop() aufrufen:
            // das beendet auch die neue Instanz.
            if UI_GENERATION.load(std::sync::atomic::Ordering::SeqCst) != my_gen {
                return;
            }
            #[cfg(target_os = "android")]
            if let (Some(text), Some(ui)) = (android_share::take_shared_text(), weak.upgrade()) {
                ui.set_add_text(extract_links(&text).into());
                ui.set_page(1);
            }
            // "Mit FerroDL abspielen" im Teilen-Menue: ohne Dialog streamen
            #[cfg(target_os = "android")]
            if let (Some(text), Some(ui)) = (android_share::take_play_text(), weak.upgrade()) {
                let links = extract_links(&text);
                if let Some(url) = links.split_whitespace().next() {
                    play(Cmd::Play(url.to_string(), None));
                }
                ui.set_page(0);
            }
            // neuer Link in der Zwischenablage -> Banner (nur wenn man gerade die Liste sieht)
            #[cfg(target_os = "android")]
            if let (Some(text), Some(ui)) = (android_share::take_new_clip(), weak.upgrade()) {
                let links = extract_links(&text);
                if !links.is_empty() && ui.get_page() == 0 && !known_url(&ui, &links) {
                    ui.set_clip_link(links.into());
                }
            }
            #[cfg(not(target_os = "android"))]
            let _ = &weak;
        });
    }
    ui.on_toggle_multilink({
        let s = send.clone();
        let cfg_path = cfg_path.clone();
        move |on| {
            let mut cfg = load_config(&cfg_path);
            cfg.multilink = on;
            save_config(&cfg_path, &cfg);
            s(Cmd::Multilink(on))
        }
    });
    {
        // Video-Einstellungen gelten sofort (wie Farbe/Toggles)
        let apply = {
            let s = send.clone();
            let weak = ui.as_weak();
            let cfg_path = cfg_path.clone();
            let data_dir = p.data_dir.clone();
            move |f: &dyn Fn(&mut video::VideoSettings)| {
                let mut cfg = load_config(&cfg_path);
                f(&mut cfg.video);
                save_config(&cfg_path, &cfg);
                if let Some(ui) = weak.upgrade() {
                    video_settings_ui(&ui, &cfg.video, &data_dir);
                }
                s(Cmd::VideoSettings(cfg.video));
            }
        };
        let a = apply.clone();
        ui.on_video_quality(move |i| {
            a(&|v| v.quality = video::Quality::ALL[(i.max(0) as usize).min(video::Quality::ALL.len() - 1)])
        });
        let a = apply.clone();
        ui.on_video_container(move |i| {
            a(&|v| v.container = video::Container::ALL[(i.max(0) as usize).min(video::Container::ALL.len() - 1)])
        });
        let a = apply.clone();
        ui.on_sb_action(move |cat, act| {
            let act = video::SbAction::ALL[(act.max(0) as usize).min(2)];
            a(&|v| {
                let cats: Vec<&str> = if cat < 0 {
                    video::SB_CATEGORIES.iter().map(|(k, _)| *k).collect()
                } else {
                    video::SB_CATEGORIES.get(cat as usize).map(|(k, _)| *k).into_iter().collect()
                };
                for c in cats {
                    v.sponsor_actions.insert(c.to_string(), act);
                }
            })
        });
        let weak = ui.as_weak();
        let data_dir = p.data_dir.clone();
        let cfg_path = cfg_path.clone();
        ui.on_refresh_stats(move || {
            if let Some(ui) = weak.upgrade() {
                video_settings_ui(&ui, &load_config(&cfg_path).video, &data_dir);
            }
        });
    }
    ui.on_save_settings({
        let s = send.clone();
        let weak = ui.as_weak();
        let cfg_path = cfg_path.clone();
        let data_dir = p.data_dir.clone();
        let ffmpeg = p.ffmpeg_bin.clone();
        move |conn, conc, dir, limit| {
            let mut cfg = load_config(&cfg_path);
            cfg.max_connections = conn.clamp(1, 16) as u32;
            cfg.max_concurrent = conc.clamp(1, 10) as u32;
            cfg.download_dir = dir.trim().to_string();
            cfg.speed_limit = LIMITS[(limit.max(0) as usize).min(LIMITS.len() - 1)];
            save_config(&cfg_path, &cfg);
            if let Some(ui) = weak.upgrade() {
                ui.set_set_max_connections(cfg.max_connections as i32);
                ui.set_set_max_concurrent(cfg.max_concurrent as i32);
                ui.set_set_download_dir(cfg.download_dir.clone().into());
                ui.set_set_speed_limit(LIMITS.iter().position(|b| *b == cfg.speed_limit).unwrap_or(0) as i32);
                add_dialog::set_default_dir(PathBuf::from(&cfg.download_dir));
            }
            s(Cmd::Settings(Settings {
                max_connections: cfg.max_connections,
                max_concurrent: cfg.max_concurrent,
                download_dir: PathBuf::from(cfg.download_dir),
                multilink: cfg.multilink,
                data_dir: data_dir.clone(),
                speed_limit: cfg.speed_limit,
                video: cfg.video.clone(),
                ffmpeg: ffmpeg.clone(),
            }))
        }
    });

    ui.run()?;
    drop(share_timer);
    let _ = tx.send(if p.keep_aria2_running { Cmd::Detach } else { Cmd::Quit });
    // Desktop: kurz warten, damit aria2 die Session speichert und sauber beendet
    if !p.keep_aria2_running {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Ok(())
}

/// Link ist schon in der Liste? Dann kein Zwischenablage-Banner.
#[cfg(target_os = "android")]
fn known_url(ui: &AppWindow, links: &str) -> bool {
    let rows = ui.get_downloads();
    links.split_whitespace().all(|l| rows.iter().any(|r| r.url == l))
}

/// Video-Einstellungen und Statistik in die Oberflaeche uebernehmen
fn video_settings_ui(ui: &AppWindow, v: &video::VideoSettings, data_dir: &Path) {
    let labels: Vec<SharedString> = video::Quality::ALL.iter().map(|q| q.label().into()).collect();
    ui.set_quality_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_set_video_quality(video::Quality::ALL.iter().position(|q| *q == v.quality).unwrap_or(0) as i32);
    ui.set_add_quality(ui.get_set_video_quality());
    ui.set_set_video_container(video::Container::ALL.iter().position(|c| *c == v.container).unwrap_or(0) as i32);
    let items: Vec<SbItem> = video::SB_CATEGORIES
        .iter()
        .map(|(k, l)| SbItem {
            label: (*l).into(),
            action: video::SbAction::ALL.iter().position(|a| *a == v.sb_action(k)).unwrap_or(0) as i32,
        })
        .collect();
    ui.set_sb_items(ModelRc::new(VecModel::from(items)));
    ui.set_video_stats(video::Stats::load(data_dir).summary().into());
    let cut = v.sb_wanted().iter().filter(|c| v.sb_action(c) == video::SbAction::Remove).count();
    add_dialog::set_video_hint(format!(
        "SponsorBlock: {}",
        if cut > 0 { format!("{cut} Kategorie(n) werden herausgeschnitten") } else { "nichts wird geschnitten".into() }
    ));
}

fn parse_hex_color(s: &str) -> Option<slint::Color> {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).ok()?;
    Some(slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// Holt aus geteiltem Text (z.B. "Schau mal: https://… ") die Links heraus.
pub fn extract_links(text: &str) -> String {
    let links: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ',' | ';')))
        .filter(|w| w.contains("://") || w.starts_with("magnet:"))
        .collect();
    if links.is_empty() { text.trim().to_string() } else { links.join(" ") }
}

/// rustls mit `ring` (kleiner und problemlos fuer Android cross-kompilierbar).
pub fn install_tls_provider() {
    #[allow(deprecated)] // ring: kein Post-Quantum-KEX, fuer einen Range-Check unkritisch
    let _ = rustls::crypto::ring::default_provider().install_default();
}

// ------------------------------------------------------------------ Android

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    let data_dir = app.internal_data_path().unwrap_or_else(|| PathBuf::from("/data/local/tmp/ferrodl"));
    install_android_panic_hook(data_dir.join("crash.txt"));
    alog("android_main gestartet");
    let external = app.external_data_path();
    if let Err(e) = slint::android::init(app) {
        panic!("Slint Android-Backend: {e}");
    }
    android_share::init();

    // Bevorzugt der oeffentliche Download-Ordner (Android 11+ erlaubt dort Dateien ohne
    // Berechtigung), sonst der App-eigene Ordner auf dem externen Speicher.
    let public = PathBuf::from("/storage/emulated/0/Download/FerroDL");
    let default_download_dir = if dir_writable(&public) {
        public
    } else {
        external.map(|e| e.join("Download")).unwrap_or_else(|| data_dir.join("Download"))
    };

    let platform = Platform {
        aria2_bin: native_lib_dir().map(|d| d.join("libaria2c.so")).unwrap_or_else(|| PathBuf::from("libaria2c.so")),
        ffmpeg_bin: native_lib_dir().map(|d| d.join("libffmpeg.so")).unwrap_or_else(|| PathBuf::from("libffmpeg.so")),
        ca_bundle: aria2::build_ca_bundle(&data_dir.join("ca-bundle.pem")),
        data_dir,
        default_download_dir,
        keep_aria2_running: true,
    };
    if let Err(e) = run(platform) {
        alog(&format!("run() fehlgeschlagen: {e}"));
    }
    alog("android_main beendet");
}

/// Diagnosemeldung: auf Android ins logcat, sonst auf stderr.
pub(crate) fn log_msg(msg: &str) {
    #[cfg(target_os = "android")]
    alog(msg);
    #[cfg(not(target_os = "android"))]
    eprintln!("FerroDL: {msg}");
}

/// Schreibt ins Android-Log (logcat, Tag "FerroDL"); stderr geht auf Android verloren.
#[cfg(target_os = "android")]
pub(crate) fn alog(msg: &str) {
    extern "C" {
        fn __android_log_write(prio: i32, tag: *const std::ffi::c_char, text: *const std::ffi::c_char) -> i32;
    }
    let tag = c"FerroDL";
    // logcat kuerzt lange Zeilen -> in Stuecken schreiben
    for chunk in msg.as_bytes().chunks(3000) {
        let text = std::ffi::CString::new(chunk.iter().copied().filter(|b| *b != 0).collect::<Vec<u8>>())
            .unwrap_or_default();
        unsafe { __android_log_write(6 /* ERROR */, tag.as_ptr(), text.as_ptr()) };
    }
}

/// Rust-Panics landen sonst nirgends: ins logcat und in eine Datei schreiben,
/// die beim naechsten Start angezeigt wird.
#[cfg(target_os = "android")]
fn install_android_panic_hook(crash_file: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("{info}\n\n{}", std::backtrace::Backtrace::force_capture());
        alog(&format!("PANIC: {msg}"));
        let _ = std::fs::write(&crash_file, &msg);
    }));
}

/// Ordner, in den Android die nativen Libraries entpackt hat (dort liegt libaria2c.so).
#[cfg(target_os = "android")]
fn native_lib_dir() -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    maps.lines()
        .filter_map(|l| l.split_whitespace().nth(5))
        .find(|p| p.ends_with("/libferrodl.so") && !p.contains('!'))
        .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
}

#[allow(dead_code)]
fn dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".ferrodl-write-test");
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

// ------------------------------------------------------------------ Desktop

#[cfg(not(target_os = "android"))]
pub fn desktop_platform() -> Platform {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"))
        .join("ferrodl");
    Platform {
        aria2_bin: std::env::var_os("FERRODL_ARIA2C").map(PathBuf::from).unwrap_or_else(|| "aria2c".into()),
        ffmpeg_bin: std::env::var_os("FERRODL_FFMPEG").map(PathBuf::from).unwrap_or_else(|| "ffmpeg".into()),
        default_download_dir: home.join("Downloads/FerroDL"),
        data_dir,
        ca_bundle: None,
        keep_aria2_running: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn links_from_shared_text() {
        assert_eq!(extract_links("Schau mal: https://a.de/x.iso (neu), sonst ftp://b/c"), "https://a.de/x.iso ftp://b/c");
        assert_eq!(extract_links("  nur text "), "nur text");
        assert_eq!(parse_hex_color("#2e7d32"), Some(slint::Color::from_rgb_u8(0x2e, 0x7d, 0x32)));
    }
}
