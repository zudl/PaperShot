#[cfg(windows)]
include!("../../core/l2/update.rs");

fn main() {
    #[cfg(windows)]
    run::<papershot_win::update::System>();
}
