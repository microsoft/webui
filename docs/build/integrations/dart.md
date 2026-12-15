---
title: "Dart"
description: "Import the official Dart FFI binding via Pub git:, configure the standalone native SDK, and render or stream compiled templates."
---

# Dart

The `package:microsoft_webui` package binds WebUI's native Rust C ABI (`webui_ffi`)
using `dart:ffi` `@Native` external symbols and Dart 3.14+ Native Assets build
hooks. It renders compiled `protocol.bin` bundles directly into UTF-8 bytes
without running a JavaScript engine. The package manages native handles; your
application owns HTTP transport, request routing, and static asset delivery.

## Installation

> `package:microsoft_webui` is **not published to pub.dev yet**. Add it from the
> `dart` subdirectory of `microsoft/webui` via a pinned Pub `git:` dependency
> paired with the matching standalone native SDK archive.

You need **Dart 3.14 or newer** and the standalone WebUI native SDK matching
`webuiSdkVersion`, your operating system, and CPU architecture. Unlike `cgo`,
Dart's Native Assets hook bundles the prebuilt shared library directly without
requiring a host C compiler at build time.

Add the `git:` dependency to your application's `pubspec.yaml`, pinned to a
release tag that includes `dart/` or a commit SHA on `main`:

```yaml
dependencies:
  microsoft_webui:
    git:
      url: https://github.com/microsoft/webui.git
      path: dart
      ref: v3.6.0 # replace with a release tag containing dart/ or a main commit SHA
```

Select the native SDK archive using `webuiSdkVersion` (exported by
`package:microsoft_webui/microsoft_webui.dart`), not a mapped Pub hotfix
version. Stable versions match (`3.6.0`); native `3.6.0-hotfix.1` maps to Pub
version `3.6.0+hotfix.1` in `dart/pubspec.yaml` so Pub orders the hotfix above
`3.6.0` and below `3.6.1`, while `webuiSdkVersion` remains `'3.6.0-hotfix.1'` to
match `sdk.json`.

### Standalone native SDK setup

