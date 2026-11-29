use crate::{Error, PageId};
#[must_use]
pub fn crc32c(bytes: &[u8]) -> u32 {
    crc32c::crc32c(bytes)
}
pub const CHECKSUM_OFFSET: usize = 0;
pub const COVERED_FROM: usize = 4;
#[must_use]
pub fn crc32c_append(crc: u32, bytes: &[u8]) -> u32 {
    #[cfg(target_arch = "wasm32")]
    {
        crc32c_lanes(crc, bytes)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crc32c::crc32c_append(crc, bytes)
    }
}
const POLY: u32 = 0x82F6_3B78;
const LANE: usize = 256;
const LANES: usize = 4;
const SLICE: [[u32; 256]; 8] = {
    let mut t = [[0_u32; 256]; 8];
    let mut b = 0;
    while b < 256 {
        let mut r = b as u32;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 1 == 1 { (r >> 1) ^ POLY } else { r >> 1 };
            bit += 1;
        }
        t[0][b] = r;
        b += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut b = 0;
        while b < 256 {
            let prev = t[k - 1][b];
            t[k][b] = (prev >> 8) ^ t[0][(prev & 0xFF) as usize];
            b += 1;
        }
        k += 1;
    }
    t
};
const SHIFT: [[u32; 256]; 4] = {
    let mut s = [[0_u32; 256]; 4];
    let mut k = 0;
    while k < 4 {
        let mut b = 0;
        while b < 256 {
            let mut r = (b as u32) << (8 * k);
            let mut n = 0;
            while n < LANE {
                r = (r >> 8) ^ SLICE[0][(r & 0xFF) as usize];
                n += 1;
            }
            s[k][b] = r;
            b += 1;
        }
        k += 1;
    }
    s
};
#[inline]
fn step(r: u32, word: u64) -> u32 {
    let x = u64::from(r) ^ word;
    let byte = |n: u32| ((x >> (8 * n)) & 0xFF) as usize;
    SLICE[7][byte(0)]
        ^ SLICE[6][byte(1)]
        ^ SLICE[5][byte(2)]
        ^ SLICE[4][byte(3)]
        ^ SLICE[3][byte(4)]
        ^ SLICE[2][byte(5)]
        ^ SLICE[1][byte(6)]
        ^ SLICE[0][byte(7)]
}
#[inline]
fn shift(r: u32) -> u32 {
    SHIFT[0][(r & 0xFF) as usize]
        ^ SHIFT[1][((r >> 8) & 0xFF) as usize]
        ^ SHIFT[2][((r >> 16) & 0xFF) as usize]
        ^ SHIFT[3][(r >> 24) as usize]
}
#[must_use]
pub fn crc32c_lanes(crc: u32, bytes: &[u8]) -> u32 {
    const BLOCK: usize = LANES * LANE;
    let whole = bytes.len() - bytes.len() % BLOCK;
    let word = |chunk: &[u8], at: usize| {
        let mut b = [0_u8; 8];
        b.copy_from_slice(&chunk[at..at + 8]);
        u64::from_le_bytes(b)
    };
    let mut reg = !crc;
    let (blocks, _) = bytes[..whole].as_chunks::<BLOCK>();
    for block in blocks {
        let (l0, rest) = block.split_at(LANE);
        let (l1, rest) = rest.split_at(LANE);
        let (l2, l3) = rest.split_at(LANE);
        let (mut acc0, mut acc1, mut acc2, mut acc3) = (0_u32, 0_u32, 0_u32, 0_u32);
        let mut at = 0;
        while at < LANE {
            acc0 = step(acc0, word(l0, at));
            acc1 = step(acc1, word(l1, at));
            acc2 = step(acc2, word(l2, at));
            acc3 = step(acc3, word(l3, at));
            at += 8;
        }
        reg = shift(shift(shift(shift(reg) ^ acc0) ^ acc1) ^ acc2) ^ acc3;
    }
    crc32c::crc32c_append(!reg, &bytes[whole..])
}
#[must_use]
pub fn of_page(page: &[u8], pid: PageId) -> u32 {
    assert!(page.len() > COVERED_FROM, "a page is longer than its checksum field");
    crc32c_append(crc32c(&pid.get().to_le_bytes()), &page[COVERED_FROM..])
}
pub fn stamp(page: &mut [u8], pid: PageId) {
    let sum = of_page(page, pid);
    page[CHECKSUM_OFFSET..COVERED_FROM].copy_from_slice(&sum.to_le_bytes());
}
#[must_use]
pub fn stored(page: &[u8]) -> u32 {
    assert!(page.len() >= COVERED_FROM, "a page is longer than its checksum field");
    u32::from_le_bytes([page[0], page[1], page[2], page[3]])
}
pub fn verify(page: &[u8], pid: PageId) -> Result<(), Error> {
    let stored = stored(page);
    let computed = of_page(page, pid);
    if stored == computed {
        Ok(())
    } else if page.iter().all(|&b| b == 0) {
        Err(Error::PageUnwritten { pid })
    } else {
        Err(Error::PageCorrupt { pid, stored, computed })
    }
}
