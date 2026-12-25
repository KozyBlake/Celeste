//! Queues Celeste TTS announcements into Discord voice through Songbird.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serenity::model::id::{ChannelId, GuildId};
use tokio::io::AsyncWriteExt;

#[derive(Clone)]
pub struct DiscordVoiceTts {
    sender: tokio::sync::mpsc::UnboundedSender<VoiceRequest>,
    /// Why the last announcement didn't reach voice, if it didn't. Read by
    /// the UI so "TTS isn't coming through on Discord" has an answer in the
    /// app rather than only in the log.
    status: Arc<std::sync::Mutex<TtsRouteStatus>>,
    manager: Arc<songbird::Songbird>,
    config: Arc<crate::data::DiscordConfigStore>,
    settings: Arc<celeste_core::settings::Settings>,
    runtime: tokio::runtime::Handle,
    withdrawn: Arc<std::sync::Mutex<HashSet<String>>>,
    /// The markers of the clips waiting in Songbird's queue.
    queued: Arc<std::sync::Mutex<Vec<(uuid::Uuid, String)>>>,
}

struct VoiceRequest {
    /// Which announcement it belongs to; see [`DiscordVoiceTts::withdraw`].
    marker: String,
    what: Sound,
}

enum Sound {
    Speak {
        text: String,
        voice: String,
    },
    Audio {
        bytes: &'static [u8],
        name: &'static str,
    },
}

#[derive(Default)]
struct TtsRouteStatus {
    last_problem: Option<String>,
}

/// Logs `problem` the first time it is seen and whenever it changes, so a
/// misconfiguration is loud once instead of once per announcement.
fn report(status: &Arc<std::sync::Mutex<TtsRouteStatus>>, problem: &str) {
    let mut status = match status.lock() {
        Ok(status) => status,
        Err(poisoned) => poisoned.into_inner(),
    };
    if status.last_problem.as_deref() != Some(problem) {
        tracing::warn!("{problem}");
        status.last_problem = Some(problem.to_string());
    }
}

fn clear(status: &Arc<std::sync::Mutex<TtsRouteStatus>>) {
    let mut status = match status.lock() {
        Ok(status) => status,
        Err(poisoned) => poisoned.into_inner(),
    };
    if status.last_problem.take().is_some() {
        tracing::info!("Discord TTS is working again");
    }
}

impl DiscordVoiceTts {
    pub fn new(
        manager: Arc<songbird::Songbird>,
        config: Arc<crate::data::DiscordConfigStore>,
        settings: Arc<celeste_core::settings::Settings>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<VoiceRequest>();
        let status = Arc::new(std::sync::Mutex::new(TtsRouteStatus::default()));
        let worker_status = status.clone();
        let shared = (manager.clone(), config.clone(), settings.clone(), runtime.clone());
        let withdrawn = Arc::new(std::sync::Mutex::new(HashSet::<String>::new()));
        let queued = Arc::new(std::sync::Mutex::new(Vec::<(uuid::Uuid, String)>::new()));
        let (worker_withdrawn, worker_queued) = (withdrawn.clone(), queued.clone());
        runtime.spawn(async move {
            let taken_back = |marker: &str| worker_withdrawn.lock().unwrap_or_else(|e| e.into_inner()).contains(marker);
            while let Some(VoiceRequest { marker, what }) = receiver.recv().await {
                if taken_back(&marker) {
                    continue;
                }
                // Every one of these used to be a bare `continue`, so a
                // missing voice channel looked exactly like a working
                // config that simply never spoke. Say why, once per
                // distinct reason, and remember it for the status bar.
                let guild_id = crate::data::configured_guild_id(&settings, &config);
                let Some(guild_id) = guild_id else {
                    report(
                        &worker_status,
                        "No Discord server is configured, so TTS has nowhere to speak \
                         (run the setup wizard to choose one).",
                    );
                    continue;
                };
                let channel_id = config
                    .string("audioChannelSf")
                    .and_then(crate::data::snowflake);
                let Some(channel_id) = channel_id else {
                    report(
                        &worker_status,
                        "No Discord voice channel is set, so TTS announcements are being \
                         dropped - use `/set-voice-channel` to pick one.",
                    );
                    continue;
                };
                let sound = match what {
                    Sound::Speak { text, voice } => synthesize(&text, &voice).await,
                    Sound::Audio { bytes, name } => bundled_audio(bytes, name),
                };
                let result = match sound {
                    // It may have been taken back while it was being made.
                    Ok(_) if taken_back(&marker) => continue,
                    Ok(sound) => queue_audio(&manager, guild_id, channel_id, sound, marker, &worker_queued).await,
                    Err(error) => Err(error),
                };
                match result {
                    Ok(()) => clear(&worker_status),
                    Err(error) => {
                        report(&worker_status, &format!("Discord TTS failed: {error}"));
                    }
                }
            }
        });
        let (manager, config, settings, runtime) = shared;
        Self { sender, status, manager, config, settings, runtime, withdrawn, queued }
    }

