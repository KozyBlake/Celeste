//! Small native TTS queue used by the desktop UI. It mirrors the operational
//! parts of Java's `TtsService`: serial playback, pause/drop semantics, and an
//! interruptible current utterance. Linux uses the same command-line engines
//! as `LinuxCommandTtsProvider`; macOS uses `say`, and Windows uses SAPI via
//! PowerShell.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const MIXED_CHARACTER_ALERT: &[u8] = include_bytes!("../resources/tts/mixed-character-alert.wav");
const NUISANCE_ALERT: &[u8] = include_bytes!("../resources/tts/bl_sfx_siren_chirp.wav");
/// A soft two-note chime for a prompt that opened while Celeste was not
/// the focused window. Deliberately not the siren: this says "look at me",
/// not "something is wrong".
const ATTENTION_ALERT: &[u8] = include_bytes!("../resources/tts/attention.wav");

// Keep the Windows script in one testable string. Rendering first and then
// playing the WAV mirrors Scarlet's reliable path and avoids SAPI silently
// choosing an unavailable output endpoint in VMs or remote sessions.
// Plays a rendered wave file. Like the synthesis script, the path travels
// in the environment: arguments written after `-Command` are appended to
// the command text rather than bound to `$args`, so `$args[0]` was always
// null here and the chime never played.
#[cfg(target_os = "windows")]
const WINDOWS_PLAY_SCRIPT: &str = "$ErrorActionPreference='Stop'; \
     $p=[System.Media.SoundPlayer]::new($env:CELESTE_SFX_WAV); \
     try { $p.PlaySync() } finally { $p.Dispose() }";

const WINDOWS_SAPI_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
$wav=$env:CELESTE_TTS_WAV
$s=$null
try {
  Add-Type -AssemblyName System.Speech
  $s=[System.Speech.Synthesis.SpeechSynthesizer]::new()
  $v=$env:CELESTE_TTS_VOICE
  if (![string]::IsNullOrWhiteSpace($v)) {
    try { $s.SelectVoice($v) } catch { }
  }
  $vol=$env:CELESTE_TTS_VOLUME
  if (![string]::IsNullOrWhiteSpace($vol)) {
    try { $s.Volume=[int]$vol } catch { }
  }
  $s.SetOutputToWaveFile($wav)
  $s.Speak($env:CELESTE_TTS_TEXT)
  $s.SetOutputToNull()
  $s.Dispose()
  $s=$null
  $p=[System.Media.SoundPlayer]::new($wav)
  $p.PlaySync()
  $p.Dispose()
} catch {
  [Console]::Error.WriteLine($_.Exception.ToString())
  exit 1
} finally {
  if ($null -ne $s) { $s.Dispose() }
  if (![string]::IsNullOrWhiteSpace($wav)) { Remove-Item -LiteralPath $wav -Force -ErrorAction SilentlyContinue }
}
"#;

#[derive(Debug, Clone)]
enum Engine {
    Espeak(PathBuf),
    SpdSay(PathBuf),
    Flite(PathBuf),
    /// SVOX Pico. Enumerated by `tts_voices` because Java offers it, so it
    /// has to be speakable too — offering a voice that cannot be spoken is
    /// worse than not offering it.
    Pico(PathBuf),
    Festival(PathBuf),
    RhVoice(PathBuf),
    MacSay(PathBuf),
    PowerShell(PathBuf),
}

impl Engine {
    /// The engine named by a `engine/voice` id, falling back to whatever
    /// is installed when the id has no prefix (a setting saved before
    /// prefixes existed) or names an engine that is not present.
    ///
    /// Without this the app picked one engine at startup and used it for
    /// every voice, so choosing a Flite voice ran eSpeak with a voice name
    /// eSpeak has never heard of.
    fn for_voice(voice: &str) -> Option<Self> {
        let engine = celeste_core::tts_voices::VoiceId::parse(voice).engine;
        let found = match engine.as_str() {
            "espeak-ng" | "espeak" => find_on_path(&engine).map(Self::Espeak),
            "flite" => find_on_path("flite").map(Self::Flite),
            "pico2wave" => find_on_path("pico2wave").map(Self::Pico),
            "festival" => find_on_path("festival").map(Self::Festival),
            "rhvoice" => celeste_core::tts_voices::find_rhvoice().map(Self::RhVoice),
            "say" => find_on_path("say").map(Self::MacSay),
            "sapi" => find_on_path("powershell")
                .or_else(|| find_on_path("pwsh"))
                .map(Self::PowerShell),
            _ => None,
        };
        found.or_else(Self::detect)
    }

    fn detect() -> Option<Self> {
        if cfg!(target_os = "linux") {
            find_on_path("espeak-ng")
                .or_else(|| find_on_path("espeak"))
                .map(Self::Espeak)
                .or_else(|| find_on_path("spd-say").map(Self::SpdSay))
                .or_else(|| find_on_path("flite").map(Self::Flite))
                .or_else(|| find_on_path("festival").map(Self::Festival))
                .or_else(|| celeste_core::tts_voices::find_rhvoice().map(Self::RhVoice))
        } else if cfg!(target_os = "macos") {
            find_on_path("say").map(Self::MacSay)
        } else if cfg!(target_os = "windows") {
            find_on_path("powershell")
                .or_else(|| find_on_path("pwsh"))
                .map(Self::PowerShell)
        } else {
            None
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Espeak(_) => "eSpeak",
            Self::Pico(_) => "Pico",
            Self::Festival(_) => "Festival",
            Self::RhVoice(_) => "RHVoice",
            Self::SpdSay(_) => "Speech Dispatcher",
            Self::Flite(_) => "Flite",
            Self::MacSay(_) => "macOS say",
            Self::PowerShell(_) => "Windows SAPI",
        }
    }

