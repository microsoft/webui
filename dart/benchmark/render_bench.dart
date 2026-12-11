// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:microsoft_webui/microsoft_webui.dart';

final class _Workload {
  const _Workload({
    required this.name,
    required this.message,
    required this.warmupIterations,
    required this.timedIterations,
  });

  final String name;
  final String message;
  final int warmupIterations;
  final int timedIterations;
}

/// Runs in-process buffered SSR micro-benchmarks mirroring
/// `go/renderer_bench_test.go` across `small` and `64KiB` state payloads for
/// both [RenderState.fromUtf8] and [RenderState.fromMap].
void main(List<String> args) {
  final protocolPath = _parseProtocolPath(args);
  if (protocolPath == null) {
    stderr.writeln(
      'Usage: dart run benchmark/render_bench.dart --protocol <path/to/protocol.bin>\n'
      '   or: WEBUI_DART_BENCH_PROTOCOL=<path/to/protocol.bin> '
      'dart run benchmark/render_bench.dart',
    );
    exitCode = 64;
    return;
  }

  final protocolFile = File(protocolPath);
  if (!protocolFile.existsSync()) {
    stderr.writeln('Protocol file does not exist: $protocolPath');
    exitCode = 66;
    return;
  }

  final protocolBytes = protocolFile.readAsBytesSync();
  final protocolDigest = sha256.convert(protocolBytes);

  final workloads = <_Workload>[
    const _Workload(
      name: 'small',
      message: 'Dart & WebUI',
      warmupIterations: 500,
      timedIterations: 5000,
    ),
    _Workload(
      name: '64KiB',
      message: 'x' * (64 << 10),
      warmupIterations: 500,
      timedIterations: 1000,
    ),
  ];

  final encoder = JsonUtf8Encoder();

  stdout.writeln(
    'WebUI Dart FFI Render Benchmark '
    '(SDK $webuiSdkVersion, Dart ${Platform.version.split(' ').first})',
  );
  stdout.writeln(
    'protocol=${protocolBytes.length} bytes '
    'rss_initial=${_formatMib(ProcessInfo.currentRss)} MiB '
    'max_rss_initial=${_formatMib(ProcessInfo.maxRss)} MiB',
  );
  stdout.writeln('');

  for (final workload in workloads) {
    final stateMap = <String, Object?>{
      'title': 'Dart benchmark',
      'message': workload.message,
      'cardLabel': 'Bench',
    };
    final utf8Bytes = Uint8List.fromList(encoder.convert(stateMap));
    final stateDigest = sha256.convert(utf8Bytes);
    final prebuiltUtf8State = RenderState.fromUtf8(utf8Bytes);

    _runCase(
      protocolBytes: protocolBytes,
      workload: workload,
      modeName: 'fromUtf8',
      stateBytesLength: utf8Bytes.length,
      fixedState: prebuiltUtf8State,
      verifyCallerBufferUnchanged: () {
        if (sha256.convert(utf8Bytes) != stateDigest) {
          throw StateError('renderBytes mutated caller-owned utf8Json buffer');
        }
      },
    );

    _runCase(
      protocolBytes: protocolBytes,
      workload: workload,
      modeName: 'fromMap',
      stateBytesLength: utf8Bytes.length,
      buildState: () => RenderState.fromMap(stateMap),
      verifyCallerBufferUnchanged: () {
        if (stateMap.containsKey(r'$webui') || stateMap.length != 3) {
          throw StateError('renderBytes mutated caller-owned state Map');
        }
      },
    );
  }

  if (sha256.convert(protocolBytes) != protocolDigest) {
    throw StateError('WebUIRenderer mutated caller-owned protocolBytes');
  }
}

