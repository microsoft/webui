// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:microsoft_webui/microsoft_webui.dart';
import 'package:test/test.dart';

String _requireProtocolPath() {
  final path = Platform.environment['WEBUI_DART_TEST_PROTOCOL'];
  if (path == null || path.trim().isEmpty) {
    throw StateError(
      'WEBUI_DART_TEST_PROTOCOL is required: compile dart/testdata/src with '
      '`webui build dart/testdata/src --plugin webui --out <dir>` and set '
      'WEBUI_DART_TEST_PROTOCOL to <dir>/protocol.bin.',
    );
  }
  final file = File(path);
  if (!file.existsSync() || file.lengthSync() == 0) {
    throw StateError(
      'WEBUI_DART_TEST_PROTOCOL does not point to a readable non-empty '
      'protocol.bin file: $path',
    );
  }
  return path;
}

final class _ClosingOnToJson {
  _ClosingOnToJson(this.onSerialize);

  final void Function() onSerialize;

  Map<String, Object?> toJson() {
    onSerialize();
    return <String, Object?>{'triggered': true};
  }
}

void main() {
  final protocolPath = _requireProtocolPath();
  final protocolBytes = File(protocolPath).readAsBytesSync();

  group('Initialization & lifecycle guards', () {
    test('fromBytes and fromFileSync produce identical output', () {
      final fromBytes = WebUIRenderer.fromBytes(protocolBytes);
      final fromFile = WebUIRenderer.fromFileSync(protocolPath);
      addTearDown(fromBytes.close);
      addTearDown(fromFile.close);

      final state = RenderState.fromMap(<String, Object?>{
        'title': 'Parity',
        'message': 'Hello Dart',
        'cardLabel': 'Card',
      });
      expect(fromBytes.renderBytes(state), equals(fromFile.renderBytes(state)));
      expect(fromBytes.plugin, equals(const HydrationPlugin.webui()));
      expect(fromBytes.isClosed, isFalse);
    });

    test('rejects empty protocolBytes with ArgumentError', () {
      expect(() => WebUIRenderer.fromBytes(Uint8List(0)), throwsArgumentError);
    });

    test('rejects corrupted protobuf bytes with WebUIException', () {
      expect(
        () => WebUIRenderer.fromBytes(
          Uint8List.fromList(<int>[0xff, 0xfe, 0xfd]),
        ),
        throwsA(
          isA<WebUIException>()
              .having((e) => e.operation, 'operation', 'webui_protocol_create')
              .having((e) => e.message, 'message', isNotEmpty),
        ),
      );
    });

    test('supports HydrationPlugin variants, value equality, and unknown plugin cleanup', () {
      expect(
        const HydrationPlugin.webui(),
        equals(HydrationPlugin.named('webui')),
      );
      expect(
        const HydrationPlugin.webui().hashCode,
        equals(HydrationPlugin.named('webui').hashCode),
      );
      expect(
        const HydrationPlugin.webui(),
        isNot(equals(const HydrationPlugin.none())),
      );
      expect(() => HydrationPlugin.named(''), throwsArgumentError);
      expect(() => HydrationPlugin.named('bad\x00id'), throwsArgumentError);

      final staticRenderer = WebUIRenderer.fromBytes(
        protocolBytes,
        plugin: const HydrationPlugin.none(),
      );
      addTearDown(staticRenderer.close);
      expect(staticRenderer.plugin, equals(const HydrationPlugin.none()));
      final staticHtml = staticRenderer.renderHtml(
        RenderState.fromMap(<String, Object?>{
          'title': 'Static',
          'message': 'No Hydration',
          'cardLabel': 'Static Card',
        }),
      );
      expect(staticHtml, contains('<title>Static</title>'));
      expect(staticHtml, contains('No Hydration'));

      expect(
        () => WebUIRenderer.fromBytes(
          protocolBytes,
          plugin: HydrationPlugin.named('unknown-plugin-xyz'),
        ),
        throwsA(
          isA<WebUIException>()
              .having(
                (e) => e.operation,
                'operation',
                'webui_handler_create_with_plugin',
              )
              .having((e) => e.message, 'message', contains('unknown plugin')),
        ),
      );
    });

    test('close is idempotent and all post-close calls throw StateError', () {
      final renderer = WebUIRenderer.fromBytes(protocolBytes);
      renderer.close();
      expect(renderer.isClosed, isTrue);
      renderer.close();
      expect(renderer.isClosed, isTrue);

      expect(renderer.readTokens, throwsStateError);
      expect(
        () => renderer.renderBytes(const RenderState.empty()),
        throwsStateError,
      );
      expect(
        () => renderer.renderHtml(const RenderState.empty()),
        throwsStateError,
      );
      expect(
        () => renderer.renderPartialBytes(
          const RenderState.empty(),
          requestPath: '/',
        ),
        throwsStateError,
      );
      expect(
        () => renderer.renderComponentTemplatesBytes(<String>['greeting-card']),
        throwsStateError,
      );
      expect(renderer.openStream, throwsStateError);
      expect(
        () => renderer.streamBytes(
          const RenderState.empty(),
          onBoundary: (_) => const RenderState.empty(),
        ),
        throwsStateError,
      );
    });

    test('closing renderer inside custom toJson() throws StateError before FFI call', () {
      final renderer = WebUIRenderer.fromBytes(protocolBytes);
      addTearDown(renderer.close);

      final reentrantState = RenderState.fromMap(<String, Object?>{
        'payload': _ClosingOnToJson(renderer.close),
      });

      expect(() => renderer.renderBytes(reentrantState), throwsStateError);
      expect(renderer.isClosed, isTrue);
    });
  });

  group('State, "\$webui", & input validation', () {
    late WebUIRenderer renderer;

    setUp(() {
      renderer = WebUIRenderer.fromBytes(protocolBytes);
    });

    tearDown(() {
      renderer.close();
    });

    test(
      'supports all four RenderState variants and uniform withInjection',
      () {
        const emptyInj = WebUIDocumentInjection();
        expect(emptyInj.isEmpty, isTrue);

        final states = <RenderState>[
          const RenderState.empty(),
          RenderState.fromMap(<String, Object?>{
            'title': 'FromMap',
            'message': 'Body',
            'cardLabel': 'Card',
          }),
          RenderState.fromJson(
            '{"title":"FromJson","message":"Body","cardLabel":"Card"}',
          ),
          RenderState.fromUtf8(
            utf8.encode(
              '{"title":"FromUtf8","message":"Body","cardLabel":"Card"}',
            ),
          ),
        ];

        for (final state in states) {
          expect(identical(state.withInjection(emptyInj), state), isTrue);

          final injected = state.withInjection(
            const WebUIDocumentInjection(
              headEnd: '<meta name="x-injected" content="yes">',
            ),
          );
          final html = renderer.renderHtml(injected);
          expect(
            html,
            contains('<meta name="x-injected" content="yes"></head>'),
          );
        }

        for (final badJson in <String>['{malformed', '[1,2,3]', '"scalar"']) {
          expect(
            () => RenderState.fromJson(
              badJson,
            ).withInjection(const WebUIDocumentInjection(headEnd: '<!--h-->')),
            throwsArgumentError,
          );
          expect(
            () => RenderState.fromUtf8(
              utf8.encode(badJson),
            ).withInjection(const WebUIDocumentInjection(headEnd: '<!--h-->')),
            throwsArgumentError,
          );
        }

        const preInjectedJson =
            r'{"title":"T","$webui":{"headEnd":"<!--pre-->"}}';
        expect(
          () => RenderState.fromJson(
            preInjectedJson,
          ).withInjection(const WebUIDocumentInjection(bodyEnd: '<!--post-->')),
          throwsArgumentError,
        );
        expect(
          () => RenderState.fromUtf8(
            utf8.encode(preInjectedJson),
          ).withInjection(const WebUIDocumentInjection(bodyEnd: '<!--post-->')),
          throwsArgumentError,
        );
      },
    );

    test('rejects top-level "\$webui" on fromMap at construction and encode time while permitting trusted raw JSON', () {
      expect(
        () => RenderState.fromMap(<String, Object?>{
          r'$webui': <String, Object?>{'headEnd': '<script>bad</script>'},
        }),
        throwsArgumentError,
      );

      final mutableMap = <String, Object?>{'title': 'Safe', 'message': 'Ok'};
      final mapState = RenderState.fromMap(mutableMap);
      mutableMap[r'$webui'] = <String, Object?>{
        'headEnd': '<script>mutated</script>',
      };
      expect(() => renderer.renderBytes(mapState), throwsArgumentError);

      const rawTrusted =
          r'{"title":"Trusted","message":"Raw","$webui":{"headEnd":"<!--trusted-raw-->"}}';
      expect(
        renderer.renderHtml(RenderState.fromJson(rawTrusted)),
        contains('<!--trusted-raw-->'),
      );
      expect(
        renderer.renderHtml(RenderState.fromUtf8(utf8.encode(rawTrusted))),
        contains('<!--trusted-raw-->'),
      );
    });

    test(
      'serializes empty assetBase ("") and fails closed via WebUIException',
      () {
        const emptyAssetBase = WebUIDocumentInjection(assetBase: '');
        expect(emptyAssetBase.isEmpty, isFalse);

        expect(
          () => renderer.renderBytes(
            const RenderState.empty(injection: emptyAssetBase),
          ),
          throwsA(isA<WebUIException>()),
        );
      },
    );

    test('rejects interior NUL across all string and byte inputs and propagates JsonUnsupportedObjectError', () {
      expect(() => RenderState.fromJson('{"a":"b\x00c"}'), throwsArgumentError);
      expect(
        () => RenderState.fromUtf8(Uint8List.fromList(<int>[0x7b, 0x00, 0x7d])),
        throwsArgumentError,
      );
      expect(
        () => const WebUIDocumentInjection(headEnd: 'a\x00b').toJson(),
        throwsArgumentError,
      );
      expect(
        () => renderer.renderBytes(
          const RenderState.empty(
            injection: WebUIDocumentInjection(headEnd: 'a\x00b'),
          ),
        ),
        throwsArgumentError,
      );
      expect(
        () => RenderState.fromMap(
          const <String, Object?>{},
          injection: const WebUIDocumentInjection(bodyStart: 'a\x00b'),
        ),
        throwsArgumentError,
      );
      expect(
        () => RenderState.fromMap(
          const <String, Object?>{},
          injection: const WebUIDocumentInjection(bodyEnd: 'a\x00b'),
        ),
        throwsArgumentError,
      );
      expect(
        () => RenderState.fromMap(
          const <String, Object?>{},
          injection: const WebUIDocumentInjection(assetBase: '/a\x00/'),
        ),
        throwsArgumentError,
      );

      expect(
        () => renderer.renderBytes(
          const RenderState.empty(),
          options: const RenderOptions(entryId: 'index\x00.html'),
        ),
        throwsArgumentError,
      );
      expect(
        () => renderer.renderBytes(
          const RenderState.empty(),
          options: const RenderOptions(requestPath: '/\x00about'),
        ),
        throwsArgumentError,
      );
      expect(
        () => renderer.renderBytes(
          const RenderState.empty(),
          options: const RenderOptions(nonce: 'abc\x00def'),
        ),
        throwsArgumentError,
      );
      expect(
        () => renderer.renderPartialBytes(
          const RenderState.empty(),
          requestPath: '/about',
          inventoryHex: '00\x00ff',
        ),
        throwsArgumentError,
      );
      expect(
        () => renderer.renderComponentTemplatesBytes(<String>['bad\x00tag']),
        throwsArgumentError,
      );

      expect(
        () => renderer.renderBytes(
          RenderState.fromMap(<String, Object?>{'unsupported': Object()}),
        ),
        throwsA(isA<JsonUnsupportedObjectError>()),
      );
    });
  });

  group('Buffered, partial, component, & token rendering', () {
    late WebUIRenderer renderer;

    setUp(() {
      renderer = WebUIRenderer.fromBytes(protocolBytes);
    });

    tearDown(() {
      renderer.close();
    });

    test('escapes HTML state, matches routes, and preserves interior NUL output bytes', () {
      final html = renderer.renderHtml(
        RenderState.fromMap(<String, Object?>{
          'title': 'Dart café 世界',
          'message': '<script>&"\' café 世界',
          'cardLabel': 'Card Text',
        }),
      );
      expect(html, contains('<title>Dart café 世界</title>'));
      expect(
        html,
        contains('<h1>&lt;script&gt;&amp;&quot;&#x27; café 世界</h1>'),
      );
      expect(html, contains('<p>home-route</p>'));
      expect(html, isNot(contains('<p>about-route</p>')));
      expect(html, contains('Card Text'));

      final aboutHtml = renderer.renderHtml(
        RenderState.fromMap(<String, Object?>{
          'title': 'About',
          'message': 'Route Check',
        }),
        options: const RenderOptions(requestPath: '/about'),
      );
      expect(aboutHtml, contains('<p>about-route</p>'));
      expect(aboutHtml, isNot(contains('<p>home-route</p>')));

      // JSON `\u0000` decodes inside Rust to an interior 0x00 byte in rendered
      // output; `[ptr, len]` must preserve every byte without C-string truncation.
      final nulOutput = renderer.renderBytes(
        RenderState.fromJson(
          r'{"title":"NulTest","message":"before\u0000after","cardLabel":"ok"}',
        ),
      );
      expect(nulOutput.contains(0), isTrue);
      final nulText = utf8.decode(nulOutput);
      expect(nulText, contains('before\x00after'));
    });

    test(
      'applies per-request CSP nonce without leaking to subsequent renders',
      () {
        final nonced = renderer.renderHtml(
          RenderState.fromMap(<String, Object?>{
            'title': 'Nonced',
            'message': 'CSP',
            'cardLabel': 'Card',
          }),
          options: const RenderOptions(nonce: 'ReqNonceAbc123=='),
        );
        expect(
          nonced,
          contains('<meta name="webui-nonce" content="ReqNonceAbc123==">'),
        );
        expect(nonced, contains('nonce="ReqNonceAbc123=="'));

        final plainAfter = renderer.renderHtml(
          RenderState.fromMap(<String, Object?>{
            'title': 'Plain',
            'message': 'No CSP',
            'cardLabel': 'Card',
          }),
        );
        expect(plainAfter, isNot(contains('ReqNonceAbc123==')));
        expect(plainAfter, isNot(contains('webui-nonce')));
      },
    );

    test('applies WebUIDocumentInjection headEnd, bodyStart, bodyEnd, and assetBase', () {
      const injection = WebUIDocumentInjection(
        headEnd: '<!--inj-head-end-->',
        bodyStart: '<!--inj-body-start-->',
        bodyEnd: '<!--inj-body-end-->',
        assetBase: '/cdn/assets/',
      );
      final html = renderer.renderHtml(
        RenderState.fromMap(<String, Object?>{
          'title': 'Injected',
          'message': 'Assets',
          'cardLabel': 'Styled',
        }, injection: injection),
      );
      expect(html, contains('<!--inj-head-end--></head>'));
      expect(html, contains('<body><!--inj-body-start-->'));
      expect(html, contains('<!--inj-body-end--></body>'));
      expect(html, contains('&#x2F;cdn&#x2F;assets&#x2F;greeting-card.css'));
      expect(html, contains('"assetBase":"/cdn/assets/"'));

      final partialJson = utf8.decode(
        renderer.renderPartialBytes(
          RenderState.fromMap(
            <String, Object?>{
              'title': 'Partial',
              'message': 'Assets',
              'cardLabel': 'Styled',
            },
            injection: const WebUIDocumentInjection(assetBase: '/partial-cdn/'),
          ),
          requestPath: '/',
        ),
      );
      expect(partialJson, contains('greeting-card.css'));
      expect(partialJson, isNot(contains(r'$webui')));
    });

    test('reads CSS tokens, partial route JSON, component templates, and >128 KiB payloads', () {
      final tokens = renderer.readTokens();
      expect(
        tokens,
        containsAll(<Matcher>[
          contains('color-primary'),
          contains('spacing-md'),
        ]),
      );

      final partialBytes = renderer.renderPartialBytes(
        RenderState.fromMap(<String, Object?>{
          'title': 'About Partial',
          'message': 'Nav',
        }),
        requestPath: '/about',
      );
      final partialMap =
          jsonDecode(utf8.decode(partialBytes)) as Map<String, Object?>;
      expect(partialMap, isNotEmpty);
      expect(utf8.decode(partialBytes), contains('about-route'));

      final templatesBytes = renderer.renderComponentTemplatesBytes(<String>[
        'greeting-card',
      ]);
      expect(utf8.decode(templatesBytes), contains('greeting-card'));

      final largeMessage = 'L' * (140 * 1024);
      final largeHtml = renderer.renderHtml(
        RenderState.fromMap(<String, Object?>{
          'title': 'Large',
          'message': largeMessage,
          'cardLabel': 'Ok',
        }),
      );
      expect(largeHtml, contains(largeMessage));
    });

    test('does not retain or mutate caller Uint8List buffers', () {
      final clonedProtocol = Uint8List.fromList(protocolBytes);
      final localRenderer = WebUIRenderer.fromBytes(clonedProtocol);
      addTearDown(localRenderer.close);
      clonedProtocol.fillRange(0, clonedProtocol.length, 0);

      final utf8Input = Uint8List.fromList(
        utf8.encode('{"title":"Immutable","message":"Check","cardLabel":"C"}'),
      );
      final snapshot = Uint8List.fromList(utf8Input);
      final out = localRenderer.renderHtml(RenderState.fromUtf8(utf8Input));
      expect(out, contains('<title>Immutable</title>'));
      expect(utf8Input, equals(snapshot));
    });

    test(
      'sustains JIT optimization across _Uint8List, sublistView, and fromMap',
      () {
        final directBytes = Uint8List.fromList(
          utf8.encode('{"title":"JIT-Direct","message":"M","cardLabel":"C"}'),
        );
        final padded = Uint8List(directBytes.length + 19);
        padded.setRange(7, 7 + directBytes.length, directBytes);
        final viewBytes = Uint8List.sublistView(
          padded,
          7,
          7 + directBytes.length,
        );

        // Regression check for https://github.com/dart-lang/sdk/issues/65243:
        // warm JIT past optimization threshold on _Uint8List, then switch to
        // non-zero-offset _Uint8ArrayView and JsonUtf8Encoder _Uint8ArrayView.
        for (var i = 0; i < 4000; i++) {
          renderer.renderBytes(RenderState.fromUtf8(directBytes));
        }
        for (var i = 0; i < 500; i++) {
          final out = renderer.renderBytes(RenderState.fromUtf8(viewBytes));
          if (i == 0) {
            expect(utf8.decode(out), contains('<title>JIT-Direct</title>'));
          }
        }
        for (var i = 0; i < 500; i++) {
          final out = renderer.renderBytes(
            RenderState.fromMap(const <String, Object?>{
              'title': 'JIT-Map',
              'message': 'M',
              'cardLabel': 'C',
            }),
          );
          if (i == 0) {
            expect(utf8.decode(out), contains('<title>JIT-Map</title>'));
          }
        }
      },
    );
  });

  group('Isolate isolation', () {
    test('renders independently across concurrent worker isolates', () async {
      final results = await Future.wait(
        List<Future<String>>.generate(4, (index) {
          final bytesForIsolate = Uint8List.fromList(protocolBytes);
          return Isolate.run(() {
            final isolateRenderer = WebUIRenderer.fromBytes(bytesForIsolate);
            try {
              return isolateRenderer.renderHtml(
                RenderState.fromMap(<String, Object?>{
                  'title': 'Isolate-$index',
                  'message': 'Msg-$index',
                  'cardLabel': 'Card-$index',
                }),
              );
            } finally {
              isolateRenderer.close();
            }
          });
        }),
      );

      for (var i = 0; i < results.length; i++) {
        expect(results[i], contains('<title>Isolate-$i</title>'));
        expect(results[i], contains('<h1>Msg-$i</h1>'));
      }
    });
  });
}
