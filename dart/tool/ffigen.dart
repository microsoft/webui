// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:io';

import 'package:ffigen/ffigen.dart';
import 'package:path/path.dart' as p;

// Dart FFI `@Native(..., isLeaf: true)` vs `isLeaf: false`:
// - `isLeaf: true` emits a direct C call without transitioning the thread out
//   of the Dart VM's generated-code execution state (~15-30 ns faster). Leaf
//   calls MUST finish in bounded O(1) time, must not block on I/O, and must
//   never invoke Dart callbacks. We mark only O(1) field/slice readers, the
//   thread-local error pointer getter, and O(1) fixed-size struct destructors
//   as leaf calls.
// - `isLeaf: false` transitions the OS thread into a Dart VM GC safepoint
//   before entering Rust so renders, `WUP2` indexing, O(N) `Arc<Protocol>`
//   drops, and unbounded C-string `strlen`/copy helpers (`webui_free` via
//   `CString::from_raw`, `webui_handler_set_nonce` via `CStr::from_ptr`) never
//   stall stop-the-world garbage collection on sibling worker isolates.
const Set<String> _leafFunctions = <String>{
  // 2 O(1) slice and field getters.
  'webui_render_bytes',
  'webui_streaming_session_deferred_count',
  // 1 O(1) thread-local pointer reader.
  'webui_last_error',
  // 2 O(1) fixed-size handle destructors.
  'webui_render_free',
  'webui_handler_destroy',
};

const Set<String> _nonLeafFunctions = <String>{
  // Destructors (`webui_free` runs `CString::from_raw` `strlen`;
  // protocol and session drops release `Arc<Protocol>` graphs).
  'webui_free',
  'webui_protocol_destroy',
  'webui_locale_pack_destroy',
  'webui_streaming_session_destroy',
  // 1 O(N) C-string mutator (`CStr::from_ptr` + UTF-8 check + allocation).
  'webui_handler_set_nonce',
  // Constructors.
  'webui_protocol_create',
  'webui_locale_pack_create',
  'webui_handler_create',
  'webui_handler_create_with_plugin',
  // Buffered and partial operations.
  'webui_protocol_tokens',
  'webui_handler_render',
  'webui_handler_render_with_options',
  'webui_handler_render_with_locale',
  'webui_protocol_render_partial',
  'webui_protocol_render_partial_with_locale',
  // Streaming session operations.
  'webui_streaming_session_create',
  'webui_streaming_session_create_with_locale',
  'webui_streaming_session_start',
  'webui_streaming_session_resume',
  'webui_streaming_session_resume_current',
  'webui_streaming_session_advance',
  'webui_streaming_session_update',
};

// Opt-in route-split sharded protocol APIs intended for memory-capped
// Service Workers / edge hosts; long-lived Dart servers load monolithic
// `protocol.bin` via `webui_protocol_create`.
const Set<String> _excludedFunctions = <String>{
  'webui_protocol_create_from_shell',
  'webui_protocol_load_shard',
  'webui_protocol_evict_shard',
  'webui_protocol_missing_shards_for_route',
};

