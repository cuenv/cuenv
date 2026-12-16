//! High-speed string and CUE label interning with package-scoped hidden fields.

use std::fmt;
use std::hash::BuildHasher;

use rustc_hash::{FxBuildHasher, FxHashMap};

/// Package identifier used to scope hidden fields (`_foo`) and hidden definitions (`_#foo`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PkgId(pub u32);

impl PkgId {
    /// Default root/unnamed package identifier.
    pub const ROOT: Self = Self(0);

    /// Creates a [`PkgId`] from a raw `u32`.
    #[inline]
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the underlying `u32` value.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl Default for PkgId {
    fn default() -> Self {
        Self::ROOT
    }
}

/// Compact handle for an interned string stored in an [`Interner`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrId(pub u32);

impl StrId {
    /// Sentinel identifier for an invalid string handle.
    pub const INVALID: Self = Self(u32::MAX);

    /// Creates a [`StrId`] from a raw `u32`.
    #[inline]
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the underlying `u32` value.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Returns the index as `usize`.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Classification of a CUE field label or binding identifier.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LabelKind {
    /// Regular exported data field (`foo`, `"bar"`, `"_quoted"`).
    Regular = 0,
    /// Definition (`#Foo`), closed recursively and not emitted as data.
    Definition = 1,
    /// Package-private hidden field (`_foo`), scoped to a [`PkgId`].
    Hidden = 2,
    /// Package-private hidden definition (`_#Foo`), scoped to a [`PkgId`].
    HiddenDefinition = 3,
    /// Dynamic or pattern index constraint (`[pattern]`).
    Index = 4,
    /// Local `let` binding (`let x = ...`).
    Let = 5,
    /// Field/label alias (`X=label: val`).
    Alias = 6,
}

impl LabelKind {
    /// Returns `true` if this is a definition (`#...` or `_#...`).
    #[inline]
    #[must_use]
    pub const fn is_definition(self) -> bool {
        matches!(self, Self::Definition | Self::HiddenDefinition)
    }

    /// Returns `true` if this is a package-private hidden label (`_...` or `_#...`).
    #[inline]
    #[must_use]
    pub const fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden | Self::HiddenDefinition)
    }

    /// Returns `true` if this is a regular data field.
    #[inline]
    #[must_use]
    pub const fn is_regular(self) -> bool {
        matches!(self, Self::Regular)
    }

    /// Returns `true` if this label is visible across package boundaries.
    #[inline]
    #[must_use]
    pub const fn is_exported(self) -> bool {
        matches!(self, Self::Regular | Self::Definition)
    }

    #[inline]
    const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            0 => Some(Self::Regular),
            1 => Some(Self::Definition),
            2 => Some(Self::Hidden),
            3 => Some(Self::HiddenDefinition),
            4 => Some(Self::Index),
            5 => Some(Self::Let),
            6 => Some(Self::Alias),
            _ => None,
        }
    }
}

const KIND_SHIFT: u32 = 29;
const PAYLOAD_MASK: u32 = (1 << KIND_SHIFT) - 1;
const INVALID_KIND_BITS: u32 = 7;

/// Packed 32-bit CUE label identifier encoding both [`LabelKind`] and payload index.
///
/// Layout:
/// - Bits `29..32`: [`LabelKind`] (`0..=6`; `7` indicates [`LabelId::INVALID`]).
/// - Bits `0..29`: [`StrId`] for non-hidden labels, or hidden-entry index for
///   [`LabelKind::Hidden`] / [`LabelKind::HiddenDefinition`] (preserving [`PkgId`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LabelId(u32);

impl LabelId {
    /// Sentinel invalid [`LabelId`].
    pub const INVALID: Self = Self(u32::MAX);

    #[inline]
    const fn pack(kind: LabelKind, payload: u32) -> Self {
        debug_assert!(payload <= PAYLOAD_MASK);
        Self(((kind as u32) << KIND_SHIFT) | (payload & PAYLOAD_MASK))
    }

    /// Returns the raw packed `u32`.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Returns `true` if this is not [`LabelId::INVALID`].
    #[inline]
    #[must_use]
    pub const fn is_valid(self) -> bool {
        (self.0 >> KIND_SHIFT) != INVALID_KIND_BITS
    }

    /// Returns the [`LabelKind`] encoded in the top 3 bits.
    #[inline]
    #[must_use]
    #[expect(
        clippy::panic,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub const fn kind(self) -> LabelKind {
        match LabelKind::from_bits(self.0 >> KIND_SHIFT) {
            Some(kind) => kind,
            None => panic!("invalid LabelId"),
        }
    }

    #[inline]
    const fn payload(self) -> u32 {
        self.0 & PAYLOAD_MASK
    }

