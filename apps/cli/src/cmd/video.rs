//! `video`: probe, transcode and extract frames from video, up to 8K (7680x4320 UHD, 8192x4320
//! DCI), through the system's ffmpeg.

use crate::Global;
use crate::out::{Fail, line, print_json, schema};
use clap::{Args, Subcommand, ValueEnum};
use reader_video::{Codec, ConvertOptions, FrameFormat, FrameOptions, VideoInfo};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct VideoArgs {
    #[command(subcommand)]
    pub action: VideoAction,
}

#[derive(Subcommand, Debug)]
pub enum VideoAction {
    /// What a video is: container, codecs, frame size, fps, duration, bitrate, rotation.
    Info(InfoArgs),
    /// Decode and re-encode a video, optionally scaled up to 8K, re-timed or re-coded.
    Convert(ConvertArgs),
    /// Extract frames as JPEG or PNG images.
    Frames(FramesArgs),
    /// Make a PDF from evenly spaced frames, one per page.
    ToPdf(ToPdfArgs),
}

#[derive(Args, Debug)]
pub struct InfoArgs {
    /// Video files.
    #[arg(required = true, value_name = "FILE")]
    pub files: Vec<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum CodecArg {
    H264,
    Hevc,
    Prores,
    Vp9,
    Av1,
}

impl CodecArg {
    fn core(self) -> Codec {
        match self {
            CodecArg::H264 => Codec::H264,
            CodecArg::Hevc => Codec::Hevc,
            CodecArg::Prores => Codec::Prores,
            CodecArg::Vp9 => Codec::Vp9,
            CodecArg::Av1 => Codec::Av1,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum FrameFormatArg {
    Jpg,
    Png,
}

impl FrameFormatArg {
    fn core(self) -> FrameFormat {
        match self {
            FrameFormatArg::Jpg => FrameFormat::Jpeg,
            FrameFormatArg::Png => FrameFormat::Png,
        }
    }
}

#[derive(Args, Debug)]
pub struct ConvertArgs {
    /// Input video.
    pub file: String,
    /// Output video path; the container comes from its extension (.mp4, .mov, .mkv, .webm).
    #[arg(short, long)]
    pub output: String,
    /// Video codec (default: H.264 up to 4096x2304, HEVC above that).
    #[arg(long, value_enum)]
    pub codec: Option<CodecArg>,
    /// Cap the longer side at this many pixels (never upscales).
    #[arg(long, value_name = "PX", conflicts_with_all = ["scale", "to"])]
    pub max_size: Option<u32>,
    /// Scale both sides by this factor (may upscale, up to 8K).
    #[arg(long, conflicts_with = "to")]
    pub scale: Option<f64>,
    /// Exact output frame size `WxH` (may upscale, up to 8192x4320).
    #[arg(long, value_name = "WxH")]
    pub to: Option<String>,
    /// Quality, 1-100 (maps to CRF for H.264/HEVC/VP9/AV1, to a ProRes profile).
    #[arg(long, default_value_t = 80)]
    pub quality: u8,
    /// Output frame rate.
    #[arg(long)]
    pub fps: Option<f64>,
    /// Drop the audio track.
    #[arg(long)]
    pub no_audio: bool,
}

#[derive(Args, Debug)]
pub struct FramesArgs {
    /// Input video.
    pub file: String,
    /// Directory to write `frame_0001.jpg` (or `.png`) into.
    #[arg(short, long)]
    pub output: String,
    /// Evenly spaced frames to take.
    #[arg(long, conflicts_with = "every")]
    pub count: Option<u32>,
    /// One frame every this many seconds.
    #[arg(long)]
    pub every: Option<f64>,
    /// Cap the longer side at this many pixels.
    #[arg(long, value_name = "PX")]
    pub max_size: Option<u32>,
    /// Frame format (default JPEG).
    #[arg(long, value_enum)]
    pub format: Option<FrameFormatArg>,
    /// JPEG quality, 1-100.
    #[arg(long, default_value_t = 85)]
    pub quality: u8,
}

#[derive(Args, Debug)]
pub struct ToPdfArgs {
    /// Input video.
    pub file: String,
    /// PDF to write.
    #[arg(short, long)]
    pub output: String,
    /// Evenly spaced frames, one per page.
    #[arg(long, default_value_t = 6)]
    pub count: u32,
    /// Cap each frame's longer side at this many pixels.
    #[arg(long, default_value_t = 1600, value_name = "PX")]
    pub max_size: u32,
    /// JPEG quality, 1-100.
    #[arg(long, default_value_t = 85)]
    pub quality: u8,
}

/// `reader.video/1`
#[derive(Serialize, JsonSchema)]
pub struct VideoDoc {
    schema: String,
    file: String,
    #[serde(flatten)]
    info: VideoInfo,
}

/// `reader.video.convert/1`
#[derive(Serialize, JsonSchema)]
pub struct Converted {
    schema: String,
    file: String,
    output: String,
    codec: String,
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
    bytes: u64,
    ms: f32,
}

/// `reader.video.frames/1`
#[derive(Serialize, JsonSchema)]
pub struct FramesDoc {
    schema: String,
    file: String,
    directory: String,
    count: usize,
    frames: Vec<FrameDoc>,
}

#[derive(Serialize, JsonSchema)]
struct FrameDoc {
    index: u32,
    path: String,
    time: f64,
}

pub fn video(a: &VideoArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        VideoAction::Info(x) => info(x, g),
        VideoAction::Convert(x) => convert(x, g),
        VideoAction::Frames(x) => frames(x, g),
        VideoAction::ToPdf(x) => to_pdf(x, g),
    }
}

fn info(a: &InfoArgs, g: &Global) -> Result<(), Fail> {
    for f in &a.files {
        crate::confine::read(f)?;
        let info = reader_video::probe(std::path::Path::new(f)).map_err(|e| Fail::usage(format!("{f}: {e}")))?;
        if g.json {
            print_json(&VideoDoc { schema: schema("video"), file: f.clone(), info })?;
        } else {
            let mut parts = vec![
                format!("{f}: {}", if info.container.is_empty() { "video" } else { &info.container }),
                format!("{} {}x{}", info.video_codec, info.width, info.height),
                format!("{:.2} fps", info.fps),
                format!("{:.2}s", info.duration),
            ];
            if let Some(b) = info.bitrate {
                parts.push(format!("{:.1} Mb/s", b as f64 / 1e6));
            }
            if let Some(a) = &info.audio_codec {
                parts.push(format!("audio {a}"));
            }
            if info.rotation != 0 {
                parts.push(format!("rotated {}°", info.rotation));
            }
            line(parts.join(", "))?;
        }
    }
    Ok(())
}

fn parse_to(s: &str) -> Result<(u32, u32), Fail> {
    let (w, h) = s.split_once(['x', 'X']).ok_or_else(|| Fail::usage(format!("--to `{s}` is not WxH")))?;
    let w: u32 = w.trim().parse().map_err(|_| Fail::usage(format!("--to `{s}` is not WxH")))?;
    let h: u32 = h.trim().parse().map_err(|_| Fail::usage(format!("--to `{s}` is not WxH")))?;
    if w == 0 || h == 0 {
        return Err(Fail::usage("--to needs two positive numbers"));
    }
    Ok((w, h))
}

fn convert(a: &ConvertArgs, g: &Global) -> Result<(), Fail> {
    crate::confine::read(&a.file)?;
    let t0 = std::time::Instant::now();
    let opts = ConvertOptions {
        codec: a.codec.map(|c| c.core()),
        max_size: a.max_size,
        scale: a.scale,
        to: a.to.as_deref().map(parse_to).transpose()?,
        quality: a.quality,
        fps: a.fps,
        audio: !a.no_audio,
    };
    let made = reader_video::convert(std::path::Path::new(&a.file), std::path::Path::new(&a.output), &opts).map_err(|e| Fail::usage(e.to_string()))?;
    let rep = Converted {
        schema: schema("video.convert"),
        file: a.file.clone(),
        output: a.output.clone(),
        codec: made.video_codec.clone(),
        width: made.width,
        height: made.height,
        fps: made.fps,
        duration: made.duration,
        bytes: made.size,
        ms: t0.elapsed().as_secs_f32() * 1000.0,
    };
    if g.json {
        print_json(&rep)
    } else {
        line(format!("{} -> {} ({} {}x{}, {:.2}s, {} bytes, {:.0} ms)", rep.file, rep.output, rep.codec, rep.width, rep.height, rep.duration, rep.bytes, rep.ms))
    }
}

fn frames(a: &FramesArgs, g: &Global) -> Result<(), Fail> {
    crate::confine::read(&a.file)?;
    let opts = FrameOptions {
        count: a.count,
        every: a.every,
        max_size: a.max_size,
        format: a.format.map(|f| f.core()),
        quality: a.quality,
    };
    let got = reader_video::frames(std::path::Path::new(&a.file), std::path::Path::new(&a.output), &opts).map_err(|e| Fail::usage(e.to_string()))?;
    let doc = FramesDoc {
        schema: schema("video.frames"),
        file: a.file.clone(),
        directory: a.output.clone(),
        count: got.len(),
        frames: got.into_iter().map(|f| FrameDoc { index: f.index, path: f.path, time: f.time }).collect(),
    };
    if g.json {
        print_json(&doc)
    } else {
        line(format!("{} -> {} ({} frames)", doc.file, doc.directory, doc.count))
    }
}

fn to_pdf(a: &ToPdfArgs, g: &Global) -> Result<(), Fail> {
    crate::confine::read(&a.file)?;
    let dir = std::env::temp_dir().join(format!("darkline-video-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
    let opts = FrameOptions { count: Some(a.count.max(1)), every: None, max_size: Some(a.max_size), format: Some(FrameFormat::Jpeg), quality: a.quality };
    let got = reader_video::frames(std::path::Path::new(&a.file), &dir, &opts).map_err(|e| Fail::usage(e.to_string()))?;
    if got.is_empty() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(Fail::usage(format!("{}: no frames extracted", a.file)));
    }
    let paths: Vec<String> = got.into_iter().map(|f| f.path).collect();
    let r = crate::cmd::edit::write_images("video-to-pdf", paths, &a.output, reader_ops::edit::PageSize::Natural, false, g);
    let _ = std::fs::remove_dir_all(&dir);
    r
}
