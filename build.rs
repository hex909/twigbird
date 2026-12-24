//! Puts the bird icon into `twigbird.exe`, so Windows shows it in File Explorer.
//! `icon.res` holds `icon.svg` in the sizes Windows uses, in the form its linker reads.

use std::env;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.res");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let folder = env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bins={folder}/assets/icon.res");
    }
}
