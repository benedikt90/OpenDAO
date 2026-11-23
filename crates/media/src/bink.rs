//! RAD Game Tools' Bink video (version 1) decoder.
//!
//! Port of `src/video/bink.cpp` (+ `binkdata.h`, `src/common/{dct,rdft,fft,huffman,bitstream}`
//! and the ITU-R BT.601 conversion of `src/graphics/yuv_to_rgb.cpp`). Bink 2 (`KB2*`) and the
//! untested `BIKb`/`BIKk` revisions are rejected, as in the C++.
//!
//! Frames are returned as planar YUV 4:2:0 (with an optional alpha plane), top-down. The C++
//! converts into a bottom-up surface; the picture is the same, only the storage order differs.

mod audio;
mod bits;
mod dsp;
mod tables;
mod video;

use std::time::Duration;

use aurora::error::format_err;
use aurora::{Error, Result};

use crate::reader::Reader;
use audio::AudioState;
pub use audio::{AudioCodec, AudioTrackInfo};
use bits::BitReader;
use video::VideoTrack;

/// Video flag: the frames carry an alpha plane.
const VIDEO_FLAG_ALPHA: u32 = 0x0010_0000;

/// Stream-level information, from the file header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinkInfo {
    /// The FourCC: `BIKf`, `BIKg`, `BIKh` or `BIKi`.
    pub fourcc: [u8; 4],
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub frame_count: u32,
    pub has_alpha: bool,
    /// One entry per audio track in the file. Only the first is decoded (as in the C++).
    pub audio_tracks: Vec<AudioTrackInfo>,
}

impl BinkInfo {
    /// Frames per second.
    pub fn fps(&self) -> f64 {
        self.fps_num as f64 / self.fps_den as f64
    }
}

/// One decoded video frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Index of the frame in the file.
    pub index: u32,
    /// Presentation time, `index * fps_den / fps_num`.
    pub pts: Duration,
    pub width: u32,
    pub height: u32,
    /// Luma, `width * height` bytes.
    pub y: Vec<u8>,
    /// Chroma, `ceil(width / 2) * ceil(height / 2)` bytes each.
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    /// Alpha, `width * height` bytes, when the stream has an alpha plane.
    pub alpha: Option<Vec<u8>>,
}

impl Frame {
    /// Convert to 8-bit RGBA, row-major, top-down. Opaque unless the stream has alpha.
    pub fn to_rgba(&self) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let cw = w.div_ceil(2);
        let mut out = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let luma = self.y[y * w + x] as i32;
                let c = (y / 2) * cw + x / 2;
                let cb = self.u[c] as usize;
                let cr = self.v[c] as usize;
                let px = &mut out[(y * w + x) * 4..(y * w + x) * 4 + 4];
                px[0] = itu_range(luma + CR_TO_R[cr]);
                px[1] = itu_range(luma + CR_TO_G[cr] + CB_TO_G[cb]);
                px[2] = itu_range(luma + CB_TO_B[cb]);
                if let Some(a) = &self.alpha {
                    px[3] = a[y * w + x];
                }
            }
        }
        out
    }
}

/// Map a luma-plus-chroma value from the ITU-R BT.601 16..235 range to 0..255
/// (`YUVToRGBManager` with `kScaleITU`).
fn itu_range(v: i32) -> u8 {
    if v < 16 {
        0
    } else if v >= 235 {
        255
    } else {
        ((v - 16) * 255 / 219) as u8
    }
}

/// The chroma contributions of `YUVToRGBManager::YUVToRGBManager`: each is the C cast of the
/// scaled chroma difference to `int16_t`, which truncates towards zero.
const fn chroma_table(scale: f64, sign: f64) -> [i32; 256] {
    let mut t = [0i32; 256];
    let mut i = 0;
    while i < 256 {
        let c = i as f64 - 128.0;
        t[i] = (sign * scale * c) as i32;
        i += 1;
    }
    t
}

const CR_TO_R: [i32; 256] = chroma_table(0.419 / 0.299, 1.0);
const CR_TO_G: [i32; 256] = chroma_table(0.299 / 0.419, -1.0);
const CB_TO_G: [i32; 256] = chroma_table(0.114 / 0.331, -1.0);
const CB_TO_B: [i32; 256] = chroma_table(0.587 / 0.331, 1.0);

