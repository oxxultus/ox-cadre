use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use reqwest::{
    Client, RequestBuilder,
    multipart::{Form, Part},
};
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashMap, sync::LazyLock, time::Duration};

#[derive(Deserialize)]
struct Word {
    term: String,
    aliases: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Options {
    pub(super) speech_language: String,
    speech_custom_words: Vec<Word>,
    #[serde(default)]
    speech_hints: Vec<String>,
    speech_remove_filler_words: bool,
    speech_correction_word: Option<String>,
    speech_silence_filtering: Option<bool>,
    #[serde(rename = "speechTranslateToEnglish")]
    pub(super) translate: bool,
}
pub(super) fn valid_model(id: &str) -> bool {
    static MODEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9.-]*/[a-zA-Z0-9][a-zA-Z0-9._-]*$").unwrap()
    });
    id.len() <= 160 && MODEL.is_match(id) && !id.to_ascii_lowercase().starts_with("openrouter/")
}
impl Options {
    pub(super) fn valid(&self) -> bool {
        let word = |s: &str| !s.is_empty() && s.encode_utf16().count() <= 50 && !s.contains('\0');
        (2..=16).contains(&self.speech_language.len())
            && self
                .speech_language
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && self.speech_hints.len() <= 8
            && self.speech_hints.iter().all(|s| word(s))
            && self.speech_custom_words.len() <= 100
            && self
                .speech_custom_words
                .iter()
                .all(|w| word(&w.term) && w.aliases.len() <= 8 && w.aliases.iter().all(|s| word(s)))
            && self
                .speech_correction_word
                .as_ref()
                .is_none_or(|v| v.encode_utf16().count() <= 50)
    }
    pub(super) fn clean(&self, text: &str) -> String {
        let mut terms = HashMap::new();
        if self.speech_remove_filler_words {
            for term in [
                "uh", "uhm", "umm", "uhh", "uhhh", "ehh", "ehm", "ahm", "hmm", "hm", "mmm", "хм",
                "ммм",
            ] {
                terms.insert(term.to_owned(), "");
            }
            let more: &[&str] = match self.speech_language.split('-').next() {
                Some("en") => &["um", "ah", "eh"],
                Some("de") => &["äh", "ähm"],
                Some("fr") => &["euh"],
                _ => &[],
            };
            for term in more {
                terms.insert((*term).to_owned(), "");
            }
            if let Some(cue) = &self.speech_correction_word {
                terms.remove(&cue.to_lowercase());
            }
        }
        for w in &self.speech_custom_words {
            for alias in &w.aliases {
                terms.insert(alias.to_lowercase(), w.term.as_str());
            }
        }
        if terms.is_empty() {
            return text.trim().into();
        }
        let mut patterns: Vec<_> = terms.keys().map(|s| regex::escape(s)).collect();
        patterns.sort_by_key(|v| std::cmp::Reverse(v.len()));
        let Ok(pattern) = Regex::new(&format!(r"(?i)\b(?:{})\b", patterns.join("|"))) else {
            return text.trim().into();
        };
        let mut output = String::new();
        let mut offset = 0;
        for hit in pattern.find_iter(text) {
            if hit.start() < offset {
                continue;
            }
            let term = terms
                .get(&hit.as_str().to_lowercase())
                .copied()
                .unwrap_or(hit.as_str());
            output.push_str(&text[offset..hit.start()]);
            output.push_str(term);
            offset = hit.end();
            if term.is_empty() {
                offset = text.len() - text[offset..].trim_start_matches([' ', ',', '\t']).len()
            }
        }
        output.push_str(&text[offset..]);
        output.trim().to_owned()
    }
}

