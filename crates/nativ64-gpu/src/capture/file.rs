//! The capture directory: how a frame capture is written (live) and read back (replay).
//!
//! ```text
//! capture.bin   header, then events (Execute, Present) in the order the backend saw them
//! memory.bin    granules: 64 KiB of title memory each, with a committed-page bitmap
//! objects.bin   every object the replay recreates, and the view registry (deflated)
//! images.bin    the GPU-owned images at the start of the window, raw per subresource
//! ```
//!
//! Every file starts with an 8-byte magic and a `u32` version ([`FORMAT_VERSION`]); a reader
//! refuses another version. All integers are little-endian ([`Wire`]).
//!
//! A granule is the 64 KiB of title memory at a 64 KiB-aligned address. Bit `i` of its bitmap
//! says that 4 KiB page `i` was committed when it was copied; the bytes of the other pages are
//! zero and must not be written back. Granules are numbered in the order they were added
//! (their id); an execute names the granules valid at its start by id. A granule whose pages
//! are all zero takes no bytes. Adding a granule whose content (and bitmap) equals the last
//! one stored for the same address returns that one's id instead of storing it again.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::capture::objects::{
    CommandSignatureCapture, HeapCapture, PipelineCapture, QueryHeapCapture, ResourceCapture,
    RootSignatureCapture,
};
use crate::capture::wire::{from_bytes, to_bytes, wire_struct, Reader, Wire, WireError};
use crate::d3d12::command::{Command, Rect};
use crate::d3d12::descriptor::View;
use crate::d3d12::resource::ResourceDesc;
use crate::fx::HashMap;

/// The version of every file of the directory.
pub const FORMAT_VERSION: u32 = 1;
/// The bytes of a granule.
pub const GRANULE: usize = 64 << 10;
/// The bytes of a committed-page bit.
pub const PAGE: usize = 4096;

const CAPTURE_MAGIC: &[u8; 8] = b"N64CAP01";
const MEMORY_MAGIC: &[u8; 8] = b"N64MEM01";
const OBJECTS_MAGIC: &[u8; 8] = b"N64OBJ01";
const IMAGES_MAGIC: &[u8; 8] = b"N64IMG01";

/// Why a capture could not be written or read.
#[derive(Debug)]
pub enum CaptureError {
    Io(std::io::Error),
    Wire(WireError),
    /// A file that is not what it should be (magic, version, a record that makes no sense).
    Format(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::Io(e) => write!(f, "{e}"),
            CaptureError::Wire(e) => write!(f, "{e}"),
            CaptureError::Format(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<std::io::Error> for CaptureError {
    fn from(e: std::io::Error) -> Self {
        CaptureError::Io(e)
    }
}

impl From<WireError> for CaptureError {
    fn from(e: WireError) -> Self {
        CaptureError::Wire(e)
    }
}

pub type FileResult<T> = std::result::Result<T, CaptureError>;

/// What the capture header says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The presented frame the window opened after.
    pub frame: u64,
    /// The device the capture was made on.
    pub device: String,
}
wire_struct!(Header { frame, device });

/// The backend's counters over the window, as the live present line prints them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveStats {
    pub drawn: u64,
    pub skip_pipeline: u64,
    pub skip_memory: u64,
    pub skip_target: u64,
    pub skip_state: u64,
    pub dispatched: u64,
}
wire_struct!(LiveStats {
    drawn,
    skip_pipeline,
    skip_memory,
    skip_target,
    skip_state,
    dispatched
});

/// One call of the backend boundary.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// `execute(lists)`, with the granules (ids) of title memory valid when it started.
    Execute {
        lists: Vec<Vec<Command>>,
        granules: Vec<u32>,
    },
    /// `present(planes)` with what the live run measured over the window.
    Present {
        planes: Vec<(usize, Option<Rect>)>,
        stats: LiveStats,
    },
}

const EV_EXECUTE: u8 = 1;
const EV_PRESENT: u8 = 2;

