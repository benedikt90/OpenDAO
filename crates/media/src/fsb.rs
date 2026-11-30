//! FMOD sample banks (FSB4), as used by Dragon Age: Origins. Port of src/sound/fmodsamplebank.cpp.
//!
//! Only version 4 is supported. MP3 samples are decoded with symphonia and MS IMA ADPCM
//! samples with the decoder in this module. Other codecs are listed as
//! `SampleFormat::Unknown` and fail to decode.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;

use aurora::error::format_err;
use aurora::{Error, Result};
use byteorder::{ByteOrder, LittleEndian};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::mixer::PcmStream;
use crate::reader::{fixed_str, Reader};

const MAGIC: &[u8; 4] = b"FSB4";
/// Size of the fixed file header. Sample headers follow it directly.
const HEADER_SIZE: usize = 48;
/// Smallest per-sample header record, including its own u16 size field.
const MIN_SAMPLE_HEADER_SIZE: usize = 80;
/// Fixed width of the name in a full FSB4 sample header.
pub const SAMPLE_NAME_BYTES: usize = 30;
/// Header flag: sample headers after the first only carry length and size.
const HEADER_FLAG_SIMPLE_INFO: u32 = 0x2;
const SAMPLE_FLAG_MP3: u32 = 0x200;
const SAMPLE_FLAG_IMA_ADPCM: u32 = 0x400000;

/// Codec of a sample, from its FMOD mode flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    Mp3,
    ImaAdpcm,
    /// Any other codec, with the raw sample flags.
    Unknown(u32),
}

/// One entry of the sample table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsbSample {
    pub name: String,
    pub format: SampleFormat,
    /// Default playback rate in Hz.
    pub frequency: u32,
    pub channels: u16,
    /// Length in sample frames (one frame holds one sample per channel).
    pub length: u32,
    pub loop_start: u32,
    pub loop_end: u32,
    /// Byte range of the encoded data within the bank payload.
    offset: usize,
    size: usize,
}

/// Decoded audio: interleaved 16-bit PCM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcmBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

/// A parsed FSB4 file.
#[derive(Debug, Clone)]
pub struct FsbBank {
    samples: Vec<FsbSample>,
    /// Encoded sample data, starting right after the sample headers.
    payload: Vec<u8>,
}

impl FsbBank {
    /// Parse the header and sample table. Sample data is kept and decoded on demand.
    pub fn parse(data: &[u8]) -> Result<FsbBank> {
        let (samples, payload_start) = read_table(data, data.len())?;
        Ok(FsbBank {
            samples,
            payload: data[payload_start..].to_vec(),
        })
    }

    pub fn samples(&self) -> &[FsbSample] {
        &self.samples
    }

    /// Bytes of the encoded sample data the bank keeps.
    pub fn payload_bytes(&self) -> usize {
        self.payload.len()
    }

    /// Index of the first sample with this exact name.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.samples.iter().position(|s| s.name == name)
    }

    /// Decode sample `index` to interleaved 16-bit PCM.
    pub fn decode(&self, index: usize) -> Result<PcmBuffer> {
        let sample = self
            .samples
            .get(index)
            .ok_or_else(|| Error::NotFound(format!("FSB sample index {index}")))?;
        let data = &self.payload[sample.offset..sample.offset + sample.size];
        sample.decode_payload(data)
    }
}

impl FsbSample {
    fn decode_payload(&self, data: &[u8]) -> Result<PcmBuffer> {
        match self.format {
            SampleFormat::Mp3 => decode_mp3(data),
            SampleFormat::ImaAdpcm => Ok(PcmBuffer {
                sample_rate: self.frequency,
                channels: self.channels,
                samples: decode_ima_adpcm(data, self.channels as usize, self.length as usize)?,
            }),
            SampleFormat::Unknown(flags) => Err(Error::Unsupported(format!(
                "FSB sample \"{}\" uses unsupported codec flags {flags:#x}",
                self.name
            ))),
        }
    }
}

/// The sample table of an FSB4 file without its sample data. Parsing copies nothing from the
/// file, so a bank can be indexed, and one sample read out with [`FsbTable::encoded`], without
/// holding the whole bank in memory.
#[derive(Debug, Clone)]
pub struct FsbTable {
    samples: Vec<FsbSample>,
    payload_start: usize,
}

impl FsbTable {
    /// Parse the header and sample table of `data`.
    pub fn parse(data: &[u8]) -> Result<FsbTable> {
        let (samples, payload_start) = read_table(data, data.len())?;
        Ok(FsbTable {
            samples,
            payload_start,
        })
    }

