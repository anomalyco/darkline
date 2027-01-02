//! Zero-dependency ONNX protobuf parser (subset needed for PP-OCR rec/det graphs).
//! Zero-copy `&'a str` names/attrs, FP32/FP16/INT64/INT32 initializers, strict bounds checking, zero `unsafe`.

use std::collections::HashMap;

enum AttrValue<'a> { Float(f32), Int(i64), String(&'a str), Tensor(Tensor), Ints(Vec<i64>) }
pub(super) struct Node<'a> { pub op_type: &'a str, pub inputs: Vec<&'a str>, pub output: &'a str, attrs: Vec<(&'a str, AttrValue<'a>)> }

impl<'a> Node<'a> {
    #[inline(never)] fn attr(&self, name: &str) -> Option<&AttrValue<'a>> { self.attrs.iter().rev().find_map(|(k, v)| (*k == name).then_some(v)) }
    pub fn has_attr(&self, name: &str) -> bool { self.attr(name).is_some() }
    pub fn attr_i(&self, name: &str) -> Option<i64> { match self.attr(name) { Some(AttrValue::Int(v)) => Some(*v), _ => None } }
    pub fn attr_f(&self, name: &str) -> Option<f32> { match self.attr(name) { Some(AttrValue::Float(v)) => Some(*v), _ => None } }
    pub fn attr_s(&self, name: &str) -> Option<&'a str> { match self.attr(name) { Some(AttrValue::String(s)) => Some(*s), _ => None } }
    pub fn attr_ints(&self, name: &str) -> Option<&[i64]> { match self.attr(name) { Some(AttrValue::Ints(v)) => Some(v), _ => None } }
}

enum TensorData { F32(Vec<f32>), I64(Vec<i64>), I32 }
pub(super) struct Tensor { pub dims: Vec<usize>, data: TensorData }

/// Expected ONNX multidirectional broadcast layout of a constant `f32` operand against an activation tensor.
#[derive(Clone, Copy)]
pub(super) enum Broadcast {
    /// Rank-preserving scalar (`dims.len() <= max_rank`, every dim `== 1`).
    Scalar { max_rank: usize },
    /// Per-channel NCHW `[N, C, H, W]` broadcast along axis 1 (`[1, C, 1, 1]` or `[C, 1, 1]`; scalar when `C == 1`).
    NchwChannel(usize),
    /// Last-axis broadcast onto a rank-`rank` tensor `[..., len]` (`[len]`, `[1, len]`, ..., `[1, .., len]`; scalar when `len == 1`).
    LastAxis { rank: usize, len: usize },
}

impl Broadcast {
    pub fn matches_dims(self, dims: &[usize]) -> bool {
        match self {
            Broadcast::Scalar { max_rank } => dims.len() <= max_rank && dims.iter().all(|&d| d == 1),
            Broadcast::NchwChannel(c) => match c {
                0 => false,
                1 => dims.len() <= 4 && dims.iter().all(|&d| d == 1),
                c => dims == [1, c, 1, 1] || dims == [c, 1, 1],
            },
            Broadcast::LastAxis { rank, len } => match len {
                0 => false,
                _ if dims.len() > rank => false,
                1 => dims.iter().all(|&d| d == 1),
                n => dims.last() == Some(&n) && dims[..dims.len() - 1].iter().all(|&d| d == 1),
            },
        }
    }
}

impl Tensor {
    pub fn as_f32(&self) -> Option<&[f32]> { match &self.data { TensorData::F32(v) => Some(v), _ => None } }
    pub fn as_f32_1d(&self, len: usize) -> Option<&[f32]> { let s = self.as_f32()?; (self.dims == [len] && s.len() == len).then_some(s) }
    pub fn as_f32_broadcast(&self, bcast: Broadcast) -> Option<&[f32]> { let s = self.as_f32()?; bcast.matches_dims(&self.dims).then_some(s) }
    pub fn as_i64_1d(&self) -> Option<&[i64]> { let s = match &self.data { TensorData::I64(v) => v.as_slice(), _ => return None }; (self.dims == [s.len()]).then_some(s) }
    pub fn as_i64_scalar(&self) -> Option<i64> { let s = match &self.data { TensorData::I64(v) => v.as_slice(), _ => return None }; (self.dims.is_empty() && s.len() == 1).then(|| s[0]) }
}