impl Event {
    fn encode(&self) -> (u8, Vec<u8>) {
        let mut w = Vec::new();
        match self {
            Event::Execute { lists, granules } => {
                lists.put(&mut w);
                granules.put(&mut w);
                (EV_EXECUTE, w)
            }
            Event::Present { planes, stats } => {
                planes.put(&mut w);
                stats.put(&mut w);
                (EV_PRESENT, w)
            }
        }
    }

    fn decode(tag: u8, payload: &[u8]) -> FileResult<Event> {
        let mut r = Reader::new(payload);
        let e = match tag {
            EV_EXECUTE => Event::Execute {
                lists: Wire::get(&mut r)?,
                granules: Wire::get(&mut r)?,
            },
            EV_PRESENT => Event::Present {
                planes: Wire::get(&mut r)?,
                stats: Wire::get(&mut r)?,
            },
            t => {
                return Err(WireError::BadTag {
                    ty: "Event",
                    tag: u64::from(t),
                }
                .into())
            }
        };
        if !r.is_empty() {
            return Err(WireError::BadValue("trailing bytes").into());
        }
        Ok(e)
    }
}

/// The objects of a capture, each with its address, and the view registry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Objects {
    pub resources: Vec<ResourceCapture>,
    pub heaps: Vec<HeapCapture>,
    pub pipelines: Vec<PipelineCapture>,
    pub root_signatures: Vec<RootSignatureCapture>,
    pub command_signatures: Vec<CommandSignatureCapture>,
    pub query_heaps: Vec<QueryHeapCapture>,
    pub views: Vec<(u32, View)>,
}
wire_struct!(Objects {
    resources,
    heaps,
    pipelines,
    root_signatures,
    command_signatures,
    query_heaps,
    views
});

/// A GPU-owned image at the start of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageHeader {
    /// The resource object (the pointer commands name).
    pub obj: usize,
    /// The title memory it covers.
    pub address: u64,
    pub desc: ResourceDesc,
    /// The Vulkan format of the bytes (`vk::Format` raw value).
    pub format: i32,
}
wire_struct!(ImageHeader {
    obj,
    address,
    desc,
    format
});

/// One subresource of an image, as `vkCmdCopyImageToBuffer` lays it out (tightly packed rows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageSub {
    /// `vk::ImageAspectFlags` raw value: colour 1, depth 2, stencil 4.
    pub aspect: u32,
    pub mip: u32,
    pub layer: u32,
    pub data: Vec<u8>,
}

/// An image and all its subresources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageCapture {
    pub header: ImageHeader,
    pub subs: Vec<ImageSub>,
}

/// A granule read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Granule {
    /// The 64 KiB-aligned address.
    pub addr: u64,
    /// Bit `i`: page `i` (4 KiB) was committed.
    pub committed: u16,
    /// [`GRANULE`] bytes; the pages that were not committed are zero.
    pub data: Vec<u8>,
}

/// A fast 64-bit hash of `b` (not cryptographic): what tells two copies of a granule apart.
pub fn hash_bytes(b: &[u8]) -> u64 {
    const K: u64 = 0xff51_afd7_ed55_8ccd;
    let mut h = 0x9e37_79b9_7f4a_7c15u64 ^ b.len() as u64;
    let (chunks, rest) = b.as_chunks::<8>();
    for c in chunks {
        h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(K);
        h ^= h >> 32;
    }
    let mut tail = [0u8; 8];
    tail[..rest.len()].copy_from_slice(rest);
    h = (h ^ u64::from_le_bytes(tail)).wrapping_mul(K);
    h ^ (h >> 29)
}

fn deflate(b: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec(b, 1)
}

fn inflate(b: &[u8], limit: usize) -> FileResult<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_with_limit(b, limit)
        .map_err(|e| CaptureError::Format(format!("bad deflate data: {e:?}")))
}

fn put_header(w: &mut impl Write, magic: &[u8; 8]) -> std::io::Result<()> {
    w.write_all(magic)?;
    w.write_all(&FORMAT_VERSION.to_le_bytes())
}

