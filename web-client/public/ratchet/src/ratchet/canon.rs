//! Canonical-layout value types for the frontend runtime emit
//! (docs/FRONTEND_RUNTIME_EMIT.md, batch 4).
//!
//! The frontend owns value layout: `Option<T>` / `Result<T, E>`
//! / tuples in model state are represented in the generated
//! stub by these `repr(C)` types, whose layout is the
//! canonical ABI layout by construction — a u32 tag at offset
//! 0 and the payload at `align_up(4, payload_align)` for the
//! tagged unions, declaration-order fields for the tuples.
//! Compiled code accesses the same bytes inline; typed stub
//! code (derive hooks, snapshot, wiring, retained plain
//! bodies) sees the same layout through these types. The API
//! mirrors the std types they stand in for, and conversions
//! to/from the std forms are provided for the boundaries that
//! still speak std (retained fallback bodies, runtime APIs).
//!
//! Model source keeps writing `Option<T>` / `Result<T, E>` /
//! `(A, B)`; the frontend rewrites those type occurrences to
//! the canonical types in the stub it emits. Nothing in model
//! code names these types directly.

/// Canonical `Option<T>`: tag 0 = `None`, 1 = `Some`, payload
/// at `align_up(4, align_of::<T>())`, no niche packing.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClOpt<T> {
    #[default]
    None,
    Some(T),
}

impl<T> ClOpt<T> {
    pub fn is_some(&self) -> bool {
        matches!(self, ClOpt::Some(_))
    }
    pub fn is_none(&self) -> bool {
        matches!(self, ClOpt::None)
    }
    pub fn is_some_and(self, f: impl FnOnce(T) -> bool) -> bool {
        match self {
            ClOpt::Some(v) => f(v),
            ClOpt::None => false,
        }
    }
    pub fn is_none_or(self, f: impl FnOnce(T) -> bool) -> bool {
        match self {
            ClOpt::Some(v) => f(v),
            ClOpt::None => true,
        }
    }
    pub fn as_ref(&self) -> ClOpt<&T> {
        match self {
            ClOpt::Some(v) => ClOpt::Some(v),
            ClOpt::None => ClOpt::None,
        }
    }
    pub fn as_mut(&mut self) -> ClOpt<&mut T> {
        match self {
            ClOpt::Some(v) => ClOpt::Some(v),
            ClOpt::None => ClOpt::None,
        }
    }
    pub fn as_slice(&self) -> &[T] {
        match self {
            ClOpt::Some(v) => std::slice::from_ref(v),
            ClOpt::None => &[],
        }
    }
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        match self {
            ClOpt::Some(v) => std::slice::from_mut(v),
            ClOpt::None => &mut [],
        }
    }
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> ClOpt<U> {
        match self {
            ClOpt::Some(v) => ClOpt::Some(f(v)),
            ClOpt::None => ClOpt::None,
        }
    }
    pub fn map_or<U>(self, default: U, f: impl FnOnce(T) -> U) -> U {
        match self {
            ClOpt::Some(v) => f(v),
            ClOpt::None => default,
        }
    }
    pub fn map_or_else<U>(self, default: impl FnOnce() -> U, f: impl FnOnce(T) -> U) -> U {
        match self {
            ClOpt::Some(v) => f(v),
            ClOpt::None => default(),
        }
    }
    pub fn and_then<U>(self, f: impl FnOnce(T) -> ClOpt<U>) -> ClOpt<U> {
        match self {
            ClOpt::Some(v) => f(v),
            ClOpt::None => ClOpt::None,
        }
    }
    pub fn and<U>(self, other: ClOpt<U>) -> ClOpt<U> {
        match self {
            ClOpt::Some(_) => other,
            ClOpt::None => ClOpt::None,
        }
    }
    pub fn or(self, other: ClOpt<T>) -> ClOpt<T> {
        match self {
            ClOpt::Some(_) => self,
            ClOpt::None => other,
        }
    }
    pub fn or_else(self, f: impl FnOnce() -> ClOpt<T>) -> ClOpt<T> {
        match self {
            ClOpt::Some(_) => self,
            ClOpt::None => f(),
        }
    }
    pub fn xor(self, other: ClOpt<T>) -> ClOpt<T> {
        match (self, other) {
            (ClOpt::Some(v), ClOpt::None) => ClOpt::Some(v),
            (ClOpt::None, ClOpt::Some(v)) => ClOpt::Some(v),
            _ => ClOpt::None,
        }
    }
    pub fn filter(self, f: impl FnOnce(&T) -> bool) -> ClOpt<T> {
        match self {
            ClOpt::Some(v) if f(&v) => ClOpt::Some(v),
            _ => ClOpt::None,
        }
    }
    pub fn take(&mut self) -> ClOpt<T> {
        std::mem::replace(self, ClOpt::None)
    }
    pub fn replace(&mut self, value: T) -> ClOpt<T> {
        std::mem::replace(self, ClOpt::Some(value))
    }
    pub fn unwrap(self) -> T {
        match self {
            ClOpt::Some(v) => v,
            ClOpt::None => panic!("called `ClOpt::unwrap()` on a `None` value"),
        }
    }
    pub fn expect(self, msg: &str) -> T {
        match self {
            ClOpt::Some(v) => v,
            ClOpt::None => panic!("{msg}"),
        }
    }
    pub fn unwrap_or(self, default: T) -> T {
        match self {
            ClOpt::Some(v) => v,
            ClOpt::None => default,
        }
    }
    pub fn unwrap_or_else(self, f: impl FnOnce() -> T) -> T {
        match self {
            ClOpt::Some(v) => v,
            ClOpt::None => f(),
        }
    }
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.as_slice().iter()
    }
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.as_mut_slice().iter_mut()
    }
    pub fn zip<U>(self, other: ClOpt<U>) -> ClOpt<ClTuple2<T, U>> {
        match (self, other) {
            (ClOpt::Some(a), ClOpt::Some(b)) => ClOpt::Some(ClTuple2(a, b)),
            _ => ClOpt::None,
        }
    }
    /// The std form, for boundaries that still speak it.
    pub fn into_std(self) -> Option<T> {
        match self {
            ClOpt::Some(v) => Some(v),
            ClOpt::None => None,
        }
    }
}