pub(super) struct Graph<'a> { pub input: &'a str, pub output: &'a str, pub opset: i64, pub nodes: Vec<Node<'a>>, pub initializers: HashMap<&'a str, Tensor> }

/// Parse an ONNX `ModelProto` (opset 7..=19, single FLOAT input/output) into a zero-copy `Graph`,
/// collapsing `Identity` chains and folding `Constant` tensors into `initializers`.
#[inline(never)]
pub(super) fn parse_onnx(bytes: &[u8]) -> Option<Graph<'_>> {
    let (mut graph_bytes, mut opset) = (None, 0i64);
    Proto::scan(bytes, &mut |p, f, w| {
        match (f, w) {
            (7, 2) => graph_bytes = Some(p.bytes()?),
            (8, 2) => {
                let (mut domain, mut ver) = ("", 0i64);
                Proto::scan(p.bytes()?, &mut |q, f, w| { match (f, w) { (1, 2) => domain = q.str()?, (2, 0) => ver = q.varint()? as i64, (_, w) => q.skip(w)? } Some(()) })?;
                if domain.is_empty() { opset = ver; }
            }
            (_, w) => p.skip(w)?,
        }
        Some(())
    })?;
    if !(7..=19).contains(&opset) { return None; }

    let (mut raw_nodes, mut initializers, mut inputs, mut outputs) = (Vec::new(), HashMap::new(), Vec::new(), Vec::new());
    Proto::scan(graph_bytes?, &mut |p, f, w| {
        match (f, w) {
            (1, 2) => raw_nodes.push(parse_node(p.bytes()?)?),
            (5, 2) => { let (k, t) = parse_tensor(p.bytes()?)?; initializers.insert(k, t); }
            (11, 2) => inputs.push(parse_vi(p.bytes()?)?),
            (12, 2) => outputs.push(parse_vi(p.bytes()?)?),
            (_, w) => p.skip(w)?,
        }
        Some(())
    })?;

    let (mut alias, mut nodes): (HashMap<&str, &str>, Vec<Node<'_>>) = (HashMap::new(), Vec::with_capacity(raw_nodes.len()));
    for mut n in raw_nodes {
        if !alias.is_empty() { for inp in &mut n.inputs { if let Some(&t) = alias.get(*inp) { *inp = t; } } }
        if n.op_type == "Identity" { alias.insert(n.output, n.inputs.pop()?); }
        else if n.op_type == "Constant" && let Some(i) = n.attrs.iter().rposition(|(k, _)| *k == "value") && matches!(n.attrs[i].1, AttrValue::Tensor(_)) {
            if let (_, AttrValue::Tensor(t)) = n.attrs.swap_remove(i) { initializers.insert(n.output, t); }
        } else { nodes.push(n); }
    }
    if outputs.len() != 1 || !outputs[0].1 { return None; }
    let (output, mut input) = (alias.get(outputs[0].0).copied().unwrap_or(outputs[0].0), None);
    for (name, float_ok) in inputs {
        if !initializers.contains_key(name) && (!float_ok || input.replace(name).is_some()) { return None; }
    }
    Some(Graph { input: input?, output, opset, nodes, initializers })
}

#[inline(never)]
fn parse_vi(bytes: &[u8]) -> Option<(&str, bool)> {
    let (mut name, mut float_ok) = ("", true);
    Proto::scan(bytes, &mut |q, f, w| {
        match (f, w) {
            (1, 2) => name = q.str()?,
            (2, 2) => Proto::scan(q.bytes()?, &mut |t, tf, tw| {
                match (tf, tw) {
                    (1, 2) => Proto::scan(t.bytes()?, &mut |tt, ttf, ttw| {
                        match (ttf, ttw) {
                            (1, 0) => if tt.varint()? != 1 { float_ok = false; },
                            (_, w) => tt.skip(w)?,
                        }
                        Some(())
                    })?,
                    (4 | 5 | 7 | 8 | 9, 2) => { float_ok = false; t.skip(tw)?; }
                    (_, w) => t.skip(w)?,
                }
                Some(())
            })?,
            (_, w) => q.skip(w)?,
        }
        Some(())
    })?;
    Some((name, float_ok))
}

