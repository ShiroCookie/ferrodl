// Desktop-Einstieg (zum Entwickeln/Testen). Auf Android startet `android_main` in lib.rs.
#[cfg(not(target_os = "android"))]
fn main() -> Result<(), slint::PlatformError> {
    ferrodl::run(ferrodl::desktop_platform())
}

#[cfg(target_os = "android")]
fn main() {}
