// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:code_assets/code_assets.dart';
import 'package:crypto/crypto.dart';
import 'package:hooks/hooks.dart';
import 'package:microsoft_webui/src/version.dart';
import 'package:path/path.dart' as p;

const int _maxSdkMetadataBytes = 65536;
const int _hashChunkBytes = 16 * 1024;

// Logical asset suffix within `package:microsoft_webui`. Combined with
// `input.packageName`, Dart forms the full asset ID
// `package:microsoft_webui/src/third_party/webui_ffi.g.dart`, matching the
// `@DefaultAsset(...)` annotation emitted in `webui_ffi.g.dart`.
const String _codeAssetName = 'src/third_party/webui_ffi.g.dart';

/// Platform identity expected in `sdk.json` for a target [CodeConfig].
final class WebUITargetPlatform {
  /// Creates target platform metadata matching upstream `sdk.json` fields.
  const WebUITargetPlatform({
    required this.os,
    required this.arch,
    required this.target,
    required this.libc,
    required this.dylibName,
  });

  /// Upstream `sdk.json` `"os"` identifier (`"linux"`, `"darwin"`, `"win32"`).
  final String os;

  /// Upstream `sdk.json` `"arch"` identifier (`"x64"` or `"arm64"`).
  final String arch;

  /// Rust target triple expected in `sdk.json` `"target"`.
  final String target;

  /// Expected `"libc"` value (`"gnu"` on Linux; `null` on macOS and Windows).
  final String? libc;

  /// Platform shared-library filename (for example `libwebui_ffi.so`).
  final String dylibName;
}

/// Resolves the upstream [WebUITargetPlatform] for [targetOS] and [targetArch].
///
/// Throws a [BuildError] if the OS or CPU architecture is unsupported.
WebUITargetPlatform resolveTargetPlatform(
  OS targetOS,
  Architecture targetArch,
) {
  final dylibName = targetOS.dylibFileName('webui_ffi');
  return switch ((targetOS, targetArch)) {
    (OS.linux, Architecture.x64) => WebUITargetPlatform(
      os: 'linux',
      arch: 'x64',
      target: 'x86_64-unknown-linux-gnu',
      libc: 'gnu',
      dylibName: dylibName,
    ),
    (OS.linux, Architecture.arm64) => WebUITargetPlatform(
      os: 'linux',
      arch: 'arm64',
      target: 'aarch64-unknown-linux-gnu',
      libc: 'gnu',
      dylibName: dylibName,
    ),
    (OS.macOS, Architecture.arm64) => WebUITargetPlatform(
      os: 'darwin',
      arch: 'arm64',
      target: 'aarch64-apple-darwin',
      libc: null,
      dylibName: dylibName,
    ),
    (OS.macOS, Architecture.x64) => WebUITargetPlatform(
      os: 'darwin',
      arch: 'x64',
      target: 'x86_64-apple-darwin',
      libc: null,
      dylibName: dylibName,
    ),
    (OS.windows, Architecture.x64) => WebUITargetPlatform(
      os: 'win32',
      arch: 'x64',
      target: 'x86_64-pc-windows-msvc',
      libc: null,
      dylibName: dylibName,
    ),
    (OS.windows, Architecture.arm64) => WebUITargetPlatform(
      os: 'win32',
      arch: 'arm64',
      target: 'aarch64-pc-windows-msvc',
      libc: null,
      dylibName: dylibName,
    ),
    _ => throw BuildError(
      message:
          'Unsupported target platform '
          '${targetOS.name}/${targetArch.name}. '
          'package:microsoft_webui supports Linux glibc (x64, arm64), '
          'macOS (arm64, x64), and Windows MSVC (x64, arm64).',
    ),
  };
}

