// SPDX-License-Identifier: MPL-2.0

mod midi;

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rnscripter::{AudioBus, AudioEvent};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::{TrackType, probe::Hint};
use symphonia::core::io::MediaSourceStream;

use crate::assets::Assets;

const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SAMPLES: usize = 64 * 1024 * 1024;

pub(crate) struct Playback {
    mixer: Arc<Mutex<Mixer>>,
    stream: Option<cpal::Stream>,
    attempted: bool,
    rate: usize,
    channels: usize,
    midi: Option<midi::Worker>,
    next_bgm_fade_ms: u32,
}

impl Playback {
    pub(crate) fn new() -> Self {
        Self {
            mixer: Arc::new(Mutex::new(Mixer::new())),
            stream: None,
            attempted: false,
            rate: 0,
            channels: 0,
            midi: None,
            next_bgm_fade_ms: 0,
        }
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        if let Ok(mut mixer) = self.mixer.lock() {
            mixer.paused = paused;
        }
    }

    pub(crate) fn set_wave_enabled(&self, enabled: bool) {
        if let Ok(mut mixer) = self.mixer.lock() {
            mixer.wave_enabled = enabled;
        }
    }

    pub(crate) fn set_wave_volume(&self, percent: u8) {
        if let Ok(mut mixer) = self.mixer.lock() {
            mixer.wave_volume = percent.min(100);
        }
    }

    pub(crate) fn wave_volume(&self) -> u8 {
        self.mixer.lock().map_or(100, |mixer| mixer.wave_volume)
    }

    pub(crate) fn voice_playing(&self) -> bool {
        self.mixer
            .lock()
            .is_ok_and(|mixer| mixer.waves.contains_key(&0))
    }

    pub(crate) fn bgm_playing(&self) -> bool {
        self.midi.as_ref().is_some_and(midi::Worker::is_active)
            || self.mixer.lock().is_ok_and(|mixer| mixer.bgm.is_some())
    }

    fn start_device(&mut self) -> Result<(), String> {
        if self.attempted {
            return Ok(());
        }
        self.attempted = true;
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no audio output device")?;
        let supported = device
            .default_output_config()
            .map_err(|error| error.to_string())?;
        let config = supported.config();
        let mixer = Arc::clone(&self.mixer);
        let callback = move |output: &mut [f32], _: &cpal::OutputCallbackInfo| {
            output.fill(0.0);
            if let Ok(mut mixer) = mixer.lock() {
                mixer.mix(output);
            }
        };
        let stream = device
            .build_output_stream(
                &config,
                callback,
                |error| eprintln!("RNScripter audio: {error}"),
                None,
            )
            .map_err(|error| error.to_string())?;
        stream.play().map_err(|error| error.to_string())?;
        self.rate = config.sample_rate.0 as usize;
        self.channels = config.channels as usize;
        self.stream = Some(stream);
        Ok(())
    }

    fn play_bgm(
        &mut self,
        assets: &Assets,
        path: &str,
        repeat: bool,
        offset_ms: u32,
    ) -> Result<(), String> {
        let fade = Fade::new(
            std::mem::take(&mut self.next_bgm_fade_ms),
            self.rate,
            self.channels,
            false,
        );
        let bytes = assets.read(path)?;
        check_source_size(&bytes)?;
        let loop_start = (u64::from(offset_ms) * self.rate as u64 / 1000) as usize * self.channels;
        if bytes.starts_with(b"MThd") {
            self.mixer
                .lock()
                .map_err(|_| "audio mixer is unavailable")?
                .bgm = None;
            if self.midi.is_none() {
                self.midi = Some(midi::Worker::start(
                    Arc::clone(&self.mixer),
                    self.rate,
                    self.channels,
                )?);
            }
            return self
                .midi
                .as_ref()
                .unwrap()
                .prepare(bytes, path, repeat, loop_start, fade);
        }
        let samples = decode(bytes, self.rate, self.channels)?;
        self.mixer
            .lock()
            .map_err(|_| "audio mixer is unavailable")?
            .bgm = Some(Track::new(samples, repeat, loop_start).with_fade(fade));
        Ok(())
    }

