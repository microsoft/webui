# WebUI for Dart (`package:microsoft_webui`)

Official server-side Dart `3.14+` Foreign Function Interface (`dart:ffi`)
binding for Microsoft WebUI compiled HTML, CSS, and progressive `<boundary>`
streaming templates. Requires Dart `3.14+` on Linux (`glibc`, `x64`/`arm64`),
macOS (`arm64`/`x64`), or Windows (`MSVC`, `x64`/`arm64`), and a matching
standalone native WebUI SDK (`webuiSdkVersion`).

See the [Dart integration guide](https://microsoft.github.io/webui/build/integrations/dart/) for full
installation, SDK setup, CSP nonce, partial navigation, and streaming examples.

## Installation

Until `package:microsoft_webui` is published to `pub.dev`, depend on the `dart`
subdirectory via a Pub `git:` dependency pinned to a release tag that includes
`dart/` or a commit SHA on `main`, paired with the standalone native SDK
matching `webuiSdkVersion`:

```yaml
dependencies:
  microsoft_webui:
    git:
      url: https://github.com/microsoft/webui.git
      path: dart
      ref: v3.6.0 # replace with a release tag containing dart/ or a main commit SHA
```

Compile your HTML and CSS templates ahead of time with the version-matched
`webui` CLI:

```sh
webui build ./src --out ./dist --plugin webui
```

## Offline Native SDK Discovery (`hook/build.dart`)

`package:microsoft_webui` never downloads native binaries over the network.
Extract the matching standalone `webui-sdk-<version>-<os>-<arch>.tar.gz` release
archive (`linux-x64`, `linux-arm64`, `darwin-arm64`, `darwin-x64`, `win32-x64`,
or `win32-arm64`) into `<workspace_root>/.webui/sdk` (pass `-m` to `tar` so
extracted file modification times invalidate Dart's hook cache):

```sh
mkdir -p .webui/sdk
tar -xzmf webui-sdk-3.6.0-linux-x64.tar.gz -C .webui/sdk
```

Because Dart executes `hook/build.dart` in a semi-hermetic subprocess that
strips `WEBUI_SDK_DIR`, `WEBUI_LIB_PATH`, and `webui sdk exec` environment
variables, explicit overrides are configured in your root `pubspec.yaml`:

```yaml
hooks:
  user_defines:
    microsoft_webui:
      sdk_dir: path/to/webui-sdk
      # Or point directly at a local Rust build of libwebui_ffi:
      # lib_path: target/release/libwebui_ffi.so
```

## Quick Start (`dart:io`)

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
      if (request.uri.path == '/stream') {
        final chunks = renderer.streamBytes(
          RenderState.fromMap({
            'title': 'Streaming',
            'message': 'Dart & WebUI',
            'heading': 'Live',
            'userKey': 'u-42',
            'rankKey': 1,
          }),
          options: const RenderOptions(requestPath: '/stream'),
          onBoundary: (boundary) async => RenderState.fromMap({
            'label': 'Resolved ${boundary.name}',
          }),
        );
        await for (final chunk in chunks) {
          if (!responseCommitted) {
            request.response
              ..statusCode = HttpStatus.ok
              ..bufferOutput = false
              ..headers.contentType = ContentType.html;
            responseCommitted = true;
          }
          request.response.add(chunk);
          await request.response.flush();
        }
        if (!responseCommitted) {
          request.response
            ..statusCode = HttpStatus.ok
            ..headers.contentType = ContentType.html
            ..contentLength = 0;
          responseCommitted = true;
        }
        return;
      }

      final htmlBytes = renderer.renderBytes(
        RenderState.fromMap({
          'title': 'Hello',
          'message': 'Dart & WebUI',
          'cardLabel': 'WebUI Card',
        }),
        options: RenderOptions(requestPath: request.uri.path),
      );
      request.response
        ..statusCode = HttpStatus.ok
        ..headers.contentType = ContentType.html
        ..contentLength = htmlBytes.length;
      responseCommitted = true;
      request.response.add(htmlBytes);
    } catch (error, stackTrace) {
      try {
        stderr.writeln(error);
      } on Object {
        // Ignore broken stderr pipe.
      }
      if (!responseCommitted) {
        try {
          request.response
            ..statusCode = HttpStatus.internalServerError
            ..headers.contentType = ContentType.text
            ..write('Internal Server Error');
        } on Object {
          // Headers were already committed or the client disconnected.
        }
      } else {
        try {
          request.response.addError(error, stackTrace);
        } on Object {
          // Response sink was already faulted or closed.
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

Compile a self-contained native executable bundle (including `libwebui_ffi`)
with:

```sh
dart build cli -t bin/server.dart -o build/cli
./build/cli/bundle/bin/server
```

## Lifecycle, Memory, & Security Notes

- **Single-isolate ownership:** Load one `WebUIRenderer` per Dart worker
  isolate and call `renderer.close()` (and `session.close()` on pull-based
  streaming sessions) deterministically when finished.
- **Untrusted map state vs. trusted raw JSON:** `RenderState.fromMap` rejects
  top-level `"$webui"` keys (`ArgumentError`) so untrusted route data cannot
  inject raw HTML (`headEnd`, `bodyStart`, `bodyEnd`) or override `assetBase`;
  pass trusted document overrides via `WebUIDocumentInjection`.
  `RenderState.fromJson` and `RenderState.fromUtf8` pass pre-serialized JSON
  directly to `libwebui_ffi` without key filtering; calling
  `state.withInjection(injection)` with a non-empty injection decodes the JSON
  object and rejects an existing top-level `"$webui"` key with `ArgumentError`.
- **Stream backpressure & timeouts:** HTTP hosts exposing progressive
  `<boundary>` streaming should enforce active-stream concurrency limits and
  per-boundary/socket timeouts so slow clients cannot pin native session
  continuations indefinitely.

## Tests & Micro-Benchmarks

From the `microsoft/webui` repository root, run the full formatting, analysis,
FFI, and standalone-consumer test suite via `xtask`:

```sh
cargo xtask test-dart
```

To run the Go-parity micro-benchmark against a `--release` native library in
both Dart VM JIT (`dart run`) and ahead-of-time native CLI (`dart build cli`)
modes:

```sh
cargo build --release -p microsoft-webui-cli -p microsoft-webui-ffi
tmp="$(mktemp -d)"
target/release/webui build dart/testdata/src --plugin webui --out "$tmp"
# Stage a matching release SDK at dart/.webui/sdk (or configure hooks.user_defines), then from dart/:
cd dart
# Dart VM JIT:
dart run benchmark/render_bench.dart --protocol "$tmp/protocol.bin"
# Production AOT executable bundle:
dart build cli -t benchmark/render_bench.dart -o "$tmp/bench-aot"
"$tmp/bench-aot/bundle/bin/render_bench" --protocol "$tmp/protocol.bin"
```
