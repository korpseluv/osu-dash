use std::{
    collections::HashMap,
    fs::{self, OpenOptions, ReadDir},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use md5::{Digest, Md5};
use serde::Serialize;

const MAX_BEATMAP_BYTES: u64 = 4 << 20;
const MAX_INDEX_ENTRIES: usize = 500_000;
const MAX_INDEX_BYTES: usize = 512 << 20;
const INDEX_REFRESH: Duration = Duration::from_secs(60);
const MAP_HEADER: &[u8] = b"osu file format v";

pub struct ExactBeatmap {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

impl ExactBeatmap {
    pub fn parse(&self) -> Result<Beatmap> {
        parse(&self.bytes)
    }
}

pub struct Beatmap {
    pub title: String,
    pub difficulty: String,
    pub cs: f64,
    pub od: f64,
    pub ar: f64,
    pub mode: i32,
    pub format: i32,
    pub stack_leniency: f64,
    pub objects: Vec<HitObject>,
    pub timing_points: Vec<TimingPoint>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Circle,
    Slider,
    Spinner,
    Other,
}

pub struct HitObject {
    pub time_ms: i64,
    pub x: f64,
    pub y: f64,
    pub kind: ObjectKind,
}

pub struct TimingPoint {
    pub start_map_ms: f64,
    pub beat_length_ms: f64,
}

/// Resolve a manual file or a directory of named .osu files.
pub fn resolve_exact(path: &Path, checksum: &str) -> Result<ExactBeatmap> {
    let checksum = normalized_checksum(checksum)?;
    if path.is_dir() {
        return resolve_from_roots(&checksum, Some(path), None)?
            .context("no beatmap with the replay checksum was found");
    }
    let bytes = read_map(path, false)?.context("beatmap could not be read")?;
    ensure!(
        map_checksum(&bytes) == checksum,
        "beatmap checksum does not match the replay"
    );
    Ok(ExactBeatmap {
        path: path.to_owned(),
        bytes,
    })
}

pub fn resolve_from_roots(
    checksum: &str,
    songs: Option<&Path>,
    lazer_files: Option<&Path>,
) -> Result<Option<ExactBeatmap>> {
    BeatmapResolver::new(songs.map(Path::to_owned), lazer_files.map(Path::to_owned))
        .resolve(checksum)
}

/// Read-only index of local beatmap checksums. Every resolved file is revalidated.
pub struct BeatmapResolver {
    songs: Option<PathBuf>,
    lazer_files: Option<PathBuf>,
    index: Mutex<BeatmapIndex>,
}

#[derive(Default)]
struct BeatmapIndex {
    scanned_at: Option<Instant>,
    paths: HashMap<String, PathBuf>,
    scan: Option<DirectoryScan>,
}

impl BeatmapResolver {
    pub fn new(songs: Option<PathBuf>, lazer_files: Option<PathBuf>) -> Self {
        Self {
            songs,
            lazer_files,
            index: Mutex::default(),
        }
    }

    pub fn resolve(&self, checksum: &str) -> Result<Option<ExactBeatmap>> {
        let checksum = normalized_checksum(checksum)?;
        let mut index = self
            .index
            .lock()
            .map_err(|_| anyhow::anyhow!("beatmap index lock is poisoned"))?;
        if let Some(path) = index.paths.get(&checksum) {
            if let Some(map) = read_if_matches(path, &checksum) {
                return Ok(Some(map));
            }
            index.paths.remove(&checksum);
            index.scanned_at = None;
            index.scan = None;
        }
        if index.scan.is_none() {
            if index
                .scanned_at
                .is_some_and(|scanned| scanned.elapsed() < INDEX_REFRESH)
            {
                return Ok(None);
            }
            index.scan = Some(DirectoryScan::new(
                self.songs.as_deref(),
                self.lazer_files.as_deref(),
            )?);
        }
        let BeatmapIndex {
            paths,
            scan,
            scanned_at,
        } = &mut *index;
        let result = scan
            .as_mut()
            .context("missing beatmap directory scan")?
            .find(&checksum, paths);
        if !matches!(&result, Ok(Some(_))) {
            *scan = None;
            *scanned_at = Some(Instant::now());
        }
        result
    }
}

struct DirectoryScan {
    pending: Vec<(ReadDir, usize, bool)>,
    remaining_entries: usize,
    remaining_bytes: usize,
}

impl DirectoryScan {
    fn new(songs: Option<&Path>, lazer_files: Option<&Path>) -> Result<Self> {
        let mut pending = Vec::new();
        // Prefer named Songs over the lazer store.
        for (root, content_addressed) in [(lazer_files, true), (songs, false)] {
            if let Some(root) = root {
                let entries = fs::read_dir(root)
                    .with_context(|| format!("read beatmap directory {}", root.display()))?;
                pending.push((entries, 0, content_addressed));
            }
        }
        Ok(Self {
            pending,
            remaining_entries: MAX_INDEX_ENTRIES,
            remaining_bytes: MAX_INDEX_BYTES,
        })
    }

    fn find(
        &mut self,
        checksum: &str,
        paths: &mut HashMap<String, PathBuf>,
    ) -> Result<Option<ExactBeatmap>> {
        while let Some((entries, depth, content_addressed)) = self.pending.last_mut() {
            let Some(entry) = entries.next() else {
                self.pending.pop();
                continue;
            };
            ensure!(
                self.remaining_entries > 0,
                "beatmap index exceeds the file limit"
            );
            self.remaining_entries -= 1;
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() && *depth < 32 {
                if let Ok(entries) = fs::read_dir(path) {
                    let child = (entries, *depth + 1, *content_addressed);
                    self.pending.push(child);
                }
            } else if kind.is_file()
                && (has_osu_extension(&path) || (*content_addressed && is_lazer_blob(&path)))
            {
                let Ok(Some(bytes)) = read_map(&path, true) else {
                    continue;
                };
                self.remaining_bytes = self
                    .remaining_bytes
                    .checked_sub(bytes.len())
                    .context("beatmap index exceeds the scan size limit")?;
                let key = map_checksum(&bytes);
                let found = key == checksum;
                paths.insert(key, path.clone());
                if found {
                    return Ok(Some(ExactBeatmap { path, bytes }));
                }
            }
        }
        Ok(None)
    }
}

fn read_if_matches(path: &Path, checksum: &str) -> Option<ExactBeatmap> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let bytes = read_map(path, true).ok()??;
    (map_checksum(&bytes) == checksum).then(|| ExactBeatmap {
        path: path.to_owned(),
        bytes,
    })
}

fn read_map(path: &Path, require_header: bool) -> Result<Option<Vec<u8>>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = libc::O_NONBLOCK | if require_header { libc::O_NOFOLLOW } else { 0 };
        options.custom_flags(flags);
    }
    let mut file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "beatmap path is not a regular file");
    ensure!(
        metadata.len() <= MAX_BEATMAP_BYTES,
        "beatmap exceeds the size limit"
    );
    if require_header {
        let mut header = [0; 20];
        let length = file.read(&mut header)?;
        let header = &header[..length];
        if !without_bom(header).starts_with(MAP_HEADER) {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(0))?;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BEATMAP_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_BEATMAP_BYTES,
        "beatmap exceeds the size limit"
    );
    Ok(Some(bytes))
}

fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

fn has_osu_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("osu"))
}

fn is_lazer_blob(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub fn map_checksum(bytes: &[u8]) -> String {
    format!("{:x}", Md5::digest(bytes))
}

fn normalized_checksum(checksum: &str) -> Result<String> {
    ensure!(
        checksum.len() == 32 && checksum.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "replay beatmap checksum is invalid"
    );
    Ok(checksum.to_ascii_lowercase())
}

fn parse(bytes: &[u8]) -> Result<Beatmap> {
    // Older maps can contain metadata in a non-UTF-8 encoding.
    let text = String::from_utf8_lossy(without_bom(bytes));
    let mut map = Beatmap {
        title: String::new(),
        difficulty: String::new(),
        cs: f64::NAN,
        od: f64::NAN,
        ar: f64::NAN,
        mode: 0,
        format: 0,
        stack_leniency: 0.7,
        objects: Vec::new(),
        timing_points: Vec::new(),
    };
    let mut section = "";
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(version) = line.strip_prefix("osu file format v") {
            map.format = version.parse().context("invalid beatmap format")?;
        } else if line.starts_with('[') {
            section = line;
        } else if section == "[HitObjects]" {
            map.objects
                .push(parse_object(line).context("malformed beatmap hit object")?);
        } else if section == "[TimingPoints]" {
            if let Some(point) = parse_red_line(line) {
                map.timing_points.push(point);
            }
        } else if let Some((key, value)) = line.split_once(':') {
            let value = value.trim();
            match (section, key) {
                ("[Metadata]", "Title") => map.title = value.to_owned(),
                ("[Metadata]", "Version") => map.difficulty = value.to_owned(),
                ("[Difficulty]", "CircleSize") => map.cs = parse_difficulty(value),
                ("[Difficulty]", "OverallDifficulty") => map.od = parse_difficulty(value),
                ("[Difficulty]", "ApproachRate") => map.ar = parse_difficulty(value),
                ("[General]", "Mode") => {
                    map.mode = value.parse().context("invalid beatmap mode")?
                }
                ("[General]", "StackLeniency") => {
                    if let Ok(leniency) = value.parse::<f64>()
                        && (0.0..=1.0).contains(&leniency)
                    {
                        map.stack_leniency = leniency;
                    }
                }
                _ => {}
            }
        }
    }
    ensure!(
        map.format > 0 && map.cs.is_finite() && map.od.is_finite() && !map.objects.is_empty(),
        "beatmap is missing format, difficulty or hit objects"
    );
    if !map.ar.is_finite() {
        map.ar = map.od;
    }
    map.objects.sort_by_key(|object| object.time_ms);
    map.timing_points
        .sort_by(|first, second| first.start_map_ms.total_cmp(&second.start_map_ms));
    Ok(map)
}

