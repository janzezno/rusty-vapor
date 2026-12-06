fn main() {
    // `SteamAPI_Shutdown` may dlclose the client while our reader thread still
    // runs code from it. Never unmapping the library avoids that crash.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
    }
}
