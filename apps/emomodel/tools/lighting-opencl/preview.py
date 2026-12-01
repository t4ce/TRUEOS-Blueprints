#!/usr/bin/env python3
"""Render a fixed Emomodel pose on a host OpenCL GPU for lighting comparison."""

import argparse
from array import array
import ctypes as cl
import json
from math import ceil, floor
from pathlib import Path
import struct
from time import perf_counter

from PIL import Image, ImageChops, ImageDraw


HERE = Path(__file__).resolve().parent
ASSETS = HERE.parent.parent / "assets"
EXTENT = 512
TILE = 16
TEXTURE_SIZE = 1024
PTR = cl.c_void_p
UINT = cl.c_uint
SIZE = cl.c_size_t
GPU = 1 << 2
READ_ONLY_COPY = (1 << 2) | (1 << 5)
WRITE_ONLY = 1 << 1


def opencl_api():
    api = cl.CDLL("libOpenCL.so.1")
    functions = {
        "clGetPlatformIDs": (cl.c_int, UINT, PTR, PTR),
        "clGetDeviceIDs": (cl.c_int, PTR, cl.c_uint64, UINT, PTR, PTR),
        "clGetDeviceInfo": (cl.c_int, PTR, UINT, SIZE, PTR, PTR),
        "clCreateContext": (PTR, PTR, UINT, PTR, PTR, PTR, PTR),
        "clCreateCommandQueue": (PTR, PTR, PTR, cl.c_uint64, PTR),
        "clCreateProgramWithSource": (PTR, PTR, UINT, PTR, PTR, PTR),
        "clBuildProgram": (cl.c_int, PTR, UINT, PTR, cl.c_char_p, PTR, PTR),
        "clGetProgramBuildInfo": (cl.c_int, PTR, PTR, UINT, SIZE, PTR, PTR),
        "clCreateKernel": (PTR, PTR, cl.c_char_p, PTR),
        "clCreateBuffer": (PTR, PTR, cl.c_uint64, SIZE, PTR, PTR),
        "clSetKernelArg": (cl.c_int, PTR, UINT, SIZE, PTR),
        "clEnqueueNDRangeKernel": (cl.c_int, PTR, PTR, UINT, PTR, PTR, PTR, UINT, PTR, PTR),
        "clEnqueueReadBuffer": (cl.c_int, PTR, PTR, UINT, SIZE, SIZE, PTR, UINT, PTR, PTR),
    }
    for kind in ("MemObject", "Kernel", "Program", "CommandQueue", "Context"):
        functions[f"clRelease{kind}"] = (cl.c_int, PTR)
    for name, (result, *args) in functions.items():
        function = getattr(api, name)
        function.restype, function.argtypes = result, args
    return api


def checked(result, operation):
    if result != 0:
        raise RuntimeError(f"{operation} returned OpenCL error {result}")


def opencl_device(api):
    count = UINT()
    checked(api.clGetPlatformIDs(0, None, cl.byref(count)), "Enumerate platforms")
    platforms = (PTR * count.value)()
    checked(api.clGetPlatformIDs(count, platforms, None), "Read platforms")
    for platform in platforms:
        device = PTR()
        if api.clGetDeviceIDs(platform, GPU, 1, cl.byref(device), None) == 0:
            name = cl.create_string_buffer(256)
            checked(api.clGetDeviceInfo(device, 0x102B, len(name), name, None), "Read device name")
            return device, name.value.decode()
    raise RuntimeError("The configured OpenCL platforms expose no GPU")


def read_glb():
    data = (ASSETS / "AvatarSample_B.glb").read_bytes()
    if data[:8] != b"glTF\x02\x00\x00\x00":
        raise ValueError("Expected a binary glTF v2 asset")
    json_size = struct.unpack_from("<I", data, 12)[0]
    return json.loads(data[20 : 20 + json_size]), memoryview(data)[28 + json_size :]


