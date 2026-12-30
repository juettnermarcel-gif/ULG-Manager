use std::io::{self, Read, Write};

use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const DATA_DESCRIPTOR_SIG: u32 = 0x0807_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
const FLAG_UTF8: u16 = 0x0800;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

/// Threshold above which we emit a 64-bit Data Descriptor in the Local File Header.
const ZIP64_LOCAL_THRESHOLD: u64 = 0xF000_0000; // ~3.75 GiB (leaves headroom for deflate overhead)

struct CountingWriter<W: Write> {
    inner: W,
    written: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct CentralEntry {
    name: Vec<u8>,
    method: u16,
    flags: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    is_dir: bool,
}

/// Pure sequential streaming ZIP / ZIP64 writer requiring NO `Seek` and NO temp files.
/// Produces standard `.zip` archives compatible with Windows Explorer, 7-Zip, macOS, and `unzip`.
pub struct StreamingZipWriter<W: Write> {
    out: CountingWriter<W>,
    entries: Vec<CentralEntry>,
}

impl<W: Write> StreamingZipWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            out: CountingWriter::new(inner),
            entries: Vec::new(),
        }
    }

    pub fn add_directory(&mut self, rel_path: &str, dos_time: u16, dos_date: u16) -> io::Result<()> {
        let mut name = rel_path.replace('\\', "/");
        if !name.ends_with('/') {
            name.push('/');
        }
        let name_bytes = name.into_bytes();
        let offset = self.out.written;
        let flags = FLAG_UTF8;

        write_local_header(&mut self.out, &name_bytes, METHOD_STORE, flags, dos_time, dos_date, false)?;

        self.entries.push(CentralEntry {
            name: name_bytes,
            method: METHOD_STORE,
            flags,
            dos_time,
            dos_date,
            crc32: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            local_header_offset: offset,
            is_dir: true,
        });
        Ok(())
    }

    pub fn add_file<R: Read>(
        &mut self,
        rel_path: &str,
        reader: &mut R,
        expected_size: u64,
        dos_time: u16,
        dos_date: u16,
    ) -> io::Result<()> {
        let name_bytes = rel_path.replace('\\', "/").into_bytes();
        let offset = self.out.written;
        let use_zip64_dd = expected_size >= ZIP64_LOCAL_THRESHOLD;
        let method = if should_store_uncompressed(rel_path) {
            METHOD_STORE
        } else {
            METHOD_DEFLATE
        };
        let flags = FLAG_UTF8 | FLAG_DATA_DESCRIPTOR;

        write_local_header(
            &mut self.out,
            &name_bytes,
            method,
            flags,
            dos_time,
            dos_date,
            use_zip64_dd,
        )?;

        let data_start = self.out.written;
        let mut crc = Crc::new();
        let mut uncompressed_size: u64 = 0;
        let mut buf = [0u8; 64 * 1024];

        if method == METHOD_STORE {
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                uncompressed_size += n as u64;
                self.out.write_all(&buf[..n])?;
            }
        } else {
            let mut encoder = DeflateEncoder::new(&mut self.out, Compression::fast());
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                uncompressed_size += n as u64;
                encoder.write_all(&buf[..n])?;
            }
            encoder.finish()?;
        }

        let compressed_size = self.out.written.saturating_sub(data_start);
        let crc32 = crc.sum();

        // Data Descriptor immediately following the file data
        self.out.write_all(&DATA_DESCRIPTOR_SIG.to_le_bytes())?;
        self.out.write_all(&crc32.to_le_bytes())?;
        if use_zip64_dd {
            self.out.write_all(&compressed_size.to_le_bytes())?;
            self.out.write_all(&uncompressed_size.to_le_bytes())?;
        } else {
            self.out.write_all(&(compressed_size as u32).to_le_bytes())?;
            self.out.write_all(&(uncompressed_size as u32).to_le_bytes())?;
        }

        self.entries.push(CentralEntry {
            name: name_bytes,
            method,
            flags,
            dos_time,
            dos_date,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset: offset,
            is_dir: false,
        });
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        let cd_offset = self.out.written;

        for e in &self.entries {
            let need_u = e.uncompressed_size >= u32::MAX as u64;
            let need_c = e.compressed_size >= u32::MAX as u64;
            let need_o = e.local_header_offset >= u32::MAX as u64;
            let need_z64 = need_u || need_c || need_o;

            let mut extra = Vec::new();
            if need_z64 {
                let mut payload = Vec::new();
                if need_u {
                    payload.extend_from_slice(&e.uncompressed_size.to_le_bytes());
                }
                if need_c {
                    payload.extend_from_slice(&e.compressed_size.to_le_bytes());
                }
                if need_o {
                    payload.extend_from_slice(&e.local_header_offset.to_le_bytes());
                }
                extra.extend_from_slice(&0x0001u16.to_le_bytes());
                extra.extend_from_slice(&(payload.len() as u16).to_le_bytes());
                extra.extend_from_slice(&payload);
            }

            let ver_needed: u16 = if need_z64 { 45 } else { 20 };
            let ver_made: u16 = (3u16 << 8) | ver_needed; // Unix + version
            let ext_attr: u32 = if e.is_dir {
                (0o040755u32 << 16) | 0x10
            } else {
                0o100644u32 << 16
            };

            let comp32 = if need_c { u32::MAX } else { e.compressed_size as u32 };
            let uncomp32 = if need_u { u32::MAX } else { e.uncompressed_size as u32 };
            let off32 = if need_o { u32::MAX } else { e.local_header_offset as u32 };

            self.out.write_all(&CENTRAL_DIR_HEADER_SIG.to_le_bytes())?;
            self.out.write_all(&ver_made.to_le_bytes())?;
            self.out.write_all(&ver_needed.to_le_bytes())?;
            self.out.write_all(&e.flags.to_le_bytes())?;
            self.out.write_all(&e.method.to_le_bytes())?;
            self.out.write_all(&e.dos_time.to_le_bytes())?;
            self.out.write_all(&e.dos_date.to_le_bytes())?;
            self.out.write_all(&e.crc32.to_le_bytes())?;
            self.out.write_all(&comp32.to_le_bytes())?;
            self.out.write_all(&uncomp32.to_le_bytes())?;
            self.out.write_all(&(e.name.len() as u16).to_le_bytes())?;
            self.out.write_all(&(extra.len() as u16).to_le_bytes())?;
            self.out.write_all(&0u16.to_le_bytes())?; // comment len
            self.out.write_all(&0u16.to_le_bytes())?; // disk number
            self.out.write_all(&0u16.to_le_bytes())?; // internal attrs
            self.out.write_all(&ext_attr.to_le_bytes())?;
            self.out.write_all(&off32.to_le_bytes())?;
            self.out.write_all(&e.name)?;
            self.out.write_all(&extra)?;
        }

        let cd_size = self.out.written.saturating_sub(cd_offset);
        let count = self.entries.len() as u64;
        let need_z64_eocd =
            count >= u16::MAX as u64 || cd_size >= u32::MAX as u64 || cd_offset >= u32::MAX as u64;

        if need_z64_eocd {
            let z64_eocd_offset = self.out.written;
            // ZIP64 End of Central Directory Record (56 bytes total -> size_of_record = 44)
            self.out.write_all(&ZIP64_EOCD_SIG.to_le_bytes())?;
            self.out.write_all(&44u64.to_le_bytes())?;
            self.out.write_all(&((3u16 << 8) | 45u16).to_le_bytes())?;
            self.out.write_all(&45u16.to_le_bytes())?;
            self.out.write_all(&0u32.to_le_bytes())?;
            self.out.write_all(&0u32.to_le_bytes())?;
            self.out.write_all(&count.to_le_bytes())?;
            self.out.write_all(&count.to_le_bytes())?;
            self.out.write_all(&cd_size.to_le_bytes())?;
            self.out.write_all(&cd_offset.to_le_bytes())?;

            // ZIP64 End of Central Directory Locator (20 bytes)
            self.out.write_all(&ZIP64_EOCD_LOCATOR_SIG.to_le_bytes())?;
            self.out.write_all(&0u32.to_le_bytes())?;
            self.out.write_all(&z64_eocd_offset.to_le_bytes())?;
            self.out.write_all(&1u32.to_le_bytes())?;
        }

        let count16 = count.min(u16::MAX as u64) as u16;
        let cd_size32 = cd_size.min(u32::MAX as u64) as u32;
        let cd_offset32 = cd_offset.min(u32::MAX as u64) as u32;

        // Standard End of Central Directory Record (22 bytes)
        self.out.write_all(&EOCD_SIG.to_le_bytes())?;
        self.out.write_all(&0u16.to_le_bytes())?;
        self.out.write_all(&0u16.to_le_bytes())?;
        self.out.write_all(&count16.to_le_bytes())?;
        self.out.write_all(&count16.to_le_bytes())?;
        self.out.write_all(&cd_size32.to_le_bytes())?;
        self.out.write_all(&cd_offset32.to_le_bytes())?;
        self.out.write_all(&0u16.to_le_bytes())?;

        self.out.flush()?;
        Ok(self.out.inner)
    }
}

