// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import 'package:hooks/hooks.dart';

import 'src/sdk_resolver.dart';

/// Dart Native Assets build hook entrypoint for `package:microsoft_webui`.
///
/// Dart's `hooks_runner` compiles and executes `hook/build.dart` automatically
/// in a semi-hermetic subprocess during `dart run`, `dart test`, and
/// `dart build cli`. All resolution logic lives in `hook/src/sdk_resolver.dart`
/// so unit tests can invoke [runWebUIBuildHook] in-memory and assert
/// [BuildError] diagnostics directly without `build()` calling `exit(1)`.
Future<void> main(List<String> args) async {
  await build(args, (input, output) => runWebUIBuildHook(input, output));
}