#[inline(never)]
fn parse_node(bytes: &[u8]) -> Option<Node<'_>> {
    let (mut inputs, mut output, mut n_out, mut op_type, mut attrs) = (Vec::new(), "", 0usize, "", Vec::new());
    Proto::scan(bytes, &mut |p, f, w| {
        match (f, w) {
            (1, 2) => inputs.push(p.str()?),
            (2, 2) => { output = p.str()?; n_out += 1; }
            (4, 2) => op_type = p.str()?,
            (5, 2) => attrs.push(parse_attribute(p.bytes()?)?),
            (7, 2) => if !p.bytes()?.is_empty() { return None; }, // Custom operator domain.
            (_, w) => p.skip(w)?,
        }
        Some(())
    })?;
    let arity = match op_type {
        "Constant" => 0..=0, "Conv" => 2..=3, "Concat" => 2..=4, "Resize" => 3..=3, "Slice" => 1..=5, "BatchNormalization" => 5..=5,
        "Add" | "ConvTranspose" | "Div" | "MatMul" | "Mul" | "Pow" | "Reshape" | "Sub" => 2..=2,
        _ => 1..=1,
    };
    (arity.contains(&inputs.len()) && n_out == 1 && !output.is_empty()).then_some(Node { op_type, inputs, output, attrs })
}

#[inline(never)]
fn parse_attribute(bytes: &[u8]) -> Option<(&str, AttrValue<'_>)> {
    let (mut name, mut attr_type, mut f_val, mut i_val, mut s_val, mut t_val, mut ints) = ("", 0i64, None, None, None, None, Vec::new());
    Proto::scan(bytes, &mut |p, f, w| {
        match (f, w) {
            (1, 2) => name = p.str()?, (2, 5) => f_val = Some(p.f32()?), (3, 0) => i_val = Some(p.varint()? as i64),
            (4, 2) => s_val = Some(p.bytes()?), (5, 2) => t_val = Some(parse_tensor(p.bytes()?)?.1),
            (8, w @ (0 | 2)) => p.varints(w, &mut |v| { ints.push(v as i64); Some(()) })?,
            (20, 0) => attr_type = p.varint()? as i64,
            // Reject unsupported attribute payload fields (graph, floats, strings, tensors, graphs, type_proto, ref, sparse).
            (6 | 7 | 9 | 10 | 11 | 14 | 15 | 21 | 22 | 23, _) => return None,
            (_, w) => p.skip(w)?,
        }
        Some(())
    })?;
    let t = if attr_type != 0 { attr_type }
        else if f_val.is_some() { 1 } else if i_val.is_some() { 2 } else if s_val.is_some() { 3 }
        else if t_val.is_some() { 4 } else if !ints.is_empty() { 7 } else { return None; };
    let val = match t {
        1 => AttrValue::Float(f_val.unwrap_or(0.0)), 2 => AttrValue::Int(i_val.unwrap_or(0)),
        3 => AttrValue::String(std::str::from_utf8(s_val.unwrap_or(&[])).ok()?), 4 => AttrValue::Tensor(t_val?),
        7 => AttrValue::Ints(ints), _ => return None,
    };
    Some((name, val))
}

fn decode_raw<const N: usize, T>(raw: &[u8], expected: usize, f: impl Fn([u8; N]) -> T) -> Option<Vec<T>> {
    (raw.len() == expected.checked_mul(N)?).then(|| raw.as_chunks::<N>().0.iter().map(|&c| f(c)).collect())
}