`dart/hook/build.dart` is **strictly offline** and never downloads binaries over
the network. Download the matching `webui-sdk-<version>-<os>-<arch>.tar.gz`
archive (`linux-x64`, `linux-arm64`, `darwin-arm64`, `darwin-x64`, `win32-x64`,
or `win32-arm64`) and its `.sha256` checksum file from
[GitHub Releases](https://github.com/microsoft/webui/releases), verify the
checksum, and extract the archive into `.webui/sdk` at your application's
workspace root using `-m` (`--touch`) so archive modification timestamps do not
sit behind generated build outputs:

```bash
mkdir -p .webui/sdk
tar -xzmf webui-sdk-3.6.0-linux-x64.tar.gz -C .webui/sdk
```

With `.webui/sdk` present, `dart pub get`, `dart run`, `dart test`, and
`dart build cli` discover, SHA-256-verify, and bundle `libwebui_ffi`
automatically with zero extra configuration.

Supported native targets are Windows (MSVC), macOS, and GNU/Linux (`glibc`) on
`x64` and `ARM64`. Linux `musl` targets (such as Alpine containers without a
`glibc` runtime) are rejected at build time with a `BuildError`.

### Explicit SDK or library overrides

Because Dart's `hooks_runner` strips arbitrary ambient environment variables
from build hooks, configure custom SDK locations in your application root
`pubspec.yaml` under `hooks.user_defines`:

```yaml
hooks:
  user_defines:
    microsoft_webui:
      # Option A (Tier 2): path to an extracted standalone SDK directory
      sdk_dir: /opt/webui/sdk

      # Option B (Tier 1): direct path to a locally built shared library
      # (mutually exclusive with sdk_dir; skips sdk.json verification)
      # lib_path: ../webui/target/release/libwebui_ffi.so
```

Relative paths in `sdk_dir` or `lib_path` resolve against the directory
containing the `pubspec.yaml` that declares them. Passing both `sdk_dir` and
`lib_path` fails closed with a `BuildError`.

## Build once, render repeatedly

Compile your templates with the matching WebUI CLI release:

```bash
webui build ./src --out ./dist --plugin webui
```

Load `dist/protocol.bin` once at server startup, reuse `WebUIRenderer` across
concurrent requests on that isolate, drain in-flight handlers on shutdown before
closing the renderer, and write the returned UTF-8 HTML bytes directly to
`HttpResponse`:

```dart
import 'dart:async';
import 'dart:io';

import 'package:microsoft_webui/microsoft_webui.dart';

Future<void> main() async {
  final renderer = WebUIRenderer.fromFileSync('dist/protocol.bin');
  final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 8080);
  final inFlight = <Future<void>>{};
  final serverDone = Completer<void>();

  Future<void> handleRequest(HttpRequest request) async {
    var responseCommitted = false;
    try {
      final htmlBytes = renderer.renderBytes(
        RenderState.fromMap({
          'title': 'Hello from Dart',
          'message': 'Rendered natively through Rust FFI',
        }),
        options: RenderOptions(requestPath: request.uri.path),
      );
      request.response
        ..statusCode = HttpStatus.ok
        ..headers.contentType = ContentType.html
        ..contentLength = htmlBytes.length;
      responseCommitted = true;
      request.response.add(htmlBytes);
    } catch (error) {
      stderr.writeln(error);
      if (!responseCommitted) {
        try {
          request.response
            ..statusCode = HttpStatus.internalServerError
            ..write('Internal Server Error');
        } on Object {
          // Headers were already committed or the client disconnected.
        }
      }
    } finally {
      try {
        await request.response.close();
      } on Object {
        // Client disconnected before the response finished closing.
      }
    }
  }

  server.listen(
    (request) {
      late final Future<void> task;
      task = handleRequest(request).whenComplete(() => inFlight.remove(task));
      inFlight.add(task);
    },
    onDone: serverDone.complete,
  );

  unawaited(
    ProcessSignal.sigint.watch().first.then((_) async {
      await server.close();
    }),
  );

  try {
    await serverDone.future;
    await Future.wait(inFlight.toList());
  } finally {
    renderer.close();
  }
}
```

`renderBytes` returns an owned `Uint8List` without an extra Dart UTF-8 String
decode/encode round-trip. Use `renderHtml` when you specifically need a Dart
`String`.

`RenderOptions` defaults to `entryId: 'index.html'`, `requestPath: '/'`, and
`nonce: null`. Pass the URL's encoded path (`request.uri.path`) so WebUI splits
route segments before decoding path parameters.

For nonce-based Content Security Policy, pass a fresh per-response cryptographic
nonce via `RenderOptions(nonce: nonce)` and authorize the same value in your
`Content-Security-Policy` response header. Nonces are scoped to that render or
streaming session and never leak onto subsequent un-nonced requests.

## State encoding and document injection

`RenderState` is a sealed hierarchy offering four ways to supply request state:

| Constructor | Behavior |
| --- | --- |
| `RenderState.empty({injection})` | Serializes `{}` (or `{"$webui": ...}` when `injection` is non-empty) |
| `RenderState.fromMap(data, {injection})` | Encodes `Map<String, Object?>` directly to UTF-8 JSON bytes via `JsonUtf8Encoder`; rejects a top-level `"$webui"` key in `data` with `ArgumentError` |
| `RenderState.fromJson(json)` | Passes a pre-serialized JSON object `String` straight to Rust |
| `RenderState.fromUtf8(utf8Json)` | Zero-Dart-copy fast path staging caller `Uint8List` UTF-8 JSON bytes directly into native memory |

Use `WebUIDocumentInjection` (`headEnd`, `bodyStart`, `bodyEnd`, `assetBase`) on
`RenderState.empty`, `RenderState.fromMap`, or `state.withInjection(injection)`
to populate the reserved `"$webui"` document channel cleanly. Raw
`RenderState.fromJson` and `RenderState.fromUtf8` pass pre-serialized JSON
directly to Rust without Dart JSON parsing on the hot path, so any `"$webui"`
key already present in raw JSON is honored by Rust. Calling
`state.withInjection(injection)` with a non-empty injection decodes the raw JSON
object and throws `ArgumentError` if a top-level `"$webui"` key is already
present rather than replacing it.

<webui-blockquote appearance="warning" title="Trusted HTML, not escaped input" icon="⚠️">

`WebUIDocumentInjection` fields (`headEnd`, `bodyStart`, `bodyEnd`) and raw
`"$webui"` JSON members are injected **verbatim** without HTML escaping. Only
pass trusted build-time markup or markup you have already escaped yourself.

</webui-blockquote>

## Partial navigation, component templates, and CSS tokens

```dart
// Complete JSON payload for client router partial navigation:
final partialJson = renderer.renderPartialBytes(
  RenderState.fromMap({'title': 'Profile'}),
  requestPath: '/users/42',
  inventoryHex: clientInventoryHex,
);

// On-demand component <template> payloads:
final templatesJson = renderer.renderComponentTemplatesBytes(
  ['user-card', 'greeting-card'],
  inventoryHex: clientInventoryHex,
);

// Discovered CSS custom-property token names in build order:
final List<String> cssTokens = renderer.readTokens();
```

## Progressive (`<boundary>`) streaming

Templates containing [`<boundary>`](/learn/directives/boundary) slots can stream
their initial HTML shell immediately while asynchronous data resolves.

### High-level `Stream<Uint8List>` (`streamBytes`)

`renderer.streamBytes` drives a `BoundaryMode.finalMode` session lazily when
subscribed, propagating `HttpResponse.addStream` pause/resume backpressure and
closing the native session automatically on completion, error, or client
disconnect. Disable `HttpResponse.bufferOutput` before streaming so `dart:io`
flushes the initial HTML shell immediately rather than holding small chunks in
its user-space output buffer while boundaries resolve:

```dart
final byteStream = renderer.streamBytes(
  RenderState.fromMap({'title': 'Live Feed'}),
  options: const RenderOptions(requestPath: '/stream'),
  onBoundary: (BoundaryDescriptor boundary) async {
    return switch ((boundary.name, boundary.key)) {
      ('feed', NoBoundaryKey()) => await loadFeedState(),
      ('user-card', StringBoundaryKey(:final value)) => await loadUser(value),
      ('rank-slot', NumberBoundaryKey(:final value)) => await loadRank(value),
      _ => RenderState.empty(),
    };
  },
);

request.response.bufferOutput = false;
request.response.headers
  ..contentType = ContentType.html
  ..set('X-Accel-Buffering', 'no');
await request.response.addStream(byteStream);
await request.response.close();
```

### Pull-based `WebUIStreamingSession` (`openStream`)

For fine-grained control - including `BoundaryMode.updatable` slots, live
in-stream `session.update(instanceId, patchState)` patches, `resumeCurrent()`
against retained state, and hybrid out-of-order deferral via `advance()` when
`boundary.deferrable` is `true` (polling `session.deferredCount` until all
deferred boundaries resolve before the final `advance()`) - open a pull-based
`WebUIStreamingSession` directly inside `try` / `finally`:

```dart
response.bufferOutput = false;
final session = renderer.openStream(
  options: const RenderOptions(requestPath: '/stream'),
);
try {
  var step = session.start(initialState);
  if (step.bytes.isNotEmpty) response.add(step.bytes);

  while (!step.done) {
    final boundary = step.boundary;
    if (boundary != null) {
      step = session.resume(
        boundary.instanceId,
        await resolveInitialSlot(boundary),
        mode: BoundaryMode.updatable,
      );
      if (step.bytes.isNotEmpty) response.add(step.bytes);

      final patchBytes = session.update(boundary.instanceId, patchState);
      if (patchBytes.isNotEmpty) response.add(patchBytes);
    } else {
      step = session.advance();
      if (step.bytes.isNotEmpty) response.add(step.bytes);
    }
  }
} finally {
  session.close();
}
```

## Isolate ownership, lifecycle, and errors

- **Single-isolate handles:** `WebUIRenderer` and `WebUIStreamingSession` are
  bound to the Dart isolate that created them and cannot be sent across
  `SendPort`s. To scale across CPU cores, pass the immutable `protocol.bin`
  `Uint8List` (or file path) to each worker isolate (`Isolate.run` or
  `Isolate.spawn`) and construct one `WebUIRenderer` per isolate.
- **Deterministic cleanup:** Call `renderer.close()` during server shutdown and
  `session.close()` when driving `openStream` manually. `close()` is idempotent;
  subsequent operations throw `StateError`. `NativeFinalizer` attachments act as
  a GC safety net for abandoned objects, and active streaming sessions safely
  outlive an early `renderer.close()` because the native Rust `Arc<Protocol>`
  remains retained until the session closes.
- **Typed exceptions:** Invalid Dart arguments (empty `protocolBytes`, top-level
  `"$webui"` in `RenderState.fromMap`, or interior `0x00` / `'\x00'` bytes in C
  string parameters; JSON's escaped `\u0000` remains valid) throw
  `ArgumentError`. Out-of-range `uint32` boundary IDs throw `RangeError`. Native
  Rust failures throw `WebUIException` carrying `operation`, `message`, and any
  active `entryId` and `requestPath`.

## Standalone deployment (`dart build cli`)

Compile your server into a self-contained native bundle with `dart build cli`:

```bash
dart build cli -t bin/server.dart -o build/cli
```

Dart invokes `hook/build.dart`, verifies `.webui/sdk` (or your `user_defines`
override), and bundles both the AOT-compiled server executable and the shared
`webui_ffi` library inside `build/cli/bundle/` (`bin/` and `lib/`). Ship
`build/cli/bundle/` alongside your compiled `dist/protocol.bin` and static
assets - neither the Dart SDK, `.webui/sdk`, Node.js, nor Rust is needed on the
production host.
