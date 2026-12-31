#![windows_subsystem = "windows"]

fn main() {
    #[cfg(windows)]
    papershot_win::run().expect("app loop");
}
