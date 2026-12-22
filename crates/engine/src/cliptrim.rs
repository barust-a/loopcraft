//! Moving one edge of a playlist clip: the part that stays plays what it played there.

use loopcraft_audio::{channel_after, song_secs, tempo_after};
use loopcraft_project::{Channel, Clip, ClipSource, MAX_TICK, PPQ, Tick, sampler};

use crate::Session;

impl Session {
    /// `clip` with its start moved to `to`, as near as its source and the `least` ticks it keeps allow.
    pub fn trim_start(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        if let Some(sound) = self.backwards(clip, clip.start) {
            return self.trim_backwards_start(clip, &sound, to, least);
        }
        let start = to.max(clip.start.saturating_sub(clip.offset)).min(clip.end().saturating_sub(least));
        let offset = clip.offset.saturating_add(start).saturating_sub(clip.start);
        Clip { start, len: clip.end() - start, offset, ..clip.clone() }
    }

    /// `clip` with its end moved to `to`, as near as its source and the `least` ticks it keeps allow.
    pub fn trim_end(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        if let Some(sound) = self.backwards(clip, clip.start) {
            return sound.trim_end(clip, to, least);
        }
        Clip { len: to.saturating_sub(clip.start).max(least), ..clip.clone() }
    }

    /// What `clip` plays when it is reversed and starts at `tick`; `None` for one that plays forwards.
    fn backwards(&self, clip: &Clip, tick: Tick) -> Option<Backwards> {
        let ClipSource::Audio { channel } = clip.source else { return None };
        if !clip.audio.reversed {
            return None;
        }
        // A clip keeps the tempo and the pitch that automation gives where it starts.
        let channel = channel_after(&self.project, channel, f64::from(tick))?;
        let tempo = f64::from(tempo_after(&self.project, f64::from(tick)));
        // (How long a missing sample is, nobody knows.)
        let sample = self.clip_audio(clip).map_or(f64::from(MAX_TICK), |audio| audio.ticks() * tempo_stretch(&channel, self.project.tempo));
        Some(Backwards {
            sample: sample * tempo / f64::from(self.project.tempo.max(1.0)),
            rate: sampler_rate(&channel),
            ticks_per_sec: tempo * f64::from(PPQ) / 60.0,
            rounds: rounds(&channel),
        })
    }

    fn trim_backwards_start(&self, clip: &Clip, sound: &Backwards, to: Tick, least: Tick) -> Clip {
        let to = to.min(clip.end().saturating_sub(least)).min(self.latest_start(clip, sound)).max(self.earliest_start(clip, sound));
        if to == clip.start {
            return clip.clone();
        }
        let cut = self.started_at(clip, sound, to);
        if cut.len >= least || to < clip.start {
            return cut;
        }
        // Where less than `least` is left of the sound, the start stops that much before its end.
        let earlier = to.saturating_sub(least - cut.len);
        Some(earlier).filter(|to| *to > clip.start).map(|to| self.started_at(clip, sound, to)).filter(|cut| cut.len >= least).unwrap_or_else(|| clip.clone())
    }

    /// `clip` from `to` on, as far as a reversed clip can play that.
    fn started_at(&self, clip: &Clip, sound: &Backwards, to: Tick) -> Clip {
        let Some(next) = self.backwards(clip, to) else { return clip.clone() };
        let sound_end = self.sound_end(clip, sound);
        // Offsets are ticks of the tempo at the clip's start: a new start may change that.
        let scale = next.ticks_per_sec / sound.ticks_per_sec;
        let gone = self.secs(clip.start, to) * sound.ticks_per_sec * sound.rate;
        let whole = clip.end() - to;
        if sound_end.is_some() && to > clip.start && sound.goes_round(clip) {
            return next.start_in_loop(clip, to, sound.in_round(gone) * scale);
        }
        let lowest = f64::from(clip.offset) * scale;
        // Past its sound, the silence is what stays: a clip that starts beyond its sample.
        if sound.is_silent(clip) || sound_end.is_some_and(|end| to >= end) {
            return Clip { start: to, len: whole, offset: lowest.max(next.sample - NOISE).ceil() as Tick, ..clip.clone() };
        }
        let from = ((sound.from(clip) - gone) * scale).min(next.sample);
        // Sound that lasts to the clip's end may go on into what its offset leaves out.
        let lowest = if sound_end.is_some() { lowest } else { 0.0 };
        let left = ((from - lowest) / next.rate - NOISE).ceil() as Tick;
        if left >= whole {
            return Clip { start: to, len: whole, offset: next.offset(from, whole), ..clip.clone() };
        }
        // What follows the sample goes, unless the clip starts from the sample's end: one that kept it would.
        let len = if from < next.sample { left.max(1) } else { whole };
        Clip { start: to, len, offset: lowest.round() as Tick, ..clip.clone() }
    }

