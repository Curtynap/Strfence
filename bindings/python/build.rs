//! Configures `PyO3` linker arguments:
//! - With `extension-module`, configures `cdylib` dynamic lookup on macOS/Emscripten
//!   so `cargo build --release` succeeds directly without `maturin`.
//! - Without `extension-module`, adds `libpython`/framework rpaths for `cargo test`.
//! - Refuses PyPy before the crate compiles: `PyO3` exposes neither PEP 393 string
//!   data nor the buffer protocol there, so compiling would only add a cascade of
//!   missing-method errors after the message.

/// The single error a PyPy build prints; CI builds under PyPy to check it.
const PYPY_REFUSAL: &str = "strfence's Python bindings target CPython 3.9-3.14 (including free-threaded builds); PyPy lacks the PEP 393 and buffer-protocol C APIs they rely on";

fn main() {
    pyo3_build_config::use_pyo3_cfgs();
    if pyo3_build_config::get().implementation() == pyo3_build_config::PythonImplementation::PyPy {
        println!("cargo::error={PYPY_REFUSAL}");
        return;
    }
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
