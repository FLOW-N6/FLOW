//! Thumbnails at run time for every file a gallery shows: images, embedded
//! previews (EXIF, Office/OpenDocument), HEIC/HEIF and videos via ffmpeg, and via pdfium the
//! first page of PDFs ([`pdf`], ADR 0029).
//!
//! ffmpeg is an external program (`FLOWN6_FFMPEG` or `ffmpeg` in the `PATH`). It delivers one
//! frame as PNG; FLOW creates the JPEG thumbnail itself ([`flown6_case::thumb`]) so that it
//! stays deterministic. The ffmpeg version is recorded in `meta.preview_tools`. Without ffmpeg there
//! is no thumbnail for HEIC and videos (notice in the report).
//!
//! Hardening: only the `file` protocol, no stdin,
//! one thread, one hard time limit for all calls of a file ([`Deadline`]), bounded output. The work is bounded by the input
//! (one video stream, at most 50 decoded frames, one output frame), so the time limit only applies
//! to damaged or pathological files or heavily overloaded machines. Because it depends on the
//! machine load, [`thumbnail`] reports it as a separate error ([`ThumbError::Timeout`]);
//! the run lists it in the run report (`error_samples` of the file) instead of silently writing
//! no thumbnail. The same goes for videos inside a container image for whose copy
//! the temp folder has no room ([`ThumbError::NoSpace`]).
//!
//! Large videos are decoded on the graphics card when there is a usable one ([`gpu`], ADR 0084);
//! otherwise and as a fallback on the CPU.
//!
//! Document thumbnails (first PDF page and embedded Office/OpenDocument previews,
//! [`is_document`]) can be switched off in the run options (`RunOptions::skip_doc_previews`).

pub mod gpu;
pub mod pdf;

use flown6_image::{Entry, ImageSource};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Time limit for all ffmpeg calls of one file together (size and duration, filmstrip, thumbnail,
/// repeats on the CPU).
pub const FFMPEG_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest HEIC file that is searched for its embedded images in memory.
const MAX_HEIC: u64 = 256 << 20;
/// Largest file that every worker may copy to a temp file for ffmpeg (container images); larger
/// ones need [`flown6_guard::temp::TempBudget::spare`] space and go one at a time.
const MAX_COPY: u64 = 4 << 30;
/// Largest PNG output from ffmpeg.
const MAX_FRAME: usize = 32 << 20;

/// End of the time for the ffmpeg calls of one file.
#[derive(Debug, Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    /// The usual limit ([`FFMPEG_TIMEOUT`]), from now on.
    pub fn start() -> Deadline {
        Deadline::after(FFMPEG_TIMEOUT)
    }

    fn after(limit: Duration) -> Deadline {
        Deadline(Instant::now() + limit)
    }

    /// Time for the next call. On the graphics card (`hw`) only half of what is left, so that a
    /// hanging driver leaves time for the repeat on the CPU.
    fn left(self, hw: Option<&str>) -> Result<Duration, ThumbError> {
        let left = self.0.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ThumbError::Timeout);
        }
        Ok(if hw.is_some() { left / 2 } else { left })
    }
}

/// Why no thumbnail was produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbError {
    /// ffmpeg exceeded the time limit ([`FFMPEG_TIMEOUT`]) and was terminated. Depends on
    /// the machine load, hence kept apart from other errors so that the report shows it.
    Timeout,
    /// PDF rendering exceeded the time limit ([`pdf::PDF_TIMEOUT`]) and was terminated.
    PdfTimeout,
    /// The file lies inside a container image and the temp folder has no room for its copy
    /// (`size` needed, `spare` available for it): ffmpeg needs a file on
    /// disk and it is not copied. The file itself is intact.
    NoSpace { size: u64, spare: u64 },
    /// File not readable, ffmpeg could not be started, etc.
    Failed(String),
}

impl std::fmt::Display for ThumbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThumbError::Timeout => write!(
                f,
                "thumbnail missing: ffmpeg time limit ({} s) exceeded",
                FFMPEG_TIMEOUT.as_secs()
            ),
            ThumbError::PdfTimeout => write!(
                f,
                "thumbnail missing: pdfium time limit ({} s) exceeded",
                pdf::PDF_TIMEOUT.as_secs()
            ),
            ThumbError::NoSpace { size, spare } => write!(
                f,
                "thumbnail missing: too little temp space to copy the file from the image \
                 ({} MiB needed, {} MiB available)",
                size.div_ceil(1 << 20),
                spare >> 20
            ),
            ThumbError::Failed(e) => write!(f, "thumbnail missing: {e}"),
        }
    }
}

impl ThumbError {
    /// Belongs in the run report although the file is not damaged: a limit of FLOW prevented the
    /// thumbnail. [`ThumbError::Failed`] is a property of the file (or a missing tool).
    pub fn is_limit(&self) -> bool {
        !matches!(self, ThumbError::Failed(_))
    }
}

impl std::error::Error for ThumbError {}

impl From<String> for ThumbError {
    fn from(e: String) -> Self {
        ThumbError::Failed(e)
    }
}

/// Demuxers ffmpeg may use for evidence (input option `-format_whitelist`): containers of video
/// (ISO BMFF incl. HEIF, Matroska/WebM, AVI, FLV, MPEG-TS/PS, ASF, Ogg, MXF, DV, RealMedia, NUT, IVF),
/// raw video streams (H.264, HEVC: [`Ffmpeg::heic_frame`]) and common audio containers. Not on the
/// list: playlist and reference formats (`hls`, `concat`, `dash`, `image2` sequences, …) through which
/// a crafted file would make ffmpeg read other local files.
const FFMPEG_FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,mpegts,mpeg,mpegvideo,\
                              m4v,h264,hevc,asf,ogg,mxf,dv,rm,nut,ivf,wav,mp3,aac,amr,flac,caf";

