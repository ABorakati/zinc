using System;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using ZoteroNext.Word;

/// <summary>The switch for other AI apps (addin/AiApps.cs) and the add-in's MCP server (addin/McpServer.cs), without Word.</summary>
internal static partial class Tests
{
    const string Token = "0123456789abcdef0123456789abcdef";

    static void AddAiAppsTests(Action<string, Action> test)
    {
        test("ai.json is read as Zinc reads it", () =>
        {
            Same(true, AiApps.Allowed(), "without Zinc's settings folder");
            Directory.CreateDirectory(Path.GetDirectoryName(Settings.ZincFile("ai.json")));
            Same(true, AiApps.Allowed(), "without the file");
            foreach (var json in new[] { "{}", "{\"later\": [1]}", "{\"otherApps\": null}", "{\"otherApps\": true, \"later\": {}}" })
            {
                SwitchFile(json);
                Same(true, AiApps.Allowed(), json);
            }
            foreach (var json in new[] { "{\"otherApps\": false}", "{\"otherApps\": false, \"firstStart\": true}", "", "null", "[]", "{\"otherApps\": fal", "{\"otherApps\": \"yes\"}", "{\"otherApps\": 1}", "\ufeff{}" })
            {
                SwitchFile(json);
                Same(false, AiApps.Allowed(), json);
            }
            File.WriteAllBytes(Settings.ZincFile("ai.json"), new byte[] { 0x7b, 0x22, 0xff, 0x22, 0x3a, 0x31, 0x7d });
            Same(false, AiApps.Allowed(), "not UTF-8");
            SwitchFile("{\"otherApps\": true}");
            using (new FileStream(Settings.ZincFile("ai.json"), FileMode.Open, FileAccess.ReadWrite, FileShare.None))
                Same(false, AiApps.Allowed(), "a file that cannot be opened");
            Same(true, AiApps.Allowed(), "the file is free again");
        });
        test("the switch counts at once for the AI apps of an open Word", () => WithMcp((ui, port) =>
        {
            const string list = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}";
            Contains("insert_citation", Ask(port, Token, list, 200));
            SwitchFile("{\"otherApps\": false}");
            var refused = Ask(port, Token, list, 403);
            Contains("Settings > AI > Other AI apps", refused.Replace("\\u003e", ">"));
            Contains("\"code\":\"OTHER_AI_APPS_OFF\"", refused);
            Ask(port, Token, "[" + list + "]", 403);
            Same(false, Ask(port, "wrong", list, 401).Contains(AiApps.OffCode), "a stranger learns about the switch");
            SwitchFile("{\"otherApps\": true}");
            Contains("insert_citation", Ask(port, Token, list, 200));
        }));
        test("a call that waits for Word does not start after the switch was turned off", () => WithMcp((ui, port) =>
        {
            // This thread is Word's: until it handles its messages, the call waits as behind an open dialog.
            var call = Task.Run(() => Ask(port, Token, "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"list_documents\"}}", 200));
            Thread.Sleep(1000);
            Same(false, call.IsCompleted, "answered without Word");
            SwitchFile("{\"otherApps\": false}");
            WaitUntil(() => { Application.DoEvents(); return call.IsCompleted; }, "the answer");
            Contains("Zinc does not let other AI apps", call.Result);
            Contains("\"isError\":true", call.Result);
        }));
        test("the add-in's own setting still turns its AI tools off, whatever Zinc says", () =>
        {
            SwitchFile("{\"otherApps\": true}");
            Same(true, McpServer.EnabledBySetting(), "by default");
            File.WriteAllText(Settings.OverrideFile, "{\"mcpEnabled\": false}");
            Same(false, McpServer.EnabledBySetting(), "mcpEnabled false");
        });
        test("Zinc can tell from the DLL that this add-in follows the switch", () =>
        {
            var dll = Encoding.GetEncoding(28591).GetString(File.ReadAllBytes(typeof(AiApps).Assembly.Location));
            Contains(Encoding.GetEncoding(28591).GetString(Encoding.Unicode.GetBytes("OTHER_AI_APPS_OFF")), dll);
        });
    }

    static void SwitchFile(string json)
    {
        var file = Settings.ZincFile("ai.json");
        Directory.CreateDirectory(Path.GetDirectoryName(file));
        File.WriteAllBytes(file, new UTF8Encoding(false).GetBytes(json));
    }

    static void WithMcp(Action<Control, int> run)
    {
        var tokenFile = Path.Combine(_dir, "mcp-token");
        File.WriteAllText(tokenFile, Token);
        using (var ui = new Control())
        using (var server = McpServer.Start(ui, new Bridge(new WordDoc(null)), 0, tokenFile)) run(ui, server.Port);
    }

    /// <summary>The body of the add-in's answer to one MCP request.</summary>
    static string Ask(int port, string token, string body, int status)
    {
        using (var client = new TcpClient())
        {
            client.ReceiveTimeout = 30000;
            client.Connect(IPAddress.Loopback, port);
            var stream = client.GetStream();
            var bytes = Encoding.ASCII.GetBytes("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer " + token + "\r\nContent-Length: " + body.Length + "\r\nConnection: close\r\n\r\n" + body);
            stream.Write(bytes, 0, bytes.Length);
            var answer = new StreamReader(stream, Encoding.UTF8).ReadToEnd();
            Contains("HTTP/1.1 " + status + " ", answer);
            return answer.Substring(answer.IndexOf("\r\n\r\n", StringComparison.Ordinal) + 4);
        }
    }
}
