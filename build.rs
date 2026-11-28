fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        // Manifesto UAC requireAdministrator apenas no binário principal (testes rodam sem elevação).
        println!("cargo:rustc-link-arg-bin=compact-runner=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=compact-runner=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
        );
        // Hardening para processos elevados:
        // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32 (impede DLL planting na pasta do .exe).
        println!("cargo:rustc-link-arg-bin=compact-runner=/DEPENDENTLOADFLAG:0x800");
        // Build reproduzível e sem vazar caminho local do .pdb no binário.
        println!("cargo:rustc-link-arg-bin=compact-runner=/Brepro");
        println!("cargo:rustc-link-arg-bin=compact-runner=/PDBALTPATH:%_PDB%");
    }
}