    /// Has the engine turn `text` into a WAV, for [`play_clip`] to play.
    ///
    /// Java never lets the synthesizer play its own audio on Linux, so that
    /// the announcement shows up in the volume mixer and follows whichever
    /// output device the user selected. eSpeak left to itself opens a
    /// backend of its own choosing and ignores both, which is why TTS came
    /// out of the wrong device.
    ///
    /// `None` when this engine can't, and the caller then has it play
    /// directly, as Java falls back to Java Sound.
    #[cfg(target_os = "linux")]
    fn render(&self, text: &str, voice: &str) -> Option<Vec<u8>> {
        // The engines only write files. Dropped, and so deleted, as soon as
        // it has been read.
        let file = TempFile(celeste_core::paths::sound_scratch_dir().join(format!(
            "celeste-tts-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )));
        let wav = &file.0;
        // The voice id carries its engine as a prefix; the engine only
        // wants the name.
        let name = celeste_core::tts_voices::VoiceId::parse(voice).voice;
        let name = name.trim();
        let text = &*celeste_core::tts_voices::safe_text_arg(text);
        // How each engine is asked to render to a file. spd-say is absent
        // on purpose: it hands text to speech-dispatcher, which does its
        // own playback and cannot write a wav for us.
        let mut synth = match self {
            Self::Espeak(engine) => {
                let mut command = Command::new(engine);
                command.arg("-w").arg(wav);
                if !name.is_empty() {
                    command.args(["-v", name]);
                }
                command.arg(text);
                command
            }
            Self::Flite(engine) => {
                let mut command = Command::new(engine);
                if !name.is_empty() {
                    command.args(["-voice", name]);
                }
                command.args(["-t", text]).arg("-o").arg(wav);
                command
            }
            Self::Pico(engine) => {
                let mut command = Command::new(engine);
                if !name.is_empty() {
                    command.args(["-l", name]);
                }
                command.arg("-w").arg(wav).arg(text);
                command
            }
            _ => return None,
        };
        let synthesized = synth
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut child| wait_at_most(&mut child, SYNTHESIS_LIMIT));
        match synthesized {
            Ok(status) if status.success() => {}
            Ok(status) => {
                tracing::warn!("TTS: the speech synthesizer exited with {status}");
                return None;
            }
            Err(err) => {
                tracing::warn!("TTS: could not run the speech synthesizer: {err}");
                return None;
            }
        }
        let clip = std::fs::read(wav).unwrap_or_default();
        if clip.is_empty() {
            tracing::warn!("TTS: the speech synthesizer produced no audio");
            return None;
        }
        Some(clip)
    }

    fn spawn(&self, text: &str, voice: &str, volume: i32) -> std::io::Result<Playing> {
        #[cfg(target_os = "linux")]
        if let Some(clip) = self.render(text, voice) {
            match play_clip(clip.into(), volume) {
                Ok(playing) => return Ok(playing),
                Err(error) => tracing::debug!(%error, "TTS: leaving the speech engine to play for itself"),
            }
        }
        // The engines that play for themselves, or nothing else could, so
        // each has to attenuate itself. Flite and pico2wave have no volume control
        // of their own; pico cannot play audio at all without the player
        // stage, so neither is a practical gap.
        let volume = volume.clamp(0, 100);
        // The stored id is `engine/voice`; command-line synthesizers only
        // understand the voice portion. Keeping the prefix here made macOS
        // and direct Linux playback silently fall back to their defaults.
        let voice = celeste_core::tts_voices::VoiceId::parse(voice).voice;
        let voice = voice.trim();
        let text = &*celeste_core::tts_voices::safe_text_arg(text);
        let mut command = match self {
            Self::Espeak(path) => {
                let mut command = Command::new(path);
                if !voice.is_empty() {
                    command.args(["-v", voice]);
                }
                // eSpeak amplitude is 0-200 with 100 as its default, so a
                // percentage maps straight onto it.
                if volume < 100 {
                    command.args(["-a", &volume.to_string()]);
                }
                command.arg(text);
                command
            }
            Self::SpdSay(path) => {
                let mut command = Command::new(path);
                // speech-dispatcher takes -100..100 relative to the voice's
                // own level, so full volume is 0 rather than 100.
                if volume < 100 {
                    command.args(["-i", &(volume - 100).to_string()]);
                }
                command.args(["--wait", text]);
                command
            }
            Self::Flite(path) => {
                let mut command = Command::new(path);
                if !voice.is_empty() {
                    command.args(["-voice", voice]);
                }
                command.args(["-t", text]);
                command
            }
            Self::Pico(path) => {
                // pico2wave cannot play audio itself: it only writes a wav,
                // so there is nothing to hear from it alone. `render` handles
                // it above; reaching here means nothing could play that.
                let mut command = Command::new(path);
                command.args(["-w", "/dev/null"]).arg(text);
                command
            }
            Self::Festival(path) => {
                // Festival's `--tts -` reads from stdin. This avoids Scheme
                // escaping and preserves quotes and Unicode in callouts.
                let mut command = Command::new(path);
                if !voice.is_empty() {
                    command.args(["-b", &format!("({voice})")]);
                }
                command.args(["--tts", "-"]);
                command
            }
            Self::RhVoice(path) => {
                // RHVoice-test reads UTF-8 text from stdin. Keeping it out
                // of command arguments preserves names and punctuation.
                let mut command = Command::new(path);
                if !voice.is_empty() {
                    command.args(["-p", voice]);
                }
                if volume < 100 {
                    command.args(["-v", &volume.to_string()]);
                }
                command
            }
            Self::MacSay(path) => {
                let mut command = Command::new(path);
                if !voice.is_empty() {
                    command.args(["-v", voice]);
                }
                // `say` has no volume flag; the embedded command is how its
                // own markup sets one, and it applies to the rest of the
                // utterance.
                if volume < 100 {
                    command.arg(format!("[[volm {:.2}]]{text}", f64::from(volume) / 100.0));
                } else {
                    command.arg(text);
                }
                command
            }
            Self::PowerShell(path) => {
                let mut command = Command::new(path);
                // Passing an empty default-voice argument through
                // `powershell -Command` is unreliable: Windows PowerShell
                // can collapse it, shifting the text into `$args[0]` and
                // leaving nothing to speak. Environment values preserve
                // both strings verbatim, including quotes and non-ASCII.
                let wav = std::env::temp_dir().join(format!(
                    "celeste-sapi-{}-{}.wav",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_nanos())
                        .unwrap_or_default()
                ));
                command
                    .env("CELESTE_TTS_VOICE", voice)
                    .env("CELESTE_TTS_TEXT", text)
                    .env("CELESTE_TTS_VOLUME", volume.to_string())
                    .env("CELESTE_TTS_WAV", &wav);
                command.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    WINDOWS_SAPI_SCRIPT,
                ]);
                // A GUI application must not flash a console window for
                // every announcement or voice preview.
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    command.creation_flags(CREATE_NO_WINDOW);
                }
                command
            }
        };
        let stdin_text = matches!(self, Self::Festival(_) | Self::RhVoice(_));
        let mut child = command
            .stdin(if stdin_text { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::null())
            // Kept, not discarded: the Windows script writes the SAPI
            // exception here, and a GUI process has no console for it to
            // land in. Without this a failing voice is silent in every
            // sense - no audio and no reason.
            .stderr(Stdio::piped())
            .spawn()?;
        if stdin_text {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(text.as_bytes())?;
            }
        }
        Ok(Playing::Program(child))
    }
}

/// What is being heard now.
enum Playing {
    /// An engine or player making the sound itself.
    Program(Child),
    /// A player reading a clip from a file, which goes when it is done.
    #[cfg(target_os = "linux")]
    ProgramWithFile(Child, #[allow(dead_code)] TempFile),
    #[cfg(target_os = "linux")]
    Clip(Clip),
}

/// How it ended.
enum Finished {
    Fine,
    Failed(std::process::ExitStatus, Option<Box<dyn std::io::Read + Send>>),
}

impl Playing {
    fn child(&mut self) -> Option<&mut Child> {
        match self {
            Self::Program(child) => Some(child),
            #[cfg(target_os = "linux")]
            Self::ProgramWithFile(child, _) => Some(child),
            #[cfg(target_os = "linux")]
            Self::Clip(_) => None,
        }
    }

