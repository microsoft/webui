# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

"""Integration tests for the loaded-protocol WebUI C ABI."""

import ctypes
import json
import os
import platform
import subprocess
import tempfile
import unittest
from ctypes import (
    POINTER,
    Structure,
    c_bool,
    c_char_p,
    c_double,
    c_size_t,
    c_ubyte,
    c_uint32,
    c_void_p,
)
from typing import Optional


class WebUIRenderOptions(Structure):
    _fields_ = [
        ("entry_id", c_char_p),
        ("request_path", c_char_p),
        ("nonce", c_char_p),
    ]


class WebUIStreamingStepView(Structure):
    _fields_ = [
        ("bytes", c_void_p),
        ("bytes_len", c_size_t),
        ("boundary_owner", c_void_p),
        ("boundary_owner_len", c_size_t),
        ("boundary_name", c_void_p),
        ("boundary_name_len", c_size_t),
        ("boundary_key_string", c_void_p),
        ("boundary_key_string_len", c_size_t),
        ("boundary_key_number", c_double),
        ("boundary_instance_id", c_uint32),
        ("boundary_declaration_id", c_uint32),
        ("boundary_key_type", c_uint32),
        ("done", c_bool),
        ("has_boundary", c_bool),
        ("boundary_deferrable", c_bool),
    ]


def _load_library():
    system = platform.system()
    if system == "Darwin":
        lib_name = "libwebui_ffi.dylib"
    elif system == "Windows":
        lib_name = "webui_ffi.dll"
    else:
        lib_name = "libwebui_ffi.so"

    script_dir = os.path.dirname(os.path.abspath(__file__))
    repo_root = os.path.abspath(os.path.join(script_dir, "..", "..", "..", ".."))
    for profile in ("debug", "release"):
        path = os.path.join(repo_root, "target", profile, lib_name)
        if os.path.exists(path):
            return ctypes.cdll.LoadLibrary(path)
    return ctypes.cdll.LoadLibrary(lib_name)


lib = _load_library()

lib.webui_handler_create.argtypes = []
lib.webui_handler_create.restype = c_void_p
lib.webui_handler_create_with_plugin.argtypes = [c_char_p]
lib.webui_handler_create_with_plugin.restype = c_void_p
lib.webui_handler_destroy.argtypes = [c_void_p]
lib.webui_handler_destroy.restype = None
lib.webui_protocol_create.argtypes = [POINTER(c_ubyte), c_size_t]
lib.webui_protocol_create.restype = c_void_p
lib.webui_protocol_destroy.argtypes = [c_void_p]
lib.webui_protocol_destroy.restype = None
lib.webui_handler_render.argtypes = [
    c_void_p,
    c_void_p,
    c_char_p,
    c_char_p,
    c_char_p,
]
lib.webui_handler_render.restype = c_void_p
lib.webui_handler_render_with_options.argtypes = [
    c_void_p,
    c_void_p,
    c_char_p,
    POINTER(WebUIRenderOptions),
]
lib.webui_handler_render_with_options.restype = c_void_p
lib.webui_render_bytes.argtypes = [c_void_p, POINTER(c_size_t)]
lib.webui_render_bytes.restype = POINTER(c_ubyte)
lib.webui_render_free.argtypes = [c_void_p]
lib.webui_render_free.restype = None
lib.webui_protocol_render_partial.argtypes = [
    c_void_p,
    c_char_p,
    c_char_p,
    c_char_p,
    c_char_p,
]
lib.webui_protocol_render_partial.restype = c_void_p
lib.webui_protocol_tokens.argtypes = [c_void_p]
lib.webui_protocol_tokens.restype = c_void_p
lib.webui_streaming_session_create.argtypes = [c_void_p, c_void_p, c_char_p, c_char_p]
lib.webui_streaming_session_create.restype = c_void_p
lib.webui_streaming_session_destroy.argtypes = [c_void_p]
lib.webui_streaming_session_destroy.restype = None
lib.webui_streaming_session_start.argtypes = [
    c_void_p,
    c_char_p,
    POINTER(WebUIStreamingStepView),
]
lib.webui_streaming_session_start.restype = c_bool
lib.webui_streaming_session_resume.argtypes = [
    c_void_p,
    c_uint32,
    c_char_p,
    c_uint32,
    POINTER(WebUIStreamingStepView),
]
lib.webui_streaming_session_resume.restype = c_bool
lib.webui_streaming_session_advance.argtypes = [
    c_void_p,
    POINTER(WebUIStreamingStepView),
]
lib.webui_streaming_session_advance.restype = c_bool
lib.webui_streaming_session_deferred_count.argtypes = [c_void_p]
lib.webui_streaming_session_deferred_count.restype = c_size_t
WEBUI_BOUNDARY_MODE_FINAL = 0
lib.webui_free.argtypes = [c_void_p]
lib.webui_free.restype = None
lib.webui_last_error.argtypes = []
lib.webui_last_error.restype = c_char_p


