fn main() {
    #[cfg(target_os = "linux")]
    if let Err(error) = papershot_linux::run() {
        eprintln!("{}: {error}", papershot_core::brand::NAME);
        std::process::exit(1);
    }
}
