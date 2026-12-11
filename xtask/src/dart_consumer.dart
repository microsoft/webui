// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:io';

import 'package:microsoft_webui/microsoft_webui.dart';

/// Standalone SDK smoke consumer compiled via `dart build cli` in `xtask`.
Future<void> main(List<String> args) async {
  String? protocolPath;
  for (var i = 0; i < args.length; i++) {
    final arg = args[i];
    if (arg == '--protocol' && i + 1 < args.length) {
      protocolPath = args[++i];
    } else if (arg.startsWith('--protocol=')) {
      protocolPath = arg.substring('--protocol='.length);
    } else {
      stderr.writeln('Unknown argument: $arg');
      exitCode = 64;
      return;
    }
  }

  protocolPath ??= Platform.environment['WEBUI_DART_TEST_PROTOCOL'];
  if (protocolPath == null || protocolPath.isEmpty) {
    stderr.writeln('Usage: dart_consumer --protocol <path-to-protocol.bin>');
    exitCode = 64;
    return;
  }

  final renderer = WebUIRenderer.fromFileSync(protocolPath);
  final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
  final client = HttpClient();

  final serveDone = () async {
    await for (final request in server) {
      try {
        request.response
          ..statusCode = HttpStatus.ok
          ..headers.contentType = ContentType.html;

        if (request.uri.path == '/stream') {
          await request.response.addStream(
            renderer.streamBytes(
              RenderState.fromMap(<String, Object?>{
                'title': 'External Dart stream',
                'heading': 'Stream & Rust',
                'userKey': 'consumer-user',
                'rankKey': 7,
              }),
              options: const RenderOptions(requestPath: '/stream'),
              onBoundary: (boundary) async => RenderState.fromMap(
                <String, Object?>{'label': 'Resolved ${boundary.name}'},
              ),
            ),
          );
        } else {
          final htmlBytes = renderer.renderBytes(
            RenderState.fromMap(<String, Object?>{
              'title': 'External Dart consumer',
              'message': 'Dart & Rust',
              'cardLabel': 'Consumer Card',
            }),
            options: RenderOptions(requestPath: request.uri.path),
          );
          request.response.add(htmlBytes);
        }
      } catch (error) {
        request.response
          ..statusCode = HttpStatus.internalServerError
          ..write(error.toString());
      } finally {
        await request.response.close();
      }
    }
  }();

  try {
    final baseUri = Uri.parse('http://127.0.0.1:${server.port}');

    for (final entry in <String, List<String>>{
      '/': <String>['Dart &amp; Rust', 'home-route', 'Consumer Card'],
      '/about': <String>['Dart &amp; Rust', 'about-route'],
      '/stream': <String>[
        'Stream &amp; Rust',
        'Resolved feed',
        'Resolved user-card',
        'Resolved rank-slot',
        'stream-tail',
      ],
    }.entries) {
      final request = await client.getUrl(baseUri.resolve(entry.key));
      final response = await request.close();
      final body = await utf8.decoder.bind(response).join();
      if (response.statusCode != HttpStatus.ok) {
        throw StateError(
          'Unexpected status for ${entry.key}: ${response.statusCode}\n$body',
        );
      }
      for (final expected in entry.value) {
        if (!body.contains(expected)) {
          throw StateError(
            'Missing "$expected" in response for ${entry.key}:\n$body',
          );
        }
      }
    }
  } finally {
    client.close(force: true);
    await server.close(force: true);
    await serveDone;
    renderer.close();
  }

  stdout.writeln('external Dart consumer: $webuiSdkVersion');
}
