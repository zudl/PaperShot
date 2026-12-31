#![cfg(target_os = "linux")]
//! One X11 shell; under Wayland it runs through XWayland. Pictures of the screen and shortcuts come
//! from KWin and the portals, never from X11, except in an X11 session.

pub mod app;
pub mod bus;
pub mod canvas;
pub mod dialog;
pub mod ear;
pub mod editor;
pub mod exchange;
pub mod host;
pub mod instance;
pub mod library;
pub mod login;
pub mod media;
pub mod save_dialog;
pub mod screen;
pub mod shortcuts;
pub mod tray;
pub mod trim;
pub mod update;
pub mod writer;

pub use app::run;
