//! A picture to look at: a console pixel program, written in RDNA2 code as
//! a title's would be, translated and drawn on the host GPU over a 3D mesh.
//!
//! The scene is a torus in front of a backdrop. The vertex stage is a host
//! pass-through (the geometry is transformed here, on the CPU); everything
//! a pixel shows comes from the translated program: two interpolated
//! attributes (`v_interp_p1/p2`), a normalize (`v_rsq_f32`), Lambert and
//! Blinn-Phong light (`v_fmac_f32`, `v_max_f32`, `v_log_f32`, `v_exp_f32`),
//! a pattern of the surface coordinates (`v_sin_f32`), and `exp mrt0`.
//!
//! The test checks a few things a broken translation would get wrong (the
//! object is there, its lit side is brighter than its dark side, the pattern
//! varies, there is a highlight) and writes the frames as PNG files:
//! `VICTORY_VISUAL_OUT=<folder>` (default: the temp folder). Run with
//! `cargo test -p victory-shader visual -- --nocapture` (Windows), or
//! `scripts/play-linux.sh visual` under Wine.

use super::bitcode::{Attr, Term};
use super::container::{self, SigElement};
use super::host::{Draw, Host};
use super::shader::Shader;
use super::{HostShader, emit};
use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, PsInput, StageIo, Usage};
use crate::{io, ir, resource, structure};

// RDNA2 encodings (opcodes as `gfx10::opcodes` names them).

const LITERAL: u32 = 0xFF;
const ZERO: u32 = 0x80;
const HALF: u32 = 0xF0;
const ONE: u32 = 0xF2;
const fn v(n: u32) -> u32 {
    256 + n
}

/// VOP2 `op vdst, src0, v<src1>`.
const fn vop2(op: u32, dst: u32, src0: u32, src1: u32) -> u32 {
    op << 25 | dst << 17 | src1 << 9 | src0
}
/// VOP1 `op vdst, src0`.
const fn vop1(op: u32, dst: u32, src0: u32) -> u32 {
    0x7E00_0000 | dst << 17 | op << 9 | src0
}
/// `v_interp_p1_f32` and `v_interp_p2_f32` of attribute `attr`, channel
/// `chan`, into `dst` (i in v0, j in v1).
const fn interp(dst: u32, attr: u32, chan: u32) -> [u32; 2] {
    let base = 0x32 << 26 | dst << 18 | attr << 10 | chan << 8;
    [base, base | 1 << 16 | 1]
}

const V_MUL_F32: u32 = 0x08;
const V_MAX_F32: u32 = 0x10;
const V_FMAC_F32: u32 = 0x2B;
const V_MOV_B32: u32 = 0x01;
const V_RSQ_F32: u32 = 0x2E;
const V_LOG_F32: u32 = 0x27;
const V_EXP_F32: u32 = 0x25;
const V_SIN_F32: u32 = 0x35;
const S_ENDPGM: u32 = 0xBF81_0000;

/// The light, toward it, in view space (normalized), and the half vector
/// between it and the eye at +z.
const LIGHT: [f32; 3] = [0.398, 0.697, 0.597];
const HALFWAY: [f32; 3] = [0.2227, 0.3899, 0.8935];
/// The pattern's two colors.
const WARM: [f32; 3] = [0.92, 0.36, 0.10];
const COOL: [f32; 3] = [0.10, 0.48, 0.95];
/// Highlight sharpness and strength, and the light every surface gets.
const SHINE: f32 = 24.0;
const GLOSS: f32 = 1.1;
const AMBIENT: f32 = 0.05;

