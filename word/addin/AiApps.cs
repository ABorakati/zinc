using System.Collections.Generic;
using System.IO;
using System.Text;

namespace ZoteroNext.Word
{
    /// <summary>
    /// The switch "Let other AI apps use your library" (Settings > AI in Zinc), kept in ai.json in Zinc's settings folder. The rules are
    /// those of gpui-rs/crates/zn-engine-ctl/src/ai_apps.rs: without the file, or without "otherApps" in it, other AI apps are allowed; a file
    /// that cannot be read counts as a no. The file is read each time an AI app asks for something, so the switch counts at once in an open Word.
    /// </summary>
    internal static class AiApps
    {
        /// <summary>Also how Zinc recognises an add-in that follows the switch: zn-engine-ctl word_addin.rs looks for this text in the DLL.</summary>
        public const string OffCode = "OTHER_AI_APPS_OFF";

        public const string OffMessage = "Zinc does not let other AI apps use the library or Word now. " +
            "To allow it, turn on Settings > AI > Other AI apps in Zinc.";

        public static bool Allowed()
        {
            byte[] bytes;
            try
            {
                // Zinc replaces the file while it saves: never stand in its way
                using (var f = new FileStream(Settings.ZincFile("ai.json"), FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
                using (var m = new MemoryStream()) { f.CopyTo(m); bytes = m.ToArray(); }
            }
            catch (FileNotFoundException) { return true; }
            catch (DirectoryNotFoundException) { return true; }
            catch { return false; }

            Dictionary<string, object> settings;
            try { settings = Json.Obj(Json.Parse(new UTF8Encoding(false, true).GetString(bytes))); }
            catch { return false; }
            if (settings == null) return false;
            var allowed = Json.Get(settings, "otherApps");
            return allowed == null || (allowed is bool && (bool)allowed);
        }
    }
}
