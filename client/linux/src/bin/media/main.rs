//! The helper of `papershot_linux::media`: one request as JSON in the argument, answers as lines of
//! JSON on the standard output, orders as such lines on the standard input. It ends with its input.

#[cfg(target_os = "linux")]
mod helper;

fn main() {
    #[cfg(target_os = "linux")]
    helper::run();
}