/// Derives the consumer workspace root from [outputDirectoryShared], falling
/// back to [packageRoot] when `.dart_tool/hooks_runner` is absent.
///
/// When an external application depends on `microsoft_webui` via Pub `git:` (or
/// `~/.pub-cache`), [packageRoot] points inside the global Pub cache rather
/// than the application's project directory. However, Dart's `hooks_runner`
/// always places [outputDirectoryShared] inside the consuming workspace at
/// `<workspace_root>/.dart_tool/hooks_runner/microsoft_webui/<hash>/`, allowing
/// Tier 3 lookup to locate `<workspace_root>/.webui/sdk` reliably.
String deriveWorkspaceRoot({
  required Uri outputDirectoryShared,
  required Uri packageRoot,
}) {
  final sharedPath = p.normalize(p.fromUri(outputDirectoryShared));
  final segments = p.split(sharedPath);
  for (var i = segments.length - 2; i >= 1; i--) {
    if (segments[i] == '.dart_tool' && segments[i + 1] == 'hooks_runner') {
      return p.normalize(p.joinAll(segments.sublist(0, i)));
    }
  }
  return p.normalize(p.fromUri(packageRoot));
}

/// Executes the offline `package:microsoft_webui` Native Assets build hook.
///
/// Writes a single diagnostic summary line to [out] (defaulting to [stdout])
/// on success, or throws a [BuildError] on invalid configuration, platform
/// mismatch, missing SDK files, or SHA-256 verification failure.
Future<void> runWebUIBuildHook(
  BuildInput input,
  BuildOutputBuilder output, {
  StringSink? out,
  bool Function()? isLinuxMuslHost,
}) async {
  // Some build phases (for example asset-independent kernel steps or non-FFI
  // targets) invoke build hooks with `buildCodeAssets == false`. Accessing
  // `input.config.code` when disabled throws in `package:code_assets`.
  if (!input.config.buildCodeAssets) {
    return;
  }

  final codeConfig = input.config.code;
  if (codeConfig.linkModePreference == LinkModePreference.static) {
    throw BuildError(
      message:
          'LinkModePreference.static is not supported by '
          'package:microsoft_webui because libwebui_ffi is distributed only '
          'as a precompiled shared library.',
    );
  }

  final platform = resolveTargetPlatform(
    codeConfig.targetOS,
    codeConfig.targetArchitecture,
  );

  final libPath = _resolveUserDefinePath(input, 'lib_path');
  final sdkDir = _resolveUserDefinePath(input, 'sdk_dir');
  if (libPath != null && sdkDir != null) {
    throw BuildError(
      message:
          'hooks.user_defines.microsoft_webui cannot specify both '
          '"lib_path" and "sdk_dir" simultaneously.',
    );
  }

  final checkMusl =
      isLinuxMuslHost ??
      (Platform.isLinux ? _defaultIsLinuxMuslHost : () => false);
  if (codeConfig.targetOS == OS.linux && checkMusl()) {
    throw BuildError(
      message:
          'Linux musl hosts (such as Alpine Linux) are not supported by '
          'package:microsoft_webui. Upstream libwebui_ffi targets Linux glibc '
          '(${platform.target}).',
    );
  }

  final _ResolvedNativeLibrary resolved;
  if (libPath != null) {
    resolved = _resolveExplicitLibPath(libPath);
  } else if (sdkDir != null) {
    resolved = _resolveSdkDirectory(
      sdkDirPath: sdkDir,
      tier: 'sdk_dir',
      platform: platform,
    );
  } else {
    final workspaceRoot = deriveWorkspaceRoot(
      outputDirectoryShared: input.outputDirectoryShared,
      packageRoot: input.packageRoot,
    );
    final defaultSdkDir = p.join(workspaceRoot, '.webui', 'sdk');
    if (!Directory(defaultSdkDir).existsSync()) {
      throw BuildError(
        message: _formatMissingSdkMessage(
          inspectedPath: defaultSdkDir,
          platform: platform,
        ),
      );
    }
    resolved = _resolveSdkDirectory(
      sdkDirPath: defaultSdkDir,
      tier: 'workspace_sdk',
      platform: platform,
    );
  }

  final stagedPath = p.join(
    p.fromUri(input.outputDirectory),
    platform.dylibName,
  );
  await _stageSharedLibrary(
    sourcePath: resolved.dylibPath,
    stagedPath: stagedPath,
    expectedSha256Hex: resolved.sha256Hex,
  );

  // `DynamicLoadingBundled()` instructs Dart to bundle the staged shared
  // library alongside AOT outputs (`dart build cli` -> `bundle/lib/`) and wire
  // its runtime loader path automatically for `@Native` symbol resolution.
  output.assets.code.add(
    CodeAsset(
      package: input.packageName,
      name: _codeAssetName,
      linkMode: DynamicLoadingBundled(),
      file: p.toUri(stagedPath),
    ),
  );
  // Registering file and directory URIs tells `hooks_runner` when to re-run
  // this hook on incremental builds (for example if `.webui/sdk` is replaced).
  output.dependencies.addAll(resolved.dependencies);

  (out ?? stdout).writeln(
    'microsoft_webui: '
    'tier=${resolved.tier} '
    'version=${resolved.version} '
    'target=${platform.target} '
    'dylib=${resolved.dylibPath} '
    'sha256=${resolved.sha256Hex}',
  );
}

