//! A small synthesizer with sound and pixel graphics: keys play notes, and an
//! oscilloscope shows the waveform. Notes are played by a system audio player on the
//! machine that runs the server.

use std::f32::consts::TAU;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, io, process};

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::layout::Rect;
use rex_block::ratatui::style::Stylize;
use rex_block::ratatui::text::Line;
use rex_block::ratatui::widgets::Widget;
use rex_block::serde_json::{self, Value, json};
use rex_block::{Block, Cx, Error, Event, Method, Picture, Plugin, Room, Spec};
use serde::{Deserialize, Serialize};

const RATE: u32 = 44_100;
const SECONDS: f32 = 0.9;
const VOICES: usize = 8;
const FRAME: Duration = Duration::from_millis(40);
/// The length of the waveform shown in the oscilloscope.
const WINDOW: f32 = 0.02;
/// Piano keys on the middle rows of the keyboard, starting at C.
const KEYS: &str = "awsedftgyhujk";
const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    /// Runs the audio player at volume 0, for tests.
    mute: bool,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wave {
    Sine,
    Triangle,
    Square,
    Saw,
}

#[derive(Clone, Serialize, Deserialize)]
struct State {
    wave: Wave,
    octave: u8,
    /// In percent.
    volume: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Play {
    note: u8,
}

struct Voice {
    note: u8,
    wave: Wave,
    began: Instant,
    player: Child,
    file: PathBuf,
}

struct Synth {
    mute: bool,
    state: State,
    voices: Vec<Voice>,
    count: u32,
    finished: u32,
    problem: Option<String>,
}

impl Wave {
    fn at(self, turns: f32) -> f32 {
        let t = turns.fract();
        match self {
            Self::Sine => (t * TAU).sin(),
            Self::Triangle => 1.0 - 4.0 * (t - 0.5).abs(),
            // These sound louder than the others, so lower their volume.
            Self::Square => 0.5 * if t < 0.5 { 1.0 } else { -1.0 },
            Self::Saw => 0.5 * (2.0 * t - 1.0),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Triangle => "triangle",
            Self::Square => "square",
            Self::Saw => "saw",
        }
    }
}

fn hertz(note: u8) -> f32 {
    440.0 * ((f32::from(note) - 69.0) / 12.0).exp2()
}

fn name(note: u8) -> String {
    format!(
        "{}{}",
        NAMES[usize::from(note % 12)],
        i32::from(note / 12) - 1
    )
}

/// One sample of a note, with a soft attack to avoid clicks and a gradual decay.
fn sample(note: u8, wave: Wave, t: f32) -> f32 {
    if !(0.0..SECONDS).contains(&t) {
        return 0.0;
    }
    let loudness = (t / 0.005).min(1.0) * (-4.0 * t).exp() * ((SECONDS - t) / 0.05).min(1.0);
    wave.at(t * hertz(note)) * loudness
}

fn wav(note: u8, wave: Wave) -> Vec<u8> {
    let count = (RATE as f32 * SECONDS) as u32;
    let mut out = Vec::with_capacity(44 + count as usize * 2);
    out.extend(b"RIFF");
    out.extend((36 + count * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // whole numbers
    out.extend(1u16.to_le_bytes()); // one channel
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend((count * 2).to_le_bytes());
    for i in 0..count {
        let v = sample(note, wave, i as f32 / RATE as f32);
        out.extend(((v * 0.8 * f32::from(i16::MAX)) as i16).to_le_bytes());
    }
    out
}

/// `afplay` is included in macOS; `pw-play` is part of PipeWire on Linux.
fn player(file: &PathBuf, volume: f32) -> io::Result<Child> {
    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/afplay");
        c.args(["-v", &volume.to_string()]);
        c
    } else {
        let mut c = Command::new("pw-play");
        c.arg(format!("--volume={volume}"));
        c
    };
    command
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

impl Synth {
    fn play(&mut self, note: u8, cx: &mut Cx<'_>) -> Result<(), String> {
        self.tidy();
        if self.voices.len() >= VOICES {
            return Err("too many notes at the same time".into());
        }
        self.count += 1;
        let id: String = cx.id().chars().filter(char::is_ascii_hexdigit).collect();
        let file = env::temp_dir().join(format!(
            "rex-synth-{}-{id}-{}.wav",
            process::id(),
            self.count
        ));
        let wave = self.state.wave;
        fs::write(&file, wav(note, wave)).map_err(|e| e.to_string())?;
        let volume = if self.mute {
            0.0
        } else {
            f32::from(self.state.volume) / 100.0
        };
        let player = player(&file, volume).map_err(|e| {
            let _ = fs::remove_file(&file);
            format!("cannot play: {e}")
        })?;
        self.voices.push(Voice {
            note,
            wave,
            began: Instant::now(),
            player,
            file,
        });
        cx.wake_in(FRAME);
        Ok(())
    }

    /// Removes audio players that have finished.
    fn tidy(&mut self) {
        let (finished, problem) = (&mut self.finished, &mut self.problem);
        self.voices.retain_mut(|v| match v.player.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                let _ = fs::remove_file(&v.file);
                *finished += 1;
                if !status.success() {
                    *problem = Some(format!("the audio player exited with {status}"));
                }
                false
            }
            Err(_) => false,
        });
    }

    fn scope(room: Rect) -> Rect {
        Rect::new(0, 1, room.width, room.height.saturating_sub(4))
    }
}

impl Drop for Synth {
    fn drop(&mut self) {
        for v in &mut self.voices {
            let _ = v.player.kill();
            let _ = v.player.wait();
            let _ = fs::remove_file(&v.file);
        }
    }
}

impl Block for Synth {
    type Options = Options;
    type State = State;