def read_accessor(asset, blob, index):
    accessor = asset["accessors"][index]
    view = asset["bufferViews"][accessor["bufferView"]]
    count = {"SCALAR": 1, "VEC2": 2, "VEC3": 3}[accessor["type"]]
    code = {5123: "H", 5125: "I", 5126: "f"}[accessor["componentType"]]
    reader = struct.Struct("<" + code * count)
    start = view.get("byteOffset", 0) + accessor.get("byteOffset", 0)
    stride = view.get("byteStride", reader.size)
    return [reader.unpack_from(blob, start + i * stride) for i in range(accessor["count"])]


def pixel(position):
    x, y, z = position
    return (0.5 - x / 0.30) * EXTENT, (0.5 - (y - 1.405) / 0.30) * EXTENT, z


def tangent_basis(positions, uv):
    a, b, c = positions
    (u0, v0), (u1, v1), (u2, v2) = uv
    du1, dv1, du2, dv2 = u1 - u0, v1 - v0, u2 - u0, v2 - v0
    determinant = du1 * dv2 - du2 * dv1
    if abs(determinant) < 1e-10:
        return (0, 0, 0), (0, 0, 0)
    tangent = tuple(((j - i) * dv2 - (k - i) * dv1) / determinant for i, j, k in zip(a, b, c))
    bitangent = tuple(((k - i) * du1 - (j - i) * du2) / determinant for i, j, k in zip(a, b, c))
    return tangent, bitangent


def render_geometry():
    asset, blob = read_glb()
    tiles_across = EXTENT // TILE
    tiles = [[] for _ in range(tiles_across**2)]
    triangles = array("f")
    for mesh in asset["meshes"]:
        for primitive in mesh["primitives"]:
            material = primitive["material"]
            if material == 5:
                continue
            attributes = primitive["attributes"]
            positions = read_accessor(asset, blob, attributes["POSITION"])
            normals = read_accessor(asset, blob, attributes["NORMAL"])
            texcoords = read_accessor(asset, blob, attributes["TEXCOORD_0"])
            indices = [i for (i,) in read_accessor(asset, blob, primitive["indices"])]
            for i, j, k in zip(*[iter(indices)] * 3, strict=True):
                world = positions[i], positions[j], positions[k]
                screen = tuple(map(pixel, world))
                (ax, ay, _), (bx, by, _), (cx, cy, _) = screen
                if abs((bx - ax) * (cy - ay) - (by - ay) * (cx - ax)) < 1e-8:
                    continue
                first_x = max(0, floor(min(ax, bx, cx) / TILE))
                last_x = min(tiles_across, ceil(max(ax, bx, cx) / TILE))
                first_y = max(0, floor(min(ay, by, cy) / TILE))
                last_y = min(tiles_across, ceil(max(ay, by, cy) / TILE))
                if first_x >= last_x or first_y >= last_y:
                    continue
                triangle = len(triangles) // 40
                for y in range(first_y, last_y):
                    for x in range(first_x, last_x):
                        tiles[y * tiles_across + x].append(triangle)
                uv = texcoords[i], texcoords[j], texcoords[k]
                tangent, bitangent = tangent_basis(world, uv)
                for point in screen:
                    triangles.extend((*point, material))
                for vertex in (i, j, k):
                    triangles.extend((*normals[vertex], 0))
                triangles.extend((*uv[0], *uv[1], *uv[2], 0, 0, *tangent, 0, *bitangent, 0))
    ranges = array("i", [0])
    tile_triangles = array("i")
    for tile in tiles:
        tile_triangles.extend(tile)
        ranges.append(len(tile_triangles))
    return triangles.tobytes(), ranges.tobytes(), tile_triangles.tobytes()


def texture(name):
    with Image.open(ASSETS / name) as image:
        return image.convert("RGBA").resize((TEXTURE_SIZE, TEXTURE_SIZE), Image.Resampling.BILINEAR).tobytes()


