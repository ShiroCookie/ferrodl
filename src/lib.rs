pub mod aria2;
pub mod chunked;
mod files;
pub mod manager;
pub mod multilink;
#[cfg(target_os = "android")]
mod android_share;
#[cfg(all(target_os = "android", ndk_hash_memory_shim))]
mod ndk_shim;
pub mod probe;
pub mod stream;
pub mod subs;
pub mod sync;
mod thumbs;
pub mod video;
mod add_dialog;

use manager::{sync::SyncCmd, videos::VideoCmd, Cmd, Manager, Settings, Snapshot};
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
    /// Videos in einer anderen App statt im eingebauten Player (liest Player.java)
    external_player: bool,
    /// So viel laedt der eingebaute Player hoechstens voraus (liest Player.java); 0 s = ohne Zeitgrenze
    cache_mb: u32,
    cache_secs: u32,
    /// Videos: Qualitaet, Container, SponsorBlock je Kategorie
    video: video::VideoSettings,
}

/// Stufen fuers Tempolimit (Bytes/s), 0 = aus
const LIMITS: [u64; 10] = [0, 256 << 10, 512 << 10, 1 << 20, 2 << 20, 5 << 20, 10 << 20, 20 << 20, 50 << 20, 100 << 20];

const CACHE_MB: [u32; 5] = [32, 64, 128, 256, 512];
const CACHE_SECS: [u32; 7] = [0, 30, 60, 120, 300, 600, 1200];

fn cache_secs_label(s: u32) -> String {
    match s {
        0 => "ohne Grenze".into(),
        s if s < 60 => format!("{s} Sekunden"),
        60 => "1 Minute".into(),
        s => format!("{} Minuten", s / 60),
    }
}

fn labels(l: impl Iterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(l.map(SharedString::from).collect::<Vec<_>>()))
}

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
            external_player: false,
            cache_mb: 64,
            cache_secs: 0,
            video: video::VideoSettings::default(),
        }
    }
}

fn load_config(path: &Path) -> Config {
    files::read(path).ok().flatten().unwrap_or_default()
}

fn save_config(path: &Path, c: &Config) {
    files::write(path, c);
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

/// Nur geaenderte Zeilen ersetzen, damit die Liste nicht springt
fn update_rows<T: Clone + PartialEq + 'static>(rows: ModelRc<T>, items: Vec<T>) {
    let Some(model) = rows.as_any().downcast_ref::<VecModel<T>>() else { return };
    if model.row_count() == items.len() {
        for (i, it) in items.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&it) {
                model.set_row_data(i, it);
            }
        }
    } else {
        model.set_vec(items);
    }
}

fn to_video(r: manager::videos::VideoRow) -> VideoItem {
    VideoItem {
        header: r.header.into(),
        key: r.key.into(),
        title: r.title.into(),
        sub: r.sub.into(),
        note: r.note.into(),
        error: r.error.into(),
        progress: r.progress,
        length: r.length.into(),
        is_new: r.is_new,
        seen: r.seen,
        later: r.later,
        loaded: r.loaded,
        started: r.started,
        from_sub: r.from_sub,
    }
}

/// Startseite auf ganze Zeilen auffuellen: Ueberschriften und Abschnitte beginnen links
fn pad_home(rows: &[VideoItem], columns: usize) -> Vec<VideoItem> {
    let columns = columns.max(1);
    let mut out: Vec<VideoItem> = Vec::new();
    for r in rows {
        let header = !r.header.is_empty();
        if header {
            out.resize(out.len().next_multiple_of(columns), VideoItem::default());
        }
        out.push(r.clone());
        if header {
            out.resize(out.len().next_multiple_of(columns), VideoItem::default());
        }
    }
    out
}

