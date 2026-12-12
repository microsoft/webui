// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:code_assets/code_assets.dart';
import 'package:crypto/crypto.dart';
import 'package:hooks/hooks.dart';
import 'package:microsoft_webui/src/version.dart';
import 'package:path/path.dart' as p;
import 'package:test/test.dart';

import '../hook/build.dart' as build_hook;
import '../hook/src/sdk_resolver.dart';

void main() {
  late Directory tempDir;

  setUp(() async {
    tempDir = await Directory.systemTemp.createTemp('webui_sdk_resolver_test_');
  });

  tearDown(() async {
    if (tempDir.existsSync()) {
      // Restore write permissions on any read-only test directories/files.
      if (Platform.isWindows) {
        await Process.run('attrib', <String>[
          '-R',
          p.join(tempDir.path, '*'),
          '/S',
        ]);
      } else {
        await Process.run('chmod', <String>['-R', 'u+w', tempDir.path]);
      }
      await tempDir.delete(recursive: true);
    }
  });

  group('early guards and configuration validation', () {
    test(
      'returns immediately without reading CodeConfig when !buildCodeAssets',
      () async {
        final inputBuilder = BuildInputBuilder()
          ..setupShared(
            packageRoot: p.toUri(tempDir.path),
            packageName: 'microsoft_webui',
            outputFile: p.toUri(p.join(tempDir.path, 'output.json')),
            outputDirectoryShared: Uri.directory(
              p.join(tempDir.path, 'shared'),
              windows: Platform.isWindows,
            ),
          )
          ..setupBuildInput()
          ..config.setupBuild(linkingEnabled: false);

        final input = inputBuilder.build();
        final output = BuildOutputBuilder();
        final logs = StringBuffer();

        await runWebUIBuildHook(input, output, out: logs);

        final builtOutput = BuildOutput(output.json);
        expect(builtOutput.assets.encodedAssets, isEmpty);
        expect(logs.toString(), isEmpty);
      },
    );

    test('rejects LinkModePreference.static with BuildError', () async {
      final input = _createCodeBuildInput(
        tempDir: tempDir,
        linkModePreference: LinkModePreference.static,
      );
      final output = BuildOutputBuilder();

      await expectLater(
        () => runWebUIBuildHook(input, output, out: StringBuffer()),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains('LinkModePreference.static'),
          ),
        ),
      );
    });

    test('rejects unsupported target OS and architecture', () async {
      final input = _createCodeBuildInput(
        tempDir: tempDir,
        targetOS: OS.fuchsia,
        targetArchitecture: Architecture.x64,
      );

      await expectLater(
        () =>
            runWebUIBuildHook(input, BuildOutputBuilder(), out: StringBuffer()),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains('Unsupported target platform'),
          ),
        ),
      );
    });

    test('rejects non-String and empty userDefines without falling through to Tier 3', () async {
      // Populate a valid Tier 3 .webui/sdk to prove invalid userDefines never fall through.
      final workspaceRoot = p.join(tempDir.path, 'workspace');
      await _writeValidSdk(
        sdkDir: Directory(p.join(workspaceRoot, '.webui', 'sdk')),
        targetOS: OS.linux,
        targetArch: Architecture.x64,
      );

      for (final invalidDefines in <Map<String, Object?>>[
        <String, Object?>{'lib_path': 123},
        <String, Object?>{'lib_path': ''},
        <String, Object?>{'lib_path': '   '},
        <String, Object?>{'sdk_dir': true},
        <String, Object?>{'sdk_dir': ''},
        <String, Object?>{'sdk_dir': ' \t '},
      ]) {
        final input = _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
          workspaceRootForHooksRunner: workspaceRoot,
          defines: invalidDefines,
        );

        await expectLater(
          () => runWebUIBuildHook(
            input,
            BuildOutputBuilder(),
            out: StringBuffer(),
            isLinuxMuslHost: () => false,
          ),
          throwsA(isA<BuildError>()),
        );
      }
    });

    test('rejects simultaneous lib_path and sdk_dir userDefines', () async {
      final input = _createCodeBuildInput(
        tempDir: tempDir,
        defines: <String, Object?>{
          'lib_path': 'target/release/libwebui_ffi.so',
          'sdk_dir': '.webui/sdk',
        },
      );

      await expectLater(
        () => runWebUIBuildHook(
          input,
          BuildOutputBuilder(),
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        ),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains('simultaneously'),
          ),
        ),
      );
    });

    test('enforces Linux musl rejection across all three tiers', () async {
      final dylibFile = File(p.join(tempDir.path, 'libwebui_ffi.so'))
        ..writeAsBytesSync(Uint8List.fromList(<int>[0x7f, 0x45, 0x4c, 0x46]));
      final sdkDir = Directory(p.join(tempDir.path, 'sdk'));
      await _writeValidSdk(
        sdkDir: sdkDir,
        targetOS: OS.linux,
        targetArch: Architecture.x64,
      );
      final workspaceRoot = p.join(tempDir.path, 'ws');
      await _writeValidSdk(
        sdkDir: Directory(p.join(workspaceRoot, '.webui', 'sdk')),
        targetOS: OS.linux,
        targetArch: Architecture.x64,
      );

      final tierInputs = <BuildInput>[
        _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
          defines: <String, Object?>{'lib_path': dylibFile.path},
        ),
        _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
          defines: <String, Object?>{'sdk_dir': sdkDir.path},
        ),
        _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
          workspaceRootForHooksRunner: workspaceRoot,
        ),
      ];

      for (final input in tierInputs) {
        await expectLater(
          () => runWebUIBuildHook(
            input,
            BuildOutputBuilder(),
            out: StringBuffer(),
            isLinuxMuslHost: () => true,
          ),
          throwsA(
            isA<BuildError>().having(
              (e) => e.message,
              'message',
              contains('musl'),
            ),
          ),
        );
      }
    });

    test(
      'detects Alpine libc.musl-* and ld-musl-* /proc/self/maps entries',
      () {
        expect(
          isLinuxMuslProcMaps(
            '7f9d4a600000-7f9d4a647000 r-xp 00014000 00:31 18 '
            '/lib/libc.musl-x86_64.so.1\n',
          ),
          isTrue,
        );
        expect(
          isLinuxMuslProcMaps(
            'ffff9a100000-ffff9a155000 r-xp 00000000 08:01 42 '
            '/lib/libc.musl-aarch64.so.1\n',
          ),
          isTrue,
        );
        expect(
          isLinuxMuslProcMaps(
            '7f2c10000000-7f2c10090000 r-xp 00000000 08:01 12 '
            '/lib/ld-musl-x86_64.so.1\n',
          ),
          isTrue,
        );
        expect(
          isLinuxMuslProcMaps(
            '7f8b20000000-7f8b20195000 r-xp 00028000 08:02 99 '
            '/usr/lib/x86_64-linux-gnu/libc.so.6\n'
            '7f8b20400000-7f8b2042a000 r-xp 00001000 08:02 100 '
            '/lib64/ld-linux-x86-64.so.2\n',
          ),
          isFalse,
        );
        expect(
          isLinuxMuslProcMaps(
            '55a010000000-55a010010000 r-xp 00000000 08:02 50 '
            '/home/dev/ld-musl-test/bin/dart\n',
          ),
          isFalse,
        );
      },
    );
  });

  group('Tier 1 (hooks.user_defines.microsoft_webui.lib_path)', () {
    test('resolves relative lib_path containing # and spaces and stages via testCodeBuildHook', () async {
      final workspaceDir = Directory(p.join(tempDir.path, 'ws #1'))
        ..createSync(recursive: true);
      final targetOS = OS.current;
      final dylibName = targetOS.dylibFileName('webui_ffi');
      final subDir = Directory(p.join(workspaceDir.path, 'native #bin'))
        ..createSync(recursive: true);
      final libBytes = utf8.encode('fake-prebuilt-webui-ffi-binary');
      final libFile = File(p.join(subDir.path, dylibName))
        ..writeAsBytesSync(libBytes);
      final expectedSha = sha256.convert(libBytes).toString();

      await testCodeBuildHook(
        mainMethod: build_hook.main,
        userDefines: PackageUserDefines(
          workspacePubspec: PackageUserDefinesSource(
            defines: <String, Object?>{
              'lib_path': p.join('native #bin', dylibName),
            },
            basePath: Uri.directory(
              workspaceDir.path,
              windows: Platform.isWindows,
            ),
          ),
        ),
        check: (input, output) {
          expect(output.assets.code, hasLength(1));
          final asset = output.assets.code.single;
          expect(
            asset.id,
            'package:microsoft_webui/src/third_party/webui_ffi.g.dart',
          );
          expect(asset.linkMode, isA<DynamicLoadingBundled>());
          final staged = File.fromUri(asset.file!);
          expect(staged.existsSync(), isTrue);
          expect(staged.readAsBytesSync(), equals(libBytes));
          expect(
            output.dependencies,
            containsAll(<Uri>{
              p.toUri(libFile.path),
              p.toUri(p.normalize(libFile.resolveSymbolicLinksSync())),
            }),
          );
        },
      );

      final logs = StringBuffer();
      final directInput = _createCodeBuildInput(
        tempDir: tempDir,
        defines: <String, Object?>{'lib_path': libFile.path},
      );
      await runWebUIBuildHook(
        directInput,
        BuildOutputBuilder(),
        out: logs,
        isLinuxMuslHost: () => false,
      );
      final canonicalLibPath = p.normalize(libFile.resolveSymbolicLinksSync());
      expect(
        logs.toString().trim(),
        allOf(
          startsWith('microsoft_webui: tier=lib_path version=local-lib '),
          contains('dylib=$canonicalLibPath'),
          endsWith('sha256=$expectedSha'),
        ),
      );
    });

    test(
      're-stages cleanly when pre-existing staged dylib is read-only',
      () async {
        final dylibName = OS.current.dylibFileName('webui_ffi');
        final libFile = File(p.join(tempDir.path, dylibName))
          ..writeAsBytesSync(utf8.encode('updated-binary'));
        final input = _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.current,
          targetArchitecture: Architecture.current,
          defines: <String, Object?>{'lib_path': libFile.path},
        );

        final preExistingStaged = File(
          p.join(p.fromUri(input.outputDirectory), dylibName),
        );
        await preExistingStaged.parent.create(recursive: true);
        await preExistingStaged.writeAsBytes(
          utf8.encode('old-readonly-binary'),
        );
        if (Platform.isWindows) {
          final attrib = await Process.run('attrib', <String>[
            '+R',
            preExistingStaged.path,
          ]);
          expect(attrib.exitCode, 0);
        } else {
          final chmod = await Process.run('chmod', <String>[
            '0444',
            preExistingStaged.path,
          ]);
          expect(chmod.exitCode, 0);
        }

        final output = BuildOutputBuilder();
        await runWebUIBuildHook(
          input,
          output,
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        );

        expect(
          preExistingStaged.readAsBytesSync(),
          equals(utf8.encode('updated-binary')),
        );
      },
    );

    test('fails with BuildError when lib_path does not exist', () async {
      final missingPath = p.join(tempDir.path, 'missing_webui_ffi.so');
      final input = _createCodeBuildInput(
        tempDir: tempDir,
        targetOS: OS.linux,
        targetArchitecture: Architecture.x64,
        defines: <String, Object?>{'lib_path': missingPath},
      );

      await expectLater(
        () => runWebUIBuildHook(
          input,
          BuildOutputBuilder(),
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        ),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains(missingPath),
          ),
        ),
      );
    });
  });

  group('Tier 2 (hooks.user_defines.microsoft_webui.sdk_dir) & sdk.json contract', () {
    test('accepts relative ../ sdk_dir and registers trailing-slash directory dependencies', () async {
      final outerSdkDir = Directory(p.join(tempDir.path, 'shared-sdk'));
      final appDir = Directory(p.join(tempDir.path, 'apps', 'server'))
        ..createSync(recursive: true);
      final dylibBytes = await _writeValidSdk(
        sdkDir: outerSdkDir,
        targetOS: OS.current,
        targetArch: Architecture.current,
      );

      await testCodeBuildHook(
        mainMethod: build_hook.main,
        userDefines: PackageUserDefines(
          workspacePubspec: PackageUserDefinesSource(
            defines: <String, Object?>{
              'sdk_dir': p.join('..', '..', 'shared-sdk'),
            },
            basePath: Uri.directory(appDir.path, windows: Platform.isWindows),
          ),
        ),
        check: (input, output) {
          expect(output.assets.code, hasLength(1));
          final staged = File.fromUri(output.assets.code.single.file!);
          expect(staged.readAsBytesSync(), equals(dylibBytes));

          final canonicalRoot = p.normalize(
            outerSdkDir.resolveSymbolicLinksSync(),
          );
          final dirDeps = output.dependencies
              .where((u) => u.path.endsWith('/'))
              .toSet();
          expect(
            dirDeps,
            containsAll(<Uri>[
              Uri.directory(canonicalRoot, windows: Platform.isWindows),
              Uri.directory(
                p.join(canonicalRoot, 'lib'),
                windows: Platform.isWindows,
              ),
              Uri.directory(
                p.join(canonicalRoot, 'include'),
                windows: Platform.isWindows,
              ),
            ]),
          );
        },
      );
    });

    test('validates win32 4-file inventory including lib/webui_ffi.dll.lib', () async {
      final winSdkDir = Directory(p.join(tempDir.path, 'win-sdk'));
      await _writeValidSdk(
        sdkDir: winSdkDir,
        targetOS: OS.windows,
        targetArch: Architecture.x64,
      );

      final input = _createCodeBuildInput(
        tempDir: tempDir,
        targetOS: OS.windows,
        targetArchitecture: Architecture.x64,
        defines: <String, Object?>{'sdk_dir': winSdkDir.path},
      );
      final output = BuildOutputBuilder();
      final logs = StringBuffer();

      await runWebUIBuildHook(input, output, out: logs);

      expect(
        logs.toString().trim(),
        contains(
          'tier=sdk_dir version=$webuiSdkVersion target=x86_64-pc-windows-msvc',
        ),
      );
    });

    test('rejects sdk.json exceeding 64 KiB', () async {
      final sdkDir = Directory(p.join(tempDir.path, 'oversized-sdk'))
        ..createSync(recursive: true);
      File(p.join(sdkDir.path, 'sdk.json')).writeAsBytesSync(Uint8List(65537));

      final input = _createCodeBuildInput(
        tempDir: tempDir,
        targetOS: OS.linux,
        targetArchitecture: Architecture.x64,
        defines: <String, Object?>{'sdk_dir': sdkDir.path},
      );

      await expectLater(
        () => runWebUIBuildHook(
          input,
          BuildOutputBuilder(),
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        ),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains('exceeds 64 KiB'),
          ),
        ),
      );
    });

    test('rejects schemaVersion, version, target, inventory, and SHA-256 mismatches', () async {
      Future<void> expectSdkMutationFails(
        String label,
        void Function(Directory sdkDir, Map<String, Object?> metadata) mutate,
        String expectedSubstring,
      ) async {
        final sdkDir = Directory(p.join(tempDir.path, 'mut_$label'));
        await _writeValidSdk(
          sdkDir: sdkDir,
          targetOS: OS.linux,
          targetArch: Architecture.x64,
        );
        final sdkJsonFile = File(p.join(sdkDir.path, 'sdk.json'));
        final metadata =
            jsonDecode(sdkJsonFile.readAsStringSync()) as Map<String, Object?>;
        mutate(sdkDir, metadata);
        sdkJsonFile.writeAsStringSync(jsonEncode(metadata));

        final input = _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
          defines: <String, Object?>{'sdk_dir': sdkDir.path},
        );

        await expectLater(
          () => runWebUIBuildHook(
            input,
            BuildOutputBuilder(),
            out: StringBuffer(),
            isLinuxMuslHost: () => false,
          ),
          throwsA(
            isA<BuildError>().having(
              (e) => e.message,
              'message',
              contains(expectedSubstring),
            ),
          ),
          reason: 'Expected BuildError for mutation "$label"',
        );
      }

      await expectSdkMutationFails(
        'schema',
        (_, m) => m['schemaVersion'] = 2,
        'version mismatch',
      );
      await expectSdkMutationFails(
        'version',
        (_, m) => m['version'] = '0.0.0-wrong',
        '0.0.0-wrong',
      );
      await expectSdkMutationFails(
        'target',
        (_, m) => m['target'] = 'aarch64-unknown-linux-gnu',
        'target mismatch',
      );
      await expectSdkMutationFails(
        'extra_file',
        (_, m) => (m['files']! as Map<String, Object?>)['EXTRA'] = '0' * 64,
        'invalid file inventory',
      );
      await expectSdkMutationFails('missing_expected_file', (_, m) {
        final files = m['files']! as Map<String, Object?>;
        files.remove('LICENSE');
        files['OTHER'] = '0' * 64;
      }, 'missing hash for LICENSE');
      await expectSdkMutationFails(
        'uppercase_hash',
        (_, m) => (m['files']! as Map<String, Object?>)['LICENSE'] = 'A' * 64,
        'invalid SHA-256 for LICENSE',
      );
      await expectSdkMutationFails(
        'corrupted_dylib',
        (dir, _) =>
            File(p.join(dir.path, 'lib', 'libwebui_ffi.so'))
                .writeAsStringSync('tampered'),
        'SDK integrity check failed',
      );
    });

    test('rejects symlinked leaf files and escaping directory symlinks while allowing contained directory symlinks', () async {
      // 1. Symlinked leaf inventory file -> rejected.
      final leafSymlinkSdk = Directory(
        p.join(tempDir.path, 'leaf-symlink-sdk'),
      );
      await _writeValidSdk(
        sdkDir: leafSymlinkSdk,
        targetOS: OS.linux,
        targetArch: Architecture.x64,
      );
      final outsideFile = File(p.join(tempDir.path, 'outside_license'))
        ..writeAsStringSync('MIT License\n');
      final licenseFile = File(p.join(leafSymlinkSdk.path, 'LICENSE'))
        ..deleteSync();
      try {
        Link(licenseFile.path).createSync(outsideFile.path);
      } on FileSystemException catch (error) {
        if (Platform.isWindows) {
          stdout.writeln(
            'Skipping symlink test on unprivileged Windows: $error',
          );
          return;
        }
        rethrow;
      }

      await expectLater(
        () => runWebUIBuildHook(
          _createCodeBuildInput(
            tempDir: tempDir,
            targetOS: OS.linux,
            targetArchitecture: Architecture.x64,
            defines: <String, Object?>{'sdk_dir': leafSymlinkSdk.path},
          ),
          BuildOutputBuilder(),
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        ),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains('regular files, not symlinks'),
          ),
        ),
      );

      // 2. Escaping directory symlink (`lib -> ../outside-lib`) -> rejected.
      final escapingDirSdk = Directory(
        p.join(tempDir.path, 'escaping-dir-sdk'),
      );
      final escapingBytes = await _writeValidSdk(
        sdkDir: escapingDirSdk,
        targetOS: OS.linux,
        targetArch: Architecture.x64,
      );
      final outsideLibDir = Directory(p.join(tempDir.path, 'outside-lib'))
        ..createSync(recursive: true);
      File(p.join(outsideLibDir.path, 'libwebui_ffi.so'))
          .writeAsBytesSync(escapingBytes);
      Directory(p.join(escapingDirSdk.path, 'lib')).deleteSync(recursive: true);
      Link(p.join(escapingDirSdk.path, 'lib')).createSync(outsideLibDir.path);

      await expectLater(
        () => runWebUIBuildHook(
          _createCodeBuildInput(
            tempDir: tempDir,
            targetOS: OS.linux,
            targetArchitecture: Architecture.x64,
            defines: <String, Object?>{'sdk_dir': escapingDirSdk.path},
          ),
          BuildOutputBuilder(),
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        ),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            contains('escapes the SDK directory'),
          ),
        ),
      );

      // 3. Contained directory symlink (`lib -> actual-lib` inside SDK root)
      // matches `webui sdk check` and succeeds while tracking symlink deps.
      final containedDirSdk = Directory(
        p.join(tempDir.path, 'contained-dir-sdk'),
      );
      final containedBytes = await _writeValidSdk(
        sdkDir: containedDirSdk,
        targetOS: OS.linux,
        targetArch: Architecture.x64,
        payloadTag: 'contained-dir-link',
      );
      final actualLibDir = Directory(
        p.join(containedDirSdk.path, 'actual-lib'),
      );
      Directory(p.join(containedDirSdk.path, 'lib'))
          .renameSync(actualLibDir.path);
      final innerLibLink = Link(p.join(containedDirSdk.path, 'lib'))
        ..createSync('actual-lib');

      final output = BuildOutputBuilder();
      await runWebUIBuildHook(
        _createCodeBuildInput(
          tempDir: tempDir,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
          defines: <String, Object?>{'sdk_dir': containedDirSdk.path},
        ),
        output,
        out: StringBuffer(),
        isLinuxMuslHost: () => false,
      );

      final built = BuildOutput(output.json);
      final staged = File.fromUri(built.assets.code.single.file!);
      expect(staged.readAsBytesSync(), equals(containedBytes));
      final canonicalInnerLib = p.normalize(
        actualLibDir.resolveSymbolicLinksSync(),
      );
      expect(
        built.dependencies,
        containsAll(<Uri>{
          p.toUri(
            p.join(
              p.normalize(containedDirSdk.resolveSymbolicLinksSync()),
              'lib',
            ),
          ),
          Uri.directory(canonicalInnerLib, windows: Platform.isWindows),
          p.toUri(p.join(canonicalInnerLib, 'libwebui_ffi.so')),
        }),
      );
      expect(innerLibLink.existsSync(), isTrue);
      expect(
        FileSystemEntity.typeSync(innerLibLink.path, followLinks: false),
        FileSystemEntityType.link,
      );
    });
  });

  group('Tier 3 (<workspace_root>/.webui/sdk discovery)', () {
    test('discovers <workspace_root>/.webui/sdk when packageRoot lives under ~/.pub-cache/git/', () async {
      final fakePubCachePkg = Directory(
        p.join(tempDir.path, '.pub-cache', 'git', 'webui-abc123', 'dart'),
      )..createSync(recursive: true);
      final consumerWorkspace = Directory(
        p.join(tempDir.path, 'consumer with spaces'),
      )..createSync(recursive: true);
      await _writeValidSdk(
        sdkDir: Directory(p.join(consumerWorkspace.path, '.webui', 'sdk')),
        targetOS: OS.linux,
        targetArch: Architecture.x64,
      );

      final input = _createCodeBuildInput(
        tempDir: tempDir,
        packageRootDir: fakePubCachePkg,
        workspaceRootForHooksRunner: consumerWorkspace.path,
        targetOS: OS.linux,
        targetArchitecture: Architecture.x64,
      );
      final output = BuildOutputBuilder();
      final logs = StringBuffer();

      await runWebUIBuildHook(
        input,
        output,
        out: logs,
        isLinuxMuslHost: () => false,
      );

      final builtOutput = BuildOutput(output.json);
      expect(builtOutput.assets.code, hasLength(1));
      expect(
        logs.toString().trim(),
        startsWith(
          'microsoft_webui: tier=workspace_sdk version=$webuiSdkVersion '
          'target=x86_64-unknown-linux-gnu ',
        ),
      );
    });

    test('reports inspected path, stripped env vars, user_defines YAML, and tar -xzmf when .webui/sdk is missing', () async {
      final consumerWorkspace = Directory(
        p.join(tempDir.path, 'empty-workspace'),
      )..createSync(recursive: true);
      final input = _createCodeBuildInput(
        tempDir: tempDir,
        workspaceRootForHooksRunner: consumerWorkspace.path,
        targetOS: OS.linux,
        targetArchitecture: Architecture.x64,
      );

      await expectLater(
        () => runWebUIBuildHook(
          input,
          BuildOutputBuilder(),
          out: StringBuffer(),
          isLinuxMuslHost: () => false,
        ),
        throwsA(
          isA<BuildError>().having(
            (e) => e.message,
            'message',
            allOf(
              contains(p.join(consumerWorkspace.path, '.webui', 'sdk')),
              contains('WEBUI_SDK_DIR'),
              contains('hooks:'),
              contains('user_defines:'),
              contains('microsoft_webui:'),
              contains('tar -xzmf webui-sdk-$webuiSdkVersion-linux-x64.tar.gz'),
            ),
          ),
        ),
      );
    });

    test('tracks logical symlink paths and parent directory so retargeting .webui/sdk invalidates and stages new target', () async {
      final sdkA = Directory(p.join(tempDir.path, 'sdk-a'));
      final sdkB = Directory(p.join(tempDir.path, 'sdk-b'));
      final bytesA = await _writeValidSdk(
        sdkDir: sdkA,
        targetOS: OS.linux,
        targetArch: Architecture.x64,
        payloadTag: 'variant-A',
      );
      final bytesB = await _writeValidSdk(
        sdkDir: sdkB,
        targetOS: OS.linux,
        targetArch: Architecture.x64,
        payloadTag: 'variant-B',
      );
      expect(bytesA, isNot(equals(bytesB)));

      final workspaceDir = Directory(p.join(tempDir.path, 'symlink-workspace'))
        ..createSync(recursive: true);
      final dotWebuiDir = Directory(p.join(workspaceDir.path, '.webui'))
        ..createSync(recursive: true);
      final sdkLinkPath = p.join(dotWebuiDir.path, 'sdk');
      try {
        Link(sdkLinkPath).createSync(sdkA.path);
      } on FileSystemException catch (error) {
        if (Platform.isWindows) {
          // Skip only on unprivileged local Windows hosts without symlink
          // creation rights (GitHub Actions Windows runners enable Developer Mode).
          stdout.writeln(
            'Skipping symlink test on unprivileged Windows: $error',
          );
          return;
        }
        rethrow;
      }

      final input1 = _createCodeBuildInput(
        tempDir: tempDir,
        workspaceRootForHooksRunner: workspaceDir.path,
        targetOS: OS.linux,
        targetArchitecture: Architecture.x64,
      );
      final output1 = BuildOutputBuilder();
      await runWebUIBuildHook(
        input1,
        output1,
        out: StringBuffer(),
        isLinuxMuslHost: () => false,
      );

      final built1 = BuildOutput(output1.json);
      final staged1 = File.fromUri(built1.assets.code.single.file!);
      expect(staged1.readAsBytesSync(), equals(bytesA));

      final canonicalSdkA = p.normalize(sdkA.resolveSymbolicLinksSync());
      expect(
        built1.dependencies,
        containsAll(<Uri>[
          // Logical symlink path, symlink parent directory, and logical inventory files:
          p.toUri(sdkLinkPath),
          Uri.directory(sdkLinkPath, windows: Platform.isWindows),
          Uri.directory(dotWebuiDir.path, windows: Platform.isWindows),
          p.toUri(p.join(sdkLinkPath, 'sdk.json')),
          p.toUri(p.join(sdkLinkPath, 'lib', 'libwebui_ffi.so')),
          // Canonical target directory & inventory:
          Uri.directory(canonicalSdkA, windows: Platform.isWindows),
          p.toUri(p.join(canonicalSdkA, 'lib', 'libwebui_ffi.so')),
        ]),
      );

      // Retarget `.webui/sdk` symlink from `sdkA` to `sdkB`; logical dependency
      // paths now resolve to `sdkB` and re-running stages `bytesB`.
      Link(sdkLinkPath).updateSync(sdkB.path);
      expect(
        File.fromUri(p.toUri(p.join(sdkLinkPath, 'lib', 'libwebui_ffi.so')))
            .readAsBytesSync(),
        equals(bytesB),
      );

      final input2 = _createCodeBuildInput(
        tempDir: tempDir,
        workspaceRootForHooksRunner: workspaceDir.path,
        targetOS: OS.linux,
        targetArchitecture: Architecture.x64,
      );
      final output2 = BuildOutputBuilder();
      await runWebUIBuildHook(
        input2,
        output2,
        out: StringBuffer(),
        isLinuxMuslHost: () => false,
      );

      final built2 = BuildOutput(output2.json);
      final staged2 = File.fromUri(built2.assets.code.single.file!);
      expect(staged2.readAsBytesSync(), equals(bytesB));

      // Also verify 2-hop symlink chains (`.webui/sdk -> versions/current -> sdkA`),
      // ensuring intermediate symlink + parent directory are registered too.
      final versionsDir = Directory(p.join(tempDir.path, 'versions'))
        ..createSync(recursive: true);
      final currentLinkPath = p.join(versionsDir.path, 'current');
      Link(currentLinkPath).createSync(sdkA.path);
      Link(sdkLinkPath).updateSync(currentLinkPath);

      final output3 = BuildOutputBuilder();
      await runWebUIBuildHook(
        _createCodeBuildInput(
          tempDir: tempDir,
          workspaceRootForHooksRunner: workspaceDir.path,
          targetOS: OS.linux,
          targetArchitecture: Architecture.x64,
        ),
        output3,
        out: StringBuffer(),
        isLinuxMuslHost: () => false,
      );
      final built3 = BuildOutput(output3.json);
      expect(
        built3.dependencies,
        containsAll(<Uri>{
          p.toUri(currentLinkPath),
          Uri.directory(currentLinkPath, windows: Platform.isWindows),
          Uri.directory(versionsDir.path, windows: Platform.isWindows),
        }),
      );
    });
  });

  group('package version synchronization', () {
    test('dart/pubspec.yaml version matches webuiSdkVersion mapping', () {
      expect(_expectedPubVersionForSdk('3.5.1'), '3.5.1');
      expect(_expectedPubVersionForSdk('3.5.1-hotfix.2'), '3.5.1+hotfix.2');

      final libEntryUri = Isolate.resolvePackageUriSync(
        Uri.parse('package:microsoft_webui/microsoft_webui.dart'),
      );
      expect(libEntryUri, isNotNull);
      final pubspecFile = File.fromUri(libEntryUri!.resolve('../pubspec.yaml'));
      expect(pubspecFile.existsSync(), isTrue);

      String? pubspecVersion;
      for (final line in pubspecFile.readAsLinesSync()) {
        if (line.startsWith('version:')) {
          pubspecVersion = line.substring('version:'.length).trim();
          break;
        }
      }
      expect(
        pubspecVersion,
        equals(_expectedPubVersionForSdk(webuiSdkVersion)),
        reason:
            'dart/pubspec.yaml version ($pubspecVersion) drifted from '
            'webuiSdkVersion ($webuiSdkVersion); run `cargo xtask version`',
      );
    });
  });
}