impl<T: Default> ClOpt<T> {
    pub fn unwrap_or_default(self) -> T {
        match self {
            ClOpt::Some(v) => v,
            ClOpt::None => T::default(),
        }
    }
}

impl<T: Copy> ClOpt<&T> {
    pub fn copied(self) -> ClOpt<T> {
        self.map(|v| *v)
    }
}

impl<T: Clone> ClOpt<&T> {
    pub fn cloned(self) -> ClOpt<T> {
        self.map(|v| v.clone())
    }
}

impl<T> ClOpt<ClOpt<T>> {
    pub fn flatten(self) -> ClOpt<T> {
        match self {
            ClOpt::Some(inner) => inner,
            ClOpt::None => ClOpt::None,
        }
    }
}

impl<T> From<Option<T>> for ClOpt<T> {
    fn from(v: Option<T>) -> Self {
        match v {
            Some(v) => ClOpt::Some(v),
            None => ClOpt::None,
        }
    }
}

impl<T> From<ClOpt<T>> for Option<T> {
    fn from(v: ClOpt<T>) -> Self {
        v.into_std()
    }
}

impl<T> IntoIterator for ClOpt<T> {
    type Item = T;
    type IntoIter = std::option::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_std().into_iter()
    }
}

impl<'a, T> IntoIterator for &'a ClOpt<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Canonical `Result<T, E>`: tag 0 = `Ok`, 1 = `Err`, payload
/// (either arm) at `align_up(4, max(align_of::<T>(),
/// align_of::<E>()))`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClRes<T, E> {
    Ok(T),
    Err(E),
}

impl<T, E> ClRes<T, E> {
    pub fn is_ok(&self) -> bool {
        matches!(self, ClRes::Ok(_))
    }
    pub fn is_err(&self) -> bool {
        matches!(self, ClRes::Err(_))
    }
    pub fn is_ok_and(self, f: impl FnOnce(T) -> bool) -> bool {
        match self {
            ClRes::Ok(v) => f(v),
            ClRes::Err(_) => false,
        }
    }
    pub fn is_err_and(self, f: impl FnOnce(E) -> bool) -> bool {
        match self {
            ClRes::Ok(_) => false,
            ClRes::Err(e) => f(e),
        }
    }
    pub fn ok(self) -> ClOpt<T> {
        match self {
            ClRes::Ok(v) => ClOpt::Some(v),
            ClRes::Err(_) => ClOpt::None,
        }
    }
    pub fn err(self) -> ClOpt<E> {
        match self {
            ClRes::Ok(_) => ClOpt::None,
            ClRes::Err(e) => ClOpt::Some(e),
        }
    }
    pub fn as_ref(&self) -> ClRes<&T, &E> {
        match self {
            ClRes::Ok(v) => ClRes::Ok(v),
            ClRes::Err(e) => ClRes::Err(e),
        }
    }
    pub fn as_mut(&mut self) -> ClRes<&mut T, &mut E> {
        match self {
            ClRes::Ok(v) => ClRes::Ok(v),
            ClRes::Err(e) => ClRes::Err(e),
        }
    }
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> ClRes<U, E> {
        match self {
            ClRes::Ok(v) => ClRes::Ok(f(v)),
            ClRes::Err(e) => ClRes::Err(e),
        }
    }
    pub fn map_err<F>(self, f: impl FnOnce(E) -> F) -> ClRes<T, F> {
        match self {
            ClRes::Ok(v) => ClRes::Ok(v),
            ClRes::Err(e) => ClRes::Err(f(e)),
        }
    }
    pub fn map_or<U>(self, default: U, f: impl FnOnce(T) -> U) -> U {
        match self {
            ClRes::Ok(v) => f(v),
            ClRes::Err(_) => default,
        }
    }
    pub fn map_or_else<U>(self, default: impl FnOnce(E) -> U, f: impl FnOnce(T) -> U) -> U {
        match self {
            ClRes::Ok(v) => f(v),
            ClRes::Err(e) => default(e),
        }
    }
    pub fn and_then<U>(self, f: impl FnOnce(T) -> ClRes<U, E>) -> ClRes<U, E> {
        match self {
            ClRes::Ok(v) => f(v),
            ClRes::Err(e) => ClRes::Err(e),
        }
    }
    pub fn and<U>(self, other: ClRes<U, E>) -> ClRes<U, E> {
        match self {
            ClRes::Ok(_) => other,
            ClRes::Err(e) => ClRes::Err(e),
        }
    }
    pub fn or_else<F>(self, f: impl FnOnce(E) -> ClRes<T, F>) -> ClRes<T, F> {
        match self {
            ClRes::Ok(v) => ClRes::Ok(v),
            ClRes::Err(e) => f(e),
        }
    }
    pub fn or<F>(self, other: ClRes<T, F>) -> ClRes<T, F> {
        match self {
            ClRes::Ok(v) => ClRes::Ok(v),
            ClRes::Err(_) => other,
        }
    }
    pub fn unwrap_or(self, default: T) -> T {
        match self {
            ClRes::Ok(v) => v,
            ClRes::Err(_) => default,
        }
    }
    pub fn unwrap_or_else(self, f: impl FnOnce(E) -> T) -> T {
        match self {
            ClRes::Ok(v) => v,
            ClRes::Err(e) => f(e),
        }
    }
    /// The std form, for boundaries that still speak it.
    pub fn into_std(self) -> Result<T, E> {
        match self {
            ClRes::Ok(v) => Ok(v),
            ClRes::Err(e) => Err(e),
        }
    }
}

