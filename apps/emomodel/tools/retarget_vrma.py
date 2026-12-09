"""Convert the official VRMA Motion Pack for private EmoModel playback."""
import argparse
import json
import math
from pathlib import Path
import struct
import zipfile

AVATAR = Path(__file__).resolve().parent.parent / 'assets/AvatarSample_B.glb'
IDENTITY = (0., 0., 0., 1.)
SIZES = {'SCALAR': 1, 'VEC3': 3, 'VEC4': 4}


def read_glb(contents):
    magic, version, total, json_size, json_tag = struct.unpack_from('<4sIII4s', contents)
    assert (magic, version, total, json_tag) == (b'glTF', 2, len(contents), b'JSON')
    document = json.loads(contents[20:20 + json_size])
    bin_size, bin_tag = struct.unpack_from('<I4s', contents, 20 + json_size)
    assert bin_tag == b'BIN\0' and bin_size + 28 + json_size == total
    return document, memoryview(contents)[28 + json_size:]


def keys(document, binary, index):
    accessor = document['accessors'][index]
    view = document['bufferViews'][accessor['bufferView']]
    assert accessor['componentType'] == 5126 and view['buffer'] == 0
    count = SIZES[accessor['type']]
    stride = view.get('byteStride', count * 4)
    offset = view.get('byteOffset', 0) + accessor.get('byteOffset', 0)
    return [
        struct.unpack_from('<' + 'f' * count, binary, offset + frame * stride)
        for frame in range(accessor['count'])
    ]


def mul(a, b):
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return (
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    )


def unit(q):
    length = math.sqrt(sum(x * x for x in q))
    assert length > 0 and math.isfinite(length)
    return tuple(x / length for x in q)


def conj(q):
    x, y, z, w = q
    return -x, -y, -z, w


