# The never-shown Windows desktop that the LibreOffice GUI tests run on (dot-source this file): [HiddenDesktop]::Create,
# ::Start a process on it, ::Capture a window there with PrintWindow, ::Close.
$refs = @('System.Drawing.Common', 'System.Drawing.Primitives', 'System.Threading.Thread', 'System.Threading', 'System.Runtime.InteropServices', 'System.Runtime')
if ($PSVersionTable.PSVersion.Major -ge 7) { $refs += @('System.Private.Windows.Core', 'System.Private.Windows.GdiPlus') | Where-Object { [AppDomain]::CurrentDomain.GetAssemblies().Name -contains $_ -or (Test-Path (Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "$_.dll")) -or (Test-Path (Join-Path $PSHOME "$_.dll")) } }
Add-Type -ReferencedAssemblies $refs -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class HiddenDesktop
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO { public int cb; public string lpReserved; public string lpDesktop; public string lpTitle; public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags; public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError; }
    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
    [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr CreateDesktop(string name, IntPtr dev, IntPtr dm, int flags, uint access, IntPtr sa);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr h);
    [DllImport("user32.dll")] static extern bool SetThreadDesktop(IntPtr h);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT r);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr ctx);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcess(string app, string cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    public static IntPtr Desk;
    public static string Name;
    public static void Create(string name) { Name = name; Desk = CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero); if (Desk == IntPtr.Zero) throw new Exception("CreateDesktop failed " + Marshal.GetLastWin32Error()); }
    public static int Start(string cmdLine)
    {
        var si = new STARTUPINFO(); si.cb = Marshal.SizeOf(si); si.lpDesktop = "WinSta0\\" + Name;
        PROCESS_INFORMATION pi;
        if (!CreateProcess(null, cmdLine, IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, null, ref si, out pi)) throw new Exception("CreateProcess failed " + Marshal.GetLastWin32Error());
        return pi.dwProcessId;
    }
    /// <summary>PrintWindow from a thread that sits on the hidden desktop (PW_RENDERFULLCONTENT).</summary>
    public static string Capture(IntPtr hwnd, string path)
    {
        string err = null;
        var t = new System.Threading.Thread(() =>
        {
            try
            {
                if (!SetThreadDesktop(Desk)) { err = "SetThreadDesktop failed"; return; }
                SetThreadDpiAwarenessContext(new IntPtr(-4));   // real pixels: PrintWindow draws them, GetWindowRect must count them
                RECT r; GetWindowRect(hwnd, out r);
                int w = Math.Max(1, r.R - r.L), h = Math.Max(1, r.B - r.T);
                using (var bmp = new System.Drawing.Bitmap(w, h))
                {
                    using (var g = System.Drawing.Graphics.FromImage(bmp))
                    {
                        var hdc = g.GetHdc();
                        bool ok = PrintWindow(hwnd, hdc, 2);
                        g.ReleaseHdc(hdc);
                        if (!ok) err = "PrintWindow failed";
                    }
                    bmp.Save(path, System.Drawing.Imaging.ImageFormat.Png);
                }
            }
            catch (Exception e) { err = e.Message; }
        });
        t.Start(); t.Join();
        return err ?? ("saved " + path);
    }
    public static void Close() { if (Desk != IntPtr.Zero) CloseDesktop(Desk); Desk = IntPtr.Zero; }
}
'@
