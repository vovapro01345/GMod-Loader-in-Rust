fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "windows" {
        // Иконка (IDI_LAUNCHER = 101, как в оригинальном resource.h)
        let _ = embed_resource::compile("res/launcher.rc", embed_resource::NONE);

        // Подсказка драйверам NVIDIA/AMD использовать дискретную видеокарту
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/EXPORT:NvOptimusEnablement,DATA");
            println!("cargo:rustc-link-arg-bins=/EXPORT:AmdPowerXpressRequestHighPerformance,DATA");
        }
    }
    println!("cargo:rerun-if-changed=res/launcher.rc");
    println!("cargo:rerun-if-changed=res/launcher.ico");
}