    /// The seconds from `start` to `end` in the song; negative where `end` comes first.
    fn secs(&self, start: Tick, end: Tick) -> f64 {
        song_secs(&self.project, f64::from(end)) - song_secs(&self.project, f64::from(start))
    }

    /// The song tick at which the clip has played all its sample, if it lasts longer than that.
    fn sound_end(&self, clip: &Clip, sound: &Backwards) -> Option<Tick> {
        let played = (sound.reach(clip).min(sound.sample) - f64::from(clip.offset)).max(0.0) / sound.rate;
        let over = |tick: Tick| self.secs(clip.start, tick) * sound.ticks_per_sec >= played - NOISE;
        let end = first_tick(clip.start, clip.end(), over);
        (end < clip.end()).then_some(end)
    }

    /// How late the clip can start: in its first round, where the next ones play something else.
    fn latest_start(&self, clip: &Clip, sound: &Backwards) -> Tick {
        let only_first = sound.goes_round(clip) && sound.rounds == Rounds::Unlike;
        self.sound_end(clip, sound).filter(|_| only_first).map_or(MAX_TICK, |end| end.saturating_sub(1).max(clip.start))
    }

    /// How early the clip can start: a silent one anywhere, any other with the end of its sample.
    fn earliest_start(&self, clip: &Clip, sound: &Backwards) -> Tick {
        if sound.is_silent(clip) {
            return 0;
        }
        // (An offset is up to half a tick off.)
        let unheard = (sound.sample - sound.from(clip) + sound.rate.min(1.0) / 2.0) / sound.rate;
        first_tick(0, clip.start, |tick| self.secs(tick, clip.start) * sound.ticks_per_sec <= unheard)
    }
}

/// The first tick from `low` on, but no later than `high`, from which on `holds` does.
fn first_tick(mut low: Tick, mut high: Tick, holds: impl Fn(Tick) -> bool) -> Tick {
    while low < high {
        let middle = low + (high - low) / 2;
        if holds(middle) { high = middle } else { low = middle + 1 }
    }
    low
}

/// How many times as fast as recorded a channel's sampler plays an audio clip.
fn sampler_rate(channel: &Channel) -> f64 {
    let plugin = &channel.plugin;
    // (A clip plays the root as a whole key; a sampler that stretches has its pitch in the stretched copy.)
    let detune = plugin.get(sampler::ROOT).trunc() - plugin.get(sampler::ROOT) + plugin.get(sampler::TUNE) / 100.0;
    let pitch = if stretches(channel) { 0.0 } else { plugin.get(sampler::PITCH) };
    (f64::from(channel.pitch + detune + pitch) / 12.0).exp2()
}

/// How many times as long as recorded the sample is that a channel's sampler plays at `tempo`.
fn tempo_stretch(channel: &Channel, tempo: f32) -> f64 {
    let own = channel.plugin.get(sampler::TEMPO);
    if stretches(channel) && own > 0.0 { f64::from(own) / f64::from(tempo) } else { 1.0 }
}

fn stretches(channel: &Channel) -> bool {
    channel.plugin.get(sampler::STRETCH) >= 0.5
}

