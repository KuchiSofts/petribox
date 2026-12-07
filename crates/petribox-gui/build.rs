//! Puts the Petribox icon into the exe, so Explorer and the taskbar show it.

fn main() {
    println!("cargo:rerun-if-changed=petribox.rc");
    println!("cargo:rerun-if-changed=../../assets/brand/petribox.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("petribox.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("the icon resource compiles");
    }
}