    /// Read only the sample headers, checking that their payloads fit within the bank.
    pub fn read_from(reader: &mut (impl Read + Seek + ?Sized)) -> Result<FsbTable> {
        let size = usize::try_from(reader.seek(SeekFrom::End(0))?)
            .map_err(|_| Error::Format("FSB bank is too large".to_owned()))?;
        reader.seek(SeekFrom::Start(0))?;
        let mut header = [0; HEADER_SIZE];
        reader.read_exact(&mut header)?;
        let payload_start = sample_headers_end(&header, size)?;
        let mut metadata = vec![0; payload_start];
        metadata[..HEADER_SIZE].copy_from_slice(&header);
        reader.read_exact(&mut metadata[HEADER_SIZE..])?;
        let (samples, payload_start) = read_table(&metadata, size)?;
        Ok(FsbTable {
            samples,
            payload_start,
        })
    }

    pub fn samples(&self) -> &[FsbSample] {
        &self.samples
    }

    /// Index of the first sample with this exact name.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.samples.iter().position(|s| s.name == name)
    }

    /// The encoded bytes of sample `index`, copied out of `data`, which must be the file this
    /// table was parsed from.
    pub fn encoded(&self, data: &[u8], index: usize) -> Result<EncodedSample> {
        let (sample, start) = self.encoded_location(index)?;
        let bytes = data.get(start..start + sample.size).ok_or_else(|| {
            Error::Format(format!(
                "FSB sample \"{}\" runs past the end of the file",
                sample.name
            ))
        })?;
        Ok(encoded_sample(sample, bytes.to_vec()))
    }

    /// Read just one encoded sample from the same bank its table came from.
    pub fn read_encoded(
        &self,
        reader: &mut (impl Read + Seek + ?Sized),
        index: usize,
    ) -> Result<EncodedSample> {
        let (sample, start) = self.encoded_location(index)?;
        reader.seek(SeekFrom::Start(start as u64))?;
        let mut bytes = vec![0; sample.size];
        reader.read_exact(&mut bytes)?;
        Ok(encoded_sample(sample, bytes))
    }

    /// Decode just one sample through a seekable reader of the original bank.
    pub fn decode_from(
        &self,
        reader: &mut (impl Read + Seek + ?Sized),
        index: usize,
    ) -> Result<PcmBuffer> {
        let (sample, start) = self.encoded_location(index)?;
        reader.seek(SeekFrom::Start(start as u64))?;
        let mut bytes = vec![0; sample.size];
        reader.read_exact(&mut bytes)?;
        sample.decode_payload(&bytes)
    }

    /// Heap bytes kept by the sample table and its names.
    pub fn metadata_bytes(&self) -> usize {
        self.samples.capacity() * std::mem::size_of::<FsbSample>()
            + self.samples.iter().map(|s| s.name.capacity()).sum::<usize>()
    }

    fn encoded_location(&self, index: usize) -> Result<(&FsbSample, usize)> {
        let sample = self
            .samples
            .get(index)
            .ok_or_else(|| Error::NotFound(format!("FSB sample index {index}")))?;
        Ok((sample, self.payload_start + sample.offset))
    }
}

fn encoded_sample(sample: &FsbSample, data: Vec<u8>) -> EncodedSample {
    EncodedSample {
        format: sample.format,
        frequency: sample.frequency,
        channels: sample.channels,
        length: sample.length,
        data,
    }
}

/// One sample's encoded bytes, with what is needed to decode them without the rest of the bank.
#[derive(Debug, Clone)]
pub struct EncodedSample {
    pub format: SampleFormat,
    pub frequency: u32,
    pub channels: u16,
    pub length: u32,
    pub data: Vec<u8>,
}

impl EncodedSample {
    /// A stream that decodes the sample as it is read. MP3 only: other codecs are an error.
    pub fn stream(self) -> Result<Mp3Stream> {
        match self.format {
            SampleFormat::Mp3 => Mp3Stream::new(Arc::new(self.data), self.frequency, self.channels),
            other => Err(Error::Unsupported(format!(
                "streaming {other:?} samples is not supported"
            ))),
        }
    }
}

/// A probed MP3 stream: its demuxer, decoder and the track id to decode.
type OpenedTrack = (Box<dyn FormatReader>, Box<dyn Decoder>, u32);

/// Owned bytes that symphonia reads as a media source.
struct SharedBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// An MP3 sample decoded frame by frame as it is read, so a long track never exists as PCM in
/// memory. Rewinding (for looping) probes the encoded bytes again; they are shared, not copied.
pub struct Mp3Stream {
    bytes: Arc<Vec<u8>>,
    sample_rate: u32,
    channels: u16,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    /// Decoded samples not yet read, and the read position in them.
    pending: Vec<i16>,
    pending_pos: usize,
}

