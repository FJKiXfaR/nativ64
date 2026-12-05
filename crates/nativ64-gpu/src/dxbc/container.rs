//! The DXBC container: header, chunk table, signatures, resource definitions, statistics.
//! The checksum is not verified.

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a DXBC blob (magic or size).
    Magic,
    /// A table or chunk reaches outside the blob.
    Truncated,
}

pub struct Chunk<'a> {
    pub tag: [u8; 4],
    pub data: &'a [u8],
}

pub struct Container<'a> {
    pub chunks: Vec<Chunk<'a>>,
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// A NUL-terminated string at `o`.
fn cstr(b: &[u8], o: usize) -> Option<String> {
    let s = b.get(o..)?;
    let n = s.iter().position(|&c| c == 0)?;
    Some(String::from_utf8_lossy(&s[..n]).into_owned())
}

/// Splits a blob into chunks.
pub fn parse(bytes: &[u8]) -> Result<Container<'_>, Error> {
    if bytes.len() < 32 || &bytes[0..4] != b"DXBC" {
        return Err(Error::Magic);
    }
    let total = u32_at(bytes, 24).ok_or(Error::Magic)? as usize;
    let count = u32_at(bytes, 28).ok_or(Error::Magic)? as usize;
    if total > bytes.len() || count > 1024 {
        return Err(Error::Truncated);
    }
    let bytes = &bytes[..total.max(32).min(bytes.len())];
    let mut chunks = Vec::with_capacity(count);
    for i in 0..count {
        let off = u32_at(bytes, 32 + 4 * i).ok_or(Error::Truncated)? as usize;
        let tag = bytes.get(off..off + 4).ok_or(Error::Truncated)?;
        let size = u32_at(bytes, off + 4).ok_or(Error::Truncated)? as usize;
        let data = bytes.get(off + 8..off + 8 + size).ok_or(Error::Truncated)?;
        chunks.push(Chunk {
            tag: [tag[0], tag[1], tag[2], tag[3]],
            data,
        });
    }
    Ok(Container { chunks })
}

/// One signature element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigElement {
    pub name: String,
    pub semantic_index: u32,
    /// `D3D_NAME` system value (0 = none).
    pub system_value: u32,
    /// 0 unknown, 1 uint, 2 sint, 3 float.
    pub component_type: u32,
    pub register: u32,
    /// Components the shader declares (bit 0 = x).
    pub mask: u8,
    /// Components it reads (input) or never writes (output).
    pub rw_mask: u8,
    pub stream: u32,
}

/// One shader resource binding of `RDEF`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub name: String,
    /// `D3D_SHADER_INPUT_TYPE`: 0 cbuffer, 1 tbuffer, 2 texture, 3 sampler, 4.. UAVs.
    pub kind: u32,
    pub return_type: u32,
    pub dimension: u32,
    pub bind_point: u32,
    pub bind_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub offset: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantBuffer {
    pub name: String,
    pub size: u32,
    pub variables: Vec<Variable>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rdef {
    pub major: u16,
    pub minor: u16,
    pub bindings: Vec<Binding>,
    pub buffers: Vec<ConstantBuffer>,
}

impl<'a> Container<'a> {
    pub fn chunk(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        self.chunks.iter().find(|c| &c.tag == tag).map(|c| c.data)
    }

    /// The program chunk (`SHEX`, else `SHDR`).
    pub fn program(&self) -> Option<&'a [u8]> {
        self.chunk(b"SHEX").or_else(|| self.chunk(b"SHDR"))
    }

    /// A signature chunk (`ISGN`, `OSGN`, `PCSG`, `ISG1`, `OSG1`, `OSG5`).
    pub fn signature(&self, tag: &[u8; 4]) -> Option<Vec<SigElement>> {
        let d = self.chunk(tag)?;
        // ISG1/OSG1 and OSG5 start each element with a stream index; ISG1/OSG1 end with a
        // minimum precision.
        let (stride, stream_first) = match tag {
            b"OSG5" => (28, true),
            b"ISG1" | b"OSG1" => (32, true),
            _ => (24, false),
        };
        let count = u32_at(d, 0)? as usize;
        let mut out = Vec::with_capacity(count.min(256));
        for i in 0..count.min(256) {
            let mut o = 8 + i * stride;
            let stream = if stream_first {
                let s = u32_at(d, o)?;
                o += 4;
                s
            } else {
                0
            };
            let name_off = u32_at(d, o)? as usize;
            out.push(SigElement {
                name: cstr(d, name_off)?,
                semantic_index: u32_at(d, o + 4)?,
                system_value: u32_at(d, o + 8)?,
                component_type: u32_at(d, o + 12)?,
                register: u32_at(d, o + 16)?,
                mask: (u32_at(d, o + 20)? & 0xff) as u8,
                rw_mask: ((u32_at(d, o + 20)? >> 8) & 0xff) as u8,
                stream,
            });
        }
        Some(out)
    }

    /// The `RDEF` chunk: resource bindings and constant buffers (names, sizes, variables).
    pub fn rdef(&self) -> Option<Rdef> {
        let d = self.chunk(b"RDEF")?;
        let cb_count = u32_at(d, 0)? as usize;
        let cb_off = u32_at(d, 4)? as usize;
        let bind_count = u32_at(d, 8)? as usize;
        let bind_off = u32_at(d, 12)? as usize;
        let ver = u32_at(d, 16)?;
        let (minor, major) = ((ver & 0xff) as u16, ((ver >> 8) & 0xff) as u16);
        let mut r = Rdef {
            major,
            minor,
            ..Rdef::default()
        };
        for i in 0..bind_count.min(1024) {
            let o = bind_off + i * 32;
            r.bindings.push(Binding {
                name: cstr(d, u32_at(d, o)? as usize)?,
                kind: u32_at(d, o + 4)?,
                return_type: u32_at(d, o + 8)?,
                dimension: u32_at(d, o + 12)?,
                bind_point: u32_at(d, o + 20)?,
                bind_count: u32_at(d, o + 24)?,
            });
        }
        let var_stride = if major >= 5 { 40 } else { 24 };
        for i in 0..cb_count.min(1024) {
            let o = cb_off + i * 24;
            let nvars = u32_at(d, o + 4)? as usize;
            let voff = u32_at(d, o + 8)? as usize;
            let mut variables = Vec::new();
            for j in 0..nvars.min(4096) {
                let vo = voff + j * var_stride;
                variables.push(Variable {
                    name: cstr(d, u32_at(d, vo)? as usize)?,
                    offset: u32_at(d, vo + 4)?,
                    size: u32_at(d, vo + 8)?,
                });
            }
            r.buffers.push(ConstantBuffer {
                name: cstr(d, u32_at(d, o)? as usize)?,
                size: u32_at(d, o + 12)?,
                variables,
            });
        }
        Some(r)
    }

    /// The `STAT` chunk as words (instruction count first, temp registers second).
    pub fn stat(&self) -> Option<Vec<u32>> {
        let d = self.chunk(b"STAT")?;
        Some(
            d.as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect(),
        )
    }
}

