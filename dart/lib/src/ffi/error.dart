// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:ffi';

import '../third_party/webui_ffi.g.dart';
import 'staging.dart';

/// Fallback message used when a native call fails without setting thread-local
/// `webui_last_error()`.
const String unknownNativeWebUIError = 'unknown native WebUI error';

/// Diagnostic exception thrown when a native `libwebui_ffi` operation fails.
final class WebUIException implements Exception {
  /// Creates a [WebUIException] for [operation] with diagnostic [message].
  const WebUIException({
    required this.operation,
    required this.message,
    this.entryId,
    this.requestPath,
  });

  /// Native C-ABI function name that failed (for example `'webui_handler_render'`).
  final String operation;

  /// Human-readable error message reported by `webui_last_error()`.
  final String message;

  /// Optional compiled entry document associated with the failed operation.
  final String? entryId;

  /// Optional request path associated with the failed operation.
  final String? requestPath;

  @override
  String toString() {
    final contextParts = <String>[
      if (entryId != null) 'entryId=$entryId',
      if (requestPath != null) 'requestPath=$requestPath',
    ];
    final contextSuffix = contextParts.isEmpty
        ? ''
        : '[${contextParts.join(', ')}]';
    return 'WebUIException($operation$contextSuffix): $message';
  }
}

/// Reads and UTF-8 decodes thread-local `webui_last_error()` synchronously.
///
/// Dart schedules an isolate onto a single OS worker thread for the duration of
/// a synchronous turn, but an isolate can migrate across OS threads at `await`
/// suspension points. Callers must therefore read `webui_last_error()` in the
/// same synchronous frame immediately after a C-ABI failure—before any `await`
/// or subsequent native cleanup (`webui_render_free`,
/// `webui_streaming_step_destroy`, `webui_streaming_session_destroy`, or
/// `webui_handler_set_nonce`) mutates that OS thread's TLS error slot.
///
/// The returned `const char*` is owned by Rust thread-local storage and must
/// never be passed to `webui_free`.
String readLastWebUIErrorMessage() {
  final ptr = webui_last_error();
  if (ptr == nullptr) {
    return unknownNativeWebUIError;
  }
  final decoded = decodeNulTerminatedUtf8(ptr);
  return decoded.isEmpty ? unknownNativeWebUIError : decoded;
}

/// Captures `webui_last_error()` synchronously and throws a [WebUIException].
Never throwLastWebUIError(
  String operation, {
  String? entryId,
  String? requestPath,
}) {
  final message = readLastWebUIErrorMessage();
  throw WebUIException(
    operation: operation,
    message: message,
    entryId: entryId,
    requestPath: requestPath,
  );
}
