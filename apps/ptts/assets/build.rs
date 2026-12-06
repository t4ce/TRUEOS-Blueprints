use std::env;
use std::fs;
use std::path::PathBuf;

mod decode;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=decode.rs");
    let source = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());

    // Keep the audible parts of the existing cues. Their trailing quiet
    // padding would otherwise postpone speech queued after the start tone.
    const BYTES_PER_MILLISECOND: usize = 48_000 * 4 / 1_000;
    for (name, milliseconds) in [("starttalk", 1_000), ("done", 800)] {
        let path = source.join(format!("{name}.mp3"));
        println!("cargo:rerun-if-changed={}", path.display());
        let mut pcm = decode::decode(&path);
        pcm.truncate(milliseconds * BYTES_PER_MILLISECOND);
        fs::write(output.join(format!("{name}.pcm")), pcm).expect("write notification PCM");
    }
}
