// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:microsoft_webui/microsoft_webui.dart';
import 'package:microsoft_webui/src/streaming.dart' show streamWebUIBytes;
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

final class _ClosingSessionOnToJson {
  _ClosingSessionOnToJson(this.onSerialize);

  final void Function() onSerialize;

  Map<String, Object?> toJson() {
    onSerialize();
    return <String, Object?>{'closed': true};
  }
}

final class _SpyWebUIRenderer implements WebUIRenderer {
  _SpyWebUIRenderer(this._inner);

  final WebUIRenderer _inner;
  int openStreamCalls = 0;
  WebUIStreamingSession? lastSession;

  @override
  HydrationPlugin get plugin => _inner.plugin;

  @override
  bool get isClosed => _inner.isClosed;

  @override
  List<String> readTokens() => _inner.readTokens();

  @override
  Uint8List renderBytes(
    RenderState state, {
    RenderOptions options = const RenderOptions(),
  }) => _inner.renderBytes(state, options: options);

  @override
  String renderHtml(
    RenderState state, {
    RenderOptions options = const RenderOptions(),
  }) => _inner.renderHtml(state, options: options);

  @override
  Uint8List renderPartialBytes(
    RenderState state, {
    String entryId = 'index.html',
    required String requestPath,
    String inventoryHex = '',
  }) => _inner.renderPartialBytes(
    state,
    entryId: entryId,
    requestPath: requestPath,
    inventoryHex: inventoryHex,
  );

  @override
  Uint8List renderComponentTemplatesBytes(
    List<String> componentTags, {
    String inventoryHex = '',
  }) => _inner.renderComponentTemplatesBytes(
    componentTags,
    inventoryHex: inventoryHex,
  );

