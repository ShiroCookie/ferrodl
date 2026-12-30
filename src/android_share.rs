//! JNI-Bruecke zur Java-Huelle `dev.ferrodl.app.MainActivity` (java/): geteilte Links
//! abholen, Teilen-Menue oeffnen, Hintergrund-Dienst steuern.
//!
//! `ndk_context` liefert bei android-activity 0.6 das *Application*-Objekt, nicht die
//! Activity. Die Klasse wird deshalb ueber den ClassLoader der App geladen (FindClass sieht
//! App-Klassen aus nativen Threads nicht) und einmal gecacht; alle Einstiegspunkte sind
//! statisch und funktionieren auch, wenn gerade keine Activity existiert.
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use std::sync::OnceLock;

const MAIN_CLASS: &str = "dev.ferrodl.app.MainActivity";

static BRIDGE: OnceLock<(JavaVM, GlobalRef)> = OnceLock::new();

fn load_class(env: &mut JNIEnv, app: &JObject) -> jni::errors::Result<GlobalRef> {
    let loader = env
        .call_method(app, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
        .l()?;
    let name = env.new_string(MAIN_CLASS)?;
    let class = env
        .call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?
        .l()?;
    env.new_global_ref(class)
}

fn bridge() -> Option<&'static (JavaVM, GlobalRef)> {
    if let Some(b) = BRIDGE.get() {
        return Some(b);
    }
    let ctx = ndk_context::android_context();
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
    let class = {
        let mut env = vm.attach_current_thread().ok()?;
        let app = unsafe { JObject::from_raw(ctx.context().cast()) };
        let r = load_class(&mut env, &app);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        r.ok()?
    };
    let _ = BRIDGE.set((vm, class));
    BRIDGE.get()
}

/// Statische Methode von MainActivity aufrufen; Java-Ausnahmen werden geschluckt.
fn call_static<T>(f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<T>) -> Option<T> {
    let (vm, class) = bridge()?;
    let mut env = vm.attach_current_thread().ok()?;
    let class: &JClass = class.as_obj().into();
    let r = f(&mut env, class);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    r.ok()
}

/// Einmal aufrufen, solange die App laeuft (aus android_main): Bruecke vorab aufbauen.
pub fn init() {
    if bridge().is_none() {
        crate::log_msg("JNI: MainActivity-Klasse nicht gefunden");
    }
}

/// Text, den eine andere App per "Teilen" an FerroDL geschickt hat (einmalig).
pub fn take_shared_text() -> Option<String> {
    take("takeSharedText")
}

/// Geteilt ueber "Mit FerroDL abspielen" (einmalig).
pub fn take_play_text() -> Option<String> {
    take("takePlayText")
}

/// Neuer Text mit Link aus der Zwischenablage (einmalig, siehe MainActivity.onWindowFocusChanged).
pub fn take_new_clip() -> Option<String> {
    take("takeNewClip")
}

/// Statische Java-Methode ohne Parameter, die einen Text oder null liefert
fn take(method: &str) -> Option<String> {
    call_static(|env, class| {
        let v = env.call_static_method(class, method, "()Ljava/lang/String;", &[])?.l()?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&JString::from(v))?.into()))
    })
    .flatten()
}

/// Ausgewaehlte CSV-Datei mit Abos (einmalig).
pub fn take_import() -> Option<String> {
    take("takeImport")
}

/// Kamera zum Einlesen des Kopplungscodes oeffnen
pub fn scan_code() -> bool {
    call_static(|env, class| env.call_static_method(class, "scanCode", "()Z", &[])?.z()).unwrap_or(false)
}

/// Gelesener Kopplungslink (einmalig); enthaelt den Schluessel, nicht protokollieren
pub fn take_scan() -> Option<String> {
    take("takeScan")
}

/// Geraetename wie "Pixel 9" (zur Anzeige im Sync-Server)
pub fn device_model() -> Option<String> {
    call_static(|env, _| {
        let v = env.get_static_field("android/os/Build", "MODEL", "Ljava/lang/String;")?.l()?;
        Ok(env.get_string(&JString::from(v))?.into())
    })
}

/// Dateiauswahl fuer den Abo-Import oeffnen
pub fn pick_import() -> bool {
    call_static(|env, class| env.call_static_method(class, "pickImport", "()Z", &[])?.z()).unwrap_or(false)
}

