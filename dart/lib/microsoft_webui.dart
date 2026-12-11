// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/// Official server-side Dart FFI binding for Microsoft WebUI compiled HTML,
/// CSS, and progressive `<boundary>` streaming templates.
library;

export 'src/ffi/error.dart' show WebUIException;
export 'src/renderer.dart' show HydrationPlugin, WebUIRenderer;
export 'src/state.dart' show RenderOptions, RenderState, WebUIDocumentInjection;
export 'src/streaming.dart'
    show
        BoundaryDescriptor,
        BoundaryKey,
        BoundaryMode,
        BoundaryResolver,
        NoBoundaryKey,
        NumberBoundaryKey,
        StringBoundaryKey,
        WebUIStreamingSession,
        WebUIStreamingStep;
export 'src/version.dart' show webuiSdkVersion;
