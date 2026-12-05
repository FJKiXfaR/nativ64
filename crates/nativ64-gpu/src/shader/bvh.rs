//! The console's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`: what one ray against one 64-byte node of a bounding volume
//! hierarchy returns, and the node formats it reads.
//!
//! The instruction tests one ray against one node and returns four dwords. Traversal, the
//! stack, instance transforms, culling and the hit distance a program keeps are the program's
//! own code.
//!
//! A node pointer's low three bits are the node kind, the rest its byte offset in eight-byte
//! units: the node sits at `(pointer >> 3) << 6` past the descriptor's base address, which is
//! 40 bits in dword 0 and the low byte of dword 1 in 256-byte units. The 32-bit form takes a
//! 32-bit pointer; the 64-bit form a 64-bit one, and a program then uses one descriptor with
//! base 0 for every structure and adds `address >> 3` itself.
//!
//! | kind | node |
//! |---|---|
//! | 0-3 | triangle 0-3 of a triangle node |
//! | 4 | box node, 16-bit floats (64 bytes) |
//! | 5 | box node, 32-bit floats (128 bytes) |
//! | 6 | instance: not read by the instruction |
//! | 7 | procedural primitive: not read by the instruction |
//!
//! Box nodes hold four child pointers at bytes 0-15 (`0xffff_ffff`: no child) and four boxes,
//! each minimum x y z then maximum x y z: 16-bit floats from byte 16 (12 bytes a box), or
//! 32-bit floats from byte 16 (24 bytes a box, bytes 112-127 unread). The result is the
//! pointers of the children whose box the ray enters before its extent, nearest entry first
//! when the descriptor's box sort bit is set, `0xffff_ffff` for the rest.
//!
//! Triangle nodes hold five vertices of three 32-bit floats at bytes 0-59 and a dword at byte
//! 60 with one byte per triangle: bits 1:0 name the vertex barycentric I weighs, bits 3:2 the
//! one J weighs (an input triangle's second and third vertices; the first is the remaining
//! one). Triangle `k` of the node uses the node's vertices [`TRIANGLE_VERTICES`]`[k]`.
//!
//! With the descriptor's triangle return mode set the result is the hit distance's numerator,
//! its denominator, and the numerators of the weights of I and J over the same denominator. A
//! miss returns infinity, 1, 0, 0. The ray's extent is not tested for triangles.
//!
//! The formats and tests follow the public software emulation of this instruction in the
//! open-source Vulkan driver for this GPU family: the box test and its sorting network as
//! there, the triangle test the watertight one of Woop, Benthin and Wald, JCGT 2013. Not
//! settled by either: how the console rounds, which of two boxes entered at the same distance
//! comes first, what a ray exactly through an edge returns (here: a hit in both triangles of
//! the edge), and what kinds 6 and 7 return (here: all ones, as the hardware does).

/// The result dword for a box the ray misses, or for a child that is not there.
pub const NONE: u32 = 0xffff_ffff;

/// The node's vertices that make triangle 0-3, by the triangle's own vertex numbers 0-2.
pub const TRIANGLE_VERTICES: [[u32; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];

/// Descriptor dword 1: boxes are returned nearest first.
pub const BOX_SORT: u32 = 1 << 31;
/// Descriptor dword 3: triangles return the numerators of the weights of I and J.
pub const RETURN_BARYCENTRICS: u32 = 1 << 24;
/// Descriptor dword 3, bits 31:28: the descriptor's type, a ray-tracing structure.
pub const DESCRIPTOR_TYPE: u32 = 8;

/// The ray as the instruction takes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub extent: f32,
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    /// What the program computed as `1 / direction`.
    pub inverse: [f32; 3],
}

impl Ray {
    /// A ray whose inverse direction is the division a program computes.
    pub fn new(origin: [f32; 3], direction: [f32; 3], extent: f32) -> Self {
        Self {
            extent,
            origin,
            direction,
            inverse: direction.map(|d| 1.0 / d),
        }
    }
}

/// The kind of the node a pointer names.
pub fn kind(pointer: u64) -> u32 {
    (pointer & 7) as u32
}

/// The byte address of the node `pointer` names, for a descriptor whose first two dwords are
/// `word0` and `word1`.
pub fn node_address(word0: u32, word1: u32, pointer: u64) -> u64 {
    let base = (u64::from(word1 & 0xff) << 32 | u64::from(word0)) << 8;
    base.wrapping_add((pointer >> 3) << 6)
}

