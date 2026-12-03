function Set-ReleaseUpdateResource([string]$Runtime, [string]$ManifestUrl) {
    if (-not ('VnaReleaseResource' -as [type])) {
        Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class VnaReleaseResource {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr BeginUpdateResource(string fileName, bool deleteExistingResources);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool UpdateResource(IntPtr handle, IntPtr type, IntPtr name, ushort language, byte[] data, uint size);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool EndUpdateResource(IntPtr handle, bool discard);

    public static void Write(string fileName, string url) {
        byte[] bytes = Encoding.UTF8.GetBytes(url);
        IntPtr handle = BeginUpdateResource(fileName, false);
        if (handle == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
        // RT_RCDATA resource 2401, with a language-neutral UTF-8 payload.
        if (!UpdateResource(handle, new IntPtr(10), new IntPtr(2401), 0, bytes, (uint)bytes.Length)) {
            int error = Marshal.GetLastWin32Error();
            EndUpdateResource(handle, true);
            throw new Win32Exception(error);
        }
        if (!EndUpdateResource(handle, false)) throw new Win32Exception(Marshal.GetLastWin32Error());
    }
}
"@
    }
    [VnaReleaseResource]::Write($Runtime, $ManifestUrl)
}