    pub(crate) fn handle(&mut self, event: AudioEvent, assets: &Assets) -> Result<(), String> {
        let clip = |playback: &Self, path: &str, repeat: bool, offset_ms: u32| {
            let encoded = assets.read(path)?;
            let samples = decode(encoded, playback.rate, playback.channels)?;
            let loop_start =
                (u64::from(offset_ms) * playback.rate as u64 / 1000) as usize * playback.channels;
            Ok::<_, String>(Track::new(samples, repeat, loop_start))
        };
        match event {
            AudioEvent::Bgm { .. }
            | AudioEvent::BgmLoopPoint { .. }
            | AudioEvent::LoopBgm { .. }
            | AudioEvent::Wave { .. }
            | AudioEvent::LoadWave { .. }
            | AudioEvent::InterfaceSound { .. }
            | AudioEvent::LegacyWave { .. } => {
                self.start_device()?;
                if self.stream.is_none() {
                    return Ok(());
                }
            }
            _ => {}
        }
        if matches!(
            event,
            AudioEvent::Bgm { .. }
                | AudioEvent::BgmLoopPoint { .. }
                | AudioEvent::BgmFadeOut { .. }
                | AudioEvent::StopBgm
                | AudioEvent::StopAll
        ) && let Some(midi) = &self.midi
        {
            midi.cancel();
        }
        let mut mixer = self
            .mixer
            .lock()
            .map_err(|_| "audio mixer is unavailable")?;
        match event {
            AudioEvent::Bgm { path, repeat } => {
                drop(mixer);
                self.play_bgm(assets, &path, repeat, 0)?;
            }
            AudioEvent::BgmLoopPoint { path, offset_ms } => {
                drop(mixer);
                self.play_bgm(assets, &path, true, offset_ms)?;
            }
            AudioEvent::LoopBgm { intro, body } => {
                drop(mixer);
                let intro = clip(self, &intro, false, 0)?;
                let body = clip(self, &body, true, 0)?;
                self.mixer
                    .lock()
                    .map_err(|_| "audio mixer is unavailable")?
                    .loop_bgm = Some((intro, body));
            }
            AudioEvent::Wave {
                channel,
                path,
                repeat,
            } => {
                drop(mixer);
                let track = clip(self, &path, repeat, 0)?;
                let mut mixer = self
                    .mixer
                    .lock()
                    .map_err(|_| "audio mixer is unavailable")?;
                mixer.loaded.remove(&channel);
                mixer.waves.insert(channel, track);
            }
            AudioEvent::LoadWave { channel, path } => {
                drop(mixer);
                let track = clip(self, &path, false, 0)?;
                let mut mixer = self
                    .mixer
                    .lock()
                    .map_err(|_| "audio mixer is unavailable")?;
                mixer.waves.remove(&channel);
                mixer.loaded.insert(channel, track);
            }
            AudioEvent::InterfaceSound { path } => {
                drop(mixer);
                let track = clip(self, &path, false, 0)?;
                self.mixer
                    .lock()
                    .map_err(|_| "audio mixer is unavailable")?
                    .interface = Some(track);
            }
            AudioEvent::LegacyWave { path, repeat } => {
                mixer.legacy_wave = None;
                drop(mixer);
                let track = clip(self, &path, repeat, 0)?;
                self.mixer
                    .lock()
                    .map_err(|_| "audio mixer is unavailable")?
                    .legacy_wave = Some(track);
            }
            AudioEvent::StopLegacyWave => mixer.legacy_wave = None,
            AudioEvent::PlayLoadedWave { channel, repeat } => {
                if let Some(track) = mixer.loaded.remove(&channel) {
                    mixer.waves.insert(channel, track);
                }
                if let Some(track) = mixer.waves.get_mut(&channel) {
                    track.cursor = 0;
                    track.repeat = repeat;
                }
            }
            AudioEvent::StopWave { channel } => {
                mixer.waves.remove(&channel);
                mixer.loaded.remove(&channel);
            }
            AudioEvent::BgmFadeIn { duration_ms } => self.next_bgm_fade_ms = duration_ms,
            AudioEvent::BgmFadeOut { duration_ms } => {
                let fade = Fade::new(duration_ms, self.rate, self.channels, true);
                if let (Some(track), Some(fade)) = (&mut mixer.bgm, fade) {
                    let gain = track.fade.as_ref().map_or(1.0, Fade::gain);
                    track.fade = Some(Fade { from: gain, ..fade });
                } else {
                    mixer.bgm = None;
                }
            }
            AudioEvent::StopBgm => {
                self.next_bgm_fade_ms = 0;
                mixer.bgm = None;
            }
            AudioEvent::StopLoopBgm => mixer.loop_bgm = None,
            AudioEvent::StopAll => {
                self.next_bgm_fade_ms = 0;
                mixer.bgm = None;
                mixer.loop_bgm = None;
                mixer.waves.clear();
                mixer.loaded.clear();
                mixer.interface = None;
                mixer.legacy_wave = None;
            }
            AudioEvent::Volume { bus, percent } => {
                mixer.gain[bus.index()] = f32::from(percent) / 100.0;
                for (&channel, track) in &mut mixer.waves {
                    if wave_bus(channel) == bus {
                        track.gain = None;
                    }
                }
                for (&channel, track) in &mut mixer.loaded {
                    if wave_bus(channel) == bus {
                        track.gain = None;
                    }
                }
            }
            AudioEvent::ChannelVolume { channel, percent } => {
                let gain = Some(f32::from(percent) / 100.0);
                if let Some(track) = mixer.waves.get_mut(&channel) {
                    track.gain = gain;
                }
                if let Some(track) = mixer.loaded.get_mut(&channel) {
                    track.gain = gain;
                }
            }
        }
        Ok(())
    }
}

