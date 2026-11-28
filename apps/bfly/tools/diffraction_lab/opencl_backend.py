"""Dispatch the shared diffraction material through a Linux OpenCL ICD."""

import ctypes as C
from pathlib import Path


Int = C.c_int32
UInt = C.c_uint32
ULong = C.c_uint64
Size = C.c_size_t
Handle = C.c_void_p
Source = C.c_char_p

CL_DEVICE_NOT_FOUND = -1
CL_PLATFORM_NOT_FOUND_KHR = -1001
CL_DEVICE_TYPE_GPU = 1 << 2
CL_DEVICE_TYPE_ALL = 0xFFFFFFFF
CL_DEVICE_AVAILABLE = 0x1027
CL_DEVICE_COMPILER_AVAILABLE = 0x1028
CL_DEVICE_NAME = 0x102B
CL_CONTEXT_PLATFORM = 0x1084
CL_QUEUE_PROFILING_ENABLE = 1 << 1
CL_MEM_WRITE_ONLY = 1 << 1
CL_PROGRAM_BUILD_LOG = 0x1183
CL_PROFILING_COMMAND_START = 0x1282
CL_PROFILING_COMMAND_END = 0x1283


class OpenCLUnavailable(RuntimeError):
    """The host has no suitable OpenCL device or loader."""


def _load_opencl():
    try:
        library = C.CDLL("libOpenCL.so.1")
    except OSError as error:
        raise OpenCLUnavailable("OpenCL loader libOpenCL.so.1 is unavailable") from error

    signatures = {
        "GetPlatformIDs": (Int, UInt, Handle, Handle),
        "GetDeviceIDs": (Int, Handle, ULong, UInt, Handle, Handle),
        "GetDeviceInfo": (Int, Handle, UInt, Size, Handle, Handle),
        "CreateContext": (Handle, Handle, UInt, Handle, Handle, Handle, Handle),
        "CreateCommandQueue": (Handle, Handle, Handle, ULong, Handle),
        "CreateProgramWithSource": (Handle, Handle, UInt, C.POINTER(Source), Handle, Handle),
        "BuildProgram": (Int, Handle, UInt, Handle, Source, Handle, Handle),
        "GetProgramBuildInfo": (Int, Handle, Handle, UInt, Size, Handle, Handle),
        "CreateKernel": (Handle, Handle, Source, Handle),
        "CreateBuffer": (Handle, Handle, ULong, Size, Handle, Handle),
        "SetKernelArg": (Int, Handle, UInt, Size, Handle),
        "EnqueueNDRangeKernel": (Int, Handle, Handle, UInt, Handle, Handle, Handle, UInt, Handle, Handle),
        "EnqueueReadBuffer": (Int, Handle, Handle, UInt, Size, Size, Handle, UInt, Handle, Handle),
        "GetEventProfilingInfo": (Int, Handle, UInt, Size, Handle, Handle),
    }
    for kind in ("MemObject", "Kernel", "Program", "CommandQueue", "Context", "Event"):
        signatures["Release" + kind] = (Int, Handle)

    for name, (result, *params) in signatures.items():
        function = getattr(library, "cl" + name)
        function.restype = result
        function.argtypes = params
    return library


def _check(status, operation):
    if status != 0:
        raise RuntimeError(f"{operation} failed with OpenCL status {status}")


def _info_text(query, *params):
    length = Size()
    _check(query(*params, 0, None, C.byref(length)), query.__name__)
    data = C.create_string_buffer(length.value)
    _check(query(*params, length, data, None), query.__name__)
    return data.value.decode(errors="replace").strip()


def _find_device(library):
    count = UInt()
    status = library.clGetPlatformIDs(0, None, C.byref(count))
    if status == CL_PLATFORM_NOT_FOUND_KHR or (status == 0 and not count.value):
        raise OpenCLUnavailable("No OpenCL platform is visible to the ICD loader")
    _check(status, "clGetPlatformIDs")
    platforms = (Handle * count.value)()
    _check(library.clGetPlatformIDs(count, platforms, None), "clGetPlatformIDs")

    for device_type in (CL_DEVICE_TYPE_GPU, CL_DEVICE_TYPE_ALL):
        for platform in platforms:
            status = library.clGetDeviceIDs(platform, device_type, 0, None, C.byref(count))
            if status == CL_DEVICE_NOT_FOUND:
                continue
            _check(status, "clGetDeviceIDs")
            devices = (Handle * count.value)()
            if not devices:
                continue
            _check(library.clGetDeviceIDs(platform, device_type, count, devices, None), "clGetDeviceIDs")
            for device in devices:
                available = UInt()
                compiler = UInt()
                _check(library.clGetDeviceInfo(device, CL_DEVICE_AVAILABLE, C.sizeof(available),
                                               C.byref(available), None), "clGetDeviceInfo")
                _check(library.clGetDeviceInfo(device, CL_DEVICE_COMPILER_AVAILABLE, C.sizeof(compiler),
                                               C.byref(compiler), None), "clGetDeviceInfo")
                if available.value and compiler.value:
                    return platform, device
    raise OpenCLUnavailable("No available OpenCL device has a source compiler")