/// External ffmpeg: path and version line, determined once per process.
pub struct Ffmpeg {
    bin: PathBuf,
    pub version: String,
    /// Video decoding on the graphics card, detected on first use.
    gpu: OnceLock<gpu::State>,
}

/// ffmpeg, if present.
pub fn ffmpeg() -> Option<&'static Ffmpeg> {
    static FF: OnceLock<Option<Ffmpeg>> = OnceLock::new();
    FF.get_or_init(|| {
        let bin = std::env::var_os("FLOWN6_FFMPEG")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let out = Command::new(&bin)
            .arg("-version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let first = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()?
            .to_string();
        // "ffmpeg version 6.1.1-3ubuntu5 Copyright …" → "ffmpeg 6.1.1-3ubuntu5"
        let version = first
            .split_whitespace()
            .nth(2)
            .map(|v| format!("ffmpeg {v}"))?;
        out.status.success().then_some(Ffmpeg {
            bin,
            version,
            gpu: OnceLock::new(),
        })
    })
    .as_ref()
}

/// Does this type need ffmpeg for a thumbnail?
pub fn needs_ffmpeg(mime: &str) -> bool {
    mime.starts_with("video/") || mime == "image/heic" || mime == "image/heif"
}

/// Document types whose thumbnail shows the first page: PDF (rendered) and
/// Office/OpenDocument/iWork files (embedded preview). The run option
/// "Thumbnails for documents" applies to them.
pub fn is_document(mime: &str) -> bool {
    mime == pdf::MIME
        || mime.starts_with("application/vnd.openxmlformats-officedocument.")
        || mime.starts_with("application/vnd.oasis.opendocument.")
        || mime.starts_with("application/vnd.apple.")
}

/// External tools for thumbnails with version, for `meta.preview_tools` (`; `-separated,
/// empty if none). pdfium is only searched for and listed if document thumbnails are wanted.
pub fn tools(doc_previews: bool) -> String {
    let mut tools: Vec<String> = ffmpeg()
        .map(|f| match f.gpu() {
            Some(g) => format!("{} ({})", f.version, g.label()),
            None => f.version.clone(),
        })
        .into_iter()
        .collect();
    if doc_previews && let Some(p) = pdf::renderer() {
        tools.push(p.version.clone());
    }
    tools.join("; ")
}

/// Thumbnail of a file from the image, by its MIME type. `None` if there is none
/// (not an image, no ffmpeg or pdfium); [`ThumbError::Timeout`] or [`ThumbError::PdfTimeout`] if
/// the tool was aborted, [`ThumbError::NoSpace`] if the temp folder has no room for the copy.
pub fn thumbnail(
    image: &dyn ImageSource,
    e: &Entry,
    mime: &str,
) -> Result<flown6_case::thumb::Preview, ThumbError> {
    use flown6_case::thumb::Preview;
    if mime == pdf::MIME {
        let Some(r) = pdf::renderer() else {
            return Ok(Preview::default());
        };
        if e.size > pdf::MAX_PDF_BYTES {
            return Ok(Preview::default());
        }
        // No perceptual hash: that is meant for images, not typeset pages.
        return Ok(Preview {
            thumb: with_host_file(image, e, |p| r.first_page(p))?,
            perceptual: None,
            frames: vec![],
        });
    }
    if needs_ffmpeg(mime) {
        let Some(ff) = ffmpeg() else {
            return Ok(Preview::default());
        };
        let video = mime.starts_with("video/");
        // One copy for thumbnail and filmstrip (videos).
        let got = with_host_file(image, e, |p| {
            let end = Deadline::start();
            // HEIC/HEIF: the embedded thumbnail item (or a primary image that is not a tile
            // grid) is decoded first – a few hundred pixels instead of a 12-megapixel grid of
            // dozens of tiles, and ffmpeg before 7.x cannot open HEIC files at all (a wasted
            // call per photo). The full decode follows only if there is no such item; the first
            // tile of a grid is the last resort.
            // Videos: size and duration first (decides about the graphics card, times of the
            // filmstrip).
            // The thumbnail of a video is a still of its filmstrip (at about a third), not a
            // separate ffmpeg run of the `thumbnail` filter over 50 frames; only without a
            // filmstrip (duration unknown) does that run.
            let info = if video { Some(ff.probe(p, end)?) } else { None };
            let frames = match &info {
                Some(info) => ff.filmstrip_of(p, info, end)?,
                None => vec![],
            };
            let mut png = match frames.get(VIDEO_THUMB_STILL).or(frames.first()) {
                Some(f) => Some(f.jpeg.clone()),
                None if video => None,
                None => ff.heic_frame(p, true, end)?,
            };
            if png.is_none() {
                png = match &info {
                    Some(info) => ff.video_frame(p, info, end)?,
                    None => ff.frame(p, false, end)?,
                };
            }
            if png.is_none() && !video {
                png = ff.heic_frame(p, false, end)?;
            }
            Ok(Some((png, frames)))
        })?;
        let (png, frames) = got.unwrap_or_default();
        // HEIC: hash from the decoded image; videos (a single frame) stay without a hash.
        return Ok(png
            .and_then(|p| flown6_case::thumb::make_preview(&p))
            .map(|mut p| {
                if video {
                    p.perceptual = None;
                    p.frames = frames;
                }
                p
            })
            .unwrap_or_default());
    }
    if e.size > flown6_case::thumb::MAX_INPUT_BYTES as u64 {
        // Large images/RAWs: only the beginning, for an EXIF preview.
        let head = read_head(image, &e.path, 1 << 20)?;
        return Ok(Preview {
            thumb: flown6_case::thumb::exif_thumbnail(&head)
                .and_then(flown6_case::thumb::make_thumb),
            perceptual: None,
            frames: vec![],
        });
    }
    let mut buf = Vec::new();
    image
        .open(&e.path)
        .map_err(|err| err.to_string())?
        .read_to_end(&mut buf)
        .map_err(|err| err.to_string())?;
    Ok(flown6_case::thumb::preview_for(&buf))
}

