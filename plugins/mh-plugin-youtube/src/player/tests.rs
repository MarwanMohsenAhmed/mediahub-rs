use super::formats::extract_itag_from_url;
use super::formats::parse_formats;
use super::*;
use crate::clients::{ANDROID_VR, VISIONOS};
use mh_types::{Chapter, HttpRequest};

#[test]
fn parses_various_youtube_urls() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        parse_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s")?,
        "dQw4w9WgXcQ"
    );
    assert_eq!(
        parse_video_id("https://youtu.be/dQw4w9WgXcQ")?,
        "dQw4w9WgXcQ"
    );
    assert_eq!(
        parse_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ")?,
        "dQw4w9WgXcQ"
    );
    assert_eq!(
        parse_video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ")?,
        "dQw4w9WgXcQ"
    );
    assert!(parse_video_id("https://www.youtube.com/watch?v=short").is_err());
    Ok(())
}

#[test]
fn classifies_sabr_and_decipher_errors() {
    let cipher_only = json!({
        "playabilityStatus": { "status": "OK" },
        "streamingData": {
            "adaptiveFormats": [
                { "itag": 137, "signatureCipher": "s=abc&url=https://example.com" }
            ]
        }
    });
    let err = parse_formats(&cipher_only, &ANDROID_VR, 1_700_000_000, "dQw4w9WgXcQ");
    assert!(matches!(err, Err(PluginError::DecipherRequired { .. })));

    let sabr_only = json!({
        "playabilityStatus": { "status": "OK" },
        "streamingData": {
            "serverAbrStreamingUrl": "https://rr1.googlevideo.com/videoplayback"
        }
    });
    let err2 = parse_formats(&sabr_only, &ANDROID_VR, 1_700_000_000, "dQw4w9WgXcQ");
    assert!(matches!(err2, Err(PluginError::SabrRequired { .. })));
}

#[test]
fn classifies_age_bot_and_unplayable_distinctly() {
    let age = json!({
        "playabilityStatus": {
            "status": "LOGIN_REQUIRED",
            "reason": "Sign in to confirm your age"
        }
    });
    assert!(matches!(
        classify_playability(&age, &WEB),
        Err(PluginError::AgeRestricted(_))
    ));

    let bot = json!({
        "playabilityStatus": {
            "status": "LOGIN_REQUIRED",
            "reason": "Sign in to confirm you\u{2019}re not a bot"
        }
    });
    assert!(matches!(
        classify_playability(&bot, &WEB),
        Err(PluginError::PoTokenRequired { .. })
    ));

    let kids_unplayable = json!({
        "playabilityStatus": {
            "status": "UNPLAYABLE",
            "reason": "This video is not available"
        }
    });
    let err = classify_playability(&kids_unplayable, &VISIONOS);
    assert!(matches!(err, Err(PluginError::Unavailable { .. })));
    if let Err(e) = err {
        assert!(e.should_try_next_client());
    }

    let missing = json!({
        "playabilityStatus": {
            "status": "ERROR",
            "reason": "Video unavailable"
        }
    });
    assert!(matches!(
        classify_playability(&missing, &VISIONOS),
        Err(PluginError::NotFound(_))
    ));
}

#[test]
fn error_precedence_ranks_age_over_po_token_over_auth() {
    let age = PluginError::AgeRestricted("Sign in to confirm your age".to_string());
    let bot = PluginError::PoTokenRequired {
        client: "VISIONOS".to_string(),
        detail: "Sign in to confirm you're not a bot".to_string(),
    };
    let auth = PluginError::AuthRequired("Sign in".to_string());

    let bot2 = PluginError::PoTokenRequired {
        client: "VISIONOS".to_string(),
        detail: "Sign in to confirm you're not a bot".to_string(),
    };
    let picked1 = pick_higher_precedence_error(Some(age), bot);
    assert!(matches!(picked1, PluginError::AgeRestricted(_)));

    let picked2 = pick_higher_precedence_error(Some(bot2), auth);
    assert!(matches!(picked2, PluginError::PoTokenRequired { .. }));
}