String _expectedPubVersionForSdk(String sdkVersion) =>
    sdkVersion.contains('-hotfix.')
    ? sdkVersion.replaceFirst('-hotfix.', '+hotfix.')
    : sdkVersion;

BuildInput _createCodeBuildInput({
  required Directory tempDir,
  Directory? packageRootDir,
  String? workspaceRootForHooksRunner,
  OS? targetOS,
  Architecture? targetArchitecture,
  LinkModePreference linkModePreference = LinkModePreference.dynamic,
  Map<String, Object?>? defines,
}) {
  final resolvedOS = targetOS ?? OS.current;
  final resolvedArch = targetArchitecture ?? Architecture.current;
  final pkgDir =
      packageRootDir ??
      (Directory(p.join(tempDir.path, 'pkg'))..createSync(recursive: true));

  final sharedDirPath = workspaceRootForHooksRunner != null
      ? p.join(
          workspaceRootForHooksRunner,
          '.dart_tool',
          'hooks_runner',
          'shared',
          'microsoft_webui',
          'build',
        )
      : p.join(
          tempDir.path,
          'out_${DateTime.now().microsecondsSinceEpoch}',
          'shared',
        );
  Directory(sharedDirPath).createSync(recursive: true);

  final outputFilePath = p.join(
    tempDir.path,
    'output_${DateTime.now().microsecondsSinceEpoch}.json',
  );

  final inputBuilder = BuildInputBuilder()
    ..setupShared(
      packageRoot: Uri.directory(pkgDir.path, windows: Platform.isWindows),
      packageName: 'microsoft_webui',
      outputFile: p.toUri(outputFilePath),
      outputDirectoryShared: Uri.directory(
        sharedDirPath,
        windows: Platform.isWindows,
      ),
      userDefines: defines == null
          ? null
          : PackageUserDefines(
              workspacePubspec: PackageUserDefinesSource(
                defines: defines,
                basePath: Uri.directory(
                  workspaceRootForHooksRunner ?? tempDir.path,
                  windows: Platform.isWindows,
                ),
              ),
            ),
    )
    ..setupBuildInput()
    ..config.setupBuild(linkingEnabled: false);

  final extension = CodeAssetExtension(
    targetOS: resolvedOS,
    targetArchitecture: resolvedArch,
    linkModePreference: linkModePreference,
    macOS: resolvedOS == OS.macOS
        ? MacOSCodeConfig(deploymentVersion: AppleVersion(13))
        : null,
  );
  extension.setupBuildInput(inputBuilder);
  return inputBuilder.build();
}