impl<T, E: std::fmt::Debug> ClRes<T, E> {
    pub fn unwrap(self) -> T {
        match self {
            ClRes::Ok(v) => v,
            ClRes::Err(e) => panic!("called `ClRes::unwrap()` on an `Err` value: {e:?}"),
        }
    }
    pub fn expect(self, msg: &str) -> T {
        match self {
            ClRes::Ok(v) => v,
            ClRes::Err(e) => panic!("{msg}: {e:?}"),
        }
    }
}

impl<T: std::fmt::Debug, E> ClRes<T, E> {
    pub fn unwrap_err(self) -> E {
        match self {
            ClRes::Ok(v) => panic!("called `ClRes::unwrap_err()` on an `Ok` value: {v:?}"),
            ClRes::Err(e) => e,
        }
    }
    pub fn expect_err(self, msg: &str) -> E {
        match self {
            ClRes::Ok(v) => panic!("{msg}: {v:?}"),
            ClRes::Err(e) => e,
        }
    }
}

impl<T: Default, E> ClRes<T, E> {
    pub fn unwrap_or_default(self) -> T {
        match self {
            ClRes::Ok(v) => v,
            ClRes::Err(_) => T::default(),
        }
    }
}

impl<T, E> From<Result<T, E>> for ClRes<T, E> {
    fn from(v: Result<T, E>) -> Self {
        match v {
            Ok(v) => ClRes::Ok(v),
            Err(e) => ClRes::Err(e),
        }
    }
}

impl<T, E> From<ClRes<T, E>> for Result<T, E> {
    fn from(v: ClRes<T, E>) -> Self {
        v.into_std()
    }
}

macro_rules! cl_tuple {
    ($name:ident, $($t:ident $i:tt),+) => {
        /// Canonical tuple: declaration-order `repr(C)` fields.
        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name<$($t),+>($(pub $t),+);

        impl<$($t),+> From<($($t,)+)> for $name<$($t),+> {
            fn from(v: ($($t,)+)) -> Self {
                $name($(v.$i),+)
            }
        }

        impl<$($t),+> From<$name<$($t),+>> for ($($t,)+) {
            fn from(v: $name<$($t),+>) -> Self {
                ($(v.$i,)+)
            }
        }
    };
}

cl_tuple!(ClTuple1, A 0);
cl_tuple!(ClTuple2, A 0, B 1);
cl_tuple!(ClTuple3, A 0, B 1, C 2);
cl_tuple!(ClTuple4, A 0, B 1, C 2, D 3);
cl_tuple!(ClTuple5, A 0, B 1, C 2, D 3, E 4);
cl_tuple!(ClTuple6, A 0, B 1, C 2, D 3, E 4, F 5);
cl_tuple!(ClTuple7, A 0, B 1, C 2, D 3, E 4, F 5, G 6);
cl_tuple!(ClTuple8, A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);


