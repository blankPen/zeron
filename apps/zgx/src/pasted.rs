//! What is pasted into the composer: a picture (a screenshot, an image
//! editor's or a browser's copy) and the files copied in a file manager.
//!
//!   chat.paste_image   the clipboard's image as a PNG in this app's own
//!                      folder: its path, or nil when the clipboard holds
//!                      no image
//!   chat.paste_files   the clipboard's files, each copied into this app's
//!                      own folder: their paths and names, as the copies'
//!                      (a file too big to copy keeps its own)
//!
//! A picture is kept there, not in the system's temporary folder: a draft
//! outlives a launch (screens/chat/shared's `chat_new_draft` carries the
//! chips), so the files it names must outlive one too — the OS empties its
//! temporary folder on a reboot, and a picture pasted into a draft that was
//! still open days later was gone when the message went, failing the whole
//! send. The old ones are swept away after `KEEP`.
//!
//! The files copied in a file manager are copied for the same reason, and
//! a sharper one: they are the copying tool's own, and it takes them away
//! with the next copy it makes. A draft naming them went without its
//! pictures, or not at all (the send reads each file before it sends
//! anything, and one that is gone fails the whole message). A copy in this
//! app's own folder is there when the message goes, however long after the
//! paste it is.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use zgx::platform::PlatformService;
use zgx_script::{ScriptHost, Value};

/// How long a pasted picture or file stays after it was written: a draft
/// left for longer than this loses them (the send then says which file is
/// gone rather than going without it).
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The most a pasted file may weigh to be copied: the most an attachment
/// may weigh to be sent (src/chat.rs's `MAX_ATTACHMENT_BYTES`), so a file
/// too big for this is too big to be carried at all and keeps its own path
/// (the send says so, rather than copying a file it cannot send).
const MAX_COPY_BYTES: u64 = 24 * 1024 * 1024;

pub fn install(host: &ScriptHost, platform: Rc<RefCell<Option<PlatformService>>>) {
    // (Old pictures go: this is the one place that knows the folder. Its
    // path is read here, where the app's config is.)
    let swept = folder();
    std::thread::spawn(move || sweep(&swept));
    host.async_action("chat.paste_image", move |_| {
        let platform = platform.clone();
        async move {
            let service = platform.borrow().clone().ok_or("No clipboard here")?;
            let Some(image) = service.0.clipboard_image().await else {
                return Ok(Value::Nil);
            };
            let (w, h) = (image.width(), image.height());
            let pixels = image.pixels().to_vec();
            // (Its folder here too: the data dir is this thread's.)
            let dir = folder();
            let path = off_thread(move || write_png(&dir, w, h, &pixels))
                .await
                .ok_or("The picture couldn't be saved")??;
            Ok(Value::from(path.to_string_lossy().as_ref()))
        }
    });
    host.async_action("chat.paste_files", move |files| {
        let dir = folder();
        // (Read here, where the value is: a copy of it can't cross a
        // thread's border.)
        let files: Vec<(String, String)> = files
            .items()
            .iter()
            .filter_map(|file| {
                let path = file.field("path").map(text).unwrap_or_default();
                if path.is_empty() {
                    return None;
                }
                let name = file.field("name").map(text).unwrap_or_default();
                Some((path, name))
            })
            .collect();
        async move {
            // (Copied off the window's thread: a picture is a few megabytes.)
            let copied = off_thread(move || copy_files(&dir, &files))
                .await
                .unwrap_or_default();
            let copied: Vec<Value> = copied
                .into_iter()
                .map(|(path, name)| {
                    Value::record([
                        ("path", Value::Str(path.into())),
                        ("name", Value::Str(name.into())),
                    ])
                })
                .collect();
            Ok(Value::List(copied.into()))
        }
    });
}

/// The files copied into `dir`, each as (path, name): the copy's, or the
/// file's own for one that couldn't be copied (too big to send anyway,
/// gone, or unreadable).
fn copy_files(dir: &Path, files: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(files.len());
    for (path, name) in files {
        match copy_one(dir, path, name) {
            Some(copy) => out.push(copy),
            // (As it was: the send reads it, and says why if it can't.)
            None => out.push((path.clone(), file_name(name, path))),
        }
    }
    out
}

/// A copy of the file at `path` in `dir`, named as `name` (the name the
/// person knows it by, its own when they gave none): its path and name.
/// None for a file that can't be copied (not a file, too big to be sent,
/// gone, or unreadable).
fn copy_one(dir: &Path, path: &str, name: &str) -> Option<(String, String)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_COPY_BYTES {
        return None;
    }
    let base = file_name(name, path);
    std::fs::create_dir_all(dir).ok()?;
    let target = unique_in(dir, &base);
    std::fs::copy(path, &target).ok()?;
    // (The copy's own name: a second paste of the same file is `photo (2).png`.)
    let named = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(base);
    Some((target.to_string_lossy().into(), named))
}

/// The name a copied file is known by: the one it was given, or its own
/// (its last path segment), with what a path holds put out of it.
fn file_name(name: &str, path: &str) -> String {
    let raw = if name.trim().is_empty() {
        Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        name.trim().to_owned()
    };
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if base.is_empty() {
        "file".into()
    } else {
        base
    }
}

/// A path in `dir` for a copy named `base`: the name itself, then the name
/// with a number in it (`photo (2).png`), so a second paste of the same
/// file keeps both.
fn unique_in(dir: &Path, base: &str) -> PathBuf {
    let first = dir.join(base);
    if !first.exists() {
        return first;
    }
    let mut number = 2;
    loop {
        let name = match base.rfind('.') {
            Some(at) if at > 0 => format!("{} ({number}){}", &base[..at], &base[at..]),
            _ => format!("{base} ({number})"),
        };
        let path = dir.join(name);
        if !path.exists() {
            return path;
        }
        number += 1;
    }
}

