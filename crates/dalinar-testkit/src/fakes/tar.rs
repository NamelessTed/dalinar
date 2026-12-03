//! A tiny release archive for tests that install tarball Builds (29): the
//! files upstream ships in a GitHub release asset, gzipped the same way.

use std::cmp::min;
use std::io;
use std::io::{Read, Write};

use libflate::gzip;
use tar::{Builder, Header};

struct BytesReader {
    bytes: Vec<u8>,
    pos: usize,
}

impl BytesReader {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, pos: 0 }
    }
}

impl Read for BytesReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let take = min(buf.len(), self.bytes.len() - self.pos);
        buf[..take].copy_from_slice(&self.bytes[self.pos..self.pos + take]);
        self.pos += take;
        Ok(take)
    }
}

/// Pack `files` (`[(name, bytes)]`, `/` for nested directories) into a
/// `.tar.gz`. Every entry is a plain file, mode 0755, owned by root —
/// upstream's release archives are flat directories of binaries and
/// libraries, and Dalinar must not care about anything else.
pub fn tar_gz(files: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    let mut out = Builder::new(Vec::new());
    for (name, body) in files {
        let mut header = Header::new_gnu();
        header.set_path(&name).unwrap();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        out.append_data(&mut header, &name, BytesReader::new(body))
            .unwrap();
    }
    let plain = out.into_inner().unwrap();
    let mut encoder = gzip::Encoder::new(Vec::new()).unwrap();
    encoder.write_all(&plain).unwrap();
    encoder.finish().into_result().unwrap()
}
