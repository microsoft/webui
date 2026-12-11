// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:typed_data';

import 'ffi/staging.dart';

const String _reservedWebUIKey = r'$webui';
final Uint8List _emptyJsonObjectBytes = Uint8List.fromList(const <int>[
  0x7b,
  0x7d,
]);

/// Trusted unescaped document HTML and asset-base overrides serialized under
/// `"$webui"` (`"headEnd"`, `"bodyStart"`, `"bodyEnd"`, `"assetBase"`,
/// omitting `null` fields).
final class WebUIDocumentInjection {
  /// Creates trusted document injection metadata for WebUI's `"$webui"` key.
  const WebUIDocumentInjection({
    this.headEnd,
    this.bodyStart,
    this.bodyEnd,
    this.assetBase,
  });

  /// Raw HTML inserted immediately before `</head>`.
  final String? headEnd;

  /// Raw HTML inserted immediately after `<body>`.
  final String? bodyStart;

  /// Raw HTML inserted immediately before `</body>`.
  final String? bodyEnd;

  /// Base URL prefix applied to compiled asset references (non-null `''` is
  /// serialized and validated by WebUI).
  final String? assetBase;

  /// Whether all four injection fields are `null` (`assetBase: ''` is
  /// non-empty).
  bool get isEmpty =>
      headEnd == null &&
      bodyStart == null &&
      bodyEnd == null &&
      assetBase == null;

  /// Validates non-`null` fields for interior NUL characters and serializes
  /// this metadata to WebUI's `"$webui"` JSON object format, omitting `null`
  /// fields.
  Map<String, String> toJson() => encodeInjectionWireMap(this);

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is WebUIDocumentInjection &&
          other.headEnd == headEnd &&
          other.bodyStart == bodyStart &&
          other.bodyEnd == bodyEnd &&
          other.assetBase == assetBase);

  @override
  int get hashCode => Object.hash(headEnd, bodyStart, bodyEnd, assetBase);
}

/// Validates [injection] fields for interior NUL characters and returns the
/// `"$webui"` wire map omitting `null` fields.
Map<String, String> encodeInjectionWireMap(WebUIDocumentInjection injection) {
  final headEnd = injection.headEnd;
  final bodyStart = injection.bodyStart;
  final bodyEnd = injection.bodyEnd;
  final assetBase = injection.assetBase;
  if (headEnd != null) {
    validateNoInteriorNul(headEnd, 'injection.headEnd');
  }
  if (bodyStart != null) {
    validateNoInteriorNul(bodyStart, 'injection.bodyStart');
  }
  if (bodyEnd != null) {
    validateNoInteriorNul(bodyEnd, 'injection.bodyEnd');
  }
  if (assetBase != null) {
    validateNoInteriorNul(assetBase, 'injection.assetBase');
  }
  return <String, String>{
    'headEnd': ?headEnd,
    'bodyStart': ?bodyStart,
    'bodyEnd': ?bodyEnd,
    'assetBase': ?assetBase,
  };
}

/// Request-scoped options matching C's `webui_render_options_t` 1:1.
final class RenderOptions {
  /// Creates per-request rendering options.
  const RenderOptions({
    this.entryId = 'index.html',
    this.requestPath = '/',
    this.nonce,
  });

  /// Compiled HTML entry document inside `protocol.bin` (for example
  /// `'index.html'`).
  final String entryId;

  /// Request pathname matched against compiled `<route>` directives (for
  /// example `'/'`).
  final String requestPath;

  /// Optional per-request CSP nonce applied to WebUI `<script>` and `<meta>`
  /// tags.
  final String? nonce;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is RenderOptions &&
          other.entryId == entryId &&
          other.requestPath == requestPath &&
          other.nonce == nonce);

  @override
  int get hashCode => Object.hash(entryId, requestPath, nonce);
}

/// JSON state input for buffered renders, partial routes, and `<boundary>`
/// slots.
///
/// Declared as a Dart 3 `sealed class` (closed algebraic sum type) so callers
/// construct typed variants while [encodeRenderStateToUtf8] switches
/// exhaustively over the four private representations at compile time.
sealed class RenderState {
  const RenderState._();

  /// Empty JSON object (`{}`), optionally carrying trusted [injection] under
  /// `"$webui"`.
  const factory RenderState.empty({WebUIDocumentInjection? injection}) =
      _EmptyRenderState;

  /// JSON-serializable [data] map rejecting top-level `"$webui"` keys in
  /// `O(1)`; pass trusted raw HTML or `assetBase` metadata via [injection].
  factory RenderState.fromMap(
    Map<String, Object?> data, {
    WebUIDocumentInjection? injection,
  }) {
    _rejectReservedWebUIKey(data);
    if (injection != null) {
      encodeInjectionWireMap(injection);
    }
    return _MapRenderState(data, injection: injection);
  }

  /// Trusted pre-serialized UTF-8 [json] object string passed directly to
  /// `libwebui_ffi` without `"$webui"` key filtering.
  factory RenderState.fromJson(String json) {
    validateNoInteriorNul(json, 'json');
    return _JsonRenderState(json);
  }

  /// Trusted pre-serialized UTF-8 JSON object bytes [utf8Json] passed directly
  /// to `libwebui_ffi` without Dart UTF-8 decoding, cloning, or `"$webui"` key
  /// filtering.
  ///
  /// Callers must treat [utf8Json] as immutable until the render or stream
  /// session start consuming this [RenderState] has completed.
  factory RenderState.fromUtf8(Uint8List utf8Json) {
    validateNoInteriorNulBytes(utf8Json, 'utf8Json');
    return _Utf8RenderState(utf8Json);
  }