pub(super) struct Recording {
    pub(super) options: Options,
    pub(super) format: &'static str,
    pub(super) bytes: Bytes,
}
impl Recording {
    pub(super) fn decode(body: Bytes) -> Option<Self> {
        let word = u32::from_le_bytes(body.get(..4)?.try_into().ok()?);
        let size = (word & 0x3fff_ffff) as usize;
        if size > 300_000 || size + 4 >= body.len() {
            return None;
        }
        let options: Options = serde_json::from_slice(&body[4..size + 4]).ok()?;
        if !options.valid() {
            return None;
        }
        let data = body.slice(size + 4..);
        let (format, bytes) = match word >> 30 {
            0 if data.len().is_multiple_of(4) => ("wav", wav(data, false)?),
            1 if data.len() >= 12 && &data[4..8] == b"ftyp" => ("m4a", data),
            2 if data.len().is_multiple_of(2) => ("wav", wav(data, true)?),
            _ => return None,
        };
        Some(Self {
            options,
            format,
            bytes,
        })
    }
    pub(super) fn request(
        self,
        client: &Client,
        name: &str,
        model: &str,
        key: &str,
    ) -> (RequestBuilder, Options) {
        let Self {
            options,
            format,
            bytes,
        } = self;
        let lang = &options.speech_language;
        let endpoint = match name {
            "openai" => "https://api.openai.com/v1/audio/transcriptions",
            "xai" => "https://api.x.ai/v1/stt",
            "openrouter" => "https://openrouter.ai/api/v1/audio/transcriptions",
            "elevenlabs" => "https://api.elevenlabs.io/v1/speech-to-text",
            _ => unreachable!(),
        };
        let request = client.post(endpoint).timeout(Duration::from_secs(120));
        let request = if name == "elevenlabs" {
            request.header("xi-api-key", key)
        } else {
            request.bearer_auth(key)
        };
        if name == "openrouter" {
            let mut body = json!({"model":model,"input_audio":{"data":STANDARD.encode(bytes),"format":format},"provider":{"zdr":true}});
            if lang != "auto" {
                body["language"] = json!(lang)
            }
            return (request.json(&body), options);
        }
        let mut form = Form::new();
        let (language, terms) = match name {
            "openai" => {
                form = form.text("model", "gpt-transcribe");
                ("languages[]", "keywords[]")
            }
            "xai" => {
                form = form.text("model", "grok-voice-transcribe-2.0").text(
                    "filler_words",
                    (!options.speech_remove_filler_words
                        || options
                            .speech_correction_word
                            .as_ref()
                            .is_some_and(|s| !s.is_empty()))
                    .to_string(),
                );
                if lang != "auto" {
                    form = form.text("format", "true")
                }
                if options.speech_silence_filtering == Some(false) {
                    form = form.text("vad_threshold", "0")
                }
                ("language", "keyterm")
            }
            _ => {
                form = form
                    .text("model_id", "scribe_v3")
                    .text("tag_audio_events", "false");
                ("language_code", "keyterms")
            }
        };
        if lang != "auto" {
            form = form.text(language, lang.clone())
        }
        let mut seen = std::collections::HashSet::new();
        for term in options
            .speech_hints
            .iter()
            .chain(options.speech_custom_words.iter().map(|w| &w.term))
        {
            if name == "openai" && term.contains(['<', '>', '\r', '\n'])
                || name == "elevenlabs" && term.split_whitespace().count() > 5
                || !seen.insert(term.to_lowercase())
            {
                continue;
            }
            form = form.text(terms, term.clone());
        }
        let file = Part::stream(reqwest::Body::from(bytes))
            .file_name(format!("dictation.{format}"))
            .mime_str(if format == "m4a" {
                "audio/mp4"
            } else {
                "audio/wav"
            })
            .unwrap();
        (request.multipart(form.part("file", file)), options)
    }
}

// Uploads contain 16 kHz mono samples. Preserve PCM16 bytes exactly.
pub(super) fn wav(data: Bytes, pcm16: bool) -> Option<Bytes> {
    let size = if pcm16 { data.len() } else { data.len() / 2 } as u32;
    let mut out = Vec::with_capacity(size as usize + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + size).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&[1, 0, 1, 0]);
    out.extend_from_slice(&16000u32.to_le_bytes());
    out.extend_from_slice(&32000u32.to_le_bytes());
    out.extend_from_slice(&[2, 0, 16, 0]);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    if pcm16 {
        out.extend_from_slice(&data)
    } else {
        for chunk in data.chunks_exact(4) {
            let sample = f32::from_le_bytes(chunk.try_into().ok()?);
            if !sample.is_finite() {
                return None;
            }
            let quantized =
                (sample.clamp(-1., 1.) * if sample < 0. { 32768. } else { 32767. }).round() as i16;
            out.extend_from_slice(&quantized.to_le_bytes());
        }
    }
    Some(Bytes::from(out))
}
