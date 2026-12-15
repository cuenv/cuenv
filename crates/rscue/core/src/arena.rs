//! Typed index and contiguous arena abstractions for AST, HIR, and evaluator vertices.

use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::{Index, IndexMut};

use crate::intern::StrId;
use crate::span::FileId;

/// Strongly typed index into an [`Arena`] or [`SliceArena`].
pub trait Idx: Copy + Clone + Eq + Ord + Hash + fmt::Debug + 'static {
    /// Constructs an index from a `usize` slot offset.
    fn from_usize(idx: usize) -> Self;
    /// Extracts the underlying `usize` slot offset.
    fn index(self) -> usize;
}

impl Idx for u32 {
    #[inline]
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn from_usize(idx: usize) -> Self {
        Self::try_from(idx).expect("arena index exceeds u32::MAX")
    }

    #[inline]
    fn index(self) -> usize {
        self as usize
    }
}

impl Idx for usize {
    #[inline]
    fn from_usize(idx: usize) -> Self {
        idx
    }

    #[inline]
    fn index(self) -> usize {
        self
    }
}

impl Idx for FileId {
    #[inline]
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn from_usize(idx: usize) -> Self {
        Self::new(u32::try_from(idx).expect("FileId index exceeds u32::MAX"))
    }

    #[inline]
    fn index(self) -> usize {
        Self::index(self)
    }
}

impl Idx for StrId {
    #[inline]
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    fn from_usize(idx: usize) -> Self {
        Self::new(u32::try_from(idx).expect("StrId index exceeds u32::MAX"))
    }

    #[inline]
    fn index(self) -> usize {
        Self::index(self)
    }
}

/// Defines a `u32`-backed newtype implementing [`Idx`].
#[macro_export]
macro_rules! define_idx {
    ($(#[$meta:meta])* $vis:vis struct $name:ident;) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        $vis struct $name(pub u32);

        impl $name {
            #[allow(dead_code)]
            #[inline]
            /// Returns the fn.
            pub const fn from_raw(raw: u32) -> Self {
                Self(raw)
            }

            #[allow(dead_code)]
            #[inline]
            /// Returns the fn.
            pub const fn raw(self) -> u32 {
                self.0
            }
        }

        impl $crate::arena::Idx for $name {
            #[inline]
            fn from_usize(idx: usize) -> Self {
                Self(u32::try_from(idx).expect(concat!(stringify!($name), " exceeds u32::MAX")))
            }

            #[inline]
            fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

/// Half-open range `[start, end)` of [`Idx`] handles stored contiguously in a [`SliceArena`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdxRange<I: Idx> {
    /// The start.
    pub start: I,
    /// The end.
    pub end: I,
}

impl<I: Idx> IdxRange<I> {
    /// Creates an [`IdxRange`] spanning `[start, end)`.
    #[inline]
    pub fn new(start: I, end: I) -> Self {
        debug_assert!(start.index() <= end.index());
        Self { start, end }
    }

    /// Returns an empty [`IdxRange`].
    #[inline]
    #[must_use]
    pub fn empty() -> Self {
        let zero = I::from_usize(0);
        Self {
            start: zero,
            end: zero,
        }
    }

    /// Returns the number of elements in the range.
    #[inline]
    pub fn len(self) -> usize {
        self.end.index().saturating_sub(self.start.index())
    }

    /// Returns `true` if the range contains zero elements.
    #[inline]
    pub fn is_empty(self) -> bool {
        self.end.index() <= self.start.index()
    }

    /// Returns an iterator over every [`Idx`] in `[self.start, self.end)`.
    #[inline]
    pub fn iter(self) -> IdxRangeIter<I> {
        IdxRangeIter {
            cur: self.start.index(),
            end: self.end.index(),
            _marker: PhantomData,
        }
    }
}

impl<I: Idx> Default for IdxRange<I> {
    fn default() -> Self {
        Self::empty()
    }
}

/// Iterator yielding consecutive [`Idx`] values across an [`IdxRange`].
#[derive(Clone, Debug)]
pub struct IdxRangeIter<I: Idx> {
    cur: usize,
    end: usize,
    _marker: PhantomData<I>,
}

impl<I: Idx> Iterator for IdxRangeIter<I> {
    type Item = I;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.cur < self.end {
            let idx = I::from_usize(self.cur);
            self.cur += 1;
            Some(idx)
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.end.saturating_sub(self.cur);
        (rem, Some(rem))
    }
}

impl<I: Idx> ExactSizeIterator for IdxRangeIter<I> {}

impl<I: Idx> IntoIterator for IdxRange<I> {
    type Item = I;
    type IntoIter = IdxRangeIter<I>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Typed arena allocating single items indexed by `I`.
pub trait Arena<I: Idx, T> {
    /// Allocates.
    fn alloc(&mut self, value: T) -> I;
    /// Gets.
    fn get(&self, id: I) -> &T;
    /// Gets mut.
    fn get_mut(&mut self, id: I) -> &mut T;
    /// Tries to get.
    fn try_get(&self, id: I) -> Option<&T>;
    /// Tries to get mut.
    fn try_get_mut(&mut self, id: I) -> Option<&mut T>;
    /// Returns the len.
    fn len(&self) -> usize;
    /// Returns whether empty holds.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Clears.
    fn clear(&mut self);
}

/// Typed arena allocating contiguous slices addressable via [`IdxRange<I>`].
pub trait SliceArena<I: Idx, T> {
    /// Allocates slice.
    fn alloc_slice<Iter>(&mut self, iter: Iter) -> IdxRange<I>
    where
        Iter: IntoIterator<Item = T>;

    /// Allocates slice copy.
    fn alloc_slice_copy(&mut self, slice: &[T]) -> IdxRange<I>
    where
        T: Copy;

    /// Gets slice.
    fn get_slice(&self, range: IdxRange<I>) -> &[T];
    /// Gets slice mut.
    fn get_slice_mut(&mut self, range: IdxRange<I>) -> &mut [T];
}

/// Default `Vec`-backed implementation of both [`Arena`] and [`SliceArena`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VecArena<I: Idx, T> {
    items: Vec<T>,
    _marker: PhantomData<fn() -> I>,
}

impl<I: Idx, T> VecArena<I, T> {
    /// Creates an empty [`VecArena`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            _marker: PhantomData,
        }
    }

    /// Creates a [`VecArena`] with pre-allocated capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
            _marker: PhantomData,
        }
    }

    /// Returns the underlying slice of allocated elements.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        &self.items
    }

    /// Iterates over `(I, &T)` pairs in allocation order.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (I, &T)> {
        self.items
            .iter()
            .enumerate()
            .map(|(idx, val)| (I::from_usize(idx), val))
    }

    /// Iterates mutably over `(I, &mut T)` pairs in allocation order.
    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (I, &mut T)> {
        self.items
            .iter_mut()
            .enumerate()
            .map(|(idx, val)| (I::from_usize(idx), val))
    }
}

