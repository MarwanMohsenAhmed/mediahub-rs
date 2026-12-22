use super::io::{make_meta_path, make_part_path};
use super::part_meta::PartMeta;
use super::range::{chunk_backoff, is_retryable_chunk_error, AdaptiveLimiter};
use super::subtitles::{ensure_vtt_query, parse_retry_after_secs};
use super::*;
use mh_net::{CookieJar, NetConfig};
use mh_types::FormatProvenance;
use mh_types::SubtitleTrack;
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::fs;

fn fake_mp4_payload(len: usize) -> Vec<u8> {
    let mut buf = vec![0x42u8; len.max(16)];
    buf[0..4].copy_from_slice(&[0x00, 0x00, 0x00, 0x18]);
    buf[4..8].copy_from_slice(b"ftyp");
    buf[8..12].copy_from_slice(b"isom");
    buf
}

fn fake_ts_payload(len: usize) -> Vec<u8> {
    let mut buf = vec![0x11u8; len.max(188)];
    buf[0] = 0x47;
    buf
}

fn make_test_format(url: String, content_length: Option<u64>) -> MediaFormat {
    MediaFormat {
        format_id: "18".to_string(),
        url,
        container: "mp4".to_string(),
        mime_type: Some("video/mp4".to_string()),
        video_codec: Some("avc1.42001E".to_string()),
        audio_codec: Some("mp4a.40.2".to_string()),
        width: Some(640),
        height: Some(360),
        fps: Some(30.0),
        bitrate_bps: Some(500_000),
        audio_sample_rate: Some(44_100),
        audio_channels: Some(2),
        content_length,
        dynamic_range: None,
        quality_label: None,
        has_video: true,
        has_audio: true,
        is_hls: false,
        language: None,
        audio_track_id: None,
        is_default_audio: false,
        is_drc: false,
        send_cookies: false,
        resume_key: None,
        headers: BTreeMap::new(),
        provenance: FormatProvenance {
            client_name: "TEST".to_string(),
            client_version: "1.0".to_string(),
            extracted_at_unix: 1_700_000_000,
            direct_url: true,
            note: None,
        },
    }
}

fn spawn_mock_http_server(payload: Vec<u8>, max_requests: usize) -> Result<String, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req_text = String::from_utf8_lossy(&req_buf[..n]);
            let is_head = req_text.starts_with("HEAD ");
            let range_hdr = req_text.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.eq_ignore_ascii_case("range") {
                    Some(v.trim().to_string())
                } else {
                    None
                }
            });

            if let Some(range_val) = range_hdr {
                if let Some(spec) = range_val.strip_prefix("bytes=") {
                    let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                    let start: usize = s_str.parse().unwrap_or(0);
                    let end: usize = if e_str.is_empty() {
                        payload.len().saturating_sub(1)
                    } else {
                        e_str
                            .parse::<usize>()
                            .unwrap_or(payload.len().saturating_sub(1))
                            .min(payload.len().saturating_sub(1))
                    };
                    if start < payload.len() && start <= end {
                        let slice = &payload[start..=end];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len(),
                            slice.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        if !is_head {
                            let _ = stream.write_all(slice);
                        }
                        continue;
                    }
                }
            }

            let resp = format!(
                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            if !is_head && !payload.is_empty() {
                let _ = stream.write_all(&payload);
            }
        }
    });
    Ok(format!("http://{addr}/video.mp4"))
}

#[test]
fn sanitizes_windows_unsafe_names() {
    assert_eq!(sanitize_filename("a/b:c*d?e"), "a_b_c_d_e");
    assert_eq!(sanitize_filename(""), "mediahub_download");
    assert_eq!(sanitize_filename("CON"), "_CON");
    assert_eq!(sanitize_filename("nul.txt"), "_nul.txt");
    assert_eq!(sanitize_filename("COM1"), "_COM1");
    assert_eq!(sanitize_filename("El Waili - track"), "El Waili - track");
    let arabic = "الوايلي ".repeat(30);
    assert!(sanitize_filename(&arabic).chars().count() <= 120);
}

#[test]
fn converts_vtt_to_srt_cleanly() {
    let vtt = "\
WEBVTT
Kind: captions
Language: en

00:00.500 --> 00:02.750 align:start position:0%
Hello <c>world</c>

00:01:02.100 --> 00:01:05.250
Second <00:01:03.000>line
";
    let srt = vtt_to_srt(vtt);
    assert!(srt.contains("1\n00:00:00,500 --> 00:00:02,750\nHello world\n"));
    assert!(srt.contains("2\n00:01:02,100 --> 00:01:05,250\nSecond line\n"));
}

