fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=assets/zapret-manager.ico");
    println!("cargo:rerun-if-changed=assets/windows.manifest");
    let ui = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_debug_info(cfg!(debug_assertions));
    slint_build::compile_with_config("ui/app.slint", ui)?;
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/zapret-manager.ico")
            .set_manifest_file("assets/windows.manifest")
            .set("ProductName", "Zapret Manager")
            .set("FileDescription", "Zapret Manager")
            .compile()?;
    }
    Ok(())
}
