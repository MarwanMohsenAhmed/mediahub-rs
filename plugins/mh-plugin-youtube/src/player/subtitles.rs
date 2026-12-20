//! Manual, ASR, and auto-translated (`tlang`) subtitle track extraction.

use mh_types::SubtitleTrack;
use serde_json::Value;
use std::collections::HashSet;

use crate::json_walk::{walk, walk_array, walk_bool, walk_str, walk_text};

/// Standard YouTube timedtext `tlang` translation languages (used when native
/// clients like `VISIONOS`/`IOS_PRODUCER` omit `translationLanguages` on
/// `isTranslatable: true` caption tracks).
const YOUTUBE_TRANSLATION_LANGUAGES: &[(&str, &str)] = &[
    ("ab", "Abkhazian"),
    ("aa", "Afar"),
    ("af", "Afrikaans"),
    ("ak", "Akan"),
    ("sq", "Albanian"),
    ("am", "Amharic"),
    ("ar", "Arabic"),
    ("hy", "Armenian"),
    ("as", "Assamese"),
    ("ay", "Aymara"),
    ("az", "Azerbaijani"),
    ("bn", "Bangla"),
    ("ba", "Bashkir"),
    ("eu", "Basque"),
    ("be", "Belarusian"),
    ("bho", "Bhojpuri"),
    ("bs", "Bosnian"),
    ("br", "Breton"),
    ("bg", "Bulgarian"),
    ("my", "Burmese"),
    ("ca", "Catalan"),
    ("ceb", "Cebuano"),
    ("zh-Hans", "Chinese (Simplified)"),
    ("zh-Hant", "Chinese (Traditional)"),
    ("co", "Corsican"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("dv", "Divehi"),
    ("nl", "Dutch"),
    ("dz", "Dzongkha"),
    ("en", "English"),
    ("eo", "Esperanto"),
    ("et", "Estonian"),
    ("ee", "Ewe"),
    ("fo", "Faroese"),
    ("fj", "Fijian"),
    ("fil", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("gaa", "Ga"),
    ("gl", "Galician"),
    ("lg", "Ganda"),
    ("ka", "Georgian"),
    ("de", "German"),
    ("el", "Greek"),
    ("gn", "Guarani"),
    ("gu", "Gujarati"),
    ("ht", "Haitian Creole"),
    ("ha", "Hausa"),
    ("haw", "Hawaiian"),
    ("iw", "Hebrew"),
    ("hi", "Hindi"),
    ("hmn", "Hmong"),
    ("hu", "Hungarian"),
    ("is", "Icelandic"),
    ("ig", "Igbo"),
    ("id", "Indonesian"),
    ("iu", "Inuktitut"),
    ("ga", "Irish"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("jv", "Javanese"),
    ("kl", "Kalaallisut"),
    ("kn", "Kannada"),
    ("kk", "Kazakh"),
    ("kha", "Khasi"),
    ("km", "Khmer"),
    ("rw", "Kinyarwanda"),
    ("ko", "Korean"),
    ("kri", "Krio"),
    ("ku", "Kurdish"),
    ("ky", "Kyrgyz"),
    ("lo", "Lao"),
    ("la", "Latin"),
    ("lv", "Latvian"),
    ("ln", "Lingala"),
    ("lt", "Lithuanian"),
    ("lua", "Luba-Lulua"),
    ("luo", "Luo"),
    ("lb", "Luxembourgish"),
    ("mk", "Macedonian"),
    ("mg", "Malagasy"),
    ("ms", "Malay"),
    ("ml", "Malayalam"),
    ("mt", "Maltese"),
    ("gv", "Manx"),
    ("mi", "Māori"),
    ("mr", "Marathi"),
    ("mn", "Mongolian"),
    ("mfe", "Morisyen"),
    ("ne", "Nepali"),
    ("new", "Newari"),
    ("nso", "Northern Sotho"),
    ("no", "Norwegian"),
    ("ny", "Nyanja"),
    ("oc", "Occitan"),
    ("or", "Odia"),
    ("om", "Oromo"),
    ("os", "Ossetic"),
    ("pam", "Pampanga"),
    ("ps", "Pashto"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("pt-PT", "Portuguese (Portugal)"),
    ("pa", "Punjabi"),
    ("qu", "Quechua"),
    ("ro", "Romanian"),
    ("rn", "Rundi"),
    ("ru", "Russian"),
    ("sm", "Samoan"),
    ("sg", "Sango"),
    ("sa", "Sanskrit"),
    ("gd", "Scottish Gaelic"),
    ("sr", "Serbian"),
    ("crs", "Seselwa Creole French"),
    ("sn", "Shona"),
    ("sd", "Sindhi"),
    ("si", "Sinhala"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("so", "Somali"),
    ("st", "Southern Sotho"),
    ("es", "Spanish"),
    ("su", "Sundanese"),
    ("sw", "Swahili"),
    ("ss", "Swati"),
    ("sv", "Swedish"),
    ("tg", "Tajik"),
    ("ta", "Tamil"),
    ("tt", "Tatar"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("bo", "Tibetan"),
    ("ti", "Tigrinya"),
    ("to", "Tongan"),
    ("ts", "Tsonga"),
    ("tn", "Tswana"),
    ("tum", "Tumbuka"),
    ("tr", "Turkish"),
    ("tk", "Turkmen"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("ug", "Uyghur"),
    ("uz", "Uzbek"),
    ("ve", "Venda"),
    ("vi", "Vietnamese"),
    ("war", "Waray"),
    ("cy", "Welsh"),
    ("fy", "Western Frisian"),
    ("wo", "Wolof"),
    ("xh", "Xhosa"),
    ("yi", "Yiddish"),
    ("yo", "Yoruba"),
    ("zu", "Zulu"),
];

/// Extracts manual, auto-generated (ASR), and auto-translated (`tlang`) subtitle tracks
/// from `captions.playerCaptionsTracklistRenderer`.
pub fn parse_subtitles(root: &Value) -> Vec<SubtitleTrack> {
    let Some(renderer) = walk(root, &["captions", "playerCaptionsTracklistRenderer"]) else {
        return Vec::new();
    };
    let Some(tracks) = walk_array(renderer, &["captionTracks"]) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_auto_langs: HashSet<String> = HashSet::new();
    let mut translatable_asr: Option<(String, String)> = None;
    let mut translatable_manual: Option<(String, String)> = None;

    for track in tracks {
        let Some(lang) = walk_str(track, &["languageCode"]) else {
            continue;
        };
        let Some(raw_url) = walk_str(track, &["baseUrl"]) else {
            continue;
        };
        let url = if raw_url.starts_with("//") {
            format!("https:{raw_url}")
        } else {
            raw_url.to_string()
        };
        let name = walk_text(track, &["name"]).unwrap_or_else(|| lang.to_string());
        let is_auto = walk_str(track, &["kind"]) == Some("asr")
            || walk_str(track, &["vssId"]).is_some_and(|v| v.starts_with("a."));
        let is_translatable = walk_bool(track, &["isTranslatable"]).unwrap_or(false);

        if is_auto {
            seen_auto_langs.insert(lang.to_ascii_lowercase());
            if is_translatable && translatable_asr.is_none() {
                translatable_asr = Some((lang.to_string(), url.clone()));
            }
        } else if is_translatable && translatable_manual.is_none() {
            translatable_manual = Some((lang.to_string(), url.clone()));
        }

        out.push(SubtitleTrack {
            lang: lang.to_string(),
            name,
            url,
            is_auto,
            ext: "vtt".to_string(),
            send_cookies: false,
        });
    }

    // Expand translatable caption tracks into auto-translated (`&tlang=<code>`) entries.
    // Native clients (VISIONOS / IOS_PRODUCER) omit `translationLanguages`, so fall back to
    // YouTube's standard timedtext translation table when `isTranslatable: true`.
    // Per yt-dlp, never append `tlang=<same lang>` onto a track in the same language, as
    // YouTube returns damaged subtitles for self-translation.
    if let Some((source_lang, source_url)) = translatable_asr.or(translatable_manual) {
        let source_base = source_lang
            .split(['-', '_'])
            .next()
            .unwrap_or(&source_lang)
            .to_ascii_lowercase();
        let mut translation_langs: Vec<(String, String)> = Vec::new();
        if let Some(tlangs) = walk_array(renderer, &["translationLanguages"]) {
            for tl in tlangs {
                if let Some(code) = walk_str(tl, &["languageCode"]) {
                    let label =
                        walk_text(tl, &["languageName"]).unwrap_or_else(|| code.to_string());
                    translation_langs.push((code.to_string(), label));
                }
            }
        }
        if translation_langs.is_empty() {
            translation_langs = YOUTUBE_TRANSLATION_LANGUAGES
                .iter()
                .map(|(c, n)| ((*c).to_string(), (*n).to_string()))
                .collect();
        }
        for (code, label) in translation_langs {
            let key = code.to_ascii_lowercase();
            let target_base = key.split(['-', '_']).next().unwrap_or(&key);
            if key == source_lang.to_ascii_lowercase() || target_base == source_base {
                continue;
            }
            if seen_auto_langs.insert(key) {
                out.push(SubtitleTrack {
                    lang: code.clone(),
                    name: format!("{label} (auto-translated)"),
                    url: append_query_param(&source_url, "tlang", &code),
                    is_auto: true,
                    ext: "vtt".to_string(),
                    send_cookies: false,
                });
            }
        }
    }

    out
}

fn append_query_param(raw_url: &str, key: &str, value: &str) -> String {
    let encoded_val: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
    let (before_frag, frag_suffix) = match raw_url.split_once('#') {
        Some((head, frag)) => (head, format!("#{frag}")),
        None => (raw_url, String::new()),
    };
    let sep = if before_frag.contains('?') {
        if before_frag.ends_with('?') || before_frag.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    format!("{before_frag}{sep}{key}={encoded_val}{frag_suffix}")
}
