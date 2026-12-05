//! A frame captured live, then replayed by `nativ64-replay` in other processes: the replay
//! must show what the live run showed, and show it again the same way.

use std::ffi::c_void;
use std::path::Path;
use std::process::Command as Process;

use nativ64::api_ms_win_core_memory as table;
use nativ64_gpu::backend::vk::{Gpu, VkBackend};
use nativ64_gpu::d3d12::command::{Command, CopyLocation};
use nativ64_gpu::d3d12::descriptor::{create_render_target_view, render_target_view};
use nativ64_gpu::d3d12::resource::{create_at_address, ResourceDesc};
use nativ64_gpu::xobj::IID_IUNKNOWN;

const BUFFER: u32 = 1;
const TEXTURE2D: u32 = 3;
const RGBA8: u32 = 28;
const RENDER_TARGET: u32 = 1;

fn resource(address: u64, desc: ResourceDesc) -> usize {
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: `desc` and `out` are valid for the call.
    let hr = unsafe {
        create_at_address(
            std::ptr::null_mut(),
            address,
            &desc,
            0,
            std::ptr::null(),
            &IID_IUNKNOWN,
            &mut out,
        )
    };
    assert_eq!(hr, 0);
    out as usize
}

/// The `hash` of plane 0 in the `live.txt` of a capture.
fn live_hash(dir: &Path) -> u64 {
    let text = std::fs::read_to_string(dir.join("live.txt")).unwrap();
    let line = text.lines().find(|l| l.starts_with("plane 0 ")).unwrap();
    u64::from_str_radix(line.rsplit(' ').next().unwrap(), 16).unwrap()
}

struct Run {
    stdout: String,
    p0: u64,
}

fn replay(dir: &Path, out: &Path, extra: &[&str]) -> Run {
    let o = Process::new(env!("CARGO_BIN_EXE_nativ64-replay"))
        .arg(dir)
        .arg("--out")
        .arg(out)
        .args(extra)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success(), "replay failed: {stdout}\n{stderr}");
    let summary = stdout
        .lines()
        .find(|l| l.starts_with("replay: "))
        .unwrap_or_else(|| panic!("no summary: {stdout}\n{stderr}"));
    let p0 = summary.split("p0=").nth(1).expect("plane 0 in the summary");
    let p0 = u64::from_str_radix(&p0[..16], 16).unwrap();
    Run { stdout, p0 }
}

#[test]
fn a_captured_frame_replays_to_the_same_picture() {
    let dir = std::env::temp_dir().join(format!("nativ64-replay-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("NATIV64_CAPTURE_FRAME", "1");
    std::env::set_var("NATIV64_CAPTURE_DIR", &dir);
    let gpu = match Gpu::open() {
        Ok(g) => g,
        Err(e) => {
            println!("skipped: no Vulkan device ({e})");
            return;
        }
    };
    let mut b = VkBackend::new(&gpu);

    // a 16x8 render target, and the title memory a buffer over it holds the texels in
    let target = resource(
        0x1000,
        ResourceDesc {
            dimension: TEXTURE2D,
            width: 16,
            height: 8,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: RGBA8,
            sample_count: 1,
            flags: RENDER_TARGET,
            ..Default::default()
        },
    );
    let mem = table::alloc(
        0,
        1 << 16,
        table::MEM_RESERVE | table::MEM_COMMIT,
        0x04,
        None,
    )
    .unwrap();
    // 8 rows of 16 texels, a pitch of 256 bytes
    // SAFETY: just committed, 64 KiB.
    let bytes = unsafe { std::slice::from_raw_parts_mut(mem as *mut u8, 256 * 8) };
    for (i, v) in bytes.iter_mut().enumerate() {
        *v = (i * 7 + (i >> 6) * 3) as u8;
    }
    let src = resource(
        mem as u64,
        ResourceDesc {
            dimension: BUFFER,
            width: 256 * 8,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            ..Default::default()
        },
    );
    let slot = Box::leak(Box::new([0u8; 128])).as_mut_ptr() as u64;
    // SAFETY: a live resource and a 128-byte slot.
    unsafe {
        create_render_target_view(
            std::ptr::null_mut(),
            target as *mut _,
            std::ptr::null(),
            slot,
        )
    };
    let clear = |color| Command::ClearRenderTarget {
        handle: slot,
        view: render_target_view(slot),
        color,
        rects: vec![],
    };

    // frame 1 makes the target the GPU's; the capture opens after its present
    b.execute(&[vec![clear([1.0, 0.0, 0.0, 1.0])]]);
    b.present(target, None, None);
    // frame 2 is the captured one: a clear, then the texels copied over it
    b.execute(&[vec![
        clear([0.0, 1.0, 0.0, 1.0]),
        Command::Barriers(vec![]),
        Command::CopyTextureRegion {
            dst: CopyLocation::Subresource {
                resource: target,
                index: 0,
            },
            x: 0,
            y: 0,
            z: 0,
            src: CopyLocation::Footprint {
                resource: src,
                offset: 0,
                format: RGBA8,
                width: 16,
                height: 8,
                depth: 1,
                row_pitch: 256,
            },
            source_box: None,
            flags: 0,
        },
    ]]);
    b.present(target, None, None);
    assert!(dir.join("live.txt").exists(), "the capture was written");
    let live = live_hash(&dir);
    println!("live plane 0 hash {live:016x}");

    let a = replay(&dir, &dir.join("out-a"), &[]);
    let c = replay(&dir, &dir.join("out-b"), &[]);
    println!("{}", a.stdout);
    assert_eq!(
        a.p0, live,
        "the replay shows the live picture\n{}",
        a.stdout
    );
    assert!(a.stdout.contains("MATCH"), "{}", a.stdout);
    assert_eq!(a.p0, c.p0, "two replays agree");
    assert_eq!(
        a.stdout.lines().find(|l| l.starts_with("replay: ")),
        c.stdout.lines().find(|l| l.starts_with("replay: "))
    );
    assert!(dir.join("out-a/frames").read_dir().unwrap().count() >= 1);

    // the same frame twice in one process gives the same hashes
    let r = replay(&dir, &dir.join("out-c"), &["--repeat", "2"]);
    assert_eq!(r.p0, live);
    assert!(r.stdout.contains("every hash identical"), "{}", r.stdout);
    let _ = std::fs::remove_dir_all(&dir);
}
