//! The slice of CoreKit's models the playback engine needs (`Models/Models.swift`,
//! decoding as in `Networking/DTO.swift`).

use serde_json::Value;

use crate::model_util::int_coerced;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolKind {
    Hls,
    Progressive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transcoding {
    pub url: String,
    pub kind: ProtocolKind,
    pub mime_type: String,
    pub quality: Option<String>,
    pub preset: Option<String>,
    /// e.g. "ctr-encrypted-hls" (premium DRM); None for plain streams.
    pub encryption: Option<String>,
}

impl Transcoding {
    /// TranscodingDTO.decode: the protocol doubles as the encryption marker.
    pub fn from_json(j: &Value) -> Option<Self> {
        let url = j["url"].as_str()?.to_string();
        let mime = j["format"]["mime_type"].as_str().unwrap_or("audio/mp4").to_string();
        let proto = j["format"]["protocol"].as_str().unwrap_or("hls");
        Some(Self {
            url,
            kind: if proto == "progressive" { ProtocolKind::Progressive } else { ProtocolKind::Hls },
            mime_type: mime,
            quality: j["quality"].as_str().map(str::to_string),
            preset: j["preset"].as_str().map(str::to_string),
            encryption: proto.contains("encrypted").then(|| proto.to_string()),
        })
    }

    /// Plain (unencrypted) stream: playable without a key server.
    pub fn is_plain(&self) -> bool {
        self.encryption.as_deref().is_none_or(|e| !e.contains("encrypted"))
    }

    /// Codec this engine can decode: AAC in fMP4 HLS, MP3 (HLS or progressive), and the
    /// formats `decoded` reads (FLAC, WAV, AIFF, Ogg Vorbis / Opus, ALAC or AAC in a progressive
    /// MP4), whole, as one file or as HLS segments that make up one. Not: the `abr_*` master
    /// playlists (`audio/mpegurl`; their resolve link answers 404 to this client).
    pub fn is_decodable(&self) -> bool {
        self.codec().is_some()
    }

    pub fn codec(&self) -> Option<StreamCodec> {
        let mime = self.mime_type.to_ascii_lowercase();
        let base = mime.split(';').next().unwrap_or("").trim();
        match (base, self.kind) {
            ("audio/mp4", ProtocolKind::Hls) => Some(StreamCodec::AacFmp4),
            ("audio/mpeg", _) => Some(StreamCodec::Mp3),
            _ => self.decoded_extension().map(|_| StreamCodec::Decoded),
        }
    }

    /// For a format the `decoded` module reads: the file extension that hints its container.
    pub fn decoded_extension(&self) -> Option<&'static str> {
        let mime = self.mime_type.to_ascii_lowercase();
        let base = mime.split(';').next().unwrap_or("").trim();
        match base {
            "audio/ogg" | "application/ogg" | "audio/opus" | "audio/vorbis" => Some("ogg"),
            "audio/flac" | "audio/x-flac" => Some("flac"),
            "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => Some("wav"),
            "audio/aiff" | "audio/x-aiff" => Some("aiff"),
            "audio/mp4" | "audio/x-m4a" | "audio/m4a" if self.kind == ProtocolKind::Progressive => Some("m4a"),
            _ => None,
        }
    }

    /// Short human label, e.g. `hls aac_256k hq (audio/mp4)`.
    pub fn label(&self) -> String {
        let proto = match (&self.encryption, self.kind) {
            (Some(e), _) => e.as_str(),
            (None, ProtocolKind::Hls) => "hls",
            (None, ProtocolKind::Progressive) => "progressive",
        };
        let mime = self.mime_type.split(';').next().unwrap_or("").trim();
        format!("{proto} {} {} ({mime})", self.preset.as_deref().unwrap_or("?"), self.quality.as_deref().unwrap_or("?"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamCodec {
    AacFmp4,
    Mp3,
    /// FLAC, WAV, AIFF, ALAC, Ogg Vorbis or Opus: decoded by the `decoded` module.
    Decoded,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: i64,
    pub title: String,
    pub artist: Option<String>,
    /// Full length (`full_duration`, else `duration`), like CoreKit's `durationMS`.
    pub duration_ms: i64,
    /// Length of what the stream delivers (`duration`): 30 s for snippets.
    pub stream_duration_ms: i64,
    pub policy: Option<String>,
    pub streamable: bool,
    pub transcodings: Vec<Transcoding>,
}

impl Track {
    /// Only the id is known: all a file already on disk needs to play (no title, no stream).
    pub fn id_only(id: i64) -> Self {
        Self {
            id,
            title: String::new(),
            artist: None,
            duration_ms: 0,
            stream_duration_ms: 0,
            policy: None,
            streamable: false,
            transcodings: vec![],
        }
    }

    pub fn from_json(j: &Value) -> Option<Self> {
        let id = int_coerced(&j["id"])?;
        let title = j["title"].as_str()?.to_string();
        let duration = int_coerced(&j["duration"]);
        let full = int_coerced(&j["full_duration"]);
        Some(Self {
            id,
            title,
            artist: j["user"]["username"].as_str().map(str::to_string),
            duration_ms: full.or(duration).unwrap_or(0),
            stream_duration_ms: duration.or(full).unwrap_or(0),
            policy: j["policy"].as_str().map(str::to_string),
            streamable: j["streamable"].as_bool().unwrap_or(true),
            transcodings: j["media"]["transcodings"]
                .as_array()
                .map(|a| a.iter().filter_map(Transcoding::from_json).collect())
                .unwrap_or_default(),
        })
    }

    pub fn is_snippet(&self) -> bool {
        self.policy.as_deref() == Some("SNIPPET")
    }

    pub fn is_blocked(&self) -> bool {
        self.policy.as_deref() == Some("BLOCK")
    }
}
