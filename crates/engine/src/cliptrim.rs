//! Moving one edge of a playlist clip: the part that stays plays what it played there.

use loopcraft_project::{Channel, Clip, ClipSource, MAX_TICK, Tick, sampler};

use crate::Session;

impl Session {
    /// `clip` with its start moved to `to`, as near as its source and the `least` ticks it keeps allow.
    pub fn trim_start(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        if let Some(sound) = self.backwards(clip) {
            return sound.trim_start(clip, to, least);
        }
        let start = to.max(clip.start.saturating_sub(clip.offset)).min(clip.end().saturating_sub(least));
        let offset = clip.offset.saturating_add(start).saturating_sub(clip.start);
        Clip { start, len: clip.end() - start, offset, ..clip.clone() }
    }

    /// `clip` with its end moved to `to`, as near as its source and the `least` ticks it keeps allow.
    pub fn trim_end(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        if let Some(sound) = self.backwards(clip) {
            return sound.trim_end(clip, to, least);
        }
        Clip { len: to.saturating_sub(clip.start).max(least), ..clip.clone() }
    }

    /// What `clip` plays when it is reversed; `None` for one that plays forwards or not at all.
    fn backwards(&self, clip: &Clip) -> Option<Backwards> {
        let ClipSource::Audio { channel } = clip.source else { return None };
        let channel = self.project.channels.iter().find(|c| c.id == channel).filter(|_| clip.audio.reversed)?;
        let rate = sampler_rate(channel);
        // (How long a missing sample is, nobody knows.)
        let sample = self.clip_audio(clip).map_or(f64::from(MAX_TICK), |audio| audio.ticks() * tempo_stretch(channel, self.project.tempo));
        let from = (f64::from(clip.offset) + f64::from(clip.len) * rate).min(sample);
        (f64::from(clip.offset) < from).then_some(Backwards { from, sample, rate })
    }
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

/// A reversed clip plays its sample from the tick `from` back to the clip's offset, then silence.
struct Backwards {
    from: f64,
    /// The length of the whole sample, in ticks.
    sample: f64,
    /// The ticks of sample that a tick of the song plays.
    rate: f64,
}

impl Backwards {
    /// The song tick at which the clip falls silent: its end, unless it outlasts its sample.
    fn sound_end(&self, clip: &Clip) -> Tick {
        let heard = (self.from - f64::from(clip.offset)) / self.rate;
        // (Rounding noise is not another tick.)
        clip.start.saturating_add((heard - 0.01).ceil() as Tick).min(clip.end())
    }

    fn trim_start(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        if to <= clip.start {
            let unheard = ((self.sample - self.from) / self.rate) as Tick;
            let start = to.max(clip.start.saturating_sub(unheard));
            return Clip { start, len: clip.end() - start, ..clip.clone() };
        }
        // A silent end goes too: a clip that kept it would start from the end of its sample again.
        let end = self.sound_end(clip);
        let start = to.min(end.saturating_sub(least));
        if start <= clip.start {
            return clip.clone();
        }
        Clip { start, len: end - start, ..clip.clone() }
    }

    fn trim_end(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        let end = to.max(clip.start.saturating_add(least)).min(self.latest_end(clip));
        let len = end - clip.start;
        let outlasts = self.sound_end(clip) < clip.end();
        let offset = if end >= self.sound_end(clip) && outlasts { clip.offset } else { (self.from - f64::from(len) * self.rate).round() as Tick };
        Clip { len, offset, ..clip.clone() }
    }

    /// How late the clip can end: only one that plays from the end of its sample can outlast it.
    fn latest_end(&self, clip: &Clip) -> Tick {
        if self.sample - self.from < 1.0 {
            return MAX_TICK.max(clip.end());
        }
        clip.end().saturating_add((f64::from(clip.offset) / self.rate) as Tick)
    }
}

#[cfg(test)]
mod tests {
    use loopcraft_audio::{PlayMode, render_offline};
    use loopcraft_dsp::AudioBuffer;
    use loopcraft_project::{Plugin, PluginKind};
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

    /// How loud each of the first `BEATS` seconds of the song is, away from its edges.
    fn heard(s: &Session) -> [f32; BEATS] {
        let out = render_offline(s.project.clone(), s.bank(), RATE, PlayMode::Song, 0.0);
        let second = RATE as usize;
        std::array::from_fn(|beat| {
            let middle = out.channels[0].iter().skip(beat * second + second / 10).take(second * 8 / 10);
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
    fn a_reversed_clip_of_a_sampler_that_follows_the_tempo_plays_the_rest_where_it_was() {
        let mut s = reversed_clip(4 * BEAT);
        // Made for 80 BPM, the sample takes four seconds at 60.
        let sampler = &mut s.edit().channels.last_mut().unwrap().plugin;
        assert!(sampler.set(sampler::STRETCH, 1.0) && sampler.set(sampler::TEMPO, 80.0));
        assert_trims_keep_the_rest(&mut s);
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
