//! Copy for Discord: a small copy of a clip, put on the Windows clipboard as a file.
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

use crate::media::{discord_edit, export_clip, probe};

const CF_HDROP: u32 = 15;
/// The clipboard only points at the file, so a copy must outlive the paste.
const KEEP: Duration = Duration::from_secs(86400);

/// The CF_HDROP data Explorer writes for one file: a DROPFILES header, then the path, ended by an empty one.
fn drop_files(path: &Path) -> Vec<u8> {
    let mut data = Vec::new();
    for field in [20u32, 0, 0, 0, 1] { // where the path starts, drop point x and y, fNC, wide characters
        data.extend(field.to_le_bytes());
    }
    for unit in path.as_os_str().encode_wide().chain([0, 0]) {
        data.extend(unit.to_le_bytes());
    }
    data
}

/// Put the file itself on the clipboard, as Ctrl+C in a folder does.
pub fn copy_file(path: &Path) -> Result<(), String> {
    let data = drop_files(path);
    unsafe {
        // Another program may hold the clipboard for a moment.
        if !(0..10).any(|_| OpenClipboard(std::ptr::null_mut()) != 0 || { std::thread::sleep(Duration::from_millis(50)); false }) {
            return Err("Another program is using the clipboard. Try again.".into());
        }
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len());
        let target = if memory.is_null() { std::ptr::null_mut() } else { GlobalLock(memory) };
        let mut copied = false;
        if !target.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), target.cast(), data.len());
            GlobalUnlock(memory);
            copied = !SetClipboardData(CF_HDROP, memory).is_null(); // Windows owns the memory from here
        }
        if !copied && !memory.is_null() {
            GlobalFree(memory);
        }
        CloseClipboard();
        if copied { Ok(()) } else { Err("Windows did not accept the file on the clipboard.".into()) }
    }
}

/// Make the small copy in `folder`, where copies older than a day are removed first.
pub fn discord_copy(path: &Path, folder: &Path, ffmpeg: &Path, ffprobe: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(u32)) -> Result<PathBuf, String> {
    for old in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let age = old.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|age| age > KEEP) {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    let info = probe(path, ffprobe, Some(cancel))?;
    let own = folder.join(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string());
    let target = own.join(format!("{}.mp4", path.file_stem().unwrap_or_default().to_string_lossy()));
    export_clip(&info, &discord_edit(&info), ffmpeg, &target, cancel, progress, false, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clipboard_data_is_what_explorer_writes() {
        let data = drop_files(Path::new("C:\\a é.mp4"));
        assert_eq!(&data[..20], [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        let text: Vec<u16> = data[20..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&text).unwrap(), "C:\\a é.mp4\0\0");
    }

    #[test]
    fn a_copy_keeps_the_clips_name_and_removes_old_copies() {
        let Ok((ffmpeg, ffprobe)) = crate::media::tools_path(&crate::media::chosen_folder(&crate::config::data_dir())) else { return };
        let dir = std::env::temp_dir().join(format!("clipnest-discord-{}", std::process::id()));
        let old = dir.join("discord/old");
        std::fs::create_dir_all(&old).unwrap();
        // Backdate the old copy: opening a folder needs FILE_FLAG_BACKUP_SEMANTICS.
        std::os::windows::fs::OpenOptionsExt::custom_flags(std::fs::OpenOptions::new().write(true), 0x0200_0000).open(&old).unwrap()
            .set_modified(SystemTime::now() - 2 * KEEP).unwrap();
        // Named with dots, which must not be taken for the extension.
        let clip = dir.join("Game v1.2.mkv");
        let made = std::process::Command::new(&ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=640x360:rate=30:duration=1",
            "-f", "lavfi", "-i", "sine=duration=1", "-c:v", "libx264", "-c:a", "aac"]).arg(&clip).status().unwrap();
        assert!(made.success());
        let copy = discord_copy(&clip, &dir.join("discord"), &ffmpeg, &ffprobe, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(copy.file_name().unwrap(), "Game v1.2.mp4");
        let info = probe(&copy, &ffprobe, None).unwrap();
        assert_eq!((info.video["codec_name"].as_str(), info.audio.len()), (Some("h264"), 1));
        assert!(!old.exists() && clip.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
