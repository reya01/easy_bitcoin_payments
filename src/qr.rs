//! Pure-Rust QR Code generator (ISO/IEC 18004, byte mode, EC level L,
//! versions 1–40, automatic 8-mask penalty selection) with zero external
//! dependencies.
//!
//! Renders crisp self-contained SVG strings on the server so checkout pages
//! (`/i/{id}` and `/i/{id}/qr/{rail}.svg`) can display QR codes immediately
//! without waiting on client-side JavaScript.

use std::fmt::Write;

/// `[ec_codewords_per_block, g1_blocks, g1_data_cw, g2_blocks, g2_data_cw]` for EC level L.
const LEVEL_L: [(usize, usize, usize, usize, usize); 40] = [
    (7, 1, 19, 0, 0),
    (10, 1, 34, 0, 0),
    (15, 1, 55, 0, 0),
    (20, 1, 80, 0, 0),
    (26, 1, 108, 0, 0),
    (18, 2, 68, 0, 0),
    (20, 2, 78, 0, 0),
    (24, 2, 97, 0, 0),
    (30, 2, 116, 0, 0),
    (18, 2, 68, 2, 69),
    (20, 4, 81, 0, 0),
    (24, 2, 92, 2, 93),
    (26, 4, 107, 0, 0),
    (30, 3, 115, 1, 116),
    (22, 5, 87, 1, 88),
    (24, 5, 98, 1, 99),
    (28, 1, 107, 5, 108),
    (30, 5, 120, 1, 121),
    (28, 3, 113, 4, 114),
    (28, 3, 107, 5, 108),
    (28, 4, 116, 4, 117),
    (28, 2, 111, 7, 112),
    (30, 4, 121, 5, 122),
    (30, 6, 117, 4, 118),
    (26, 8, 106, 4, 107),
    (28, 10, 114, 2, 115),
    (30, 8, 122, 4, 123),
    (30, 3, 117, 10, 118),
    (30, 7, 116, 7, 117),
    (30, 5, 115, 10, 116),
    (30, 13, 115, 3, 116),
    (30, 17, 115, 0, 0),
    (30, 17, 115, 1, 116),
    (30, 13, 115, 6, 116),
    (30, 12, 121, 7, 122),
    (30, 6, 121, 14, 122),
    (30, 17, 122, 4, 123),
    (30, 4, 122, 18, 123),
    (30, 20, 117, 4, 118),
    (30, 19, 118, 6, 119),
];

/// Largest EC codeword count per block across all 40 versions at EC level L.
const MAX_EC_LEN: usize = 30;
/// Largest QR code module dimension (version 40 = 40 * 4 + 17).
const MAX_QR_SIZE: usize = 177;

struct GfTables {
    exp: [u8; 512],
    log: [u8; 256],
}

const GF: GfTables = {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11d;
        }
        i += 1;
    }
    let mut j = 0usize;
    while j < 255 {
        exp[j + 255] = exp[j];
        j += 1;
    }
    exp[510] = exp[0];
    exp[511] = exp[1];
    GfTables { exp, log }
};

#[inline(always)]
fn gmul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        GF.exp[GF.log[a as usize] as usize + GF.log[b as usize] as usize]
    }
}

fn rs_gen(n: usize) -> [u8; MAX_EC_LEN + 1] {
    debug_assert!(n <= MAX_EC_LEN);
    let mut g = [0u8; MAX_EC_LEN + 1];
    g[0] = 1;
    for (step, &exp_i) in GF.exp[..n].iter().enumerate() {
        for j in (0..=step).rev() {
            g[j + 1] ^= gmul(g[j], exp_i);
        }
    }
    g
}

