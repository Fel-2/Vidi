use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::models::Video;

fn sanitize_metadata(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .collect()
}

fn sanitize_component(value: &str, fallback: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            let bidi = matches!(
                c as u32,
                0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF
            );
            if bidi
                || matches!(
                    c,
                    '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
                || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    let trimmed: String = trimmed.chars().take(120).collect();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn output_extension(video_content_type: &str, audio_content_type: Option<&str>) -> &'static str {
    let video = video_content_type.to_lowercase();
    let audio = audio_content_type.unwrap_or("").to_lowercase();
    if audio.is_empty() {
        if video.contains("webm") {
            "webm"
        } else if video.contains("mp4") {
            "mp4"
        } else {
            "mkv"
        }
    } else if video.contains("mp4") && audio.contains("mp4") {
        "mp4"
    } else if video.contains("webm") && audio.contains("webm") {
        "webm"
    } else {
        "mkv"
    }
}

fn stderr_tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.split_whitespace()
                .map(|tok| {
                    if tok.contains("127.0.0.1:") || tok.contains("localhost:") {
                        "[local-proxy]"
                    } else {
                        tok
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    lines
        .iter()
        .rev()
        .take(3)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ")
}

fn unique_output_path(dir: &Path, title: &str, id: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{title}.{ext}"));
    if !first.exists() {
        return first;
    }
    let with_id = dir.join(format!("{title} [{id}].{ext}"));
    if !with_id.exists() {
        return with_id;
    }
    for n in 2u32.. {
        let candidate = dir.join(format!("{title} [{id}] ({n}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    with_id
}

fn temp_part_path(dir: &Path, id: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(".vidi-{id}-{}-{nanos}.part", std::process::id()))
}

pub(crate) async fn download(
    video: &Video,
    quality: &str,
    download_dir: &Path,
    audio_only: bool,
) -> Result<PathBuf> {
    let video_id = crate::youtube::video_id_from_arg(&video.id)
        .or_else(|| crate::youtube::video_id_from_arg(&video.url))
        .context("not a YouTube video")?;
    let selected_quality = if audio_only { "best" } else { quality };
    let stream = crate::innertube::resolve_direct_stream(&video_id, selected_quality)
        .await
        .map_err(|err| anyhow::anyhow!(err.to_string()))?;
    if stream.passthrough {
        anyhow::bail!("direct download does not support live or manifest streams");
    }
    let proxy =
        crate::stream_proxy::StreamProxy::start_refresh(&stream, &video_id, selected_quality)
            .await?;
    let channel = sanitize_component(&video.channel, "Unknown Channel");
    let title = sanitize_component(&video.title, &video_id);

    let (dir, ext) = if audio_only {
        (
            download_dir.join("audio").join("individual").join(&channel),
            "mp3",
        )
    } else {
        (
            download_dir
                .join("videos")
                .join("individual")
                .join(&channel),
            output_extension(
                &stream.video_content_type,
                stream.audio_content_type.as_deref(),
            ),
        )
    };
    tokio::fs::create_dir_all(&dir).await?;
    let output_path = unique_output_path(&dir, &title, &video_id, ext);
    let temp_path = temp_part_path(&dir, &video_id);
    let mut command = tokio::process::Command::new("ffmpeg");
    if audio_only {
        let input = proxy.audio_url.as_deref().unwrap_or(&proxy.video_url);
        command.args([
            "-nostdin",
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            input,
            "-vn",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "192k",
            "-metadata",
            &format!("title={}", sanitize_metadata(&video.title)),
        ]);
        command.arg(&temp_path);
    } else {
        command.args([
            "-nostdin",
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            &proxy.video_url,
        ]);
        if let Some(audio) = &proxy.audio_url {
            command.args(["-i", audio, "-map", "0:v:0", "-map", "1:a:0"]);
        } else {
            command.args(["-map", "0:v:0", "-map", "0:a:0?"]);
        }
        command.args(["-c", "copy"]);
        command.arg(&temp_path);
    }
    crate::player::configure_loopback_no_proxy_tokio(&mut command);
    let result = crate::player::run_command_captured(command)
        .await
        .context("failed to run ffmpeg");
    let output = match result {
        Ok(output) => output,
        Err(err) => {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(err);
        }
    };
    if !output.0.success() {
        let _ = tokio::fs::remove_file(&temp_path).await;
        anyhow::bail!("ffmpeg failed: {}", stderr_tail(&output.2));
    }
    tokio::fs::rename(&temp_path, &output_path)
        .await
        .with_context(|| format!("moving download into place at {}", output_path.display()))?;
    drop(proxy);
    Ok(output_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_path_components() {
        assert_eq!(sanitize_component("a/b:c", "x"), "a_b_c");
        assert_eq!(sanitize_component("  ...  ", "fallback"), "fallback");
        assert_eq!(sanitize_component("Title", "x"), "Title");
    }

    #[test]
    fn picks_container_extension() {
        assert_eq!(output_extension("video/mp4", Some("audio/mp4")), "mp4");
        assert_eq!(output_extension("video/webm", Some("audio/webm")), "webm");
        assert_eq!(output_extension("video/mp4", Some("audio/webm")), "mkv");
        assert_eq!(output_extension("video/mp4", None), "mp4");
    }
}