def render_images():
    api = opencl_api()
    device, name = opencl_device(api)
    print(f"OpenCL GPU: {name}")
    error = cl.c_int()
    error_ptr = cl.byref(error)
    resources = []

    def own(kind, handle):
        checked(error.value, f"Create {kind}")
        resources.append((kind, handle))
        return handle

    try:
        context = own("Context", api.clCreateContext(None, 1, cl.byref(device), None, None, error_ptr))
        queue = own("CommandQueue", api.clCreateCommandQueue(context, device, 0, error_ptr))
        source = cl.c_char_p((HERE / "face_light.cl").read_bytes())
        program = own("Program", api.clCreateProgramWithSource(context, 1, cl.byref(source), None, error_ptr))
        result = api.clBuildProgram(program, 1, cl.byref(device), b"-cl-std=CL1.2", None, None)
        if result != 0:
            detail = cl.create_string_buffer(8192)
            api.clGetProgramBuildInfo(program, device, 0x1183, len(detail), detail, None)
            raise RuntimeError(f"OpenCL build failed ({result}): {detail.value.decode()}")
        kernel = own("Kernel", api.clCreateKernel(program, b"face_light", error_ptr))
        inputs = (*render_geometry(), texture("AvatarSample_B-face-base-color-4096.png"),
                  texture("AvatarSample_B-face-normal-1024.png"))
        buffers = [own("MemObject", api.clCreateBuffer(context, READ_ONLY_COPY, len(data),
                   cl.cast(cl.c_char_p(data), PTR), error_ptr)) for data in inputs]
        output = cl.create_string_buffer(EXTENT * EXTENT * 4)
        buffers.append(own("MemObject", api.clCreateBuffer(context, WRITE_ONLY, len(output), None, error_ptr)))
        dims = (SIZE * 2)(EXTENT, EXTENT)
        modes = ((0., 0.56), (0.35, 0.56), (0.35, -0.56))
        images = []
        for normal_strength, light_x in modes:
            inputs = [*(PTR(handle) for handle in buffers), cl.c_int(EXTENT), cl.c_int(TEXTURE_SIZE),
                      cl.c_float(normal_strength), cl.c_float(light_x)]
            for i, value in enumerate(inputs):
                checked(api.clSetKernelArg(kernel, i, cl.sizeof(value), cl.byref(value)), f"Bind argument {i}")
            start = perf_counter()
            checked(api.clEnqueueNDRangeKernel(queue, kernel, 2, None, dims, None, 0, None, None), "Enqueue draw")
            checked(api.clEnqueueReadBuffer(queue, buffers[-1], 1, 0, len(output), output,
                                           0, None, None), "Read pixels")
            elapsed_ms = (perf_counter() - start) * 1000
            print(f"Normal strength {normal_strength:g}, horizontal light {light_x:+.2f}: {elapsed_ms:.2f} ms with readback")
            images.append(Image.frombytes("RGBA", (EXTENT, EXTENT), output.raw).convert("RGB"))
        return images
    finally:
        for kind, resource in reversed(resources):
            getattr(api, f"clRelease{kind}")(resource)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="Comparison PNG path")
    args = parser.parse_args()
    images = render_images()
    normal_change = ImageChops.difference(images[0], images[1])
    light_change = ImageChops.difference(images[1], images[2])
    for label, change in (("Normal map", normal_change), ("Light direction", light_change)):
        rgb = change.tobytes()
        pixels = sum(bool(r or g or b) for r, g, b in zip(rgb[0::3], rgb[1::3], rgb[2::3], strict=True))
        if pixels == 0:
            raise RuntimeError(f"{label} produced no pixel changes")
        print(f"{label}: {pixels} changed pixels")
    titles = ("Interpolated normals", "Face normal map", "Face normal map, light moved")
    comparison = Image.new("RGB", (EXTENT * len(images), EXTENT + 32), "#162431")
    labels = ImageDraw.Draw(comparison)
    for i, (image, title) in enumerate(zip(images, titles, strict=True)):
        x = i * EXTENT
        labels.text((x + 12, 9), title, fill="white")
        comparison.paste(image, (x, 32))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    comparison.save(args.output)
    print(args.output)


if __name__ == "__main__":
    main()
