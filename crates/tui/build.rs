fn main() {
    println!("cargo:rerun-if-changed=../../assets/commander.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/commander.ico");
        res.set("ProductName", "Commander");
        res.set("FileDescription", "Commander (console)");
        // Without the resource compiler the program only loses its icon.
        if let Err(e) = res.compile() {
            println!("cargo:warning=no icon: {e}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        own_runtime();
    }
}

/// VCRUNTIME140.dll is not a part of Windows, so its code goes into the program.
/// The rest of the C library (ucrtbase.dll) is there since Windows 10.
fn own_runtime() {
    for lib in ["vcruntime.lib", "msvcrt.lib", "msvcprt.lib", "libucrt.lib"] {
        println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:{lib}");
    }
    for lib in ["libcmt.lib", "libvcruntime.lib", "libcpmt.lib", "ucrt.lib"] {
        println!("cargo:rustc-link-arg-bins=/DEFAULTLIB:{lib}");
    }
}