// ---- Canonical containers (batch 8b) ----
//
// `VecDeque<T>` / `HashMap<K, V>` in model state are
// represented in the stub by `ClVecDeque` / `ClHashMap`,
// whose repr(C) headers compiled code reads/writes inline
// (allocation through the `__cl_alloc` host import set).
// The table/ring algorithms below are the contract both
// sides implement: power-of-two capacity, VecDeque ring
// with `head` index, HashMap linear probing over
// `(hash | 2) & (cap - 1)` with stored hash word 0 = empty,
// 1 = tombstone, otherwise `hash | 2`. Hashing is the
// fixed FxHash-style `ClHasher`, never SipHash: compiled
// code replicates it for scalar keys, so a table written
// by one side is readable by the other.

/// Fixed deterministic hasher (FxHash algorithm):
/// `hash = (hash.rotate_left(5) ^ word) * SEED` per word.
#[derive(Clone, Default)]
pub struct ClHasher {
    hash: u64,
}

const CL_HASH_SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl ClHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(CL_HASH_SEED);
    }
}

impl std::hash::Hasher for ClHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.add(u64::from_le_bytes(c.try_into().unwrap()));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rem.len()].copy_from_slice(rem);
            self.add(u64::from_le_bytes(buf));
        }
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(n as u64);
    }
    #[inline]
    fn write_u16(&mut self, n: u16) {
        self.add(n as u64);
    }
    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(n as u64);
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
    #[inline]
    fn write_i8(&mut self, n: i8) {
        self.add(n as u64);
    }
    #[inline]
    fn write_i16(&mut self, n: i16) {
        self.add(n as u64);
    }
    #[inline]
    fn write_i32(&mut self, n: i32) {
        self.add(n as u64);
    }
    #[inline]
    fn write_i64(&mut self, n: i64) {
        self.add(n as u64);
    }
    #[inline]
    fn write_isize(&mut self, n: isize) {
        self.add(n as u64);
    }
}

fn cl_hash<K: std::hash::Hash + ?Sized>(key: &K) -> u64 {
    use std::hash::Hasher;
    let mut h = ClHasher::default();
    key.hash(&mut h);
    h.finish()
}

/// Canonical `VecDeque<T>`: repr(C) `{cap, ptr, len, head}`
/// (32/8), ring buffer, cap a power of two or 0.
#[repr(C)]
pub struct ClVecDeque<T> {
    cap: usize,
    ptr: *mut T,
    len: usize,
    head: usize,
}

unsafe impl<T: Send> Send for ClVecDeque<T> {}
unsafe impl<T: Sync> Sync for ClVecDeque<T> {}

impl<T> ClVecDeque<T> {
    pub fn new() -> Self {
        ClVecDeque {
            cap: 0,
            ptr: std::ptr::NonNull::dangling().as_ptr(),
            len: 0,
            head: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    fn slot(&self, i: usize) -> *mut T {
        debug_assert!(self.cap > 0);
        unsafe { self.ptr.add((self.head + i) & (self.cap - 1)) }
    }

    fn grow_if_full(&mut self) {
        if self.len < self.cap {
            return;
        }
        let new_cap = if self.cap == 0 { 4 } else { self.cap * 2 };
        let layout = std::alloc::Layout::array::<T>(new_cap).unwrap();
        let new_ptr = if layout.size() == 0 {
            std::ptr::NonNull::dangling().as_ptr()
        } else {
            let p = unsafe { std::alloc::alloc(layout) } as *mut T;
            if p.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            p
        };
        for i in 0..self.len {
            unsafe { std::ptr::copy_nonoverlapping(self.slot(i), new_ptr.add(i), 1) };
        }
        if self.cap > 0 && std::mem::size_of::<T>() > 0 {
            let old = std::alloc::Layout::array::<T>(self.cap).unwrap();
            unsafe { std::alloc::dealloc(self.ptr as *mut u8, old) };
        }
        self.ptr = new_ptr;
        self.cap = new_cap;
        self.head = 0;
    }

    pub fn push_back(&mut self, value: T) {
        self.grow_if_full();
        let at = self.slot(self.len);
        unsafe { std::ptr::write(at, value) };
        self.len += 1;
    }

    pub fn push_front(&mut self, value: T) {
        self.grow_if_full();
        self.head = self.head.wrapping_sub(1) & (self.cap - 1);
        let at = self.slot(0);
        unsafe { std::ptr::write(at, value) };
        self.len += 1;
    }

    pub fn pop_front(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let v = unsafe { std::ptr::read(self.slot(0)) };
        self.head = (self.head + 1) & (self.cap - 1);
        self.len -= 1;
        Some(v)
    }

    pub fn pop_back(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(unsafe { std::ptr::read(self.slot(self.len)) })
    }

    pub fn front(&self) -> Option<&T> {
        if self.len == 0 {
            None
        } else {
            Some(unsafe { &*self.slot(0) })
        }
    }

    pub fn front_mut(&mut self) -> Option<&mut T> {
        if self.len == 0 {
            None
        } else {
            Some(unsafe { &mut *self.slot(0) })
        }
    }

    pub fn back(&self) -> Option<&T> {
        if self.len == 0 {
            None
        } else {
            Some(unsafe { &*self.slot(self.len - 1) })
        }
    }

    pub fn back_mut(&mut self) -> Option<&mut T> {
        if self.len == 0 {
            None
        } else {
            Some(unsafe { &mut *self.slot(self.len - 1) })
        }
    }

    pub fn get(&self, i: usize) -> Option<&T> {
        if i >= self.len {
            None
        } else {
            Some(unsafe { &*self.slot(i) })
        }
    }

    pub fn clear(&mut self) {
        for i in 0..self.len {
            unsafe { std::ptr::drop_in_place(self.slot(i)) };
        }
        self.len = 0;
        self.head = 0;
    }

    pub fn iter(&self) -> ClVecDequeIter<'_, T> {
        ClVecDequeIter { dq: self, at: 0 }
    }

    pub fn contains(&self, x: &T) -> bool
    where
        T: PartialEq,
    {
        self.iter().any(|v| v == x)
    }
}

impl<T> Default for ClVecDeque<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone> Clone for ClVecDeque<T> {
    fn clone(&self) -> Self {
        let mut out = ClVecDeque::new();
        for v in self.iter() {
            out.push_back(v.clone());
        }
        out
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for ClVecDeque<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: PartialEq> PartialEq for ClVecDeque<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}
impl<T: Eq> Eq for ClVecDeque<T> {}

impl<T> Drop for ClVecDeque<T> {
    fn drop(&mut self) {
        self.clear();
        if self.cap > 0 && std::mem::size_of::<T>() > 0 {
            let layout = std::alloc::Layout::array::<T>(self.cap).unwrap();
            unsafe { std::alloc::dealloc(self.ptr as *mut u8, layout) };
        }
    }
}

pub struct ClVecDequeIter<'a, T> {
    dq: &'a ClVecDeque<T>,
    at: usize,
}

impl<'a, T> Iterator for ClVecDequeIter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<&'a T> {
        let v = self.dq.get(self.at)?;
        self.at += 1;
        Some(v)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.dq.len - self.at;
        (n, Some(n))
    }
}