Future<Uint8List> _writeValidSdk({
  required Directory sdkDir,
  required OS targetOS,
  required Architecture targetArch,
  String payloadTag = 'default',
}) async {
  final platform = resolveTargetPlatform(targetOS, targetArch);
  final includeDir = Directory(p.join(sdkDir.path, 'include'));
  final libDir = Directory(p.join(sdkDir.path, 'lib'));
  await includeDir.create(recursive: true);
  await libDir.create(recursive: true);

  final headerBytes = utf8.encode('/* webui_ffi.h */\n');
  final dylibBytes = utf8.encode(
    'dylib:${platform.target}:$webuiSdkVersion:$payloadTag',
  );
  final licenseBytes = utf8.encode('MIT License\n');

  final headerFile = File(p.join(includeDir.path, 'webui_ffi.h'));
  final dylibFile = File(p.join(libDir.path, platform.dylibName));
  final licenseFile = File(p.join(sdkDir.path, 'LICENSE'));

  await headerFile.writeAsBytes(headerBytes);
  await dylibFile.writeAsBytes(dylibBytes);
  await licenseFile.writeAsBytes(licenseBytes);

  final filesMap = <String, String>{
    'include/webui_ffi.h': sha256.convert(headerBytes).toString(),
    'lib/${platform.dylibName}': sha256.convert(dylibBytes).toString(),
    'LICENSE': sha256.convert(licenseBytes).toString(),
  };

  if (platform.os == 'win32') {
    final importLibBytes = utf8.encode('import-lib');
    await File(p.join(libDir.path, 'webui_ffi.dll.lib'))
        .writeAsBytes(importLibBytes);
    filesMap['lib/webui_ffi.dll.lib'] = sha256
        .convert(importLibBytes)
        .toString();
  }

  final metadata = <String, Object?>{
    'schemaVersion': 1,
    'version': webuiSdkVersion,
    'target': platform.target,
    'os': platform.os,
    'arch': platform.arch,
    'libc': platform.libc,
    'files': filesMap,
  };

  await File(p.join(sdkDir.path, 'sdk.json'))
      .writeAsString(const JsonEncoder.withIndent('  ').convert(metadata));
  return Uint8List.fromList(dylibBytes);
}