    /// Cuts it off. Returns whether it could.
    fn stop(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if let Self::Clip(clip) = self {
            clip.player.stop();
            return true;
        }
        self.child().is_some_and(|child| child.kill().is_ok())
    }

    /// Waits for a stopped program to be gone, so none is left behind.
    fn reap(&mut self) {
        if let Some(child) = self.child() {
            let _ = child.wait();
        }
    }

    fn finished(&mut self) -> Option<Finished> {
        #[cfg(target_os = "linux")]
        if let Self::Clip(clip) = self {
            return clip.is_over().then_some(Finished::Fine);
        }
        let child = self.child()?;
        let status = child.try_wait().ok().flatten()?;
        if status.success() {
            return Some(Finished::Fine);
        }
        let errors = child.stderr.take().map(|errors| Box::new(errors) as Box<dyn std::io::Read + Send>);
        Some(Finished::Failed(status, errors))
    }
}

/// A clip Celeste is playing itself.
///
/// The output is opened for each one, as a player program would: it then
/// follows the device chosen in the sound settings, and outlives the sound
/// server being restarted.
#[cfg(target_os = "linux")]
struct Clip {
    player: rodio::Player,
    _output: rodio::MixerDeviceSink,
    /// The sound server went away; the player would wait for it for ever.
    lost: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl Clip {
    /// Kept playing after the sound, so the last of it has left the sound
    /// server's own buffer before the output closes.
    const TAIL: Duration = Duration::from_millis(150);

    fn start(wav: std::borrow::Cow<'static, [u8]>, volume: i32) -> Result<Self, Box<dyn std::error::Error>> {
        use rodio::Source;
        let sound = rodio::Decoder::new_wav(std::io::Cursor::new(wav))?;
        let silence = rodio::source::Zero::new(sound.channels(), sound.sample_rate()).take_duration(Self::TAIL);
        let lost = Arc::new(AtomicBool::new(false));
        let on_error = lost.clone();
        let mut output = rodio::DeviceSinkBuilder::from_default_device()?
            // About a twentieth of a second. Left to itself PulseAudio may
            // hold two seconds, and a skip or the next clip waits for that.
            .with_buffer_size(rodio::cpal::BufferSize::Fixed(2048))
            .with_error_callback(move |error| {
                tracing::debug!(%error, "TTS: the sound output reported a problem");
                use rodio::cpal::ErrorKind::{DeviceNotAvailable, HostUnavailable, StreamInvalidated};
                if matches!(error.kind(), DeviceNotAvailable | HostUnavailable | StreamInvalidated) {
                    on_error.store(true, Ordering::SeqCst);
                }
            })
            .open_stream()?;
        output.log_on_drop(false);
        let player = rodio::Player::connect_new(output.mixer());
        player.set_volume(volume.clamp(0, 100) as f32 / 100.0);
        player.append(sound);
        player.append(silence);
        Ok(Self { player, _output: output, lost })
    }

    fn is_over(&self) -> bool {
        self.player.empty() || self.lost.load(Ordering::SeqCst)
    }
}

/// Plays a WAV: Celeste itself, or a player program where the sound system
/// can't be reached or one was asked for.
///
/// `CELESTE_TTS_PLAYER` (or `SCARLET_TTS_PLAYER`, Java's name) asks for one,
/// and may include arguments.
#[cfg(target_os = "linux")]
fn play_clip(wav: std::borrow::Cow<'static, [u8]>, volume: i32) -> std::io::Result<Playing> {
    if player_override().is_none() {
        match Clip::start(wav.clone(), volume) {
            Ok(clip) => return Ok(Playing::Clip(clip)),
            Err(error) => tracing::debug!(%error, "TTS: could not reach the sound system; trying a player program"),
        }
    }
    let prefix = resolve_player_prefix().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the sound system could not be reached, and no WAV player is available (tried pw-play, paplay, and aplay)",
        )
    })?;
    let (player, args) = prefix.split_first().expect("non-empty player command");
    let file = TempFile(celeste_core::paths::sound_scratch_dir().join(format!(
        "celeste-clip-{}-{}.wav",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    )));
    // Never onto a file that is already there: the folder can be one that
    // everybody on this computer may write to.
    std::fs::File::options().write(true).create_new(true).open(&file.0)?.write_all(&wav)?;
    let child = Command::new(player)
        .args(args)
        .args(player_volume_args(player, volume))
        .arg(&file.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    Ok(Playing::ProgramWithFile(child, file))
}

/// Volume arguments for an external WAV player, as a percentage.
///
/// Only the players that can actually attenuate get arguments. `aplay`
/// has no volume option at all, and a player supplied through
/// `CELESTE_TTS_PLAYER` is the operator's own command -- guessing a flag
/// for either would be a spawn failure rather than a quieter clip, so both
/// are left at their own level.
#[cfg(target_os = "linux")]
fn player_volume_args(player: &str, percent: i32) -> Vec<String> {
    if percent >= 100 {
        return Vec::new();
    }
    let percent = percent.clamp(0, 100);
    let name = std::path::Path::new(player)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| player.to_string());
    match name.as_str() {
        // pw-play takes a linear 0.0-1.0 cubic-mapped volume.
        "pw-play" | "pw-cat" => vec![format!("--volume={:.3}", f64::from(percent) / 100.0)],
        // paplay's scale is 0-65536, where 65536 is the stream's own level.
        "paplay" => vec![format!("--volume={}", percent * 65536 / 100)],
        _ => Vec::new(),
    }
}

