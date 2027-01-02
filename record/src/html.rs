//! Self-contained full-width HTML review page generator with inline base64 MP4s and 0.5x-4x speed controls.

use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::ffmpeg::probe_video;

pub struct ReportClip {
    pub label: String,
    pub mp4_path: PathBuf,
    pub gif_path: Option<PathBuf>,
    pub tape_path: Option<PathBuf>,
}

pub struct ReportInput {
    pub title: String,
    pub subtitle: String,
    pub before: Option<PathBuf>,
    pub after: Option<PathBuf>,
    pub compare_tape: Option<PathBuf>,
    pub clips: Vec<ReportClip>,
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn mp4_data_uri(path: &Path) -> Result<(String, usize), String> {
    let bytes = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let kilobytes = bytes.len() / 1024;
    let encoded = STANDARD.encode(&bytes);
    Ok((format!("data:video/mp4;base64,{encoded}"), kilobytes))
}

fn render_tape_details(tape_path: &Path) -> Result<String, String> {
    let content = std::fs::read_to_string(tape_path)
        .map_err(|error| format!("read {}: {error}", tape_path.display()))?;
    let file_name = tape_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| tape_path.display().to_string());
    Ok(format!(
        "<details class=\"tape-details\">\
         <summary>View reproducible .tape script ({})</summary>\
         <pre><code>{}</code></pre>\
         </details>",
        escape_html(&file_name),
        escape_html(&content)
    ))
}

