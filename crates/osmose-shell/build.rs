fn main() {
    // Style « fluent » imposé : rendu identique quel que soit l'environnement de compilation.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/windows.slint", config).expect("compilation de l'interface Slint");
}
