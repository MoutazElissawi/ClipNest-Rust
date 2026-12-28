//! Auto captions (port of clips/captions.py): whisper.cpp turns the voices in a clip into words on this PC, and FFmpeg
//! draws them on the export.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::media::{export_clip, is_hdr, mute_filter, Edit, Info, COPY};
use crate::process::{run_in, tail, RunError};

type R<T> = Result<T, String>;

// Pinned to one commit of the whisper.cpp model repository. 190 MB, any language.
const MODEL: &str = "ggml-small-q5_1.bin";
const MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q5_1.bin";
const MODEL_SHA256: &str = "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb";
const MODEL_BYTES: u64 = 190_085_487;
/// Track titles with people talking, rather than a game's characters or a song.
const VOICES: [&str; 2] = ["microphone", "discord"];
/// -50 dB: below this nobody is talking.
const QUIET: f64 = 0.003;
const RATE: f64 = 16000.0;

/// whisper-cli.exe from the installer, else from PATH.
pub fn whisper_tool() -> Option<PathBuf> {
    let bundled = std::env::current_exe().ok()?.parent()?.join("tools/whisper/whisper-cli.exe");
    if bundled.is_file() { Some(bundled) } else { crate::media::on_path("whisper-cli.exe") }
}

/// Only a checked download gets the model's name.
pub fn model_ready(data: &Path) -> bool {
    data.join("captions").join(MODEL).is_file()
}

/// Windows' own curl.exe does the download, as for the recorder runtime.
pub fn download_model(data: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u32) + Sync)) -> R<()> {
    let folder = data.join("captions");
    std::fs::create_dir_all(&folder).map_err(|e| format!("Could not create {}: {e}", folder.display()))?;
    let partial = folder.join(format!("{MODEL}.part"));
    let args = [crate::runtime::system_tool("curl.exe"), "--fail".into(), "--location".into(), "--silent".into(), "--show-error".into(),
                "--connect-timeout".into(), "60".into(), "--output".into(), partial.display().to_string(), MODEL_URL.into()];
    let finished = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        scope.spawn(|| while !finished.load(Ordering::SeqCst) {
            progress((partial.metadata().map_or(0, |m| m.len()) * 100 / MODEL_BYTES).min(99) as u32);
            std::thread::sleep(Duration::from_millis(500));
        });
        let result = crate::process::run(&args, Duration::from_secs(3600), Some(cancel));
        finished.store(true, Ordering::SeqCst);
        result
    });
    let checked = match result {
        Ok(output) if output.code == 0 => crate::runtime::verify(&partial, MODEL_SHA256),
        Ok(output) => Err(format!("The speech model could not be downloaded: {}", tail(output.stderr.trim(), 300))),
        Err(RunError::Cancelled) => Err("Download cancelled.".into()),
        Err(error) => Err(format!("The speech model could not be downloaded: {error:?}")),
    };
    let done = checked.and_then(|_| std::fs::rename(&partial, folder.join(MODEL)).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&partial);
    done
}

/// The stream indexes to listen to: the voices that can be heard in the export, else every track in it.
fn speech_tracks(info: &Info, edit: &Edit) -> Vec<i64> {
    let title = |a: &Value| a["tags"]["title"].as_str().unwrap_or("").trim().to_lowercase();
    let heard: Vec<i64> = edit.audio.iter().filter(|(_, _, gain)| *gain > 0.0).map(|(index, _, _)| *index).collect();
    let is_heard = |a: &Value| a["index"].as_i64().is_some_and(|i| heard.contains(&i));
    let mix = info.audio.iter().any(|a| is_heard(a) && title(a) == "mix"); // Mix holds every track
    let voices: Vec<i64> = info.audio.iter().filter(|a| (mix || is_heard(a)) && VOICES.contains(&title(a).as_str()))
        .filter_map(|a| a["index"].as_i64()).collect();
    if voices.is_empty() { heard } else { voices }
}

/// (word, seconds) pairs from whisper-cli's full JSON. One letter of a word can be split over two tokens, so every
/// byte is read as one character (Latin-1) and turned into text only once a word is whole.
fn words(raw: &[u8]) -> R<Vec<(String, f64)>> {
    let latin: String = raw.iter().map(|b| *b as char).collect();
    let json: Value = serde_json::from_str(&latin).map_err(|e| format!("The speech could not be read: {e}"))?;
    let mut found: Vec<(String, f64)> = Vec::new();
    for token in json["transcription"].as_array().into_iter().flatten().flat_map(|s| s["tokens"].as_array().into_iter().flatten()) {
        let (text, at) = (token["text"].as_str().unwrap_or(""), token["t_dtw"].as_f64().unwrap_or(-1.0));
        if text.starts_with("[_") || at < 0.0 {
            continue;
        }
        // A space starts a word; the length keeps languages without spaces from becoming one endless word.
        match found.last_mut() {
            Some((word, _)) if !text.starts_with(' ') && word.chars().count() < 60 => word.push_str(text),
            _ => found.push((text.into(), at / 100.0)),
        }
    }
    Ok(found.into_iter().map(|(text, at)| {
        let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
        (String::from_utf8_lossy(&bytes).trim().to_string(), at)
    }).filter(|(text, _)| !text.is_empty()).collect())
}

