//! Media import pieces that need no guest agent: what a file is (by its name, then by what the engine's FFmpeg finds
//! in it), the staging ID an item gets from its content, and the metadata plist the guest's `itmedia` reads.
//! Items are staged as `LightTouch/<id>/` in the media area; the same source file always gets the same ID, so a
//! second import of it reaches the helper's duplicate check instead of a second copy (LightTouchMac's
//! MediaIdentity, here over the source rather than the converted file, which needn't be byte-identical).
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// The staging folder in the media area (`/var/mobile/Media/LightTouch`).
pub const ROOT: &str = "LightTouch";

/// Bumped when a change to the conversion would give a different file for the same source: a new ID then, rather
/// than a staged file that differs from what the library already points at.
pub const RECIPE: u32 = 2;

/// Where an item goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Song,
    Video,
    Photo,
}

impl Kind {
    /// The library it lands in, as the catalog's `media` field names it.
    pub fn destination(self) -> &'static str {
        match self {
            Kind::Song => "Music",
            Kind::Video => "Videos",
            Kind::Photo => "Photos",
        }
    }

    /// For refusals: "music", "videos", "photos".
    pub fn noun(self) -> &'static str {
        match self {
            Kind::Song => "music",
            Kind::Video => "videos",
            Kind::Photo => "photos",
        }
    }
}

const SONGS: &[&str] = &["mp3", "m4a", "m4b", "aac", "wav", "aif", "aiff", "flac", "ogg", "oga", "opus", "alac", "caf"];
const VIDEOS: &[&str] =
    &["mp4", "m4v", "mov", "mkv", "webm", "avi", "3gp", "3g2", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv", "ogv"];
const PHOTOS: &[&str] = &["jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff"];

/// A first guess from the file name; `None` for anything this import doesn't take. Audio-only MP4s (.m4a) are songs;
/// a video container holding no picture is decided by probing.
pub fn kind_from_name(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if SONGS.contains(&ext.as_str()) {
        Some(Kind::Song)
    } else if VIDEOS.contains(&ext.as_str()) {
        Some(Kind::Video)
    } else if PHOTOS.contains(&ext.as_str()) {
        Some(Kind::Photo)
    } else {
        None
    }
}

/// The staging ID of a source file: a UUID from SHA-256 over the recipe, the board class it's converted for and the
/// file's bytes. `progress` gets bytes read and the total, and returns false to stop.
pub fn staging_id(path: &Path, profile: &str, progress: &mut dyn FnMut(u64, u64) -> bool) -> std::io::Result<String> {
    let total = std::fs::metadata(path)?.len();
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    hash.update(format!("lighttouch-media {RECIPE} {profile}\n").as_bytes());
    let mut buffer = vec![0u8; 1 << 20];
    let mut done = 0;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        done += n as u64;
        if !progress(done, total) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    Ok(uuid(&hash.finalize()))
}

/// The first 16 bytes as a version-4-shaped UUID, lowercase (the form the guest helpers accept).
pub fn uuid(digest: &[u8]) -> String {
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// A song's or movie's tags, as `itmedia` takes them (its README lists the keys and limits).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tags {
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub track: Option<(u32, Option<u32>)>,
    pub disc: Option<(u32, Option<u32>)>,
    pub year: Option<u32>,
    pub compilation: bool,
}

/// "3/12", "3", "03 of 12" → (3, Some(12)); numbers outside 1 to 65535 are dropped.
pub fn number_pair(text: &str) -> Option<(u32, Option<u32>)> {
    let mut parts = text.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty());
    let first: u32 = parts.next()?.parse().ok().filter(|n| (1..=65535).contains(n))?;
    let second = parts.next().and_then(|p| p.parse().ok()).filter(|n: &u32| (1..=65535).contains(n));
    Some((first, second))
}

/// The first four digits of a date ("2009-05-01", "2009").
pub fn year(text: &str) -> Option<u32> {
    let digits: String = text.chars().skip_while(|c| !c.is_ascii_digit()).take(4).collect();
    digits.parse().ok().filter(|y| (1..=9999).contains(y) && digits.len() == 4)
}

