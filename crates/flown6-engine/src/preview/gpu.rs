//! Video decoding on the graphics card for thumbnails and filmstrips (ADR 0084).
//!
//! ffmpeg can hand the decoding of H.264/HEVC/VP9/AV1 to the graphics card. Which interface
//! works depends on the system, not on the vendor of the card:
//!
//! | System  | Tried in this order                         | Cards                  |
//! |---------|---------------------------------------------|------------------------|
//! | Windows | `d3d11va`, `cuda`, `dxva2`                   | AMD, Intel, NVIDIA     |
//! | Linux   | `cuda`, `vaapi`, `vulkan` (no software ones) | NVIDIA, AMD, Intel     |
//! | macOS   | `videotoolbox`                              | Apple, AMD, Intel      |
//!
//! Detection happens once per process: the method must be listed by `ffmpeg -hwaccels` and a
//! device must be creatable (`-init_hw_device`); a Vulkan device that is only a software
//! renderer (llvmpipe, lavapipe) does not count. Nothing to install or switch on: without a
//! usable card, or with an ffmpeg build without these interfaces, everything stays on the CPU
//! as before.
//!
//! When it is used: only for videos of at least [`MIN_PIXELS`] (1080p). Opening the device costs
//! about 200 ms per ffmpeg call (measured with D3D11VA on an AMD card), which small videos
//! (messenger clips) decode faster on the CPU anyway; 4K videos from phones gain the most
//! (measured: 2–3× per call for H.264 High and HEVC, 10–35 % for 1080p, 3–4× slower for 360p). At most [`slots`] calls
//! decode on the card at the same time – the decoder unit of a card is one per card, the others
//! keep decoding on the CPU in parallel, so both add up instead of queueing.
//!
//! Fallback: if a call on the card produces no image while the same call on the CPU does,
//! the CPU result is taken; after [`MAX_FAILURES`] such cases in a row the card is no longer
//! used in this process (driver problem, unsupported profile). The thumbnails are display aids;
//! the evidence (file, hash) is untouched. Hardware decoders follow the codec standard, so the
//! frames match the CPU decoding (measured: byte-identical PNG and JPEG on an AMD card); other
//! drivers may still deviate in single pixels.
//!
//! `FLOWN6_GPU`: `off` (also `0`, `cpu`, `no`, `false`) switches it off, a method name
//! (e.g. `vaapi`) forces that method. `FLOWN6_GPU_SLOTS` sets the number of simultaneous calls
//! on the card (default 4), `FLOWN6_GPU_MIN_PIXELS` the size limit.

use super::{ThumbError, run_bounded_on};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// Smallest video (width × height) that is decoded on the card: 1920 × 1080.
pub const MIN_PIXELS: u64 = 1920 * 1080;
/// Failures in a row (card without image, CPU with image) after which the card is no longer used.
pub const MAX_FAILURES: usize = 5;
/// Time limit for the detection call.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// A usable decoding method of the graphics card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDecode {
    /// ffmpeg name of the method (`d3d11va`, `cuda`, `vaapi`, `vulkan`, `videotoolbox`, …).
    pub method: String,
    /// Name of the card if ffmpeg reports it.
    pub device: Option<String>,
}

impl GpuDecode {
    /// For `meta.preview_tools`: "GPU d3d11va: AMD Radeon …".
    pub fn label(&self) -> String {
        match &self.device {
            Some(d) => format!("GPU {}: {}", self.method, d.replace(';', ",")),
            None => format!("GPU {}", self.method),
        }
    }
}

/// Methods in the order they are tried on this system.
fn candidates() -> &'static [&'static str] {
    if cfg!(windows) {
        // d3d11va works with every card that has a Windows driver; cuda only adds something
        // where d3d11va is missing (old ffmpeg builds).
        &["d3d11va", "cuda", "dxva2"]
    } else if cfg!(target_os = "macos") {
        &["videotoolbox"]
    } else {
        // NVIDIA's proprietary driver has no VA-API; AMD/Intel have VA-API (Mesa) and Vulkan.
        &["cuda", "vaapi", "vulkan"]
    }
}

/// Setting from `FLOWN6_GPU`: `None` = automatic, `Some(None)` = off, `Some(Some(m))` = method.
fn setting() -> Option<Option<String>> {
    let v = std::env::var("FLOWN6_GPU").ok()?;
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "auto" | "1" | "on" | "yes" | "true" => None,
        "off" | "0" | "cpu" | "no" | "false" | "none" => Some(None),
        m => Some(Some(m.to_string())),
    }
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// Number of ffmpeg calls that may decode on the card at the same time.
pub fn slots() -> usize {
    env_num("FLOWN6_GPU_SLOTS", 4).clamp(1, 64) as usize
}