impl Mp3Stream {
    /// Start at the beginning of the encoded sample. `sample_rate` and `channels` are the
    /// sample's header values, which the stream reports.
    pub fn new(bytes: Arc<Vec<u8>>, sample_rate: u32, channels: u16) -> Result<Mp3Stream> {
        let (format, decoder, track_id) = Mp3Stream::open(&bytes)?;
        Ok(Mp3Stream {
            bytes,
            sample_rate,
            channels,
            format,
            decoder,
            track_id,
            pending: Vec::new(),
            pending_pos: 0,
        })
    }

    fn open(bytes: &Arc<Vec<u8>>) -> Result<OpenedTrack> {
        let source = MediaSourceStream::new(
            Box::new(Cursor::new(SharedBytes(bytes.clone()))),
            Default::default(),
        );
        let mut hint = Hint::new();
        hint.with_extension("mp3");
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                source,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|e| Error::Format(format!("MP3 probe failed: {e}")))?;
        let format = probed.format;
        let track = format
            .default_track()
            .ok_or_else(|| Error::Format("MP3 stream has no audio track".to_string()))?;
        let track_id = track.id;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| Error::Format(format!("MP3 decoder: {e}")))?;
        Ok((format, decoder, track_id))
    }

    /// Decode the next packet into `pending`. False at the end of the stream.
    fn fill(&mut self) -> bool {
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(_) => return false,
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                // A damaged frame is skipped; the decoder resynchronises at the next one.
                Err(SymError::DecodeError(_)) => continue,
                Err(_) => return false,
            };
            let mut buffer = SampleBuffer::<i16>::new(decoded.capacity() as u64, *decoded.spec());
            buffer.copy_interleaved_ref(decoded);
            self.pending.clear();
            self.pending.extend_from_slice(buffer.samples());
            self.pending_pos = 0;
            if !self.pending.is_empty() {
                return true;
            }
        }
    }
}

impl PcmStream for Mp3Stream {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn read(&mut self, out: &mut [i16]) -> usize {
        let mut written = 0;
        while written < out.len() {
            if self.pending_pos == self.pending.len() && !self.fill() {
                break;
            }
            let n = (self.pending.len() - self.pending_pos).min(out.len() - written);
            out[written..written + n]
                .copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + n]);
            self.pending_pos += n;
            written += n;
        }
        written
    }

    fn rewind(&mut self) -> bool {
        match Mp3Stream::open(&self.bytes) {
            Ok((format, decoder, track_id)) => {
                self.format = format;
                self.decoder = decoder;
                self.track_id = track_id;
                self.pending.clear();
                self.pending_pos = 0;
                true
            }
            Err(_) => false,
        }
    }
}

/// End of the metadata declared by the fixed header, within the complete bank.
fn sample_headers_end(data: &[u8], size: usize) -> Result<usize> {
    let mut r = Reader::new(data);
    let magic = r.take(4)?;
    if magic != MAGIC {
        return format_err(format!("not an FSB4 file (magic {magic:02x?})"));
    }
    r.skip(4)?; // sample count
    let info_size = r.u32_le()? as usize;
    HEADER_SIZE
        .checked_add(info_size)
        .filter(|&start| start <= size)
        .ok_or_else(|| Error::Format("FSB sample headers run past the end of the file".to_owned()))
}

/// Read the sample table from the metadata and validate each offset against the full bank size.
fn read_table(data: &[u8], size: usize) -> Result<(Vec<FsbSample>, usize)> {
    let payload_start = sample_headers_end(data, size)?;
    let metadata = data
        .get(..payload_start)
        .ok_or_else(|| Error::Format("FSB sample headers are truncated".to_owned()))?;
    let mut r = Reader::new(metadata);
    r.skip(4)?; // magic
    let count = r.u32_le()?;
    r.skip(12)?; // sample headers size, sample data size, version
    let flags = r.u32_le()?;
    r.skip(24)?; // unknown

    let payload_len = size - payload_start;

    let simple_info = flags & HEADER_FLAG_SIMPLE_INFO != 0;
    let mut samples: Vec<FsbSample> = Vec::new();
    let mut offset = 0usize;
    for index in 0..count {
        let mut sample = if simple_info && index > 0 {
            // Only length and size are stored; everything else repeats the first sample.
            let length = r.u32_le()?;
            let size = r.u32_le()? as usize;
            FsbSample {
                name: String::new(),
                length,
                size,
                ..samples[0].clone()
            }
        } else {
            read_sample(&mut r)?
        };

        sample.offset = offset;
        offset = offset
            .checked_add(sample.size)
            .filter(|&end| end <= payload_len)
            .ok_or_else(|| {
                Error::Format(format!("FSB sample {index} runs past the end of the file"))
            })?;
        samples.push(sample);
    }

    Ok((samples, payload_start))
}

