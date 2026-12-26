// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

using System;
using System.IO;
using System.Text.Json;
using Xunit;

namespace Microsoft.WebUI.Tests;

public class ProtocolTests
{
    [Fact]
    public void Protocol_RenderPartial_ReturnsCompleteResponse()
    {
        using var protocol = LoadProtocol();
        string response = protocol.RenderPartial(
            """{"kept":"VALUE"}""",
            "index.html",
            "/",
            "");

        using JsonDocument json = JsonDocument.Parse(response);
        Assert.Equal(JsonValueKind.Object, json.RootElement.GetProperty("state").ValueKind);
        Assert.Equal(JsonValueKind.Object, json.RootElement.GetProperty("componentStyles").ValueKind);
        Assert.Equal("/", json.RootElement.GetProperty("path").GetString());
        Assert.Equal(JsonValueKind.Array, json.RootElement.GetProperty("chain").ValueKind);
        Assert.False(json.RootElement.TryGetProperty("templates", out _));
    }

    [Fact]
    public void Protocol_Tokens_ReturnsBuildOrder()
    {
        using var protocol = LoadProtocol();
        Assert.Empty(protocol.Tokens());
    }

    [Fact]
    public void Protocol_LazyRegions_RenderClosedAndOpenWithoutTemplateJson()
    {
        using var protocol = new Protocol(File.ReadAllBytes(Path.Combine(
            AppContext.BaseDirectory, "fixtures", "lazy-app", "protocol.bin")));
        using var handler = new WebUIHandler("webui");
        string closed = handler.Render(
            protocol, """{"show":false,"message":"Fresh","items":["one"]}""", "index.html", "/");
        Assert.DoesNotContain("Lazy inline UI", closed);
        Assert.DoesNotContain("\"templates\":", closed);
        string open = handler.Render(
            protocol, """{"show":true,"message":"Fresh","items":["one"]}""", "index.html", "/");
        Assert.Contains("Lazy inline UI", open);
        Assert.Contains("Fresh", open);
        Assert.Contains("<li>one</li>", open);
        Assert.DoesNotContain("\"templates\":", open);
    }

    [Fact]
    public void Protocol_OperationAfterDispose_ThrowsObjectDisposedException()
    {
        var protocol = LoadProtocol();
        protocol.Dispose();
        Assert.Throws<ObjectDisposedException>(() => protocol.Tokens());
    }

    private static Protocol LoadProtocol()
    {
        byte[] protocolBytes = File.ReadAllBytes(
            Path.Combine(AppContext.BaseDirectory, "fixtures", "projection-app", "protocol.bin"));
        return new Protocol(protocolBytes);
    }
}