/// Without the words whisper invents for silence, such as "Thank you for watching!".
fn audible(spoken: Vec<(String, f64)>, samples: &[i16]) -> Vec<(String, f64)> {
    spoken.into_iter().filter(|(_, at)| {
        let from = (((at - 0.3) * RATE).max(0.0) as usize).min(samples.len());
        let part = &samples[from..(((at + 0.2) * RATE).max(0.0) as usize).clamp(from, samples.len())];
        let power: f64 = part.iter().map(|s| (*s as f64 / 32768.0).powi(2)).sum();
        !part.is_empty() && (power / part.len() as f64).sqrt() > QUIET
    }).collect()
}

/// (start, end, text): a new phrase after a sentence or a pause. A sentence longer than `letters` is split into parts
/// of about the same length, so no single word is left over at the end.
fn phrases(spoken: &[(String, f64)], letters: usize) -> Vec<(f64, f64, String)> {
    let joined = |words: &[(String, f64)]| words.iter().map(|(w, _)| w.as_str()).collect::<Vec<_>>().join(" ");
    let count = |text: &str| text.chars().count();
    let mut groups: Vec<Vec<(String, f64)>> = Vec::new();
    for sentence in spoken.chunk_by(|a, b| b.1 - a.1 < 0.8 && !a.0.ends_with(['.', '!', '?', '؟', '。'])) {
        let length = count(&joined(sentence));
        let part = length as f64 / length.div_ceil(letters) as f64;
        groups.push(Vec::new());
        for word in sentence {
            let group = groups.last_mut().unwrap();
            group.push(word.clone());
            let size = count(&joined(group));
            if group.len() > 1 && (size > letters || size as f64 - count(&word.0) as f64 / 2.0 > part) {
                group.pop();
                groups.push(vec![word.clone()]);
            }
        }
    }
    let start = |group: &Vec<(String, f64)>| (group[0].1 - 0.12).max(0.0);
    groups.iter().enumerate().map(|(i, group)| {
        let end = group.last().unwrap().1 + 0.7;
        (start(group), groups.get(i + 1).map_or(end, |next| end.min(start(next))), joined(group))
    }).collect()
}