fn rs_rem(data: &[u8], poly: &[u8], n: usize) -> [u8; MAX_EC_LEN] {
    debug_assert!(n <= MAX_EC_LEN);
    let mut r = [0u8; MAX_EC_LEN];
    let coeffs = &poly[1..=n];
    for &byte in data {
        let f = byte ^ r[0];
        r.copy_within(1..n, 0);
        r[n - 1] = 0;
        if f != 0 {
            let log_f = GF.log[f as usize] as usize;
            for (slot, &coeff) in r[..n].iter_mut().zip(coeffs) {
                if coeff != 0 {
                    *slot ^= GF.exp[GF.log[coeff as usize] as usize + log_f];
                }
            }
        }
    }
    r
}

fn data_cap(version: usize) -> usize {
    let (_, g1_b, g1_d, g2_b, g2_d) = LEVEL_L[version - 1];
    g1_b * g1_d + g2_b * g2_d
}

fn encode_data(bytes: &[u8], version: usize) -> Vec<u8> {
    fn put(bits: &mut Vec<u8>, val: usize, len: usize) {
        for i in (0..len).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    }
    let cap_bytes = data_cap(version);
    let cap_bits = cap_bytes * 8;
    let mut bits = Vec::with_capacity(cap_bits);
    put(&mut bits, 4, 4); // byte mode
    put(&mut bits, bytes.len(), if version < 10 { 8 } else { 16 });
    for &b in bytes {
        put(&mut bits, b as usize, 8);
    }
    let term = 4.min(cap_bits.saturating_sub(bits.len()));
    put(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(0);
    }
    let mut out = Vec::with_capacity(cap_bytes);
    for chunk in bits.chunks_exact(8) {
        let mut b = 0u8;
        for &bit in chunk {
            b = (b << 1) | bit;
        }
        out.push(b);
    }
    let mut pad = 0xecu8;
    while out.len() < cap_bytes {
        out.push(pad);
        pad ^= 0xec ^ 0x11;
    }
    out
}

fn interleave(data: &[u8], version: usize) -> Vec<u8> {
    let (ec_len, g1_b, g1_d, g2_b, g2_d) = LEVEL_L[version - 1];
    let poly = rs_gen(ec_len);
    let mut blocks: Vec<(&[u8], [u8; MAX_EC_LEN])> = Vec::with_capacity(g1_b + g2_b);
    let mut pos = 0usize;
    for i in 0..(g1_b + g2_b) {
        let n = if i < g1_b { g1_d } else { g2_d };
        let d = &data[pos..pos + n];
        pos += n;
        let e = rs_rem(d, &poly, ec_len);
        blocks.push((d, e));
    }
    let max_d = if g2_b > 0 { g2_d } else { g1_d };
    let mut out = Vec::with_capacity(data.len() + (g1_b + g2_b) * ec_len);
    for i in 0..max_d {
        for (d, _) in &blocks {
            if i < d.len() {
                out.push(d[i]);
            }
        }
    }
    for i in 0..ec_len {
        for (_, e) in &blocks {
            out.push(e[i]);
        }
    }
    out
}

fn align_positions(version: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let n = version / 7 + 2;
    let size = version * 4 + 17;
    let step = if version == 32 {
        26
    } else {
        let denom = n * 2 - 2;
        (version * 4 + 4).div_ceil(denom) * 2
    };
    let mut r = vec![6usize];
    let mut p = size - 7;
    while r.len() < n {
        r.insert(1, p);
        if p < step {
            break;
        }
        p -= step;
    }
    r
}

fn bch(val: u32, poly: u32, bits_len: u32, shift: u32) -> u32 {
    let mut r = val << shift;
    for i in (shift..=bits_len).rev() {
        if ((r >> i) & 1) != 0 {
            r ^= poly << (i - shift);
        }
    }
    r
}

