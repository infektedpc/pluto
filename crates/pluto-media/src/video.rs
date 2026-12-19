//! H.264 video decoding + encoding via openh264.
//!
//! One [`H264Decoder`] owns one video stream. Feed it Annex B
//! access units (see [`crate::demux::avcc_to_annexb`] for the
//! MP4 conversion); it hands back [`pluto_ipc::VideoFrame`]s
//! in YUV420 — the same planes the transport channel carries
//! (see `pluto-ipc`'s `VideoFrame` docs for why YUV, not
//! RGBA). The decoder may buffer a few frames before emitting
//! one (B-frame reordering is not used by the fixture, but the
//! API assumes it); call [`H264Decoder::flush`] at end of
//! stream to drain the remainder.
//!
//! The caller supplies `origin_clean` per frame (see the
//! crate-level tainting policy): same-origin or `data:` is
//! clean, cross-origin is clean only when its fetch was
//! CORS-approved.

use crate::MediaError;
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use pluto_ipc::VideoFrame;

/// An H.264 decoder for one video stream.
pub struct H264Decoder {
    inner: Decoder,
    next_frame_id: u64,
}

impl H264Decoder {
    /// Create a decoder. The `source` feature builds Cisco's
    /// library from the vendored C++ in `openh264-sys2`, so no
    /// download happens here; the first build compiles it.
    pub fn new() -> Result<Self, MediaError> {
        let inner = Decoder::with_api_config(
            openh264::OpenH264API::from_source(),
            DecoderConfig::new().flush_after_decode(Flush::NoFlush),
        )?;
        Ok(Self {
            inner,
            next_frame_id: 0,
        })
    }

    /// Feed one Annex B access unit (one MP4 sample, converted,
    /// with SPS/PPS prepended before the first sample and each
    /// keyframe). Returns a decoded frame when the decoder has
    /// one ready, or `Ok(None)` while it is still buffering.
    pub fn decode(
        &mut self,
        annexb: &[u8],
        element_id: u64,
        pts_ms: f64,
        duration_ms: f64,
        origin_clean: bool,
    ) -> Result<Option<VideoFrame>, MediaError> {
        let decoded = self.inner.decode(annexb)?;
        let Some(yuv) = decoded else {
            return Ok(None);
        };
        let frame_id = self.next_frame_id;
        self.next_frame_id += 1;
        Ok(Some(to_frame(
            &yuv,
            element_id,
            frame_id,
            pts_ms,
            duration_ms,
            origin_clean,
        )))
    }

    /// Drain frames the decoder still holds at end of stream.
    pub fn flush(
        &mut self,
        element_id: u64,
        pts_ms: f64,
        duration_ms: f64,
        origin_clean: bool,
    ) -> Result<Vec<VideoFrame>, MediaError> {
        let decoded = self.inner.flush_remaining()?;
        // The decoded frames borrow `self.inner`, so the
        // conversion runs on a local counter, not `&mut self`.
        let mut frame_id = self.next_frame_id;
        let frames: Vec<VideoFrame> = decoded
            .iter()
            .map(|yuv| {
                let frame = to_frame(yuv, element_id, frame_id, pts_ms, duration_ms, origin_clean);
                frame_id += 1;
                frame
            })
            .collect();
        self.next_frame_id = frame_id;
        Ok(frames)
    }
}

/// Convert one decoded YUV picture into a [`VideoFrame`].
/// A free function (not a method) so the caller's borrow of
/// the decoder can stay alive while frames are converted.
fn to_frame(
    yuv: &openh264::decoder::DecodedYUV,
    element_id: u64,
    frame_id: u64,
    pts_ms: f64,
    duration_ms: f64,
    origin_clean: bool,
) -> VideoFrame {
    let (width, height) = yuv.dimensions();
    let (y_stride, u_stride, v_stride) = yuv.strides();
    // openh264's chroma planes share a stride; `VideoFrame`
    // carries one `uv_stride` for both. If a future decoder
    // ever split them, the struct needs the second field back.
    debug_assert_eq!(u_stride, v_stride, "openh264 u/v strides match");
    VideoFrame {
        element_id,
        frame_id,
        width: width as u32,
        height: height as u32,
        pts_ms,
        duration_ms,
        y: yuv.y().to_vec(),
        u: yuv.u().to_vec(),
        v: yuv.v().to_vec(),
        y_stride: y_stride as u32,
        uv_stride: u_stride as u32,
        origin_clean,
    }
}

