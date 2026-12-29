//! GH #199: the `application/zip` a multi-page raster render answers with.
//!
//! A minimal ZIP writer: every entry is **stored** (method 0), never
//! deflated. The entries are PNGs and JPEGs, which are already compressed, so
//! deflate would spend CPU to win nothing; and storing keeps this a framing
//! format of a hundred lines instead of a codec dependency.
//!
//! The output is deterministic: entries in the order given, a fixed
//! timestamp (1980-01-01 00:00, the earliest a ZIP can say), no extra fields.
//! Identical pages therefore give identical bytes, which is what lets the
//! async route promise byte-identical results to the sync one.
//!
//! No ZIP64: an archive whose entries or offsets would not fit the classic
//! 32-bit fields, or with more than 65 534 entries, is refused rather than
//! written wrong. The raster ceilings keep a real request far below either.

/// Why an archive could not be written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ZipError {
    /// More than 65 534 entries, or a size or offset past `u32::MAX`: the
    /// classic format cannot say it, and this writer does not do ZIP64.
    TooLarge,
}

/// The most entries one archive holds. `0xFFFF` itself is reserved: a reader
/// takes it as "see the ZIP64 record", which this writer never writes.
pub(crate) const MAX_ENTRIES: usize = 0xFFFE;

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIRECTORY: u32 = 0x0605_4b50;
/// "Version needed to extract": 2.0, the baseline every unzip reads.
const VERSION: u16 = 20;
/// MS-DOS time 00:00:00.
const DOS_TIME: u16 = 0;
/// MS-DOS date 1980-01-01: `(year - 1980) << 9 | month << 5 | day`.
const DOS_DATE: u16 = (1 << 5) | 1;

/// A stored ZIP archive written one entry at a time.
///
/// Each entry is appended as it is added, so a caller that hands over owned
/// buffers and drops them (see [`Writer::add`]) never holds a file twice:
/// the peak is the archive so far plus the entry being added.
pub(crate) struct Writer {
    out: Vec<u8>,
    central: Vec<u8>,
    count: u16,
}

impl Writer {
    /// An empty archive.
    pub(crate) fn new() -> Self {
        Self {
            out: Vec::new(),
            central: Vec::new(),
            count: 0,
        }
    }

    /// Append one entry.
    ///
    /// # Errors
    ///
    /// [`ZipError::TooLarge`] when the archive would need ZIP64. The archive
    /// is then unusable and should be dropped.
    pub(crate) fn add(&mut self, name: &str, data: &[u8]) -> Result<(), ZipError> {
        if usize::from(self.count) >= MAX_ENTRIES {
            return Err(ZipError::TooLarge);
        }
        self.count += 1;
        let offset = u32::try_from(self.out.len()).map_err(|_| ZipError::TooLarge)?;
        let size = u32::try_from(data.len()).map_err(|_| ZipError::TooLarge)?;
        let name_len = u16::try_from(name.len()).map_err(|_| ZipError::TooLarge)?;
        let crc = crc32fast::hash(data);
        let out = &mut self.out;
        out.reserve(30 + name.len() + data.len());

        // Local file header.
        put32(out, LOCAL_HEADER);
        put16(out, VERSION);
        put16(out, 0); // flags
        put16(out, 0); // method: stored
        put16(out, DOS_TIME);
        put16(out, DOS_DATE);
        put32(out, crc);
        put32(out, size); // compressed size
        put32(out, size); // uncompressed size
        put16(out, name_len);
        put16(out, 0); // extra field length
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        // Its central-directory record.
        let central = &mut self.central;
        put32(central, CENTRAL_HEADER);
        put16(central, VERSION); // version made by
        put16(central, VERSION); // version needed
        put16(central, 0); // flags
        put16(central, 0); // method: stored
        put16(central, DOS_TIME);
        put16(central, DOS_DATE);
        put32(central, crc);
        put32(central, size);
        put32(central, size);
        put16(central, name_len);
        put16(central, 0); // extra field length
        put16(central, 0); // comment length
        put16(central, 0); // disk number start
        put16(central, 0); // internal attributes
        put32(central, 0); // external attributes
        put32(central, offset);
        central.extend_from_slice(name.as_bytes());
        Ok(())
    }

