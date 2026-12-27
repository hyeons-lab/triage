#!/usr/bin/env python3
"""Generates a deterministic, animated glTF 2.0 (.glb) showcase asset with an embedded PNG texture."""

import json
import math
import pathlib
import struct
import zlib


def make_png_rgba(width: int, height: int) -> bytes:
    """Builds a 32x32 RGBA faceted teal-and-mint diamond texture using Python stdlib only."""
    rows = bytearray()
    for y in range(height):
        rows.append(0)  # Filter type 0 (None)
        v = y / max(height - 1, 1)
        for x in range(width):
            u = x / max(width - 1, 1)
            du = abs((u * 4.0) % 1.0 - 0.5) * 2.0
            dv = abs((v * 4.0) % 1.0 - 0.5) * 2.0
            facet = 1.0 - min(1.0, (du + dv) * 0.55)
            border = 1.0 if min(du, dv) < 0.08 else 0.0
            r = int(round((0.18 + 0.34 * facet + 0.28 * border) * 255))
            g = int(round((0.62 + 0.30 * facet + 0.25 * border) * 255))
            b = int(round((0.64 + 0.26 * facet + 0.22 * border) * 255))
            rows.extend((min(r, 255), min(g, 255), min(b, 255), 255))

    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(rows), 9)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def vec_sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def vec_cross(a, b):
    return (
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    )


def vec_dot(a, b):
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def vec_norm(v):
    l = math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
    return (v[0] / l, v[1] / l, v[2] / l) if l > 1e-8 else (0.0, 1.0, 0.0)


def append_outward_tri(positions, normals, indices, i0, i1, i2):
    p0, p1, p2 = positions[i0], positions[i1], positions[i2]
    cross = vec_cross(vec_sub(p1, p0), vec_sub(p2, p0))
    n_avg = (
        normals[i0][0] + normals[i1][0] + normals[i2][0],
        normals[i0][1] + normals[i1][1] + normals[i2][1],
        normals[i0][2] + normals[i1][2] + normals[i2][2],
    )
    if vec_dot(cross, n_avg) < 0.0:
        indices.extend((i0, i2, i1))
    else:
        indices.extend((i0, i1, i2))


def build_cylinder(radius: float, y_min: float, y_max: float, segments: int):
    positions, normals, uvs, indices = [], [], [], []
    # Side quads
    for i in range(segments):
        a0 = (i / segments) * math.tau
        a1 = ((i + 1) / segments) * math.tau
        c0, s0 = math.cos(a0), math.sin(a0)
        c1, s1 = math.cos(a1), math.sin(a1)
        u0, u1 = i / segments, (i + 1) / segments
        base = len(positions)
        positions.extend([
            (c0 * radius, y_min, s0 * radius),
            (c1 * radius, y_min, s1 * radius),
            (c1 * radius, y_max, s1 * radius),
            (c0 * radius, y_max, s0 * radius),
        ])
        normals.extend([
            (c0, 0.0, s0),
            (c1, 0.0, s1),
            (c1, 0.0, s1),
            (c0, 0.0, s0),
        ])
        uvs.extend([(u0, 1.0), (u1, 1.0), (u1, 0.0), (u0, 0.0)])
        append_outward_tri(positions, normals, indices, base, base + 2, base + 1)
        append_outward_tri(positions, normals, indices, base, base + 3, base + 2)

    # Top and bottom caps
    for is_top, y, ny in ((True, y_max, 1.0), (False, y_min, -1.0)):
        c_idx = len(positions)
        positions.append((0.0, y, 0.0))
        normals.append((0.0, ny, 0.0))
        uvs.append((0.5, 0.5))
        ring_start = len(positions)
        for i in range(segments + 1):
            a = (i / segments) * math.tau
            c, s = math.cos(a), math.sin(a)
            positions.append((c * radius, y, s * radius))
            normals.append((0.0, ny, 0.0))
            uvs.append((c * 0.5 + 0.5, s * 0.5 + 0.5))
        for i in range(segments):
            if is_top:
                append_outward_tri(positions, normals, indices, c_idx, ring_start + i + 1, ring_start + i)
            else:
                append_outward_tri(positions, normals, indices, c_idx, ring_start + i, ring_start + i + 1)

    return positions, normals, uvs, indices