fn read_head(image: &dyn ImageSource, path: &str, n: u64) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    image
        .open(path)
        .map_err(|e| e.to_string())?
        .take(n)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Content of a file; `None` if it is larger than `max` bytes.
fn read_capped(path: &Path, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(max.saturating_add(1))
        .read_to_end(&mut data)?;
    Ok((data.len() as u64 <= max).then_some(data))
}

/// Calls `f` with a host path of the file: directly for directory images, otherwise via a
/// temp copy. Up to [`MAX_COPY`] only the free-space reserve of the temp folder applies; a larger
/// file is copied if [`flown6_guard::temp::TempBudget::spare`] has room for it, one at a time.
fn with_host_file<T>(
    image: &dyn ImageSource,
    e: &Entry,
    f: impl FnOnce(&Path) -> Result<Option<T>, ThumbError>,
) -> Result<Option<T>, ThumbError> {
    if let Some(p) = image.host_path(&e.path) {
        return f(&p);
    }
    let budget = flown6_guard::temp::TempBudget::global();
    // Held until the copy is deleted (declared before `dir`): several workers with large videos
    // must not count on the same free space.
    let _one_at_a_time = if e.size > MAX_COPY {
        let g = LARGE_COPY.lock().unwrap_or_else(|p| p.into_inner());
        large_copy_fits(e.size, budget.spare())?;
        Some(g)
    } else {
        None
    };
    let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
    let tmp = dir.path().join("input");
    let out = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
    let r = image.open(&e.path).map_err(|err| err.to_string())?;
    // The size in the image's directory can lie; at most the limit, or the size the room was
    // checked for, is copied. Already bounded, so only the free-space reserve of the temp folder applies, not the run's
    // temp budget ([`flown6_guard::temp`]).
    budget
        .container_lease()
        .copy(&mut r.take(e.size.max(MAX_COPY)), out)
        .map_err(|err| {
            if flown6_guard::temp::is_temp_error(&err) {
                ThumbError::NoSpace {
                    size: e.size,
                    spare: budget.spare(),
                }
            } else {
                ThumbError::Failed(err.to_string())
            }
        })?;
    f(&tmp)
}

/// One copy over [`MAX_COPY`] at a time, for all workers.
static LARGE_COPY: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn large_copy_fits(size: u64, spare: u64) -> Result<(), ThumbError> {
    if size > spare {
        return Err(ThumbError::NoSpace { size, spare });
    }
    Ok(())
}

/// Starts a tool without input and without a window, reads at most `max_out` bytes of its
/// output and terminates it after `timeout`. `None` on time limit.
pub(crate) fn run_bounded(
    cmd: Command,
    tool: &str,
    max_out: usize,
    timeout: Duration,
) -> Result<Option<(std::process::ExitStatus, Vec<u8>)>, ThumbError> {
    run_bounded_on(cmd, tool, max_out, timeout, false)
}

/// Like [`run_bounded`]; with `stderr` the error channel is read instead of the output (ffmpeg
/// reports duration and streams only there).
fn run_bounded_on(
    mut cmd: Command,
    tool: &str,
    max_out: usize,
    timeout: Duration,
    stderr: bool,
) -> Result<Option<(std::process::ExitStatus, Vec<u8>)>, ThumbError> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window flashing up under the desktop programs.
        cmd.creation_flags(0x0800_0000);
    }
    let (out, err) = if stderr {
        (Stdio::null(), Stdio::piped())
    } else {
        (Stdio::piped(), Stdio::null())
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|e| format!("{tool} could not be started: {e}"))?;
    let mut stream: Box<dyn Read + Send> = match (child.stdout.take(), child.stderr.take()) {
        (Some(o), _) if !stderr => Box::new(o),
        (_, Some(e)) if stderr => Box::new(e),
        _ => return Err(ThumbError::Failed(format!("{tool} without output"))),
    };
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = (&mut stream).take(max_out as u64).read_to_end(&mut out);
        // More output than allowed: discard the rest instead of leaving it. Otherwise the
        // tool blocks on the full pipe until the time limit (60 s per file) and counts as "hung".
        if out.len() >= max_out {
            let _ = std::io::copy(&mut stream, &mut std::io::sink());
        }
        out
    });
    let start = Instant::now();
    // Most calls (one still, one thumbnail) end within a few dozen milliseconds: poll
    // often at first, then less, so that a short call does not wait out a fixed 20 ms step.
    let mut pause = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            Ok(None) => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(20));
            }
            Err(e) => return Err(ThumbError::Failed(format!("{tool}: {e}"))),
        }
    };
    Ok(Some((status, reader.join().unwrap_or_default())))
}

/// Input option for decoding on the graphics card (frames come back to main memory, the
/// filters run on the CPU as before).
fn hwaccel(cmd: &mut Command, hw: Option<&str>) {
    if let Some(m) = hw {
        cmd.args(["-hwaccel", m]);
    }
}