fn check_header(r: &mut impl Read, magic: &[u8; 8], what: &str) -> FileResult<()> {
    let mut m = [0u8; 8];
    let mut v = [0u8; 4];
    r.read_exact(&mut m)
        .and_then(|_| r.read_exact(&mut v))
        .map_err(|_| CaptureError::Format(format!("{what} is too short")))?;
    if &m != magic {
        return Err(CaptureError::Format(format!(
            "{what} is not a capture file"
        )));
    }
    let v = u32::from_le_bytes(v);
    if v != FORMAT_VERSION {
        return Err(CaptureError::Format(format!(
            "{what} has format version {v}, this build reads {FORMAT_VERSION}"
        )));
    }
    Ok(())
}

/// A page-bitmap of the committed pages of a granule, from a per-page test.
pub fn bitmap(mut committed: impl FnMut(usize) -> bool) -> u16 {
    (0..GRANULE / PAGE).fold(0u16, |m, i| m | (u16::from(committed(i)) << i))
}

/// What the dedup remembers of a granule address.
struct Last {
    hash: u64,
    bitmap: u16,
    id: u32,
}

/// Writes a capture directory as the capture goes: events, granules and images are appended
/// (and compressed) at once, so nothing but the object lists waits in memory.
pub struct CaptureWriter {
    dir: PathBuf,
    events: BufWriter<File>,
    memory: BufWriter<File>,
    images: BufWriter<File>,
    last: HashMap<u64, Last>,
    /// Granules stored.
    pub granules: u32,
    /// Bytes of granule data before compression (bitmap-committed pages only), counting
    /// every call of [`CaptureWriter::add_granule`], and bytes written for it.
    pub memory_raw: u64,
    pub memory_written: u64,
    /// Images and bytes of subresources written (compressed).
    pub images_written: u32,
    pub image_raw: u64,
    pub image_bytes: u64,
    /// Events written.
    pub events_written: u32,
}

