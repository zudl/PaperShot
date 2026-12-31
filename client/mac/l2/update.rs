#[cfg(target_os = "macos")]
#[path = "../src/update.rs"]
mod update;

#[cfg(target_os = "macos")]
include!("../../core/l2/update.rs");

fn main() {
    #[cfg(target_os = "macos")]
    run::<update::System>();
}