/// The console pixel program. attr0 = view-space normal (xyz) and a
/// brightness (w: 1 for the object, less for the backdrop); attr1 = the
/// surface coordinates (xy).
fn program() -> Vec<u32> {
    let mut w = Vec::new();
    let lit = |w: &mut Vec<u32>, word: u32, value: f32| {
        w.push(word);
        w.push(value.to_bits());
    };
    // v2..v5 = attr0, v6..v7 = attr1.xy
    for c in 0..4 {
        w.extend(interp(2 + c, 0, c));
    }
    for c in 0..2 {
        w.extend(interp(6 + c, 1, c));
    }
    // n = normalize(v2..v4)
    w.push(vop2(V_MUL_F32, 8, v(2), 2));
    w.push(vop2(V_FMAC_F32, 8, v(3), 3));
    w.push(vop2(V_FMAC_F32, 8, v(4), 4));
    w.push(vop1(V_RSQ_F32, 8, v(8)));
    for c in 2..5 {
        w.push(vop2(V_MUL_F32, c, v(c), 8));
    }
    // v9 = max(n . light, 0); v10 = max(n . halfway, 0)
    for (dst, dir) in [(9, LIGHT), (10, HALFWAY)] {
        lit(&mut w, vop2(V_MUL_F32, dst, LITERAL, 2), dir[0]);
        lit(&mut w, vop2(V_FMAC_F32, dst, LITERAL, 3), dir[1]);
        lit(&mut w, vop2(V_FMAC_F32, dst, LITERAL, 4), dir[2]);
        w.push(vop2(V_MAX_F32, dst, ZERO, dst));
    }
    // v10 = v10^SHINE = exp2(SHINE * log2(v10))
    w.push(vop1(V_LOG_F32, 10, v(10)));
    lit(&mut w, vop2(V_MUL_F32, 10, LITERAL, 10), SHINE);
    w.push(vop1(V_EXP_F32, 10, v(10)));
    // v13 = 0.5 + 0.5 * sin(3u turns) * sin(2v turns)
    lit(&mut w, vop2(V_MUL_F32, 11, LITERAL, 6), 3.0);
    w.push(vop1(V_SIN_F32, 11, v(11)));
    lit(&mut w, vop2(V_MUL_F32, 12, LITERAL, 7), 2.0);
    w.push(vop1(V_SIN_F32, 12, v(12)));
    w.push(vop2(V_MUL_F32, 11, v(11), 12));
    w.push(vop1(V_MOV_B32, 13, HALF));
    w.push(vop2(V_FMAC_F32, 13, HALF, 11));
    // v14 = (AMBIENT + (1 - AMBIENT) * diffuse) * brightness
    lit(&mut w, vop1(V_MOV_B32, 14, LITERAL), AMBIENT);
    lit(&mut w, vop2(V_FMAC_F32, 14, LITERAL, 9), 1.0 - AMBIENT);
    w.push(vop2(V_MUL_F32, 14, v(14), 5));
    // v15..v17 = mix(warm, cool, pattern) * light + GLOSS * highlight * brightness
    w.push(vop2(V_MUL_F32, 10, v(10), 5));
    for c in 0..3u32 {
        let dst = 15 + c;
        lit(&mut w, vop1(V_MOV_B32, dst, LITERAL), WARM[c as usize]);
        lit(&mut w, vop2(V_FMAC_F32, dst, LITERAL, 13), COOL[c as usize] - WARM[c as usize]);
        w.push(vop2(V_MUL_F32, dst, v(dst), 14));
        lit(&mut w, vop2(V_FMAC_F32, dst, LITERAL, 10), GLOSS);
    }
    w.push(vop1(V_MOV_B32, 18, ONE));
    // exp mrt0 v15, v16, v17, v18 done vm
    w.extend([0xF800_180F, 15 | 16 << 8 | 17 << 16 | 18 << 24]);
    w.push(S_ENDPGM);
    w
}

fn element(name: &str, index: u32, kind: u8, row: u32) -> SigElement {
    SigElement {
        name: name.into(),
        index,
        kind,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    }
}

/// `SPI_PS_INPUT_ADDR`: PERSP_CENTER (i, j in v0, v1).
const PERSP_CENTER: u32 = 1 << 1;

/// The program, translated as a title's would be.
fn pixel() -> HostShader {
    let input = |row: u8| PsInput {
        usage: Usage::Generic,
        row,
        mask: 0b1111,
        attr: row,
        flat: false,
        fp16: false,
        pack2: false,
        row2: 0,
    };
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 24,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![input(0), input(1)],
            input_addr: PERSP_CENTER,
            db_shader_control: 0,
            patches: vec![],
        },
        code: program().iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let mut target = element("SV_Target", 0, 16, 0);
    target.usage = 15;
    let isg1 = container::signature(&[element("TEXCOORD", 0, 0, 0), element("TEXCOORD", 1, 0, 1)], true);
    let osg1 = container::signature(&[target], false);
    let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
    let c = Container::parse(&bytes).unwrap();
    let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).expect("the program decodes");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("io");
    emit(&c, &native, &p, &st, &io, &res).expect("the program translates")
}