/// Generates `lib/src/third_party/webui_ffi.g.dart` from `webui_ffi.h`.
Future<void> main(List<String> args) async {
  final packageRoot = p.normalize(p.fromUri(Platform.script.resolve('../')));
  var headerPath = p.normalize(
    p.join(packageRoot, '..', 'crates', 'webui-ffi', 'include', 'webui_ffi.h'),
  );
  var outputPath = p.normalize(
    p.join(packageRoot, 'lib', 'src', 'third_party', 'webui_ffi.g.dart'),
  );
  String? libclangPath;

  for (var i = 0; i < args.length; i++) {
    final arg = args[i];
    if (arg == '--header') {
      if (i + 1 >= args.length) {
        _reportUsageError('Missing value for --header.');
        return;
      }
      headerPath = p.normalize(p.absolute(args[++i]));
    } else if (arg.startsWith('--header=')) {
      headerPath = p.normalize(p.absolute(arg.substring('--header='.length)));
    } else if (arg == '--output') {
      if (i + 1 >= args.length) {
        _reportUsageError('Missing value for --output.');
        return;
      }
      outputPath = p.normalize(p.absolute(args[++i]));
    } else if (arg.startsWith('--output=')) {
      outputPath = p.normalize(p.absolute(arg.substring('--output='.length)));
    } else if (arg == '--libclang') {
      if (i + 1 >= args.length) {
        _reportUsageError('Missing value for --libclang.');
        return;
      }
      libclangPath = p.normalize(p.absolute(args[++i]));
    } else if (arg.startsWith('--libclang=')) {
      libclangPath = p.normalize(
        p.absolute(arg.substring('--libclang='.length)),
      );
    } else if (arg == '--help' || arg == '-h') {
      stdout.writeln(
        'Usage: dart run tool/ffigen.dart '
        '[--header <path>] [--output <path>] [--libclang <path>]',
      );
      return;
    } else {
      _reportUsageError('Unknown option: $arg');
      return;
    }
  }

  if (!File(headerPath).existsSync()) {
    stderr.writeln('C header not found: $headerPath');
    exitCode = 66;
    return;
  }
  if (libclangPath != null && !File(libclangPath).existsSync()) {
    stderr.writeln('libclang shared library not found: $libclangPath');
    exitCode = 66;
    return;
  }

  await Directory(p.dirname(outputPath)).create(recursive: true);

  final headerBasename = p.basename(headerPath);
  final visitedFunctions = <String>{};
  final uncategorizedFunctions = <String>[];

  final generator = FfiGenerator(
    input: Input(
      entryPoints: <Uri>[p.toUri(headerPath)],
      include: (Uri header) => p.basename(p.fromUri(header)) == headerBasename,
    ),
    output: Output(
      dart: DartOutput(path: p.toUri(outputPath)),
      // `@DefaultAsset` binds every `@Native` external function in the
      // generated file to the logical asset ID registered by `hook/build.dart`,
      // allowing the Dart VM and `dart build cli` AOT linker to resolve
      // `libwebui_ffi` without manual `DynamicLibrary.open` path lookups.
      style: const NativeExternalBindings(
        assetId: 'package:microsoft_webui/src/third_party/webui_ffi.g.dart',
      ),
      preamble: '''
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// ignore_for_file: type=lint''',
    ),
    visitors: <Visitor>[
      Visitor(
        func: (Func node) {
          final name = node.originalName;
          if (!name.startsWith('webui_')) {
            return;
          }
          if (_leafFunctions.contains(name)) {
            node.isIncluded = true;
            node.isLeaf = true;
            visitedFunctions.add(name);
          } else if (_nonLeafFunctions.contains(name)) {
            node.isIncluded = true;
            node.isLeaf = false;
            visitedFunctions.add(name);
          } else if (_excludedFunctions.contains(name)) {
            node.isIncluded = false;
            visitedFunctions.add(name);
          } else {
            uncategorizedFunctions.add(name);
          }
        },
        struct: (Struct node) {
          if (node.originalName.startsWith('webui_')) {
            node.isIncluded = true;
          }
        },
        typealias: (Typealias node) {
          if (node.originalName.startsWith('webui_')) {
            node.isIncluded = TypealiasInclude.always;
          }
        },
        macroConstant: (MacroConstant node) {
          if (node.originalName.startsWith('WEBUI_BOUNDARY_')) {
            node.isIncluded = true;
          }
        },
      ),
    ],
  );

  await generator.generate(
    libclangDylib: libclangPath != null ? p.toUri(libclangPath) : null,
  );

  if (uncategorizedFunctions.isNotEmpty) {
    throw StateError(
      'Uncategorized webui_* functions in $headerPath: '
      '${uncategorizedFunctions.join(', ')}',
    );
  }
  final expectedFunctions = <String>{
    ..._leafFunctions,
    ..._nonLeafFunctions,
    ..._excludedFunctions,
  };
  final missingFunctions = expectedFunctions.difference(visitedFunctions);
  if (missingFunctions.isNotEmpty) {
    throw StateError(
      'Expected webui_* functions missing from $headerPath: '
      '${missingFunctions.join(', ')}',
    );
  }
}

void _reportUsageError(String message) {
  stderr
    ..writeln(message)
    ..writeln(
      'Usage: dart run tool/ffigen.dart [--header <path>] [--output <path>]',
    );
  exitCode = 64;
}