  @override
  WebUIStreamingSession openStream({
    RenderOptions options = const RenderOptions(),
  }) {
    openStreamCalls++;
    final session = _inner.openStream(options: options);
    lastSession = session;
    return session;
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
  void close() => _inner.close();
}

void main() {
  final protocolPath = _requireProtocolPath();
  final protocolBytes = File(protocolPath).readAsBytesSync();
  const streamOptions = RenderOptions(requestPath: '/stream');

  group('Pull-based WebUIStreamingSession', () {
    late WebUIRenderer renderer;

    setUp(() {
      renderer = WebUIRenderer.fromBytes(protocolBytes);
    });

    tearDown(() {
      renderer.close();
    });

    test('BoundaryKey and BoundaryDescriptor implement value equality', () {
      expect(const NoBoundaryKey(), equals(const NoBoundaryKey()));
      expect(
        const NoBoundaryKey().hashCode,
        equals(const NoBoundaryKey().hashCode),
      );
      expect(
        const StringBoundaryKey('k'),
        equals(const StringBoundaryKey('k')),
      );
      expect(
        const StringBoundaryKey('k').hashCode,
        equals(const StringBoundaryKey('k').hashCode),
      );
      expect(const NumberBoundaryKey(7), equals(const NumberBoundaryKey(7)));
      expect(
        const NumberBoundaryKey(7).hashCode,
        equals(const NumberBoundaryKey(7).hashCode),
      );

      const d1 = BoundaryDescriptor(
        instanceId: 1,
        declarationId: 0,
        owner: 'stream-page',
        name: 'feed',
        key: NoBoundaryKey(),
      );
      const d2 = BoundaryDescriptor(
        instanceId: 1,
        declarationId: 0,
        owner: 'stream-page',
        name: 'feed',
        key: NoBoundaryKey(),
      );
      expect(d1, equals(d2));
      expect(d1.hashCode, equals(d2.hashCode));
    });

    test('drives start, finalMode/updatable resume, live update patch, and advance to done', () {
      final session = renderer.openStream(options: streamOptions);
      addTearDown(session.close);

      final htmlBuffer = StringBuffer();
      final descriptors = <BoundaryDescriptor>[];
      var livePatchText = '';

      var step = session.start(
        RenderState.fromMap(<String, Object?>{
          'title': 'Stream Page',
          'heading': 'Progressive Header',
          'userKey': 'user-alpha',
          'rankKey': 42,
        }),
      );
      htmlBuffer.write(utf8.decode(step.bytes));

      while (!step.done) {
        final boundary = step.boundary;
        if (boundary != null) {
          descriptors.add(boundary);
          if (boundary.name == 'feed') {
            final resumed = session.resume(
              boundary.instanceId,
              RenderState.fromMap(<String, Object?>{'label': 'Feed Initial'}),
              mode: BoundaryMode.updatable,
            );
            expect(resumed.boundary, isNull);
            expect(resumed.done, isFalse);
            htmlBuffer.write(utf8.decode(resumed.bytes));

            final patchBytes = session.update(
              boundary.instanceId,
              RenderState.fromMap(<String, Object?>{'label': 'Feed Updated'}),
            );
            expect(patchBytes, isNotEmpty);
            livePatchText = utf8.decode(patchBytes);
            htmlBuffer.write(livePatchText);
            step = session.advance();
            htmlBuffer.write(utf8.decode(step.bytes));
          } else if (boundary.name == 'user-card') {
            final resumed = session.resume(
              boundary.instanceId,
              RenderState.fromMap(<String, Object?>{'label': 'User Alpha'}),
            );
            expect(resumed.boundary, isNull);
            expect(resumed.done, isFalse);
            htmlBuffer.write(utf8.decode(resumed.bytes));
            step = session.advance();
            htmlBuffer.write(utf8.decode(step.bytes));
          } else if (boundary.name == 'rank-slot') {
            final resumed = session.resume(
              boundary.instanceId,
              RenderState.fromMap(<String, Object?>{'label': 'Rank 42'}),
            );
            expect(resumed.boundary, isNull);
            expect(resumed.done, isFalse);
            htmlBuffer.write(utf8.decode(resumed.bytes));
            step = session.advance();
            htmlBuffer.write(utf8.decode(step.bytes));
          } else {
            fail('Unexpected boundary name: ${boundary.name}');
          }
        } else {
          step = session.advance();
          htmlBuffer.write(utf8.decode(step.bytes));
        }
      }

      expect(descriptors, hasLength(3));
      expect(descriptors[0].name, 'feed');
      expect(descriptors[0].key, equals(const NoBoundaryKey()));
      expect(descriptors[1].name, 'user-card');
      expect(descriptors[1].key, equals(const StringBoundaryKey('user-alpha')));
      expect(descriptors[2].name, 'rank-slot');
      expect(descriptors[2].key, equals(const NumberBoundaryKey(42)));

      expect(livePatchText, contains('Feed Updated'));
      final fullHtml = htmlBuffer.toString();
      expect(fullHtml, contains('Progressive Header'));
      expect(fullHtml, contains('Feed Initial'));
      expect(fullHtml, contains('between-1'));
      expect(fullHtml, contains('User Alpha'));
      expect(fullHtml, contains('between-2'));
      expect(fullHtml, contains('Rank 42'));
      expect(fullHtml, contains('stream-tail'));
    });

    test('enforces advance ordering, uint32 instanceId bounds, post-close StateError, and early parent close survival', () {
      final session = renderer.openStream(options: streamOptions);
      addTearDown(session.close);

      final firstStep = session.start(
        RenderState.fromMap(<String, Object?>{
          'title': 'Guards',
          'heading': 'H',
          'userKey': 'k',
          'rankKey': 1,
        }),
      );
      expect(firstStep.boundary, isNotNull);

      // Calling advance() while a boundary is still pending throws WebUIException.
      expect(
        session.advance,
        throwsA(
          isA<WebUIException>().having(
            (e) => e.operation,
            'operation',
            'webui_streaming_session_advance',
          ),
        ),
      );

      // Out-of-range uint32 instanceId throws RangeError.
      expect(
        () => session.resume(-1, const RenderState.empty()),
        throwsRangeError,
      );
      expect(
        () => session.resume(0x100000000, const RenderState.empty()),
        throwsRangeError,
      );
      expect(() => session.resumeCurrent(-1), throwsRangeError);
      expect(() => session.resumeCurrent(0x100000000), throwsRangeError);
      expect(
        () => session.update(-1, const RenderState.empty()),
        throwsRangeError,
      );
      expect(
        () => session.update(0x100000000, const RenderState.empty()),
        throwsRangeError,
      );

      // Closing the parent renderer early keeps child session alive via Rust Arc<Protocol>.
      renderer.close();
      expect(renderer.isClosed, isTrue);

      var step = firstStep;
      while (!step.done) {
        if (step.boundary case final b?) {
          session.resume(
            b.instanceId,
            RenderState.fromMap(<String, Object?>{'label': 'AfterParentClose'}),
          );
          step = session.advance();
        } else {
          step = session.advance();
        }
      }
      expect(step.done, isTrue);

      session.close();
      expect(session.isClosed, isTrue);
      session.close();
      expect(() => session.start(const RenderState.empty()), throwsStateError);
      expect(
        () => session.resume(0, const RenderState.empty()),
        throwsStateError,
      );
      expect(() => session.resumeCurrent(0), throwsStateError);
      expect(() => session.deferredCount, throwsStateError);
      expect(session.advance, throwsStateError);
      expect(
        () => session.update(0, const RenderState.empty()),
        throwsStateError,
      );

      // Re-entrant toJson() closing session throws StateError before FFI call.
      final freshRenderer = WebUIRenderer.fromBytes(protocolBytes);
      addTearDown(freshRenderer.close);
      final reentrantSession = freshRenderer.openStream(options: streamOptions);
      addTearDown(reentrantSession.close);
      expect(
        () => reentrantSession.start(
          RenderState.fromMap(<String, Object?>{
            'closing': _ClosingSessionOnToJson(reentrantSession.close),
          }),
        ),
        throwsStateError,
      );
    });

    test('defers deferrable entry boundaries via advance and resolves out of order via resume and resumeCurrent', () {
      final session = renderer.openStream(
        options: const RenderOptions(requestPath: '/dpu'),
      );
      addTearDown(session.close);

      final start = session.start(
        RenderState.fromMap(<String, Object?>{
          'title': 'Hybrid DPU',
          'message': 'Shell',
          'showDpu': true,
          'shellLabel': 'slow',
          'slowLabel': 'Slow Resolved',
          'fastLabel': 'Fast Initial',
        }),
      );
      final slow = start.boundary!;
      expect(slow.name, 'slow-slot');
      expect(slow.deferrable, isTrue);
      expect(session.deferredCount, 0);

      final deferSlow = session.advance();
      expect(utf8.decode(deferSlow.bytes), contains('<?start name="wb0">'));
      expect(utf8.decode(deferSlow.bytes), contains('Loading slow'));
      final fast = deferSlow.boundary!;
      expect(fast.name, 'fast-slot');
      expect(fast.deferrable, isTrue);
      expect(session.deferredCount, 1);

      final deferFast = session.advance();
      expect(deferFast.done, isFalse);
      expect(deferFast.boundary, isNull);
      expect(utf8.decode(deferFast.bytes), contains('<?marker name="wb1">'));
      expect(utf8.decode(deferFast.bytes), contains('dpu-tail'));
      expect(session.deferredCount, 2);

      // Resolve fast-slot first with resume() (updatable) and emit update().
      final fastPatch = session.resume(
        fast.instanceId,
        RenderState.fromMap(<String, Object?>{'fastLabel': 'Fast Patched'}),
        mode: BoundaryMode.updatable,
      );
      expect(fastPatch.done, isFalse);
      expect(fastPatch.boundary, isNull);
      expect(utf8.decode(fastPatch.bytes), contains('<template for="wb1">'));
      expect(utf8.decode(fastPatch.bytes), contains('Fast Patched'));
      expect(session.deferredCount, 1);

      final liveUpdate = session.update(
        fast.instanceId,
        RenderState.fromMap(<String, Object?>{'label': 'Fast Updated'}),
      );
      expect(utf8.decode(liveUpdate), contains('Fast Updated'));

      // Resolve slow-slot last using retained state via resumeCurrent().
      final slowPatch = session.resumeCurrent(slow.instanceId);
      expect(slowPatch.done, isFalse);
      expect(slowPatch.boundary, isNull);
      expect(utf8.decode(slowPatch.bytes), contains('<template for="wb0">'));
      expect(utf8.decode(slowPatch.bytes), contains('Slow Resolved'));
      expect(session.deferredCount, 0);

      final done = session.advance();
      expect(done.done, isTrue);
      expect(done.boundary, isNull);
      expect(utf8.decode(done.bytes), contains('</html>'));
    });
  });

  group('Nonced openStream & error preservation', () {
    test('emits nonce on nonced stream without leaking and preserves webui_last_error() before finally cleanup', () {
      final renderer = WebUIRenderer.fromBytes(protocolBytes);
      addTearDown(renderer.close);

      final noncedSession = renderer.openStream(
        options: const RenderOptions(
          requestPath: '/stream',
          nonce: 'StreamNonceXyz==',
        ),
      );
      addTearDown(noncedSession.close);

      final noncedStart = utf8.decode(
        noncedSession
            .start(
              RenderState.fromMap(<String, Object?>{
                'title': 'Nonced Stream',
                'heading': 'H',
                'userKey': 'u',
                'rankKey': 1,
              }),
            )
            .bytes,
      );
      expect(
        noncedStart,
        contains('<meta name="webui-nonce" content="StreamNonceXyz==">'),
      );
      noncedSession.close();

      // Subsequent un-nonced stream must not inherit StreamNonceXyz==.
      final plainSession = renderer.openStream(options: streamOptions);
      addTearDown(plainSession.close);
      final plainStart = utf8.decode(
        plainSession
            .start(
              RenderState.fromMap(<String, Object?>{
                'title': 'Plain Stream',
                'heading': 'H',
                'userKey': 'u',
                'rankKey': 1,
              }),
            )
            .bytes,
      );
      expect(plainStart, isNot(contains('StreamNonceXyz==')));
      expect(plainStart, isNot(contains('webui-nonce')));

      // Failure on nonced openStream must preserve webui_last_error() message
      // before finally calls webui_handler_set_nonce(handler, nullptr).
      expect(
        () => renderer.openStream(
          options: const RenderOptions(
            entryId: 'nonexistent-entry.html',
            requestPath: '/stream',
            nonce: 'FailingNonce==',
          ),
        ),
        throwsA(
          isA<WebUIException>()
              .having(
                (e) => e.operation,
                'operation',
                'webui_streaming_session_create',
              )
              .having(
                (e) => e.message,
                'message',
                allOf(
                  isNotEmpty,
                  isNot(equals('unknown native WebUI error')),
                  contains('nonexistent-entry.html'),
                ),
              ),
        ),
      );
    });
  });

  group('streamBytes lifecycle, backpressure, & cancellation', () {
    late WebUIRenderer innerRenderer;
    late _SpyWebUIRenderer spy;

    setUp(() {
      innerRenderer = WebUIRenderer.fromBytes(protocolBytes);
      spy = _SpyWebUIRenderer(innerRenderer);
    });

    tearDown(() {
      spy.close();
    });

    test(
      'checks isClosed eagerly and opens no native session until subscribed',
      () {
        final unsubscribed = spy.streamBytes(
          const RenderState.empty(),
          options: streamOptions,
          onBoundary: (_) => const RenderState.empty(),
        );
        expect(unsubscribed, isA<Stream<Uint8List>>());
        expect(spy.openStreamCalls, 0);
        expect(spy.lastSession, isNull);

        spy.close();
        expect(
          () => spy.streamBytes(
            const RenderState.empty(),
            options: streamOptions,
            onBoundary: (_) => const RenderState.empty(),
          ),
          throwsStateError,
        );
      },
    );

    test(
      'flushes initial shell chunk before synchronous onBoundary runs',
      () async {
        final events = <String>[];
        final chunks = StringBuffer();

        await for (final chunk in spy.streamBytes(
          RenderState.fromMap(<String, Object?>{
            'title': 'Sync Resolver',
            'heading': 'InitialShellReady',
            'userKey': 'sync-u',
            'rankKey': 9,
          }),
          options: streamOptions,
          onBoundary: (boundary) {
            events.add('boundary:${boundary.name}');
            return RenderState.fromMap(<String, Object?>{
              'label': 'Sync-${boundary.name}',
            });
          },
        )) {
          final text = utf8.decode(chunk);
          chunks.write(text);
          if (text.contains('InitialShellReady')) {
            events.add('chunk:shell');
          }
        }

        expect(events.first, 'chunk:shell');
        expect(
          events,
          containsAllInOrder(<String>[
            'chunk:shell',
            'boundary:feed',
            'boundary:user-card',
            'boundary:rank-slot',
          ]),
        );
        expect(spy.lastSession!.isClosed, isTrue);
        expect(chunks.toString(), contains('stream-tail'));
      },
    );

    test('respects pause/resume backpressure and terminates cleanly on pause-then-cancel', () async {
      var boundaryCalls = 0;
      final received = <String>[];
      final doneCompleter = Completer<void>();

      late final StreamSubscription<Uint8List> sub;
      sub = spy
          .streamBytes(
            RenderState.fromMap(<String, Object?>{
              'title': 'Pause Resume',
              'heading': 'PauseHead',
              'userKey': 'p-u',
              'rankKey': 3,
            }),
            options: streamOptions,
            onBoundary: (boundary) async {
              boundaryCalls++;
              return RenderState.fromMap(<String, Object?>{
                'label': 'Paused-${boundary.name}',
              });
            },
          )
          .listen(
            (chunk) {
              received.add(utf8.decode(chunk));
              if (received.length == 1) {
                sub.pause();
              }
            },
            onDone: doneCompleter.complete,
            onError: doneCompleter.completeError,
          );

      // Give microtasks a turn while paused after first chunk.
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(boundaryCalls, 0);
      expect(spy.lastSession!.isClosed, isFalse);

      sub.resume();
      await doneCompleter.future;
      await sub.cancel();
      expect(boundaryCalls, 3);
      expect(spy.lastSession!.isClosed, isTrue);
      expect(received.join(), contains('stream-tail'));

      // Now verify pause-then-cancel wakes and closes immediately without hanging.
      final spy2 = _SpyWebUIRenderer(WebUIRenderer.fromBytes(protocolBytes));
      addTearDown(spy2.close);
      final firstChunkReady = Completer<void>();
      late final StreamSubscription<Uint8List> sub2;
      sub2 = spy2
          .streamBytes(
            RenderState.fromMap(<String, Object?>{
              'title': 'Pause Cancel',
              'heading': 'H',
              'userKey': 'u',
              'rankKey': 1,
            }),
            options: streamOptions,
            onBoundary: (_) => const RenderState.empty(),
          )
          .listen((_) {
            sub2.pause();
            if (!firstChunkReady.isCompleted) {
              firstChunkReady.complete();
            }
          });

      await firstChunkReady.future;
      await sub2.cancel().timeout(const Duration(seconds: 2));
      expect(spy2.lastSession!.isClosed, isTrue);
    });

    test('forwards onBoundary error and closes session', () async {
      await expectLater(
        spy
            .streamBytes(
              RenderState.fromMap(<String, Object?>{
                'title': 'Error Stream',
                'heading': 'H',
                'userKey': 'u',
                'rankKey': 1,
              }),
              options: streamOptions,
              onBoundary: (_) async {
                throw StateError('resolver boom');
              },
            )
            .drain<void>(),
        throwsA(
          isA<StateError>().having(
            (e) => e.message,
            'message',
            'resolver boom',
          ),
        ),
      );
      expect(spy.lastSession!.isClosed, isTrue);
    });

    test('early subscription.cancel() wakes and tears down pump immediately even when onBoundary never resolves', () async {
      final boundaryEntered = Completer<void>();
      final hangingBoundary = Completer<RenderState>();
      final pumpExited = Completer<void>();
      final streamErrors = <Object>[];

      final stream = streamWebUIBytes(
        spy,
        RenderState.fromMap(<String, Object?>{
          'title': 'Cancel Mid-Flight',
          'heading': 'CancelHead',
          'userKey': 'u',
          'rankKey': 1,
        }),
        options: streamOptions,
        onBoundary: (_) {
          if (!boundaryEntered.isCompleted) {
            boundaryEntered.complete();
          }
          return hangingBoundary.future;
        },
        onPumpExit: () {
          if (!pumpExited.isCompleted) {
            pumpExited.complete();
          }
        },
      );
      final sub = stream.listen((_) {}, onError: streamErrors.add);

      await boundaryEntered.future;
      expect(spy.lastSession, isNotNull);
      expect(spy.lastSession!.isClosed, isFalse);

      await sub.cancel();
      // Native session must be closed synchronously inside onCancel, and
      // pump() must exit immediately without waiting for hangingBoundary.
      expect(spy.lastSession!.isClosed, isTrue);
      await pumpExited.future.timeout(const Duration(seconds: 1));
      expect(hangingBoundary.isCompleted, isFalse);

      // Complete orphaned boundary with a late error after pump teardown; must
      // not trigger unhandled Zone errors or surface on streamErrors.
      hangingBoundary.completeError(StateError('late rejected boundary'));
      await Future<void>.delayed(const Duration(milliseconds: 20));
      expect(streamErrors, isEmpty);
    });

    test('yields to the event queue between chunks so Timer callbacks can cancel synchronous boundary resolvers', () async {
      var boundaryCalls = 0;
      var timerScheduled = false;
      var timerFired = false;
      final cancelDone = Completer<void>();

      late final StreamSubscription<Uint8List> sub;
      sub = spy
          .streamBytes(
            RenderState.fromMap(<String, Object?>{
              'title': 'Event Queue Yield',
              'heading': 'ShellFirst',
              'userKey': 'sync-u',
              'rankKey': 1,
            }),
            options: streamOptions,
            onBoundary: (boundary) {
              boundaryCalls++;
              return RenderState.fromMap(<String, Object?>{
                'label': 'Sync-${boundary.name}',
              });
            },
          )
          .listen((_) {
            if (!timerScheduled) {
              timerScheduled = true;
              // Schedule an event-queue Timer (not a microtask) when the
              // initial shell chunk arrives. Under microtask-only yielding all
              // 3 synchronous boundaries would finish before any Timer ran;
              // with event-queue yielding this Timer fires at the next chunk
              // checkpoint (after boundary 1) and cancels boundaries 2 and 3.
              Timer.run(() async {
                timerFired = true;
                await sub.cancel();
                cancelDone.complete();
              });
            }
          });

      await cancelDone.future.timeout(const Duration(seconds: 2));
      expect(timerFired, isTrue);
      expect(boundaryCalls, lessThan(3));
      expect(spy.lastSession!.isClosed, isTrue);
    });
  });
}