/// Test helper: builds a container from `(tag, data)` chunks.
pub fn build(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let head = 32 + 4 * chunks.len();
    let total = head + chunks.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    let mut off = head;
    for (_, d) in chunks {
        out.extend_from_slice(&(off as u32).to_le_bytes());
        off += 8 + d.len();
    }
    for (t, d) in chunks {
        out.extend_from_slice(*t);
        out.extend_from_slice(&(d.len() as u32).to_le_bytes());
        out.extend_from_slice(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn chunks_round_trip() {
        let b = build(&[(b"SHEX", w(&[1, 2])), (b"STAT", w(&[7, 3]))]);
        let c = parse(&b).unwrap();
        assert_eq!(c.chunks.len(), 2);
        assert_eq!(c.program().unwrap(), &w(&[1, 2])[..]);
        assert_eq!(c.stat().unwrap(), vec![7, 3]);
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse(b"nope").err(), Some(Error::Magic));
        let mut b = build(&[(b"SHEX", w(&[1]))]);
        b[32] = 0xff; // chunk offset past the end
        assert_eq!(parse(&b).err(), Some(Error::Truncated));
    }

    #[test]
    fn isgn_elements() {
        // one element "POSITION0" at register 0, mask xyzw, float
        // layout: count, key, name_off, sem_idx, sysval, type, register, mask word
        let mut d = w(&[1, 8, 32, 0, 0, 3, 0, 0x0f]);
        d.extend_from_slice(b"POSITION\0");
        let b = build(&[(b"ISGN", d)]);
        let c = parse(&b).unwrap();
        let s = c.signature(b"ISGN").unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "POSITION");
        assert_eq!(s[0].component_type, 3);
        assert_eq!(s[0].mask, 0x0f);
        assert!(c.signature(b"OSGN").is_none());
    }

    #[test]
    fn osg5_has_stream_first() {
        let mut d = w(&[1, 8, 2, 36, 0, 0, 3, 1, 0x07]);
        d.extend_from_slice(b"TEXCOORD\0");
        let b = build(&[(b"OSG5", d)]);
        let s = parse(&b).unwrap().signature(b"OSG5").unwrap();
        assert_eq!(s[0].stream, 2);
        assert_eq!(s[0].name, "TEXCOORD");
        assert_eq!(s[0].register, 1);
        assert_eq!(s[0].mask, 0x07);
    }

    #[test]
    fn rdef_binding_and_buffer() {
        // header 28 bytes: cb_count, cb_off, bind_count, bind_off, version, flags, creator
        let mut d = w(&[1, 28, 1, 52, 0x0500, 0, 0]);
        // cbuffer at 28 (24 bytes): name_off, nvars, var_off, size, flags, type
        d.extend(w(&[0, 1, 0, 16, 0, 0]));
        // binding at 52 (32 bytes)
        d.extend(w(&[0, 0, 0, 0, 0, 0, 1, 0]));
        // variable at 84 (40 bytes, SM5)
        d.extend(w(&[0, 0, 16, 0, 0, 0, 0, 0, 0, 0]));
        d.extend_from_slice(b"cb\0");
        let end = d.len() as u32 - 3;
        // patch offsets
        d[28..32].copy_from_slice(&end.to_le_bytes());
        d[36..40].copy_from_slice(&84u32.to_le_bytes());
        d[52..56].copy_from_slice(&end.to_le_bytes());
        d[84..88].copy_from_slice(&end.to_le_bytes());
        let b = build(&[(b"RDEF", d)]);
        let r = parse(&b).unwrap().rdef().unwrap();
        assert_eq!(r.major, 5);
        assert_eq!(r.bindings[0].name, "cb");
        assert_eq!(r.bindings[0].bind_count, 1);
        assert_eq!(r.buffers[0].size, 16);
        assert_eq!(r.buffers[0].variables[0].size, 16);
    }
}
