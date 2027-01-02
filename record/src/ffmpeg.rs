//! `ffprobe` video inspection and `ffmpeg` compositing (MP4 keybar burn-in + optional GIF export).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

pub const DEFAULT_FPS: u32 = 24;

#[derive(Clone, Copy, Debug)]
pub struct VideoMetadata {
    pub width: u32,
    pub height: u32,
    pub duration_seconds: f64,
}

#[derive(Deserialize)]
struct ProbeOutput {
    streams: Vec<ProbeStream>,
    format: ProbeFormat,
}

#[derive(Deserialize)]
struct ProbeStream {
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: String,
}

pub fn probe_video(path: &Path) -> Result<VideoMetadata, String> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run ffprobe: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffprobe failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let parsed: ProbeOutput = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("invalid ffprobe JSON: {error}"))?;
    let stream = parsed
        .streams
        .first()
        .ok_or_else(|| format!("no video stream in {}", path.display()))?;
    let duration_seconds: f64 = parsed
        .format
        .duration
        .trim()
        .parse()
        .map_err(|error| format!("invalid duration from ffprobe: {error}"))?;
    Ok(VideoMetadata {
        width: stream.width,
        height: stream.height,
        duration_seconds,
    })
}

/// Composites a raw RGBA bottom keybar stream onto `raw_mp4`, optionally adjusting playback speed.
pub fn burn_keybar_mp4<F>(
    raw_mp4: &Path,
    output_mp4: &Path,
    metadata: VideoMetadata,
    bar_height: u32,
    speed: f64,
    mut render_frame: F,
) -> Result<(), String>
where
    F: FnMut(f64) -> Vec<u8>,
{
    let output_duration = metadata.duration_seconds / speed;
    let total_frames = (output_duration * DEFAULT_FPS as f64).ceil() as usize + 2;
    let total_height = metadata.height + bar_height;

    let speed_filter = if (speed - 1.0).abs() > 0.001 {
        format!("setpts=PTS/{speed},fps={DEFAULT_FPS},")
    } else {
        String::new()
    };
    let filter_complex = format!(
        "[0:v]{speed_filter}pad={width}:{total_height}:0:0:#16161e[padded];\
         [padded][1:v]overlay=0:{height}:shortest=1[out]",
        width = metadata.width,
        height = metadata.height,
    );

    let mut child = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(raw_mp4)
        .args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &format!("{}x{bar_height}", metadata.width),
            "-r",
            &DEFAULT_FPS.to_string(),
            "-i",
            "pipe:0",
            "-filter_complex",
            &filter_complex,
            "-map",
            "[out]",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "19",
            "-movflags",
            "+faststart",
            "-shortest",
        ])
        .arg(output_mp4)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start ffmpeg: {error}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        for frame_index in 0..total_frames {
            let timestamp_seconds = frame_index as f64 / DEFAULT_FPS as f64;
            let frame_bytes = render_frame(timestamp_seconds);
            if let Err(error) = stdin.write_all(&frame_bytes) {
                if error.kind() == std::io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(format!("write keybar frame to ffmpeg: {error}"));
            }
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|error| format!("wait for ffmpeg: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg MP4 composite failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Copies or re-times `raw_mp4` directly when `--no-keybar` is requested.
pub fn copy_or_retime_mp4(raw_mp4: &Path, output_mp4: &Path, speed: f64) -> Result<(), String> {
    if (speed - 1.0).abs() <= 0.001 {
        std::fs::copy(raw_mp4, output_mp4).map_err(|error| {
            format!(
                "copy {} -> {}: {error}",
                raw_mp4.display(),
                output_mp4.display()
            )
        })?;
        return Ok(());
    }
    let filter = format!("setpts=PTS/{speed},fps={DEFAULT_FPS}");
    let output = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(raw_mp4)
        .args([
            "-vf",
            &filter,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "19",
            "-movflags",
            "+faststart",
        ])
        .arg(output_mp4)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run ffmpeg: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg retime failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Converts an MP4 into a palette-optimized GIF scaled to `gif_width` pixels wide (12 fps).
pub fn encode_gif(input_mp4: &Path, output_gif: &Path, gif_width: u32) -> Result<(), String> {
    let filter = format!(
        "fps=12,scale={gif_width}:-1:flags=lanczos,split[s0][s1];\
         [s0]palettegen=max_colors=128:stats_mode=diff[p];\
         [s1][p]paletteuse=dither=bayer:bayer_scale=3"
    );
    let output = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(input_mp4)
        .args(["-vf", &filter])
        .arg(output_gif)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run ffmpeg for GIF: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg GIF encode failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}