    /// The reason the last announcement didn't reach Discord voice, if any.
    pub fn last_problem(&self) -> Option<String> {
        match self.status.lock() {
            Ok(status) => status.last_problem.clone(),
            Err(poisoned) => poisoned.into_inner().last_problem.clone(),
        }
    }

    pub fn submit(&self, marker: &str, text: &str, voice: &str) {
        if text.trim().is_empty() {
            return;
        }
        let what = Sound::Speak { text: text.to_string(), voice: voice.to_string() };
        let _ = self.sender.send(VoiceRequest { marker: marker.to_string(), what });
    }

    /// Takes back what was submitted under `markers` and hasn't begun.
    pub fn withdraw(&self, markers: &[String]) {
        {
            let mut withdrawn = self.withdrawn.lock().unwrap_or_else(|e| e.into_inner());
            // Earlier ones have long been dealt with.
            withdrawn.clear();
            withdrawn.extend(markers.iter().cloned());
        }
        let waiting: Vec<uuid::Uuid> = self
            .queued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, marker)| markers.contains(marker))
            .map(|(id, _)| *id)
            .collect();
        let Some(guild_id) = crate::data::configured_guild_id(&self.settings, &self.config) else { return };
        let Some(call) = self.manager.get(GuildId::new(guild_id)) else { return };
        self.runtime.spawn(async move {
            call.lock().await.queue().modify_queue(|queue| {
                // The first is playing.
                let mut place = 0;
                queue.retain(|track| {
                    place += 1;
                    place == 1 || !waiting.contains(&track.handle().uuid())
                });
            });
        });
    }

    /// Stop the clip currently playing in Discord voice; the queue
    /// carries on with the next one.
    ///
    /// Not sent through the queue of announcements: it would wait there for
    /// the very thing it is meant to get past.
    pub fn skip(&self) {
        let Some(guild_id) = crate::data::configured_guild_id(&self.settings, &self.config) else { return };
        let Some(call) = self.manager.get(GuildId::new(guild_id)) else { return };
        self.runtime.spawn(async move {
            let _ = call.lock().await.queue().skip();
        });
    }

    /// Queue a bundled WAV before a spoken warning. The worker and
    /// Songbird queue preserve submission order, matching Java's single
    /// playback executor.
    pub fn submit_audio(&self, marker: &str, bytes: &'static [u8], name: &'static str) {
        let _ = self.sender.send(VoiceRequest { marker: marker.to_string(), what: Sound::Audio { bytes, name } });
    }
}

fn bundled_audio(bytes: &'static [u8], name: &'static str) -> anyhow::Result<songbird::input::Input> {
    anyhow::ensure!(
        bytes.starts_with(b"RIFF") && bytes.len() > 44,
        "bundled alert is not a valid WAV"
    );
    tracing::debug!(name, "Queueing a bundled alert for Discord");
    Ok(bytes.into())
}

/// How long a speech program may take over one announcement.
const SYNTHESIS_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

async fn synthesize(text: &str, voice: &str) -> anyhow::Result<songbird::input::Input> {
    let output = celeste_core::paths::sound_scratch_dir().join(format!("celeste-tts-{}.wav", uuid::Uuid::new_v4()));
    // A speech program that hangs would silence every later announcement.
    // Dropping the attempt also ends the program (`kill_on_drop`).
    let synthesized = tokio::time::timeout(SYNTHESIS_LIMIT, synthesize_wav(&output, text, voice))
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("the speech program took longer than {} seconds", SYNTHESIS_LIMIT.as_secs())));
    // Speech programs only write files. It is played from memory, so the
    // file goes at once, and also when the program failed partway.
    let audio = tokio::fs::read(&output).await;
    let _ = tokio::fs::remove_file(&output).await;
    synthesized?;
    // A synthesizer that "succeeds" but writes nothing produces silence in
    // voice, which is indistinguishable from TTS being broken. Catch it
    // here where we can still say what happened.
    let audio = audio.map_err(|error| anyhow::anyhow!("the speech synthesizer wrote no audio file ({error})"))?;
    anyhow::ensure!(!audio.is_empty(), "the speech synthesizer produced an empty audio file");
    Ok(audio.into())
}

