//! Test des Abschnitts-Downloaders: cargo run --release --example chunked -- <url> <user-agent> <ziel> [verbindungen] [sekunden]
use std::time::{Duration, Instant};

fn main() {
    ferrodl::install_tls_provider();
    let a: Vec<String> = std::env::args().collect();
    let conns = a.get(4).and_then(|v| v.parse().ok()).unwrap_or(8);
    let secs = a.get(5).and_then(|v| v.parse().ok()).unwrap_or(30);
    let t0 = Instant::now();
    // CHUNKED_PROXY=1: ueber den Multilink-Proxy der App (wie mit Multilink am Handy)
    let proxy = std::env::var("CHUNKED_PROXY_URL").ok().or_else(|| std::env::var_os("CHUNKED_PROXY").and_then(|_| {
        let ml = ferrodl::multilink::global();
        ml.proxy_url().map(|b| b.replacen("http://", "http://xtest:ferrodl@", 1))
    }));
    println!("Proxy: {proxy:?}");
    let mut d = ferrodl::chunked::Download::start(&a[1], &a[2], std::path::Path::new(&a[3]), conns, proxy, false);
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let s = d.status();
        println!("{:?} {:.1}/{:.1} MB  {:.1} MB/s {}", s.state, s.done as f64 / 1e6, s.total as f64 / 1e6, s.speed as f64 / 1e6, s.note.unwrap_or_default());
        if s.state != ferrodl::chunked::State::Running || t0.elapsed().as_secs() >= secs {
            break;
        }
    }
    d.stop(true);
    let s = d.status();
    println!("Schnitt: {:.1} MB/s", s.done as f64 / 1e6 / t0.elapsed().as_secs_f64());
}