fn sample_format(flags: u32) -> SampleFormat {
    if flags & SAMPLE_FLAG_MP3 != 0 {
        SampleFormat::Mp3
    } else if flags & SAMPLE_FLAG_IMA_ADPCM != 0 {
        SampleFormat::ImaAdpcm
    } else {
        SampleFormat::Unknown(flags)
    }
}

/// Read one full sample header record. `offset` is left at 0 for the caller to fill in.
fn read_sample(r: &mut Reader) -> Result<FsbSample> {
    let info_size = r.u16_le()? as usize;
    if info_size < MIN_SAMPLE_HEADER_SIZE {
        return format_err(format!("invalid FSB sample header size {info_size}"));
    }

    let name = fixed_str(r.take(SAMPLE_NAME_BYTES)?);
    let length = r.u32_le()?;
    let size = r.u32_le()? as usize;
    let loop_start = r.u32_le()?;
    let loop_end = r.u32_le()?;
    let flags = r.u32_le()?;
    let frequency = r.i32_le()? as u32;
    r.skip(2 + 2 + 2)?; // default volume, pan, priority
    let channels = r.u16_le()?;
    r.skip(4 + 4 + 4 + 2 + 2)?; // min/max distance, frequency and volume/pan variation
    r.skip(info_size - MIN_SAMPLE_HEADER_SIZE)?;

    Ok(FsbSample {
        name,
        format: sample_format(flags),
        frequency,
        channels,
        length,
        loop_start,
        loop_end,
        offset: 0,
        size,
    })
}

const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Apply one 4-bit IMA code to the predictor state and return the new sample.
fn ima_step(code: u8, predictor: &mut i32, index: &mut i32) -> i16 {
    let step = IMA_STEP_TABLE[*index as usize];
    let code = code as i32;
    let mut diff = step >> 3;
    if code & 4 != 0 {
        diff += step;
    }
    if code & 2 != 0 {
        diff += step >> 1;
    }
    if code & 1 != 0 {
        diff += step >> 2;
    }
    if code & 8 != 0 {
        *predictor -= diff;
    } else {
        *predictor += diff;
    }
    *predictor = (*predictor).clamp(i16::MIN as i32, i16::MAX as i32);
    *index = (*index + IMA_INDEX_TABLE[code as usize]).clamp(0, 88);
    *predictor as i16
}

/// Decode FMOD's FSB4 IMA ADPCM blocks. Each complete 36-byte block per channel produces 64
/// frames, including the header's predictor. The last high nibble is padding. Stereo interleaves
/// the 4-byte headers and then alternates 4-byte nibble groups across channels.
fn decode_ima_adpcm(data: &[u8], channels: usize, length: usize) -> Result<Vec<i16>> {
    if channels == 0 {
        return format_err("IMA ADPCM sample without channels");
    }
    let block_size = 36 * channels;
    let header_len = 4 * channels;
    let group_len = 4 * channels;

    let mut per_channel: Vec<Vec<i16>> = vec![Vec::new(); channels];
    for block in data.chunks(block_size) {
        if block.len() < header_len {
            break;
        }
        let groups = (block.len() - header_len) / group_len;
        for (c, out) in per_channel.iter_mut().enumerate() {
            let mut predictor = LittleEndian::read_i16(&block[4 * c..]) as i32;
            let mut index = (block[4 * c + 2] as i32).min(88);
            out.push(predictor as i16);
            for g in 0..groups {
                let base = header_len + g * group_len + 4 * c;
                for &byte in &block[base..base + 4] {
                    out.push(ima_step(byte & 0x0f, &mut predictor, &mut index));
                    out.push(ima_step(byte >> 4, &mut predictor, &mut index));
                }
            }
            if block.len() == block_size {
                out.pop();
            }
        }
    }

    let frames = per_channel[0].len().min(length);
    let mut pcm = Vec::with_capacity(frames * channels);
    for frame in 0..frames {
        for channel in &per_channel {
            pcm.push(channel[frame]);
        }
    }
    Ok(pcm)
}