  /// Returns a [RenderState] attaching [injection] across all variants.
  ///
  /// Returns `this` in `O(1)` when [WebUIDocumentInjection.isEmpty] is `true`.
  /// When non-empty on [RenderState.fromJson] or [RenderState.fromUtf8],
  /// decodes the JSON object and merges `"$webui"`, throwing an [ArgumentError]
  /// if the payload is malformed JSON, not a JSON object, or already defines a
  /// top-level `"$webui"` key.
  RenderState withInjection(WebUIDocumentInjection injection);
}

final class _EmptyRenderState extends RenderState {
  const _EmptyRenderState({this.injection}) : super._();

  final WebUIDocumentInjection? injection;

  @override
  RenderState withInjection(WebUIDocumentInjection injection) {
    encodeInjectionWireMap(injection);
    if (injection.isEmpty) {
      return this;
    }
    return _EmptyRenderState(injection: injection);
  }
}

final class _MapRenderState extends RenderState {
  const _MapRenderState(this.data, {this.injection}) : super._();

  final Map<String, Object?> data;
  final WebUIDocumentInjection? injection;

  @override
  RenderState withInjection(WebUIDocumentInjection injection) {
    encodeInjectionWireMap(injection);
    _rejectReservedWebUIKey(data);
    if (injection.isEmpty) {
      return this;
    }
    return _MapRenderState(data, injection: injection);
  }
}

final class _JsonRenderState extends RenderState {
  const _JsonRenderState(this.json) : super._();

  final String json;

  @override
  RenderState withInjection(WebUIDocumentInjection injection) {
    encodeInjectionWireMap(injection);
    if (injection.isEmpty) {
      return this;
    }
    final decoded = _decodeJsonObjectForInjection(json, 'json');
    return _MapRenderState(decoded, injection: injection);
  }
}

final class _Utf8RenderState extends RenderState {
  const _Utf8RenderState(this.utf8Json) : super._();

  final Uint8List utf8Json;

  @override
  RenderState withInjection(WebUIDocumentInjection injection) {
    encodeInjectionWireMap(injection);
    if (injection.isEmpty) {
      return this;
    }
    validateNoInteriorNulBytes(utf8Json, 'utf8Json');
    final String jsonText;
    try {
      jsonText = utf8.decode(utf8Json);
    } on FormatException catch (error) {
      throw ArgumentError.value(
        utf8Json,
        'utf8Json',
        'Must contain valid UTF-8 JSON to attach WebUIDocumentInjection: '
            '${error.message}',
      );
    }
    final decoded = _decodeJsonObjectForInjection(jsonText, 'utf8Json');
    return _MapRenderState(decoded, injection: injection);
  }
}

/// Serializes [state] to validated UTF-8 JSON bytes ready for contiguous FFI
/// staging without interior `0x00` bytes.
Uint8List encodeRenderStateToUtf8(RenderState state) {
  switch (state) {
    case _EmptyRenderState(:final injection):
      if (injection == null || injection.isEmpty) {
        return _emptyJsonObjectBytes;
      }
      final bytes = _encodeJsonToUtf8(<String, Object?>{
        _reservedWebUIKey: encodeInjectionWireMap(injection),
      });
      validateNoInteriorNulBytes(bytes, 'state');
      return bytes;

    case _MapRenderState(:final data, :final injection):
      // Guard before serialization (avoiding a defensive `Map.of` clone when
      // `injection` is empty), then re-check after `_encodeJsonToUtf8` in case
      // a nested custom object's `toJson()` callback mutated `data` in-flight.
      _rejectReservedWebUIKey(data);
      final Object payload;
      if (injection == null || injection.isEmpty) {
        payload = data;
      } else {
        payload = <String, Object?>{
          ...data,
          _reservedWebUIKey: encodeInjectionWireMap(injection),
        };
      }
      final bytes = _encodeJsonToUtf8(payload);
      _rejectReservedWebUIKey(data);
      validateNoInteriorNulBytes(bytes, 'state');
      return bytes;

    case _JsonRenderState(:final json):
      validateNoInteriorNul(json, 'json');
      return utf8.encode(json);

    case _Utf8RenderState(:final utf8Json):
      // Zero-Dart-copy fast path: verify absence of interior C-string NUL
      // terminators and return the caller's slice for direct native staging.
      validateNoInteriorNulBytes(utf8Json, 'utf8Json');
      return utf8Json;
  }
}

void _rejectReservedWebUIKey(Map<String, Object?> data) {
  if (data.containsKey(_reservedWebUIKey)) {
    throw ArgumentError.value(
      data,
      'data',
      'Top-level "\$webui" key is reserved; supply document metadata via '
          'WebUIDocumentInjection.',
    );
  }
}

Map<String, Object?> _decodeJsonObjectForInjection(
  String jsonText,
  String argName,
) {
  final Object? decoded;
  try {
    decoded = jsonDecode(jsonText);
  } on FormatException catch (error) {
    throw ArgumentError.value(
      jsonText,
      argName,
      'Must be valid JSON to attach WebUIDocumentInjection: ${error.message}',
    );
  }
  if (decoded is! Map<String, Object?>) {
    throw ArgumentError.value(
      jsonText,
      argName,
      'Must decode to a JSON object to attach WebUIDocumentInjection.',
    );
  }
  if (decoded.containsKey(_reservedWebUIKey)) {
    throw ArgumentError.value(
      jsonText,
      argName,
      'Pre-serialized JSON already contains reserved "\$webui" key.',
    );
  }
  return decoded;
}

Uint8List _encodeJsonToUtf8(Object value) {
  final encoded = JsonUtf8Encoder().convert(value);
  return encoded is Uint8List ? encoded : Uint8List.fromList(encoded);
}
