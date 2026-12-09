// The shared vertex-color shader is authenticated by the kernel on load.
#[cfg(target_os = "trueos")]
#[used]
#[unsafe(link_section = ".trueos.shaders")]
static VERTEX_COLOR_SHADER: [u8; include_bytes!("../assets/vertex-color.apshader").len()] =
    *include_bytes!("../assets/vertex-color.apshader");