final class _ResolvedNativeLibrary {
  const _ResolvedNativeLibrary({
    required this.tier,
    required this.version,
    required this.dylibPath,
    required this.sha256Hex,
    required this.dependencies,
  });

  final String tier;
  final String version;
  final String dylibPath;
  final String sha256Hex;
  final List<Uri> dependencies;
}

// Reads and resolves `hooks.user_defines.microsoft_webui.<key>` from the
// consumer's root `pubspec.yaml`.
//
// We intentionally read `input.userDefines[key]` directly instead of calling
// `input.userDefines.path(key)` because `hooks` 2.x silently returns `null` for
// non-String YAML scalars and resolves relative paths via RFC 3986
// `Uri.resolve` (which misinterprets `#` and `%` in directory names).
String? _resolveUserDefinePath(BuildInput input, String key) {
  final raw = input.userDefines[key];
  if (raw == null) {
    return null;
  }
  if (raw is! String) {
    throw BuildError(
      message:
          'hooks.user_defines.microsoft_webui.$key must be a non-empty String, '
          'got ${raw.runtimeType}.',
    );
  }
  if (raw.trim().isEmpty) {
    throw BuildError(
      message:
          'hooks.user_defines.microsoft_webui.$key must not be empty or '
          'whitespace.',
    );
  }
  if (p.isAbsolute(raw)) {
    return p.normalize(raw);
  }
  final baseUri = input.userDefines.baseUri(<Object>[key]) ?? input.packageRoot;
  return p.normalize(p.join(p.fromUri(baseUri), raw));
}

final RegExp _linuxMuslProcMapsPattern = RegExp(
  r'/(?:ld-musl-|libc\.musl-)[^\s/]+\.so(?:\.\d+)*',
);

/// Returns `true` when Linux `/proc/self/maps` text [procMapsContent] contains
/// a mapped musl dynamic loader or C library (`ld-musl-*` or `libc.musl-*`).
///
/// On Alpine Linux, `/lib/ld-musl-<arch>.so.1` is a symlink to
/// `/lib/libc.musl-<arch>.so.1`, and the kernel records the resolved target
/// path in `/proc/self/maps`.
bool isLinuxMuslProcMaps(String procMapsContent) =>
    _linuxMuslProcMapsPattern.hasMatch(procMapsContent);

// Detects Alpine / musl Linux hosts by inspecting the current Dart VM process's
// mapped dynamic loader or libc (`ld-musl-*.so*` / `libc.musl-*.so*`).
// `libwebui_ffi` links against GNU libc symbols and would fail at dlopen time
// with an opaque symbol error if staged onto a musl host.
bool _defaultIsLinuxMuslHost() {
  try {
    final maps = File('/proc/self/maps');
    if (maps.existsSync()) {
      return isLinuxMuslProcMaps(maps.readAsStringSync());
    }
  } on FileSystemException {
    // Fall back to assuming glibc when /proc/self/maps is unreadable.
  }
  return false;
}

