//! MediaSource Extensions (MSE) core: fragmented MP4 / WebM
//! demuxing, `SourceBuffer` track-buffer state, and the
//! `MediaSource` state machine the JS bindings drive.
//!
//! Record: MSE (v0.10.52), Joel-approved scoping — fragmented
//! MP4/WebM into `pluto-media`. This module is the engine-free
//! half: no JS types, no clock. The bindings
//! (`pluto-js/src/bindings/mse.rs` for QuickJS, op 1099 in
//! `tok_host.rs` + the dom prelude for tok-js) own the JS
//! objects, the async `updating` task queue, and event firing;
//! [`crate::session::MediaSession`] owns playback and reads the
//! shared [`MseState`] this module maintains.
//!
//! # What actually decodes (honest scope)
//!
//! [`is_type_supported`] answers from the real decode stack,
//! never from the container alone:
//!
//! * `video/mp4` / `audio/mp4` with `avc1`/`avc3` (H.264 via
//!   openh264) and/or `mp4a.40.2` (AAC-LC via symphonia — its
//!   AAC decoder rejects HE-AAC, so `mp4a.40.5` is `false`
//!   here even though `canPlayType` historically says
//!   "probably" for it) — demuxed *and* decoded.
//! * `audio/webm` / `video/webm` with `vorbis` only — demuxed
//!   and decoded (symphonia Vorbis, fed the ident+setup headers
//!   from the Matroska codec-private).
//! * VP8/VP9/AV1/Opus — demuxed by the WebM parser below
//!   (samples, timestamps, keyframes all extract), but there
//!   is no decoder in this tree, so `is_type_supported` is
//!   `false` and `addSourceBuffer` throws `NotSupportedError`.
//!   The demuxer is unit-tested against a real VP9/Opus
//!   fixture; playback of those codecs is not claimed.
//! * Everything else (`audio/mpeg`, Ogg, unknown codecs) —
//!   `false`. The segment parsers here speak fMP4 and
//!   fragmented WebM only.
//!
//! # Segment parsing
//!
//! `appendBuffer` bytes may split a segment at any byte: each
//! [`SourceBufferState`] keeps a pending tail and consumes only
//! complete boxes (MP4) / EBML elements (WebM). An init segment
//! (MP4 `moov`, WebM `Tracks`) must arrive before media
//! segments; a media segment first, a garbage box, or an init
//! segment whose tracks do not match the `addSourceBuffer`
//! type is an append error (the bindings fire `error` +
//! `updateend` on the `SourceBuffer`; the element is not
//! killed — a documented deviation from the spec's
//! end-of-stream-with-decode-error for some init failures,
//! chosen so a player can recover by appending a good init).
//!
//! Samples are stored whole (bytes + presentation/decode
//! timestamps + duration + keyframe flag) in append order.
//! Buffered ranges derive from sample presentation ranges.
//! A per-buffer byte cap ([`MAX_BUFFER_BYTES`]) stands in for
//! the spec's quota: appends past it fail with
//! `QuotaExceededError` (checked synchronously by the bindings
//! via [`SourceBufferState::would_exceed_quota`], and again in
//! [`SourceBufferState::append`]).

use std::cell::RefCell;
use std::rc::Rc;

/// Per-`SourceBuffer` stored-sample byte cap (the quota).
/// 128 MiB holds minutes of typical web video; the spec
/// expects eviction of played ranges before throwing, which
/// `remove()` lets the page do itself (players already do).
pub const MAX_BUFFER_BYTES: usize = 128 * 1024 * 1024;

/// `MediaSource.readyState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MseReadyState {
    Closed,
    Open,
    Ended,
}

impl MseReadyState {
    pub fn as_str(self) -> &'static str {
        match self {
            MseReadyState::Closed => "closed",
            MseReadyState::Open => "open",
            MseReadyState::Ended => "ended",
        }
    }
}

/// Which segment container a `SourceBuffer` parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MseContainer {
    Mp4,
    Webm,
}

/// A track's codec, as far as this tree can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MseCodec {
    H264,
    Aac,
    Vorbis,
    Vp8,
    Vp9,
    Av1,
    Opus,
    Unknown(String),
}

impl MseCodec {
    /// True when a decoder in this tree can decode the codec.
    pub fn decodable(&self) -> bool {
        matches!(self, MseCodec::H264 | MseCodec::Aac | MseCodec::Vorbis)
    }

    /// Short name for track lists / errors.
    pub fn name(&self) -> &str {
        match self {
            MseCodec::H264 => "avc1",
            MseCodec::Aac => "mp4a",
            MseCodec::Vorbis => "vorbis",
            MseCodec::Vp8 => "vp8",
            MseCodec::Vp9 => "vp9",
            MseCodec::Av1 => "av01",
            MseCodec::Opus => "opus",
            MseCodec::Unknown(s) => s,
        }
    }
}

/// Audio or video (text tracks are not demuxed; an init
/// segment with only text tracks is an append error).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MseTrackKind {
    Video,
    Audio,
}

/// One track from an init segment.
#[derive(Debug, Clone)]
pub struct MseTrack {
    /// Container track id (MP4 track id / WebM track number).
    pub id: u64,
    pub kind: MseTrackKind,
    pub codec: MseCodec,
    /// Coded size (video; 0 for audio).
    pub width: u32,
    pub height: u32,
    /// Audio sample rate / channels (0 for video).
    pub sample_rate: u32,
    pub channels: u32,
    /// MP4 track timescale (ticks/sec); 0 for WebM (the
    /// segment timestamp scale is applied at parse time).
    pub timescale: u32,
    pub language: String,
    /// Decoder config: MP4 `avcC` contents / AAC
    /// AudioSpecificConfig from `esds` / WebM codec-private.
    pub codec_private: Vec<u8>,
    /// H.264 SPS+PPS as Annex B (empty for other codecs).
    pub parameter_sets_annexb: Vec<u8>,
    /// H.264 NAL length-prefix size from `avcC` (usually 4).
    pub nal_length_size: usize,
    /// Default sample duration in seconds (WebM
    /// `DefaultDuration` / MP4 `trex`), 0 when unknown.
    pub default_duration: f64,
}

/// One demuxed sample, timestamps already mapped onto the
/// presentation timeline (append window / timestamp offset /
/// sequence-mode rebasing applied at append time).
#[derive(Debug, Clone)]
pub struct MseSample {
    pub track_id: u64,
    /// Presentation time, seconds.
    pub pts: f64,
    /// Decode time, seconds (≤ pts with B-frames).
    pub dts: f64,
    pub duration: f64,
    pub keyframe: bool,
    /// AVCC bytes (H.264), raw AAC frame, raw Vorbis packet,
    /// or the WebM block payload for undecodable codecs.
    pub data: Vec<u8>,
}

/// An MSE failure, carrying the DOMException name the
/// bindings throw / report.
#[derive(Debug, Clone)]
pub struct MseError {
    pub name: &'static str,
    pub message: String,
}

impl MseError {
    fn new(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            message: message.into(),
        }
    }
    fn invalid_state(message: impl Into<String>) -> Self {
        Self::new("InvalidStateError", message)
    }
    fn not_supported(message: impl Into<String>) -> Self {
        Self::new("NotSupportedError", message)
    }
}

impl std::fmt::Display for MseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

/// Parse a MIME type into (lowercased container, codec list).
fn parse_mime(mime_type: &str) -> (String, Vec<String>) {
    let mut parts = mime_type.split(';');
    let container = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let mut codecs = Vec::new();
    for param in parts {
        let param = param.trim();
        if let Some(eq) = param.find('=') {
            let (name, value) = param.split_at(eq);
            if name.trim().eq_ignore_ascii_case("codecs") {
                let value = value[1..].trim().trim_matches('"');
                codecs = value
                    .split(',')
                    .map(|c| c.trim().trim_matches('"').to_ascii_lowercase())
                    .filter(|c| !c.is_empty())
                    .collect();
            }
        }
    }
    (container, codecs)
}

/// One codec string → decodable here? `None` = unrecognised
/// (MSE treats an unrecognised codec as unsupported).
fn codec_decodable(codec: &str) -> bool {
    let base = codec.split('.').next().unwrap_or("");
    match base {
        "avc1" | "avc3" | "vorbis" => true,
        // AAC-LC only: symphonia's decoder rejects HE-AAC
        // (mp4a.40.5) and anything past 2 channels.
        "mp4a" => codec == "mp4a.40.2" || codec == "mp4a",
        _ => false,
    }
}

