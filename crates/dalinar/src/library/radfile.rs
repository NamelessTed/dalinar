//! `.rad` container header reader: the fixed header of a Radiance container.
//!
//! Spec: `abi/rad_format.h` in <https://codeberg.org/StillDeadcode/radiance>
//! ("the .rad container", spec.md §4.2). Little-endian only, one format
//! version (2). The header starts with the magic bytes `RAD1` (`RAD_MAGIC`,
//! line 28), a u32 version (`RAD_FORMAT_VER`, line 29), a u64 file size,
//! then interned-string offsets: `arch_id` at byte 16 (line 43) — the
//! architecture plugin id the container was converted for, what `rad-info`
//! prints as `architecture` (docs/TOOLS.md, the sample line
//! `architecture  qwen4exp`) — and the string blob's `str_off`/`str_bytes`
//! at bytes 56/64. Only `arch_id` is read here: Dalinar needs the
//! architecture for Model Family identity (41, 49) and nothing else from
//! the container.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// The little-endian header prefix to read, through `str_bytes` (byte 64 + 8).
const HEADER_PREFIX: usize = 72;
/// Architecture plugin ids are short (`qwen4exp`, `spark25`, ...); an
/// `arch_id` string not NUL-terminated within this cap is refused as
/// unreadable.
const MAX_ARCH_BYTES: usize = 256;
/// A real container's string blob sits right after the header, so a genuine
/// `str_off + arch_id` is small (radfile.cpp writes the blob first);
/// anything further is refused as unreadable rather than read.
const MAX_STR_LOOKAHEAD: u64 = 1 << 20;

/// The container's architecture id — its header's `arch_id` string — as
/// `rad-info` would print it. `None` when the file is not a RAD2 container
/// or its `arch_id` string is missing, out of bounds, not UTF-8, or not
/// terminated within [`MAX_ARCH_BYTES`].
pub fn read_architecture(path: &Path) -> Option<String> {
    let head = read_prefix(path, HEADER_PREFIX);
    if head.len() < HEADER_PREFIX || !head.starts_with(b"RAD1") {
        return None;
    }
    if le_u32(&head[4..8]) != 2 {
        return None; // the one format version; radfile.cpp refuses others.
    }
    let arch_id = le_u64(&head[16..24]);
    let str_off = le_u64(&head[56..64]);
    let str_bytes = le_u64(&head[64..72]);
    if arch_id >= str_bytes {
        return None; // radfile.cpp's `str_ok(hdr_->arch_id)` at open.
    }
    let start = str_off + arch_id;
    if start > MAX_STR_LOOKAHEAD {
        return None;
    }
    let raw = read_prefix(path, start as usize + MAX_ARCH_BYTES + 1);
    if raw.len() <= start as usize {
        return None; // the file ends before the string does.
    }
    let s = &raw[start as usize..];
    let nul = s.iter().position(|b| *b == 0);
    let end = nul.unwrap_or(0);
    if end == 0 {
        return None; // absent, offset 0 (the empty string), or unterminated.
    }
    String::from_utf8(s[..end].to_vec()).ok()
}

/// At most `count` bytes of the file from its start; short on EOF, empty
/// on I/O error.
fn read_prefix(path: &Path, count: usize) -> Vec<u8> {
    let mut r = match File::open(path) {
        Err(_) => {
            return Vec::new();
        }
        Ok(f) => BufReader::with_capacity(64 * 1024, f),
    };
    let mut out: Vec<u8> = Vec::new();
    while out.len() < count {
        let remaining = count - out.len();
        let want = if remaining < 64 * 1024 {
            remaining
        } else {
            64 * 1024
        };
        let mut buf = vec![0u8; want];
        match r.read(&mut buf) {
            Err(_) => {
                return out;
            }
            Ok(0) => {
                return out;
            }
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
    out
}

fn le_u32(b: &[u8]) -> u32 {
    ((b[3] as u32) << 24) | ((b[2] as u32) << 16) | ((b[1] as u32) << 8) | (b[0] as u32)
}

fn le_u64(b: &[u8]) -> u64 {
    ((le_u32(&b[4..8]) as u64) << 32) | (le_u32(&b[..4]) as u64)
}
