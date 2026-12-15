// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

using System;
using System.Reflection;
using System.Runtime.InteropServices;

namespace Microsoft.WebUI;

/// <summary>
/// Internal P/Invoke bindings to the native <c>webui_ffi</c> library.
/// </summary>
internal static class NativeBindings
{
    private const string LibName = "webui_ffi";

    /// <summary>
    /// SafeHandle wrapper for a native <c>webui_handler</c> pointer.
    /// </summary>
    internal sealed class WebUIHandlerSafeHandle : SafeHandle
    {
        internal WebUIHandlerSafeHandle()
            : base(IntPtr.Zero, ownsHandle: true)
        {
        }

        internal WebUIHandlerSafeHandle(IntPtr handle)
            : this()
        {
            SetHandle(handle);
        }

        public override bool IsInvalid => handle == IntPtr.Zero;

        protected override bool ReleaseHandle()
        {
            webui_handler_destroy_raw(handle);
            return true;
        }
    }

    /// <summary>
    /// SafeHandle wrapper for a loaded native WebUI protocol.
    /// </summary>
    internal sealed class WebUIProtocolSafeHandle : SafeHandle
    {
        internal WebUIProtocolSafeHandle()
            : base(IntPtr.Zero, ownsHandle: true)
        {
        }

        internal WebUIProtocolSafeHandle(IntPtr handle)
            : this()
        {
            SetHandle(handle);
        }

        public override bool IsInvalid => handle == IntPtr.Zero;

        protected override bool ReleaseHandle()
        {
            webui_protocol_destroy_raw(handle);
            return true;
        }
    }

    /// <summary>
    /// SafeHandle wrapper for a host-driven native streaming session.
    /// </summary>
    internal sealed class WebUIStreamingSessionSafeHandle : SafeHandle
    {
        internal WebUIStreamingSessionSafeHandle()
            : base(IntPtr.Zero, ownsHandle: true)
        {
        }

        internal WebUIStreamingSessionSafeHandle(IntPtr handle)
            : this()
        {
            SetHandle(handle);
        }

        public override bool IsInvalid => handle == IntPtr.Zero;

        protected override bool ReleaseHandle()
        {
            webui_streaming_session_destroy_raw(handle);
            return true;
        }
    }

    /// <summary>
    /// Blittable layout matching <c>webui_streaming_step_view_t</c> in <c>webui_ffi.h</c>.
    /// Uses <see cref="byte"/> for C99 <c>bool</c> fields so P/Invoke requires zero marshaling.
    /// </summary>
    [StructLayout(LayoutKind.Sequential)]
    internal struct WebuiStreamingStepView
    {
        public IntPtr Bytes;
        public nuint BytesLen;
        public IntPtr BoundaryOwner;
        public nuint BoundaryOwnerLen;
        public IntPtr BoundaryName;
        public nuint BoundaryNameLen;
        public IntPtr BoundaryKeyString;
        public nuint BoundaryKeyStringLen;
        public double BoundaryKeyNumber;
        public uint BoundaryInstanceId;
        public uint BoundaryDeclarationId;
        public uint BoundaryKeyType;
        public byte Done;
        public byte HasBoundary;
        public byte BoundaryDeferrable;
    }

    static NativeBindings()
    {
        NativeLibrary.SetDllImportResolver(
            typeof(NativeBindings).Assembly,
            ResolveNativeLibrary);
    }