/// `MediaSource.isTypeSupported(type)` — honest answers from
/// the decode stack (see the module docs). A bare container
/// with no codec list is supported when this tree demuxes
/// that container and decodes its usual codecs; any named
/// codec must itself be decodable, and a codec/container
/// pairing the segment parser cannot produce (Vorbis in MP4,
/// H.264 in WebM) is unsupported.
pub fn is_type_supported(mime_type: &str) -> bool {
    let (container, codecs) = parse_mime(mime_type);
    let mp4 = matches!(container.as_str(), "video/mp4" | "audio/mp4");
    let webm = matches!(container.as_str(), "video/webm" | "audio/webm");
    if !mp4 && !webm {
        return false;
    }
    if codecs.is_empty() {
        // Bare WebM video is VP9/AV1 in practice — no decoder.
        return mp4 || container == "audio/webm";
    }
    codecs.iter().all(|codec| {
        if !codec_decodable(codec) {
            return false;
        }
        let base = codec.split('.').next().unwrap_or("");
        if mp4 {
            matches!(base, "avc1" | "avc3" | "mp4a")
        } else {
            base == "vorbis"
        }
    })
}

/// The container for a supported MIME type, or the
/// `NotSupportedError` `addSourceBuffer` throws.
pub fn container_of(mime_type: &str) -> Result<MseContainer, MseError> {
    if !is_type_supported(mime_type) {
        return Err(MseError::not_supported(format!(
            "type {mime_type:?} is not supported (H.264/AAC in fragmented MP4 and Vorbis in fragmented WebM decode here; VP8/VP9/AV1/Opus have no decoder in this tree)"
        )));
    }
    let (container, _) = parse_mime(mime_type);
    Ok(if container.ends_with("/webm") {
        MseContainer::Webm
    } else {
        MseContainer::Mp4
    })
}

/// `SourceBuffer.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendMode {
    Segments,
    Sequence,
}

impl AppendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AppendMode::Segments => "segments",
            AppendMode::Sequence => "sequence",
        }
    }
}

/// What one `append` did, for the bindings' event decisions.
#[derive(Debug, Default, Clone)]
pub struct AppendOutcome {
    /// An init segment was parsed (tracks (re)known).
    pub init_parsed: bool,
    /// Samples added by this append.
    pub samples_added: usize,
}

/// One `SourceBuffer`'s track buffer + segment parser state.
pub struct SourceBufferState {
    pub mime_type: String,
    pub container: MseContainer,
    pub mode: AppendMode,
    pub timestamp_offset: f64,
    pub append_window_start: f64,
    pub append_window_end: f64,
    /// Tracks from the last init segment (empty until then).
    pub tracks: Vec<MseTrack>,
    pub init_seen: bool,
    /// Stored samples in append (decode) order.
    pub samples: Vec<MseSample>,
    /// Unconsumed tail of appended bytes (partial box/element).
    pending: Vec<u8>,
    /// MP4: sample descriptors from a `moof` whose `mdat` has
    /// not arrived yet.
    pending_moof: Option<Vec<PendingSample>>,
    /// MP4 `trex` defaults by track id:
    /// (default duration ticks, default size, default flags).
    trex: Vec<(u64, u32, u32, u32)>,
    /// MP4 movie timescale (for `mvhd` durations; track
    /// timescales carry sample timing).
    movie_timescale: u32,
    /// WebM timestamp scale (ns per tick, default 1_000_000).
    webm_timestamp_scale: u64,
    /// WebM current cluster timestamp (ticks).
    webm_cluster_ts: i64,
    /// Sequence mode: presentation time the next segment's
    /// first sample lands at.
    sequence_cursor: f64,
    /// Group start presentation time of the last appended
    /// segment (sequence-mode bookkeeping).
    last_group_end: f64,
}

impl SourceBufferState {
    pub fn new(mime_type: &str) -> Result<Self, MseError> {
        Ok(Self {
            mime_type: mime_type.to_string(),
            container: container_of(mime_type)?,
            mode: AppendMode::Segments,
            timestamp_offset: 0.0,
            append_window_start: 0.0,
            append_window_end: f64::INFINITY,
            tracks: Vec::new(),
            init_seen: false,
            samples: Vec::new(),
            pending: Vec::new(),
            pending_moof: None,
            trex: Vec::new(),
            movie_timescale: 0,
            webm_timestamp_scale: 1_000_000,
            webm_cluster_ts: 0,
            sequence_cursor: 0.0,
            last_group_end: 0.0,
        })
    }

    /// Stored sample bytes (the quota measure).
    pub fn buffered_bytes(&self) -> usize {
        self.samples.iter().map(|s| s.data.len()).sum()
    }

    /// Synchronous quota pre-check for `appendBuffer`:
    /// appending `incoming` more bytes would pass the cap.
    pub fn would_exceed_quota(&self, incoming: usize) -> bool {
        self.buffered_bytes().saturating_add(incoming) > MAX_BUFFER_BYTES
    }

    /// Buffered presentation ranges, merged (gaps under
    /// 0.1 s bridged — one segment's tail to the next
    /// segment's head is routinely a frame or two).
    pub fn buffered(&self) -> Vec<(f64, f64)> {
        merge_ranges(
            self.samples
                .iter()
                .map(|s| (s.pts, s.pts + s.duration.max(0.0)))
                .collect(),
        )
    }

    /// End of the last buffered range (0 when empty).
    pub fn buffered_end(&self) -> f64 {
        self.buffered().last().map(|(_, e)| *e).unwrap_or(0.0)
    }

    pub fn video_track(&self) -> Option<&MseTrack> {
        self.tracks.iter().find(|t| t.kind == MseTrackKind::Video)
    }

    pub fn audio_track(&self) -> Option<&MseTrack> {
        self.tracks.iter().find(|t| t.kind == MseTrackKind::Audio)
    }

    /// Reset the segment parser (`abort()`): drop the pending
    /// tail and any half-consumed segment. Stored samples,
    /// tracks, and the append window stay (spec `abort` also
    /// resets the append window; players set it explicitly
    /// after aborting, and resetting it here would silently
    /// widen a window a player set before an abort+append —
    /// a documented deviation, kept because both behaviours
    /// are observable and the conservative one loses no data).
    pub fn abort_parser(&mut self) {
        self.pending.clear();
        self.pending_moof = None;
    }

    /// `changeType(type)`: validate, then require a fresh
    /// init segment on the next append. Stored samples stay.
    pub fn change_type(&mut self, mime_type: &str) -> Result<(), MseError> {
        self.container = container_of(mime_type)?;
        self.mime_type = mime_type.to_string();
        self.init_seen = false;
        self.tracks.clear();
        self.abort_parser();
        Ok(())
    }

    /// `remove(start, end)`: drop samples overlapping the
    /// range (a sample straddling an edge is dropped whole —
    /// coded frames do not split).
    pub fn remove(&mut self, start: f64, end: f64) {
        self.samples
            .retain(|s| s.pts + s.duration <= start || s.pts >= end);
    }

    /// Append one `appendBuffer` payload: parse every complete
    /// segment it finishes, keep the partial tail. Errors
    /// leave previously stored samples intact and drop the
    /// pending tail (the parser resynchronises on the next
    /// append, which players start with an init segment).
    pub fn append(&mut self, bytes: &[u8]) -> Result<AppendOutcome, MseError> {
        if self.would_exceed_quota(bytes.len()) {
            return Err(MseError::new(
                "QuotaExceededError",
                format!(
                    "SourceBuffer quota exceeded ({MAX_BUFFER_BYTES} bytes); remove() played ranges first"
                ),
            ));
        }
        self.pending.extend_from_slice(bytes);
        let result = match self.container {
            MseContainer::Mp4 => self.parse_mp4_pending(),
            MseContainer::Webm => self.parse_webm_pending(),
        };
        if result.is_err() {
            self.pending.clear();
            self.pending_moof = None;
        }
        result
    }

    /// Map a raw sample onto the presentation timeline:
    /// append-window filtering (segments mode), timestamp
    /// offset, and sequence-mode rebasing. Returns `false`
    /// when the append window drops the sample.
    fn place_sample(&mut self, sample: &mut MseSample, group_base: f64) -> bool {
        match self.mode {
            AppendMode::Segments => {
                sample.pts += self.timestamp_offset;
                sample.dts += self.timestamp_offset;
                if sample.pts + sample.duration <= self.append_window_start
                    || sample.pts >= self.append_window_end
                {
                    return false;
                }
                true
            }
            AppendMode::Sequence => {
                // Rebase the whole segment group so its first
                // sample starts at the sequence cursor.
                let shift = self.sequence_cursor - group_base + self.timestamp_offset;
                sample.pts += shift;
                sample.dts += shift;
                true
            }
        }
    }

    /// After a media segment lands in sequence mode, advance
    /// the cursor past the group's presentation end.
    fn finish_group(&mut self, group_end: f64) {
        if self.mode == AppendMode::Sequence {
            self.sequence_cursor = group_end;
            self.last_group_end = group_end;
        }
    }
}

/// Merge presentation ranges: sort, then bridge overlaps and
/// gaps under 0.1 s.
pub fn merge_ranges(mut ranges: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    ranges.retain(|(s, e)| e > s && s.is_finite() && e.is_finite());
    ranges.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 + 0.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => out.push((start, end)),
        }
    }
    out
}