pub fn write_html_report(output_path: &Path, input: &ReportInput) -> Result<usize, String> {
    let mut sections = Vec::new();

    if let (Some(before_path), Some(after_path)) = (&input.before, &input.after) {
        let (before_uri, before_kb) = mp4_data_uri(before_path)?;
        let (after_uri, after_kb) = mp4_data_uri(after_path)?;
        let before_meta = probe_video(before_path)?;
        let after_meta = probe_video(after_path)?;
        let tape_block = match &input.compare_tape {
            Some(path) => render_tape_details(path)?,
            None => String::new(),
        };
        sections.push(format!(
            r#"<section class="card">
  <div class="card-header">
    <div class="title-row">
      <span class="tag compare">BEFORE / AFTER</span>
      <h2>Side-by-side comparison</h2>
    </div>
    <div class="pills">
      <span class="pill">Before {before_w}x{before_h} · {before_dur:.1}s · {before_kb} KB</span>
      <span class="pill">After {after_w}x{after_h} · {after_dur:.1}s · {after_kb} KB</span>
      <button class="fs-btn" onclick="replayCompare()">Replay Both in Sync</button>
    </div>
  </div>
  <div class="compare-grid">
    <div class="compare-col">
      <div class="compare-label before">BEFORE</div>
      <div class="video-wrap"><video id="vid-before" class="sync-vid" controls autoplay loop muted playsinline preload="auto" src="{before_uri}"></video></div>
    </div>
    <div class="compare-col">
      <div class="compare-label after">AFTER</div>
      <div class="video-wrap"><video id="vid-after" class="sync-vid" controls autoplay loop muted playsinline preload="auto" src="{after_uri}"></video></div>
    </div>
  </div>
  {tape_block}
</section>"#,
            before_w = before_meta.width,
            before_h = before_meta.height,
            before_dur = before_meta.duration_seconds,
            after_w = after_meta.width,
            after_h = after_meta.height,
            after_dur = after_meta.duration_seconds,
        ));
    }

    for (video_index, clip) in input.clips.iter().enumerate() {
        let (uri, mp4_kb) = mp4_data_uri(&clip.mp4_path)?;
        let metadata = probe_video(&clip.mp4_path)?;
        let gif_pill = match &clip.gif_path {
            Some(path) if path.is_file() => {
                let gif_kb = std::fs::metadata(path).map(|m| m.len() / 1024).unwrap_or(0);
                format!(r#"<span class="pill">GIF {gif_kb} KB</span>"#)
            }
            _ => String::new(),
        };
        let tape_block = match &clip.tape_path {
            Some(path) => render_tape_details(path)?,
            None => String::new(),
        };
        let video_id = format!("vid-{video_index}");
        sections.push(format!(
            r#"<section class="card">
  <div class="card-header">
    <div class="title-row">
      <span class="tag">{width}x{height}</span>
      <h2>{label}</h2>
    </div>
    <div class="pills">
      <span class="pill">{duration:.1}s</span>
      <span class="pill">MP4 {mp4_kb} KB</span>
      {gif_pill}
      <button class="fs-btn" onclick="goFullscreen('{video_id}')">Fullscreen</button>
    </div>
  </div>
  <div class="video-wrap">
    <video id="{video_id}" class="sync-vid" controls autoplay loop muted playsinline preload="auto" src="{uri}"></video>
  </div>
  <div class="paths">File: <code>{mp4_display}</code></div>
  {tape_block}
</section>"#,
            width = metadata.width,
            height = metadata.height,
            label = escape_html(&clip.label),
            duration = metadata.duration_seconds,
            mp4_display = escape_html(&clip.mp4_path.display().to_string()),
        ));
    }

    let document = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{title}</title>
  <style>
    :root {{
      --bg: #1a1b26; --surface: #24283b; --surface2: #1f2335; --border: #3b4261;
      --text: #c0caf5; --muted: #787c99; --blue: #7aa2f7; --purple: #bb9af7;
      --green: #9ece6a; --red: #f7768e;
    }}
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0; padding: 18px 2vw 48px; background: var(--bg); color: var(--text);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; line-height: 1.45;
    }}
    .container {{ width: 100%; max-width: 96vw; margin: 0 auto; }}
    header {{
      position: sticky; top: 8px; z-index: 20;
      background: rgba(36, 40, 59, 0.96); backdrop-filter: blur(8px);
      border: 1px solid var(--border); border-radius: 12px;
      padding: 14px 20px; margin-bottom: 18px; display: flex; flex-wrap: wrap;
      justify-content: space-between; align-items: center; gap: 12px;
    }}
    header h1 {{ margin: 0 0 2px; font-size: 19px; color: #fff; }}
    header p {{ margin: 0; color: var(--muted); font-size: 13px; }}
    .controls {{ display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }}
    .speed-group {{
      display: inline-flex; background: var(--surface2); border: 1px solid var(--border);
      border-radius: 8px; overflow: hidden;
    }}
    .spd-btn {{
      background: transparent; color: var(--text); border: none; padding: 6px 12px;
      font-size: 13px; font-weight: 700; cursor: pointer;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    }}
    .spd-btn.active {{ background: var(--blue); color: #15161e; }}
    .btn, .fs-btn {{
      background: var(--blue); color: #15161e; border: none; border-radius: 8px;
      padding: 7px 14px; font-size: 12.5px; font-weight: 700; cursor: pointer;
    }}
    .fs-btn {{
      background: var(--surface2); color: var(--blue);
      border: 1px solid rgba(122, 162, 247, 0.45); padding: 4px 11px;
    }}
    .card {{
      background: var(--surface); border: 1px solid var(--border); border-radius: 12px;
      padding: 16px 20px; margin-bottom: 22px;
    }}
    .card-header {{
      display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center;
      gap: 10px; margin-bottom: 10px;
    }}
    .title-row {{ display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }}
    .card h2 {{ margin: 0; font-size: 16.5px; color: #fff; }}
    .tag {{
      background: rgba(122, 162, 247, 0.16); color: var(--blue);
      border: 1px solid rgba(122, 162, 247, 0.4); border-radius: 6px; padding: 2px 9px;
      font-size: 12px; font-weight: 700; font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    }}
    .tag.compare {{
      background: rgba(187, 154, 247, 0.16); color: var(--purple);
      border-color: rgba(187, 154, 247, 0.4);
    }}
    .pills {{ display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }}
    .pill {{
      background: var(--surface2); border: 1px solid var(--border); border-radius: 999px;
      padding: 2px 10px; font-size: 12px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    }}
    .video-wrap {{
      background: #0f1018; border: 1px solid var(--border); border-radius: 10px;
      overflow: hidden; margin-bottom: 10px;
    }}
    video {{ display: block; width: 100%; height: auto; max-height: 82vh; object-fit: contain; }}
    .compare-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(460px, 1fr)); gap: 16px; }}
    .compare-label {{
      font-size: 12px; font-weight: 700; letter-spacing: 0.04em; padding: 6px 10px;
      border-radius: 8px 8px 0 0; font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    }}
    .compare-label.before {{
      background: rgba(247, 118, 142, 0.15); color: var(--red);
      border: 1px solid rgba(247, 118, 142, 0.35); border-bottom: none;
    }}
    .compare-label.after {{
      background: rgba(158, 206, 106, 0.15); color: var(--green);
      border: 1px solid rgba(158, 206, 106, 0.35); border-bottom: none;
    }}
    .compare-col .video-wrap {{ border-top-left-radius: 0; border-top-right-radius: 0; }}
    .paths {{ font-size: 12px; color: var(--muted); word-break: break-all; margin-bottom: 8px; }}
    code {{
      background: var(--surface2); padding: 1px 5px; border-radius: 4px;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px;
    }}
    .tape-details {{ border-top: 1px solid var(--border); padding-top: 10px; margin-top: 10px; }}
    .tape-details summary {{ cursor: pointer; color: var(--blue); font-size: 13px; font-weight: 600; }}
    .tape-details pre {{
      background: var(--surface2); border: 1px solid var(--border); border-radius: 8px;
      padding: 12px; overflow-x: auto; margin: 10px 0 0;
    }}
    .tape-details pre code {{ background: transparent; padding: 0; }}
  </style>
</head>
<body>
  <div class="container">
    <header>
      <div>
        <h1>{title}</h1>
        <p>{subtitle}</p>
      </div>
      <div class="controls">
        <div class="speed-group">
          <button class="spd-btn" data-speed="0.5" onclick="setSpeed(0.5)">0.5x</button>
          <button class="spd-btn active" data-speed="1" onclick="setSpeed(1)">1x</button>
          <button class="spd-btn" data-speed="1.5" onclick="setSpeed(1.5)">1.5x</button>
          <button class="spd-btn" data-speed="2" onclick="setSpeed(2)">2x</button>
          <button class="spd-btn" data-speed="4" onclick="setSpeed(4)">4x</button>
        </div>
        <button class="btn" onclick="replayAll()">Replay All</button>
      </div>
    </header>
    {body}
  </div>
  <script>
    let currentSpeed = 1;
    function setSpeed(rate) {{
      currentSpeed = rate;
      document.querySelectorAll('.sync-vid').forEach(v => {{ v.playbackRate = rate; }});
      document.querySelectorAll('.spd-btn').forEach(b => {{
        b.classList.toggle('active', parseFloat(b.dataset.speed) === rate);
      }});
    }}
    function replayAll() {{
      const vids = Array.from(document.querySelectorAll('.sync-vid'));
      vids.forEach(v => {{ v.pause(); v.currentTime = 0; v.playbackRate = currentSpeed; }});
      vids.forEach(v => v.play());
    }}
    function replayCompare() {{
      const before = document.getElementById('vid-before');
      const after = document.getElementById('vid-after');
      if (!before || !after) return;
      before.pause(); after.pause();
      before.currentTime = 0; after.currentTime = 0;
      before.playbackRate = currentSpeed; after.playbackRate = currentSpeed;
      before.play(); after.play();
    }}
    function goFullscreen(id) {{
      const el = document.getElementById(id);
      if (el && el.requestFullscreen) el.requestFullscreen();
      else if (el && el.webkitEnterFullscreen) el.webkitEnterFullscreen();
    }}
    document.addEventListener('keydown', (e) => {{
      if (e.key === '1') setSpeed(1);
      else if (e.key === '2') setSpeed(1.5);
      else if (e.key === '3') setSpeed(2);
      else if (e.key === '4') setSpeed(4);
    }});
  </script>
</body>
</html>
"#,
        title = escape_html(&input.title),
        subtitle = escape_html(&input.subtitle),
        body = sections.join("\n"),
    );

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    std::fs::write(output_path, document.as_bytes())
        .map_err(|error| format!("write {}: {error}", output_path.display()))?;
    Ok(document.len())
}