/// A value's text (a string only: a path or a name).
fn text(value: &Value) -> String {
    match value {
        Value::Str(s) => s.to_string(),
        _ => String::new(),
    }
}

/// Where pasted pictures and pasted files are kept until they're sent:
/// this app's own folder beside its data (the engine's, where its photos
/// and favicons are), or the system's temporary one when there's no data
/// folder yet.
fn folder() -> PathBuf {
    crate::engine::data_dir()
        .map(|d| d.join("pasted"))
        .unwrap_or_else(|| std::env::temp_dir().join("zeron-zgx-pasted"))
}

/// Pictures and files in `dir` past `KEEP` (a draft can't name them any
/// more) go.
fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > KEEP);
        if old && entry.path().is_file() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `pixels` (RGBA8, `w` by `h`) as a PNG of its own in `dir`, named for when
/// it was pasted: its path.
fn write_png(dir: &Path, w: u32, h: u32, pixels: &[u8]) -> Result<PathBuf, String> {
    if w == 0 || h == 0 || pixels.len() != w as usize * h as usize * 4 {
        return Err("The clipboard's picture is empty".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let mut n = 0;
    // (Made, not looked for then made: two pictures pasted at once in the
    // same millisecond can't take one name between them.)
    let (path, file) = loop {
        let name = if n == 0 {
            format!("Pasted image {stamp}.png")
        } else {
            format!("Pasted image {stamp}-{n}.png")
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(path)
}

/// `work` on a thread of its own, its answer awaited here (None only if it
/// panicked), as images.rs's.
async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, mut rx) = zgx::task::latest();
    std::thread::spawn(move || {
        tx.send(work());
    });
    rx.recv().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_picture_is_written_as_a_png_of_its_own() {
        let dir = std::env::temp_dir().join(format!("zeron-zgx-pasted-test-{}", std::process::id()));
        let pixels = [255u8, 0, 0, 255, 0, 0, 255, 128];
        let a = write_png(&dir, 2, 1, &pixels).expect("written");
        let b = write_png(&dir, 2, 1, &pixels).expect("written again");
        assert_ne!(a, b, "a second paste doesn't overwrite the first");
        assert!(a.extension().is_some_and(|e| e == "png"));
        let decoded = zgx_gpu::assets::decode_image(&std::fs::read(&a).unwrap()).expect("a PNG");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        assert_eq!(&decoded.pixels()[..4], &[255, 0, 0, 255]);
        assert!(write_png(&dir, 2, 2, &pixels).is_err(), "pixels that don't fill it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder of its own for the test, emptied first.
    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("zeron-zgx-pasted-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_pasted_file_is_copied_into_our_own_folder() {
        let dir = dir("copy");
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let file = source.join("shot.png");
        std::fs::write(&file, b"a picture").unwrap();
        let copied = copy_files(
            &dir,
            &[(file.to_string_lossy().into_owned(), "shot.png".into())],
        );
        assert_eq!(copied.len(), 1);
        let (path, name) = &copied[0];
        // (The copy, in our own folder, under the name the person knows it
        // by: the clipboard's own file is the copying tool's, and it takes
        // it away with its next copy.)
        assert_eq!(name, "shot.png");
        assert!(path.ends_with("shot.png"), "the copy's own path: {path}");
        assert_ne!(path, &file.to_string_lossy().into_owned());
        assert_eq!(std::fs::read(path).unwrap(), b"a picture");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_paste_of_the_same_name_is_numbered() {
        let dir = dir("numbered");
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let file = source.join("shot.png");
        std::fs::write(&file, b"a picture").unwrap();
        let first = copy_files(&dir, &[(file.to_string_lossy().into_owned(), "shot.png".into())]);
        let second = copy_files(&dir, &[(file.to_string_lossy().into_owned(), "shot.png".into())]);
        assert_eq!(first[0].1, "shot.png");
        assert_eq!(second[0].1, "shot (2).png");
        assert_ne!(first[0].0, second[0].0);
        assert_eq!(std::fs::read(&second[0].0).unwrap(), b"a picture");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_too_big_to_be_sent_keeps_its_own_path() {
        let dir = dir("big");
        let file = dir.join("huge.bin");
        std::fs::write(&file, vec![0u8; (MAX_COPY_BYTES + 1) as usize]).unwrap();
        let copied = copy_files(
            &dir,
            &[(file.to_string_lossy().into_owned(), "huge.bin".into())],
        );
        // (As it was: the send reads it, and says why if it can't.)
        assert_eq!(copied[0].0, file.to_string_lossy());
        assert_eq!(copied[0].1, "huge.bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_gone_keeps_its_own_path() {
        let dir = dir("gone");
        let copied = copy_files(
            &dir,
            &[("/nowhere/shot.png".into(), "shot.png".into())],
        );
        assert_eq!(copied[0].0, "/nowhere/shot.png");
        assert_eq!(copied[0].1, "shot.png");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_without_one_is_the_file_s_own() {
        assert_eq!(file_name("", "/tmp/pictures/shot.png"), "shot.png");
        assert_eq!(file_name("  ", "/tmp/pictures/shot.png"), "shot.png");
        // (A path holds no name of its own: what a name says is the name.)
        assert_eq!(file_name("a/b/shot.png", "/tmp/shot.png"), "shot.png");
        assert_eq!(file_name("shot.png", "/tmp/shot.png"), "shot.png");
        assert_eq!(file_name("", "/"), "file");
    }
}
