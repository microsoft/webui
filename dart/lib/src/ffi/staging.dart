// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:ffi';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:ffi/ffi.dart' show malloc;

// Alan Mycroft's 64-bit SWAR (SIMD Within A Register) zero-byte detector:
// `((word - 0x0101010101010101) & ~word & 0x8080808080808080) != 0`
// evaluates non-zero if and only if at least one of the 8 bytes in `word`
// equals `0x00`. In Dart's 64-bit two's-complement `int`, `~0x7F7F7F7F7F7F7F7F`
// represents the exact bit pattern `0x8080808080808080`.
const int _swarLowOnes = 0x0101010101010101;
const int _swarHighBits = ~0x7F7F7F7F7F7F7F7F;

final NativeFinalizer _scratchBufferFinalizer = NativeFinalizer(
  malloc.nativeFree,
);

@pragma('vm:prefer-inline')
bool _wordContainsZeroByte(int word) =>
    ((word - _swarLowOnes) & (~word) & _swarHighBits) != 0;

Never _throwInteriorNulByte(Uint8List bytes, String name, int offset) {
  throw ArgumentError.value(
    bytes,
    name,
    'Must not contain interior NUL (0x00) bytes (found at byte offset '
    '$offset).',
  );
}

/// Single-isolate bounded native C-heap scratch buffer eliminating per-call
/// `malloc`/`free` FFI transitions (including Windows `CoTaskMemAlloc` /
/// `CoTaskMemFree` calls) and closure allocations on synchronous FFI paths.
///
/// Lazily allocates [initialCapacityBytes] (4 KiB by default) on first use and
/// grows by powers of two up to [maxRetainedBytes] (64 KiB by default).
/// Requests exceeding [maxRetainedBytes] allocate a temporary one-shot block
/// that [releaseIfTemporary] frees in `finally`, bounding idle off-heap memory
/// per isolate while serving typical SSR payloads with zero allocator calls.
final class NativeScratchBuffer implements Finalizable {
  /// Creates a lazy [NativeScratchBuffer] bounded by [maxRetainedBytes].
  NativeScratchBuffer({
    this.initialCapacityBytes = 4096,
    this.maxRetainedBytes = 65536,
  }) : assert(initialCapacityBytes > 0),
       assert(maxRetainedBytes >= initialCapacityBytes);

  /// Initial allocation size in bytes when the buffer is first acquired.
  final int initialCapacityBytes;

  /// Maximum retained capacity in bytes across calls on this instance.
  final int maxRetainedBytes;

  Pointer<Uint8> _ptr = nullptr;
  int _capacity = 0;
  bool _isDisposed = false;

  /// Currently retained native buffer capacity in bytes (for tests).
  int get debugRetainedCapacity => _capacity;

  /// Currently retained native pointer, or [nullptr] when unallocated/disposed.
  Pointer<Uint8> get debugRetainedPointer => _ptr;

  /// Returns an aligned native block of at least [requiredBytes].
  ///
  /// Callers MUST pair every [acquire] call with [releaseIfTemporary] in a
  /// `finally` block so oversized one-shot blocks (`> maxRetainedBytes`) are
  /// released unconditionally while retained blocks stay resident in O(1).
  @pragma('vm:prefer-inline')
  Pointer<Uint8> acquire(int requiredBytes) {
    final needed = requiredBytes <= 0 ? 1 : requiredBytes;
    if (needed <= _capacity) {
      return _ptr;
    }
    return _acquireSlow(needed);
  }

  Pointer<Uint8> _acquireSlow(int needed) {
    if (_isDisposed || needed > maxRetainedBytes) {
      return malloc.allocate<Uint8>(needed);
    }
    var nextCapacity = _capacity == 0 ? initialCapacityBytes : _capacity;
    while (nextCapacity < needed) {
      nextCapacity <<= 1;
    }
    if (nextCapacity > maxRetainedBytes) {
      nextCapacity = maxRetainedBytes;
    }
    final newPtr = malloc.allocate<Uint8>(nextCapacity);
    final previous = _ptr;
    if (previous != nullptr) {
      _scratchBufferFinalizer.detach(this);
      malloc.free(previous);
    }
    _ptr = newPtr;
    _capacity = nextCapacity;
    _scratchBufferFinalizer.attach(
      this,
      newPtr.cast(),
      detach: this,
      externalSize: nextCapacity,
    );
    return newPtr;
  }

  /// Frees [block] if it was allocated as an oversized one-shot block rather
  /// than the retained buffer.
  @pragma('vm:prefer-inline')
  void releaseIfTemporary(Pointer<Uint8> block) {
    if (block != _ptr && block != nullptr) {
      malloc.free(block);
    }
  }

