// Copyright 2011 The Go Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license in flate/LICENSE.
// Ported from Go 1.27.4 archive/zip/writer.go.

use std::io::{self, Write};

use flate2::Crc;

use super::flate::deflate;

const LOCAL_FILE: u32 = 0x0403_4b50;
const CENTRAL_FILE: u32 = 0x0201_4b50;
const CENTRAL_END: u32 = 0x0605_4b50;
const ZIP64_END: u32 = 0x0606_4b50;
const ZIP64_LOCATOR: u32 = 0x0706_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const ZIP64_EXTRA: u16 = 1;
const VERSION: u16 = 20;
const ZIP64_VERSION: u16 = 45;
const ZIP32_MAX: u64 = u32::MAX as u64;
const DEFLATE_METHOD: u16 = 8;
const DESCRIPTOR_FLAG: u16 = 1 << 3;
const UTF8_FLAG: u16 = 1 << 11;

/// The regular-file subset of archive/zip's Create and Close.
pub(super) struct ZipWriter<W> {
    writer: W,
    offset: u64,
    entries: Vec<Entry>,
}

impl<W: Write> ZipWriter<W> {
    pub(super) fn new(writer: W) -> Self {
        Self {
            writer,
            offset: 0,
            entries: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, name: &str, contents: &[u8]) -> io::Result<()> {
        let name_len = u16::try_from(name.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "zip: FileHeader.Name too long")
        })?;
        let mut flags = DESCRIPTOR_FLAG;
        // Go's compatible range omits backslash and tilde for Shift-JIS and EUC-KR.
        if name
            .bytes()
            .any(|b| !(0x20..=0x7d).contains(&b) || b == b'\\')
        {
            flags |= UTF8_FLAG;
        }

        let mut local = Record::<30>::new();
        local.u32(LOCAL_FILE);
        local.u16(VERSION);
        local.u16(flags);
        local.u16(DEFLATE_METHOD);
        local.zeros(16); // time, date, CRC-32, compressed size, uncompressed size
        local.u16(name_len);
        local.u16(0); // extra length
        self.writer.write_all(local.bytes())?;
        self.writer.write_all(name.as_bytes())?;

        let compressed = deflate(contents);
        let compressed_size = compressed.len() as u64;
        let size = contents.len() as u64;
        let mut crc = Crc::new();
        crc.update(contents);
        let checksum = crc.sum();

        let mut descriptor = Record::<24>::new();
        descriptor.u32(DESCRIPTOR);
        descriptor.u32(checksum);
        // Go uses 64-bit descriptor sizes only when either size overflows u32.
        if compressed_size > ZIP32_MAX || size > ZIP32_MAX {
            descriptor.u64(compressed_size);
            descriptor.u64(size);
        } else {
            descriptor.u32(u32::try_from(compressed_size).unwrap_or(u32::MAX));
            descriptor.u32(u32::try_from(size).unwrap_or(u32::MAX));
        }
        self.writer.write_all(&compressed)?;
        self.writer.write_all(descriptor.bytes())?;

        self.entries.push(Entry {
            name: name.to_owned(),
            flags,
            offset: self.offset,
            checksum,
            compressed_size,
            size,
        });
        self.offset += 30 + u64::from(name_len) + compressed_size + descriptor.len as u64;
        Ok(())
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
        let start = self.offset;
        let mut size = 0;
        let mut used_zip64 = false;
        for entry in &self.entries {
            let (len, zip64) = entry.write_central(&mut self.writer)?;
            size += len;
            used_zip64 |= zip64;
        }

        let records = self.entries.len() as u64;
        if used_zip64 || records >= u64::from(u16::MAX) || size >= ZIP32_MAX || start >= ZIP32_MAX {
            let mut end = Record::<76>::new();
            end.u32(ZIP64_END);
            end.u64(44); // record length excluding the signature and length fields
            end.u16(ZIP64_VERSION);
            end.u16(ZIP64_VERSION);
            end.zeros(8); // disk numbers
            end.u64(records);
            end.u64(records);
            end.u64(size);
            end.u64(start);

            end.u32(ZIP64_LOCATOR);
            end.u32(0); // disk with the Zip64 end record
            end.u64(start + size);
            end.u32(1); // total disks
            self.writer.write_all(end.bytes())?;
        }

        let mut end = Record::<22>::new();
        end.u32(CENTRAL_END);
        end.zeros(4); // disk numbers
        let records = u16::try_from(records.min(u64::from(u16::MAX))).unwrap_or(u16::MAX);
        end.u16(records);
        end.u16(records);
        end.u32(size.min(ZIP32_MAX) as u32);
        end.u32(start.min(ZIP32_MAX) as u32);
        end.u16(0); // comment length
        self.writer.write_all(end.bytes())
    }
}

struct Entry {
    name: String,
    flags: u16,
    offset: u64,
    checksum: u32,
    compressed_size: u64,
    size: u64,
}

impl Entry {
    fn write_central(&self, writer: &mut impl Write) -> io::Result<(u64, bool)> {
        // Go includes only fields that reach or exceed the 32-bit sentinel.
        let values = [self.size, self.compressed_size, self.offset];
        let large = values.into_iter().filter(|&n| n >= ZIP32_MAX);
        let large_count = large.clone().count();
        let zip64 = large_count != 0;
        let mut extra = Record::<28>::new();
        if zip64 {
            extra.u16(ZIP64_EXTRA);
            extra.u16(u16::try_from((8 * large_count)).unwrap_or(u16::MAX));
            for size in large {
                extra.u64(size);
            }
        }

        let mut central = Record::<46>::new();
        central.u32(CENTRAL_FILE);
        central.u16(VERSION); // creator version (FAT)
        central.u16(if zip64 { ZIP64_VERSION } else { VERSION });
        central.u16(self.flags);
        central.u16(DEFLATE_METHOD);
        central.zeros(4); // time and date
        central.u32(self.checksum);
        central.u32(self.compressed_size.min(ZIP32_MAX) as u32);
        central.u32(self.size.min(ZIP32_MAX) as u32);
        central.u16(u16::try_from(self.name.len()).unwrap_or(u16::MAX));
        central.u16(u16::try_from(extra.len).unwrap_or(u16::MAX));
        central.zeros(10); // comment length, disk number, internal and external attributes
        central.u32(self.offset.min(ZIP32_MAX) as u32);
        writer.write_all(central.bytes())?;
        writer.write_all(self.name.as_bytes())?;
        writer.write_all(extra.bytes())?;
        Ok(((46 + self.name.len() + extra.len) as u64, zip64))
    }
}

struct Record<const N: usize> {
    buffer: [u8; N],
    len: usize,
}

impl<const N: usize> Record<N> {
    fn new() -> Self {
        Self {
            buffer: [0; N],
            len: 0,
        }
    }

    fn bytes(&self) -> &[u8] {
        &self.buffer[..self.len]
    }

    fn zeros(&mut self, count: usize) {
        self.len += count;
    }

    fn u16(&mut self, value: u16) {
        self.extend(value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.extend(value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.extend(value.to_le_bytes());
    }

    fn extend<const M: usize>(&mut self, bytes: [u8; M]) {
        self.buffer[self.len..self.len + M].copy_from_slice(&bytes);
        self.len += M;
    }
}