def _program_source(material_source):
    template = Path(__file__).with_name("opencl_render.cl").read_text(encoding="utf-8")
    prelude, wrapper = template.split("// MATERIAL_SOURCE\n", 1)
    wrapper_line = prelude.count("\n") + 2
    return (f'{prelude}#line 1 "diffraction_material.glsl"\n{material_source}\n'
            f'#line {wrapper_line} "opencl_render.cl"\n{wrapper}').encode()


class OpenCLRenderer:
    def __init__(self, material_source: str):
        self.library = _load_opencl()
        self.context = self.queue = self.program = self.kernel = self.buffer = None
        self.pixels = None
        self.buffer_size = 0
        platform, device = _find_device(self.library)
        self.device_name = _info_text(self.library.clGetDeviceInfo, device, CL_DEVICE_NAME)
        target = Handle(device)
        properties = (C.c_ssize_t * 3)(CL_CONTEXT_PLATFORM, platform, 0)
        source = (Source * 1)(_program_source(material_source))
        status = Int()

        try:
            self.context = self.library.clCreateContext(properties, 1, C.byref(target),
                                                        None, None, C.byref(status))
            _check(status.value, "clCreateContext")
            self.queue = self.library.clCreateCommandQueue(self.context, device,
                                                            CL_QUEUE_PROFILING_ENABLE, C.byref(status))
            _check(status.value, "clCreateCommandQueue")
            self.program = self.library.clCreateProgramWithSource(self.context, 1, source,
                                                                  None, C.byref(status))
            _check(status.value, "clCreateProgramWithSource")
            build_status = self.library.clBuildProgram(self.program, 1, C.byref(target),
                                                       b"-cl-std=CL1.2 -cl-single-precision-constant", None, None)
            if build_status != 0:
                build_log = _info_text(self.library.clGetProgramBuildInfo, self.program, device, CL_PROGRAM_BUILD_LOG)
                raise RuntimeError(f"OpenCL could not compile the diffraction material ({build_status})\n{build_log}")
            self.kernel = self.library.clCreateKernel(self.program, b"render_diffraction", C.byref(status))
            _check(status.value, "clCreateKernel")
        except Exception:
            self.close()
            raise

    def _ensure_buffer(self, size):
        if size == self.buffer_size:
            return
        pixels = C.create_string_buffer(size)
        status = Int()
        buffer = self.library.clCreateBuffer(self.context, CL_MEM_WRITE_ONLY, size, None, C.byref(status))
        _check(status.value, "clCreateBuffer")
        if self.buffer:
            self.library.clReleaseMemObject(self.buffer)
        self.buffer = buffer
        self.pixels = pixels
        self.buffer_size = size

    def render(self, width: int, height: int, yaw: float, pitch: float,
               strength: float, effort: int) -> tuple[bytes, float]:
        """Return top-down RGBA8 and kernel execution time in milliseconds."""
        if not self.kernel:
            raise RuntimeError("The OpenCL renderer is closed")
        if width < 1 or height < 1:
            raise ValueError("Render width and height must be positive")
        self._ensure_buffer(width * height * 4)
        arguments = (Handle(self.buffer), Int(width), Int(height), C.c_float(yaw),
                     C.c_float(pitch), C.c_float(strength), Int(effort))
        for index, argument in enumerate(arguments):
            _check(self.library.clSetKernelArg(self.kernel, index, C.sizeof(argument), C.byref(argument)),
                   f"clSetKernelArg({index})")

        event = Handle()
        work_size = (Size * 2)(width, height)
        _check(self.library.clEnqueueNDRangeKernel(self.queue, self.kernel, 2, None, work_size,
                                                    None, 0, None, C.byref(event)), "clEnqueueNDRangeKernel")
        try:
            _check(self.library.clEnqueueReadBuffer(self.queue, self.buffer, 1, 0, self.buffer_size,
                                                    self.pixels, 0, None, None), "clEnqueueReadBuffer")
            started = self._profile(event, CL_PROFILING_COMMAND_START)
            ended = self._profile(event, CL_PROFILING_COMMAND_END)
            return self.pixels.raw, (ended - started) / 1_000_000
        finally:
            self.library.clReleaseEvent(event)

    def _profile(self, event, field):
        nanoseconds = ULong()
        _check(self.library.clGetEventProfilingInfo(event, field, C.sizeof(nanoseconds),
                                                    C.byref(nanoseconds), None), "clGetEventProfilingInfo")
        return nanoseconds.value

    def close(self):
        for attribute, release in (("buffer", "MemObject"), ("kernel", "Kernel"), ("program", "Program"),
                                   ("queue", "CommandQueue"), ("context", "Context")):
            handle = getattr(self, attribute)
            if handle:
                getattr(self.library, "clRelease" + release)(handle)
                setattr(self, attribute, None)
        self.pixels = None
        self.buffer_size = 0