def build_torus(major_r: float, minor_r: float, major_seg: int, minor_seg: int):
    positions, normals, uvs, indices = [], [], [], []
    for i in range(major_seg + 1):
        u = i / major_seg
        theta = u * math.tau
        ct, st = math.cos(theta), math.sin(theta)
        cx, cz = ct * major_r, st * major_r
        for j in range(minor_seg + 1):
            v = j / minor_seg
            phi = v * math.tau
            cp, sp = math.cos(phi), math.sin(phi)
            nx = ct * cp
            ny = sp
            nz = st * cp
            positions.append((cx + nx * minor_r, ny * minor_r, cz + nz * minor_r))
            normals.append(vec_norm((nx, ny, nz)))
            uvs.append((u, v))

    stride = minor_seg + 1
    for i in range(major_seg):
        for j in range(minor_seg):
            i0 = i * stride + j
            i1 = (i + 1) * stride + j
            i2 = i0 + 1
            i3 = i1 + 1
            append_outward_tri(positions, normals, indices, i0, i1, i2)
            append_outward_tri(positions, normals, indices, i1, i3, i2)

    return positions, normals, uvs, indices


def build_octahedron(radius_xz: float, height_y: float):
    top = (0.0, height_y, 0.0)
    bot = (0.0, -height_y, 0.0)
    ring = [
        (radius_xz, 0.0, 0.0),
        (0.0, 0.0, radius_xz),
        (-radius_xz, 0.0, 0.0),
        (0.0, 0.0, -radius_xz),
    ]
    positions, normals, uvs, indices = [], [], [], []

    def add_face(a, b, c):
        base = len(positions)
        n = vec_norm(vec_cross(vec_sub(b, a), vec_sub(c, a)))
        # Ensure normal points away from origin
        mid = ((a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0, (a[2] + b[2] + c[2]) / 3.0)
        if vec_dot(n, mid) < 0.0:
            a, b, c = a, c, b
            n = (-n[0], -n[1], -n[2])
        positions.extend([a, b, c])
        normals.extend([n, n, n])
        uvs.extend([(0.5, 0.0), (0.0, 1.0), (1.0, 1.0)])
        indices.extend((base, base + 1, base + 2))

    for i in range(4):
        p0 = ring[i]
        p1 = ring[(i + 1) % 4]
        add_face(top, p1, p0)
        add_face(bot, p0, p1)

    return positions, normals, uvs, indices


def quat_from_axis_angle(axis, angle_rad):
    s = math.sin(angle_rad * 0.5)
    c = math.cos(angle_rad * 0.5)
    ax, ay, az = vec_norm(axis)
    return (ax * s, ay * s, az * s, c)


def quat_mul(q1, q2):
    x1, y1, z1, w1 = q1
    x2, y2, z2, w2 = q2
    return (
        w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2,
        w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2,
        w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2,
        w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2,
    )


def build_glb(out_path: pathlib.Path) -> None:
    bin_buf = bytearray()
    buffer_views = []
    accessors = []

    def push_view(raw: bytes, target=None) -> int:
        while len(bin_buf) % 4 != 0:
            bin_buf.append(0)
        offset = len(bin_buf)
        bin_buf.extend(raw)
        bv = {"buffer": 0, "byteOffset": offset, "byteLength": len(raw)}
        if target is not None:
            bv["target"] = target
        idx = len(buffer_views)
        buffer_views.append(bv)
        return idx

    def push_accessor(bv_idx: int, comp_type: int, acc_type: str, count: int, min_v=None, max_v=None) -> int:
        acc = {
            "bufferView": bv_idx,
            "componentType": comp_type,
            "count": count,
            "type": acc_type,
        }
        if min_v is not None:
            acc["min"] = min_v
        if max_v is not None:
            acc["max"] = max_v
        idx = len(accessors)
        accessors.append(acc)
        return idx

    def pack_mesh(positions, normals, uvs, indices, material_idx: int):
        pos_bytes = b"".join(struct.pack("<3f", *p) for p in positions)
        norm_bytes = b"".join(struct.pack("<3f", *n) for n in normals)
        uv_bytes = b"".join(struct.pack("<2f", *uv) for uv in uvs)
        idx_bytes = struct.pack(f"<{len(indices)}I", *indices)

        min_p = [min(p[k] for p in positions) for k in range(3)]
        max_p = [max(p[k] for p in positions) for k in range(3)]

        pos_acc = push_accessor(push_view(pos_bytes, 34962), 5126, "VEC3", len(positions), min_p, max_p)
        norm_acc = push_accessor(push_view(norm_bytes, 34962), 5126, "VEC3", len(normals))
        uv_acc = push_accessor(push_view(uv_bytes, 34962), 5126, "VEC2", len(uvs))
        idx_acc = push_accessor(push_view(idx_bytes, 34963), 5125, "SCALAR", len(indices))
        return {
            "primitives": [
                {
                    "attributes": {"POSITION": pos_acc, "NORMAL": norm_acc, "TEXCOORD_0": uv_acc},
                    "indices": idx_acc,
                    "material": material_idx,
                }
            ]
        }

    png_bytes = make_png_rgba(32, 32)
    png_bv = push_view(png_bytes)

    walnut_cyl = build_cylinder(0.36, 0.0, 0.70, 12)
    brass_collar = build_cylinder(0.38, 0.70, 0.76, 12)
    brass_ring = build_torus(0.36, 0.045, 16, 8)
    crystal = build_octahedron(0.22, 0.34)

    meshes = [
        pack_mesh(*walnut_cyl, 0),
        pack_mesh(*brass_collar, 1),
        pack_mesh(*brass_ring, 1),
        pack_mesh(*crystal, 2),
    ]

    # Animation keyframes (6.0s loop)
    times = [0.0, 1.5, 3.0, 4.5, 6.0]
    t_acc = push_accessor(push_view(struct.pack("<5f", *times)), 5126, "SCALAR", 5, [0.0], [6.0])

    tilt = quat_from_axis_angle((1.0, 0.0, 0.4), 0.45)
    ring_quats = [quat_mul(quat_from_axis_angle((0.0, 1.0, 0.0), (k / 4.0) * math.tau), tilt) for k in range(5)]
    ring_rot_acc = push_accessor(
        push_view(b"".join(struct.pack("<4f", *q) for q in ring_quats)),
        5126,
        "VEC4",
        5,
    )

    crystal_trans = [
        (0.0, 1.24 + 0.07 * math.sin((k / 4.0) * math.tau), 0.0) for k in range(5)
    ]
    crystal_trans_acc = push_accessor(
        push_view(b"".join(struct.pack("<3f", *p) for p in crystal_trans)),
        5126,
        "VEC3",
        5,
    )
    crystal_quats = [quat_from_axis_angle((0.0, 1.0, 0.0), -(k / 4.0) * math.tau) for k in range(5)]
    crystal_rot_acc = push_accessor(
        push_view(b"".join(struct.pack("<4f", *q) for q in crystal_quats)),
        5126,
        "VEC4",
        5,
    )

    while len(bin_buf) % 4 != 0:
        bin_buf.append(0)

    gltf_doc = {
        "asset": {"version": "2.0", "generator": "triage-studio-totem-generator"},
        "scene": 0,
        "scenes": [{"nodes": [0, 1, 2, 3]}],
        "nodes": [
            {"name": "walnut_plinth", "mesh": 0},
            {"name": "brass_collar", "mesh": 1},
            {"name": "brass_gimbal", "mesh": 2, "translation": [0.0, 1.24, 0.0], "rotation": list(tilt)},
            {"name": "crystal_core", "mesh": 3, "translation": [0.0, 1.24, 0.0]},
        ],
        "meshes": meshes,
        "textures": [{"source": 0}],
        "images": [{"bufferView": png_bv, "mimeType": "image/png", "name": "crystal_lattice"}],
        "materials": [
            {
                "name": "satin_walnut",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.24, 0.12, 0.06, 1.0],
                    "metallicFactor": 0.05,
                    "roughnessFactor": 0.45,
                },
            },
            {
                "name": "polished_brass",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.88, 0.60, 0.14, 1.0],
                    "metallicFactor": 0.92,
                    "roughnessFactor": 0.22,
                },
            },
            {
                "name": "teal_crystal",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.95, 1.0, 0.98, 1.0],
                    "baseColorTexture": {"index": 0},
                    "metallicFactor": 0.12,
                    "roughnessFactor": 0.24,
                },
                "emissiveFactor": [0.06, 0.30, 0.28],
            },
        ],
        "animations": [
            {
                "name": "totem_spin",
                "samplers": [
                    {"input": t_acc, "interpolation": "LINEAR", "output": ring_rot_acc},
                    {"input": t_acc, "interpolation": "LINEAR", "output": crystal_trans_acc},
                    {"input": t_acc, "interpolation": "LINEAR", "output": crystal_rot_acc},
                ],
                "channels": [
                    {"sampler": 0, "target": {"node": 2, "path": "rotation"}},
                    {"sampler": 1, "target": {"node": 3, "path": "translation"}},
                    {"sampler": 2, "target": {"node": 3, "path": "rotation"}},
                ],
            }
        ],
        "bufferViews": buffer_views,
        "accessors": accessors,
        "buffers": [{"byteLength": len(bin_buf)}],
    }

    json_bytes = json.dumps(gltf_doc, separators=(",", ":")).encode("utf-8")
    while len(json_bytes) % 4 != 0:
        json_bytes += b" "

    total_len = 12 + 8 + len(json_bytes) + 8 + len(bin_buf)
    header = struct.pack("<III", 0x46546C67, 2, total_len)
    json_chunk = struct.pack("<II", len(json_bytes), 0x4E4F534A) + json_bytes
    bin_chunk = struct.pack("<II", len(bin_buf), 0x004E4942) + bytes(bin_buf)

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(header + json_chunk + bin_chunk)
    print(f"Wrote {out_path} ({total_len} bytes)")


if __name__ == "__main__":
    root = pathlib.Path(__file__).resolve().parent.parent
    build_glb(root / "office-wgpu" / "assets" / "studio_totem.glb")
