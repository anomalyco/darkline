//! Video probing, transcoding and frame extraction, up to 8K.
//!
//! The codecs live in the system's ffmpeg (libx264, libx265, ProRes, VP9, AV1, VideoToolbox):
//! there is no pure-Rust H.264/HEVC encoder to link, so this crate drives the `ffmpeg` and
//! `ffprobe` binaries (READER_FFMPEG / READER_FFPROBE, else PATH) behind one small API. That
//! keeps the crate portable (no native link) and reaches 8K (7680x4320 UHD, 8192x4320 DCI)
//! through HEVC, AV1, VP9 and ProRes.

use reader_core::{Error, ErrorKind, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The largest frame accepted: 8192x4320 (DCI 8K) on its long side, 4320 on its short side.
pub const MAX_LONG_SIDE: u32 = 8192;
pub const MAX_SHORT_SIDE: u32 = 4320;
/// H.264's largest level (5.2) frame.
pub const H264_MAX_LONG_SIDE: u32 = 4096;
pub const H264_MAX_SHORT_SIDE: u32 = 2304;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
    Prores,
    Vp9,
    Av1,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Prores => "prores",
            Codec::Vp9 => "vp9",
            Codec::Av1 => "av1",
        }
    }

    fn encoder(self) -> &'static str {
        match self {
            Codec::H264 => "libx264",
            Codec::Hevc => "libx265",
            Codec::Prores => "prores_ks",
            Codec::Vp9 => "libvpx-vp9",
            Codec::Av1 => "libsvtav1",
        }
    }
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct VideoInfo {
    pub container: String,
    pub video_codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    pub rotation: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ConvertOptions {
    /// Default: H.264 up to 4096x2304, HEVC above that.
    pub codec: Option<Codec>,
    /// Cap the longer side at this many pixels (never upscales).
    pub max_size: Option<u32>,
    /// Scale both sides by this factor (may upscale, up to 8K).
    pub scale: Option<f64>,
    /// Exact output frame size `WxH` (may upscale, up to 8K).
    pub to: Option<(u32, u32)>,
    /// 1-100; maps to CRF for x264/x265/VP9/AV1 and to a profile for ProRes.
    pub quality: u8,
    pub fps: Option<f64>,
    pub audio: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFormat {
    Jpeg,
    Png,
}

impl FrameFormat {
    pub fn extension(self) -> &'static str {
        match self {
            FrameFormat::Jpeg => "jpg",
            FrameFormat::Png => "png",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FrameOptions {
    /// Evenly spaced frames to take (default 1 when neither count nor every is set).
    pub count: Option<u32>,
    /// One frame every this many seconds.
    pub every: Option<f64>,
    /// Cap the longer side at this many pixels.
    pub max_size: Option<u32>,
    pub format: Option<FrameFormat>,
    pub quality: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct Frame {
    pub index: u32,
    pub path: String,
    pub time: f64,
}

fn tool(env: &str, name: &str) -> String {
    std::env::var(env).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| name.to_string())
}

fn run(program: &str, args: &[String]) -> Result<std::process::Output> {
    Command::new(program).args(args).output().map_err(|e| {
        Error::new(
            ErrorKind::Io,
            format!("{program}: {e} (install ffmpeg or set READER_FFMPEG / READER_FFPROBE)"),
        )
    })
}

fn parse_rate(s: &str) -> Option<f64> {
    let (n, d) = s.split_once('/')?;
    let n: f64 = n.parse().ok()?;
    let d: f64 = d.parse().ok()?;
    (d > 0.0 && n > 0.0).then_some(n / d)
}

fn num(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Probe a video file with ffprobe.
pub fn probe(path: &Path) -> Result<VideoInfo> {
    let ffprobe = tool("READER_FFPROBE", "ffprobe");
    let args: Vec<String> = vec![
        "-v".into(),
        "error".into(),
        "-print_format".into(),
        "json".into(),
        "-show_format".into(),
        "-show_streams".into(),
        path.to_string_lossy().into_owned(),
    ];
    let out = run(&ffprobe, &args)?;
    if !out.status.success() {
        return Err(Error::new(ErrorKind::InvalidArgument, format!("ffprobe: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| Error::new(ErrorKind::InvalidArgument, format!("ffprobe: {e}")))?;
    let streams = v.get("streams").and_then(|s| s.as_array()).cloned().unwrap_or_default();
    let video = streams.iter().find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"));
    let Some(vs) = video else {
        return Err(Error::new(ErrorKind::InvalidArgument, format!("{}: no video stream", path.display())));
    };
    let audio = streams.iter().find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("audio"));
    let format = v.get("format").cloned().unwrap_or(serde_json::Value::Null);
    let width = vs.get("width").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let height = vs.get("height").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let fps = vs
        .get("avg_frame_rate")
        .and_then(|x| x.as_str())
        .and_then(parse_rate)
        .or_else(|| vs.get("r_frame_rate").and_then(|x| x.as_str()).and_then(parse_rate))
        .unwrap_or(0.0);
    let duration = vs
        .get("duration")
        .and_then(num)
        .or_else(|| format.get("duration").and_then(num))
        .unwrap_or(0.0);
    let rotation = vs
        .get("tags")
        .and_then(|t| t.get("rotate"))
        .and_then(num)
        .or_else(|| {
            vs.get("side_data_list")
                .and_then(|l| l.as_array())
                .and_then(|a| a.iter().find_map(|d| d.get("rotation").and_then(num)))
        })
        .unwrap_or(0.0) as i32;
    let bitrate = vs
        .get("bit_rate")
        .and_then(num)
        .or_else(|| format.get("bit_rate").and_then(num))
        .map(|b| b as u64);
    let frames = vs.get("nb_frames").and_then(num).map(|n| n as u64);
    let size = format.get("size").and_then(num).map(|n| n as u64).unwrap_or_else(|| std::fs::metadata(path).map(|m| m.len()).unwrap_or(0));
    Ok(VideoInfo {
        container: format.get("format_name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        video_codec: vs.get("codec_name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        width,
        height,
        fps,
        duration,
        bitrate,
        audio_codec: audio.and_then(|a| a.get("codec_name").and_then(|x| x.as_str())).map(|s| s.to_string()),
        rotation,
        frames,
        size,
    })
}

/// The displayed frame size (rotation of 90/270 swaps width and height).
pub fn display_size(info: &VideoInfo) -> (u32, u32) {
    if info.rotation.rem_euclid(180) == 90 { (info.height, info.width) } else { (info.width, info.height) }
}

fn check_8k(w: u32, h: u32) -> Result<()> {
    let (long, short) = (w.max(h), w.min(h));
    if long > MAX_LONG_SIDE || short > MAX_SHORT_SIDE {
        return Err(Error::new(
            ErrorKind::InvalidArgument,
            format!("{w}x{h} is past 8K: the largest frame is {MAX_LONG_SIDE}x{MAX_SHORT_SIDE} (7680x4320 UHD, 8192x4320 DCI)"),
        ));
    }
    Ok(())
}

fn even(v: f64) -> u32 {
    ((v.round() as u32) / 2 * 2).max(2)
}

/// Decode `input` and encode it to `output`, optionally scaled (up to 8K), re-timed or re-coded.
pub fn convert(input: &Path, output: &Path, opts: &ConvertOptions) -> Result<VideoInfo> {
    let info = probe(input)?;
    let (dw, dh) = display_size(&info);
    if dw == 0 || dh == 0 {
        return Err(Error::new(ErrorKind::InvalidArgument, format!("{}: no frame size", input.display())));
    }
    let (tw, th) = if let Some((w, h)) = opts.to {
        (w, h)
    } else if let Some(s) = opts.scale.filter(|s| *s > 0.0) {
        (even(dw as f64 * s), even(dh as f64 * s))
    } else if let Some(m) = opts.max_size.filter(|m| *m > 0) {
        let long = dw.max(dh);
        if long > m {
            let s = m as f64 / long as f64;
            (even(dw as f64 * s), even(dh as f64 * s))
        } else {
            (dw, dh)
        }
    } else {
        (dw, dh)
    };
    check_8k(tw, th)?;
    let codec = match opts.codec {
        Some(c) => c,
        None if tw.max(th) > H264_MAX_LONG_SIDE || tw.min(th) > H264_MAX_SHORT_SIDE => Codec::Hevc,
        None => Codec::H264,
    };
    if codec == Codec::H264 && (tw.max(th) > H264_MAX_LONG_SIDE || tw.min(th) > H264_MAX_SHORT_SIDE) {
        return Err(Error::new(
            ErrorKind::InvalidArgument,
            format!("H.264 stops at {H264_MAX_LONG_SIDE}x{H264_MAX_SHORT_SIDE}: use hevc, av1, vp9 or prores for {tw}x{th}"),
        ));
    }
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into(), "-y".into(), "-i".into(), input.to_string_lossy().into_owned()];
    let mut filters: Vec<String> = Vec::new();
    if (tw, th) != (dw, dh) {
        filters.push(format!("scale={tw}:{th}:flags=lanczos"));
    }
    if let Some(fps) = opts.fps.filter(|f| *f > 0.0) {
        filters.push(format!("fps={fps}"));
    }
    if !filters.is_empty() {
        args.push("-vf".into());
        args.push(filters.join(","));
    }
    let q = opts.quality.clamp(1, 100);
    let crf = ((100 - q) as f64 * 0.28 + 12.0).round().clamp(0.0, 51.0) as u32;
    args.push("-c:v".into());
    args.push(codec.encoder().into());
    match codec {
        Codec::H264 | Codec::Hevc => {
            args.push("-preset".into());
            args.push("medium".into());
            args.push("-crf".into());
            args.push(crf.to_string());
            if codec == Codec::Hevc {
                args.push("-tag:v".into());
                args.push("hvc1".into());
            }
        }
        Codec::Prores => {
            args.push("-profile:v".into());
            args.push(if q >= 80 { "3" } else if q >= 50 { "2" } else { "1" }.into());
        }
        Codec::Vp9 => {
            args.push("-crf".into());
            args.push(crf.to_string());
            args.push("-b:v".into());
            args.push("0".into());
            args.push("-row-mt".into());
            args.push("1".into());
        }
        Codec::Av1 => {
            args.push("-crf".into());
            args.push(crf.to_string());
        }
    }
    if opts.audio && info.audio_codec.is_some() {
        args.push("-c:a".into());
        args.push("aac".into());
        args.push("-b:a".into());
        args.push("192k".into());
    } else {
        args.push("-an".into());
    }
    let ext = output.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    args.push(output.to_string_lossy().into_owned());
    let ffmpeg = tool("READER_FFMPEG", "ffmpeg");
    let out = run(&ffmpeg, &args)?;
    if !out.status.success() {
        return Err(Error::new(ErrorKind::Render, format!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    let mut made = probe(output)?;
    made.width = tw;
    made.height = th;
    Ok(made)
}

/// Extract frames from `input` into `out_dir` as `frame_0001.jpg` (or `.png`), evenly spaced or
/// every N seconds, optionally scaled down.
pub fn frames(input: &Path, out_dir: &Path, opts: &FrameOptions) -> Result<Vec<Frame>> {
    let info = probe(input)?;
    let (dw, dh) = display_size(&info);
    let format = opts.format.unwrap_or(FrameFormat::Jpeg);
    std::fs::create_dir_all(out_dir).map_err(|e| Error::new(ErrorKind::Io, format!("{}: {e}", out_dir.display())))?;
    let mut filters: Vec<String> = Vec::new();
    let mut count = opts.count;
    if let Some(every) = opts.every.filter(|e| *e > 0.0) {
        filters.push(format!("fps=1/{every}"));
        if count.is_none() && info.duration > 0.0 {
            count = Some(((info.duration / every).ceil() as u32).max(1));
        }
    } else if let Some(n) = count.filter(|n| *n > 0) {
        let fps = if info.duration > 0.0 { (n as f64 / info.duration).min(info.fps.max(1.0)) } else { 1.0 };
        filters.push(format!("fps={fps:.6}"));
    } else {
        count = Some(1);
        filters.push("fps=1".into());
    }
    if let Some(m) = opts.max_size.filter(|m| *m > 0) {
        let long = dw.max(dh);
        if long > m {
            let s = m as f64 / long as f64;
            filters.push(format!("scale={}:{}:flags=lanczos", even(dw as f64 * s), even(dh as f64 * s)));
        }
    }
    let pattern = out_dir.join(format!("frame_%04d.{}", format.extension()));
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into(), "-y".into(), "-i".into(), input.to_string_lossy().into_owned()];
    args.push("-vf".into());
    args.push(filters.join(","));
    if let Some(n) = count {
        args.push("-frames:v".into());
        args.push(n.to_string());
    }
    if format == FrameFormat::Jpeg {
        args.push("-q:v".into());
        args.push(if opts.quality >= 80 { "2" } else if opts.quality >= 50 { "4" } else { "7" }.into());
    }
    args.push(pattern.to_string_lossy().into_owned());
    let ffmpeg = tool("READER_FFMPEG", "ffmpeg");
    let out = run(&ffmpeg, &args)?;
    if !out.status.success() {
        return Err(Error::new(ErrorKind::Render, format!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(out_dir)
        .map_err(|e| Error::new(ErrorKind::Io, format!("{}: {e}", out_dir.display())))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            name.starts_with("frame_") && name.ends_with(&format!(".{}", format.extension()))
        })
        .collect();
    files.sort();
    let step = if let Some(every) = opts.every.filter(|e| *e > 0.0) {
        every
    } else if let Some(n) = count.filter(|n| *n > 0) {
        if info.duration > 0.0 { info.duration / n as f64 } else { 0.0 }
    } else {
        0.0
    };
    Ok(files
        .into_iter()
        .enumerate()
        .map(|(i, p)| Frame { index: i as u32 + 1, path: p.to_string_lossy().into_owned(), time: i as f64 * step })
        .collect())
}