    private static IntPtr ResolveNativeLibrary(
        string libraryName,
        Assembly assembly,
        DllImportSearchPath? searchPath)
    {
        if (libraryName != LibName)
        {
            return IntPtr.Zero;
        }

        // Allow overriding the native library path via environment variable.
        string? customPath = Environment.GetEnvironmentVariable("WEBUI_LIB_PATH");
        if (!string.IsNullOrEmpty(customPath) &&
            NativeLibrary.TryLoad(customPath, out IntPtr handle))
        {
            return handle;
        }

        // Fall back to default resolution.
        if (NativeLibrary.TryLoad(LibName, assembly, searchPath, out handle))
        {
            return handle;
        }

        return IntPtr.Zero;
    }

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_handler_create")]
    private static extern IntPtr webui_handler_create_raw();

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_handler_create_with_plugin")]
    private static extern IntPtr webui_handler_create_with_plugin_raw(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string? pluginId);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_handler_destroy")]
    private static extern void webui_handler_destroy_raw(IntPtr handlerPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_protocol_create")]
    private static extern IntPtr webui_protocol_create_raw(
        byte[] protocolData,
        nuint protocolLen);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_protocol_destroy")]
    private static extern void webui_protocol_destroy_raw(IntPtr protocolPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr webui_handler_render(
        WebUIHandlerSafeHandle handlerPtr,
        WebUIProtocolSafeHandle protocolPtr,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string dataJson,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string entryId,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string requestPath);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr webui_render_bytes(IntPtr resultPtr, out nuint outLen);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    private static extern void webui_render_free(IntPtr resultPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr webui_protocol_render_partial(
        WebUIProtocolSafeHandle protocolPtr,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string stateJson,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string entryId,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string requestPath,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string inventoryHex);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr webui_protocol_render_component_templates(
        WebUIProtocolSafeHandle protocolPtr,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string componentTagsJson,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string inventoryHex);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr webui_protocol_tokens(
        WebUIProtocolSafeHandle protocolPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_create")]
    private static extern IntPtr webui_streaming_session_create_raw(
        WebUIHandlerSafeHandle handlerPtr,
        WebUIProtocolSafeHandle protocolPtr,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string entryId,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string requestPath);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_destroy")]
    private static extern void webui_streaming_session_destroy_raw(IntPtr sessionPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_start")]
    [return: MarshalAs(UnmanagedType.U1)]
    private static extern bool webui_streaming_session_start_raw(
        WebUIStreamingSessionSafeHandle sessionPtr,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string stateJson,
        out WebuiStreamingStepView outStep);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_resume")]
    [return: MarshalAs(UnmanagedType.U1)]
    private static extern bool webui_streaming_session_resume_raw(
        WebUIStreamingSessionSafeHandle sessionPtr,
        uint instanceId,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string stateJson,
        uint mode,
        out WebuiStreamingStepView outStep);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_resume_current")]
    [return: MarshalAs(UnmanagedType.U1)]
    private static extern bool webui_streaming_session_resume_current_raw(
        WebUIStreamingSessionSafeHandle sessionPtr,
        uint instanceId,
        uint mode,
        out WebuiStreamingStepView outStep);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_deferred_count")]
    private static extern nuint webui_streaming_session_deferred_count_raw(
        WebUIStreamingSessionSafeHandle sessionPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_advance")]
    [return: MarshalAs(UnmanagedType.U1)]
    private static extern bool webui_streaming_session_advance_raw(
        WebUIStreamingSessionSafeHandle sessionPtr,
        out WebuiStreamingStepView outStep);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl, EntryPoint = "webui_streaming_session_update")]
    [return: MarshalAs(UnmanagedType.U1)]
    private static extern bool webui_streaming_session_update_raw(
        WebUIStreamingSessionSafeHandle sessionPtr,
        uint instanceId,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string patchJson,
        out IntPtr outBytes,
        out nuint outLen);

    internal static WebUIStreamingSessionSafeHandle CreateStreamingSession(
        WebUIHandlerSafeHandle handler,
        WebUIProtocolSafeHandle protocol,
        string entryId,
        string requestPath)
    {
        IntPtr handle = webui_streaming_session_create_raw(
            handler,
            protocol,
            entryId,
            requestPath);
        return new WebUIStreamingSessionSafeHandle(handle);
    }

    internal static bool StartStreamingSession(
        WebUIStreamingSessionSafeHandle session,
        string stateJson,
        out WebuiStreamingStepView outStep) =>
        webui_streaming_session_start_raw(session, stateJson, out outStep);

    internal static bool ResumeStreamingSession(
        WebUIStreamingSessionSafeHandle session,
        uint instanceId,
        string stateJson,
        uint mode,
        out WebuiStreamingStepView outStep) =>
        webui_streaming_session_resume_raw(session, instanceId, stateJson, mode, out outStep);

    internal static bool ResumeCurrentStreamingSession(
        WebUIStreamingSessionSafeHandle session,
        uint instanceId,
        uint mode,
        out WebuiStreamingStepView outStep) =>
        webui_streaming_session_resume_current_raw(session, instanceId, mode, out outStep);

    internal static nuint GetStreamingSessionDeferredCount(
        WebUIStreamingSessionSafeHandle session) =>
        webui_streaming_session_deferred_count_raw(session);

    internal static bool AdvanceStreamingSession(
        WebUIStreamingSessionSafeHandle session,
        out WebuiStreamingStepView outStep) =>
        webui_streaming_session_advance_raw(session, out outStep);

    internal static bool UpdateStreamingSession(
        WebUIStreamingSessionSafeHandle session,
        uint instanceId,
        string patchJson,
        out IntPtr outBytes,
        out nuint outLen) =>
        webui_streaming_session_update_raw(session, instanceId, patchJson, out outBytes, out outLen);

    internal static WebUIHandlerSafeHandle CreateHandler(string? pluginId)
    {
        IntPtr handle = pluginId is null
            ? webui_handler_create_raw()
            : webui_handler_create_with_plugin_raw(pluginId);
        return new WebUIHandlerSafeHandle(handle);
    }

    internal static WebUIProtocolSafeHandle CreateProtocol(byte[] protocolData)
    {
        IntPtr handle = webui_protocol_create_raw(protocolData, (nuint)protocolData.Length);
        return new WebUIProtocolSafeHandle(handle);
    }

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern void webui_free(IntPtr stringPtr);

    [DllImport(LibName, CallingConvention = CallingConvention.Cdecl)]
    internal static extern IntPtr webui_last_error();

    /// <summary>
    /// Reads a UTF-8 string from a native pointer and frees the native memory.
    /// Returns <c>null</c> if the pointer is <see cref="System.IntPtr.Zero"/>.
    /// </summary>
    internal static string? ReadAndFreeString(IntPtr ptr)
    {
        if (ptr == IntPtr.Zero)
        {
            return null;
        }

        try
        {
            return Marshal.PtrToStringUTF8(ptr);
        }
        finally
        {
            webui_free(ptr);
        }
    }

    /// <summary>
    /// Copies a rendered document from a native render result and destroys the result.
    /// </summary>
    /// <remarks>
    /// The native result carries the document length, so the full render is
    /// decoded in one pass without a terminator scan, and output containing a
    /// NUL character is returned intact.
    /// </remarks>
    internal static string ReadAndDestroyRenderResult(IntPtr resultPtr)
    {
        try
        {
            IntPtr bytes = webui_render_bytes(resultPtr, out nuint length);
            if (bytes == IntPtr.Zero)
            {
                throw new WebUIException(GetLastError() ?? "Failed to read the rendered document.");
            }

            return ReadBorrowedString(bytes, length)!;
        }
        finally
        {
            webui_render_free(resultPtr);
        }
    }

    /// <summary>
    /// Copies a native UTF-8 chunk of a known length into a managed array and
    /// frees the native memory. Returns <c>null</c> for
    /// <see cref="System.IntPtr.Zero"/>.
    /// </summary>
    /// <remarks>
    /// The length comes from the native call, so this never scans for a
    /// terminator on the response hot path.
    /// </remarks>
    internal static byte[]? ReadAndFreeBytes(IntPtr ptr, nuint length)
    {
        if (ptr == IntPtr.Zero)
        {
            return null;
        }

        try
        {
            return CopyBytes(ptr, length);
        }
        finally
        {
            webui_free(ptr);
        }
    }

    /// <summary>
    /// Copies bytes borrowed from a live native owner without freeing the pointer.
    /// </summary>
    internal static byte[]? ReadBorrowedBytes(IntPtr ptr, nuint length)
    {
        return ptr == IntPtr.Zero ? null : CopyBytes(ptr, length);
    }

    /// <summary>
    /// Copies a length-delimited UTF-8 string borrowed from a live native owner.
    /// </summary>
    internal static string? ReadBorrowedString(IntPtr ptr, nuint length)
    {
        if (ptr == IntPtr.Zero)
        {
            return null;
        }

        if (length > int.MaxValue)
        {
            throw new WebUIException("Native UTF-8 value exceeds the managed string limit.");
        }

        return length == 0
            ? string.Empty
            : Marshal.PtrToStringUTF8(ptr, checked((int)length));
    }

    /// <summary>
    /// Reads the last error message from the native library.
    /// Returns <c>null</c> if there is no error.
    /// </summary>
    internal static string? GetLastError()
    {
        IntPtr errorPtr = webui_last_error();
        if (errorPtr == IntPtr.Zero)
        {
            return null;
        }

        return Marshal.PtrToStringUTF8(errorPtr);
    }

    private static byte[] CopyBytes(IntPtr ptr, nuint length)
    {
        if (length == 0)
        {
            return Array.Empty<byte>();
        }

        if (length > int.MaxValue)
        {
            throw new WebUIException("Native byte payload exceeds the managed array limit.");
        }

        int count = checked((int)length);
        byte[] bytes = new byte[count];
        Marshal.Copy(ptr, bytes, 0, count);
        return bytes;
    }
}
