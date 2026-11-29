//! The mixer's reverb: a small Schroeder reverb (four damped combs and two all-passes per channel) that the sound-effect
//! and voice buses are sent through. The engine's is FMOD's reverb with the presets of `master_reverb.fev` (EAX
//! properties). The early return uses the preset's delay, level and RoomHF filtering.
//! The diffused tail uses the two authored delays, late level and frequency-dependent decay.

const MAX_REFLECTION_DELAY: f32 = 0.3;
const MAX_REVERB_DELAY: f32 = 0.1;
const REFLECTION_SPREAD: f32 = 0.005;
const ROOM_TRANSITION_SECONDS: f32 = 0.16;
const ROOM_HF_REFERENCE_HZ: f32 = 5000.0;
/// The measured first diffuse returns at 44.1 kHz after the two authored delays.
const DIFFUSE_ONSET: [usize; 2] = [64, 95];
/// First-return gain measured with Room, RoomHF and Reflections at unity in the shipped mixer.
const EARLY_RETURN_GAIN: f32 = 0.2807;
/// Normalizes the diffuse network using the Concert Hall impulse with RoomHF at unity.
const DIFFUSE_RETURN_GAIN: f32 = -0.289;

/// A first reflection from one room surface, with a round-trip delay and stereo return gains.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct RoomReflection {
    pub delay: f32,
    pub gain: [f32; 2],
}

pub const ROOM_REFLECTIONS: usize = 6;

/// What a preset asks of the reverb.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbParams {
    /// Seconds for the tail to fall 60 dB (EAX `DecayTime`).
    pub decay_time: f32,
    /// Decay time of the high frequencies over the mid ones (EAX `DecayHFRatio`); below 1 the highs die first.
    pub decay_hf_ratio: f32,
    /// Gain of the reverb returned into the mix (linear).
    pub wet: f32,
    /// Seconds from the dry signal to the first reflection.
    pub reflection_delay: f32,
    /// Linear first reflection level, including the room gain.
    pub reflection_gain: f32,
    /// Room level at 5 kHz, in millibels relative to the room's low frequencies.
    pub room_hf: i32,
    authored_late_delay: Option<f32>,
    room_reflections: Option<[RoomReflection; ROOM_REFLECTIONS]>,
}

impl ReverbParams {
    /// From EAX values: `room` and `reverb` in millibels (the late reverb sits at their sum under the dry sound).
    pub fn from_eax(decay_time: f32, decay_hf_ratio: f32, room: i32, reverb: i32) -> ReverbParams {
        ReverbParams {
            decay_time: decay_time.clamp(0.1, 20.0),
            decay_hf_ratio: decay_hf_ratio.clamp(0.1, 2.0),
            wet: 10f32.powf((room + reverb) as f32 / 2000.0).min(0.7),
            reflection_delay: 0.0,
            reflection_gain: 0.0,
            room_hf: 0,
            authored_late_delay: None,
            room_reflections: None,
        }
    }

    /// Replace the preset's single reflection with echoes from the measured room surfaces.
    /// Keep the authored late-return routing when a preset was supplied.
    pub fn with_room_reflections(
        mut self,
        reflections: [RoomReflection; ROOM_REFLECTIONS],
    ) -> Self {
        self.room_reflections = Some(reflections);
        self
    }

    pub fn from_preset(preset: &crate::fev::Reverb) -> ReverbParams {
        let reflection_delay = if preset.reflections_delay.is_finite() {
            preset.reflections_delay.clamp(0.0, MAX_REFLECTION_DELAY)
        } else {
            0.0
        };
        let level = preset.room.clamp(-10000, 0) + preset.reflections.clamp(-10000, 1000);
        ReverbParams {
            reflection_delay,
            authored_late_delay: Some(if preset.reverb_delay.is_finite() {
                preset.reverb_delay.clamp(0.0, MAX_REVERB_DELAY)
            } else {
                0.0
            }),
            reflection_gain: EARLY_RETURN_GAIN * 10f32.powf(level as f32 / 2000.0),
            room_hf: preset.room_hf.clamp(-10000, 0),
            ..Self::from_eax(
                preset.decay_time,
                preset.decay_hf_ratio,
                preset.room,
                preset.reverb,
            )
        }
    }
}

/// The pole of two identical one-pole low-pass stages, with the prescribed combined
/// attenuation at the reference frequency and unity gain at DC.
fn room_hf_pole(room_hf: i32, rate: u32) -> f32 {
    if room_hf >= 0 {
        return 0.0;
    }
    let attenuation = 10_f32.powf(room_hf as f32 / 2000.0);
    let angle = std::f32::consts::TAU * ROOM_HF_REFERENCE_HZ.min(rate as f32 * 0.5) / rate as f32;
    let a = 1.0 - attenuation;
    let b = 1.0 - attenuation * angle.cos();
    a / (b + (b * b - a * a).max(0.0).sqrt())
}

