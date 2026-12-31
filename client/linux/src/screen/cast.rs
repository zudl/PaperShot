//! One picture of each stream of PipeWire.

use std::cell::RefCell;
use std::io;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::Duration;

use papershot_core::canvas::Image;
use papershot_core::geometry::PixelSize;
use pipewire::context::ContextRc;
use pipewire::main_loop::MainLoopRc;
use pipewire::properties::properties;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Pod, Value, object, property};
use pipewire::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};
use pipewire::stream::{Stream, StreamBox, StreamFlags, StreamState};

const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Taken {
    images: Vec<Option<Image>>,
    error: Option<String>,
}

/// In the order of `nodes`.
pub fn pictures(remote: OwnedFd, nodes: &[u32]) -> io::Result<Vec<Image>> {
    pipewire::init();
    let taken = Rc::new(RefCell::new(Taken {
        images: vec![None; nodes.len()],
        error: None,
    }));
    receive(remote, nodes, &taken).map_err(io::Error::other)?;
    let Taken { images, error } = taken.take();
    let images: Option<Vec<_>> = images.into_iter().collect();
    images.ok_or_else(|| io::Error::other(error.unwrap_or("no picture came".into())))
}

fn receive(
    remote: OwnedFd,
    nodes: &[u32],
    taken: &Rc<RefCell<Taken>>,
) -> Result<(), pipewire::Error> {
    let main = MainLoopRc::new(None)?;
    let context = ContextRc::new(&main, None)?;
    let core = context.connect_fd(remote, None)?;
    let formats = formats();
    let mut streams = Vec::new();
    for (at, &node) in nodes.iter().enumerate() {
        let about = properties! {
            *pipewire::keys::MEDIA_TYPE => "Video",
            *pipewire::keys::MEDIA_CATEGORY => "Capture",
            *pipewire::keys::MEDIA_ROLE => "Screen",
        };
        let stream = StreamBox::new(&core, "picture", about)?;
        let (failed, ends) = (taken.clone(), main.clone());
        let (filled, full) = (taken.clone(), main.clone());
        let listener = stream
            .add_local_listener_with_user_data(VideoInfoRaw::default())
            .state_changed(move |_, _, _, state| {
                if let StreamState::Error(error) = state {
                    failed.borrow_mut().error = Some(error);
                    ends.quit();
                }
            })
            .param_changed(|_, format, id, param| {
                if id == ParamType::Format.as_raw()
                    && let Some(param) = param
                {
                    let _ = format.parse(param);
                }
            })
            .process(move |stream, format| {
                let mut taken = filled.borrow_mut();
                if taken.images[at].is_none() {
                    taken.images[at] = picture(stream, format);
                }
                if taken.images.iter().all(Option::is_some) {
                    full.quit();
                }
            })
            .register()?;
        let Some(formats) = Pod::from_bytes(&formats) else {
            return Err(pipewire::Error::CreationFailed);
        };
        stream.connect(
            Direction::Input,
            Some(node),
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut [formats],
        )?;
        streams.push((listener, stream));
    }
    let late = main.clone();
    let timer = main.loop_().add_timer(move |_| late.quit());
    let _ = timer.update_timer(Some(PATIENCE), None);
    main.run();
    Ok(())
}

/// `None`: a buffer without a picture, as mutter sends for a pointer that moved.
fn picture(stream: &Stream, format: &VideoInfoRaw) -> Option<Image> {
    let mut buffer = stream.dequeue_buffer()?;
    let data = buffer.datas_mut().first_mut()?;
    let chunk = data.chunk();
    let (start, length) = (chunk.offset() as usize, chunk.size() as usize);
    let stride = usize::try_from(chunk.stride()).ok()?;
    let size = PixelSize {
        width: format.size().width,
        height: format.size().height,
    };
    let red_first = [VideoFormat::RGBx, VideoFormat::RGBA].contains(&format.format());
    if length == 0 {
        return None;
    }
    image(size, data.data()?.get(start..)?, stride, red_first)
}

/// Of a screen: opaque.
pub fn image(size: PixelSize, bytes: &[u8], stride: usize, red_first: bool) -> Option<Image> {
    let row = size.width as usize * 4;
    if row == 0 || size.height == 0 || stride < row {
        return None;
    }
    let mut pixels = Vec::with_capacity(row * size.height as usize);
    for line in 0..size.height as usize {
        let start = line * stride;
        pixels.extend_from_slice(bytes.get(start..start + row)?);
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if red_first {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
    }
    Some(Image::new(size, pixels))
}

/// Without modifiers: the pixels come through memory, not as textures of the graphics card.
fn formats() -> Vec<u8> {
    let most = Rectangle {
        width: 16384,
        height: 16384,
    };
    let formats = object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            most,
            Rectangle {
                width: 1,
                height: 1
            },
            most
        ),
        property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 60, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 240, denom: 1 }
        ),
    );
    let bytes = io::Cursor::new(Vec::new());
    PodSerializer::serialize(bytes, &Value::Object(formats))
        .map(|(bytes, _)| bytes.into_inner())
        .unwrap_or_default()
}
