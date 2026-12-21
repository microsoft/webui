// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact in-place sorting helper.
//!
//! On native targets this delegates directly to `slice::sort_unstable*` for peak
//! throughput. On `wasm32`, Rust's `ipnsort`/`driftsort` expands to ~10–20 KiB
//! of branchless partitioning and small-sort tables per monomorphized type/closure;
//! an iterative heapsort keeps O(n log n) worst-case time, zero recursion, and
//! ~200 bytes per instantiation.

use std::cmp::Ordering;

/// Sort `slice` in ascending order using `Ord`.
#[inline]
pub(crate) fn sort<T: Ord>(slice: &mut [T]) {
    #[cfg(not(target_arch = "wasm32"))]
    slice.sort_unstable();

    #[cfg(target_arch = "wasm32")]
    heapsort_by(slice, T::cmp);
}

/// Sort `slice` in-place using a comparator.
#[inline]
pub(crate) fn sort_by<T, F>(slice: &mut [T], compare: F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    #[cfg(not(target_arch = "wasm32"))]
    slice.sort_unstable_by(compare);

    #[cfg(target_arch = "wasm32")]
    heapsort_by(slice, compare);
}

/// Sort `slice` in-place by a key extraction function.
#[inline]
pub(crate) fn sort_by_key<T, K, F>(slice: &mut [T], key: F)
where
    K: Ord,
    F: FnMut(&T) -> K,
{
    #[cfg(not(target_arch = "wasm32"))]
    slice.sort_unstable_by_key(key);

    #[cfg(target_arch = "wasm32")]
    {
        let mut key = key;
        heapsort_by(slice, |a, b| key(a).cmp(&key(b)));
    }
}

#[cfg(any(target_arch = "wasm32", test))]
fn heapsort_by<T, F>(slice: &mut [T], mut compare: F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    let len = slice.len();
    if len < 2 {
        return;
    }

    // Build max-heap bottom-up.
    let mut start = len / 2;
    while start > 0 {
        start -= 1;
        sift_down(slice, start, len, &mut compare);
    }

    // Extract elements one by one.
    let mut end = len;
    while end > 1 {
        end -= 1;
        slice.swap(0, end);
        sift_down(slice, 0, end, &mut compare);
    }
}

#[cfg(any(target_arch = "wasm32", test))]
fn sift_down<T, F>(slice: &mut [T], mut root: usize, end: usize, compare: &mut F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    loop {
        let left = root * 2 + 1;
        if left >= end {
            return;
        }
        let right = left + 1;
        let largest = if right < end && compare(&slice[left], &slice[right]) == Ordering::Less {
            right
        } else {
            left
        };
        if compare(&slice[root], &slice[largest]) != Ordering::Less {
            return;
        }
        slice.swap(root, largest);
        root = largest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heapsort_handles_empty_singleton_sorted_reversed_and_duplicates() {
        let mut empty: Vec<i32> = vec![];
        heapsort_by(&mut empty, Ord::cmp);
        assert!(empty.is_empty());

        let mut single = vec![42];
        heapsort_by(&mut single, Ord::cmp);
        assert_eq!(single, vec![42]);

        let mut data = vec![9, 1, 4, 1, 5, 9, 2, 6, 5, 3, 5, 8, 9, 7, 9];
        let mut expected = data.clone();
        expected.sort_unstable();
        heapsort_by(&mut data, Ord::cmp);
        assert_eq!(data, expected);

        let mut reversed: Vec<usize> = (0..64).rev().collect();
        heapsort_by(&mut reversed, Ord::cmp);
        assert_eq!(reversed, (0..64).collect::<Vec<_>>());
    }
}
