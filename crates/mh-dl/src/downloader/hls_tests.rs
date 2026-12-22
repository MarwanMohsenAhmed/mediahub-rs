//! Local loopback tests for encrypted HLS (AES-128) and failure paths.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::DownloadOptions;
use mh_net::{NetClient, NetConfig};
use mh_types::FormatProvenance;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mh-hls-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn hls_format(url: String, container: &str) -> MediaFormat {
    MediaFormat {
        format_id: "hls".to_string(),
        url,
        container: container.to_string(),
        mime_type: Some("application/x-mpegURL".to_string()),
        video_codec: None,
        audio_codec: None,
        width: None,
        height: None,
        fps: None,
        bitrate_bps: None,
        audio_sample_rate: None,
        audio_channels: None,
        content_length: None,
        dynamic_range: None,
        quality_label: None,
        has_video: true,
        has_audio: true,
        is_hls: true,
        language: None,
        audio_track_id: None,
        is_default_audio: false,
        is_drc: false,
        send_cookies: false,
        resume_key: None,
        headers: BTreeMap::new(),
        provenance: FormatProvenance {
            client_name: "test".to_string(),
            client_version: "1".to_string(),
            extracted_at_unix: 0,
            direct_url: true,
            note: None,
        },
    }
}

fn spawn_routes(routes: HashMap<String, Vec<u8>>, max_requests: usize) -> SocketAddr {
    spawn_routes_tracked(routes, max_requests).0
}