/// Bounds of one video packet in the file, after skipping the audio packets of the frame.
#[derive(Clone, Copy)]
struct FrameEntry {
    offset: usize,
    size: usize,
}

/// A Bink file, opened and ready to decode frame by frame.
pub struct BinkDecoder {
    data: Vec<u8>,
    info: BinkInfo,
    frames: Vec<FrameEntry>,
    audio: Vec<AudioState>,
    video: VideoTrack,
    next_frame: usize,
    /// The next frame whose audio packet has not been decoded yet.
    audio_next: usize,
}

impl BinkDecoder {
    /// Parse the header and frame index of a Bink file.
    pub fn open(data: Vec<u8>) -> Result<Self> {
        let mut r = Reader::new(&data);
        let id: [u8; 4] = r.take(4)?.try_into().expect("four bytes");
        match &id {
            b"KB2a" | b"KB2d" | b"KB2f" | b"KB2g" | b"KB2h" | b"KB2i" | b"KB2j" | b"KB2k" => {
                return Err(Error::Unsupported(format!(
                    "Bink 2 ({}) is not supported",
                    String::from_utf8_lossy(&id)
                )));
            }
            b"BIKb" | b"BIKk" => {
                return Err(Error::Unsupported(format!(
                    "untested Bink version {}",
                    String::from_utf8_lossy(&id)
                )));
            }
            b"BIKf" | b"BIKg" | b"BIKh" | b"BIKi" => {}
            _ => {
                return format_err(format!(
                    "unknown Bink FourCC {:?}",
                    String::from_utf8_lossy(&id)
                ))
            }
        }

        let file_size = r.u32_le()? as usize + 8;
        let frame_count = r.u32_le()?;
        let largest_frame = r.u32_le()? as usize;
        if largest_frame > file_size {
            return format_err("Bink: largest frame size greater than file size");
        }
        r.skip(4)?;

        let width = r.u32_le()?;
        let height = r.u32_le()?;
        let fps_num = r.u32_le()?;
        let fps_den = r.u32_le()?;
        if fps_num == 0 || fps_den == 0 {
            return format_err(format!("Bink: invalid FPS ({fps_num}/{fps_den})"));
        }
        if width == 0 || height == 0 || frame_count == 0 {
            return format_err("Bink: empty video");
        }
        let video_flags = r.u32_le()?;

        let audio_count = r.u32_le()? as usize;
        let mut audio = Vec::with_capacity(audio_count);
        let mut audio_tracks = Vec::with_capacity(audio_count);
        if audio_count > 0 {
            r.skip(4 * audio_count)?;
            let mut headers = Vec::with_capacity(audio_count);
            for _ in 0..audio_count {
                let sample_rate = r.u16_le()?;
                let flags = r.u16_le()?;
                headers.push((sample_rate, flags));
            }
            r.skip(4 * audio_count)?;
            for (sample_rate, flags) in headers {
                let state = AudioState::new(sample_rate as u32, flags)?;
                audio_tracks.push(state.track_info(sample_rate as u32));
                audio.push(state);
            }
        }

        // Frame offsets. The low bit of each is the key-frame flag.
        let mut offsets = Vec::with_capacity(frame_count as usize);
        for _ in 0..frame_count {
            offsets.push(r.u32_le()? as usize & !1);
        }
        let mut frames = Vec::with_capacity(offsets.len());
        for (i, &offset) in offsets.iter().enumerate() {
            let end = match offsets.get(i + 1) {
                Some(&next) => next,
                None => data.len(),
            };
            let Some(size) = end.checked_sub(offset) else {
                return format_err(format!("Bink: frame {i} offsets go backwards"));
            };
            frames.push(FrameEntry { offset, size });
        }

        let fourcc = id;
        let has_alpha = video_flags & VIDEO_FLAG_ALPHA != 0;
        let swap_planes = matches!(&fourcc, b"BIKh" | b"BIKi");
        let video = VideoTrack::new(width, height, swap_planes, has_alpha, fourcc);

        let info = BinkInfo {
            fourcc,
            width,
            height,
            fps_num,
            fps_den,
            frame_count,
            has_alpha,
            audio_tracks,
        };

        Ok(BinkDecoder {
            data,
            info,
            frames,
            audio,
            video,
            next_frame: 0,
            audio_next: 0,
        })
    }