async fn queue_audio(
    manager: &songbird::Songbird,
    guild_id: u64,
    channel_id: u64,
    audio: songbird::input::Input,
    marker: String,
    queued: &std::sync::Mutex<Vec<(uuid::Uuid, String)>>,
) -> anyhow::Result<()> {
    let call = manager.join(GuildId::new(guild_id), ChannelId::new(channel_id)).await?;
    let mut call = call.lock().await;
    let added = call.enqueue_input(audio).await.uuid();
    let waiting: HashSet<uuid::Uuid> = call.queue().current_queue().iter().map(|track| track.uuid()).collect();
    drop(call);
    let mut queued = queued.lock().unwrap_or_else(|e| e.into_inner());
    queued.retain(|(id, _)| waiting.contains(id));
    queued.push((added, marker));
    tracing::info!(guild_id, channel_id, "Queued Discord TTS audio");
    Ok(())
}

async fn synthesize_wav(output: &Path, text: &str, voice: &str) -> anyhow::Result<()> {
    let parsed_voice = celeste_core::tts_voices::VoiceId::parse(voice);
    if parsed_voice.engine == "rhvoice" {
        let executable = celeste_core::tts_voices::find_rhvoice().ok_or_else(|| {
            anyhow::anyhow!("RHVoice voice selected, but RHVoice-test was not found on PATH")
        })?;
        let mut child = tokio::process::Command::new(executable)
            .kill_on_drop(true)
            .arg("-p")
            .arg(&parsed_voice.voice)
            .arg("-o")
            .arg(output)
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).await?;
        }
        let status = child.wait().await?;
        anyhow::ensure!(status.success(), "RHVoice-test exited with {status}");
        return Ok(());
    }
    if parsed_voice.engine == "festival" {
        let text2wave = find_on_path("text2wave").ok_or_else(|| {
            anyhow::anyhow!("Festival voice selected, but `text2wave` was not found on PATH")
        })?;
        // `text2wave` takes source text from a file. Keeping it beside the
        // final WAV avoids shell interpolation, and cleanup prevents one
        // stray file per Discord announcement.
        let input = output.with_extension("txt");
        tokio::fs::write(&input, text).await?;
        let result = tokio::process::Command::new(text2wave)
            .kill_on_drop(true)
            .arg("-o")
            .arg(output)
            .arg("-eval")
            .arg(format!("({})", parsed_voice.voice))
            .arg(&input)
            .status()
            .await;
        let _ = tokio::fs::remove_file(&input).await;
        let status = result?;
        anyhow::ensure!(status.success(), "text2wave exited with {status}");
        return Ok(());
    }
    // One renderer, shared with the desktop path. These two had drifted:
    // this one was eSpeak-only and simply stripped the engine prefix off
    // the voice id, so a Flite voice became `espeak -v slt`, which fails
    // and writes nothing - the "wrote no audio file" error in the log.
    if let Some((program, args)) = celeste_core::tts_voices::render_command(voice, text, output) {
        let status = tokio::process::Command::new(&program)
            .kill_on_drop(true)
            .args(&args)
            .status()
            .await?;
        anyhow::ensure!(
            status.success(),
            "{} exited with {status}",
            program.display()
        );
        return Ok(());
    }

    // The voice named no installed engine (an id saved before engine
    // prefixes existed, or an engine since uninstalled). Fall back to
    // whatever this machine does have, rather than dropping the
    // announcement.
    #[cfg(target_os = "linux")]
    {
        let executable = find_on_path("espeak-ng")
            .or_else(|| find_on_path("espeak"))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Discord TTS needs a speech synthesizer on Linux and none was found on PATH \
                     (eSpeak NG, Flite or Pico; on Arch: `pacman -S espeak-ng`)"
                )
            })?;
        let mut command = tokio::process::Command::new(executable);
        command.kill_on_drop(true).arg("-w").arg(output);
        let name = celeste_core::tts_voices::VoiceId::parse(voice).voice;
        if !name.trim().is_empty() {
            command.arg("-v").arg(name.trim());
        }
        let status = command
            .arg(&*celeste_core::tts_voices::safe_text_arg(text))
            .status()
            .await?;
        anyhow::ensure!(status.success(), "eSpeak exited with {status}");
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        // Windows PowerShell ships against the full .NET Framework that
        // provides System.Speech. PowerShell 7 is only a fallback because
        // SAPI is not consistently available in its .NET runtime.
        let executable = find_on_path("powershell")
            .or_else(|| find_on_path("pwsh"))
            .ok_or_else(|| anyhow::anyhow!("Discord TTS requires PowerShell on Windows"))?;
        // Environment variables preserve paths, quotes, Unicode, and an
        // intentionally blank default voice. Positional arguments after
        // `-Command` can be collapsed or shifted by Windows PowerShell.
        // `SetOutputToNull` before disposing is what closes the wave file
        // and finalizes its RIFF header. Disposing alone can leave a file
        // songbird then refuses, which looks like silent Discord TTS
        // rather than an error. The desktop script already did this.
        let script = "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Speech; $s=[System.Speech.Synthesis.SpeechSynthesizer]::new(); try { $v=$env:CELESTE_TTS_VOICE; if (![string]::IsNullOrWhiteSpace($v)) { try { $s.SelectVoice($v) } catch { } }; $s.SetOutputToWaveFile($env:CELESTE_TTS_WAV); $s.Speak($env:CELESTE_TTS_TEXT); $s.SetOutputToNull() } finally { $s.Dispose() }";
        // `output()` rather than `status()`: PowerShell reports the SAPI
        // failure on stderr, and a windowless GUI process has nowhere for
        // an inherited stderr to go, so the reason was being thrown away.
        let result = tokio::process::Command::new(executable)
            .kill_on_drop(true)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("CELESTE_TTS_WAV", output)
            .env("CELESTE_TTS_TEXT", text)
            .env(
                "CELESTE_TTS_VOICE",
                celeste_core::tts_voices::VoiceId::parse(voice).voice,
            )
            .output()
            .await?;
        if !result.status.success() {
            let detail = String::from_utf8_lossy(&result.stderr);
            let detail = detail.trim();
            anyhow::bail!(
                "PowerShell TTS exited with {}{}",
                result.status,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            );
        }
        // A zero-exit run that wrote nothing playable is the failure mode
        // that previously reached songbird as silence.
        let rendered = std::fs::metadata(output)
            .map(|meta| meta.len())
            .unwrap_or(0);
        anyhow::ensure!(
            rendered > 44,
            "PowerShell TTS reported success but wrote no audio ({rendered} bytes); \
             the selected SAPI voice may not be usable by this account"
        );
        return Ok(());
    }
    #[allow(unreachable_code)]
    Err(anyhow::anyhow!(
        "Discord TTS is unsupported on this operating system"
    ))
}

