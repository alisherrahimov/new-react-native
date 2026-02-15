use std::env;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let jsi_headers = format!("{}/jsi-headers", manifest_dir);

    // Compile the JSI base implementation + our TsacRuntime shim
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .include(&jsi_headers) // for #include <jsi/jsi.h>
        .file(format!("{}/jsi-headers/jsi/jsi.cpp", manifest_dir))
        .file(format!("{}/cpp/TsacRuntime.cpp", manifest_dir))
        .flag("-Wno-unused-parameter")
        .flag("-Wno-sign-compare")
        .compile("tsac_jsi_cpp");

    println!("cargo:rerun-if-changed=cpp/TsacRuntime.cpp");
    println!("cargo:rerun-if-changed=cpp/TsacRuntime.h");
    println!("cargo:rerun-if-changed=jsi-headers/jsi/jsi.cpp");
    println!("cargo:rerun-if-changed=jsi-headers/jsi/jsi.h");
}