/// What a sampler plays after the start of a sample played backwards.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rounds {
    /// Nothing.
    None,
    /// The whole sample again, each time.
    Alike,
    /// A part of it, or there and back, or crossfaded: not what the first round played.
    Unlike,
}

fn rounds(channel: &Channel) -> Rounds {
    let plugin = &channel.plugin;
    let (played, looped) = sampler::regions(plugin);
    match plugin.get(sampler::LOOP) as usize {
        0 => Rounds::None,
        1 if plugin.get(sampler::CROSSFADE) <= 0.0 && looped == played => Rounds::Alike,
        _ => Rounds::Unlike,
    }
}

/// Rounding noise, which is not another tick.
const NOISE: f64 = 0.001;

/// The sample of a reversed clip, which plays from the end of the clip's length in it back to its offset.
struct Backwards {
    /// The length of the whole sample, in ticks of the tempo it plays at.
    sample: f64,
    /// The ticks of sample that a tick of that tempo plays.
    rate: f64,
    ticks_per_sec: f64,
    rounds: Rounds,
}

impl Backwards {
    /// Where in the sample the clip's length reaches.
    fn reach(&self, clip: &Clip) -> f64 {
        f64::from(clip.offset) + f64::from(clip.len) * self.rate
    }

    /// Where in the sample the clip starts. Offsets are whole ticks and halves round up: rounding
    /// them down here finds the same place after each of many small trims.
    fn from(&self, clip: &Clip) -> f64 {
        let lowest = self.reach(clip) - 0.5 - NOISE;
        if lowest + 1.0 > self.sample { self.sample } else { lowest.ceil() }
    }

    /// The offset of a clip that starts at `from` in the sample and is `len` long.
    fn offset(&self, from: f64, len: Tick) -> Tick {
        (from - f64::from(len) * self.rate + 0.5 + NOISE) as Tick
    }

    /// Where in the sample a loop is once `gone` of it has played.
    fn in_round(&self, gone: f64) -> f64 {
        let gone = gone.rem_euclid(self.sample);
        // Less than a tick from where a round starts is there.
        if gone < self.rate || self.sample - gone < self.rate { self.sample } else { self.sample - gone }
    }

    /// The clip from `to` on, where its loop is at `from`. A reversed clip goes round only from the
    /// end of its sample: one that starts inside a round plays the rest of that round.
    fn start_in_loop(&self, clip: &Clip, to: Tick, from: f64) -> Clip {
        let whole = clip.end() - to;
        let len = if from + NOISE < self.sample { whole.min((from / self.rate + NOISE) as Tick) } else { whole };
        Clip { start: to, len, offset: self.offset(from, len), ..clip.clone() }
    }

    fn trim_end(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        let end = to.max(clip.start.saturating_add(least)).min(self.latest_end(clip));
        let len = end - clip.start;
        // Where only what follows the sample goes, the clip stops in the sample where it did.
        let same = self.sound_len(clip) < clip.len && self.sound_len(clip) <= len;
        let offset = if same { clip.offset } else { self.offset(self.from(clip), len) };
        Clip { len, offset, ..clip.clone() }
    }

    /// How late the clip can end: with the start of its sample, unless it goes round there or is silent.
    fn latest_end(&self, clip: &Clip) -> Tick {
        let from_the_end = self.reach(clip) + self.rate > self.sample;
        if self.rounds != Rounds::None && from_the_end || self.is_silent(clip) {
            return MAX_TICK.max(clip.end());
        }
        let uncovered = if self.sound_len(clip) < clip.len { 0.0 } else { f64::from(clip.offset) / self.rate };
        clip.end().saturating_add((uncovered + NOISE) as Tick)
    }

    /// The ticks a clip with this one's offset takes to play from the end of its sample.
    fn sound_len(&self, clip: &Clip) -> Tick {
        ((self.sample - f64::from(clip.offset)).max(0.0) / self.rate - NOISE).ceil() as Tick
    }

    /// Whether the clip starts beyond its sample.
    fn is_silent(&self, clip: &Clip) -> bool {
        f64::from(clip.offset) >= self.sample
    }

