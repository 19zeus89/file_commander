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
}
