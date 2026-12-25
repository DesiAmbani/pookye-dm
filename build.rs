//! Puts the icon, name and version into the Windows program file.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/pookye.ico");
    // The system built for, not the one building: Linux builds the Windows program too.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let result = winresource::WindowsResource::new()
        .set_icon("assets/pookye.ico")
        .set("ProductName", "Pookye Download Manager")
        // Task Manager shows this one.
        .set("FileDescription", "Pookye Download Manager")
        .compile();
    // Without a resource compiler the app still works, only with a plain icon.
    if let Err(error) = result {
        println!("cargo:warning=The program has no icon or version: {error}");
    }
}