void _runCase({
  required Uint8List protocolBytes,
  required _Workload workload,
  required String modeName,
  required int stateBytesLength,
  RenderState? fixedState,
  RenderState Function()? buildState,
  required void Function() verifyCallerBufferUnchanged,
}) {
  assert((fixedState != null) ^ (buildState != null));
  final renderer = WebUIRenderer.fromBytes(protocolBytes);
  try {
    final initialState = fixedState ?? buildState!();
    final initialOutput = renderer.renderBytes(initialState);
    if (initialOutput.isEmpty) {
      throw StateError('Empty output produced for ${workload.name}/$modeName');
    }
    final initialHtml = utf8.decode(initialOutput);
    final expectedSnippets = <String>[
      '<title>Dart benchmark</title>',
      '<h1>${_escapeHtmlText(workload.message)}</h1>',
      '<p>home-route</p>',
    ];
    for (final snippet in expectedSnippets) {
      if (!initialHtml.contains(snippet)) {
        throw StateError(
          'Benchmark output validation failed for '
          '${workload.name}/$modeName (missing snippet of length '
          '${snippet.length})',
        );
      }
    }
    final expectedOutputDigest = sha256.convert(initialOutput);

    var checksum = 0;
    var lastOutput = initialOutput;
    if (fixedState != null) {
      for (var i = 0; i < workload.warmupIterations; i++) {
        final out = renderer.renderBytes(fixedState);
        checksum =
            ((checksum * 31) + (out.length ^ out[0] ^ out[out.length - 1])) &
            0xFFFFFFFF;
        lastOutput = out;
      }
    } else {
      final makeState = buildState!;
      for (var i = 0; i < workload.warmupIterations; i++) {
        final out = renderer.renderBytes(makeState());
        checksum =
            ((checksum * 31) + (out.length ^ out[0] ^ out[out.length - 1])) &
            0xFFFFFFFF;
        lastOutput = out;
      }
    }

    // Pass 1: Clean throughput measurement using a single outer Stopwatch with
    // zero per-iteration clock queries.
    final iterations = workload.timedIterations;
    final throughputWatch = Stopwatch()..start();
    if (fixedState != null) {
      for (var i = 0; i < iterations; i++) {
        final out = renderer.renderBytes(fixedState);
        checksum =
            ((checksum * 31) + (out.length ^ out[0] ^ out[out.length - 1])) &
            0xFFFFFFFF;
        lastOutput = out;
      }
    } else {
      final makeState = buildState!;
      for (var i = 0; i < iterations; i++) {
        final out = renderer.renderBytes(makeState());
        checksum =
            ((checksum * 31) + (out.length ^ out[0] ^ out[out.length - 1])) &
            0xFFFFFFFF;
        lastOutput = out;
      }
    }
    throughputWatch.stop();

    // Pass 2: Per-iteration latency distribution recording raw `elapsedTicks`
    // once per iteration and converting to microseconds after the loop.
    final tickDeltas = Int64List(iterations);
    final latencyWatch = Stopwatch()..start();
    var prevTicks = latencyWatch.elapsedTicks;
    if (fixedState != null) {
      for (var i = 0; i < iterations; i++) {
        final out = renderer.renderBytes(fixedState);
        checksum =
            ((checksum * 31) + (out.length ^ out[0] ^ out[out.length - 1])) &
            0xFFFFFFFF;
        final nowTicks = latencyWatch.elapsedTicks;
        tickDeltas[i] = nowTicks - prevTicks;
        prevTicks = nowTicks;
      }
    } else {
      final makeState = buildState!;
      for (var i = 0; i < iterations; i++) {
        final out = renderer.renderBytes(makeState());
        checksum =
            ((checksum * 31) + (out.length ^ out[0] ^ out[out.length - 1])) &
            0xFFFFFFFF;
        final nowTicks = latencyWatch.elapsedTicks;
        tickDeltas[i] = nowTicks - prevTicks;
        prevTicks = nowTicks;
      }
    }
    latencyWatch.stop();

    if (sha256.convert(lastOutput) != expectedOutputDigest) {
      throw StateError(
        'Render output SHA-256 changed during ${workload.name}/$modeName',
      );
    }
    verifyCallerBufferUnchanged();

    final sortedTicks = List<int>.from(tickDeltas)..sort();
    final tickFreq = latencyWatch.frequency;
    final p50Us = (sortedTicks[(iterations * 0.50).floor()] * 1e6) / tickFreq;
    final p95Us = (sortedTicks[(iterations * 0.95).floor()] * 1e6) / tickFreq;
    final p99Us = (sortedTicks[(iterations * 0.99).floor()] * 1e6) / tickFreq;

    final totalSeconds =
        throughputWatch.elapsedTicks / throughputWatch.frequency;
    final meanUs = (totalSeconds * 1e6) / iterations;
    final rendersPerSec = iterations / totalSeconds;
    final stateMibPerSec =
        (stateBytesLength * iterations) / (1024 * 1024) / totalSeconds;
    final outputMibPerSec =
        (lastOutput.length * iterations) / (1024 * 1024) / totalSeconds;
    final rssMib = _formatMib(ProcessInfo.currentRss);
    final maxRssMib = _formatMib(ProcessInfo.maxRss);
    final checksumHex = (checksum & 0xFFFFFFFF)
        .toRadixString(16)
        .padLeft(8, '0');

    stdout.writeln(
      '[${workload.name}/$modeName] '
      'iters=$iterations '
      'state=${stateBytesLength}B '
      'out=${lastOutput.length}B '
      'mean=${meanUs.toStringAsFixed(1)}us '
      'p50=${p50Us.toStringAsFixed(1)}us '
      'p95=${p95Us.toStringAsFixed(1)}us '
      'p99=${p99Us.toStringAsFixed(1)}us '
      'rate=${rendersPerSec.toStringAsFixed(1)} renders/sec '
      'state_bw=${stateMibPerSec.toStringAsFixed(2)} MiB/s '
      'out_bw=${outputMibPerSec.toStringAsFixed(2)} MiB/s '
      'rss=${rssMib}MiB '
      'max_rss=${maxRssMib}MiB '
      'checksum=0x$checksumHex '
      'sha256=${expectedOutputDigest.toString().substring(0, 12)}',
    );
  } finally {
    renderer.close();
  }
}

String? _parseProtocolPath(List<String> args) {
  for (var i = 0; i < args.length; i++) {
    final arg = args[i];
    if ((arg == '--protocol' || arg == '-p') && i + 1 < args.length) {
      final value = args[i + 1].trim();
      return value.isEmpty ? null : value;
    }
    if (arg.startsWith('--protocol=')) {
      final value = arg.substring('--protocol='.length).trim();
      return value.isEmpty ? null : value;
    }
  }
  final env = Platform.environment['WEBUI_DART_BENCH_PROTOCOL']?.trim();
  if (env != null && env.isNotEmpty) {
    return env;
  }
  return null;
}

String _escapeHtmlText(String text) => text
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;');

String _formatMib(int bytes) => (bytes / (1024 * 1024)).toStringAsFixed(2);
