// Vergleiche für testfaelle.json, von den Tests aller drei Programme eingebunden (include!).

/// Alles aus `want` muss in `got` stehen; mehr stört nicht. `{"ab": n}` heißt: mindestens n.
fn matches(want: &serde_json::Value, got: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (want, got) {
        (Value::Object(w), _) if w.contains_key("ab") => got.as_i64() >= w["ab"].as_i64(),
        (Value::Object(w), Value::Object(g)) => w.iter().all(|(k, w)| if k == "changes" { same_changes(w, &g[k]) } else { matches(w, g.get(k).unwrap_or(&Value::Null)) }),
        (Value::Number(w), Value::Number(g)) => w.as_f64() == g.as_f64(),
        _ => want == got,
    }
}

/// Genau diese Einträge, Reihenfolge egal
fn same_changes(want: &serde_json::Value, got: &serde_json::Value) -> bool {
    let (w, g) = (want.as_array().unwrap(), got.as_array().unwrap());
    w.len() == g.len() && w.iter().all(|w| g.iter().any(|g| matches(w, g)))
}

fn cases(part: &str) -> Vec<(String, Vec<serde_json::Value>)> {
    let all: serde_json::Value = serde_json::from_str(include_str!("testfaelle.json")).unwrap();
    all[part].as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap().into(), c["schritte"].as_array().unwrap().clone())).collect()
}

/// Ein Client am Protokoll: Jeder Schritt ist eine Anfrage, eine Antwort, eine Aktion des Nutzers oder ein Blick auf den Stand.
#[allow(dead_code)]
trait Client {
    fn request(&mut self) -> serde_json::Value;
    fn reply(&mut self, reply: &serde_json::Value);
    fn user(&mut self, action: &serde_json::Value);
    /// `gesehen` (Links), `stelle` (Link -> Sekunden), `abos` (Kanäle), `spaeter` (Links), alle Listen sortiert
    fn state(&self) -> serde_json::Value;
}

/// `keeps_data`: Der Client hat schon vor dem Beitreten Daten unbekannten Alters („vorhanden“). Der Webplayer startet immer leer.
#[allow(dead_code)]
fn run_client<C: Client>(keeps_data: bool, new: impl Fn() -> C) {
    for (name, steps) in cases("client") {
        if !keeps_data && steps.iter().any(|s| s["nutzer"]["was"] == "vorhanden") {
            continue;
        }
        let mut c = new();
        for (i, s) in steps.iter().enumerate() {
            let (kind, v) = s.as_object().unwrap().iter().next().unwrap();
            match kind.as_str() {
                "anfrage" => {
                    let got = c.request();
                    assert!(matches(v, &got), "{name}, Schritt {}: erwartet {v}, geschickt {got}", i + 1);
                }
                "antwort" => c.reply(v),
                "nutzer" => c.user(v),
                "stand" => {
                    let got = c.state();
                    for (k, mut want) in v.as_object().unwrap().clone() {
                        if let Some(l) = want.as_array_mut() {
                            l.sort_by_key(|x| x.to_string());
                        }
                        assert_eq!(got[&k], want, "{name}, Schritt {}: {k}", i + 1);
                    }
                }
                _ => panic!("{name}: unbekannter Schritt {kind}"),
            }
        }
    }
}
