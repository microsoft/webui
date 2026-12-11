// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:ffi';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:ffi/ffi.dart' show malloc;

/// Validates that [value] contains no interior NUL (`\x00`) characters.
///
/// Must run on Dart [String] inputs prior to JSON serialization so U+0000 is
/// rejected with an [ArgumentError] rather than escaped to `\u0000` or
/// truncated at the C ABI boundary.
void validateNoInteriorNul(String value, String name) {
  if (value.contains('\x00')) {
    throw ArgumentError.value(
      value,
      name,
      'Must not contain interior NUL (U+0000) characters.',
    );
  }
}

/// Validates that [bytes] contains no interior `0x00` bytes.
void validateNoInteriorNulBytes(Uint8List bytes, String name) {
  for (var i = 0; i < bytes.length; i++) {
    if (bytes[i] == 0) {
      throw ArgumentError.value(
        bytes,
        name,
        'Must not contain interior NUL (0x00) bytes (found at byte offset $i).',
      );
    }
  }
}

/// Validates [value] for interior NUL characters and encodes it as UTF-8 bytes.
Uint8List encodeValidatedCStringUtf8(String value, String name) {
  validateNoInteriorNul(value, name);
  return utf8.encode(value);
}

/// Allocates a single contiguous `malloc` block of at least 1 byte and frees
/// it unconditionally when [action] returns.
///
/// Packing scalar out-pointers (`size_t*`, `uint32_t*`, `double*`),
/// `webui_render_options_t`, and all NUL-terminated UTF-8 input strings into
/// one contiguous C heap allocation per FFI call avoids `package:ffi` `Arena`
/// wrapper/list allocations, reduces `malloc`/`free` traffic to 1 pair per
/// call, and retains `0` off-heap scratch bytes when idle.
R withContiguousNativeBlock<R>(
  int totalBytes,
  R Function(Pointer<Uint8> base) action,
) {
  final ptr = malloc.allocate<Uint8>(math.max(1, totalBytes));
  try {
    return action(ptr);
  } finally {
    malloc.free(ptr);
  }
}

/// Copies [bytes] into native memory starting at [dst] using 8-byte aligned
/// [Uint64] word stores.
///
/// Why manual word-aligned `ByteData` copying instead of
/// `dst.asTypedList(n).setRange(0, n, bytes)`?
/// 1. `Pointer.asTypedList` allocates a heap `_ExternalUint8Array` wrapper on
///    every slice write.
/// 2. In Dart 3.14.0's JIT VM, allocation-sunk `ExternalTypedData` views
///    created via `Pointer.asTypedList` corrupt `PointerBase.data` when
///    materialized on deoptimization (for example when switching from
///    `_Uint8List` to `JsonUtf8Encoder`'s `_Uint8ArrayView`), causing a
///    `SIGSEGV` (`SI_KERNEL`): https://github.com/dart-lang/sdk/issues/65243.
///    Keep this manual `ByteData` copy until `pubspec.yaml`'s minimum Dart SDK
///    constraint is raised to a release containing that fix.
/// 3. Advancing byte-by-byte until `(dst.address + i) & 7 == 0` guarantees
///    every `Pointer<Uint64>` store is strictly 8-byte aligned on all CPUs.
void copyBytesToNative(Pointer<Uint8> dst, Uint8List bytes) {
  final length = bytes.length;
  if (length == 0) {
    return;
  }
  final srcData = ByteData.sublistView(bytes);
  var i = 0;
  final misalign = dst.address & 7;
  if (misalign != 0) {
    final prefix = math.min(length, 8 - misalign);
    while (i < prefix) {
      dst[i] = srcData.getUint8(i);
      i++;
    }
  }
  final remainingWords = (length - i) >> 3;
  if (remainingWords > 0) {
    final dstWords = (dst + i).cast<Uint64>();
    for (var w = 0; w < remainingWords; w++) {
      dstWords[w] = srcData.getUint64(i, Endian.host);
      i += 8;
    }
  }
  while (i < length) {
    dst[i] = srcData.getUint8(i);
    i++;
  }
}

/// Copies [bytes] into [base] at [offset], appends a trailing `0x00` byte, and
/// returns the NUL-terminated `Pointer<Char>` alongside the next free offset.
(Pointer<Char>, int) writeNulTerminatedSlice(
  Pointer<Uint8> base,
  int totalBlockBytes,
  int offset,
  Uint8List bytes,
) {
  final endOffset = offset + bytes.length + 1;
  RangeError.checkValidRange(offset, endOffset, totalBlockBytes);
  final dst = base + offset;
  copyBytesToNative(dst, bytes);
  dst[bytes.length] = 0;
  return (dst.cast<Char>(), endOffset);
}

/// Copies [length] bytes from borrowed native [ptr] into a fresh [Uint8List],
/// preserving any interior `0x00` bytes (such as JSON `\u0000` rendered into
/// HTML text).
///
/// Uses the same prefix-align + 64-bit word-copy strategy as
/// [copyBytesToNative] because borrowed Rust `&[u8]` slices have `align = 1`
/// and are not guaranteed to start on an 8-byte boundary.
Uint8List copyBorrowedBytes(Pointer<Uint8> ptr, int length) {
  if (length <= 0) {
    return Uint8List(0);
  }
  final out = Uint8List(length);
  final dstData = ByteData.sublistView(out);
  var i = 0;
  final misalign = ptr.address & 7;
  if (misalign != 0) {
    final prefix = math.min(length, 8 - misalign);
    while (i < prefix) {
      dstData.setUint8(i, ptr[i]);
      i++;
    }
  }
  final remainingWords = (length - i) >> 3;
  if (remainingWords > 0) {
    final srcWords = (ptr + i).cast<Uint64>();
    for (var w = 0; w < remainingWords; w++) {
      dstData.setUint64(i, srcWords[w], Endian.host);
      i += 8;
    }
  }
  while (i < length) {
    dstData.setUint8(i, ptr[i]);
    i++;
  }
  return out;
}

/// Copies a NUL-terminated native UTF-8 buffer [ptr] into a fresh [Uint8List]
/// excluding the trailing `0x00` terminator.
Uint8List copyNulTerminatedBytes(Pointer<Char> ptr) {
  final u8 = ptr.cast<Uint8>();
  final length = _nulTerminatedLength(u8);
  return copyBorrowedBytes(u8, length);
}

/// UTF-8 decodes [length] borrowed bytes from [ptr].
String decodeBorrowedUtf8(Pointer<Char> ptr, int length) {
  if (length <= 0) {
    return '';
  }
  return utf8.decode(
    copyBorrowedBytes(ptr.cast<Uint8>(), length),
    allowMalformed: true,
  );
}

/// UTF-8 decodes a NUL-terminated native C string [ptr].
String decodeNulTerminatedUtf8(Pointer<Char> ptr) {
  final u8 = ptr.cast<Uint8>();
  final length = _nulTerminatedLength(u8);
  if (length == 0) {
    return '';
  }
  return utf8.decode(copyBorrowedBytes(u8, length), allowMalformed: true);
}

int _nulTerminatedLength(Pointer<Uint8> ptr) {
  var length = 0;
  while (ptr[length] != 0) {
    length++;
  }
  return length;
}