/// The metadata.plist for `itmedia`: `filename` is the staged media's name, `movie` makes it a Videos item.
pub fn metadata_plist(tags: &Tags, filename: &str, duration_ms: u64, movie: bool, artwork: bool) -> Vec<u8> {
    use plist::Value;
    let mut d = plist::Dictionary::new();
    d.insert("filename".into(), Value::from(filename));
    let title = if tags.title.trim().is_empty() { "Untitled" } else { tags.title.trim() };
    d.insert("title".into(), Value::from(clip(title)));
    d.insert("duration_ms".into(), Value::from(duration_ms.max(1)));
    if movie {
        d.insert("kind".into(), Value::from("feature-movie"));
    }
    for (key, value) in [
        ("artist", &tags.artist),
        ("album", &tags.album),
        ("album_artist", &tags.album_artist),
        ("composer", &tags.composer),
        ("genre", &tags.genre),
    ] {
        if let Some(v) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            d.insert(key.into(), Value::from(clip(v)));
        }
    }
    if let Some((n, count)) = tags.track {
        d.insert("track_number".into(), Value::from(n as u64));
        if let Some(c) = count.filter(|c| *c >= n) {
            d.insert("track_count".into(), Value::from(c as u64));
        }
    }
    if let Some((n, count)) = tags.disc {
        d.insert("disc_number".into(), Value::from(n as u64));
        if let Some(c) = count.filter(|c| *c >= n) {
            d.insert("disc_count".into(), Value::from(c as u64));
        }
    }
    if let Some(y) = tags.year {
        d.insert("year".into(), Value::from(y as u64));
    }
    if tags.compilation {
        d.insert("compilation".into(), Value::from(true));
    }
    if artwork {
        d.insert("artwork".into(), Value::from("artwork.jpg"));
    }
    let mut out = Vec::new();
    let _ = Value::Dictionary(d).to_writer_xml(&mut out);
    out
}

/// Tags stay well inside the helper's 64 KiB plist.
fn clip(text: &str) -> String {
    text.chars().take(512).collect()
}

/// What a board plays: the A4 boards (iPad, iPod touch 4G, iPhone 4) 720p H.264 Main, the others 640×480 Baseline
/// (Apple's own iPod and 720p export presets drew the same line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Sd,
    Hd,
}

impl Profile {
    pub fn for_board(board: &str) -> Self {
        if matches!(board, "k48ap" | "n81ap" | "n90ap" | "n92ap") { Profile::Hd } else { Profile::Sd }
    }

    /// Part of the staging ID: the same source converted for another class is another file.
    pub fn name(self) -> &'static str {
        match self {
            Profile::Sd => "sd",
            Profile::Hd => "hd",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "sd" => Some(Profile::Sd),
            "hd" => Some(Profile::Hd),
            _ => None,
        }
    }
}

/// An item ready to stage: its files (local path, name in `LightTouch/<id>/`), metadata.plist last for songs and
/// movies, and what it turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub kind: Kind,
    pub title: String,
    pub files: Vec<(PathBuf, String)>,
}

use std::path::PathBuf;