    /// Returns `true` if this label is a definition (`#...` or `_#...`).
    #[inline]
    #[must_use]
    pub const fn is_definition(self) -> bool {
        self.kind().is_definition()
    }

    /// Returns `true` if this label is package-hidden (`_...` or `_#...`).
    #[inline]
    #[must_use]
    pub const fn is_hidden(self) -> bool {
        self.kind().is_hidden()
    }

    /// Returns `true` if this label is a regular data field.
    #[inline]
    #[must_use]
    pub const fn is_regular(self) -> bool {
        self.kind().is_regular()
    }

    /// Returns `true` if this label is exported across packages (`Regular` or `Definition`).
    #[inline]
    #[must_use]
    pub const fn is_exported(self) -> bool {
        self.kind().is_exported()
    }
}

impl fmt::Display for LabelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_valid() {
            write!(f, "label({:?}:{})", self.kind(), self.payload())
        } else {
            f.write_str("<invalid-label>")
        }
    }
}

/// Trait for interning strings and package-scoped CUE labels.
pub trait Interner: Send + Sync {
    /// Interns an arbitrary string slice and returns its canonical [`StrId`].
    fn intern_str(&mut self, s: &str) -> StrId;
    /// Resolves a [`StrId`] back to its `&str`.
    fn resolve_str(&self, id: StrId) -> &str;
    /// Interns a CUE label with its [`LabelKind`] and optional package scope.
    ///
    /// For [`LabelKind::Hidden`] and [`LabelKind::HiddenDefinition`], `pkg`
    /// scopes the resulting [`LabelId`] so `_foo` in package A differs from
    /// `_foo` in package B. Non-hidden labels ignore `pkg` and are globally canonical.
    fn intern_label(&mut self, name: &str, kind: LabelKind, pkg: Option<PkgId>) -> LabelId;
    /// Resolves a [`LabelId`] back to its label string.
    fn resolve(&self, id: LabelId) -> &str;
    /// Returns the [`LabelKind`] of `id`.
    fn label_kind(&self, id: LabelId) -> LabelKind;
    /// Returns the owning [`PkgId`] if `id` is a hidden label, or `None` otherwise.
    fn label_pkg(&self, id: LabelId) -> Option<PkgId>;
    /// Returns the underlying [`StrId`] for `id`.
    fn label_str_id(&self, id: LabelId) -> StrId;
    /// Returns `true` if `id` is a definition (`#...` or `_#...`).
    fn is_definition(&self, id: LabelId) -> bool;
    /// Returns `true` if `id` is hidden (`_...` or `_#...`).
    fn is_hidden(&self, id: LabelId) -> bool;
    /// Returns `true` if `id` is a regular data field.
    fn is_regular(&self, id: LabelId) -> bool;
    /// Returns `true` if `id` is exported across package boundaries.
    fn is_exported(&self, id: LabelId) -> bool;
    /// Convenience method for interning a package-scoped hidden label (`_foo` or `_#foo`).
    fn pkg_hidden_label(&mut self, pkg: PkgId, name: &str) -> LabelId;
}

const EMPTY_BUCKET: u32 = u32::MAX;

/// Fast [`Interner`] backed by `rustc-hash` and a single contiguous arena `String` buffer.
#[derive(Clone, Debug)]
pub struct FxInterner {
    buf: String,
    spans: Vec<(u32, u32)>,
    hashes: Vec<u64>,
    buckets: Vec<u32>,
    hidden_entries: Vec<(StrId, PkgId)>,
    hidden_map: FxHashMap<(StrId, PkgId), u32>,
}

impl FxInterner {
    /// Creates a new [`FxInterner`] with default capacity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(64)
    }

    /// Creates a new [`FxInterner`] pre-sized for `expected_strings` unique strings.
    #[must_use]
    pub fn with_capacity(expected_strings: usize) -> Self {
        let bucket_cap = (expected_strings.max(16) * 2).next_power_of_two();
        Self {
            buf: String::with_capacity(expected_strings * 16),
            spans: Vec::with_capacity(expected_strings),
            hashes: Vec::with_capacity(expected_strings),
            buckets: vec![EMPTY_BUCKET; bucket_cap],
            hidden_entries: Vec::new(),
            hidden_map: FxHashMap::default(),
        }
    }

    /// Returns the number of unique interned strings.
    #[inline]
    #[must_use]
    pub fn str_count(&self) -> usize {
        self.spans.len()
    }

    /// Returns the number of unique package-scoped hidden labels.
    #[inline]
    #[must_use]
    pub fn hidden_label_count(&self) -> usize {
        self.hidden_entries.len()
    }

    #[inline]
    #[expect(
        clippy::unused_self,
        reason = "kept for readability or API shape; see the lint's documentation"
    )]
    fn hash_str(&self, s: &str) -> u64 {
        FxBuildHasher.hash_one(s)
    }

    #[inline]
    fn str_at(&self, idx: u32) -> &str {
        let (start, len) = self.spans[idx as usize];
        let start = start as usize;
        let end = start + len as usize;
        &self.buf[start..end]
    }

    fn rehash(&mut self) {
        let new_cap = (self.buckets.len() * 2).max(32);
        let mask = new_cap - 1;
        let mut new_buckets = vec![EMPTY_BUCKET; new_cap];
        for (idx, &hash) in self.hashes.iter().enumerate() {
            let mut slot = usize::try_from(hash).unwrap_or(usize::MAX) & mask;
            while new_buckets[slot] != EMPTY_BUCKET {
                slot = (slot + 1) & mask;
            }
            new_buckets[slot] = u32::try_from(idx).unwrap_or(u32::MAX);
        }
        self.buckets = new_buckets;
    }
}

