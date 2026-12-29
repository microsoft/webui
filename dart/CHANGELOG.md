# Changelog

## 3.7.0

- Synchronized with Microsoft WebUI release [v3.7.0](https://github.com/microsoft/webui/releases/tag/v3.7.0).

## 3.6.2

- Synchronized with Microsoft WebUI release [v3.6.2](https://github.com/microsoft/webui/releases/tag/v3.6.2).

## 3.6.1

- Synchronized with Microsoft WebUI release [v3.6.1](https://github.com/microsoft/webui/releases/tag/v3.6.1).

## 3.6.0

- Add native Dart 3.14+ FFI server-side rendering binding (`WebUIRenderer`, `RenderState`, `RenderOptions`) for compiled WebUI `protocol.bin` bundles.
- Support buffered HTML rendering (`renderBytes`, `renderHtml`), partial route navigation payloads (`renderPartialBytes`), on-demand component template payloads (`renderComponentTemplatesBytes`), and CSS custom-property token discovery (`readTokens`).
- Support progressive `<boundary>` streaming via both `Stream<Uint8List>` (`streamBytes`) and pull-based `WebUIStreamingSession` (`openStream`, including in-order and out-of-order `<boundary defer>` Declarative Partial Updates).
- Add offline Native Assets build hook (`hook/build.dart`) verifying standalone `webui-sdk` release archives against `sdk.json` SHA-256 digests.