    /// Close the archive: the central directory and its end record.
    ///
    /// # Errors
    ///
    /// [`ZipError::TooLarge`] when the archive would need ZIP64.
    pub(crate) fn finish(self) -> Result<Vec<u8>, ZipError> {
        let Writer {
            mut out,
            central,
            count,
        } = self;
        let central_offset = u32::try_from(out.len()).map_err(|_| ZipError::TooLarge)?;
        let central_size = u32::try_from(central.len()).map_err(|_| ZipError::TooLarge)?;
        out.extend_from_slice(&central);
        // The end must itself be addressable by the 32-bit fields above.
        u32::try_from(out.len()).map_err(|_| ZipError::TooLarge)?;

        put32(&mut out, END_OF_CENTRAL_DIRECTORY);
        put16(&mut out, 0); // this disk
        put16(&mut out, 0); // disk with the central directory
        put16(&mut out, count); // entries on this disk
        put16(&mut out, count); // entries in total
        put32(&mut out, central_size);
        put32(&mut out, central_offset);
        put16(&mut out, 0); // comment length
        Ok(out)
    }
}

fn put16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The whole archive from `(name, data)` pairs.
    fn write(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, ZipError> {
        let mut zip = Writer::new();
        for (name, data) in entries {
            zip.add(name, data)?;
        }
        zip.finish()
    }

    /// Read a stored archive back through its central directory, the way an
    /// unzip does, checking every CRC. Shared with the HTTP tests.
    pub(crate) fn read(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let u16_at = |i: usize| u16::from_le_bytes([zip[i], zip[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([zip[i], zip[i + 1], zip[i + 2], zip[i + 3]]);
        let eocd = zip.len() - 22;
        assert_eq!(u32_at(eocd), END_OF_CENTRAL_DIRECTORY, "EOCD signature");
        let count = usize::from(u16_at(eocd + 10));
        let mut at = u32_at(eocd + 16) as usize;
        let mut files = Vec::new();
        for _ in 0..count {
            assert_eq!(u32_at(at), CENTRAL_HEADER, "central header signature");
            assert_eq!(u16_at(at + 10), 0, "stored");
            let crc = u32_at(at + 16);
            let size = u32_at(at + 20) as usize;
            let name_len = usize::from(u16_at(at + 28));
            let local = u32_at(at + 42) as usize;
            let name = String::from_utf8(zip[at + 46..at + 46 + name_len].to_vec()).unwrap();
            assert_eq!(u32_at(local), LOCAL_HEADER, "local header signature");
            let local_name_len = usize::from(u16_at(local + 26));
            let start = local + 30 + local_name_len;
            let data = zip[start..start + size].to_vec();
            assert_eq!(crc32fast::hash(&data), crc, "CRC of {name}");
            files.push((name, data));
            at += 46 + name_len;
        }
        files
    }

    #[test]
    fn entries_round_trip_in_order_with_their_crcs() {
        let zip = write(&[
            ("page-1.png", b"first"),
            ("page-2.png", b""),
            ("page-3.png", &[0u8; 1000]),
        ])
        .unwrap();
        assert_eq!(&zip[..4], b"PK\x03\x04");
        let files = read(&zip);
        let names: Vec<_> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["page-1.png", "page-2.png", "page-3.png"]);
        assert_eq!(files[0].1, b"first");
        assert!(files[1].1.is_empty());
        assert_eq!(files[2].1, vec![0u8; 1000]);
    }

    #[test]
    fn the_same_entries_give_the_same_bytes() {
        // The async route promises byte-identical results to the sync one;
        // a timestamp from the clock would break that.
        let entries: [(&str, &[u8]); 1] = [("a.png", b"x")];
        assert_eq!(write(&entries).unwrap(), write(&entries).unwrap());
    }

    #[test]
    fn an_empty_archive_is_just_the_end_record() {
        let zip = write(&[]).unwrap();
        assert_eq!(zip.len(), 22);
        assert!(read(&zip).is_empty());
    }

    #[test]
    fn more_entries_than_the_format_counts_are_refused() {
        let mut zip = Writer::new();
        for _ in 0..MAX_ENTRIES {
            zip.add("p", b"").unwrap();
        }
        assert_eq!(zip.add("p", b""), Err(ZipError::TooLarge));
    }
}
