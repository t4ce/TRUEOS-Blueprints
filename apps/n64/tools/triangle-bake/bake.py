#!/usr/bin/env python3
"""Bake the N64 triangle shader's EU code on the host's stock Intel Vulkan driver.

    WGSL --naga--> SPIR-V --Mesa anv--> EU code (Vulkan pipeline cache) --IGA--> verified

Nothing is submitted to the GPU. The pipeline is only compiled. The EU binaries
are cut out of the driver's pipeline cache, decoded with Intel's IGA and checked
instruction by instruction against the assembly the driver reports through
VK_KHR_pipeline_executable_properties. The compile runs twice and must be
byte-identical. This produces artifacts and facts; it does not admit anything
into a kernel.
"""

import argparse
import glob
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
PLATFORM = "12p1"  # TGL-LP/ADL-S/RPL-S share this EU ISA; the old bake used the same.
CACHE_MARKER = struct.pack("<II", 0xFFFFFFFF, 32)
STAGE_VERTEX, STAGE_FRAGMENT = 0, 4


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def run(command, **kwargs):
    result = subprocess.run(command, text=True, capture_output=True, **kwargs)
    if result.returncode:
        raise SystemExit(f"{' '.join(map(str, command))}\n{result.stdout}{result.stderr}")
    return result.stdout


def find_iga():
    for candidate in [os.environ.get("IGA64"), shutil.which("iga64"),
                      *sorted(glob.glob("/snap/obs-studio/*/usr/bin/iga64"))]:
        if candidate and Path(candidate).is_file():
            return candidate
    raise SystemExit("iga64 not found; set IGA64")


def vulkan_include(arg):
    for candidate in [arg, os.environ.get("VULKAN_INCLUDE"), "/usr/include",
                      str(HERE.parents[3].parent / "tools/vulkan-headers/include")]:
        if candidate and (Path(candidate) / "vulkan/vulkan.h").is_file():
            return candidate
    raise SystemExit("Vulkan headers not found; use --vulkan-include")


def iga_decode(iga, data, workdir):
    """Decode `data`; returns (instruction lines, number of bytes decoded)."""
    path = workdir / "decode.bin"
    while data:
        path.write_bytes(data)
        result = subprocess.run([iga, "-d", f"-p={PLATFORM}", "-Xprint-pc", str(path)],
                                text=True, capture_output=True)
        if result.returncode == 0 and "error" not in result.stdout + result.stderr:
            lines = [line for line in result.stdout.splitlines() if line.startswith("/* [")]
            padding = next((line for line in lines if opcode_of_iga(line) == "illegal"), None)
            if padding is None:
                return lines, len(data)
            # Zero padding after the last instruction decodes as an illegal opcode.
            data = data[:int(re.match(r"/\* \[([0-9A-Fa-f]+)\]", padding).group(1), 16)]
            continue
        failure = re.search(r"byte offset 0x([0-9a-fA-F]+): error", result.stdout + result.stderr)
        if not failure or int(failure.group(1), 16) >= len(data):
            break
        data = data[:int(failure.group(1), 16)]
    return [], 0


def opcode_of_iga(line):
    text = re.sub(r"^/\* \[[0-9A-Fa-f]+\]\s*\*/\s*", "", line)
    text = re.sub(r"^\([^)]*\)\s*", "", text)
    return re.match(r"[a-z0-9]+", text).group(0)


def opcode_of_mesa(line):
    text = re.sub(r"^\([^)]*\)\s*", "", line.strip())
    return re.match(r"[a-z0-9]+", text).group(0)


def counted(lines):
    return sum(opcode_of_iga(line) != "sync" for line in lines)


def cache_shader_bins(cache):
    """Yield (stage, kernel bytes) for each anv shader binary in the pipeline cache."""
    for marker in range(0, len(cache) - 12, 4):
        if cache[marker:marker + 8] != CACHE_MARKER:
            continue
        data_size = struct.unpack_from("<I", cache, marker + 8)[0]
        data = marker + 12 + 32
        stage, kernel_size = struct.unpack_from("<II", cache, data)
        if stage in (STAGE_VERTEX, STAGE_FRAGMENT) and 16 <= kernel_size < data_size and kernel_size % 8 == 0:
            yield stage, cache[data + 8:data + 8 + kernel_size]


