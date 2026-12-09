#[path = "src/bindings_config.rs"]
mod bindings_config;

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=keybindings.json");
    println!("cargo:rerun-if-changed=src/bindings_config.rs");
    let json = fs::read_to_string("keybindings.json").expect("read N64 keybindings.json");
    let bindings = bindings_config::parse(&json)
        .unwrap_or_else(|error| panic!("invalid N64 keybindings.json: {error}"));
    let mut generated = String::from("Bindings {\n");
    for (name, usage) in bindings {
        generated.push_str(&format!("    {name}: {usage:?},\n"));
    }
    generated.push_str("}\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    fs::write(out.join("player_one_bindings.rs"), generated)
        .expect("write generated N64 key bindings");
}