impl CaptureWriter {
    /// Creates `dir` (and its parents) and the files in it.
    pub fn create(dir: &Path, header: &Header) -> FileResult<CaptureWriter> {
        std::fs::create_dir_all(dir)?;
        let open = |name: &str, magic: &[u8; 8]| -> FileResult<BufWriter<File>> {
            let mut f = BufWriter::with_capacity(1 << 20, File::create(dir.join(name))?);
            put_header(&mut f, magic)?;
            Ok(f)
        };
        let mut events = open("capture.bin", CAPTURE_MAGIC)?;
        let h = to_bytes(header);
        events.write_all(&(h.len() as u64).to_le_bytes())?;
        events.write_all(&h)?;
        Ok(CaptureWriter {
            dir: dir.to_path_buf(),
            events,
            memory: open("memory.bin", MEMORY_MAGIC)?,
            images: open("images.bin", IMAGES_MAGIC)?,
            last: HashMap::default(),
            granules: 0,
            memory_raw: 0,
            memory_written: 0,
            images_written: 0,
            image_raw: 0,
            image_bytes: 0,
            events_written: 0,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Appends `e` to `capture.bin`.
    pub fn push_event(&mut self, e: &Event) -> FileResult<()> {
        let (tag, payload) = e.encode();
        self.events.write_all(&[tag])?;
        self.events
            .write_all(&(payload.len() as u64).to_le_bytes())?;
        self.events.write_all(&payload)?;
        self.events_written += 1;
        Ok(())
    }

    /// Stores the granule at `addr` (64 KiB aligned) with its committed-page `bitmap` and
    /// `data` ([`GRANULE`] bytes, zero in the pages the bitmap leaves out) and returns its id;
    /// the id of the last copy stored for `addr` when it is the same.
    pub fn add_granule(&mut self, addr: u64, bitmap: u16, data: &[u8]) -> FileResult<u32> {
        assert_eq!(data.len(), GRANULE, "a granule is {GRANULE} bytes");
        assert_eq!(addr % GRANULE as u64, 0, "a granule address is aligned");
        self.memory_raw += u64::from(bitmap.count_ones()) * PAGE as u64;
        let hash = hash_bytes(data);
        if let Some(l) = self.last.get(&addr) {
            if l.hash == hash && l.bitmap == bitmap {
                return Ok(l.id);
            }
        }
        let zero = data.iter().all(|&b| b == 0);
        let packed = if zero { Vec::new() } else { deflate(data) };
        let m = &mut self.memory;
        m.write_all(&addr.to_le_bytes())?;
        m.write_all(&bitmap.to_le_bytes())?;
        m.write_all(&[u8::from(!zero)])?;
        m.write_all(&(packed.len() as u32).to_le_bytes())?;
        m.write_all(&packed)?;
        self.memory_written += 15 + packed.len() as u64;
        let id = self.granules;
        self.granules += 1;
        self.last.insert(addr, Last { hash, bitmap, id });
        Ok(id)
    }

    /// Starts an image record; its subresources follow with [`CaptureWriter::add_image_sub`],
    /// then [`CaptureWriter::end_image`].
    pub fn begin_image(&mut self, h: &ImageHeader) -> FileResult<()> {
        let b = to_bytes(h);
        self.images.write_all(&[1])?;
        self.images.write_all(&(b.len() as u64).to_le_bytes())?;
        self.images.write_all(&b)?;
        Ok(())
    }

    pub fn add_image_sub(
        &mut self,
        aspect: u32,
        mip: u32,
        layer: u32,
        data: &[u8],
    ) -> FileResult<()> {
        let packed = deflate(data);
        let w = &mut self.images;
        w.write_all(&[2])?;
        w.write_all(&aspect.to_le_bytes())?;
        w.write_all(&mip.to_le_bytes())?;
        w.write_all(&layer.to_le_bytes())?;
        w.write_all(&(data.len() as u64).to_le_bytes())?;
        w.write_all(&(packed.len() as u64).to_le_bytes())?;
        w.write_all(&packed)?;
        self.image_raw += data.len() as u64;
        self.image_bytes += 29 + packed.len() as u64;
        Ok(())
    }

    pub fn end_image(&mut self) -> FileResult<()> {
        self.images.write_all(&[3])?;
        self.images_written += 1;
        Ok(())
    }

    /// Writes `objects.bin` and flushes everything.
    pub fn finish(mut self, objects: &Objects) -> FileResult<()> {
        let mut f = BufWriter::new(File::create(self.dir.join("objects.bin"))?);
        put_header(&mut f, OBJECTS_MAGIC)?;
        let raw = to_bytes(objects);
        let packed = deflate(&raw);
        f.write_all(&(raw.len() as u64).to_le_bytes())?;
        f.write_all(&packed)?;
        f.flush()?;
        self.events.flush()?;
        self.memory.flush()?;
        self.images.flush()?;
        Ok(())
    }
}

/// Where a granule sits in `memory.bin`.
struct GranuleAt {
    addr: u64,
    committed: u16,
    zero: bool,
    offset: u64,
    len: u32,
}

/// Reads a capture directory.
pub struct CaptureReader {
    dir: PathBuf,
    header: Header,
    /// Where the events start in `capture.bin`.
    events_at: u64,
    memory: File,
    index: Vec<GranuleAt>,
}

/// A length read from a file as a `usize`, refused when the file cannot hold that many more bytes
/// (a corrupt length would otherwise allocate that much before the read fails).
fn bounded(f: &mut BufReader<File>, n: u64, what: &str) -> FileResult<usize> {
    let size = f.get_ref().metadata()?.len();
    if n > size {
        return Err(CaptureError::Format(format!(
            "{what}: a length of {n} bytes in a file of {size}"
        )));
    }
    Ok(n as usize)
}

impl CaptureReader {
    /// Opens `dir`: checks the header of every file and indexes the granules (without reading
    /// their bytes).
    pub fn open(dir: &Path) -> FileResult<CaptureReader> {
        let mut f = BufReader::new(File::open(dir.join("capture.bin"))?);
        check_header(&mut f, CAPTURE_MAGIC, "capture.bin")?;
        let n = read_u64(&mut f)?;
        let n = bounded(&mut f, n, "capture.bin header")?;
        let mut h = vec![0u8; n];
        f.read_exact(&mut h)
            .map_err(|_| CaptureError::Format("capture.bin ends inside its header".into()))?;
        let header = from_bytes::<Header>(&h)?;
        let events_at = 12 + 8 + n as u64;
        for (name, magic) in [("objects.bin", OBJECTS_MAGIC), ("images.bin", IMAGES_MAGIC)] {
            check_header(&mut File::open(dir.join(name))?, magic, name)?;
        }
        let memory = File::open(dir.join("memory.bin"))?;
        let mut m = BufReader::new(&memory);
        check_header(&mut m, MEMORY_MAGIC, "memory.bin")?;
        let mut index = Vec::new();
        let mut offset = 12u64;
        loop {
            let mut rec = [0u8; 15];
            match read_full(&mut m, &mut rec)? {
                0 => break,
                15 => {}
                _ => {
                    return Err(CaptureError::Format(
                        "memory.bin ends inside a record".into(),
                    ))
                }
            }
            let len = u32::from_le_bytes(rec[11..15].try_into().expect("4 bytes"));
            index.push(GranuleAt {
                addr: u64::from_le_bytes(rec[0..8].try_into().expect("8 bytes")),
                committed: u16::from_le_bytes(rec[8..10].try_into().expect("2 bytes")),
                zero: rec[10] == 0,
                offset: offset + 15,
                len,
            });
            offset += 15 + u64::from(len);
            m.seek_relative(i64::from(len))?;
        }
        Ok(CaptureReader {
            dir: dir.to_path_buf(),
            header,
            events_at,
            memory,
            index,
        })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The granules stored.
    pub fn granule_count(&self) -> u32 {
        self.index.len() as u32
    }

    /// The address and committed-page bitmap of granule `id`, without reading its bytes.
    pub fn granule_at(&self, id: u32) -> Option<(u64, u16)> {
        self.index.get(id as usize).map(|g| (g.addr, g.committed))
    }

    /// Granule `id` with its bytes.
    pub fn granule(&self, id: u32) -> FileResult<Granule> {
        let g = self
            .index
            .get(id as usize)
            .ok_or_else(|| CaptureError::Format(format!("no granule {id}")))?;
        let data = if g.zero {
            vec![0u8; GRANULE]
        } else {
            let mut packed = vec![0u8; g.len as usize];
            self.memory.read_exact_at(&mut packed, g.offset)?;
            let d = inflate(&packed, GRANULE)?;
            if d.len() != GRANULE {
                return Err(CaptureError::Format(format!("granule {id} is short")));
            }
            d
        };
        Ok(Granule {
            addr: g.addr,
            committed: g.committed,
            data,
        })
    }

    /// The events, in order, read one at a time.
    pub fn events(&self) -> FileResult<Events> {
        let mut f = BufReader::new(File::open(self.dir.join("capture.bin"))?);
        f.seek(SeekFrom::Start(self.events_at))?;
        Ok(Events { f })
    }

    pub fn objects(&self) -> FileResult<Objects> {
        let mut f = BufReader::new(File::open(self.dir.join("objects.bin"))?);
        check_header(&mut f, OBJECTS_MAGIC, "objects.bin")?;
        let raw = read_u64(&mut f)? as usize;
        let mut packed = Vec::new();
        f.read_to_end(&mut packed)?;
        Ok(from_bytes(&inflate(&packed, raw)?)?)
    }

    /// The images, one at a time.
    pub fn images(&self) -> FileResult<Images> {
        let mut f = BufReader::new(File::open(self.dir.join("images.bin"))?);
        check_header(&mut f, IMAGES_MAGIC, "images.bin")?;
        Ok(Images { f })
    }
}

fn read_u64(r: &mut impl Read) -> FileResult<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)
        .map_err(|_| CaptureError::Format("a file ends early".into()))?;
    Ok(u64::from_le_bytes(b))
}

fn read_u32(r: &mut impl Read) -> FileResult<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)
        .map_err(|_| CaptureError::Format("a file ends early".into()))?;
    Ok(u32::from_le_bytes(b))
}