#[test]
fn extracts_manual_asr_and_synthesized_tlang_subtitles() {
    let payload = json!({
        "captions": {
            "playerCaptionsTracklistRenderer": {
                "captionTracks": [
                    {
                        "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en",
                        "name": { "simpleText": "English" },
                        "vssId": ".en",
                        "languageCode": "en",
                        "isTranslatable": true
                    },
                    {
                        "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en&kind=asr",
                        "name": { "runs": [{ "text": "English (auto-generated)" }] },
                        "vssId": "a.en",
                        "languageCode": "en",
                        "kind": "asr",
                        "isTranslatable": true
                    }
                ]
            }
        }
    });
    let subs = parse_subtitles(&payload);
    assert!(
        subs.len() > 150,
        "expected ~155+ tracks, got {}",
        subs.len()
    );
    assert_eq!(subs[0].lang, "en");
    assert!(!subs[0].is_auto);
    let ar_trans = subs.iter().find(|s| s.lang == "ar" && s.is_auto);
    assert!(ar_trans.is_some());
    if let Some(ar) = ar_trans {
        assert!(ar.url.contains("&tlang=ar"));
    }
}

#[test]
fn extracts_chapters_from_description_including_emoji_prefixes() {
    let desc = "Learn Python!\n⌨️ (0:00:00) Introduction\n⭐️ (0:01:45) Installing Python\n(0:05:10) Variables\n";
    let chapters = parse_chapters_from_description(desc, Some(600));
    assert_eq!(chapters.len(), 3);
    assert_eq!(chapters[0].title, "Introduction");
    assert_eq!(chapters[0].start_secs, 0);
    assert_eq!(chapters[0].end_secs, Some(105));
    assert_eq!(chapters[1].title, "Installing Python");
    assert_eq!(chapters[1].start_secs, 105);
    assert_eq!(chapters[2].title, "Variables");
    assert_eq!(chapters[2].start_secs, 310);
    assert_eq!(chapters[2].end_secs, Some(600));
}

