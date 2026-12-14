# microsoft-webui-codegen-js

Ahead-of-time (AOT) JavaScript ESM server-side rendering backend for compiled
WebUI protocols (`protocol.bin`).

Emits self-contained, zero-`eval`, zero-native-addon ES modules (`render`,
`renderToBytes`, `streamResponse`, `renderPartial`, `renderComponentTemplates`,
and `tokens`) directly from the compiled `WebUIProtocol` intermediate
representation for Node.js, Bun, Deno, and edge runtimes.
