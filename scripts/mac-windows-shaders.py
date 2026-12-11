"""Print the directory of verified D3D11 shaders for the Windows cross-build."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile


# Entry points and filenames consumed by gpui_renderer_d3d11's build.rs.
MODULES = ("quad", "opaque_quad", "shadow", "path_tile", "underline",
           "monochrome_sprite", "subpixel_sprite", "polychrome_sprite")
STAGES = (("vertex", "vs"), ("fragment", "ps"))


def read_shader(path, stage):
    data = path.read_bytes()
    if len(data) < 32 or data[:4] != b"DXBC":
        raise ValueError(f"{path}: missing DXBC header")
    size, count = struct.unpack_from("<II", data, 24)
    if size != len(data) or 32 + 4 * count > size:
        raise ValueError(f"{path}: invalid DXBC container size")
    versions = []
    for offset in struct.unpack_from(f"<{count}I", data, 32):
        if not 32 + 4 * count <= offset <= size - 8:
            raise ValueError(f"{path}: invalid DXBC chunk offset")
        tag, length = struct.unpack_from("<4sI", data, offset)
        if offset + 8 + length > size:
            raise ValueError(f"{path}: truncated DXBC chunk")
        if tag in (b"SHDR", b"SHEX"):
            if length < 8:
                raise ValueError(f"{path}: truncated shader program")
            version, words = struct.unpack_from("<II", data, offset + 8)
            if words * 4 != length:
                raise ValueError(f"{path}: invalid shader program size")
            versions.append(version)
    expected = {"vs": 0x10041, "ps": 0x41}
    if versions != [expected[stage]]:
        raise ValueError(f"{path}: expected one {stage}_4_1 program")
    return data


def shader_directory(target):
    supplied = os.environ.get("GPUI_SHADERS_DIR")
    if supplied:
        directory = Path(supplied).resolve()
        for module in MODULES:
            for _, stage in STAGES:
                read_shader(directory / f"{module}_{stage}.cso", stage)
        return directory

    compiler = os.environ.get("VKD3D_COMPILER", "vkd3d-compiler")
    if not shutil.which(compiler):
        raise ValueError(f"Cannot find {compiler}. Set VKD3D_COMPILER to the native vkd3d-compiler executable.")
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
    ]))
    manifests = [Path(p["manifest_path"]) for p in metadata["packages"] if p["name"] == "gpui_renderer_d3d11"]
    if len(manifests) != 1:
        raise ValueError("Expected one gpui_renderer_d3d11 package in the locked Windows dependency graph.")
    source = manifests[0].parent / "src/shaders.hlsl"
    cache = Path(metadata["target_directory"]) / target / "gpui-shaders"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache) as temp:
        staging = Path(temp)
        digest = hashlib.sha256()
        for module in MODULES:
            for entry_suffix, stage in STAGES:
                obj = staging / f"{module}_{stage}.cso"
                subprocess.run(
                    [compiler, "-x", "hlsl", "-b", "dxbc-tpf", "-p", f"{stage}_4_1",
                     "-e", f"{module}_{entry_suffix}", "-o", str(obj), str(source)],
                    check=True, stdout=sys.stderr,
                )
                digest.update(hashlib.sha256(read_shader(obj, stage)).digest())

        # A stable path lets Cargo reuse builds. Concurrent runs publishing the
        # same digest always publish identical bytes, one complete file at a time.
        directory = cache / digest.hexdigest()
        directory.mkdir(exist_ok=True)
        for obj in staging.iterdir():
            dest = directory / obj.name
            if not dest.is_file() or dest.read_bytes() != obj.read_bytes():
                obj.replace(dest)
        return directory


if __name__ == "__main__":
    try:
        print(shader_directory(sys.argv[1]))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"GPUI shader preparation failed: {error}")