/// Time (`pts_time`) of the first frame that the filter instance `showinfo@f<i>` logged.
fn showinfo_time(log: &str, i: usize) -> Option<f64> {
    let tag = format!("[showinfo@f{i} @");
    let line = log
        .lines()
        .find(|l| l.starts_with(&tag) && l.contains("pts_time:"))?;
    let v: f64 = line
        .split("pts_time:")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    v.is_finite().then_some(v)
}

/// The line with duration and start time of the `ffmpeg -i` message. Titles and other metadata of
/// the file stand in lines of their own, behind their name.
fn duration_line(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("Duration: "))
}

/// Start time from the `ffmpeg -i` message ("Duration: …, start: 0.023220, …").
fn parse_start(stderr: &str) -> Option<f64> {
    let rest = duration_line(stderr)?.split(", start: ").nth(1)?;
    let v: f64 = rest.split([',', ' ', '\n']).next()?.trim().parse().ok()?;
    v.is_finite().then_some(v)
}

/// A filmstrip still: the time it shows (seconds from the start) and the JPEG.
type TimedStill = (f64, Vec<u8>);

/// Filmstrip still that becomes the thumbnail of a video (of [`flown6_case::thumb::FILMSTRIP_FRAMES`]).
const VIDEO_THUMB_STILL: usize = 3;

/// Long or large videos: filmstrip stills from keyframes only ([`Ffmpeg::filmstrip_of`]).
const KEYFRAMES_FROM_SECONDS: f64 = 60.0;
const KEYFRAMES_FROM_PIXELS: u64 = 1920 * 1080;
/// A keyframe still further than this from its target time is decoded exactly instead.
const KEYFRAME_MAX_DRIFT: f64 = 2.0;

/// Duration from the `ffmpeg -i` message ("Duration: 00:01:02.34"); `None` if not given.
fn parse_duration(stderr: &str) -> Option<f64> {
    let hms = duration_line(stderr)?.split([',', ' ']).next()?;
    let mut parts = hms.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let d = h * 3600.0 + m * 60.0 + s;
    (d.is_finite() && d > 0.0).then_some(d)
}

/// What `ffmpeg -i` tells about a video.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VideoInfo {
    /// Duration in seconds.
    pub duration: Option<f64>,
    /// Width × height of the first video stream.
    pub pixels: Option<u64>,
    /// Start time of the container in seconds (`start:` in the banner); stills are counted from it.
    pub start: Option<f64>,
}

impl Ffmpeg {
    /// Video decoding on the graphics card, if there is a usable one (detected once).
    pub fn gpu(&self) -> Option<&gpu::GpuDecode> {
        self.gpu_state().decode.as_ref()
    }

    fn gpu_state(&self) -> &gpu::State {
        self.gpu
            .get_or_init(|| gpu::State::new(gpu::detect(&self.bin)))
    }

    /// Duration and size of a video.
    pub fn probe(&self, input: &Path, end: Deadline) -> Result<VideoInfo, ThumbError> {
        let mut cmd = Command::new(&self.bin);
        cmd.args([
            "-nostdin",
            "-hide_banner",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FFMPEG_FORMATS,
            "-i",
        ])
        .arg(input);
        let Some((_, err)) = run_bounded_on(cmd, "ffmpeg", 1 << 16, end.left(None)?, true)? else {
            return Err(ThumbError::Timeout);
        };
        let err = String::from_utf8_lossy(&err);
        Ok(VideoInfo {
            duration: parse_duration(&err),
            pixels: gpu::parse_pixels(&err),
            start: parse_start(&err),
        })
    }

    /// Representative frame of a video as PNG, on the graphics card if suitable.
    fn video_frame(
        &self,
        input: &Path,
        info: &VideoInfo,
        end: Deadline,
    ) -> Result<Option<Vec<u8>>, ThumbError> {
        gpu::with_fallback(self.gpu_state(), info.pixels, |hw| {
            self.frame_fmt(input, true, end, None, hw)
        })
    }

    /// Filmstrip: [`flown6_case::thumb::FILMSTRIP_FRAMES`] stills as JPEG (edge ≤ 320 px)
    /// at the times of [`flown6_case::thumb::filmstrip_times`]. Empty if the duration is missing
    /// or no image is produced; a single missing still aborts the strip (the
    /// numbers must match the times).
    pub fn filmstrip(
        &self,
        input: &Path,
    ) -> Result<Vec<flown6_case::thumb::VideoFrame>, ThumbError> {
        let end = Deadline::start();
        let info = self.probe(input, end)?;
        self.filmstrip_of(input, &info, end)
    }

