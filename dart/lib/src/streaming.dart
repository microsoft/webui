// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:async';
import 'dart:ffi';
import 'dart:typed_data';

import 'ffi/error.dart';
import 'ffi/staging.dart';
import 'renderer.dart';
import 'state.dart';
import 'third_party/webui_ffi.g.dart';

// Approximate off-heap footprint reported to Dart's GC per live streaming
// session so abandoned sessions trigger timely finalization under load.
const int _streamingSessionExternalSizeBytes = 16384;
const int _maxUint32 = 0xFFFFFFFF;

final NativeFinalizer _streamingSessionFinalizer = NativeFinalizer(
  Native.addressOf<
        NativeFunction<Void Function(Pointer<webui_streaming_session_t>)>
      >(webui_streaming_session_destroy)
      .cast(),
);

/// Resolution mode when resuming a suspended `<boundary>` slot in a template.
enum BoundaryMode {
  /// Commits the `<boundary>` once (`WEBUI_BOUNDARY_MODE_FINAL`) and releases
  /// its boundary-local roots.
  finalMode,

  /// Retains live roots (`WEBUI_BOUNDARY_MODE_UPDATABLE`) so
  /// [WebUIStreamingSession.update] can emit out-of-band HTML patches before
  /// the session closes.
  updatable,
}

/// Optional dynamic key evaluated on a suspended `<boundary key="...">` slot.
sealed class BoundaryKey {
  /// Base const constructor for [BoundaryKey] variants.
  const BoundaryKey();
}

/// Indicates that a `<boundary>` declaration has no runtime `key` attribute.
final class NoBoundaryKey extends BoundaryKey {
  /// Creates a [NoBoundaryKey].
  const NoBoundaryKey();

  @override
  bool operator ==(Object other) => other is NoBoundaryKey;

  @override
  int get hashCode => (NoBoundaryKey).hashCode;

  @override
  String toString() => 'NoBoundaryKey()';
}

/// A UTF-8 string `<boundary key="...">` value.
final class StringBoundaryKey extends BoundaryKey {
  /// Creates a [StringBoundaryKey] wrapping [value].
  const StringBoundaryKey(this.value);

  /// Evaluated UTF-8 string key.
  final String value;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is StringBoundaryKey && other.value == value);

  @override
  int get hashCode => Object.hash(StringBoundaryKey, value);

  @override
  String toString() => 'StringBoundaryKey($value)';
}

/// A finite JSON numeric `<boundary key="...">` value.
final class NumberBoundaryKey extends BoundaryKey {
  /// Creates a [NumberBoundaryKey] wrapping [value].
  const NumberBoundaryKey(this.value);

  /// Evaluated numeric key.
  final double value;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is NumberBoundaryKey && other.value == value);

  @override
  int get hashCode => Object.hash(NumberBoundaryKey, value);

  @override
  String toString() => 'NumberBoundaryKey($value)';
}

/// Metadata identifying a suspended `<boundary>` template slot awaiting async
/// data.
final class BoundaryDescriptor {
  /// Creates a [BoundaryDescriptor] for a suspended `<boundary>` occurrence.
  const BoundaryDescriptor({
    required this.instanceId,
    required this.declarationId,
    required this.owner,
    required this.name,
    required this.key,
  });

  /// Runtime occurrence ID (`uint32`) within the active streaming session.
  final int instanceId;

  /// Compile-time `<boundary>` declaration index inside `protocol.bin`.
  final int declarationId;

  /// Compiled entry or Web Component template owning the `<boundary>` slot.
  final String owner;

  /// Logical slot name declared on `<boundary name="...">`.
  final String name;

  /// Optional evaluated key on `<boundary key="...">`.
  final BoundaryKey key;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is BoundaryDescriptor &&
          other.instanceId == instanceId &&
          other.declarationId == declarationId &&
          other.owner == owner &&
          other.name == name &&
          other.key == key);

  @override
  int get hashCode => Object.hash(instanceId, declarationId, owner, name, key);

  @override
  String toString() =>
      'BoundaryDescriptor(instanceId: $instanceId, '
      'declarationId: $declarationId, owner: $owner, name: $name, key: $key)';
}

/// Async callback resolving state for a suspended `<boundary>` in
/// [WebUIRenderer.streamBytes].
typedef BoundaryResolver = FutureOr<RenderState> Function(
  BoundaryDescriptor boundary,
);

/// Single transition emitted by [WebUIStreamingSession].
///
/// Always write [bytes] before inspecting [boundary] or [done].
final class WebUIStreamingStep {
  /// Creates a [WebUIStreamingStep] carrying HTML [bytes], terminal [done],
  /// and optional suspended [boundary].
  const WebUIStreamingStep({
    required this.bytes,
    required this.done,
    this.boundary,
  });