impl<I: Idx, T> Default for VecArena<I, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<I: Idx, T> Arena<I, T> for VecArena<I, T> {
    #[inline]
    fn alloc(&mut self, value: T) -> I {
        let id = I::from_usize(self.items.len());
        self.items.push(value);
        id
    }

    #[inline]
    fn get(&self, id: I) -> &T {
        &self.items[id.index()]
    }

    #[inline]
    fn get_mut(&mut self, id: I) -> &mut T {
        &mut self.items[id.index()]
    }

    #[inline]
    fn try_get(&self, id: I) -> Option<&T> {
        self.items.get(id.index())
    }

    #[inline]
    fn try_get_mut(&mut self, id: I) -> Option<&mut T> {
        self.items.get_mut(id.index())
    }

    #[inline]
    fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    fn clear(&mut self) {
        self.items.clear();
    }
}

impl<I: Idx, T> SliceArena<I, T> for VecArena<I, T> {
    #[inline]
    fn alloc_slice<Iter>(&mut self, iter: Iter) -> IdxRange<I>
    where
        Iter: IntoIterator<Item = T>,
    {
        let start = I::from_usize(self.items.len());
        self.items.extend(iter);
        let end = I::from_usize(self.items.len());
        IdxRange::new(start, end)
    }

    #[inline]
    fn alloc_slice_copy(&mut self, slice: &[T]) -> IdxRange<I>
    where
        T: Copy,
    {
        let start = I::from_usize(self.items.len());
        self.items.extend_from_slice(slice);
        let end = I::from_usize(self.items.len());
        IdxRange::new(start, end)
    }

    #[inline]
    fn get_slice(&self, range: IdxRange<I>) -> &[T] {
        &self.items[range.start.index()..range.end.index()]
    }

    #[inline]
    fn get_slice_mut(&mut self, range: IdxRange<I>) -> &mut [T] {
        &mut self.items[range.start.index()..range.end.index()]
    }
}

impl<I: Idx, T> Index<I> for VecArena<I, T> {
    type Output = T;

    #[inline]
    fn index(&self, id: I) -> &Self::Output {
        self.get(id)
    }
}

impl<I: Idx, T> IndexMut<I> for VecArena<I, T> {
    #[inline]
    fn index_mut(&mut self, id: I) -> &mut Self::Output {
        self.get_mut(id)
    }
}

impl<I: Idx, T> Index<IdxRange<I>> for VecArena<I, T> {
    type Output = [T];

    #[inline]
    fn index(&self, range: IdxRange<I>) -> &Self::Output {
        self.get_slice(range)
    }
}

impl<I: Idx, T> IndexMut<IdxRange<I>> for VecArena<I, T> {
    #[inline]
    fn index_mut(&mut self, range: IdxRange<I>) -> &mut Self::Output {
        self.get_slice_mut(range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    define_idx! {
        struct NodeId;
    }

    #[test]
    fn arena_and_slice_arena_operations() {
        let mut arena: VecArena<NodeId, i32> = VecArena::with_capacity(8);
        assert!(arena.is_empty());

        let a = arena.alloc(10);
        let b = arena.alloc(20);
        assert_eq!(arena[a], 10);
        assert_eq!(arena[b], 20);

        arena[a] = 15;
        assert_eq!(arena.try_get(NodeId::from_raw(99)), None);

        let range = arena.alloc_slice([1, 2, 3, 4]);
        assert_eq!(range.len(), 4);
        assert!(!range.is_empty());
        assert_eq!(&arena[range], &[1, 2, 3, 4]);
        arena[range][2] = 30;
        assert_eq!(arena.get_slice(range), &[1, 2, 30, 4]);

        let ids: Vec<NodeId> = range.into_iter().collect();
        assert_eq!(ids.len(), 4);
        assert_eq!(arena[ids[2]], 30);

        let copy_range = arena.alloc_slice_copy(&[7, 8]);
        assert_eq!(arena.get_slice(copy_range), &[7, 8]);

        let all: Vec<(NodeId, i32)> = arena.iter().map(|(id, &v)| (id, v)).collect();
        assert_eq!(all.len(), 8);

        arena.clear();
        assert!(arena.is_empty());
    }
}
