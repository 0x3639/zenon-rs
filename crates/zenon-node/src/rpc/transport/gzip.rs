//! RFC 1952 gzip encoder for `Accept-Encoding: gzip` HTTP responses: one RFC 1951
//! fixed-Huffman deflate block over greedy hash-chain LZ77 matches, CRC-32 and ISIZE trailer.
//!
//! The match-finder's memory is constant (`HASH_SIZE + WINDOW_SIZE` `u32` slots, 256 KiB)
//! whatever the response size, so concurrent gzip responses cost O(1) extra memory each.

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// IEEE CRC-32 (gzip trailer).
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// `(length base, extra bits)` for length codes 257..=285.
const LEN_BASE: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// `(distance base, extra bits)` for distance codes 0..=29.
const DIST_BASE: [(u16, u8); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    nbits: u32,
}

impl BitWriter {
    fn bits(&mut self, value: u32, n: u32) {
        self.acc |= u64::from(value) << self.nbits;
        self.nbits += n;
        while self.nbits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.nbits -= 8;
        }
    }

    /// Writes a Huffman code MSB-first.
    fn code(&mut self, code: u32, len: u32) {
        let rev = code.reverse_bits() >> (32 - len);
        self.bits(rev, len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.nbits > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

fn write_litlen(w: &mut BitWriter, sym: u32) {
    match sym {
        0..=143 => w.code(0x30 + sym, 8),
        144..=255 => w.code(0x190 + sym - 144, 9),
        256..=279 => w.code(sym - 256, 7),
        _ => w.code(0xC0 + sym - 280, 8),
    }
}

fn write_match(w: &mut BitWriter, len: usize, dist: usize) {
    let li = LEN_BASE
        .iter()
        .rposition(|&(base, _)| usize::from(base) <= len)
        .unwrap_or(0);
    let (lbase, lextra) = LEN_BASE[li];
    write_litlen(w, 257 + li as u32);
    if lextra > 0 {
        w.bits((len - usize::from(lbase)) as u32, u32::from(lextra));
    }
    let di = DIST_BASE
        .iter()
        .rposition(|&(base, _)| usize::from(base) <= dist)
        .unwrap_or(0);
    let (dbase, dextra) = DIST_BASE[di];
    w.code(di as u32, 5);
    if dextra > 0 {
        w.bits((dist - usize::from(dbase)) as u32, u32::from(dextra));
    }
}

/// RFC 1951 maximum back-reference distance (the deflate sliding window).
const WINDOW_SIZE: usize = 32_768;
const WINDOW_MASK: usize = WINDOW_SIZE - 1;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MAX_CHAIN: usize = 32;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
/// Empty slot. Positions `>= NIL` are never inserted, so inputs past 4 GiB stay correct (their
/// tail is emitted as literals) without widening the tables.
const NIL: u32 = u32::MAX;

fn hash3(d: &[u8], i: usize) -> usize {
    let v = u32::from(d[i]) | (u32::from(d[i + 1]) << 8) | (u32::from(d[i + 2]) << 16);
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// LZ77 hash chains whose memory is fixed by the deflate window, independent of input length:
/// `head` maps a 3-byte hash to its latest position and `prev` is a ring indexed by
/// `pos & WINDOW_MASK` linking each position to the previous one with the same hash.
///
/// A `prev` slot is overwritten when the position `WINDOW_SIZE` later is inserted, so a chain is
/// only followed while the candidate is within `WINDOW_SIZE` of the current position (its slot
/// is then still its own) and strictly decreasing (so a stale or wrapped link can never loop).
struct HashChains {
    head: Vec<u32>,
    prev: Vec<u32>,
}

impl HashChains {
    fn new() -> Self {
        Self {
            head: vec![NIL; HASH_SIZE],
            prev: vec![NIL; WINDOW_SIZE],
        }
    }

    fn insert(&mut self, data: &[u8], pos: usize) {
        if pos + MIN_MATCH <= data.len() && pos < NIL as usize {
            let h = hash3(data, pos);
            self.prev[pos & WINDOW_MASK] = self.head[h];
            self.head[h] = pos as u32;
        }
    }

    /// Longest match `(len, dist)` for `data[i..]` within the window (`len == 0` when none).
    fn longest_match(&self, data: &[u8], i: usize) -> (usize, usize) {
        let (mut best_len, mut best_dist) = (0, 0);
        if i + MIN_MATCH > data.len() {
            return (best_len, best_dist);
        }
        let max_len = (data.len() - i).min(MAX_MATCH);
        let mut cand = self.head[hash3(data, i)];
        let mut chain = 0;
        while cand != NIL && chain < MAX_CHAIN {
            let pos = cand as usize;
            if pos >= i || i - pos > WINDOW_SIZE {
                break;
            }
            let mut l = 0;
            while l < max_len && data[pos + l] == data[i + l] {
                l += 1;
            }
            if l > best_len {
                best_len = l;
                best_dist = i - pos;
                if l == max_len {
                    break;
                }
            }
            let next = self.prev[pos & WINDOW_MASK];
            if next == NIL || next >= cand {
                break;
            }
            cand = next;
            chain += 1;
        }
        (best_len, best_dist)
    }
}

/// Compresses `data` into a raw RFC 1951 deflate stream (single fixed-Huffman block).
#[must_use]
pub fn deflate(data: &[u8]) -> Vec<u8> {
    deflate_with(data, &mut HashChains::new())
}

fn deflate_with(data: &[u8], chains: &mut HashChains) -> Vec<u8> {
    let mut w = BitWriter {
        out: Vec::with_capacity(data.len() / 2 + 16),
        acc: 0,
        nbits: 0,
    };
    w.bits(1, 1); // BFINAL
    w.bits(1, 2); // BTYPE = 01 (fixed Huffman)

    let mut i = 0;
    while i < data.len() {
        let (len, dist) = chains.longest_match(data, i);
        if len >= MIN_MATCH {
            write_match(&mut w, len, dist);
            for p in i..i + len {
                chains.insert(data, p);
            }
            i += len;
        } else {
            write_litlen(&mut w, u32::from(data[i]));
            chains.insert(data, i);
            i += 1;
        }
    }
    write_litlen(&mut w, 256);
    w.finish()
}

/// Wraps `data` in a gzip member (`MTIME = 0`, `XFL = 0`, `OS = 255`, like Go `gzip.Writer`).
#[must_use]
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff];
    out.extend_from_slice(&deflate(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// Minimal RFC 1951/1952 decoder (stored, fixed and dynamic blocks) used to verify gzip
/// responses in tests.
#[cfg(test)]
pub(crate) fn gunzip(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() < 18 || input[0] != 0x1f || input[1] != 0x8b || input[2] != 8 {
        return Err("not a gzip stream".into());
    }
    let flags = input[3];
    let mut pos = 10;
    if flags & 0x04 != 0 {
        let xlen = usize::from(u16::from_le_bytes([input[pos], input[pos + 1]]));
        pos += 2 + xlen;
    }
    for bit in [0x08u8, 0x10] {
        if flags & bit != 0 {
            while input[pos] != 0 {
                pos += 1;
            }
            pos += 1;
        }
    }
    if flags & 0x02 != 0 {
        pos += 2;
    }
    let (out, used) = inflate::inflate(&input[pos..])?;
    let trailer = &input[pos + used..];
    if trailer.len() < 8 {
        return Err("truncated gzip trailer".into());
    }
    let crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    if crc != crc32(&out) || size != out.len() as u32 {
        return Err("gzip checksum mismatch".into());
    }
    Ok(out)
}

#[cfg(test)]
mod inflate {
    use super::{DIST_BASE, LEN_BASE};

    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
        bit: u32,
    }

    impl Bits<'_> {
        fn bit(&mut self) -> Result<u32, String> {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or("unexpected end of deflate stream")?;
            let v = u32::from((byte >> self.bit) & 1);
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
            Ok(v)
        }

        fn bits(&mut self, n: u32) -> Result<u32, String> {
            let mut v = 0;
            for i in 0..n {
                v |= self.bit()? << i;
            }
            Ok(v)
        }

        fn align(&mut self) {
            if self.bit != 0 {
                self.bit = 0;
                self.pos += 1;
            }
        }
    }

    struct Huffman {
        counts: [u16; 16],
        symbols: Vec<u16>,
    }

    impl Huffman {
        fn new(lengths: &[u8]) -> Self {
            let mut counts = [0u16; 16];
            for &l in lengths {
                counts[usize::from(l)] += 1;
            }
            counts[0] = 0;
            let mut offs = [0u16; 16];
            for i in 1..16 {
                offs[i] = offs[i - 1] + counts[i - 1];
            }
            let mut symbols = vec![0u16; lengths.len()];
            for (sym, &l) in lengths.iter().enumerate() {
                if l != 0 {
                    symbols[usize::from(offs[usize::from(l)])] = sym as u16;
                    offs[usize::from(l)] += 1;
                }
            }
            Self { counts, symbols }
        }

        fn decode(&self, b: &mut Bits<'_>) -> Result<u16, String> {
            let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
            for len in 1..16 {
                code |= b.bit()? as i32;
                let count = i32::from(self.counts[len]);
                if code - count < first {
                    return Ok(self.symbols[(index + code - first) as usize]);
                }
                index += count;
                first = (first + count) << 1;
                code <<= 1;
            }
            Err("invalid Huffman code".into())
        }
    }

    fn fixed() -> (Huffman, Huffman) {
        let mut lit = [0u8; 288];
        for (i, l) in lit.iter_mut().enumerate() {
            *l = match i {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        (Huffman::new(&lit), Huffman::new(&[5u8; 30]))
    }

    fn dynamic(b: &mut Bits<'_>) -> Result<(Huffman, Huffman), String> {
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let hlit = b.bits(5)? as usize + 257;
        let hdist = b.bits(5)? as usize + 1;
        let hclen = b.bits(4)? as usize + 4;
        let mut cl = [0u8; 19];
        for &idx in ORDER.iter().take(hclen) {
            cl[idx] = b.bits(3)? as u8;
        }
        let clh = Huffman::new(&cl);
        let mut lengths = Vec::with_capacity(hlit + hdist);
        while lengths.len() < hlit + hdist {
            match clh.decode(b)? {
                s @ 0..=15 => lengths.push(s as u8),
                16 => {
                    let prev = *lengths.last().ok_or("repeat with no previous length")?;
                    for _ in 0..3 + b.bits(2)? {
                        lengths.push(prev);
                    }
                }
                17 => lengths.extend(std::iter::repeat_n(0, 3 + b.bits(3)? as usize)),
                _ => lengths.extend(std::iter::repeat_n(0, 11 + b.bits(7)? as usize)),
            }
        }
        Ok((
            Huffman::new(&lengths[..hlit]),
            Huffman::new(&lengths[hlit..hlit + hdist]),
        ))
    }

    /// Returns the decoded bytes and the number of input bytes consumed.
    pub(super) fn inflate(data: &[u8]) -> Result<(Vec<u8>, usize), String> {
        let mut b = Bits {
            data,
            pos: 0,
            bit: 0,
        };
        let mut out = Vec::new();
        loop {
            let last = b.bit()?;
            match b.bits(2)? {
                0 => {
                    b.align();
                    let p = b.pos;
                    let len = usize::from(u16::from_le_bytes([data[p], data[p + 1]]));
                    out.extend_from_slice(&data[p + 4..p + 4 + len]);
                    b.pos = p + 4 + len;
                }
                kind @ (1 | 2) => {
                    let (lit, dist) = if kind == 1 { fixed() } else { dynamic(&mut b)? };
                    loop {
                        let sym = lit.decode(&mut b)?;
                        if sym < 256 {
                            out.push(sym as u8);
                        } else if sym == 256 {
                            break;
                        } else {
                            let (base, extra) = LEN_BASE[usize::from(sym - 257)];
                            let len = usize::from(base) + b.bits(u32::from(extra))? as usize;
                            let ds = usize::from(dist.decode(&mut b)?);
                            let (dbase, dextra) = DIST_BASE[ds];
                            let d = usize::from(dbase) + b.bits(u32::from(dextra))? as usize;
                            if d > out.len() {
                                return Err("distance too far back".into());
                            }
                            for _ in 0..len {
                                out.push(out[out.len() - d]);
                            }
                        }
                    }
                }
                _ => return Err("invalid block type".into()),
            }
            if last == 1 {
                b.align();
                return Ok((out, b.pos));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::rand::WyRand;

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn roundtrip_text_random_and_repetitive_inputs() {
        let mut rng = WyRand::from_seed(7);
        let mut random = vec![0u8; 70_000];
        rng.fill_bytes(&mut random);
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{"momentums":[1,2,3]}}"#.repeat(500);
        for input in [
            Vec::new(),
            b"a".to_vec(),
            b"abcabcabcabcabcabc".to_vec(),
            json.into_bytes(),
            random,
            vec![0u8; 100_000],
        ] {
            let gz = gzip(&input);
            assert_eq!(&gz[..10], &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
            assert_eq!(gunzip(&gz).unwrap(), input);
        }
        assert!(gzip(&vec![b'x'; 100_000]).len() < 1_000);
    }

    /// Inputs well past the 32 KiB window (repetitive with long-range repeats, random,
    /// mixed) roundtrip exactly; every emitted distance is within the deflate window.
    #[test]
    fn roundtrip_inputs_larger_than_the_window() {
        let mut rng = WyRand::from_seed(11);
        let mut random = vec![0u8; 300_000];
        rng.fill_bytes(&mut random);
        // A 40 KiB random block repeated: its repeats sit just beyond the window.
        let mut block = vec![0u8; 40 * 1024];
        rng.fill_bytes(&mut block);
        let far_repeats = block.repeat(5);
        // Exactly-window-distance repeats (the largest encodable distance).
        let mut at_window = vec![0u8; WINDOW_SIZE];
        rng.fill_bytes(&mut at_window);
        let at_window = at_window.repeat(5);
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{"hash":"0x1234","height":42}}"#;
        let mixed: Vec<u8> = (0..20_000)
            .flat_map(|i: u32| format!("{json}{i}").into_bytes())
            .collect();
        for input in [random, far_repeats, at_window, mixed, vec![7u8; 200_000]] {
            assert!(input.len() > 128 * 1024);
            let gz = gzip(&input);
            assert_eq!(gunzip(&gz).unwrap(), input);
            let n = gz.len();
            assert_eq!(&gz[n - 8..n - 4], &crc32(&input).to_le_bytes());
            assert_eq!(&gz[n - 4..], &(input.len() as u32).to_le_bytes());
        }
    }

    /// The LZ77 tables are fixed by the window, not by the input: compressing a multi-megabyte
    /// response allocates the same `HASH_SIZE + WINDOW_SIZE` slots as a tiny one (the v1
    /// encoder sized `prev` to the input, ~8.5x the response size).
    #[test]
    fn hash_chain_tables_are_bounded_by_the_window() {
        assert_eq!(WINDOW_SIZE, 32_768);
        let mut rng = WyRand::from_seed(3);
        let mut input = vec![0u8; 3 * 1024 * 1024];
        rng.fill_bytes(&mut input[..512 * 1024]);
        for i in 512 * 1024..input.len() {
            input[i] = input[i - 512 * 1024 + (i % 7)];
        }
        let mut chains = HashChains::new();
        let out = deflate_with(&input, &mut chains);
        assert_eq!(chains.head.len(), HASH_SIZE);
        assert_eq!(chains.prev.len(), WINDOW_SIZE);
        assert!(chains.head.capacity() <= HASH_SIZE);
        assert!(chains.prev.capacity() <= WINDOW_SIZE);
        let (decoded, _) = inflate::inflate(&out).unwrap();
        assert_eq!(decoded, input);
    }

    #[test]
    fn decodes_independent_reference_stream() {
        // Python `gzip.GzipFile(compresslevel=9, mtime=0)` output for the payload below
        // (an independent dynamic-Huffman encoder), validating the test decoder itself.
        let reference: [u8; 74] = [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0xab, 0x56, 0xca, 0x2a,
            0xce, 0xcf, 0x2b, 0x2a, 0x48, 0x56, 0xb2, 0x52, 0x32, 0xd2, 0x33, 0x50, 0xd2, 0x51,
            0xca, 0x4c, 0x51, 0xb2, 0x32, 0xd4, 0x51, 0x2a, 0x4a, 0x2d, 0x2e, 0xcd, 0x29, 0x01,
            0x8a, 0x26, 0x26, 0x25, 0xa7, 0xa4, 0xa6, 0xa5, 0x67, 0x64, 0x66, 0x0d, 0x6d, 0x96,
            0x52, 0x2d, 0x57, 0xf5, 0xa8, 0x67, 0x87, 0xa9, 0x67, 0x01, 0xaa, 0x43, 0x7c, 0xe5,
            0xc7, 0x02, 0x00, 0x00,
        ];
        let line = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"{}\"}}\n",
            "abcdefghij".repeat(20)
        );
        assert_eq!(gunzip(&reference).unwrap(), line.repeat(3).into_bytes());
    }
}