impl Default for FxInterner {
    fn default() -> Self {
        Self::new()
    }
}

impl Interner for FxInterner {
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn intern_str(&mut self, s: &str) -> StrId {
        let hash = self.hash_str(s);
        let mask = self.buckets.len() - 1;
        let mut slot = usize::try_from(hash).unwrap_or(usize::MAX) & mask;
        loop {
            let entry = self.buckets[slot];
            if entry == EMPTY_BUCKET {
                break;
            }
            if self.hashes[entry as usize] == hash && self.str_at(entry) == s {
                return StrId::new(entry);
            }
            slot = (slot + 1) & mask;
        }

        if (self.spans.len() + 1) * 10 >= self.buckets.len() * 7 {
            self.rehash();
            let new_mask = self.buckets.len() - 1;
            slot = usize::try_from(hash).unwrap_or(usize::MAX) & new_mask;
            while self.buckets[slot] != EMPTY_BUCKET {
                slot = (slot + 1) & new_mask;
            }
        }

        let id = self.spans.len();
        assert!(
            id <= PAYLOAD_MASK as usize,
            "interner string capacity exceeded"
        );
        let start = u32::try_from(self.buf.len()).expect("interner string buffer > 4 GiB");
        let len = u32::try_from(s.len()).expect("interned string > 4 GiB");
        self.buf.push_str(s);
        self.spans.push((start, len));
        self.hashes.push(hash);
        self.buckets[slot] = u32::try_from(id).unwrap_or(u32::MAX);
        StrId::new(u32::try_from(id).unwrap_or(u32::MAX))
    }

    #[inline]
    fn resolve_str(&self, id: StrId) -> &str {
        self.str_at(id.raw())
    }

    fn intern_label(&mut self, name: &str, kind: LabelKind, pkg: Option<PkgId>) -> LabelId {
        let str_id = self.intern_str(name);
        if kind.is_hidden() {
            let pkg_id = pkg.unwrap_or(PkgId::ROOT);
            if let Some(&idx) = self.hidden_map.get(&(str_id, pkg_id)) {
                return LabelId::pack(kind, idx);
            }
            let idx = self.hidden_entries.len();
            assert!(
                idx <= PAYLOAD_MASK as usize,
                "interner hidden-label capacity exceeded"
            );
            let idx = u32::try_from(idx).unwrap_or(u32::MAX);
            self.hidden_entries.push((str_id, pkg_id));
            self.hidden_map.insert((str_id, pkg_id), idx);
            LabelId::pack(kind, idx)
        } else {
            LabelId::pack(kind, str_id.raw())
        }
    }

    #[inline]
    fn resolve(&self, id: LabelId) -> &str {
        self.resolve_str(self.label_str_id(id))
    }

    #[inline]
    fn label_kind(&self, id: LabelId) -> LabelKind {
        id.kind()
    }

    #[inline]
    fn label_pkg(&self, id: LabelId) -> Option<PkgId> {
        if id.is_hidden() {
            Some(self.hidden_entries[id.payload() as usize].1)
        } else {
            None
        }
    }

    #[inline]
    fn label_str_id(&self, id: LabelId) -> StrId {
        if id.is_hidden() {
            self.hidden_entries[id.payload() as usize].0
        } else {
            StrId::new(id.payload())
        }
    }

    #[inline]
    fn is_definition(&self, id: LabelId) -> bool {
        id.is_definition()
    }

    #[inline]
    fn is_hidden(&self, id: LabelId) -> bool {
        id.is_hidden()
    }

    #[inline]
    fn is_regular(&self, id: LabelId) -> bool {
        id.is_regular()
    }

    #[inline]
    fn is_exported(&self, id: LabelId) -> bool {
        id.is_exported()
    }

