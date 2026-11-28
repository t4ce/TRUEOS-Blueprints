// Fast (Fake Diffraction) from BlenderGuru_DiffractionGrating_3Solutions.blend.
#ifdef __OPENCL_C_VERSION__
#define DIFFRACTION_CONSTANT __constant
#define DIFFRACTION_ARRAY_START(size) {
#define DIFFRACTION_ARRAY_END }
#define DIFFRACTION_ABS fabs
#define DIFFRACTION_INT(value) ((int)(value))
#else
#define DIFFRACTION_CONSTANT const
#define DIFFRACTION_ARRAY_START(size) vec4[size](
#define DIFFRACTION_ARRAY_END )
#define DIFFRACTION_ABS abs
#define DIFFRACTION_INT(value) int(value)
#endif

// Blender Cycles Wavelength node sampled in linear Rec.709 at 5 nm intervals.
// Four channels keep dynamic table lookups aligned on the NVIDIA OpenCL driver.
DIFFRACTION_CONSTANT vec4 diffractionSpectrum[81] = DIFFRACTION_ARRAY_START(81)
    vec4(0.00051444, 0.00000000, 0.00275722, 0.0),
    vec4(0.00069086, 0.00000000, 0.00444452, 0.0),
    vec4(0.00136359, 0.00000000, 0.00851522, 0.0),
    vec4(0.00248975, 0.00000000, 0.01533506, 0.0),
    vec4(0.00471238, 0.00000000, 0.02876280, 0.0),
    vec4(0.00766710, 0.00000000, 0.04668510, 0.0),
    vec4(0.01417671, 0.00000000, 0.08785355, 0.0),
    vec4(0.02499309, 0.00000000, 0.15727045, 0.0),
    vec4(0.04267193, 0.00000000, 0.27342913, 0.0),
    vec4(0.06620251, 0.00000000, 0.43998381, 0.0),
    vec4(0.08388960, 0.00000000, 0.58649457, 0.0),
    vec4(0.09110487, 0.00000000, 0.68663180, 0.0),
    vec4(0.08823252, 0.00000000, 0.73861873, 0.0),
    vec4(0.07680274, 0.00000000, 0.75295359, 0.0),
    vec4(0.05857307, 0.00000000, 0.74762321, 0.0),
    vec4(0.03550573, 0.00000000, 0.73468316, 0.0),
    vec4(0.00712254, 0.00000000, 0.70168048, 0.0),
    vec4(0.00000000, 0.00000000, 0.64049709, 0.0),
    vec4(0.00000000, 0.01382089, 0.53700972, 0.0),
    vec4(0.00000000, 0.04634929, 0.43102992, 0.0),
    vec4(0.00000000, 0.08011258, 0.33185834, 0.0),
    vec4(0.00000000, 0.11388538, 0.24603130, 0.0),
    vec4(0.00000000, 0.15020502, 0.17899053, 0.0),
    vec4(0.00000000, 0.19268195, 0.12757829, 0.0),
    vec4(0.00000000, 0.24305199, 0.08804933, 0.0),
    vec4(0.00000000, 0.30578467, 0.05613051, 0.0),
    vec4(0.00000000, 0.37348077, 0.02584524, 0.0),
    vec4(0.00000000, 0.44341266, 0.00000000, 0.0),
    vec4(0.00000000, 0.50548929, 0.00000000, 0.0),
    vec4(0.00000000, 0.54927349, 0.00000000, 0.0),
    vec4(0.00000000, 0.57874107, 0.00000000, 0.0),
    vec4(0.00000000, 0.59476280, 0.00000000, 0.0),
    vec4(0.00000000, 0.59882843, 0.00000000, 0.0),
    vec4(0.00000000, 0.59163916, 0.00000000, 0.0),
    vec4(0.00000000, 0.57415819, 0.00000000, 0.0),
    vec4(0.04741043, 0.54756123, 0.00000000, 0.0),
    vec4(0.15679160, 0.51211655, 0.00000000, 0.0),
    vec4(0.27493787, 0.46761850, 0.00000000, 0.0),
    vec4(0.39893106, 0.41561410, 0.00000000, 0.0),
    vec4(0.52472150, 0.35743949, 0.00000000, 0.0),
    vec4(0.64735258, 0.29525560, 0.00000000, 0.0),
    vec4(0.76029694, 0.23131277, 0.00000000, 0.0),
    vec4(0.85788059, 0.16881673, 0.00000000, 0.0),
    vec4(0.93488336, 0.11089338, 0.00000000, 0.0),
    vec4(0.98097998, 0.06120555, 0.00000000, 0.0),
    vec4(0.99883741, 0.01979443, 0.00000000, 0.0),
    vec4(0.98251718, 0.00000000, 0.00000000, 0.0),
    vec4(0.93767172, 0.00000000, 0.00000000, 0.0),
    vec4(0.86636567, 0.00000000, 0.00000000, 0.0),
    vec4(0.77052182, 0.00000000, 0.00000000, 0.0),
    vec4(0.66452092, 0.00000000, 0.00000000, 0.0),
    vec4(0.56455129, 0.00000000, 0.00000000, 0.0),
    vec4(0.46928117, 0.00000000, 0.00000000, 0.0),
    vec4(0.37971255, 0.00000000, 0.00000000, 0.0),
    vec4(0.29933125, 0.00000000, 0.00000000, 0.0),
    vec4(0.23148797, 0.00000000, 0.00000000, 0.0),
    vec4(0.17486334, 0.00000000, 0.00000000, 0.0),
    vec4(0.12866595, 0.00000000, 0.00000000, 0.0),
    vec4(0.09288274, 0.00000000, 0.00000000, 0.0),
    vec4(0.06764222, 0.00000000, 0.00000000, 0.0),
    vec4(0.04981821, 0.00000000, 0.00000000, 0.0),
    vec4(0.03505280, 0.00000000, 0.00000000, 0.0),
    vec4(0.02419185, 0.00000000, 0.00000000, 0.0),
    vec4(0.01684295, 0.00000000, 0.00000000, 0.0),
    vec4(0.01216023, 0.00000000, 0.00000000, 0.0),
    vec4(0.00864819, 0.00000000, 0.00000000, 0.0),
    vec4(0.00617822, 0.00000000, 0.00000000, 0.0),
    vec4(0.00435790, 0.00000000, 0.00000000, 0.0),
    vec4(0.00311961, 0.00000000, 0.00000000, 0.0),
    vec4(0.00214515, 0.00000000, 0.00000000, 0.0),
    vec4(0.00149550, 0.00000000, 0.00000000, 0.0),
    vec4(0.00104207, 0.00000000, 0.00000000, 0.0),
    vec4(0.00077825, 0.00000000, 0.00000000, 0.0),
    vec4(0.00052103, 0.00000000, 0.00000000, 0.0),
    vec4(0.00032482, 0.00000000, 0.00000000, 0.0),
    vec4(0.00019621, 0.00000000, 0.00000000, 0.0),
    vec4(0.00019621, 0.00000000, 0.00000000, 0.0),
    vec4(0.00012861, 0.00000000, 0.00000221, 0.0),
    vec4(0.00012861, 0.00000000, 0.00000221, 0.0),
    vec4(0.00012861, 0.00000000, 0.00000221, 0.0),
    vec4(0.00000000, 0.00000000, 0.00000000, 0.0)