/// Reads up to `buf.len()` bytes: fewer only at the end of the input.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> FileResult<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// The events of `capture.bin`.
pub struct Events {
    f: BufReader<File>,
}

impl Iterator for Events {
    type Item = FileResult<Event>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut tag = [0u8; 1];
        match read_full(&mut self.f, &mut tag) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(e) => return Some(Err(e)),
        }
        let read = |f: &mut BufReader<File>| -> FileResult<Event> {
            let n = read_u64(f)?;
            let n = bounded(f, n, "capture.bin event")?;
            let mut payload = vec![0u8; n];
            f.read_exact(&mut payload)
                .map_err(|_| CaptureError::Format("capture.bin ends inside an event".into()))?;
            Event::decode(tag[0], &payload)
        };
        Some(read(&mut self.f))
    }
}

/// The images of `images.bin`.
pub struct Images {
    f: BufReader<File>,
}

impl Images {
    fn image(&mut self) -> FileResult<Option<ImageCapture>> {
        let mut tag = [0u8; 1];
        if read_full(&mut self.f, &mut tag)? == 0 {
            return Ok(None);
        }
        if tag[0] != 1 {
            return Err(CaptureError::Format(
                "images.bin: an image should start".into(),
            ));
        }
        let n = read_u64(&mut self.f)?;
        let n = bounded(&mut self.f, n, "images.bin image header")?;
        let mut h = vec![0u8; n];
        self.f
            .read_exact(&mut h)
            .map_err(|_| CaptureError::Format("images.bin ends inside an image".into()))?;
        let header = from_bytes::<ImageHeader>(&h)?;
        let mut subs = Vec::new();
        loop {
            let mut t = [0u8; 1];
            if read_full(&mut self.f, &mut t)? == 0 {
                return Err(CaptureError::Format(
                    "images.bin ends inside an image".into(),
                ));
            }
            match t[0] {
                3 => return Ok(Some(ImageCapture { header, subs })),
                2 => {
                    let aspect = read_u32(&mut self.f)?;
                    let mip = read_u32(&mut self.f)?;
                    let layer = read_u32(&mut self.f)?;
                    let raw = read_u64(&mut self.f)?;
                    let clen = read_u64(&mut self.f)?;
                    let clen = bounded(&mut self.f, clen, "images.bin subresource")?;
                    // deflate cannot expand more than about 1032 times
                    let raw = usize::try_from(raw)
                        .ok()
                        .filter(|&r| r as u64 <= (clen as u64 + 1).saturating_mul(1032))
                        .ok_or_else(|| {
                            CaptureError::Format("images.bin: a subresource is too long".into())
                        })?;
                    let mut packed = vec![0u8; clen];
                    self.f.read_exact(&mut packed).map_err(|_| {
                        CaptureError::Format("images.bin ends inside a subresource".into())
                    })?;
                    let data = inflate(&packed, raw)?;
                    if data.len() != raw {
                        return Err(CaptureError::Format("a subresource is short".into()));
                    }
                    subs.push(ImageSub {
                        aspect,
                        mip,
                        layer,
                        data,
                    });
                }
                t => {
                    return Err(WireError::BadTag {
                        ty: "image record",
                        tag: u64::from(t),
                    }
                    .into())
                }
            }
        }
    }
}