#[inline(never)]
fn parse_tensor(bytes: &[u8]) -> Option<(&str, Tensor)> {
    let (mut dims, mut data_type, mut name, mut raw_data, mut float_data, mut int32_data, mut int64_data) = (Vec::new(), 0i32, "", None, Vec::new(), Vec::new(), Vec::new());
    Proto::scan(bytes, &mut |p, f, w| {
        match (f, w) {
            (1, w @ (0 | 2)) => p.varints(w, &mut |v| { dims.push(usize::try_from(v as i64).ok()?); Some(()) })?,
            (2, 0) => data_type = p.varint()? as i32,
            (4, 5) => float_data.push(p.f32()?),
            (4, 2) => { let b = p.bytes()?; if !b.len().is_multiple_of(4) { return None; } float_data.extend(b.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c))); }
            (5, w @ (0 | 2)) => p.varints(w, &mut |v| { int32_data.push(v as i32); Some(()) })?,
            (7, w @ (0 | 2)) => p.varints(w, &mut |v| { int64_data.push(v as i64); Some(()) })?,
            (8, 2) => name = p.str()?, (9, 2) => raw_data = Some(p.bytes()?),
            (14, 0) => if p.varint()? != 0 { return None; }, // External tensor data.
            (_, w) => p.skip(w)?,
        }
        Some(())
    })?;
    if dims != [0] && dims.contains(&0) { return None; }
    let expected: usize = dims.iter().try_fold(1usize, |a, &d| a.checked_mul(d))?;
    let data = match (data_type, raw_data) {
        (1, Some(r)) => TensorData::F32(decode_raw(r, expected, f32::from_le_bytes)?),
        (1, None) if float_data.len() == expected => TensorData::F32(float_data),
        (10, Some(r)) => TensorData::F32(decode_raw(r, expected, |c| f16_to_f32(u16::from_le_bytes(c)))?),
        (10, None) if int32_data.len() == expected => TensorData::F32(int32_data.into_iter().map(|x| f16_to_f32(x as u16)).collect()),
        (7, Some(r)) => TensorData::I64(decode_raw(r, expected, i64::from_le_bytes)?),
        (7, None) if int64_data.len() == expected => TensorData::I64(int64_data),
        (6, Some(r)) if r.len() == expected.checked_mul(4)? => TensorData::I32,
        (6, None) if int32_data.len() == expected => TensorData::I32,
        _ => return None,
    };
    Some((name, Tensor { dims, data }))
}

fn f16_to_f32(h: u16) -> f32 {
    let (sign, exp, mant) = (((h & 0x8000) as u32) << 16, (h >> 10) & 0x1f, (h & 0x03ff) as u32);
    f32::from_bits(match exp {
        0 if mant == 0 => sign,
        0 => { let sh = mant.leading_zeros() - 21; sign | ((113 - sh) << 23) | (((mant << sh) & 0x03ff) << 13) }
        31 => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | (((exp as u32) + 112) << 23) | (mant << 13),
    })
}

struct Proto<'a>(&'a [u8]);
impl<'a> Proto<'a> {
    #[inline(never)]
    fn scan(bytes: &'a [u8], f: &mut dyn FnMut(&mut Self, u32, u8) -> Option<()>) -> Option<()> {
        let mut p = Proto(bytes);
        while !p.0.is_empty() { let t = p.varint()?; f(&mut p, (t >> 3) as u32, (t & 7) as u8)?; }
        Some(())
    }
    #[inline]
    fn varint(&mut self) -> Option<u64> {
        let (mut out, mut shift) = (0u64, 0u32);
        while shift < 64 {
            let (&b, rest) = self.0.split_first()?;
            (self.0, out) = (rest, out | (((b & 0x7f) as u64) << shift));
            if b & 0x80 == 0 { return Some(out); }
            shift += 7;
        }
        None
    }
    fn take(&mut self, len: usize) -> Option<&'a [u8]> { let (h, r) = self.0.split_at_checked(len)?; self.0 = r; Some(h) }
    #[inline(never)] fn bytes(&mut self) -> Option<&'a [u8]> { let len = usize::try_from(self.varint()?).ok()?; self.take(len) }
    #[inline(never)] fn str(&mut self) -> Option<&'a str> { std::str::from_utf8(self.bytes()?).ok() }
    fn f32(&mut self) -> Option<f32> { Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?)) }
    #[inline(never)] fn varints(&mut self, wire: u8, push: &mut dyn FnMut(u64) -> Option<()>) -> Option<()> {
        match wire { 0 => push(self.varint()?), 2 => { let mut s = Proto(self.bytes()?); while !s.0.is_empty() { push(s.varint()?)?; } Some(()) } _ => None }
    }
    #[inline(never)] fn skip(&mut self, wire: u8) -> Option<()> {
        match wire { 0 => self.varint().map(|_| ()), 1 => self.take(8).map(|_| ()), 2 => self.bytes().map(|_| ()), 5 => self.take(4).map(|_| ()), _ => None }
    }
}

