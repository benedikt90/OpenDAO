//! Bink audio: DCT and RDFT coded blocks, overlap-added into interleaved 16-bit PCM.
//!
//! Port of `Bink::BinkAudioTrack` and `Bink::initAudioTrack` in `src/video/bink.cpp`.

use aurora::error::format_err;
use aurora::Result;

use super::bits::BitReader;
use super::dsp::{Dct, Rdft, RdftKind};
use super::tables::CRITICAL_FREQS;

const FLAG_DCT: u16 = 0x1000;
const FLAG_STEREO: u16 = 0x2000;

/// Coded-block transform of an audio track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Dct,
    Rdft,
}

/// Static description of one audio track, as stored in the file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioTrackInfo {
    /// Sample rate in Hz (per channel).
    pub sample_rate: u32,
    /// Interleaved channel count of the output PCM.
    pub channels: u8,
    pub codec: AudioCodec,
}

/// `0.066399999 / log10(M_E)`: the band quantiser step, in the exponent of `expf`.
#[allow(clippy::excessive_precision)]
const LOG_E_BASE_STEP: f32 = 0.15289164787221953823;

/// `RLE_LENGTH_TAB` of the C++ decoder.
const RLE_LENGTH_TAB: [u32; 16] = [2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16, 32, 64];

/// Decoder state for one audio track.
pub(super) struct AudioState {
    codec: AudioCodec,
    /// Channels in the coded data. RDFT stereo is coded as one interleaved channel.
    coded_channels: usize,
    /// Channels in the output PCM.
    out_channels: usize,
    frame_len: usize,
    overlap_len: usize,
    /// Output samples per block, interleaved.
    block_size: usize,
    root: f32,
    band_count: usize,
    bands: Vec<u32>,
    first: bool,
    /// Per coded channel, `frame_len` coefficients each.
    coeffs: Vec<f32>,
    /// Overlap samples carried into the next block, interleaved.
    prev_coeffs: Vec<i16>,
    dct: Option<Dct>,
    rdft: Option<Rdft>,
}

impl AudioState {
    /// Set up a track from its header sample rate and flags (C++ `initAudioTrack`).
    pub fn new(sample_rate: u32, flags: u16) -> Result<Self> {
        if sample_rate == 0 {
            return format_err("Bink: audio track with zero sample rate");
        }
        let mut channels = if flags & FLAG_STEREO != 0 { 2 } else { 1 };
        let codec = if flags & FLAG_DCT != 0 {
            AudioCodec::Dct
        } else {
            AudioCodec::Rdft
        };

        let mut frame_len_bits = if sample_rate < 22050 {
            9
        } else if sample_rate < 44100 {
            10
        } else {
            11
        };
        let mut frame_len = 1usize << frame_len_bits;
        let out_channels = channels;
        let mut rate = sample_rate;

        if codec == AudioCodec::Rdft {
            // RDFT audio already interleaves the samples; treat the pair as one channel.
            if channels == 2 {
                frame_len_bits += 1;
            }
            rate *= channels as u32;
            frame_len *= channels;
            channels = 1;
        }

        let overlap_len = frame_len / 16;
        let block_size = (frame_len - overlap_len) * channels;
        let root = (2.0 / (frame_len as f64).sqrt()) as f32;

        let rate_half = rate.div_ceil(2);
        // The band count is the first critical band that reaches the Nyquist frequency.
        let mut band_count = 1usize;
        while band_count < 25 && rate_half > CRITICAL_FREQS[band_count - 1] as u32 {
            band_count += 1;
        }

        let mut bands = vec![0u32; band_count + 1];
        bands[0] = 1;
        for i in 1..band_count {
            bands[i] = CRITICAL_FREQS[i - 1] as u32 * (frame_len as u32 / 2) / rate_half;
        }
        bands[band_count] = frame_len as u32 / 2;

        let (dct, rdft) = match codec {
            AudioCodec::Dct => (Some(Dct::new(frame_len_bits)), None),
            AudioCodec::Rdft => (None, Some(Rdft::new(frame_len_bits, RdftKind::DftC2R))),
        };

        Ok(AudioState {
            codec,
            coded_channels: channels,
            out_channels,
            frame_len,
            overlap_len,
            block_size,
            root,
            band_count,
            bands,
            first: true,
            coeffs: vec![0.0; channels * frame_len],
            prev_coeffs: vec![0; overlap_len * channels],
            dct,
            rdft,
        })
    }

    /// The public description of this track.
    pub fn track_info(&self, sample_rate: u32) -> AudioTrackInfo {
        AudioTrackInfo {
            sample_rate,
            channels: self.out_channels as u8,
            codec: self.codec,
        }
    }

    /// Decode one audio packet: a sequence of 32-bit aligned blocks. Returns the interleaved
    /// PCM of all its blocks.
    pub fn decode_packet(&mut self, bits: &mut BitReader) -> Result<Vec<i16>> {
        let mut pcm = Vec::new();
        while bits.pos() < bits.size() {
            let block = self.audio_block(bits)?;
            pcm.extend_from_slice(&block[..self.block_size]);
            bits.align32()?;
        }
        Ok(pcm)
    }

