//! A deeper stack for BananaV's main thread, the interface's, which calls
//! the plug-ins that run in this process (their editors, their overlays,
//! what they do when a setting changes): 16 MiB, as the engine's threads
//! that call them have (`bv_ofx::PLUGIN_STACK`). Windows gives a program's
//! main thread 1 MiB, and plug-ins' code may recurse deeply or keep large
//! buffers on the stack. It is only reserved address space until used.
//!
//! And, on Windows, the dependency on Common Controls 6, so that the system's
//! message boxes and menus draw in the current style, not the classic 3-D one.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:16777216");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