fn draw_format(m: &mut [bool], fn_mask: Option<&mut [bool]>, size: usize, mask: u32) {
    let data = (1u32 << 3) | mask; // level L = 01
    let f = ((data << 10) | bch(data, 0x537, 14, 10)) ^ 0x5412;
    let bit = |k: u32| ((f >> k) & 1) != 0;
    let mut fn_mask = fn_mask;
    let mut set = |x: usize, y: usize, dark: bool| {
        m[y * size + x] = dark;
        if let Some(ref mut fm) = fn_mask {
            fm[y * size + x] = true;
        }
    };
    for k in 0..=5 {
        set(8, k as usize, bit(k));
    }
    set(8, 7, bit(6));
    set(8, 8, bit(7));
    set(7, 8, bit(8));
    for k in 9..15 {
        set((14 - k) as usize, 8, bit(k));
    }
    for k in 0..8 {
        set(size - 1 - k as usize, 8, bit(k));
    }
    for k in 8..15 {
        set(8, size - 15 + k as usize, bit(k));
    }
    set(8, size - 8, true);
}

fn mask_bit(k: u32, x: usize, y: usize) -> bool {
    match k {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => ((x * y) % 2) + ((x * y) % 3) == 0,
        6 => (((x * y) % 2) + ((x * y) % 3)) % 2 == 0,
        _ => (((x + y) % 2) + ((x * y) % 3)) % 2 == 0,
    }
}

/// Single-pass row-major ISO/IEC 18004 mask penalty scorer using an 11-bit
/// rolling window for finder-like patterns (`10111010000` / `00001011101`).
fn penalty(m: &[bool], size: usize) -> usize {
    debug_assert!(size <= MAX_QR_SIZE);
    let mut p = 0usize;
    let mut dark = 0usize;
    let mut col_run = [1u8; MAX_QR_SIZE];
    let mut col_bits = [0u16; MAX_QR_SIZE];

    for y in 0..size {
        let row = &m[y * size..(y + 1) * size];
        let mut row_run = 1usize;
        let mut row_bits = 0u16;
        let mut prev_bit = false;

        for (x, &bit) in row.iter().enumerate() {
            dark += usize::from(bit);
            row_bits = ((row_bits << 1) | u16::from(bit)) & 0x7FF;
            if x > 0 {
                if bit == prev_bit {
                    row_run += 1;
                    if row_run == 5 {
                        p += 3;
                    } else if row_run > 5 {
                        p += 1;
                    }
                } else {
                    row_run = 1;
                }
            }
            prev_bit = bit;
            if x >= 10 && (row_bits == 0b10111010000 || row_bits == 0b00001011101) {
                p += 40;
            }

            let cb = ((col_bits[x] << 1) | u16::from(bit)) & 0x7FF;
            col_bits[x] = cb;
            if y >= 10 && (cb == 0b10111010000 || cb == 0b00001011101) {
                p += 40;
            }
        }

        if y > 0 {
            let prev_row = &m[(y - 1) * size..y * size];
            for x in 0..size {
                let cur = row[x];
                let up = prev_row[x];
                if cur == up {
                    col_run[x] += 1;
                    if col_run[x] == 5 {
                        p += 3;
                    } else if col_run[x] > 5 {
                        p += 1;
                    }
                } else {
                    col_run[x] = 1;
                }
                if x > 0 && cur == row[x - 1] && cur == up && cur == prev_row[x - 1] {
                    p += 3;
                }
            }
        }
    }

    let total = size * size;
    let diff = (dark * 20).abs_diff(total * 10);
    p += (diff / total) * 10;
    p
}

/// Encoded QR code matrix.
pub struct QrMatrix {
    pub version: usize,
    pub size: usize,
    pub modules: Vec<bool>,
}