fn spawn_routes_tracked(
    routes: HashMap<String, Vec<u8>>,
    max_requests: usize,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HLS server");
    let addr = listener.local_addr().expect("local_addr");
    let routes = Arc::new(routes);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    std::thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            let raw_path = first.split_whitespace().nth(1).unwrap_or("/");
            let path = raw_path.split('?').next().unwrap_or("/").to_string();
            if let Ok(mut log) = seen_clone.lock() {
                log.push(path.clone());
            }
            let (status, body) = match routes.get(&path) {
                Some(body) => ("200 OK", body.clone()),
                None => ("404 Not Found", Vec::new()),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (addr, seen)
}

fn fmp4_init() -> Vec<u8> {
    b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec()
}

async fn make_downloader() -> Result<Downloader, Box<dyn std::error::Error>> {
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    Ok(Downloader::new(
        net,
        DownloadOptions {
            concurrency: 2,
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    ))
}

#[tokio::test]
async fn records_live_playlist_until_endlist_without_duplicate_segments(
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind live mock");
    let addr = listener.local_addr().expect("local_addr");
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let playlist_polls = Arc::new(std::sync::Mutex::new(0usize));
    let seen_clone = Arc::clone(&seen);
    let polls_clone = Arc::clone(&playlist_polls);

    let seg_bytes = |id: u8| vec![0x47u8, 0x11, 0x22, id];
    std::thread::spawn(move || {
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            let path = first
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .split('?')
                .next()
                .unwrap_or("/")
                .to_string();
            if let Ok(mut log) = seen_clone.lock() {
                log.push(path.clone());
            }
            let body: Vec<u8> = match path.as_str() {
                "/live.m3u8" => {
                    let poll = {
                        let mut polls = polls_clone.lock().unwrap();
                        let current = *polls;
                        *polls += 1;
                        current
                    };
                    let playlist = match poll {
                        0 => "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:5\n#EXT-X-MEDIA-SEQUENCE:10\n#EXTINF:5.0,\n/seg10.ts\n#EXTINF:5.0,\n/seg11.ts\n",
                        1 => "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:5\n#EXT-X-MEDIA-SEQUENCE:10\n#EXTINF:5.0,\n/seg10.ts\n#EXTINF:5.0,\n/seg11.ts\n#EXTINF:5.0,\n/seg12.ts\n",
                        _ => "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:5\n#EXT-X-MEDIA-SEQUENCE:10\n#EXTINF:5.0,\n/seg10.ts\n#EXTINF:5.0,\n/seg11.ts\n#EXTINF:5.0,\n/seg12.ts\n#EXTINF:5.0,\n/seg13.ts\n#EXT-X-ENDLIST\n",
                    };
                    playlist.as_bytes().to_vec()
                }
                "/seg10.ts" => seg_bytes(10),
                "/seg11.ts" => seg_bytes(11),
                "/seg12.ts" => seg_bytes(12),
                "/seg13.ts" => seg_bytes(13),
                _ => Vec::new(),
            };
            let status = if path.starts_with("/seg") || path == "/live.m3u8" {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });

    let dir = temp_dir("live");
    let dest = dir.join("live.ts");
    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let downloader = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 2,
            subtitle_sleep_ms: 0,
            live_poll_interval_ms: Some(10),
            ..DownloadOptions::default()
        },
    );
    let fmt = hls_format(format!("http://{addr}/live.m3u8"), "ts");
    let out = downloader
        .download_hls_format(&fmt, &dest, "live", None, None)
        .await?;
    assert_eq!(out, dest);

    let written = std::fs::read(&dest)?;
    let mut expected = Vec::new();
    for id in [10u8, 11, 12, 13] {
        expected.extend_from_slice(&[0x47, 0x11, 0x22, id]);
    }
    assert_eq!(written, expected, "segments must be recorded in order");

    let log = seen.lock().unwrap().clone();
    let playlist_hits = log.iter().filter(|p| p.as_str() == "/live.m3u8").count();
    assert_eq!(
        playlist_hits, 3,
        "expected three playlist polls, got {log:?}"
    );
    for seg in ["/seg10.ts", "/seg11.ts", "/seg12.ts", "/seg13.ts"] {
        let hits = log.iter().filter(|p| p.as_str() == seg).count();
        assert_eq!(
            hits, 1,
            "segment {seg} should be fetched exactly once: {log:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn decrypts_aes128_fmp4_with_media_sequence_iv() -> Result<(), Box<dyn std::error::Error>> {
    use hls_crypto::encrypt_aes128_cbc;

    let key = [0x11u8; 16];
    let init = fmp4_init();
    let seg0_plain = b"SEGMENT-ZERO-PLAINTEXT-DATA".to_vec();
    let seg1_plain = b"SEGMENT-ONE-PLAINTEXT-MORE-DATA".to_vec();
    let iv0 = hls_crypto::media_sequence_iv(7);
    let iv1 = hls_crypto::media_sequence_iv(8);
    let seg0 = encrypt_aes128_cbc(&seg0_plain, &key, &iv0);
    let seg1 = encrypt_aes128_cbc(&seg1_plain, &key, &iv1);

    let playlist = "#EXTM3U\n\
#EXT-X-VERSION:7\n\
#EXT-X-TARGETDURATION:5\n\
#EXT-X-MEDIA-SEQUENCE:7\n\
#EXT-X-MAP:URI=\"/init.mp4\"\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\"\n\
#EXTINF:5.0,\n\
/seg0.m4s\n\
#EXTINF:5.0,\n\
/seg1.m4s\n\
#EXT-X-ENDLIST\n";
    let mut routes = HashMap::new();
    routes.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    routes.insert("/key.bin".to_string(), key.to_vec());
    routes.insert("/init.mp4".to_string(), init.clone());
    routes.insert("/seg0.m4s".to_string(), seg0);
    routes.insert("/seg1.m4s".to_string(), seg1);
    let addr = spawn_routes(routes, 8);

    let dl = make_downloader().await?;
    let dir = temp_dir("seq-iv");
    let dest = dir.join("out.mp4");
    let fmt = hls_format(format!("http://{addr}/index.m3u8"), "mp4");
    let saved = dl.download_format(&fmt, &dest, "hls", None).await?;
    let bytes = fs::read(&saved).await?;
    let mut expected = init;
    expected.extend_from_slice(&seg0_plain);
    expected.extend_from_slice(&seg1_plain);
    assert_eq!(bytes, expected);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn decrypts_aes128_with_explicit_iv() -> Result<(), Box<dyn std::error::Error>> {
    use hls_crypto::encrypt_aes128_cbc;

    let key = [0x22u8; 16];
    let iv = [
        0x00u8, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ];
    let mut plain = fmp4_init();
    plain.extend_from_slice(b"EXXPLICIT-IV-PAYLOAD");
    let encrypted = encrypt_aes128_cbc(&plain, &key, &iv);
    let playlist = "#EXTM3U\n\
#EXT-X-TARGETDURATION:5\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\",IV=0x000102030405060708090a0b0c0d0e0f\n\
#EXTINF:5.0,\n\
/seg.m4s\n\
#EXT-X-ENDLIST\n";
    let mut routes = HashMap::new();
    routes.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    routes.insert("/key.bin".to_string(), key.to_vec());
    routes.insert("/seg.m4s".to_string(), encrypted);
    let addr = spawn_routes(routes, 6);

    let dl = make_downloader().await?;
    let dir = temp_dir("explicit-iv");
    let dest = dir.join("out.ts");
    let fmt = hls_format(format!("http://{addr}/index.m3u8"), "ts");
    let saved = dl.download_format(&fmt, &dest, "hls", None).await?;
    assert_eq!(fs::read(&saved).await?, plain);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn rejects_sample_aes_with_typed_unavailable() -> Result<(), Box<dyn std::error::Error>> {
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"/key.bin\"\n\
#EXTINF:5.0,\n/seg.ts\n#EXT-X-ENDLIST\n";
    let mut routes = HashMap::new();
    routes.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    let addr = spawn_routes(routes, 3);

    let dl = make_downloader().await?;
    let dir = temp_dir("sample-aes");
    let dest = dir.join("out.ts");
    let fmt = hls_format(format!("http://{addr}/index.m3u8"), "ts");
    let err = dl
        .download_format(&fmt, &dest, "hls", None)
        .await
        .expect_err("SAMPLE-AES must be rejected");
    match err {
        PluginError::Unavailable { reason } => {
            assert!(reason.contains("SAMPLE-AES"), "reason: {reason}");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn resumes_hls_fragments_across_runs() -> Result<(), Box<dyn std::error::Error>> {
    let init = fmp4_init();
    let seg0 = b"SEG0-PLAINTEXT".to_vec();
    let seg1 = b"SEG1-PLAINTEXT".to_vec();
    let seg2 = b"SEG2-PLAINTEXT".to_vec();
    let playlist = "#EXTM3U\n\
#EXT-X-VERSION:7\n\
#EXT-X-TARGETDURATION:5\n\
#EXT-X-MAP:URI=\"/init.mp4\"\n\
#EXTINF:5.0,\n/seg0.m4s\n\
#EXTINF:5.0,\n/seg1.m4s\n\
#EXTINF:5.0,\n/seg2.m4s\n\
#EXT-X-ENDLIST\n";
    // First run: last fragment missing (404, non-retryable). Earlier fragments complete
    // sequentially (concurrency=1) and must be persisted for resume.
    let mut routes1 = HashMap::new();
    routes1.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    routes1.insert("/init.mp4".to_string(), init.clone());
    routes1.insert("/seg0.m4s".to_string(), seg0.clone());
    routes1.insert("/seg1.m4s".to_string(), seg1.clone());
    let addr1 = spawn_routes(routes1, 8);

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let dl = Downloader::new(
        net,
        DownloadOptions {
            concurrency: 1,
            subtitle_sleep_ms: 0,
            ..DownloadOptions::default()
        },
    );
    let dir = temp_dir("resume");
    let dest = dir.join("out.mp4");
    let fmt1 = hls_format(format!("http://{addr1}/index.m3u8"), "mp4");
    let err = dl.download_format(&fmt1, &dest, "hls", None).await;
    assert!(err.is_err(), "first run must fail on missing last fragment");
    assert!(!dest.exists());

    // Second run: all fragments available; completed ones must not be fetched again.
    let mut routes2 = HashMap::new();
    routes2.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    routes2.insert("/init.mp4".to_string(), init.clone());
    routes2.insert("/seg0.m4s".to_string(), seg0.clone());
    routes2.insert("/seg1.m4s".to_string(), seg1.clone());
    routes2.insert("/seg2.m4s".to_string(), seg2.clone());
    let (addr2, requests) = spawn_routes_tracked(routes2, 8);
    let fmt2 = hls_format(format!("http://{addr2}/index.m3u8"), "mp4");
    let saved = dl.download_format(&fmt2, &dest, "hls", None).await?;
    let mut expected = init;
    expected.extend_from_slice(&seg0);
    expected.extend_from_slice(&seg1);
    expected.extend_from_slice(&seg2);
    assert_eq!(fs::read(&saved).await?, expected);
    let seen = requests.lock().expect("request log").clone();
    assert!(seen.iter().any(|p| p == "/index.m3u8"));
    assert!(seen.iter().any(|p| p == "/seg2.m4s"));
    assert!(
        !seen
            .iter()
            .any(|p| p == "/init.mp4" || p == "/seg0.m4s" || p == "/seg1.m4s"),
        "completed fragments must be reused, requests: {seen:?}"
    );
    let staging = dir.join("out.mp4.part.hls_frags");
    assert!(
        !staging.exists(),
        "staging dir should be removed after success"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn fingerprint_mismatch_restarts_hls_fragment_staging(
) -> Result<(), Box<dyn std::error::Error>> {
    let init = fmp4_init();
    let seg0 = b"SEG0-NEW-DATA".to_vec();
    let playlist = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:5\n\
#EXT-X-MAP:URI=\"/init.mp4\"\n#EXTINF:5.0,\n/seg0.m4s\n#EXT-X-ENDLIST\n";
    let mut routes = HashMap::new();
    routes.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    routes.insert("/init.mp4".to_string(), init.clone());
    routes.insert("/seg0.m4s".to_string(), seg0.clone());
    let (addr, requests) = spawn_routes_tracked(routes, 6);

    let dir = temp_dir("stale-meta");
    let staging = dir.join("out.mp4.part.hls_frags");
    std::fs::create_dir_all(&staging).expect("staging dir");
    std::fs::write(
        staging.join("meta.json"),
        r#"{"fingerprint":"deadbeef:999","total":1,"completed":[0]}"#,
    )
    .expect("stale meta");
    std::fs::write(staging.join("frag_0.bin"), b"STALE-DATA").expect("stale frag");

    let dl = make_downloader().await?;
    let dest = dir.join("out.mp4");
    let fmt = hls_format(format!("http://{addr}/index.m3u8"), "mp4");
    let saved = dl.download_format(&fmt, &dest, "hls", None).await?;
    let mut expected = init;
    expected.extend_from_slice(&seg0);
    assert_eq!(fs::read(&saved).await?, expected);
    let seen = requests.lock().expect("request log").clone();
    assert!(
        seen.iter().any(|p| p == "/init.mp4") && seen.iter().any(|p| p == "/seg0.m4s"),
        "stale staging must be discarded and fragments re-fetched: {seen:?}"
    );
    assert!(!staging.exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn rejects_link_local_key_uri_via_ssrf_policy() -> Result<(), Box<dyn std::error::Error>> {
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"http://169.254.169.254/key.bin\"\n\
#EXTINF:5.0,\n/seg.ts\n#EXT-X-ENDLIST\n";
    let mut routes = HashMap::new();
    routes.insert("/index.m3u8".to_string(), playlist.as_bytes().to_vec());
    let addr = spawn_routes(routes, 3);

    let dl = make_downloader().await?;
    let dir = temp_dir("ssrf-key");
    let dest = dir.join("out.ts");
    let fmt = hls_format(format!("http://{addr}/index.m3u8"), "ts");
    let err = dl
        .download_format(&fmt, &dest, "hls", None)
        .await
        .expect_err("link-local key URI must be rejected");
    assert!(
        matches!(err, PluginError::InvalidUrl(_)),
        "expected InvalidUrl for link-local key URI, got: {err:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn vod_hls_rejects_200_when_byterange_requested() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut payload = vec![0x11u8; 376];
    payload[0] = 0x47;
    payload[188] = 0x47;
    let payload = std::sync::Arc::new(payload);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let data = std::sync::Arc::clone(&payload);
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut b = [0u8; 2048];
            let n = s.read(&mut b).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&b[..n]);
            let path = req
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .nth(1)
                .unwrap_or("/");
            if path == "/vod.m3u8" {
                let body = "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n#EXT-X-BYTERANGE:188@0\nmedia.ts\n#EXTINF:2.0,\n#EXT-X-BYTERANGE:188@188\nmedia.ts\n#EXT-X-ENDLIST\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            } else {
                // Intentionally ignore Range and return 200 OK with the full file.
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&data).await;
            }
        }
    });

    let dl = make_downloader().await?;
    let dir = temp_dir("vod-200-range");
    let dest = dir.join("out.ts");
    let fmt = hls_format(format!("http://{addr}/vod.m3u8"), "ts");
    let err = dl
        .download_format(&fmt, &dest, "hls", None)
        .await
        .expect_err("200 OK on Range request must be rejected");
    assert!(
        matches!(err, PluginError::CorruptDownload { .. }),
        "expected CorruptDownload, got: {err:?}"
    );
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn live_hls_honors_byterange_and_map_byterange() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut seg1 = vec![0x11u8; 188];
    seg1[0] = 0x47;
    let mut seg2 = vec![0x22u8; 188];
    seg2[0] = 0x47;
    let mut combined = Vec::new();
    combined.extend_from_slice(&seg1);
    combined.extend_from_slice(&seg2);
    let combined = std::sync::Arc::new(combined);
    let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_ranges = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let data = std::sync::Arc::clone(&combined);
    let polls_c = std::sync::Arc::clone(&polls);
    let seen_c = std::sync::Arc::clone(&seen_ranges);
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut b = [0u8; 2048];
            let n = s.read(&mut b).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&b[..n]);
            let path = req
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .nth(1)
                .unwrap_or("/");
            let range_hdr = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_string());
            if path == "/live.m3u8" {
                let p = polls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = if p == 0 {
                    "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\n#EXT-X-BYTERANGE:188@0\nmedia.ts\n"
                } else {
                    "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\n#EXT-X-BYTERANGE:188@0\nmedia.ts\n#EXTINF:1.0,\n#EXT-X-BYTERANGE:188@188\nmedia.ts\n#EXT-X-ENDLIST\n"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            } else if path == "/media.ts" {
                seen_c.lock().expect("lock").push(range_hdr.clone());
                if let Some(rh) = range_hdr {
                    let spec = rh.trim_start_matches("bytes=");
                    let (st, en) = spec.split_once('-').expect("range pair");
                    let start: usize = st.parse().expect("start");
                    let end: usize = en.parse().expect("end");
                    let slice = &data[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(slice).await;
                }
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let opts = DownloadOptions {
        live_poll_interval_ms: Some(50),
        live_max_duration_secs: Some(5),
        ..DownloadOptions::default()
    };
    let dl = Downloader::new(net, opts);
    let dir = temp_dir("live-byterange");
    let dest = dir.join("live.ts");
    let fmt = hls_format(format!("http://{addr}/live.m3u8"), "ts");
    let saved = dl.download_format(&fmt, &dest, "live", None).await?;
    assert_eq!(fs::read(&saved).await?, *combined);
    let ranges = seen_ranges.lock().expect("lock").clone();
    assert_eq!(
        ranges,
        vec![
            Some("bytes=0-187".to_string()),
            Some("bytes=188-375".to_string())
        ]
    );
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn live_hls_stall_timeout_finalizes_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut seg1 = vec![0x33u8; 188];
    seg1[0] = 0x47;
    let seg1 = std::sync::Arc::new(seg1);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let data = std::sync::Arc::clone(&seg1);
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut b = [0u8; 2048];
            let n = s.read(&mut b).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&b[..n]);
            let path = req
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .nth(1)
                .unwrap_or("/");
            if path == "/stall.m3u8" {
                let body = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\nseg1.ts\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            } else {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&data).await;
            }
        }
    });

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let opts = DownloadOptions {
        live_poll_interval_ms: Some(100),
        live_max_duration_secs: None,
        live_stall_timeout_secs: Some(1),
        ..DownloadOptions::default()
    };
    let dl = Downloader::new(net, opts);
    let dir = temp_dir("live-stall");
    let dest = dir.join("stall.ts");
    let fmt = hls_format(format!("http://{addr}/stall.m3u8"), "ts");
    let saved = dl.download_format(&fmt, &dest, "stall", None).await?;
    assert_eq!(fs::read(&saved).await?, *seg1);
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn live_hls_refreshes_url_on_403() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut seg1 = vec![0x44u8; 188];
    seg1[0] = 0x47;
    let mut seg2 = vec![0x55u8; 188];
    seg2[0] = 0x47;
    let s1 = std::sync::Arc::new(seg1.clone());
    let s2 = std::sync::Arc::new(seg2.clone());
    let polls_old = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut b = [0u8; 2048];
            let n = s.read(&mut b).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&b[..n]);
            let path = req
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .nth(1)
                .unwrap_or("/");
            if path == "/old.m3u8" {
                let p = polls_old.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if p == 0 {
                    let body = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\nseg1.ts\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                } else {
                    let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
            } else if path == "/fresh.m3u8" {
                let body = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\nseg1.ts\n#EXTINF:1.0,\nseg2.ts\n#EXT-X-ENDLIST\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            } else if path == "/seg1.ts" {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    s1.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&s1).await;
            } else if path == "/seg2.ts" {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    s2.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&s2).await;
            }
        }
    });

    struct StaticRefresher(String);
    #[async_trait::async_trait]
    impl UrlRefresher for StaticRefresher {
        async fn refresh(&self, _format_id: &str) -> PluginResult<crate::RefreshedStream> {
            Ok(crate::RefreshedStream {
                url: self.0.clone(),
                headers: BTreeMap::new(),
                send_cookies: false,
            })
        }
    }

    let net = NetClient::new(NetConfig {
        block_private_ips: false,
        ..NetConfig::default()
    })?;
    let opts = DownloadOptions {
        live_poll_interval_ms: Some(50),
        live_max_duration_secs: Some(5),
        ..DownloadOptions::default()
    };
    let dl = Downloader::new(net, opts);
    let dir = temp_dir("live-refresh");
    let dest = dir.join("refreshed.ts");
    let fmt = hls_format(format!("http://{addr}/old.m3u8"), "ts");
    let refresher: Arc<dyn UrlRefresher> =
        Arc::new(StaticRefresher(format!("http://{addr}/fresh.m3u8")));
    let saved = dl
        .download_format_with_refresher(&fmt, &dest, "live", Some(&refresher), None)
        .await?;
    let mut expected = seg1;
    expected.extend_from_slice(&seg2);
    assert_eq!(fs::read(&saved).await?, expected);
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
