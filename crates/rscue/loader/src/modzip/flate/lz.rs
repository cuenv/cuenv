// Copyright 2016, 2026 The Go Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license in LICENSE.

// The level-5 match finder from Go's compress/flate level5.go and deflatefast.go.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "byte-exact port of Go's compress/flate: its integer arithmetic wraps and narrows by design"
)]

use super::{BLOCK_SIZE, MAX_MATCH_LENGTH, Tokens};

const TABLE_BITS: u32 = 15;
const TABLE_SIZE: usize = 1 << TABLE_BITS;
const MAX_DISTANCE: i32 = 1 << 15;
const HISTORY_CAPACITY: usize = BLOCK_SIZE * 5;
const RESET_OFFSET: i32 = i32::MAX - HISTORY_CAPACITY as i32 - BLOCK_SIZE as i32;
const INPUT_MARGIN: i32 = 11;

#[derive(Clone, Copy, Default)]
struct LongEntry {
    latest: i32,
    previous: i32,
}

struct Matches {
    short: Vec<i32>,
    long: Vec<LongEntry>,
}

impl Matches {
    fn insert_short(&mut self, word: u64, offset: i32) {
        self.short[hash_short(word)] = offset;
    }

    fn insert_long(&mut self, word: u64, offset: i32) {
        let entry = &mut self.long[hash_long(word)];
        entry.previous = entry.latest;
        entry.latest = offset;
    }

    fn insert(&mut self, word: u64, offset: i32) {
        self.insert_short(word, offset);
        self.insert_long(word, offset);
    }
}

pub(super) struct MatchFinder<'a> {
    input: &'a [u8],
    history_start: usize,
    history_end: usize,
    base: i32,
    matches: Matches,
}