/// Intersect two range lists (element `buffered` across
/// several SourceBuffers: time is buffered only where every
/// buffer has data).
pub fn intersect_ranges(a: &[(f64, f64)], b: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for (as_, ae) in a {
        for (bs, be) in b {
            let start = as_.max(*bs);
            let end = ae.min(*be);
            if end > start {
                out.push((start, end));
            }
        }
    }
    merge_ranges(out)
}

// ------------------------------------------------------------------ MP4
//
// Fragmented MP4 (ISO BMFF): init = ftyp + moov (mvhd, trak…,
// mvex/trex); media = moof (mfhd, traf: tfhd/tfdt/trun) + mdat.
// Sample data offsets come from trun's data-offset (relative
// to the moof start, default-base-is-moof) or, absent that,
// run sequentially from the mdat payload start.

/// One sample descriptor from a `moof`, waiting for its `mdat`.
#[derive(Debug, Clone)]
struct PendingSample {
    track_id: u64,
    dts: f64,
    pts: f64,
    duration: f64,
    keyframe: bool,
    /// Byte range inside the following `mdat` payload.
    offset: usize,
    size: usize,
}

/// A parsed MP4 box header: (type, header_len, total_len).
fn mp4_box_header(buf: &[u8]) -> Option<([u8; 4], usize, usize)> {
    if buf.len() < 8 {
        return None;
    }
    let size32 = u32::from_be_bytes(buf[0..4].try_into().ok()?) as usize;
    let kind: [u8; 4] = buf[4..8].try_into().ok()?;
    match size32 {
        1 => {
            if buf.len() < 16 {
                return None;
            }
            let size = u64::from_be_bytes(buf[8..16].try_into().ok()?) as usize;
            Some((kind, 16, size))
        }
        0 => Some((kind, 8, buf.len())),
        _ => Some((kind, 8, size32)),
    }
}

fn be_u16(buf: &[u8], at: usize) -> u16 {
    buf.get(at..at + 2)
        .map(|b| u16::from_be_bytes(b.try_into().unwrap()))
        .unwrap_or(0)
}
fn be_u32(buf: &[u8], at: usize) -> u32 {
    buf.get(at..at + 4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .unwrap_or(0)
}
fn be_u64(buf: &[u8], at: usize) -> u64 {
    buf.get(at..at + 8)
        .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
        .unwrap_or(0)
}

/// Child boxes of a container payload: (type, payload range).
fn mp4_children(buf: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= buf.len() {
        let Some((kind, header, total)) = mp4_box_header(&buf[at..]) else {
            break;
        };
        if total < header || at + total > buf.len() {
            break;
        }
        out.push((kind, at + header, at + total));
        at += total;
    }
    out
}

fn mp4_child<'a>(buf: &'a [u8], want: &[u8; 4]) -> Option<&'a [u8]> {
    mp4_children(buf)
        .into_iter()
        .find(|(kind, _, _)| kind == want)
        .map(|(_, s, e)| &buf[s..e])
}

impl SourceBufferState {
    fn parse_mp4_pending(&mut self) -> Result<AppendOutcome, MseError> {
        let mut outcome = AppendOutcome::default();
        loop {
            if self.pending.len() < 8 {
                break;
            }
            let Some((kind, header, total)) = mp4_box_header(&self.pending) else {
                break;
            };
            if total < header {
                return Err(MseError::invalid_state(format!(
                    "invalid MP4 box size for {}",
                    String::from_utf8_lossy(&kind)
                )));
            }
            if self.pending.len() < total {
                break; // Partial box: wait for the rest.
            }
            let payload: Vec<u8> = self.pending[header..total].to_vec();
            let box_start_in_pending = 0usize;
            let _ = box_start_in_pending;
            match &kind {
                b"ftyp" | b"styp" | b"free" | b"skip" | b"sidx" | b"mfra" | b"uuid" => {}
                b"moov" => {
                    self.parse_moov(&payload)?;
                    outcome.init_parsed = true;
                }
                b"moof" => {
                    if !self.init_seen {
                        return Err(MseError::invalid_state(
                            "media segment (moof) appended before an init segment (moov)",
                        ));
                    }
                    // trun data-offsets are relative to the moof
                    // start; the mdat that follows sits right
                    // after it in the pending stream, so sample
                    // offsets inside the mdat payload are
                    // data_offset - moof_len - mdat_header. The
                    // mdat header size is unknown until it
                    // arrives; store offsets relative to the
                    // moof start and resolve in the mdat arm
                    // via `moof_len` encoded in the descriptor
                    // offset base (see parse_moof).
                    self.pending_moof = Some(self.parse_moof(&payload, total)?);
                }
                b"mdat" => {
                    let Some(descriptors) = self.pending_moof.take() else {
                        return Err(MseError::invalid_state(
                            "mdat appended without a preceding moof",
                        ));
                    };
                    let added = self.place_mdat_samples(descriptors, &payload)?;
                    outcome.samples_added += added;
                }
                other => {
                    return Err(MseError::invalid_state(format!(
                        "unrecognised MP4 box {} in appendBuffer data (not a fragmented MP4 segment)",
                        String::from_utf8_lossy(other)
                    )));
                }
            }
            self.pending.drain(..total);
        }
        Ok(outcome)
    }

    fn parse_moov(&mut self, moov: &[u8]) -> Result<(), MseError> {
        if let Some(mvhd) = mp4_child(moov, b"mvhd") {
            let version = mvhd.first().copied().unwrap_or(0);
            self.movie_timescale = if version == 1 {
                be_u32(mvhd, 20)
            } else {
                be_u32(mvhd, 12)
            };
        }
        // trex defaults (mvex).
        self.trex.clear();
        if let Some(mvex) = mp4_child(moov, b"mvex") {
            for (kind, s, e) in mp4_children(mvex) {
                if &kind == b"trex" {
                    let trex = &mvex[s..e];
                    // version/flags(4) track_id(4) desc_idx(4)
                    // default_duration(4) default_size(4)
                    // default_flags(4)
                    self.trex.push((
                        be_u32(trex, 4) as u64,
                        be_u32(trex, 12),
                        be_u32(trex, 16),
                        be_u32(trex, 20),
                    ));
                }
            }
        }
        let mut tracks = Vec::new();
        for (kind, s, e) in mp4_children(moov) {
            if &kind != b"trak" {
                continue;
            }
            if let Some(track) = self.parse_trak(&moov[s..e])? {
                tracks.push(track);
            }
        }
        if tracks.is_empty() {
            return Err(MseError::invalid_state(
                "init segment (moov) contains no audio or video track this SourceBuffer can use",
            ));
        }
        // The init segment must match the declared type: a
        // video/mp4 buffer fed an audio-only init (or a codec
        // with no decoder) is an append error, not a silent
        // track swap.
        let (container, _) = parse_mime(&self.mime_type);
        let wants_video = container.starts_with("video/");
        let has_video = tracks.iter().any(|t| t.kind == MseTrackKind::Video);
        if wants_video && !has_video {
            return Err(MseError::invalid_state(format!(
                "init segment has no video track but the SourceBuffer type is {}",
                self.mime_type
            )));
        }
        for track in &tracks {
            if !track.codec.decodable() {
                return Err(MseError::not_supported(format!(
                    "init segment track codec {} has no decoder in this tree",
                    track.codec.name()
                )));
            }
        }
        self.tracks = tracks;
        self.init_seen = true;
        Ok(())
    }

