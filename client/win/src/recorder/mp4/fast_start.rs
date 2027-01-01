use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use papershot_core::editor::trim::Stop;
use papershot_core::recorder::mp4::header;

/// Of a large file, which takes seconds.
const PART: u64 = 16 << 20;

pub(super) fn relocate(input: &Path, output: File, stop: Option<&Stop>) -> io::Result<()> {
    let mut input = BufReader::new(File::open(input)?);
    let length = input.get_ref().metadata()?.len();
    let mut output = BufWriter::new(output);
    move_index(&mut input, &mut output, length, stop)?;
    output.flush()?;
    output.get_ref().sync_all()
}

fn move_index(
    input: &mut (impl Read + Seek),
    output: &mut impl Write,
    length: u64,
    stop: Option<&Stop>,
) -> io::Result<()> {
    let mut position = 0;
    let mut movie = None;
    let mut media = None;
    while position != length {
        input.seek(SeekFrom::Start(position))?;
        let atom = header(input, length - position)?;
        match &atom.tag {
            b"moov" if movie.is_none() => movie = Some((position, atom.size)),
            b"mdat" if media.is_none() => media = Some((position, atom.size)),
            b"mdat" | b"moov" => return Err(invalid()),
            _ => {}
        }
        position += atom.size;
    }
    let (movie_at, movie_size) = movie.ok_or_else(invalid)?;
    let (media_at, media_size) = media.ok_or_else(invalid)?;
    if media_at >= movie_at || media_at + media_size > movie_at {
        return Err(invalid());
    }
    input.seek(SeekFrom::Start(movie_at))?;
    let mut movie = Vec::new();
    (&mut *input).take(movie_size).read_to_end(&mut movie)?;
    if movie.len() as u64 != movie_size {
        return Err(invalid());
    }
    let mut root = movie.as_mut_slice();
    let atom = header(&mut &*root, movie_size)?;
    root = &mut root[atom.header_size..];
    adjust_offsets(root, movie_size, media_at, media_at + media_size)?;
    copy(input, output, 0, media_at, stop)?;
    output.write_all(&movie)?;
    copy(input, output, media_at, movie_at - media_at, stop)?;
    copy(
        input,
        output,
        movie_at + movie_size,
        length - movie_at - movie_size,
        stop,
    )
}

fn copy(
    input: &mut (impl Read + Seek),
    output: &mut impl Write,
    start: u64,
    size: u64,
    stop: Option<&Stop>,
) -> io::Result<()> {
    input.seek(SeekFrom::Start(start))?;
    let mut left = size;
    while left > 0 {
        if stop.is_some_and(Stop::is_asked) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let part = left.min(PART);
        if io::copy(&mut (&mut *input).take(part), output)? != part {
            return Err(invalid());
        }
        left -= part;
    }
    Ok(())
}

fn adjust_offsets(
    mut bytes: &mut [u8],
    shift: u64,
    media_at: u64,
    media_end: u64,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let atom = header(&mut &*bytes, bytes.len() as u64)?;
        let (current, rest) = bytes.split_at_mut(atom.size as usize);
        let body = &mut current[atom.header_size..];
        match &atom.tag {
            b"trak" | b"mdia" | b"minf" | b"stbl" => {
                adjust_offsets(body, shift, media_at, media_end)?
            }
            b"stco" => {
                for entry in offsets::<4>(body)? {
                    let offset = shifted(
                        u64::from(u32::from_be_bytes(*entry)),
                        shift,
                        media_at,
                        media_end,
                    )?;
                    *entry = u32::try_from(offset).map_err(|_| invalid())?.to_be_bytes();
                }
            }
            b"co64" => {
                for entry in offsets::<8>(body)? {
                    *entry = shifted(u64::from_be_bytes(*entry), shift, media_at, media_end)?
                        .to_be_bytes();
                }
            }
            _ => {}
        }
        bytes = rest;
    }
    Ok(())
}

fn offsets<const N: usize>(body: &mut [u8]) -> io::Result<&mut [[u8; N]]> {
    let (prefix, table) = body.split_at_mut_checked(8).ok_or_else(invalid)?;
    let count = u32::from_be_bytes(prefix[4..8].try_into().unwrap()) as usize;
    let (entries, extra) = table.as_chunks_mut::<N>();
    if entries.len() != count || !extra.is_empty() {
        return Err(invalid());
    }
    Ok(entries)
}

fn shifted(offset: u64, shift: u64, media_at: u64, media_end: u64) -> io::Result<u64> {
    if !(media_at..media_end).contains(&offset) {
        return Err(invalid());
    }
    offset.checked_add(shift).ok_or_else(invalid)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Unexpected Media Foundation MP4 layout",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(tag);
        bytes.extend_from_slice(body);
        bytes
    }

    fn movie(first: u32, second: u64) -> Vec<u8> {
        let header = [0, 0, 0, 0, 0, 0, 0, 1];
        let short = atom(b"stco", &[header.as_slice(), &first.to_be_bytes()].concat());
        let long = atom(
            b"co64",
            &[header.as_slice(), &second.to_be_bytes()].concat(),
        );
        let mut bytes = [short, long].concat();
        for tag in [b"stbl", b"minf", b"mdia", b"trak", b"moov"] {
            bytes = atom(tag, &bytes);
        }
        bytes
    }

    #[test]
    fn relocation_shifts_both_chunk_offset_widths() {
        let ftyp = atom(b"ftyp", b"isom\0\0\0\0");
        let mdat = atom(b"mdat", &[0xAC, 0xDE, 0x12, 0x34]);
        let short = (ftyp.len() + 8) as u32;
        let long = u64::from(short) + 2;
        let moov = movie(short, long);
        let shift = moov.len() as u32;
        let input = [&ftyp[..], &mdat, &moov].concat();
        let mut output = Vec::new();
        move_index(
            &mut io::Cursor::new(&input),
            &mut output,
            input.len() as u64,
            None,
        )
        .unwrap();
        assert_eq!(
            output,
            [ftyp, movie(short + shift, long + u64::from(shift)), mdat].concat()
        );
        let stop = Stop::default();
        stop.ask();
        let mut output = Vec::new();
        let error = move_index(
            &mut io::Cursor::new(&input),
            &mut output,
            input.len() as u64,
            Some(&stop),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(output.is_empty());
    }
}