/// Delay lines of the combs, in samples at 44.1 kHz (Freeverb's), and the all-passes'.
const COMBS: [usize; 4] = [1116, 1188, 1277, 1356];
const ALLPASSES: [usize; 2] = [556, 441];
/// The right channel's lines are this much longer, for a stereo tail.
const SPREAD: usize = 23;

struct Comb {
    buf: Vec<f32>,
    pos: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Comb {
        Comb {
            buf: vec![0.0; len.max(1)],
            pos: 0,
            store: 0.0,
        }
    }

    fn tick(&mut self, input: f32, feedback: f32, damp: f32, tap_ahead: usize) -> f32 {
        // Move the output tap without shortening the recirculating path.
        let tap = self.pos + tap_ahead;
        let tap = if tap < self.buf.len() {
            tap
        } else {
            tap - self.buf.len()
        };
        let out = self.buf[tap];
        self.store = self.buf[self.pos] * (1.0 - damp) + self.store * damp;
        self.buf[self.pos] = input + self.store * feedback;
        self.pos = (self.pos + 1) % self.buf.len();
        out
    }
}

struct AllPass {
    buf: Vec<f32>,
    pos: usize,
}

impl AllPass {
    fn new(len: usize) -> AllPass {
        AllPass {
            buf: vec![0.0; len.max(1)],
            pos: 0,
        }
    }

    fn tick(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.pos];
        self.buf[self.pos] = input + delayed * 0.5;
        self.pos = (self.pos + 1) % self.buf.len();
        delayed - input
    }
}

struct Channel {
    combs: Vec<Comb>,
    allpasses: Vec<AllPass>,
    tap_ahead: usize,
}