thread_local! {
    /// Startseite ohne Auffuellung, fuer eine andere Spaltenzahl (Drehen, Teilansicht)
    static HOME: std::cell::RefCell<Vec<VideoItem>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn show_home(ui: &AppWindow) {
    HOME.with_borrow(|h| update_rows(ui.get_videos_home(), pad_home(h, ui.get_columns() as usize)));
}

fn update_videos(ui: &AppWindow, v: manager::videos::VideosView) {
    HOME.set(v.home.into_iter().map(to_video).collect());
    show_home(ui);
    update_rows(ui.get_videos_feed(), v.feed.into_iter().map(to_video).collect());
    let channels = v.channels.into_iter().map(|c| ChannelItem { id: c.id.into(), name: c.name.into(), info: c.info.into(), error: c.error });
    update_rows(ui.get_channels(), channels.collect());
    let hits = v.hits.into_iter().map(|h| ChannelHit { id: h.id.into(), name: h.name.into(), info: h.info.into(), subscribed: h.subscribed });
    update_rows(ui.get_channel_hits(), hits.collect());
    ui.set_hits_query(v.hits_query.into());
    ui.set_new_count(v.new_count as i32);
    ui.set_videos_status(v.status.into());
    ui.set_hide_seen(v.hide_seen);
    ui.set_channel_filter_name(v.channel_filter.into());
}

/// Gelesenen Kopplungslink zum Bestaetigen anzeigen
fn show_scan(ui: &AppWindow, link: &str) {
    match sync::parse_address(link, "") {
        Ok((url, key)) => {
            ui.set_scan_url(url.into());
            ui.set_scan_key(key.into());
        }
        Err(_) => ui.set_message("Das ist kein Kopplungscode des Sync-Servers.".into()),
    }
}

fn update_stats(ui: &AppWindow, v: manager::stats::StatsView) {
    let sections: Vec<StatSection> = v
        .sections
        .into_iter()
        .map(|s| {
            let cards: Vec<StatCard> = s.cards.into_iter().map(|c| StatCard { label: c.label.into(), value: c.value.into(), hint: c.hint.into() }).collect();
            let bars: Vec<StatBar> =
                s.bars.into_iter().map(|b| StatBar { label: b.label.into(), value: b.value.into(), hint: b.hint.into(), share: b.share }).collect();
            StatSection { title: s.title.into(), cards: ModelRc::new(VecModel::from(cards)), bars: ModelRc::new(VecModel::from(bars)) }
        })
        .collect();
    ui.set_stats(ModelRc::new(VecModel::from(sections)));
    ui.set_stats_saved(v.saved.into());
    ui.set_stats_saved_hint(v.saved_hint.into());
}

/// Tab "Videos" zeigen: 0 = Start, 1 = Abos, 2 = Kanaele
pub(crate) fn show_videos(ui: &AppWindow, tab: i32) {
    ui.set_page(3);
    ui.set_videos_tab(tab);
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
    let mut cfg = files::read::<Config>(&cfg_path).unwrap_or_else(|e| {
        ui.set_message(format!("{e} Die Einstellungen sind zurückgesetzt.").into());
        None
    }).unwrap_or_default();
    let fresh = cfg.rpc_secret.is_empty() || cfg.download_dir.is_empty();
    if cfg.rpc_secret.is_empty() {
        cfg.rpc_secret = random_secret();
    }
    if cfg.download_dir.is_empty() {
        cfg.download_dir = p.default_download_dir.display().to_string();
    }
    if fresh {
        save_config(&cfg_path, &cfg);
    }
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
    ui.set_videos_home(ModelRc::new(VecModel::<VideoItem>::default()));
    ui.set_videos_feed(ModelRc::new(VecModel::<VideoItem>::default()));
    ui.set_channels(ModelRc::new(VecModel::<ChannelItem>::default()));
    ui.set_channel_hits(ModelRc::new(VecModel::<ChannelHit>::default()));
    {
        // neues Vorschaubild: Zaehler erhoehen, dann fragen die sichtbaren Kacheln noch einmal
        let weak = ui.as_weak();
        let thumbs = thumbs::Thumbs::new(p.data_dir.join("thumbs"), move || {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_thumb_generation(ui.get_thumb_generation().wrapping_add(1));
                }
            });
        });
        ui.on_thumb(move |key, _| {
            thumbs.get(&key).and_then(|f| slint::Image::load_from_path(&f).ok()).unwrap_or_default()
        });
    }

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
    video_settings_ui(&ui, &cfg.video);
    ui.set_limit_labels(labels(LIMITS.iter().map(|b| limit_label(*b))));
    ui.set_cache_mb_labels(labels(CACHE_MB.iter().map(|m| format!("{m} MB"))));
    ui.set_cache_secs_labels(labels(CACHE_SECS.iter().map(|s| cache_secs_label(*s))));
    ui.set_set_cache_mb(CACHE_MB.iter().position(|m| *m == cfg.cache_mb).unwrap_or(1) as i32);
    ui.set_set_cache_secs(CACHE_SECS.iter().position(|s| *s == cfg.cache_secs).unwrap_or(0) as i32);
    ui.set_set_speed_limit(LIMITS.iter().position(|b| *b == cfg.speed_limit).unwrap_or(0) as i32);
    ui.set_multilink_enabled(cfg.multilink);
    ui.set_set_avoid_slow(cfg.avoid_slow);
    ui.set_set_external_player(cfg.external_player);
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
                        if let Some(v) = snap.videos {
                            update_videos(&ui, v);
                        }
                        if let Some(s) = snap.stats {
                            update_stats(&ui, s);
                        }
                        ui.set_sync_server(snap.sync.server.into());
                        ui.set_sync_status(snap.sync.status.into());
                        ui.set_sync_error(snap.sync.error);
                        ui.set_sync_stale(snap.sync.stale);
                        ui.set_sync_running(snap.sync.running);
                        update_rows(ui.get_downloads(), snap.rows.into_iter().map(to_item).collect());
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
                    videos: None,
                    stats: None,
                    sync: Default::default(),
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
            s(Cmd::RemoveMany(ids, del));
            if let Some(ui) = weak.upgrade() {
                refresh_selection(&ui);
            }
        }
    });
    ui.on_columns_changed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                show_home(&ui);
            }
        }
    });
    let video = {
        let s = send.clone();
        move |c: VideoCmd| s(Cmd::Videos(c))
    };
    ui.on_video_play({ let v = video.clone(); move |k| v(VideoCmd::Play(k.to_string())) });
    ui.on_video_load({ let v = video.clone(); move |k| v(VideoCmd::Load(k.to_string())) });
    ui.on_video_later({ let v = video.clone(); move |k| v(VideoCmd::ToggleLater(k.to_string())) });
    ui.on_video_seen({ let v = video.clone(); move |k| v(VideoCmd::ToggleSeen(k.to_string())) });
    ui.on_video_forget({ let v = video.clone(); move |k| v(VideoCmd::Forget(k.to_string())) });
    ui.on_video_filter({ let v = video.clone(); move |t, c| v(VideoCmd::Filter(t.to_string(), c.to_string())) });
    ui.on_videos_hide_seen({ let v = video.clone(); move |on| v(VideoCmd::HideSeen(on)) });
    ui.on_videos_all_seen({ let v = video.clone(); move || v(VideoCmd::AllSeen) });
    ui.on_videos_refresh({ let v = video.clone(); move || v(VideoCmd::Refresh) });
    ui.on_videos_visited({ let v = video.clone(); move || v(VideoCmd::Visited) });
    ui.on_unsubscribe({ let v = video.clone(); move |id| v(VideoCmd::Unsubscribe(id.to_string())) });
    ui.on_close_hits({ let v = video.clone(); move || v(VideoCmd::CloseHits) });
    ui.on_subscribe({ let v = video.clone(); move |t| v(VideoCmd::Subscribe(t.to_string())) });
    ui.on_sync_connect({ let s = send.clone(); move |a, k| s(Cmd::Sync(SyncCmd::Connect(a.to_string(), k.to_string()))) });
    ui.set_app_version(sync::app_version().into());
    // am PC nur zum Testen: FERRODL_SCAN ist der Inhalt des Codes
    ui.set_can_scan(cfg!(target_os = "android") || std::env::var_os("FERRODL_SCAN").is_some());
    ui.on_sync_scan({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            #[cfg(target_os = "android")]
            if !android_share::scan_code() {
                ui.set_message("Kamera nicht verfügbar".into());
            }
            #[cfg(not(target_os = "android"))]
            show_scan(&ui, &std::env::var("FERRODL_SCAN").unwrap_or_default());
        }
    });
    ui.on_sync_disconnect({ let s = send.clone(); move || s(Cmd::Sync(SyncCmd::Disconnect)) });
    ui.on_sync_now({ let s = send.clone(); move || s(Cmd::Sync(SyncCmd::Now)) });
    ui.on_reset_stats({ let s = send.clone(); move || s(Cmd::Sync(SyncCmd::ResetStats)) });
    ui.on_import_channels({
        let weak = ui.as_weak();
        move || {
            #[cfg(target_os = "android")]
            let ok = android_share::pick_import();
            #[cfg(not(target_os = "android"))]
            let ok = false;
            if let (false, Some(ui)) = (ok, weak.upgrade()) {
                ui.set_message("Dateiauswahl nicht verfügbar".into());
            }
        }
    });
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
    ui.on_toggle_external_player({
        let cfg_path = cfg_path.clone();
        move |on| {
            let mut cfg = load_config(&cfg_path);
            cfg.external_player = on;
            save_config(&cfg_path, &cfg);
        }
    });
    ui.on_cache_changed({
        let cfg_path = cfg_path.clone();
        move |mb, secs| {
            let mut cfg = load_config(&cfg_path);
            cfg.cache_mb = CACHE_MB.get(mb as usize).copied().unwrap_or(cfg.cache_mb);
            cfg.cache_secs = CACHE_SECS.get(secs as usize).copied().unwrap_or(cfg.cache_secs);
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
                let links = extract_links(&text);
                if let Some(url) = subs::channel_url(&links) {
                    ui.set_channel_input(url.into());
                    show_videos(&ui, 2);
                } else {
                    ui.set_add_text(links.into());
                    ui.set_page(1);
                }
            }
            // "Mit FerroDL abspielen" im Teilen-Menue: ohne Dialog streamen
            #[cfg(target_os = "android")]
            if let (Some(text), Some(ui)) = (android_share::take_play_text(), weak.upgrade()) {
                let links = extract_links(&text);
                if let Some(url) = subs::channel_url(&links) {
                    ui.set_channel_input(url.into());
                    show_videos(&ui, 2);
                } else if let Some(url) = links.split_whitespace().next() {
                    play(Cmd::Play(url.to_string(), None));
                    show_videos(&ui, 0);
                }
            }
            #[cfg(target_os = "android")]
            if let (Some(link), Some(ui)) = (android_share::take_scan(), weak.upgrade()) {
                show_scan(&ui, &link);
            }
            #[cfg(target_os = "android")]
            if let Some(csv) = android_share::take_import() {
                play(Cmd::Videos(VideoCmd::Import(csv)));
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
            move |f: &dyn Fn(&mut video::VideoSettings)| {
                let mut cfg = load_config(&cfg_path);
                f(&mut cfg.video);
                save_config(&cfg_path, &cfg);
                if let Some(ui) = weak.upgrade() {
                    video_settings_ui(&ui, &cfg.video);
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
        let a = apply;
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

/// Video-Einstellungen in die Oberflaeche uebernehmen
fn video_settings_ui(ui: &AppWindow, v: &video::VideoSettings) {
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
        .filter(|d| !d.is_empty())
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

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn sections_start_in_first_column() {
        let h = |t: &str| VideoItem { header: t.into(), ..Default::default() };
        let v = |k: &str| VideoItem { key: k.into(), ..Default::default() };
        let rows = [h("A"), v("1"), v("2"), v("3"), v("4"), h("B"), v("5")];
        assert_eq!(pad_home(&rows, 1), rows);
        let p = pad_home(&rows, 3);
        assert_eq!(p[3].key, "1");
        assert_eq!((p[9].header.as_str(), p[12].key.as_str(), p.len()), ("B", "5", 13));
    }
}

#[cfg(test)]
mod callback_tests {
    /// Slint meldet nicht, wenn zu einem Knopf der Code fehlt: er tut dann einfach nichts
    #[test]
    fn every_window_callback_is_connected() {
        let ui = include_str!("../ui/app.slint");
        let window = ui.split("export component AppWindow").nth(1).unwrap();
        let code = [include_str!("lib.rs"), include_str!("add_dialog.rs")].concat();
        let names = window.lines().filter_map(|l| l.strip_prefix("    callback ")).map(|l| l.split(['(', ';', ' ']).next().unwrap());
        let missing: Vec<_> = names.clone().filter(|n| !code.contains(&format!(".on_{}(", n.replace('-', "_")))).collect();
        assert!(names.count() > 20 && missing.is_empty(), "ohne Funktion: {missing:?}");
    }
}