impl<T> IntoIterator for ClVecDeque<T> {
    type Item = T;
    type IntoIter = ClVecDequeIntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        ClVecDequeIntoIter { dq: self }
    }
}

pub struct ClVecDequeIntoIter<T> {
    dq: ClVecDeque<T>,
}

impl<T> Iterator for ClVecDequeIntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.dq.pop_front()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.dq.len, Some(self.dq.len))
    }
}

impl<'a, T> IntoIterator for &'a ClVecDeque<T> {
    type Item = &'a T;
    type IntoIter = ClVecDequeIter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T> Extend<T> for ClVecDeque<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for v in iter {
            self.push_back(v);
        }
    }
}

impl<T> FromIterator<T> for ClVecDeque<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut dq = ClVecDeque::new();
        dq.extend(iter);
        dq
    }
}

/// One hash-table slot: stored hash word, then key, then
/// value (repr(C) declaration order).
#[repr(C)]
struct ClEntrySlot<K, V> {
    hash: u64,
    key: std::mem::MaybeUninit<K>,
    val: std::mem::MaybeUninit<V>,
}

/// Canonical `HashMap<K, V>`: repr(C) `{cap, ptr, len,
/// tomb}` (32/8), open addressing, linear probing.
#[repr(C)]
pub struct ClHashMap<K, V> {
    cap: usize,
    ptr: *mut ClEntrySlot<K, V>,
    len: usize,
    tomb: usize,
}

unsafe impl<K: Send, V: Send> Send for ClHashMap<K, V> {}
unsafe impl<K: Sync, V: Sync> Sync for ClHashMap<K, V> {}

impl<K, V> ClHashMap<K, V> {
    pub fn new() -> Self {
        ClHashMap {
            cap: 0,
            ptr: std::ptr::NonNull::dangling().as_ptr(),
            len: 0,
            tomb: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    fn slot(&self, i: usize) -> *mut ClEntrySlot<K, V> {
        unsafe { self.ptr.add(i) }
    }

    pub fn iter(&self) -> ClHashMapIter<'_, K, V> {
        ClHashMapIter { map: self, at: 0 }
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, v)| v)
    }
}

impl<K: std::hash::Hash + Eq, V> ClHashMap<K, V> {

    /// Probe for `key`: Ok(slot) if present, Err(slot) =
    /// first reusable (tombstone or empty) slot otherwise.
    /// Caller guarantees cap > 0 and a non-full table.
    fn probe(&self, key: &K, stored: u64) -> Result<usize, usize> {
        let mask = self.cap - 1;
        let mut i = (stored as usize) & mask;
        let mut reuse: Option<usize> = None;
        loop {
            let s = unsafe { &*self.slot(i) };
            if s.hash == 0 {
                return Err(reuse.unwrap_or(i));
            }
            if s.hash == 1 {
                if reuse.is_none() {
                    reuse = Some(i);
                }
            } else if s.hash == stored && unsafe { s.key.assume_init_ref() } == key {
                return Ok(i);
            }
            i = (i + 1) & mask;
        }
    }