/// Encode UTF-8 text into an ISO/IEC 18004 QR code matrix (EC level L).
pub fn encode(text: &str) -> Result<QrMatrix, &'static str> {
    let bytes = text.as_bytes();
    let Some(data_bits) = bytes.len().checked_mul(8) else {
        return Err("text too long for a QR code");
    };
    let version = (1..=40)
        .find(|&v| {
            let header = 4 + if v < 10 { 8 } else { 16 };
            data_bits
                .checked_add(header)
                .is_some_and(|need| need <= data_cap(v) * 8)
        })
        .ok_or("text too long for a QR code")?;

    let codewords = interleave(&encode_data(bytes, version), version);

    let size = version * 4 + 17;
    let mut base = vec![false; size * size];
    let mut fn_mask = vec![false; size * size];

    let set_fn = |m: &mut [bool], fm: &mut [bool], x: usize, y: usize, dark: bool| {
        m[y * size + x] = dark;
        fm[y * size + x] = true;
    };

    // Finder patterns + separators
    for &(cx, cy) in &[
        (3isize, 3isize),
        (size as isize - 4, 3),
        (3, size as isize - 4),
    ] {
        for dy in -4..=4 {
            for dx in -4..=4 {
                let x = cx + dx;
                let y = cy + dy;
                if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                    continue;
                }
                let d = dx.abs().max(dy.abs());
                set_fn(
                    &mut base,
                    &mut fn_mask,
                    x as usize,
                    y as usize,
                    d != 2 && d != 4,
                );
            }
        }
    }
    // Timing patterns
    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        set_fn(&mut base, &mut fn_mask, 6, i, dark);
        set_fn(&mut base, &mut fn_mask, i, 6, dark);
    }
    // Alignment patterns
    let ap = align_positions(version);
    for &ay in &ap {
        for &ax in &ap {
            if (ax == 6 && ay == 6) || (ax == 6 && ay == size - 7) || (ax == size - 7 && ay == 6) {
                continue;
            }
            for dy in -2..=2isize {
                for dx in -2..=2isize {
                    let dark = dx.abs().max(dy.abs()) != 1;
                    set_fn(
                        &mut base,
                        &mut fn_mask,
                        (ax as isize + dx) as usize,
                        (ay as isize + dy) as usize,
                        dark,
                    );
                }
            }
        }
    }
    // Reserve format area
    draw_format(&mut base, Some(&mut fn_mask), size, 0);
    // Version information (v >= 7)
    if version >= 7 {
        let vi = ((version as u32) << 12) | bch(version as u32, 0x1f25, 17, 12);
        for i in 0..18 {
            let dark = ((vi >> i) & 1) != 0;
            let a = size - 11 + (i % 3);
            let c = i / 3;
            set_fn(&mut base, &mut fn_mask, a, c, dark);
            set_fn(&mut base, &mut fn_mask, c, a, dark);
        }
    }

    // Place data bits in zigzag
    let mut bits = Vec::with_capacity(codewords.len() * 8);
    for cw in codewords {
        for k in (0..8).rev() {
            bits.push(((cw >> k) & 1) != 0);
        }
    }
    let mut idx = 0usize;
    let mut up = true;
    let mut x = size as isize - 1;
    while x >= 1 {
        if x == 6 {
            x = 5;
        }
        for n in 0..size {
            let y = if up { size - 1 - n } else { n };
            for s in 0..2 {
                let xx = (x - s) as usize;
                if !fn_mask[y * size + xx] {
                    base[y * size + xx] = bits.get(idx).copied().unwrap_or(false);
                    idx += 1;
                }
            }
        }
        up = !up;
        x -= 2;
    }

    // Pick lowest-penalty mask among 0..8
    let mut best = vec![false; size * size];
    let mut best_p = usize::MAX;
    let mut candidate = vec![false; size * size];
    for k in 0..8u32 {
        for y in 0..size {
            let row_off = y * size;
            for x in 0..size {
                let off = row_off + x;
                candidate[off] = if fn_mask[off] {
                    base[off]
                } else {
                    base[off] ^ mask_bit(k, x, y)
                };
            }
        }
        draw_format(&mut candidate, None, size, k);
        let pen = penalty(&candidate, size);
        if pen < best_p {
            best_p = pen;
            std::mem::swap(&mut best, &mut candidate);
        }
    }

    Ok(QrMatrix {
        version,
        size,
        modules: best,
    })
}

