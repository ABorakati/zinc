using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace ZoteroNext.Word
{
    /// <summary>
    /// Starts Zinc when nothing answers: its engine to format citations (no window; it exits by itself when idle), or the app to
    /// show an item. The LibreOffice sidebar uses this too. No Word object is used here, so word/start-test runs it against a
    /// stand-in for zinc-gpui.exe.
    /// </summary>
    internal static class ZincProcess
    {
        /// <summary>How long a started Zinc may take to answer. The first start after an update is the slow one (virus scan).</summary>
        internal static TimeSpan EngineLimit = TimeSpan.FromSeconds(15), AppLimit = TimeSpan.FromSeconds(30);

        /// <summary>How long an update of Zinc is believed to run: one that broke off must not stop citing for good. The same as in Zinc.</summary>
        static readonly TimeSpan UpdateLimit = TimeSpan.FromMinutes(5);

        /// <summary>zinc-gpui's exit code for arguments it does not know (and for "no library found").</summary>
        const int UsageExit = 2;

        /// <summary>Start the windowless engine. Null when Zinc listens, else why not.</summary>
        public static string StartEngine()
        {
            return OneAtATime(ZnClient.Listening, () =>
            {
                int exit;
                var err = Start(new[] { "--serve", "--on-demand" }, ZnClient.Listening, EngineLimit, out exit);
                // a Zinc older than this add-in refuses --on-demand: its engine then runs until the app takes over
                return exit == UsageExit ? Start(new[] { "--serve" }, ZnClient.Listening, EngineLimit, out exit) : err;
            });
        }

        /// <summary>Start the app; a running engine hands over to it. Null when the app answers, else why not.</summary>
        public static string StartApp()
        {
            Func<bool> ready = () => ZnClient.Role() == ZincRole.App;
            return OneAtATime(ready, () => { int exit; return Start(new string[0], ready, AppLimit, out exit); });
        }

        /// <summary>A second click (or the other office program) waits for the start under way instead of starting Zinc again.</summary>
        static string OneAtATime(Func<bool> ready, Func<string> start)
        {
            using (var gate = new Mutex(false, @"Local\ZincStart"))
            {
                bool mine;
                try { mine = gate.WaitOne(AppLimit); } catch (AbandonedMutexException) { mine = true; }
                if (!mine) return "Zinc is still starting. Try again in a moment.";
                try { return ready() ? null : WaitForUpdate(ready) ?? (ready() ? null : start()); }
                finally { gate.ReleaseMutex(); }
            }
        }

        /// <summary>
        /// While Zinc's updater replaces the program files nothing may be started from them: it would be stopped, or make the update
        /// fail. Null when no update runs any more, else what to tell the person.
        /// </summary>
        static string WaitForUpdate(Func<bool> ready)
        {
            var clock = Stopwatch.StartNew();
            while (Updating() && !ready())
            {
                if (clock.Elapsed > AppLimit) return "Zinc is being updated. Try again in a minute.";
                Thread.Sleep(200);
            }
            return null;
        }

        static bool Updating()
        {
            var marker = Settings.UpdateMarkerFile();
            return File.Exists(marker) && (DateTime.UtcNow - File.GetLastWriteTimeUtc(marker)).Duration() < UpdateLimit;
        }

        /// <summary>Run Zinc and wait until it is ready, it exits with an error (exit: its code, else 0) or the limit is over.</summary>
        static string Start(string[] flags, Func<bool> ready, TimeSpan limit, out int exit)
        {
            exit = 0;
            var exe = Settings.LauncherPath();
            if (!File.Exists(exe)) return "Zinc is not running and was not found at " + exe + ". Install Zinc, then try again.";
            // The add-in's library can differ from the one Zinc would choose (its own "Database path" setting, another search order),
            // so Zinc is told. Never a missing file: Zinc would create an empty library there.
            var args = new List<string>(flags);
            var db = Settings.DbPath();
            if (File.Exists(db)) { args.Add("--db"); args.Add(Path.GetFullPath(db)); }
            Child child;
            try { child = Child.Start(exe, args); }
            catch (Win32Exception e) { return "Zinc could not be started: " + e.Message + " (" + exe + ")"; }
            using (child)
            {
                var clock = Stopwatch.StartNew();
                while (true)
                {
                    int code = child.ExitCode;   // read before asking: a Zinc that lost the port to another one exits, and that one answers
                    if (ready()) return null;
                    if (code != 0)
                    {
                        exit = code;
                        return "Zinc stopped as soon as it was started (exit code " + code + "). Check that Zinc opens your library, then try again.";
                    }
                    if (clock.Elapsed > limit)
                        return "Zinc was started but did not answer within " + (int)limit.TotalSeconds + " s. Check that Zinc opens normally, then try again.";
                    Thread.Sleep(clock.ElapsedMilliseconds < 3000 ? 20 : 200);
                }
            }
        }

        /// <summary>
        /// A started program. CreateProcess and not Process.Start, which lets the program inherit handles: an engine that outlives
        /// Word would keep the MCP server's port, and LibreOffice's pipes, open.
        /// </summary>
        internal sealed class Child : IDisposable
        {
            const uint CREATE_NO_WINDOW = 0x08000000;   // a debug build is a console program: no console window for it either
            IntPtr _process;

            /// <summary>The exit code; 0 while it runs.</summary>
            public int ExitCode
            {
                get { int code; return WaitForSingleObject(_process, 0) == 0 && GetExitCodeProcess(_process, out code) ? code : 0; }
            }

            public static Child Start(string exe, IEnumerable<string> args)
            {
                var si = new STARTUPINFO { cb = Marshal.SizeOf(typeof(STARTUPINFO)) };
                PROCESS_INFORMATION pi;
                if (!CreateProcess(exe, CommandLine(exe, args), IntPtr.Zero, IntPtr.Zero, false, CREATE_NO_WINDOW, IntPtr.Zero, Path.GetDirectoryName(exe), ref si, out pi))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                CloseHandle(pi.hThread);
                return new Child { _process = pi.hProcess };
            }

            /// <summary>Quoted the way programs split it again (CommandLineToArgvW): backslashes count double before a quote.</summary>
            static StringBuilder CommandLine(string exe, IEnumerable<string> args)
            {
                var line = new StringBuilder("\"" + exe + "\"");
                foreach (var arg in args)
                {
                    line.Append(" \"");
                    int slashes = 0;
                    foreach (char c in arg)
                    {
                        if (c == '\\') { slashes++; continue; }
                        line.Append('\\', c == '"' ? 2 * slashes + 1 : slashes).Append(c);
                        slashes = 0;
                    }
                    line.Append('\\', 2 * slashes).Append('"');
                }
                return line;
            }

            public void Dispose()
            {
                if (_process != IntPtr.Zero) CloseHandle(_process);
                _process = IntPtr.Zero;
            }

            [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
            struct STARTUPINFO
            {
                public int cb;
                public string lpReserved, lpDesktop, lpTitle;
                public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
                public short wShowWindow, cbReserved2;
                public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
            }

            [StructLayout(LayoutKind.Sequential)]
            struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }

            [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
            static extern bool CreateProcess(string app, StringBuilder commandLine, IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles,
                uint flags, IntPtr environment, string directory, ref STARTUPINFO startup, out PROCESS_INFORMATION process);
            [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr handle, uint ms);
            [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr process, out int code);
            [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
        }
    }
}