_ResolvedNativeLibrary _resolveExplicitLibPath(String libPath) {
  final normalizedLibPath = p.normalize(libPath);
  final entityType = FileSystemEntity.typeSync(normalizedLibPath);
  if (entityType != FileSystemEntityType.file) {
    throw BuildError(
      message:
          'hooks.user_defines.microsoft_webui.lib_path does not point to an '
          'existing shared library file: $normalizedLibPath',
    );
  }
  final String canonicalLibPath;
  try {
    canonicalLibPath = p.normalize(
      File(normalizedLibPath).resolveSymbolicLinksSync(),
    );
  } on FileSystemException catch (error) {
    throw BuildError(
      message:
          'Failed to resolve shared library path $normalizedLibPath: $error',
      wrappedException: error,
    );
  }
  final digestHex = _computeFileSha256Hex(canonicalLibPath);
  final dependencySet = <Uri>{
    p.toUri(normalizedLibPath),
    p.toUri(canonicalLibPath),
  };
  _addSymlinkChainDependencies(
    dependencySet,
    normalizedLibPath,
    isDirectory: false,
  );
  return _ResolvedNativeLibrary(
    tier: 'lib_path',
    version: 'local-lib',
    dylibPath: canonicalLibPath,
    sha256Hex: digestHex,
    dependencies: dependencySet.toList(growable: false),
  );
}

_ResolvedNativeLibrary _resolveSdkDirectory({
  required String sdkDirPath,
  required String tier,
  required WebUITargetPlatform platform,
}) {
  final sdkDir = Directory(sdkDirPath);
  if (!sdkDir.existsSync()) {
    throw BuildError(
      message:
          'Configured WebUI SDK directory does not exist: $sdkDirPath\n\n'
          '${_sdkSetupInstructions(platform)}',
    );
  }

  final String canonicalRoot;
  try {
    canonicalRoot = p.normalize(sdkDir.resolveSymbolicLinksSync());
  } on FileSystemException catch (error) {
    throw BuildError(
      message: 'Failed to resolve WebUI SDK directory $sdkDirPath: $error',
      wrappedException: error,
    );
  }

  final metadataPath = _checkedRegularFileInsideRoot(canonicalRoot, 'sdk.json');
  final metadataBytes = _readBoundedBytes(
    metadataPath,
    maxBytes: _maxSdkMetadataBytes,
  );

  final Object? decoded;
  try {
    decoded = jsonDecode(utf8.decode(metadataBytes));
  } on FormatException catch (error) {
    throw BuildError(
      message: 'Invalid JSON in $metadataPath: ${error.message}',
      wrappedException: error,
    );
  }
  if (decoded is! Map<String, Object?>) {
    throw BuildError(
      message: 'Invalid SDK metadata in $metadataPath: expected a JSON object.',
    );
  }

  final schemaVersion = decoded['schemaVersion'];
  final version = decoded['version'];
  if (schemaVersion is! int ||
      version is! String ||
      schemaVersion != 1 ||
      version != webuiSdkVersion) {
    throw BuildError(
      message:
          'WebUI SDK version mismatch in $metadataPath: expected schema 1 and '
          'version $webuiSdkVersion, received schema $schemaVersion and '
          'version $version.\n\n'
          '${_sdkSetupInstructions(platform)}',
    );
  }

  final target = decoded['target'];
  final os = decoded['os'];
  final arch = decoded['arch'];
  final libc = decoded['libc'];
  if (target is! String ||
      os is! String ||
      arch is! String ||
      (libc != null && libc is! String) ||
      target != platform.target ||
      os != platform.os ||
      arch != platform.arch ||
      libc != platform.libc) {
    throw BuildError(
      message:
          'WebUI SDK target mismatch in $metadataPath: expected platform '
          '${platform.target} (os=${platform.os}, arch=${platform.arch}, '
          'libc=${platform.libc}), received target=$target (os=$os, '
          'arch=$arch, libc=$libc).',
    );
  }

  final filesNode = decoded['files'];
  if (filesNode is! Map<String, Object?>) {
    throw BuildError(
      message: 'SDK metadata in $metadataPath is missing a "files" object.',
    );
  }

  final libraryRelative = 'lib/${platform.dylibName}';
  final expectedInventory = <String>[
    'include/webui_ffi.h',
    libraryRelative,
    'LICENSE',
    if (platform.os == 'win32') 'lib/webui_ffi.dll.lib',
  ];
  if (filesNode.length != expectedInventory.length) {
    throw BuildError(
      message:
          'SDK metadata in $metadataPath has an invalid file inventory '
          '(expected ${expectedInventory.length} entries, found '
          '${filesNode.length}).',
    );
  }

  final verifiedPaths = <String>[];
  String? dylibPath;
  String? dylibSha256;

  for (final relative in expectedInventory) {
    if (!filesNode.containsKey(relative)) {
      throw BuildError(
        message: 'SDK metadata in $metadataPath is missing hash for $relative.',
      );
    }
    final expectedHash = filesNode[relative];
    if (expectedHash is! String || !_isLowercaseSha256Hex(expectedHash)) {
      throw BuildError(
        message:
            'SDK metadata in $metadataPath has an invalid SHA-256 for '
            '$relative.',
      );
    }

    final filePath = _checkedRegularFileInsideRoot(canonicalRoot, relative);
    final actualHash = _computeFileSha256Hex(filePath);
    if (actualHash != expectedHash) {
      throw BuildError(
        message:
            'SDK integrity check failed for $filePath: expected SHA-256 '
            '$expectedHash, computed $actualHash.',
      );
    }

    verifiedPaths.add(filePath);
    if (relative == libraryRelative) {
      dylibPath = filePath;
      dylibSha256 = actualHash;
    }
  }

  final canonicalInventoryFiles = <String>[
    for (final filePath in verifiedPaths)
      p.normalize(File(filePath).resolveSymbolicLinksSync()),
  ];
  final normalizedSdkDir = p.normalize(sdkDirPath);
  final dependencySet = <Uri>{
    Uri.directory(normalizedSdkDir, windows: Platform.isWindows),
    Uri.directory(p.join(normalizedSdkDir, 'lib'), windows: Platform.isWindows),
    Uri.directory(
      p.join(normalizedSdkDir, 'include'),
      windows: Platform.isWindows,
    ),
    p.toUri(p.join(normalizedSdkDir, 'sdk.json')),
    for (final relative in expectedInventory)
      p.toUri(
        p.joinAll(<String>[normalizedSdkDir, ...p.posix.split(relative)]),
      ),
    Uri.directory(canonicalRoot, windows: Platform.isWindows),
    Uri.directory(p.join(canonicalRoot, 'lib'), windows: Platform.isWindows),
    Uri.directory(
      p.join(canonicalRoot, 'include'),
      windows: Platform.isWindows,
    ),
    p.toUri(metadataPath),
    for (final filePath in verifiedPaths) p.toUri(filePath),
    for (final canonicalFile in canonicalInventoryFiles) ...<Uri>{
      p.toUri(canonicalFile),
      Uri.directory(p.dirname(canonicalFile), windows: Platform.isWindows),
    },
  };
  _addSymlinkChainDependencies(
    dependencySet,
    normalizedSdkDir,
    isDirectory: true,
  );
  _addSymlinkChainDependencies(
    dependencySet,
    p.join(canonicalRoot, 'lib'),
    isDirectory: true,
  );
  _addSymlinkChainDependencies(
    dependencySet,
    p.join(canonicalRoot, 'include'),
    isDirectory: true,
  );

  return _ResolvedNativeLibrary(
    tier: tier,
    version: version,
    dylibPath: dylibPath!,
    sha256Hex: dylibSha256!,
    dependencies: dependencySet.toList(growable: false),
  );
}

