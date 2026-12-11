// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:typed_data';

import 'ffi/error.dart';
import 'ffi/staging.dart';
import 'state.dart';
import 'streaming.dart';
import 'third_party/webui_ffi.g.dart';

// `NativeFinalizer` invokes C destructors on a VM background finalizer thread
// if a Dart handle becomes unreachable without an explicit `close()` call.
// `Native.addressOf` resolves each C function pointer directly from the
// bundled `@DefaultAsset` library without opening a duplicate `DynamicLibrary`.
final NativeFinalizer _protocolFinalizer = NativeFinalizer(
  Native.addressOf<NativeFunction<Void Function(Pointer<webui_protocol_t>)>>(
    webui_protocol_destroy,
  ).cast(),
);

final NativeFinalizer _handlerFinalizer = NativeFinalizer(
  Native.addressOf<NativeFunction<Void Function(Pointer<Void>)>>(
    webui_handler_destroy,
  ).cast(),
);

/// Client hydration runtime strategy emitted during HTML SSR (`webui build --plugin`).
sealed class HydrationPlugin {
  const HydrationPlugin._();

  /// Default `@microsoft/webui` client runtime
  /// (`webui_handler_create_with_plugin("webui")`).
  const factory HydrationPlugin.webui() = _WebUIHydrationPlugin;

  /// Static SSR markup without hydration scripts (`webui_handler_create()`).
  const factory HydrationPlugin.none() = _NoneHydrationPlugin;

  /// Built-in native hydration plugin identifier compiled into `libwebui_ffi`
  /// (`webui_handler_create_with_plugin(pluginId)`).
  ///
  /// Throws an [ArgumentError] if [pluginId] is empty or contains interior NUL
  /// characters; unknown native identifiers throw a [WebUIException] when
  /// creating a [WebUIRenderer].
  factory HydrationPlugin.named(String pluginId) {
    if (pluginId.isEmpty) {
      throw ArgumentError.value(
        pluginId,
        'pluginId',
        'Plugin ID must not be empty; use HydrationPlugin.none() for static SSR.',
      );
    }
    validateNoInteriorNul(pluginId, 'pluginId');
    return _NamedHydrationPlugin(pluginId);
  }

  String? get _nativePluginId;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is HydrationPlugin && other._nativePluginId == _nativePluginId);

  @override
  int get hashCode => _nativePluginId.hashCode;
}

final class _WebUIHydrationPlugin extends HydrationPlugin {
  const _WebUIHydrationPlugin() : super._();

  @override
  String get _nativePluginId => 'webui';
}

final class _NoneHydrationPlugin extends HydrationPlugin {
  const _NoneHydrationPlugin() : super._();

  @override
  String? get _nativePluginId => null;
}

final class _NamedHydrationPlugin extends HydrationPlugin {
  const _NamedHydrationPlugin(this.pluginId) : super._();

  final String pluginId;

  @override
  String get _nativePluginId => pluginId;
}

/// Single-isolate server-side WebUI protocol and document renderer.
///
/// Implementing [Finalizable] instructs the Dart compiler to insert reachability
/// fences across methods on this type so the garbage collector cannot run
/// `_protocolFinalizer` or `_handlerFinalizer` while a raw native pointer is
/// still in flight on the call stack.
abstract interface class WebUIRenderer implements Finalizable {
  /// Decodes and indexes compiled `protocol.bin` bytes [protocolBytes] for
  /// repeated rendering with [plugin].
  ///
  /// Throws an [ArgumentError] if [protocolBytes] is empty, or a
  /// [WebUIException] if `protocol.bin` decoding or plugin selection fails.
  factory WebUIRenderer.fromBytes(
    Uint8List protocolBytes, {
    HydrationPlugin plugin = const HydrationPlugin.webui(),
  }) => _NativeWebUIRenderer.fromBytes(protocolBytes, plugin: plugin);

  /// Synchronously reads `protocol.bin` from [protocolPath] and initializes a
  /// [WebUIRenderer] with [plugin].
  factory WebUIRenderer.fromFileSync(
    String protocolPath, {
    HydrationPlugin plugin = const HydrationPlugin.webui(),
  }) => _NativeWebUIRenderer.fromBytes(
    File(protocolPath).readAsBytesSync(),
    plugin: plugin,
  );

  /// Client hydration strategy configured on this renderer.
  HydrationPlugin get plugin;

  /// Whether [close] has been called on this renderer.
  bool get isClosed;

  /// Reads compiled CSS custom-property token names (`const <String>[]` when
  /// the protocol defines none).
  List<String> readTokens();

  /// Renders a full UTF-8 HTML document for [state] and [options].
  Uint8List renderBytes(
    RenderState state, {
    RenderOptions options = const RenderOptions(),
  });

