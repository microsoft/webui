// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:async';
import 'dart:io';

import 'package:microsoft_webui/microsoft_webui.dart';

int _resolvePort(String? rawPort) {
  if (rawPort == null || rawPort.isEmpty) {
    return 8080;
  }
  final parsed = int.tryParse(rawPort);
  if (parsed == null || parsed < 0 || parsed > 65535) {
    throw FormatException(
      'PORT must be an integer between 0 and 65535',
      rawPort,
    );
  }
  return parsed;
}

/// Minimal `dart:io` HTTP server rendering compiled WebUI templates
/// (`dist/protocol.bin`) with both buffered (`renderBytes`) and progressive
/// `<boundary>` streaming (`streamBytes`).
///
/// Prerequisites before running from the package root:
/// 1. Extract the matching standalone `webui-sdk-<version>-<os>-<arch>.tar.gz`
///    into `.webui/sdk` (`mkdir -p .webui/sdk && tar -xzmf ... -C .webui/sdk`).
/// 2. With the matching `webui` CLI installed, compile the included example
///    WebUI templates:
///    `webui build ./example/src --out ./dist --plugin webui`
/// 3. Start the server:
///    `dart run example/main.dart`
Future<void> main() async {
  final protocolPath =
      Platform.environment['WEBUI_PROTOCOL'] ?? 'dist/protocol.bin';
  final port = _resolvePort(Platform.environment['PORT']);
  final renderer = WebUIRenderer.fromFileSync(protocolPath);

  final signalSubscriptions = <StreamSubscription<ProcessSignal>>[];
  try {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, port);
    final inFlight = <Future<void>>{};
    final serverDone = Completer<void>();
    var shuttingDown = false;

    Future<void> initiateShutdown() async {
      if (shuttingDown) {
        return;
      }
      shuttingDown = true;
      try {
        await server.close();
      } on Object {
        // Ignore errors if the server socket is already closing.
      }
    }

    Future<void> handleRequest(HttpRequest request) async {
      var responseCommitted = false;
      try {
        if (request.uri.path == '/stream') {
          request.response
            ..bufferOutput = false
            ..headers.contentType = ContentType.html;
          responseCommitted = true;
          await request.response.addStream(
            renderer.streamBytes(
              RenderState.fromMap(<String, Object?>{
                'title': 'Streaming',
                'heading': 'Live Feed',
                'userKey': 'u-42',
                'rankKey': 1,
              }),
              options: const RenderOptions(requestPath: '/stream'),
              onBoundary: (boundary) async => RenderState.fromMap(
                <String, Object?>{'label': 'Resolved ${boundary.name}'},
              ),
            ),
          );
          return;
        }

        final htmlBytes = renderer.renderBytes(
          RenderState.fromMap(<String, Object?>{
            'title': 'Hello from Dart',
            'message': 'Rendered natively through Rust FFI',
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

    server.listen((request) {
      late final Future<void> task;
      task = handleRequest(request).whenComplete(() => inFlight.remove(task));
      inFlight.add(task);
    }, onDone: serverDone.complete);

    signalSubscriptions.add(
      ProcessSignal.sigint.watch().listen((_) {
        unawaited(initiateShutdown());
      }),
    );
    if (!Platform.isWindows) {
      signalSubscriptions.add(
        ProcessSignal.sigterm.watch().listen((_) {
          unawaited(initiateShutdown());
        }),
      );
    }

    stdout.writeln('Listening on http://${server.address.host}:${server.port}');
    await stdout.flush();

    await serverDone.future;
    await Future.wait(inFlight.toList());
  } finally {
    for (final subscription in signalSubscriptions) {
      await subscription.cancel();
    }
    renderer.close();
  }
}
