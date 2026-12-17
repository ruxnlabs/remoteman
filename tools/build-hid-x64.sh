#!/bin/sh
# Usage: tools/build-hid-x64.sh MERGED_WDK_SDK_C_DIR NEW_OUT [10.0.28000.0]
# Prepare the matching unsigned SYS, symbols and source INF for validate-hid-package.ps1.
set -eu
umask 077
if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "Usage: $0 MERGED_WDK_SDK_C_DIR NEW_OUT [10.0.28000.0]" >&2
    exit 64
fi
src=$(cd "$(dirname "$0")/../windows/hid-driver" && pwd -P)
kit=$(cd "$1" && pwd -P)
v=${3:-10.0.28000.0}
for exe in clang-cl lld-link llvm-rc llvm-readobj llvm-pdbutil shasum; do
    command -v "$exe" >/dev/null || { echo "Missing tool: $exe" >&2; exit 1; }
done
for file in "Include/$v/km/ntifs.h" "Include/$v/shared/vhf.h" Include/wdf/kmdf/1.33/wdf.h \
            "Lib/$v/km/x64/vhfkm.lib" Lib/wdf/kmdf/x64/1.33/wdfdriverentry.lib; do
    [ -f "$kit/$file" ] || { echo "Missing kit file: $file" >&2; exit 1; }
done
mkdir "$2"
cd "$2"
mkdir src input
ln -s "$kit" kit
trap 'unlink kit' EXIT
for file in driver.c protocol.h descriptor.h releases.h lease.h RemotemanHidLab.rc; do
    cp "$src/$file" src/
done
name=RemotemanHidLab
i=kit/Include/$v
# Relative source and kit paths prevent checkout or home directories leaking into the PDB.
llvm-rc /fo "$name.res" "src/$name.rc"
clang-cl --target=x86_64-pc-windows-msvc /nologo /TC /std:c11 /kernel /c /GS /O2 /Zl \
    /W4 /WX /Brepro /Z7 -ffile-compilation-dir=. -gno-codeview-command-line /guard:cf \
    /DWINNT=1 /DWIN32_LEAN_AND_MEAN /DUNICODE /D_UNICODE /DKMDF_MINIMUM_VERSION_REQUIRED=33 \
    /D_KERNEL_MODE /D_AMD64_ /DAMD64 /D_WIN64 /D_WIN32_WINNT=0x0A00 /DNTDDI_VERSION=0x0A00000B \
    /DKMDF_VERSION_MAJOR=1 /DKMDF_VERSION_MINOR=33 /imsvc "$i/km" /imsvc "$i/shared" \
    /imsvc "$i/km/crt" /imsvc kit/Include/wdf/kmdf/1.33 /Fodriver.obj src/driver.c
lld-link /nodefaultlib /kernel /driver /filealign:4096 /tsaware:no /subsystem:native,10.00 \
    /osversion:10.0 /entry:FxDriverEntry /release /machine:x64 /dynamicbase /nxcompat \
    /integritycheck /cetcompat "/out:$name.sys" "/libpath:kit/Lib/$v/km/x64" \
    /libpath:kit/Lib/wdf/kmdf/x64/1.33 /guard:cf /debug:full "/pdb:$name.pdb" \
    "/pdbaltpath:$name.pdb" '/pdbsourcepath:C:\RemotemanHidLab' /opt:ref,icf /Brepro \
    /section:.text,ERP /section:.rdata,RP /section:.data,RWP /section:.pdata,RP /section:INIT,ERD \
    driver.obj "$name.res" wdfdriverentry.lib wdfldr.lib ntoskrnl.lib hal.lib vhfkm.lib \
    bufferoverflowfastfailk.lib
llvm-readobj --file-headers --sections --coff-debug-directory --coff-imports --coff-load-config \
    "$name.sys" > headers.log
llvm-pdbutil dump -summary -modules "$name.pdb" > pdb.log
for field in IMAGE_FILE_MACHINE_AMD64 IMAGE_SUBSYSTEM_NATIVE \
             "FileAlignment: 4096" \
             IMAGE_DLL_CHARACTERISTICS_DYNAMIC_BASE \
             IMAGE_DLL_CHARACTERISTICS_FORCE_INTEGRITY \
             IMAGE_DLL_CHARACTERISTICS_GUARD_CF \
             IMAGE_DLL_CHARACTERISTICS_NX_COMPAT \
             "PDBFileName: $name.pdb" "CertificateTableSize: 0x0"; do
    grep -Fq "$field" headers.log || { echo "Missing PE property: $field" >&2; exit 1; }
done
if grep -Fq IMAGE_DLL_CHARACTERISTICS_TERMINAL_SERVER_AWARE headers.log; then
    echo "Unexpected TERMINAL_SERVER_AWARE flag in kernel driver" >&2
    exit 1
fi
if grep -Fq "ResourceTableSize: 0x0" headers.log; then
    echo "Missing VERSIONINFO resource table" >&2
    exit 1
fi
for field in GUID Age; do
    value=$(awk -v key="$field:" '$1 == key {print $2}' pdb.log)
    if [ -z "$value" ] || [ "$value" != "$(awk -v key="PDB$field:" '$1 == key {print $2}' headers.log)" ]; then
        echo "SYS/PDB $field mismatch" >&2
        exit 1
    fi
done
mv "$name.sys" "$name.pdb" input/
cp "$src/$name.inf" input/
(cd input && shasum -a 256 "$name.inf" "$name.sys" "$name.pdb" > BuildHashes.sha256)
echo "Unsigned x64 input and matching symbols in $PWD/input"
