//! Tiến trình con của Chromium (GPU, Renderer, Network…): bundle-macos.sh chép bin này thành 5 app
//! `Dev Hub Helper (…).app` trong Contents/Frameworks. Chỉ nạp framework rồi giao cho CEF.
#[cfg(target_os = "macos")]
fn main() {
    use cef::*;
    let args = args::Args::new();
    let lib = library_loader::LibraryLoader::new(&std::env::current_exe().unwrap(), true);
    if !lib.load() { std::process::exit(1) }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    std::process::exit(execute_process(Some(args.as_main_args()), None::<&mut App>, std::ptr::null_mut()));
}
#[cfg(not(target_os = "macos"))]
fn main() {}