impl<'a> MatchFinder<'a> {
    pub(super) fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            history_start: 0,
            history_end: 0,
            base: BLOCK_SIZE as i32,
            matches: Matches {
                short: vec![0; TABLE_SIZE],
                long: vec![LongEntry::default(); TABLE_SIZE],
            },
        }
    }

    pub(super) fn encode(&mut self, block_end: usize, tokens: &mut Tokens) {
        let mut history_len = self.history_end - self.history_start;
        if self.base >= RESET_OFFSET {
            self.rebase(history_len as i32);
        }
        if block_end - self.history_start > HISTORY_CAPACITY {
            // Go compacts its history to the last 32 KiB. The full input is
            // already available here, so advance the start of the slice.
            let shift = history_len - MAX_DISTANCE as usize;
            self.history_start += shift;
            self.base += shift as i32;
            history_len -= shift;
        }
        self.history_end = block_end;

        let src = &self.input[self.history_start..block_end];
        let base = self.base;
        let matches = &mut self.matches;
        let mut s = history_len as i32;
        let mut next_emit = s;
        let s_limit = src.len() as i32 - INPUT_MARGIN;
        let mut word = load64(src, s);

        'find_matches: loop {
            let mut next_s = s;
            let (mut t, mut len) = 'search: loop {
                s = next_s;
                next_s = s + 1 + ((s - next_emit) >> 6);
                if next_s > s_limit {
                    break 'find_matches;
                }

                let short = matches.short[hash_short(word)] - base;
                let long = matches.long[hash_long(word)];
                let next_word = load64(src, next_s);
                matches.insert(word, s + base);

                let latest = long.latest - base;
                let previous = long.previous - base;
                if s - latest < MAX_DISTANCE {
                    if load32(src, latest) == word as u32 {
                        matches.insert(next_word, next_s + base);
                        if s - previous < MAX_DISTANCE && load32(src, previous) == word as u32 {
                            let len = limited_match(src, s, latest);
                            let previous_len = limited_match(src, s, previous);
                            if previous_len > len {
                                break (previous, previous_len);
                            }
                            break (latest, len);
                        }
                        break (latest, 0);
                    }
                    if s - previous < MAX_DISTANCE && load32(src, previous) == word as u32 {
                        matches.insert(next_word, next_s + base);
                        break (previous, 0);
                    }
                }

                if s - short < MAX_DISTANCE && load32(src, short) == word as u32 {
                    let len = limited_match(src, s, short);
                    let next_long = matches.long[hash_long(next_word)];
                    matches.insert(next_word, next_s + base);

                    // Check the next position before accepting the short match.
                    let latest = next_long.latest - base;
                    if next_s - latest < MAX_DISTANCE {
                        for candidate in [latest, next_long.previous - base] {
                            if next_s - candidate < MAX_DISTANCE
                                && load32(src, candidate) == next_word as u32
                            {
                                let next_len = limited_match(src, next_s, candidate);
                                if next_len > len {
                                    s = next_s;
                                    break 'search (candidate, next_len);
                                }
                            }
                        }
                    }
                    break (short, len);
                }

                word = next_word;
            };

            if len == 0 {
                len = 4 + match_len(MatchLenArgs {
                    src,
                    s: s + 4,
                    t: t + 4,
                    end: src.len() as i32,
                });
            } else if len == MAX_MATCH_LENGTH as i32 {
                len += match_len(MatchLenArgs {
                    src,
                    s: s + len,
                    t: t + len,
                    end: src.len() as i32,
                });
            }

            // Try to extend the match by probing its end. Skip two bytes in
            // the alternate candidate and recover them by extending backwards.
            if len < 30 && s + len < s_limit {
                let end_word = load64(src, s + len);
                let t2 = matches.long[hash_long(end_word)].latest - base - len + 2;
                let s2 = s + 2;
                let distance = s2 - t2;
                if t2 >= 0 && (1..MAX_DISTANCE).contains(&distance) {
                    let len2 = match_len(MatchLenArgs {
                        src,
                        s: s2,
                        t: t2,
                        end: src.len() as i32,
                    });
                    if len2 > len {
                        t = t2;
                        len = len2;
                        s = s2;
                    }
                }
            }

            while t > 0 && s > next_emit && src[t as usize - 1] == src[s as usize - 1] {
                t -= 1;
                s -= 1;
                len += 1;
            }

            tokens.add_literals(&src[next_emit as usize..s as usize]);
            tokens.add_match(len as usize, (s - t) as u16);
            s += len;
            next_emit = s;
            if next_s >= s {
                s = next_s + 1;
            }
            if s >= s_limit {
                break;
            }

            // Update a sparse subset of the hashes within the match.
            let mut i = s - len + 1;
            if i < s - 1 {
                let word = load64(src, i);
                matches.insert(word, i + base);
                matches.insert_long(word >> 8, i + base + 1);
                matches.insert_short(word >> 16, i + base + 2);

                i += 4;
                while i < s - 1 {
                    let word = load64(src, i);
                    matches.insert_long(word, i + base);
                    matches.insert_short(word >> 8, i + base + 1);
                    i += 3;
                }
            }

            let previous_word = load64(src, s - 1);
            matches.insert(previous_word, s + base - 1);
            word = previous_word >> 8;
        }

        // An all-literal block is written raw without constructing tokens.
        if !tokens.values.is_empty() {
            tokens.add_literals(&src[next_emit as usize..]);
        }
    }

    fn rebase(&mut self, history_len: i32) {
        let min_offset = self.base + history_len - MAX_DISTANCE;
        let shift = self.base - MAX_DISTANCE;
        let adjust = |offset| {
            if offset <= min_offset {
                0
            } else {
                offset - shift
            }
        };
        for offset in &mut self.matches.short {
            *offset = adjust(*offset);
        }
        for entry in &mut self.matches.long {
            entry.latest = adjust(entry.latest);
            entry.previous = if entry.latest == 0 {
                0
            } else {
                adjust(entry.previous)
            };
        }
        self.base = MAX_DISTANCE;
    }
}

fn hash_short(word: u64) -> usize {
    ((word as u32).wrapping_mul(2_654_435_761) >> (32 - TABLE_BITS)) as usize
}

fn hash_long(word: u64) -> usize {
    ((word << 8).wrapping_mul(58_295_818_150_454_627) >> (64 - TABLE_BITS)) as usize
}

#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn load32(src: &[u8], i: i32) -> u32 {
    let i = i as usize;
    u32::from_le_bytes(src[i..i + 4].try_into().unwrap())
}

#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn load64(src: &[u8], i: i32) -> u64 {
    let i = i as usize;
    u64::from_le_bytes(src[i..i + 8].try_into().unwrap())
}

fn limited_match(src: &[u8], s: i32, t: i32) -> i32 {
    let end = (s + MAX_MATCH_LENGTH as i32).min(src.len() as i32);
    4 + match_len(MatchLenArgs {
        src,
        s: s + 4,
        t: t + 4,
        end,
    })
}

struct MatchLenArgs<'a0> {
    src: &'a0 [u8],
    s: i32,
    t: i32,
    end: i32,
}

fn match_len(
    MatchLenArgs {
        src,
        mut s,
        mut t,
        end,
    }: MatchLenArgs<'_>,
) -> i32 {
    let start = s;
    while end - s >= 8 {
        let difference = load64(src, s) ^ load64(src, t);
        if difference != 0 {
            return s - start + (difference.trailing_zeros() >> 3) as i32;
        }
        s += 8;
        t += 8;
    }
    while s < end && src[s as usize] == src[t as usize] {
        s += 1;
        t += 1;
    }
    s - start
}