    pub fn info(&self) -> &BinkInfo {
        &self.info
    }

    /// Decode the next video frame, or `None` after the last one.
    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        let index = self.next_frame;
        let Some(&entry) = self.frames.get(index) else {
            return Ok(None);
        };

        let (start, end) = self.video_packet_range(entry)?;
        let mut bits = BitReader::new(&self.data[start..end]);
        let planes = self.video.decode_frame(&mut bits)?;
        self.next_frame += 1;

        Ok(Some(Frame {
            index: index as u32,
            pts: frame_time(index as u64, self.info.fps_num, self.info.fps_den),
            width: self.info.width,
            height: self.info.height,
            y: planes.y,
            u: planes.u,
            v: planes.v,
            alpha: planes.alpha,
        }))
    }

    /// Interleaved 16-bit PCM of the first audio track, for the audio packet of `frame`.
    ///
    /// Audio decoding is stateful (overlap-add), so frames must be requested in order; a
    /// request for a frame skips over (and decodes) any earlier packets not yet taken. Returns
    /// an empty vector when the stream has no audio or the frame has no audio packet.
    pub fn audio_for_frame(&mut self, frame: usize) -> Result<Vec<i16>> {
        if self.audio.is_empty() || frame >= self.frames.len() {
            return Ok(Vec::new());
        }
        if frame < self.audio_next {
            return format_err(format!(
                "Bink: audio for frame {frame} was already consumed"
            ));
        }

        let mut pcm = Vec::new();
        while self.audio_next <= frame {
            let index = self.audio_next;
            pcm = match self.audio_packet(self.frames[index])? {
                Some((start, end)) => {
                    // The packet starts with a 32-bit sample count, then the coded blocks.
                    let mut bits = BitReader::new(&self.data[start + 4..end]);
                    self.audio[0].decode_packet(&mut bits)?
                }
                None => Vec::new(),
            };
            self.audio_next += 1;
        }
        Ok(pcm)
    }

    /// The bytes of a frame's video packet: everything after its audio packets.
    fn video_packet_range(&self, entry: FrameEntry) -> Result<(usize, usize)> {
        let end = entry.offset + entry.size;
        let mut pos = entry.offset;
        for _ in 0..self.info.audio_tracks.len() {
            let len = self.read_u32(pos, end)?;
            pos += 4;
            if len > end - pos {
                return format_err("Bink: audio packet too big for the frame");
            }
            pos += len;
        }
        Ok((pos, end))
    }

    /// The payload range of the first audio track's packet in a frame, or `None` if the
    /// packet is too short to hold any data.
    fn audio_packet(&self, entry: FrameEntry) -> Result<Option<(usize, usize)>> {
        let end = entry.offset + entry.size;
        let mut pos = entry.offset;
        let mut len = 0usize;
        for track in 0..self.info.audio_tracks.len() {
            len = self.read_u32(pos, end)?;
            pos += 4;
            if len > end - pos {
                return format_err("Bink: audio packet too big for the frame");
            }
            if track == 0 {
                break;
            }
            pos += len;
        }
        if len < 4 {
            return Ok(None);
        }
        Ok(Some((pos, pos + len)))
    }

    fn read_u32(&self, pos: usize, end: usize) -> Result<usize> {
        match self.data.get(pos..pos + 4) {
            Some(b) if pos + 4 <= end => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize),
            _ => format_err("Bink: truncated frame"),
        }
    }
}