    /// Whether the clip plays its loop again where its sample ends: one that plays the whole sample does.
    fn goes_round(&self, clip: &Clip) -> bool {
        self.rounds != Rounds::None && clip.offset == 0 && self.from(clip) >= self.sample
    }
}

#[cfg(test)]
mod tests {
    use loopcraft_audio::{PlayMode, render_offline};
    use loopcraft_dsp::AudioBuffer;
    use loopcraft_project::{AutoPoint, AutomationClip, CurveMode, Plugin, PluginKind, Target};
    use serde_json::{Value, json};

    use super::*;

    const RATE: u32 = 9600;
    /// A beat, which lasts a second at the 60 BPM of these songs.
    const BEAT: Tick = 96;
    const BEATS: usize = 4;

    fn run(s: &mut Session, id: &str, p: Value) {
        s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"));
    }

    /// A reversed clip `len` ticks long of a sample of three seconds, each louder than the last.
    fn reversed_clip(len: Tick) -> Session {
        let mut s = Session::default();
        let second = |level: f32| (0..RATE).map(move |i| (i as f32 * 0.3).sin() * level);
        s.add_sample("take.wav", AudioBuffer { sample_rate: RATE, channels: vec![[0.1, 0.2, 0.4].into_iter().flat_map(second).collect()] });
        s.edit().tempo = 60.0;
        let plugin = Plugin { sample: "take.wav".into(), ..Plugin::new(PluginKind::Sampler) };
        let channel = s.edit().add_channel(Channel { plugin, ..Channel::default() }).unwrap();
        run(&mut s, "playlist.addClip", json!({"audio": channel, "track": 0, "start": 0, "len": len}));
        run(&mut s, "playlist.clipProps", json!({"clip": 0, "reversed": true}));
        s
    }

    fn played(s: &Session) -> Vec<f32> {
        render_offline(s.project.clone(), s.bank(), RATE, PlayMode::Song, 0.0).channels.swap_remove(0)
    }

    /// How loud each of the first `BEATS` seconds of the song is, away from its edges.
    fn heard(s: &Session) -> [f32; BEATS] {
        let out = played(s);
        let second = RATE as usize;
        std::array::from_fn(|beat| {
            let middle = out.iter().skip(beat * second + second / 10).take(second * 8 / 10);
            middle.fold(0.0_f32, |top, x| top.max(x.abs()))
        })
    }

    fn assert_heard(s: &Session, want: [f32; BEATS]) {
        let heard = heard(s);
        assert!(heard.iter().zip(want).all(|(got, want)| (got - want).abs() < 0.01), "heard {heard:?}, not {want:?}: {:?}", s.project.clips);
    }

    fn trim(s: &mut Session, command: &str, tick: Tick) {
        run(s, command, json!({"tick": tick, "track": 0, "step": BEAT}));
    }

    #[test]
    fn a_reversed_clip_trimmed_at_either_edge_plays_the_rest_where_it_was() {
        let mut s = reversed_clip(3 * BEAT);
        let [third, second, first, _] = heard(&s);
        assert!(third > 1.5 * second && second > 1.5 * first && first > 0.01, "it plays backwards: {:?}", heard(&s));
        trim(&mut s, "playlist.cursorStartLater", 0);
        assert_heard(&s, [0.0, second, first, 0.0]);
        trim(&mut s, "playlist.cursorEndEarlier", BEAT);
        assert_heard(&s, [0.0, second, 0.0, 0.0]);
        // Each edge takes back what it gave up.
        trim(&mut s, "playlist.cursorEndLater", BEAT);
        assert_heard(&s, [0.0, second, first, 0.0]);
        trim(&mut s, "playlist.cursorStartEarlier", BEAT);
        assert_heard(&s, [third, second, first, 0.0]);
    }

