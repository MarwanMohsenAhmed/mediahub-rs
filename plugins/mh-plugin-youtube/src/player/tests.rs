use super::formats::extract_itag_from_url;
use super::formats::parse_formats;
use super::*;
use crate::clients::{ANDROID_VR, VISIONOS};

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