def get_last_error() -> Optional[str]:
    error = lib.webui_last_error()
    return error.decode("utf-8") if error else None


def fixture_protocol_path() -> str:
    script_dir = os.path.dirname(os.path.abspath(__file__))
    return os.path.abspath(os.path.join(script_dir, "..", "fixtures", "protocol.bin"))


def _find_webui_cli() -> Optional[str]:
    cli_name = "webui.exe" if platform.system() == "Windows" else "webui"
    script_dir = os.path.dirname(os.path.abspath(__file__))
    repo_root = os.path.abspath(os.path.join(script_dir, "..", "..", "..", ".."))
    for profile in ("debug", "release"):
        path = os.path.join(repo_root, "target", profile, cli_name)
        if os.path.exists(path):
            return path
    return None


def load_protocol(path: Optional[str] = None) -> c_void_p:
    with open(path or fixture_protocol_path(), "rb") as protocol_file:
        protocol_bytes = protocol_file.read()
    buffer = (c_ubyte * len(protocol_bytes)).from_buffer_copy(protocol_bytes)
    protocol = lib.webui_protocol_create(buffer, len(protocol_bytes))
    if not protocol:
        raise RuntimeError(get_last_error() or "failed to load protocol")
    return protocol


def render(handler: c_void_p, protocol: c_void_p, state_json: str) -> str:
    pointer = lib.webui_handler_render(
        handler,
        protocol,
        state_json.encode("utf-8"),
        b"index.html",
        b"/",
    )
    if not pointer:
        raise RuntimeError(get_last_error() or "render failed")
    try:
        length = c_size_t()
        data = lib.webui_render_bytes(pointer, ctypes.byref(length))
        if not data:
            raise RuntimeError(get_last_error() or "failed to read render result")
        return ctypes.string_at(data, length.value).decode("utf-8")
    finally:
        lib.webui_render_free(pointer)


