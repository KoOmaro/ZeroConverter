fn main() {
    #[cfg(target_os = "windows")]
    {
        // Ensure unit-test executables (`--lib`) also embed the Common-Controls v6
        // activation context (`tauri-build` only passes `rustc-link-arg-bins`).
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
    tauri_build::build()
}