  /// Deterministically frees any retained native memory idempotently.
  void dispose() {
    if (_isDisposed) {
      return;
    }
    _isDisposed = true;
    final current = _ptr;
    if (current != nullptr) {
      _scratchBufferFinalizer.detach(this);
      _ptr = nullptr;
      _capacity = 0;
      malloc.free(current);
    }
  }
}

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

/// Validates that [bytes] contains no interior `0x00` bytes using 64-bit SWAR
/// word scans.
void validateNoInteriorNulBytes(Uint8List bytes, String name) {
  final length = bytes.length;
  if (length < 8) {
    for (var i = 0; i < length; i++) {
      if (bytes[i] == 0) {
        _throwInteriorNulByte(bytes, name, i);
      }
    }
    return;
  }

  final data = ByteData.sublistView(bytes);
  final wordCount = length >> 3;
  var offset = 0;
  for (var w = 0; w < wordCount; w++) {
    final word = data.getUint64(offset, Endian.host);
    if (_wordContainsZeroByte(word)) {
      for (var j = offset; j < offset + 8; j++) {
        if (bytes[j] == 0) {
          _throwInteriorNulByte(bytes, name, j);
        }
      }
    }
    offset += 8;
  }
  while (offset < length) {
    if (bytes[offset] == 0) {
      _throwInteriorNulByte(bytes, name, offset);
    }
    offset++;
  }
}

/// Validates [value] for interior NUL characters and encodes it as UTF-8 bytes.
Uint8List encodeValidatedCStringUtf8(String value, String name) {
  validateNoInteriorNul(value, name);
  return utf8.encode(value);
}

/// Upper bound on the byte count needed to stage [value] as a NUL-terminated
/// UTF-8 C string (at most 3 UTF-8 bytes per UTF-16 code unit plus 1 NUL byte).
@pragma('vm:prefer-inline')
int maxNulTerminatedUtf8Bytes(String value) => value.length * 3 + 1;

