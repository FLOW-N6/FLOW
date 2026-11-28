//! Read SQLite WAL: header, frames and commits with a verified checksum chain (like SQLite itself).

/// WAL checksum (SQLite `walChecksumBytes`); `data.len()` must be a multiple of 8.
pub fn checksum(big_endian: bool, data: &[u8], s: (u32, u32)) -> (u32, u32) {
    let (mut s0, mut s1) = s;
    for w in data.as_chunks::<8>().0 {
        let rd = |b: &[u8]| {
            let a = [b[0], b[1], b[2], b[3]];
            if big_endian {
                u32::from_be_bytes(a)
            } else {
                u32::from_le_bytes(a)
            }
        };
        s0 = s0.wrapping_add(rd(&w[..4])).wrapping_add(s1);
        s1 = s1.wrapping_add(rd(&w[4..])).wrapping_add(s0);
    }
    (s0, s1)
}

pub const HEADER: usize = 32;
pub const FRAME_HEADER: usize = 24;

/// A valid frame: page number, position of the page in the WAL, and after a commit the DB size in pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub pgno: u32,
    pub offset: usize,
    pub commit_pages: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wal {
    pub page_size: usize,
    pub frames: Vec<Frame>,
}

/// Reads the valid frames (same salt, checksum chain intact) up to the first invalid one.
pub fn parse(w: &[u8]) -> Option<Wal> {
    if w.len() < HEADER {
        return None;
    }
    let be32 = |o: usize| u32::from_be_bytes([w[o], w[o + 1], w[o + 2], w[o + 3]]);
    let magic = be32(0);
    if magic & 0xFFFF_FFFE != 0x377f_0682 {
        return None;
    }
    let big = magic & 1 == 1;
    let page_size = match be32(8) {
        1 => 65_536,
        n if (512..=65_536).contains(&n) && n.is_power_of_two() => n as usize,
        _ => return None,
    };
    let mut s = checksum(big, &w[..24], (0, 0));
    if s != (be32(24), be32(28)) {
        return None;
    }
    let mut frames = Vec::new();
    let mut off = HEADER;
    while off + FRAME_HEADER + page_size <= w.len() {
        if w[off + 8..off + 16] != w[16..24] {
            break;
        }
        let c = checksum(big, &w[off..off + 8], s);
        let c = checksum(
            big,
            &w[off + FRAME_HEADER..off + FRAME_HEADER + page_size],
            c,
        );
        if c != (be32(off + 16), be32(off + 20)) {
            break;
        }
        s = c;
        frames.push(Frame {
            pgno: be32(off),
            offset: off + FRAME_HEADER,
            commit_pages: be32(off + 4),
        });
        off += FRAME_HEADER + page_size;
    }
    Some(Wal { page_size, frames })
}
