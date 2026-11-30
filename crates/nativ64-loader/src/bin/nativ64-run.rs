use nativ64_loader::{Image, LoadOptions};
use std::process::ExitCode;

/// Real windows over Wayland when a compositor is set and `NATIV64_WINDOW` is not "headless";
/// otherwise (or when the connection fails) the headless default stays.
fn install_window_backend() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none()
        || std::env::var("NATIV64_WINDOW").as_deref() == Ok("headless")
    {
        return;
    }
    match nativ64_gpu::wsi::wayland::WaylandBackend::new() {
        Ok(b) => nativ64::windowing::set_backend(Box::new(b)),
        Err(e) => eprintln!("nativ64-run: {e}; windows stay headless"),
    }
}

/// Starts the host joystick reader when `NATIV64_GAMEPAD` is set (value `1` or empty: the
/// default `/dev/input/js0`; any other value is the device path).
fn install_gamepad() {
    let Ok(v) = std::env::var("NATIV64_GAMEPAD") else {
        return;
    };
    if v == "0" {
        // the documented "no physical pad" value: no js node, no evdev scan
        return;
    }
    let path = if v.is_empty() || v == "1" {
        None
    } else {
        Some(v.as_str())
    };
    nativ64::gameinput::start_joystick(path);
    // a pad can report its buttons on its evdev node (the js node carries only some of them):
    // read that node too, `auto` (the default) scans /proc/bus/input/devices for the pad
    match std::env::var("NATIV64_GAMEPAD_EVDEV") {
        Ok(ev) if ev == "0" => {}
        Ok(ev) if !ev.is_empty() => nativ64::gameinput::start_evdev(&ev),
        _ => nativ64::gameinput::start_evdev("auto"),
    }
}

/// Starts the controlled-pad reader (`NATIV64_GAMEPAD_CONTROL=<file>`), whether or not a
/// physical pad is read: an operator drives the title's virtual gamepad from a file.
fn install_control() {
    if let Ok(path) = std::env::var("NATIV64_GAMEPAD_CONTROL") {
        if !path.is_empty() {
            nativ64::gameinput::start_control(&path);
        }
    }
}

/// `NATIV64_POKE=0x<address>=<value>[@<delay_ms>][,...]`: a debug write of one 32-bit
/// machine word into the title's image after an optional delay (milliseconds). It makes a
/// suspected uninitialised field testable without rebuilding: the image base is the fixed
/// load address the loader maps the title at, so absolute addresses are stable per build.
fn install_pokes() {
    let Ok(spec) = std::env::var("NATIV64_POKE") else {
        return;
    };
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let Some((address, rest)) = entry.split_once('=') else {
            eprintln!("nativ64: NATIV64_POKE: bad entry {entry:?}");
            continue;
        };
        let (value, delay) = match rest.split_once('@') {
            Some((v, d)) => (v, d.parse::<u64>().unwrap_or(0)),
            None => (rest, 0),
        };
        let (Ok(address), Ok(value)) = (
            u64::from_str_radix(address.trim_start_matches("0x"), 16),
            value.trim().parse::<u32>(),
        ) else {
            eprintln!("nativ64: NATIV64_POKE: bad entry {entry:?}");
            continue;
        };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            eprintln!("nativ64: NATIV64_POKE {address:#x} <- {value:#x} after {delay} ms");
            // SAFETY: the caller names an address of the title image in the loader's mapping.
            unsafe { (address as *mut u32).write_unaligned(value) };
        });
    }
}