#[tokio::test]
async fn rejects_zero_byte_download_without_committing() -> Result<(), Box<dyn std::error::Error>> {
    let url = spawn_mock_http_server(Vec::new(), 4)?;
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-zero-{}", std::process::id()));
    let dest = dir.join("zero.mp4");
    let fmt = make_test_format(url, None);

    let res = dl.download_format(&fmt, &dest, "progressive", None).await;
    assert!(
        matches!(res, Err(PluginError::CorruptDownload { .. })),
        "got: {res:?}"
    );
    assert!(!dest.exists(), "0-byte file must never be committed");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn resumes_single_stream_from_existing_part_file() -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(4096);
    let url = spawn_mock_http_server(payload.clone(), 4)?;
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-resume-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("resumed.mp4");
    let part = make_part_path(&dest);
    fs::write(&part, &payload[..1024]).await?;

    let fmt = make_test_format(url, Some(payload.len() as u64));
    let saved = dl.download_format(&fmt, &dest, "video", None).await?;
    assert_eq!(saved, dest);
    let actual = fs::read(&dest).await?;
    assert_eq!(actual, payload);
    assert!(!part.exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn resumes_concurrent_ranges_from_part_meta() -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(256 * 1024);
    let url = spawn_mock_http_server(payload.clone(), 6)?;
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 2,
            chunk_size_bytes: 64 * 1024,
            ..DownloadOptions {
                subtitle_sleep_ms: 0,
                ..DownloadOptions::default()
            }
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-ranged-resume-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("ranged.mp4");
    let part = make_part_path(&dest);
    let meta_path = make_meta_path(&part);

    let mut partial = vec![0u8; payload.len()];
    partial[..128 * 1024].copy_from_slice(&payload[..128 * 1024]);
    fs::write(&part, &partial).await?;
    let mut meta = PartMeta::new(payload.len() as u64, 64 * 1024);
    meta.completed[0] = true;
    meta.completed[1] = true;
    meta.save(&meta_path).await?;

    let fmt = make_test_format(url, Some(payload.len() as u64));
    let saved = dl.download_format(&fmt, &dest, "video", None).await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, payload);
    assert!(!part.exists());
    assert!(!meta_path.exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn rejects_mismatched_content_range_on_206() -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(128 * 1024);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let total = payload.len();
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                // Deliberately return wrong start offset (bytes 10-65545 instead of 0-65535).
                let slice = &payload[0..65536];
                let resp = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 10-65545/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(slice);
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 1,
            chunk_size_bytes: 64 * 1024,
            ..DownloadOptions {
                subtitle_sleep_ms: 0,
                ..DownloadOptions::default()
            }
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-bad-cr-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("bad_cr.mp4");
    let fmt = make_test_format(format!("http://{addr}/video.mp4"), Some(total as u64));

    let res = dl.download_format(&fmt, &dest, "video", None).await;
    assert!(
        matches!(res, Err(PluginError::CorruptDownload { .. })),
        "got: {res:?}"
    );
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn preserves_part_and_meta_on_transient_range_error_and_retries_503(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(128 * 1024);
    let total = payload.len();

    // Server 1: succeeds on chunk 0, fails with 503 on every attempt for chunk 1.
    let listener1 = TcpListener::bind("127.0.0.1:0")?;
    let addr1 = listener1.local_addr()?;
    let p1 = payload.clone();
    thread::spawn(move || {
        for _ in 0..8 {
            if let Ok((mut stream, _)) = listener1.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("bytes=0-") {
                    let slice = &p1[0..65536];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-65535/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(slice);
                } else {
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 1,
            chunk_size_bytes: 64 * 1024,
            ..DownloadOptions {
                subtitle_sleep_ms: 0,
                ..DownloadOptions::default()
            }
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-preserve-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("preserve.mp4");
    let part = make_part_path(&dest);
    let meta_path = make_meta_path(&part);

    let fmt1 = make_test_format(format!("http://{addr1}/v.mp4"), Some(total as u64));
    let err = dl.download_format(&fmt1, &dest, "video", None).await;
    assert!(err.is_err());
    // Critical P0 guarantee: `.part` and `.part.meta` MUST still exist with chunk 0 completed.
    assert!(part.exists(), ".part must be preserved on transient error");
    assert!(
        meta_path.exists(),
        ".part.meta must be preserved on transient error"
    );
    let saved_meta = PartMeta::load(&meta_path)
        .await
        .ok_or("missing saved meta")?;
    assert_eq!(saved_meta.completed, vec![true, false]);

    // Server 2: returns 503 once on chunk 1, then succeeds on retry.
    let listener2 = TcpListener::bind("127.0.0.1:0")?;
    let addr2 = listener2.local_addr()?;
    let p2 = payload.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener2.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let attempt = hits_clone.fetch_add(1, Ordering::Relaxed);
                if attempt == 0 {
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    let slice = &p2[65536..131072];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 65536-131071/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(slice);
                }
            }
        }
    });

    let fmt2 = make_test_format(format!("http://{addr2}/v.mp4"), Some(total as u64));
    let final_path = dl.download_format(&fmt2, &dest, "video", None).await?;
    assert_eq!(final_path, dest);
    assert_eq!(fs::read(&dest).await?, payload);
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn downloads_hls_media_playlist_and_cleans_up_fragments(
) -> Result<(), Box<dyn std::error::Error>> {
    let seg0 = fake_ts_payload(512);
    let seg1 = fake_ts_payload(512);
    let mut expected = Vec::new();
    expected.extend_from_slice(&seg0);
    expected.extend_from_slice(&seg1);

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let s0 = seg0.clone();
    let s1 = seg1.clone();
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /index.m3u8") {
                    let body =
                        "#EXTM3U\n#EXTINF:5.0,\nseg0.ts\n#EXTINF:5.0,\nseg1.ts\n#EXT-X-ENDLIST\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if req.starts_with("GET /seg0.ts") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        s0.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&s0);
                } else if req.starts_with("GET /seg1.ts") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        s1.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&s1);
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-hls-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("live.ts");
    let mut fmt = make_test_format(format!("http://{addr}/index.m3u8"), None);
    fmt.container = "ts".to_string();
    fmt.is_hls = true;

    let saved = dl.download_format(&fmt, &dest, "hls", None).await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, expected);
    assert!(!dir.join("live.ts.part.frag.0").exists());
    assert!(!dir.join("live.ts.part.frag.1").exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn downloads_fmp4_hls_with_init_segment() -> Result<(), Box<dyn std::error::Error>> {
    let init_seg = fake_mp4_payload(256);
    let media_seg = vec![0x33u8; 512];
    let mut expected = Vec::new();
    expected.extend_from_slice(&init_seg);
    expected.extend_from_slice(&media_seg);

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let i0 = init_seg.clone();
    let m0 = media_seg.clone();
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /fmp4.m3u8") {
                    let body = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:5.0,\nseg0.m4s\n#EXT-X-ENDLIST\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if req.starts_with("GET /init.mp4") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        i0.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&i0);
                } else if req.starts_with("GET /seg0.m4s") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        m0.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&m0);
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-fmp4-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    // Even with a `.ts` destination name, fMP4 init segment detection must validate ISO-BMFF magic.
    let dest = dir.join("stream.ts");
    let mut fmt = make_test_format(format!("http://{addr}/fmp4.m3u8"), None);
    fmt.container = "m3u8".to_string();
    fmt.is_hls = true;

    let saved = dl.download_format(&fmt, &dest, "hls", None).await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, expected);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn rejects_encrypted_hls_playlist_with_typed_error() -> Result<(), Box<dyn std::error::Error>>
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key.bin\"\n#EXTINF:5.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-enc-hls-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("enc.ts");
    let mut fmt = make_test_format(format!("http://{addr}/enc.m3u8"), None);
    fmt.container = "ts".to_string();
    fmt.is_hls = true;

    let res = dl.download_format(&fmt, &dest, "hls", None).await;
    match res {
        Err(PluginError::Unavailable { reason }) => {
            assert!(reason.contains("EXT-X-KEY"), "unexpected reason: {reason}");
            assert!(reason.contains("SAMPLE-AES"), "unexpected reason: {reason}");
        }
        other => {
            assert!(
                matches!(other, Err(PluginError::Unavailable { .. })),
                "expected Unavailable for encrypted HLS, got: {other:?}"
            );
            return Ok(());
        }
    }
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn cookieless_format_does_not_leak_cookie_jar_headers(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(2048);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let observed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let observed_clone = Arc::clone(&observed);
    let p = payload.clone();
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Ok(mut guard) = observed_clone.lock() {
                    guard.push(req);
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    p.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&p);
            }
        }
    });

    let dir = std::env::temp_dir().join(format!("mh-dl-cookie-iso-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let cookie_file = dir.join("cookies.txt");
    fs::write(
        &cookie_file,
        "# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/\tFALSE\t2147483647\tSID\tSECRET_SESSION\n",
    )
    .await?;

    let net = NetClient::new(NetConfig {
        cookies: mh_net::CookieJar::from_netscape_str("# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/\tFALSE\t2147483647\tSID\tSECRET_SESSION\n"),
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );

    let dest_no_cookie = dir.join("nocookie.mp4");
    let mut fmt_no_cookie = make_test_format(format!("http://{addr}/a.mp4"), None);
    fmt_no_cookie.send_cookies = false;
    dl.download_format(&fmt_no_cookie, &dest_no_cookie, "video", None)
        .await?;

    let dest_with_cookie = dir.join("withcookie.mp4");
    let mut fmt_with_cookie = make_test_format(format!("http://{addr}/b.mp4"), None);
    fmt_with_cookie.send_cookies = true;
    dl.download_format(&fmt_with_cookie, &dest_with_cookie, "video", None)
        .await?;

    let reqs = observed.lock().map_err(|_| "mutex poisoned")?.clone();
    let no_cookie_reqs: Vec<&String> = reqs.iter().filter(|r| r.contains("/a.mp4")).collect();
    let with_cookie_reqs: Vec<&String> = reqs.iter().filter(|r| r.contains("/b.mp4")).collect();
    assert!(!no_cookie_reqs.is_empty());
    assert!(!with_cookie_reqs.is_empty());
    assert!(
        no_cookie_reqs.iter().all(|r| !r.contains("SECRET_SESSION")),
        "cookieless format leaked cookies: {no_cookie_reqs:?}"
    );
    assert!(
        with_cookie_reqs
            .iter()
            .any(|r| r.contains("SID=SECRET_SESSION")),
        "cookie-enabled format missing cookies: {with_cookie_reqs:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn retries_subtitle_503_and_skips_empty_srt_output() -> Result<(), Box<dyn std::error::Error>>
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let en_hits = Arc::new(AtomicUsize::new(0));
    let en_hits_clone = Arc::clone(&en_hits);
    thread::spawn(move || {
        for _ in 0..6 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("/en.vtt") {
                    let attempt = en_hits_clone.fetch_add(1, Ordering::Relaxed);
                    if attempt == 0 {
                        let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes());
                    } else {
                        let body = "WEBVTT\n\n00:00.000 --> 00:01.000\nHello retry\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                } else if req.contains("/empty.vtt") {
                    let body = "WEBVTT\nKind: captions\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-subs-retry-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let tracks = vec![
        SubtitleTrack {
            lang: "en".to_string(),
            name: "English".to_string(),
            url: format!("http://{addr}/en.vtt?fmt=vtt"),
            is_auto: false,
            ext: "vtt".to_string(),
            send_cookies: false,
        },
        SubtitleTrack {
            lang: "fr".to_string(),
            name: "French".to_string(),
            url: format!("http://{addr}/empty.vtt?fmt=vtt"),
            is_auto: false,
            ext: "vtt".to_string(),
            send_cookies: false,
        },
    ];

    let saved = dl
        .download_subtitles(&tracks, &dir, "clip", true, false, &[], "srt")
        .await?;
    assert_eq!(saved.len(), 1, "only non-empty en.srt should be saved");
    assert!(saved[0].ends_with("clip.en.srt"));
    assert!(fs::read_to_string(&saved[0]).await?.contains("Hello retry"));
    assert!(!dir.join("clip.fr.srt").exists());
    assert_eq!(en_hits.load(Ordering::Relaxed), 2);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn skips_already_complete_progressive_file_on_resume(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(4096);
    let dir = std::env::temp_dir().join(format!("mh-dl-skip-done-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("already_done.mp4");
    fs::write(&dest, &payload).await?;

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    // Unreachable port proves download_selected skipped the network call completely.
    let fmt = make_test_format(
        "http://127.0.0.1:1/unreachable.mp4".to_string(),
        Some(payload.len() as u64),
    );
    let saved = dl
        .download_selected(
            &SelectedStream::Progressive(fmt),
            &dir,
            "already_done",
            None,
        )
        .await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, payload);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn disk_limit_error_is_non_retryable() {
    let err = PluginError::DiskLimit {
        reason: "File too large (os error 27)".to_string(),
    };
    assert!(!is_retryable_chunk_error(&err));
}

#[test]
fn chunk_backoff_includes_bounded_jitter() {
    let d0 = chunk_backoff(0);
    assert!(d0 >= Duration::from_millis(CHUNK_RETRY_BASE_MS));
    assert!(d0 < Duration::from_millis(CHUNK_RETRY_BASE_MS * 2));
}

#[test]
fn ensure_vtt_query_replaces_existing_srv3_format() {
    let raw = "https://www.youtube.com/api/timedtext?v=abc&lang=en&fmt=srv3&tlang=ar";
    let normalized = ensure_vtt_query(raw);
    assert!(normalized.contains("fmt=vtt"));
    assert!(!normalized.contains("fmt=srv3"));
    assert!(normalized.contains("tlang=ar"));
}

#[test]
fn parse_retry_after_header_seconds_and_clamping() {
    let mut headers = HeaderMap::new();
    headers.insert(RETRY_AFTER, HeaderValue::from_static("5"));
    assert_eq!(parse_retry_after_secs(&headers), Some(5));

    headers.insert(RETRY_AFTER, HeaderValue::from_static("999"));
    assert_eq!(parse_retry_after_secs(&headers), Some(30));

    headers.insert(RETRY_AFTER, HeaderValue::from_static("0"));
    assert_eq!(parse_retry_after_secs(&headers), Some(1));

    headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-number"));
    assert_eq!(parse_retry_after_secs(&headers), None);
}

#[tokio::test]
async fn subtitle_429_retries_and_surfaces_warning_when_exhausted(
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let ok_hits = Arc::new(AtomicUsize::new(0));
    let ok_hits_srv = Arc::clone(&ok_hits);

    let handle = thread::spawn(move || {
        // Serve 1 retryable 429 -> 200 for `/fr`, plus 5x 404 (non-retryable) for `/ar`.
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            if req.contains("tlang=fr") {
                let c = ok_hits_srv.fetch_add(1, Ordering::SeqCst);
                if c == 0 {
                    let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nBonjour\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{vtt}",
                        vtt.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            } else {
                let resp =
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });

    let dir = std::env::temp_dir().join(format!("mh-dl-sub429-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir).await;
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let tracks = vec![
        SubtitleTrack {
            lang: "fr".to_string(),
            name: "French (auto-translated)".to_string(),
            url: format!("http://{addr}/timedtext?tlang=fr&fmt=srv3"),
            is_auto: true,
            ext: "vtt".to_string(),
            send_cookies: false,
        },
        SubtitleTrack {
            lang: "ar".to_string(),
            name: "Arabic (auto-translated)".to_string(),
            url: format!("http://{addr}/timedtext?tlang=ar"),
            is_auto: true,
            ext: "vtt".to_string(),
            send_cookies: false,
        },
    ];
    let res = dl
        .download_subtitles_with_warnings(
            &tracks,
            &dir,
            "TestVideo",
            false,
            true,
            &["fr".to_string(), "ar".to_string()],
            "srt",
        )
        .await?;
    let _ = handle.join();

    assert_eq!(res.saved.len(), 1);
    assert_eq!(res.warnings.len(), 1);
    assert!(res.warnings[0].contains("ar"));
    assert!(res.warnings[0].contains("HTTP 404"));
    assert_eq!(ok_hits.load(Ordering::SeqCst), 2);

    let _ = fs::remove_dir_all(&dir).await;
    Ok(())
}

#[test]
fn adaptive_limiter_starts_conservative_and_halves_on_failure() {
    // Small files (the 144p video/audio case) start sequential.
    assert_eq!(AdaptiveLimiter::initial_limit_for(3 * 1024 * 1024, 4), 1);
    assert_eq!(AdaptiveLimiter::initial_limit_for(20 * 1024 * 1024, 4), 2);
    assert_eq!(AdaptiveLimiter::initial_limit_for(200 * 1024 * 1024, 4), 4);

    let limiter = AdaptiveLimiter::new(4, 4);
    assert_eq!(limiter.current_limit(), 4);
    assert_eq!(limiter.on_failure(), 1);
    assert_eq!(limiter.current_limit(), 2);
    assert_eq!(limiter.on_failure(), 2);
    assert_eq!(limiter.current_limit(), 1);
    // Floor is sequential, never zero.
    limiter.on_failure();
    assert_eq!(limiter.current_limit(), 1);
    assert_eq!(limiter.failures(), 3);
}

#[tokio::test]
async fn range_chunk_resumes_remaining_subrange_after_mid_body_reset(
) -> Result<(), Box<dyn std::error::Error>> {
    // Regression: googlevideo resets range streams mid-body. The retry must
    // request only the remaining sub-range (bytes=32768-65535), not restart
    // the chunk, and reported progress must never go backwards.
    let payload = fake_mp4_payload(128 * 1024);
    let total = payload.len();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let ranges = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ranges_clone = Arc::clone(&ranges);
    let p = payload.clone();
    thread::spawn(move || {
        for _ in 0..3 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let range = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                ranges_clone
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(range.clone());
                if range.contains("bytes=0-65535") {
                    // Promise the full chunk, deliver half, then drop.
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-65535/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&p[0..32768]);
                    let _ = stream.flush();
                } else if range.contains("bytes=32768-65535") {
                    let slice = &p[32768..65536];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 32768-65535/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(slice);
                } else {
                    let slice = &p[65536..131072];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 65536-131071/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(slice);
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 1,
            chunk_size_bytes: 64 * 1024,
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-subrange-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("subrange.mp4");
    let fmt = make_test_format(format!("http://{addr}/v.mp4"), Some(total as u64));

    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    let saved = dl
        .download_format(&fmt, &dest, "video", Some(tx.clone()))
        .await?;
    drop(tx);
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, payload);

    let seen = ranges.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        seen.iter().any(|r| r.contains("bytes=32768-65535")),
        "retry must resume remaining sub-range, saw: {seen:?}"
    );

    let mut last = 0u64;
    while let Ok(progress) = rx.try_recv() {
        if progress.phase == crate::progress::DownloadPhase::Downloading {
            assert!(
                progress.downloaded_bytes >= last,
                "progress went backwards: {last} -> {}",
                progress.downloaded_bytes
            );
            last = progress.downloaded_bytes;
        }
    }
    assert_eq!(last, total as u64);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn url_refreshes_on_403_mid_download_and_resumes_part(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut payload = vec![0x55u8; 131072];
    payload[0..12].copy_from_slice(&[
        0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm',
    ]);
    let total = payload.len();

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let p_clone = payload.clone();
    let requests: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests_log = Arc::clone(&requests);

    std::thread::spawn(move || {
        // Serve chunk 0 on /expired, reject chunk 1 on /expired with HTTP 403,
        // then serve remaining bytes on a different path /fresh (simulating a
        // refreshed signed URL on a rotated CDN host/path).
        for _ in 0..6 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("").to_string();
                let range_line = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if let Ok(mut log) = requests_log.lock() {
                    log.push(format!("{first_line} | {range_line}"));
                }
                let is_fresh = first_line.starts_with("GET /fresh");

                if !is_fresh && range_line.contains("bytes=65536-131071") {
                    let resp =
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    continue;
                }

                let (s, e) = if range_line.contains("bytes=65536-131071") {
                    (65536usize, 131071usize)
                } else {
                    (0usize, 65535usize)
                };
                let slice = &p_clone[s..=e];
                let resp = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{e}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(slice);
            }
        }
    });

    struct MockRefresher {
        fresh_url: String,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl crate::UrlRefresher for MockRefresher {
        async fn refresh(&self, _format_id: &str) -> PluginResult<crate::RefreshedStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(crate::RefreshedStream {
                url: self.fresh_url.clone(),
                headers: BTreeMap::new(),
                send_cookies: false,
            })
        }
    }

    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresher: Arc<dyn crate::UrlRefresher> = Arc::new(MockRefresher {
        fresh_url: format!("http://{addr}/fresh"),
        calls: Arc::clone(&refresh_calls),
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 1,
            chunk_size_bytes: 64 * 1024,
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-refresh403-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("refreshed.mp4");
    let mut fmt = make_test_format(format!("http://{addr}/expired"), Some(total as u64));
    fmt.resume_key = Some("yt:dQw4w9WgXcQ:itag=18:drc=false:track=-:mime=video/mp4".to_string());

    let saved = dl
        .download_format_with_refresher(&fmt, &dest, "video", Some(&refresher), None)
        .await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, payload);
    assert_eq!(
        refresh_calls.load(Ordering::SeqCst),
        1,
        "URL refresher should be invoked once on mid-download 403"
    );
    let log = requests.lock().map_err(|_| "request log poisoned")?.clone();
    let fresh_requests: Vec<&String> = log
        .iter()
        .filter(|line| line.starts_with("GET /fresh"))
        .collect();
    assert!(
        !fresh_requests.is_empty(),
        "refreshed URL must be used for remaining chunks; requests: {log:?}"
    );
    assert!(
        fresh_requests
            .iter()
            .all(|line| !line.contains("bytes=0-65535")),
        "completed chunk 0 must not be re-requested after URL refresh; requests: {log:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn resumes_across_rotated_url_when_resume_key_matches(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(128 * 1024);
    let total = payload.len();

    // First CDN host: serves chunk 0, then rejects chunk 1 with HTTP 403 (expired URL).
    let listener1 = TcpListener::bind("127.0.0.1:0")?;
    let addr1 = listener1.local_addr()?;
    let p1 = payload.clone();
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener1.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if req.contains("bytes=0-65535") {
                    let slice = &p1[0..65536];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-65535/{total}\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(slice);
                } else {
                    let resp =
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        }
    });

    // Second CDN host/path: records every Range header and serves only that range.
    let listener2 = TcpListener::bind("127.0.0.1:0")?;
    let addr2 = listener2.local_addr()?;
    let p2 = payload.clone();
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener2.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let range = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if let Ok(mut log) = seen_clone.lock() {
                    log.push(range.clone());
                }
                let (s, e) = if range.contains("bytes=65536-131071") {
                    (65536usize, 131071usize)
                } else {
                    (0usize, 65535usize)
                };
                let slice = &p2[s..=e];
                let resp = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{e}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(slice);
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 1,
            chunk_size_bytes: 64 * 1024,
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-rotate-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("rotated.mp4");
    let resume_key = Some("yt:dQw4w9WgXcQ:itag=18:drc=false:track=-:mime=video/mp4".to_string());

    let mut first = make_test_format(
        format!("http://{addr1}/videoplayback?expire=1"),
        Some(total as u64),
    );
    first.resume_key = resume_key.clone();
    let err = dl.download_format(&first, &dest, "video", None).await;
    assert!(err.is_err(), "first host expires chunk 1");
    let meta_path = make_meta_path(&make_part_path(&dest));
    let meta = PartMeta::load(&meta_path)
        .await
        .ok_or("meta must be preserved after 403")?;
    assert_eq!(meta.resume_key, resume_key);
    assert_eq!(meta.completed, vec![true, false]);

    let mut second = make_test_format(
        format!("http://{addr2}/rotated/videoplayback?expire=2"),
        Some(total as u64),
    );
    second.resume_key = resume_key;
    let saved = dl.download_format(&second, &dest, "video", None).await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, payload);

    let ranges = seen.lock().map_err(|_| "range log poisoned")?.clone();
    assert!(
        !ranges.is_empty(),
        "rotated URL must receive the remaining chunk"
    );
    assert!(
        ranges.iter().all(|r| !r.contains("bytes=0-")),
        "already-completed chunk must not be re-fetched after URL rotation; ranges={ranges:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn single_stream_retries_from_byte_offset_after_mid_body_reset(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = fake_mp4_payload(64 * 1024);
    let total = payload.len();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let p = payload.clone();
    let ranges: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let ranges_clone = Arc::clone(&ranges);
    thread::spawn(move || {
        for _ in 0..6 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("").to_string();
                if first_line.starts_with("HEAD ") {
                    // No Accept-Ranges -> caller falls back to single-stream download.
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    continue;
                }
                let range = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .map(|l| {
                        l.split_once(':')
                            .map(|(_, v)| v.trim().to_string())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
                if let Ok(mut log) = ranges_clone.lock() {
                    log.push(range.clone());
                }
                if range.is_empty() {
                    // First attempt: advertise the full body, send only half, then close
                    // mid-body so the client sees a truncated stream.
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&p[..32 * 1024]);
                    let _ = stream.flush();
                    continue;
                }
                let start: usize = range
                    .strip_prefix("bytes=")
                    .and_then(|rest| rest.trim().trim_end_matches('-').parse().ok())
                    .unwrap_or(0);
                let slice = &p[start..];
                let resp = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    total - 1,
                    slice.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(slice);
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-single-retry-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let dest = dir.join("single-retry.mp4");
    // content_length = None forces the lazy range probe; the HEAD response lacks
    // Accept-Ranges, so the downloader takes the single-stream path.
    let fmt = make_test_format(format!("http://{addr}/progressive.mp4"), None);
    let saved = dl.download_format(&fmt, &dest, "progressive", None).await?;
    assert_eq!(saved, dest);
    assert_eq!(fs::read(&dest).await?, payload);

    let seen = ranges.lock().map_err(|_| "range log poisoned")?.clone();
    assert_eq!(
        seen.len(),
        2,
        "expected initial request + one resume retry; ranges={seen:?}"
    );
    assert!(
        seen[0].is_empty(),
        "initial request must not carry a Range header; ranges={seen:?}"
    );
    let retry_offset: usize = seen[1]
        .strip_prefix("bytes=")
        .and_then(|rest| rest.trim().trim_end_matches('-').parse().ok())
        .unwrap_or(0);
    assert!(
        retry_offset > 0,
        "retry must resume from the persisted byte offset, not restart at zero; ranges={seen:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn dynamic_chunk_sizing_scales_cleanly_across_file_sizes() {
    use super::range::choose_dynamic_chunk_size;

    let default_base = 1024 * 1024;
    assert_eq!(
        choose_dynamic_chunk_size(2 * 1024 * 1024, default_base),
        256 * 1024
    );
    assert_eq!(
        choose_dynamic_chunk_size(20 * 1024 * 1024, default_base),
        1024 * 1024
    );
    assert_eq!(
        choose_dynamic_chunk_size(128 * 1024 * 1024, default_base),
        2 * 1024 * 1024
    );
    assert_eq!(
        choose_dynamic_chunk_size(512 * 1024 * 1024, default_base),
        4 * 1024 * 1024
    );
    // Custom caller-specified chunk size is preserved.
    assert_eq!(
        choose_dynamic_chunk_size(512 * 1024 * 1024, 64 * 1024),
        64 * 1024
    );
}

#[test]
fn json3_to_vtt_parses_events_and_vtt_to_srt_deduplicates_rolling_lines() {
    let raw_json3 = r#"{
        "events": [
            {"tStartMs": 1000, "dDurationMs": 2000, "segs": [{"utf8": "Hello &amp; welcome"}]},
            {"tStartMs": 3000, "dDurationMs": 1500, "segs": [{"utf8": "Second line"}]}
        ]
    }"#;
    let vtt = super::subtitles::json3_to_vtt(raw_json3).unwrap_or_default();
    assert!(vtt.starts_with("WEBVTT"));
    assert!(vtt.contains("00:00:01.000 --> 00:00:03.000"));
    assert!(vtt.contains("Hello & welcome"));

    let rolling_vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nLine one &amp; intro\n\n00:00:02.000 --> 00:00:03.000\nLine one &amp; intro\nLine two &#39;next&#39;\n";
    let srt = super::subtitles::vtt_to_srt(rolling_vtt);
    assert!(srt.contains("1\n00:00:01,000 --> 00:00:02,000\nLine one & intro\n"));
    assert!(srt.contains("2\n00:00:02,000 --> 00:00:03,000\nLine two 'next'\n"));
    assert_eq!(
        srt.matches("Line one & intro").count(),
        1,
        "rolling ASR duplicate line should be deduplicated"
    );
}

#[tokio::test]
async fn subtitle_falls_back_to_json3_when_vtt_returns_empty(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;

    std::thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if req.contains("fmt=json3") {
                    let body = r#"{"events":[{"tStartMs":500,"dDurationMs":1500,"segs":[{"utf8":"Fallback caption"}]}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-json3fb-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let tracks = vec![mh_types::SubtitleTrack {
        lang: "ar".to_string(),
        name: "Arabic".to_string(),
        url: format!("http://{addr}/timedtext?lang=ar&fmt=srv3"),
        is_auto: false,
        ext: "vtt".to_string(),
        send_cookies: false,
    }];

    let res = dl
        .download_subtitles_with_warnings(
            &tracks,
            &dir,
            "clip",
            true,
            false,
            &["ar".to_string()],
            "srt",
        )
        .await?;
    assert_eq!(res.saved.len(), 1);
    let content = fs::read_to_string(&res.saved[0]).await?;
    assert!(content.contains("Fallback caption"), "content: {content}");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn subtitle_requests_respect_track_cookie_policy() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let seen_cookies: Arc<std::sync::Mutex<Vec<bool>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_cookies);
    thread::spawn(move || {
        for _ in 0..2 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let has_cookie = req
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("cookie:"));
                if let Ok(mut log) = seen_clone.lock() {
                    log.push(has_cookie);
                }
                let body = "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nhello\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/vtt; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });

    let cookies = CookieJar::from_netscape_str("127.0.0.1\tFALSE\t/\tFALSE\t0\tSID\tsecret\n");
    let net = NetClient::new(NetConfig {
        cookies,
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-subcookie-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let tracks = vec![
        SubtitleTrack {
            lang: "en".to_string(),
            name: "English".to_string(),
            url: format!("http://{addr}/en.vtt"),
            is_auto: false,
            ext: "vtt".to_string(),
            send_cookies: false,
        },
        SubtitleTrack {
            lang: "ar".to_string(),
            name: "Arabic".to_string(),
            url: format!("http://{addr}/ar.vtt"),
            is_auto: false,
            ext: "vtt".to_string(),
            send_cookies: true,
        },
    ];
    let res = dl
        .download_subtitles_with_warnings(
            &tracks,
            &dir,
            "clip",
            true,
            false,
            &["en".to_string(), "ar".to_string()],
            "vtt",
        )
        .await?;
    assert_eq!(res.saved.len(), 2, "warnings: {:?}", res.warnings);
    let seen = seen_cookies
        .lock()
        .map_err(|_| "cookie log poisoned")?
        .clone();
    assert_eq!(
        seen,
        vec![false, true],
        "cookie-free subtitle track must not send cookies, cookie-capable track must"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn subtitle_body_size_cap_rejects_oversized_response(
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\n".to_string() + &"A".repeat(4096);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/vtt\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let net = NetClient::new(NetConfig {
        max_response_bytes: 1024,
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-subcap-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;
    let tracks = vec![SubtitleTrack {
        lang: "en".to_string(),
        name: "English".to_string(),
        url: format!("http://{addr}/big.vtt"),
        is_auto: false,
        ext: "vtt".to_string(),
        send_cookies: false,
    }];
    let res = dl
        .download_subtitles_with_warnings(&tracks, &dir, "clip", true, false, &[], "vtt")
        .await?;
    assert!(res.saved.is_empty(), "oversized subtitle must not be saved");
    assert!(
        res.warnings
            .iter()
            .any(|w| w.contains("too large") || w.contains("body read failed")),
        "expected size-cap warning, got: {:?}",
        res.warnings
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn rejects_link_local_and_metadata_initial_urls_on_all_stream_paths(
) -> Result<(), Box<dyn std::error::Error>> {
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = std::env::temp_dir().join(format!("mh-dl-ssrf-{}", std::process::id()));
    fs::create_dir_all(&dir).await?;

    // Concurrent-range path (known content length).
    let range_fmt = make_test_format(
        "http://169.254.169.254/latest/meta-data/".to_string(),
        Some(1024),
    );
    let res = dl
        .download_format(&range_fmt, &dir.join("range.mp4"), "video", None)
        .await;
    assert!(
        matches!(res, Err(PluginError::InvalidUrl(_))),
        "range path must reject link-local metadata URL, got: {res:?}"
    );

    // Single-stream path (no content length -> HEAD probe fails validation, then GET).
    let single_fmt = make_test_format(
        "http://metadata.google.internal/computeMetadata/v1/".to_string(),
        None,
    );
    let res = dl
        .download_format(&single_fmt, &dir.join("single.mp4"), "video", None)
        .await;
    assert!(
        matches!(res, Err(PluginError::InvalidUrl(_))),
        "single-stream path must reject metadata host, got: {res:?}"
    );

    // HLS playlist path.
    let mut hls_fmt = make_test_format("http://169.254.169.254/master.m3u8".to_string(), None);
    hls_fmt.is_hls = true;
    hls_fmt.container = "m3u8".to_string();
    let res = dl
        .download_format(&hls_fmt, &dir.join("hls.ts"), "hls", None)
        .await;
    assert!(
        matches!(res, Err(PluginError::InvalidUrl(_))),
        "HLS path must reject link-local metadata URL, got: {res:?}"
    );

    // Subtitle path (surfaced as a per-track warning, nothing saved).
    let tracks = vec![SubtitleTrack {
        lang: "en".to_string(),
        name: "English".to_string(),
        url: "http://169.254.169.254/sub.vtt".to_string(),
        is_auto: false,
        ext: "vtt".to_string(),
        send_cookies: false,
    }];
    let sub = dl
        .download_subtitles_with_warnings(&tracks, &dir, "clip", true, false, &[], "vtt")
        .await?;
    assert!(sub.saved.is_empty(), "subtitle SSRF must not be fetched");
    assert!(
        sub.warnings.iter().any(|w| w.contains("blocked")),
        "expected SSRF-block warning, got: {:?}",
        sub.warnings
    );

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn cleans_up_temp_video_and_audio_streams_when_mux_fails() -> PluginResult<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?;
    let addr = listener
        .local_addr()
        .map_err(|e| PluginError::Other(e.to_string()))?;

    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let body = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isommp41";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(body).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let tmp_dir = std::env::temp_dir().join(format!(
        "mh-dl-mux-cleanup-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    tokio::fs::create_dir_all(&tmp_dir)
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?;

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let opts = DownloadOptions {
        ffmpeg_bin: "/nonexistent/ffmpeg-binary-for-test".to_string(),
        ..DownloadOptions::default()
    };
    let dl = Downloader::new(net, opts);

    let mut video = make_test_format(format!("http://{addr}/133.mp4"), None);
    video.format_id = "133".to_string();
    video.has_audio = false;
    video.audio_codec = None;

    let mut audio = make_test_format(format!("http://{addr}/140.m4a"), None);
    audio.format_id = "140".to_string();
    audio.container = "m4a".to_string();
    audio.has_video = false;
    audio.video_codec = None;

    let selected = mh_core::SelectedStream::VideoAndAudio {
        video: Box::new(video),
        audio: Box::new(audio),
    };
    let extras = crate::mux::MuxExtras {
        merge_format: crate::mux::MergeFormat::Mkv,
        ..crate::mux::MuxExtras::default()
    };
    let res = dl
        .download_selected_with_refresher(&selected, &tmp_dir, "clip", &extras, None, None, None)
        .await;
    assert!(res.is_err(), "mux with nonexistent ffmpeg must fail");
    assert!(
        !tmp_dir.join("clip.video.mp4").exists(),
        "temp video stream must be cleaned up on mux failure"
    );
    assert!(
        !tmp_dir.join("clip.audio.m4a").exists(),
        "temp audio stream must be cleaned up on mux failure"
    );
    assert!(
        !tmp_dir.join("clip.mkv").exists(),
        "partial final mux output must not remain on failure"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    Ok(())
}
