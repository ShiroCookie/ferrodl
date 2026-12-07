fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("material".into());
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
    android_libcxx_check();
}

/// Die vorkompilierte Skia (skia-bindings) braucht `std::__ndk1::__hash_memory`, das erst
/// neuere NDK-Versionen in libc++ mitbringen. Fehlt es im verwendeten NDK, wird ein
/// Ersatz einkompiliert (cfg `ndk_hash_memory_shim`, siehe src/ndk_shim.rs).
fn android_libcxx_check() {
    println!("cargo::rustc-check-cfg=cfg(ndk_hash_memory_shim)");
    println!("cargo:rerun-if-env-changed=ANDROID_NDK_ROOT");
    println!("cargo:rerun-if-env-changed=ANDROID_NDK_HOME");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let ndk = ["ANDROID_NDK_ROOT", "ANDROID_NDK_HOME", "NDK_HOME"]
        .iter()
        .find_map(|v| std::env::var(v).ok());
    let has_symbol = ndk.and_then(|ndk| {
        let triple = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("aarch64") => "aarch64-linux-android",
            Ok("arm") => "arm-linux-androideabi",
            Ok("x86_64") => "x86_64-linux-android",
            _ => "i686-linux-android",
        };
        let prebuilt = std::path::Path::new(&ndk).join("toolchains/llvm/prebuilt");
        let host = std::fs::read_dir(&prebuilt).ok()?.flatten().next()?.path();
        let lib = host.join("sysroot/usr/lib").join(triple).join("libc++_static.a");
        let data = std::fs::read(lib).ok()?;
        let needle = b"_ZNSt6__ndk113__hash_memoryEPKvm";
        Some(data.windows(needle.len()).any(|w| w == needle))
    });
    if has_symbol != Some(true) {
        println!("cargo:rustc-cfg=ndk_hash_memory_shim");
    }
}
