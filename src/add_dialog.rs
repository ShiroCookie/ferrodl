//! "Download hinzufügen": Link pruefen, Dateiname vom Server vorschlagen,
//! vorhandene Datei erkennen und Speicherplatz pruefen, bevor es losgeht.
use crate::aria2::USER_AGENT;
use crate::manager::{human, videos::VideoCmd, AddOpts, Cmd};
use crate::probe::{free_name, free_space, probe, sanitize, url_filename, RangeSupport};
use crate::AppWindow;
use slint::ComponentHandle;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Default)]
struct State {
    /// steigt bei jeder Eingabe; alte Pruefungen werden verworfen
    generation: u64,
    size: Option<u64>,
    /// Ergebnis der Pruefung als Text ("1,2 GB · mehrere Verbindungen")
    probe_info: String,
    /// zuletzt automatisch eingesetzter Name (vom Nutzer geaenderte Namen bleiben)
    auto_name: String,
    default_dir: PathBuf,
    /// "SponsorBlock: ..." fuer erkannte Video-Links
    video_hint: String,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

pub fn set_video_hint(hint: String) {
    with(|s| s.video_hint = hint);
}

pub fn set_default_dir(dir: PathBuf) {
    with(|s| s.default_dir = dir);
}

fn target_dir(ui: &AppWindow) -> PathBuf {
    let d = ui.get_add_dir().trim().to_string();
    if d.is_empty() { with(|s| s.default_dir.clone()) } else { PathBuf::from(d) }
}

fn links(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// Ziel pruefen: vorhandene Datei, Teildatei, Speicherplatz
fn check_target(ui: &AppWindow) {
    let dir = target_dir(ui);
    let name = ui.get_add_name().trim().to_string();
    let single = links(&ui.get_add_text()).len() == 1;
    let (size, probe_info) = with(|s| (s.size, s.probe_info.clone()));

    let mut info = probe_info;
    let mut exists = false;
    if single && !name.is_empty() {
        let partial = dir.join(format!("{name}.aria2")).exists();
        exists = dir.join(&name).exists() && !partial;
        if partial {
            info.push_str(" · Teildatei vorhanden, wird fortgesetzt");
        }
    }
    if !exists && ui.get_add_overwrite() {
        ui.set_add_overwrite(false);
    }
    ui.set_add_exists(exists);

    let free = free_space(&dir);
    let mut warning = String::new();
    if let Some(free) = free {
        if !info.is_empty() {
            info.push_str(&format!(" · frei: {}", human(free)));
        }
        if let Some(size) = size.filter(|s| *s > free) {
            warning = format!("Nicht genug Speicher: benötigt {}, frei {}.", human(size), human(free));
        }
    }
    ui.set_add_info(info.into());
    ui.set_add_warning(warning.into());
}

/// Im Dialog gewaehlte Qualitaet (nur bei Video-Links)
fn chosen_quality(ui: &AppWindow) -> Option<crate::video::Quality> {
    ui.get_add_video().then(|| crate::video::Quality::ALL.get(ui.get_add_quality() as usize).copied()).flatten()
}

/// Dialog leeren und zurueck zur Liste
fn reset(ui: &AppWindow) {
    with(|s| s.auto_name.clear());
    ui.set_add_text("".into());
    ui.set_add_name("".into());
    ui.set_add_dir("".into());
    ui.set_add_wifi_only(false);
    // die Wahl gilt nur fuer diesen Download
    ui.set_add_quality(ui.get_set_video_quality());
    ui.set_add_overwrite(false);
    ui.set_add_exists(false);
    ui.set_add_warning("".into());
    ui.set_add_info("".into());
    ui.set_page(0);
}

pub fn wire(ui: &AppWindow, send: impl Fn(Cmd) + Clone + 'static, default_dir: PathBuf) {
    set_default_dir(default_dir);

    let weak = ui.as_weak();
    ui.on_add_text_edited(move |text| {
        let Some(ui) = weak.upgrade() else { return };
        let list = links(&text);
        let generation = with(|s| {
            s.generation += 1;
            s.size = None;
            s.probe_info.clear();
            s.generation
        });
        let is_channel = list.len() == 1 && crate::subs::channel_url(&list[0]).is_some();
        let is_video = list.len() == 1 && !is_channel && crate::video::is_video_url(&list[0]);
        ui.set_add_channel(is_channel);
        ui.set_add_single(list.len() <= 1 && !is_video);
        ui.set_add_playable(is_video);
        ui.set_add_video(!is_channel && list.iter().any(|l| crate::video::is_video_url(l)));
        let auto = with(|s| s.auto_name.clone());
        if is_video {
            // Titel, Qualitaet und Schnitt bestimmt FerroDL nach dem Start selbst
            if ui.get_add_name() == auto {
                ui.set_add_name("".into());
            }
            with(|s| s.probe_info = format!("Video erkannt · {}", s.video_hint));
            check_target(&ui);
            return;
        }
        if is_channel {
            ui.set_add_info("YouTube-Kanal erkannt".into());
            ui.set_add_warning("".into());
            ui.set_add_exists(false);
            return;
        }
        if list.len() != 1 || !list[0].contains("://") {
            if ui.get_add_name() == auto {
                ui.set_add_name("".into());
            }
            if list.len() > 1 {
                with(|s| s.probe_info = format!("{} Links – Dateinamen kommen vom Server", list.len()));
            }
            check_target(&ui);
            return;
        }
        ui.set_add_info("Prüfe Link …".into());
        let url = list[0].clone();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            // kurz warten: beim Tippen nicht jeden Buchstaben pruefen
            std::thread::sleep(Duration::from_millis(500));
            if with(|s| s.generation) != generation {
                return;
            }
            let p = probe(&url, USER_AGENT);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                let name = p.filename.clone().or_else(|| url_filename(&url)).unwrap_or_default();
                let (ok, auto) = with(|s| {
                    if s.generation != generation {
                        return (false, String::new());
                    }
                    s.size = p.size;
                    let mut info = vec![p.size.map(human).unwrap_or_else(|| "Größe unbekannt".into())];
                    info.push(match &p.ranges {
                        RangeSupport::Yes => "mehrere Verbindungen möglich".into(),
                        RangeSupport::No => "nur eine Verbindung".into(),
                        RangeSupport::Unknown(e) => format!("nicht prüfbar ({e})"),
                    });
                    s.probe_info = info.join(" · ");
                    (true, std::mem::take(&mut s.auto_name))
                });
                if !ok {
                    return;
                }
                let current = ui.get_add_name();
                if !name.is_empty() && (current.is_empty() || current == auto) {
                    with(|s| s.auto_name = name.clone());
                    ui.set_add_name(name.into());
                } else {
                    with(|s| s.auto_name = auto);
                }
                check_target(&ui);
            });
        });
    });

    let weak = ui.as_weak();
    ui.on_check_target(move || {
        if let Some(ui) = weak.upgrade() {
            check_target(&ui);
        }
    });

    let weak = ui.as_weak();
    ui.on_rename_free(move || {
        let Some(ui) = weak.upgrade() else { return };
        let name = ui.get_add_name().trim().to_string();
        if !name.is_empty() {
            ui.set_add_name(free_name(&target_dir(&ui), &name).into());
        }
    });

    let weak = ui.as_weak();
    let play = send.clone();
    ui.on_add_play(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(url) = links(&ui.get_add_text()).into_iter().next() else { return };
        play(Cmd::Play(url, chosen_quality(&ui)));
        reset(&ui);
        crate::show_videos(&ui, 0);
    });

    let weak = ui.as_weak();
    let later = send.clone();
    ui.on_add_later(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(url) = links(&ui.get_add_text()).into_iter().next() else { return };
        later(Cmd::Videos(VideoCmd::ToggleLater(crate::subs::key_of(&url))));
        reset(&ui);
        crate::show_videos(&ui, 0);
    });

    let weak = ui.as_weak();
    ui.on_add_download(move || {
        let Some(ui) = weak.upgrade() else { return };
        let text = ui.get_add_text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let list = links(&text);
        if let [link] = list.as_slice() {
            if let Some(url) = crate::subs::channel_url(link) {
                // Kanal statt Video: zum Abonnieren vorschlagen
                reset(&ui);
                ui.set_channel_input(url.into());
                crate::show_videos(&ui, 2);
                return;
            }
        }
        let single = list.len() == 1 && !crate::video::is_video_url(&list[0]);
        let dir = ui.get_add_dir().trim().to_string();
        let opts = AddOpts {
            out: if single { sanitize(ui.get_add_name().trim()) } else { None },
            dir: (!dir.is_empty()).then(|| PathBuf::from(dir)),
            wifi_only: ui.get_add_wifi_only(),
            overwrite: ui.get_add_exists() && ui.get_add_overwrite(),
            quality: chosen_quality(&ui),
            space_confirmed: !ui.get_add_warning().is_empty(),
            ..Default::default()
        };
        send(Cmd::Add(text, opts));
        reset(&ui);
    });
}