// Tracks every symlink along `logicalPath` (including multi-hop intermediate
// symlinks) together with its containing parent directory (excluding filesystem
// roots such as `/` so macOS `/var` -> `/private/var` never registers `/` as a
// build dependency). Retargeting an SDK, intermediate version-manager symlink,
// or library symlink modifies the parent directory and logical paths even when
// the new target directory pre-existed with older file timestamps.
void _addSymlinkChainDependencies(
  Set<Uri> dependencies,
  String logicalPath, {
  required bool isDirectory,
}) {
  final normalizedStart = p.normalize(logicalPath);
  final visited = <String>{normalizedStart};
  final queue = <({String path, bool isDirectoryLeaf})>[
    (path: normalizedStart, isDirectoryLeaf: isDirectory),
  ];

  while (queue.isNotEmpty) {
    final item = queue.removeLast();
    var current = item.path;
    var isLeaf = true;
    while (true) {
      final parent = p.dirname(current);
      if (parent == current) {
        break;
      }
      final entityType = FileSystemEntity.typeSync(current, followLinks: false);
      if (entityType == FileSystemEntityType.link) {
        dependencies.add(p.toUri(current));
        if (isLeaf && item.isDirectoryLeaf) {
          dependencies.add(Uri.directory(current, windows: Platform.isWindows));
        }
        if (p.dirname(parent) != parent) {
          dependencies.add(Uri.directory(parent, windows: Platform.isWindows));
        }
        try {
          final rawTarget = Link(current).targetSync();
          final resolvedTarget = p.normalize(
            p.isAbsolute(rawTarget) ? rawTarget : p.join(parent, rawTarget),
          );
          if (visited.add(resolvedTarget)) {
            queue.add((
              path: resolvedTarget,
              isDirectoryLeaf: isLeaf && item.isDirectoryLeaf,
            ));
          }
        } on FileSystemException {
          // Best-effort if the symlink disappears concurrently.
        }
      }
      current = parent;
      isLeaf = false;
    }
  }
}