    /// [`Self::filmstrip`] with the already known [`VideoInfo`].
    pub fn filmstrip_of(
        &self,
        input: &Path,
        info: &VideoInfo,
        end: Deadline,
    ) -> Result<Vec<flown6_case::thumb::VideoFrame>, ThumbError> {
        let Some(duration) = info.duration else {
            return Ok(vec![]);
        };
        let times = flown6_case::thumb::filmstrip_times(duration);
        // Long or large videos: decode only keyframes (no decoding from the keyframe up to the
        // exact time, the main cost of a still in a 4K or long video). Each still then shows the
        // keyframe at or before its time, and its time is that of the keyframe. A keyframe
        // further than KEYFRAME_MAX_DRIFT away (sparse keyframes) is replaced by the exact still.
        let keyframes = duration >= KEYFRAMES_FROM_SECONDS
            || info.pixels.is_some_and(|p| p >= KEYFRAMES_FROM_PIXELS);
        // All stills from one ffmpeg call (same seek, decoder and encoder settings per still,
        // so the same bytes as single calls): one process start instead of ten. If one is
        // missing (imprecise duration), the single calls below with their retry take over.
        if let Some(all) = gpu::with_fallback(self.gpu_state(), info.pixels, |hw| {
            self.frames_at(
                input,
                &times,
                hw,
                end,
                keyframes.then_some(info.start.unwrap_or(0.0)),
            )
        })? {
            let mut frames = Vec::with_capacity(all.len());
            for (&t, (at, jpeg)) in times.iter().zip(all) {
                let (at, jpeg) = if (at - t).abs() <= KEYFRAME_MAX_DRIFT {
                    (at, jpeg)
                } else {
                    match gpu::with_fallback(self.gpu_state(), info.pixels, |hw| {
                        self.frame_at(input, t, hw, end)
                    })? {
                        Some(exact) => (t, exact),
                        None => (at, jpeg),
                    }
                };
                frames.push(flown6_case::thumb::VideoFrame {
                    t_ms: (at * 1000.0).round() as i64,
                    jpeg,
                });
            }
            return Ok(frames);
        }
        let mut frames = vec![];
        for t in times {
            // Imprecise duration: no image is produced after the last frame; then retry once 1 s earlier.
            let mut got = None;
            for at in [t, (t - 1.0).max(0.0)] {
                let jpeg = gpu::with_fallback(self.gpu_state(), info.pixels, |hw| {
                    self.frame_at(input, at, hw, end)
                })?;
                if let Some(jpeg) = jpeg {
                    got = Some((at, jpeg));
                    break;
                }
            }
            let Some((at, jpeg)) = got else {
                return Ok(vec![]);
            };
            frames.push(flown6_case::thumb::VideoFrame {
                t_ms: (at * 1000.0).round() as i64,
                jpeg,
            });
        }
        Ok(frames)
    }

    /// Stills at all `times` (seconds) as JPEG (edge ≤ 320 px) in one ffmpeg call: one input
    /// per time (each seeks on its own, like [`Self::frame_at`]) and one output file each,
    /// with the time each still shows. `keyframes` (the container's start time): only the
    /// keyframe at or before each time is decoded and its real time is read from ffmpeg's
    /// `showinfo`. `None` if a still is missing or the call fails.
    fn frames_at(
        &self,
        input: &Path,
        times: &[f64],
        hw: Option<&str>,
        end: Deadline,
        keyframes: Option<f64>,
    ) -> Result<Option<Vec<TimedStill>>, ThumbError> {
        if times.is_empty() {
            return Ok(None);
        }
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(&self.bin);
        let level = if keyframes.is_some() { "info" } else { "error" };
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", level]);
        if keyframes.is_some() {
            // Timestamps as in the file, so that `showinfo` reports the keyframe's real time.
            cmd.arg("-copyts");
        }
        // Input options apply to the next input only: repeated per input.
        for t in times {
            cmd.args([
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                FFMPEG_FORMATS,
                "-threads",
                "1",
            ]);
            if keyframes.is_some() {
                cmd.args(["-skip_frame", "nokey", "-noaccurate_seek"]);
            }
            hwaccel(&mut cmd, hw);
            cmd.arg("-ss").arg(format!("{t:.3}")).arg("-i").arg(input);
        }
        let outs: Vec<std::path::PathBuf> = (0..times.len())
            .map(|i| dir.path().join(format!("{i}.jpg")))
            .collect();
        for (i, out) in outs.iter().enumerate() {
            let filter = if keyframes.is_some() {
                format!("showinfo@f{i},scale='min(320,iw)':-2")
            } else {
                "scale='min(320,iw)':-2".to_string()
            };
            cmd.args(["-map", &format!("{i}:v:0"), "-vf", &filter])
                .args([
                    "-frames:v",
                    "1",
                    "-q:v",
                    "5",
                    "-threads",
                    "1",
                    "-f",
                    "image2",
                    "-vcodec",
                    "mjpeg",
                ])
                .arg(out);
        }
        let Some((status, log)) = run_bounded_on(cmd, "ffmpeg", 1 << 20, end.left(hw)?, true)?
        else {
            return Err(ThumbError::Timeout);
        };
        if !status.success() {
            return Ok(None);
        }
        let log = String::from_utf8_lossy(&log);
        let mut all = Vec::with_capacity(outs.len());
        for (i, out) in outs.iter().enumerate() {
            let at = match keyframes {
                Some(start) => match showinfo_time(&log, i) {
                    Some(pts) => (pts - start).max(0.0),
                    None => return Ok(None),
                },
                None => times[i],
            };
            match std::fs::metadata(out) {
                Ok(m) if m.len() as usize <= MAX_FRAME => {}
                _ => return Ok(None),
            }
            let jpeg = std::fs::read(out).map_err(|e| e.to_string())?;
            if !jpeg.starts_with(b"\xFF\xD8") {
                return Ok(None);
            }
            all.push((at, jpeg));
        }
        Ok(Some(all))
    }