/// What the instruction returns for the node at `words` (its first 28 dwords; a 64-byte
/// node's dwords 16-27 are not read) named by a pointer of this `kind`, with box sorting as
/// `sort` says and the triangle return mode set.
pub fn intersect(words: &[u32; 28], kind: u32, ray: &Ray, sort: bool) -> [u32; 4] {
    match kind & 7 {
        4 => boxes(&children(words), &boxes16(words), ray, sort),
        5 => boxes(&children(words), &boxes32(words), ray, sort),
        k @ 0..=3 => triangle(&triangle_vertices(words, k), ray).map(f32::to_bits),
        // An instance or a procedural node: the instruction answers -1 in all four dwords and
        // the traversal handles the node itself.
        _ => [u32::MAX; 4],
    }
}

/// A box node's four child pointers.
pub fn children(words: &[u32; 28]) -> [u32; 4] {
    [words[0], words[1], words[2], words[3]]
}

/// The four boxes of a 16-bit box node: minimum x y z, maximum x y z.
pub fn boxes16(words: &[u32; 28]) -> [[f32; 6]; 4] {
    std::array::from_fn(|b| {
        std::array::from_fn(|k| {
            let half = 6 * b + k;
            half_to_f32((words[4 + half / 2] >> (16 * (half % 2))) as u16)
        })
    })
}

/// The four boxes of a 32-bit box node.
pub fn boxes32(words: &[u32; 28]) -> [[f32; 6]; 4] {
    std::array::from_fn(|b| std::array::from_fn(|k| f32::from_bits(words[4 + 6 * b + k])))
}

/// [`TRIANGLE_VERTICES`] of triangle `k` in four bits each, vertex 0 lowest (as the public
/// descriptions of the format give it: 0x210, 0x231, 0x432, 0x042).
pub fn vertex_map(k: u32) -> u32 {
    let v = TRIANGLE_VERTICES[(k & 3) as usize];
    v[0] | v[1] << 4 | v[2] << 8
}

/// The vertices of triangle `k` (0-3) of a triangle node, the first being the one neither
/// weight applies to, then the one I weighs, then the one J weighs.
pub fn triangle_vertices(words: &[u32; 28], k: u32) -> [[f32; 3]; 3] {
    let id = words[15] >> (8 * k);
    let (i, j) = (id & 3, id >> 2 & 3);
    // An id that names one vertex twice, or a vertex 3, is malformed: it reads what this
    // arithmetic lands on, a vertex of the node, as the emitted code does.
    let first = 3u32.wrapping_sub(i).wrapping_sub(j) & 3;
    [first, i, j].map(|n| {
        let vertex = (vertex_map(k) >> (4 * n) & 0xf) as usize;
        std::array::from_fn(|c| f32::from_bits(words[3 * vertex + c]))
    })
}

/// The box test: the child pointers of the boxes the ray enters, `NONE` for the others,
/// sorted by entry distance when `sort` and in child order otherwise.
pub fn boxes(children: &[u32; 4], boxes: &[[f32; 6]; 4], ray: &Ray, sort: bool) -> [u32; 4] {
    // An infinite inverse, from a direction component of 0, would turn an origin exactly on a
    // box's face into a NaN: the bound is the largest finite float instead, so the product is
    // a signed infinity and the slab test still decides.
    let inverse = ray.inverse.map(|x| x.max(-f32::MAX).min(f32::MAX));
    let mut ids = [NONE; 4];
    let mut distances = [f32::INFINITY; 4];
    for (n, b) in boxes.iter().enumerate() {
        let (mut near, mut far) = ([0f32; 3], [0f32; 3]);
        for a in 0..3 {
            let low = (b[a] - ray.origin[a]) * inverse[a];
            let high = (b[3 + a] - ray.origin[a]) * inverse[a];
            near[a] = low.min(high);
            far[a] = low.max(high);
        }
        let enter = near[0].max(near[1]).max(near[2]);
        let leave = far[0].min(far[1]).min(far[2]);
        // A box whose minimum x is NaN is switched off. A child that is not there may have
        // inverted infinite bounds, which every ray enters at minus infinity: it would be
        // the first of the sorted children and end the walk before them.
        if children[n] != NONE && !b[0].is_nan() && leave >= enter.max(0.0) && enter < ray.extent {
            ids[n] = children[n];
            distances[n] = enter;
        }
    }
    if sort {
        for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
            if distances[b] < distances[a] {
                distances.swap(a, b);
                ids.swap(a, b);
            }
        }
    }
    ids
}