/// Render an ISO/IEC 18004 QR code as a crisp self-contained SVG string.
/// Consecutive horizontal dark modules are merged into single rectangle runs
/// (`M{x} {y}h{run}v1h-{run}z`), cutting raw SVG size roughly in half while
/// rendering pixel-identically.
pub fn svg(text: &str) -> Result<String, &'static str> {
    let q = encode(text)?;
    let mg = 4usize;
    let n = q.size + mg * 2;
    let mut out = String::with_capacity(q.size * q.size * 3 + 180);
    let _ = write!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {n} {n}\" shape-rendering=\"crispEdges\" role=\"img\" aria-label=\"QR code\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/><path fill=\"#000\" d=\""
    );
    for y in 0..q.size {
        let row = &q.modules[y * q.size..(y + 1) * q.size];
        let mut x = 0usize;
        while x < q.size {
            if !row[x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < q.size && row[x] {
                x += 1;
            }
            let run = x - start;
            let _ = write!(out, "M{} {}h{run}v1h-{run}z", start + mg, y + mg);
        }
    }
    out.push_str("\"/></svg>");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_short_and_long_payment_strings() {
        let short = encode("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq").unwrap();
        assert_eq!(short.version, 2);
        assert_eq!(short.size, 25);
        assert_eq!(short.modules.len(), 25 * 25);
        // Top-left finder center (3, 3) must always be dark.
        assert!(short.modules[3 * short.size + 3]);

        // Realistic Lightning BOLT11 length (~280 chars -> version >= 11).
        let bolt11 = format!("lnbc10u1p{}", "q".repeat(270));
        let ln = encode(&bolt11).unwrap();
        assert!(ln.version >= 11);
        assert_eq!(ln.size, ln.version * 4 + 17);
        assert!(ln.modules[3 * ln.size + 3]);
    }

    #[test]
    fn svg_output_is_well_formed_and_deterministic() {
        let a = svg("https://pay.example.com/i/inv_123").unwrap();
        let b = svg("https://pay.example.com/i/inv_123").unwrap();
        assert_eq!(a, b);
        assert!(a.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 "));
        assert!(a.ends_with("\"/></svg>"));
        assert!(!a.contains("<script"));
    }

    #[test]
    fn rejects_oversized_text_without_panicking() {
        let huge = "a".repeat(3500);
        assert!(encode(&huge).is_err());
    }

    #[test]
    fn fuzz_qr_encoder() {
        use crate::fuzz::{cases, Rng};

        // Explicit version-boundary lengths: empty, v1/v2, v9/v10 (8->16 bit length), v32, v40 max, oversize.
        let boundary_lens = [0usize, 1, 17, 18, 229, 230, 231, 1600, 2953, 2954];
        for &len in &boundary_lens {
            let text = "a".repeat(len);
            let res = encode(&text);
            if len <= 2953 {
                let m = res.unwrap_or_else(|e| panic!("len {len} failed: {e}"));
                assert_eq!(m.size, m.version * 4 + 17);
                assert_eq!(m.modules.len(), m.size * m.size);
            } else {
                assert!(res.is_err(), "len {len} should exceed v40 capacity");
            }
        }

        for case in 0..cases(120) {
            let mut rng = Rng::for_case(0x0000_0051_C0DE, case);
            let max_len = if rng.below(10) == 0 { 600 } else { 140 };
            let raw = rng.bytes(max_len);
            let text = String::from_utf8_lossy(&raw);
            let m = encode(&text).unwrap_or_else(|e| panic!("case {case}: {e}"));
            assert!((1..=40).contains(&m.version), "case {case}");
            assert_eq!(m.size, m.version * 4 + 17, "case {case}");
            assert_eq!(m.modules.len(), m.size * m.size, "case {case}");

            // All 3 finder pattern centers + white inner ring + outer border intact after masking.
            for (cx, cy) in [(3usize, 3usize), (m.size - 4, 3), (3, m.size - 4)] {
                assert!(m.modules[cy * m.size + cx], "case {case}: finder center");
                assert!(
                    !m.modules[(cy - 2) * m.size + cx],
                    "case {case}: finder ring"
                );
                assert!(
                    m.modules[(cy - 3) * m.size + cx],
                    "case {case}: finder edge"
                );
            }
            // Fixed dark module at (8, size - 8).
            assert!(
                m.modules[(m.size - 8) * m.size + 8],
                "case {case}: dark module"
            );
            // Alternating timing pattern along row 6 and col 6.
            for i in 8..(m.size - 8) {
                let expected = i % 2 == 0;
                assert_eq!(
                    m.modules[6 * m.size + i],
                    expected,
                    "case {case}: row timing"
                );
                assert_eq!(
                    m.modules[i * m.size + 6],
                    expected,
                    "case {case}: col timing"
                );
            }

            let out = svg(&text).unwrap();
            assert!(out.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 "));
            assert!(out.ends_with("\"/></svg>"));
            assert!(!out.contains("<script"));
            assert!(!out.contains("javascript:"));
        }
    }

    #[test]
    fn svg_horizontal_runs_render_identical_matrix_and_shrink_payload() {
        let bolt11 = format!("lnbc15u1p{}", "q".repeat(278));
        let ark = "ark1pu6h30ws3zgf3g9gkzuvpjxsmrsw3u8eqyy3zxfp9ycnjs2f29vkz6t30xqcnyve5x5mrwwpe8ganc0f78aqyzsjrg3z5v36gf99yknzdfe84q52j2d2924srr43da";
        for text in ["", "hello", ark, &bolt11] {
            let m = encode(text).unwrap();
            let out = svg(text).unwrap();
            let d_start = out.find(" d=\"").unwrap() + 4;
            let d_end = out[d_start..].find('"').unwrap() + d_start;
            let path = &out[d_start..d_end];

            // Rasterize every `M{x} {y}h{run}v1h-{run}z` command back into a boolean grid.
            let mg = 4usize;
            let mut rendered = vec![false; m.size * m.size];
            for cmd in path.split('z').filter(|s| !s.is_empty()) {
                let rest = cmd.strip_prefix('M').expect("expected M command");
                let (xy, hv) = rest.split_once('h').expect("expected h command");
                let (xs, ys) = xy.split_once(' ').expect("expected x y");
                let (run_s, tail) = hv.split_once("v1h-").expect("expected v1h-");
                let x: usize = xs.parse().unwrap();
                let y: usize = ys.parse().unwrap();
                let run: usize = run_s.parse().unwrap();
                let back: usize = tail.parse().unwrap();
                assert_eq!(run, back, "horizontal return must match run width");
                assert!(run >= 1);
                let gx = x.checked_sub(mg).unwrap();
                let gy = y.checked_sub(mg).unwrap();
                assert!(gx + run <= m.size && gy < m.size);
                for dx in 0..run {
                    let off = gy * m.size + (gx + dx);
                    assert!(
                        !rendered[off],
                        "overlapping SVG runs at ({}, {gy})",
                        gx + dx
                    );
                    rendered[off] = true;
                }
            }
            assert_eq!(rendered, m.modules, "SVG pixels must match QR matrix");

            // Compare against naive 1-module-per-rect SVG size.
            if text.len() >= 100 {
                let mut naive = String::new();
                for y in 0..m.size {
                    for x in 0..m.size {
                        if m.modules[y * m.size + x] {
                            let _ = write!(naive, "M{} {}h1v1h-1z", x + mg, y + mg);
                        }
                    }
                }
                assert!(
                    path.len() * 10 < naive.len() * 6,
                    "expected >40% SVG path reduction: merged={} naive={}",
                    path.len(),
                    naive.len()
                );
            }
        }
    }

    #[test]
    fn single_pass_penalty_matches_reference_implementation() {
        fn ref_penalty(m: &[bool], size: usize) -> usize {
            let mut p = 0usize;
            let score = |p: &mut usize, transpose: bool| {
                for a in 0..size {
                    let get = |b: usize| {
                        if transpose {
                            m[b * size + a]
                        } else {
                            m[a * size + b]
                        }
                    };
                    let mut run = 1usize;
                    for b in 1..size {
                        if get(b) == get(b - 1) {
                            run += 1;
                            if run == 5 {
                                *p += 3;
                            } else if run > 5 {
                                *p += 1;
                            }
                        } else {
                            run = 1;
                        }
                    }
                    for b in 0..size.saturating_sub(10) {
                        let mut bits = 0u16;
                        for k in 0..11 {
                            bits = (bits << 1) | u16::from(get(b + k));
                        }
                        if bits == 0b10111010000 || bits == 0b00001011101 {
                            *p += 40;
                        }
                    }
                }
            };
            score(&mut p, false);
            score(&mut p, true);
            for y in 0..size - 1 {
                for x in 0..size - 1 {
                    let c = m[y * size + x];
                    if c == m[y * size + x + 1]
                        && c == m[(y + 1) * size + x]
                        && c == m[(y + 1) * size + x + 1]
                    {
                        p += 3;
                    }
                }
            }
            let dark = m.iter().filter(|&&b| b).count();
            let total = size * size;
            let diff = (dark * 20).abs_diff(total * 10);
            p += (diff / total) * 10;
            p
        }

        for len in [1usize, 18, 40, 80, 130, 200, 287, 420, 650, 850] {
            let text = "a".repeat(len);
            let m = encode(&text).unwrap();
            assert_eq!(
                penalty(&m.modules, m.size),
                ref_penalty(&m.modules, m.size),
                "penalty mismatch for len={len} (v={})",
                m.version
            );
        }
    }

    #[test]
    fn finder_separators_alignment_patterns_and_version_boundaries_are_exact() {
        // Verify v9/v10 (8->16 bit length header) and v10/v11 exact capacity boundaries.
        assert_eq!(encode(&"a".repeat(230)).unwrap().version, 9);
        assert_eq!(encode(&"a".repeat(231)).unwrap().version, 10);
        assert_eq!(encode(&"a".repeat(271)).unwrap().version, 10);
        assert_eq!(encode(&"a".repeat(272)).unwrap().version, 11);

        // Version 7 has alignment grid [6, 22, 38]: 3 corners overlap the 3 finder patterns
        // and must be skipped, while all 6 remaining positions must be drawn intact.
        for (len, expected_ver) in [(10usize, 1usize), (140, 7)] {
            let m = encode(&"a".repeat(len)).unwrap();
            assert_eq!(m.version, expected_ver);
            let s = m.size;

            // Every pixel of all three 7x7 finder patterns + 1-module white separators
            // (including row y = 0 and col x = 0).
            for (cx, cy) in [(3isize, 3isize), (s as isize - 4, 3), (3, s as isize - 4)] {
                for dy in -4..=4isize {
                    for dx in -4..=4isize {
                        let x = cx + dx;
                        let y = cy + dy;
                        if x < 0 || y < 0 || x >= s as isize || y >= s as isize {
                            continue;
                        }
                        let d = dx.abs().max(dy.abs());
                        let expected_dark = d != 2 && d != 4;
                        assert_eq!(
                            m.modules[y as usize * s + x as usize],
                            expected_dark,
                            "v{expected_ver} finder/separator mismatch at ({x}, {y})"
                        );
                    }
                }
            }

            // Every non-overlapping 5x5 alignment pattern must match its exact ring shape.
            let ap = align_positions(m.version);
            for &ay in &ap {
                for &ax in &ap {
                    if (ax == 6 && ay == 6) || (ax == 6 && ay == s - 7) || (ax == s - 7 && ay == 6)
                    {
                        continue;
                    }
                    for dy in -2..=2isize {
                        for dx in -2..=2isize {
                            let expected_dark = dx.abs().max(dy.abs()) != 1;
                            let x = (ax as isize + dx) as usize;
                            let y = (ay as isize + dy) as usize;
                            assert_eq!(
                                m.modules[y * s + x],
                                expected_dark,
                                "v{expected_ver} alignment ({ax},{ay}) mismatch at ({x},{y})"
                            );
                        }
                    }
                }
            }
        }
    }
}