#[test]
fn parses_next_macro_markers_chapters() {
    let next_payload = json!({
        "engagementPanels": [
            {
                "engagementPanelSectionListRenderer": {
                    "content": {
                        "macroMarkersListRenderer": {
                            "contents": [
                                {
                                    "macroMarkersListItemRenderer": {
                                        "title": { "simpleText": "Intro" },
                                        "timeDescription": { "simpleText": "0:00" },
                                        "onTap": { "watchEndpoint": { "startTimeSeconds": 0 } }
                                    }
                                },
                                {
                                    "macroMarkersListItemRenderer": {
                                        "title": { "simpleText": "Main Challenge" },
                                        "timeDescription": { "simpleText": "2:15" }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        ]
    });
    let chapters = parse_chapters_from_next(&next_payload, Some(300));
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[0].title, "Intro");
    assert_eq!(chapters[0].start_secs, 0);
    assert_eq!(chapters[0].end_secs, Some(135));
    assert_eq!(chapters[1].title, "Main Challenge");
    assert_eq!(chapters[1].start_secs, 135);
    assert_eq!(chapters[1].end_secs, Some(300));
}

#[test]
fn disambiguates_multi_audio_and_drc_format_ids() -> Result<(), Box<dyn std::error::Error>> {
    let payload = json!({
        "playabilityStatus": { "status": "OK" },
        "streamingData": {
            "adaptiveFormats": [
                {
                    "itag": 251,
                    "url": "https://cdn.example.com/en",
                    "mimeType": "audio/webm; codecs=\"opus\"",
                    "bitrate": 160000,
                    "audioTrack": { "id": "en.4", "audioIsDefault": true }
                },
                {
                    "itag": 251,
                    "url": "https://cdn.example.com/es",
                    "mimeType": "audio/webm; codecs=\"opus\"",
                    "bitrate": 160000,
                    "audioTrack": { "id": "es-US.4", "audioIsDefault": false }
                },
                {
                    "itag": 251,
                    "url": "https://cdn.example.com/en-drc",
                    "mimeType": "audio/webm; codecs=\"opus\"",
                    "bitrate": 160000,
                    "isDrc": true,
                    "audioTrack": { "id": "en.4", "audioIsDefault": true }
                }
            ]
        }
    });
    let (mut formats, _, _) = parse_formats(&payload, &VISIONOS, 1_700_000_000, "dQw4w9WgXcQ")?;
    disambiguate_format_ids(&mut formats);
    assert_eq!(formats.len(), 3);
    assert_eq!(formats[0].format_id, "251-0");
    assert_eq!(formats[0].language.as_deref(), Some("en"));
    assert!(formats[0].is_default_audio);
    assert!(!formats[0].send_cookies);
    assert_eq!(formats[1].format_id, "251-1");
    assert_eq!(formats[1].language.as_deref(), Some("es-US"));
    assert!(!formats[1].is_default_audio);
    assert_eq!(formats[2].format_id, "251-drc");
    assert!(formats[2].is_drc);
    Ok(())
}

#[test]
fn resume_keys_are_stable_across_url_rotation_and_unique_per_track(
) -> Result<(), Box<dyn std::error::Error>> {
    let make_payload = |base: &str| {
        json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "itag": 251,
                        "url": format!("{base}/videoplayback?expire=1&sig=aaa"),
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000,
                        "audioTrack": { "id": "en.4", "audioIsDefault": true }
                    },
                    {
                        "itag": 251,
                        "url": format!("{base}/videoplayback?expire=2&sig=bbb"),
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000,
                        "audioTrack": { "id": "es-US.4", "audioIsDefault": false }
                    },
                    {
                        "itag": 251,
                        "url": format!("{base}/videoplayback?expire=3&sig=ccc"),
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 160000,
                        "isDrc": true,
                        "audioTrack": { "id": "en.4", "audioIsDefault": true }
                    }
                ]
            }
        })
    };
    let (first, _, _) = parse_formats(
        &make_payload("https://rr1---sn-a.googlevideo.com"),
        &VISIONOS,
        1,
        "dQw4w9WgXcQ",
    )?;
    let (second, _, _) = parse_formats(
        &make_payload("https://rr2---sn-b.googlevideo.com"),
        &VISIONOS,
        2,
        "dQw4w9WgXcQ",
    )?;
    assert_eq!(first.len(), 3);
    assert_eq!(second.len(), 3);
    for (left, right) in first.iter().zip(second.iter()) {
        let (Some(lk), Some(rk)) = (left.resume_key.as_deref(), right.resume_key.as_deref()) else {
            return Err("resume key must be populated".into());
        };
        assert_eq!(
            lk, rk,
            "resume key must be independent of URL host/path/query"
        );
    }
    let unique: std::collections::HashSet<&str> = first
        .iter()
        .filter_map(|f| f.resume_key.as_deref())
        .collect();
    assert_eq!(
        unique.len(),
        3,
        "dub and DRC formats must receive distinct resume keys"
    );
    Ok(())
}

#[test]
fn extracts_itag_from_hls_urls() {
    assert_eq!(
        extract_itag_from_url(
            "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8"
        )
        .as_deref(),
        Some("270")
    );
    assert_eq!(
        extract_itag_from_url("https://example.com/stream.m3u8?itag=234").as_deref(),
        Some("234")
    );
}

#[test]
fn builds_player_payload_with_service_integrity_po_token() {
    let with_pot = build_player_payload("dQw4w9WgXcQ", &WEB, Some("vd_1"), Some("pot_xyz"));
    assert_eq!(
        walk_str(&with_pot, &["serviceIntegrityDimensions", "poToken"]),
        Some("pot_xyz")
    );
    let without_pot = build_player_payload("dQw4w9WgXcQ", &WEB, None, None);
    assert!(without_pot.get("serviceIntegrityDimensions").is_none());
}

#[test]
fn skips_self_tlang_when_expanding_manual_track() {
    let payload = json!({
        "captions": {
            "playerCaptionsTracklistRenderer": {
                "captionTracks": [
                    {
                        "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en",
                        "name": { "simpleText": "English" },
                        "languageCode": "en",
                        "isTranslatable": true
                    }
                ]
            }
        }
    });
    let subs = parse_subtitles(&payload);
    assert!(subs
        .iter()
        .any(|s| s.lang == "en" && !s.is_auto && !s.url.contains("tlang=")));
    assert!(!subs
        .iter()
        .any(|s| s.lang == "en" && s.is_auto && s.url.contains("tlang=en")));
    assert!(subs
        .iter()
        .any(|s| s.lang == "ar" && s.is_auto && s.url.contains("&tlang=ar")));
}

#[test]
fn apply_duration_to_chapters_patches_last_end_and_drops_oob() {
    let mut chapters = vec![
        Chapter {
            title: "Intro".to_string(),
            start_secs: 0,
            end_secs: Some(30),
        },
        Chapter {
            title: "Body".to_string(),
            start_secs: 30,
            end_secs: None,
        },
        Chapter {
            title: "OutOfBounds".to_string(),
            start_secs: 120,
            end_secs: None,
        },
    ];
    apply_duration_to_chapters(&mut chapters, Some(95));
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[1].end_secs, Some(95));
}