  /// Renders a full HTML document string for [state] and [options].
  String renderHtml(
    RenderState state, {
    RenderOptions options = const RenderOptions(),
  });

  /// Renders UTF-8 JSON partial route navigation diffs excluding client
  /// [inventoryHex] (hex bitset from `X-WebUI-Inventory`).
  Uint8List renderPartialBytes(
    RenderState state, {
    String entryId = 'index.html',
    required String requestPath,
    String inventoryHex = '',
  });

  /// Encodes custom-element [componentTags] (for example `['greeting-card']`)
  /// as a UTF-8 JSON array and renders `<template>` definitions missing from
  /// [inventoryHex].
  Uint8List renderComponentTemplatesBytes(
    List<String> componentTags, {
    String inventoryHex = '',
  });

  /// Opens a pull-based progressive `<boundary>` streaming session for
  /// [options].
  WebUIStreamingSession openStream({
    RenderOptions options = const RenderOptions(),
  });

  /// Streams progressive UTF-8 HTML chunks for [initialState] and [options],
  /// resolving suspended `<boundary>` slots sequentially via [onBoundary] in
  /// [BoundaryMode.finalMode].
  Stream<Uint8List> streamBytes(
    RenderState initialState, {
    RenderOptions options = const RenderOptions(),
    required BoundaryResolver onBoundary,
  });

  /// Releases native handler and protocol handles idempotently.
  void close();
}