fn min_pixels() -> u64 {
    env_num("FLOWN6_GPU_MIN_PIXELS", MIN_PIXELS)
}

/// The methods `ffmpeg -hwaccels` lists.
fn listed(bin: &Path) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(["-nostdin", "-hide_banner", "-hwaccels"]);
    let Ok(Some((status, out))) = run_bounded_on(cmd, "ffmpeg", 1 << 14, PROBE_TIMEOUT, false)
    else {
        return vec![];
    };
    if !status.success() {
        return vec![];
    }
    parse_hwaccels(&String::from_utf8_lossy(&out))
}

fn parse_hwaccels(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains(':') && !l.contains(' '))
        .map(str::to_string)
        .collect()
}

/// Creates a device of `method` once; `None` if that fails or the device only renders in software.
///
/// Without input or output: ffmpeg creates the device while it reads the global options and only
/// then stops with "usage …" (exit code 1). That works with every build – the LGPL build of
/// ADR 0074 has no `lavfi` input (`--disable-devices`). A failed device shows as "Device creation
/// failed" / "Failed to set value".
fn try_device(bin: &Path, method: &str) -> Option<GpuDecode> {
    let mut cmd = Command::new(bin);
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "verbose"])
        .arg("-init_hw_device")
        .arg(format!("{method}=flowgpu"));
    let Ok(Some((_, err))) = run_bounded_on(cmd, "ffmpeg", 1 << 18, PROBE_TIMEOUT, true) else {
        return None;
    };
    let log = String::from_utf8_lossy(&err);
    if !device_created(&log) {
        return None;
    }
    let device = device_name(&log);
    if is_software(&log, device.as_deref()) {
        return None;
    }
    Some(GpuDecode {
        method: method.to_string(),
        device,
    })
}

/// Did `-init_hw_device` succeed? ffmpeg then carries on to the usage note (no input given).
fn device_created(log: &str) -> bool {
    !log.contains("Device creation failed")
        && !log.contains("Failed to set value")
        && !log.contains("Error parsing global options")
        && !log.contains("Unrecognized option")
        && (log.contains("usage:") || log.contains("output file"))
}

/// Name of the card from the verbose log of `-init_hw_device`, where ffmpeg writes one
/// (D3D11VA: "Using device 1002:150e (AMD Radeon …)."; Vulkan: "Device 0 selected: NAME (…)").
fn device_name(log: &str) -> Option<String> {
    for line in log.lines() {
        if let Some(rest) = line.split("Device 0 selected: ").nth(1).or_else(|| {
            line.split("Device selected: ")
                .nth(1)
                .or_else(|| line.split(" selected: ").nth(1))
        }) {
            let name = rest.split(" (").next().unwrap_or(rest).trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
        if let Some(rest) = line.split("Using device ").nth(1)
            && let Some(open) = rest.find('(')
            && let Some(close) = rest.rfind(')')
            && close > open + 1
        {
            return Some(rest[open + 1..close].trim().to_string());
        }
    }
    None
}

/// Software renderers (Mesa llvmpipe/lavapipe, SwiftShader, Microsoft Basic Render Driver)
/// can create a device but have no video decoder.
fn is_software(log: &str, device: Option<&str>) -> bool {
    let low = |s: &str| s.to_ascii_lowercase();
    let suspicious = [
        "llvmpipe",
        "lavapipe",
        "swiftshader",
        "basic render",
        "(software)",
    ];
    let selected = log
        .lines()
        .filter(|l| l.contains("selected") || l.contains("Using device"))
        .map(low)
        .collect::<Vec<_>>();
    device.is_some_and(|d| suspicious.iter().any(|s| low(d).contains(s)))
        || selected
            .iter()
            .any(|l| suspicious.iter().any(|s| l.contains(s)))
}

/// Detects the method once per process (see the module description).
pub fn detect(bin: &Path) -> Option<GpuDecode> {
    let forced = match setting() {
        Some(None) => return None,
        Some(Some(m)) => Some(m),
        None => None,
    };
    let listed = listed(bin);
    let mut order: Vec<String> = match forced {
        Some(m) => vec![m],
        None => candidates().iter().map(|s| s.to_string()).collect(),
    };
    order.retain(|m| listed.iter().any(|l| l == m));
    order.iter().find_map(|m| try_device(bin, m))
}

/// State of the card in this process.
pub(crate) struct State {
    pub decode: Option<GpuDecode>,
    busy: AtomicUsize,
    failures: AtomicUsize,
    disabled: AtomicBool,
}

impl State {
    pub(crate) fn new(decode: Option<GpuDecode>) -> State {
        State {
            decode,
            busy: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
            disabled: AtomicBool::new(false),
        }
    }

    /// A free place on the card for a video of `pixels`; `None` = decode on the CPU.
    pub(crate) fn acquire(&self, pixels: Option<u64>) -> Option<Slot<'_>> {
        let decode = self.decode.as_ref()?;
        if self.disabled.load(Ordering::Relaxed) || pixels.unwrap_or(0) < min_pixels() {
            return None;
        }
        let max = slots();
        self.busy
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()?;
        Some(Slot {
            state: self,
            method: &decode.method,
        })
    }

    pub(crate) fn succeeded(&self) {
        self.failures.store(0, Ordering::Relaxed);
    }

    /// The card gave no image where the CPU did.
    pub(crate) fn failed(&self) {
        if self.failures.fetch_add(1, Ordering::Relaxed) + 1 >= MAX_FAILURES {
            self.disabled.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Relaxed)
    }
}