/// What a triangle the ray misses returns.
pub const MISS: [f32; 4] = [f32::INFINITY, 1.0, 0.0, 0.0];

/// The triangle test: the hit distance's numerator, the denominator, and the numerators of
/// the weights of vertices 1 and 2; [`MISS`] otherwise.
///
/// Watertight: the vertices are sheared so the ray runs along its largest axis and the signs
/// of the three edge functions decide, so a ray through an edge shared by two triangles
/// cannot miss both. Any NaN misses, and so does a triangle seen edge-on.
pub fn triangle(p: &[[f32; 3]; 3], ray: &Ray) -> [f32; 4] {
    let d = ray.direction;
    let size = d.map(f32::abs);
    // The largest axis, and the other two in an order that keeps the triangle's winding.
    let kz = if size[0] >= size[1] {
        if size[0] >= size[2] {
            0
        } else {
            2
        }
    } else if size[1] >= size[2] {
        1
    } else {
        2
    };
    let (mut kx, mut ky) = ((kz + 1) % 3, (kz + 2) % 3);
    if d[kz] < 0.0 {
        std::mem::swap(&mut kx, &mut ky);
    }
    let sz = ray.inverse[kz];
    let (sx, sy) = (d[kx] * sz, d[ky] * sz);
    let sheared = |v: &[f32; 3]| {
        let r = [
            v[0] - ray.origin[0],
            v[1] - ray.origin[1],
            v[2] - ray.origin[2],
        ];
        (r[kx] - sx * r[kz], r[ky] - sy * r[kz], sz * r[kz])
    };
    let (ax, ay, az) = sheared(&p[0]);
    let (bx, by, bz) = sheared(&p[1]);
    let (cx, cy, cz) = sheared(&p[2]);
    let u = cx * by - cy * bx;
    let v = ax * cy - ay * cx;
    let w = bx * ay - by * ax;
    let behind = u < 0.0 || v < 0.0 || w < 0.0;
    let before = u > 0.0 || v > 0.0 || w > 0.0;
    let det = u + (v + w);
    let t = (u * az + v * bz) + w * cz;
    let ahead = det > 0.0 && t >= 0.0 || det < 0.0 && t <= 0.0;
    if !(behind && before) && ahead {
        [t, det, v, w]
    } else {
        MISS
    }
}