    /// Decode one block and overlap-add it with the previous one (C++ `audioBlock`).
    fn audio_block(&mut self, bits: &mut BitReader) -> Result<Vec<i16>> {
        match self.codec {
            AudioCodec::Dct => self.audio_block_dct(bits)?,
            AudioCodec::Rdft => self.audio_block_rdft(bits)?,
        }

        let mut out = vec![0i16; self.frame_len * self.coded_channels];
        for c in 0..self.coded_channels {
            for i in 0..self.frame_len {
                out[i * self.coded_channels + c] =
                    float_to_i16(self.coeffs[c * self.frame_len + i]);
            }
        }

        if !self.first {
            let count = self.overlap_len * self.coded_channels;
            let shift = 31 - (count as u32).leading_zeros();
            for (i, sample) in out.iter_mut().enumerate().take(count) {
                let prev = self.prev_coeffs[i] as i32;
                let cur = *sample as i32;
                *sample = ((prev * (count - i) as i32 + cur * i as i32) >> shift) as i16;
            }
        }

        let n = self.overlap_len * self.coded_channels;
        let start = self.block_size;
        self.prev_coeffs[..n].copy_from_slice(&out[start..start + n]);
        self.first = false;
        Ok(out)
    }

    fn audio_block_dct(&mut self, bits: &mut BitReader) -> Result<()> {
        bits.skip(2)?;
        let frame_len = self.frame_len;
        for c in 0..self.coded_channels {
            self.read_coeffs(bits, c)?;
            let coeffs = &mut self.coeffs[c * frame_len..(c + 1) * frame_len];
            coeffs[0] /= 0.5;
            self.dct.as_ref().expect("DCT state").calc(coeffs);
            for v in coeffs.iter_mut() {
                *v *= frame_len as f32 / 2.0;
            }
        }
        Ok(())
    }

    fn audio_block_rdft(&mut self, bits: &mut BitReader) -> Result<()> {
        let frame_len = self.frame_len;
        for c in 0..self.coded_channels {
            self.read_coeffs(bits, c)?;
            let coeffs = &mut self.coeffs[c * frame_len..(c + 1) * frame_len];
            self.rdft.as_ref().expect("RDFT state").calc(coeffs);
        }
        Ok(())
    }

    /// A float as 5-bit exponent, 23-bit mantissa and sign (C++ `getFloat`).
    fn get_float(bits: &mut BitReader) -> Result<f32> {
        let power = bits.bits(5)? as i32;
        let mantissa = bits.bits(23)? as f32;
        let mut f = mantissa * 2f32.powi(power - 23);
        if bits.bit()? == 1 {
            f = -f;
        }
        Ok(f)
    }

    /// Read the quantised coefficients of one channel into `self.coeffs`.
    fn read_coeffs(&mut self, bits: &mut BitReader, channel: usize) -> Result<()> {
        let frame_len = self.frame_len;
        let root = self.root;
        let coeffs = &mut self.coeffs[channel * frame_len..(channel + 1) * frame_len];

        coeffs[0] = Self::get_float(bits)? * root;
        coeffs[1] = Self::get_float(bits)? * root;

        let mut quant = [0f32; 25];
        for q in quant.iter_mut().take(self.band_count) {
            let value = bits.bits(8)?.min(95);
            *q = (value as f32 * LOG_E_BASE_STEP).exp() * root;
        }

        let bands = &self.bands;
        let mut q = 0f32;
        // bands[0] is 1, so the C++ "find band" loop never advances here.
        let mut k = 0usize;

        let mut i = 2usize;
        while i < frame_len {
            let mut j = if bits.bit()? == 1 {
                i + RLE_LENGTH_TAB[bits.bits(4)? as usize] as usize * 8
            } else {
                i + 8
            };
            j = j.min(frame_len);

            let width = bits.bits(4)?;
            if width == 0 {
                coeffs[i..j].fill(0.0);
                i = j;
                while (bands[k] as usize) * 2 < i {
                    q = quant[k];
                    k += 1;
                }
            } else {
                while i < j {
                    if (bands[k] as usize) * 2 == i {
                        q = quant[k];
                        k += 1;
                    }
                    let coeff = bits.bits(width)?;
                    coeffs[i] = if coeff == 0 {
                        0.0
                    } else if bits.bit()? == 1 {
                        -q * coeff as f32
                    } else {
                        q * coeff as f32
                    };
                    i += 1;
                }
            }
        }
        Ok(())
    }
}

/// Round to nearest and saturate to 16 bits (`Sound::floatToInt16`).
fn float_to_i16(v: f32) -> i16 {
    let r = (v as f64 + 0.5).floor();
    r.clamp(-32768.0, 32767.0) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_to_i16_rounds_and_saturates() {
        assert_eq!(float_to_i16(1.4), 1);
        assert_eq!(float_to_i16(1.5), 2);
        assert_eq!(float_to_i16(-1.5), -1);
        assert_eq!(float_to_i16(1.0e9), 32767);
        assert_eq!(float_to_i16(-1.0e9), -32768);
    }

    #[test]
    fn band_layout_for_44k_stereo_dct() {
        // 44100 is not below 44100, so the frame is 2^11 samples.
        let st = AudioState::new(44100, FLAG_DCT | FLAG_STEREO).unwrap();
        assert_eq!(st.frame_len, 2048);
        assert_eq!(st.coded_channels, 2);
        assert_eq!(st.out_channels, 2);
        assert_eq!(st.overlap_len, 128);
        assert_eq!(st.block_size, (2048 - 128) * 2);
        assert_eq!(st.bands[0], 1);
        assert_eq!(st.bands[st.band_count], 1024);
    }

    #[test]
    fn rdft_stereo_is_coded_as_one_interleaved_channel() {
        let st = AudioState::new(22050, FLAG_STEREO).unwrap();
        // 22050 Hz selects 2^10 coefficients; the pair is coded interleaved at twice the rate.
        assert_eq!(st.coded_channels, 1);
        assert_eq!(st.out_channels, 2);
        assert_eq!(st.frame_len, 2048);
    }
}
