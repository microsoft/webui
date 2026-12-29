// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compact `wasm32` sorting helpers to avoid `core::slice::sort` (`ipnsort`/`driftsort`)
//! monomorphization bloat in browser WASM builds while keeping stdlib sorting on native targets.

use std::cmp::Ordering;

/// Unstable sort in-place in ascending `Ord` order.
#[inline]
pub fn sort<T: Ord>(slice: &mut [T]) {
    #[cfg(not(target_arch = "wasm32"))]
    slice.sort_unstable();

    #[cfg(target_arch = "wasm32")]
    heapsort_by(slice, T::cmp);
}

/// Unstable sort in-place using a comparator.
#[inline]
pub fn sort_unstable_by<T, F>(slice: &mut [T], compare: F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    #[cfg(not(target_arch = "wasm32"))]
    slice.sort_unstable_by(compare);

    #[cfg(target_arch = "wasm32")]
    heapsort_by(slice, compare);
}

/// Unstable sort in-place by key.
#[inline]
pub fn sort_unstable_by_key<T, K, F>(slice: &mut [T], key: F)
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

/// Stable sort in-place using a comparator (preserves equal-element input order).
#[inline]
pub fn sort_by<T: Copy, F>(slice: &mut [T], compare: F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    #[cfg(not(target_arch = "wasm32"))]
    slice.sort_by(compare);

    #[cfg(target_arch = "wasm32")]
    stable_mergesort_by(slice, compare);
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
    let mut start = len / 2;
    while start > 0 {
        start -= 1;
        sift_down(slice, start, len, &mut compare);
    }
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

#[cfg(any(target_arch = "wasm32", test))]
fn stable_mergesort_by<T: Copy, F>(slice: &mut [T], mut compare: F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    let len = slice.len();
    if len < 2 {
        return;
    }
    // Insertion sort fast path for small runs (stable, zero allocation).
    if len <= 24 {
        for i in 1..len {
            let mut j = i;
            while j > 0 && compare(&slice[j], &slice[j - 1]) == Ordering::Less {
                slice.swap(j, j - 1);
                j -= 1;
            }
        }
        return;
    }
    // Iterative bottom-up merge sort (O(n log n), stable, zero recursion).
    let mut scratch = slice.to_vec();
    let mut width = 1usize;
    let mut src_is_slice = true;
    while width < len {
        let (src, dst): (&[T], &mut [T]) = if src_is_slice {
            (&*slice, &mut scratch)
        } else {
            (&scratch, &mut *slice)
        };
        let mut start = 0;
        while start < len {
            let mid = (start + width).min(len);
            let end = (mid + width).min(len);
            let mut l = start;
            let mut r = mid;
            let mut out = start;
            while l < mid && r < end {
                // `<=` (not Greater) preserves stability for equal keys.
                if compare(&src[l], &src[r]) != Ordering::Greater {
                    dst[out] = src[l];
                    l += 1;
                } else {
                    dst[out] = src[r];
                    r += 1;
                }
                out += 1;
            }
            if l < mid {
                dst[out..out + (mid - l)].copy_from_slice(&src[l..mid]);
            } else if r < end {
                dst[out..out + (end - r)].copy_from_slice(&src[r..end]);
            }
            start = end;
        }
        src_is_slice = !src_is_slice;
        width = width.saturating_mul(2);
    }
    if !src_is_slice {
        slice.copy_from_slice(&scratch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heapsort_sorts_unsorted_slices() {
        let mut vals = vec![9, 1, 4, 1, 5, 9, 2, 6, 5, 3, 5];
        let mut expected = vals.clone();
        expected.sort_unstable();
        heapsort_by(&mut vals, Ord::cmp);
        assert_eq!(vals, expected);
    }

    #[test]
    fn stable_mergesort_by_preserves_equal_key_order() {
        let mut pairs: Vec<(usize, usize)> = (0..40usize).map(|i| ((i * 7) % 5, i)).collect();
        let mut expected = pairs.clone();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        stable_mergesort_by(&mut pairs, |a, b| a.0.cmp(&b.0));
        assert_eq!(pairs, expected);
    }
}
