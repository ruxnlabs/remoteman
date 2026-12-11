# Windows x64 debug builds on macOS

From the repository root, with CMake, Ninja and vkd3d-compiler on PATH, run

```sh
FFMPEG_DIR=/absolute/path/to/ffmpeg-win64 scripts/mac-windows-debug.sh
```

The script compiles 16 Shader Model 4.1 vertex and pixel shaders from the renderer source selected by Cargo.lock. It checks the audio crate and every Windows package, then links the host service, the Win32 viewer and both GPUI apps. Cargo writes the executables under `target/x86_64-pc-windows-msvc/debug/` by default.

## Prerequisites

- Rustup stable with the `x86_64-pc-windows-msvc` target and working macOS Command Line Tools for host-side compilation.
- Homebrew LLVM and LLD, or equivalent installations selected with `LLVM_PREFIX` and `LLD_PREFIX`. The build uses clang-cl, llvm-lib, llvm-rc, libclang and lld-link.
- CMake and Ninja for the bundled C Opus build.
- Python 3 and a native vkd3d-compiler with HLSL-to-DXBC support (tested with 2.2). Set `VKD3D_COMPILER` to its executable path if it is outside PATH.
- A previously provisioned cargo-xwin cache containing the x64 MSVC CRT, Windows SDK, and `cmake/clang-cl/x86_64-pc-windows-msvc-toolchain.cmake` with its neighboring override file. The default cache is `~/Library/Caches/cargo-xwin`. Set `XWIN_CACHE_DIR` for another cache generated at its current location. Provisioning Microsoft components is a separate licence decision. The script consumes the existing files directly.
- The extracted FFmpeg 9 Win64 LGPL shared development kit, including its headers and MSVC import libraries. For running either viewer on Windows, make `avcodec-63.dll`, `avutil-61.dll` and `swresample-7.dll` from that kit available beside the executable or on the Windows PATH.

The generated CSOs are checked for the expected DXBC program and profile before Cargo runs. They are stored under the Cargo target directory in `x86_64-pc-windows-msvc/gpui-shaders/`. Both GPUI apps embed the same set. To supply an existing set from the matching HLSL source, set `GPUI_SHADERS_DIR` to its directory. This checks all 16 files and skips the compiler. The Win32 viewer uses its own renderer.