fn parse_difficulty(text: &str) -> f64 {
    text.parse()
        .ok()
        .filter(|value| (0.0..=10.0).contains(value))
        .unwrap_or(f64::NAN)
}

fn parse_object(line: &str) -> Result<HitObject> {
    let mut fields = line.splitn(5, ',');
    let x = f64::from(fields.next().context("missing x")?.parse::<i32>()?);
    let y = f64::from(fields.next().context("missing y")?.parse::<i32>()?);
    let time_ms = i64::from(
        fields
            .next()
            .context("missing start time")?
            .parse::<i32>()?,
    );
    let flags: i32 = fields.next().context("missing type flags")?.parse()?;
    ensure!(fields.next().is_some(), "incomplete hit object");
    let kind = match flags {
        flags if flags & 8 != 0 => ObjectKind::Spinner,
        flags if flags & 2 != 0 => ObjectKind::Slider,
        flags if flags & 1 != 0 => ObjectKind::Circle,
        _ => ObjectKind::Other,
    };
    Ok(HitObject {
        x,
        y,
        time_ms,
        kind,
    })
}

fn parse_red_line(line: &str) -> Option<TimingPoint> {
    let mut fields = line.split(',');
    let start_map_ms: f64 = fields.next()?.trim().parse().ok()?;
    let beat_length_ms: f64 = fields.next()?.trim().parse().ok()?;
    if !start_map_ms.is_finite() || !beat_length_ms.is_finite() || beat_length_ms <= 0.0 {
        return None;
    }
    if fields.nth(4).is_some_and(|flag| flag.trim() != "1") {
        return None;
    }
    Some(TimingPoint {
        start_map_ms,
        beat_length_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: &[u8] = b"\xef\xbb\xbfosu file format v14\r\n[Metadata]\r\nTitle:Synthetic\r\n[Difficulty]\r\nCircleSize:4\r\nOverallDifficulty:8\r\n[TimingPoints]\r\n0,500,4,0,0,100,1,0\r\n100,-80,4,0,0,100,0,0\r\n[HitObjects]\r\n200,192,50,1,0\r\n100,192,-25,2,0\r\n";

    #[test]
    fn resolves_manual_songs_and_lazer_without_reformatting() {
        let tmp = tempfile::tempdir().unwrap();
        let songs = tmp.path().join("songs");
        let store = tmp.path().join("files");
        fs::create_dir(&songs).unwrap();
        fs::create_dir(&store).unwrap();
        let checksum = map_checksum(MAP);
        let path = songs.join("fixture.OSU");
        fs::write(&path, MAP).unwrap();
        assert_eq!(
            resolve_exact(&path, &checksum.to_uppercase())
                .unwrap()
                .bytes,
            MAP
        );
        assert!(resolve_exact(&path, &"1".repeat(32)).is_err());
        assert_eq!(
            resolve_from_roots(&checksum, Some(&songs), None)
                .unwrap()
                .unwrap()
                .path,
            path
        );

        let blob = store.join("a".repeat(64));
        fs::write(&blob, MAP).unwrap();
        let resolver = BeatmapResolver::new(None, Some(store));
        let map = resolver.resolve(&checksum).unwrap().unwrap();
        assert_eq!(map.path, blob);
        let parsed = map.parse().unwrap();
        assert_eq!(parsed.title, "Synthetic");
        assert_eq!(parsed.timing_points.len(), 1);
        assert_eq!(parsed.timing_points[0].beat_length_ms, 500.0);
        assert_eq!(parsed.objects[0].time_ms, -25);
        fs::write(&blob, b"changed").unwrap();
        assert!(resolver.resolve(&checksum).unwrap().is_none());
    }
}
