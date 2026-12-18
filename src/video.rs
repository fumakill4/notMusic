//! Isolated video player window for music videos.
//!
//! Runs in a child process (`notmusic --video <profile_dir> <video_id> <start_secs> <title>`)
//! using `tao` + `wry` (WKWebView on macOS), matching `login.rs` so the webview event loop
//! never collides with `eframe`/`winit` and all webview memory is returned when closed.

use std::path::PathBuf;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

/// Command-line flag that makes the binary run only the video player window.
pub const FLAG: &str = "--video";

#[cfg(target_os = "macos")]
const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

/// Open the video player window in a child process for `video_id`.
pub fn spawn(video_id: &str, title: &str, start_secs: u64, profile_dir: PathBuf) {
    let Some(clean_id) = sanitize_video_id(video_id) else {
        log::warn!("video: refusing invalid video id {video_id:?}");
        return;
    };
    let title = title.to_owned();
    std::thread::Builder::new()
        .name("video-player".into())
        .spawn(move || {
            let res = std::env::current_exe().and_then(|exe| {
                let mut cmd = std::process::Command::new(exe);
                crate::proxy::pass_to(&mut cmd);
                cmd.arg(FLAG)
                    .arg(&profile_dir)
                    .arg(&clean_id)
                    .arg(start_secs.to_string())
                    .arg(&title)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
            });
            match res {
                Ok(mut child) => {
                    let _ = child.wait();
                }
                Err(e) => log::warn!("video: failed to start video player window: {e}"),
            }
        })
        .expect("spawn video player thread");
}

/// Entry point of the child process: `notmusic --video <profile_dir> <video_id> <start_secs> [title...]`.
pub fn child_main(profile_dir: PathBuf, mut rest: impl Iterator<Item = std::ffi::OsString>) {
    let video_id = rest.next().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let start_secs: u64 = rest
        .next()
        .and_then(|s| s.to_string_lossy().parse().ok())
        .unwrap_or(0);
    let title = rest
        .map(|s| s.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let window_title = if title.trim().is_empty() {
        "notMusic Video".to_owned()
    } else {
        format!("{title} — notMusic Video")
    };
    if let Err(e) = run(profile_dir, &video_id, start_secs, &window_title) {
        log::warn!("video player exited with error: {e}");
    }
}

fn sanitize_video_id(id: &str) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        .then(|| trimmed.to_owned())
}

fn embed_url(video_id: &str, start_secs: u64) -> String {
    if start_secs > 0 {
        format!("https://www.youtube.com/embed/{video_id}?autoplay=1&start={start_secs}&rel=0&playsinline=1")
    } else {
        format!("https://www.youtube.com/embed/{video_id}?autoplay=1&rel=0&playsinline=1")
    }
}

fn player_html(video_id: &str, start_secs: u64) -> String {
    let url = embed_url(video_id, start_secs);
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="strict-origin-when-cross-origin">
<style>
html, body {{
    margin: 0;
    padding: 0;
    width: 100%;
    height: 100%;
    background: #0b0b0f;
    overflow: hidden;
}}
iframe {{
    border: 0;
    width: 100%;
    height: 100%;
    display: block;
}}
</style>
</head>
<body>
<iframe src="{url}" allow="autoplay; encrypted-media; fullscreen; picture-in-picture" allowfullscreen></iframe>
</body>
</html>"#
    )
}

#[cfg(target_os = "macos")]
fn store_id(dir: &std::path::Path) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(dir.as_os_str().as_encoded_bytes());
    h[..16].try_into().unwrap()
}

fn run(profile_dir: PathBuf, video_id: &str, start_secs: u64, title: &str) -> anyhow::Result<()> {
    let clean_id = sanitize_video_id(video_id).unwrap_or_default();
    if clean_id.is_empty() {
        return Ok(());
    }

    let mut event_loop = EventLoopBuilder::new().build();
    let window = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(960.0, 540.0))
        .with_min_inner_size(LogicalSize::new(480.0, 270.0))
        .build(&event_loop)?;

    #[cfg(target_os = "macos")]
    let store = store_id(&profile_dir);
    let mut context = WebContext::new(Some(profile_dir));
    let builder = WebViewBuilder::new_with_web_context(&mut context);
    #[cfg(target_os = "macos")]
    let builder = {
        use wry::WebViewBuilderExtDarwin;
        builder.with_data_store_identifier(store).with_user_agent(SAFARI_UA)
    };

    let html = player_html(&clean_id, start_secs);
    let url = serve_once(html)?;
    let webview = crate::proxy::webview(builder, false)
        .with_url(&url)
        .build_in(&window)?;

    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            *flow = ControlFlow::Exit;
        }
    });
    drop(webview);
    Ok(())
}

/// Serve `html` from an ephemeral `127.0.0.1` HTTP server so WKWebView has a real
/// `http://localhost:<port>/` origin and sends a valid `Referer` header (avoiding
/// YouTube Error 153 on `about:blank`).
fn serve_once(html: String) -> std::io::Result<String> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::Builder::new()
        .name("video-http".into())
        .spawn(move || {
            for stream in listener.incoming().flatten().take(4) {
                let mut stream = stream;
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        })?;
    Ok(format!("http://localhost:{port}/"))
}

trait BuildIn<'a> {
    fn build_in(self, window: &'a tao::window::Window) -> wry::Result<wry::WebView>;
}

impl<'a> BuildIn<'a> for WebViewBuilder<'a> {
    fn build_in(self, window: &'a tao::window::Window) -> wry::Result<wry::WebView> {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        return self.build(window);
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            use wry::WebViewBuilderExtUnix;
            self.build_gtk(window.gtk_window())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{embed_url, sanitize_video_id};

    #[test]
    fn sanitize_video_id_accepts_youtube_ids_and_rejects_injection() {
        assert_eq!(sanitize_video_id("dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(sanitize_video_id("abc_123-XYZ").as_deref(), Some("abc_123-XYZ"));
        assert_eq!(sanitize_video_id(""), None);
        assert_eq!(sanitize_video_id("abc\"onmouseover="), None);
        assert_eq!(sanitize_video_id("abc/../../etc"), None);
    }

    #[test]
    fn embed_url_includes_autoplay_and_optional_start() {
        assert_eq!(
            embed_url("dQw4w9WgXcQ", 0),
            "https://www.youtube.com/embed/dQw4w9WgXcQ?autoplay=1&rel=0&playsinline=1"
        );
        assert_eq!(
            embed_url("dQw4w9WgXcQ", 42),
            "https://www.youtube.com/embed/dQw4w9WgXcQ?autoplay=1&start=42&rel=0&playsinline=1"
        );
    }
}
