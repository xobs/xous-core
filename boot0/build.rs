// NOTE: Adapted from loader/build.rs
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    println!("cargo:rustc-link-search={}", out_dir.display());
    println!("cargo:rerun-if-changed=link.x");
    println!("cargo:rustc-link-arg=-Tlink.x");

    fs::copy("link.x", out_dir.join("link.x")).expect("copy link.x to out dir");
}
