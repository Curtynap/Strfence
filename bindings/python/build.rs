//! Configures `PyO3` linker arguments:
//! - With `extension-module`, configures `cdylib` dynamic lookup on macOS/Emscripten
//!   so `cargo build --release` succeeds directly without `maturin`.
//! - Without `extension-module`, adds `libpython`/framework rpaths for `cargo test`.
//! - Propagates `PyO3`'s interpreter cfg flags (such as `PyPy`) so `src/lib.rs` can
//!   refuse unsupported interpreters with a clear message.

fn main() {
    pyo3_build_config::use_pyo3_cfgs();
    if std::env::var_os("CARGO_FEATURE_EXTENSION_MODULE").is_some() {
        pyo3_build_config::add_extension_module_link_args();
        return;
    }

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if matches!(target_os.as_str(), "windows" | "none") {
        return;
    }

    let config = pyo3_build_config::get();
    if let Some(lib_dir) = config.lib_dir().filter(|dir| !dir.trim().is_empty()) {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{lib_dir}");
    }
    if target_os == "macos" {
        if let Some(framework_prefix) = config
            .python_framework_prefix()
            .filter(|dir| !dir.trim().is_empty())
        {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{framework_prefix}");
        }
    }
}
