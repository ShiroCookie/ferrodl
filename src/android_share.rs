//! Teilen per JNI ueber die Java-Activity `dev.ferrodl.app.MainActivity` (java/).
use jni::objects::{JObject, JString, JValue};

fn with_activity<T>(f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
    let r = f(&mut env, &activity);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    r.ok()
}

/// Text, den eine andere App per "Teilen" an FerroDL geschickt hat (einmalig).
pub fn take_shared_text() -> Option<String> {
    with_activity(|env, activity| {
        // Klasse ueber das Objekt holen: FindClass sieht App-Klassen von nativen Threads nicht
        let class = env.get_object_class(activity)?;
        let v = env.call_static_method(class, "takeSharedText", "()Ljava/lang/String;", &[])?.l()?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&JString::from(v))?.into()))
    })
    .flatten()
}

/// Oeffnet das Android-Teilen-Menue mit dem Text.
pub fn share_text(text: &str) -> bool {
    with_activity(|env, activity| {
        let s = env.new_string(text)?;
        env.call_method(activity, "shareText", "(Ljava/lang/String;)V", &[JValue::Object(&s)])?;
        Ok(())
    })
    .is_some()
}
