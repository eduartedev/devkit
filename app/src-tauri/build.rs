fn main() {
    // En windows-gnu rustc exporta todos los símbolos de los rlib al cdylib
    // y GNU ld supera el límite de 65535 ordinales ("export ordinal too large").
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
    {
        println!("cargo::rustc-link-arg=-Wl,--exclude-libs=ALL,--exclude-all-symbols");
    }
    tauri_build::build()
}