/// A place on the card; released on drop.
pub(crate) struct Slot<'a> {
    state: &'a State,
    pub method: &'a str,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.state.busy.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Decodes on the card if a place is free and the video is large enough, otherwise (and if the
/// card gives no image) on the CPU. `run(None)` = CPU, `run(Some(method))` = card.
pub(crate) fn with_fallback<T>(
    state: &State,
    pixels: Option<u64>,
    run: impl Fn(Option<&str>) -> Result<Option<T>, ThumbError>,
) -> Result<Option<T>, ThumbError> {
    if let Some(slot) = state.acquire(pixels) {
        let got = run(Some(slot.method));
        drop(slot);
        if let Ok(Some(img)) = got {
            state.succeeded();
            return Ok(Some(img));
        }
        let cpu = run(None);
        if matches!(cpu, Ok(Some(_))) {
            state.failed();
        }
        return cpu;
    }
    run(None)
}

/// Width × height of the first video stream from the `ffmpeg -i` message
/// ("Stream #0:0: Video: hevc (Main) (hvc1 / 0x31637668), yuv420p(tv), 3840x2160, …").
pub fn parse_pixels(stderr: &str) -> Option<u64> {
    // Metadata of the file (titles) stands in lines of its own.
    let line = stderr
        .lines()
        .find(|l| l.trim_start().starts_with("Stream #") && l.contains("Video:"))?;
    line.split([',', ' ', '['])
        .filter_map(|tok| {
            let (w, h) = tok.split_once('x')?;
            let w: u64 = w.parse().ok()?;
            let h: u64 = h.parse().ok()?;
            (w >= 2 && h >= 2).then(|| w.checked_mul(h)).flatten()
        })
        .next()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn pixels_from_ffmpeg_banner() {
        let err = "  Duration: 00:00:05.00, start: 0.000000, bitrate: 9 kb/s\n  Stream #0:0[0x1](und): Video: hevc (Main) (hvc1 / 0x31637668), yuv420p(tv, bt709), 3840x2160 [SAR 1:1 DAR 16:9], 50 kb/s, 30 fps";
        assert_eq!(parse_pixels(err), Some(3840 * 2160));
        let avc = "Stream #0:0: Video: h264 (avc1 / 0x31637661), yuv420p, 640x360, 25 fps";
        assert_eq!(parse_pixels(avc), Some(640 * 360));
        assert_eq!(parse_pixels("Stream #0:0: Audio: aac, 44100 Hz"), None);
        // A crafted title neither counts as a stream nor overflows.
        let title = format!("    title           : Video: 9999999999999x9999999999999\n  {avc}");
        assert_eq!(parse_pixels(&title), Some(640 * 360));
        assert_eq!(
            parse_pixels("Stream #0:0: Video: x, 9999999999999x9999999999999"),
            None
        );
    }

    #[test]
    fn hwaccel_list_and_device_names() {
        let out = "Hardware acceleration methods:\nvdpau\ncuda\nvaapi\n\nvulkan\n";
        assert_eq!(parse_hwaccels(out), ["vdpau", "cuda", "vaapi", "vulkan"]);
        let d3d =
            "[AVHWDeviceContext @ 0x1] Using device 1002:150e (AMD Radeon(TM) 8060S Graphics).";
        assert_eq!(
            device_name(d3d).as_deref(),
            Some("AMD Radeon(TM) 8060S Graphics")
        );
        let vk = "[AVHWDeviceContext @ 0x1] Device 0 selected: llvmpipe (LLVM 20.1.2, 256 bits) (software) (0x0)";
        assert_eq!(device_name(vk).as_deref(), Some("llvmpipe"));
        assert!(is_software(vk, Some("llvmpipe")));
        let nv = "[AVHWDeviceContext @ 0x1] Device 0 selected: NVIDIA GeForce RTX 4070 (discrete) (0x2786)";
        assert!(!is_software(nv, device_name(nv).as_deref()));
        assert_eq!(device_name(nv).as_deref(), Some("NVIDIA GeForce RTX 4070"));
        // Logs of `ffmpeg -init_hw_device <m>=g` without input (ffmpeg 9 on Windows, AMD card).
        let ok = "[DXVA2 @ 0x1] Using D3D9Ex device.\nUniversal media converter\nusage: ffmpeg [options] [[infile options] -i infile]...";
        assert!(device_created(ok));
        let failed = "Device creation failed: -12.\nFailed to set value 'vulkan=g' for option 'init_hw_device': Cannot allocate memory\nError parsing global options: Cannot allocate memory";
        assert!(!device_created(failed));
        assert!(!device_created(""), "ffmpeg did not run");
    }

    /// Detection with the ffmpeg of this machine: `cargo test -p flown6-engine gpu::tests::detect
    /// -- --ignored --nocapture` (`FLOWN6_FFMPEG` for another binary).
    #[test]
    #[ignore = "depends on the machine"]
    fn detect_here() {
        let bin = std::env::var_os("FLOWN6_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
        let bin = std::path::PathBuf::from(bin);
        eprintln!("listed: {:?}", listed(&bin));
        eprintln!("detected: {:?}", detect(&bin));
    }

    fn state() -> State {
        State::new(Some(GpuDecode {
            method: "fake".into(),
            device: None,
        }))
    }

    #[test]
    fn small_videos_and_full_slots_stay_on_the_cpu() {
        let s = state();
        assert!(s.acquire(Some(640 * 360)).is_none());
        assert!(s.acquire(None).is_none());
        let held: Vec<_> = (0..slots()).map(|_| s.acquire(Some(MIN_PIXELS))).collect();
        assert!(held.iter().all(Option::is_some));
        assert!(s.acquire(Some(MIN_PIXELS)).is_none(), "all places taken");
        drop(held);
        assert!(s.acquire(Some(MIN_PIXELS)).is_some(), "released on drop");
        assert!(State::new(None).acquire(Some(u64::MAX)).is_none());
    }

    #[test]
    fn falls_back_to_the_cpu_and_gives_up_after_repeated_failures() {
        let s = state();
        let calls = std::cell::RefCell::new(vec![]);
        let run = |m: Option<&str>| {
            calls.borrow_mut().push(m.map(str::to_string));
            Ok(m.is_none().then(|| b"cpu".to_vec()))
        };
        for _ in 0..MAX_FAILURES {
            assert_eq!(
                with_fallback(&s, Some(MIN_PIXELS), run).unwrap(),
                Some(b"cpu".to_vec())
            );
        }
        assert!(s.is_disabled());
        calls.borrow_mut().clear();
        with_fallback(&s, Some(MIN_PIXELS), run).unwrap();
        assert_eq!(*calls.borrow(), [None], "card no longer tried");

        // A success on the card resets the count; no image on both sides is no failure.
        let s = state();
        let gpu_ok = |m: Option<&str>| Ok(m.map(|_| b"gpu".to_vec()));
        assert_eq!(
            with_fallback(&s, Some(MIN_PIXELS), gpu_ok).unwrap(),
            Some(b"gpu".to_vec())
        );
        let none = |_: Option<&str>| Ok(None::<Vec<u8>>);
        for _ in 0..MAX_FAILURES * 2 {
            assert_eq!(with_fallback(&s, Some(MIN_PIXELS), none).unwrap(), None);
        }
        assert!(!s.is_disabled());
    }
}
