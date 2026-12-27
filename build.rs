//! Switzer's license allows embedding it in an app but not sharing the font files, so they are not
//! in the repository. If they are in `assets`, embed them; otherwise the app uses egui's own font.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(switzer)");
    let files = ["Regular", "Medium", "Semibold"].map(|w| format!("assets/Switzer-{w}.ttf"));
    for f in &files {
        println!("cargo::rerun-if-changed={f}");
    }
    if files.iter().all(|f| std::path::Path::new(f).exists()) {
        println!("cargo::rustc-cfg=switzer");
    }
}