/// `NATIV64_API_WATCH=1`: while no present happens, print every thread's current API call, so
/// a title that stops producing frames shows where it waits.
fn install_watchdog() {
    if !nativ64::apitrace::wanted() {
        return;
    }
    std::thread::spawn(|| {
        let periodic = nativ64::apitrace::periodic();
        let mut last_report = 0u64;
        let mut tick = 0u64;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            tick += 1;
            if periodic && tick.is_multiple_of(10) {
                let stall = nativ64::apitrace::since_present_ms().unwrap_or(0);
                eprintln!(
                    "nativ64-watch: {} presents, {stall} ms since the last, threads: {}",
                    nativ64::apitrace::presents(),
                    nativ64::apitrace::report()
                );
                continue;
            }
            let Some(stall) = nativ64::apitrace::since_present_ms() else {
                continue;
            };
            if stall < 3_000 || stall < last_report + 3_000 {
                continue;
            }
            last_report = stall;
            eprintln!(
                "nativ64-watch: no present for {stall} ms ({} presents) threads: {}",
                nativ64::apitrace::presents(),
                nativ64::apitrace::report()
            );
        }
    });
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    install_watchdog();
    install_pokes();
    let check = args.iter().any(|a| a == "--check");
    let all = args.iter().any(|a| a == "--all");
    let trace_imports = args.iter().any(|a| a == "--trace-imports");
    let mut timeout = 20u32;
    let mut path = None;
    let mut data_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--data" {
            match it.next() {
                Some(v) => data_dirs.push(v.into()),
                None => {
                    eprintln!("nativ64-run: --data needs a directory");
                    return ExitCode::from(64);
                }
            }
            continue;
        }
        if a == "--timeout" {
            match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => timeout = v,
                None => {
                    eprintln!("nativ64-run: --timeout needs a number of seconds");
                    return ExitCode::from(64);
                }
            }
        } else if !a.starts_with("--") {
            path = Some(a);
        }
    }
    let Some(path) = path else {
        eprintln!(
            "usage: nativ64-run [--check [--all]] [--timeout SECONDS] [--trace-imports] [--data DIR]... <exe>"
        );
        return ExitCode::from(64);
    };
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("nativ64-run: {path}: {e}");
            return ExitCode::from(1);
        }
    };
    nativ64::paths::set_extra_package_dirs(data_dirs);
    // DLL search list: the exe's directory first, then the extra package directories.
    let mut search_dirs = vec![std::fs::canonicalize(path)
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| ".".into())];
    search_dirs.extend(nativ64::paths::extra_package_dirs());
    let native_modules = std::env::var("NATIV64_NATIVE_MODULES")
        .map(|v| {
            v.split(',')
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let img = match Image::load(
        &data,
        &LoadOptions {
            trace_imports,
            search_dirs,
            native_modules,
            preload: std::env::var("NATIV64_PRELOAD_DLLS")
                .map(|v| {
                    v.split(',')
                        .map(|m| m.trim().to_string())
                        .filter(|m| !m.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            ..LoadOptions::default()
        },
    ) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("nativ64-run: {path}: {e}");
            return ExitCode::from(1);
        }
    };
    drop(data);
    if !check {
        install_window_backend();
        install_control();
        install_gamepad();
        let full = std::fs::canonicalize(path)
            .map_or_else(|_| path.clone(), |p| p.to_string_lossy().into_owned());
        nativ64::process::set_main_module(img.base() as usize, &full);
        nativ64_loader::fault::install(img.base(), img.size());
        for d in img.dlls() {
            nativ64_loader::fault::register_dll(d.name(), d.base(), d.size());
        }
        nativ64_loader::fault::set_timeout(timeout);
        return match img.run_main() {
            Ok(code) => ExitCode::from(code as u8),
            Err(e) => {
                eprintln!("nativ64-run: {path}: {e}");
                ExitCode::from(1)
            }
        };
    }
    let unresolved: Vec<_> = img.unresolved().collect();
    println!(
        "image base:   {:#x} (preferred {:#x})",
        img.base(),
        img.preferred_base
    );
    println!("entry point:  {:#x}", img.entry_point());
    println!("sections:     {}", img.section_count);
    println!(
        "imports:      {} total, {} resolved, {} unresolved",
        img.imports.len(),
        img.imports.len() - unresolved.len(),
        unresolved.len()
    );
    for i in unresolved.iter().take(if all { usize::MAX } else { 20 }) {
        println!("  unresolved: {}", i.display());
    }
    println!("package DLLs: {}", img.dlls().len());
    for d in img.dlls() {
        println!(
            "  {} at {:#x} ({}), {} imports, {} unresolved",
            d.name(),
            d.base(),
            d.path(),
            d.imports.len(),
            d.unresolved().count()
        );
    }
    // Unresolved imports per module, for the main image and each DLL.
    for (owner, im) in
        std::iter::once(("exe", &img)).chain(img.dlls().iter().map(|d| (d.name(), d)))
    {
        let mut per: std::collections::BTreeMap<&str, usize> = Default::default();
        for i in im.unresolved() {
            *per.entry(i.module.as_str()).or_default() += 1;
        }
        for (m, n) in per {
            println!("  unresolved in {owner}: {m}: {n}");
        }
    }
    ExitCode::SUCCESS
}