fn write_local_header<W: Write>(
    out: &mut W,
    name: &[u8],
    method: u16,
    flags: u16,
    dos_time: u16,
    dos_date: u16,
    zip64_dd: bool,
) -> io::Result<()> {
    let ver_needed: u16 = if zip64_dd { 45 } else { 20 };
    let mut extra = Vec::new();
    if zip64_dd {
        // ZIP64 extended information extra field (0x0001) with zero placeholders for streaming DD
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&0u64.to_le_bytes());
        extra.extend_from_slice(&0u64.to_le_bytes());
    }

    out.write_all(&LOCAL_FILE_HEADER_SIG.to_le_bytes())?;
    out.write_all(&ver_needed.to_le_bytes())?;
    out.write_all(&flags.to_le_bytes())?;
    out.write_all(&method.to_le_bytes())?;
    out.write_all(&dos_time.to_le_bytes())?;
    out.write_all(&dos_date.to_le_bytes())?;
    out.write_all(&0u32.to_le_bytes())?; // crc32 (in data descriptor)
    out.write_all(&0u32.to_le_bytes())?; // comp size (in data descriptor)
    out.write_all(&0u32.to_le_bytes())?; // uncomp size (in data descriptor)
    out.write_all(&(name.len() as u16).to_le_bytes())?;
    out.write_all(&(extra.len() as u16).to_le_bytes())?;
    out.write_all(name)?;
    out.write_all(&extra)?;
    Ok(())
}