DIFFRACTION_ARRAY_END;

vec3 diffractionWavelength(float wavelength)
{
    if (wavelength < 380.0 || wavelength >= 780.0) {
        return vec3(0.0, 0.0, 0.0);
    }
    float sampleIndex = (wavelength - 380.0) * 0.2;
    // The last interval can round up to 80 in single precision.
    int index = min(DIFFRACTION_INT(sampleIndex), 79);
    return mix(diffractionSpectrum[index].xyz, diffractionSpectrum[index + 1].xyz, sampleIndex - index);
}

// N, V and L are normalized surface normal and directions toward viewer and lamp.
// T is the grating tangent, optionally blended with the foil's bump normal.
vec3 fastDiffraction(vec3 N, vec3 T, vec3 V, vec3 L, int orders)
{
    // dot(cross(V, N), cross(N, T)) for a unit N.
    float viewAcrossGrooves = dot(V, N) * dot(N, T) - dot(V, T);
    float firstWavelength = DIFFRACTION_ABS(2000.0 * viewAcrossGrooves
                                          * (dot(L, N) + dot(N, V)));

    vec3 color = diffractionWavelength(firstWavelength);
    if (orders >= 2) {
        color += diffractionWavelength(firstWavelength * 0.5) * 0.35355339;
    }
    if (orders >= 3) {
        color += diffractionWavelength(firstWavelength / 3.0) * 0.19245009;
    }
    return color + dot(color, vec3(0.212639, 0.715169, 0.072193));
}
