  async function decodeDance(clip) {
    const stride = 3 + clip.mapping.length * 4;
    const size = clip.frames * stride;
    const bytes = await decode(clip.track, Uint8Array);
    if (bytes.length !== size * 2) throw new Error("The dance motion has an invalid size.");
    const samples = new Int16Array(size);
    let offset = 0;
    for (let channel = 0; channel < stride; channel++) {
      let sample = 0;
      for (let index = channel; index < size; index += stride) {
        sample = (sample + (bytes[offset] | (bytes[offset + size] << 8))) & 0xffff;
        samples[index] = sample;
        offset++;
      }
    }
    return samples;
  }

  function transform(translation, [x, y, z, w], [sx, sy, sz] = [1, 1, 1]) {
    const n = 2 / (x*x + y*y + z*z + w*w);
    return [
      (1 - n*(y*y + z*z))*sx, n*(x*y + z*w)*sx, n*(x*z - y*w)*sx, 0,
      n*(x*y - z*w)*sy, (1 - n*(x*x + z*z))*sy, n*(y*z + x*w)*sy, 0,
      n*(x*z + y*w)*sz, n*(y*z - x*w)*sz, (1 - n*(x*x + y*y))*sz, 0,
      ...translation, 1,
    ];
  }

  function multiply(a, b) {
    const result = new Float32Array(16);
    for (let column = 0; column < 16; column += 4) {
      for (let row = 0; row < 4; row++) {
        result[column + row] = a[row] * b[column] + a[4 + row] * b[column + 1]
          + a[8 + row] * b[column + 2] + a[12 + row] * b[column + 3];
      }
    }
    return result;
  }

  function createDanceSkin({hips, legs, rest, joints, inverseBinds}) {
    const bind = [];
    const local = [];
    for (const [index, [parent, translation, rotation, scale]] of rest.entries()) {
      local[index] = transform(translation, rotation, scale);
      bind[index] = parent === null ? local[index] : multiply(bind[parent], local[index]);
    }
    const binds = inverseBinds.map(matrix => matrix.flat());
    const world = [];
    const rows = new Float32Array((joints.length + 4) * 12);
    const height = bind[hips][13];

    return function sample(clip, frame) {
      const stride = 3 + clip.mapping.length * 4;
      const start = frame * stride;
      const track = clip.samples;
      for (const [index, [parent]] of rest.entries()) {
        let matrix = parent === null ? local[index] : multiply(world[parent], local[index]);
        const offset = clip.offsets.get(index);
        if (offset !== undefined) {
          const rotation = track.subarray(start + offset, start + offset + 4);
          const rotated = multiply(transform([0, 0, 0], rotation), bind[index]);
          rotated.set(matrix.slice(12), 12);
          matrix = rotated;
        }
        if (index === hips) {
          for (let axis = 0; axis < 3; axis++) matrix[12 + axis] += track[start + axis] * height / 10000;
        }
        world[index] = matrix;
      }
      for (const [slot, node] of joints.entries()) {
        const matrix = multiply(world[node], binds[slot]);
        for (let row = 0; row < 3; row++) {
          rows.set([matrix[row], matrix[4 + row], matrix[8 + row], matrix[12 + row]], slot * 12 + row * 4);
        }
      }
      // Use the reel's linear knee skinning with its shared bind weights.
      for (const [side, [upper, lower]] of legs.entries()) {
        const helper = (joints.length + side * 2) * 12;
        for (let index = 0; index < 12; index++) {
          rows[helper + index] = (rows[upper * 12 + index] + rows[lower * 12 + index]) * 0.5;
          rows[helper + index + 12] = rows[lower * 12 + index];
        }
      }
      return { rows, center: [world[hips][12], 0.91, world[hips][14]] };
    };
  }
