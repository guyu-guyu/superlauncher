# Compiles gpui_renderer_d3d11 HLSL shaders into DXBC `.cso` files using Windows'
# built-in `D3DCompiler_47.dll` (`D3DCompileFromFile`), so builds do not require
# installing the multi-GB Windows SDK just for `fxc.exe`.

param(
    [string]$ShaderPath = "",
    [string]$OutDir = "$PSScriptRoot\..\shaders"
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($ShaderPath)) {
    $candidates = @(
        "D:\Scoop\persist\rustup-gnu\.cargo\registry\src",
        "$env:USERPROFILE\.cargo\registry\src"
    )
    foreach ($root in $candidates) {
        if (Test-Path $root) {
            $found = Get-ChildItem -Path $root -Filter "shaders.hlsl" -Recurse -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -like "*gpui_renderer_d3d11*" } |
                Select-Object -First 1
            if ($found) {
                $ShaderPath = $found.FullName
                break
            }
        }
    }
}

if (-not (Test-Path $ShaderPath)) {
    throw "Could not locate gpui_renderer_d3d11 src/shaders.hlsl. Pass -ShaderPath explicitly."
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$csharp = @"
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class HlslCompiler {
    [DllImport("D3DCompiler_47.dll", CharSet = CharSet.Unicode, CallingConvention = CallingConvention.StdCall)]
    private static extern int D3DCompileFromFile(
        string pFileName,
        IntPtr pDefines,
        IntPtr pInclude,
        [MarshalAs(UnmanagedType.LPStr)] string pEntrypoint,
        [MarshalAs(UnmanagedType.LPStr)] string pTarget,
        uint Flags1,
        uint Flags2,
        out IntPtr ppCode,
        out IntPtr ppErrorMsgs
    );

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate IntPtr GetBufferPointerFn(IntPtr self);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate UIntPtr GetBufferSizeFn(IntPtr self);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate uint ReleaseFn(IntPtr self);

    private static byte[] ReadAndReleaseBlob(IntPtr blob) {
        if (blob == IntPtr.Zero) return null;
        IntPtr vtable = Marshal.ReadIntPtr(blob);
        var getPtr = Marshal.GetDelegateForFunctionPointer<GetBufferPointerFn>(Marshal.ReadIntPtr(vtable, 3 * IntPtr.Size));
        var getSize = Marshal.GetDelegateForFunctionPointer<GetBufferSizeFn>(Marshal.ReadIntPtr(vtable, 4 * IntPtr.Size));
        var release = Marshal.GetDelegateForFunctionPointer<ReleaseFn>(Marshal.ReadIntPtr(vtable, 2 * IntPtr.Size));

        IntPtr dataPtr = getPtr(blob);
        int size = checked((int)getSize(blob).ToUInt64());
        byte[] bytes = new byte[size];
        Marshal.Copy(dataPtr, bytes, 0, size);
        release(blob);
        return bytes;
    }

    public static void Compile(string hlslPath, string entryPoint, string profile, string outPath) {
        // D3DCOMPILE_OPTIMIZATION_LEVEL3 = (1 << 15) = 0x8000
        IntPtr code = IntPtr.Zero;
        IntPtr err = IntPtr.Zero;
        int hr = D3DCompileFromFile(hlslPath, IntPtr.Zero, (IntPtr)1, entryPoint, profile, 0x8000, 0, out code, out err);
        if (hr < 0) {
            byte[] errBytes = ReadAndReleaseBlob(err);
            string msg = errBytes != null ? System.Text.Encoding.UTF8.GetString(errBytes) : ("HRESULT 0x" + hr.ToString("X8"));
            throw new Exception("D3DCompileFromFile failed for " + entryPoint + " (" + profile + "): " + msg);
        }
        if (err != IntPtr.Zero) { ReadAndReleaseBlob(err); }
        byte[] bytecode = ReadAndReleaseBlob(code);
        File.WriteAllBytes(outPath, bytecode);
    }
}
"@

Add-Type -TypeDefinition $csharp -Language CSharp

$modules = @(
    "quad",
    "opaque_quad",
    "shadow",
    "path_tile",
    "underline",
    "monochrome_sprite",
    "subpixel_sprite",
    "polychrome_sprite"
)

$stages = @(
    @("vertex", "vs"),
    @("fragment", "ps")
)

foreach ($m in $modules) {
    foreach ($st in $stages) {
        $entry = "${m}_$($st[0])"
        $suffix = $st[1]
        $profile = "${suffix}_4_1"
        $outFile = Join-Path $OutDir "${m}_${suffix}.cso"
        [HlslCompiler]::Compile($ShaderPath, $entry, $profile, $outFile)
        $len = (Get-Item $outFile).Length
        Write-Host "Compiled $entry ($profile) -> $outFile ($len bytes)"
    }
}