/// Port of `TtsService.resolvePlayerPrefix`. Java tries the
/// `scarlet.tts.player` system property, then `SCARLET_TTS_PLAYER`, then
/// `pw-play`, `paplay`, `aplay` in order. A Rust binary has no system
/// properties, so the environment variable is the override — under Celeste's
/// name first, with Java's still honoured so an existing launcher keeps
/// working.
#[cfg(target_os = "linux")]
fn resolve_player_prefix() -> Option<Vec<String>> {
    if let Some(chosen) = player_override() {
        return Some(chosen);
    }
    for player in ["pw-play", "paplay", "aplay"] {
        if let Some(path) = find_on_path(player) {
            return Some(vec![path.to_string_lossy().into_owned()]);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn player_override() -> Option<Vec<String>> {
    ["CELESTE_TTS_PLAYER", "SCARLET_TTS_PLAYER"].iter().find_map(|name| {
        let parts: Vec<String> = std::env::var(name).ok()?.split_whitespace().map(str::to_string).collect();
        (!parts.is_empty()).then_some(parts)
    })
}

enum Request {
    Speak {
        text: String,
        voice: String,
        generation: u64,
        marker: String,
    },
    Audio {
        alert: Alert,
        marker: String,
        generation: u64,
    },
    Shutdown,
}

pub struct TtsService {
    sender: mpsc::Sender<Request>,
    /// Playback level as a percentage, read by the worker when a clip is
    /// about to play rather than when it was queued -- so turning the
    /// slider down affects whatever speaks next, not just what is queued
    /// after it.
    volume_percent: Arc<AtomicI32>,
    paused: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    active: Arc<Mutex<Option<Playing>>>,
    /// Set by [`TtsService::skip`], consumed by the worker.
    ///
    /// Killing the active child alone is not enough: synthesis runs to
    /// completion *before* anything is playing, so a skip pressed while
    /// the engine is still rendering had nothing to kill, returned false,
    /// and the clip then started anyway — pressing Skip and hearing the
    /// line play is exactly the reported symptom.
    skip_requested: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    /// Announcements taken back before they began; see [`Self::withdraw`].
    withdrawn: Arc<Mutex<Vec<String>>>,
    /// Number of speech/sound requests either queued or currently playing.
    /// The guided tour uses this to wait for an introduction or example to
    /// actually finish before moving to the next part of its demonstration.
    pending: Arc<AtomicU64>,
    engine_name: Option<&'static str>,
    mixed_character_alert: Option<Alert>,
    nuisance_alert: Option<Alert>,
    attention_alert: Option<Alert>,
}

impl Default for TtsService {
    fn default() -> Self {
        Self::new()
    }
}

impl TtsService {
    #[must_use]
    pub fn new() -> Self {
        let engine = Engine::detect();
        let engine_name = engine.as_ref().map(Engine::name);
        let mixed_character_alert =
            prepare_alert("mixed-character-alert.wav", MIXED_CHARACTER_ALERT);
        let nuisance_alert = prepare_alert("bl_sfx_siren_chirp.wav", NUISANCE_ALERT);
        let attention_alert = prepare_alert("attention.wav", ATTENTION_ALERT);
        let (sender, receiver) = mpsc::channel();
        let paused = Arc::new(AtomicBool::new(false));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let skip_requested = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let pending = Arc::new(AtomicU64::new(0));
        let withdrawn = Arc::new(Mutex::new(Vec::new()));
        let worker_withdrawn = withdrawn.clone();
        let active: Arc<Mutex<Option<Playing>>> = Arc::new(Mutex::new(None));
        let volume_percent = Arc::new(AtomicI32::new(100));
        let worker_volume = volume_percent.clone();
        let worker_active = active.clone();
        let worker_shutdown = shutting_down.clone();
        let worker_skip = skip_requested.clone();
        let worker_generation = generation.clone();
        let worker_pending = pending.clone();
        std::thread::Builder::new()
            .name("celeste-tts".into())
            .spawn(move || {
                worker(
                    receiver,
                    engine,
                    WorkerShared {
                        active: worker_active,
                        shutting_down: worker_shutdown,
                        skip_requested: worker_skip,
                        generation: worker_generation,
                        pending: worker_pending,
                        withdrawn: worker_withdrawn,
                        volume_percent: worker_volume,
                    },
                )
            })
            .expect("spawn TTS worker");
        if let Some(name) = engine_name {
            tracing::info!(engine = name, "TTS service initialized");
        } else {
            tracing::warn!("No supported TTS engine was found on PATH");
        }
        Self {
            sender,
            volume_percent,
            skip_requested,
            generation,
            pending,
            withdrawn,
            paused,
            shutting_down,
            active,
            engine_name,
            mixed_character_alert,
            nuisance_alert,
            attention_alert,
        }
    }

    /// What plays a wave file here, if anything can.
    ///
    /// Speech can do without - every engine can make its own noise -
    /// but an alert chime is a wave file with nothing to play it, so on a
    /// host with no player the chimes are silent while speech works. That
    /// asymmetry is invisible from the UI, so the health check asks here.
    pub fn alert_player_name(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            if player_override().is_none() && rodio::DeviceSinkBuilder::from_default_device().is_ok() {
                return Some("your sound system".to_string());
            }
            let prefix = resolve_player_prefix()?;
            return prefix.first().map(|player| {
                std::path::Path::new(player)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| player.clone())
            });
        }
        #[cfg(target_os = "macos")]
        {
            return find_on_path("afplay").map(|_| "afplay".to_string());
        }
        #[cfg(target_os = "windows")]
        {
            return find_on_path("powershell")
                .or_else(|| find_on_path("pwsh"))
                .map(|_| "PowerShell".to_string());
        }
        #[allow(unreachable_code)]
        None
    }

    pub fn engine_name(&self) -> Option<&'static str> {
        self.engine_name
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    /// Sets the playback level, as a percentage of the engine's own.
    pub fn set_volume(&self, percent: i32) {
        self.volume_percent
            .store(percent.clamp(0, 100), Ordering::Relaxed);
    }

    pub fn submit(&self, marker: &str, text: impl Into<String>, voice: impl Into<String>) -> Result<(), String> {
        self.submit_speech(marker, text.into(), voice.into(), true)
    }

    /// Speak accessibility or preview text through the local system output,
    /// even if ordinary moderation callouts are paused. Guided-tour speech
    /// is explicitly opted into and must not enable operational callouts or
    /// route anything through Discord as a side effect.
    pub fn submit_accessibility(
        &self,
        text: impl Into<String>,
        voice: impl Into<String>,
    ) -> Result<(), String> {
        self.submit_speech("", text.into(), voice.into(), false)
    }

    fn submit_speech(
        &self,
        marker: &str,
        text: String,
        voice: String,
        respect_pause: bool,
    ) -> Result<(), String> {
        if respect_pause && self.paused.load(Ordering::SeqCst) {
            return Ok(());
        }
        if text.trim().is_empty() {
            return Ok(());
        }
        if self.engine_name.is_none() {
            return Err("No supported local TTS engine was found (Windows SAPI, macOS say, or a supported Linux speech engine).".into());
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self
            .sender
            .send(Request::Speak {
                text,
                voice,
                generation: self.generation.load(Ordering::SeqCst),
                marker: marker.to_string(),
            })
            .is_err()
        {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return Err("The TTS worker stopped.".to_string());
        }
        Ok(())
    }

    /// Takes back what was submitted under `markers` and hasn't begun. What
    /// is being heard now is left to finish.
    pub fn withdraw(&self, markers: &[String]) {
        // Earlier ones have long been dealt with.
        *self.withdrawn.lock().unwrap_or_else(|e| e.into_inner()) = markers.to_vec();
    }

    fn submit_audio(&self, marker: &str, alert: Option<&Alert>, respect_pause: bool) -> Result<(), String> {
        if respect_pause && self.paused.load(Ordering::SeqCst) {
            return Ok(());
        }
        let alert = alert
            .cloned()
            .ok_or_else(|| "The bundled alert sound could not be prepared.".to_string())?;
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self
            .sender
            .send(Request::Audio {
                alert,
                generation: self.generation.load(Ordering::SeqCst),
                marker: marker.to_string(),
            })
            .is_err()
        {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return Err("The TTS worker stopped.".to_string());
        }
        Ok(())
    }

    /// The chime for a prompt raised while Celeste was in the background.
    ///
    /// Ignores the pause state: pausing callouts silences moderation
    /// chatter, and a dialog waiting on an answer is not chatter -- Celeste
    /// is asking the operator a question and cannot proceed without one.
    pub fn submit_attention_alert(&self) -> Result<(), String> {
        self.submit_audio("", self.attention_alert.as_ref(), false)
    }

    /// Java's `submitMixedCharacterNameJoinAlert`: alert first, then the
    /// localized warning, on the same serial playback queue.
    pub fn submit_mixed_character_alert(
        &self,
        marker: &str,
        text: impl Into<String>,
        voice: impl Into<String>,
    ) -> Result<(), String> {
        self.submit_audio(marker, self.mixed_character_alert.as_ref(), true)?;
        self.submit(marker, text, voice)
    }

    /// Java's `submitNuisanceJoinAlert`: siren chirp first, then the joined
    /// user's combined announcement, without overlapping either clip.
    pub fn submit_nuisance_alert(
        &self,
        marker: &str,
        text: impl Into<String>,
        voice: impl Into<String>,
    ) -> Result<(), String> {
        self.submit_audio(marker, self.nuisance_alert.as_ref(), true)?;
        self.submit(marker, text, voice)
    }

    /// Tour-only version of the nuisance example. It keeps the exact same
    /// serialized alert-then-speech order as a real nuisance notification,
    /// but honours the user's explicit tour-narration choice rather than the
    /// operational Voice pause button. It is always local and never routes
    /// demo audio into Discord.
    pub fn submit_accessibility_nuisance_alert(
        &self,
        text: impl Into<String>,
        voice: impl Into<String>,
    ) -> Result<(), String> {
        self.submit_audio("", self.nuisance_alert.as_ref(), false)?;
        self.submit_speech("", text.into(), voice.into(), false)
    }

    /// Tour-only mixed-script demonstration. This plays the same bundled
    /// warning used by the real local-log check, followed by its explanation,
    /// without enabling ordinary callouts or routing demo audio to Discord.
    pub fn submit_accessibility_mixed_character_alert(
        &self,
        text: impl Into<String>,
        voice: impl Into<String>,
    ) -> Result<(), String> {
        self.submit_audio("", self.mixed_character_alert.as_ref(), false)?;
        self.submit_speech("", text.into(), voice.into(), false)
    }

    /// True only after every request submitted before this check has either
    /// finished, failed, or been discarded.
    pub fn is_idle(&self) -> bool {
        self.pending.load(Ordering::SeqCst) == 0 && !self.busy()
    }

    /// Skips what is being said, and discards everything waiting behind it.
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.skip();
    }

    /// Skips what is being said or about to be. What waits behind it is
    /// still said, as it is on the Discord route.
    ///
    /// Returns whether there was anything to skip: either a running clip
    /// (killed) or a synthesis in flight (flagged, so its audio is
    /// discarded instead of played once rendering finishes).
    pub fn skip(&self) -> bool {
        let killed = {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            active.as_mut().is_some_and(Playing::stop)
        };
        // Always raise the flag, even when a clip was killed: the engine
        // may already be rendering the next one.
        self.skip_requested.store(true, Ordering::SeqCst);
        killed || self.busy()
    }

    /// Whether the worker is mid-utterance — rendering or playing.
    fn busy(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
}

impl Drop for TtsService {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.sender.send(Request::Shutdown);
        let _ = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(Playing::stop);
    }
}

/// The handles the worker shares with [`TtsService`].
///
/// Grouped rather than passed one by one: the worker needs all of them for
/// the life of the thread, and a six-argument tail of `Arc`s is a list
/// nobody can read at the call site.
struct WorkerShared {
    active: Arc<Mutex<Option<Playing>>>,
    shutting_down: Arc<AtomicBool>,
    skip_requested: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    pending: Arc<AtomicU64>,
    withdrawn: Arc<Mutex<Vec<String>>>,
    volume_percent: Arc<AtomicI32>,
}

/// How long an engine may take to turn a line into sound.
#[cfg(not(windows))]
const SYNTHESIS_LIMIT: Duration = Duration::from_secs(20);

/// Longer than anyone needs to say this many characters. Something still
/// going after that has frozen, and every announcement is waiting for it.
fn playback_limit(characters: usize) -> Duration {
    Duration::from_secs(30) + Duration::from_millis(250) * characters as u32
}

/// `Child::wait`, ending the program if it takes longer than `limit`.
#[cfg(not(windows))]
fn wait_at_most(child: &mut Child, limit: Duration) -> std::io::Result<std::process::ExitStatus> {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "it stopped responding"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn worker(receiver: mpsc::Receiver<Request>, engine: Option<Engine>, shared: WorkerShared) {
    let WorkerShared {
        active,
        shutting_down,
        skip_requested,
        generation,
        pending,
        withdrawn,
        volume_percent,
    } = shared;
    struct PendingRequest<'a>(&'a AtomicU64);
    impl Drop for PendingRequest<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    while let Ok(request) = receiver.recv() {
        if shutting_down.load(Ordering::SeqCst) {
            break;
        }
        if matches!(&request, Request::Shutdown) {
            break;
        }
        let _pending_request = PendingRequest(&pending);
        if let Request::Speak { marker, .. } | Request::Audio { marker, .. } = &request {
            if withdrawn.lock().unwrap_or_else(|e| e.into_inner()).contains(marker) {
                continue;
            }
        }
        // A skip raised while the previous clip was finishing must not eat
        // this one.
        skip_requested.store(false, Ordering::SeqCst);
        let limit = playback_limit(match &request {
            Request::Speak { text, .. } => text.chars().count(),
            _ => 0,
        });
        let spawned = match request {
            Request::Speak {
                text,
                voice,
                generation: request_generation,
                ..
            } => {
                if request_generation != generation.load(Ordering::SeqCst) {
                    continue;
                }
                // Pick the engine the chosen voice belongs to, not the one
                // detected at startup: with a Flite voice selected and
                // eSpeak also installed, the startup engine would run
                // eSpeak with a voice name it has never heard of.
                let Some(engine) = Engine::for_voice(&voice).or_else(|| engine.clone()) else {
                    continue;
                };
                engine.spawn(&text, &voice, volume_percent.load(Ordering::Relaxed))
            }
            Request::Audio {
                alert,
                generation: request_generation,
                ..
            } => {
                if request_generation != generation.load(Ordering::SeqCst) {
                    continue;
                }
                play_alert(&alert, volume_percent.load(Ordering::Relaxed))
            }
            Request::Shutdown => unreachable!("shutdown handled before pending request guard"),
        };
        match spawned {
            Ok(mut playing) => {
                // Synthesis blocks, so Skip may have been pressed while
                // this clip was still being rendered and had nothing to
                // kill. Honour it now, before a sound is made.
                if skip_requested.swap(false, Ordering::SeqCst) {
                    playing.stop();
                    playing.reap();
                    continue;
                }
                *active.lock().unwrap_or_else(|e| e.into_inner()) = Some(playing);
            }
            Err(err) => {
                tracing::warn!("Could not start TTS engine: {err}");
                continue;
            }
        }
        let started = std::time::Instant::now();
        loop {
            if started.elapsed() >= limit {
                tracing::warn!("TTS: an announcement was still playing after {}s, so it was stopped", limit.as_secs());
                skip_requested.store(true, Ordering::SeqCst);
            }
            if shutting_down.load(Ordering::SeqCst) {
                let _ = active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut()
                    .map(Playing::stop);
                break;
            }
            if skip_requested.swap(false, Ordering::SeqCst) {
                let mut guard = active.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(playing) = guard.as_mut() {
                    playing.stop();
                    playing.reap();
                }
                guard.take();
                break;
            }
            let finished = {
                let mut guard = active.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut().and_then(Playing::finished) {
                    Some(finished) => {
                        if let Finished::Failed(status, errors) = finished {
                            let detail = errors.and_then(|errors| {
                                use std::io::Read;
                                let mut buffer = String::new();
                                // Bounded: a runaway engine must not be
                                // able to fill the log with one failure.
                                errors.take(8 * 1024).read_to_string(&mut buffer).ok()?;
                                let trimmed = buffer.trim().to_string();
                                (!trimmed.is_empty()).then_some(trimmed)
                            });
                            match detail {
                                Some(detail) => tracing::warn!(
                                    %status,
                                    %detail,
                                    "TTS process exited without producing playable speech"
                                ),
                                None => tracing::warn!(
                                    %status,
                                    "TTS process exited without producing playable speech"
                                ),
                            }
                        }
                        guard.take();
                        true
                    }
                    None => false,
                }
            };
            if finished {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

/// A temporary file removed when dropped.
#[cfg(target_os = "linux")]
struct TempFile(PathBuf);

#[cfg(target_os = "linux")]
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A bundled alert, ready to play: from memory on Linux, and as a file for
/// the programs that play it elsewhere.
#[cfg(target_os = "linux")]
type Alert = &'static [u8];
#[cfg(not(target_os = "linux"))]
type Alert = PathBuf;

fn prepare_alert(name: &str, bytes: &'static [u8]) -> Option<Alert> {
    if !bytes.starts_with(b"RIFF") || bytes.len() <= 44 {
        tracing::warn!(name, "Bundled TTS alert is not a valid WAV file");
        return None;
    }
    #[cfg(target_os = "linux")]
    return Some(bytes);
    #[cfg(not(target_os = "linux"))]
    extract_alert(name, bytes)
}

#[cfg(not(target_os = "linux"))]
fn extract_alert(name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let directory = std::env::temp_dir().join("celeste-sfx");
    if let Err(error) = std::fs::create_dir_all(&directory) {
        tracing::warn!(%error, "Could not create the temporary alert-sound directory");
        return None;
    }
    let path = directory.join(name);
    if std::fs::write(&path, bytes).is_err() {
        tracing::warn!(path = %path.display(), "Could not extract a bundled TTS alert");
        return None;
    }
    Some(path)
}

#[cfg(target_os = "linux")]
fn play_alert(alert: &Alert, volume: i32) -> std::io::Result<Playing> {
    play_clip((*alert).into(), volume)
}

#[cfg(not(target_os = "linux"))]
fn play_alert(path: &Alert, volume: i32) -> std::io::Result<Playing> {
    #[cfg(target_os = "macos")]
    {
        let player = find_on_path("afplay").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "afplay is unavailable")
        })?;
        let mut command = Command::new(player);
        if volume < 100 {
            command.args(["-v", &format!("{:.3}", f64::from(volume.clamp(0, 100)) / 100.0)]);
        }
        return command.arg(path).spawn().map(Playing::Program);
    }
    #[cfg(target_os = "windows")]
    {
        let player = find_on_path("powershell")
            .or_else(|| find_on_path("pwsh"))
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "PowerShell is unavailable")
            })?;
        let path = attenuated_copy(path, volume);
        let mut command = Command::new(player);
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WINDOWS_PLAY_SCRIPT,
            ])
            .env("CELESTE_SFX_WAV", &path);
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        return command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // Reported by the same waiter that reports speech failures.
            .stderr(Stdio::piped())
            .spawn()
            .map(Playing::Program);
    }
    #[allow(unreachable_code)]
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "WAV alert playback is unsupported on this operating system",
    ))
}