def parse_dump(text):
    executables = []
    for line in text.splitlines():
        if line.startswith("executable"):
            name = re.match(r"executable \d+: (.*?) \(", line).group(1)
            executables.append({"name": name, "stats": {}, "representations": {}})
        elif line.startswith("  stat "):
            key, value = re.match(r"  stat (.*?) = (\S+)", line).groups()
            executables[-1]["stats"][key] = value
        elif line.startswith("  representation "):
            name, path = re.match(r"  representation (.*?) text=\d bytes=\d+ -> (.*)", line).groups()
            executables[-1]["representations"][name] = path
    return executables


def compile_once(args, root, iga, tools):
    out = root
    out.mkdir(parents=True)
    for stage, entry in (("vert", "vs_main"), ("frag", "fs_main")):
        run([tools["spv"], entry, str(HERE / "triangle.wgsl"), str(out / f"triangle.{stage}.spv")])
    env = dict(os.environ, VK_DRIVER_FILES=args.icd, MESA_SHADER_CACHE_DISABLE="true")
    text = run([tools["dump"], str(out / "triangle.vert.spv"), str(out / "triangle.frag.spv"), str(out)], env=env)
    executables = parse_dump(text)
    cache = (out / "pipeline_cache.bin").read_bytes()
    bins = list(cache_shader_bins(cache))
    vertex = [kernel for stage, kernel in bins if stage == STAGE_VERTEX]
    fragment = [kernel for stage, kernel in bins if stage == STAGE_FRAGMENT]
    if len(vertex) != 1 or len(fragment) != 1:
        raise SystemExit(f"expected one vertex and one fragment binary in the cache, found {len(vertex)}/{len(fragment)}")
    by_name = {e["name"]: e for e in executables}
    stages = {}

    def mesa_ops(executable):
        asm = Path(executable["representations"]["GEN Assembly"]).read_text().replace("\0", "")
        return [opcode_of_mesa(line) for line in asm.splitlines() if line.strip() and not line.startswith(" ")
                and not line.lstrip().startswith(("urb", "render"))]

    def check(name, kernel, executable):
        lines, size = iga_decode(iga, kernel, out)
        expected = mesa_ops(executable)
        ours = [opcode_of_iga(line) for line in lines]
        normalize = lambda ops: [op.replace("sendc", "send") for op in ops]
        if size == 0 or normalize(ours) != normalize(expected):
            raise SystemExit(f"{name}: IGA decode does not match the driver's assembly\nmesa={expected}\niga={ours}")
        # The driver's statistic does not count sync instructions.
        if str(sum(op != "sync" for op in ours)) != executable["stats"]["Instruction Count"]:
            raise SystemExit(f"{name}: instruction count differs from the driver's statistic")
        return lines, size

    lines, size = check("vertex", vertex[0], by_name["vertex"])
    stages["vertex"] = {"code": vertex[0][:size], "tail": vertex[0][size:], "asm": lines,
                        "executable": by_name["vertex"]}
    kernel = fragment[0]
    simd8, simd16 = by_name["SIMD8 fragment"], by_name["SIMD16 fragment"]
    split = None
    for offset in range(8, len(kernel), 8):
        first, _ = iga_decode(iga, kernel[:offset], out)
        if counted(first) == int(simd8["stats"]["Instruction Count"]):
            rest, _ = iga_decode(iga, kernel[offset:], out)
            if counted(rest) >= int(simd16["stats"]["Instruction Count"]):
                split = offset
                break
    if split is None:
        raise SystemExit("could not split the SIMD8 and SIMD16 fragment kernels")
    # The SIMD16 kernel starts at the next 64-byte boundary after SIMD8, if there is one.
    for start in range(split, len(kernel), 8):
        lines16, size16 = iga_decode(iga, kernel[start:], out)
        if counted(lines16) == int(simd16["stats"]["Instruction Count"]) and start % 64 == 0:
            break
    else:
        raise SystemExit("SIMD16 fragment kernel not found")
    for name, executable, begin, end in (("fragment SIMD8", simd8, 0, start), ("fragment SIMD16", simd16, start, len(kernel))):
        lines, size = check(name, kernel[begin:end], executable)
        stages[name] = {"code": kernel[begin:begin + size], "tail": kernel[begin + size:end], "asm": lines,
                        "executable": executable, "offset": begin}
    return stages, executables, text, cache


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, default=HERE.parent.parent / "target/triangle-bake")
    parser.add_argument("--icd", default="/usr/share/vulkan/icd.d/intel_icd.json")
    parser.add_argument("--vulkan-include")
    parser.add_argument("--cargo", default=os.environ.get("CARGO_BAKE", "cargo +nightly-2026-07-10"))
    args = parser.parse_args()
    iga = find_iga()
    include = vulkan_include(args.vulkan_include)
    args.out.mkdir(parents=True, exist_ok=True)
    tools_dir = args.out / "tools"
    tools_dir.mkdir(exist_ok=True)
    # Outside the repository, so its TRUEOS-oriented build-std config does not apply.
    run([*args.cargo.split(), "build", "--release", "--offline", "--manifest-path", str(HERE / "spv/Cargo.toml"),
         "--target-dir", str(tools_dir / "spv-target")], cwd="/")
    tools = {"spv": str(tools_dir / "spv-target/release/wgsl-spv"), "dump": str(tools_dir / "pipeline_dump")}
    run(["gcc", "-O1", "-Wall", f"-I{include}", str(HERE / "pipeline_dump.c"), "-o", tools["dump"], "-l:libvulkan.so.1"])
    with tempfile.TemporaryDirectory(prefix="triangle-bake-") as scratch:
        first = compile_once(args, Path(scratch) / "first", iga, tools)
        second = compile_once(args, Path(scratch) / "second", iga, tools)
        for name in first[0]:
            if first[0][name]["code"] != second[0][name]["code"]:
                raise SystemExit(f"{name}: compile is not reproducible")
        stages, executables, dump_text, cache = first
        spirv = {stage: (Path(scratch) / "first" / f"triangle.{stage}.spv").read_bytes() for stage in ("vert", "frag")}
        push_map = Path(stages["vertex"]["executable"]["representations"]["Shader push map"]).read_text()
        device = re.search(r"device: (.*)", dump_text).group(1)
        final = args.out / "artifacts"
        if final.exists():
            shutil.rmtree(final)
        final.mkdir()
        manifest = {
            "source": {"triangle.wgsl": sha256((HERE / "triangle.wgsl").read_bytes())},
            "spirv_sha256": {stage: sha256(data) for stage, data in spirv.items()},
            "device": device,
            "isa_platform": PLATFORM,
            "tools": {
                "mesa": run(["dpkg-query", "-W", "-f=${Version}", "mesa-vulkan-drivers"]).strip(),
                "libvulkan_intel_sha256": sha256(Path("/usr/lib/x86_64-linux-gnu/libvulkan_intel.so").read_bytes()),
                "iga": (lambda r: (r.stdout + r.stderr).splitlines()[0])(subprocess.run([iga, "--help"], text=True, capture_output=True)),
                "naga": re.search(r'name = "naga"\nversion = "([^"]+)"', (HERE / "spv/Cargo.lock").read_text()).group(1),
            },
            "vertex_push_map": push_map.replace("\0", "").strip(),
            "stages": {},
        }
        for name, stage in stages.items():
            slug = name.replace(" ", ".").lower()
            (final / f"triangle.{slug}.bin").write_bytes(stage["code"])
            (final / f"triangle.{slug}.asm").write_text("\n".join(stage["asm"]) + "\n")
            manifest["stages"][name] = {
                "bytes": len(stage["code"]),
                "sha256": sha256(stage["code"]),
                "cache_tail_hex": stage["tail"].hex(),
                "decoded_instructions": len(stage["asm"]),
                "driver_statistics": stage["executable"]["stats"],
            }
        (final / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"baked {len(stages)} stages for {device} into {final}")
    for name, entry in manifest["stages"].items():
        print(f"  {name}: {entry['bytes']} bytes, {entry['decoded_instructions']} decoded instructions, sha256 {entry['sha256'][:16]}")


if __name__ == "__main__":
    sys.exit(main())
