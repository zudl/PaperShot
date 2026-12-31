#![cfg(windows)]

mod app;
pub mod canvas;
pub mod capture;
mod ear;
mod editor;
mod exchange;
pub mod host;
mod library;
mod recorder;
mod trim;
pub mod update;
mod writer;

pub use app::run;
pub use recorder::{file::pictures, file::still, has_output};
