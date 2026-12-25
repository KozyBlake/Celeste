//! Discovering the speech voices installed on this machine.
//!
//! Port of `LinuxCommandTtsProvider`'s engine discovery. The Rust side only
//! ever asked eSpeak — and worse, it `return`ed on the first engine that
//! answered, so on a machine with eSpeak NG installed no other synthesizer
//! was ever consulted. Java registers four engines and keeps the voices
//! from all of them.
//!
//! Voice ids are `engine/voice`, as Java's are (`engine.key + "/" +
//! voiceName`). The prefix is not decoration: it is how the speak path
//! knows which binary to run, and how a person choosing a voice can tell
//! that `flite/slt` and `espeak-ng/en-us` come from different synthesizers
//! that sound nothing alike.
//!
//! Discovery runs once per process and is cached — each engine costs a
//! subprocess, and this is read every time the settings list is drawn.

/// A voice id split into the engine that provides it and the name that
/// engine knows it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceId {
    pub engine: String,
    pub voice: String,
}

impl VoiceId {
    /// Parses `engine/voice`.
    ///
    /// A bare name with no prefix is a voice id saved before engine
    /// prefixes existed. Those must keep working, so it is reported with an
    /// empty engine and [`resolve_legacy`] maps it onto whichever engine
    /// actually has it.
    pub fn parse(id: &str) -> Self {
        match id.split_once('/') {
            Some((engine, voice)) => VoiceId {
                engine: engine.to_string(),
                voice: voice.to_string(),
            },
            None => VoiceId {
                engine: String::new(),
                voice: id.to_string(),
            },
        }
    }

    pub fn as_id(&self) -> String {
        if self.engine.is_empty() {
            self.voice.clone()
        } else {
            format!("{}/{}", self.engine, self.voice)
        }
    }
}

/// Maps an un-prefixed voice name onto the first installed voice with that
/// name, so a `tts_voice_name` saved before prefixes existed still selects
/// the voice the user picked rather than silently falling back to a
/// default.
pub fn resolve_legacy(saved: &str, installed: &[String]) -> Option<String> {
    if saved.is_empty() {
        return None;
    }
    if installed.iter().any(|id| id == saved) {
        return Some(saved.to_string());
    }
    installed
        .iter()
        .find(|id| VoiceId::parse(id).voice.eq_ignore_ascii_case(saved))
        .cloned()
}

/// Every installed voice, as `engine/voice`. Cached for the process.
pub fn installed() -> Vec<String> {
    static VOICES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    VOICES.get_or_init(detect).clone()
}

/// Whether a voice should be omitted from a picker according to the user's
/// saved visibility rules.
///
/// A rule can name one voice exactly (`rhvoice/alan`) or every voice from one
/// engine (`espeak-ng/*`). This deliberately affects only presentation: a
/// hidden voice remains installed and a voice that is already selected keeps
/// working.
pub fn voice_is_hidden(id: &str, rules: &[String]) -> bool {
    let id = id.trim();
    if id.is_empty() {
        return false;
    }
    let engine = VoiceId::parse(id).engine;
    rules.iter().any(|rule| {
        let rule = rule.trim();
        rule == id
            || rule
                .strip_suffix("/*")
                .is_some_and(|rule_engine| !rule_engine.is_empty() && rule_engine == engine)
    })
}

#[cfg(target_os = "linux")]
fn detect() -> Vec<String> {
    let mut voices = Vec::new();
    // Java's registration order (`initEngines`), kept so the first entry --
    // which becomes the default when nothing is chosen -- is the same one
    // Java would have picked.
    push_flite(&mut voices, "flite");
    push_pico(&mut voices);
    push_festival(&mut voices);
    push_rhvoice(&mut voices);
    push_espeak(&mut voices, "espeak-ng");
    push_espeak(&mut voices, "espeak");
    voices
}

/// `espeak --voices`, second column, exactly as Java's
/// `awk 'NR>1 {print $2}'` does.
#[cfg(target_os = "linux")]
fn push_espeak(out: &mut Vec<String>, command: &str) {
    let Some(lines) = run(command, &["--voices"]) else {
        return;
    };
    let mut names: Vec<String> = lines
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter(|token| is_simple_voice_token(token))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    // Java falls back to a single "default" voice when an engine is present
    // but lists none, rather than dropping the engine entirely.
    if names.is_empty() {
        names.push("default".to_string());
    }
    add(out, command, &names);
}