#[test]
fn player_client_matrix_excludes_stale_android_vr() {
    assert!(!PLAYER_CLIENT_MATRIX.iter().any(|c| c.name == "ANDROID_VR"));
    assert_eq!(PLAYER_CLIENT_MATRIX[0].name, "VISIONOS");
}

#[test]
fn parse_video_id_accepts_leading_dash_id() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(parse_video_id("-H0R6mmfA80")?, "-H0R6mmfA80");
    assert_eq!(
        parse_video_id("https://www.youtube.com/watch?v=-H0R6mmfA80")?,
        "-H0R6mmfA80"
    );
    Ok(())
}

#[test]
fn locale_config_sets_arabic_hl_optional_gl_and_accept_language(
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::clients::{LocaleConfig, VISIONOS};

    let ar_eg = LocaleConfig::new(Some("ar"), Some("eg"));
    assert_eq!(ar_eg.hl, "ar");
    assert_eq!(ar_eg.gl.as_deref(), Some("EG"));
    assert_eq!(ar_eg.accept_language_header(), "ar-EG,ar;q=0.9,en;q=0.8");

    let ctx = VISIONOS.build_context_with_locale(None, &ar_eg);
    assert_eq!(ctx["client"]["hl"], "ar");
    assert_eq!(ctx["client"]["gl"], "EG");

    let req = VISIONOS.post_request_with_locale("player", &ctx, None, &ar_eg)?;
    assert_eq!(
        req.headers.get("accept-language").map(String::as_str),
        Some("ar-EG,ar;q=0.9,en;q=0.8")
    );

    let default_locale = LocaleConfig::default();
    let default_ctx = VISIONOS.build_context_with_locale(None, &default_locale);
    assert_eq!(default_ctx["client"]["hl"], "en");
    assert!(default_ctx["client"].get("gl").is_none());
    Ok(())
}

#[test]
fn parses_format_metadata_fields() -> Result<(), Box<dyn std::error::Error>> {
    let payload = json!({
        "playabilityStatus": { "status": "OK" },
        "streamingData": {
            "formats": [
                {
                    "itag": 18,
                    "url": "https://example.com/videoplayback?itag=18",
                    "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                    "qualityLabel": "360p",
                    "width": 640,
                    "height": 360,
                    "fps": 30,
                    "bitrate": 500000,
                    "contentLength": "12345"
                }
            ],
            "adaptiveFormats": [
                {
                    "itag": 137,
                    "url": "https://example.com/videoplayback?itag=137",
                    "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                    "qualityLabel": "1080p60",
                    "width": 1920,
                    "height": 1080,
                    "fps": 60,
                    "hdrType": "HDR10+",
                    "bitrate": 4000000,
                    "contentLength": "99999"
                },
                {
                    "itag": 140,
                    "url": "https://example.com/videoplayback?itag=140",
                    "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                    "audioSampleRate": "48000",
                    "audioChannels": 2,
                    "bitrate": 128000,
                    "contentLength": "5555"
                }
            ]
        }
    });
    let (formats, _, _) = parse_formats(&payload, &VISIONOS, 1_700_000_000, "dQw4w9WgXcQ")?;
    let video = formats
        .iter()
        .find(|f| f.format_id == "137")
        .ok_or("missing format 137")?;
    assert_eq!(video.quality_label.as_deref(), Some("1080p60"));
    assert_eq!(video.dynamic_range.as_deref(), Some("HDR10+"));
    assert_eq!(video.fps, Some(60.0));
    assert_eq!(video.width, Some(1920));
    assert_eq!(video.height, Some(1080));
    assert_eq!(video.content_length, Some(99_999));

    let progressive = formats
        .iter()
        .find(|f| f.format_id == "18")
        .ok_or("missing format 18")?;
    assert_eq!(progressive.quality_label.as_deref(), Some("360p"));
    assert_eq!(progressive.dynamic_range, None);
    assert_eq!(progressive.content_length, Some(12_345));

    let audio = formats
        .iter()
        .find(|f| f.format_id == "140")
        .ok_or("missing format 140")?;
    assert_eq!(audio.audio_sample_rate, Some(48_000));
    assert_eq!(audio.audio_channels, Some(2));
    Ok(())
}