/// The wave file to play at `volume` percent on Windows.
///
/// `System.Media.SoundPlayer` has no volume control, so the alert sounds
/// played at full volume whatever the slider said, while the speech after
/// them followed it. Below 100%, this writes a copy with every sample
/// scaled down and returns that instead. At 100%, or for a file it cannot
/// scale, the original is played as before.
#[cfg(target_os = "windows")]
fn attenuated_copy(path: &Path, volume: i32) -> PathBuf {
    if volume >= 100 {
        return path.to_path_buf();
    }
    let scaled = std::fs::read(path)
        .ok()
        .and_then(|bytes| scale_pcm16_wav(&bytes, volume));
    let Some(scaled) = scaled else {
        tracing::debug!(path = %path.display(), "Could not scale this alert; playing it at full volume");
        return path.to_path_buf();
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "alert.wav".to_string());
    // One file per sound, rewritten for each play: alerts play one at a
    // time on the TTS queue, so a copy is never being read as it is written.
    let copy = path.with_file_name(format!("volume-adjusted-{name}"));
    match std::fs::write(&copy, scaled) {
        Ok(()) => copy,
        Err(error) => {
            tracing::debug!(%error, "Could not write the quieter alert; playing it at full volume");
            path.to_path_buf()
        }
    }
}