    fn grow_for_insert(&mut self) {
        if (self.len + self.tomb + 1) * 2 <= self.cap {
            return;
        }
        let new_cap = if (self.len + 1) * 2 > self.cap {
            if self.cap == 0 { 8 } else { self.cap * 2 }
        } else {
            self.cap
        };
        let layout = std::alloc::Layout::array::<ClEntrySlot<K, V>>(new_cap).unwrap();
        let new_ptr = if layout.size() == 0 {
            std::ptr::NonNull::dangling().as_ptr()
        } else {
            let p = unsafe { std::alloc::alloc_zeroed(layout) } as *mut ClEntrySlot<K, V>;
            if p.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            p
        };
        let old_ptr = self.ptr;
        let old_cap = self.cap;
        self.ptr = new_ptr;
        self.cap = new_cap;
        self.tomb = 0;
        for i in 0..old_cap {
            let s = unsafe { &mut *old_ptr.add(i) };
            if s.hash > 1 {
                let key = unsafe { s.key.assume_init_read() };
                let val = unsafe { s.val.assume_init_read() };
                let at = match self.probe(&key, s.hash) {
                    Ok(_) => unreachable!("rehash duplicate"),
                    Err(at) => at,
                };
                let dst = unsafe { &mut *self.slot(at) };
                dst.hash = s.hash;
                dst.key.write(key);
                dst.val.write(val);
            }
        }
        if old_cap > 0 && std::mem::size_of::<ClEntrySlot<K, V>>() > 0 {
            let old = std::alloc::Layout::array::<ClEntrySlot<K, V>>(old_cap).unwrap();
            unsafe { std::alloc::dealloc(old_ptr as *mut u8, old) };
        }
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let hash = cl_hash(&key);
        if self.cap > 0 {
            if let Ok(at) = self.probe(&key, hash | 2) {
                let s = unsafe { &mut *self.slot(at) };
                return Some(std::mem::replace(unsafe { s.val.assume_init_mut() }, value));
            }
        }
        self.grow_for_insert();
        let at = match self.probe(&key, hash | 2) {
            Ok(_) => unreachable!("insert after grow"),
            Err(at) => at,
        };
        let s = unsafe { &mut *self.slot(at) };
        if s.hash == 1 {
            self.tomb -= 1;
        }
        s.hash = hash | 2;
        s.key.write(key);
        s.val.write(value);
        self.len += 1;
        None
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        if self.cap == 0 {
            return None;
        }
        // Probe by borrowed key: same walk as `probe`.
        let stored = cl_hash(key) | 2;
        let mask = self.cap - 1;
        let mut i = (stored as usize) & mask;
        loop {
            let s = unsafe { &*self.slot(i) };
            if s.hash == 0 {
                return None;
            }
            if s.hash == stored && unsafe { s.key.assume_init_ref() }.borrow() == key {
                return Some(unsafe { s.val.assume_init_ref() });
            }
            i = (i + 1) & mask;
        }
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        if self.cap == 0 {
            return None;
        }
        let stored = cl_hash(key) | 2;
        let mask = self.cap - 1;
        let mut i = (stored as usize) & mask;
        loop {
            let s = unsafe { &mut *self.slot(i) };
            if s.hash == 0 {
                return None;
            }
            if s.hash == stored && unsafe { s.key.assume_init_ref() }.borrow() == key {
                return Some(unsafe { s.val.assume_init_mut() });
            }
            i = (i + 1) & mask;
        }
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.get(key).is_some()
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        if self.cap == 0 {
            return None;
        }
        let stored = cl_hash(key) | 2;
        let mask = self.cap - 1;
        let mut i = (stored as usize) & mask;
        loop {
            let s = unsafe { &mut *self.slot(i) };
            if s.hash == 0 {
                return None;
            }
            if s.hash == stored && unsafe { s.key.assume_init_ref() }.borrow() == key {
                s.hash = 1;
                unsafe { s.key.assume_init_drop() };
                let v = unsafe { s.val.assume_init_read() };
                self.len -= 1;
                self.tomb += 1;
                return Some(v);
            }
            i = (i + 1) & mask;
        }
    }

    pub fn clear(&mut self) {
        for i in 0..self.cap {
            let s = unsafe { &mut *self.slot(i) };
            if s.hash > 1 {
                unsafe {
                    s.key.assume_init_drop();
                    s.val.assume_init_drop();
                }
            }
            s.hash = 0;
        }
        self.len = 0;
        self.tomb = 0;
    }

    pub fn entry(&mut self, key: K) -> ClEntry<'_, K, V> {
        let hash = cl_hash(&key);
        if self.cap > 0 {
            if let Ok(at) = self.probe(&key, hash | 2) {
                return ClEntry::Occupied(ClOccupiedEntry { map: self, at });
            }
        }
        ClEntry::Vacant(ClVacantEntry { map: self, key, hash })
    }

}