#[test]
fn deduplicates_formats_across_progressive_and_adaptive() -> Result<(), Box<dyn std::error::Error>>
{
    let payload = json!({
        "playabilityStatus": { "status": "OK" },
        "streamingData": {
            "formats": [
                { "itag": 18, "url": "https://example.com/prog18", "mimeType": "video/mp4" }
            ],
            "adaptiveFormats": [
                { "itag": 18, "url": "https://example.com/adapt18", "mimeType": "video/mp4" },
                { "itag": 137, "url": "https://example.com/137", "mimeType": "video/mp4" },
                { "itag": 137, "signatureCipher": "s=abc&url=https%3A%2F%2Fexample.com%2Fcipher137" }
            ]
        }
    });
    let (formats, _, _) = parse_formats(&payload, &VISIONOS, 1_700_000_000, "dQw4w9WgXcQ")?;
    assert_eq!(
        formats.iter().filter(|f| f.format_id == "18").count(),
        1,
        "duplicate itag 18 must be emitted once"
    );
    assert_eq!(
        formats.iter().filter(|f| f.format_id == "137").count(),
        1,
        "direct and cipher entries for itag 137 must yield one format"
    );
    assert_eq!(formats.len(), 2);
    Ok(())
}

struct PlaylistHost {
    url: String,
    body: String,
}

#[async_trait::async_trait]
impl mh_types::HostServices for PlaylistHost {
    async fn http(
        &self,
        _req: mh_types::HttpRequest,
    ) -> mh_types::PluginResult<mh_types::HttpResponse> {
        Ok(mh_types::HttpResponse {
            status: 200,
            headers: std::collections::BTreeMap::new(),
            multi_headers: std::collections::BTreeMap::new(),
            body: self.body.clone().into_bytes(),
            final_url: self.url.clone(),
        })
    }

    async fn cache_get(&self, _key: &str) -> mh_types::PluginResult<Option<Vec<u8>>> {
        Ok(None)
    }