def retarget(number, pack, avatar):
    with zipfile.ZipFile(pack) as archive:
        src, src_binary = read_glb(archive.read(f'VRMA_MotionPack/vrma/VRMA_{number:02d}.vrma'))
    dst, dst_binary = read_glb(avatar.read_bytes())
    output = bytearray(dst_binary[:dst['buffers'][0]['byteLength']])
    motion, = src['animations']
    source_bones = {
        entry['node']: name
        for name, entry in src['extensions']['VRMC_vrm_animation']['humanoid']['humanBones'].items()
    }
    target_bones = dst['extras']['humanoidBones'].copy()
    for side in ('left', 'right'):
        target_bones[f'{side}ThumbMetacarpal'] = target_bones[f'{side}ThumbProximal']
        target_bones[f'{side}ThumbProximal'] = target_bones[f'{side}ThumbIntermediate']
    source_parents = {
        child: i for i, node in enumerate(src['nodes']) for child in node.get('children', [])
    }
    source_hips = src['nodes'][next(i for i, bone in source_bones.items() if bone == 'hips')]
    target_hips = dst['nodes'][target_bones['hips']]
    src_hip_pos = source_hips['translation']
    dst_hip_pos = target_hips['translation']
    scale = dst_hip_pos[1] / src_hip_pos[1]
    assert all(
        tuple(dst['nodes'][i].get('rotation', IDENTITY)) == IDENTITY
        for i in target_bones.values()
    )

    def source_world_joint(joint):
        if joint is None:
            return IDENTITY
        return mul(
            source_world_joint(source_parents.get(joint)),
            unit(src['nodes'][joint].get('rotation', IDENTITY)),
        )

    def append_accessor(values, kind):
        while len(output) % 4:
            output.append(0)
        start = len(output)
        output.extend(struct.pack('<' + 'f' * (len(values) * SIZES[kind]), *(x for row in values for x in row)))
        view = len(dst['bufferViews'])
        dst['bufferViews'].append({'buffer': 0, 'byteOffset': start, 'byteLength': len(output) - start})
        access = len(dst['accessors'])
        spec = {'bufferView': view, 'componentType': 5126, 'count': len(values), 'type': kind}
        if kind == 'SCALAR':
            spec.update(min=list(values[0]), max=list(values[-1]))
        dst['accessors'].append(spec)
        return access

    clip = {
        'name': 'Greeting',
        'samplers': [],
        'channels': [],
        'extras': {
            'source': 'https://booth.pm/en/items/5512385',
            'author': "pixiv Inc.'s VRoid Project",
            'description': f'VRMA_{number:02d}, retargeted for local testing',
        },
    }
    durations = []
    for channel in motion['channels']:
        target = channel['target']
        node, path = target['node'], target['path']
        bone = source_bones.get(node)
        if bone not in target_bones:
            continue
        sampler = motion['samplers'][channel['sampler']]
        assert sampler.get('interpolation', 'LINEAR') == 'LINEAR'
        times = keys(src, src_binary, sampler['input'])
        vals = keys(src, src_binary, sampler['output'])
        assert len(times) == len(vals) and all(a[0] < b[0] for a, b in zip(times, times[1:]))
        durations.append(times[-1][0])
        if path == 'translation':
            assert bone == 'hips' and source_world_joint(source_parents.get(node)) == IDENTITY
            signs = (-1., 1., -1.)
            values = [
                tuple(d + sign * scale * (v - s) for d, sign, v, s in zip(dst_hip_pos, signs, value, src_hip_pos))
                for value in vals
            ]
            kind = 'VEC3'
        else:
            assert path == 'rotation'
            parent_rest = source_world_joint(source_parents.get(node))
            inv_world_rest = conj(unit(source_world_joint(node)))
            values = []
            for val in vals:
                x, y, z, w = unit(mul(mul(parent_rest, val), inv_world_rest))
                value = (-x, y, -z, w)
                if values and sum(a * b for a, b in zip(values[-1], value)) < 0.:
                    value = tuple(-v for v in value)
                values.append(value)
            kind = 'VEC4'
        times_id = append_accessor(times, 'SCALAR')
        values_id = append_accessor(values, kind)
        clip['channels'].append({
            'sampler': len(clip['samplers']),
            'target': {'node': target_bones[bone], 'path': path},
        })
        clip['samplers'].append({'input': times_id, 'output': values_id, 'interpolation': 'LINEAR'})
    assert len(clip['channels']) == 53 and len({(c['target']['node'], c['target']['path']) for c in clip['channels']}) == 53
    assert max(durations) == max(keys(src, src_binary, s['input'])[-1][0] for s in motion['samplers'])
    dst['animations'] = [clip]
    dst['buffers'][0]['byteLength'] = len(output)
    encoded = json.dumps(dst, ensure_ascii=False, separators=(',', ':')).encode()
    encoded += b' ' * (-len(encoded) % 4)
    return (
        struct.pack('<4sIII4s', b'glTF', 2, 28 + len(encoded) + len(output), len(encoded), b'JSON')
        + encoded
        + struct.pack('<I4s', len(output), b'BIN\0')
        + output
    ), max(durations)


def main():
    if not __debug__:
        raise RuntimeError('Run without Python optimization so input checks remain enabled')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('pack', type=Path, help='official VRMA_MotionPack.zip')
    parser.add_argument('output', type=Path, help='private directory for 01.glb through 07.glb')
    parser.add_argument('--avatar', type=Path, default=AVATAR, help='EmoModel avatar GLB')
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    paths = [args.output / f'{number:02d}.glb' for number in range(1, 8)]
    for path in paths:
        if path.exists():
            raise FileExistsError(f'refusing to overwrite {path}')
    for number in range(1, 8):
        generated, duration = retarget(number, args.pack, args.avatar)
        path = paths[number - 1]
        with path.open('xb') as output:
            output.write(generated)
        print(f'{path.name} {duration:.9f}s {len(generated)} bytes')


if __name__ == '__main__':
    main()