    fn parse_trak(&self, trak: &[u8]) -> Result<Option<MseTrack>, MseError> {
        let mut track_id = 0u64;
        let mut width = 0u32;
        let mut height = 0u32;
        if let Some(tkhd) = mp4_child(trak, b"tkhd") {
            let version = tkhd.first().copied().unwrap_or(0);
            track_id = if version == 1 {
                be_u32(tkhd, 20) as u64
            } else {
                be_u32(tkhd, 12) as u64
            };
            // Width/height are the last 8 bytes (16.16 fixed).
            if tkhd.len() >= 8 {
                width = be_u32(tkhd, tkhd.len() - 8) >> 16;
                height = be_u32(tkhd, tkhd.len() - 4) >> 16;
            }
        }
        let Some(mdia) = mp4_child(trak, b"mdia") else {
            return Ok(None);
        };
        let mut timescale = 0u32;
        let mut language = String::new();
        if let Some(mdhd) = mp4_child(mdia, b"mdhd") {
            let version = mdhd.first().copied().unwrap_or(0);
            timescale = if version == 1 {
                be_u32(mdhd, 20)
            } else {
                be_u32(mdhd, 12)
            };
            let lang_at = if version == 1 { 32 } else { 20 };
            let packed = be_u16(mdhd, lang_at);
            if packed != 0 {
                language = [10, 5, 0]
                    .iter()
                    .map(|shift| (((packed >> shift) & 0x1f) as u8 + 0x60) as char)
                    .collect();
                if language == "und" {
                    language.clear();
                }
            }
        }
        let handler = mp4_child(mdia, b"hdlr")
            .and_then(|hdlr| hdlr.get(8..12))
            .map(|b| <[u8; 4]>::try_from(b).unwrap())
            .unwrap_or(*b"xxxx");
        let kind = match &handler {
            b"vide" => MseTrackKind::Video,
            b"soun" => MseTrackKind::Audio,
            _ => return Ok(None),
        };
        let Some(minf) = mp4_child(mdia, b"minf") else {
            return Ok(None);
        };
        let Some(stbl) = mp4_child(minf, b"stbl") else {
            return Ok(None);
        };
        let Some(stsd) = mp4_child(stbl, b"stsd") else {
            return Ok(None);
        };
        // stsd: version/flags(4) entry_count(4) then entries.
        let entries = mp4_children(&stsd[8.min(stsd.len())..]);
        let Some((entry_kind, es, ee)) = entries.first().copied() else {
            return Ok(None);
        };
        let entry = &stsd[8 + es..8 + ee];
        let mut track = MseTrack {
            id: track_id,
            kind,
            codec: MseCodec::Unknown(String::from_utf8_lossy(&entry_kind).into_owned()),
            width,
            height,
            sample_rate: 0,
            channels: 0,
            timescale,
            language,
            codec_private: Vec::new(),
            parameter_sets_annexb: Vec::new(),
            nal_length_size: 4,
            default_duration: 0.0,
        };
        match &entry_kind {
            b"avc1" | b"avc3" => {
                track.codec = MseCodec::H264;
                // VisualSampleEntry: 78 bytes before child boxes;
                // width/height at 24/26.
                if entry.len() >= 28 {
                    let w = be_u16(entry, 24) as u32;
                    let h = be_u16(entry, 26) as u32;
                    if w > 0 {
                        track.width = w;
                    }
                    if h > 0 {
                        track.height = h;
                    }
                }
                if entry.len() > 78
                    && let Some(avcc) = mp4_child(&entry[78..], b"avcC")
                {
                    track.codec_private = avcc.to_vec();
                    parse_avcc(avcc, &mut track);
                }
            }
            b"mp4a" => {
                track.codec = MseCodec::Aac;
                // AudioSampleEntry: channels at 16, sample
                // rate (16.16) at 24; child boxes at 28
                // (version 0), 52 (v1), or 64 (v2).
                if entry.len() >= 28 {
                    track.channels = be_u16(entry, 16) as u32;
                    track.sample_rate = be_u32(entry, 24) >> 16;
                }
                let child_at = match be_u16(entry, 8) {
                    1 => 52,
                    2 => 64,
                    _ => 28,
                };
                if entry.len() > child_at
                    && let Some(esds) = mp4_child(&entry[child_at..], b"esds")
                    && let Some(asc) = parse_esds_asc(esds)
                {
                    track.codec_private = asc;
                }
            }
            b"vp09" => track.codec = MseCodec::Vp9,
            b"vp08" => track.codec = MseCodec::Vp8,
            b"av01" => track.codec = MseCodec::Av1,
            b"Opus" => track.codec = MseCodec::Opus,
            _ => {}
        }
        if timescale > 0
            && let Some((_, dur_ticks, _, _)) = self.trex.iter().find(|(id, ..)| *id == track_id)
            && *dur_ticks > 0
        {
            track.default_duration = *dur_ticks as f64 / timescale as f64;
        }
        Ok(Some(track))
    }

    /// Parse a `moof` into sample descriptors. Descriptor
    /// offsets are byte positions relative to the moof start
    /// (trun data-offset semantics); `mdat` placement resolves
    /// them against the actual mdat payload position, which is
    /// `moof_len + mdat_header_len` after the moof start. The
    /// moof length rides in the first descriptor's offset base
    /// via a sentinel: offsets are stored as-is and the caller
    /// passes the payload; placement assumes the common
    /// layout (mdat immediately after moof, 8-byte header) and
    /// falls back to sequential packing when offsets do not
    /// land inside the payload.
    fn parse_moof(&self, moof: &[u8], moof_len: usize) -> Result<Vec<PendingSample>, MseError> {
        let mut out: Vec<PendingSample> = Vec::new();
        for (kind, s, e) in mp4_children(moof) {
            if &kind != b"traf" {
                continue;
            }
            let traf = &moof[s..e];
            let mut track_id = 0u64;
            let mut base_data_offset: Option<u64> = None;
            let mut default_duration = 0u32;
            let mut default_size = 0u32;
            let mut default_flags = 0u32;
            let mut base_decode_time: u64 = 0;
            let mut truns: Vec<&[u8]> = Vec::new();
            for (tkind, ts, te) in mp4_children(traf) {
                let body = &traf[ts..te];
                match &tkind {
                    b"tfhd" => {
                        let flags = be_u32(body, 0) & 0x00ff_ffff;
                        track_id = be_u32(body, 4) as u64;
                        let mut at = 8usize;
                        if flags & 0x000001 != 0 {
                            base_data_offset = Some(be_u64(body, at));
                            at += 8;
                        }
                        if flags & 0x000002 != 0 {
                            at += 4; // sample-description-index
                        }
                        if flags & 0x000008 != 0 {
                            default_duration = be_u32(body, at);
                            at += 4;
                        }
                        if flags & 0x000010 != 0 {
                            default_size = be_u32(body, at);
                            at += 4;
                        }
                        if flags & 0x000020 != 0 {
                            default_flags = be_u32(body, at);
                        }
                        let _ = base_data_offset;
                    }
                    b"tfdt" => {
                        let version = body.first().copied().unwrap_or(0);
                        base_decode_time = if version == 1 {
                            be_u64(body, 4)
                        } else {
                            be_u32(body, 4) as u64
                        };
                    }
                    b"trun" => truns.push(body),
                    _ => {}
                }
            }
            let Some(track) = self.tracks.iter().find(|t| t.id == track_id) else {
                return Err(MseError::invalid_state(format!(
                    "media segment references track {track_id} which the init segment did not declare"
                )));
            };
            let timescale = track.timescale.max(1) as f64;
            if default_duration == 0
                && let Some((_, dur, size, flags)) =
                    self.trex.iter().find(|(id, ..)| *id == track_id)
            {
                default_duration = *dur;
                if default_size == 0 {
                    default_size = *size;
                }
                if default_flags == 0 {
                    default_flags = *flags;
                }
            }
            let mut decode_time = base_decode_time;
            // Sequential cursor (relative to moof start) for
            // truns without a data-offset: samples pack from
            // the mdat payload start.
            let mut seq_cursor = moof_len + 8;
            for trun in truns {
                let version = trun.first().copied().unwrap_or(0);
                let flags = be_u32(trun, 0) & 0x00ff_ffff;
                let count = be_u32(trun, 4) as usize;
                let mut at = 8usize;
                let data_offset = if flags & 0x000001 != 0 {
                    let v = be_u32(trun, at) as i32;
                    at += 4;
                    Some(v)
                } else {
                    None
                };
                let first_sample_flags = if flags & 0x000004 != 0 {
                    let v = be_u32(trun, at);
                    at += 4;
                    Some(v)
                } else {
                    None
                };
                let mut cursor = match data_offset {
                    Some(off) if off >= 0 => off as usize,
                    _ => seq_cursor,
                };
                for i in 0..count {
                    let mut duration = default_duration;
                    let mut size = default_size;
                    let mut sample_flags = if i == 0 {
                        first_sample_flags.unwrap_or(default_flags)
                    } else {
                        default_flags
                    };
                    let mut composition = 0i64;
                    if flags & 0x000100 != 0 {
                        duration = be_u32(trun, at);
                        at += 4;
                    }
                    if flags & 0x000200 != 0 {
                        size = be_u32(trun, at);
                        at += 4;
                    }
                    if flags & 0x000400 != 0 {
                        sample_flags = be_u32(trun, at);
                        at += 4;
                    }
                    if flags & 0x000800 != 0 {
                        composition = if version == 1 {
                            be_u32(trun, at) as i32 as i64
                        } else {
                            be_u32(trun, at) as i64
                        };
                        at += 4;
                    }
                    // sample_depends_on is bits 24-25 of the
                    // flags word; 2 = I-frame (keyframe).
                    // sample_is_non_sync_sample is bit 16.
                    let depends_on = (sample_flags >> 24) & 0x3;
                    let non_sync = (sample_flags >> 16) & 0x1;
                    let keyframe = depends_on == 2 || non_sync == 0 && track.kind == MseTrackKind::Audio;
                    let dts = decode_time as f64 / timescale;
                    let pts = (decode_time as i64 + composition) as f64 / timescale;
                    out.push(PendingSample {
                        track_id,
                        dts,
                        pts,
                        duration: duration as f64 / timescale,
                        keyframe,
                        offset: cursor,
                        size: size as usize,
                    });
                    cursor += size as usize;
                    decode_time += duration as u64;
                }
                seq_cursor = cursor;
            }
        }
        if out.is_empty() {
            return Err(MseError::invalid_state(
                "media segment (moof) contains no samples",
            ));
        }
        Ok(out)
    }