/// Allocates a single contiguous `malloc` block of at least 1 byte and frees
/// it unconditionally when [action] returns.
///
/// Used for one-time initialization (`webui_protocol_create` / handler setup)
/// where retaining a scratch buffer is unnecessary. Hot render paths use
/// [NativeScratchBuffer] instead.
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
/// [Uint64] word stores (with a direct byte-loop fast path for `< 8` bytes).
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
  if (length < 8) {
    for (var i = 0; i < length; i++) {
      dst[i] = bytes[i];
    }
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

/// Copies [bytes] into native memory starting at [dst] while fusing 64-bit SWAR
/// interior-`0x00` detection into the same memory pass.
void copyBytesToNativeWithNulCheck(
  Pointer<Uint8> dst,
  Uint8List bytes,
  String name,
) {
  final length = bytes.length;
  if (length < 8) {
    for (var i = 0; i < length; i++) {
      final b = bytes[i];
      if (b == 0) {
        _throwInteriorNulByte(bytes, name, i);
      }
      dst[i] = b;
    }
    return;
  }

  final srcData = ByteData.sublistView(bytes);
  var i = 0;
  final misalign = dst.address & 7;
  if (misalign != 0) {
    final prefix = math.min(length, 8 - misalign);
    while (i < prefix) {
      final b = srcData.getUint8(i);
      if (b == 0) {
        _throwInteriorNulByte(bytes, name, i);
      }
      dst[i] = b;
      i++;
    }
  }
  final remainingWords = (length - i) >> 3;
  if (remainingWords > 0) {
    final dstWords = (dst + i).cast<Uint64>();
    for (var w = 0; w < remainingWords; w++) {
      final word = srcData.getUint64(i, Endian.host);
      if (_wordContainsZeroByte(word)) {
        for (var j = i; j < i + 8; j++) {
          if (bytes[j] == 0) {
            _throwInteriorNulByte(bytes, name, j);
          }
        }
      }
      dstWords[w] = word;
      i += 8;
    }
  }
  while (i < length) {
    final b = srcData.getUint8(i);
    if (b == 0) {
      _throwInteriorNulByte(bytes, name, i);
    }
    dst[i] = b;
    i++;
  }
}

/// Copies pre-validated [bytes] into [base] at [offset], appends a trailing
/// `0x00` byte, and returns the NUL-terminated `Pointer<Char>` alongside the
/// next free byte offset.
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

/// Copies caller-owned [bytes] into [base] at [offset] with fused SWAR interior
/// NUL validation, appends a trailing `0x00` byte, and returns the
/// NUL-terminated `Pointer<Char>` alongside the next free byte offset.
(Pointer<Char>, int) writeValidatedNulTerminatedSlice(
  Pointer<Uint8> base,
  int totalBlockBytes,
  int offset,
  Uint8List bytes,
  String name,
) {
  final endOffset = offset + bytes.length + 1;
  RangeError.checkValidRange(offset, endOffset, totalBlockBytes);
  final dst = base + offset;
  copyBytesToNativeWithNulCheck(dst, bytes, name);
  dst[bytes.length] = 0;
  return (dst.cast<Char>(), endOffset);
}

/// Validates [value] against interior NULs and writes its NUL-terminated UTF-8
/// representation directly into [base] at [offset] without allocating a
/// [Uint8List] for ASCII strings.
///
/// Fast-paths default WebUI option values (`'index.html'`, `'/'`, `''`), writes
/// general ASCII strings directly from [String.codeUnitAt], and falls back to
/// [utf8.encode] only when a non-ASCII code unit (`> 0x7F`) is encountered.
(Pointer<Char>, int) writeValidatedCStringSlice(
  Pointer<Uint8> base,
  int totalBlockBytes,
  int offset,
  String value,
  String name,
) {
  if (value.isEmpty) {
    final endOffset = offset + 1;
    RangeError.checkValidRange(offset, endOffset, totalBlockBytes);
    final dst = base + offset;
    dst[0] = 0;
    return (dst.cast<Char>(), endOffset);
  }
  if (value == '/') {
    final endOffset = offset + 2;
    RangeError.checkValidRange(offset, endOffset, totalBlockBytes);
    final dst = base + offset;
    dst[0] = 0x2f;
    dst[1] = 0;
    return (dst.cast<Char>(), endOffset);
  }
  if (value == 'index.html') {
    final endOffset = offset + 11;
    RangeError.checkValidRange(offset, endOffset, totalBlockBytes);
    final dst = base + offset;
    dst[0] = 0x69; // i
    dst[1] = 0x6e; // n
    dst[2] = 0x64; // d
    dst[3] = 0x65; // e
    dst[4] = 0x78; // x
    dst[5] = 0x2e; // .
    dst[6] = 0x68; // h
    dst[7] = 0x74; // t
    dst[8] = 0x6d; // m
    dst[9] = 0x6c; // l
    dst[10] = 0;
    return (dst.cast<Char>(), endOffset);
  }

  final codeUnitCount = value.length;
  final asciiEndOffset = offset + codeUnitCount + 1;
  RangeError.checkValidRange(offset, asciiEndOffset, totalBlockBytes);
  final dst = base + offset;
  for (var i = 0; i < codeUnitCount; i++) {
    final cu = value.codeUnitAt(i);
    if (cu == 0) {
      throw ArgumentError.value(
        value,
        name,
        'Must not contain interior NUL (U+0000) characters.',
      );
    }
    if (cu > 0x7F) {
      validateNoInteriorNul(value, name);
      final utf8Bytes = utf8.encode(value);
      return writeNulTerminatedSlice(base, totalBlockBytes, offset, utf8Bytes);
    }
    dst[i] = cu;
  }
  dst[codeUnitCount] = 0;
  return (dst.cast<Char>(), asciiEndOffset);
}

/// Copies [length] bytes from borrowed native [ptr] into a fresh [Uint8List],
/// preserving any interior `0x00` bytes (such as JSON `\u0000` rendered into
/// HTML text).
///
/// Uses the same `< 8`-byte direct fast path and prefix-align + 64-bit
/// word-copy strategy as [copyBytesToNative] because borrowed Rust `&[u8]`
/// slices have `align = 1` and are not guaranteed to start on an 8-byte
/// boundary.
Uint8List copyBorrowedBytes(Pointer<Uint8> ptr, int length) {
  if (length <= 0) {
    return Uint8List(0);
  }
  final out = Uint8List(length);
  if (length < 8) {
    for (var i = 0; i < length; i++) {
      out[i] = ptr[i];
    }
    return out;
  }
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

// Scans a NUL-terminated C string 8 bytes at a time after aligning to an 8-byte
// boundary. Because 4 KiB virtual memory pages are multiples of 8 bytes, an
// 8-byte aligned `Uint64` load starting at a valid non-NUL byte can never cross
// onto an unmapped page.
int _nulTerminatedLength(Pointer<Uint8> ptr) {
  var offset = 0;
  final misalign = ptr.address & 7;
  if (misalign != 0) {
    final prefix = 8 - misalign;
    while (offset < prefix) {
      if (ptr[offset] == 0) {
        return offset;
      }
      offset++;
    }
  }
  final words = (ptr + offset).cast<Uint64>();
  var wordIndex = 0;
  while (true) {
    final word = words[wordIndex];
    if (_wordContainsZeroByte(word)) {
      var byteOffset = offset + (wordIndex << 3);
      while (ptr[byteOffset] != 0) {
        byteOffset++;
      }
      return byteOffset;
    }
    wordIndex++;
  }
}
