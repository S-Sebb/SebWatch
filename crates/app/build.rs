fn main() {
    // Debug builds, the tests' too, keep the element tree the tests search by accessible label.
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config("ui/main.slint", config).unwrap();
}