/// A 16-bit float as a 32-bit one (exact).
pub fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let (exponent, mantissa) = (u32::from(h >> 10 & 0x1f), u32::from(h & 0x3ff));
    let bits = match exponent {
        0 if mantissa == 0 => sign,
        0 => {
            // A subnormal: normalise it.
            let shift = mantissa.leading_zeros() - 21;
            sign | (113 - shift) << 23 | (mantissa << shift & 0x3ff) << 13
        }
        0x1f => sign | 0xff << 23 | mantissa << 13,
        e => sign | (e + 112) << 23 | mantissa << 13,
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words_of(list: &[u32]) -> [u32; 28] {
        let mut w = [0u32; 28];
        w[..list.len()].copy_from_slice(list);
        w
    }

    fn box32(children: [u32; 4], bounds: [[f32; 6]; 4]) -> [u32; 28] {
        let mut w = [0u32; 28];
        for (n, c) in children.iter().enumerate() {
            w[n] = *c;
        }
        for (b, bounds) in bounds.iter().enumerate() {
            for (k, x) in bounds.iter().enumerate() {
                w[4 + 6 * b + k] = x.to_bits();
            }
        }
        w
    }

    #[test]
    fn a_ray_enters_the_boxes_it_crosses_nearest_first() {
        // a ray along +x from the origin crosses the boxes that span y and z around 0
        let near = [8.0, -1.0, -1.0, 12.0, 1.0, 1.0];
        let far = [20.0, -1.0, -1.0, 24.0, 1.0, 1.0];
        let absent = [
            f32::INFINITY,
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        let w = box32([8, NONE, 16, NONE], [far, absent, near, absent]);
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 100.0);
        // the nearest entry first when sorted, the child order otherwise
        assert_eq!(intersect(&w, 5, &ray, true), [16, 8, NONE, NONE]);
        assert_eq!(intersect(&w, 5, &ray, false), [8, NONE, 16, NONE]);
    }

    #[test]
    fn a_box_beyond_the_ray_extent_is_not_entered() {
        let ahead = [200.0, -1.0, -1.0, 210.0, 1.0, 1.0];
        let w = box32([8, NONE, NONE, NONE], [ahead, ahead, ahead, ahead]);
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 100.0);
        assert_eq!(intersect(&w, 5, &ray, true), [NONE; 4]);
    }

    #[test]
    fn a_sixteen_bit_box_node_reads_halves_from_byte_sixteen() {
        let mut w = words_of(&[8, NONE, NONE, NONE]);
        // box 0: min -1 -1 -1, max 1 1 1, as half floats packed from byte 16
        for (k, half) in [-1.0f32, -1.0, -1.0, 1.0, 1.0, 1.0].iter().enumerate() {
            let bits = to_half(*half);
            w[4 + k / 2] |= u32::from(bits) << (16 * (k % 2));
        }
        assert_eq!(boxes16(&w)[0], [-1.0, -1.0, -1.0, 1.0, 1.0, 1.0]);
        let ray = Ray::new([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], 10.0);
        assert_eq!(intersect(&w, 4, &ray, false), [8, NONE, NONE, NONE]);
    }

    /// The nearest half float to `x`, for the node the test builds.
    fn to_half(x: f32) -> u16 {
        let mut best = 0u16;
        let mut error = f32::INFINITY;
        for h in 0..=0xffffu16 {
            let f = half_to_f32(h);
            if f.is_nan() {
                continue;
            }
            if (f - x).abs() < error {
                error = (f - x).abs();
                best = h;
            }
        }
        best
    }

    #[test]
    fn a_triangle_ahead_of_the_ray_returns_its_weights() {
        let mut w = [0u32; 28];
        let vertices: [[f32; 3]; 5] = [
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
            [2.0, 0.0, 1.0],
        ];
        for (v, p) in vertices.iter().enumerate() {
            for (c, x) in p.iter().enumerate() {
                w[3 * v + c] = x.to_bits();
            }
        }
        // triangle 0 uses vertices 0, 1, 2 with I on vertex 1 and J on vertex 2
        w[15] = 0b0000_1001;
        let ray = Ray::new([0.25, 0.25, 0.0], [0.0, 0.0, 1.0], 1e9);
        let hit = intersect(&w, 0, &ray, false).map(f32::from_bits);
        // the distance and the two weights are numerators over the denominator, which is
        // negative for a triangle whose vertices run clockwise seen from the ray's origin
        assert_eq!(hit[0] / hit[1], 1.0, "the distance");
        assert_eq!((hit[2] / hit[1], hit[3] / hit[1]), (0.25, 0.25), "the weights");
        let ray = Ray::new([3.0, 3.0, 0.0], [0.0, 0.0, 1.0], 1e9);
        assert_eq!(intersect(&w, 0, &ray, false).map(f32::from_bits), MISS);
    }

    #[test]
    fn an_instance_or_a_procedural_node_answers_all_ones() {
        let w = [0u32; 28];
        let ray = Ray::new([0.0; 3], [0.0, 0.0, 1.0], 1.0);
        assert_eq!(intersect(&w, 6, &ray, false), [u32::MAX; 4]);
        assert_eq!(intersect(&w, 7, &ray, false), [u32::MAX; 4]);
    }

    #[test]
    fn a_half_float_widens_exactly() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_f32(0x8000).to_bits(), (-0.0f32).to_bits());
        assert_eq!(half_to_f32(0x7c00), f32::INFINITY);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_to_f32(0x0001), f32::from_bits(0x3380_0000));
        assert_eq!(half_to_f32(0x03ff), f32::from_bits(0x387f_c000));
        assert!(half_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn a_node_address_is_the_descriptor_base_plus_eight_byte_units() {
        // base: dword 0 and the low byte of dword 1, in 256-byte units
        assert_eq!(node_address(4, 0, 8), (4u64 << 8) + 64);
        assert_eq!(node_address(4, 1, 0x10), ((1u64 << 32 | 4) << 8) + 128);
    }
}