    async fn cache_set(&self, _key: &str, _value: &[u8], _ttl: u64) -> mh_types::PluginResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn hls_audio_container_matches_codec() -> Result<(), Box<dyn std::error::Error>> {
    let master = "#EXTM3U\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"251\",NAME=\"Opus\",LANGUAGE=\"en\",DEFAULT=YES,CHANNELS=\"2\",URI=\"https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/251/index.m3u8\"\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"140\",NAME=\"AAC\",LANGUAGE=\"en\",CHANNELS=\"2\",URI=\"https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/140/index.m3u8\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,CODECS=\"avc1.64001f\",AUDIO=\"251\"\n\
/api/manifest/hls_playlist/itag/136/index.m3u8\n";
    let url = "https://manifest.googlevideo.com/api/manifest/hls_variant/master.m3u8";
    let host = PlaylistHost {
        url: url.to_string(),
        body: master.to_string(),
    };
    let formats =
        super::formats::expand_hls_manifest(url, &VISIONOS, 1_700_000_000, &host, "dQw4w9WgXcQ")
            .await?;
    let opus = formats
        .iter()
        .find(|f| f.format_id == "251")
        .ok_or("missing hls audio format 251")?;
    assert_eq!(opus.container, "webm");
    assert_eq!(opus.audio_codec.as_deref(), Some("opus"));
    let aac = formats
        .iter()
        .find(|f| f.format_id == "140")
        .ok_or("missing hls audio format 140")?;
    assert_eq!(aac.container, "m4a");
    Ok(())
}

#[cfg(feature = "js-decipher")]
#[test]
fn solver_deciphers_cipher_only_formats() -> Result<(), Box<dyn std::error::Error>> {
    let js = r#"
var P = {
  sig: function(a) {
    a = a.split("");
    a.reverse();
    return a.join("");
  }
};
"#;
    let solver = super::decipher::DecipherSolver::from_player_js(js)?;
    let payload = json!({
        "playabilityStatus": { "status": "OK" },
        "streamingData": {
            "formats": [],
            "adaptiveFormats": [
                {
                    "itag": 137,
                    "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                    "signatureCipher": "s=abcd&sp=sig&url=https%3A%2F%2Fexample.com%2Fvideoplayback%3Fitag%3D137"
                }
            ]
        }
    });
    assert!(super::formats::has_cipher_formats(&payload));
    let (formats, _, _) = super::formats::parse_formats_with_solver(
        &payload,
        &VISIONOS,
        1_700_000_000,
        "dQw4w9WgXcQ",
        Some(&solver),
    )?;
    assert_eq!(formats.len(), 1);
    assert!(
        formats[0].url.contains("sig=dcba"),
        "url: {}",
        formats[0].url
    );
    assert!(
        formats[0].url.contains("itag=137"),
        "url: {}",
        formats[0].url
    );
    Ok(())
}

struct TokenTestHost;

#[async_trait::async_trait]
impl HostServices for TokenTestHost {
    async fn http(&self, _req: HttpRequest) -> PluginResult<mh_types::HttpResponse> {
        Err(PluginError::Unavailable {
            reason: "unused in test".to_string(),
        })
    }

    async fn cache_get(&self, _key: &str) -> PluginResult<Option<Vec<u8>>> {
        Ok(None)
    }

    async fn cache_set(&self, _key: &str, _value: &[u8], _ttl_secs: u64) -> PluginResult<()> {
        Ok(())
    }
}

struct ContextTokenProvider;

#[async_trait::async_trait]
impl PoTokenProvider for ContextTokenProvider {
    async fn get_po_token(
        &self,
        _video_id: &str,
        _visitor_data: Option<&str>,
        _host: &dyn HostServices,
    ) -> Option<String> {
        Some("legacy_token".to_string())
    }

