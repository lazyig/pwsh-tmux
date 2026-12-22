fn main() {
    // The server's loop runs on the main thread, which Linux and macOS give 8 MiB of stack
    // and Windows 1 MiB. A version 1 layout nested as deep as tmux allows
    // (LAYOUT_V1_MAX_DEPTH) takes about half a MiB in a release build and more in a debug
    // one, so Windows programs reserve what Unix gives.
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows") {
        if target.ends_with("msvc") {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
