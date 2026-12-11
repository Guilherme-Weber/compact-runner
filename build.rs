fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        // UAC manifest requireAdministrator on the main binary only (tests run unelevated).
        println!("cargo:rustc-link-arg-bin=compact-runner=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=compact-runner=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
        );
        // Hardening for elevated processes:
        // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32 (blocks DLL planting in the .exe folder).
        println!("cargo:rustc-link-arg-bin=compact-runner=/DEPENDENTLOADFLAG:0x800");
        // Reproducible build that does not leak the local .pdb path into the binary.
        println!("cargo:rustc-link-arg-bin=compact-runner=/Brepro");
        println!("cargo:rustc-link-arg-bin=compact-runner=/PDBALTPATH:%_PDB%");
    }
}