    async fn get_po_token_for(
        &self,
        context: PoTokenContext,
        _video_id: &str,
        _visitor_data: Option<&str>,
        _host: &dyn HostServices,
    ) -> Option<String> {
        Some(match context {
            PoTokenContext::Player => "player_service_token".to_string(),
            PoTokenContext::Gvs => "gvs_url_token".to_string(),
        })
    }
}

#[tokio::test]
async fn resolve_po_tokens_requests_player_and_gvs_contexts() {
    let host = TokenTestHost;
    let (player, gvs) = resolve_po_tokens(
        Some(&ContextTokenProvider),
        "dQw4w9WgXcQ",
        Some("visitor_1"),
        &host,
    )
    .await;
    assert_eq!(player.as_deref(), Some("player_service_token"));
    assert_eq!(gvs.as_deref(), Some("gvs_url_token"));
    assert_eq!(
        resolve_po_tokens(None, "dQw4w9WgXcQ", None, &host).await,
        (None, None)
    );
}

struct RecordingPoTokenProvider {
    refreshes: std::sync::atomic::AtomicUsize,
}

impl RecordingPoTokenProvider {
    fn new() -> Self {
        Self {
            refreshes: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl PoTokenProvider for RecordingPoTokenProvider {
    async fn get_po_token(
        &self,
        _video_id: &str,
        _visitor_data: Option<&str>,
        _host: &dyn HostServices,
    ) -> Option<String> {
        None
    }

    async fn get_po_token_for(
        &self,
        context: PoTokenContext,
        _video_id: &str,
        _visitor_data: Option<&str>,
        _host: &dyn HostServices,
    ) -> Option<String> {
        Some(match context {
            PoTokenContext::Player => "player_tok_v1".to_string(),
            PoTokenContext::Gvs => "gvs_tok_v1".to_string(),
        })
    }

    async fn refresh_po_token_for(
        &self,
        context: PoTokenContext,
        _video_id: &str,
        visitor_data: Option<&str>,
        _host: &dyn HostServices,
    ) -> Option<String> {
        self.refreshes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(visitor_data, Some("fresh_visitor_2"));
        Some(match context {
            PoTokenContext::Player => "player_tok_v2".to_string(),
            PoTokenContext::Gvs => "gvs_tok_v2".to_string(),
        })
    }
}

struct ExtractionTestHost {
    player_bodies: tokio::sync::Mutex<Vec<String>>,
    player_calls: std::sync::atomic::AtomicUsize,
    fail_all_with_pot: bool,
}

#[async_trait::async_trait]
impl HostServices for ExtractionTestHost {
    async fn http(&self, req: HttpRequest) -> PluginResult<mh_types::HttpResponse> {
        if req.url.contains("/visitor_id") {
            return Ok(mh_types::HttpResponse {
                status: 200,
                headers: std::collections::BTreeMap::new(),
                multi_headers: std::collections::BTreeMap::new(),
                body: serde_json::to_vec(&json!({
                    "responseContext": { "visitorData": "fresh_visitor_2" }
                }))
                .map_err(|err| PluginError::Parse {
                    context: "visitor_id".to_string(),
                    message: err.to_string(),
                })?,
                final_url: req.url,
            });
        }
        if req.url.contains("/next") {
            return Ok(mh_types::HttpResponse {
                status: 200,
                headers: std::collections::BTreeMap::new(),
                multi_headers: std::collections::BTreeMap::new(),
                body: b"{}".to_vec(),
                final_url: req.url,
            });
        }
        if let Some(body) = req.body.as_deref() {
            self.player_bodies
                .lock()
                .await
                .push(String::from_utf8_lossy(body).into_owned());
        }
        let call = self
            .player_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let payload = if call == 0 || self.fail_all_with_pot {
            json!({
                "playabilityStatus": {
                    "status": "LOGIN_REQUIRED",
                    "reason": "Sign in to confirm you're not a bot"
                }
            })
        } else {
            json!({
                "playabilityStatus": { "status": "OK" },
                "videoDetails": {
                    "videoId": "dQw4w9WgXcQ",
                    "title": "Test Video",
                    "lengthSeconds": "10"
                },
                "streamingData": {
                    "formats": [{
                        "itag": 18,
                        "url": "https://rr1---sn-test.googlevideo.com/videoplayback?itag=18&expire=999",
                        "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                        "width": 640,
                        "height": 360
                    }]
                }
            })
        };
        Ok(mh_types::HttpResponse {
            status: 200,
            headers: std::collections::BTreeMap::new(),
            multi_headers: std::collections::BTreeMap::new(),
            body: serde_json::to_vec(&payload).map_err(|err| PluginError::Parse {
                context: "player".to_string(),
                message: err.to_string(),
            })?,
            final_url: req.url,
        })
    }

    async fn cache_get(&self, _key: &str) -> PluginResult<Option<Vec<u8>>> {
        Ok(Some(b"initial_visitor_1".to_vec()))
    }

    async fn cache_set(&self, _key: &str, _value: &[u8], _ttl_secs: u64) -> PluginResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn extract_video_with_clients_splits_tokens_and_refreshes_on_po_token_required() {
    let host = ExtractionTestHost {
        player_bodies: tokio::sync::Mutex::new(Vec::new()),
        player_calls: std::sync::atomic::AtomicUsize::new(0),
        fail_all_with_pot: false,
    };
    let provider = RecordingPoTokenProvider::new();
    let clients = [crate::clients::VISIONOS, crate::clients::IOS_PRODUCER];
    let result = extract_video_with_clients(
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        &host,
        Some(&provider),
        &LocaleConfig::default(),
        &clients,
    )
    .await;
    assert!(result.is_ok(), "unexpected error: {result:?}");
    let extracted = match result {
        Ok(val) => val,
        Err(_) => return,
    };
    assert_eq!(
        provider
            .refreshes
            .load(std::sync::atomic::Ordering::Relaxed),
        2,
        "must refresh both Player and Gvs tokens after PoTokenRequired"
    );
    let bodies = host.player_bodies.lock().await.clone();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].contains("\"poToken\":\"player_tok_v1\""));
    assert!(bodies[1].contains("\"poToken\":\"player_tok_v2\""));
    let url = &extracted.item.formats[0].url;
    assert!(
        url.contains("pot=gvs_tok_v2"),
        "expected gvs token in {url}"
    );
    assert!(
        !url.contains("player_tok"),
        "player token leaked into GVS URL"
    );
}

#[tokio::test]
async fn extract_video_with_clients_skips_refresh_on_last_client() {
    let host = ExtractionTestHost {
        player_bodies: tokio::sync::Mutex::new(Vec::new()),
        player_calls: std::sync::atomic::AtomicUsize::new(0),
        fail_all_with_pot: true,
    };
    let provider = RecordingPoTokenProvider::new();
    let clients = [crate::clients::VISIONOS];
    let result = extract_video_with_clients(
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        &host,
        Some(&provider),
        &LocaleConfig::default(),
        &clients,
    )
    .await;
    assert!(matches!(result, Err(PluginError::PoTokenRequired { .. })));
    assert_eq!(
        provider
            .refreshes
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "must not waste refresh calls when no next client remains"
    );
}

#[test]
fn resolves_player_js_url_from_assets() {
    let root = json!({
        "assets": { "js": "/s/player/abc123/player_ias.vflset/en_US/base.js" }
    });
    assert_eq!(
        super::formats::player_js_url_from_response(&root).as_deref(),
        Some("https://www.youtube.com/s/player/abc123/player_ias.vflset/en_US/base.js")
    );
    let absolute = json!({
        "assets": { "js": "https://www.youtube.com/s/player/x/base.js" }
    });
    assert_eq!(
        super::formats::player_js_url_from_response(&absolute).as_deref(),
        Some("https://www.youtube.com/s/player/x/base.js")
    );
    let evil_abs = json!({ "assets": { "js": "https://evil.example/base.js" } });
    assert_eq!(super::formats::player_js_url_from_response(&evil_abs), None);
    let evil_proto_rel = json!({ "assets": { "js": "//evil.example/base.js" } });
    assert_eq!(
        super::formats::player_js_url_from_response(&evil_proto_rel),
        None
    );
    let http_abs = json!({ "assets": { "js": "http://www.youtube.com/s/player/x/base.js" } });
    assert_eq!(super::formats::player_js_url_from_response(&http_abs), None);
}

#[test]
fn parses_like_count_from_next_view_model_and_renderer() {
    let vm = json!({
        "contents": {
            "twoColumnWatchNextResults": {
                "results": {
                    "results": {
                        "contents": [{
                            "videoPrimaryInfoRenderer": {
                                "videoActions": {
                                    "menuRenderer": {
                                        "topLevelButtons": [{
                                            "segmentedLikeDislikeButtonViewModel": {
                                                "likeButtonViewModel": {
                                                    "likeButtonViewModel": {
                                                        "toggleButtonViewModel": {
                                                            "toggleButtonViewModel": {
                                                                "defaultButtonViewModel": {
                                                                    "buttonViewModel": {
                                                                        "accessibilityText": "like this video along with 12,345 other people",
                                                                        "title": "12K"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                }
                            }
                        }]
                    }
                }
            }
        }
    });
    assert_eq!(parse_like_count_from_next(&vm), Some(12_345));

    let legacy = json!({
        "contents": {
            "twoColumnWatchNextResults": {
                "results": {
                    "results": {
                        "contents": [{
                            "videoPrimaryInfoRenderer": {
                                "videoActions": {
                                    "menuRenderer": {
                                        "topLevelButtons": [{
                                            "segmentedLikeDislikeButtonRenderer": {
                                                "likeButton": {
                                                    "toggleButtonRenderer": {
                                                        "defaultText": {
                                                            "simpleText": "1.5M"
                                                        }
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                }
                            }
                        }]
                    }
                }
            }
        }
    });
    assert_eq!(parse_like_count_from_next(&legacy), Some(1_500_000));
}