/// `flite -lv`, which prints a prose line with the names embedded, so Java
/// splits on whitespace and colons and filters the prose words out.
#[cfg(target_os = "linux")]
fn push_flite(out: &mut Vec<String>, command: &str) {
    let Some(text) = run(command, &["-lv"]) else {
        return;
    };
    const NOISE: [&str; 5] = ["voices", "available", "voice", "list", "internal"];
    let mut names: Vec<String> = text
        .replace(':', " ")
        .split_whitespace()
        .filter(|token| !NOISE.contains(&token.to_ascii_lowercase().as_str()))
        .filter(|token| is_simple_voice_token(token))
        .map(str::to_string)
        .collect();
    names.dedup();
    if names.is_empty() {
        names.push("default".to_string());
    }
    add(out, command, &names);
}

/// Pico ships a fixed set and has no way to enumerate them, so Java hard-codes
/// the list (`registerPico`).
#[cfg(target_os = "linux")]
fn push_pico(out: &mut Vec<String>) {
    if find_executable("pico2wave").is_none() {
        return;
    }
    let names: Vec<String> = ["en-US", "en-GB", "de-DE", "es-ES", "fr-FR", "it-IT"]
        .iter()
        .map(|name| name.to_string())
        .collect();
    add(out, "pico2wave", &names);
}

/// Festival prints the procedure names returned by `(voice.list)`. Those
/// names (such as `voice_kal_diphone`) are also what `text2wave -eval`
/// accepts when rendering a WAV. Require both programs so every discovered
/// voice works for local and Discord TTS.
#[cfg(target_os = "linux")]
fn push_festival(out: &mut Vec<String>) {
    if find_executable("text2wave").is_none() {
        return;
    }
    let Some(text) = run("festival", &["-b", "(voice.list)"]) else {
        return;
    };
    let mut names: Vec<String> = text
        .split_whitespace()
        .map(|token| token.trim_matches(|c: char| matches!(c, '(' | ')')))
        .filter(|token| token.starts_with("voice_") && is_simple_voice_token(token))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    add(out, "festival", &names);
}

/// RHVoice-test accepts a profile name and can write a WAV, but has no
/// portable voice-list option. Its installed voices are directories in the
/// engine's shared-data folder, so inspect the locations used by packaged,
/// locally-built, and Snap installations.
#[cfg(target_os = "linux")]
fn push_rhvoice(out: &mut Vec<String>) {
    if find_rhvoice().is_none() {
        return;
    }
    let roots = [
        "/usr/share/RHVoice/voices",
        "/usr/local/share/RHVoice/voices",
        "/snap/rhvoice/current/usr/share/RHVoice/voices",
    ];
    let mut names: Vec<String> = roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root).ok())
        .flat_map(|entries| entries.filter_map(Result::ok))
        .filter_map(|entry| entry.file_type().ok().filter(|kind| kind.is_dir()).map(|_| entry))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_simple_voice_token(name))
        .collect();
    names.sort();
    names.dedup();
    add(out, "rhvoice", &names);
}

/// Executable names differ between upstream builds, distribution packages,
/// and the official Snap wrapper.
#[cfg(target_os = "linux")]
pub fn find_rhvoice() -> Option<std::path::PathBuf> {
    ["RHVoice-test", "rhvoice-test", "rhvoice.test"]
        .iter()
        .find_map(|command| find_executable(command))
}

#[cfg(not(target_os = "linux"))]
pub fn find_rhvoice() -> Option<std::path::PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn detect() -> Vec<String> {
    let Some(text) = run("say", &["-v", "?"]) else {
        return Vec::new();
    };
    let names: Vec<String> = text
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect();
    let mut out = Vec::new();
    add(&mut out, "say", &names);
    out
}