/// Turn `input` into what the guest's helpers take, writing new files into `out` (a fresh folder the caller removes):
/// a photo becomes an upright baseline JPEG of at most 2048 pixels a side; a song iOS plays as it is (MP3, AAC or ALAC
/// in MP4, WAV) is staged untouched and anything else becomes AAC in MP4; a movie becomes H.264 and AAC in MP4 for
/// the board's `profile`, its streams copied when they already fit. `engine` is the engine library (songs and
/// movies only). `progress` gets a fraction and returns false to cancel.
pub fn prepare(
    engine: Option<&Path>,
    input: &Path,
    profile: Profile,
    out: &Path,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<Prepared, String> {
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Untitled".into());
    let kind = kind_from_name(input).ok_or("LightTouch doesn't add this kind of file.")?;
    if kind == Kind::Photo {
        let jpeg = out.join("image.jpg");
        photo_jpeg(input, &jpeg, 2048, 16 << 20)?;
        progress(1.0);
        let name = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(stem);
        return Ok(Prepared { kind, title: name, files: vec![(jpeg, "image.jpg".into())] });
    }
    let size = std::fs::metadata(input).map_err(|e| format!("The file couldn't be read ({e})."))?.len();
    if size == 0 || size > 4 << 30 {
        return Err("The file is empty or larger than 4 GB.".into());
    }
    let engine = engine.ok_or("This build can't convert media.")?;
    let converter = crate::convert::Converter::open(engine).map_err(|e| e.0)?;
    let cover_raw = out.join("cover.raw");
    let probed = converter.probe(input, Some(&cover_raw)).map_err(|e| e.0)?;
    let tags = read_tags(&probed.tags, &stem);
    let mut files = Vec::new();
    let mut artwork = false;
    if probed.cover && cover_raw.is_file() {
        let art = out.join("artwork.jpg");
        // A cover that won't decode is left out; the song still imports.
        if photo_jpeg(&cover_raw, &art, 640, 2 << 20).is_ok() {
            artwork = true;
        }
    }
    let _ = std::fs::remove_file(&cover_raw);
    let movie = kind == Kind::Video && probed.video.is_some();
    if probed.audio.is_none() && !movie {
        return Err("The file has no sound LightTouch can use.".into());
    }
    let mut report =
        |done: u64, total: u64| progress(if total > 0 { (done as f32 / total as f32).min(1.0) } else { 0.0 });
    let (staged, name, duration_ms) = if movie {
        let v = probed.video.as_ref().unwrap();
        let (max_w, max_h, x264_profile, level, level_num, max_rate) = match profile {
            Profile::Sd => (640, 480, "baseline", "3.0", 30, 2_500_000),
            Profile::Hd => (1280, 720, "main", "3.1", 31, 5_000_000),
        };
        let profile_ok = match v.profile.as_deref() {
            Some("Baseline" | "Constrained Baseline") => true,
            Some("Main") => profile == Profile::Hd,
            _ => false,
        };
        let copy_video = v.codec == "h264"
            && profile_ok
            && v.pix_fmt == "yuv420p"
            && v.rotation == 0
            && v.width <= max_w
            && v.height <= max_h
            && v.fps > 0.0
            && v.fps <= 30.5
            && v.level.is_some_and(|l| l > 0 && l <= level_num);
        let audio = match &probed.audio {
            None => serde_json::json!({ "mode": "none" }),
            Some(a) if aac_lc(a) => serde_json::json!({ "mode": "copy" }),
            Some(_) => serde_json::json!({ "mode": "aac", "bit_rate": 160_000, "sample_rate": 0, "channels": 2 }),
        };
        let video = if copy_video {
            serde_json::json!({ "mode": "copy" })
        } else {
            serde_json::json!({
                "mode": "h264", "max_width": max_w, "max_height": max_h, "max_fps": 30, "profile": x264_profile,
                "level": level, "crf": 21, "max_bit_rate": max_rate, "preset": "veryfast"
            })
        };
        let output = out.join("video.m4v");
        let request = serde_json::json!({
            "input": input.to_string_lossy(), "output": output.to_string_lossy(), "audio": audio, "video": video,
            "threads": 0
        });
        let result = converter.convert(&request, &mut report).map_err(|e| e.0)?;
        (output, "video.m4v".to_string(), result["duration_ms"].as_u64().unwrap_or(probed.duration_ms))
    } else {
        let a = probed.audio.as_ref().unwrap();
        let ext = input.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        let format = probed.format.as_str();
        let plays_as_is = a.sample_rate <= 48_000
            && (1..=2).contains(&a.channels)
            && match a.codec.as_str() {
                "mp3" | "mp3float" => format.contains("mp3") && ext == "mp3",
                "aac" => aac_lc(a) && format.contains("mp4") && matches!(ext.as_str(), "m4a" | "mp4"),
                "alac" => format.contains("mp4") && matches!(ext.as_str(), "m4a" | "mp4"),
                "pcm_s16le" => format == "wav" && ext == "wav",
                _ => false,
            };
        if plays_as_is && probed.duration_ms > 0 {
            let name = format!("audio.{}", if ext == "mp4" { "m4a" } else { ext.as_str() });
            report(1, 1);
            (input.to_path_buf(), name, probed.duration_ms)
        } else {
            let output = out.join("audio.m4a");
            let audio = if a.codec == "aac" && aac_lc(a) && a.channels <= 2 && a.sample_rate <= 48_000 {
                serde_json::json!({ "mode": "copy" })
            } else {
                let rate = if a.channels == 1 { 128_000 } else { 256_000 };
                serde_json::json!({ "mode": "aac", "bit_rate": rate, "sample_rate": 0, "channels": 0 })
            };
            let request = serde_json::json!({
                "input": input.to_string_lossy(), "output": output.to_string_lossy(), "audio": audio,
                "video": { "mode": "none" }, "threads": 0
            });
            let result = converter.convert(&request, &mut report).map_err(|e| e.0)?;
            (output, "audio.m4a".to_string(), result["duration_ms"].as_u64().unwrap_or(probed.duration_ms))
        }
    };
    if duration_ms == 0 {
        return Err("The file's length couldn't be read.".into());
    }
    files.push((staged, name.clone()));
    if artwork && !movie {
        files.push((out.join("artwork.jpg"), "artwork.jpg".into()));
    }
    let plist = metadata_plist(&tags, &name, duration_ms, movie, artwork && !movie);
    let plist_path = out.join("metadata.plist");
    std::fs::write(&plist_path, plist).map_err(|e| format!("Couldn't write the item's details ({e})."))?;
    files.push((plist_path, "metadata.plist".into()));
    let kind = if movie { Kind::Video } else { Kind::Song };
    Ok(Prepared { kind, title: tags.title, files })
}

fn aac_lc(a: &crate::convert::AudioInfo) -> bool {
    a.codec == "aac" && matches!(a.profile.as_deref(), Some("LC") | None) && a.sample_rate <= 48_000 && a.channels <= 2
}

/// Tags under the names FFmpeg gives them (ID3, MP4 atoms and Vorbis comments differ), with the file's name as the
/// title when it has none.
pub fn read_tags(raw: &std::collections::BTreeMap<String, String>, stem: &str) -> Tags {
    let get =
        |keys: &[&str]| keys.iter().find_map(|k| raw.get(*k)).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let pair = |number: &[&str], total: &[&str]| {
        let (n, of) = number_pair(&get(number)?)?;
        Some((n, of.or_else(|| get(total).and_then(|t| t.parse().ok()).filter(|t: &u32| (1..=65535).contains(t)))))
    };
    Tags {
        title: get(&["title"]).unwrap_or_else(|| stem.to_string()),
        artist: get(&["artist", "author", "performer"]),
        album: get(&["album"]),
        album_artist: get(&["album_artist", "albumartist", "album artist"]),
        composer: get(&["composer"]),
        genre: get(&["genre"]),
        track: pair(&["track", "tracknumber"], &["tracktotal", "totaltracks"]),
        disc: pair(&["disc", "discnumber"], &["disctotal", "totaldiscs"]),
        year: get(&["date", "year", "originaldate", "creation_time"]).and_then(|d| year(&d)),
        compilation: get(&["compilation", "cpil"]).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
    }
}

/// Decode a picture, turn it upright (its EXIF orientation), flatten it onto white, fit it inside `max` pixels a side
/// and save it as a baseline JPEG of at most `limit` bytes.
pub fn photo_jpeg(input: &Path, output: &Path, max: u32, limit: u64) -> Result<(), String> {
    use image::{DynamicImage, ImageDecoder, ImageReader};
    let unreadable = |e: &dyn std::fmt::Display| format!("The picture couldn't be read ({e}).");
    let mut reader =
        ImageReader::open(input).map_err(|e| unreadable(&e))?.with_guessed_format().map_err(|e| unreadable(&e))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(1 << 30);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| unreadable(&e))?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w as u64 * h as u64 > 100_000_000 {
        return Err("The picture is larger than 100 megapixels.".into());
    }
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(|e| unreadable(&e))?;
    picture.apply_orientation(orientation);
    if picture.width() > max || picture.height() > max {
        picture = picture.resize(max, max, image::imageops::FilterType::Lanczos3);
    }
    let rgba = picture.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (out, px) in rgb.pixels_mut().zip(rgba.pixels()) {
        let a = px[3] as u32;
        for c in 0..3 {
            out[c] = ((px[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
    }
    for quality in [90u8, 80, 70, 60] {
        let mut bytes = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, quality);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_2_0);
        encoder
            .encode(rgb.as_raw(), rgb.width() as u16, rgb.height() as u16, jpeg_encoder::ColorType::Rgb)
            .map_err(|e| format!("The picture couldn't be converted ({e})."))?;
        if bytes.len() as u64 <= limit {
            return std::fs::write(output, bytes)
                .map_err(|e| format!("Couldn't save the converted picture ({e})."))
                .map(drop);
        }
    }
    Err("The picture is too detailed to fit.".into())
}

/// `media-prepare --engine LIB --in FILE --out DIR --profile sd|hd`, the helper process both apps run for each
/// item: `{"progress":F}` lines, then `{"result":{"kind","title","files":[[path,name],…]}}` (exit 0) or
/// `{"error":"…"}` (exit 1), on stdout. The desktop's `lighttouch media-prepare` and Android's `lt_appservice
/// media-prepare` are this.
pub fn run_prepare(args: &[String]) -> i32 {
    use std::io::Write;
    let emit = |value: serde_json::Value| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{value}");
        let _ = out.flush();
    };
    let option = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let (Some(input), Some(out)) = (option("--in"), option("--out")) else {
        emit(serde_json::json!({ "error": "usage: media-prepare --engine LIB --in FILE --out DIR --profile sd|hd" }));
        return 1;
    };
    let profile = option("--profile").and_then(|p| Profile::parse(&p)).unwrap_or(Profile::Sd);
    let engine = option("--engine").map(PathBuf::from);
    let out = PathBuf::from(out);
    if let Err(e) = std::fs::create_dir_all(&out) {
        emit(serde_json::json!({ "error": format!("Couldn't make room for the conversion ({e}).") }));
        return 1;
    }
    let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let mut progress = |fraction: f32| {
        if last.elapsed() >= std::time::Duration::from_millis(200) || fraction >= 1.0 {
            last = std::time::Instant::now();
            emit(serde_json::json!({ "progress": fraction }));
        }
        true
    };
    match prepare(engine.as_deref(), Path::new(&input), profile, &out, &mut progress) {
        Ok(prepared) => {
            let files: Vec<serde_json::Value> =
                prepared.files.iter().map(|(path, name)| serde_json::json!([path.to_string_lossy(), name])).collect();
            let kind = match prepared.kind {
                Kind::Song => "song",
                Kind::Video => "video",
                Kind::Photo => "photo",
            };
            emit(serde_json::json!({ "result": { "kind": kind, "title": prepared.title, "files": files } }));
            0
        }
        Err(e) => {
            emit(serde_json::json!({ "error": e }));
            1
        }
    }
}

/// A `media-prepare` result line, read back by the app.
pub fn parse_prepared(value: &serde_json::Value) -> Option<Prepared> {
    let result = value.get("result")?;
    let kind = match result["kind"].as_str()? {
        "song" => Kind::Song,
        "video" => Kind::Video,
        "photo" => Kind::Photo,
        _ => return None,
    };
    let files = result["files"]
        .as_array()?
        .iter()
        .filter_map(|f| Some((PathBuf::from(f.get(0)?.as_str()?), f.get(1)?.as_str()?.to_string())))
        .collect();
    Some(Prepared { kind, title: result["title"].as_str().unwrap_or_default().to_string(), files })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_uuids_the_helpers_accept() {
        let id = uuid(&[0xAB; 32]);
        assert_eq!(id, "abababab-abab-4bab-abab-abababababab");
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn same_file_same_id_other_profile_other_id() {
        let dir = std::env::temp_dir().join(format!("lt-media-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.mp3");
        std::fs::write(&file, b"tone").unwrap();
        let a = staging_id(&file, "ipod", &mut |_, _| true).unwrap();
        let b = staging_id(&file, "ipod", &mut |_, _| true).unwrap();
        let c = staging_id(&file, "hd", &mut |_, _| true).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn kinds_from_names() {
        assert_eq!(kind_from_name(Path::new("x/Song.FLAC")), Some(Kind::Song));
        assert_eq!(kind_from_name(Path::new("clip.webm")), Some(Kind::Video));
        assert_eq!(kind_from_name(Path::new("IMG_1.JPG")), Some(Kind::Photo));
        assert_eq!(kind_from_name(Path::new("notes.txt")), None);
        assert_eq!(kind_from_name(Path::new("README")), None);
    }

    #[test]
    fn numbers_and_years() {
        assert_eq!(number_pair("3/12"), Some((3, Some(12))));
        assert_eq!(number_pair("07"), Some((7, None)));
        assert_eq!(number_pair("0/5"), None);
        assert_eq!(year("2009-05-01"), Some(2009));
        assert_eq!(year("May 1999"), Some(1999));
        assert_eq!(year("99"), None);
    }

    #[test]
    fn tags_from_vorbis_and_id3_names() {
        let raw: std::collections::BTreeMap<String, String> = [
            ("tracknumber", "4"),
            ("tracktotal", "9"),
            ("albumartist", "Various"),
            ("date", "2011-02-03"),
            ("compilation", "1"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let tags = read_tags(&raw, "file name");
        assert_eq!(tags.title, "file name");
        assert_eq!(tags.track, Some((4, Some(9))));
        assert_eq!(tags.album_artist.as_deref(), Some("Various"));
        assert_eq!(tags.year, Some(2011));
        assert!(tags.compilation);
    }

    #[test]
    fn photos_become_upright_flat_baseline_jpegs() {
        let dir = std::env::temp_dir().join(format!("lt-media-photo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("in.png");
        let mut img = image::RgbaImage::new(3000, 1000);
        for p in img.pixels_mut() {
            *p = image::Rgba([0, 0, 0, 0]);
        }
        img.save(&png).unwrap();
        let out = dir.join("image.jpg");
        photo_jpeg(&png, &out, 2048, 16 << 20).unwrap();
        let back = image::open(&out).unwrap().to_rgb8();
        assert_eq!((back.width(), back.height()), (2048, 683));
        // Transparent black flattened onto white.
        assert!(back.get_pixel(10, 10)[0] > 240);
        let bytes = std::fs::read(&out).unwrap();
        // SOF0 (baseline), not SOF2 (progressive).
        assert!(bytes.windows(2).any(|w| w == [0xFF, 0xC0]));
        assert!(!bytes.windows(2).any(|w| w == [0xFF, 0xC2]));
        // 4:2:0: luma sampled 2x2 (SOF0's first component), chroma 1x1.
        let sof = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        assert_eq!((bytes[sof + 9], bytes[sof + 11], bytes[sof + 12], bytes[sof + 14]), (3, 0x22, 0, 0x11));
    }

    #[test]
    fn metadata_has_what_itmedia_requires() {
        let tags =
            Tags { title: "Tone".into(), artist: Some("Me".into()), track: Some((2, Some(1))), ..Default::default() };
        let xml = String::from_utf8(metadata_plist(&tags, "audio.m4a", 1500, false, true)).unwrap();
        for needle in
            ["<key>filename</key>", "audio.m4a", "<key>duration_ms</key>", "<integer>1500</integer>", "artwork.jpg"]
        {
            assert!(xml.contains(needle), "{needle} in {xml}");
        }
        assert!(!xml.contains("track_count"), "a count below the number is dropped");
        assert!(!xml.contains("feature-movie"));
        assert!(
            String::from_utf8(metadata_plist(&tags, "video.m4v", 1, true, false)).unwrap().contains("feature-movie")
        );
    }
}