/// One encoded access unit: Annex B bytes (SPS/PPS ride
/// with keyframes) plus whether it is a keyframe.
pub struct EncodedAccessUnit {
    pub annexb: Vec<u8>,
    pub keyframe: bool,
}

/// An H.264 encoder for one video stream (round R19
/// WebCodecs: the host codec behind `VideoEncoder`
/// avc1 configs — openh264 was already in the tree for
/// decoding, its encoder is the same vendored library).
/// Input is I420 planes at the configured dimensions
/// (even width/height, the 4:2:0 constraint); output is
/// Annex B. No other video codec exists in this tree
/// (VP8/VP9/AV1/HEVC have no encoder here), and the JS
/// family reports those configs unsupported honestly.
pub struct H264Encoder {
    inner: openh264::encoder::Encoder,
    width: usize,
    height: usize,
}

impl H264Encoder {
    pub fn new(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        framerate: f32,
    ) -> Result<Self, MediaError> {
        if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
            return Err(MediaError::Unsupported(format!(
                "h264 encoder dimensions must be even and non-zero, got {width}x{height}"
            )));
        }
        let mut config = openh264::encoder::EncoderConfig::new().skip_frames(false);
        if bitrate_bps > 0 {
            config = config
                .bitrate(openh264::encoder::BitRate::from_bps(bitrate_bps))
                .rate_control_mode(openh264::encoder::RateControlMode::Bitrate);
        }
        if framerate > 0.0 {
            config = config.max_frame_rate(openh264::encoder::FrameRate::from_hz(framerate));
        }
        let inner = openh264::encoder::Encoder::with_api_config(
            openh264::OpenH264API::from_source(),
            config,
        )?;
        Ok(Self {
            inner,
            width: width as usize,
            height: height as usize,
        })
    }

    /// Encode one I420 frame. `i420` is the packed planes
    /// (Y `w*h`, then U and V `(w/2)*(h/2)` each, no
    /// stride padding). `keyframe` forces an IDR.
    pub fn encode_i420(
        &mut self,
        i420: &[u8],
        keyframe: bool,
    ) -> Result<EncodedAccessUnit, MediaError> {
        let (w, h) = (self.width, self.height);
        let y_len = w * h;
        let uv_len = (w / 2) * (h / 2);
        if i420.len() < y_len + 2 * uv_len {
            return Err(MediaError::Decode(format!(
                "i420 frame too small: {} bytes for {w}x{h}",
                i420.len()
            )));
        }
        if keyframe {
            self.inner.force_intra_frame();
        }
        let yuv = openh264::formats::YUVSlices::new(
            (
                &i420[..y_len],
                &i420[y_len..y_len + uv_len],
                &i420[y_len + uv_len..y_len + 2 * uv_len],
            ),
            (w, h),
            (w, w / 2, w / 2),
        );
        let stream = self.inner.encode(&yuv)?;
        let annexb = stream.to_vec();
        // Keyframe = an IDR slice NAL (type 5) is present.
        let key = annexb
            .windows(4)
            .any(|win| win[0] == 0 && win[1] == 0 && win[2] == 0 && win[3] == 1)
            && annexb
                .windows(5)
                .any(|win| win[..4] == [0, 0, 0, 1] && win[4] & 0x1f == 5);
        Ok(EncodedAccessUnit {
            annexb,
            keyframe: key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::{Mp4Demux, avcc_to_annexb};

    #[test]
    fn bbb_mp4_decodes_to_640x360_yuv_frames() {
        let bytes = crate::fixture_bytes("bbb-360-10s.mp4");
        let mut demux = Mp4Demux::open(bytes).expect("mp4 parses");
        let track = demux.video_track().expect("h264 video track");
        let prefix = demux
            .parameter_sets_annexb(track.track_id)
            .expect("sps/pps present");
        let mut decoder = H264Decoder::new().expect("decoder creates");

        let mut decoded = 0u32;
        let mut first: Option<VideoFrame> = None;
        // Decode the first 30 samples (~1 s): enough to prove
        // the real decoder works end-to-end on a real file.
        for sample_id in 1..=30 {
            let Some(sample) = demux
                .read_video_sample(track.track_id, sample_id)
                .expect("sample reads")
            else {
                continue;
            };
            let mut annexb = Vec::new();
            if sample.is_sync {
                annexb.extend_from_slice(&prefix);
            }
            avcc_to_annexb(&sample.bytes, &mut annexb).expect("sample converts");
            if let Some(frame) = decoder
                .decode(&annexb, 1, sample.pts_ms, sample.duration_ms, true)
                .expect("decode succeeds")
            {
                if first.is_none() {
                    first = Some(frame);
                }
                decoded += 1;
            }
        }
        let flushed = decoder
            .flush(1, 1000.0, 40.0, true)
            .expect("flush succeeds");
        decoded += flushed.len() as u32;

        assert!(decoded > 0, "at least one real frame decoded");
        let frame = first.expect("a first frame exists");
        assert_eq!(frame.width, 640);
        assert_eq!(frame.height, 360);
        assert_eq!(
            frame.y.len(),
            frame.height as usize * frame.y_stride as usize
        );
        assert_eq!(
            frame.u.len(),
            (frame.height as usize / 2) * frame.uv_stride as usize
        );
        assert_eq!(
            frame.v.len(),
            (frame.height as usize / 2) * frame.uv_stride as usize
        );
        assert_eq!(
            frame.payload_bytes(),
            frame.y.len() + frame.u.len() + frame.v.len()
        );
        assert!(frame.origin_clean, "fixture is same-origin");
    }

    #[test]
    fn h264_encoder_round_trips_through_decoder() {
        // R19 WebCodecs host proof: encode solid I420
        // frames, decode them back, luma survives.
        let (w, h) = (64u32, 48u32);
        let mut encoder = H264Encoder::new(w, h, 500_000, 30.0).expect("encoder creates");
        let y_len = (w * h) as usize;
        let uv_len = ((w / 2) * (h / 2)) as usize;
        let mut i420 = vec![128u8; y_len + 2 * uv_len];
        i420[..y_len].fill(200);
        let first = encoder.encode_i420(&i420, true).expect("keyframe encodes");
        assert!(first.keyframe, "first frame is a keyframe");
        assert!(!first.annexb.is_empty());
        let second = encoder.encode_i420(&i420, false).expect("delta encodes");
        assert!(!second.annexb.is_empty());
        let mut decoder = H264Decoder::new().expect("decoder creates");
        let mut frames = Vec::new();
        for unit in [&first, &second] {
            if let Some(frame) = decoder
                .decode(&unit.annexb, 1, 0.0, 33.0, true)
                .expect("decode succeeds")
            {
                frames.push(frame);
            }
        }
        frames.extend(decoder.flush(1, 66.0, 33.0, true).expect("flush"));
        assert!(!frames.is_empty(), "at least one frame decoded");
        let frame = &frames[0];
        assert_eq!((frame.width, frame.height), (w, h));
        let center = frame.y[(h as usize / 2) * frame.y_stride as usize + w as usize / 2];
        assert!(
            (i32::from(center) - 200).abs() <= 12,
            "decoded luma {center} near encoded 200"
        );
        assert!(
            H264Encoder::new(63, 48, 0, 0.0).is_err(),
            "odd width rejected"
        );
    }
}