    fn place_mdat_samples(
        &mut self,
        descriptors: Vec<PendingSample>,
        mdat: &[u8],
    ) -> Result<usize, MseError> {
        // Descriptor offsets are relative to the moof start.
        // The mdat payload begins moof_len + header after it;
        // the moof length is recoverable because the smallest
        // offset points at (or near) the first sample. Try the
        // standard layout first: payload_base = min_offset
        // when every sample then lands inside the payload;
        // otherwise pack sequentially from 0.
        let min_offset = descriptors.iter().map(|d| d.offset).min().unwrap_or(0);
        let fits = descriptors.iter().all(|d| {
            d.offset >= min_offset && d.offset - min_offset + d.size <= mdat.len()
        });
        let mut seq = 0usize;
        let group_base = descriptors
            .iter()
            .map(|d| d.pts)
            .fold(f64::INFINITY, f64::min);
        let mut group_end = f64::NEG_INFINITY;
        let mut added = 0usize;
        for desc in descriptors {
            let (start, size) = if fits {
                (desc.offset - min_offset, desc.size)
            } else {
                let s = seq;
                seq += desc.size;
                (s, desc.size)
            };
            if start + size > mdat.len() {
                return Err(MseError::invalid_state(
                    "media segment sample extends past its mdat",
                ));
            }
            let mut sample = MseSample {
                track_id: desc.track_id,
                pts: desc.pts,
                dts: desc.dts,
                duration: desc.duration,
                keyframe: desc.keyframe,
                data: mdat[start..start + size].to_vec(),
            };
            if self.place_sample(&mut sample, group_base) {
                group_end = group_end.max(sample.pts + sample.duration);
                self.samples.push(sample);
                added += 1;
            }
        }
        if added > 0 {
            self.finish_group(group_end);
        }
        Ok(added)
    }
}

/// Parse `avcC`: NAL length size + SPS/PPS as Annex B.
fn parse_avcc(avcc: &[u8], track: &mut MseTrack) {
    if avcc.len() < 7 {
        return;
    }
    track.nal_length_size = (avcc[4] & 0x03) as usize + 1;
    let mut at = 5usize;
    let sps_count = (avcc[at] & 0x1f) as usize;
    at += 1;
    let mut annexb = Vec::new();
    for _ in 0..sps_count {
        let len = be_u16(avcc, at) as usize;
        at += 2;
        if at + len > avcc.len() {
            return;
        }
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&avcc[at..at + len]);
        at += len;
    }
    if at >= avcc.len() {
        return;
    }
    let pps_count = avcc[at] as usize;
    at += 1;
    for _ in 0..pps_count {
        let len = be_u16(avcc, at) as usize;
        at += 2;
        if at + len > avcc.len() {
            return;
        }
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&avcc[at..at + len]);
        at += len;
    }
    track.parameter_sets_annexb = annexb;
}

/// Extract the AudioSpecificConfig from an `esds` box:
/// walk the descriptor tree to DecoderSpecificInfo (tag 0x05).
fn parse_esds_asc(esds: &[u8]) -> Option<Vec<u8>> {
    // version/flags(4), then descriptors: tag, length (7-bit
    // variable), payload. ES_Descriptor(0x03) wraps
    // DecoderConfigDescriptor(0x04) wraps
    // DecoderSpecificInfo(0x05) = the ASC.
    fn read_desc(buf: &[u8], at: &mut usize) -> Option<(u8, usize, usize)> {
        let tag = *buf.get(*at)?;
        *at += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let b = *buf.get(*at)?;
            *at += 1;
            len = (len << 7) | (b & 0x7f) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        let start = *at;
        if start + len > buf.len() {
            return None;
        }
        *at = start + len;
        Some((tag, start, len))
    }
    fn find(buf: &[u8], want: u8) -> Option<Vec<u8>> {
        let mut at = 0usize;
        while at < buf.len() {
            let (tag, start, len) = read_desc(buf, &mut at)?;
            let payload = &buf[start..start + len];
            if tag == want {
                return Some(payload.to_vec());
            }
            // Container descriptors: 0x03 has 3 fixed bytes
            // before children; 0x04 has 13.
            let skip = match tag {
                0x03 => 3,
                0x04 => 13,
                _ => continue,
            };
            if payload.len() > skip
                && let Some(found) = find(&payload[skip..], want)
            {
                return Some(found);
            }
        }
        None
    }
    find(esds.get(4..)?, 0x05)
}

// ----------------------------------------------------------------- WebM
//
// Fragmented WebM (Matroska EBML): init = EBML header +
// Segment(Info, Tracks); media = Cluster(Timestamp,
// SimpleBlock…). Element sizes may be "unknown" (all ones)
// for Segment/Cluster; other unknown-size elements are
// treated as incomplete. Lacing (Xiph/EBML/fixed) is undone.

const EBML_ID: u32 = 0x1A45_DFA3;
const SEGMENT_ID: u32 = 0x1853_8067;
const INFO_ID: u32 = 0x1549_A966;
const TIMESTAMP_SCALE_ID: u32 = 0x002A_D7B1;
const DURATION_ID: u32 = 0x4489;
const TRACKS_ID: u32 = 0x1654_AE6B;
const TRACK_ENTRY_ID: u32 = 0xAE;
const TRACK_NUMBER_ID: u32 = 0xD7;
const TRACK_TYPE_ID: u32 = 0x83;
const CODEC_ID_ID: u32 = 0x86;
const CODEC_PRIVATE_ID: u32 = 0x63A2;
const LANGUAGE_ID: u32 = 0x0022_B59C;
const DEFAULT_DURATION_ID: u32 = 0x0023_E383;
const VIDEO_ID: u32 = 0xE0;
const PIXEL_WIDTH_ID: u32 = 0xB0;
const PIXEL_HEIGHT_ID: u32 = 0xBA;
const AUDIO_ID: u32 = 0xE1;
const SAMPLING_FREQUENCY_ID: u32 = 0xB5;
const CHANNELS_ID: u32 = 0x9F;
const CLUSTER_ID: u32 = 0x1F43_B675;
const TIMESTAMP_ID: u32 = 0xE7;
const SIMPLE_BLOCK_ID: u32 = 0xA3;
const BLOCK_GROUP_ID: u32 = 0xA0;
const BLOCK_ID: u32 = 0xA1;
const BLOCK_DURATION_ID: u32 = 0x9B;
const CUES_ID: u32 = 0x1C53_BB6B;
const SEEK_HEAD_ID: u32 = 0x114D_9B74;
const VOID_ID: u32 = 0xEC;
const CRC_ID: u32 = 0xBF;

/// Read an EBML element header at `at`: (id, header_len,
/// payload_len) where payload_len is `None` for unknown size.
/// `None` overall when the header itself is incomplete.
fn ebml_header(buf: &[u8]) -> Option<(u32, usize, Option<usize>)> {
    if buf.is_empty() {
        return None;
    }
    let id_len = ebml_vint_len(buf[0])?;
    if buf.len() < id_len + 1 {
        return None;
    }
    let mut id = 0u32;
    for &b in &buf[..id_len] {
        id = (id << 8) | b as u32;
    }
    let size_first = buf[id_len];
    let size_len = ebml_vint_len(size_first)?;
    if buf.len() < id_len + size_len {
        return None;
    }
    let mut size = (size_first & (0xffu16 >> size_len) as u8) as u64;
    for &b in &buf[id_len + 1..id_len + size_len] {
        size = (size << 8) | b as u64;
    }
    let unknown = size == (1u64 << (7 * size_len)) - 1;
    Some((
        id,
        id_len + size_len,
        if unknown { None } else { Some(size as usize) },
    ))
}

fn ebml_vint_len(first: u8) -> Option<usize> {
    if first == 0 {
        return None;
    }
    Some(first.leading_zeros() as usize + 1)
}

/// Child elements of a complete payload: (id, payload range).
fn ebml_children(buf: &[u8]) -> Vec<(u32, usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < buf.len() {
        let Some((id, header, size)) = ebml_header(&buf[at..]) else {
            break;
        };
        let Some(size) = size else { break };
        if at + header + size > buf.len() {
            break;
        }
        out.push((id, at + header, at + header + size));
        at += header + size;
    }
    out
}

fn ebml_uint(buf: &[u8]) -> u64 {
    buf.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64)
}