    /// Still at `t` seconds as JPEG (edge ≤ 320 px); `None` if none is produced. `hw`: decoding
    /// method of the graphics card ([`gpu`]), `None` = CPU.
    fn frame_at(
        &self,
        input: &Path,
        t: f64,
        hw: Option<&str>,
        end: Deadline,
    ) -> Result<Option<Vec<u8>>, ThumbError> {
        let mut cmd = Command::new(&self.bin);
        cmd.args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FFMPEG_FORMATS,
            "-threads",
            "1",
        ]);
        hwaccel(&mut cmd, hw);
        cmd.arg("-ss")
            .arg(format!("{t:.3}"))
            .arg("-i")
            .arg(input)
            .args([
                "-map",
                "0:v:0",
                "-vf",
                "scale='min(320,iw)':-2",
                "-frames:v",
                "1",
                "-q:v",
                "5",
                "-f",
                "image2pipe",
                "-vcodec",
                "mjpeg",
                "pipe:1",
            ]);
        let Some((status, jpeg)) = run_bounded(cmd, "ffmpeg", MAX_FRAME, end.left(hw)?)? else {
            return Err(ThumbError::Timeout);
        };
        Ok((status.success() && jpeg.starts_with(b"\xFF\xD8")).then_some(jpeg))
    }

    /// A representative frame as PNG (≤ 640 px edge). Videos: ffmpeg's `thumbnail` filter
    /// over the first 50 frames (deterministic), stills: the first frame.
    fn frame(
        &self,
        input: &Path,
        video: bool,
        end: Deadline,
    ) -> Result<Option<Vec<u8>>, ThumbError> {
        self.frame_fmt(input, video, end, None, None)
    }

    /// A single image of a HEIC container as a raw HEVC stream (ADR 0059, [`crate::heif`]):
    /// with `whole` only an item that shows the whole picture (thumbnail item or a primary
    /// image without tile grid), otherwise also the first tile of a grid. `None` for a file
    /// larger than [`MAX_HEIC`].
    fn heic_frame(
        &self,
        input: &Path,
        whole: bool,
        end: Deadline,
    ) -> Result<Option<Vec<u8>>, ThumbError> {
        let Some(data) = read_capped(input, MAX_HEIC).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some((stream, is_whole)) = crate::heif::hevc_item_stream(&data) else {
            return Ok(None);
        };
        if whole && !is_whole {
            return Ok(None);
        }
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let raw = dir.path().join("item.hevc");
        std::fs::write(&raw, stream).map_err(|e| e.to_string())?;
        self.frame_fmt(&raw, false, end, Some("hevc"), None)
    }

    fn frame_fmt(
        &self,
        input: &Path,
        video: bool,
        end: Deadline,
        format: Option<&str>,
        hw: Option<&str>,
    ) -> Result<Option<Vec<u8>>, ThumbError> {
        let filter = if video {
            "thumbnail=50,scale='min(640,iw)':-2"
        } else {
            "scale='min(640,iw)':-2"
        };
        let mut cmd = Command::new(&self.bin);
        cmd.args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FFMPEG_FORMATS,
            "-threads",
            "1",
        ]);
        hwaccel(&mut cmd, hw);
        if let Some(f) = format {
            cmd.args(["-f", f]);
        }
        cmd.arg("-i").arg(input).args([
            "-map",
            "0:v:0",
            "-vf",
            filter,
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ]);
        let Some((status, png)) = run_bounded(cmd, "ffmpeg", MAX_FRAME, end.left(hw)?)? else {
            return Err(ThumbError::Timeout);
        };
        Ok((status.success() && png.starts_with(b"\x89PNG")).then_some(png))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_from_ffmpeg_banner() {
        let err = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'v.mp4':\n  Duration: 00:01:02.50, start: 0.000000, bitrate: 10 kb/s";
        assert_eq!(parse_duration(err), Some(62.5));
        assert_eq!(parse_duration("  Duration: N/A, bitrate: N/A"), None);
        // A title from the file is not the duration.
        let err = "  Metadata:\n    title           : x Duration: 09:00:00.00, start: 7.0\n  Duration: 00:00:05.00, start: 0.500000, bitrate: 1 kb/s";
        assert_eq!(parse_duration(err), Some(5.0));
        assert_eq!(parse_start(err), Some(0.5));
    }

    #[test]
    fn one_time_limit_for_all_calls_of_a_file() {
        let end = Deadline::after(Duration::from_secs(100));
        let cpu = end.left(None).expect("time left");
        let gpu = end.left(Some("d3d11va")).expect("time left");
        assert!(cpu > Duration::from_secs(90) && cpu <= Duration::from_secs(100));
        assert!(gpu <= Duration::from_secs(50), "time for the CPU remains");
        // Used up: the next call does not even start.
        let over = Deadline::after(Duration::ZERO);
        assert_eq!(over.left(None), Err(ThumbError::Timeout));
        let ff = Ffmpeg {
            bin: "no-such-program".into(),
            version: String::new(),
            gpu: OnceLock::new(),
        };
        let got = ff.probe(Path::new("v.mp4"), over);
        assert_eq!(got, Err(ThumbError::Timeout));
    }

    #[test]
    fn large_heic_files_are_not_read_into_memory() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("a.heic");
        std::fs::write(&p, [1u8; 100]).expect("write");
        assert_eq!(read_capped(&p, 100).expect("read"), Some(vec![1; 100]));
        assert_eq!(read_capped(&p, 99).expect("read"), None);
    }

    #[test]
    fn filmstrip_via_ffmpeg() {
        let Some(ff) = ffmpeg() else {
            eprintln!("ffmpeg missing – test skipped");
            return;
        };
        let dir = tempfile::tempdir().expect("tmp");
        let mp4 = dir.path().join("v.mp4");
        let ok = Command::new(&ff.bin)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=640x360:rate=25:duration=12")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .status()
            .expect("ffmpeg")
            .success();
        assert!(ok);
        let frames = ff.filmstrip(&mp4).expect("filmstrip");
        assert_eq!(frames.len(), flown6_case::thumb::FILMSTRIP_FRAMES);
        // 8 % margin of 12 s: 0.96 s to 11.04 s, evenly spaced.
        assert_eq!(frames[0].t_ms, 960);
        assert_eq!(frames[9].t_ms, 11_040);
        assert!(frames.windows(2).all(|w| w[0].t_ms < w[1].t_ms));
        assert!(frames.iter().all(|f| f.jpeg.starts_with(&[0xFF, 0xD8])));
        // Different images (testsrc changes over time).
        assert_ne!(frames[0].jpeg, frames[5].jpeg);
        let img = image::load_from_memory(&frames[3].jpeg).expect("jpeg");
        assert_eq!((img.width(), img.height()), (320, 180));
    }

    /// Long videos: stills from keyframes, with the keyframe's time; with sparse keyframes
    /// the exact still is taken instead.
    #[test]
    fn filmstrip_of_long_videos_uses_keyframes() {
        let Some(ff) = ffmpeg() else {
            eprintln!("ffmpeg missing – test skipped");
            return;
        };
        let dir = tempfile::tempdir().expect("tmp");
        let make = |name: &str, gop: &str| {
            let mp4 = dir.path().join(name);
            let ok = Command::new(&ff.bin)
                .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg("testsrc=size=160x90:rate=10:duration=80")
                .args(["-pix_fmt", "yuv420p", "-g", gop, "-keyint_min", gop])
                .arg(&mp4)
                .status()
                .expect("ffmpeg")
                .success();
            assert!(ok);
            mp4
        };
        // Keyframe every 2 s: every still lies on one, at most 2 s before its target.
        let dense = make("dense.mp4", "20");
        let info = ff.probe(&dense, Deadline::start()).expect("probe");
        let frames = ff
            .filmstrip_of(&dense, &info, Deadline::start())
            .expect("filmstrip");
        let targets = flown6_case::thumb::filmstrip_times(info.duration.expect("duration"));
        assert_eq!(frames.len(), targets.len());
        for (f, t) in frames.iter().zip(&targets) {
            assert_eq!(f.t_ms % 2000, 0, "{} is not a keyframe time", f.t_ms);
            let target = (t * 1000.0).round() as i64;
            assert!(
                f.t_ms <= target && target - f.t_ms <= 2000,
                "{} vs {target}",
                f.t_ms
            );
            assert!(f.jpeg.starts_with(&[0xFF, 0xD8]));
        }
        // Single keyframe: the exact stills at the target times.
        let sparse = make("sparse.mp4", "100000");
        let info = ff.probe(&sparse, Deadline::start()).expect("probe");
        let frames = ff
            .filmstrip_of(&sparse, &info, Deadline::start())
            .expect("filmstrip");
        let targets = flown6_case::thumb::filmstrip_times(info.duration.expect("duration"));
        let got: Vec<i64> = frames.iter().map(|f| f.t_ms).collect();
        let want: Vec<i64> = targets
            .iter()
            .map(|t| (t * 1000.0).round() as i64)
            .collect();
        assert_eq!(got, want);
        assert_ne!(frames[0].jpeg, frames[9].jpeg);
    }

    #[test]
    fn start_and_showinfo_times_from_the_log() {
        let banner = "  Duration: 00:01:02.50, start: 0.023220, bitrate: 10 kb/s";
        assert_eq!(parse_start(banner), Some(0.023_22));
        let log = "[showinfo@f1 @ 0x55] config in time_base: 1/90000\n\
                   [showinfo@f1 @ 0x55] n:   0 pts:  180000 pts_time:2       duration: 1\n\
                   [showinfo@f10 @ 0x56] n:   0 pts:  900000 pts_time:10.5 duration: 1";
        assert_eq!(showinfo_time(log, 1), Some(2.0));
        assert_eq!(showinfo_time(log, 10), Some(10.5));
        assert_eq!(showinfo_time(log, 2), None);
    }

    /// A playlist from the evidence (HLS, ffconcat) must not make ffmpeg read other local files;
    /// real containers still decode.
    #[test]
    fn ffmpeg_refuses_playlists() {
        let Some(ff) = ffmpeg() else {
            eprintln!("ffmpeg missing – test skipped");
            return;
        };
        let dir = tempfile::tempdir().expect("tmp");
        let make = |name: &str, args: &[&str]| {
            let out = dir.path().join(name);
            let ok = Command::new(&ff.bin)
                .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg("testsrc=size=160x120:rate=10:duration=2")
                .args(["-pix_fmt", "yuv420p"])
                .args(args)
                .arg(&out)
                .status()
                .expect("ffmpeg")
                .success();
            assert!(ok, "{name}");
            out
        };
        let ts = make("other.ts", &["-c:v", "mpeg2video"]);
        for v in [make("v.mp4", &[]), make("v.mkv", &[]), ts.clone()] {
            assert!(
                ff.frame(&v, true, Deadline::start())
                    .expect("frame")
                    .is_some(),
                "{}",
                v.display()
            );
        }
        let hls = dir.path().join("p.mp4");
        std::fs::write(
            &hls,
            format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:2,\n{}\n#EXT-X-ENDLIST\n",
                ts.display()
            ),
        )
        .expect("m3u8");
        let m3u8 = dir.path().join("p.m3u8");
        std::fs::copy(&hls, &m3u8).expect("copy");
        let concat = dir.path().join("c.mp4");
        std::fs::write(&concat, "ffconcat version 1.0\nfile 'other.ts'\n").expect("concat");
        for p in [&hls, &m3u8, &concat] {
            assert!(
                ff.frame(p, true, Deadline::start())
                    .expect("frame")
                    .is_none(),
                "{}",
                p.display()
            );
            assert_eq!(
                ff.probe(p, Deadline::start()).expect("probe").duration,
                None,
                "{}",
                p.display()
            );
        }
    }

    #[test]
    fn video_frame_via_ffmpeg() {
        let Some(ff) = ffmpeg() else {
            eprintln!("ffmpeg missing – test skipped");
            return;
        };
        let dir = tempfile::tempdir().expect("tmp");
        let mp4 = dir.path().join("v.mp4");
        let ok = Command::new(&ff.bin)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=160x120:rate=10:duration=2")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .status()
            .expect("ffmpeg")
            .success();
        assert!(ok);
        let a = ff
            .frame(&mp4, true, Deadline::start())
            .expect("frame")
            .expect("png");
        let b = ff
            .frame(&mp4, true, Deadline::start())
            .expect("frame")
            .expect("png");
        assert_eq!(
            flown6_case::thumb::make_thumb(&a),
            flown6_case::thumb::make_thumb(&b),
            "deterministic"
        );
        assert!(
            ff.frame(&dir.path().join("fehlt.mp4"), true, Deadline::start())
                .expect("ok")
                .is_none()
        );
    }

    /// A method of the card that does not work (here: an unknown name) costs a CPU call, but
    /// still gives the thumbnail and the filmstrip; small videos do not try the card at all.
    #[test]
    fn broken_graphics_card_falls_back_to_the_cpu() {
        let Some(sys) = ffmpeg() else {
            eprintln!("ffmpeg missing – test skipped");
            return;
        };
        let ff = Ffmpeg {
            bin: sys.bin.clone(),
            version: sys.version.clone(),
            gpu: OnceLock::new(),
        };
        let _ = ff.gpu.set(gpu::State::new(Some(gpu::GpuDecode {
            method: "no-such-hwaccel".into(),
            device: None,
        })));
        let dir = tempfile::tempdir().expect("tmp");
        let mp4 = dir.path().join("hd.mp4");
        let ok = Command::new(&ff.bin)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=1920x1080:rate=10:duration=3")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .status()
            .expect("ffmpeg")
            .success();
        assert!(ok);
        let info = ff.probe(&mp4, Deadline::start()).expect("probe");
        assert_eq!(info.pixels, Some(1920 * 1080));
        assert!(info.duration.is_some_and(|d| (d - 3.0).abs() < 0.2));
        let png = ff
            .video_frame(&mp4, &info, Deadline::start())
            .expect("frame")
            .expect("png");
        assert!(png.starts_with(b"\x89PNG"));
        let cpu = ff
            .frame(&mp4, true, Deadline::start())
            .expect("frame")
            .expect("png");
        assert_eq!(
            flown6_case::thumb::make_thumb(&png),
            flown6_case::thumb::make_thumb(&cpu),
            "same picture as on the CPU"
        );
        let frames = ff
            .filmstrip_of(&mp4, &info, Deadline::start())
            .expect("filmstrip");
        assert_eq!(frames.len(), flown6_case::thumb::FILMSTRIP_FRAMES);
    }

    /// An image without files on the host: `video` claims `size` bytes and is never opened.
    struct Container(Vec<Entry>);

    impl ImageSource for Container {
        fn kind(&self) -> String {
            "test".into()
        }
        fn entries(&self) -> &[Entry] {
            &self.0
        }
        fn open(&self, path: &str) -> flown6_image::Result<Box<dyn flown6_image::ReadSeek + '_>> {
            Err(flown6_image::ImageError::NoSuchFile(path.into()))
        }
        fn image_hash(&self) -> flown6_image::Result<String> {
            Ok(String::new())
        }
    }

    /// A large video inside a container is copied if the temp folder has room for it, otherwise
    /// reported with its reason, not silently left without a thumbnail.
    #[test]
    fn large_copy_depends_on_temp_space() {
        assert_eq!(large_copy_fits(5 << 30, 5 << 30), Ok(()));
        let no = large_copy_fits((5 << 30) + 1, 5 << 30).expect_err("no room");
        assert_eq!(
            no.to_string(),
            "thumbnail missing: too little temp space to copy the file from the image \
             (5121 MiB needed, 5120 MiB available)"
        );
        // Larger than any disk: refused before anything is opened or written.
        let img = Container(vec![
            Entry::new("big.mp4".to_string(), u64::MAX),
            Entry::new("limit.mp4".to_string(), MAX_COPY),
        ]);
        let got = with_host_file(&img, &img.0[0], |_| Ok(Some(())));
        assert!(matches!(got, Err(ThumbError::NoSpace { .. })), "{got:?}");
        // Up to the limit the copy is tried in any case (here the file cannot be opened).
        let got = with_host_file(&img, &img.0[1], |_| Ok(Some(())));
        assert!(matches!(got, Err(ThumbError::Failed(_))), "{got:?}");
        // The run lists limits in the report, not properties of the file.
        assert!(no.is_limit());
        assert!(ThumbError::Timeout.is_limit() && ThumbError::PdfTimeout.is_limit());
        assert!(!ThumbError::Failed("x".into()).is_limit());
        if ffmpeg().is_some() {
            let got = thumbnail(&img, &img.0[0], "video/mp4");
            assert!(matches!(got, Err(ThumbError::NoSpace { .. })));
        }
    }

    #[cfg(unix)]
    #[test]
    fn timeout_is_its_own_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tmp");
        let bin = dir.path().join("ffmpeg-haengt");
        std::fs::write(&bin, "#!/bin/sh\nexec sleep 30\n").expect("script");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ff = Ffmpeg {
            bin,
            version: "ffmpeg test".into(),
            gpu: OnceLock::new(),
        };
        let start = Instant::now();
        let got = ff.frame(
            &dir.path().join("v.mp4"),
            true,
            Deadline::after(Duration::from_millis(200)),
        );
        assert_eq!(got, Err(ThumbError::Timeout));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "process terminated"
        );
        assert!(ThumbError::Timeout.to_string().contains("time limit"));
    }
}