/// A host vertex stage: POSITION to SV_Position, TEXCOORD0 and 1 through.
fn vertex() -> HostShader {
    let mut s = Shader::new(false);
    s.inputs = vec![element("POSITION", 0, 0, 0), element("TEXCOORD", 0, 0, 1), element("TEXCOORD", 1, 0, 2)];
    for e in &mut s.inputs {
        e.usage = 15;
    }
    s.outputs = vec![element("TEXCOORD", 0, 0, 0), element("TEXCOORD", 1, 0, 1), element("SV_Position", 0, 3, 2)];
    for (i, e) in s.outputs.iter_mut().enumerate() {
        e.usage = 15;
        e.interp = if i == 2 { 4 } else { 2 };
    }
    // input row -> output row
    for (from, to) in [(0u32, 2u32), (1, 0), (2, 1)] {
        for col in 0..4 {
            let args = [s.m.i32(from), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let value = s.op(s.entry, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let args = [s.m.i32(to), s.m.i32(0), s.m.i8(col), value];
            s.op(s.entry, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        }
    }
    s.m.terminate(s.entry, Term::Ret);
    HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
    }
}

// The scene.

type V3 = [f32; 3];
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// One vertex as drawn: clip position, attr0 (normal, brightness), attr1 (uv).
#[derive(Clone, Copy)]
struct Vertex {
    clip: [f32; 4],
    view: V3,
    attr0: [f32; 4],
    attr1: [f32; 4],
}

/// Perspective of a view-space point (eye at the origin looking down -z).
fn project(p: V3, aspect: f32) -> [f32; 4] {
    let f = 1.0 / (0.45f32).tan(); // ~48 degree vertical field of view
    let (near, far) = (0.1, 50.0);
    [p[0] * f / aspect, p[1] * f, (p[2] * (far + near) / (near - far)) + 2.0 * far * near / (near - far), -p[2]]
}

/// The torus at turn `angle`, then the backdrop, as triangles sorted back
/// to front (there is no depth buffer) with the back faces left out.
fn scene(angle: f32, aspect: f32) -> Vec<f32> {
    const RINGS: usize = 48;
    const SIDES: usize = 24;
    let (big, small) = (1.0f32, 0.42f32);
    let (sa, ca) = angle.sin_cos();
    let (sb, cb) = (angle * 0.6 + 0.5).sin_cos();
    // rotate about y by angle, then about x by angle * 0.6 + 0.5, then 3.6 back
    let place = |p: V3| -> V3 {
        let p = [p[0] * ca + p[2] * sa, p[1], -p[0] * sa + p[2] * ca];
        let p = [p[0], p[1] * cb - p[2] * sb, p[1] * sb + p[2] * cb];
        [p[0], p[1], p[2] - 3.6]
    };
    let turn = |n: V3| -> V3 {
        let n = [n[0] * ca + n[2] * sa, n[1], -n[0] * sa + n[2] * ca];
        [n[0], n[1] * cb - n[2] * sb, n[1] * sb + n[2] * cb]
    };
    let at = |ring: usize, side: usize| -> Vertex {
        let (u, w) = (ring as f32 / RINGS as f32, side as f32 / SIDES as f32);
        let (su, cu) = (u * std::f32::consts::TAU).sin_cos();
        let (sw, cw) = (w * std::f32::consts::TAU).sin_cos();
        let local = [(big + small * cw) * cu, small * sw, (big + small * cw) * su];
        let normal = turn([cw * cu, sw, cw * su]);
        let view = place(local);
        Vertex { clip: project(view, aspect), view, attr0: [normal[0], normal[1], normal[2], 1.0], attr1: [u * 4.0, w * 2.0, 0.0, 0.0] }
    };
    let mut tris: Vec<[Vertex; 3]> = Vec::new();
    for ring in 0..RINGS {
        for side in 0..SIDES {
            let a = at(ring, side);
            let b = at(ring + 1, side);
            let c = at(ring + 1, side + 1);
            let d = at(ring, side + 1);
            for t in [[a, b, c], [a, c, d]] {
                // A back face: its outward normal (the corners' normals, not
                // the winding, which depends on how the rings run) points
                // away from the eye.
                let face = cross(sub(t[1].view, t[0].view), sub(t[2].view, t[0].view));
                let outward: V3 = std::array::from_fn(|k| t.iter().map(|v| v.attr0[k]).sum());
                let face = if face.iter().zip(outward).map(|(f, o)| f * o).sum::<f32>() < 0.0 { face.map(|x| -x) } else { face };
                let to_eye = t[0].view.map(|x| -x);
                if face.iter().zip(to_eye).map(|(f, e)| f * e).sum::<f32>() > 0.0 {
                    tris.push(t);
                }
            }
        }
    }
    tris.sort_by(|x, y| {
        let depth = |t: &[Vertex; 3]| t.iter().map(|v| v.view[2]).sum::<f32>();
        depth(x).total_cmp(&depth(y))
    });
    // The backdrop: a wall far behind, facing the eye, dimmer.
    let wall = |x: f32, y: f32| {
        let view = [x * 10.0, y * 8.0, -12.0];
        Vertex { clip: project(view, aspect), view, attr0: [0.0, 0.25, 1.0, 0.18], attr1: [x * 3.0 + 7.0, y * 3.0 + 7.0, 0.0, 0.0] }
    };
    let (p, q, r, s) = (wall(-1.0, -1.0), wall(1.0, -1.0), wall(1.0, 1.0), wall(-1.0, 1.0));
    tris.insert(0, [p, r, q]);
    tris.insert(0, [p, s, r]);
    tris.iter().flatten().flat_map(|v| v.clip.into_iter().chain(v.attr0).chain(v.attr1)).collect()
}

// Writing the frames.

/// A PNG of 8-bit RGB from linear texels (sRGB-encoded), with stored
/// (uncompressed) deflate blocks.
fn png(w: u32, h: u32, texels: &[[f32; 4]]) -> Vec<u8> {
    fn crc(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend(&body);
        out.extend(crc(&body).to_be_bytes());
    }
    let srgb = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        let s = if x <= 0.003_130_8 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
        (s * 255.0 + 0.5) as u8
    };
    let mut raw = Vec::with_capacity((w * h * 3 + h) as usize);
    for row in texels.chunks(w as usize) {
        raw.push(0); // no filter
        for t in row {
            raw.extend([srgb(t[0]), srgb(t[1]), srgb(t[2])]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (n, block) in blocks.iter().enumerate() {
        z.push(u8::from(n + 1 == blocks.len()));
        let len = block.len() as u16;
        z.extend(len.to_le_bytes());
        z.extend((!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend((b << 16 | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn luma(t: &[f32; 4]) -> f32 {
    0.2126 * t[0] + 0.7152 * t[1] + 0.0722 * t[2]
}

/// What [`program`] computes, on the CPU.
fn reference(attr0: [f32; 4], attr1: [f32; 4]) -> [f32; 3] {
    let len = (attr0[0] * attr0[0] + attr0[1] * attr0[1] + attr0[2] * attr0[2]).sqrt();
    let n = [attr0[0] / len, attr0[1] / len, attr0[2] / len];
    let dot = |d: [f32; 3]| (n[0] * d[0] + n[1] * d[1] + n[2] * d[2]).max(0.0);
    let diffuse = dot(LIGHT);
    let highlight = dot(HALFWAY).powf(SHINE) * attr0[3];
    let turns = |x: f32| (x * std::f32::consts::TAU).sin();
    let pattern = 0.5 + 0.5 * turns(attr1[0] * 3.0) * turns(attr1[1] * 2.0);
    let light = (AMBIENT + (1.0 - AMBIENT) * diffuse) * attr0[3];
    std::array::from_fn(|c| (WARM[c] + (COOL[c] - WARM[c]) * pattern) * light + GLOSS * highlight)
}

/// One triangle over the whole target whose three vertices carry the same
/// attributes: every pixel is the program's value for them, exactly.
#[test]
fn the_translated_program_matches_its_reference() {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (vs, ps) = (vertex(), pixel());
    let cases: [([f32; 4], [f32; 4]); 5] = [
        ([0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.0, 0.0]),
        ([0.0, 0.0, 1.0, 0.35], [0.0, 0.0, 0.0, 0.0]),
        ([0.0, -1.0, 0.0, 1.0], [0.1, 0.2, 0.0, 0.0]),
        ([0.4, 0.7, 0.6, 1.0], [0.05, 0.1, 0.0, 0.0]),
        ([0.2, 0.39, 0.89, 1.0], [0.3, 0.45, 0.0, 0.0]),
    ];
    for (backend, warp) in [("hardware", false), ("WARP", true)] {
        let Ok(host) = Host::new(warp) else { continue };
        let (root, pso) = host.pipeline(&vs, &ps).unwrap_or_else(|e| panic!("{backend}: pipeline: {e}"));
        let mut bad = Vec::new();
        for (attr0, attr1) in cases {
            let corner = |x: f32, y: f32| [x, y, 0.5, 1.0].into_iter().chain(attr0).chain(attr1);
            let vertices: Vec<f32> = corner(-1.0, 1.0).chain(corner(-1.0, -3.0)).chain(corner(3.0, 1.0)).collect();
            let texels = host
                .draw(&root, &pso, &Draw { roots: Vec::new(), textures: &[], samplers: &[], vertices: &vertices, stride: 48, size: (4, 4), mesh_groups: 0 })
                .unwrap_or_else(|e| panic!("{backend}: draw: {e}"));
            let want = reference(attr0, attr1);
            let got = texels[5];
            let off = (0..3).any(|c| (got[c] - want[c]).abs() > 2e-3 + want[c].abs() * 2e-3);
            eprintln!("{backend} {attr0:?} {attr1:?}: got {:?}, want {want:?}{}", &got[..3], if off { "  <-- differs" } else { "" });
            if off {
                bad.push((attr0, attr1));
            }
        }
        assert!(bad.is_empty(), "{backend}: {} of {} cases differ: {bad:?}", bad.len(), cases.len());
    }
}

#[test]
fn a_translated_pixel_program_shades_a_3d_scene() {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (vs, ps) = (vertex(), pixel());
    let (w, h) = (640u32, 480u32);
    let out = std::env::var_os("VICTORY_VISUAL_OUT").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let mut ran = 0;
    for (backend, warp) in [("hardware", false), ("WARP", true)] {
        let Ok(host) = Host::new(warp) else { continue };
        let (root, pso) = host.pipeline(&vs, &ps).unwrap_or_else(|e| panic!("{backend}: pipeline: {e}"));
        let name = host.adapter_name().unwrap_or_else(|| backend.to_owned());
        for (frame, angle) in [0.35f32, 1.4, 2.6].into_iter().enumerate() {
            let vertices = scene(angle, w as f32 / h as f32);
            let texels = host
                .draw(
                    &root,
                    &pso,
                    &Draw { roots: Vec::new(), textures: &[], samplers: &[], vertices: &vertices, stride: 48, size: (w, h), mesh_groups: 0 },
                )
                .unwrap_or_else(|e| panic!("{backend}: draw: {e}"));
            let file = out.join(format!("victory-visual-{}-{frame}.png", if warp { "warp" } else { "gpu" }));
            std::fs::write(&file, png(w, h, &texels)).expect("the frame is written");
            eprintln!("{name}: frame {frame} -> {}", file.display());

            // What a broken translation would get wrong.
            let finite = texels.iter().all(|t| t.iter().all(|x| x.is_finite()));
            assert!(finite, "{backend} frame {frame}: a texel is not a number");
            let corner = &texels[(4 * w + 4) as usize];
            // (the torus's hole may sit in the centre; look along the middle row)
            let row = &texels[(h / 2 * w) as usize..(h / 2 * w + w) as usize];
            let brightest = row.iter().map(luma).fold(0.0, f32::max);
            assert!(brightest > luma(corner) * 1.5, "{backend} frame {frame}: no object over the backdrop ({brightest} vs {})", luma(corner));
            let lumas: Vec<f32> = texels.iter().map(luma).collect();
            let max = lumas.iter().copied().fold(0.0, f32::max);
            let min = lumas.iter().copied().fold(f32::INFINITY, f32::min);
            assert!(max > 0.6 && min < 0.1, "{backend} frame {frame}: no range of light ({min}..{max})");
            let hue = |t: &[f32; 4]| t[2] - t[0];
            let hues: Vec<f32> = texels.iter().filter(|t| luma(t) > 0.15).map(hue).collect();
            let (lo, hi) = hues.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &x| (a.min(x), b.max(x)));
            assert!(hi - lo > 0.4, "{backend} frame {frame}: the pattern does not vary ({lo}..{hi})");
        }
        ran += 1;
    }
    assert!(ran > 0 || Host::new(false).is_err(), "no host ran the scene");
}