fn ebml_float(buf: &[u8]) -> f64 {
    match buf.len() {
        4 => f32::from_be_bytes(buf.try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(buf.try_into().unwrap()),
        _ => 0.0,
    }
}

impl SourceBufferState {
    fn parse_webm_pending(&mut self) -> Result<AppendOutcome, MseError> {
        let mut outcome = AppendOutcome::default();
        loop {
            let Some((id, header, size)) = ebml_header(&self.pending) else {
                if self.pending.len() > 16 {
                    return Err(MseError::invalid_state(
                        "invalid EBML in appendBuffer data (not a fragmented WebM segment)",
                    ));
                }
                break;
            };
            match id {
                SEGMENT_ID | CLUSTER_ID => {
                    // Container: consume just the header when
                    // the size is unknown or extends past what
                    // we hold; children parse as siblings. A
                    // known-size container fully in hand also
                    // parses child-by-child the same way.
                    if id == CLUSTER_ID && !self.init_seen {
                        return Err(MseError::invalid_state(
                            "media segment (Cluster) appended before an init segment (Tracks)",
                        ));
                    }
                    self.pending.drain(..header);
                }
                EBML_ID | INFO_ID | TRACKS_ID | CUES_ID | SEEK_HEAD_ID | VOID_ID | CRC_ID
                | TIMESTAMP_ID | SIMPLE_BLOCK_ID | BLOCK_GROUP_ID => {
                    let Some(size) = size else {
                        // Unknown size on a leaf: cannot frame
                        // it; treat as incomplete forever would
                        // wedge the parser, so error honestly.
                        return Err(MseError::invalid_state(format!(
                            "EBML element {id:#x} with unknown size is not supported"
                        )));
                    };
                    if self.pending.len() < header + size {
                        break;
                    }
                    let payload: Vec<u8> = self.pending[header..header + size].to_vec();
                    match id {
                        INFO_ID => self.parse_webm_info(&payload),
                        TRACKS_ID => {
                            self.parse_webm_tracks(&payload)?;
                            outcome.init_parsed = true;
                        }
                        TIMESTAMP_ID => {
                            self.webm_cluster_ts = ebml_uint(&payload) as i64;
                        }
                        SIMPLE_BLOCK_ID => {
                            let added = self.parse_webm_block(&payload, None)?;
                            outcome.samples_added += added;
                        }
                        BLOCK_GROUP_ID => {
                            let mut block = None;
                            let mut duration_ticks = None;
                            for (cid, s, e) in ebml_children(&payload) {
                                match cid {
                                    BLOCK_ID => block = Some(payload[s..e].to_vec()),
                                    BLOCK_DURATION_ID => {
                                        duration_ticks = Some(ebml_uint(&payload[s..e]))
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(block) = block {
                                let added = self.parse_webm_block(&block, duration_ticks)?;
                                outcome.samples_added += added;
                            }
                        }
                        _ => {}
                    }
                    self.pending.drain(..header + size);
                }
                other => {
                    // Unknown element: skip it when framed,
                    // error when it cannot be a WebM segment
                    // at all (garbage input).
                    match size {
                        Some(size) if size <= 64 * 1024 * 1024 => {
                            if self.pending.len() < header + size {
                                break;
                            }
                            self.pending.drain(..header + size);
                        }
                        _ => {
                            return Err(MseError::invalid_state(format!(
                                "unrecognised EBML element {other:#x} in appendBuffer data (not a fragmented WebM segment)"
                            )));
                        }
                    }
                }
            }
        }
        Ok(outcome)
    }

    fn parse_webm_info(&mut self, info: &[u8]) {
        for (id, s, e) in ebml_children(info) {
            if id == TIMESTAMP_SCALE_ID {
                let scale = ebml_uint(&info[s..e]);
                if scale > 0 {
                    self.webm_timestamp_scale = scale;
                }
            }
            let _ = DURATION_ID;
        }
    }

    fn parse_webm_tracks(&mut self, tracks_buf: &[u8]) -> Result<(), MseError> {
        let mut tracks = Vec::new();
        for (id, s, e) in ebml_children(tracks_buf) {
            if id != TRACK_ENTRY_ID {
                continue;
            }
            let entry = &tracks_buf[s..e];
            let mut track = MseTrack {
                id: 0,
                kind: MseTrackKind::Video,
                codec: MseCodec::Unknown(String::new()),
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
                timescale: 0,
                language: String::new(),
                codec_private: Vec::new(),
                parameter_sets_annexb: Vec::new(),
                nal_length_size: 4,
                default_duration: 0.0,
            };
            let mut track_type = 0u64;
            for (cid, cs, ce) in ebml_children(entry) {
                let value = &entry[cs..ce];
                match cid {
                    TRACK_NUMBER_ID => track.id = ebml_uint(value),
                    TRACK_TYPE_ID => track_type = ebml_uint(value),
                    CODEC_ID_ID => {
                        let codec_id = String::from_utf8_lossy(value).into_owned();
                        track.codec = match codec_id.as_str() {
                            "V_MPEG4/ISO/AVC" => MseCodec::H264,
                            "A_AAC" => MseCodec::Aac,
                            "A_VORBIS" => MseCodec::Vorbis,
                            "V_VP8" => MseCodec::Vp8,
                            "V_VP9" => MseCodec::Vp9,
                            "V_AV1" => MseCodec::Av1,
                            "A_OPUS" => MseCodec::Opus,
                            other => MseCodec::Unknown(other.to_string()),
                        };
                    }
                    CODEC_PRIVATE_ID => track.codec_private = value.to_vec(),
                    LANGUAGE_ID => {
                        track.language = String::from_utf8_lossy(value).into_owned();
                        if track.language == "und" {
                            track.language.clear();
                        }
                    }
                    DEFAULT_DURATION_ID => {
                        // Nanoseconds per frame.
                        track.default_duration = ebml_uint(value) as f64 / 1_000_000_000.0;
                    }
                    VIDEO_ID => {
                        for (vid, vs, ve) in ebml_children(value) {
                            match vid {
                                PIXEL_WIDTH_ID => {
                                    track.width = ebml_uint(&value[vs..ve]) as u32
                                }
                                PIXEL_HEIGHT_ID => {
                                    track.height = ebml_uint(&value[vs..ve]) as u32
                                }
                                _ => {}
                            }
                        }
                    }
                    AUDIO_ID => {
                        for (aid, as_, ae) in ebml_children(value) {
                            match aid {
                                SAMPLING_FREQUENCY_ID => {
                                    track.sample_rate = ebml_float(&value[as_..ae]) as u32
                                }
                                CHANNELS_ID => {
                                    track.channels = ebml_uint(&value[as_..ae]) as u32
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            track.kind = match track_type {
                1 => MseTrackKind::Video,
                2 => MseTrackKind::Audio,
                _ => continue,
            };
            tracks.push(track);
        }
        if tracks.is_empty() {
            return Err(MseError::invalid_state(
                "init segment (Tracks) contains no audio or video track",
            ));
        }
        // Note: undecodable WebM codecs (VP9/Opus) do NOT
        // error here — the demuxer extracts their samples and
        // buffered ranges honestly; isTypeSupported /
        // addSourceBuffer is the gate that refuses them, so
        // this path is reachable only for a type that was
        // supported when declared (e.g. vorbis) whose init
        // segment then carries something else. That mismatch
        // is an error:
        let (_, codecs) = parse_mime(&self.mime_type);
        if !codecs.is_empty()
            && tracks
                .iter()
                .any(|t| !t.codec.decodable() && t.kind == MseTrackKind::Video)
        {
            return Err(MseError::not_supported(
                "init segment video codec has no decoder in this tree (VP8/VP9/AV1 are demux-only)",
            ));
        }
        self.tracks = tracks;
        self.init_seen = true;
        Ok(())
    }

    /// One SimpleBlock/Block: track vint, int16 timecode,
    /// flags, optional lacing. Returns samples added.
    fn parse_webm_block(
        &mut self,
        block: &[u8],
        duration_ticks: Option<u64>,
    ) -> Result<usize, MseError> {
        if block.len() < 4 {
            return Err(MseError::invalid_state("truncated WebM block"));
        }
        let track_len = ebml_vint_len(block[0])
            .ok_or_else(|| MseError::invalid_state("invalid WebM block track number"))?;
        if block.len() < track_len + 3 {
            return Err(MseError::invalid_state("truncated WebM block"));
        }
        let mut track_id = (block[0] & (0xffu16 >> track_len) as u8) as u64;
        for &b in &block[1..track_len] {
            track_id = (track_id << 8) | b as u64;
        }
        let timecode = i16::from_be_bytes([block[track_len], block[track_len + 1]]) as i64;
        let flags = block[track_len + 2];
        let keyframe = flags & 0x80 != 0;
        let lacing = (flags >> 1) & 0x3;
        let mut at = track_len + 3;
        let frames: Vec<&[u8]> = if lacing == 0 {
            vec![&block[at..]]
        } else {
            if at >= block.len() {
                return Err(MseError::invalid_state("truncated WebM lace header"));
            }
            let lace_count = block[at] as usize + 1;
            at += 1;
            let mut sizes: Vec<usize> = Vec::new();
            match lacing {
                1 => {
                    // Xiph lacing.
                    for _ in 0..lace_count - 1 {
                        let mut size = 0usize;
                        loop {
                            let Some(&b) = block.get(at) else {
                                return Err(MseError::invalid_state("truncated Xiph lace"));
                            };
                            at += 1;
                            size += b as usize;
                            if b < 255 {
                                break;
                            }
                        }
                        sizes.push(size);
                    }
                }
                2 => {
                    // Fixed lacing: equal sizes.
                    let total = block.len() - at;
                    let each = total / lace_count;
                    for _ in 0..lace_count - 1 {
                        sizes.push(each);
                    }
                }
                _ => {
                    // EBML lacing: first size unsigned vint,
                    // rest signed vint deltas.
                    let mut prev = 0i64;
                    for i in 0..lace_count - 1 {
                        let Some(&first) = block.get(at) else {
                            return Err(MseError::invalid_state("truncated EBML lace"));
                        };
                        let len = ebml_vint_len(first)
                            .ok_or_else(|| MseError::invalid_state("invalid EBML lace"))?;
                        if at + len > block.len() {
                            return Err(MseError::invalid_state("truncated EBML lace"));
                        }
                        let mut value = (first & (0xffu16 >> len) as u8) as i64;
                        for &b in &block[at + 1..at + len] {
                            value = (value << 8) | b as i64;
                        }
                        at += len;
                        let size = if i == 0 {
                            value
                        } else {
                            prev + (value - ((1i64 << (7 * len - 1)) - 1))
                        };
                        prev = size;
                        if size < 0 {
                            return Err(MseError::invalid_state("negative EBML lace size"));
                        }
                        sizes.push(size as usize);
                    }
                }
            }
            let mut frames = Vec::new();
            let mut pos = at;
            for size in &sizes {
                if pos + size > block.len() {
                    return Err(MseError::invalid_state("WebM lace overruns block"));
                }
                frames.push(&block[pos..pos + size]);
                pos += size;
            }
            frames.push(&block[pos..]);
            frames
        };
        let Some(track) = self.tracks.iter().find(|t| t.id == track_id).cloned() else {
            return Err(MseError::invalid_state(format!(
                "media segment references track {track_id} which the init segment did not declare"
            )));
        };
        let scale = self.webm_timestamp_scale as f64 / 1_000_000_000.0;
        let base_pts = (self.webm_cluster_ts + timecode) as f64 * scale;
        let frame_duration = match duration_ticks {
            Some(ticks) if !frames.is_empty() => ticks as f64 * scale / frames.len() as f64,
            _ if track.default_duration > 0.0 => track.default_duration,
            _ => 0.0,
        };
        // Unknown durations (no DefaultDuration, no
        // BlockDuration): estimate from the previous sample
        // on this track, else a nominal frame. Buffered
        // ranges stay approximately right; decode uses pts.
        let frame_duration = if frame_duration > 0.0 {
            frame_duration
        } else {
            self.samples
                .iter()
                .rev()
                .find(|s| s.track_id == track_id && s.duration > 0.0)
                .map(|s| s.duration)
                .unwrap_or(0.04)
        };
        let group_base = base_pts;
        let mut group_end = f64::NEG_INFINITY;
        let mut added = 0usize;
        for (i, frame) in frames.iter().enumerate() {
            let pts = base_pts + i as f64 * frame_duration;
            let mut sample = MseSample {
                track_id,
                pts,
                dts: pts,
                duration: frame_duration,
                keyframe: keyframe && i == 0,
                data: frame.to_vec(),
            };
            if self.place_sample(&mut sample, group_base) {
                group_end = group_end.max(sample.pts + sample.duration);
                self.samples.push(sample);
                added += 1;
            }
        }
        if added > 0 {
            self.finish_group(group_end);
        }
        Ok(added)
    }
}

/// Vorbis ident+setup headers from Matroska codec-private
/// (Xiph-laced three headers), in the concatenated form
/// symphonia's Vorbis decoder takes as `extra_data`.
pub fn vorbis_extra_data(codec_private: &[u8]) -> Option<Vec<u8>> {
    let mut at = 0usize;
    let count = *codec_private.get(at)? as usize + 1;
    at += 1;
    if count != 3 {
        return None;
    }
    let mut sizes = Vec::new();
    for _ in 0..2 {
        let mut size = 0usize;
        loop {
            let b = *codec_private.get(at)?;
            at += 1;
            size += b as usize;
            if b < 255 {
                break;
            }
        }
        sizes.push(size);
    }
    let ident = codec_private.get(at..at + sizes[0])?;
    let comment_end = at + sizes[0] + sizes[1];
    let setup = codec_private.get(comment_end..)?;
    let mut out = ident.to_vec();
    out.extend_from_slice(setup);
    Some(out)
}

// ------------------------------------------------------------ MediaSource

/// The shared `MediaSource` state: one per JS `MediaSource`
/// object, cloned (as `Rc<RefCell<…>>`) into the attached
/// element's session. The bindings own id allocation and the
/// JS object identity; this owns readyState, duration, the
/// SourceBuffer list, and the live seekable range.
pub struct MseState {
    pub ready_state: MseReadyState,
    /// `None` = NaN (not set), `Some(f64::INFINITY)` = live.
    pub duration: Option<f64>,
    /// (binding-allocated id, buffer) in add order.
    pub buffers: Vec<(u64, Rc<RefCell<SourceBufferState>>)>,
    pub live_seekable: Option<(f64, f64)>,
    /// `endOfStream("network"|"decode")` error, if any.
    pub end_error: Option<String>,
}

impl MseState {
    pub fn new() -> Self {
        Self {
            ready_state: MseReadyState::Closed,
            duration: None,
            buffers: Vec::new(),
            live_seekable: None,
            end_error: None,
        }
    }

    pub fn buffer(&self, id: u64) -> Option<Rc<RefCell<SourceBufferState>>> {
        self.buffers
            .iter()
            .find(|(bid, _)| *bid == id)
            .map(|(_, b)| Rc::clone(b))
    }

    /// Element `buffered`: intersection across buffers that
    /// have an init segment (a buffer with no init yet does
    /// not zero the element's ranges).
    pub fn buffered(&self) -> Vec<(f64, f64)> {
        let mut result: Option<Vec<(f64, f64)>> = None;
        for (_, buffer) in &self.buffers {
            let buffer = buffer.borrow();
            if !buffer.init_seen {
                continue;
            }
            let ranges = buffer.buffered();
            result = Some(match result {
                None => ranges,
                Some(prev) => intersect_ranges(&prev, &ranges),
            });
        }
        result.unwrap_or_default()
    }

    /// Highest buffered end across buffers (0 when none).
    pub fn max_buffered_end(&self) -> f64 {
        self.buffers
            .iter()
            .map(|(_, b)| b.borrow().buffered_end())
            .fold(0.0, f64::max)
    }

    /// First video track across buffers (size + codec).
    pub fn video_track(&self) -> Option<MseTrack> {
        self.buffers
            .iter()
            .find_map(|(_, b)| b.borrow().video_track().cloned())
    }

    pub fn has_audio(&self) -> bool {
        self.buffers
            .iter()
            .any(|(_, b)| b.borrow().audio_track().is_some())
    }

    pub fn has_video(&self) -> bool {
        self.video_track().is_some()
    }

    /// Any buffer has parsed an init segment.
    pub fn any_init(&self) -> bool {
        self.buffers.iter().any(|(_, b)| b.borrow().init_seen)
    }

    /// Effective element duration: the set duration, else
    /// (once ended) the max buffered end, else `None` (NaN)
    /// until metadata, then Infinity for an open live stream
    /// with no duration set — matching what players read.
    pub fn effective_duration(&self) -> Option<f64> {
        if let Some(d) = self.duration {
            return Some(d);
        }
        match self.ready_state {
            MseReadyState::Ended => Some(self.max_buffered_end()),
            MseReadyState::Open if self.any_init() => Some(f64::INFINITY),
            _ => None,
        }
    }
}

impl Default for MseState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Split a fixture file into (init, media) at the first
    /// media segment: MP4 first `moof`, WebM first Cluster.
    fn split_fixture(name: &str) -> (Vec<u8>, Vec<u8>) {
        let bytes = crate::fixture_bytes(name);
        if name.ends_with(".mp4") {
            let mut at = 0usize;
            while at + 8 <= bytes.len() {
                let size = be_u32(&bytes, at) as usize;
                if &bytes[at + 4..at + 8] == b"moof" {
                    return (bytes[..at].to_vec(), bytes[at..].to_vec());
                }
                at += size;
            }
            panic!("no moof in {name}");
        }
        let cluster = bytes
            .windows(4)
            .position(|w| w == [0x1f, 0x43, 0xb6, 0x75])
            .expect("cluster in webm fixture");
        (bytes[..cluster].to_vec(), bytes[cluster..].to_vec())
    }

    #[test]
    fn is_type_supported_matrix_is_honest() {
        // Decodable: H.264 + AAC-LC in fMP4, Vorbis in WebM.
        assert!(is_type_supported("video/mp4"));
        assert!(is_type_supported("video/mp4; codecs=\"avc1.640028\""));
        assert!(is_type_supported(
            "video/mp4; codecs=\"avc1.640028, mp4a.40.2\""
        ));
        assert!(is_type_supported("audio/mp4; codecs=\"mp4a.40.2\""));
        assert!(is_type_supported("audio/webm; codecs=\"vorbis\""));
        // No decoder in this tree: never claim these.
        assert!(!is_type_supported("video/webm; codecs=\"vp9\""));
        assert!(!is_type_supported("video/webm; codecs=\"vp09.00.10.08\""));
        assert!(!is_type_supported("video/webm"));
        assert!(!is_type_supported("audio/webm; codecs=\"opus\""));
        assert!(!is_type_supported("video/mp4; codecs=\"av01.0.05M.08\""));
        assert!(!is_type_supported("video/mp4; codecs=\"vp9\""));
        // HE-AAC: symphonia's AAC decoder rejects it.
        assert!(!is_type_supported("audio/mp4; codecs=\"mp4a.40.5\""));
        // Containers the segment parsers do not speak.
        assert!(!is_type_supported("audio/mpeg"));
        assert!(!is_type_supported("audio/ogg; codecs=\"vorbis\""));
        assert!(!is_type_supported("video/mp4; codecs=\"hvc1.1.6\""));
        assert!(!is_type_supported(""));
        assert!(!is_type_supported("nonsense"));
    }

    #[test]
    fn fmp4_init_and_media_segments_demux() {
        let (init, media) = split_fixture("fmp4-av.mp4");
        let mut sb = SourceBufferState::new("video/mp4; codecs=\"avc1.640028, mp4a.40.2\"")
            .expect("supported");
        let outcome = sb.append(&init).expect("init parses");
        assert!(outcome.init_parsed);
        assert_eq!(sb.tracks.len(), 2, "video + audio tracks");
        let video = sb.video_track().expect("video track");
        assert_eq!(video.codec, MseCodec::H264);
        assert_eq!((video.width, video.height), (160, 90));
        assert!(
            video.parameter_sets_annexb.starts_with(&[0, 0, 0, 1]),
            "SPS/PPS extracted from avcC"
        );
        let audio = sb.audio_track().expect("audio track");
        assert_eq!(audio.codec, MseCodec::Aac);
        assert_eq!(audio.sample_rate, 44100);
        assert_eq!(audio.channels, 2);
        assert!(!audio.codec_private.is_empty(), "ASC from esds");

        let outcome = sb.append(&media).expect("media parses");
        assert!(outcome.samples_added > 40, "samples: {}", outcome.samples_added);
        let buffered = sb.buffered();
        assert_eq!(buffered.len(), 1, "one range: {buffered:?}");
        assert!(buffered[0].0.abs() < 0.1, "starts ~0: {buffered:?}");
        assert!(
            (buffered[0].1 - 2.0).abs() < 0.25,
            "ends ~2s: {buffered:?}"
        );
        let keyframes = sb.samples.iter().filter(|s| s.keyframe).count();
        assert!(keyframes >= 2, "keyframe flags: {keyframes}");
        assert!(sb.samples.iter().all(|s| !s.data.is_empty()));
    }

    #[test]
    fn fmp4_split_appends_at_arbitrary_bytes() {
        let (init, media) = split_fixture("fmp4-av.mp4");
        let mut whole = init.clone();
        whole.extend_from_slice(&media);
        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        // Feed in odd-sized chunks: partial boxes must wait.
        for chunk in whole.chunks(997) {
            sb.append(chunk).expect("chunk appends");
        }
        assert!(sb.init_seen);
        assert!(sb.buffered_end() > 1.75, "buffered {}", sb.buffered_end());
    }

    #[test]
    fn media_before_init_and_garbage_are_errors() {
        let (init, media) = split_fixture("fmp4-av.mp4");
        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        let err = sb.append(&media).unwrap_err();
        assert_eq!(err.name, "InvalidStateError");
        // Recovery: a good init + media still works after.
        sb.append(&init).expect("init after error");
        sb.append(&media).expect("media after error");

        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        let garbage = b"\x00\x00\x00\x10zzzznot a segment at all....";
        assert!(sb.append(garbage).is_err());
    }

    #[test]
    fn remove_and_append_window_and_timestamp_offset() {
        let (init, media) = split_fixture("fmp4-av.mp4");
        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        sb.append(&init).unwrap();
        sb.append(&media).unwrap();
        sb.remove(0.0, 1.0);
        let buffered = sb.buffered();
        assert!(
            buffered.iter().all(|(start, _)| *start >= 0.9),
            "first second removed: {buffered:?}"
        );

        // Timestamp offset shifts placement.
        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        sb.append(&init).unwrap();
        sb.timestamp_offset = 10.0;
        sb.append(&media).unwrap();
        assert!(
            (sb.buffered()[0].0 - 10.0).abs() < 0.1,
            "offset applied: {:?}",
            sb.buffered()
        );

        // Append window drops outside samples.
        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        sb.append(&init).unwrap();
        sb.append_window_start = 1.0;
        sb.append_window_end = 1.5;
        sb.append(&media).unwrap();
        let buffered = sb.buffered();
        assert!(
            buffered.iter().all(|(s, e)| *s >= 0.9 && *e <= 1.6),
            "windowed: {buffered:?}"
        );
    }

    #[test]
    fn sequence_mode_rebases_segments() {
        let (init, media) = split_fixture("fmp4-av.mp4");
        // First media segment only (moof+mdat), appended twice
        // in sequence mode: second copy lands after the first
        // despite identical tfdt timestamps.
        let first_moof_end = {
            let mut at = 0usize;
            let mut boxes = 0;
            loop {
                let size = be_u32(&media, at) as usize;
                at += size;
                boxes += 1;
                if boxes == 2 {
                    break at;
                }
            }
        };
        let segment = &media[..first_moof_end];
        let mut sb = SourceBufferState::new("video/mp4").expect("supported");
        sb.mode = AppendMode::Sequence;
        sb.append(&init).unwrap();
        sb.append(segment).unwrap();
        let first_end = sb.buffered_end();
        assert!(first_end > 0.5 && first_end < 1.5, "first {first_end}");
        sb.append(segment).unwrap();
        let buffered = sb.buffered();
        assert_eq!(buffered.len(), 1, "contiguous: {buffered:?}");
        assert!(
            (buffered[0].1 - first_end * 2.0).abs() < 0.2,
            "rebased end {} vs {}",
            buffered[0].1,
            first_end * 2.0
        );
    }

    #[test]
    fn webm_vp9_opus_demuxes_but_is_not_supported() {
        // Demux-only proof: construct the state directly,
        // bypassing the isTypeSupported gate, and parse the
        // real VP9/Opus fixture. Playback is NOT claimed.
        let (init, media) = split_fixture("webm-vp9-opus.webm");
        let mut sb = SourceBufferState::new("audio/webm; codecs=\"vorbis\"").expect("supported");
        sb.mime_type = "video/webm".to_string(); // demux-only path
        let outcome = sb.append(&init).expect("webm init parses");
        assert!(outcome.init_parsed);
        let video = sb.video_track().expect("vp9 track");
        assert_eq!(video.codec, MseCodec::Vp9);
        assert_eq!((video.width, video.height), (160, 90));
        assert_eq!(sb.audio_track().expect("opus track").codec, MseCodec::Opus);
        let outcome = sb.append(&media).expect("webm media parses");
        assert!(outcome.samples_added > 20, "samples {}", outcome.samples_added);
        assert!(sb.buffered_end() > 1.5, "buffered {}", sb.buffered_end());
        assert!(sb.samples.iter().any(|s| s.keyframe));
        // …and the gate still refuses it.
        assert!(SourceBufferState::new("video/webm; codecs=\"vp9\"").is_err());
    }

    #[test]
    fn webm_vorbis_init_and_media_demux() {
        let (init, media) = split_fixture("webm-vorbis.webm");
        let mut sb =
            SourceBufferState::new("audio/webm; codecs=\"vorbis\"").expect("supported");
        sb.append(&init).expect("init parses");
        let audio = sb.audio_track().expect("vorbis track");
        assert_eq!(audio.codec, MseCodec::Vorbis);
        assert_eq!(audio.sample_rate, 44100);
        assert!(
            vorbis_extra_data(&audio.codec_private).is_some(),
            "ident+setup headers extractable"
        );
        let outcome = sb.append(&media).expect("media parses");
        assert!(outcome.samples_added > 10);
        assert!(sb.buffered_end() > 1.5, "buffered {}", sb.buffered_end());
    }

    #[test]
    fn mse_state_buffered_intersection_and_duration() {
        let (init, media) = split_fixture("fmp4-av.mp4");
        let mut state = MseState::new();
        assert_eq!(state.ready_state, MseReadyState::Closed);
        assert_eq!(state.effective_duration(), None);
        let sb = Rc::new(RefCell::new(
            SourceBufferState::new("video/mp4").expect("supported"),
        ));
        state.buffers.push((1, Rc::clone(&sb)));
        state.ready_state = MseReadyState::Open;
        sb.borrow_mut().append(&init).unwrap();
        sb.borrow_mut().append(&media).unwrap();
        assert_eq!(state.buffered().len(), 1);
        assert_eq!(state.effective_duration(), Some(f64::INFINITY));
        state.duration = Some(2.0);
        assert_eq!(state.effective_duration(), Some(2.0));
        state.duration = None;
        state.ready_state = MseReadyState::Ended;
        let d = state.effective_duration().expect("ended duration");
        assert!((d - 2.0).abs() < 0.25, "ended duration {d}");
    }
}
