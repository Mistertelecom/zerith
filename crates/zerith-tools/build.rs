//! Compiles the ntc-templates in `ntc-templates/` into the binary as a
//! `&[(file name, text)]` table (`textfsm.rs`): the `zerith` a person runs
//! from a terminal has no bundle folder beside it, so the templates travel
//! inside both the CLI and the app.

use std::fmt::Write;

fn main() {
    let dir =
        std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("ntc-templates");
    println!("cargo:rerun-if-changed=ntc-templates");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("ntc-templates/")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".textfsm"))
        .collect();
    names.sort();
    let mut out = String::from("&[\n");
    for n in names {
        writeln!(
            out,
            "({n:?}, include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/ntc-templates/{n}\"))),"
        )
        .unwrap();
    }
    out.push(']');
    let dest = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("ntc_templates.rs");
    std::fs::write(dest, out).unwrap();
}
