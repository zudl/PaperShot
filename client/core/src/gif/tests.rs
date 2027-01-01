use super::*;

fn frame(pixels: &[[u8; 4]]) -> Image {
    Image::new(
        PixelSize {
            width: pixels.len() as u32,
            height: 1,
        },
        pixels.iter().flatten().copied().collect(),
    )
}

#[test]
fn trim_drops_whole_frames_and_makes_the_first_retained_delta_complete() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("original.gif");
    let output = dir.path().join("trimmed.gif");
    let image = |index: u8| {
        frame(&[
            [24, 40, 54, 255],
            [25, 30, index * 6, 255],
            [17, 26, 21, 255],
            [index * 14, 110, 67, 255],
        ])
    };
    let mut gif =
        Encoder::new(File::create(&input).unwrap(), &image(0), Duration::ZERO, 4).unwrap();
    for i in 1..8 {
        gif.push_frame(&image(i), Duration::from_millis(u64::from(i) * 100))
            .unwrap();
    }
    gif.finish(Duration::from_millis(800)).unwrap();
    let range = Range {
        start: SECOND / 5,
        end: SECOND * 3 / 5,
    };
    trim(
        &input,
        &output,
        range,
        &timeline(&input).unwrap(),
        &Stop::default(),
    )
    .unwrap();
    let mut frames = decoder(File::open(&output).unwrap(), true).unwrap();
    assert_eq!(frames.repeat(), Repeat::Infinite);
    for i in 0..4 {
        let next = frames.next_frame_info().unwrap().unwrap();
        assert_eq!(next.delay, 10);
        if i == 0 {
            assert_eq!(next.width, 4);
            assert_eq!(next.transparent, None);
        }
    }
    assert!(frames.next_frame_info().unwrap().is_none());
    let mut preview = Preview::open(&output).unwrap();
    assert_eq!(preview.picture(0).unwrap().pixels, image(2).pixels);
    assert_eq!(preview.picture(3).unwrap().pixels, image(5).pixels);
}

#[test]
fn duplicate_run_becomes_a_hold_and_delta_holes_preserve_the_canvas() {
    let black = [0, 0, 0, 255];
    let white = [255, 255, 255, 255];
    let red = [0, 0, 255, 255];
    let initial = frame(&[black, white, black, white]);
    let changed = frame(&[black, red, black, red]);
    let ms = Duration::from_millis;
    let mut encoder = Encoder::new(Vec::new(), &initial, ms(0), 480).unwrap();
    encoder.push_frame(&initial, ms(66)).unwrap();
    encoder.push_frame(&changed, ms(655_360)).unwrap();
    let bytes = encoder.finish(ms(655_430)).unwrap();
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(bytes.as_slice()).unwrap();
    assert_eq!(decoder.repeat(), gif::Repeat::Infinite);

    let first = decoder.read_next_frame().unwrap().unwrap();
    assert_eq!(first.delay, 65_534);
    assert_eq!(first.dispose, gif::DisposalMethod::Keep);
    assert_eq!(
        first.buffer.as_ref(),
        &[
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255
        ]
    );

    let hold = decoder.read_next_frame().unwrap().unwrap();
    assert_eq!((hold.width, hold.height, hold.delay), (1, 1, 2));
    assert_eq!(hold.buffer[3], 0);
    assert_eq!(hold.dispose, gif::DisposalMethod::Keep);

    let delta = decoder.read_next_frame().unwrap().unwrap();
    assert_eq!(
        (
            delta.left,
            delta.top,
            delta.width,
            delta.height,
            delta.delay
        ),
        (1, 0, 3, 1, 7)
    );
    assert_eq!(delta.dispose, gif::DisposalMethod::Keep);
    assert_eq!(
        delta.buffer.as_ref(),
        &[255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255]
    );
    assert!(decoder.read_next_frame().unwrap().is_none());
}

#[test]
fn a_held_frame_is_written_before_the_next_change_and_keeps_the_timing() {
    let (first, second) = (frame(&[[0, 0, 0, 255]; 4]), frame(&[[255; 4]; 4]));
    let ms = Duration::from_millis;
    let mut encoder = Encoder::new(Vec::new(), &first, ms(0), 480).unwrap();
    encoder.push_frame(&second, ms(100)).unwrap();
    encoder.hold(ms(1_100)).unwrap();
    let written = encoder.writer.as_ref().unwrap().get_ref().clone();
    let delays = |bytes: &[u8]| {
        let mut decoder = gif::DecodeOptions::new().read_info(bytes).unwrap();
        let mut delays = Vec::new();
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            delays.push(frame.delay);
        }
        delays
    };
    assert_eq!(delays(&[&written[..], &[0x3B]].concat()), [10, 100]);
    encoder.push_frame(&first, ms(1_500)).unwrap();
    assert_eq!(
        delays(&encoder.finish(ms(2_000)).unwrap()),
        [10, 100, 40, 50]
    );
}

#[test]
fn a_file_cut_mid_frame_ends_with_its_last_complete_frame() {
    let ms = Duration::from_millis;
    let color = |shade: u8| frame(&[[shade, 9, shade, 255], [1, 2, shade, 255]]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recording.gif");
    let mut writer = Writer::open(&path, &color(0), ms(0), 480).unwrap();
    let header = std::fs::metadata(&path).unwrap().len() as usize;
    writer.picture(&color(100), ms(100)).unwrap();
    let first = std::fs::metadata(&path).unwrap().len() as usize;
    writer.picture(&color(200), ms(200)).unwrap();
    let second = std::fs::metadata(&path).unwrap().len() as usize;
    writer.finish(ms(300)).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let cuts = [
        (header, None),
        (first, Some(1)),
        (second - 1, Some(1)),
        (second, Some(2)),
        (bytes.len() - 1, Some(3)),
    ];
    for (length, expected) in cuts {
        std::fs::write(&path, &bytes[..length]).unwrap();
        let frames = whole(&path).ok().map(|_| {
            let repaired = std::fs::read(&path).unwrap();
            let mut decoder = gif::DecodeOptions::new().read_info(&repaired[..]).unwrap();
            let mut frames = 0;
            while decoder.read_next_frame().unwrap().is_some() {
                frames += 1;
            }
            frames
        });
        assert_eq!(frames, expected, "cut at byte {length}");
    }
}

#[test]
fn a_frame_or_an_end_behind_a_hold_does_not_turn_the_time_back() {
    let shade = |shade: u8| frame(&[[shade, shade, shade, 255]; 4]);
    let ms = Duration::from_millis;
    for end in [970, 1_500] {
        let mut encoder = Encoder::new(Vec::new(), &shade(0), ms(0), 480).unwrap();
        encoder.push_frame(&shade(80), ms(930)).unwrap();
        encoder.hold(ms(1_010)).unwrap();
        encoder.push_frame(&shade(160), ms(963)).unwrap();
        let bytes = encoder.finish(ms(end)).unwrap();
        let mut decoder = gif::DecodeOptions::new().read_info(&bytes[..]).unwrap();
        let mut length = 0;
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            length += u64::from(frame.delay);
        }
        assert_eq!(length, (end / 10).max(103));
    }
}