#[cfg(test)]
pub(super) mod test_pb {
    use super::super::blocks::Cursor;
    use super::parse_onnx;

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop { let b = (v & 0x7f) as u8; v >>= 7; out.push(if v != 0 { b | 0x80 } else { b }); if v == 0 { break; } }
    }
    fn bytes(out: &mut Vec<u8>, f: u32, b: &[u8]) { varint(out, ((f as u64) << 3) | 2); varint(out, b.len() as u64); out.extend_from_slice(b); }
    fn str_f(out: &mut Vec<u8>, f: u32, s: &str) { bytes(out, f, s.as_bytes()); }
    fn int_f(out: &mut Vec<u8>, f: u32, v: i64) { varint(out, (f as u64) << 3); varint(out, v as u64); }
    fn vi(name: &str, elem_type: Option<i64>) -> Vec<u8> {
        let mut v = Vec::new(); str_f(&mut v, 1, name);
        if let Some(et) = elem_type { let (mut tt, mut tp) = (Vec::new(), Vec::new()); int_f(&mut tt, 1, et); bytes(&mut tp, 1, &tt); bytes(&mut v, 2, &tp); }
        v
    }
    pub fn attr_i(name: &str, v: i64) -> Vec<u8> { let mut a = Vec::new(); str_f(&mut a, 1, name); int_f(&mut a, 3, v); int_f(&mut a, 20, 2); a }
    pub fn attr_f(name: &str, v: f32) -> Vec<u8> { let mut a = Vec::new(); str_f(&mut a, 1, name); varint(&mut a, (2 << 3) | 5); a.extend_from_slice(&v.to_le_bytes()); int_f(&mut a, 20, 1); a }
    pub fn attr_s(name: &str, v: &str) -> Vec<u8> { let mut a = Vec::new(); str_f(&mut a, 1, name); str_f(&mut a, 4, v); int_f(&mut a, 20, 3); a }
    pub fn attr_ints(name: &str, vs: &[i64]) -> Vec<u8> { let mut a = Vec::new(); str_f(&mut a, 1, name); for &v in vs { int_f(&mut a, 8, v); } int_f(&mut a, 20, 7); a }
    pub fn node(op: &str, ins: &[&str], out_name: &str, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut n = Vec::new();
        for &i in ins { str_f(&mut n, 1, i); }
        str_f(&mut n, 2, out_name); str_f(&mut n, 4, op);
        for a in attrs { bytes(&mut n, 5, a); }
        n
    }
    pub fn f32_tensor(name: &str, dims: &[i64], vals: &[f32]) -> Vec<u8> {
        let mut t = Vec::new();
        for &d in dims { int_f(&mut t, 1, d); }
        int_f(&mut t, 2, 1); str_f(&mut t, 8, name);
        bytes(&mut t, 9, &vals.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
        t
    }
    pub fn i64_tensor(name: &str, dims: &[i64], vals: &[i64]) -> Vec<u8> {
        let mut t = Vec::new();
        for &d in dims { int_f(&mut t, 1, d); }
        int_f(&mut t, 2, 7); str_f(&mut t, 8, name);
        bytes(&mut t, 9, &vals.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
        t
    }
    fn model_vi(opset: i64, in_vi: &[u8], out_vi: &[u8], nodes: &[Vec<u8>], inits: &[Vec<u8>]) -> Vec<u8> {
        let (mut g, mut op, mut m) = (Vec::new(), Vec::new(), Vec::new());
        for n in nodes { bytes(&mut g, 1, n); }
        for t in inits { bytes(&mut g, 5, t); }
        bytes(&mut g, 11, in_vi); bytes(&mut g, 12, out_vi);
        int_f(&mut op, 2, opset); bytes(&mut m, 7, &g); bytes(&mut m, 8, &op); m
    }
    fn model(opset: i64, in_et: Option<i64>, out_et: Option<i64>, nodes: &[Vec<u8>], inits: &[Vec<u8>], out_name: &str) -> Vec<u8> {
        model_vi(opset, &vi("x", in_et), &vi(out_name, out_et), nodes, inits)
    }
    pub fn with_cursor<R>(opset: i64, nodes: &[Vec<u8>], inits: &[Vec<u8>], f: impl FnOnce(&Cursor<'_>) -> R) -> R {
        let b = model(opset, Some(1), Some(1), nodes, inits, "y");
        f(&Cursor::new(&parse_onnx(&b).unwrap()))
    }

    #[test]
    fn onnx_parser_guards() {
        let relu = [node("Relu", &["x"], "y", &[])];
        // 1. Opset range 7..=19
        for (op, ok) in [(6, false), (7, true), (10, true), (11, true), (19, true), (20, false)] {
            assert_eq!(parse_onnx(&model(op, Some(1), Some(1), &relu, &[], "y")).is_some(), ok);
        }
        // 2. Non-FLOAT / non-tensor ValueInfoProto rejected; omitted type allowed
        for (ie, oe, ok) in [(None, None, true), (Some(10), Some(1), false), (Some(1), Some(7), false)] {
            assert_eq!(parse_onnx(&model(14, ie, oe, &relu, &[], "y")).is_some(), ok);
        }
        let (mut opq_vi, mut opq_tp) = (Vec::new(), Vec::new());
        str_f(&mut opq_vi, 1, "x"); bytes(&mut opq_tp, 7, &[]); bytes(&mut opq_vi, 2, &opq_tp);
        assert!(parse_onnx(&model_vi(14, &opq_vi, &vi("y", Some(1)), &relu, &[])).is_none());
        // 3. Unknown / unsupported AttrType rejected instead of silently dropped
        let (mut floats_attr, mut unk_attr) = (Vec::new(), Vec::new());
        str_f(&mut floats_attr, 1, "bad"); bytes(&mut floats_attr, 7, &1.0f32.to_le_bytes()); int_f(&mut floats_attr, 20, 6);
        str_f(&mut unk_attr, 1, "unk"); int_f(&mut unk_attr, 20, 99);
        for attr in [floats_attr, unk_attr] {
            assert!(parse_onnx(&model(14, Some(1), Some(1), &[node("Relu", &["x"], "y", &[attr])], &[], "y")).is_none());
        }
        // 4. O(N) Identity chain alias resolution + cycle termination
        let names: Vec<String> = (0..=1000).map(|i| if i == 0 { "x".into() } else { format!("id_{i}") }).collect();
        let id_nodes: Vec<_> = (0..1000).map(|i| node("Identity", &[&names[i]], &names[i + 1], &[])).collect();
        let b_id = model(14, Some(1), Some(1), &id_nodes, &[], &names[1000]);
        let g_id = parse_onnx(&b_id).unwrap();
        assert_eq!((g_id.input, g_id.output, g_id.nodes.len()), ("x", "x", 0));
        let cyc = [node("Identity", &["b"], "a", &[]), node("Identity", &["a"], "b", &[])];
        assert!(parse_onnx(&model(14, Some(1), Some(1), &cyc, &[], "b")).is_some());
    }
}
