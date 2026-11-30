fn main() {
    // Debug builds, the tests' too, keep the element tree the tests search by accessible label;
    // the `slint_debug_info` cfg tells tests that need it that it is there.
    println!("cargo::rustc-check-cfg=cfg(slint_debug_info)");
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    if debug {
        println!("cargo::rustc-cfg=slint_debug_info");
    }
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config("ui/main.slint", config).unwrap();
}
