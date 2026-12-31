//! What the application and its helper say to each other. Times in nanoseconds.

use std::path::PathBuf;

use papershot_core::editor::trim::Range;
use papershot_core::geometry::{PixelRect, PixelSize};
use papershot_core::settings::Recording;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub enum Request {
    /// Answered by `Packages`.
    Missing(Recording),
    /// Answered by `Microphones`.
    Microphones,
    /// `Started`, `Silent`, then `Taken` or `Discarded`.
    Record {
        /// The connection to PipeWire, inherited.
        pipewire: i32,
        node: u32,
        area: PixelRect,
        density: f64,
        settings: Recording,
        file: PathBuf,
    },
    /// Answered by `Whole`.
    Whole(PathBuf),
    /// Answered by `Index`.
    Index(PathBuf),
    /// `Length`, then a `Picture` for each time.
    Pictures {
        file: PathBuf,
        at: Vec<u64>,
        inside: PixelSize,
    },
    /// Answered by `Done`. `bit_rate`: the pictures are encoded again.
    Trim {
        file: PathBuf,
        to: PathBuf,
        range: Range,
        bit_rate: Option<u32>,
    },
    /// A `Picture` whenever there is a new one.
    Play { file: PathBuf, inside: PixelSize },
}

#[derive(Serialize, Deserialize)]
pub enum Order {
    Stop,
    Discard,
    Hold(bool),
    Seek(u64),
    /// The number comes back with the pictures.
    Play(Range, u64, u32),
    Pause,
}

#[derive(Serialize, Deserialize)]
pub struct Microphone {
    pub id: String,
    pub name: String,
    pub default: bool,
}

#[derive(Serialize, Deserialize)]
pub enum Answer {
    /// `nothing`: the file has nothing to play.
    Failed {
        nothing: bool,
        why: String,
    },
    Packages(Vec<String>),
    Microphones(Vec<Microphone>),
    Started,
    Silent,
    Discarded,
    Taken {
        size: Option<PixelSize>,
        why: Option<String>,
    },
    Whole(PixelSize),
    /// `times`: of the pictures, and the end. `keys`: of those that need no earlier one.
    Index {
        times: Vec<u64>,
        keys: Vec<u64>,
        bit_rate: u32,
    },
    Length(u64),
    /// Its pixels follow the line. `playing`: the number of the order, unless it stands still.
    Picture {
        size: PixelSize,
        at: u64,
        playing: Option<u32>,
    },
    Done,
}