// Mirrors `crates/webui-cli/src/commands/sdk/validation.rs` (`checked_file`):
// The SDK root directory is canonicalized once before calling this helper (so
// workspaces under OS symlinks such as macOS `/var` -> `/private/var` work
// normally). Contained inner directory symlinks inside `canonicalRoot` are
// permitted as long as `sdk.json` and every leaf inventory entry is a regular
// file (`followLinks: false` / `lstat`) whose canonicalized path remains
// strictly within `canonicalRoot`.
String _checkedRegularFileInsideRoot(String canonicalRoot, String relative) {
  if (relative.isEmpty ||
      relative.contains(r'\') ||
      p.posix.isAbsolute(relative)) {
    throw BuildError(
      message: 'SDK inventory path must be a relative POSIX path: $relative',
    );
  }
  final segments = p.posix.split(relative);
  if (segments.isEmpty ||
      segments.any((s) => s.isEmpty || s == '.' || s == '..')) {
    throw BuildError(
      message: 'SDK inventory entry escapes the SDK directory: $relative',
    );
  }

  final targetPath = p.joinAll(<String>[canonicalRoot, ...segments]);
  final entityType = FileSystemEntity.typeSync(targetPath, followLinks: false);
  if (entityType == FileSystemEntityType.notFound) {
    throw BuildError(message: 'Missing required WebUI SDK file: $targetPath');
  }
  if (entityType != FileSystemEntityType.file) {
    throw BuildError(
      message:
          'SDK inventory entries must be regular files, not symlinks: '
          '$targetPath',
    );
  }

  final String canonicalTarget;
  try {
    canonicalTarget = p.normalize(File(targetPath).resolveSymbolicLinksSync());
  } on FileSystemException catch (error) {
    throw BuildError(
      message: 'Failed to resolve WebUI SDK file $targetPath: $error',
      wrappedException: error,
    );
  }

  if (!p.isWithin(canonicalRoot, canonicalTarget)) {
    throw BuildError(
      message: 'SDK inventory entry escapes the SDK directory: $targetPath',
    );
  }

  return targetPath;
}

Uint8List _readBoundedBytes(String filePath, {required int maxBytes}) {
  final raf = File(filePath).openSync();
  try {
    final chunk = raf.readSync(maxBytes + 1);
    if (chunk.length > maxBytes) {
      throw BuildError(message: 'SDK metadata exceeds 64 KiB: $filePath');
    }
    return chunk;
  } on FileSystemException catch (error) {
    throw BuildError(
      message: 'Failed to read $filePath: $error',
      wrappedException: error,
    );
  } finally {
    raf.closeSync();
  }
}

bool _isLowercaseSha256Hex(String value) {
  if (value.length != 64) {
    return false;
  }
  for (var i = 0; i < value.length; i++) {
    final codeUnit = value.codeUnitAt(i);
    final isDigit = codeUnit >= 0x30 && codeUnit <= 0x39;
    final isLowerHex = codeUnit >= 0x61 && codeUnit <= 0x66;
    if (!isDigit && !isLowerHex) {
      return false;
    }
  }
  return true;
}

// Streams `filePath` in 16 KiB chunks into `package:crypto`'s SHA-256
// converter so multi-megabyte shared libraries are hashed in constant memory.
// `_SingleDigestSink` avoids importing transitive `package:convert` (`AccumulatorSink`).
String _computeFileSha256Hex(String filePath) {
  final digestSink = _SingleDigestSink();
  final byteSink = sha256.startChunkedConversion(digestSink);
  final buffer = Uint8List(_hashChunkBytes);
  final raf = File(filePath).openSync();
  try {
    while (true) {
      final bytesRead = raf.readIntoSync(buffer);
      if (bytesRead == 0) {
        break;
      }
      byteSink.addSlice(buffer, 0, bytesRead, false);
    }
    byteSink.close();
    return digestSink.digest.toString();
  } on FileSystemException catch (error) {
    throw BuildError(
      message: 'Failed to hash $filePath: $error',
      wrappedException: error,
    );
  } finally {
    raf.closeSync();
  }
}

final class _SingleDigestSink implements Sink<Digest> {
  Digest? _digest;

  Digest get digest => _digest!;

  @override
  void add(Digest data) {
    _digest = data;
  }

  @override
  void close() {}
}

Future<void> _stageSharedLibrary({
  required String sourcePath,
  required String stagedPath,
  required String expectedSha256Hex,
}) async {
  final stagedFile = File(stagedPath);
  await stagedFile.parent.create(recursive: true);

  // Remove any previously staged dylib first instead of overwriting in-place:
  // extracted SDK tarballs often carry `0444` read-only permissions (or the
  // Windows read-only file attribute), which causes in-place overwrite to fail.
  final existingType = FileSystemEntity.typeSync(
    stagedPath,
    followLinks: false,
  );
  if (existingType != FileSystemEntityType.notFound) {
    try {
      await stagedFile.delete();
    } on FileSystemException {
      if (Platform.isWindows) {
        final attrib = await Process.run('attrib', <String>['-R', stagedPath]);
        if (attrib.exitCode != 0) {
          final details = '${attrib.stderr}${attrib.stdout}'.trim();
          throw BuildError(
            message:
                'Failed to clear read-only attribute on previously staged '
                'library $stagedPath (attrib exited with ${attrib.exitCode}): '
                '$details',
          );
        }
      }
      await stagedFile.delete();
    }
  }

  // Copy raw bytes verbatim via File.copy so embedded macOS Mach-O code
  // signatures remain intact, then re-verify the staged artifact's SHA-256 so
  // concurrent modifications to `sourcePath` cannot stage an unverified binary.
  await File(sourcePath).copy(stagedPath);
  final stagedSha256 = _computeFileSha256Hex(stagedPath);
  if (stagedSha256 != expectedSha256Hex) {
    throw BuildError(
      message:
          'Staged library integrity check failed for $stagedPath (copied from '
          '$sourcePath): expected SHA-256 $expectedSha256Hex, computed '
          '$stagedSha256.',
    );
  }
}

String _formatMissingSdkMessage({
  required String inspectedPath,
  required WebUITargetPlatform platform,
}) {
  return 'Could not locate an offline Microsoft WebUI native SDK.\n'
      'Inspected paths:\n'
      '  - $inspectedPath\n\n'
      'Note: Dart runs hook/build.dart in a semi-hermetic environment that '
      'strips WEBUI_SDK_DIR, WEBUI_LIB_PATH, and `webui sdk exec` variables.\n\n'
      '${_sdkSetupInstructions(platform)}';
}

String _sdkSetupInstructions(WebUITargetPlatform platform) {
  final archiveName =
      'webui-sdk-$webuiSdkVersion-${platform.os}-${platform.arch}.tar.gz';
  return 'To configure the native SDK offline:\n'
      '  1. Extract the matching release archive into .webui/sdk (use -m to '
      'refresh file timestamps):\n'
      '       mkdir -p .webui/sdk && tar -xzmf $archiveName -C .webui/sdk\n'
      '  2. Or configure an explicit path in your root pubspec.yaml:\n'
      '       hooks:\n'
      '         user_defines:\n'
      '           microsoft_webui:\n'
      '             sdk_dir: path/to/webui-sdk\n'
      '             # Or for local Rust workspace builds:\n'
      '             # lib_path: target/release/${platform.dylibName}';
}
