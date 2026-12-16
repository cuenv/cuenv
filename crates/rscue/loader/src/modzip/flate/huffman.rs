// Copyright 2009 The Go Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license in LICENSE.

// Codebook construction and block selection from Go's huffman_code.go and
// huffman_bit_writer.go. The literal, length and distance codes follow RFC 1951.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "byte-exact port of Go's compress/flate: its integer arithmetic wraps and narrows by design"
)]

use super::{DISTANCE_COUNT, END_OF_BLOCK, LENGTH_START, LITERAL_COUNT, Token, Tokens};

const MAX_FIXED_TOKENS: usize = 250;
const LOG_NEW_TABLE_PENALTY: u32 = 7;
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

const HEADER_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

const fn length_codes() -> [u8; 256] {
    let mut codes = [0; 256];
    let mut i = 0;
    let mut code = 0;
    while i < codes.len() {
        if code + 1 < LENGTH_BASE.len() && i + 3 == LENGTH_BASE[code + 1] as usize {
            code += 1;
        }
        codes[i] = code as u8;
        i += 1;
    }
    codes
}

const LENGTH_CODES: [u8; 256] = length_codes();

pub(super) fn length_code(len: u16) -> usize {
    usize::from(LENGTH_CODES[usize::from(len - 3)])
}

pub(super) fn distance_code(distance: u16) -> usize {
    let offset = distance - 1;
    if offset < 4 {
        usize::from(offset)
    } else {
        let log = offset.ilog2();
        ((log << 1) + u32::from((offset >> (log - 1)) & 1)) as usize
    }
}

const fn distance_extra(code: usize) -> u8 {
    ((code / 2).saturating_sub(1)) as u8
}

fn extra_size(literal_freq: &[u16; LITERAL_COUNT], distance_freq: &[u16; DISTANCE_COUNT]) -> usize {
    let lengths: usize = literal_freq[LENGTH_START..]
        .iter()
        .zip(LENGTH_EXTRA)
        .map(|(&freq, extra)| usize::from(freq) * usize::from(extra))
        .sum();
    lengths
        + distance_freq
            .iter()
            .enumerate()
            .map(|(i, &freq)| usize::from(freq) * usize::from(distance_extra(i)))
            .sum::<usize>()
}

#[derive(Clone, Copy, Default)]
struct Code {
    bits: u16,
    len: u8,
}

impl Code {
    const NONE: Self = Self { bits: 0, len: 0 };

