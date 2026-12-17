# Usage: powershell -NoProfile -File tools\test-hid-membership.ps1 -PackageDir SIGNED_DIR [-SubmittedDir ORIGINAL_DIR]
# Check the signed catalog and Windows file digests without registering a catalog or trusting a certificate.
#Requires -Version 5.1
param([Parameter(Mandatory)][string]$PackageDir, [string]$SubmittedDir)
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Windows is required' }
if (-not ('Remoteman.CatalogCheck' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace Remoteman {
    public static class CatalogCheck {
        const string Dll = "wintrust.dll";
        // mscat.h and mssip.h. Two different structures have the same object-ID/blob layout.
        [StructLayout(LayoutKind.Sequential)]
        struct Blob { public uint Size; public IntPtr Data; }
        [StructLayout(LayoutKind.Sequential)]
        struct Attribute { public IntPtr Oid; public Blob Value; }
        [StructLayout(LayoutKind.Sequential)]
        struct IndirectData { public Attribute Data, Algorithm; public Blob Digest; }
        [StructLayout(LayoutKind.Sequential)]
        struct MemberPrefix {
            public uint Size;
            public IntPtr Tag, File;
            public Guid Subject;
            public uint Flags;
            public IntPtr Indirect;
        }
        [DllImport(Dll, CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        static extern bool CryptCATAdminAcquireContext2(out IntPtr ctx, IntPtr system, string algorithm, IntPtr policy, uint flags);
        [DllImport(Dll, SetLastError = true)]
        static extern bool CryptCATAdminCalcHashFromFileHandle2(IntPtr ctx, SafeFileHandle file, ref uint n, [Out] byte[] digest, uint flags);
        [DllImport(Dll)]
        static extern bool CryptCATAdminReleaseContext(IntPtr ctx, uint flags);
        [DllImport(Dll, CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        static extern IntPtr CryptCATOpen(string file, uint flags, IntPtr provider, uint version, uint encoding);
        [DllImport(Dll, CharSet = CharSet.Unicode, ExactSpelling = true)]
        static extern IntPtr CryptCATGetMemberInfo(IntPtr catalog, string tag);
        [DllImport(Dll)]
        static extern bool CryptCATClose(IntPtr catalog);

        public static string Member(string catalog, string path) {
            IntPtr ctx;
            if (!CryptCATAdminAcquireContext2(out ctx, IntPtr.Zero, "SHA256", IntPtr.Zero, 0))
                throw new Win32Exception();
            try {
                byte[] digest = new byte[32];
                uint n = (uint)digest.Length;
                using (var file = File.OpenRead(path)) {
                    if (!CryptCATAdminCalcHashFromFileHandle2(ctx, file.SafeFileHandle, ref n, digest, 0))
                        throw new Win32Exception();
                    if (n != digest.Length) throw new InvalidDataException("Expected SHA-256");
                }
                string tag = BitConverter.ToString(digest).Replace("-", "");
                // CRYPTCAT_OPEN_EXISTING | CRYPTCAT_OPEN_VERIFYSIGHASH. No trust-store operation.
                IntPtr cat = CryptCATOpen(catalog, 0x10000004, IntPtr.Zero, 0, 0);
                if (cat == new IntPtr(-1) || cat == IntPtr.Zero) throw new Win32Exception();
                try {
                    IntPtr ptr = CryptCATGetMemberInfo(cat, tag);
                    if (ptr == IntPtr.Zero)
                        throw new InvalidDataException("Not a catalog member: " + path + " (" + tag + ")");
                    var member = (MemberPrefix)Marshal.PtrToStructure(ptr, typeof(MemberPrefix));
                    if (member.Indirect == IntPtr.Zero)
                        throw new InvalidDataException("No decoded catalog digest for " + path);
                    var data = (IndirectData)Marshal.PtrToStructure(member.Indirect, typeof(IndirectData));
                    if (Marshal.PtrToStringAnsi(data.Algorithm.Oid) != "2.16.840.1.101.3.4.2.1" ||
                        data.Digest.Size != n || data.Digest.Data == IntPtr.Zero)
                        throw new InvalidDataException("Expected SHA-256 catalog entry for " + path);
                    for (int i = 0; i < digest.Length; ++i) {
                        if (Marshal.ReadByte(data.Digest.Data, i) != digest[i])
                            throw new InvalidDataException("Catalog digest mismatch for " + path);
                    }
                    return tag;
                } finally { CryptCATClose(cat); }
            } finally { CryptCATAdminReleaseContext(ctx, 0); }
        }
    }
}
'@
}
$base = Join-Path (Get-Item -LiteralPath $PackageDir).FullName 'RemotemanHidLab'
if ($SubmittedDir) {
    $original = Join-Path (Get-Item -LiteralPath $SubmittedDir).FullName 'RemotemanHidLab'
}
foreach ($ext in 'inf','sys') {
    $tag = [Remoteman.CatalogCheck]::Member("$base.cat", "$base.$ext")
    if ($SubmittedDir -and $tag -ne [Remoteman.CatalogCheck]::Member("$base.cat", "$original.$ext")) {
        throw "Returned $ext does not match the submission"
    }
    Write-Output "RemotemanHidLab.$ext  SHA256 catalog member $tag"
}
Write-Output 'Catalog membership only. Use verify-hid-signature.ps1 for Microsoft attestation.'