struct Mixer {
    bgm: Option<Track>,
    loop_bgm: Option<(Track, Track)>,
    waves: BTreeMap<u16, Track>,
    loaded: BTreeMap<u16, Track>,
    interface: Option<Track>,
    legacy_wave: Option<Track>,
    gain: [f32; 3],
    wave_enabled: bool,
    wave_volume: u8,
    paused: bool,
}

impl Mixer {
    fn new() -> Self {
        Self {
            bgm: None,
            loop_bgm: None,
            waves: BTreeMap::new(),
            loaded: BTreeMap::new(),
            interface: None,
            legacy_wave: None,
            gain: [1.0; 3],
            wave_enabled: true,
            wave_volume: 100,
            paused: false,
        }
    }

    fn mix(&mut self, output: &mut [f32]) {
        if self.paused {
            return;
        }
        let gain = self.gain;
        if self
            .bgm
            .as_mut()
            .is_some_and(|track| !track.mix_bgm(output, gain[AudioBus::Music.index()]))
        {
            self.bgm = None;
        }
        if let Some((intro, body)) = &mut self.loop_bgm {
            let effect_gain = gain[AudioBus::Effects.index()];
            let (written, _) = intro.mix(output, effect_gain);
            body.mix(&mut output[written..], effect_gain);
        }
        let wave_gain = if self.wave_enabled {
            f32::from(self.wave_volume) / 100.0
        } else {
            0.0
        };
        let effect_gain = gain[AudioBus::Effects.index()] * wave_gain;
        for slot in [&mut self.interface, &mut self.legacy_wave] {
            if slot
                .as_mut()
                .is_some_and(|track| !track.mix(output, effect_gain).1)
            {
                *slot = None;
            }
        }
        self.waves.retain(|&channel, track| {
            let channel_gain = track.gain.unwrap_or(gain[wave_bus(channel).index()]);
            track.mix(output, channel_gain * wave_gain).1
        });
        for sample in output {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
}

fn wave_bus(channel: u16) -> AudioBus {
    if channel == 0 {
        AudioBus::Voice
    } else {
        AudioBus::Effects
    }
}

struct Fade {
    from: f32,
    to: f32,
    frames: usize,
    position: usize,
    channels: usize,
}

impl Fade {
    fn new(duration_ms: u32, rate: usize, channels: usize, fade_out: bool) -> Option<Self> {
        let frames = (u64::from(duration_ms) * rate as u64 / 1000) as usize;
        (frames > 0 && channels > 0).then_some(Self {
            from: if fade_out { 1.0 } else { 0.0 },
            to: if fade_out { 0.0 } else { 1.0 },
            frames,
            position: 0,
            channels,
        })
    }

    fn gain(&self) -> f32 {
        let progress = self.position as f32 / self.frames as f32;
        self.from + (self.to - self.from) * progress
    }
}

struct Track {
    samples: Vec<f32>,
    cursor: usize,
    loop_start: usize,
    repeat: bool,
    gain: Option<f32>,
    fade: Option<Fade>,
}

impl Track {
    fn new(samples: Vec<f32>, repeat: bool, loop_start: usize) -> Self {
        let loop_start = if loop_start < samples.len() {
            loop_start
        } else {
            0
        };
        Self {
            samples,
            cursor: 0,
            loop_start,
            repeat,
            gain: None,
            fade: None,
        }
    }

    fn with_fade(mut self, fade: Option<Fade>) -> Self {
        self.fade = fade;
        self
    }

    fn mix_bgm(&mut self, output: &mut [f32], gain: f32) -> bool {
        let Some(mut fade) = self.fade.take() else {
            return self.mix(output, gain).1;
        };
        let fade_samples = (fade.frames - fade.position)
            .saturating_mul(fade.channels)
            .min(output.len());
        let output = if fade.to == 0.0 {
            &mut output[..fade_samples]
        } else {
            output
        };
        let (written, playing) = self.mix(output, gain);
        for samples in output[..written.min(fade_samples)].chunks_mut(fade.channels) {
            let gain = fade.gain();
            samples.iter_mut().for_each(|sample| *sample *= gain);
            fade.position += 1;
        }
        if fade.position < fade.frames {
            self.fade = Some(fade);
            playing
        } else {
            playing && fade.to != 0.0
        }
    }

    fn mix(&mut self, output: &mut [f32], gain: f32) -> (usize, bool) {
        let mut written = 0;
        while written < output.len() {
            if self.cursor == self.samples.len() {
                if !self.repeat {
                    break;
                }
                self.cursor = self.loop_start;
            }
            let count = (output.len() - written).min(self.samples.len() - self.cursor);
            for (out, sample) in output[written..written + count]
                .iter_mut()
                .zip(&self.samples[self.cursor..self.cursor + count])
            {
                *out += sample * gain;
            }
            written += count;
            self.cursor += count;
        }
        (written, self.repeat || self.cursor < self.samples.len())
    }
}

fn check_source_size(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err("audio file exceeds size limit".into());
    }
    Ok(())
}

fn decode(bytes: Vec<u8>, rate: usize, channels: usize) -> Result<Vec<f32>, String> {
    check_source_size(&bytes)?;
    let input = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), input, Default::default(), Default::default())
        .map_err(|error| error.to_string())?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("audio stream has no track")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or("audio format is unavailable")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|error| error.to_string())?;
    let mut input_spec = None;
    let mut samples = Vec::new();
    let mut packet_samples = Vec::<f32>::new();
    while let Some(packet) = format.next_packet().map_err(|error| error.to_string())? {
        if packet.track_id != track_id {
            continue;
        }
        let audio = decoder.decode(&packet).map_err(|error| error.to_string())?;
        let spec = (
            audio.spec().rate() as usize,
            audio.spec().channels().count(),
        );
        if spec.0 == 0 || spec.1 == 0 || *input_spec.get_or_insert(spec) != spec {
            return Err("audio format changed while decoding".into());
        }
        if audio.samples_interleaved() > MAX_SAMPLES - samples.len() {
            return Err("decoded audio exceeds size limit".into());
        }
        audio.copy_to_vec_interleaved(&mut packet_samples);
        samples.extend_from_slice(&packet_samples);
    }
    let (source_rate, source_channels) = input_spec.ok_or("audio has no playable data")?;
    let frames = samples.len() / source_channels;
    let output_frames = frames.checked_mul(rate).ok_or("audio length overflow")? / source_rate;
    if output_frames == 0 || channels == 0 || output_frames > MAX_SAMPLES / channels {
        return Err("audio output exceeds size limit or is empty".into());
    }
    if source_rate == rate && source_channels == channels {
        return Ok(samples);
    }

    let mut output = Vec::with_capacity(output_frames * channels);
    let sample = |frame: usize, channel: usize| {
        let begin = frame * source_channels;
        if channels == 1 && source_channels > 1 {
            samples[begin..begin + source_channels].iter().sum::<f32>() / source_channels as f32
        } else {
            samples[begin + channel.min(source_channels - 1)]
        }
    };
    for index in 0..output_frames {
        let position = index * source_rate;
        let first = position / rate;
        let second = (first + 1).min(frames - 1);
        let fraction = (position % rate) as f32 / rate as f32;
        for channel in 0..channels {
            let start = sample(first, channel);
            output.push(start + (sample(second, channel) - start) * fraction);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data_len).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(48_000u32.to_le_bytes());
        bytes.extend(96_000u32.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_len.to_le_bytes());
        bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        bytes
    }

    #[test]
    fn midi_renders_audible_pcm_that_uses_the_music_controls() {
        // One General MIDI piano note for a quarter note at the default tempo.
        let midi = b"MThd\0\0\0\x06\0\0\0\x01\0\x60MTrk\0\0\0\x0f\0\xc0\0\0\x90\x3c\x60\x60\x80\x3c\0\0\xff\x2f\0";
        let samples = midi::render(midi, 48_000, 1, &|| false).unwrap().unwrap();
        assert_eq!(samples.len(), 24_000);
        assert!(samples.iter().all(|sample| sample.is_finite()));
        let offset = samples
            .iter()
            .position(|sample| sample.abs() > 0.01)
            .unwrap();
        let mut mixer = Mixer::new();
        mixer.bgm = Some(Track::new(samples.clone(), true, offset));
        mixer.gain[AudioBus::Music.index()] = 0.5;
        let mut block = vec![0.0; samples.len()];
        mixer.mix(&mut block);
        assert!(
            block
                .iter()
                .zip(&samples)
                .all(|(out, sample)| *out == *sample * 0.5)
        );
        mixer.paused = true;
        let mut next = [0.0];
        mixer.mix(&mut next);
        assert_eq!(next, [0.0]);
        mixer.paused = false;
        mixer.mix(&mut next);
        assert_eq!(next, [samples[offset] * 0.5]);
    }

    #[test]
    fn legacy_wave_uses_effects_gain_and_keeps_numbered_voice() {
        let mut mixer = Mixer::new();
        mixer.gain[AudioBus::Effects.index()] = 0.5;
        mixer.legacy_wave = Some(Track::new(vec![0.25, 0.5], true, 0));
        mixer.waves.insert(0, Track::new(vec![0.125], true, 0));
        let mut sample = [0.0];
        mixer.mix(&mut sample);
        assert_eq!(sample, [0.25]);

        mixer.paused = true;
        sample.fill(0.0);
        mixer.mix(&mut sample);
        assert_eq!(sample, [0.0]);
        mixer.paused = false;
        mixer.mix(&mut sample);
        assert_eq!(sample, [0.375]);

        mixer.legacy_wave = None;
        sample.fill(0.0);
        mixer.mix(&mut sample);
        assert_eq!(sample, [0.125]);
    }

    #[test]
    fn wave_controls_scale_voice_and_effects_with_their_script_gains() {
        let playback = Playback::new();
        assert_eq!(playback.wave_volume(), 100);
        let track = |sample| Track::new(vec![sample], true, 0);
        {
            let mut mixer = playback.mixer.lock().unwrap();
            mixer.gain[AudioBus::Music.index()] = 0.5;
            mixer.gain[AudioBus::Voice.index()] = 0.25;
            mixer.gain[AudioBus::Effects.index()] = 0.5;
            mixer.bgm = Some(track(0.125));
            mixer.loop_bgm = Some((Track::new(vec![0.125], false, 0), track(0.25)));
            mixer.waves.insert(0, track(0.25));
            mixer.waves.insert(1, track(0.125));
            mixer.waves.insert(2, track(0.25));
            mixer.waves.get_mut(&2).unwrap().gain = Some(0.75);
            mixer.legacy_wave = Some(track(0.125));
            mixer.interface = Some(track(0.0625));
        }
        let mix = || {
            let mut sample = [0.0];
            playback.mixer.lock().unwrap().mix(&mut sample);
            sample[0]
        };
        assert_eq!(mix(), 0.53125);
        playback.set_wave_volume(50);
        assert_eq!(playback.wave_volume(), 50);
        assert_eq!(mix(), 0.390625);

        playback.set_wave_enabled(false);
        playback.mixer.lock().unwrap().interface = Some(Track::new(vec![0.25], false, 0));
        assert_eq!(mix(), 0.1875);
        assert!(playback.mixer.lock().unwrap().interface.is_none());
        assert_eq!(playback.wave_volume(), 50);

        playback.set_wave_enabled(true);
        assert_eq!(mix(), 0.375);
        playback.set_wave_volume(0);
        assert_eq!(mix(), 0.1875);
        playback.set_wave_volume(200);
        assert_eq!(playback.wave_volume(), 100);
        assert_eq!(mix(), 0.5625);
    }

    #[test]
    fn bgm_fade_preserves_stereo_gain_and_resumes_from_the_same_frame() {
        let mut mixer = Mixer::new();
        mixer.gain[AudioBus::Music.index()] = 0.5;
        mixer.bgm =
            Some(Track::new(vec![1.0, -1.0], true, 0).with_fade(Fade::new(4, 1_000, 2, false)));
        let mut first = [0.0; 4];
        mixer.mix(&mut first);
        assert_eq!(first, [0.0, 0.0, 0.125, -0.125]);
        mixer.paused = true;
        let mut paused = [0.0; 8];
        mixer.mix(&mut paused);
        assert_eq!(paused, [0.0; 8]);
        mixer.paused = false;
        let mut resumed = [0.0; 6];
        mixer.mix(&mut resumed);
        assert_eq!(resumed, [0.25, -0.25, 0.375, -0.375, 0.5, -0.5]);

        mixer.bgm.as_mut().unwrap().fade = Fade::new(2, 1_000, 2, true);
        mixer.waves.insert(1, Track::new(vec![0.25, 0.25], true, 0));
        let mut stopped = [0.0; 6];
        mixer.mix(&mut stopped);
        assert_eq!(stopped, [0.75, -0.25, 0.5, 0.0, 0.25, 0.25]);
        assert!(mixer.bgm.is_none());
    }

    #[test]
    fn intro_and_loop_share_the_same_buffer_after_resume() {
        let intro = decode(wave(&[8192, 16384, 4096]), 48_000, 1).unwrap();
        let body = decode(wave(&[-8192, -16384]), 48_000, 1).unwrap();
        let mut mixer = Mixer::new();
        mixer.loop_bgm = Some((Track::new(intro, false, 0), Track::new(body, true, 0)));
        let mut first = [0.0; 2];
        mixer.mix(&mut first);
        assert_eq!(first, [0.25, 0.5]);
        mixer.paused = true;
        let mut halted = [0.0; 4];
        mixer.mix(&mut halted);
        assert_eq!(halted, [0.0; 4]);
        mixer.paused = false;
        let mut resumed = [0.0; 6];
        mixer.mix(&mut resumed);
        assert_eq!(resumed, [0.125, -0.25, -0.5, -0.25, -0.5, -0.25]);
    }

    #[test]
    fn bgm_playing_tracks_oneshot_completion_and_looping_tracks() {
        let playback = Playback::new();
        assert!(!playback.bgm_playing());
        {
            let mut mixer = playback.mixer.lock().unwrap();
            mixer.bgm = Some(Track::new(vec![0.25, 0.5], false, 0));
        }
        assert!(playback.bgm_playing());
        let mut output = [0.0; 2];
        playback.mixer.lock().unwrap().mix(&mut output);
        assert_eq!(output, [0.25, 0.5]);
        assert!(!playback.bgm_playing());

        {
            let mut mixer = playback.mixer.lock().unwrap();
            mixer.bgm = Some(Track::new(vec![0.25, 0.5], true, 0));
        }
        playback.mixer.lock().unwrap().mix(&mut output);
        assert!(playback.bgm_playing());
    }
}