  /// UTF-8 HTML bytes produced during this transition.
  final Uint8List bytes;

  /// Whether the progressive document has reached terminal completion.
  final bool done;

  /// Pending `<boundary>` descriptor awaiting [WebUIStreamingSession.resume],
  /// or `null` when no boundary is suspended on this step.
  final BoundaryDescriptor? boundary;
}

/// Pull-based progressive `<boundary>` streaming session supporting both
/// [BoundaryMode.finalMode] and [BoundaryMode.updatable].
///
/// Native `webui_streaming_session_t` retains its own `Arc<Protocol>` clone in
/// Rust, so an active session safely completes and frees its resources even if
/// the parent [WebUIRenderer] is closed first.
final class WebUIStreamingSession implements Finalizable {
  WebUIStreamingSession._(this._session, this._entryId, this._requestPath) {
    _streamingSessionFinalizer.attach(
      this,
      _session.cast(),
      detach: this,
      externalSize: _streamingSessionExternalSizeBytes,
    );
  }

  Pointer<webui_streaming_session_t> _session;
  final String _entryId;
  final String _requestPath;
  bool _isClosed = false;

  /// Whether [close] has been called on this session.
  bool get isClosed => _isClosed;

  void _ensureOpen() {
    if (_isClosed) {
      throw StateError('WebUIStreamingSession is closed.');
    }
  }