/// Kanal-Link aufloesen ("channelId"), Kanaele suchen ("searchChannels") oder Videos ("channelVideos").
/// Blockiert: Netzwerk. Antwort als JSON.
pub fn channel_query(method: &str, text: &str) -> Option<String> {
    call_static(|env, class| {
        let u = env.new_string(text)?;
        let v = env.call_static_method(class, method, "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&u)])?.l()?;
        Ok(env.get_string(&JString::from(v))?.into())
    })
}

/// Video-Link ueber NewPipeExtractor aufloesen (blockiert: Netzwerk). Antwort als JSON.
pub fn video_info(url: &str, quality: &str) -> Option<String> {
    call_static(|env, class| {
        let u = env.new_string(url)?;
        let q = env.new_string(quality)?;
        let v = env
            .call_static_method(
                class,
                "videoInfo",
                "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&u), JValue::Object(&q)],
            )?
            .l()?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&JString::from(v))?.into()))
    })
    .flatten()
}

/// Oeffnet das Android-Teilen-Menue mit dem Text.
pub fn share_text(text: &str) -> bool {
    call_static(|env, class| {
        let s = env.new_string(text)?;
        env.call_static_method(class, "shareText", "(Ljava/lang/String;)Z", &[JValue::Object(&s)])?.z()
    })
    .unwrap_or(false)
}

/// Fertigen Download mit einer passenden App oeffnen. Err = Fehlertext fuer die Anzeige.
/// `position`: ab dieser Stelle (Millisekunden).
pub fn open_file(path: &str, position: i32) -> Result<(), String> {
    call_static(|env, class| {
        let s = env.new_string(path)?;
        let v = env.call_static_method(class, "openFile", "(Ljava/lang/String;I)Ljava/lang/String;", &[JValue::Object(&s), JValue::Int(position)])?.l()?;
        if v.is_null() {
            return Ok(Ok(()));
        }
        Ok(Err(env.get_string(&JString::from(v))?.into()))
    })
    .unwrap_or_else(|| Err("Öffnen nicht möglich".into()))
}

/// Stream (Adresse aus stream.rs) in mpv abspielen, ab `position` Millisekunden.
pub fn play_stream(url: &str, title: &str, position: u64) -> Result<(), String> {
    call_static(|env, class| {
        let (u, t) = (env.new_string(url)?, env.new_string(title)?);
        let v = env
            .call_static_method(
                class,
                "playStream",
                "(Ljava/lang/String;Ljava/lang/String;I)Ljava/lang/String;",
                &[JValue::Object(&u), JValue::Object(&t), JValue::Int(position as i32)],
            )?
            .l()?;
        if v.is_null() {
            return Ok(Ok(()));
        }
        Ok(Err(env.get_string(&JString::from(v))?.into()))
    })
    .unwrap_or_else(|| Err("Abspielen nicht möglich".into()))
}

/// Ordner im Dateimanager zeigen. Err = Fehlertext fuer die Anzeige.
pub fn open_folder(path: &str) -> Result<(), String> {
    call_static(|env, class| {
        let s = env.new_string(path)?;
        let v = env.call_static_method(class, "openFolder", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&s)])?.l()?;
        if v.is_null() {
            return Ok(Ok(()));
        }
        Ok(Err(env.get_string(&JString::from(v))?.into()))
    })
    .unwrap_or_else(|| Err("Ordner öffnen nicht möglich".into()))
}

/// Hintergrund-Dienst: `active` > 0 haelt die App mit Benachrichtigung am Leben, 0 beendet ihn.
/// `only_stream`: nichts laedt, es wird nur ein Video gestreamt.
/// `awake`: Geraet und WLAN wach halten, weil gerade etwas laedt.
pub fn update_service(active: usize, only_stream: bool, status: &str, awake: bool) {
    let ok = call_static(|env, class| {
        let s = env.new_string(status)?;
        env.call_static_method(
            class,
            "updateService",
            "(IZLjava/lang/String;Z)V",
            &[JValue::Int(active as i32), JValue::Bool(only_stream as u8), JValue::Object(&s), JValue::Bool(awake as u8)],
        )?;
        Ok(())
    });
    if ok.is_none() {
        crate::log_msg("JNI: updateService fehlgeschlagen");
    }
}

/// Benachrichtigung "fertig"/"fehlgeschlagen"; Antippen oeffnet `path` (leer: die App).
pub fn notify(id: &str, title: &str, text: &str, path: &str, failed: bool) {
    let ok = call_static(|env, class| {
        let (id, title, text, path) =
            (env.new_string(id)?, env.new_string(title)?, env.new_string(text)?, env.new_string(path)?);
        env.call_static_method(
            class,
            "notifyResult",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)V",
            &[
                JValue::Object(&id),
                JValue::Object(&title),
                JValue::Object(&text),
                JValue::Object(&path),
                JValue::Bool(failed as u8),
            ],
        )?;
        Ok(())
    });
    if ok.is_none() {
        crate::log_msg("JNI: notifyResult fehlgeschlagen");
    }
}
