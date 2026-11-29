# Compile gpui HLSL entry points with the system d3dcompiler_47.dll, same targets and /O3 as the crate's fxc step.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @"
using System; using System.Runtime.InteropServices;
[ComImport, Guid("8BA5FB08-5195-40e2-AC58-0D989C3A0102"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface ID3DBlob { [PreserveSig] IntPtr GetBufferPointer(); [PreserveSig] UIntPtr GetBufferSize(); }
public static class D3D {
  [DllImport("d3dcompiler_47.dll", CharSet=CharSet.Ansi)]
  public static extern int D3DCompile(byte[] src, UIntPtr len, string name, IntPtr defines, IntPtr include, string entry, string target, uint flags1, uint flags2, out ID3DBlob code, out ID3DBlob errors);
  public static byte[] Compile(string text, string entry, string target) {
    byte[] src = System.Text.Encoding.UTF8.GetBytes(text); ID3DBlob code, err;
    int hr = D3DCompile(src, (UIntPtr)src.Length, "shaders.hlsl", IntPtr.Zero, IntPtr.Zero, entry, target, 1u << 15, 0, out code, out err);
    if (hr != 0) { string m = err == null ? "" : Marshal.PtrToStringAnsi(err.GetBufferPointer(), (int)err.GetBufferSize()); throw new Exception(entry + ": " + m); }
    byte[] b = new byte[(int)code.GetBufferSize()]; Marshal.Copy(code.GetBufferPointer(), b, 0, b.Length); return b;
  }
}
"@
$mods = 'quad','shadow','path_rasterization','path_sprite','underline','monochrome_sprite','subpixel_sprite','polychrome_sprite'
foreach ($crate in 'pre','fast') {
  $main = Get-Content -Raw "C:\shaders\${crate}_shaders.hlsl"; $color = Get-Content -Raw "C:\shaders\${crate}_color.hlsl"
  $out = New-Object System.Text.StringBuilder
  $jobs = @(); foreach ($m in $mods) { $jobs += ,@($m, $main) }; $jobs += ,@('emoji_rasterization', $color)
  foreach ($j in $jobs) { foreach ($k in @(@('vertex','vs_4_1','VERTEX'), @('fragment','ps_4_1','FRAGMENT'))) {
    $bytes = [D3D]::Compile($j[1], "$($j[0])_$($k[0])", $k[1])
    [void]$out.Append("const $($j[0].ToUpper())_$($k[2])_BYTES: &[u8] = &[" + (($bytes | ForEach-Object { '0x{0:x2}' -f $_ }) -join ', ') + "];`n")
  } }
  [IO.File]::WriteAllText("C:\shaders\${crate}_shaders_bytes.rs", $out.ToString())
}
'ok'