impl Iterator for Images {
    type Item = FileResult<ImageCapture>;

    fn next(&mut self) -> Option<Self::Item> {
        self.image().transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nativ64-file-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn pattern(seed: u8) -> Vec<u8> {
        (0..GRANULE)
            .map(|i| (i as u8).wrapping_mul(seed).wrapping_add((i >> 8) as u8))
            .collect()
    }

    #[test]
    fn a_capture_round_trips() {
        let dir = temp_dir("round");
        let header = Header {
            frame: 42,
            device: "test device".into(),
        };
        let mut w = CaptureWriter::create(&dir, &header).unwrap();
        let a = pattern(3);
        let mut holes = pattern(5);
        holes[PAGE..2 * PAGE].fill(0);
        let id0 = w.add_granule(0x7_0000_0000, 0xffff, &a).unwrap();
        let id1 = w.add_granule(0x7_0001_0000, 0xfffd, &holes).unwrap();
        let id2 = w
            .add_granule(0x7_0002_0000, 0xffff, &[0u8; GRANULE])
            .unwrap();
        // the same content again is the same granule; other content or bitmap is a new one
        assert_eq!(w.add_granule(0x7_0000_0000, 0xffff, &a).unwrap(), id0);
        let mut b = a.clone();
        b[7] ^= 1;
        let id3 = w.add_granule(0x7_0000_0000, 0xffff, &b).unwrap();
        assert_eq!((id0, id1, id2, id3), (0, 1, 2, 3));
        let ex = Event::Execute {
            lists: vec![vec![
                Command::Barriers(vec![]),
                Command::Draw {
                    vertices: 3,
                    instances: 1,
                    first_vertex: 0,
                    first_instance: 0,
                },
            ]],
            granules: vec![id0, id1, id2],
        };
        let pr = Event::Present {
            planes: vec![(0x1000, None), (0x2000, Some([0, 1, 2, 3]))],
            stats: LiveStats {
                drawn: 5,
                skip_state: 2,
                ..Default::default()
            },
        };
        w.push_event(&ex).unwrap();
        w.push_event(&pr).unwrap();
        let hdr = ImageHeader {
            obj: 0x5000,
            address: 0x1_0000,
            desc: ResourceDesc::default(),
            format: 37,
        };
        w.begin_image(&hdr).unwrap();
        w.add_image_sub(1, 0, 0, &[1, 2, 3, 4]).unwrap();
        w.add_image_sub(1, 1, 0, &[9; 100]).unwrap();
        w.end_image().unwrap();
        w.begin_image(&hdr).unwrap();
        w.end_image().unwrap();
        let objects = Objects {
            resources: vec![ResourceCapture {
                obj: 0x5000,
                address: 0x1_0000,
                desc: ResourceDesc::default(),
                layout: 3,
            }],
            ..Default::default()
        };
        assert_eq!(w.granules, 4);
        w.finish(&objects).unwrap();

        let r = CaptureReader::open(&dir).unwrap();
        assert_eq!(r.header(), &header);
        assert_eq!(r.granule_count(), 4);
        let g = r.granule(0).unwrap();
        assert_eq!((g.addr, g.committed, g.data), (0x7_0000_0000, 0xffff, a));
        let g = r.granule(1).unwrap();
        assert_eq!((g.committed, g.data), (0xfffd, holes));
        assert_eq!(r.granule_at(2), Some((0x7_0002_0000, 0xffff)));
        assert!(r.granule(2).unwrap().data.iter().all(|&b| b == 0));
        assert_eq!(r.granule(3).unwrap().data, b);
        assert!(r.granule(4).is_err());
        let events: Vec<Event> = r.events().unwrap().map(|e| e.unwrap()).collect();
        assert_eq!(events, vec![ex, pr]);
        assert_eq!(r.objects().unwrap(), objects);
        let images: Vec<ImageCapture> = r.images().unwrap().map(|i| i.unwrap()).collect();
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].header, hdr);
        assert_eq!(images[0].subs.len(), 2);
        assert_eq!(images[0].subs[0].data, [1, 2, 3, 4]);
        assert_eq!(images[0].subs[1].data, vec![9; 100]);
        assert!(images[1].subs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_version_or_file_is_refused() {
        let dir = temp_dir("version");
        let h = Header {
            frame: 1,
            device: String::new(),
        };
        CaptureWriter::create(&dir, &h)
            .unwrap()
            .finish(&Objects::default())
            .unwrap();
        assert!(CaptureReader::open(&dir).is_ok());
        let path = dir.join("memory.bin");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[8] = 2;
        std::fs::write(&path, &bytes).unwrap();
        let e = CaptureReader::open(&dir).err().unwrap();
        assert!(e.to_string().contains("version 2"), "{e}");
        bytes[0] = b'X';
        std::fs::write(&path, &bytes).unwrap();
        let e = CaptureReader::open(&dir).err().unwrap();
        assert!(e.to_string().contains("not a capture file"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_bitmap_follows_the_page_test() {
        assert_eq!(bitmap(|_| true), 0xffff);
        assert_eq!(bitmap(|i| i == 0 || i == 15), 0x8001);
        assert_eq!(bitmap(|_| false), 0);
    }
}