/// A copy of a 16-bit PCM wave file with every sample scaled to `percent`
/// (0-100). `None` for anything else, which the caller plays unchanged.
/// Celeste's bundled alerts are all 16-bit PCM.
#[cfg(any(target_os = "windows", test))]
fn scale_pcm16_wav(bytes: &[u8], percent: i32) -> Option<Vec<u8>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let percent = percent.clamp(0, 100);
    let mut scaled = bytes.to_vec();
    let mut pcm16 = false;
    let mut offset = 12;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let body = offset + 8;
        let end = body.checked_add(size)?.min(bytes.len());
        if id == b"fmt " && end - body >= 16 {
            let format = u16::from_le_bytes([bytes[body], bytes[body + 1]]);
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            pcm16 = format == 1 && bits == 16;
        } else if id == b"data" {
            if !pcm16 {
                return None;
            }
            for sample in scaled[body..end].as_chunks_mut::<2>().0 {
                let value = i32::from(i16::from_le_bytes([sample[0], sample[1]]));
                let value = (value * percent / 100) as i16;
                sample.copy_from_slice(&value.to_le_bytes());
            }
            return Some(scaled);
        }
        // Chunks are padded to an even length.
        offset = body + size + (size & 1);
    }
    None
}

fn find_on_path(executable: &str) -> Option<PathBuf> {
    celeste_core::tts_voices::find_executable(executable)
        .filter(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_frozen_speech_program_is_given_up_on() {
        let started = std::time::Instant::now();
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let error = super::wait_at_most(&mut child, std::time::Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        assert!(super::wait_at_most(&mut child, std::time::Duration::from_secs(20)).unwrap().success());
    }

    /// A voice id names its engine, and the speak path must honour it.
    /// Choosing a Flite voice while eSpeak is also installed previously
    /// ran eSpeak with a Flite voice name.
    #[test]
    fn the_engine_follows_the_voice_rather_than_whatever_was_detected() {
        // Only assert on engines actually present, so this is meaningful
        // on a machine with none of them rather than vacuous or flaky.
        if find_on_path("espeak-ng").is_some() {
            assert!(
                matches!(
                    Engine::for_voice("espeak-ng/en-us"),
                    Some(Engine::Espeak(_))
                ),
                "an espeak-ng voice must select eSpeak"
            );
        }
        if find_on_path("flite").is_some() {
            assert!(
                matches!(Engine::for_voice("flite/slt"), Some(Engine::Flite(_))),
                "a flite voice must select Flite"
            );
        }
        // An unprefixed id is a setting saved before prefixes existed, and
        // an unknown engine may simply not be installed; both fall back to
        // whatever is available rather than refusing to speak.
        assert_eq!(
            Engine::for_voice("en-us").is_some(),
            Engine::detect().is_some()
        );
        assert_eq!(
            Engine::for_voice("nosuchengine/x").is_some(),
            Engine::detect().is_some()
        );
    }

    /// Java lets `scarlet.tts.player` / `SCARLET_TTS_PLAYER` override the
    /// player, arguments included. Celeste's own variable wins, and Java's
    /// is still honoured so an existing launcher keeps working.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_player_override_is_read_from_either_variable() {
        // These run in-process, so keep the mutation tight and restore it.
        let saved = (
            std::env::var("CELESTE_TTS_PLAYER").ok(),
            std::env::var("SCARLET_TTS_PLAYER").ok(),
        );
        std::env::remove_var("CELESTE_TTS_PLAYER");
        std::env::set_var("SCARLET_TTS_PLAYER", "legacy-player --arg");
        assert_eq!(
            resolve_player_prefix(),
            Some(vec!["legacy-player".to_string(), "--arg".to_string()])
        );
        std::env::set_var("CELESTE_TTS_PLAYER", "new-player");
        assert_eq!(
            resolve_player_prefix(),
            Some(vec!["new-player".to_string()])
        );
        // A blank value is not an override.
        std::env::set_var("CELESTE_TTS_PLAYER", "   ");
        std::env::remove_var("SCARLET_TTS_PLAYER");
        let resolved = resolve_player_prefix();
        assert_ne!(resolved, Some(vec!["   ".to_string()]));

        std::env::remove_var("CELESTE_TTS_PLAYER");
        std::env::remove_var("SCARLET_TTS_PLAYER");
        if let Some(value) = saved.0 {
            std::env::set_var("CELESTE_TTS_PLAYER", value);
        }
        if let Some(value) = saved.1 {
            std::env::set_var("SCARLET_TTS_PLAYER", value);
        }
    }

    use super::*;

    #[test]
    fn java_alert_assets_are_bundled_as_playable_wav_files() {
        for bytes in [MIXED_CHARACTER_ALERT, NUISANCE_ALERT] {
            assert!(bytes.starts_with(b"RIFF"));
            assert_eq!(&bytes[8..12], b"WAVE");
            assert!(bytes.len() > 44);
        }
    }

    #[test]
    fn windows_sapi_renders_then_plays_and_cleans_up_a_wav() {
        assert!(WINDOWS_SAPI_SCRIPT.contains("SetOutputToWaveFile"));
        assert!(WINDOWS_SAPI_SCRIPT.contains("PlaySync"));
        assert!(WINDOWS_SAPI_SCRIPT.contains("SelectVoice"));
        assert!(WINDOWS_SAPI_SCRIPT.contains("Remove-Item"));
        assert!(WINDOWS_SAPI_SCRIPT.contains("exit 1"));
    }

    /// `$args` does not work with `-Command`.
    ///
    /// PowerShell documents that when `-Command` takes a string it must be
    /// last: anything written after it is appended to the command text
    /// rather than bound to `$args`. A script reading `$args[0]` therefore
    /// gets `$null` and throws. That shipped twice - once in Discord
    /// synthesis, and once in the chime player, where it meant no alert
    /// sound ever played on Windows - so this is a standing check rather
    /// than a third discovery. Values travel in the environment instead.
    #[test]
    fn no_powershell_script_reads_args() {
        // Built at runtime so this test's own source does not match it.
        let needle = format!("{}args[", '\u{24}');
        let source = include_str!("tts.rs");
        for (number, line) in source.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            assert!(
                !line.contains(&needle),
                "line {} indexes PowerShell's argument array, which is empty under \
                 -Command; pass the value in the environment instead: {}",
                number + 1,
                line.trim()
            );
        }
    }

    /// Samples of the `data` chunk of a 16-bit PCM wave file.
    fn pcm16_samples(bytes: &[u8]) -> Vec<i16> {
        let mut offset = 12;
        loop {
            let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
            if &bytes[offset..offset + 4] == b"data" {
                return bytes[offset + 8..offset + 8 + size]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
            }
            offset += 8 + size + (size & 1);
        }
    }

    /// Windows plays alerts with a player that has no volume control, so
    /// a quieter copy is what makes the volume slider apply to them.
    #[test]
    fn alerts_are_scaled_to_the_volume_and_otherwise_left_alone() {
        for alert in [ATTENTION_ALERT, NUISANCE_ALERT, MIXED_CHARACTER_ALERT] {
            let original = pcm16_samples(alert);
            let half = scale_pcm16_wav(alert, 50).expect("bundled alerts are 16-bit PCM");
            assert_eq!(half.len(), alert.len(), "only samples change, never the layout");
            let halved = pcm16_samples(&half);
            assert_eq!(halved.len(), original.len());
            for (scaled, sample) in halved.iter().zip(&original) {
                assert_eq!(i32::from(*scaled), i32::from(*sample) * 50 / 100);
            }
            assert_eq!(scale_pcm16_wav(alert, 100).as_deref(), Some(alert));
            assert!(pcm16_samples(&scale_pcm16_wav(alert, 0).unwrap())
                .iter()
                .all(|sample| *sample == 0));
        }
    }

    #[test]
    fn a_wave_file_that_is_not_16_bit_pcm_is_not_touched() {
        let mut eight_bit = ATTENTION_ALERT.to_vec();
        // fmt's bits-per-sample: RIFF header (12) + chunk header (8) + 14.
        assert_eq!(&eight_bit[12..16], b"fmt ");
        eight_bit[34] = 8;
        assert!(scale_pcm16_wav(&eight_bit, 50).is_none());
        assert!(scale_pcm16_wav(b"not a wave file", 50).is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_chime_player_takes_its_path_from_the_environment() {
        assert!(WINDOWS_PLAY_SCRIPT.contains("$env:CELESTE_SFX_WAV"));
        assert!(WINDOWS_PLAY_SCRIPT.contains("PlaySync"));
        assert!(WINDOWS_PLAY_SCRIPT.contains("Dispose"));
    }

    #[test]
    fn current_system_detects_an_engine_when_one_is_available() {
        if [
            "espeak-ng",
            "espeak",
            "spd-say",
            "flite",
            "festival",
            "RHVoice-test",
            "rhvoice-test",
            "rhvoice.test",
            "say",
            "pwsh",
            "powershell",
        ]
        .into_iter()
        .any(|name| find_on_path(name).is_some())
        {
            assert!(Engine::detect().is_some());
        }
    }

    #[test]
    fn disabling_default_audio_selects_discord_only() {
        assert_eq!(select_output_route(true, true), OutputRoute::Local);
        assert_eq!(select_output_route(false, true), OutputRoute::Discord);
        assert_eq!(select_output_route(false, false), OutputRoute::Unavailable);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OutputRoute {
    Local,
    Discord,
    Unavailable,
}

fn select_output_route(use_default_audio_device: bool, discord_available: bool) -> OutputRoute {
    if use_default_audio_device {
        OutputRoute::Local
    } else if discord_available {
        OutputRoute::Discord
    } else {
        OutputRoute::Unavailable
    }
}

/// Adapts the desktop [`TtsService`] to the event listener's
/// [`celeste_events::TtsSink`], which is how the ported
/// `CelesteEventListener` speaks without depending on this GUI crate.
///
/// The voice is read from settings on every utterance (rather than captured
/// once) so changing it in the Settings tab takes effect immediately, the
/// same way Java's `ttsVoiceName.get()` call inside each announcement does.
///
pub struct TtsSinkAdapter {
    service: std::sync::Arc<TtsService>,
    settings: std::sync::Arc<celeste_core::settings::Settings>,
    discord: Option<celeste_discord::voice_tts::DiscordVoiceTts>,
    ui: Option<crate::UiState>,
}

impl TtsSinkAdapter {
    pub fn new(
        service: std::sync::Arc<TtsService>,
        settings: std::sync::Arc<celeste_core::settings::Settings>,
        discord: Option<celeste_discord::voice_tts::DiscordVoiceTts>,
        ui: Option<crate::UiState>,
    ) -> Self {
        TtsSinkAdapter {
            service,
            settings,
            discord,
            ui,
        }
    }

    /// Pushes the configured level at the service before queueing, so the
    /// slider is read per utterance exactly as the voice name is.
    fn apply_volume(&self) {
        self.service
            .set_volume(self.settings.tts_volume_percent.get());
    }

    /// Skip the current announcement on whichever route it is playing on.
    ///
    /// The toolbar button used to call [`TtsService::skip`] directly,
    /// which only ever touches the local audio player. With the route set
    /// to Discord there is nothing local playing, so Skip did nothing and
    /// the announcement continued. Skipping has to follow the same route
    /// decision the announcement did.
    ///
    /// Returns whether anything was skipped. Discord's queue is
    /// asynchronous, so a skip sent there is reported as sent.
    pub fn skip(&self) -> bool {
        match select_output_route(
            self.settings.tts_use_default_audio_device.get(),
            self.discord.is_some(),
        ) {
            OutputRoute::Local => self.service.skip(),
            OutputRoute::Discord => {
                let discord = self
                    .discord
                    .as_ref()
                    .expect("route checked Discord availability");
                discord.skip();
                // A clip may also be finishing locally from before the
                // route changed; silence that too rather than leaving it.
                self.service.skip();
                true
            }
            // If Discord was selected but cannot currently be used, speech
            // falls back to the local device rather than disappearing.
            OutputRoute::Unavailable => self.service.skip(),
        }
    }

    /// Copies the Discord voice route's last problem into the status bar.
    /// The queue is asynchronous, so this reflects the *previous*
    /// announcement -- enough to turn "TTS isn't coming through" into a
    /// sentence naming the cause, without blocking the caller on playback.
    fn publish_route_status(&self) {
        let (Some(ui), Some(discord)) = (self.ui.as_ref(), self.discord.as_ref()) else {
            return;
        };
        ui.set_tts_status(discord.last_problem());
    }

    /// Port of `TtsService.playPreparedAudio`'s routing decision.
    ///
    /// `tts_use_default_audio_device` is a *route* switch, not a volume
    /// knob: on, the announcement plays on this machine's default output
    /// device; off, it goes to the Discord voice channel instead. This used
    /// to do both at once regardless of the setting, so turning it off
    /// changed nothing audible — which is what made the setting look
    /// broken.
    fn speak_now(&self, marker: &str, text: &str) {
        let voice = self.settings.tts_voice_name.get();
        match select_output_route(
            self.settings.tts_use_default_audio_device.get(),
            self.discord.is_some(),
        ) {
            OutputRoute::Local => {
                self.apply_volume();
                if let Err(err) = self.service.submit(marker, text, voice) {
                    tracing::debug!("TTS({marker}): {err}");
                }
            }
            OutputRoute::Discord => {
                let discord = self
                    .discord
                    .as_ref()
                    .expect("route checked Discord availability");
                discord.submit(marker, text, &voice);
                self.publish_route_status();
            }
            OutputRoute::Unavailable => {
                let problem = "Discord TTS is unavailable, so Celeste used this computer's default audio device instead. Check the bot token and configured voice channel.";
                tracing::warn!("TTS({marker}): {problem}");
                if let Some(ui) = self.ui.as_ref() {
                    ui.set_tts_status(Some(problem.to_string()));
                }
                self.apply_volume();
                if let Err(err) = self.service.submit(marker, text, voice) {
                    tracing::debug!("TTS({marker}) fallback: {err}");
                }
            }
        }
    }

    /// Route an explicit utterance through the same switch used by event
    /// callouts. The desktop CLI uses this so `tts <text>` does not bypass
    /// Discord whenever local-device playback is disabled.
    pub fn submit_routed(&self, marker: &str, text: &str) {
        self.speak_now(marker, text);
    }
}

impl celeste_events::TtsSink for TtsSinkAdapter {
    fn withdraw(&self, markers: &[String]) {
        self.service.withdraw(markers);
        if let Some(discord) = &self.discord {
            discord.withdraw(markers);
        }
    }

    fn speak(&self, marker: &str, text: &str) {
        self.speak_now(marker, text);
    }

    fn speak_after_nuisance_alert(&self, marker: &str, text: &str) {
        let voice = self.settings.tts_voice_name.get();
        if self.settings.tts_use_default_audio_device.get() {
            self.apply_volume();
                if let Err(err) = self.service.submit_nuisance_alert(marker, text, voice) {
                tracing::debug!("TTS({marker}): {err}");
            }
        } else if let Some(discord) = &self.discord {
            discord.submit_audio(marker, NUISANCE_ALERT, "nuisance-alert");
            discord.submit(marker, text, &voice);
            self.publish_route_status();
        } else {
            self.speak_now(marker, text);
        }
    }

    fn speak_mixed_character_name_alert(&self, marker: &str, text: &str) {
        let voice = self.settings.tts_voice_name.get();
        if self.settings.tts_use_default_audio_device.get() {
            self.apply_volume();
                if let Err(err) = self.service.submit_mixed_character_alert(marker, text, voice) {
                tracing::debug!("TTS({marker}): {err}");
            }
        } else if let Some(discord) = &self.discord {
            discord.submit_audio(marker, MIXED_CHARACTER_ALERT, "mixed-character-alert");
            discord.submit(marker, text, &voice);
            self.publish_route_status();
        } else {
            self.speak_now(marker, text);
        }
    }
}
