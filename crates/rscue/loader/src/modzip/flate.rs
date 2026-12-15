// Copyright 2009, 2016, 2026 The Go Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license in flate/LICENSE.

//! Raw DEFLATE as written by Go 1.27.4's level-5 compressor.

mod huffman;
mod lz;

use crate::modzip::flate::huffman::Sync;
use huffman::{BlockWriter, distance_code, length_code};
use lz::MatchFinder;

const BLOCK_SIZE: usize = u16::MAX as usize;
const MAX_MATCH_LENGTH: usize = 258;
const END_OF_BLOCK: usize = 256;
const LENGTH_START: usize = END_OF_BLOCK + 1;
const LITERAL_COUNT: usize = LENGTH_START + 29;
const DISTANCE_COUNT: usize = 30;

/// Compress a file as if written to a Go level-5 writer and then closed.
#[must_use]
pub fn deflate(input: &[u8]) -> Vec<u8> {
    let mut writer = BlockWriter::default();
    let mut block_end = 0;
    let mut finder = None;
    let mut tokens = Tokens::new();
    for block in input.chunks(BLOCK_SIZE) {
        block_end += block.len();
        let sync = block_end == input.len();
        match block.len() {
            0..=32 => writer.stored(block),
            33..=127 => writer.huffman_only(block, if sync { Sync::Yes } else { Sync::No }),
            _ => {
                finder
                    .get_or_insert_with(|| MatchFinder::new(input))
                    .encode(block_end, &mut tokens);
                if tokens.values.is_empty() {
                    writer.stored(block);
                } else if tokens.values.len() > block.len() - (block.len() >> 4) {
                    writer.huffman_only(block, if sync { Sync::Yes } else { Sync::No });
                } else {
                    writer.dynamic(&tokens, block, if sync { Sync::Yes } else { Sync::No });
                }
                tokens.clear();
            }
        }
    }
    writer.finish()
}

#[derive(Clone, Copy)]
enum Token {
    Literal(u8),
    Match {
        len: u16,
        distance: u16,
        length_code: u8,
        distance_code: u8,
    },
}

struct Tokens {
    values: Vec<Token>,
    literals: [u16; LITERAL_COUNT],
    distances: [u16; DISTANCE_COUNT],
}

impl Tokens {
    fn new() -> Self {
        Self {
            values: Vec::new(),
            literals: [0; LITERAL_COUNT],
            distances: [0; DISTANCE_COUNT],
        }
    }

    fn clear(&mut self) {
        self.values.clear();
        self.literals.fill(0);
        self.distances.fill(0);
    }

    fn add_literals(&mut self, bytes: &[u8]) {
        self.values.reserve(bytes.len());
        for &byte in bytes {
            self.values.push(Token::Literal(byte));
            self.literals[usize::from(byte)] += 1;
        }
    }

    fn add_match(&mut self, mut len: usize, distance: u16) {
        let dc = distance_code(distance);
        while len != 0 {
            let chunk = match len {
                0..=MAX_MATCH_LENGTH => len,
                // Leave at least three bytes to represent the remainder.
                259..=261 => MAX_MATCH_LENGTH - 3,
                _ => MAX_MATCH_LENGTH,
            };
            len -= chunk;
            let lc = length_code(u16::try_from(chunk).unwrap_or(u16::MAX));
            self.literals[LENGTH_START + lc] += 1;
            self.distances[dc] += 1;
            self.values.push(Token::Match {
                len: u16::try_from(chunk).unwrap_or(u16::MAX),
                distance,
                length_code: u8::try_from(lc).unwrap_or(u8::MAX),
                distance_code: u8::try_from(dc).unwrap_or(u8::MAX),
            });
        }
    }
}
