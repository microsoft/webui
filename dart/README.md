# WebUI for Dart (`package:microsoft_webui`)

Official server-side Dart `3.14+` Foreign Function Interface (`dart:ffi`)
binding for Microsoft WebUI compiled HTML, CSS, and progressive `<boundary>`
streaming templates. Requires Dart `3.14+` on Linux (`glibc`, `x64`/`arm64`),
macOS (`arm64`/`x64`), or Windows (`MSVC`, `x64`/`arm64`), and a matching
standalone native WebUI SDK (`webuiSdkVersion`).

See the [Dart integration guide](../docs/build/integrations/dart.md) for full
installation, SDK setup, CSP nonce, partial navigation, and streaming examples.

## Installation

Until `package:microsoft_webui` is published to `pub.dev`, depend on the `dart`
subdirectory via a Pub `git:` dependency pinned to a release tag or commit SHA:

```yaml
dependencies:
  microsoft_webui:
    git:
      url: https://github.com/microsoft/webui.git
      path: dart
      ref: v3.5.0
```

Compile your HTML and CSS templates ahead of time with the version-matched
`webui` CLI:

```sh
webui build ./src --out ./dist --plugin webui
```

## Offline Native SDK Discovery (`hook/build.dart`)

`package:microsoft_webui` never downloads native binaries over the network.
Extract the matching standalone `webui-sdk-<version>-<target>.tar.gz` release
archive into `<workspace_root>/.webui/sdk` (pass `-m` to `tar` so extracted file
modification times invalidate Dart's hook cache):

```sh
mkdir -p .webui/sdk
tar -xzmf webui-sdk-3.5.0-x86_64-unknown-linux-gnu.tar.gz -C .webui/sdk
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
import 'dart:io';
import 'package:microsoft_webui/microsoft_webui.dart';

Future<void> main() async {
  final renderer = WebUIRenderer.fromFileSync('dist/protocol.bin');
  final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 8080);

  try {
    await for (final request in server) {
      if (request.uri.path == '/stream') {
        request.response.headers.contentType = ContentType.html;
        await request.response.addStream(
          renderer.streamBytes(
            RenderState.fromMap({'title': 'Streaming', 'heading': 'Live'}),
            options: const RenderOptions(requestPath: '/stream'),
            onBoundary: (boundary) async => RenderState.fromMap({
              'label': 'Resolved ${boundary.name}',
            }),
          ),
        );
        await request.response.close();
        continue;
      }

      final htmlBytes = renderer.renderBytes(
        RenderState.fromMap({
          'title': 'Hello',
          'message': 'Dart & WebUI',
        }),
        options: RenderOptions(requestPath: request.uri.path),
      );
      request.response
        ..statusCode = HttpStatus.ok
        ..headers.contentType = ContentType.html
        ..add(htmlBytes);
      await request.response.close();
    }
  } finally {
    await server.close(force: true);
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
  directly to `libwebui_ffi` without key filtering unless non-empty
  `withInjection` is called.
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

To run the Go-parity micro-benchmark against a `--release` native library:

```sh
cargo build --release -p microsoft-webui-cli -p microsoft-webui-ffi
tmp="$(mktemp -d)"
target/release/webui build dart/testdata/src --plugin webui --out "$tmp"
# Stage a matching release SDK at dart/.webui/sdk, then from dart/:
cd dart
dart run benchmark/render_bench.dart --protocol "$tmp/protocol.bin"
```