#[cfg(target_os = "windows")]
fn detect() -> Vec<String> {
    const SCRIPT: &str = "$ErrorActionPreference='Stop'; \
         Add-Type -AssemblyName System.Speech; \
         $s=[System.Speech.Synthesis.SpeechSynthesizer]::new(); \
         try { $s.GetInstalledVoices() | ForEach-Object { $_.VoiceInfo.Name } } \
         finally { $s.Dispose() }";
    // Windows PowerShell ships with Windows and targets the full .NET
    // Framework that owns System.Speech. PowerShell 7 (`pwsh`) may be on
    // PATH too, but its .NET runtime is less reliable for SAPI, so it is a
    // fallback rather than the first choice.
    for shell in ["powershell", "pwsh"] {
        if let Some(text) = run(
            shell,
            &["-NoProfile", "-NonInteractive", "-Command", SCRIPT],
        ) {
            let names: Vec<String> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            if !names.is_empty() {
                let mut out = Vec::new();
                add(&mut out, "sapi", &names);
                return out;
            }
        }
    }
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn detect() -> Vec<String> {
    Vec::new()
}

/// Appends `engine/name` for each name, skipping duplicates — Java's
/// `addVoices`, which keys on the full id so two engines may both offer a
/// voice called `default`.
fn add(out: &mut Vec<String>, engine: &str, names: &[String]) {
    for name in names {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let id = format!("{engine}/{name}");
        if !out.contains(&id) {
            out.push(id);
        }
    }
}

/// Java's `isSimpleVoiceToken`: a bare identifier, which filters out the
/// prose and punctuation that `--voices` and `-lv` print around the names.
///
/// Both callers parse the output of `espeak` and `flite`, which Celeste
/// only looks for on Linux, so this follows them rather than sitting
/// dead in the Windows build.
#[cfg(target_os = "linux")]
fn is_simple_voice_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '@' | '-'))
}

#[allow(dead_code)]
fn run(command: &str, args: &[&str]) -> Option<String> {
    let program = find_executable(command)?;
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[allow(dead_code)]
/// Finds a command exactly as it would be installed on the current platform.
///
/// Windows' command launcher applies `PATHEXT`, but a direct filesystem check
/// does not. Looking only for `powershell` therefore misses the standard
/// `powershell.exe` even though `Command::new("powershell")` would run it.
/// Keep this shared so desktop and Discord TTS make the same decision.
pub fn find_executable(command: &str) -> Option<std::path::PathBuf> {
    let names = executable_names(command);
    // A GUI process can inherit a reduced or even missing PATH. Do not let
    // that prevent the Windows fallback below from checking the location
    // where Windows PowerShell is installed by the operating system.
    let found = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .find(|candidate| candidate.is_file())
    });
    #[cfg(windows)]
    if found.is_none() && command.eq_ignore_ascii_case("powershell") {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let bundled = std::path::PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            if bundled.is_file() {
                return Some(bundled);
            }
        }
    }
    found
}