  /// Renders initial HTML using [initialState] up to the first `<boundary>`
  /// occurrence or terminal completion.
  WebUIStreamingStep start(RenderState initialState) {
    _ensureOpen();
    final stateBytes = encodeRenderStateToUtf8(initialState);
    _ensureOpen();

    final headerBytes = _stepHeaderByteSize;
    final totalBytes = headerBytes + stateBytes.length + 1;

    return withContiguousNativeBlock(totalBytes, (base) {
      final (statePtr, _) = writeNulTerminatedSlice(
        base,
        totalBytes,
        headerBytes,
        stateBytes,
      );
      final stepPtr = webui_streaming_session_start(_session, statePtr);
      if (stepPtr == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_start',
          entryId: _entryId,
          requestPath: _requestPath,
        );
      }
      return _consumeAndDestroyStep(stepPtr, base);
    });
  }

  /// Commits pending `uint32` [instanceId] (`0..0xFFFFFFFF`) with [state] in
  /// [mode].
  ///
  /// Throws a [RangeError] if [instanceId] is outside `0..0xFFFFFFFF`.
  WebUIStreamingStep resume(
    int instanceId,
    RenderState state, {
    BoundaryMode mode = BoundaryMode.finalMode,
  }) {
    _ensureOpen();
    RangeError.checkValueInInterval(instanceId, 0, _maxUint32, 'instanceId');
    final stateBytes = encodeRenderStateToUtf8(state);
    _ensureOpen();

    final nativeMode = switch (mode) {
      BoundaryMode.finalMode => WEBUI_BOUNDARY_MODE_FINAL,
      BoundaryMode.updatable => WEBUI_BOUNDARY_MODE_UPDATABLE,
    };
    final headerBytes = _stepHeaderByteSize;
    final totalBytes = headerBytes + stateBytes.length + 1;

    return withContiguousNativeBlock(totalBytes, (base) {
      final (statePtr, _) = writeNulTerminatedSlice(
        base,
        totalBytes,
        headerBytes,
        stateBytes,
      );
      final stepPtr = webui_streaming_session_resume(
        _session,
        instanceId,
        statePtr,
        nativeMode,
      );
      if (stepPtr == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_resume',
          entryId: _entryId,
          requestPath: _requestPath,
        );
      }
      return _consumeAndDestroyStep(stepPtr, base);
    });
  }

  /// Advances rendering after [resume] to the next `<boundary>` occurrence or
  /// terminal completion.
  WebUIStreamingStep advance() {
    _ensureOpen();
    return withContiguousNativeBlock(_stepHeaderByteSize, (base) {
      final stepPtr = webui_streaming_session_advance(_session);
      if (stepPtr == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_advance',
          entryId: _entryId,
          requestPath: _requestPath,
        );
      }
      return _consumeAndDestroyStep(stepPtr, base);
    });
  }

  /// Emits an out-of-band UTF-8 HTML patch for an [BoundaryMode.updatable]
  /// `uint32` [instanceId] (`0..0xFFFFFFFF`).
  ///
  /// Throws a [RangeError] if [instanceId] is outside `0..0xFFFFFFFF`.
  Uint8List update(int instanceId, RenderState patch) {
    _ensureOpen();
    RangeError.checkValueInInterval(instanceId, 0, _maxUint32, 'instanceId');
    final patchBytes = encodeRenderStateToUtf8(patch);
    _ensureOpen();

    final headerBytes = sizeOf<UintPtr>();
    final totalBytes = headerBytes + patchBytes.length + 1;

    return withContiguousNativeBlock(totalBytes, (base) {
      final outLenPtr = base.cast<UintPtr>();
      final (patchPtr, _) = writeNulTerminatedSlice(
        base,
        totalBytes,
        headerBytes,
        patchBytes,
      );
      final outPtr = webui_streaming_session_update(
        _session,
        instanceId,
        patchPtr,
        outLenPtr,
      );
      if (outPtr == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_update',
          entryId: _entryId,
          requestPath: _requestPath,
        );
      }
      try {
        return copyBorrowedBytes(outPtr.cast<Uint8>(), outLenPtr.value);
      } finally {
        webui_free(outPtr);
      }
    });
  }

  /// Releases the native streaming session handle idempotently.
  void close() {
    if (_isClosed) {
      return;
    }
    _isClosed = true;
    _streamingSessionFinalizer.detach(this);
    final session = _session;
    _session = nullptr;
    webui_streaming_session_destroy(session);
  }

  // Scratch header packed at offset 0 of each step's 16-byte-aligned `malloc`
  // block in descending alignment order (`double` 8B -> `uintptr_t` 8/4B ->
  // `uint32_t` 4B) so every scalar out-pointer is naturally aligned on both
  // 64-bit and 32-bit ABIs.
  static int get _stepHeaderByteSize =>
      sizeOf<Double>() + sizeOf<UintPtr>() + sizeOf<Uint32>();

  // Copies step HTML bytes and optional boundary metadata out of `stepPtr` and
  // destroys `stepPtr` unconditionally. Any C-ABI failure reads thread-local
  // `webui_last_error()` synchronously *before* `webui_streaming_step_destroy`
  // runs in `finally` (which could otherwise clear the TLS error slot).
  WebUIStreamingStep _consumeAndDestroyStep(
    Pointer<webui_streaming_step_t> stepPtr,
    Pointer<Uint8> headerBase,
  ) {
    final outNumberPtr = headerBase.cast<Double>();
    final outLenPtr = (headerBase + sizeOf<Double>()).cast<UintPtr>();
    final outU32Ptr = (headerBase + sizeOf<Double>() + sizeOf<UintPtr>())
        .cast<Uint32>();

    String? errorOperation;
    String? errorMessage;

    void recordFailure(String operation, [String? explicitMessage]) {
      errorOperation = operation;
      errorMessage = explicitMessage ?? readLastWebUIErrorMessage();
    }

    try {
      final bytesPtr = webui_streaming_step_bytes(stepPtr, outLenPtr);
      if (bytesPtr == nullptr) {
        recordFailure('webui_streaming_step_bytes');
      } else {
        final chunkBytes = copyBorrowedBytes(bytesPtr, outLenPtr.value);
        final isDone = webui_streaming_step_done(stepPtr);
        final hasBoundary = webui_streaming_step_has_boundary(stepPtr);
        if (!hasBoundary) {
          return WebUIStreamingStep(bytes: chunkBytes, done: isDone);
        }

        if (!webui_streaming_step_boundary_instance_id(stepPtr, outU32Ptr)) {
          recordFailure('webui_streaming_step_boundary_instance_id');
        } else {
          final instanceId = outU32Ptr.value;
          if (!webui_streaming_step_boundary_declaration_id(
            stepPtr,
            outU32Ptr,
          )) {
            recordFailure('webui_streaming_step_boundary_declaration_id');
          } else {
            final declarationId = outU32Ptr.value;
            final ownerPtr = webui_streaming_step_boundary_owner(
              stepPtr,
              outLenPtr,
            );
            if (ownerPtr == nullptr) {
              recordFailure('webui_streaming_step_boundary_owner');
            } else {
              final owner = decodeBorrowedUtf8(ownerPtr, outLenPtr.value);
              final namePtr = webui_streaming_step_boundary_name(
                stepPtr,
                outLenPtr,
              );
              if (namePtr == nullptr) {
                recordFailure('webui_streaming_step_boundary_name');
              } else {
                final name = decodeBorrowedUtf8(namePtr, outLenPtr.value);
                if (!webui_streaming_step_boundary_key_type(
                  stepPtr,
                  outU32Ptr,
                )) {
                  recordFailure('webui_streaming_step_boundary_key_type');
                } else {
                  final keyType = outU32Ptr.value;
                  BoundaryKey? parsedKey;
                  switch (keyType) {
                    case WEBUI_BOUNDARY_KEY_NONE:
                      parsedKey = const NoBoundaryKey();
                    case WEBUI_BOUNDARY_KEY_STRING:
                      final keyStrPtr =
                          webui_streaming_step_boundary_key_string(
                            stepPtr,
                            outLenPtr,
                          );
                      if (keyStrPtr == nullptr) {
                        recordFailure(
                          'webui_streaming_step_boundary_key_string',
                        );
                      } else {
                        parsedKey = StringBoundaryKey(
                          decodeBorrowedUtf8(keyStrPtr, outLenPtr.value),
                        );
                      }
                    case WEBUI_BOUNDARY_KEY_NUMBER:
                      if (!webui_streaming_step_boundary_key_number(
                        stepPtr,
                        outNumberPtr,
                      )) {
                        recordFailure(
                          'webui_streaming_step_boundary_key_number',
                        );
                      } else {
                        parsedKey = NumberBoundaryKey(outNumberPtr.value);
                      }
                    default:
                      recordFailure(
                        'webui_streaming_step_boundary_key_type',
                        'Unknown boundary key discriminator: $keyType',
                      );
                  }
                  if (parsedKey != null) {
                    return WebUIStreamingStep(
                      bytes: chunkBytes,
                      done: isDone,
                      boundary: BoundaryDescriptor(
                        instanceId: instanceId,
                        declarationId: declarationId,
                        owner: owner,
                        name: name,
                        key: parsedKey,
                      ),
                    );
                  }
                }
              }
            }
          }
        }
      }
    } finally {
      webui_streaming_step_destroy(stepPtr);
    }

    throw WebUIException(
      operation: errorOperation ?? 'webui_streaming_step',
      message: errorMessage ?? unknownNativeWebUIError,
      entryId: _entryId,
      requestPath: _requestPath,
    );
  }
}