fn find_on_path(executable: &str) -> Option<PathBuf> {
    celeste_core::tts_voices::find_executable(executable)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A misconfiguration should be loud once, not once per announcement,
    /// and should clear when it starts working.
    #[test]
    fn a_repeated_problem_is_only_recorded_once_and_clears_on_success() {
        let status = Arc::new(std::sync::Mutex::new(TtsRouteStatus::default()));
        report(&status, "no voice channel");
        report(&status, "no voice channel");
        assert_eq!(
            status
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_problem
                .as_deref(),
            Some("no voice channel")
        );
        report(&status, "something else");
        assert_eq!(
            status
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_problem
                .as_deref(),
            Some("something else")
        );
        clear(&status);
        assert!(status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_problem
            .is_none());
    }

    #[test]
    fn path_lookup_finds_a_known_shell() {
        if cfg!(unix) {
            assert!(find_on_path("sh").is_some());
        }
    }

    #[tokio::test]
    async fn installed_engine_produces_a_wave_file() {
        if find_on_path("espeak-ng")
            .or_else(|| find_on_path("espeak"))
            .is_none()
        {
            return;
        }
        let path =
            std::env::temp_dir().join(format!("celeste-tts-test-{}.wav", uuid::Uuid::new_v4()));
        synthesize_wav(&path, "Celeste voice test", "")
            .await
            .unwrap();
        let bytes = tokio::fs::read(&path).await.unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert!(bytes.len() > 44);
        let _ = tokio::fs::remove_file(path).await;
    }

    /// Announcements and alerts are queued from memory. Songbird has to
    /// recognise one without a file name to go by.
    #[tokio::test]
    async fn a_wave_in_memory_can_be_played() {
        let mut wave = b"RIFF".to_vec();
        let samples = [0u8; 960];
        wave.extend((36 + samples.len() as u32).to_le_bytes());
        wave.extend(b"WAVEfmt ");
        wave.extend(16u32.to_le_bytes());
        // PCM, one channel, 24 kHz, 16-bit.
        for part in [1u16, 1] {
            wave.extend(part.to_le_bytes());
        }
        wave.extend(24_000u32.to_le_bytes());
        wave.extend(48_000u32.to_le_bytes());
        for part in [2u16, 16] {
            wave.extend(part.to_le_bytes());
        }
        wave.extend(b"data");
        wave.extend((samples.len() as u32).to_le_bytes());
        wave.extend(samples);

        let input: songbird::input::Input = wave.into();
        let ready = input
            .make_playable_async(songbird::input::codecs::get_codec_registry(), songbird::input::codecs::get_probe())
            .await
            .unwrap();
        assert!(ready.is_playable());
    }
}
