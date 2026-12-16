// Copyright 2018 The Go Authors. All rights reserved.
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file.
// Ported from cuelang.org/go v0.18.0 internal/mod/semver.

//! CUE v0.18.0 semantic versions with a required `v` prefix.
//!
//! A version can omit its minor or patch number. Such shorthands have the
//! same precedence as their zero-filled equivalents and cannot have suffixes.

use std::borrow::Cow;
use std::cmp::Ordering;

/// Ports Go's `semver.IsValid` and reports whether the version is well formed.
#[must_use]
pub fn is_valid(version: &str) -> bool {
    parse(version).is_some()
}

/// Module versions must include all three numbers and omit build metadata.
pub(crate) fn is_canonical(version: &str) -> bool {
    parse(version).is_some_and(|v| v.short.is_empty() && v.build.is_empty())
}

/// Ports Go's `semver.Canonical`, filling omitted numbers and dropping build
/// metadata. Invalid versions have an empty canonical form.
#[must_use]
pub fn canonical(version: &str) -> Cow<'_, str> {
    let Some(parsed) = parse(version) else {
        return Cow::Borrowed("");
    };
    if parsed.short.is_empty() {
        Cow::Borrowed(&version[..version.len() - parsed.build.len()])
    } else {
        Cow::Owned(format!("{version}{}", parsed.short))
    }
}

/// Ports Go's `semver.Major` and returns the `vMAJOR` prefix, or an empty
/// string for an invalid version.
#[must_use]
pub fn major(version: &str) -> &str {
    parse(version).map_or("", |parsed| &version[..=parsed.major.len()])
}

/// Ports Go's `semver.IsMajor`, which reports whether the major prefix equals
/// the original string, including for the empty string.
#[must_use]
pub fn is_major(version: &str) -> bool {
    major(version) == version
}

/// Ports Go's `semver.MajorMinor` and returns the `vMAJOR.MINOR` prefix,
/// filling an omitted minor with zero. Invalid versions return an empty string.
#[must_use]
pub fn major_minor(version: &str) -> Cow<'_, str> {
    let Some(parsed) = parse(version) else {
        return Cow::Borrowed("");
    };
    let prefix_len = 1 + parsed.major.len() + 1 + parsed.minor.len();
    match version.get(..prefix_len) {
        Some(prefix) => Cow::Borrowed(prefix),
        None => Cow::Owned(format!("{version}.0")),
    }
}

/// Ports Go's `semver.Prerelease` and returns the suffix including its leading
/// hyphen, or an empty string when absent or when the version is invalid.
#[must_use]
pub fn prerelease(version: &str) -> &str {
    parse(version).map_or("", |parsed| parsed.prerelease)
}

/// Ports Go's `semver.Build` and returns the suffix including its leading
/// plus sign, or an empty string when absent or when the version is invalid.
#[must_use]
pub fn build(version: &str) -> &str {
    parse(version).map_or("", |parsed| parsed.build)
}

/// Ports Go's `semver.Compare` and orders versions by precedence. Invalid
/// versions compare equal to one another and below all valid versions.
#[must_use]
pub fn compare(left: &str, right: &str) -> Ordering {
    match (parse(left), parse(right)) {
        (Some(left), Some(right)) => compare_numbers(left.major, right.major)
            .then_with(|| compare_numbers(left.minor, right.minor))
            .then_with(|| compare_numbers(left.patch, right.patch))
            .then_with(|| compare_prerelease(left.prerelease, right.prerelease)),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Ports Go's `golang.org/x/mod/semver.Max` and returns the canonical form
/// of the version with greater precedence.
#[must_use]
pub fn max<'a>(left: &'a str, right: &'a str) -> Cow<'a, str> {
    canonical(if compare(left, right).is_gt() {
        left
    } else {
        right
    })
}

/// Ports Go's `semver.Sort`, sorting by precedence and breaking ties by the
/// original strings' lexicographic order.
pub fn sort(versions: &mut [String]) {
    versions.sort_unstable_by(|left, right| compare(left, right).then_with(|| left.cmp(right)));
}

struct Parsed<'a> {
    major: &'a str,
    minor: &'a str,
    patch: &'a str,
    prerelease: &'a str,
    build: &'a str,
    short: &'static str,
}

fn parse(version: &str) -> Option<Parsed<'_>> {
    let (major, rest) = parse_number(version.strip_prefix('v')?)?;
    let mut parsed = Parsed {
        major,
        minor: "0",
        patch: "0",
        prerelease: "",
        build: "",
        short: "",
    };
    if rest.is_empty() {
        parsed.short = ".0.0";
        return Some(parsed);
    }
    let (minor, rest) = parse_number(rest.strip_prefix('.')?)?;
    parsed.minor = minor;
    if rest.is_empty() {
        parsed.short = ".0";
        return Some(parsed);
    }
    let (patch, rest) = parse_number(rest.strip_prefix('.')?)?;
    parsed.patch = patch;

    let build_start = rest.find('+').unwrap_or(rest.len());
    (parsed.prerelease, parsed.build) = rest.split_at(build_start);
    (validate_suffix(parsed.prerelease, '-', Prerelease::Yes)
        && validate_suffix(parsed.build, '+', Prerelease::No))
    .then_some(parsed)
}

