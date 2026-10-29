fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer)
        .with_style("fluent".into());
    slint_build::compile_with_config("ui/spike.slint", config).expect("compiling the Slint UI");
    embuild::espidf::sysenv::output();
}
