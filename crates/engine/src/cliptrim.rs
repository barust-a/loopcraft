//! Moving one edge of a playlist clip: the part that stays plays what it played there.

use loopcraft_project::{Clip, ClipSource, MAX_TICK, Tick};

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
        if !clip.audio.reversed || !matches!(clip.source, ClipSource::Audio { .. }) {
            return None;
        }
        let shown = clip.offset.saturating_add(clip.len);
        // (Rounding noise is not another tick; how long a missing sample is, nobody knows.)
        let sample = self.clip_audio(clip).map_or(MAX_TICK, |audio| (audio.ticks() - 0.01).ceil() as Tick);
        let from = shown.min(sample);
        (clip.offset < from).then_some(Backwards { from, sample })
    }
}

/// A reversed clip plays its sample from the tick `from` back to the clip's offset, then silence.
struct Backwards {
    from: Tick,
    /// The length of the whole sample.
    sample: Tick,
}

impl Backwards {
    /// The song tick at which the clip falls silent: its end, unless it outlasts its sample.
    fn sound_end(&self, clip: &Clip) -> Tick {
        clip.start.saturating_add(self.from - clip.offset)
    }

    fn trim_start(&self, clip: &Clip, to: Tick, least: Tick) -> Clip {
        if to <= clip.start {
            let start = to.max(clip.start.saturating_sub(self.sample - self.from));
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
        let sound_end = self.sound_end(clip);
        let offset = if end < sound_end {
            clip.offset + (sound_end - end)
        } else if sound_end < clip.end() {
            clip.offset
        } else {
            clip.offset.saturating_sub(end - sound_end)
        };
        Clip { len: end - clip.start, offset, ..clip.clone() }
    }

    /// How late the clip can end: only one that plays from the end of its sample can outlast it.
    fn latest_end(&self, clip: &Clip) -> Tick {
        if self.from == self.sample { MAX_TICK.max(clip.end()) } else { clip.end().saturating_add(clip.offset) }
    }
}

#[cfg(test)]
mod tests {
    use loopcraft_audio::{PlayMode, render_offline};
    use loopcraft_dsp::AudioBuffer;
    use loopcraft_project::{Channel, Plugin, PluginKind};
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