/// Package-internal constructor opening a native [WebUIStreamingSession] while
/// keeping [handler]'s persistent CSP nonce `NULL`.
///
/// Unlike buffered rendering (`webui_handler_render_with_options`), the C ABI
/// snapshots the handler's active nonce when `webui_streaming_session_create`
/// is called. Because [WebUIRenderer] is strictly single-isolate (never shared
/// across OS threads concurrently) and this function contains no `await`
/// points, transiently setting `webui_handler_set_nonce(handler, noncePtr)` and
/// resetting it to `nullptr` in `finally` provides per-stream CSP nonces
/// without leaking state onto subsequent renders or streams.
WebUIStreamingSession createWebUIStreamingSession({
  required Pointer<Void> handler,
  required Pointer<webui_protocol_t> protocol,
  required RenderOptions options,
}) {
  final entryBytes = encodeValidatedCStringUtf8(
    options.entryId,
    'options.entryId',
  );
  final pathBytes = encodeValidatedCStringUtf8(
    options.requestPath,
    'options.requestPath',
  );
  final rawNonce = options.nonce;
  final Uint8List? nonceBytes = rawNonce == null
      ? null
      : encodeValidatedCStringUtf8(rawNonce, 'options.nonce');

  final hasNonce = nonceBytes != null && nonceBytes.isNotEmpty;
  final totalBytes =
      (entryBytes.length + 1) +
      (pathBytes.length + 1) +
      (hasNonce ? nonceBytes.length + 1 : 0);

  final sessionPtr = withContiguousNativeBlock(totalBytes, (base) {
    var offset = 0;
    final (entryPtr, o1) = writeNulTerminatedSlice(
      base,
      totalBytes,
      offset,
      entryBytes,
    );
    offset = o1;
    final (pathPtr, o2) = writeNulTerminatedSlice(
      base,
      totalBytes,
      offset,
      pathBytes,
    );
    offset = o2;

    if (!hasNonce) {
      final created = webui_streaming_session_create(
        handler,
        protocol,
        entryPtr,
        pathPtr,
      );
      if (created == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_create',
          entryId: options.entryId,
          requestPath: options.requestPath,
        );
      }
      return created;
    }

    final (noncePtr, _) = writeNulTerminatedSlice(
      base,
      totalBytes,
      offset,
      nonceBytes,
    );
    String? errorMessage;
    Pointer<webui_streaming_session_t> created = nullptr;
    webui_handler_set_nonce(handler, noncePtr);
    try {
      created = webui_streaming_session_create(
        handler,
        protocol,
        entryPtr,
        pathPtr,
      );
      if (created == nullptr) {
        // Capture thread-local error before finally clears it via set_nonce.
        errorMessage = readLastWebUIErrorMessage();
      }
    } finally {
      webui_handler_set_nonce(handler, nullptr);
    }
    if (created == nullptr) {
      throw WebUIException(
        operation: 'webui_streaming_session_create',
        message: errorMessage ?? unknownNativeWebUIError,
        entryId: options.entryId,
        requestPath: options.requestPath,
      );
    }
    return created;
  });

  return WebUIStreamingSession._(
    sessionPtr,
    options.entryId,
    options.requestPath,
  );
}