impl Channel {
    fn new(rate: u32, extra: usize) -> Channel {
        let scale = |n: usize| (n + extra) * rate as usize / 44100;
        Channel {
            combs: COMBS.iter().map(|&n| Comb::new(scale(n))).collect(),
            allpasses: ALLPASSES.iter().map(|&n| AllPass::new(scale(n))).collect(),
            tap_ahead: 0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ReflectionTap {
    frames: usize,
    gain: [f32; 2],
}

type ReflectionTaps = [ReflectionTap; ROOM_REFLECTIONS];

/// The reverb unit converts the send into a reflection and a diffused tail.
/// Switching off fades the returns out.
pub struct Reverb {
    channels: [Channel; 2],
    rate: u32,
    params: Option<ReverbParams>,
    /// The return gain now, moving to the target over about half a second.
    wet: f32,
    feedback: f32,
    damp: f32,
    /// The room-filtered input used by both the reflection and diffuse returns.
    delay_line: Vec<f32>,
    delay_pos: usize,
    late_delay: usize,
    diffuse_gain: f32,
    reflection_delay: [usize; 2],
    reflection_gain: f32,
    reflection_pole: f32,
    reflection_filter: [f32; 2],
    // Both sets of taps read the same history, so room changes do not pitch-shift a delay line.
    taps: ReflectionTaps,
    previous_taps: ReflectionTaps,
    room_mix: f32,
    previous_room_mix: f32,
    transition: f32,
    filter_target: [f32; 3],
}

impl Reverb {
    pub fn new(rate: u32) -> Reverb {
        let delay_frames =
            ((MAX_REFLECTION_DELAY + MAX_REVERB_DELAY) * rate as f32).ceil() as usize + 1;
        Reverb {
            channels: [Channel::new(rate, 0), Channel::new(rate, SPREAD)],
            rate,
            params: None,
            wet: 0.0,
            feedback: 0.0,
            damp: 0.0,
            delay_line: vec![0.0; delay_frames.next_power_of_two()],
            delay_pos: 0,
            late_delay: 0,
            diffuse_gain: 1.0,
            reflection_delay: [0; 2],
            reflection_gain: 0.0,
            reflection_pole: 0.0,
            reflection_filter: [0.0; 2],
            taps: ReflectionTaps::default(),
            previous_taps: ReflectionTaps::default(),
            room_mix: 0.0,
            previous_room_mix: 0.0,
            transition: 1.0,
            filter_target: [0.0; 3],
        }
    }

    pub fn params(&self) -> Option<ReverbParams> {
        self.params
    }

    pub fn set(&mut self, params: Option<ReverbParams>) {
        let was_active = self.active();
        let previous_room = self.params.and_then(|p| p.room_reflections);
        let next_room = params.and_then(|p| p.room_reflections);
        if previous_room != next_room {
            self.previous_taps = self.taps;
            self.previous_room_mix = self.room_mix;
            let to_tap = |reflection: RoomReflection| ReflectionTap {
                frames: (reflection.delay.clamp(0.0, MAX_REFLECTION_DELAY) * self.rate as f32)
                    .round() as usize,
                gain: reflection.gain,
            };
            self.taps = next_room.map_or_else(ReflectionTaps::default, |taps| taps.map(to_tap));
            self.room_mix = if next_room.is_some() { 1.0 } else { 0.0 };
            self.transition = 0.0;
        }
        if !was_active && params.is_some() {
            self.delay_line.fill(0.0);
            self.reflection_filter = [0.0; 2];
        }
        self.params = params;
        if let Some(p) = params {
            // A comb's gain for a 60 dB fall over the decay time, at its own length
            let delay = COMBS[1] as f32 / 44100.0;
            let feedback = 10f32.powf(-3.0 * delay / p.decay_time).min(0.97);
            // The damping rises as the highs' decay falls under the mids'.
            let damp = (1.0 - p.decay_hf_ratio).clamp(0.0, 0.9);
            let pole = room_hf_pole(p.room_hf, self.rate);
            self.filter_target = [feedback, damp, pole];
            if !was_active || (previous_room.is_none() && next_room.is_none()) {
                [self.feedback, self.damp, self.reflection_pole] = self.filter_target;
            }
            // The original truncates the authored float before advancing the delay line.
            let frames =
                |seconds: f32| ((seconds as f64 * self.rate as f64) as usize).saturating_sub(1);
            let reflection_delay = p.reflection_delay.clamp(0.0, MAX_REFLECTION_DELAY);
            let left = frames(reflection_delay);
            self.reflection_delay = [left, left + frames(REFLECTION_SPREAD)];
            self.late_delay = p.authored_late_delay.map_or(0, |late| {
                ((f64::from(reflection_delay) + f64::from(late)) * f64::from(self.rate)) as usize
            });
            self.diffuse_gain = if p.authored_late_delay.is_some() {
                DIFFUSE_RETURN_GAIN
            } else {
                1.0
            };
            for (channel, onset) in self.channels.iter_mut().zip(DIFFUSE_ONSET) {
                channel.tap_ahead = p.authored_late_delay.map_or(0, |_| {
                    let frames = (onset * self.rate as usize).div_ceil(44100);
                    channel.combs[0].buf.len().saturating_sub(frames)
                });
            }
        }
    }

    /// Forget sound already sent to the room while keeping its selected response.
    pub(crate) fn clear_history(&mut self) {
        self.delay_line.fill(0.0);
        self.reflection_filter = [0.0; 2];
        for channel in &mut self.channels {
            for comb in &mut channel.combs {
                comb.buf.fill(0.0);
                comb.store = 0.0;
            }
            for allpass in &mut channel.allpasses {
                allpass.buf.fill(0.0);
            }
        }
    }

    /// Whether the unit has anything to add (a return that is on, or a tail still sounding).
    pub fn active(&self) -> bool {
        self.params.is_some()
            || self.wet > 1e-4
            || self.reflection_gain > 1e-4
            || (self.transition < 1.0 && self.previous_room_mix > 0.0)
    }

    /// Process one stereo frame of send, returning the wet frame to add to the mix.
    pub fn tick(&mut self, send: [f32; 2]) -> [f32; 2] {
        let target = self.params.map_or(0.0, |p| p.wet);
        let step = 2.0 / self.rate as f32;
        self.wet += (target - self.wet).clamp(-step, step);
        let blending = self.transition < 1.0;
        self.transition =
            (self.transition + 1.0 / (ROOM_TRANSITION_SECONDS * self.rate as f32)).min(1.0);
        if blending || self.room_mix > 0.0 {
            let smooth = 1.0 / (0.035 * self.rate as f32);
            self.feedback += (self.filter_target[0] - self.feedback) * smooth;
            self.damp += (self.filter_target[1] - self.damp) * smooth;
            self.reflection_pole += (self.filter_target[2] - self.reflection_pole) * smooth;
            if self.transition == 1.0 && self.room_mix == 0.0 {
                [self.feedback, self.damp, self.reflection_pole] = self.filter_target;
            }
        }
        let reflection_target = self.params.map_or(0.0, |p| p.reflection_gain);
        self.reflection_gain += (reflection_target - self.reflection_gain).clamp(-step, step);
        let mono = (send[0] + send[1]) * 0.25;
        let mask = self.delay_line.len() - 1;
        let mut reflection_input = 2.0 * mono;
        let pole = self.reflection_pole;
        for stage in &mut self.reflection_filter {
            *stage = pole * *stage + (1.0 - pole) * reflection_input;
            reflection_input = *stage;
        }
        self.delay_line[self.delay_pos] = reflection_input;
        let late_input = if self.diffuse_gain == 1.0 {
            mono
        } else {
            self.delay_line[self.delay_pos.wrapping_sub(self.late_delay) & mask]
                * (0.5 * self.diffuse_gain)
        };
        let mut room = [0.0; 2];
        let room_mix =
            self.transition * self.room_mix + (1.0 - self.transition) * self.previous_room_mix;
        let mut sum_taps = |taps: &ReflectionTaps, gain: f32| {
            if gain > 0.0 {
                for tap in taps {
                    let sample =
                        self.delay_line[self.delay_pos.wrapping_sub(tap.frames) & mask] * gain;
                    room[0] += sample * tap.gain[0];
                    room[1] += sample * tap.gain[1];
                }
            }
        };
        sum_taps(&self.taps, self.transition * self.room_mix);
        sum_taps(
            &self.previous_taps,
            (1.0 - self.transition) * self.previous_room_mix,
        );
        let mut out = [0.0; 2];
        for (((o, ch), delay), room_return) in out
            .iter_mut()
            .zip(&mut self.channels)
            .zip(self.reflection_delay)
            .zip(room)
        {
            let reflected =
                self.delay_line[self.delay_pos.wrapping_sub(delay) & mask] * self.reflection_gain;
            let mut sum = 0.0;
            for c in &mut ch.combs {
                sum += c.tick(late_input, self.feedback, self.damp, ch.tap_ahead);
            }
            for a in &mut ch.allpasses {
                sum = a.tick(sum);
            }
            *o = sum * self.wet + reflected * (1.0 - room_mix) + room_return;
        }
        self.delay_pos = (self.delay_pos + 1) & mask;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail_energy(params: ReverbParams) -> f32 {
        let mut r = Reverb::new(44100);
        r.set(Some(params));
        // warm the return up with silence, then one impulse
        for _ in 0..44100 {
            r.tick([0.0; 2]);
        }
        r.tick([1.0, 1.0]);
        (0..44100)
            .map(|_| r.tick([0.0; 2]).iter().map(|s| s * s).sum::<f32>())
            .sum()
    }

    #[test]
    fn a_longer_decay_leaves_a_longer_tail_and_off_is_silent() {
        let short = ReverbParams::from_eax(0.4, 0.8, -1000, 200);
        let long = ReverbParams::from_eax(4.0, 0.8, -1000, 200);
        assert!(tail_energy(long) > 2.0 * tail_energy(short));
        let mut off = Reverb::new(44100);
        assert!(!off.active());
        assert_eq!(off.tick([1.0, 1.0]), [0.0, 0.0]);
    }

    #[test]
    fn room_taps_follow_distance_and_fade_out() {
        let rate = 8000;
        let delay_frames = 120;
        let mut reflections = [RoomReflection::default(); ROOM_REFLECTIONS];
        reflections[0] = RoomReflection {
            delay: delay_frames as f32 / rate as f32,
            gain: [0.08, 0.05],
        };
        let mut params = ReverbParams::from_eax(0.5, 1.0, -1000, 0);
        params.wet = 0.0;
        let mut reverb = Reverb::new(rate);
        reverb.set(Some(params.with_room_reflections(reflections)));
        for _ in 0..rate {
            reverb.tick([0.0; 2]);
        }
        assert_eq!(reverb.tick([1.0; 2]), [0.0; 2]);
        for _ in 1..delay_frames {
            assert_eq!(reverb.tick([0.0; 2]), [0.0; 2]);
        }
        assert_eq!(reverb.tick([0.0; 2]), [0.08, 0.05]);

        reverb.set(None);
        assert!(reverb.active());
        for _ in 0..rate {
            reverb.tick([0.0; 2]);
        }
        assert!(!reverb.active());
    }

    #[test]
    fn the_late_level_is_the_sum_of_room_and_reverb() {
        let p = ReverbParams::from_eax(1.0, 1.0, -1000, 0);
        assert!((p.wet - 10f32.powf(-0.5)).abs() < 1e-6);
        assert_eq!(ReverbParams::from_eax(1.0, 1.0, 0, 1000).wet, 0.7);
    }
}