fn decode_mp3(data: &[u8]) -> Result<PcmBuffer> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let stream = MediaSourceStream::new(Box::new(Cursor::new(data.to_vec())), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| Error::Format(format!("MP3 probe failed: {e}")))?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| Error::Format("MP3 stream has no audio track".to_string()))?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| Error::Format(format!("MP3 decoder: {e}")))?;

    let mut sample_rate = 0;
    let mut channels = 0u16;
    let mut samples = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return format_err(format!("MP3 demux: {e}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = decoder
            .decode(&packet)
            .map_err(|e| Error::Format(format!("MP3 decode: {e}")))?;
        let spec = *decoded.spec();
        sample_rate = spec.rate;
        channels = spec.channels.count() as u16;
        let mut buffer = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
        buffer.copy_interleaved_ref(decoded);
        samples.extend_from_slice(buffer.samples());
    }

    if channels == 0 {
        return format_err("MP3 sample contains no audio frames");
    }
    Ok(PcmBuffer {
        sample_rate,
        channels,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    use super::*;

    fn push_u16(out: &mut Vec<u8>, v: u16) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn push_u32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    /// A sample to put in a synthetic bank: name, flags, length, encoded data.
    struct TestSample<'a> {
        name: &'a str,
        flags: u32,
        length: u32,
        channels: u16,
        data: &'a [u8],
    }

    /// Build an FSB4 file with full sample headers.
    fn build_fsb(header_flags: u32, samples: &[TestSample]) -> Vec<u8> {
        let info_size = 80 * samples.len();
        let data_size: usize = samples.iter().map(|s| s.data.len()).sum();
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        push_u32(&mut out, samples.len() as u32);
        push_u32(&mut out, info_size as u32);
        push_u32(&mut out, data_size as u32);
        push_u32(&mut out, 0x40000);
        push_u32(&mut out, header_flags);
        out.extend_from_slice(&[0u8; 24]);
        for s in samples {
            push_u16(&mut out, 80);
            let mut name = [0u8; 30];
            name[..s.name.len()].copy_from_slice(s.name.as_bytes());
            out.extend_from_slice(&name);
            push_u32(&mut out, s.length);
            push_u32(&mut out, s.data.len() as u32);
            push_u32(&mut out, 0); // loop start
            push_u32(&mut out, s.length); // loop end
            push_u32(&mut out, s.flags);
            push_u32(&mut out, 16000); // default frequency
            push_u16(&mut out, 255); // volume
            push_u16(&mut out, 0); // pan
            push_u16(&mut out, 128); // priority
            push_u16(&mut out, s.channels);
            out.extend_from_slice(&[0u8; 8]); // min/max distance
            out.extend_from_slice(&[0u8; 4 + 2 + 2]); // frequency/volume/pan variation
        }
        for s in samples {
            out.extend_from_slice(s.data);
        }
        out
    }

    /// One MS IMA ADPCM block for mono: predictor 0, index 0, first byte 0x04 (codes 4 then 0).
    fn mono_block() -> Vec<u8> {
        let mut block = vec![0u8; 36];
        block[4] = 0x04;
        block
    }

    #[test]
    fn seekable_banks_read_the_table_and_selected_payload_only() {
        struct ReadCounter<'a> {
            input: Cursor<&'a [u8]>,
            bytes_read: usize,
        }

        impl Read for ReadCounter<'_> {
            fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
                let size = self.input.read(output)?;
                self.bytes_read += size;
                Ok(size)
            }
        }

        impl Seek for ReadCounter<'_> {
            fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
                self.input.seek(position)
            }
        }

        let data = build_fsb(
            0,
            &[
                TestSample {
                    name: "first.wav",
                    flags: SAMPLE_FLAG_MP3,
                    length: 100,
                    channels: 2,
                    data: &[0; 512],
                },
                TestSample {
                    name: "second.wav",
                    flags: SAMPLE_FLAG_MP3,
                    length: 200,
                    channels: 2,
                    data: &[5, 8, 13],
                },
            ],
        );
        let mut reader = ReadCounter {
            input: Cursor::new(&data),
            bytes_read: 0,
        };
        let partial = FsbTable::read_from(&mut reader).unwrap();
        let complete = FsbTable::parse(&data).unwrap();
        assert_eq!(partial.samples(), complete.samples());
        assert_eq!(reader.bytes_read, HEADER_SIZE + 160);

        let index = partial.find("second.wav").unwrap();
        let chosen = partial.read_encoded(&mut reader, index).unwrap();
        let expected = complete.encoded(&data, index).unwrap();
        assert_eq!(chosen.data, expected.data);
        assert_eq!(chosen.frequency, expected.frequency);
        assert_eq!(chosen.channels, expected.channels);
        assert_eq!(chosen.length, expected.length);
        assert_eq!(chosen.format, expected.format);
        assert_eq!(reader.bytes_read, HEADER_SIZE + 160 + 3);
        assert!(FsbTable::read_from(&mut Cursor::new(&data[..HEADER_SIZE + 159])).is_err());
        assert!(FsbTable::read_from(&mut Cursor::new(&data[..data.len() - 1])).is_err());
    }

    #[test]
    fn playing_a_seekable_bank_matches_buffered_audio_and_reuses_cached_samples() {
        use crate::mixer::{command_channel, Mixer, PlayParams};
        use crate::sound::SoundBank;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let data = Arc::new(build_fsb(
            0,
            &[TestSample {
                name: "sound",
                flags: SAMPLE_FLAG_IMA_ADPCM,
                length: 60,
                channels: 1,
                data: &mono_block(),
            }],
        ));
        let table = FsbTable::read_from(&mut Cursor::new(data.as_slice())).unwrap();
        assert_eq!(
            table.decode_from(&mut Cursor::new(data.as_slice()), 0).unwrap(),
            FsbBank::parse(&data).unwrap().decode(0).unwrap()
        );

        let (buffered_commands, buffered_rx) = command_channel();
        let (seekable_commands, seekable_rx) = command_channel();
        let mut buffered = SoundBank::new(buffered_commands);
        let mut seekable = SoundBank::new(seekable_commands);
        buffered.load_fsb("bank", &data).unwrap();
        let opens = Arc::new(AtomicUsize::new(0));
        let count = opens.clone();
        seekable.load_seekable_fsb("bank", move || {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(Box::new(Cursor::new(data.as_ref().clone())))
        }).unwrap();

        let mut a = Mixer::new(44100, 2);
        let mut b = Mixer::new(44100, 2);
        for looping in [false, true] {
            let params = PlayParams { looping, ..PlayParams::default() };
            buffered.play_sample("bank", "sound", params.clone()).unwrap();
            seekable.play_sample("bank", "sound", params).unwrap();
            a.drain(&buffered_rx);
            b.drain(&seekable_rx);
            let (mut a_pcm, mut b_pcm) = ([0.0; 512], [0.0; 512]);
            a.render(&mut a_pcm);
            b.render(&mut b_pcm);
            assert_eq!(a_pcm, b_pcm);
        }
        assert_eq!(opens.load(Ordering::Relaxed), 2, "one table read and one payload read");
        assert!(seekable.decoded_bytes() > 0);
        seekable.unload_bank("bank");
        assert_eq!(seekable.decoded_bytes(), 0);
    }

    #[test]
    fn parses_sample_table() {
        let data = build_fsb(
            0,
            &[
                TestSample {
                    name: "first.wav",
                    flags: SAMPLE_FLAG_IMA_ADPCM,
                    length: 65,
                    channels: 1,
                    data: &mono_block(),
                },
                TestSample {
                    name: "second.wav",
                    flags: SAMPLE_FLAG_MP3,
                    length: 1152,
                    channels: 2,
                    data: &[0xff, 0xfb],
                },
                TestSample {
                    name: "third.wav",
                    flags: 0x1000,
                    length: 4,
                    channels: 1,
                    data: &[1, 2, 3, 4],
                },
            ],
        );
        let bank = FsbBank::parse(&data).unwrap();
        let samples = bank.samples();
        assert_eq!(samples.len(), 3);
        assert_eq!(samples[0].name, "first.wav");
        assert_eq!(samples[0].format, SampleFormat::ImaAdpcm);
        assert_eq!(samples[0].frequency, 16000);
        assert_eq!(samples[0].channels, 1);
        assert_eq!(samples[0].length, 65);
        assert_eq!(samples[1].format, SampleFormat::Mp3);
        assert_eq!(samples[1].channels, 2);
        assert_eq!(samples[2].format, SampleFormat::Unknown(0x1000));
        assert_eq!(bank.find("second.wav"), Some(1));
        assert_eq!(bank.find("missing.wav"), None);
    }

    #[test]
    fn simple_info_repeats_first_sample() {
        // Header flag 0x2: samples after the first only store length and size.
        let mut data = Vec::new();
        data.extend_from_slice(MAGIC);
        push_u32(&mut data, 2);
        push_u32(&mut data, 88); // one full 80-byte record plus one 8-byte record
        push_u32(&mut data, 0);
        push_u32(&mut data, 0x40000);
        push_u32(&mut data, HEADER_FLAG_SIMPLE_INFO);
        data.extend_from_slice(&[0u8; 24]);
        push_u16(&mut data, 80);
        let mut name = [0u8; 30];
        name[..4].copy_from_slice(b"base");
        data.extend_from_slice(&name);
        push_u32(&mut data, 65);
        push_u32(&mut data, 36);
        data.extend_from_slice(&[0u8; 8]); // loop start and end
        push_u32(&mut data, SAMPLE_FLAG_IMA_ADPCM);
        push_u32(&mut data, 22050);
        data.extend_from_slice(&[0u8; 6]); // volume, pan, priority
        push_u16(&mut data, 1);
        data.extend_from_slice(&[0u8; 16]);
        push_u32(&mut data, 130); // second sample: length
        push_u32(&mut data, 36); // second sample: size
        data.extend_from_slice(&mono_block());
        data.extend_from_slice(&mono_block());

        let bank = FsbBank::parse(&data).unwrap();
        let samples = bank.samples();
        assert_eq!(samples[0].name, "base");
        assert_eq!(samples[1].name, "");
        assert_eq!(samples[1].length, 130);
        assert_eq!(samples[1].frequency, 22050);
        assert_eq!(samples[1].format, SampleFormat::ImaAdpcm);
        assert_eq!(samples[1].channels, 1);
    }

    #[test]
    fn rejects_bad_magic_and_truncated_data() {
        assert!(FsbBank::parse(b"FSB3 not supported").is_err());
        let data = build_fsb(
            0,
            &[TestSample {
                name: "a.wav",
                flags: SAMPLE_FLAG_IMA_ADPCM,
                length: 65,
                channels: 1,
                data: &mono_block(),
            }],
        );
        assert!(FsbBank::parse(&data[..data.len() - 1]).is_err());
    }

    #[test]
    fn decodes_ima_mono() {
        let mut encoded = mono_block();
        encoded[35] = 0xf0; // The high nibble is padding and must not reach the output.
        let mut second = mono_block();
        second[..2].copy_from_slice(&1234i16.to_le_bytes());
        encoded.extend_from_slice(&second);
        let data = build_fsb(
            0,
            &[TestSample {
                name: "tone.wav",
                flags: SAMPLE_FLAG_IMA_ADPCM,
                length: 128,
                channels: 1,
                data: &encoded,
            }],
        );
        let bank = FsbBank::parse(&data).unwrap();
        let pcm = bank.decode(0).unwrap();
        assert_eq!(pcm.sample_rate, 16000);
        assert_eq!(pcm.channels, 1);
        assert_eq!(pcm.samples.len(), 128);
        // Predictor 0 at index 0 (step 7): code 4 adds 7, then code 0 at index 2 (step 9) adds 1.
        assert_eq!(&pcm.samples[..3], &[0, 7, 8]);
        assert_eq!(pcm.samples[64], 1234);
    }

    #[test]
    fn decode_truncates_to_length() {
        let data = build_fsb(
            0,
            &[TestSample {
                name: "short.wav",
                flags: SAMPLE_FLAG_IMA_ADPCM,
                length: 2,
                channels: 1,
                data: &mono_block(),
            }],
        );
        let pcm = FsbBank::parse(&data).unwrap().decode(0).unwrap();
        assert_eq!(pcm.samples, vec![0, 7]);
    }

    #[test]
    fn decodes_ima_stereo_interleaved() {
        // 72-byte stereo block: two 4-byte headers, then 4-byte groups alternating channels.
        let mut block = vec![0u8; 72];
        block[0..2].copy_from_slice(&0i16.to_le_bytes());
        block[4..6].copy_from_slice(&100i16.to_le_bytes());
        block[8] = 0x04; // left channel: codes 4 then 0
        let data = build_fsb(
            0,
            &[TestSample {
                name: "stereo.wav",
                flags: SAMPLE_FLAG_IMA_ADPCM,
                length: 64,
                channels: 2,
                data: &block,
            }],
        );
        let pcm = FsbBank::parse(&data).unwrap().decode(0).unwrap();
        assert_eq!(pcm.channels, 2);
        assert_eq!(pcm.samples.len(), 128);
        assert_eq!(&pcm.samples[..6], &[0, 100, 7, 100, 8, 100]);
    }

    #[test]
    fn unknown_codec_is_unsupported() {
        let data = build_fsb(
            0,
            &[TestSample {
                name: "odd.wav",
                flags: 0x1000,
                length: 4,
                channels: 1,
                data: &[0, 0, 0, 0],
            }],
        );
        let err = FsbBank::parse(&data).unwrap().decode(0).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
    }

    fn install_dir() -> PathBuf {
        PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH to the install root"))
    }

    fn codec_name(format: SampleFormat) -> String {
        match format {
            SampleFormat::Mp3 => "mp3".to_string(),
            SampleFormat::ImaAdpcm => "ima-adpcm".to_string(),
            SampleFormat::Unknown(flags) => format!("unknown({flags:#x})"),
        }
    }

    /// A streamed MP3 track is the same PCM as the whole-sample decode, and rewinds to its start.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn mp3_stream_matches_whole_decode() {
        let path = crate::reader::files_with_extension(&install_dir(), "fsb")
            .into_iter()
            .find(|p| {
                p.file_name()
                    .is_some_and(|n| n == "music_bank_strm_death.fsb")
            })
            .expect("music_bank_strm_death.fsb in the install");
        let data = std::fs::read(&path).expect("read bank");
        let table = FsbTable::parse(&data).expect("table");
        let bank = FsbBank::parse(&data).expect("bank");
        assert_eq!(table.samples().len(), bank.samples().len());
        let whole = bank.decode(0).expect("whole decode");

        let mut stream = table
            .encoded(&data, 0)
            .expect("encoded")
            .stream()
            .expect("stream");
        assert_eq!(stream.sample_rate(), whole.sample_rate);
        assert_eq!(stream.channels(), whole.channels);
        let mut streamed = Vec::new();
        let mut chunk = vec![0i16; 4096];
        loop {
            let n = stream.read(&mut chunk);
            if n == 0 {
                break;
            }
            streamed.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(streamed.len(), whole.samples.len(), "same length");
        assert!(streamed == whole.samples, "same samples");

        assert!(stream.rewind());
        let n = stream.read(&mut chunk);
        assert_eq!(
            &chunk[..n],
            &whole.samples[..n],
            "rewound stream starts at the beginning"
        );
    }

    /// Every FSB in the install parses, and the first sample of each codec in each bank decodes.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn install_banks_parse_and_decode() {
        let paths = crate::reader::files_with_extension(&install_dir(), "fsb");

        let mut banks = 0usize;
        let mut samples_per_codec: BTreeMap<String, usize> = BTreeMap::new();
        let mut banks_per_codec: BTreeMap<String, usize> = BTreeMap::new();
        let mut decoded_per_codec: BTreeMap<String, usize> = BTreeMap::new();
        let mut length_mismatch = 0usize;
        let mut silent = 0usize;
        let mut failures: Vec<String> = Vec::new();

        for path in &paths {
            banks += 1;
            let name = path.display();
            let data = match std::fs::read(path) {
                Ok(data) => data,
                Err(e) => {
                    failures.push(format!("{name}: read: {e}"));
                    continue;
                }
            };
            let bank = match FsbBank::parse(&data) {
                Ok(bank) => bank,
                Err(e) => {
                    failures.push(format!("{name}: parse: {e}"));
                    continue;
                }
            };

            let mut seen = BTreeSet::new();
            for (index, sample) in bank.samples().iter().enumerate() {
                let codec = codec_name(sample.format);
                *samples_per_codec.entry(codec.clone()).or_default() += 1;
                if !seen.insert(codec.clone()) {
                    continue;
                }
                *banks_per_codec.entry(codec.clone()).or_default() += 1;
                match bank.decode(index) {
                    Ok(pcm) => {
                        *decoded_per_codec.entry(codec).or_default() += 1;
                        assert!(pcm.channels > 0 && pcm.sample_rate > 0);
                        if pcm.samples.len() / pcm.channels as usize != sample.length as usize {
                            length_mismatch += 1;
                        }
                        if pcm.samples.iter().all(|&s| s == 0) {
                            silent += 1;
                        }
                    }
                    Err(e) => failures.push(format!("{name}[{index}] {codec}: {e}")),
                }
            }
        }

        eprintln!("FSB banks: {banks}");
        for (codec, count) in &samples_per_codec {
            eprintln!(
                "  {codec}: {count} samples in {} banks, first sample decoded in {} banks",
                banks_per_codec[codec],
                decoded_per_codec.get(codec).copied().unwrap_or(0)
            );
        }
        eprintln!("decoded frame count != header length: {length_mismatch}");
        eprintln!("decoded samples that are all silence: {silent}");
        eprintln!("failures: {}", failures.len());
        for f in failures.iter().take(20) {
            eprintln!("  {f}");
        }
        assert!(failures.is_empty(), "{} failures", failures.len());
    }
}