/// Package-internal single-subscription progressive HTML byte stream driver
/// used by [WebUIRenderer.streamBytes] and delegating test spies.
///
/// Backpressure & lifecycle invariants:
/// - No native session is opened until a subscriber attaches (`onListen`).
/// - After each non-empty `controller.add(bytes)`, `_yieldMicrotask()` yields
///   one turn to the Dart event loop so downstream consumers (such as
///   `HttpResponse.addStream`) can signal `onPause` backpressure before the
///   next synchronous FFI render step executes.
/// - `onCancel` (for example an early HTTP client disconnect) marks
///   `isCancelled = true`, wakes any paused `resumeCompleter` immediately so
///   `pump()` cannot hang forever, closes `session` idempotently, and
///   suppresses late `onBoundary` async errors.
Stream<Uint8List> streamWebUIBytes(
  WebUIRenderer renderer,
  RenderState initialState, {
  RenderOptions options = const RenderOptions(),
  required BoundaryResolver onBoundary,
}) {
  if (renderer.isClosed) {
    throw StateError('WebUIRenderer is closed.');
  }

  late final StreamController<Uint8List> controller;
  WebUIStreamingSession? session;
  Completer<void>? resumeCompleter;
  var isCancelled = false;

  Future<void> waitIfPaused() async {
    while (!isCancelled && resumeCompleter != null) {
      await resumeCompleter!.future;
    }
  }

  Future<bool> emitChunk(Uint8List bytes) async {
    if (isCancelled) {
      return false;
    }
    if (bytes.isNotEmpty) {
      controller.add(bytes);
      await _yieldMicrotask();
    }
    return !isCancelled;
  }

  Future<void> pump() async {
    try {
      if (renderer.isClosed) {
        throw StateError('WebUIRenderer is closed.');
      }
      await waitIfPaused();
      if (isCancelled) {
        return;
      }

      final activeSession = renderer.openStream(options: options);
      session = activeSession;

      var step = activeSession.start(initialState);
      while (true) {
        if (!await emitChunk(step.bytes)) {
          return;
        }
        final boundary = step.boundary;
        if (boundary != null) {
          await waitIfPaused();
          if (isCancelled || activeSession.isClosed) {
            return;
          }
          final RenderState resolvedState;
          try {
            resolvedState = await onBoundary(boundary);
          } catch (error, stackTrace) {
            if (isCancelled) {
              return;
            }
            Error.throwWithStackTrace(error, stackTrace);
          }
          await waitIfPaused();
          if (isCancelled || activeSession.isClosed) {
            return;
          }
          final resumedStep = activeSession.resume(
            boundary.instanceId,
            resolvedState,
          );
          if (!await emitChunk(resumedStep.bytes)) {
            return;
          }
          if (resumedStep.done) {
            break;
          }
          await waitIfPaused();
          if (isCancelled || activeSession.isClosed) {
            return;
          }
          step = activeSession.advance();
          continue;
        }

        if (step.done) {
          break;
        }
        await waitIfPaused();
        if (isCancelled || activeSession.isClosed) {
          return;
        }
        step = activeSession.advance();
      }
    } catch (error, stackTrace) {
      session?.close();
      if (!isCancelled) {
        controller.addError(error, stackTrace);
      }
    } finally {
      session?.close();
      await controller.close();
    }
  }

  controller = StreamController<Uint8List>(
    onListen: () {
      unawaited(pump());
    },
    onPause: () {
      resumeCompleter ??= Completer<void>();
    },
    onResume: () {
      final pending = resumeCompleter;
      resumeCompleter = null;
      if (pending != null && !pending.isCompleted) {
        pending.complete();
      }
    },
    onCancel: () {
      isCancelled = true;
      final pending = resumeCompleter;
      resumeCompleter = null;
      if (pending != null && !pending.isCompleted) {
        pending.complete();
      }
      session?.close();
    },
  );

  return controller.stream;
}

Future<void> _yieldMicrotask() {
  final completer = Completer<void>();
  scheduleMicrotask(completer.complete);
  return completer.future;
}
