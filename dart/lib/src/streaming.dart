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

// Single 8-byte aligned out-parameter slot (`sizeOf<Double>() == 8`, which is
// `>= sizeOf<UintPtr>()` and `>= sizeOf<Uint32>()` on both 64-bit and 32-bit
// ABIs). Because `outNumberPtr`, `outLenPtr`, and `outU32Ptr` are read
// sequentially and never alias simultaneously, sharing offset `[0 .. 8)` keeps
// `statePtr = base + 8` strictly 8-byte aligned for 64-bit word copies.
const int _stepOutSlotBytes = 8;

final NativeFinalizer _streamingSessionFinalizer = NativeFinalizer(
  Native.addressOf<
        NativeFunction<Void Function(Pointer<webui_streaming_session_t>)>
      >(webui_streaming_session_destroy)
      .cast(),
);

@pragma('vm:prefer-inline')
(Pointer<Char>, int) _writePreparedStreamingState(
  Pointer<Uint8> base,
  int totalBlockBytes,
  int offset,
  PreparedRenderState prepared,
) => prepared.validateNulOnCopy
    ? writeValidatedNulTerminatedSlice(
        base,
        totalBlockBytes,
        offset,
        prepared.bytes,
        'utf8Json',
      )
    : writeNulTerminatedSlice(base, totalBlockBytes, offset, prepared.bytes);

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
    this.deferrable = false,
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

  /// Whether this occurrence may be deferred out of order via
  /// [WebUIStreamingSession.advance] and later resolved via
  /// [WebUIStreamingSession.resume] or [WebUIStreamingSession.resumeCurrent].
  final bool deferrable;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is BoundaryDescriptor &&
          other.instanceId == instanceId &&
          other.declarationId == declarationId &&
          other.owner == owner &&
          other.name == name &&
          other.key == key &&
          other.deferrable == deferrable);

  @override
  int get hashCode =>
      Object.hash(instanceId, declarationId, owner, name, key, deferrable);

  @override
  String toString() =>
      'BoundaryDescriptor(instanceId: $instanceId, '
      'declarationId: $declarationId, owner: $owner, name: $name, key: $key, '
      'deferrable: $deferrable)';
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
  final NativeScratchBuffer _scratch = NativeScratchBuffer(
    initialCapacityBytes: 1024,
  );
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
    final preparedState = prepareRenderStateUtf8(initialState);
    _ensureOpen();

    final maxBytes = _stepOutSlotBytes + preparedState.bytes.length + 1;
    final base = _scratch.acquire(maxBytes);
    try {
      final (statePtr, _) = _writePreparedStreamingState(
        base,
        maxBytes,
        _stepOutSlotBytes,
        preparedState,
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
    } finally {
      _scratch.releaseIfTemporary(base);
    }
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
    final preparedState = prepareRenderStateUtf8(state);
    _ensureOpen();

    final nativeMode = switch (mode) {
      BoundaryMode.finalMode => WEBUI_BOUNDARY_MODE_FINAL,
      BoundaryMode.updatable => WEBUI_BOUNDARY_MODE_UPDATABLE,
    };
    final maxBytes = _stepOutSlotBytes + preparedState.bytes.length + 1;
    final base = _scratch.acquire(maxBytes);
    try {
      final (statePtr, _) = _writePreparedStreamingState(
        base,
        maxBytes,
        _stepOutSlotBytes,
        preparedState,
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
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  /// Commits pending or deferred `uint32` [instanceId] (`0..0xFFFFFFFF`)
  /// against the session's retained state in [mode].
  ///
  /// Throws a [RangeError] if [instanceId] is outside `0..0xFFFFFFFF`.
  WebUIStreamingStep resumeCurrent(
    int instanceId, {
    BoundaryMode mode = BoundaryMode.finalMode,
  }) {
    _ensureOpen();
    RangeError.checkValueInInterval(instanceId, 0, _maxUint32, 'instanceId');

    final nativeMode = switch (mode) {
      BoundaryMode.finalMode => WEBUI_BOUNDARY_MODE_FINAL,
      BoundaryMode.updatable => WEBUI_BOUNDARY_MODE_UPDATABLE,
    };
    final base = _scratch.acquire(_stepOutSlotBytes);
    try {
      final stepPtr = webui_streaming_session_resume_current(
        _session,
        instanceId,
        nativeMode,
      );
      if (stepPtr == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_resume_current',
          entryId: _entryId,
          requestPath: _requestPath,
        );
      }
      return _consumeAndDestroyStep(stepPtr, base);
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  /// Number of deferred `<boundary>` occurrences still awaiting [resume] or
  /// [resumeCurrent].
  int get deferredCount {
    _ensureOpen();
    return webui_streaming_session_deferred_count(_session);
  }

  /// Advances past a committed boundary, defers a pending deferrable boundary
  /// out of order, or emits the terminal record once all deferred boundaries
  /// have resumed.
  WebUIStreamingStep advance() {
    _ensureOpen();
    final base = _scratch.acquire(_stepOutSlotBytes);
    try {
      final stepPtr = webui_streaming_session_advance(_session);
      if (stepPtr == nullptr) {
        throwLastWebUIError(
          'webui_streaming_session_advance',
          entryId: _entryId,
          requestPath: _requestPath,
        );
      }
      return _consumeAndDestroyStep(stepPtr, base);
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  /// Emits an out-of-band UTF-8 HTML patch for an [BoundaryMode.updatable]
  /// `uint32` [instanceId] (`0..0xFFFFFFFF`).
  ///
  /// Throws a [RangeError] if [instanceId] is outside `0..0xFFFFFFFF`.
  Uint8List update(int instanceId, RenderState patch) {
    _ensureOpen();
    RangeError.checkValueInInterval(instanceId, 0, _maxUint32, 'instanceId');
    final preparedPatch = prepareRenderStateUtf8(patch);
    _ensureOpen();

    final maxBytes = _stepOutSlotBytes + preparedPatch.bytes.length + 1;
    final base = _scratch.acquire(maxBytes);
    try {
      final outLenPtr = base.cast<UintPtr>();
      final (patchPtr, _) = _writePreparedStreamingState(
        base,
        maxBytes,
        _stepOutSlotBytes,
        preparedPatch,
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
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  /// Releases the native streaming session handle idempotently.
  void close() {
    if (_isClosed) {
      return;
    }
    _isClosed = true;
    _streamingSessionFinalizer.detach(this);
    _scratch.dispose();
    final session = _session;
    _session = nullptr;
    webui_streaming_session_destroy(session);
  }

  // Copies step HTML bytes and optional boundary metadata out of `stepPtr` and
  // destroys `stepPtr` unconditionally. Any C-ABI failure reads thread-local
  // `webui_last_error()` synchronously *before* `webui_streaming_step_destroy`
  // runs in `finally` (which could otherwise clear the TLS error slot).
  WebUIStreamingStep _consumeAndDestroyStep(
    Pointer<webui_streaming_step_t> stepPtr,
    Pointer<Uint8> outSlotBase,
  ) {
    final outNumberPtr = outSlotBase.cast<Double>();
    final outLenPtr = outSlotBase.cast<UintPtr>();
    final outU32Ptr = outSlotBase.cast<Uint32>();
    final outBoolPtr = outSlotBase.cast<Bool>();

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
                    if (!webui_streaming_step_boundary_deferrable(
                      stepPtr,
                      outBoolPtr,
                    )) {
                      recordFailure('webui_streaming_step_boundary_deferrable');
                    } else {
                      return WebUIStreamingStep(
                        bytes: chunkBytes,
                        done: isDone,
                        boundary: BoundaryDescriptor(
                          instanceId: instanceId,
                          declarationId: declarationId,
                          owner: owner,
                          name: name,
                          key: parsedKey,
                          deferrable: outBoolPtr.value,
                        ),
                      );
                    }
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
  required NativeScratchBuffer scratch,
}) {
  final rawNonce = options.nonce;
  final hasNonce = rawNonce != null && rawNonce.isNotEmpty;
  final maxBytes =
      maxNulTerminatedUtf8Bytes(options.entryId) +
      maxNulTerminatedUtf8Bytes(options.requestPath) +
      (hasNonce ? maxNulTerminatedUtf8Bytes(rawNonce) : 0);

  final base = scratch.acquire(maxBytes);
  final Pointer<webui_streaming_session_t> sessionPtr;
  try {
    final (entryPtr, o1) = writeValidatedCStringSlice(
      base,
      maxBytes,
      0,
      options.entryId,
      'options.entryId',
    );
    final (pathPtr, o2) = writeValidatedCStringSlice(
      base,
      maxBytes,
      o1,
      options.requestPath,
      'options.requestPath',
    );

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
      sessionPtr = created;
    } else {
      final (noncePtr, _) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o2,
        rawNonce,
        'options.nonce',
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
      sessionPtr = created;
    }
  } finally {
    scratch.releaseIfTemporary(base);
  }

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
/// - After each non-empty `controller.add(bytes)`, `_yieldToEventQueue()`
///   yields through Dart's event queue (`Timer.run`) so socket disconnects,
///   timeout timers, concurrent HTTP requests, and `HttpResponse.addStream`
///   `onPause` backpressure signals execute even when `onBoundary` resolves
///   synchronously.
/// - `onCancel` (for example an early HTTP client disconnect) marks
///   `isCancelled = true`, completes `cancelCompleter` and any paused
///   `resumeCompleter` immediately so `pump()` tears down without waiting on a
///   hanging `onBoundary` future, closes `session` idempotently, and swallows
///   any late `onBoundary` async rejection.
Stream<Uint8List> streamWebUIBytes(
  WebUIRenderer renderer,
  RenderState initialState, {
  RenderOptions options = const RenderOptions(),
  required BoundaryResolver onBoundary,
  void Function()? onPumpExit,
}) {
  if (renderer.isClosed) {
    throw StateError('WebUIRenderer is closed.');
  }

  late final StreamController<Uint8List> controller;
  WebUIStreamingSession? session;
  Completer<void>? resumeCompleter;
  final cancelCompleter = Completer<void>();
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
      await _yieldToEventQueue();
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
            final boundaryOutcome = onBoundary(boundary);
            if (boundaryOutcome is RenderState) {
              resolvedState = boundaryOutcome;
            } else {
              if (isCancelled) {
                // Suppress unhandled Zone errors on the orphaned Future if
                // cancellation triggered inside synchronous `onBoundary` setup.
                boundaryOutcome.ignore();
                return;
              }
              final raced = await _awaitBoundaryOrCancel(
                boundaryOutcome,
                cancelCompleter.future,
              );
              if (raced == null) {
                return;
              }
              resolvedState = raced;
            }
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
      if (!cancelCompleter.isCompleted) {
        cancelCompleter.complete();
      }
      session?.close();
      if (!isCancelled) {
        await controller.close();
      } else if (!controller.isClosed) {
        unawaited(controller.close());
      }
      onPumpExit?.call();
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
      if (!cancelCompleter.isCompleted) {
        cancelCompleter.complete();
      }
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

Future<RenderState?> _awaitBoundaryOrCancel(
  Future<RenderState> boundaryFuture,
  Future<void> cancelFuture,
) {
  // Null out `race` upon first resolution so the listener retained on
  // `cancelFuture` for the remainder of the stream does not keep earlier
  // boundaries' `Completer`s or resolved `RenderState` payloads alive.
  Completer<RenderState?>? race = Completer<RenderState?>();
  final future = race.future;
  boundaryFuture.then<void>(
    (value) {
      final pending = race;
      if (pending != null) {
        race = null;
        pending.complete(value);
      }
    },
    onError: (Object error, StackTrace stackTrace) {
      final pending = race;
      if (pending != null) {
        race = null;
        pending.completeError(error, stackTrace);
      }
    },
  );
  cancelFuture.then<void>((_) {
    final pending = race;
    if (pending != null) {
      race = null;
      pending.complete(null);
    }
  });
  return future;
}

Future<void> _yieldToEventQueue() {
  final completer = Completer<void>();
  Timer.run(completer.complete);
  return completer.future;
}
