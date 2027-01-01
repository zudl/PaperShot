//! The atoms of an MP4, and the repair of one that a kill cut.

use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

pub struct Atom {
    pub tag: [u8; 4],
    pub size: u64,
    pub header_size: usize,
}

pub fn header(reader: &mut impl Read, remaining: u64) -> io::Result<Atom> {
    let mut prefix = [0; 8];
    reader.read_exact(&mut prefix)?;
    let mut header_size = 8;
    let size = match u32::from_be_bytes(prefix[..4].try_into().unwrap()) {
        0 => remaining,
        1 => {
            let mut extended = [0; 8];
            reader.read_exact(&mut extended)?;
            header_size = 16;
            u64::from_be_bytes(extended)
        }
        size => u64::from(size),
    };
    if size < header_size as u64 || size > remaining {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Atom {
        tag: prefix[4..].try_into().unwrap(),
        size,
        header_size,
    })
}

/// Cuts what a kill left of the last fragment. `false`: the file has no fragments, it was finished.
/// `InvalidData`: it has nothing to play.
pub fn drop_cut_fragment(path: &Path) -> io::Result<bool> {
    let file = File::options().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    let mut input = BufReader::new(&file);
    let (mut position, mut end) = (0, 0);
    let (mut movie, mut fragment) = (false, false);
    while position < length {
        input.seek(SeekFrom::Start(position))?;
        let atom = match header(&mut input, length - position) {
            Ok(atom) => atom,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::InvalidData | ErrorKind::UnexpectedEof
                ) =>
            {
                break;
            }
            Err(error) => return Err(error),
        };
        position += atom.size;
        match &atom.tag {
            b"moov" => movie = true,
            b"moof" => fragment = true,
            b"mdat" => end = position,
            _ => {}
        }
    }
    if !movie || end == 0 {
        return Err(ErrorKind::InvalidData.into());
    }
    if fragment && end < length {
        file.set_len(end)?;
        file.sync_all()?;
    }
    Ok(fragment)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn atom(tag: &[u8; 4], length: usize) -> Vec<u8> {
        let mut bytes = (length as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(tag);
        bytes.resize(length, 0);
        bytes
    }

    #[test]
    fn a_kill_costs_only_the_fragment_it_cut_and_an_empty_file_says_so() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("a.mp4");
        let [start, head, data] = [(b"moov", 16), (b"moof", 24), (b"mdat", 32)];
        let part = |(tag, length): (&[u8; 4], usize)| atom(tag, length);
        let after = |parts: &[&[u8]]| {
            fs::write(&file, parts.concat()).unwrap();
            let found = drop_cut_fragment(&file).map_err(|error| error.kind());
            (found, fs::metadata(&file).unwrap().len())
        };
        let [start, head, data] = [part(start), part(head), part(data)];
        let cut = after(&[&start, &head, &data, &head, &data[..20]]);
        let whole = after(&[&start, &head, &data]);
        let finished = after(&[&start, &data]);
        let empty = after(&[&start, &head, &data[..20]]);
        assert_eq!(cut, (Ok(true), 72));
        assert_eq!(whole, (Ok(true), 72));
        assert_eq!(finished, (Ok(false), 48));
        assert_eq!(empty.0, Err(ErrorKind::InvalidData));
    }
}