fn executable_names(command: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let mut names = vec![command.to_owned()];
        if std::path::Path::new(command).extension().is_none() {
            let extensions =
                std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
            names.extend(
                extensions
                    .split(';')
                    .map(str::trim)
                    .filter(|extension| !extension.is_empty())
                    .map(|extension| format!("{command}{extension}")),
            );
        }
        names
    }
    #[cfg(not(windows))]
    vec![command.to_owned()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voice_id_round_trips_through_its_engine_and_name() {
        let id = VoiceId::parse("espeak-ng/en-us");
        assert_eq!(id.engine, "espeak-ng");
        assert_eq!(id.voice, "en-us");
        assert_eq!(id.as_id(), "espeak-ng/en-us");
    }

    #[cfg(windows)]
    #[test]
    fn windows_executable_lookup_applies_pathext() {
        let original = std::env::var_os("PATHEXT");
        std::env::set_var("PATHEXT", ".EXE;.CMD");
        let names = executable_names("powershell");
        match original {
            Some(value) => std::env::set_var("PATHEXT", value),
            None => std::env::remove_var("PATHEXT"),
        }
        assert_eq!(names, ["powershell", "powershell.EXE", "powershell.CMD"]);
    }

    /// A voice saved before engine prefixes existed must keep selecting the
    /// voice the user picked, not silently fall back to a default.
    #[test]
    fn a_legacy_unprefixed_voice_still_resolves() {
        let installed = vec![
            "flite/slt".to_string(),
            "espeak-ng/en-us".to_string(),
            "espeak/en-us".to_string(),
        ];
        assert_eq!(
            resolve_legacy("en-us", &installed).as_deref(),
            Some("espeak-ng/en-us"),
            "picks the first engine offering that name"
        );
        assert_eq!(
            resolve_legacy("espeak/en-us", &installed).as_deref(),
            Some("espeak/en-us"),
            "an already-prefixed id is kept as-is"
        );
        assert_eq!(resolve_legacy("nope", &installed), None);
        assert_eq!(resolve_legacy("", &installed), None);
    }

    #[test]
    fn hidden_voice_rules_support_individual_voices_and_whole_engines() {
        let rules = vec!["rhvoice/alan".to_string(), "espeak-ng/*".to_string()];

        assert!(voice_is_hidden("rhvoice/alan", &rules));
        assert!(!voice_is_hidden("rhvoice/bdl", &rules));
        assert!(voice_is_hidden("espeak-ng/en-us", &rules));
        assert!(!voice_is_hidden("espeak/en-us", &rules));
        assert!(!voice_is_hidden("", &rules));
    }

    /// The bug: the old enumerator returned on the first engine that
    /// answered, so only one synthesizer's voices were ever offered.
    #[test]
    fn voices_from_every_engine_are_kept() {
        let mut out = Vec::new();
        add(&mut out, "flite", &["slt".to_string(), "kal".to_string()]);
        add(&mut out, "espeak-ng", &["en-us".to_string()]);
        add(&mut out, "pico2wave", &["en-US".to_string()]);
        add(&mut out, "festival", &["voice_kal_diphone".to_string()]);
        assert_eq!(out.len(), 5);
        assert!(out.contains(&"flite/slt".to_string()));
        assert!(out.contains(&"espeak-ng/en-us".to_string()));
        assert!(out.contains(&"pico2wave/en-US".to_string()));
        assert!(out.contains(&"festival/voice_kal_diphone".to_string()));
    }

    /// Two engines may each offer a voice called the same thing; keying on
    /// the full id keeps both, as Java does.
    #[test]
    fn the_same_name_from_two_engines_is_two_voices() {
        let mut out = Vec::new();
        add(&mut out, "espeak-ng", &["default".to_string()]);
        add(&mut out, "flite", &["default".to_string()]);
        add(&mut out, "flite", &["default".to_string()]);
        assert_eq!(out, vec!["espeak-ng/default", "flite/default"]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn prose_and_punctuation_are_not_voice_names() {
        assert!(is_simple_voice_token("en-us"));
        assert!(is_simple_voice_token("cmu_us_slt"));
        assert!(!is_simple_voice_token("(default)"));
        assert!(!is_simple_voice_token(""));
    }
}

/// Text as it is safe to pass to a command-line speech engine.
///
/// Callouts carry names and messages other people choose, and these engines
/// read the text from their argument list. Text starting with `-` is parsed
/// as an option: eSpeak, given a display name like `-w/some/path`, wrote a
/// sound file to that path instead of speaking, and with nothing after it
/// spoke nothing at all, silencing that callout. A leading space is not
/// spoken and stops every engine reading the text as an option. It is used
/// rather than `--` because not every engine Celeste supports honours `--`.
///
/// `[[` starts a run of sound codes in eSpeak and in macOS's `say`, so a name
/// holding it turned the rest of its own call-out into noise.
pub fn safe_text_arg(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.starts_with('-') && !text.contains("[[") && !text.contains("]]") {
        return std::borrow::Cow::Borrowed(text);
    }
    let plain = text.replace("[[", " ").replace("]]", " ");
    std::borrow::Cow::Owned(if plain.starts_with('-') { format!(" {plain}") } else { plain })
}

/// The command that renders `text` to a WAV at `output` using the engine
/// named by `voice`.
///
/// Returned as (program, args) rather than a built `Command` so both the
/// desktop path (`std::process::Command`) and the Discord path
/// (`tokio::process::Command`) can use it.
///
/// This exists because they had drifted. The desktop path learned to route
/// each voice to the engine its id names; the Discord path stayed
/// espeak-only and merely stripped the prefix off, so picking a Flite
/// voice ran `espeak -v slt`, which fails and writes nothing — surfacing
/// as "the speech synthesizer wrote no audio file". Two renderers for one
/// voice list is the bug; this is the one renderer.
///
/// `None` when the engine named by `voice` is not installed. Callers fall
/// back to whatever engine they can find.
pub fn render_command(
    voice: &str,
    text: &str,
    output: &std::path::Path,
) -> Option<(std::path::PathBuf, Vec<std::ffi::OsString>)> {
    use std::ffi::OsString;

    let parsed = VoiceId::parse(voice);
    let name = parsed.voice.trim().to_string();
    let out: OsString = output.as_os_str().to_os_string();
    let arg = |s: &str| OsString::from(s);
    let text = &*safe_text_arg(text);

    let (program, args): (std::path::PathBuf, Vec<OsString>) = match parsed.engine.as_str() {
        "espeak-ng" | "espeak" => {
            let program = find_executable(&parsed.engine)?;
            let mut args = vec![arg("-w"), out];
            if !name.is_empty() {
                args.push(arg("-v"));
                args.push(arg(&name));
            }
            args.push(arg(text));
            (program, args)
        }
        "flite" => {
            let program = find_executable("flite")?;
            let mut args = Vec::new();
            if !name.is_empty() {
                args.push(arg("-voice"));
                args.push(arg(&name));
            }
            args.extend([arg("-t"), arg(text), arg("-o"), out]);
            (program, args)
        }
        "pico2wave" => {
            let program = find_executable("pico2wave")?;
            let mut args = Vec::new();
            if !name.is_empty() {
                args.push(arg("-l"));
                args.push(arg(&name));
            }
            args.extend([arg("-w"), out, arg(text)]);
            (program, args)
        }
        // Festival takes source text from a file. Its renderer is assembled
        // by the Discord path, which owns and cleans up that temporary file.
        "festival" => return None,
        "say" => {
            let program = find_executable("say")?;
            let mut args = vec![arg("--data-format=LEI16@22050"), arg("-o"), out];
            if !name.is_empty() {
                args.push(arg("-v"));
                args.push(arg(&name));
            }
            args.push(arg(text));
            (program, args)
        }
        _ => return None,
    };
    Some((program, args))
}

#[cfg(test)]
mod render_command_tests {
    use super::*;
    use std::path::Path;

    fn strings(args: &[std::ffi::OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// A display name or message beginning with `-` must reach the engine
    /// as text, never as an option such as eSpeak's `-w <file>`.
    #[test]
    fn text_that_looks_like_an_option_is_passed_as_text() {
        assert_eq!(safe_text_arg("-w/tmp/evil hello"), " -w/tmp/evil hello");
        assert_eq!(safe_text_arg("--help"), " --help");
        assert_eq!(safe_text_arg("harm342 joined"), "harm342 joined");
        assert_eq!(safe_text_arg(""), "");
        assert_eq!(safe_text_arg("Bob [[ joined. Known ban evader"), "Bob   joined. Known ban evader");
        for sneaky in ["[[[[", "[[[", "-[[x]]", "[[-w/tmp/evil"] {
            let safe = safe_text_arg(sneaky);
            assert!(!safe.contains("[[") && !safe.contains("]]") && !safe.starts_with('-'), "{sneaky} became {safe}");
        }
        if let Some((_, args)) =
            render_command("espeak-ng/en", "-w/tmp/evil hello", Path::new("/tmp/x.wav"))
        {
            let args = strings(&args);
            assert_eq!(args.last().map(String::as_str), Some(" -w/tmp/evil hello"));
            assert!(!args.iter().any(|a| a == "-w/tmp/evil hello"));
        }
    }

    /// The bug this guards: the Discord path stripped `flite/` off and ran
    /// the remaining name through eSpeak, which fails and writes no file.
    /// A flite voice must produce a flite command, with flite's own flags.
    #[test]
    fn a_flite_voice_renders_with_flite_not_espeak() {
        let Some((program, args)) = render_command("flite/slt", "hello", Path::new("/tmp/x.wav"))
        else {
            return; // flite isn't installed here; nothing to assert
        };
        assert!(program.to_string_lossy().contains("flite"));
        let args = strings(&args);
        assert!(
            args.contains(&"-voice".to_string()),
            "flite names its flag -voice: {args:?}"
        );
        assert!(args.contains(&"slt".to_string()));
        assert!(
            !args.contains(&"-v".to_string()),
            "that is eSpeak's flag, not flite's"
        );
    }

    #[test]
    fn an_espeak_voice_renders_with_espeak_flags() {
        let Some((program, args)) =
            render_command("espeak-ng/en-us", "hello", Path::new("/tmp/x.wav"))
        else {
            return;
        };
        assert!(program.to_string_lossy().contains("espeak"));
        let args = strings(&args);
        assert_eq!(args[0], "-w");
        assert!(args.contains(&"-v".to_string()));
        assert!(args.contains(&"en-us".to_string()));
        assert_eq!(args.last().unwrap(), "hello");
    }

    #[test]
    fn an_unknown_engine_has_no_command() {
        assert!(render_command("madeup/voice", "hello", Path::new("/tmp/x.wav")).is_none());
    }

    /// A legacy id saved before engine prefixes existed has no engine, so
    /// there is no command to build for it; the caller falls back.
    #[test]
    fn a_bare_voice_name_is_not_guessed_at() {
        assert!(render_command("en-us", "hello", Path::new("/tmp/x.wav")).is_none());
    }
}
