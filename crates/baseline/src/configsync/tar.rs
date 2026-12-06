//! A minimal ustar writer and reader, gzipped, for configuration exports (T09) and backups (T10).
//! Regular files only; names up to 100 bytes (ours are short). Entries carry a fixed time and
//! owner, so the same files always make the same archive.
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::io::{self, Read, Write};

const BLOCK: usize = 512;

/// Writes a `.tar.gz` to `w`.
pub struct Writer<W: Write> {
    gz: GzEncoder<W>,
}

fn octal(field: &mut [u8], v: u64) {
    let s = format!("{v:0width$o}", width = field.len() - 1);
    field[..s.len()].copy_from_slice(s.as_bytes());
    field[field.len() - 1] = 0;
}

fn header(name: &str, size: u64, mtime: u64) -> io::Result<[u8; BLOCK]> {
    let n = name.as_bytes();
    if n.is_empty() || n.len() > 100 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("tar name {name:?} must be 1 to 100 bytes"),
        ));
    }
    let mut h = [0u8; BLOCK];
    h[..n.len()].copy_from_slice(n);
    octal(&mut h[100..108], 0o644);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime);
    h[148..156].copy_from_slice(b"        ");
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    Ok(h)
}

impl<W: Write> Writer<W> {
    pub fn new(w: W) -> Self {
        Writer {
            gz: GzEncoder::new(w, Compression::default()),
        }
    }

    /// Adds a file from memory.
    pub fn add(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.add_reader(name, data.len() as u64, data)
    }

    /// Adds a file of `size` bytes read from `r`.
    pub fn add_reader(&mut self, name: &str, size: u64, mut r: impl Read) -> io::Result<()> {
        self.gz.write_all(&header(name, size, 0)?)?;
        let copied = io::copy(&mut (&mut r).take(size), &mut self.gz)?;
        if copied != size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{name} was shorter than its size"),
            ));
        }
        let pad = (BLOCK - (size as usize % BLOCK)) % BLOCK;
        self.gz.write_all(&vec![0u8; pad])
    }

    /// Writes the end of the archive and returns the inner writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.gz.write_all(&[0u8; BLOCK * 2])?;
        self.gz.finish()
    }
}

/// Reads entries from a `.tar.gz`.
pub struct Reader<R: Read> {
    gz: GzDecoder<R>,
    /// Bytes of the current entry not yet read, and its padding.
    left: u64,
    pad: u64,
}

impl<R: Read> Reader<R> {
    pub fn new(r: R) -> Self {
        Reader {
            gz: GzDecoder::new(r),
            left: 0,
            pad: 0,
        }
    }

    /// The next file's name and size, or `None` at the end. Skips what was not read of the
    /// previous one.
    pub fn next_entry(&mut self) -> io::Result<Option<(String, u64)>> {
        let skip = self.left + self.pad;
        io::copy(&mut (&mut self.gz).take(skip), &mut io::sink())?;
        self.left = 0;
        self.pad = 0;
        loop {
            let mut h = [0u8; BLOCK];
            self.gz.read_exact(&mut h)?;
            if h.iter().all(|&b| b == 0) {
                return Ok(None);
            }
            let name_end = h[..100].iter().position(|&b| b == 0).unwrap_or(100);
            let name = String::from_utf8_lossy(&h[..name_end]).into_owned();
            let size_text = String::from_utf8_lossy(&h[124..136]);
            let size =
                u64::from_str_radix(size_text.trim_matches(|c: char| c == '\0' || c == ' '), 8)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad tar size"))?;
            let pad = (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64;
            if h[156] == b'0' || h[156] == 0 {
                self.left = size;
                self.pad = pad;
                return Ok(Some((name, size)));
            }
            // Not a regular file (a directory, a link): skip it.
            io::copy(&mut (&mut self.gz).take(size + pad), &mut io::sink())?;
        }
    }

    /// Reads the rest of the current entry into memory.
    pub fn read_all(&mut self) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(self.left.min(1 << 24) as usize);
        (&mut self.gz).take(self.left).read_to_end(&mut out)?;
        self.left = 0;
        Ok(out)
    }

    /// Copies the rest of the current entry to `w`.
    pub fn copy_to(&mut self, w: &mut impl Write) -> io::Result<u64> {
        let n = io::copy(&mut (&mut self.gz).take(self.left), w)?;
        self.left = 0;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_deterministic() {
        let make = || {
            let mut w = Writer::new(Vec::new());
            w.add("a/one.toml", b"x = 1\n").unwrap();
            w.add("b.txt", &vec![7u8; 1000]).unwrap();
            w.add("empty", b"").unwrap();
            w.finish().unwrap()
        };
        let bytes = make();
        assert_eq!(bytes, make(), "same files, same archive");
        let mut r = Reader::new(&bytes[..]);
        assert_eq!(r.next_entry().unwrap(), Some(("a/one.toml".into(), 6)));
        assert_eq!(r.read_all().unwrap(), b"x = 1\n");
        // Not reading an entry skips it.
        assert_eq!(r.next_entry().unwrap(), Some(("b.txt".into(), 1000)));
        assert_eq!(r.next_entry().unwrap(), Some(("empty".into(), 0)));
        assert_eq!(r.read_all().unwrap(), b"");
        assert_eq!(r.next_entry().unwrap(), None);
    }

    #[test]
    fn long_names_are_refused() {
        let mut w = Writer::new(Vec::new());
        assert!(w.add(&"x".repeat(101), b"").is_err());
    }
}