    #[test]
    fn a_trimmed_reversed_clip_grows_no_further_than_its_sample() {
        let mut s = reversed_clip(3 * BEAT);
        run(&mut s, "playlist.setClip", json!({"clip": 0, "start": BEAT}));
        let whole = s.project.clips[0].clone();
        // It already starts with the end of its sample.
        trim(&mut s, "playlist.cursorStartEarlier", BEAT);
        assert_eq!(s.project.clips[0], whole);
        // It already ends with its start.
        trim(&mut s, "playlist.cursorEndLater", BEAT);
        assert_eq!(s.project.clips[0], whole);
        // Once it starts further in, its end stops with the start of its sample.
        trim(&mut s, "playlist.cursorStartLater", BEAT);
        let trimmed = s.project.clips[0].clone();
        trim(&mut s, "playlist.cursorEndLater", 2 * BEAT);
        assert_eq!(s.project.clips[0], trimmed);
    }

    #[test]
    fn a_stretched_reversed_clip_that_plays_its_whole_sample_does_not_grow_at_its_start() {
        let mut s = reversed_clip(3 * BEAT);
        // (4/3 is a little less in the clip's 32 bits, so its sample comes out a hair past four beats.)
        run(&mut s, "playlist.clipProps", json!({"clip": 0, "len": 4 * BEAT}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "start": BEAT}));
        let whole = s.project.clips[0].clone();
        assert!(s.clip_audio(&whole).unwrap().ticks() > f64::from(whole.len), "the case under test");
        trim(&mut s, "playlist.cursorStartEarlier", BEAT);
        assert_eq!(s.project.clips[0], whole);
    }

    /// Trims each edge in turn (as undone in between) and checks that every second left plays as it did.
    fn assert_trims_keep_the_rest(s: &mut Session) {
        let whole = heard(s);
        assert!(whole[0] > 1.5 * whole[2], "it plays backwards: {whole:?}");
        trim(s, "playlist.cursorEndEarlier", 0);
        assert_heard(s, [whole[0], whole[1], whole[2], 0.0]);
        trim(s, "playlist.cursorEndEarlier", 0);
        assert_heard(s, [whole[0], whole[1], 0.0, 0.0]);
        run(s, "edit.step", json!({"steps": -2}));
        trim(s, "playlist.cursorStartLater", 0);
        assert_heard(s, [0.0, whole[1], whole[2], whole[3]]);
    }

    #[test]
    fn a_reversed_clip_of_a_pitched_sampler_plays_the_rest_where_it_was() {
        // A fourth up the clip outlasts its three seconds of sample; a fifth down they outlast the clip.
        for pitch in [5.0, -7.0] {
            let mut s = reversed_clip(4 * BEAT);
            s.edit().channels.last_mut().unwrap().pitch = pitch;
            assert_trims_keep_the_rest(&mut s);
        }
    }

    #[test]
    fn a_reversed_clip_of_a_sampler_an_octave_up_loses_its_silence_first() {
        // The three seconds of sample take one and a half: only silence is left past the second beat.
        let mut s = reversed_clip(3 * BEAT);
        s.edit().channels.last_mut().unwrap().pitch = 12.0;
        let [third, second, ..] = heard(&s);
        trim(&mut s, "playlist.cursorEndEarlier", 0);
        assert_heard(&s, [third, second, 0.0, 0.0]);
        trim(&mut s, "playlist.cursorEndEarlier", 0);
        assert_heard(&s, [third, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn a_reversed_clip_plays_the_rest_where_it_was_under_a_tempo_curve() {
        // Three seconds at the 120 BPM of the curve outlast the clip's two.
        let mut s = reversed_clip(4 * BEAT);
        run(&mut s, "playlist.tempoChange", json!({"tick": 0, "bpm": 120}));
        let points = &mut s.edit().automation[0].points;
        let level = points.iter().map(|point| point.value).fold(0.0, f32::max);
        points.iter_mut().for_each(|point| point.value = level);
        let whole = played(&s);
        trim(&mut s, "playlist.cursorEndEarlier", 0);
        // The clip is a second and a half long now (but for a fade at the cut).
        let kept = RATE as usize * 14 / 10;
        let off = whole.iter().zip(&played(&s)).take(kept).map(|(was, is)| (was - is).abs()).fold(0.0, f32::max);
        assert!(whole[..kept].iter().any(|x| x.abs() > 0.1) && off < 0.01, "it plays something else: {off}");
    }

    /// The most that the song differs from `before` in the given beats, but for the fades at their edges.
    fn difference(s: &Session, before: &[f32], beats: std::ops::Range<f64>) -> f32 {
        let frame = |beat: f64| (beat * f64::from(RATE)) as usize;
        let kept = frame(beats.start + 0.02)..frame(beats.end - 0.02);
        let after = played(s);
        assert!(before[kept.clone()].iter().any(|x| x.abs() > 0.05), "it was silent there");
        before[kept.clone()].iter().zip(&after[kept]).map(|(was, is)| (was - is).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn a_start_trimmed_past_a_tempo_change_leaves_the_rest_where_it_was() {
        for (bpm, seconds) in [(120, 2.0), (40, 3.0)] {
            let mut s = reversed_clip(3 * BEAT);
            run(&mut s, "playlist.tempoChange", json!({"tick": 0, "bpm": 60}));
            run(&mut s, "playlist.tempoChange", json!({"tick": BEAT, "bpm": bpm}));
            // (The tempo jumps there: along a ramp the clip's new offset falls between two ticks.)
            s.edit().automation[0].points.iter_mut().for_each(|point| point.mode = CurveMode::Hold);
            let (whole, before) = (s.project.clips.iter().find(|clip| clip.audio.reversed).unwrap().clone(), played(&s));
            let at = s.project.clips.iter().position(|clip| *clip == whole).unwrap();
            let cut = s.trim_start(&whole, BEAT, BEAT);
            assert_eq!(cut.start, BEAT);
            s.edit().clips[at] = cut.clone();
            let off = difference(&s, &before, 1.0..seconds);
            assert!(off < 0.02, "at {bpm} BPM it plays something else: {off}, {cut:?}");
            // The start takes back what it gave up. (The silence that a slower tempo leaves is gone.)
            let back = s.trim_start(&cut, 0, BEAT);
            assert_eq!((back.start, back.end()), (0, cut.end()));
            assert!(bpm < 60 || back == whole, "{back:?}");
        }
    }

    #[test]
    fn a_reversed_clip_plays_the_rest_where_it_was_at_the_pitch_a_curve_gives_it() {
        let mut s = reversed_clip(4 * BEAT);
        let channel = s.project.channels.last().unwrap().id;
        let target = Target::ChannelPitch { channel };
        let octave = s.project.automation_scale(&target).unwrap().level(12.0);
        let points = vec![AutoPoint { tick: 0, value: octave, ..AutoPoint::default() }];
        let index = s.project.automation.len();
        s.edit().automation.push(AutomationClip { target, points, ..AutomationClip::default() });
        run(&mut s, "playlist.addClip", json!({"automation": index, "track": 1, "start": 0, "len": 4 * BEAT}));
        // An octave up, the sample is over after a beat and a half: only silence goes.
        let before = played(&s);
        let cut = s.trim_end(&s.project.clips[0], 2 * BEAT, BEAT);
        assert_eq!((cut.len, cut.offset), (2 * BEAT, 0));
        s.edit().clips[0] = cut;
        assert!(difference(&s, &before, 0.0..1.5) < 0.001);
    }

    #[test]
    fn a_start_trimmed_near_the_end_of_the_sound_keeps_the_last_of_it() {
        let mut s = reversed_clip(4 * BEAT);
        let whole = s.project.clips[0].clone();
        let shape = |clip: Clip| (clip.start, clip.len, clip.offset);
        // One tick of sound is left there, and a clip that short is only made where it may be.
        assert_eq!(shape(s.trim_start(&whole, 3 * BEAT - 1, 1)), (3 * BEAT - 1, 1, 0));
        assert_eq!(shape(s.trim_start(&whole, 3 * BEAT - 1, BEAT)), (2 * BEAT, BEAT, 0));
        // From the end of the sound on, silence as long as the clip still is.
        assert_eq!(shape(s.trim_start(&whole, 3 * BEAT, BEAT)), (3 * BEAT, BEAT, 3 * BEAT));
        // Where that would be before the clip's start, the clip stays as it is.
        assert_eq!(s.trim_start(&whole, 1, 3 * BEAT), whole);
        // A sound shorter than the least a clip may be cannot be cut into.
        s.edit().channels.last_mut().unwrap().pitch = 24.0;
        assert_eq!(s.trim_start(&whole, BEAT / 4, BEAT), whole);
    }

    #[test]
    fn a_reversed_clip_of_a_sampler_that_follows_the_tempo_plays_the_rest_where_it_was() {
        let mut s = reversed_clip(4 * BEAT);
        // Made for 80 BPM, the sample takes four seconds at 60.
        let sampler = &mut s.edit().channels.last_mut().unwrap().plugin;
        assert!(sampler.set(sampler::STRETCH, 1.0) && sampler.set(sampler::TEMPO, 80.0));
        assert_trims_keep_the_rest(&mut s);
    }

    #[test]
    fn a_reversed_clip_whose_sound_is_trimmed_off_its_start_stays_silent() {
        let mut s = reversed_clip(4 * BEAT);
        // Three octaves up, the sample is over within the first beat.
        s.edit().channels.last_mut().unwrap().pitch = 36.0;
        trim(&mut s, "playlist.cursorStartLater", 0);
        let clip = s.project.clips[0].clone();
        assert_eq!((clip.start, clip.len), (BEAT, 3 * BEAT));
        assert_heard(&s, [0.0; BEATS]);
        trim(&mut s, "playlist.cursorStartEarlier", BEAT);
        assert_eq!((s.project.clips[0].start, s.project.clips[0].len), (0, 4 * BEAT));
        assert_heard(&s, [0.0; BEATS]);
    }

    /// A reversed clip as long as `reversed_clip` of a sampler that loops as `params` say.
    fn looping_clip(len: Tick, params: &[(usize, f32)]) -> Session {
        let mut s = reversed_clip(len);
        let sampler = &mut s.edit().channels.last_mut().unwrap().plugin;
        assert!(sampler.set(sampler::LOOP, 1.0) && params.iter().all(|&(param, value)| sampler.set(param, value)));
        s
    }

    /// The start, length and offset of the clip with its start moved to `to`.
    fn started_at(s: &Session, to: Tick) -> (Tick, Tick, Tick) {
        let clip = s.trim_start(&s.project.clips[0], to, 1);
        (clip.start, clip.len, clip.offset)
    }

    #[test]
    fn a_reversed_clip_that_loops_plays_its_later_rounds_where_they_were() {
        let mut s = looping_clip(3 * BEAT, &[]);
        let [third, second, first, _] = heard(&s);
        // Its end grows into the next round, and gives it back.
        trim(&mut s, "playlist.cursorEndLater", 0);
        assert_heard(&s, [third, second, first, third]);
        // (It starts with the end of its sample: the start stays.)
        let whole = s.project.clips[0].clone();
        trim(&mut s, "playlist.cursorStartEarlier", 0);
        assert_eq!(s.project.clips[0], whole);
        // With the first round trimmed off its start, the next one stays.
        let trimmed = s.trim_start(&whole, 3 * BEAT, 1);
        s.edit().clips[0] = trimmed;
        assert_heard(&s, [0.0, 0.0, 0.0, third]);
    }

    #[test]
    fn a_start_trimmed_to_where_a_round_begins_keeps_every_round_after_it() {
        let s = looping_clip(9 * BEAT, &[]);
        assert_eq!(started_at(&s, 3 * BEAT), (3 * BEAT, 6 * BEAT, 0));
        assert_eq!(started_at(&s, 6 * BEAT), (6 * BEAT, 3 * BEAT, 0));
        // Inside a round, the rest of it stays.
        assert_eq!(started_at(&s, 4 * BEAT), (4 * BEAT, 2 * BEAT, 0));
        // (4/3 is a hair more or less in the clip's 32 bits: that is no round of its own.)
        let mut s = looping_clip(3 * BEAT, &[]);
        run(&mut s, "playlist.clipProps", json!({"clip": 0, "len": 4 * BEAT}));
        run(&mut s, "playlist.setClip", json!({"clip": 0, "len": 8 * BEAT}));
        assert_eq!(started_at(&s, 4 * BEAT), (4 * BEAT, 4 * BEAT, 0));
    }

    #[test]
    fn a_start_is_trimmed_no_further_than_the_first_round_where_the_next_are_unlike_it() {
        for params in [(sampler::LOOP, 2.0), (sampler::CROSSFADE, 500.0), (sampler::LOOP_START, 0.5)] {
            let s = looping_clip(6 * BEAT, &[params]);
            assert_eq!(started_at(&s, BEAT), (BEAT, 2 * BEAT, 0));
            assert!(started_at(&s, 4 * BEAT).0 < 3 * BEAT);
        }
    }

    #[test]
    fn a_reversed_loop_shortened_at_its_end_grows_back() {
        let mut s = looping_clip(4 * BEAT, &[]);
        s.edit().channels.last_mut().unwrap().pitch = 5.0;
        let whole = s.project.clips[0].clone();
        let short = s.trim_end(&whole, BEAT, 1);
        assert_eq!(s.trim_end(&short, 4 * BEAT, 1), whole);
        s.edit().clips[0] = short;
        (0..3).for_each(|_| trim(&mut s, "playlist.cursorEndLater", 0));
        assert_eq!(s.project.clips[0], whole);
    }

    #[test]
    fn many_small_trims_of_a_pitched_reversed_clip_play_what_one_does() {
        let trimmed = |times: Tick, step: Tick| {
            let mut s = reversed_clip(4 * BEAT);
            s.edit().channels.last_mut().unwrap().pitch = -12.0;
            for _ in 0..times {
                run(&mut s, "playlist.cursorEndEarlier", json!({"tick": 0, "track": 0, "step": step}));
            }
            s.project.clips[0].clone()
        };
        assert_eq!(trimmed(BEAT, 1), trimmed(1, BEAT));
        assert_eq!(trimmed(BEAT - 1, 1), trimmed(1, BEAT - 1));
    }

    #[test]
    fn small_trims_of_a_sample_that_ends_between_two_ticks_play_what_one_does() {
        let mut s = reversed_clip(4 * BEAT);
        // 287.8 ticks at 60 BPM, a fourth up.
        s.add_sample("short.wav", AudioBuffer { sample_rate: RATE, channels: vec![vec![0.2; 28_780]] });
        let channel = s.edit().channels.last_mut().unwrap();
        (channel.plugin.sample, channel.pitch) = ("short.wav".into(), 5.0);
        let whole = s.project.clips[0].clone();
        for end in [2 * BEAT, 2 * BEAT + 1, BEAT] {
            let small = (end..whole.end()).rev().fold(whole.clone(), |clip, to| s.trim_end(&clip, to, 1));
            assert_eq!(small, s.trim_end(&whole, end, 1));
        }
    }

    #[test]
    fn a_reversed_clip_longer_than_its_sample_plays_the_rest_where_it_was() {
        let mut s = reversed_clip(4 * BEAT);
        let [third, second, first, silence] = heard(&s);
        assert!(first > 0.01 && silence < 0.001, "it outlasts its sample: {:?}", heard(&s));
        // The silence is cut off its end first, then the sound.
        trim(&mut s, "playlist.cursorEndEarlier", 0);
        assert_heard(&s, [third, second, first, 0.0]);
        trim(&mut s, "playlist.cursorEndEarlier", 0);
        assert_heard(&s, [third, second, 0.0, 0.0]);
        run(&mut s, "edit.step", json!({"steps": -2}));
        trim(&mut s, "playlist.cursorStartLater", 0);
        assert_heard(&s, [0.0, second, first, 0.0]);
    }
}