    fn spec() -> Spec {
        let integer = json!({"type": "integer"});
        Spec::new(
            "demo.rust.synth",
            "Synth",
            "Play notes and see their waveform.",
        )
        .options(json!({"mute": {"type": "boolean"}}))
        .method(
            Method::new(
                "play",
                "Play a note by its MIDI number: 60 is C4, 69 is A4.",
            )
            .args(json!({"note": {"type": "integer", "minimum": 21, "maximum": 108}}))
            .returns(json!({"name": {"type": "string"}, "hertz": {"type": "number"}})),
        )
        .method(
            Method::new(
                "sound",
                "Get the number of notes playing now and played in total.",
            )
            .returns(json!({
                "playing": integer, "finished": integer, "problem": {"type": ["string", "null"]},
            })),
        )
    }

    fn new(options: Options, saved: Option<State>, _: &mut Cx<'_>) -> Result<Self, Error> {
        Ok(Self {
            mute: options.mute,
            state: saved.unwrap_or(State {
                wave: Wave::Sine,
                octave: 4,
                volume: 30,
            }),
            voices: Vec::new(),
            count: 0,
            finished: 0,
            problem: None,
        })
    }

    fn state(&self) -> State {
        self.state.clone()
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "play" => {
                let Play { note } = serde_json::from_value(args).map_err(Error::bad_request)?;
                if !(21..=108).contains(&note) {
                    return Err(Error::bad_request("note: use a number from 21 to 108"));
                }
                self.play(note, cx).map_err(Error::internal)?;
                cx.redraw();
                Ok(json!({"name": name(note), "hertz": hertz(note)}))
            }
            "sound" => {
                self.tidy();
                Ok(
                    json!({"playing": self.voices.len(), "finished": self.finished,
                    "problem": self.problem}),
                )
            }
            _ => Err(Error::method_not_found(method)),
        }
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        let Event::Key(key) = event else { return };
        if !key.is_down() {
            return;
        }
        let state = &mut self.state;
        match key.name().as_str() {
            "1" => state.wave = Wave::Sine,
            "2" => state.wave = Wave::Triangle,
            "3" => state.wave = Wave::Square,
            "4" => state.wave = Wave::Saw,
            "z" => state.octave = state.octave.saturating_sub(1).max(1),
            "x" => state.octave = (state.octave + 1).min(7),
            "+" => state.volume = (state.volume + 10).min(100),
            "-" => state.volume = state.volume.saturating_sub(10),
            other => {
                let mut chars = other.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    return;
                };
                let Some(step) = KEYS.find(c) else { return };
                let note = 12 * (self.state.octave + 1) + step as u8;
                self.problem = self.play(note.min(108), cx).err();
            }
        }
        cx.redraw();
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        self.tidy();
        if !self.voices.is_empty() {
            cx.wake_in(FRAME);
        }
        cx.redraw();
    }

    fn draw(&self, buffer: &mut Buffer) {
        let area = buffer.area;
        let row = |up: u16| {
            Rect::new(0, area.height.saturating_sub(up), area.width, 1).intersection(area)
        };
        let s = &self.state;
        let head = format!(
            " {}   octave {}   volume {}",
            s.wave.name(),
            s.octave,
            s.volume
        );
        Line::from(head)
            .bold()
            .render(area.intersection(Rect::new(0, 0, area.width, 1)), buffer);
        if let Some(problem) = &self.problem {
            Line::from(format!(" {problem}"))
                .red()
                .render(row(3), buffer);
        } else {
            let notes: Vec<_> = self.voices.iter().map(|v| name(v.note)).collect();
            Line::from(format!(" {}", notes.join(" ")))
                .cyan()
                .render(row(3), buffer);
        }
        Line::from(" a w s e d f t g y h u j k  play").render(row(2), buffer);
        Line::from(" 1-4 wave   z/x octave   -/+ volume")
            .dim()
            .render(row(1), buffer);
    }

    fn picture(&self, room: Room) -> Option<Picture> {
        let area = Self::scope(Rect::new(0, 0, room.columns, room.rows));
        let width = u32::from(area.width) * u32::from(room.cell_width);
        let height = u32::from(area.height) * u32::from(room.cell_height);
        // Enough detail for a line while keeping the data small in large panes.
        let shrink = width.div_ceil(960).max(height.div_ceil(480)).max(1);
        let (width, height) = (width / shrink, height / shrink);
        if width < 2 || height < 8 {
            return None;
        }
        let mut picture = Picture::new(area, width, height);
        for y in 0..height {
            for x in 0..width {
                let line = y == height / 2 || x % (width / 10).max(1) == 0;
                picture.set(x, y, if line { [28, 44, 52] } else { [12, 18, 24] });
            }
        }
        let half = height as f32 / 2.0;
        let mut last = None;
        for x in 0..width {
            let into = x as f32 / width as f32 * WINDOW;
            let sum: f32 = self
                .voices
                .iter()
                .map(|v| {
                    // Use whole periods so the waveform stands still.
                    let turn = 1.0 / hertz(v.note);
                    let t = (v.began.elapsed().as_secs_f32() / turn).floor() * turn;
                    sample(v.note, v.wave, t + into)
                })
                .sum();
            let y = (half - (sum * 0.6).clamp(-1.0, 1.0) * (half - 3.0)) as u32;
            let from = last.unwrap_or(y);
            for y in from.min(y)..=from.max(y) + 1 {
                picture.set(x, y, [90, 230, 170]);
            }
            last = Some(y);
        }
        Some(picture)
    }
}

fn main() -> io::Result<()> {
    Plugin::new().block::<Synth>().serve()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_file_has_the_length_that_it_says() {
        let file = wav(69, Wave::Sine);
        assert_eq!(&file[..4], b"RIFF");
        let said = u32::from_le_bytes([file[4], file[5], file[6], file[7]]);
        assert_eq!(said as usize, file.len() - 8);
        assert!((hertz(69) - 440.0).abs() < 0.01);
        assert_eq!((name(60), name(70)), ("C4".into(), "A#4".into()));
    }

    #[test]
    fn notes_begin_and_end_in_silence() {
        for wave in [Wave::Sine, Wave::Triangle, Wave::Square, Wave::Saw] {
            assert_eq!(sample(60, wave, 0.0), 0.0);
            assert_eq!(sample(60, wave, SECONDS), 0.0);
            assert!((0..1000).all(|i| sample(60, wave, i as f32 / 1000.0).abs() <= 1.0));
        }
    }
}