    #[inline]
    fn pkg_hidden_label(&mut self, pkg: PkgId, name: &str) -> LabelId {
        let kind = if name.starts_with("_#") {
            LabelKind::HiddenDefinition
        } else {
            LabelKind::Hidden
        };
        self.intern_label(name, kind, Some(pkg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_str_dedup_and_rehash() {
        let mut interner = FxInterner::with_capacity(4);
        let mut ids = Vec::new();
        for i in 0..200 {
            let s = format!("field_{i}");
            let a = interner.intern_str(&s);
            let b = interner.intern_str(&s);
            assert_eq!(a, b);
            ids.push((a, s));
        }
        assert_eq!(interner.str_count(), 200);
        for (id, expected) in ids {
            assert_eq!(interner.resolve_str(id), expected);
        }
    }

    #[test]
    fn hidden_labels_are_package_scoped_and_regular_labels_canonical() {
        let mut interner = FxInterner::new();
        let pkg_a = PkgId::new(1);
        let pkg_b = PkgId::new(2);

        // Regular & Definition labels ignore package scope.
        let r1 = interner.intern_label("name", LabelKind::Regular, Some(pkg_a));
        let r2 = interner.intern_label("name", LabelKind::Regular, Some(pkg_b));
        let r3 = interner.intern_label("name", LabelKind::Regular, None);
        assert_eq!(r1, r2);
        assert_eq!(r1, r3);
        assert!(interner.is_regular(r1));
        assert!(interner.is_exported(r1));
        assert!(!interner.is_definition(r1));
        assert!(!interner.is_hidden(r1));
        assert_eq!(interner.label_pkg(r1), None);
        assert_eq!(interner.resolve(r1), "name");

        let d1 = interner.intern_label("#Config", LabelKind::Definition, Some(pkg_a));
        let d2 = interner.intern_label("#Config", LabelKind::Definition, Some(pkg_b));
        assert_eq!(d1, d2);
        assert!(interner.is_definition(d1));
        assert!(interner.is_exported(d1));
        assert!(!interner.is_regular(d1));
        assert!(!interner.is_hidden(d1));

        // Hidden fields `_secret` and `_#Schema` are distinct across packages.
        let ha = interner.pkg_hidden_label(pkg_a, "_secret");
        let hb = interner.pkg_hidden_label(pkg_b, "_secret");
        let ha_again = interner.intern_label("_secret", LabelKind::Hidden, Some(pkg_a));
        assert_ne!(ha, hb);
        assert_eq!(ha, ha_again);
        assert_eq!(interner.resolve(ha), "_secret");
        assert_eq!(interner.resolve(hb), "_secret");
        assert_eq!(interner.label_kind(ha), LabelKind::Hidden);
        assert_eq!(interner.label_pkg(ha), Some(pkg_a));
        assert_eq!(interner.label_pkg(hb), Some(pkg_b));
        assert!(interner.is_hidden(ha));
        assert!(!interner.is_definition(ha));
        assert!(!interner.is_exported(ha));
        assert!(!interner.is_regular(ha));

        let hda = interner.pkg_hidden_label(pkg_a, "_#Internal");
        let hdb = interner.pkg_hidden_label(pkg_b, "_#Internal");
        assert_ne!(hda, hdb);
        assert_eq!(interner.label_kind(hda), LabelKind::HiddenDefinition);
        assert!(interner.is_hidden(hda));
        assert!(interner.is_definition(hda));
        assert!(!interner.is_exported(hda));
        assert_eq!(interner.label_pkg(hda), Some(pkg_a));
        assert_eq!(interner.label_pkg(hdb), Some(pkg_b));

        // Let, Alias, Index kinds preserve kind bit layout.
        let let_id = interner.intern_label("x", LabelKind::Let, None);
        let alias_id = interner.intern_label("X", LabelKind::Alias, None);
        let idx_id = interner.intern_label("string", LabelKind::Index, None);
        assert_eq!(interner.label_kind(let_id), LabelKind::Let);
        assert_eq!(interner.label_kind(alias_id), LabelKind::Alias);
        assert_eq!(interner.label_kind(idx_id), LabelKind::Index);
        assert!(!interner.is_exported(let_id));
        assert!(!interner.is_exported(alias_id));
        assert!(!interner.is_exported(idx_id));

        // Quoted "_foo" is Regular (unscoped & exported), unlike identifier _foo.
        let quoted_underscore = interner.intern_label("_foo", LabelKind::Regular, Some(pkg_a));
        let hidden_underscore = interner.intern_label("_foo", LabelKind::Hidden, Some(pkg_a));
        assert_ne!(quoted_underscore, hidden_underscore);
        assert!(interner.is_regular(quoted_underscore));
        assert!(interner.is_exported(quoted_underscore));
        assert_eq!(interner.label_pkg(quoted_underscore), None);
        assert!(!LabelId::INVALID.is_valid());
    }
}