@pragma('vm:prefer-inline')
(Pointer<Char>, int) _writePreparedState(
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

/// Exposes [renderer]'s internal [NativeScratchBuffer] for package unit tests.
NativeScratchBuffer debugRendererScratchBuffer(WebUIRenderer renderer) =>
    (renderer as _NativeWebUIRenderer)._scratch;

final class _NativeWebUIRenderer implements WebUIRenderer {
  _NativeWebUIRenderer._({
    required Pointer<webui_protocol_t> protocol,
    required Pointer<Void> handler,
    required this.plugin,
    required int protocolByteLength,
  }) : _protocol = protocol,
       _handler = handler {
    // Report `protocolByteLength` as `externalSize` so Dart's GC accounts for
    // off-heap Rust `Protocol` memory pressure when scheduling collections.
    _protocolFinalizer.attach(
      this,
      protocol.cast(),
      detach: this,
      externalSize: protocolByteLength,
    );
    _handlerFinalizer.attach(this, handler, detach: this);
  }

  factory _NativeWebUIRenderer.fromBytes(
    Uint8List protocolBytes, {
    required HydrationPlugin plugin,
  }) {
    if (protocolBytes.isEmpty) {
      throw ArgumentError.value(
        protocolBytes,
        'protocolBytes',
        'Compiled WebUI protocol bytes must not be empty.',
      );
    }

    final protocolPtr = withContiguousNativeBlock(protocolBytes.length, (base) {
      copyBytesToNative(base, protocolBytes);
      final created = webui_protocol_create(base, protocolBytes.length);
      if (created == nullptr) {
        throwLastWebUIError('webui_protocol_create');
      }
      return created;
    });

    final Pointer<Void> handlerPtr;
    try {
      final pluginId = plugin._nativePluginId;
      if (pluginId == null) {
        final created = webui_handler_create();
        if (created == nullptr) {
          throwLastWebUIError('webui_handler_create');
        }
        handlerPtr = created;
      } else {
        final maxPluginBytes = maxNulTerminatedUtf8Bytes(pluginId);
        handlerPtr = withContiguousNativeBlock(maxPluginBytes, (base) {
          final (pluginPtr, _) = writeValidatedCStringSlice(
            base,
            maxPluginBytes,
            0,
            pluginId,
            'pluginId',
          );
          final created = webui_handler_create_with_plugin(pluginPtr);
          if (created == nullptr) {
            throwLastWebUIError('webui_handler_create_with_plugin');
          }
          return created;
        });
      }
    } catch (_) {
      webui_protocol_destroy(protocolPtr);
      rethrow;
    }

    return _NativeWebUIRenderer._(
      protocol: protocolPtr,
      handler: handlerPtr,
      plugin: plugin,
      protocolByteLength: protocolBytes.length,
    );
  }

  Pointer<webui_protocol_t> _protocol;
  Pointer<Void> _handler;
  final NativeScratchBuffer _scratch = NativeScratchBuffer();
  bool _isClosed = false;

  @override
  final HydrationPlugin plugin;

  @override
  bool get isClosed => _isClosed;

  void _ensureOpen() {
    if (_isClosed) {
      throw StateError('WebUIRenderer is closed.');
    }
  }

  @override
  List<String> readTokens() {
    _ensureOpen();
    final tokensPtr = webui_protocol_tokens(_protocol);
    if (tokensPtr == nullptr) {
      throwLastWebUIError('webui_protocol_tokens');
    }
    try {
      final joined = decodeNulTerminatedUtf8(tokensPtr);
      if (joined.isEmpty) {
        return const <String>[];
      }
      return joined.split('\n');
    } finally {
      webui_free(tokensPtr);
    }
  }

  @override
  Uint8List renderBytes(
    RenderState state, {
    RenderOptions options = const RenderOptions(),
  }) {
    _ensureOpen();
    final preparedState = prepareRenderStateUtf8(state);
    // Re-verify `_isClosed` after JSON encoding because a user-supplied custom
    // `toJson()` method could have invoked `renderer.close()` re-entrantly.
    _ensureOpen();

    final rawNonce = options.nonce;
    if (rawNonce == null || rawNonce.isEmpty) {
      // Contiguous scratch layout (8/16-byte aligned base):
      //   [0 .. sizeOf<UintPtr>()) : `size_t out_len` scalar out-parameter
      //   [headerBytes .. end)     : NUL-terminated `state`, `entry`, `path`
      final headerBytes = sizeOf<UintPtr>();
      final maxBytes =
          headerBytes +
          (preparedState.bytes.length + 1) +
          maxNulTerminatedUtf8Bytes(options.entryId) +
          maxNulTerminatedUtf8Bytes(options.requestPath);

      final base = _scratch.acquire(maxBytes);
      try {
        final outLenPtr = base.cast<UintPtr>();
        final (statePtr, o1) = _writePreparedState(
          base,
          maxBytes,
          headerBytes,
          preparedState,
        );
        final (entryPtr, o2) = writeValidatedCStringSlice(
          base,
          maxBytes,
          o1,
          options.entryId,
          'options.entryId',
        );
        final (pathPtr, _) = writeValidatedCStringSlice(
          base,
          maxBytes,
          o2,
          options.requestPath,
          'options.requestPath',
        );

        final resultPtr = webui_handler_render(
          _handler,
          _protocol,
          statePtr,
          entryPtr,
          pathPtr,
        );
        if (resultPtr == nullptr) {
          throwLastWebUIError(
            'webui_handler_render',
            entryId: options.entryId,
            requestPath: options.requestPath,
          );
        }
        return _extractAndFreeRenderResult(
          resultPtr,
          outLenPtr,
          entryId: options.entryId,
          requestPath: options.requestPath,
        );
      } finally {
        _scratch.releaseIfTemporary(base);
      }
    }

    // Contiguous scratch layout for nonced renders (natural pointer alignment):
    //   [0 .. optionsStructBytes)            : `webui_render_options_t` struct
    //   [optionsStructBytes .. headerBytes)  : `size_t out_len` out-parameter
    //   [headerBytes .. end)                 : NUL-terminated C strings
    final optionsStructBytes = sizeOf<webui_render_options_t>();
    final headerBytes = optionsStructBytes + sizeOf<UintPtr>();
    final maxBytes =
        headerBytes +
        (preparedState.bytes.length + 1) +
        maxNulTerminatedUtf8Bytes(options.entryId) +
        maxNulTerminatedUtf8Bytes(options.requestPath) +
        maxNulTerminatedUtf8Bytes(rawNonce);

    final base = _scratch.acquire(maxBytes);
    try {
      final optionsPtr = base.cast<webui_render_options_t>();
      final outLenPtr = (base + optionsStructBytes).cast<UintPtr>();
      final (statePtr, o1) = _writePreparedState(
        base,
        maxBytes,
        headerBytes,
        preparedState,
      );
      final (entryPtr, o2) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o1,
        options.entryId,
        'options.entryId',
      );
      final (pathPtr, o3) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o2,
        options.requestPath,
        'options.requestPath',
      );
      final (noncePtr, _) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o3,
        rawNonce,
        'options.nonce',
      );

      optionsPtr.ref
        ..entry_id = entryPtr
        ..request_path = pathPtr
        ..nonce = noncePtr;

      final resultPtr = webui_handler_render_with_options(
        _handler,
        _protocol,
        statePtr,
        optionsPtr,
      );
      if (resultPtr == nullptr) {
        throwLastWebUIError(
          'webui_handler_render_with_options',
          entryId: options.entryId,
          requestPath: options.requestPath,
        );
      }
      return _extractAndFreeRenderResult(
        resultPtr,
        outLenPtr,
        entryId: options.entryId,
        requestPath: options.requestPath,
      );
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  Uint8List _extractAndFreeRenderResult(
    Pointer<webui_render_t> resultPtr,
    Pointer<UintPtr> outLenPtr, {
    required String entryId,
    required String requestPath,
  }) {
    String? errorMessage;
    try {
      final bytesPtr = webui_render_bytes(resultPtr, outLenPtr);
      if (bytesPtr == nullptr) {
        errorMessage = readLastWebUIErrorMessage();
      } else {
        return copyBorrowedBytes(bytesPtr, outLenPtr.value);
      }
    } finally {
      webui_render_free(resultPtr);
    }
    throw WebUIException(
      operation: 'webui_render_bytes',
      message: errorMessage,
      entryId: entryId,
      requestPath: requestPath,
    );
  }

  @override
  String renderHtml(
    RenderState state, {
    RenderOptions options = const RenderOptions(),
  }) => utf8.decode(renderBytes(state, options: options));

  @override
  Uint8List renderPartialBytes(
    RenderState state, {
    String entryId = 'index.html',
    required String requestPath,
    String inventoryHex = '',
  }) {
    _ensureOpen();
    final preparedState = prepareRenderStateUtf8(state);
    _ensureOpen();

    final maxBytes =
        (preparedState.bytes.length + 1) +
        maxNulTerminatedUtf8Bytes(entryId) +
        maxNulTerminatedUtf8Bytes(requestPath) +
        maxNulTerminatedUtf8Bytes(inventoryHex);

    final base = _scratch.acquire(maxBytes);
    try {
      final (statePtr, o1) = _writePreparedState(
        base,
        maxBytes,
        0,
        preparedState,
      );
      final (entryPtr, o2) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o1,
        entryId,
        'entryId',
      );
      final (pathPtr, o3) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o2,
        requestPath,
        'requestPath',
      );
      final (inventoryPtr, _) = writeValidatedCStringSlice(
        base,
        maxBytes,
        o3,
        inventoryHex,
        'inventoryHex',
      );

      final outPtr = webui_protocol_render_partial(
        _protocol,
        statePtr,
        entryPtr,
        pathPtr,
        inventoryPtr,
      );
      if (outPtr == nullptr) {
        throwLastWebUIError(
          'webui_protocol_render_partial',
          entryId: entryId,
          requestPath: requestPath,
        );
      }
      try {
        return copyNulTerminatedBytes(outPtr);
      } finally {
        webui_free(outPtr);
      }
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  @override
  Uint8List renderComponentTemplatesBytes(
    List<String> componentTags, {
    String inventoryHex = '',
  }) {
    _ensureOpen();
    for (var i = 0; i < componentTags.length; i++) {
      validateNoInteriorNul(componentTags[i], 'componentTags[$i]');
    }
    final tagsBytes = encodeJsonToUtf8(componentTags);
    _ensureOpen();

    final maxBytes =
        (tagsBytes.length + 1) + maxNulTerminatedUtf8Bytes(inventoryHex);
    final base = _scratch.acquire(maxBytes);
    try {
      final (tagsPtr, nextOffset) = writeNulTerminatedSlice(
        base,
        maxBytes,
        0,
        tagsBytes,
      );
      final (inventoryPtr, _) = writeValidatedCStringSlice(
        base,
        maxBytes,
        nextOffset,
        inventoryHex,
        'inventoryHex',
      );

      final outPtr = webui_protocol_render_component_templates(
        _protocol,
        tagsPtr,
        inventoryPtr,
      );
      if (outPtr == nullptr) {
        throwLastWebUIError('webui_protocol_render_component_templates');
      }
      try {
        return copyNulTerminatedBytes(outPtr);
      } finally {
        webui_free(outPtr);
      }
    } finally {
      _scratch.releaseIfTemporary(base);
    }
  }

  @override
  WebUIStreamingSession openStream({
    RenderOptions options = const RenderOptions(),
  }) {
    _ensureOpen();
    return createWebUIStreamingSession(
      handler: _handler,
      protocol: _protocol,
      options: options,
      scratch: _scratch,
    );
  }

  @override
  Stream<Uint8List> streamBytes(
    RenderState initialState, {
    RenderOptions options = const RenderOptions(),
    required BoundaryResolver onBoundary,
  }) => streamWebUIBytes(
    this,
    initialState,
    options: options,
    onBoundary: onBoundary,
  );

  @override
  void close() {
    if (_isClosed) {
      return;
    }
    _isClosed = true;
    // Detach GC finalizers before freeing handles so background finalization
    // can never double-free `_handler` or `_protocol`.
    _handlerFinalizer.detach(this);
    _protocolFinalizer.detach(this);
    _scratch.dispose();
    final handler = _handler;
    final protocol = _protocol;
    _handler = nullptr;
    _protocol = nullptr;
    webui_handler_destroy(handler);
    webui_protocol_destroy(protocol);
  }
}