/// Presentation time of frame `index` at `num / den` frames per second.
fn frame_time(index: u64, num: u32, den: u32) -> Duration {
    let nanos = index as u128 * den as u128 * 1_000_000_000 / num as u128;
    Duration::from_nanos(nanos as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itu_range_maps_limited_range_to_full() {
        assert_eq!(itu_range(0), 0);
        assert_eq!(itu_range(15), 0);
        assert_eq!(itu_range(16), 0);
        assert_eq!(itu_range(235), 255);
        assert_eq!(itu_range(300), 255);
        // (128 - 16) * 255 / 219 == 130
        assert_eq!(itu_range(128), 130);
    }

    #[test]
    fn chroma_tables_truncate_like_the_c_cast() {
        // CR = 1 (v = 129): 1.402... truncates to 1; CR = -1 truncates to -1 (towards zero).
        assert_eq!(CR_TO_R[129], 1);
        assert_eq!(CR_TO_R[127], -1);
        // 0.587 / 0.331 * 127 = 225.2..., so the blue term truncates to 225.
        assert_eq!(CB_TO_B[255], 225);
        assert_eq!(CB_TO_B[128], 0);
    }

    #[test]
    fn grey_frame_converts_to_grey_rgba() {
        let frame = Frame {
            index: 0,
            pts: Duration::ZERO,
            width: 2,
            height: 2,
            y: vec![128; 4],
            u: vec![128],
            v: vec![128],
            alpha: None,
        };
        let rgba = frame.to_rgba();
        assert_eq!(rgba.len(), 16);
        for px in rgba.chunks(4) {
            assert_eq!(px, [130, 130, 130, 255]);
        }
    }

    #[test]
    fn frame_time_is_exact_for_fractional_rates() {
        assert_eq!(frame_time(30, 30, 1), Duration::from_secs(1));
        assert_eq!(frame_time(1, 30000, 1001), Duration::from_nanos(33_366_666));
    }

    #[test]
    fn rejects_bink2_and_unknown_fourcc() {
        let err = BinkDecoder::open(b"KB2fxxxxxxxxxxxxxxxx".to_vec())
            .err()
            .unwrap();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
        let err = BinkDecoder::open(b"NOPEtrailing-bytes-here".to_vec())
            .err()
            .unwrap();
        assert!(matches!(err, Error::Format(_)), "{err}");
    }

    /// Decode every frame and audio packet of every `.bik` under `$DAO_PATH` (default: the
    /// Whisky bottle), dumping frame 0 and a middle frame of each as PNG into the temp dir.
    #[test]
    #[ignore = "needs Dragon Age: Origins; set DAO_PATH"]
    fn decodes_all_dao_bik_files() {
        let default = format!(
            "{}/Library/Containers/com.franke.Whisky/Bottles/REDACTED-BOTTLE-ID/drive_c/GOG Games/Dragon Age Origins",
            std::env::var("HOME").unwrap_or_default()
        );
        let root = std::path::PathBuf::from(std::env::var("DAO_PATH").unwrap_or(default));
        let files = crate::reader::files_with_extension(&root, "bik");
        assert!(!files.is_empty(), "no .bik files under {}", root.display());

        let out_dir = std::env::temp_dir().join("origins_engine-bink-test");
        std::fs::create_dir_all(&out_dir).unwrap();

        let mut total_frames = 0usize;
        for path in &files {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let data = std::fs::read(path).unwrap();
            let mut dec = BinkDecoder::open(data)
                .unwrap_or_else(|e| panic!("{}: open failed: {e}", path.display()));
            let info = dec.info().clone();
            let middle = info.frame_count / 2;
            eprintln!(
                "{name}: {}x{} {:.3} fps, {} frames, alpha={}, audio={:?}",
                info.width,
                info.height,
                info.fps(),
                info.frame_count,
                info.has_alpha,
                info.audio_tracks
            );

            let mut count = 0u32;
            while let Some(frame) = dec
                .next_frame()
                .unwrap_or_else(|e| panic!("{}: frame {count} failed: {e}", path.display()))
            {
                if frame.index == 0 || frame.index == middle {
                    let rgba = frame.to_rgba();
                    let img = image::RgbaImage::from_raw(frame.width, frame.height, rgba)
                        .expect("RGBA buffer size");
                    let out = out_dir.join(format!("{name}-{:04}.png", frame.index));
                    img.save(&out).unwrap();
                    eprintln!("  wrote {}", out.display());
                }
                count += 1;
            }
            assert_eq!(count, info.frame_count, "{name}: frame count");

            let mut audio_samples = 0usize;
            for i in 0..info.frame_count as usize {
                let pcm = dec
                    .audio_for_frame(i)
                    .unwrap_or_else(|e| panic!("{}: audio packet {i} failed: {e}", path.display()));
                audio_samples += pcm.len();
            }
            eprintln!("  {count} frames, {audio_samples} audio samples");
            total_frames += count as usize;
        }
        eprintln!("{} files, {total_frames} frames decoded", files.len());
    }
}