/// Skip pointless recompression on already-compressed game assets (massive speed boost for Palworld .pak / MC .jar).
fn should_store_uncompressed(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let exts = [
        ".pak", ".zip", ".gz", ".tgz", ".7z", ".rar", ".xz", ".bz2", ".zst", ".jar", ".png",
        ".jpg", ".jpeg", ".webp", ".ogg", ".mp3", ".mp4", ".webm", ".mca",
    ];
    exts.iter().any(|e| lower.ends_with(e))
}

/// Converts local date/time into MS-DOS time/date fields for ZIP headers.
pub fn to_dos_datetime(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> (u16, u16) {
    let y = (year.clamp(1980, 2107) - 1980) as u16;
    let m = (month.clamp(1, 12)) as u16;
    let d = (day.clamp(1, 31)) as u16;
    let h = (hour.min(23)) as u16;
    let min = (minute.min(59)) as u16;
    let dos_date = (y << 9) | (m << 5) | d;
    let dos_time = (h << 11) | (min << 5);
    (dos_time, dos_date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_streaming_zip_roundtrip_with_zip_archive() {
        let mut buf = Vec::new();
        {
            let mut zw = StreamingZipWriter::new(&mut buf);
            let (t, d) = to_dos_datetime(2026, 12, 23, 11, 20);
            zw.add_directory("Welt_Ümlaut", t, d).unwrap();
            let mut text_data = Cursor::new(b"motd=Hallo Welt!\nmax-players=20\n".to_vec());
            zw.add_file("Welt_Ümlaut/server.properties", &mut text_data, 32, t, d)
                .unwrap();
            let mut pak_data = Cursor::new(vec![0xAAu8; 4096]);
            zw.add_file("Welt_Ümlaut/assets.pak", &mut pak_data, 4096, t, d)
                .unwrap();
            zw.finish().unwrap();
        }

        let mut archive = zip::ZipArchive::new(Cursor::new(buf)).unwrap();
        assert_eq!(archive.len(), 3);

        {
            let f0 = archive.by_name("Welt_Ümlaut/").unwrap();
            assert!(f0.is_dir());
        }
        {
            let mut f1 = archive.by_name("Welt_Ümlaut/server.properties").unwrap();
            let mut content = String::new();
            f1.read_to_string(&mut content).unwrap();
            assert_eq!(content, "motd=Hallo Welt!\nmax-players=20\n");
        }
        {
            let mut f2 = archive.by_name("Welt_Ümlaut/assets.pak").unwrap();
            let mut raw = Vec::new();
            f2.read_to_end(&mut raw).unwrap();
            assert_eq!(raw, vec![0xAAu8; 4096]);
        }
    }
}