impl<K, V> Default for ClHashMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Clone, V: Clone> Clone for ClHashMap<K, V> {
    fn clone(&self) -> Self {
        let mut out = ClHashMap::new();
        if self.cap > 0 {
            let layout = std::alloc::Layout::array::<ClEntrySlot<K, V>>(self.cap).unwrap();
            let p = unsafe { std::alloc::alloc_zeroed(layout) } as *mut ClEntrySlot<K, V>;
            if p.is_null() && layout.size() > 0 {
                std::alloc::handle_alloc_error(layout);
            }
            out.ptr = p;
            out.cap = self.cap;
            out.len = self.len;
            out.tomb = self.tomb;
            for i in 0..self.cap {
                let s = unsafe { &*self.slot(i) };
                let d = unsafe { &mut *out.slot(i) };
                d.hash = s.hash;
                if s.hash > 1 {
                    d.key.write(unsafe { s.key.assume_init_ref() }.clone());
                    d.val.write(unsafe { s.val.assume_init_ref() }.clone());
                }
            }
        }
        out
    }
}

impl<K: std::fmt::Debug, V: std::fmt::Debug> std::fmt::Debug for ClHashMap<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K, V> Drop for ClHashMap<K, V> {
    fn drop(&mut self) {
        for i in 0..self.cap {
            let s = unsafe { &mut *self.slot(i) };
            if s.hash > 1 {
                unsafe {
                    s.key.assume_init_drop();
                    s.val.assume_init_drop();
                }
            }
        }
        if self.cap > 0 && std::mem::size_of::<ClEntrySlot<K, V>>() > 0 {
            let layout = std::alloc::Layout::array::<ClEntrySlot<K, V>>(self.cap).unwrap();
            unsafe { std::alloc::dealloc(self.ptr as *mut u8, layout) };
        }
    }
}

pub struct ClHashMapIter<'a, K, V> {
    map: &'a ClHashMap<K, V>,
    at: usize,
}

impl<'a, K, V> Iterator for ClHashMapIter<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        while self.at < self.map.cap {
            let s = unsafe { &*self.map.slot(self.at) };
            self.at += 1;
            if s.hash > 1 {
                return Some(unsafe {
                    (s.key.assume_init_ref(), s.val.assume_init_ref())
                });
            }
        }
        None
    }
}

impl<K: std::hash::Hash + Eq, V> Extend<(K, V)> for ClHashMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl<K: std::hash::Hash + Eq, V> FromIterator<(K, V)> for ClHashMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut m = ClHashMap::new();
        m.extend(iter);
        m
    }
}

impl<'a, K, V> IntoIterator for &'a ClHashMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = ClHashMapIter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Canonical `hash_map::Entry`.
pub enum ClEntry<'a, K, V> {
    Occupied(ClOccupiedEntry<'a, K, V>),
    Vacant(ClVacantEntry<'a, K, V>),
}

pub struct ClOccupiedEntry<'a, K, V> {
    map: &'a mut ClHashMap<K, V>,
    at: usize,
}

pub struct ClVacantEntry<'a, K, V> {
    map: &'a mut ClHashMap<K, V>,
    key: K,
    hash: u64,
}

impl<'a, K: std::hash::Hash + Eq, V> ClEntry<'a, K, V> {
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            ClEntry::Occupied(e) => e.into_mut(),
            ClEntry::Vacant(e) => e.insert(default),
        }
    }

    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            ClEntry::Occupied(e) => e.into_mut(),
            ClEntry::Vacant(e) => e.insert(default()),
        }
    }

    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }

    pub fn key(&self) -> &K {
        match self {
            ClEntry::Occupied(e) => e.key(),
            ClEntry::Vacant(e) => e.key(),
        }
    }
}

impl<'a, K, V> ClOccupiedEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        unsafe { (*self.map.slot(self.at)).key.assume_init_ref() }
    }
    pub fn get(&self) -> &V {
        unsafe { (*self.map.slot(self.at)).val.assume_init_ref() }
    }
    pub fn get_mut(&mut self) -> &mut V {
        unsafe { (*self.map.slot(self.at)).val.assume_init_mut() }
    }
    pub fn into_mut(self) -> &'a mut V {
        unsafe { (*self.map.slot(self.at)).val.assume_init_mut() }
    }
    pub fn insert(&mut self, value: V) -> V {
        std::mem::replace(self.get_mut(), value)
    }
}