class TestLoadedProtocol(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.handler = lib.webui_handler_create()
        cls.protocol = load_protocol()

    @classmethod
    def tearDownClass(cls):
        lib.webui_protocol_destroy(cls.protocol)
        lib.webui_handler_destroy(cls.handler)

    def test_signal_substitution(self):
        self.assertEqual(
            render(self.handler, self.protocol, '{"name":"WebUI"}'),
            "<p>Hello, WebUI!</p>",
        )

    def test_reuses_loaded_protocol(self):
        self.assertIn("First", render(self.handler, self.protocol, '{"name":"First"}'))
        self.assertIn("Second", render(self.handler, self.protocol, '{"name":"Second"}'))

    def test_preserves_nul_utf8_and_changing_output_sizes(self):
        for name in ("é" * 65536, "before\0after", "", "é" * 65536):
            with self.subTest(length=len(name)):
                self.assertEqual(
                    render(self.handler, self.protocol, json.dumps({"name": name})),
                    f"<p>Hello, {name}!</p>",
                )

    def test_result_outlives_handler_and_protocol(self):
        handler = lib.webui_handler_create()
        protocol = load_protocol()
        pointer = lib.webui_handler_render(
            handler, protocol, b'{"name":"independent"}', b"index.html", b"/"
        )
        lib.webui_protocol_destroy(protocol)
        lib.webui_handler_destroy(handler)
        self.assertTrue(pointer)
        try:
            length = c_size_t()
            data = lib.webui_render_bytes(pointer, ctypes.byref(length))
            self.assertTrue(data)
            self.assertEqual(
                ctypes.string_at(data, length.value), b"<p>Hello, independent!</p>"
            )
        finally:
            lib.webui_render_free(pointer)

    def test_invalid_json_sets_error(self):
        pointer = lib.webui_handler_render(
            self.handler,
            self.protocol,
            b"NOT JSON",
            b"index.html",
            b"/",
        )
        self.assertFalse(pointer)
        self.assertIn("JSON", get_last_error() or "")

    def test_success_clears_previous_error(self):
        lib.webui_handler_render(
            self.handler,
            self.protocol,
            b"NOT JSON",
            b"index.html",
            b"/",
        )
        self.assertIsNotNone(get_last_error())
        render(self.handler, self.protocol, '{"name":"WebUI"}')
        self.assertIsNone(get_last_error())

    def test_null_protocol_sets_error(self):
        pointer = lib.webui_handler_render(
            self.handler,
            None,
            b"{}",
            b"index.html",
            b"/",
        )
        self.assertFalse(pointer)
        self.assertIsNotNone(get_last_error())

    def test_render_with_options_and_plugin(self):
        handler = lib.webui_handler_create_with_plugin(b"webui")
        self.assertTrue(handler)
        try:
            options = WebUIRenderOptions(b"index.html", b"/", b"req-nonce-123")
            pointer = lib.webui_handler_render_with_options(
                handler,
                self.protocol,
                b'{"name":"Options"}',
                ctypes.byref(options),
            )
            self.assertTrue(pointer, get_last_error())
            try:
                length = c_size_t()
                data = lib.webui_render_bytes(pointer, ctypes.byref(length))
                self.assertTrue(data)
                html = ctypes.string_at(data, length.value).decode("utf-8")
                self.assertIn("Hello, Options!", html)
            finally:
                lib.webui_render_free(pointer)
        finally:
            lib.webui_handler_destroy(handler)

    def test_partial_and_tokens(self):
        partial_ptr = lib.webui_protocol_render_partial(
            self.protocol,
            b'{"name":"Partial"}',
            b"index.html",
            b"/",
            b"",
        )
        self.assertTrue(partial_ptr, get_last_error())
        try:
            payload = json.loads(ctypes.string_at(partial_ptr).decode("utf-8"))
            self.assertIsInstance(payload, dict)
            self.assertEqual(payload.get("path"), "/")
        finally:
            lib.webui_free(partial_ptr)

        tokens_ptr = lib.webui_protocol_tokens(self.protocol)
        self.assertTrue(tokens_ptr, get_last_error())
        try:
            self.assertEqual(ctypes.string_at(tokens_ptr).decode("utf-8"), "")
        finally:
            lib.webui_free(tokens_ptr)

    def test_streaming_session_rejects_fragment_protocol(self):
        session = lib.webui_streaming_session_create(
            self.handler, self.protocol, b"index.html", b"/"
        )
        self.assertTrue(session, get_last_error())
        try:
            self.assertEqual(lib.webui_streaming_session_deferred_count(session), 0)
            step = WebUIStreamingStepView()
            ok = lib.webui_streaming_session_start(
                session, b'{"name":"Stream"}', ctypes.byref(step)
            )
            self.assertFalse(ok)
            self.assertIn("head_start", get_last_error() or "")
        finally:
            lib.webui_streaming_session_destroy(session)

    def test_streaming_session_hybrid_dpu_roundtrip(self):
        cli = _find_webui_cli()
        if not cli:
            self.skipTest("webui CLI binary not found under target/")

        with tempfile.TemporaryDirectory() as tmp:
            app_dir = os.path.join(tmp, "app")
            os.makedirs(app_dir)
            with open(os.path.join(app_dir, "index.html"), "w", encoding="utf-8") as f:
                f.write(
                    "<!doctype html><html><head><title>Stream</title></head><body>"
                    '<boundary name="feed" defer><fallback><p>Loading</p></fallback>'
                    "<p>Hello, {{name}}!</p></boundary>"
                    "</body></html>"
                )
            out_path = os.path.join(tmp, "protocol.bin")
            subprocess.run(
                [cli, "build", app_dir, "--out", out_path, "--plugin", "webui"],
                check=True,
                capture_output=True,
            )

            handler = lib.webui_handler_create_with_plugin(b"webui")
            protocol = load_protocol(out_path)
            session = None
            try:
                session = lib.webui_streaming_session_create(
                    handler, protocol, b"index.html", b"/"
                )
                self.assertTrue(session, get_last_error())

                chunks = []
                step = WebUIStreamingStepView()
                self.assertTrue(
                    lib.webui_streaming_session_start(
                        session, b"{}", ctypes.byref(step)
                    ),
                    get_last_error(),
                )
                self.assertFalse(step.done)
                self.assertTrue(step.has_boundary)
                self.assertTrue(step.boundary_deferrable)
                self.assertEqual(
                    ctypes.string_at(step.boundary_name, step.boundary_name_len),
                    b"feed",
                )
                instance_id = step.boundary_instance_id
                if step.bytes and step.bytes_len:
                    chunks.append(ctypes.string_at(step.bytes, step.bytes_len))

                # Defer out-of-order via advance().
                self.assertTrue(
                    lib.webui_streaming_session_advance(session, ctypes.byref(step)),
                    get_last_error(),
                )
                self.assertFalse(step.done)
                self.assertEqual(lib.webui_streaming_session_deferred_count(session), 1)
                if step.bytes and step.bytes_len:
                    chunks.append(ctypes.string_at(step.bytes, step.bytes_len))

                # Resolve the deferred boundary via resume().
                self.assertTrue(
                    lib.webui_streaming_session_resume(
                        session,
                        instance_id,
                        b'{"name":"WebUI"}',
                        WEBUI_BOUNDARY_MODE_FINAL,
                        ctypes.byref(step),
                    ),
                    get_last_error(),
                )
                self.assertEqual(lib.webui_streaming_session_deferred_count(session), 0)
                if step.bytes and step.bytes_len:
                    chunks.append(ctypes.string_at(step.bytes, step.bytes_len))

                # Finish with terminal advance().
                self.assertTrue(
                    lib.webui_streaming_session_advance(session, ctypes.byref(step)),
                    get_last_error(),
                )
                self.assertTrue(step.done)
                if step.bytes and step.bytes_len:
                    chunks.append(ctypes.string_at(step.bytes, step.bytes_len))

                html = b"".join(chunks).decode("utf-8")
                self.assertIn("Loading", html)
                self.assertIn("<template for=", html)
                self.assertIn("Hello, WebUI!", html)
            finally:
                if session:
                    lib.webui_streaming_session_destroy(session)
                lib.webui_protocol_destroy(protocol)
                lib.webui_handler_destroy(handler)


class TestLifecycle(unittest.TestCase):
    def test_only_canonical_full_render_symbol_is_exported(self):
        for symbol in (
            "webui_handler_render_result",
            "webui_render_result_bytes",
            "webui_render_result_destroy",
        ):
            with self.subTest(symbol=symbol), self.assertRaises(AttributeError):
                getattr(lib, symbol)

    def test_handler_create_and_destroy(self):
        handler = lib.webui_handler_create()
        self.assertTrue(handler)
        lib.webui_handler_destroy(handler)

    def test_null_destroy_and_free_are_safe(self):
        lib.webui_handler_destroy(None)
        lib.webui_protocol_destroy(None)
        lib.webui_render_free(None)
        lib.webui_free(None)


if __name__ == "__main__":
    unittest.main()