fn parse_number(input: &str) -> Option<(&str, &str)> {
    let end = input
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(input.len());
    let (digits, rest) = input.split_at(end);
    (end != 0 && !has_leading_zero(digits)).then_some((digits, rest))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prerelease {
    Yes,
    No,
}

fn validate_suffix(suffix: &str, prefix: char, prerelease: Prerelease) -> bool {
    let prerelease = matches!(prerelease, Prerelease::Yes);
    suffix.is_empty()
        || suffix.strip_prefix(prefix).is_some_and(|identifiers| {
            identifiers.split('.').all(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    && (!prerelease || !has_leading_zero(id) || !is_numeric(id))
            })
        })
}

fn has_leading_zero(digits: &str) -> bool {
    digits.len() > 1 && digits.starts_with('0')
}

fn is_numeric(id: &str) -> bool {
    id.bytes().all(|byte| byte.is_ascii_digit())
}

fn compare_numbers(left: &str, right: &str) -> Ordering {
    // Equal-length decimal numbers without leading zeros sort lexically.
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

fn compare_prerelease(left: &str, right: &str) -> Ordering {
    if left == right {
        return Ordering::Equal;
    }
    let Some(left) = left.strip_prefix('-') else {
        return Ordering::Greater;
    };
    let Some(right) = right.strip_prefix('-') else {
        return Ordering::Less;
    };
    let mut left = left.split('.');
    let mut right = right.split('.');
    loop {
        let (left, right) = match (left.next(), right.next()) {
            (Some(left), Some(right)) => (left, right),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
        };
        if left != right {
            return match (is_numeric(left), is_numeric(right)) {
                (true, true) => compare_numbers(left, right),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => left.cmp(right),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shared test table from CUE v0.18.0's semver_test.go, in sort order.
    const CASES: &[(&str, &str)] = &[
        ("bad", ""),
        ("v1+meta", ""),
        ("v1-alpha.beta.gamma", ""),
        ("v1-pre", ""),
        ("v1-pre+meta", ""),
        ("v1.2+meta", ""),
        ("v1.2-pre", ""),
        ("v1.2-pre+meta", ""),
        ("v1.0.0-alpha", "v1.0.0-alpha"),
        ("v1.0.0-alpha.1", "v1.0.0-alpha.1"),
        ("v1.0.0-alpha.beta", "v1.0.0-alpha.beta"),
        ("v1.0.0-beta", "v1.0.0-beta"),
        ("v1.0.0-beta.2", "v1.0.0-beta.2"),
        ("v1.0.0-beta.11", "v1.0.0-beta.11"),
        ("v1.0.0-rc.1", "v1.0.0-rc.1"),
        ("v1", "v1.0.0"),
        ("v1.0", "v1.0.0"),
        ("v1.0.0", "v1.0.0"),
        ("v1.2", "v1.2.0"),
        ("v1.2.0", "v1.2.0"),
        ("v1.2.3-456", "v1.2.3-456"),
        ("v1.2.3-456.789", "v1.2.3-456.789"),
        ("v1.2.3-456-789", "v1.2.3-456-789"),
        ("v1.2.3-456a", "v1.2.3-456a"),
        ("v1.2.3-pre", "v1.2.3-pre"),
        ("v1.2.3-pre+meta", "v1.2.3-pre"),
        ("v1.2.3-pre.1", "v1.2.3-pre.1"),
        ("v1.2.3-zzz", "v1.2.3-zzz"),
        ("v1.2.3", "v1.2.3"),
        ("v1.2.3+meta", "v1.2.3"),
        ("v1.2.3+meta-pre", "v1.2.3"),
        ("v1.2.3+meta-pre.sha.256a", "v1.2.3"),
    ];

    #[test]
    fn valid_and_canonical() {
        for &(input, expected) in CASES {
            assert_eq!(is_valid(input), !expected.is_empty(), "{input:?}");
            assert_eq!(canonical(input), expected, "{input:?}");
            assert_eq!(is_canonical(input), input == expected, "{input:?}");
        }
    }

    #[test]
    fn major_and_major_minor() {
        for &(input, expected) in CASES {
            let version = expected.split('-').next().unwrap();
            let expected_major = version.split_once('.').map_or("", |(prefix, _)| prefix);
            let expected_major_minor = version.rsplit_once('.').map_or("", |(prefix, _)| prefix);
            assert_eq!(major(input), expected_major, "{input:?}");
            assert_eq!(major_minor(input), expected_major_minor, "{input:?}");
            assert_eq!(is_major(input), input == expected_major, "{input:?}");
        }
        assert!(is_major(""));
    }

    #[test]
    fn prerelease_and_build() {
        for &(input, expected) in CASES {
            let expected_prerelease = expected.find('-').map_or("", |i| &expected[i..]);
            let expected_build = if expected.is_empty() {
                ""
            } else {
                input.find('+').map_or("", |i| &input[i..])
            };
            assert_eq!(prerelease(input), expected_prerelease, "{input:?}");
            assert_eq!(build(input), expected_build, "{input:?}");
        }
    }

    #[test]
    fn compare_and_max() {
        for (i, &(left, left_form)) in CASES.iter().enumerate() {
            for (j, &(right, right_form)) in CASES.iter().enumerate() {
                let expected = if left_form == right_form {
                    Ordering::Equal
                } else {
                    i.cmp(&j)
                };
                assert_eq!(compare(left, right), expected, "{left:?}, {right:?}");
                let expected_max = if expected.is_gt() {
                    left_form
                } else {
                    right_form
                };
                assert_eq!(max(left, right), expected_max, "{left:?}, {right:?}");
            }
        }
    }

    #[test]
    fn sorts_with_lexical_tiebreakers() {
        let expected: Vec<String> = CASES.iter().map(|&(input, _)| input.to_owned()).collect();
        let mut versions = expected.clone();
        versions.reverse();
        sort(&mut versions);
        assert_eq!(versions, expected);
    }

    #[test]
    fn numeric_components_have_no_integer_size_limit() {
        let cases = [
            ("v18446744073709551615", "v18446744073709551616"),
            ("v1.18446744073709551615", "v1.18446744073709551616"),
            ("v1.2.18446744073709551615", "v1.2.18446744073709551616"),
            ("v1.2.3-18446744073709551615", "v1.2.3-18446744073709551616"),
        ];
        for (left, right) in cases {
            assert!(is_valid(left) && is_valid(right));
            assert_eq!(compare(left, right), Ordering::Less);
        }
    }

    #[test]
    fn numeric_prerelease_and_build_have_different_rules() {
        for (version, expected) in [
            ("v01.2.3", false),
            ("v1.02.3", false),
            ("v1.2.03", false),
            ("v1.2.3-01", false),
            ("v1.2.3-01a", true),
            ("v1.2.3+01", true),
            ("v1.2.3-", false),
            ("v1.2.3+", false),
            ("v1.2.3-.a", false),
            ("v1.2.3+a.", false),
            ("v1.2.3+two..parts", false),
            ("v1.2.3+é", false),
        ] {
            assert_eq!(is_valid(version), expected, "{version:?}");
        }
    }
}
