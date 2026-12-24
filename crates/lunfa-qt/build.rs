//! Builds `src/cpp/identity.cpp`: the one thing lunfa-qt needs from Qt that Qt Bridges
//! doesn't offer, telling Qt (and Windows) the app id (D3). Qt's paths come from the same
//! helper qtbridge's own build script uses (`qtbridge-runtime/build.rs`).

use qtbridge_build_utils::qt_build::QtInstallation;

fn main() {
    println!("cargo::rerun-if-changed=src/cpp/identity.cpp");
    let qt = QtInstallation::default();
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .flag_if_supported("/Zc:__cplusplus")
        .flag_if_supported("/permissive-")
        .file("src/cpp/identity.cpp");
    qt.configure_builder(&mut build);
    for dir in qt.include_dirs(["Core", "Gui"], false) {
        build.include(dir);
    }
    build.compile("lunfa_identity");
    qt.link_modules(["Core", "Gui"]);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // SetCurrentProcessExplicitAppUserModelID.
        println!("cargo::rustc-link-lib=shell32");
    }
}