/// An ASS file for a picture of this size: bold white with a black outline. Vertical videos keep the captions above the
/// buttons TikTok and Shorts draw. White is dimmed for HDR, where full white is as bright as the screen gets.
fn subtitles(timed: &[(f64, f64, String)], (width, height): (i64, i64), hdr: bool) -> String {
    let text = (width.min(height) as f64 * 0.065).round() as i64;
    let white = if hdr { "&H00949494" } else { "&H00FFFFFF" };
    let margin = (height as f64 * if height > width { 0.24 } else { 0.08 }).round() as i64;
    let clock = |s: f64| {
        let hundredths = (s * 100.0).round() as i64;
        format!("{}:{:02}:{:02}.{:02}", hundredths / 360_000, hundredths / 6000 % 60, hundredths / 100 % 60, hundredths % 100)
    };
    let mut file = format!("[Script Info]\nScriptType: v4.00+\nPlayResX: {width}\nPlayResY: {height}\nWrapStyle: 0\n\n[V4+ Styles]\n\
        Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, BackColour, Bold, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
        Style: Caption,Segoe UI,{text},{white},&H00000000,&H00000000,-1,1,{},0,2,{side},{side},{margin},1\n\n\
        [Events]\nFormat: Layer, Start, End, Style, Text\n", 2.max(text / 14), side = width / 15);
    for (from, to, words) in timed {
        let words = words.replace('\\', "/").replace('{', "(").replace('}', ")").replace('\n', " ");
        file.push_str(&format!("Dialogue: 0,{},{},Caption,{words}\n", clock(*from), clock(*to)));
    }
    file
}

/// export_clip with the clip's speech drawn on the picture. A clip nobody talks in is exported without captions.
#[allow(clippy::too_many_arguments)]
pub fn captioned_export(info: &Info, edit: &Edit, ffmpeg: &Path, tool: &Path, data: &Path, target: &Path, cancel: &AtomicBool,
                        progress: &mut dyn FnMut(u32), overwrite: bool, expected: Option<(u64, Option<SystemTime>, Option<SystemTime>)>) -> R<PathBuf> {
    if edit.encoder == COPY {
        return Err("Copy keeps the original video untouched, so it cannot add captions. Choose an encoder.".into());
    }
    let tracks = speech_tracks(info, edit);
    if tracks.is_empty() {
        return export_clip(info, edit, ffmpeg, target, cancel, progress, overwrite, expected);
    }
    // Next to the model, so whisper gets plain relative names: it cannot open every path a Windows user name can make.
    let work = data.join("captions").join(format!("work-{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        let run = |args: Vec<String>, seconds| match run_in(&args, &work, Duration::from_secs(seconds), Some(cancel)) {
            Ok(output) if output.code == 0 => Ok(()),
            Ok(output) => Err(format!("The captions could not be made: {}", tail(output.stderr.trim(), 600))),
            Err(RunError::Cancelled) => Err("Export cancelled. Original unchanged.".into()),
            Err(error) => Err(format!("The captions could not be made: {error:?}")),
        };
        let mut chain: Vec<String> = tracks.iter().enumerate().map(|(i, index)| {
            let mutes = edit.mutes.get(index).map(|ranges| mute_filter(ranges, edit.start, edit.end)).filter(|f| !f.is_empty());
            format!("[0:{index}]{}[v{i}]", mutes.unwrap_or_else(|| "anull".into()))
        }).collect();
        chain.push(format!("{}amix=inputs={}:normalize=0[voices]", (0..tracks.len()).map(|i| format!("[v{i}]")).collect::<String>(), tracks.len()));
        let args = |program: &Path, rest: &[&str]| std::iter::once(program.display().to_string()).chain(rest.iter().map(|s| s.to_string())).collect::<Vec<_>>();
        // The same samples twice: a WAV for whisper, and without a header for the loudness check.
        run(args(ffmpeg, &["-v", "error", "-nostdin", "-ss", &format!("{:.6}", edit.start), "-t", &format!("{:.6}", edit.end - edit.start), "-i", &info.path,
            "-filter_complex", &chain.join(";"), "-map", "[voices]", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "voices.wav"]), 600)?;
        run(args(ffmpeg, &["-v", "error", "-nostdin", "-i", "voices.wav", "-f", "s16le", "voices.raw"]), 600)?;
        run(args(tool, &["-m", &format!("../{MODEL}"), "-f", "voices.wav", "-l", "auto", "-sns", "-nf", "-np", "-nfa", "-dtw", "small", "-ojf", "-of", "words"]), 3600)?;
        let read = |name: &str| std::fs::read(work.join(name)).map_err(|e| format!("The captions could not be made: {e}"));
        let samples: Vec<i16> = read("voices.raw")?.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let size = edit.resolution.or(edit.crop.map(|(_, _, w, h)| (w, h)))
            .unwrap_or((info.video["width"].as_i64().unwrap_or(1920), info.video["height"].as_i64().unwrap_or(1080)));
        let timed = phrases(&audible(words(&read("words.json")?)?, &samples), if size.1 > size.0 { 24 } else { 36 });
        let mut edit = edit.clone();
        if !timed.is_empty() {
            let file = work.join("captions.ass");
            std::fs::write(&file, subtitles(&timed, size, is_hdr(&info.video) && !edit.sdr)).map_err(|e| e.to_string())?;
            edit.captions = Some(file);
        }
        export_clip(info, &edit, ffmpeg, target, cancel, progress, overwrite, expected)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clip(titles: &[&str]) -> Info {
        Info { path: "clip.mkv".into(), duration: 10.0, video: json!({"index": 0, "width": 1920, "height": 1080}),
               audio: titles.iter().enumerate().map(|(i, t)| json!({"index": i + 1, "tags": {"title": t}})).collect(), ..Info::default() }
    }

    fn said(words: &[(&str, f64)]) -> Vec<(String, f64)> {
        words.iter().map(|(w, at)| (w.to_string(), *at)).collect()
    }

    #[test]
    fn only_voices_are_captioned_never_the_games_characters() {
        let info = clip(&["Mix", "Game", "Discord", "Spotify", "Microphone"]);
        let heard = |info: &Info, audio: &[(i64, &str, f64)]| {
            let mut edit = Edit::new(0.0, 5.0);
            edit.audio = audio.iter().map(|(i, t, g)| (*i, t.to_string(), *g)).collect();
            speech_tracks(info, &edit)
        };
        assert_eq!(heard(&info, &[(1, "Mix", 1.0)]), [3, 5]);
        assert_eq!(heard(&info, &[(2, "Game", 1.0), (5, "Microphone", 1.0)]), [5]);
        assert_eq!(heard(&info, &[(5, "Microphone", 0.0), (3, "Discord", 1.0)]), [3]);
        assert_eq!(heard(&clip(&["Remix"]), &[(1, "Remix", 1.0)]), [1]);
    }

    #[test]
    fn words_are_joined_from_tokens_and_keep_other_alphabets_whole() {
        let arabic = " سلام".as_bytes(); // a letter can be split over two tokens, so neither is valid text on its own
        let raw = [br#"{"transcription":[{"tokens":[{"text":"[_BEG_]","t_dtw":-1},{"text":" gren","t_dtw":310},{"text":"ade","t_dtw":330},{"text":"!","t_dtw":340},{"text":""#.as_slice(),
                   &arabic[..4], br#"","t_dtw":400},{"text":""#, &arabic[4..], br#"","t_dtw":420}]}]}"#].concat();
        assert_eq!(words(&raw).unwrap(), said(&[("grenade!", 3.1), ("سلام", 4.0)]));
    }

    #[test]
    fn words_become_short_even_phrases_that_end_when_the_talking_does() {
        let made = phrases(&said(&[("There", 3.24), ("is", 3.4), ("a", 3.5), ("guy", 3.7), ("behind", 4.1), ("you.", 4.4), ("No", 13.8), ("way!", 14.1)]), 28);
        assert_eq!(made.iter().map(|p| p.2.as_str()).collect::<Vec<_>>(), ["There is a guy behind you.", "No way!"]);
        assert!(made[0].0 > 3.0 && made[0].0 < 3.24 && made[0].1 < 6.0);
        let sentence: Vec<(String, f64)> = "There is a guy behind you, watch out.".split(' ').enumerate().map(|(i, w)| (w.into(), i as f64 * 0.3)).collect();
        let made = phrases(&sentence, 36);
        assert_eq!(made.iter().map(|p| p.2.as_str()).collect::<Vec<_>>(), ["There is a guy behind", "you, watch out."]);
        assert!(made[0].1 <= made[1].0);
    }

    #[test]
    fn words_heard_in_silence_are_dropped() {
        let mut sound = vec![0i16; 16000 * 4];
        for (i, sample) in sound[16000..32000].iter_mut().enumerate() {
            *sample = ((i as f64 / 10.0).sin() * 6000.0) as i16;
        }
        assert_eq!(audible(said(&[("real", 1.5), ("Thanks", 3.2), ("watching!", 3.6), ("late", 9.0)]), &sound), said(&[("real", 1.5)]));
    }

    #[test]
    fn the_subtitle_file_suits_the_shape_and_cannot_be_broken_by_the_words() {
        let tall = subtitles(&[(1.0, 2.5, "{\\b0} hi".into())], (1080, 1920), false);
        assert!(tall.contains("PlayResY: 1920") && tall.contains("0:00:01.00,0:00:02.50,Caption,(/b0) hi"), "{tall}");
        assert!(tall.contains(",461,1\n") && subtitles(&[], (1920, 1080), false).contains(",86,1\n"));
    }

    /// Needs whisper-cli.exe, the model and a talking clip: CLIPNEST_CAPTION_TEST=<folder holding all three>.
    #[test]
    #[ignore]
    fn a_real_clip_is_captioned() {
        let folder = PathBuf::from(std::env::var("CLIPNEST_CAPTION_TEST").unwrap());
        let (ffmpeg, ffprobe) = crate::media::tools_path("").unwrap();
        let info = crate::media::probe(&folder.join("talk.mkv"), &ffprobe, None).unwrap();
        let mut edit = Edit::new(1.0, 13.0);
        edit.audio = info.audio.iter().map(|a| (a["index"].as_i64().unwrap(), a["tags"]["title"].as_str().unwrap().to_string(), 1.0)).collect();
        (edit.remix, edit.resolution, edit.blur, edit.fps, edit.bitrate) = (true, Some((1080, 1920)), true, 30, 6000);
        let target = folder.join("rust.mp4");
        let _ = std::fs::remove_file(&target);
        let tool = PathBuf::from(std::env::var("CLIPNEST_WHISPER").unwrap());
        captioned_export(&info, &edit, &ffmpeg, &tool, &folder.join("data ü"), &target, &AtomicBool::new(false), &mut |_| {}, false, None).unwrap();
        assert_eq!(std::fs::read_dir(folder.join("data ü/captions")).unwrap().count(), 1, "work files left behind");
    }
}
