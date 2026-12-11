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
    final pluginId = plugin._nativePluginId;
    if (pluginId == null) {
      final created = webui_handler_create();
      if (created == nullptr) {
        final message = readLastWebUIErrorMessage();
        webui_protocol_destroy(protocolPtr);
        throw WebUIException(
          operation: 'webui_handler_create',
          message: message,
        );
      }
      handlerPtr = created;
    } else {
      final pluginBytes = encodeValidatedCStringUtf8(pluginId, 'pluginId');
      String? failureMessage;
      Pointer<Void> created = nullptr;
      withContiguousNativeBlock(pluginBytes.length + 1, (base) {
        final (pluginPtr, _) = writeNulTerminatedSlice(
          base,
          pluginBytes.length + 1,
          0,
          pluginBytes,
        );
        created = webui_handler_create_with_plugin(pluginPtr);
        if (created == nullptr) {
          failureMessage = readLastWebUIErrorMessage();
        }
      });
      if (created == nullptr) {
        webui_protocol_destroy(protocolPtr);
        throw WebUIException(
          operation: 'webui_handler_create_with_plugin',
          message: failureMessage ?? unknownNativeWebUIError,
        );
      }
      handlerPtr = created;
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
    final stateBytes = encodeRenderStateToUtf8(state);
    // Re-verify `_isClosed` after JSON encoding because a user-supplied custom
    // `toJson()` method could have invoked `renderer.close()` re-entrantly.
    _ensureOpen();

    if (nonceBytes == null || nonceBytes.isEmpty) {
      // Contiguous block layout (16-byte aligned `malloc` base):
      //   [0 .. sizeOf<UintPtr>()) : `size_t out_len` scalar out-parameter
      //   [headerBytes .. end)     : NUL-terminated `state`, `entry`, `path`
      final headerBytes = sizeOf<UintPtr>();
      final totalBytes =
          headerBytes +
          (stateBytes.length + 1) +
          (entryBytes.length + 1) +
          (pathBytes.length + 1);

      return withContiguousNativeBlock(totalBytes, (base) {
        final outLenPtr = base.cast<UintPtr>();
        var offset = headerBytes;
        final (statePtr, o1) = writeNulTerminatedSlice(
          base,
          totalBytes,
          offset,
          stateBytes,
        );
        offset = o1;
        final (entryPtr, o2) = writeNulTerminatedSlice(
          base,
          totalBytes,
          offset,
          entryBytes,
        );
        offset = o2;
        final (pathPtr, _) = writeNulTerminatedSlice(
          base,
          totalBytes,
          offset,
          pathBytes,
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
      });
    }

    // Contiguous block layout for nonced renders (natural pointer alignment):
    //   [0 .. optionsStructBytes)            : `webui_render_options_t` struct
    //   [optionsStructBytes .. headerBytes)  : `size_t out_len` out-parameter
    //   [headerBytes .. totalBytes)          : NUL-terminated C strings
    final optionsStructBytes = sizeOf<webui_render_options_t>();
    final headerBytes = optionsStructBytes + sizeOf<UintPtr>();
    final totalBytes =
        headerBytes +
        (stateBytes.length + 1) +
        (entryBytes.length + 1) +
        (pathBytes.length + 1) +
        (nonceBytes.length + 1);

    return withContiguousNativeBlock(totalBytes, (base) {
      final optionsPtr = base.cast<webui_render_options_t>();
      final outLenPtr = (base + optionsStructBytes).cast<UintPtr>();
      var offset = headerBytes;
      final (statePtr, o1) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        stateBytes,
      );
      offset = o1;
      final (entryPtr, o2) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        entryBytes,
      );
      offset = o2;
      final (pathPtr, o3) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        pathBytes,
      );
      offset = o3;
      final (noncePtr, _) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        nonceBytes,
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
    });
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
    final entryBytes = encodeValidatedCStringUtf8(entryId, 'entryId');
    final pathBytes = encodeValidatedCStringUtf8(requestPath, 'requestPath');
    final inventoryBytes = encodeValidatedCStringUtf8(
      inventoryHex,
      'inventoryHex',
    );
    final stateBytes = encodeRenderStateToUtf8(state);
    _ensureOpen();

    final totalBytes =
        (stateBytes.length + 1) +
        (entryBytes.length + 1) +
        (pathBytes.length + 1) +
        (inventoryBytes.length + 1);

    return withContiguousNativeBlock(totalBytes, (base) {
      var offset = 0;
      final (statePtr, o1) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        stateBytes,
      );
      offset = o1;
      final (entryPtr, o2) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        entryBytes,
      );
      offset = o2;
      final (pathPtr, o3) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        pathBytes,
      );
      offset = o3;
      final (inventoryPtr, _) = writeNulTerminatedSlice(
        base,
        totalBytes,
        offset,
        inventoryBytes,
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
    });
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
    final inventoryBytes = encodeValidatedCStringUtf8(
      inventoryHex,
      'inventoryHex',
    );
    final encodedTags = JsonUtf8Encoder().convert(componentTags);
    final tagsBytes = encodedTags is Uint8List
        ? encodedTags
        : Uint8List.fromList(encodedTags);
    validateNoInteriorNulBytes(tagsBytes, 'componentTags');
    _ensureOpen();

    final totalBytes = (tagsBytes.length + 1) + (inventoryBytes.length + 1);
    return withContiguousNativeBlock(totalBytes, (base) {
      final (tagsPtr, nextOffset) = writeNulTerminatedSlice(
        base,
        totalBytes,
        0,
        tagsBytes,
      );
      final (inventoryPtr, _) = writeNulTerminatedSlice(
        base,
        totalBytes,
        nextOffset,
        inventoryBytes,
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
    });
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
    final handler = _handler;
    final protocol = _protocol;
    _handler = nullptr;
    _protocol = nullptr;
    webui_handler_destroy(handler);
    webui_protocol_destroy(protocol);
  }
}