    const fn new(bits: u16, len: u8) -> Self {
        Self {
            bits: bits.reverse_bits() >> (16 - len),
            len,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Node {
    symbol: usize,
    freq: i32,
}

#[derive(Clone, Copy, Default)]
struct Level {
    last_freq: i32,
    next_symbol: i32,
    next_pair: i32,
    needed: usize,
}

fn codebook<const N: usize>(freq: &[u16; N], max_bits: usize) -> [Code; N] {
    let mut codes = [Code::NONE; N];
    let mut nodes = [Node::default(); LITERAL_COUNT + 1];
    let mut count = 0;
    for (symbol, &freq) in freq.iter().enumerate() {
        if freq != 0 {
            nodes[count] = Node {
                symbol,
                freq: i32::from(freq),
            };
            count += 1;
        }
    }

    if count <= 2 {
        for (i, node) in nodes[..count].iter().enumerate() {
            codes[node.symbol] = Code::new(i as u16, 1);
        }
        return codes;
    }

    nodes[..count].sort_unstable_by_key(|node| (node.freq, node.symbol));
    nodes[count].freq = i32::MAX;
    let max_bits = max_bits.min(count - 1);
    let mut levels = [Level::default(); 16];
    let mut leaves = [[0; 16]; 16];
    for level in 1..=max_bits {
        levels[level] = Level {
            last_freq: nodes[1].freq,
            next_symbol: nodes[2].freq,
            next_pair: if level == 1 {
                i32::MAX
            } else {
                nodes[0].freq + nodes[1].freq
            },
            needed: 0,
        };
        leaves[level][level] = 2;
    }

    // Go's length-limited tree uses a pair in preference to a leaf of the
    // same weight. Node frequency ties are resolved in symbol order.
    let mut level = max_bits;
    levels[level].needed = 2 * count - 4;
    loop {
        if levels[level].next_pair == i32::MAX && levels[level].next_symbol == i32::MAX {
            levels[level].needed = 0;
            level += 1;
            levels[level].next_pair = i32::MAX;
            continue;
        }

        let prev_freq = levels[level].last_freq;
        if levels[level].next_symbol < levels[level].next_pair {
            let n = leaves[level][level] + 1;
            levels[level].last_freq = levels[level].next_symbol;
            levels[level].next_symbol = nodes[n].freq;
            leaves[level][level] = n;
        } else {
            levels[level].last_freq = levels[level].next_pair;
            let n = leaves[level][level];
            leaves[level] = leaves[level - 1];
            leaves[level][level] = n;
            levels[level - 1].needed = 2;
        }

        levels[level].needed -= 1;
        if levels[level].needed == 0 {
            if level == max_bits {
                break;
            }
            let next_pair = prev_freq + levels[level].last_freq;
            level += 1;
            levels[level].next_pair = next_pair;
        } else {
            while levels[level - 1].needed > 0 {
                level -= 1;
            }
        }
    }

    debug_assert_eq!(leaves[max_bits][max_bits], count);

    let mut code = 0u16;
    let mut remaining = count;
    let depths = (1..=max_bits).rev().enumerate();
    for (len, depth) in depths {
        code <<= 1;
        let n = leaves[max_bits][depth] - leaves[max_bits][depth - 1];
        let start = remaining - n;
        nodes[start..remaining].sort_unstable_by_key(|node| node.symbol);
        for node in &nodes[start..remaining] {
            codes[node.symbol] = Code::new(code, (len + 1) as u8);
            code += 1;
        }
        remaining = start;
    }
    codes
}

fn bit_size(codes: &[Code], freq: &[u16]) -> usize {
    codes
        .iter()
        .zip(freq)
        .map(|(code, &freq)| usize::from(code.len) * usize::from(freq))
        .sum()
}

fn encodable_size(codes: &[Code], freq: &[u16]) -> usize {
    let mut bits = 0;
    for (code, &freq) in codes.iter().zip(freq) {
        if freq != 0 {
            if code.len == 0 {
                return usize::MAX;
            }
            bits += usize::from(code.len) * usize::from(freq);
        }
    }
    bits
}

#[derive(Default)]
struct Bits {
    output: Vec<u8>,
    word: u64,
    used: u8,
}

impl Bits {
    fn write(&mut self, value: u16, width: u8) {
        self.word |= u64::from(value) << self.used;
        self.used += width;
        if self.used >= 48 {
            self.output.extend_from_slice(&self.word.to_le_bytes()[..6]);
            self.word >>= 48;
            self.used -= 48;
        }
    }

    fn code(&mut self, code: Code) {
        self.write(code.bits, code.len);
    }

    fn align(&mut self) {
        let count = usize::from(self.used.div_ceil(8));
        self.output
            .extend_from_slice(&self.word.to_le_bytes()[..count]);
        self.word = 0;
        self.used = 0;
    }
}

struct Trees {
    literals: [Code; LITERAL_COUNT],
    distances: [Code; DISTANCE_COUNT],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndBlock {
    Yes,
    No,
}

impl Trees {
    const fn fixed() -> Self {
        let mut literals = [Code::NONE; LITERAL_COUNT];
        let mut symbol = 0;
        while symbol < LITERAL_COUNT {
            let i = symbol as u16;
            literals[symbol] = if i < 144 {
                Code::new(i + 48, 8)
            } else if i < 256 {
                Code::new(i + 400 - 144, 9)
            } else if i < 280 {
                Code::new(i - 256, 7)
            } else {
                Code::new(i + 192 - 280, 8)
            };
            symbol += 1;
        }

        let mut distances = [Code::NONE; DISTANCE_COUNT];
        symbol = 0;
        while symbol < DISTANCE_COUNT {
            distances[symbol] = Code::new(symbol as u16, 5);
            symbol += 1;
        }

        Self {
            literals,
            distances,
        }
    }

    fn bits(&self, literals: &[u16; LITERAL_COUNT], distances: &[u16; DISTANCE_COUNT]) -> usize {
        bit_size(&self.literals, literals) + bit_size(&self.distances, distances)
    }

    fn write(&self, bits: &mut Bits, tokens: &Tokens, end_block: EndBlock) {
        let end_block = matches!(end_block, EndBlock::Yes);
        for &token in &tokens.values {
            match token {
                Token::Literal(byte) => bits.code(self.literals[usize::from(byte)]),
                Token::Match {
                    len,
                    distance,
                    length_code,
                    distance_code,
                } => {
                    let lc = usize::from(length_code);
                    bits.code(self.literals[LENGTH_START + lc]);
                    bits.write(len - LENGTH_BASE[lc], LENGTH_EXTRA[lc]);
                    let dc = usize::from(distance_code);
                    bits.code(self.distances[dc]);
                    if dc >= 4 {
                        let extra = distance_extra(dc);
                        let base = (2 + (dc as u16 & 1)) << extra;
                        bits.write(distance - 1 - base, extra);
                    }
                }
            }
        }
        if end_block {
            bits.code(self.literals[END_OF_BLOCK]);
        }
    }
}

static FIXED: Trees = Trees::fixed();

struct Header {
    lengths: Vec<(usize, u16)>,
    codes: [Code; HEADER_ORDER.len()],
    count: usize,
    num_literals: usize,
    num_distances: usize,
    size: usize,
}

impl Header {
    fn new(trees: &Trees, num_literals: usize, num_distances: usize) -> Self {
        let mut sizes = trees.literals[..num_literals]
            .iter()
            .chain(&trees.distances[..num_distances])
            .map(|code| code.len)
            .peekable();
        let mut lengths = Vec::new();
        let mut freq = [0; HEADER_ORDER.len()];
        let mut repeat_bits = 0;
        let mut push = |symbol: usize, extra, width| {
            lengths.push((symbol, extra));
            freq[symbol] += 1;
            repeat_bits += width;
        };

        while let Some(size) = sizes.next() {
            let mut run = 1;
            while sizes.next_if_eq(&size).is_some() {
                run += 1;
            }
            if size == 0 {
                while run >= 11 {
                    let n = run.min(138);
                    push(18, n - 11, 7);
                    run -= n;
                }
                if run >= 3 {
                    push(17, run - 3, 3);
                    run = 0;
                }
            } else {
                push(usize::from(size), 0, 0);
                run -= 1;
                while run >= 3 {
                    let n = run.min(6);
                    push(16, n - 3, 2);
                    run -= n;
                }
            }
            for _ in 0..run {
                push(usize::from(size), 0, 0);
            }
        }

        let codes = codebook(&freq, 7);
        let count = HEADER_ORDER
            .iter()
            .rposition(|&symbol| freq[symbol] != 0)
            .map_or(4, |i| (i + 1).max(4));
        let size = 3 + 5 + 5 + 4 + 3 * count + bit_size(&codes, &freq) + repeat_bits;
        Self {
            lengths,
            codes,
            count,
            num_literals,
            num_distances,
            size,
        }
    }

    fn write(&self, bits: &mut Bits) {
        bits.write(4, 3);
        bits.write((self.num_literals - 257) as u16, 5);
        bits.write((self.num_distances - 1) as u16, 5);
        bits.write((self.count - 4) as u16, 4);
        for &symbol in &HEADER_ORDER[..self.count] {
            bits.write(u16::from(self.codes[symbol].len), 3);
        }
        for &(symbol, value) in &self.lengths {
            bits.code(self.codes[symbol]);
            match symbol {
                16 => bits.write(value, 2),
                17 => bits.write(value, 3),
                18 => bits.write(value, 7),
                _ => {}
            }
        }
    }
}

#[derive(Default)]
pub(super) struct BlockWriter {
    bits: Bits,
    tables: Option<Trees>,
    // A table can carry across input blocks. A nonzero header size means
    // its block is still open and must be ended before writing a new header.
    prev_header: usize,
    literals_only: bool,
}

/// The `Sync` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sync {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl BlockWriter {
    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn end_previous(&mut self) {
        if self.prev_header != 0 {
            self.bits
                .code(self.tables.as_ref().unwrap().literals[END_OF_BLOCK]);
            self.prev_header = 0;
        }
    }

    pub(super) fn stored(&mut self, input: &[u8]) {
        self.end_previous();
        self.bits.write(0, 3);
        self.bits.align();
        let len = input.len() as u16;
        self.bits.output.extend_from_slice(&len.to_le_bytes());
        self.bits.output.extend_from_slice(&(!len).to_le_bytes());
        self.bits.output.extend_from_slice(input);
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        self.end_previous();
        // A final fixed block containing only the end-of-block code.
        self.bits.write(3, 3);
        self.bits.code(FIXED.literals[END_OF_BLOCK]);
        self.bits.align();
        self.bits.output
    }

    fn fixed(&mut self, tokens: &Tokens) {
        self.end_previous();
        self.bits.write(2, 3);
        FIXED.write(&mut self.bits, tokens, EndBlock::Yes);
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub(super) fn dynamic(&mut self, tokens: &Tokens, input: &[u8], sync: Sync) {
        let sync = matches!(sync, Sync::Yes);
        let mut literal_freq = tokens.literals;
        literal_freq[END_OF_BLOCK] = 1;
        let distance_freq = &tokens.distances;

        if self.prev_header != 0 {
            let tables = self.tables.as_ref().unwrap();
            if self.literals_only
                || encodable_size(&tables.literals, &literal_freq) == usize::MAX
                || encodable_size(&tables.distances, distance_freq) == usize::MAX
            {
                self.end_previous();
                self.literals_only = false;
            }
        }

        let extra = extra_size(&literal_freq, distance_freq);
        let stored = (input.len() + 5) * 8;
        let fixed = 3 + FIXED.bits(&literal_freq, distance_freq) + extra;
        let small = tokens.values.len() + usize::from(sync) < MAX_FIXED_TOKENS;

        if self.prev_header != 0 {
            let tables = self.tables.as_ref().unwrap();
            let estimated = self.prev_header
                + estimated_bits(tokens, extra, if sync { Sync::Yes } else { Sync::No });
            let estimate_penalty = usize::from(tables.literals[END_OF_BLOCK].len)
                + (estimated >> LOG_NEW_TABLE_PENALTY);
            let new_size = estimated + estimate_penalty;
            let reuse_size = tables.bits(&literal_freq, distance_freq) + extra;
            let size = if new_size < reuse_size {
                self.end_previous();
                new_size
            } else {
                reuse_size
            };

            if stored <= size {
                self.stored(input);
                return;
            }
            if small && fixed + 7 < size {
                self.fixed(tokens);
                return;
            }
        }

        if self.prev_header == 0 {
            let tables = Trees {
                literals: codebook(&literal_freq, 15),
                distances: codebook(distance_freq, 15),
            };
            let header = Header::new(
                &tables,
                literal_freq.iter().rposition(|&n| n != 0).unwrap() + 1,
                distance_freq.iter().rposition(|&n| n != 0).unwrap() + 1,
            );
            let size = header.size + tables.bits(&literal_freq, distance_freq) + extra;
            if small && fixed <= size {
                if stored <= fixed {
                    self.stored(input);
                } else {
                    self.fixed(tokens);
                }
                return;
            }
            if stored <= size {
                self.stored(input);
                return;
            }
            header.write(&mut self.bits);
            self.tables = Some(tables);
            self.literals_only = false;
            if !sync {
                self.prev_header = header.size;
            }
        }

        if sync {
            self.prev_header = 0;
        }
        self.tables.as_ref().unwrap().write(
            &mut self.bits,
            tokens,
            if sync { EndBlock::Yes } else { EndBlock::No },
        );
    }

    #[expect(
        clippy::unwrap_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub(super) fn huffman_only(&mut self, input: &[u8], sync: Sync) {
        let sync = matches!(sync, Sync::Yes);
        let mut freq = [0; LITERAL_COUNT];
        for &byte in input {
            freq[usize::from(byte)] += 1;
        }

        // Go quickly rejects inputs with an approximately uniform histogram.
        if input.len() > 1024 {
            let average = input.len() as f64 / 256.0;
            let limit = (input.len() * 2) as f64;
            let spread: f64 = freq[..256]
                .iter()
                .map(|&n| {
                    let difference = f64::from(n) - average;
                    difference * difference
                })
                .sum();
            if spread < limit {
                self.stored(input);
                return;
            }
        }

        freq[END_OF_BLOCK] = 1;
        let literals = codebook(&freq, 15);
        let estimated = bit_size(&literals, &freq)
            + if self.prev_header == 0 {
                70 * 8
            } else {
                self.prev_header
            };
        let estimated = estimated + (estimated >> LOG_NEW_TABLE_PENALTY);
        if (input.len() + 5) * 8 <= estimated {
            self.stored(input);
            return;
        }

        if self.prev_header != 0 {
            let tables = self.tables.as_ref().unwrap();
            if estimated < encodable_size(&tables.literals, &freq[..256]) {
                self.end_previous();
            }
        }
        if self.prev_header == 0 {
            let mut distances = [Code::NONE; DISTANCE_COUNT];
            distances[0] = Code::new(0, 1);
            let tables = Trees {
                literals,
                distances,
            };
            let header = Header::new(&tables, END_OF_BLOCK + 1, 1);
            header.write(&mut self.bits);
            self.prev_header = header.size;
            self.tables = Some(tables);
            self.literals_only = true;
        }

        let tables = self.tables.as_ref().unwrap();
        for &byte in input {
            self.bits.code(tables.literals[usize::from(byte)]);
        }
        if sync {
            self.end_previous();
            self.literals_only = false;
        }
    }
}

fn estimated_bits(tokens: &Tokens, extra: usize, sync: Sync) -> usize {
    let sync = matches!(sync, Sync::Yes);
    let mut shannon = 0.0;
    let inv_total = 1.0 / (tokens.values.len() + usize::from(sync)) as f32;
    for &v in &tokens.literals[..END_OF_BLOCK] {
        shannon = add_entropy(shannon, v, inv_total);
    }
    shannon += 15.0; // Estimated cost of the end-of-block symbol.
    for &v in &tokens.literals[LENGTH_START..] {
        shannon = add_entropy(shannon, v, inv_total);
    }

    let matches: usize = tokens.distances.iter().map(|&v| usize::from(v)).sum();
    let inv_total = 1.0 / matches as f32;
    for &v in &tokens.distances {
        shannon = add_entropy(shannon, v, inv_total);
    }
    shannon as usize + extra
}

fn add_entropy(shannon: f32, frequency: u16, inv_total: f32) -> f32 {
    if frequency == 0 {
        return shannon;
    }
    let n = f32::from(frequency);
    let bits = (n * inv_total).to_bits();
    let exponent = ((bits >> 23) & 255) as i32 - 128;
    let mantissa = f32::from_bits((bits & 0x807f_ffff) + (127 << 23));
    // The Go arm64 compiler fuses these operations. Make the rounding
    // explicit so that table reuse matches the reference on every host.
    let approx = (-0.344_848_43_f32)
        .mul_add(mantissa, 2.024_665_8)
        .mul_add(mantissa, -0.674_877_6);
    let cost = (-(exponent as f32 + approx)).clamp(1.0, 15.0);
    cost.mul_add(n, shannon)
}