impl<'a, K: std::hash::Hash + Eq, V> ClVacantEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }
    pub fn into_key(self) -> K {
        self.key
    }
    pub fn insert(self, value: V) -> &'a mut V {
        self.map.grow_for_insert();
        let at = match self.map.probe(&self.key, self.hash | 2) {
            Ok(_) => unreachable!("vacant insert after grow"),
            Err(at) => at,
        };
        let s = unsafe { &mut *self.map.slot(at) };
        if s.hash == 1 {
            self.map.tomb -= 1;
        }
        s.hash = self.hash | 2;
        s.key.write(self.key);
        s.val.write(value);
        self.map.len += 1;
        unsafe { (*self.map.slot(at)).val.assume_init_mut() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn canonical_tagged_union_layout() {
        // Tag u32 at 0, payload at align_up(4, payload_align),
        // no niche packing.
        assert_eq!((size_of::<ClOpt<u8>>(), align_of::<ClOpt<u8>>()), (8, 4));
        assert_eq!((size_of::<ClOpt<u64>>(), align_of::<ClOpt<u64>>()), (16, 8));
        assert_eq!((size_of::<ClOpt<bool>>(), align_of::<ClOpt<bool>>()), (8, 4));
        assert_eq!((size_of::<ClOpt<()>>(), align_of::<ClOpt<()>>()), (4, 4));
        assert_eq!((size_of::<ClRes<u8, u64>>(), align_of::<ClRes<u8, u64>>()), (16, 8));
        assert_eq!((size_of::<ClRes<u32, u8>>(), align_of::<ClRes<u32, u8>>()), (8, 4));
        let some = ClOpt::Some(0x1122_3344_5566_7788u64);
        let bytes: [u8; 16] = unsafe { std::mem::transmute(some) };
        assert_eq!(&bytes[0..4], &[1, 0, 0, 0]);
        assert_eq!(&bytes[8..16], &0x1122_3344_5566_7788u64.to_le_bytes());
        let none: ClOpt<u64> = ClOpt::None;
        let bytes: [u8; 16] = unsafe { std::mem::transmute(none) };
        assert_eq!(&bytes[0..4], &[0, 0, 0, 0]);
        let err = ClRes::<u8, u32>::Err(7);
        let bytes: [u8; 8] = unsafe { std::mem::transmute(err) };
        assert_eq!(&bytes[0..4], &[1, 0, 0, 0]);
        assert_eq!(&bytes[4..8], &7u32.to_le_bytes());
    }

    #[test]
    fn canonical_tuple_layout() {
        assert_eq!(size_of::<ClTuple2<u8, u64>>(), 16);
        assert_eq!(offset_of!(ClTuple2<u8, u64>, 0), 0);
        assert_eq!(offset_of!(ClTuple2<u8, u64>, 1), 8);
        assert_eq!(size_of::<ClTuple3<u64, bool, u32>>(), 16);
        assert_eq!(offset_of!(ClTuple3<u64, bool, u32>, 2), 12);
        let t: ClTuple2<u8, u64> = (3, 4).into();
        assert_eq!((t.0, t.1), (3, 4));
        let back: (u8, u64) = t.into();
        assert_eq!(back, (3, 4));
    }

    #[test]
    fn opt_res_api_and_conversions() {
        assert_eq!(ClOpt::Some(2).map(|v| v + 1), ClOpt::Some(3));
        assert_eq!(ClOpt::<u8>::None.unwrap_or(9), 9);
        assert_eq!(ClOpt::from(Some(1)).into_std(), Some(1));
        assert_eq!(ClRes::<u8, u8>::Ok(1).map(|v| v + 1), ClRes::Ok(2));
        assert_eq!(ClRes::from(Err::<u8, u8>(3)).into_std(), Err(3));
    }

    #[test]
    fn canonical_container_layout_and_ops() {
        assert_eq!((size_of::<ClVecDeque<u64>>(), align_of::<ClVecDeque<u64>>()), (32, 8));
        assert_eq!(
            (size_of::<ClHashMap<u64, u64>>(), align_of::<ClHashMap<u64, u64>>()),
            (32, 8)
        );
        assert_eq!(offset_of!(ClVecDeque<u64>, cap), 0);
        assert_eq!(offset_of!(ClHashMap<u64, u64>, tomb), 24);
        let mut dq = ClVecDeque::new();
        for i in 0..10u64 {
            dq.push_back(i);
        }
        dq.push_front(99);
        assert_eq!(dq.len(), 11);
        assert_eq!(dq.front(), Some(&99));
        assert_eq!(dq.pop_front(), Some(99));
        assert_eq!(dq.pop_back(), Some(9));
        assert_eq!(dq.iter().copied().collect::<Vec<_>>(), (0..9).collect::<Vec<_>>());
        let dq2: ClVecDeque<u64> = dq.clone();
        assert_eq!(dq, dq2);
        dq.clear();
        assert!(dq.is_empty());

        let mut m: ClHashMap<u64, String> = ClHashMap::new();
        for i in 0..100u64 {
            assert_eq!(m.insert(i, format!("v{i}")), None);
        }
        assert_eq!(m.len(), 100);
        for i in 0..100u64 {
            assert_eq!(m.get(&i).map(|s| s.as_str()), Some(format!("v{i}").as_str()));
        }
        assert_eq!(m.insert(7, "seven".to_string()).as_deref(), Some("v7"));
        assert_eq!(m.remove(&7).as_deref(), Some("seven"));
        assert_eq!(m.get(&7), None);
        assert_eq!(m.entry(7).or_insert_with(|| "back".to_string()), "back");
        assert_eq!(m.entry(8).or_insert_with(|| "no".to_string()), "v8");
        let m2 = m.clone();
        assert_eq!(m2.len(), m.len());
        assert_eq!(m2.get(&42).map(|s| s.as_str()), Some("v42"));
    }
}
