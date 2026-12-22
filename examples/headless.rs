//! Headless-Test der Download-Logik (ohne UI): cargo run --example headless -- <url>...
use ferrodl::{aria2, manager::*};
use std::time::Duration;

fn main() {
    let base = std::env::temp_dir().join("ferrodl-headless");
    if std::env::var_os("KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&base);
    }
    ferrodl::install_tls_provider();
    let aria = aria2::Aria2::start(aria2::LaunchConfig {
        binary: "aria2c".into(),
        data_dir: base.join("data"),
        download_dir: base.join("dl"),
        ca_bundle: None,
        secret: "test".into(),
        max_concurrent: 5,
    })
    .expect("aria2 start");
    let settings = Settings { max_connections: 8, max_concurrent: 5, download_dir: base.join("dl"), multilink: std::env::var("ML").is_ok(), data_dir: base.join("data"), speed_limit: std::env::var("LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(0), video: Default::default(), ffmpeg: std::env::var("FERRODL_FFMPEG").unwrap_or_else(|_| "ffmpeg".into()).into() };
    ferrodl::multilink::global().set_avoid_slow(std::env::var("NOAVOID").is_err());
    let (tx, rx) = std::sync::mpsc::channel();
    let tx2 = tx.clone();
    let t = std::thread::spawn(move || {
        Manager::new(aria, settings, tx2, rx, Box::new(|s: Snapshot| {
            if let Some(m) = s.message { println!("MSG: {m}"); }
            for r in s.rows {
                println!("  [{:<8}] {:<10} {:>5.0}% {:<22} {:<12} | {} {}", r.state, r.name, r.progress * 100.0, r.sizes, r.speed, r.info, r.error);
                if !r.links.is_empty() { println!("      Wege: {}  (Mobil-Anteil {:.2})", r.links, r.mobile_share); }
            }
            println!("-- {} | Multilink: {} | rx={:?}", s.global, s.multilink, ferrodl::multilink::global().rx_counters());
            
        }))
        .run()
    });
    for u in std::env::args().skip(1) {
        if std::env::var("PLAY").is_ok() {
            tx.send(Cmd::Play(u, None)).unwrap();
            continue;
        }
        tx.send(Cmd::Add(u, AddOpts { wifi_only: std::env::var("WIFIONLY").is_ok(), quality: std::env::var("QUALITY").ok().and_then(|q| ferrodl::video::Quality::ALL.into_iter().find(|x| x.arg() == q)), ..Default::default() })).unwrap();
    }
    if std::env::var("TOGGLE").is_ok() {
        std::thread::sleep(Duration::from_secs(3));
        println!("MSG: >>> Multilink live einschalten");
        tx.send(Cmd::Multilink(true)).unwrap();
    }
    // UI schliessen: der Manager muss allein fertig werden und sich dann beenden
    if std::env::var("DETACH").is_ok() {
        std::env::set_var("FERRODL_BACKGROUND_TEST", "1");
        std::thread::sleep(Duration::from_secs(3));
        println!("MSG: >>> UI geschlossen");
        tx.send(Cmd::Detach).unwrap();
        t.join().unwrap();
        println!("MSG: >>> Manager von selbst beendet");
        return;
    }
    std::thread::sleep(Duration::from_secs(std::env::var("SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(25)));
    tx.send(Cmd::Quit).unwrap();
    t.join().unwrap();
}
